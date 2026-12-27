//! Format-preserving `toml_edit` write-back for `home.toml` (Layout Editor, layout presets) and
//! `config.toml` (Settings), with atomic temp-file + rename writes (SPEC §7.1, §11 #17, §12.1).
//!
//! Only the keys being changed are touched: user comments, key order, and unknown keys survive.

use std::io::Write as _;
use std::path::Path;

use muster_core::HomeConfig;
use muster_core::config::WidgetConfig;
use toml_edit::{ArrayOfTables, DocumentMut, Item, Table, Value, value};

/// A widget in the Layout Editor, remembering which `[[page.widget]]` table it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditedWidget {
    pub config: WidgetConfig,
    /// Index in the page's widget array when the editor opened (`None` = newly added).
    pub orig_index: Option<usize>,
}

/// Header written when `home.toml` is created from scratch.
pub const HOME_HEADER: &str = "# Muster Home dashboard layout (SPEC §7.1).\n\
# Pages: [[page]]; widgets: [[page.widget]] with type, col, row, w, h on a 12-column grid.\n\
# Edit by hand or with the layout editor on Home; comments and unknown keys are preserved.\n\n";

/// Render a whole [`HomeConfig`] as TOML (used when no `home.toml` exists yet).
pub fn render_home(home: &HomeConfig) -> Result<String, String> {
    toml::to_string(home)
        .map(|body| format!("{HOME_HEADER}{body}"))
        .map_err(|e| format!("cannot serialize home layout: {e}"))
}

/// Write `content` to `path` atomically (temp file in the same directory, then rename).
///
/// A symlinked file (dotfiles setups) is written through to its target, so the link survives,
/// and an existing file keeps its permission bits instead of the temp file's 0600.
pub fn atomic_write(path: &Path, content: &str) -> Result<(), String> {
    let resolved;
    let path = if std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
        resolved = std::fs::canonicalize(path)
            .map_err(|e| format!("cannot resolve {}: {e}", path.display()))?;
        resolved.as_path()
    } else {
        path
    };
    let original_perms = std::fs::metadata(path).ok().map(|m| m.permissions());
    let dir = path
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir)
        .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    tmp.write_all(content.as_bytes())
        .and_then(|()| tmp.flush())
        .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    if let Some(perms) = original_perms {
        tmp.as_file()
            .set_permissions(perms)
            .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    }
    tmp.persist(path)
        .map_err(|e| format!("cannot write {}: {}", path.display(), e.error))?;
    Ok(())
}

/// Set an integer while keeping the existing value's surrounding comments / whitespace.
fn set_int(table: &mut dyn toml_edit::TableLike, key: &str, v: u16) {
    let new = Value::from(i64::from(v));
    match table.get_mut(key).and_then(Item::as_value_mut) {
        Some(existing) => {
            if existing.as_integer() == Some(i64::from(v)) {
                return;
            }
            let decor = existing.decor().clone();
            *existing = new;
            *existing.decor_mut() = decor;
        }
        None => {
            table.insert(key, Item::Value(new));
        }
    }
}

fn new_widget_table(w: &WidgetConfig) -> Table {
    let mut t = Table::new();
    t["type"] = value(w.kind.clone());
    if let Some(title) = &w.title {
        t["title"] = value(title.clone());
    }
    if let Some(view) = &w.view {
        t["view"] = value(view.clone());
    }
    t["col"] = value(i64::from(w.col));
    t["row"] = value(i64::from(w.row));
    t["w"] = value(i64::from(w.w));
    t["h"] = value(i64::from(w.h));
    t
}

/// Give a new `[[page.widget]]` table the layout of its previous sibling: the same header
/// prefix (blank line and indentation, comments excluded) and the same key indentation.
fn indent_like(table: &mut Table, sibling: &Table) {
    let indent_of = |raw: Option<&str>| -> String {
        let raw = raw.unwrap_or_default();
        let last = raw.rsplit('\n').next().unwrap_or_default();
        last.chars()
            .take_while(|c| *c == ' ' || *c == '\t')
            .collect()
    };
    let header = sibling
        .decor()
        .prefix()
        .and_then(toml_edit::RawString::as_str);
    let blank = if header.is_some_and(|h| h.starts_with('\n')) {
        "\n"
    } else {
        ""
    };
    table
        .decor_mut()
        .set_prefix(format!("{blank}{}", indent_of(header)));
    let key_indent = sibling
        .iter()
        .next()
        .and_then(|(k, _)| sibling.key(k))
        .map(|k| {
            indent_of(
                k.leaf_decor()
                    .prefix()
                    .and_then(toml_edit::RawString::as_str),
            )
        })
        .unwrap_or_default();
    if key_indent.is_empty() {
        return;
    }
    let keys: Vec<String> = table.iter().map(|(k, _)| k.to_owned()).collect();
    for key in keys {
        if let Some(mut k) = table.key_mut(&key) {
            k.leaf_decor_mut().set_prefix(key_indent.clone());
        }
    }
}

fn widget_array(page: &mut Table) -> Result<&mut ArrayOfTables, String> {
    let replace = match page.get("widget") {
        None => true,
        Some(Item::ArrayOfTables(_)) => false,
        Some(Item::Value(Value::Array(a))) if a.is_empty() => true,
        Some(_) => {
            return Err(
                "page widgets must be [[page.widget]] tables to be edited in-app".to_owned(),
            );
        }
    };
    if replace {
        page.insert("widget", Item::ArrayOfTables(ArrayOfTables::new()));
    }
    page.get_mut("widget")
        .and_then(Item::as_array_of_tables_mut)
        .ok_or_else(|| "cannot edit page widgets".to_owned())
}

/// Apply the Layout Editor result for page `page_idx` to `home.toml` text.
///
/// `expected_count` is the page's widget count when the editor opened; if the file changed in
/// the meantime the edit is refused instead of clobbering it.
pub fn edit_home_page(
    text: &str,
    page_idx: usize,
    expected_count: usize,
    widgets: &[EditedWidget],
) -> Result<String, String> {
    let mut doc: DocumentMut = text
        .parse()
        .map_err(|e| format!("home.toml is not valid TOML: {e}"))?;
    let pages = doc
        .get_mut("page")
        .and_then(Item::as_array_of_tables_mut)
        .ok_or_else(|| "home.toml has no [[page]] tables".to_owned())?;
    let page = pages
        .get_mut(page_idx)
        .ok_or_else(|| format!("home.toml has no page #{}", page_idx + 1))?;
    let aot = widget_array(page)?;
    if aot.len() != expected_count {
        return Err("home.toml changed on disk while editing; layout not saved".to_owned());
    }

    // Remove deleted widgets (highest index first so indices stay valid).
    let kept: std::collections::HashSet<usize> =
        widgets.iter().filter_map(|w| w.orig_index).collect();
    for idx in (0..expected_count).rev() {
        if !kept.contains(&idx) {
            aot.remove(idx);
        }
    }
    // Map original index -> new position after removals.
    let mut remap = vec![None; expected_count];
    let mut pos = 0;
    for (idx, slot) in remap.iter_mut().enumerate() {
        if kept.contains(&idx) {
            *slot = Some(pos);
            pos += 1;
        }
    }
    for w in widgets {
        match w.orig_index.and_then(|i| remap.get(i).copied().flatten()) {
            Some(i) => {
                if let Some(t) = aot.get_mut(i) {
                    set_int(t, "col", w.config.col);
                    set_int(t, "row", w.config.row);
                    set_int(t, "w", w.config.w);
                    set_int(t, "h", w.config.h);
                }
            }
            None => {
                let mut table = new_widget_table(&w.config);
                if let Some(sibling) = aot.iter().last() {
                    indent_like(&mut table, sibling);
                }
                aot.push(table);
            }
        }
    }
    Ok(doc.to_string())
}

/// Replace every `[[page]]` with `preset` while keeping top-level comments and other keys.
pub fn replace_pages(text: &str, preset: &HomeConfig) -> Result<String, String> {
    let mut doc: DocumentMut = text
        .parse()
        .map_err(|e| format!("home.toml is not valid TOML: {e}"))?;
    let rendered: DocumentMut = toml::to_string(preset)
        .map_err(|e| e.to_string())?
        .parse()
        .map_err(|e| format!("cannot render preset: {e}"))?;
    // A file's leading comment block is stored as the first `[[page]]` header's prefix.
    let old_prefix = doc
        .get("page")
        .and_then(Item::as_array_of_tables)
        .and_then(|a| a.get(0))
        .and_then(|t| t.decor().prefix())
        .cloned();
    let mut pages = rendered
        .get("page")
        .cloned()
        .unwrap_or(Item::ArrayOfTables(ArrayOfTables::new()));
    if let (Some(prefix), Item::ArrayOfTables(aot)) = (old_prefix, &mut pages)
        && let Some(first) = aot.get_mut(0)
    {
        first.decor_mut().set_prefix(prefix);
    }
    doc.insert("page", pages);
    Ok(doc.to_string())
}

/// Set `[table] key = value` in `config.toml` text, creating the table if needed.
pub fn set_config_value(text: &str, path: &[&str], new: Value) -> Result<String, String> {
    let (key, tables) = path
        .split_last()
        .ok_or_else(|| "empty config key".to_owned())?;
    let mut doc: DocumentMut = text
        .parse()
        .map_err(|e| format!("config.toml is not valid TOML: {e}"))?;
    let mut table: &mut dyn toml_edit::TableLike = doc.as_table_mut();
    for name in tables {
        if !table.contains_key(name) {
            let mut t = Table::new();
            t.set_implicit(false);
            table.insert(name, Item::Table(t));
        }
        table = table
            .get_mut(name)
            .and_then(Item::as_table_like_mut)
            .ok_or_else(|| format!("`{name}` in config.toml is not a table"))?;
    }
    match table.get_mut(key).and_then(Item::as_value_mut) {
        Some(existing) => {
            let decor = existing.decor().clone();
            *existing = new;
            *existing.decor_mut() = decor;
        }
        None => {
            table.insert(key, Item::Value(new));
        }
    }
    Ok(doc.to_string())
}

/// Read `path` (missing ⇒ empty string), apply `edit`, and write atomically.
pub fn update_file<F>(path: &Path, edit: F) -> Result<(), String>
where
    F: FnOnce(&str) -> Result<String, String>,
{
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
    };
    let next = edit(&text)?;
    if next == text {
        return Ok(());
    }
    atomic_write(path, &next)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The header outlives any `keys.toml` remap, so it names the editor, not a key.
    #[test]
    fn new_home_file_header_names_no_key() {
        let text = render_home(&HomeConfig::default()).unwrap();
        let header: Vec<&str> = text.lines().take_while(|l| l.starts_with('#')).collect();
        assert_eq!(header.len(), 3, "{text}");
        assert!(header[2].contains("layout editor on Home"), "{header:?}");
        assert!(!header.join("\n").contains("press"), "{header:?}");
    }

    /// A widget added by the editor copies the indentation of the sibling
    /// `[[page.widget]]` tables (header and keys) in a hand-written, indented `home.toml`.
    #[test]
    fn p23_added_widget_table_copies_sibling_indentation() {
        let text = "[[page]]\nname = \"Home\"\n\n  [[page.widget]]\n  type = \"agenda\"\n  col = 0\n  row = 0\n  w = 4\n  h = 4\n";
        let widgets = vec![
            EditedWidget {
                config: WidgetConfig::new("agenda", 0, 0, 4, 4),
                orig_index: Some(0),
            },
            EditedWidget {
                config: WidgetConfig::new("clock", 4, 0, 4, 2),
                orig_index: None,
            },
        ];
        let out = edit_home_page(text, 0, 1, &widgets).unwrap();
        assert!(
            out.ends_with(
                "\n\n  [[page.widget]]\n  type = \"clock\"\n  col = 4\n  row = 0\n  w = 4\n  h = 2\n"
            ),
            "{out}"
        );
        assert!(out.starts_with(text), "existing table untouched:\n{out}");
        // A flush-left file stays flush-left.
        let flat = text.replace("  ", "");
        let out = edit_home_page(&flat, 0, 1, &widgets).unwrap();
        assert!(
            out.contains("\n[[page.widget]]\ntype = \"clock\"\n"),
            "{out}"
        );
    }

    const HOME: &str = r#"# My dashboard — keep this comment
[[page]]
name = "Work" # page comment
context = "acme"

  # The brief sits top-left
  [[page.widget]]
  type = "brief"
  col = 0 # column comment
  row = 0
  w = 8
  h = 4
  mood = "calm" # unknown key survives

  [[page.widget]]
  type = "agenda"
  col = 8
  row = 0
  w = 4
  h = 8

[[page]]
name = "News"
"#;

    fn w(kind: &str, col: u16, row: u16, ww: u16, h: u16, orig: Option<usize>) -> EditedWidget {
        EditedWidget {
            config: WidgetConfig::new(kind, col, row, ww, h),
            orig_index: orig,
        }
    }

    #[test]
    fn move_resize_preserves_comments_and_unknown_keys() {
        let out = edit_home_page(
            HOME,
            0,
            2,
            &[
                w("brief", 1, 0, 7, 4, Some(0)),
                w("agenda", 8, 0, 4, 9, Some(1)),
            ],
        )
        .unwrap();
        assert!(out.contains("# My dashboard — keep this comment"));
        assert!(out.contains("# page comment"));
        assert!(out.contains("# The brief sits top-left"));
        assert!(out.contains("col = 1 # column comment"));
        assert!(out.contains("mood = \"calm\" # unknown key survives"));
        assert!(out.contains("h = 9"));
        let parsed = HomeConfig::parse_toml(&out, "home.toml").unwrap();
        assert_eq!(parsed.page[0].widget[0].w, 7);
        assert_eq!(parsed.page[0].context.as_deref(), Some("acme"));
    }

    #[test]
    fn add_and_remove_widgets() {
        let out = edit_home_page(
            HOME,
            0,
            2,
            &[
                w("agenda", 8, 0, 4, 8, Some(1)),
                w("clock", 0, 0, 4, 4, None),
            ],
        )
        .unwrap();
        let parsed = HomeConfig::parse_toml(&out, "home.toml").unwrap();
        let kinds: Vec<&str> = parsed.page[0]
            .widget
            .iter()
            .map(|w| w.kind.as_str())
            .collect();
        assert_eq!(kinds, vec!["agenda", "clock"]);
        assert!(!out.contains("mood"), "removed widget's keys go with it");
        assert!(out.contains("# My dashboard — keep this comment"));
        assert_eq!(parsed.page[1].name, "News");
    }

    #[test]
    fn adding_to_page_without_widgets_creates_tables() {
        let out = edit_home_page(HOME, 1, 0, &[w("tip", 0, 0, 6, 3, None)]).unwrap();
        let parsed = HomeConfig::parse_toml(&out, "home.toml").unwrap();
        assert_eq!(parsed.page[1].widget[0].kind, "tip");
    }

    #[test]
    fn concurrent_change_is_refused() {
        let err = edit_home_page(HOME, 0, 3, &[]).unwrap_err();
        assert!(err.contains("changed on disk"));
    }

    #[test]
    fn config_value_update_keeps_comments_and_creates_tables() {
        let text = "# top comment\n[ui]\npreset = \"rail\" # chosen preset\ntheme = \"dusk\"\n\n[ai]\nenabled = false\n";
        let out = set_config_value(text, &["ui", "preset"], Value::from("bento")).unwrap();
        assert!(out.contains("# top comment"));
        assert!(out.contains("preset = \"bento\" # chosen preset"));
        assert!(out.contains("[ai]\nenabled = false"));
        let out2 = set_config_value("", &["ui", "animations"], Value::from(false)).unwrap();
        assert_eq!(out2.trim(), "[ui]\nanimations = false");
        let cfg = muster_core::Config::parse_toml(&out, "config.toml").unwrap();
        assert_eq!(cfg.ui.preset, muster_core::config::UiPreset::Bento);
    }

    #[test]
    fn default_home_renders_and_round_trips() {
        let text = render_home(&HomeConfig::default()).unwrap();
        let parsed = HomeConfig::parse_toml(&text, "home.toml").unwrap();
        assert_eq!(parsed, HomeConfig::default());
    }

    #[test]
    fn replace_pages_keeps_header_comment() {
        let preset = HomeConfig {
            page: vec![muster_core::config::HomePageConfig {
                name: "Focus".into(),
                context: None,
                widget: vec![WidgetConfig::new("focus", 0, 0, 12, 4)],
            }],
        };
        let out = replace_pages(HOME, &preset).unwrap();
        assert!(out.contains("# My dashboard — keep this comment"));
        let parsed = HomeConfig::parse_toml(&out, "home.toml").unwrap();
        assert_eq!(parsed, preset);
    }

    #[test]
    fn atomic_write_replaces_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub/config.toml");
        atomic_write(&path, "a = 1\n").unwrap();
        update_file(&path, |t| set_config_value(t, &["a"], Value::from(2))).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "a = 2\n");
    }

    #[cfg(unix)]
    #[test]
    fn atomic_write_keeps_mode_and_symlink() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("dotfiles/config.toml");
        std::fs::create_dir_all(real.parent().unwrap()).unwrap();
        std::fs::write(&real, "a = 1\n").unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o644)).unwrap();
        let link = dir.path().join("config.toml");
        std::os::unix::fs::symlink(&real, &link).unwrap();

        update_file(&link, |t| set_config_value(t, &["a"], Value::from(2))).unwrap();

        assert!(
            std::fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink(),
            "link survives"
        );
        assert_eq!(std::fs::read_to_string(&real).unwrap(), "a = 2\n");
        let mode = std::fs::metadata(&real).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o644, "mode preserved");
    }
}
