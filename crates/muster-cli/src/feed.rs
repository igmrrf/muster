//! `muster feed`: cached headlines, refresh, sources, `feeds.toml` sync/export, OPML, mutes
//! (SPEC §7.3, §14).
//!
//! Everything except `feed refresh` is local: SQLite on the main thread, no network, no async
//! runtime. `feed refresh` calls `muster_feeds::refresh_blocking`, which owns the only runtime.

use std::fs;
use std::path::Path;

use jiff::Timestamp;
use muster_core::{FeedsConfig, MusterPaths};
use muster_feeds::{
    FeedError, FeedItemView, FeedQuery, FeedSort, MuteKind, MuteRule, RefreshMode, RefreshOptions,
    RefreshReport, SourceStatus, config_outlines, export_config, import_into_config, list_feed,
    parse_opml, refresh_blocking, render_opml, resolve_source_filter, sync_config,
    write_atomic_with_backup,
};
use muster_store::{FeedSource, FeedsRepo, Store};
use serde_json::{Value, json};

use crate::error::CliError;
use crate::output::Output;
use crate::{FeedAction, FeedSortArg, MuteKindArg};

/// Parsed `muster feed` arguments.
#[derive(Debug)]
pub struct FeedArgs {
    pub source: Option<String>,
    pub sort: Option<FeedSortArg>,
    pub limit: usize,
    pub all: bool,
    pub action: Option<FeedAction>,
}

impl From<FeedError> for CliError {
    fn from(err: FeedError) -> Self {
        match err {
            FeedError::Store(e) => e.into(),
            FeedError::Io(e) => e.into(),
            e @ (FeedError::Config(_) | FeedError::Opml(_) | FeedError::InvalidUrl(_)) => {
                Self::user(e.to_string())
            }
            e if e.is_network() => Self::sync(e.to_string()),
            e => Self::internal(e.to_string()),
        }
    }
}

/// Dispatch `muster feed ...`.
pub fn run(
    paths: &MusterPaths,
    store: &mut Store,
    cfg: &FeedsConfig,
    args: FeedArgs,
) -> Result<Output, CliError> {
    let now = Timestamp::now();
    match args.action {
        None => list(
            store,
            cfg,
            args.source.as_deref(),
            args.sort,
            args.limit,
            args.all,
            now,
        ),
        Some(FeedAction::Refresh { source, due }) => {
            refresh(store, cfg, source.as_deref(), due, now)
        }
        Some(FeedAction::Sources) => sources(store, cfg, now),
        Some(FeedAction::SyncConfig) => sync(store, cfg, now),
        Some(FeedAction::ExportConfig { dry_run }) => {
            export_cfg(store, &paths.feeds_file(), dry_run)
        }
        Some(FeedAction::Import { file }) => import(store, &paths.feeds_file(), &file, now),
        Some(FeedAction::Export { file }) => export_opml(cfg, file.as_deref()),
        Some(FeedAction::Mute { kind, value }) => mute(store, kind, &value, true, now),
        Some(FeedAction::Unmute { kind, value }) => mute(store, kind, &value, false, now),
    }
}

/// Populate SQLite from `feeds.toml` the first time feeds are used.
fn ensure_synced(
    store: &mut Store,
    cfg: &FeedsConfig,
    now: Timestamp,
) -> Result<Vec<FeedSource>, CliError> {
    let mut sources = FeedsRepo::list_sources(store.connection())?;
    if sources.is_empty() {
        sync_config(store.connection_mut(), cfg, now)?;
        sources = FeedsRepo::list_sources(store.connection())?;
    }
    Ok(sources)
}

fn select_sources(sources: &[FeedSource], needle: &str) -> Result<Vec<String>, CliError> {
    match resolve_source_filter(sources, needle) {
        Ok(found) => Ok(found.into_iter().map(|s| s.id.clone()).collect()),
        Err(suggestion) => {
            let hint = suggestion.map_or_else(
                || "run `muster feed sources` to list sources".to_owned(),
                |s| format!("did you mean `{s}`? (see `muster feed sources`)"),
            );
            Err(CliError::not_found(format!("feed source `{needle}` not found")).with_hint(hint))
        }
    }
}

fn ago(now: Timestamp, then: Timestamp) -> String {
    let secs = now.duration_since(then).as_secs().max(0);
    match secs {
        s if s < 60 => "just now".to_owned(),
        s if s < 3600 => format!("{}m ago", s / 60),
        s if s < 86_400 => format!("{}h ago", s / 3600),
        s => format!("{}d ago", s / 86_400),
    }
}

fn item_json(v: &FeedItemView) -> Value {
    json!({
        "id": v.item.id,
        "title": v.item.title,
        "url": v.item.canonical_url,
        "domain": v.domain,
        "author": v.item.author,
        "published_at": v.item.published_at.map(|t| t.to_string()),
        "fetched_at": v.item.fetched_at.to_string(),
        "tags": v.item.tags,
        "summary": v.item.summary,
        "read": v.item.read,
        "saved": v.item.saved,
        "interest": !v.interests.is_empty(),
        "interests": v.interests,
        "muted": v.muted_by.is_some(),
        "muted_by": v.muted_by.as_ref().map(|r| json!({"kind": r.kind.as_str(), "value": r.pattern})),
        "rank": (v.rank * 1000.0).round() / 1000.0,
        "badges": v.badge_line(),
        "sources": v.badges.iter().map(|b| json!({
            "key": b.source_key,
            "name": b.source_name,
            "label": b.label,
            "score": b.score,
            "comments_count": b.comments_count,
            "discussion_url": b.discussion_url,
            "external_id": b.external_id,
        })).collect::<Vec<_>>(),
    })
}

/// `muster feed [SOURCE]`: cached items, no network.
fn list(
    store: &mut Store,
    cfg: &FeedsConfig,
    source: Option<&str>,
    sort: Option<FeedSortArg>,
    limit: usize,
    all: bool,
    now: Timestamp,
) -> Result<Output, CliError> {
    let sources = ensure_synced(store, cfg, now)?;
    let source_ids = source.map(|s| select_sources(&sources, s)).transpose()?;
    let sort = match sort {
        Some(FeedSortArg::Ranked) => FeedSort::Ranked,
        Some(FeedSortArg::Newest) => FeedSort::Newest,
        None if source_ids.is_some() => FeedSort::Newest,
        None => FeedSort::Ranked,
    };
    let query = FeedQuery {
        source_ids,
        sort,
        include_muted: all,
        limit: None,
    };
    let mut views = list_feed(store.connection(), cfg, &query, now)?;
    let total = views.len();
    views.truncate(limit);
    let json = Value::Array(views.iter().map(item_json).collect());
    if views.is_empty() {
        let msg = if source.is_some() {
            "No cached items for this source. Run `muster feed refresh` to fetch.".to_owned()
        } else {
            "No cached feed items yet. Run `muster feed refresh` to fetch.".to_owned()
        };
        return Ok(Output::new(msg, json));
    }
    let sort_name = match sort {
        FeedSort::Ranked => "ranked",
        FeedSort::Newest => "newest",
    };
    let mut lines = vec![format!(
        "{} · {sort_name} · {} of {total} items",
        source.unwrap_or("Feed"),
        views.len()
    )];
    for (i, v) in views.iter().enumerate() {
        let mut title = String::new();
        if v.item.saved {
            title.push_str("[saved] ");
        }
        if let Some(rule) = &v.muted_by {
            title.push_str(&format!("[muted: {rule}] "));
        }
        title.push_str(&v.item.title);
        if !v.interests.is_empty() {
            title.push_str(&format!("  ★ {}", v.interests.join(", ")));
        }
        lines.push(format!("{:>3}. {title}", i + 1));
        let mut meta = Vec::new();
        if let Some(d) = &v.domain {
            meta.push(d.clone());
        }
        meta.push(v.badge_line());
        meta.push(ago(now, v.when()));
        lines.push(format!("     {}", meta.join(" · ")));
    }
    Ok(Output::new(lines.join("\n"), json))
}

fn status_json(status: &SourceStatus) -> Value {
    match status {
        SourceStatus::Updated {
            inserted,
            merged,
            updated,
            skipped,
            note,
        } => {
            json!({"status": "updated", "new": inserted, "merged": merged, "updated": updated, "skipped_items": skipped, "note": note})
        }
        SourceStatus::NotModified => json!({"status": "not_modified"}),
        SourceStatus::Failed { error, network } => {
            json!({"status": "failed", "error": error, "network": network})
        }
        SourceStatus::Skipped { reason } => json!({"status": "skipped", "reason": reason}),
    }
}

fn status_text(status: &SourceStatus) -> String {
    match status {
        SourceStatus::Updated {
            inserted,
            merged,
            updated,
            skipped,
            note,
        } => {
            let mut s = format!("updated: {inserted} new, {merged} merged, {updated} refreshed");
            if *skipped > 0 {
                s.push_str(&format!(", {skipped} skipped"));
            }
            if let Some(n) = note {
                s.push_str(&format!(" ({n})"));
            }
            s
        }
        SourceStatus::NotModified => "not modified (304)".to_owned(),
        SourceStatus::Failed { error, .. } => format!("FAILED: {error} (cached items kept)"),
        SourceStatus::Skipped { reason } => format!("skipped: {reason}"),
    }
}

fn report_output(report: &RefreshReport) -> Output {
    let width = report
        .sources
        .iter()
        .map(|s| s.key.len())
        .max()
        .unwrap_or(0)
        .min(48);
    let mut lines: Vec<String> = report
        .sources
        .iter()
        .map(|s| format!("{:<width$}  {}", s.key, status_text(&s.status)))
        .collect();
    lines.push(format!(
        "{} polled, {} failed, {} pruned by retention",
        report.attempted(),
        report.failed(),
        report.pruned
    ));
    let json = json!({
        "sources": report.sources.iter().map(|s| {
            let mut v = status_json(&s.status);
            v["key"] = json!(s.key);
            v["name"] = json!(s.name);
            v
        }).collect::<Vec<_>>(),
        "polled": report.attempted(),
        "failed": report.failed(),
        "pruned": report.pruned,
    });
    Output::new(lines.join("\n"), json)
}

/// `muster feed refresh [SOURCE] [--due]`.
fn refresh(
    store: &mut Store,
    cfg: &FeedsConfig,
    source: Option<&str>,
    due: bool,
    now: Timestamp,
) -> Result<Output, CliError> {
    let sources = ensure_synced(store, cfg, now)?;
    let source_ids = source.map(|s| select_sources(&sources, s)).transpose()?;
    let opts = RefreshOptions {
        mode: if due {
            RefreshMode::Due
        } else {
            RefreshMode::Manual
        },
        source_ids,
        now: Some(now),
        ..RefreshOptions::default()
    };
    let report = refresh_blocking(store.connection_mut(), cfg, &opts)?;
    let out = report_output(&report);
    if report.attempted() > 0 && report.failed() == report.attempted() {
        let first = report
            .sources
            .iter()
            .find_map(|s| match &s.status {
                SourceStatus::Failed { error, .. } => Some(format!("{}: {error}", s.key)),
                _ => None,
            })
            .unwrap_or_default();
        return Err(CliError::sync(format!(
            "all {} polled feed sources failed (first: {first}); cached items were kept",
            report.attempted()
        ))
        .with_hint("check your network, or `muster feed sources` for per-source errors"));
    }
    Ok(out)
}

/// `muster feed sources`.
fn sources(store: &mut Store, cfg: &FeedsConfig, now: Timestamp) -> Result<Output, CliError> {
    let sources = ensure_synced(store, cfg, now)?;
    let mutes = muster_feeds::MuteSet::from_records(&FeedsRepo::list_mutes(store.connection())?);
    let mut lines = Vec::new();
    let mut arr = Vec::new();
    for s in &sources {
        let muted = mutes
            .source_rule(&s.key, &s.fetcher, &s.name)
            .map(ToString::to_string);
        let state = if !s.in_config {
            "removed (kept for saved items)".to_owned()
        } else if !s.enabled {
            "disabled".to_owned()
        } else if let Some(m) = &muted {
            format!("muted ({m})")
        } else {
            "enabled".to_owned()
        };
        let fetched = s.last_fetched_at.map_or_else(
            || "never fetched".to_owned(),
            |t| format!("fetched {}", ago(now, t)),
        );
        let mut line = format!("{:<40} {:<22} {state}, {fetched}", s.key, s.name);
        if let Some(err) = &s.last_error {
            line.push_str(&format!(", last error: {err}"));
        }
        lines.push(line);
        arr.push(json!({
            "key": s.key, "name": s.name, "fetcher": s.fetcher, "url": s.url,
            "enabled": s.enabled, "in_config": s.in_config, "muted": muted,
            "last_fetched_at": s.last_fetched_at.map(|t| t.to_string()),
            "last_success_at": s.last_success_at.map(|t| t.to_string()),
            "fail_count": s.fail_count, "last_error": s.last_error,
            "next_attempt_at": s.next_attempt_at.map(|t| t.to_string()),
        }));
    }
    Ok(Output::new(lines.join("\n"), Value::Array(arr)))
}

/// `muster feed sync-config`.
fn sync(store: &mut Store, cfg: &FeedsConfig, now: Timestamp) -> Result<Output, CliError> {
    let r = sync_config(store.connection_mut(), cfg, now)?;
    let s = &r.sources;
    let mut lines = vec![format!(
        "Synced feeds.toml → SQLite: {} added, {} updated, {} removed, {} kept for saved items; mutes +{} −{}",
        s.added.len(),
        s.updated.len(),
        s.removed.len(),
        s.retained.len(),
        r.mutes_added,
        r.mutes_removed
    )];
    for (label, keys) in [("+", &s.added), ("~", &s.updated), ("-", &s.removed)] {
        lines.extend(keys.iter().map(|k| format!("  {label} {k}")));
    }
    Ok(Output::new(
        lines.join("\n"),
        json!({
            "added": s.added, "updated": s.updated, "removed": s.removed, "retained": s.retained,
            "mutes_added": r.mutes_added, "mutes_removed": r.mutes_removed,
        }),
    ))
}

/// `muster feed export-config [--dry-run]`.
fn export_cfg(store: &Store, feeds_file: &Path, dry_run: bool) -> Result<Output, CliError> {
    let r = export_config(store.connection(), feeds_file, dry_run)?;
    let json = json!({
        "path": r.path.display().to_string(),
        "changes": r.changes,
        "written": !dry_run && !r.changes.is_empty(),
        "backup": r.backup.as_ref().map(|b| b.display().to_string()),
        "dry_run": dry_run,
        "content": if dry_run { Some(r.content.clone()) } else { None },
    });
    if dry_run {
        return Ok(Output::new(r.content.trim_end().to_owned(), json));
    }
    let mut lines = if r.changes.is_empty() {
        vec![format!(
            "{} already matches SQLite (no changes)",
            r.path.display()
        )]
    } else {
        vec![format!(
            "Updated {} ({} change(s))",
            r.path.display(),
            r.changes.len()
        )]
    };
    lines.extend(r.changes.iter().map(|c| format!("  {c}")));
    if let Some(b) = &r.backup {
        lines.push(format!("Backup: {}", b.display()));
    }
    Ok(Output::new(lines.join("\n"), json))
}

/// `muster feed import <file.opml>`.
fn import(
    store: &mut Store,
    feeds_file: &Path,
    opml: &Path,
    now: Timestamp,
) -> Result<Output, CliError> {
    let text = fs::read_to_string(opml)
        .map_err(|e| CliError::user(format!("cannot read `{}`: {e}", opml.display())))?;
    let outlines = parse_opml(&text).map_err(|e| {
        CliError::user(format!("`{}`: {e}", opml.display()))
            .with_hint("expected an OPML 2.0 file with <outline xmlUrl=...> entries")
    })?;
    let existing = match fs::read_to_string(feeds_file) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            crate::bootstrap::render_feeds_toml()?
        }
        Err(e) => return Err(e.into()),
    };
    let (content, report) = import_into_config(&existing, &outlines)?;
    let cfg = FeedsConfig::parse_toml(&content, feeds_file.display().to_string())
        .map_err(|e| CliError::user(format!("import would produce an invalid feeds.toml: {e}")))?;
    // Validate and sync the new config BEFORE replacing feeds.toml: if either fails, the file on
    // disk is untouched (no half-applied import that breaks every later `sync-config`).
    let sync = sync_config(store.connection_mut(), &cfg, now).map_err(|e| match e {
        FeedError::Config(msg) => CliError::user(format!(
            "import would produce an invalid feeds.toml: {msg}; {} was not changed",
            feeds_file.display()
        )),
        other => other.into(),
    })?;
    let backup = if content == existing {
        None
    } else {
        write_atomic_with_backup(feeds_file, &content)?
    };
    let mut lines = vec![format!(
        "Imported {} feed(s) into {} ({} already present)",
        report.added.len(),
        feeds_file.display(),
        report.skipped.len()
    )];
    lines.extend(
        report
            .added
            .iter()
            .map(|o| format!("  + {} <{}>", o.title, o.xml_url)),
    );
    lines.extend(
        report
            .skipped
            .iter()
            .map(|o| format!("  = {} <{}>", o.title, o.xml_url)),
    );
    if let Some(b) = &backup {
        lines.push(format!("Backup: {}", b.display()));
    }
    lines.push(format!(
        "Synced to SQLite: {} source(s) added",
        sync.sources.added.len()
    ));
    Ok(Output::new(
        lines.join("\n"),
        json!({
            "added": report.added.iter().map(|o| json!({"title": o.title, "url": o.xml_url})).collect::<Vec<_>>(),
            "skipped": report.skipped.iter().map(|o| json!({"title": o.title, "url": o.xml_url})).collect::<Vec<_>>(),
            "backup": backup.map(|b| b.display().to_string()),
            "sources_added": sync.sources.added,
        }),
    ))
}

/// `muster feed export [FILE]`.
fn export_opml(cfg: &FeedsConfig, file: Option<&Path>) -> Result<Output, CliError> {
    let outlines = config_outlines(cfg);
    let opml = render_opml("Muster feeds", &outlines);
    match file {
        Some(path) => {
            fs::write(path, &opml)?;
            Ok(Output::new(
                format!("Exported {} feed(s) to {}", outlines.len(), path.display()),
                json!({"count": outlines.len(), "path": path.display().to_string()}),
            ))
        }
        None => Ok(Output::new(
            opml.trim_end().to_owned(),
            json!({"count": outlines.len(), "opml": opml}),
        )),
    }
}

/// `muster feed mute|unmute <kind> <value>`.
fn mute(
    store: &mut Store,
    kind: MuteKindArg,
    value: &str,
    add: bool,
    now: Timestamp,
) -> Result<Output, CliError> {
    let kind = match kind {
        MuteKindArg::Source => MuteKind::Source,
        MuteKindArg::Domain => MuteKind::Domain,
        MuteKindArg::Keyword => MuteKind::Keyword,
    };
    let rule = MuteRule::new(kind, value)?;
    let conn = store.connection();
    let changed = if add {
        FeedsRepo::add_mute(conn, kind.as_str(), &rule.pattern, now)?
    } else {
        FeedsRepo::remove_mute(conn, kind.as_str(), &rule.pattern)?
    };
    if !add && !changed {
        return Err(
            CliError::not_found(format!("no mute rule `{rule}`")).with_hint(
                "`muster feed sources` shows muted sources; feeds.toml lists [[mute]] rules",
            ),
        );
    }
    let verb = match (add, changed) {
        (true, true) => "Muted",
        (true, false) => "Already muted",
        (false, _) => "Unmuted",
    };
    Ok(Output::new(
        format!("{verb} {rule}. Run `muster feed export-config` to save it to feeds.toml."),
        json!({"kind": kind.as_str(), "value": rule.pattern, "muted": add, "changed": changed}),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use muster_core::UrgencyConfig;

    /// Local commands (task capture/listing and every feed subcommand except `refresh`) never
    /// start an async runtime: `muster_feeds::refresh_blocking` is the only place that does.
    #[test]
    fn local_commands_start_no_async_runtime() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_str().unwrap();
        let paths = MusterPaths::from_env_vars(
            Some(&format!("{root}/config")),
            Some(&format!("{root}/data")),
            Some(&format!("{root}/state")),
            Some(root),
        )
        .unwrap();
        let mut store = Store::open_in_memory().unwrap();
        let cfg = FeedsConfig::default();
        let urgency = UrgencyConfig::default();
        let before = muster_feeds::runtime_starts();

        crate::tasks::add(
            &mut store,
            "Write the feed docs #docs",
            false,
            false,
            &urgency,
            None,
        )
        .unwrap();
        crate::tasks::ls(&mut store, None, &urgency).unwrap();
        let args = |action| FeedArgs {
            source: None,
            sort: None,
            limit: 10,
            all: false,
            action,
        };
        run(&paths, &mut store, &cfg, args(None)).unwrap();
        run(&paths, &mut store, &cfg, args(Some(FeedAction::Sources))).unwrap();
        run(&paths, &mut store, &cfg, args(Some(FeedAction::SyncConfig))).unwrap();
        run(
            &paths,
            &mut store,
            &cfg,
            args(Some(FeedAction::Export { file: None })),
        )
        .unwrap();
        run(
            &paths,
            &mut store,
            &cfg,
            args(Some(FeedAction::Mute {
                kind: MuteKindArg::Keyword,
                value: "crypto".into(),
            })),
        )
        .unwrap();
        run(
            &paths,
            &mut store,
            &cfg,
            args(Some(FeedAction::ExportConfig { dry_run: true })),
        )
        .unwrap();

        assert_eq!(muster_feeds::runtime_starts(), before);
        assert_eq!(before, 0);
    }

    #[test]
    fn feed_errors_map_to_exit_codes() {
        assert_eq!(CliError::from(FeedError::Opml("x".into())).exit_code(), 1);
        assert_eq!(CliError::from(FeedError::Config("x".into())).exit_code(), 1);
        assert_eq!(
            CliError::from(FeedError::Status {
                status: 503,
                url: "u".into()
            })
            .exit_code(),
            3
        );
        assert_eq!(
            CliError::from(FeedError::Store(muster_store::StoreError::NotFound {
                entity: "feed item",
                id: "x".into()
            }))
            .exit_code(),
            2
        );
    }
}
