//! `feeds.toml` ↔ SQLite (SPEC §7.3). `feeds.toml` is the source of truth:
//!
//! - [`sync_config`] (config → SQLite) makes `feed_sources` and `feed_mutes` match the file.
//! - [`export_config`] (SQLite → config) writes SQLite-side edits (mutes, enabled flags, sources
//!   added in the TUI) back into the file with `toml_edit`, preserving comments and formatting,
//!   via an atomic write that first copies the old file to `feeds.toml.bak`.

use std::collections::HashSet;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use muster_core::FeedsConfig;
use muster_store::{FeedMuteRecord, FeedSource, FeedsRepo, SourceReconcileReport};
use rusqlite::Connection;
use toml_edit::{Array, ArrayOfTables, DocumentMut, Item, Table, Value, value};

use crate::error::FeedError;
use crate::mute::MuteRule;
use crate::sources::source_specs;

/// Result of [`sync_config`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncReport {
    pub sources: SourceReconcileReport,
    pub mutes_added: usize,
    pub mutes_removed: usize,
}

/// Make SQLite match `cfg`: sources (add / update / remove) and mute rules.
pub fn sync_config(
    conn: &mut Connection,
    cfg: &FeedsConfig,
    now: Timestamp,
) -> Result<SyncReport, FeedError> {
    let specs = source_specs(cfg)?;
    let mut rules = Vec::new();
    for m in &cfg.mute {
        let rule = MuteRule::parse(&m.kind, &m.value)?;
        let pair = (rule.kind.as_str().to_owned(), rule.pattern);
        if !rules.contains(&pair) {
            rules.push(pair);
        }
    }
    let sources = FeedsRepo::reconcile_sources(conn, &specs).map_err(|e| match e {
        // Safety net behind `source_specs`' duplicate-URL check: never surface a raw
        // `UNIQUE constraint failed` to the user. The transaction rolled back, SQLite is unchanged.
        muster_store::StoreError::Sqlite(rusqlite::Error::SqliteFailure(err, _))
            if err.code == rusqlite::ErrorCode::ConstraintViolation =>
        {
            FeedError::Config(
                "two feed sources resolve to the same URL; remove the duplicate entry and run \
                 `muster feed sync-config` again"
                    .to_owned(),
            )
        }
        other => FeedError::Store(other),
    })?;
    let (mutes_added, mutes_removed) = FeedsRepo::reconcile_mutes(conn, &rules, now)?;
    Ok(SyncReport {
        sources,
        mutes_added,
        mutes_removed,
    })
}

/// Result of [`export_config`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExportReport {
    pub path: PathBuf,
    /// `feeds.toml.bak`, when the file existed and changed.
    pub backup: Option<PathBuf>,
    /// Human-readable changes; empty when the file already matched SQLite.
    pub changes: Vec<String>,
    /// New file content (also returned for `--dry-run`).
    pub content: String,
}

/// Make `doc[key]` an array of tables: created when missing, converted from `key = []` (how the
/// default file renders empty lists) or from an array of inline tables.
///
/// A comment written above `key = [...]` belongs to the key, and `toml_edit` repeats a key's
/// prefix before *every* `[[key]]` header. On conversion the key's decor is therefore cleared and
/// its comment is handed back so the caller can attach it to the first table exactly once (see
/// [`push_table`]). When the converted array already has tables, it is attached here.
pub(crate) fn ensure_array_of_tables(
    doc: &mut DocumentMut,
    key: &str,
) -> Result<Option<String>, FeedError> {
    match doc.get(key) {
        None => {
            doc[key] = Item::ArrayOfTables(ArrayOfTables::new());
            Ok(None)
        }
        Some(Item::ArrayOfTables(_)) => Ok(None),
        Some(item) if item.as_array().is_some_and(toml_edit::Array::is_empty) => {
            let comment = take_key_comment(doc, key);
            doc[key] = Item::ArrayOfTables(ArrayOfTables::new());
            Ok(comment)
        }
        Some(_) => {
            let comment = take_key_comment(doc, key);
            let item = std::mem::take(&mut doc[key]);
            let mut converted = item
                .into_array_of_tables()
                .map_err(|_| FeedError::Config(format!("`{key}` must be an array of tables")))?;
            let comment = match (comment, converted.get_mut(0)) {
                (Some(c), Some(first)) => {
                    attach_comment(first, c);
                    None
                }
                (c, _) => c,
            };
            doc[key] = Item::ArrayOfTables(converted);
            Ok(comment)
        }
    }
}

/// Clear the decor of `key` and return its comment/whitespace prefix, when it has any.
fn take_key_comment(doc: &mut DocumentMut, key: &str) -> Option<String> {
    let mut k = doc.key_mut(key)?;
    let prefix = k
        .leaf_decor()
        .prefix()
        .and_then(toml_edit::RawString::as_str)
        .map(str::to_owned);
    k.leaf_decor_mut().clear();
    prefix.filter(|p| !p.trim().is_empty())
}

/// Put `comment` (lines ending in `\n`) above the `[[...]]` header of `table`. The comment keeps
/// its own leading blank lines (none for a comment right under the previous key), so removing
/// every table later restores the original layout byte for byte (P-27).
fn attach_comment(table: &mut Table, comment: String) {
    let existing = table
        .decor()
        .prefix()
        .and_then(toml_edit::RawString::as_str)
        .unwrap_or_default()
        .trim_start_matches(['\n', '\r'])
        .to_owned();
    table.decor_mut().set_prefix(format!("{comment}{existing}"));
}

/// Clear the decor prefix of `table` and return it, when it holds a comment.
fn take_table_comment(table: &mut Table) -> Option<String> {
    let prefix = table
        .decor()
        .prefix()
        .and_then(toml_edit::RawString::as_str)
        .map(str::to_owned)?;
    if prefix.trim().is_empty() {
        return None;
    }
    table.decor_mut().set_prefix("\n");
    Some(prefix)
}

/// Remove the tables at `indices` from the array of tables `doc[key]`.
///
/// The comment above the first `[[key]]` header is the section's comment (often moved there from
/// `key = []` by [`push_table`]), so it is never dropped with that table: it moves to the first
/// table that survives, and when no table survives the array is written back as `key = []`
/// carrying it. [`push_table`] moves it onto the first table again on the next add, so add /
/// remove cycles keep exactly one copy. Comments above other removed tables belong to those
/// entries and go with them.
pub(crate) fn remove_tables(
    doc: &mut DocumentMut,
    key: &str,
    indices: &[usize],
) -> Result<(), FeedError> {
    if indices.is_empty() {
        return Ok(());
    }
    let tables = doc
        .get_mut(key)
        .and_then(Item::as_array_of_tables_mut)
        .ok_or_else(|| FeedError::Config(format!("`{key}` must be an array of tables")))?;
    let carried = if indices.contains(&0) {
        tables.get_mut(0).and_then(take_table_comment)
    } else {
        None
    };
    let mut indices = indices.to_vec();
    indices.sort_unstable();
    indices.dedup();
    for idx in indices.into_iter().rev() {
        if idx < tables.len() {
            tables.remove(idx);
        }
    }
    if let Some(first) = tables.get_mut(0) {
        if let Some(comment) = carried {
            attach_comment(first, comment);
        }
        return Ok(());
    }
    // Nothing survives: write the empty list back as `key = []` with the section comment.
    doc[key] = value(Array::new());
    if let Some(mut k) = doc.key_mut(key) {
        // The conversion to `[[key]]` cleared the key's decor; restore `key = []` spacing.
        let decor = k.leaf_decor_mut();
        decor.set_prefix(carried.unwrap_or_default());
        decor.set_suffix(" ");
    }
    Ok(())
}

/// Append `table` to the array of tables `doc[key]` (converting `key = []` first). A comment that
/// sat above `key = []` ends up above the first `[[key]]` header, once.
pub(crate) fn push_table(
    doc: &mut DocumentMut,
    key: &str,
    mut table: Table,
) -> Result<(), FeedError> {
    if let Some(comment) = ensure_array_of_tables(doc, key)? {
        attach_comment(&mut table, comment);
    }
    doc[key]
        .as_array_of_tables_mut()
        .ok_or_else(|| FeedError::Config(format!("`{key}` must be an array of tables")))?
        .push(table);
    Ok(())
}

fn entry_url(t: &Table) -> Option<String> {
    t.get("url")
        .and_then(Item::as_str)
        .map(|s| s.trim().to_owned())
}

fn entry_enabled(t: &Table) -> bool {
    t.get("enabled").and_then(Item::as_bool).unwrap_or(true)
}

fn string_array<'a>(doc: &'a mut DocumentMut, key: &str) -> Result<&'a mut Array, FeedError> {
    if doc.get(key).is_none() {
        doc[key] = value(Array::new());
    }
    doc[key]
        .as_array_mut()
        .ok_or_else(|| FeedError::Config(format!("`{key}` must be an array")))
}

/// Edit the string array `key`: drop entries in `remove`, append `add` entries that are missing
/// (comparison is case-insensitive; kept entries keep their order, spelling and decor).
fn edit_string_array(
    doc: &mut DocumentMut,
    key: &str,
    remove: &HashSet<String>,
    add: &[String],
    changes: &mut Vec<String>,
) -> Result<(), FeedError> {
    let norm = |s: &str| s.trim().to_lowercase();
    if remove.is_empty() && add.is_empty() {
        return Ok(());
    }
    let arr = string_array(doc, key)?;
    let mut idx = 0;
    while idx < arr.len() {
        match arr.get(idx).and_then(Value::as_str).map(norm) {
            Some(c) if remove.contains(&c) => {
                changes.push(format!("{key}: - {c}"));
                arr.remove(idx);
            }
            _ => idx += 1,
        }
    }
    let present: HashSet<String> = arr.iter().filter_map(Value::as_str).map(norm).collect();
    for w in add {
        if !present.contains(&norm(w)) {
            changes.push(format!("{key}: + {w}"));
            arr.push(w.as_str());
        }
    }
    Ok(())
}

/// Compute the new `feeds.toml` text from `existing` and the SQLite state.
///
/// Only what differs is touched, so comments, ordering and formatting survive. Entries absent from
/// SQLite are left alone (nothing in the file is lost); SQLite-only RSS sources are appended to
/// `[[custom]]`; mute rules are rewritten to exactly match `feed_mutes`.
pub fn export_config_text(
    existing: &str,
    sources: &[FeedSource],
    mutes: &[FeedMuteRecord],
) -> Result<(String, Vec<String>), FeedError> {
    let mut doc: DocumentMut = existing
        .parse()
        .map_err(|e| FeedError::Config(format!("cannot parse feeds.toml for export: {e}")))?;
    let mut changes = Vec::new();
    let live: Vec<&FeedSource> = sources.iter().filter(|s| s.in_config).collect();

    // RSS entries: enabled flags, then SQLite-only feeds appended to [[custom]].
    let mut seen_urls = HashSet::new();
    for section in ["oss_news", "custom"] {
        let Some(tables) = doc.get_mut(section).and_then(Item::as_array_of_tables_mut) else {
            continue;
        };
        for t in tables.iter_mut() {
            let Some(url) = entry_url(t) else { continue };
            seen_urls.insert(url.clone());
            let Some(src) = live.iter().find(|s| s.key == format!("rss:{url}")) else {
                continue;
            };
            if src.enabled != entry_enabled(t) {
                t["enabled"] = value(src.enabled);
                changes.push(format!("{section}: {} enabled = {}", src.name, src.enabled));
            }
        }
    }
    // A file that omits `oss_news` still polls its serde defaults: those feeds are already
    // configured, so they must not be copied into `[[custom]]`. Only when SQLite changed one of
    // their enabled flags is the effective list written out as `[[oss_news]]` (the flag has
    // nowhere else to live).
    if doc.get("oss_news").is_none()
        && let Ok(cfg) = FeedsConfig::parse_toml(existing, "feeds.toml")
    {
        let implicit: Vec<_> = cfg
            .oss_news
            .iter()
            .filter(|f| !seen_urls.contains(f.url.trim()))
            .collect();
        let state = |f: &muster_core::config::FeedSourceConfig| {
            let url = f.url.trim();
            live.iter()
                .find(|s| s.key == format!("rss:{url}"))
                .map_or(f.enabled, |s| s.enabled)
        };
        if implicit.iter().any(|f| state(f) != f.enabled) {
            for f in &implicit {
                let enabled = state(f);
                let mut t = Table::new();
                t["name"] = value(f.name.as_str());
                t["url"] = value(f.url.trim());
                t["enabled"] = value(enabled);
                push_table(&mut doc, "oss_news", t)?;
                if enabled != f.enabled {
                    changes.push(format!("oss_news: {} enabled = {enabled}", f.name));
                }
            }
        }
        seen_urls.extend(implicit.iter().map(|f| f.url.trim().to_owned()));
    }
    let new_feeds: Vec<&&FeedSource> = live
        .iter()
        .filter(|s| s.fetcher == "rss" && !seen_urls.contains(&s.url))
        .collect();
    if !new_feeds.is_empty() {
        for s in new_feeds {
            let mut t = Table::new();
            t["name"] = value(s.name.as_str());
            t["url"] = value(s.url.as_str());
            t["enabled"] = value(s.enabled);
            push_table(&mut doc, "custom", t)?;
            changes.push(format!("custom: + {} ({})", s.name, s.url));
        }
    }

    // Aggregators and watched releases: disabled SQLite sources leave the arrays, enabled
    // SQLite-only sources join them; entries SQLite does not know about stay.
    let class = |pred: &dyn Fn(&FeedSource) -> bool, strip: &str| {
        let remove: HashSet<String> = live
            .iter()
            .filter(|s| pred(s) && !s.enabled)
            .map(|s| s.key.trim_start_matches(strip).to_lowercase())
            .collect();
        let add: Vec<String> = live
            .iter()
            .filter(|s| pred(s) && s.enabled)
            .map(|s| s.key.trim_start_matches(strip).to_owned())
            .collect();
        (remove, add)
    };
    let (remove, add) = class(
        &|s| matches!(s.fetcher.as_str(), "hn" | "lobsters" | "devto"),
        "",
    );
    edit_string_array(&mut doc, "aggregators", &remove, &add, &mut changes)?;
    let (remove, add) = class(&|s| s.fetcher == "releases", "releases:");
    edit_string_array(&mut doc, "releases", &remove, &add, &mut changes)?;

    // GitHub Trending enabled flag.
    let trending: Vec<&&FeedSource> = live
        .iter()
        .filter(|s| s.fetcher == "github_trending")
        .collect();
    if !trending.is_empty() {
        let enabled = trending.iter().any(|s| s.enabled);
        // Missing section or key = the default (enabled); create the section only when the
        // flag must actually be written.
        let current = doc
            .get("github_trending")
            .and_then(|t| t.get("enabled"))
            .and_then(Item::as_bool)
            .unwrap_or(true);
        if current != enabled {
            if doc.get("github_trending").is_none() {
                doc["github_trending"] = Item::Table(Table::new());
            }
            doc["github_trending"]["enabled"] = value(enabled);
            changes.push(format!("github_trending: enabled = {enabled}"));
        }
    }

    // Mute rules: exactly the SQLite set, keeping existing entries (and their decor) that match.
    let wanted: Vec<(String, String)> = mutes
        .iter()
        .filter_map(|m| MuteRule::parse(&m.kind, &m.pattern).ok())
        .map(|r| (r.kind.as_str().to_owned(), r.pattern))
        .collect();
    let mut kept = HashSet::new();
    if let Some(tables) = doc.get("mute").and_then(Item::as_array_of_tables) {
        let mut remove = Vec::new();
        for (idx, t) in tables.iter().enumerate() {
            let kind = t.get("kind").and_then(Item::as_str).unwrap_or_default();
            let val = t.get("value").and_then(Item::as_str).unwrap_or_default();
            let parsed = MuteRule::parse(kind, val)
                .ok()
                .map(|r| (r.kind.as_str().to_owned(), r.pattern));
            match parsed {
                Some(p) if wanted.contains(&p) && kept.insert(p.clone()) => {}
                _ => {
                    remove.push(idx);
                    changes.push(format!("mute: - {kind} {val}"));
                }
            }
        }
        remove_tables(&mut doc, "mute", &remove)?;
    }
    let missing: Vec<&(String, String)> = wanted.iter().filter(|p| !kept.contains(*p)).collect();
    if !missing.is_empty() {
        for (kind, pattern) in missing {
            let mut t = Table::new();
            t["kind"] = value(kind.as_str());
            t["value"] = value(pattern.as_str());
            push_table(&mut doc, "mute", t)?;
            changes.push(format!("mute: + {kind} {pattern}"));
        }
    }

    Ok((doc.to_string(), changes))
}

/// Write `content` to `path` atomically (temp file in the same directory, fsync, rename). An
/// existing file is first copied to `<path>.bak`. Returns the backup path, if one was made.
pub fn write_atomic_with_backup(path: &Path, content: &str) -> Result<Option<PathBuf>, FeedError> {
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(dir)?;
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "feeds.toml".to_owned());
    let backup = if path.exists() {
        let bak = dir.join(format!("{file_name}.bak"));
        fs::copy(path, &bak)?;
        Some(bak)
    } else {
        None
    };
    let tmp = dir.join(format!(".{file_name}.tmp-{}", std::process::id()));
    {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(content.as_bytes())?;
        f.sync_all()?;
    }
    if let Err(err) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(err.into());
    }
    Ok(backup)
}

/// Export SQLite feed state into the `feeds.toml` at `path` (see [`export_config_text`]). With
/// `dry_run` nothing is written. The new text is validated before it replaces the file.
pub fn export_config(
    conn: &Connection,
    path: &Path,
    dry_run: bool,
) -> Result<ExportReport, FeedError> {
    let existing = match fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.into()),
    };
    let sources = FeedsRepo::list_sources(conn)?;
    let mutes = FeedsRepo::list_mutes(conn)?;
    let (content, changes) = export_config_text(&existing, &sources, &mutes)?;
    FeedsConfig::parse_toml(&content, path.display().to_string())
        .map_err(|e| FeedError::Config(format!("export would produce an invalid file: {e}")))?;
    let mut report = ExportReport {
        path: path.to_path_buf(),
        backup: None,
        changes,
        content,
    };
    if !dry_run && report.content != existing {
        report.backup = write_atomic_with_backup(path, &report.content)?;
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::opml::{OpmlOutline, import_into_config};

    fn outline(title: &str, url: &str) -> OpmlOutline {
        OpmlOutline {
            title: title.to_owned(),
            xml_url: url.to_owned(),
            html_url: None,
        }
    }

    fn count(text: &str, line: &str) -> usize {
        text.lines().filter(|l| *l == line).count()
    }

    /// R2-1: a user's comment above `custom = []` lands above the first `[[custom]]`, once.
    #[test]
    fn comment_above_empty_custom_array_is_kept_once_on_import() {
        let existing = "interests = [\"ai\"]\n# my feeds, keep me\n# second line\ncustom = []\n# after\nreleases = []\n";
        let outlines = [
            outline("A", "https://a.invalid/feed.xml"),
            outline("B", "https://b.invalid/feed.xml"),
            outline("C", "https://c.invalid/feed.xml"),
        ];
        let (text, report) = import_into_config(existing, &outlines).unwrap();
        assert_eq!(report.added.len(), 3);
        assert_eq!(count(&text, "# my feeds, keep me"), 1, "{text}");
        assert_eq!(count(&text, "# second line"), 1, "{text}");
        assert_eq!(count(&text, "# after"), 1, "{text}");
        assert!(
            text.contains("# my feeds, keep me\n# second line\n[[custom]]\nname = \"A\""),
            "{text}"
        );
        let cfg = FeedsConfig::parse_toml(&text, "feeds.toml").unwrap();
        let urls: Vec<&str> = cfg.custom.iter().map(|c| c.url.as_str()).collect();
        assert_eq!(
            urls,
            [
                "https://a.invalid/feed.xml",
                "https://b.invalid/feed.xml",
                "https://c.invalid/feed.xml"
            ]
        );
        // Importing again changes nothing; importing one more adds it without a new comment copy.
        let (again, report) = import_into_config(&text, &outlines).unwrap();
        assert_eq!((report.added.len(), again.as_str()), (0, text.as_str()));
        let (more, _) =
            import_into_config(&text, &[outline("D", "https://d.invalid/feed.xml")]).unwrap();
        assert_eq!(count(&more, "# my feeds, keep me"), 1, "{more}");
        assert_eq!(more.matches("[[custom]]").count(), 4, "{more}");
    }

    /// An array of inline tables with a comment above it converts with the comment kept once.
    #[test]
    fn comment_above_inline_table_array_is_kept_once_on_conversion() {
        let existing = "# inline feeds\ncustom = [{ name = \"X\", url = \"https://x.invalid/f\" }, { name = \"Y\", url = \"https://y.invalid/f\" }]\n";
        let (text, report) =
            import_into_config(existing, &[outline("Z", "https://z.invalid/f")]).unwrap();
        assert_eq!(report.added.len(), 1);
        assert_eq!(count(&text, "# inline feeds"), 1, "{text}");
        assert!(
            text.contains("# inline feeds\n[[custom]]\nname = \"X\""),
            "{text}"
        );
        let cfg = FeedsConfig::parse_toml(&text, "feeds.toml").unwrap();
        let names: Vec<&str> = cfg.custom.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["X", "Y", "Z"]);
    }

    /// A comment above `mute = []` survives export of several mutes once; a second export is a
    /// no-op.
    #[test]
    fn comment_above_empty_mute_array_is_kept_once_on_export() {
        let existing = "# mutes go here\nmute = []\n";
        let mute = |kind: &str, pattern: &str| FeedMuteRecord {
            id: format!("{kind}-{pattern}"),
            kind: kind.to_owned(),
            pattern: pattern.to_owned(),
            created_at: Timestamp::UNIX_EPOCH,
        };
        let mutes = [
            mute("keyword", "crypto"),
            mute("domain", "example.org"),
            mute("keyword", "nft"),
        ];
        let (text, changes) = export_config_text(existing, &[], &mutes).unwrap();
        assert_eq!(changes.len(), 3);
        assert_eq!(count(&text, "# mutes go here"), 1, "{text}");
        assert!(
            text.contains("# mutes go here\n[[mute]]\nkind = \"keyword\""),
            "{text}"
        );
        let cfg = FeedsConfig::parse_toml(&text, "feeds.toml").unwrap();
        assert_eq!(cfg.mute.len(), 3);
        let (again, changes) = export_config_text(&text, &[], &mutes).unwrap();
        assert!(changes.is_empty());
        assert_eq!(again, text);
    }

    fn mute_rec(kind: &str, pattern: &str) -> FeedMuteRecord {
        FeedMuteRecord {
            id: format!("{kind}-{pattern}"),
            kind: kind.to_owned(),
            pattern: pattern.to_owned(),
            created_at: Timestamp::UNIX_EPOCH,
        }
    }

    /// Every line in `comments` appears exactly once in `text`, and `text` parses.
    fn assert_lifecycle_step(step: &str, text: &str, comments: &[&str]) -> FeedsConfig {
        for c in comments {
            assert_eq!(count(text, c), 1, "{step}: {c:?} not exactly once:\n{text}");
        }
        FeedsConfig::parse_toml(text, "feeds.toml")
            .unwrap_or_else(|e| panic!("{step}: re-parse failed: {e}\n{text}"))
    }

    /// Drive the mute list through add 2 / unmute first / unmute all / re-add; export twice per
    /// step and check every comment line stays exactly once and the second export is a no-op.
    fn mute_lifecycle(existing: &str, comments: &[&str], base: &[(&str, &str)]) {
        let rec = |v: &[(&str, &str)]| -> Vec<FeedMuteRecord> {
            v.iter().map(|(k, p)| mute_rec(k, p)).collect()
        };
        let mut steps: Vec<(&str, Vec<(&str, &str)>)> = Vec::new();
        let mut add2 = base.to_vec();
        add2.extend([("keyword", "crypto"), ("keyword", "nft")]);
        steps.push(("add 2", add2.clone()));
        steps.push(("unmute first", add2[1..].to_vec()));
        steps.push(("unmute all", Vec::new()));
        steps.push(("re-add", vec![("domain", "example.org")]));
        steps.push(("unmute all again", Vec::new()));
        steps.push(("re-add 2", vec![("keyword", "rust"), ("keyword", "go")]));
        let mut text = existing.to_owned();
        assert_lifecycle_step("start", &text, comments);
        for (step, want) in steps {
            let (next, _) = export_config_text(&text, &[], &rec(&want)).unwrap();
            let cfg = assert_lifecycle_step(step, &next, comments);
            let got: Vec<(&str, &str)> = cfg
                .mute
                .iter()
                .map(|m| (m.kind.as_str(), m.value.as_str()))
                .collect();
            assert_eq!(got, want, "{step}:\n{next}");
            let (again, changes) = export_config_text(&next, &[], &rec(&want)).unwrap();
            assert!(
                changes.is_empty(),
                "{step}: second export changed {changes:?}"
            );
            assert_eq!(again, next, "{step}: second export not idempotent");
            if want.is_empty() {
                assert!(next.contains("mute = []"), "{step}:\n{next}");
                // P-27: removing every rule restores a `mute = []` file byte for byte when
                // `mute` is the last plain key (as in the seeded feeds.toml); otherwise the
                // array of tables keeps its new place after the plain keys.
                if existing.contains("mute = []\n\n[") {
                    assert_eq!(next, existing, "{step}: not restored byte for byte");
                }
            }
            text = next;
        }
    }

    /// R3-1: the comment above `mute = []` (moved onto the first `[[mute]]` on add) survives
    /// unmuting the first rule, unmuting every rule and re-adding, never duplicated.
    #[test]
    fn mute_comment_survives_remove_first_remove_all_and_re_add() {
        let existing = "interests = [\"ai\"]\n# my mute rules\n# keep this block\nmute = []\n# trailing note\nreleases = []\n";
        mute_lifecycle(
            existing,
            &["# my mute rules", "# keep this block", "# trailing note"],
            &[],
        );
    }

    /// P-27: the seeded layout (comment right under the previous key, `mute = []` last before
    /// the tables) is restored byte for byte.
    #[test]
    fn p27_seed_layout_is_restored_byte_for_byte() {
        let existing = "interests = [\"ai\"]\n# Mute rules, e.g.:\n# [[mute]]\nmute = []\n\n[refresh]\nrss_minutes = 60\n";
        mute_lifecycle(existing, &["# Mute rules, e.g.:", "# [[mute]]"], &[]);
    }

    /// P-27: the same lifecycle with a blank line above the comment keeps exactly that one.
    #[test]
    fn p27_blank_line_above_mute_comment_is_kept_not_doubled() {
        let existing =
            "interests = [\"ai\"]\n\n# my mute rules\nmute = []\n\n[refresh]\nrss_minutes = 60\n";
        mute_lifecycle(existing, &["# my mute rules"], &[]);
    }

    /// R3-1: a section comment above a hand-written first `[[mute]]` is not lost when that rule
    /// is unmuted.
    #[test]
    fn section_comment_above_hand_written_first_mute_survives_lifecycle() {
        let existing = "interests = [\"ai\"]\n\n# section: noise I never want\n[[mute]]\nkind = \"keyword\"\nvalue = \"spam\"\n";
        // Start from the hand-written rule; the lifecycle's first step unmutes it (it is not in
        // the wanted set), so its section comment must move to the next table.
        mute_lifecycle(existing, &["# section: noise I never want"], &[]);
    }

    /// R3-1: the same lifecycle for `[[custom]]` via OPML import and `remove_from_config`.
    #[test]
    fn custom_comment_survives_import_remove_first_remove_all_and_re_import() {
        use crate::opml::remove_from_config;
        let existing = "# my feeds, keep me\ncustom = []\n# after\nreleases = []\n";
        let comments = ["# my feeds, keep me", "# after"];
        let urls = |t: &str| -> Vec<String> {
            assert_lifecycle_step("custom", t, &comments)
                .custom
                .iter()
                .map(|c| c.url.clone())
                .collect()
        };
        let a = "https://a.invalid/feed.xml";
        let b = "https://b.invalid/feed.xml";
        let c = "https://c.invalid/feed.xml";
        let (t, _) = import_into_config(existing, &[outline("A", a), outline("B", b)]).unwrap();
        assert_eq!(urls(&t), [a, b]);
        assert!(
            t.contains("# my feeds, keep me\n[[custom]]\nname = \"A\""),
            "{t}"
        );
        let (t, removed) = remove_from_config(&t, &[a]).unwrap();
        assert_eq!(removed.len(), 1);
        assert_eq!(urls(&t), [b]);
        assert!(
            t.contains("# my feeds, keep me\n[[custom]]\nname = \"B\""),
            "{t}"
        );
        let (t, _) = remove_from_config(&t, &[b]).unwrap();
        assert_eq!(urls(&t), Vec::<String>::new());
        assert!(t.contains("# my feeds, keep me\ncustom = []"), "{t}");
        let (t, _) = import_into_config(&t, &[outline("C", c)]).unwrap();
        assert_eq!(urls(&t), [c]);
        assert!(
            t.contains("# my feeds, keep me\n[[custom]]\nname = \"C\""),
            "{t}"
        );
        // Export-config twice on the result: no change, comments once.
        let (e1, ch) = export_config_text(&t, &[], &[]).unwrap();
        assert!(ch.is_empty() && e1 == t, "{ch:?}\n{e1}");
        let (again, removed) = remove_from_config(&t, &[a]).unwrap();
        assert!(removed.is_empty());
        assert_eq!(again, t);
    }

    /// R3-2: a file that omits `oss_news` keeps polling the defaults; export must not copy them
    /// into `[[custom]]` nor add an empty `[github_trending]`.
    #[test]
    fn export_treats_implicit_default_feeds_as_configured() {
        let existing = "interests = [\"rust\"]\naggregators = [\"hn:top\"]\n";
        let cfg = FeedsConfig::parse_toml(existing, "feeds.toml").unwrap();
        let specs = source_specs(&cfg).unwrap();
        let mut store = muster_store::Store::open_in_memory().unwrap();
        sync_config(store.connection_mut(), &cfg, Timestamp::UNIX_EPOCH).unwrap();
        let sources = FeedsRepo::list_sources(store.connection()).unwrap();
        assert!(sources.len() >= specs.len() - 1, "{sources:?}");
        let (text, changes) = export_config_text(existing, &sources, &[]).unwrap();
        assert!(changes.is_empty(), "{changes:?}");
        assert_eq!(text, existing);

        // Disabling one implicit default writes the effective list out as [[oss_news]].
        let mut sources = sources;
        let lwn = sources
            .iter_mut()
            .find(|s| s.url == "https://lwn.net/headlines/rss")
            .unwrap();
        lwn.enabled = false;
        let (text, changes) = export_config_text(existing, &sources, &[]).unwrap();
        assert_eq!(changes, ["oss_news: LWN Headlines enabled = false"]);
        assert!(
            !text.contains("[[custom]]") && !text.contains("[github_trending]"),
            "{text}"
        );
        let out = FeedsConfig::parse_toml(&text, "feeds.toml").unwrap();
        assert_eq!(out.oss_news.len(), cfg.oss_news.len());
        let flags: Vec<bool> = out.oss_news.iter().map(|f| f.enabled).collect();
        assert_eq!(flags.iter().filter(|e| !**e).count(), 1);
        let (again, ch) = export_config_text(&text, &sources, &[]).unwrap();
        assert!(ch.is_empty() && again == text, "{ch:?}");
    }
}
