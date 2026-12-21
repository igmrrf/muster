//! Mirror of Settings → Workspaces changes into `config.toml` `[workspaces.<slug>]` (SPEC §5.3,
//! §10.2; ticket 12 AC4).
//!
//! SQLite stays the system of record for workspaces. Every time the workspace list in a fresh
//! snapshot differs from the previous one (Settings create / update / delete, `u` undo / redo of
//! those, or another process editing the DB), the differences are written to `config.toml` with
//! `toml_edit`, so comments, key order and keys Muster does not own (`ai_provider`, `color`, ...)
//! survive. The table shape matches what `muster init` / onboarding writes:
//!
//! ```toml
//! [workspaces.acme]
//! kind = "company"         # personal | company | product | client
//! ai = false               # removed when the workspace inherits its kind / parent default
//! parent = "personal"      # parent slug; removed for top-level workspaces
//! work_hours = "09:00-17:30" # Mon-Fri; per-day form "mon 09:00-12:00 13:00-17:00, sat ..."
//! ```
//!
//! The table key is the slug, which is stable across renames; a slug change moves the table.
//!
//! The other direction: `kind`, `ai` and `ai_provider` edited by hand in an existing table are
//! applied to SQLite when a process loads `config.toml` (`muster_store::apply_workspace_config`),
//! so after a Settings change the next pass finds both sides equal and writes nothing. An open
//! TUI applies a hand edit before its next Settings update or AI send (`home::config_watch`), so
//! this mirror never writes a stale value over it. A table key matches its slug ignoring ASCII
//! case, as in that reconcile.
//!
//! Deleting a workspace removes its whole table, but the table exactly as the user had it (keys
//! Muster does not own such as an `ai_provider` privacy pin, comments, key order, position in the
//! file) is kept in a [`DeletedTables`] record. When `u` undo brings the workspace back, that
//! snapshot is put back verbatim, so delete + undo is lossless. Settings persists the record in
//! the state directory so it survives a restart between the delete and the undo.

use std::collections::HashMap;

use muster_core::{WorkHours, Workspace, WorkspaceId, WorkspaceKind};
use serde::{Deserialize, Serialize};
use toml_edit::{DocumentMut, Item, Key, Table, Value};

/// Lowercase config spelling of a workspace kind (same as `muster init`).
#[must_use]
pub const fn kind_name(kind: WorkspaceKind) -> &'static str {
    match kind {
        WorkspaceKind::Personal => "personal",
        WorkspaceKind::Company => "company",
        WorkspaceKind::Product => "product",
        WorkspaceKind::Client => "client",
    }
}

const fn day_name(day: muster_core::Weekday) -> &'static str {
    use muster_core::Weekday as W;
    match day {
        W::Mon => "mon",
        W::Tue => "tue",
        W::Wed => "wed",
        W::Thu => "thu",
        W::Fri => "fri",
        W::Sat => "sat",
        W::Sun => "sun",
    }
}

/// Render explicit work hours as the `work_hours` config string.
///
/// A single identical window on Mon–Fri (what Settings writes) is `"HH:MM-HH:MM"`; anything else
/// lists each day: `"mon 09:00-12:00 13:00-17:00, sat 10:00-14:00"`.
#[must_use]
pub fn work_hours_value(hours: &WorkHours) -> String {
    use muster_core::Weekday as W;
    let fmt = |w: &muster_core::TimeWindow| {
        format!("{}-{}", w.start.strftime("%H:%M"), w.end.strftime("%H:%M"))
    };
    let weekdays = [W::Mon, W::Tue, W::Wed, W::Thu, W::Fri];
    let first = hours.days.get(&W::Mon).map(|d| &d.windows);
    let uniform_weekdays = hours.days.len() == 5
        && first.is_some_and(|w| w.len() == 1)
        && weekdays
            .iter()
            .all(|d| hours.days.get(d).map(|s| &s.windows) == first);
    if uniform_weekdays && let Some(w) = first.and_then(|w| w.first()) {
        return fmt(w);
    }
    hours
        .days
        .iter()
        .filter(|(_, s)| !s.windows.is_empty())
        .map(|(day, s)| {
            let windows: Vec<String> = s.windows.iter().map(fmt).collect();
            format!("{} {}", day_name(*day), windows.join(" "))
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Parse `config.toml` text; the error is one line, `config.toml:<line>:<col>: <message>`.
fn parse_doc(text: &str) -> Result<DocumentMut, String> {
    text.parse::<DocumentMut>().map_err(|e| {
        let at = e.span().map_or(String::new(), |span| {
            let before = &text[..span.start.min(text.len())];
            let line = before.matches('\n').count() + 1;
            let col = before.rsplit('\n').next().map_or(0, |l| l.chars().count()) + 1;
            format!(":{line}:{col}")
        });
        let message = e.message().split_whitespace().collect::<Vec<_>>().join(" ");
        format!("config.toml{at}: {message}")
    })
}

/// `[workspaces]` table (created implicit so only `[workspaces.<slug>]` headers are written).
fn workspaces_table(doc: &mut DocumentMut) -> Result<&mut Table, String> {
    if !doc.contains_key("workspaces") {
        let mut t = Table::new();
        t.set_implicit(true);
        doc.insert("workspaces", Item::Table(t));
    }
    doc.get_mut("workspaces")
        .and_then(Item::as_table_mut)
        .ok_or_else(|| "`workspaces` in config.toml is not a table".to_owned())
}

/// Check that `config.toml` text can take a workspace mirror write (run before a DB change so a
/// broken file refuses the edit instead of leaving SQLite and config.toml out of step).
pub fn check_writable(text: &str) -> Result<(), String> {
    let mut doc = parse_doc(text)?;
    let ws = workspaces_table(&mut doc)?;
    for (slug, item) in ws.iter() {
        if !item.is_table() {
            return Err(format!("`workspaces.{slug}` in config.toml is not a table"));
        }
    }
    Ok(())
}

/// Set `key = new` keeping the existing value's comments / whitespace.
fn set_value(table: &mut Table, key: &str, new: Value) {
    match table.get_mut(key).and_then(Item::as_value_mut) {
        Some(existing) => {
            if existing.to_string().trim() == new.to_string().trim() {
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

fn set_or_remove(table: &mut Table, key: &str, new: Option<Value>) {
    match new {
        Some(v) => set_value(table, key, v),
        None => {
            table.remove(key);
        }
    }
}

/// Key of the `[workspaces.<slug>]` table for `slug`: the exact key, else one that differs only
/// in ASCII case (hand-written `[workspaces.MixCase]`). With several such tables it is the one
/// the privacy-key reconcile reads first ([`muster_core::workspace_table_keys`]), never one that
/// depends on the order of the file.
fn table_key(ws_table: &Table, slug: &str) -> Option<String> {
    muster_core::workspace_table_keys(ws_table.iter().map(|(k, _)| k), slug)
        .first()
        .map(|k| (*k).to_owned())
}

/// Write `ws`'s mirrored keys into `[workspaces.<slug>]`, moving the table if the slug changed.
fn upsert(
    ws_table: &mut Table,
    ws: &Workspace,
    parent_slug: Option<&str>,
    old_slug: Option<&str>,
) -> Result<(), String> {
    if let Some(old) = old_slug
        && !old.eq_ignore_ascii_case(&ws.slug)
        && table_key(ws_table, &ws.slug).is_none()
        && let Some(old_key) = table_key(ws_table, old)
        && let Some(item) = ws_table.remove(&old_key)
    {
        ws_table.insert(&ws.slug, item);
    }
    let key = table_key(ws_table, &ws.slug).unwrap_or_else(|| {
        ws_table.insert(&ws.slug, Item::Table(Table::new()));
        ws.slug.clone()
    });
    let t = ws_table
        .get_mut(&key)
        .and_then(Item::as_table_mut)
        .ok_or_else(|| format!("`workspaces.{}` in config.toml is not a table", ws.slug))?;
    set_value(t, "kind", Value::from(kind_name(ws.kind)));
    set_or_remove(t, "ai", ws.ai_enabled.map(Value::from));
    set_or_remove(t, "parent", parent_slug.map(Value::from));
    set_or_remove(
        t,
        "work_hours",
        ws.work_hours
            .as_ref()
            .map(|h| Value::from(work_hours_value(h))),
    );
    if let Some(color) = ws.color.as_deref().filter(|c| !c.is_empty()) {
        set_value(t, "color", Value::from(color));
    }
    Ok(())
}

/// How many deleted tables are kept for undo (oldest dropped first).
pub const DELETED_TABLES_CAP: usize = 64;

/// `[workspaces.<slug>]` tables removed by workspace deletes, kept so undo restores them exactly.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeletedTables {
    /// Oldest first.
    #[serde(default)]
    pub entry: Vec<DeletedTable>,
}

/// One removed table: the TOML text it rendered as (header comments included), where it sat in
/// the file, and the mirrored values of the workspace it belonged to at delete time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeletedTable {
    /// Workspace id (ULID text).
    pub id: String,
    /// Slug the table was keyed by.
    pub slug: String,
    /// `toml_edit` document position of the table (fallback placement when no anchor is left).
    #[serde(default)]
    pub position: Option<i64>,
    /// Header paths of the tables that came before it in the file, nearest first: on restore the
    /// table goes right after the nearest one still present, i.e. back in its old place.
    #[serde(default)]
    pub after: Vec<Vec<String>>,
    /// Mirrored values at delete time; when the restored row still has them, the table is put back
    /// untouched (no re-normalisation of hand-written keys like an explicit `ai = true`).
    pub mirrored: String,
    /// The table rendered as a standalone `[workspaces.<slug>]` document.
    pub toml: String,
}

impl DeletedTables {
    /// Parse the persisted record; a missing or unreadable record is empty (never fatal).
    #[must_use]
    pub fn parse(text: &str) -> Self {
        toml::from_str(text).unwrap_or_default()
    }

    /// Persisted form.
    ///
    /// # Errors
    /// Serialisation failure (not expected for this shape).
    pub fn render(&self) -> Result<String, String> {
        toml::to_string(self).map_err(|e| e.to_string())
    }

    fn take(&mut self, id: WorkspaceId) -> Option<DeletedTable> {
        let id = id.to_string();
        let idx = self.entry.iter().rposition(|e| e.id == id)?;
        Some(self.entry.remove(idx))
    }

    fn push(&mut self, entry: DeletedTable) {
        self.entry.retain(|e| e.id != entry.id);
        self.entry.push(entry);
        let excess = self.entry.len().saturating_sub(DELETED_TABLES_CAP);
        self.entry.drain(..excess);
    }
}

/// The values Muster mirrors for `ws`, as one comparable string.
fn mirrored_fingerprint(ws: &Workspace, parent_slug: Option<&str>) -> String {
    format!(
        "kind={};ai={:?};parent={:?};work_hours={:?};color={:?}",
        kind_name(ws.kind),
        ws.ai_enabled,
        parent_slug,
        ws.work_hours.as_ref().map(work_hours_value),
        ws.color.as_deref().filter(|c| !c.is_empty()),
    )
}

/// Add 1 to every table position `>= from`, opening a slot for a table restored at `from`.
fn shift_positions(table: &mut Table, from: isize) {
    if let Some(p) = table.position()
        && p >= from
    {
        table.set_position(Some(p + 1));
    }
    for (_, item) in table.iter_mut() {
        match item {
            Item::Table(t) => shift_positions(t, from),
            Item::ArrayOfTables(a) => {
                for t in a.iter_mut() {
                    shift_positions(t, from);
                }
            }
            _ => {}
        }
    }
}

/// How many preceding tables are remembered as placement anchors.
const ANCHORS: usize = 8;

/// Every positioned table in `doc` with its header path.
fn table_positions(doc: &DocumentMut) -> Vec<(isize, Vec<String>)> {
    fn walk(table: &Table, path: &mut Vec<String>, out: &mut Vec<(isize, Vec<String>)>) {
        if let Some(p) = table.position() {
            out.push((p, path.clone()));
        }
        for (key, item) in table.iter() {
            path.push(key.to_owned());
            match item {
                Item::Table(t) => walk(t, path, out),
                Item::ArrayOfTables(a) => {
                    for t in a.iter() {
                        walk(t, path, out);
                    }
                }
                _ => {}
            }
            path.pop();
        }
    }
    let mut out = Vec::new();
    walk(doc.as_table(), &mut Vec::new(), &mut out);
    out
}

/// Remove `[workspaces.<slug>]` for a deleted workspace, recording it in `deleted`.
fn remove_table(
    doc: &mut DocumentMut,
    ws: &Workspace,
    parent_slug: Option<&str>,
    deleted: &mut DeletedTables,
) -> Result<(), String> {
    let table = workspaces_table(doc)?;
    let Some((key, item)) = table_key(table, &ws.slug).and_then(|k| table.remove_entry(&k)) else {
        return Ok(());
    };
    let position = item.as_table().and_then(Table::position);
    let mut after = Vec::new();
    if let Some(p) = position {
        let mut before: Vec<(isize, Vec<String>)> = table_positions(doc)
            .into_iter()
            .filter(|(q, _)| *q < p)
            .collect();
        before.sort_by_key(|(q, _)| std::cmp::Reverse(*q));
        after = before
            .into_iter()
            .map(|(_, path)| path)
            .take(ANCHORS)
            .collect();
    }
    let mut alone = DocumentMut::new();
    workspaces_table(&mut alone)?.insert_formatted(&key, item);
    deleted.push(DeletedTable {
        id: ws.id.to_string(),
        slug: ws.slug.clone(),
        position: position.and_then(|p| i64::try_from(p).ok()),
        after,
        mirrored: mirrored_fingerprint(ws, parent_slug),
        toml: alone.to_string(),
    });
    Ok(())
}

/// Put a recorded table back for `ws` (undo of a delete). Returns `true` when the table went back
/// and already holds `ws`'s mirrored values, so it must not be rewritten.
fn restore_table(
    doc: &mut DocumentMut,
    ws: &Workspace,
    parent_slug: Option<&str>,
    entry: &DeletedTable,
) -> Result<bool, String> {
    if table_key(workspaces_table(doc)?, &ws.slug).is_some() {
        // A table for this slug was written in the meantime; it wins.
        return Ok(false);
    }
    let Ok(mut alone) = entry.toml.parse::<DocumentMut>() else {
        return Ok(false);
    };
    let Some((old_key, mut item)) = workspaces_table(&mut alone)?.remove_entry(&entry.slug) else {
        return Ok(false);
    };
    let Some(t) = item.as_table_mut() else {
        return Ok(false);
    };
    let current = table_positions(doc);
    let anchored = entry.after.iter().find_map(|anchor| {
        current
            .iter()
            .filter(|(_, path)| path == anchor)
            .map(|(q, _)| q + 1)
            .max()
    });
    let position = anchored.or_else(|| entry.position.and_then(|p| isize::try_from(p).ok()));
    if let Some(p) = position {
        shift_positions(doc.as_table_mut(), p);
    }
    t.set_position(position);
    let key = if old_key.get() == ws.slug {
        old_key
    } else {
        let mut k = Key::new(ws.slug.clone());
        *k.leaf_decor_mut() = old_key.leaf_decor().clone();
        k
    };
    workspaces_table(doc)?.insert_formatted(&key, item);
    Ok(entry.mirrored == mirrored_fingerprint(ws, parent_slug))
}

/// Apply the differences between two workspace lists to `config.toml` text.
///
/// Created or changed workspaces get their table upserted; removed workspaces lose theirs.
/// Unchanged workspaces are not touched, so tables a user wrote by hand stay as they are.
/// Removed tables are not recorded; use [`sync_workspaces_recording`] for undo support.
pub fn sync_workspaces(text: &str, old: &[Workspace], new: &[Workspace]) -> Result<String, String> {
    sync_workspaces_recording(text, old, new, &mut DeletedTables::default())
}

/// [`sync_workspaces`] that records every removed table in `deleted` and, when a workspace comes
/// back with an id found there (undo of a delete), restores its table verbatim.
pub fn sync_workspaces_recording(
    text: &str,
    old: &[Workspace],
    new: &[Workspace],
    deleted: &mut DeletedTables,
) -> Result<String, String> {
    let old_by_id: HashMap<WorkspaceId, &Workspace> = old.iter().map(|w| (w.id, w)).collect();
    let new_by_id: HashMap<WorkspaceId, &Workspace> = new.iter().map(|w| (w.id, w)).collect();
    let slug_in = |list: &HashMap<WorkspaceId, &Workspace>, id: Option<WorkspaceId>| {
        id.and_then(|id| list.get(&id).map(|p| p.slug.clone()))
    };
    let slug_of = |id: Option<WorkspaceId>| slug_in(&new_by_id, id);
    let mut doc = parse_doc(text)?;
    workspaces_table(&mut doc)?;
    for w in old {
        if !new_by_id.contains_key(&w.id) {
            let parent = slug_in(&old_by_id, w.parent_id);
            remove_table(&mut doc, w, parent.as_deref(), deleted)?;
        }
    }
    let mut restored_as_is = Vec::new();
    for w in new {
        if old_by_id.contains_key(&w.id) {
            continue;
        }
        if let Some(entry) = deleted.take(w.id)
            && restore_table(&mut doc, w, slug_of(w.parent_id).as_deref(), &entry)?
        {
            restored_as_is.push(w.id);
        }
    }
    let table = workspaces_table(&mut doc)?;
    for w in new {
        if restored_as_is.contains(&w.id) {
            continue;
        }
        let previous = old_by_id.get(&w.id);
        let parent_changed = previous.is_none_or(|p| slug_of(p.parent_id) != slug_of(w.parent_id));
        if previous.is_some_and(|p| *p == w) && !parent_changed {
            continue;
        }
        upsert(
            table,
            w,
            slug_of(w.parent_id).as_deref(),
            previous.map(|p| p.slug.as_str()),
        )?;
    }
    Ok(doc.to_string())
}

/// What a hand-written `[workspaces.<slug>]` table (one with no DB row yet) says about a workspace
/// being created under that slug.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Handwritten {
    /// No such table: the slug is free in config.toml.
    Absent,
    /// The table's mirrored keys, all representable: seed the new row with them so the user's
    /// values win (an `ai = false` privacy setting is never flipped on).
    Seed(Seed),
    /// The table holds a mirrored key Muster cannot represent faithfully (unknown kind, a
    /// work-hours form Settings would rewrite, a parent that does not exist, a non-table value),
    /// or several tables differ only in case: adopting it would change the user's file (or
    /// guess between tables), so pick another slug.
    Conflict,
}

/// Mirrored values read from a hand-written workspace table.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Seed {
    pub kind: Option<WorkspaceKind>,
    pub ai: Option<bool>,
    pub parent: Option<String>,
    pub work_hours: Option<WorkHours>,
    pub color: Option<String>,
    /// `ai_provider` privacy pin (non-empty).
    pub ai_provider: Option<String>,
}

fn kind_from_name(name: &str) -> Option<WorkspaceKind> {
    [
        WorkspaceKind::Personal,
        WorkspaceKind::Company,
        WorkspaceKind::Product,
        WorkspaceKind::Client,
    ]
    .into_iter()
    .find(|k| kind_name(*k) == name)
}

/// Read the hand-written `[workspaces.<slug>]` table in `text`, if any. `parent_exists` says
/// whether a parent slug names an existing workspace that may hold children (top-level only).
#[must_use]
pub fn handwritten_table(
    text: &str,
    slug: &str,
    parent_exists: impl Fn(&str) -> bool,
) -> Handwritten {
    let Ok(doc) = text.parse::<DocumentMut>() else {
        return Handwritten::Absent;
    };
    // Same slug matching as the privacy-key reconcile: exact, else ASCII case-insensitive.
    let Some(ws_table) = doc.get("workspaces").and_then(Item::as_table_like) else {
        return Handwritten::Absent;
    };
    let keys = muster_core::workspace_table_keys(ws_table.iter().map(|(k, _)| k), slug);
    let Some(item) = keys.first().and_then(|k| ws_table.get(k)) else {
        return Handwritten::Absent;
    };
    // Tables that differ only in case: no single table can seed the workspace (the reconcile
    // would keep its AI off), so the slug is taken.
    if keys.len() > 1 {
        return Handwritten::Conflict;
    }
    let Some(t) = item.as_table_like() else {
        return Handwritten::Conflict;
    };
    let mut seed = Seed::default();
    let str_of = |key: &str| t.get(key).map(|v| v.as_str().map(str::to_owned));
    match str_of("kind") {
        None => {}
        Some(Some(k)) => match kind_from_name(&k) {
            Some(kind) => seed.kind = Some(kind),
            None => return Handwritten::Conflict,
        },
        Some(None) => return Handwritten::Conflict,
    }
    match t.get("ai").map(Item::as_bool) {
        None => {}
        Some(Some(ai)) => seed.ai = Some(ai),
        Some(None) => return Handwritten::Conflict,
    }
    match str_of("parent") {
        None => {}
        Some(Some(p)) if parent_exists(&p) => seed.parent = Some(p),
        Some(_) => return Handwritten::Conflict,
    }
    match str_of("work_hours") {
        None => {}
        Some(Some(h)) => match crate::home::settings::parse_work_hours(&h) {
            Ok(Some(hours)) if work_hours_value(&hours) == h => seed.work_hours = Some(hours),
            _ => return Handwritten::Conflict,
        },
        Some(None) => return Handwritten::Conflict,
    }
    match str_of("color") {
        None => {}
        Some(Some(c)) => seed.color = Some(c),
        Some(None) => return Handwritten::Conflict,
    }
    match str_of("ai_provider") {
        None => {}
        Some(Some(p)) if !p.trim().is_empty() => seed.ai_provider = Some(p.trim().to_owned()),
        Some(_) => return Handwritten::Conflict,
    }
    Handwritten::Seed(seed)
}

/// The row for a workspace that a capture creates under `slug` (`muster add --create`, the
/// Quick-add create confirm), built the way Settings → Workspaces builds one:
///
/// - a hand-written `[workspaces.<slug>]` table in `config_text` seeds it, so the user's `kind`,
///   `ai`, `ai_provider`, `parent`, `work_hours` and `color` win;
/// - without a table it is a top-level `company` workspace: AI off and work hours from the kind
///   default, as for a new workspace in Settings.
///
/// # Errors
/// The table holds a value Muster cannot apply faithfully (see [`Handwritten::Conflict`]), or the
/// name / slug is invalid. Nothing is created then, so the user's table is never rewritten.
pub fn new_workspace_from_config(
    config_text: &str,
    slug: &str,
    name: String,
    existing: &[Workspace],
    now: jiff::Timestamp,
) -> Result<Workspace, String> {
    let top_level = |p: &str| {
        existing
            .iter()
            .find(|w| w.slug.eq_ignore_ascii_case(p) && w.parent_id.is_none())
    };
    let seed = match handwritten_table(config_text, slug, |p| top_level(p).is_some()) {
        Handwritten::Absent => Seed::default(),
        Handwritten::Seed(seed) => seed,
        Handwritten::Conflict => {
            return Err(format!(
                "config.toml [workspaces.{slug}] has a value Muster cannot apply (an unknown \
                 kind, a non-boolean ai, an empty ai_provider, a parent that is not an existing \
                 top-level workspace, or a work_hours form other than \"HH:MM-HH:MM\"); fix \
                 the table or remove it, then try again"
            ));
        }
    };
    let parent_id = seed.parent.as_deref().and_then(top_level).map(|w| w.id);
    let kind = seed.kind.unwrap_or(WorkspaceKind::Company);
    let mut ws = Workspace::new(name, slug, kind, parent_id, now).map_err(|e| e.to_string())?;
    ws.ai_enabled = seed.ai;
    ws.ai_provider = seed.ai_provider;
    ws.work_hours = seed.work_hours;
    ws.color = seed.color;
    Ok(ws)
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::Timestamp;

    fn ws(name: &str, slug: &str, kind: WorkspaceKind) -> Workspace {
        Workspace::new(name, slug, kind, None, Timestamp::UNIX_EPOCH).unwrap()
    }

    const CONFIG: &str = "# Muster configuration — keep me\n[ui]\npreset = \"rail\"\n\n\
[workspaces.personal]\nkind = \"personal\"\nai = true\n\n\
# Acme is a client of mine\n[workspaces.acme]\nkind = \"company\" # kind comment\nai = false\n\
ai_provider = \"ollama\" # unknown to Settings, kept\n";

    #[test]
    fn create_update_delete_round_trip_keeps_comments() {
        let personal = ws("Personal", "personal", WorkspaceKind::Personal);
        let acme = ws("Acme", "acme", WorkspaceKind::Company);
        let old = vec![personal.clone(), acme.clone()];

        // Create a child product under Personal.
        let mut side = ws("Side gig", "side-gig", WorkspaceKind::Product);
        side.parent_id = Some(personal.id);
        side.ai_enabled = Some(true);
        side.work_hours = crate::home::settings::parse_work_hours("10:00-16:00").unwrap();
        let mid = vec![personal.clone(), acme.clone(), side.clone()];
        let out = sync_workspaces(CONFIG, &old, &mid).unwrap();
        assert!(out.starts_with("# Muster configuration — keep me\n"));
        assert!(out.contains("# Acme is a client of mine\n[workspaces.acme]"));
        assert!(out.contains("kind = \"company\" # kind comment"));
        assert!(out.contains("[workspaces.side-gig]"));
        let cfg = muster_core::Config::parse_toml(&out, "config.toml").unwrap();
        let s = &cfg.workspaces["side-gig"];
        assert_eq!(s.kind.as_deref(), Some("product"));
        assert_eq!(s.ai, Some(true));
        assert_eq!(s.parent.as_deref(), Some("personal"));
        assert_eq!(s.work_hours.as_deref(), Some("10:00-16:00"));

        // Update Acme: kind + AI on; comments and ai_provider survive.
        let mut acme2 = acme.clone();
        acme2.kind = WorkspaceKind::Client;
        acme2.ai_enabled = Some(true);
        let after = vec![personal.clone(), acme2.clone(), side.clone()];
        let out2 = sync_workspaces(&out, &mid, &after).unwrap();
        assert!(out2.contains("kind = \"client\" # kind comment"));
        assert!(out2.contains("ai_provider = \"ollama\" # unknown to Settings, kept"));
        let cfg2 = muster_core::Config::parse_toml(&out2, "config.toml").unwrap();
        assert_eq!(cfg2.workspaces["acme"].ai, Some(true));

        // Un-parent + clear hours + inherit AI removes those keys.
        let mut side2 = side.clone();
        side2.parent_id = None;
        side2.work_hours = None;
        side2.ai_enabled = None;
        let after2 = vec![personal.clone(), acme2.clone(), side2.clone()];
        let out3 = sync_workspaces(&out2, &after, &after2).unwrap();
        let cfg3 = muster_core::Config::parse_toml(&out3, "config.toml").unwrap();
        let s3 = &cfg3.workspaces["side-gig"];
        assert_eq!(
            (s3.parent.as_deref(), s3.work_hours.as_deref(), s3.ai),
            (None, None, None)
        );

        // Delete removes the table, the rest is untouched.
        let after3 = vec![personal.clone(), acme2];
        let out4 = sync_workspaces(&out3, &after2, &after3).unwrap();
        assert!(!out4.contains("side-gig"));
        assert!(out4.contains("# Acme is a client of mine"));
        assert!(out4.contains("[workspaces.personal]\nkind = \"personal\"\nai = true\n"));
    }

    #[test]
    fn rename_keeps_table_and_slug_change_moves_it() {
        let acme = ws("Acme", "acme", WorkspaceKind::Company);
        let mut renamed = acme.clone();
        renamed.name = "Acme Holdings".into();
        let out = sync_workspaces(
            CONFIG,
            std::slice::from_ref(&acme),
            std::slice::from_ref(&renamed),
        )
        .unwrap();
        assert!(out.contains("# Acme is a client of mine\n[workspaces.acme]"));
        assert!(out.contains("ai_provider = \"ollama\""));

        let mut moved = renamed.clone();
        moved.slug = "acme-holdings".into();
        let out2 = sync_workspaces(&out, &[renamed], &[moved]).unwrap();
        let cfg = muster_core::Config::parse_toml(&out2, "config.toml").unwrap();
        assert!(!cfg.workspaces.contains_key("acme"));
        let t = &cfg.workspaces["acme-holdings"];
        assert_eq!(
            t.ai_provider.as_deref(),
            Some("ollama"),
            "user keys move with the table"
        );
    }

    #[test]
    fn unchanged_workspaces_are_not_written_and_empty_file_works() {
        let personal = ws("Personal", "personal", WorkspaceKind::Personal);
        let out = sync_workspaces(
            CONFIG,
            std::slice::from_ref(&personal),
            std::slice::from_ref(&personal),
        )
        .unwrap();
        assert_eq!(out, CONFIG);
        let mut client = ws("Client X", "client-x", WorkspaceKind::Client);
        client.ai_enabled = Some(false);
        let out2 = sync_workspaces(
            "",
            std::slice::from_ref(&personal),
            &[personal.clone(), client],
        )
        .unwrap();
        assert_eq!(
            out2.trim(),
            "[workspaces.client-x]\nkind = \"client\"\nai = false"
        );
    }

    #[test]
    fn broken_config_is_refused_before_any_write() {
        assert!(check_writable(CONFIG).is_ok());
        assert!(check_writable("").is_ok());
        assert!(check_writable("[ui\npreset=").is_err());
        assert!(check_writable("workspaces = 3\n").is_err());
        assert!(check_writable("[workspaces]\nacme = 1\n").is_err());
    }

    /// R2-1 regression: delete + undo puts the user's table back byte for byte — keys Muster does
    /// not own (the `ai_provider` privacy pin), comments, key order, and its place in the file.
    #[test]
    fn delete_then_undo_restores_the_table_verbatim() {
        const MID: &str = "# top\n[ui]\npreset = \"rail\"\n\n\
[workspaces.personal]\nkind = \"personal\"\nai = true # explicit, kept on undo\n\n\
# Acme: keep local-only\n[workspaces.acme]\nai_provider = \"ollama\" # privacy pin\n\
kind = \"company\" # kind comment\nai = false\n\n\
[notifications]\nbackend = \"log\"\n\n[workspaces.zeta]\nkind = \"client\"\n";
        let personal = ws("Personal", "personal", WorkspaceKind::Personal);
        let mut acme = ws("Acme", "acme", WorkspaceKind::Company);
        acme.ai_enabled = Some(false);
        let zeta = ws("Zeta", "zeta", WorkspaceKind::Client);
        let all = vec![personal.clone(), acme.clone(), zeta.clone()];
        let mut deleted = DeletedTables::default();

        // Delete Acme and Personal (whose explicit `ai = true` differs from DB NULL).
        let rest = vec![zeta.clone()];
        let gone = sync_workspaces_recording(MID, &all, &rest, &mut deleted).unwrap();
        assert!(!gone.contains("[workspaces.acme]") && !gone.contains("ollama"));
        assert!(!gone.contains("[workspaces.personal]"));
        assert!(gone.contains("[notifications]\nbackend = \"log\""));
        assert_eq!(deleted.entry.len(), 2);

        // The record survives a restart (persisted form round-trips).
        let mut deleted = DeletedTables::parse(&deleted.render().unwrap());

        // Undo (same ids come back, in any order): identical file.
        let back = vec![zeta.clone(), acme.clone(), personal.clone()];
        let restored = sync_workspaces_recording(&gone, &rest, &back, &mut deleted).unwrap();
        assert_eq!(restored, MID);
        assert!(deleted.entry.is_empty(), "record consumed by the undo");

        // Undo of only one of them also puts it back in its own place.
        let mut deleted = DeletedTables::default();
        let gone = sync_workspaces_recording(MID, &all, &rest, &mut deleted).unwrap();
        let only_acme = vec![zeta.clone(), acme.clone()];
        let out = sync_workspaces_recording(&gone, &rest, &only_acme, &mut deleted).unwrap();
        assert_eq!(out, MID.replace("\n[workspaces.personal]\nkind = \"personal\"\nai = true # explicit, kept on undo\n", ""));
        let cfg = muster_core::Config::parse_toml(&out, "config.toml").unwrap();
        assert_eq!(
            cfg.workspaces["acme"].ai_provider.as_deref(),
            Some("ollama")
        );
        assert_eq!(cfg.workspaces["acme"].ai, Some(false));
    }

    #[test]
    fn restored_table_takes_db_changes_made_since_and_existing_table_wins() {
        let personal = ws("Personal", "personal", WorkspaceKind::Personal);
        let mut acme = ws("Acme", "acme", WorkspaceKind::Company);
        acme.ai_enabled = Some(false);
        let mut deleted = DeletedTables::default();
        let gone = sync_workspaces_recording(
            CONFIG,
            &[personal.clone(), acme.clone()],
            std::slice::from_ref(&personal),
            &mut deleted,
        )
        .unwrap();
        // The row comes back with a different kind: user keys restored, mirrored keys updated.
        let mut changed = acme.clone();
        changed.kind = WorkspaceKind::Client;
        let out = sync_workspaces_recording(
            &gone,
            std::slice::from_ref(&personal),
            &[personal.clone(), changed],
            &mut deleted.clone(),
        )
        .unwrap();
        assert!(out.contains("# Acme is a client of mine\n[workspaces.acme]"));
        assert!(out.contains("kind = \"client\" # kind comment"));
        assert!(out.contains("ai_provider = \"ollama\" # unknown to Settings, kept"));
        // A table written for the slug in the meantime is not overwritten by the record.
        let hand = format!("{gone}[workspaces.acme]\nkind = \"company\"\nnote = \"new\"\n");
        let out = sync_workspaces_recording(
            &hand,
            std::slice::from_ref(&personal),
            &[personal.clone(), acme],
            &mut deleted,
        )
        .unwrap();
        assert!(out.contains("note = \"new\""));
        assert!(!out.contains("ollama"));
    }

    #[test]
    fn deleted_tables_record_is_bounded() {
        let mut deleted = DeletedTables::default();
        for i in 0..(DELETED_TABLES_CAP + 5) {
            let w = ws("W", &format!("w{i}"), WorkspaceKind::Client);
            let text = format!("[workspaces.w{i}]\nkind = \"client\"\n");
            sync_workspaces_recording(&text, std::slice::from_ref(&w), &[], &mut deleted).unwrap();
        }
        assert_eq!(deleted.entry.len(), DELETED_TABLES_CAP);
        assert_eq!(deleted.entry[0].slug, "w5", "oldest dropped first");
        assert_eq!(DeletedTables::parse("not toml ["), DeletedTables::default());
    }

    /// R2-2: a hand-written table under the new slug seeds the row (values win) or, when it holds
    /// something Settings would rewrite, makes the slug unavailable.
    #[test]
    fn handwritten_table_seeds_or_conflicts() {
        let yes = |_: &str| true;
        let no = |_: &str| false;
        assert_eq!(handwritten_table(CONFIG, "nope", yes), Handwritten::Absent);
        assert_eq!(handwritten_table("[ui\n", "acme", yes), Handwritten::Absent);
        let Handwritten::Seed(seed) = handwritten_table(CONFIG, "acme", yes) else {
            panic!("seed expected");
        };
        assert_eq!(seed.kind, Some(WorkspaceKind::Company));
        assert_eq!(seed.ai, Some(false));
        let text =
            "[workspaces.x]\nparent = \"acme\"\nwork_hours = \"09:00-17:00\"\ncolor = \"teal\"\n";
        let Handwritten::Seed(seed) = handwritten_table(text, "x", yes) else {
            panic!("seed expected");
        };
        assert_eq!(seed.parent.as_deref(), Some("acme"));
        assert_eq!(seed.color.as_deref(), Some("teal"));
        assert!(seed.work_hours.is_some() && seed.kind.is_none() && seed.ai.is_none());
        for bad in [
            "[workspaces.x]\nkind = \"agency\"\n",
            "[workspaces.x]\nai = \"no\"\n",
            "[workspaces.x]\nwork_hours = \"mon 09:00-12:00\"\n",
            "[workspaces.x]\nwork_hours = \"9:00-17:00\"\n",
            "[workspaces]\nx = 1\n",
        ] {
            assert_eq!(
                handwritten_table(bad, "x", yes),
                Handwritten::Conflict,
                "{bad}"
            );
        }
        assert_eq!(handwritten_table(text, "x", no), Handwritten::Conflict);
        let Handwritten::Seed(seed) = handwritten_table(CONFIG, "acme", yes) else {
            panic!("seed expected");
        };
        assert_eq!(seed.ai_provider.as_deref(), Some("ollama"));
        assert_eq!(
            handwritten_table("[workspaces.x]\nai_provider = \"\"\n", "x", yes),
            Handwritten::Conflict
        );
    }

    /// A workspace created by a capture (`add --create`) takes the hand-written table, or is a
    /// top-level `company` workspace with AI off when there is none.
    #[test]
    fn new_workspace_from_config_seeds_or_defaults_to_company() {
        let now = Timestamp::UNIX_EPOCH;
        let personal = ws("Personal", "personal", WorkspaceKind::Personal);
        let existing = vec![personal.clone()];
        let w = new_workspace_from_config("", "newco", "Newco".into(), &existing, now).unwrap();
        assert_eq!(w.kind, WorkspaceKind::Company);
        assert_eq!((w.ai_enabled, w.ai_provider.as_deref()), (None, None));
        assert!(!w.resolve_settings(None).ai_enabled, "company: AI off");
        assert_eq!(w.parent_id, None);

        let text = "[workspaces.newco]\nkind = \"client\"\nai = false\nai_provider = \"ollama\"\n\
                    parent = \"personal\"\ncolor = \"teal\"\n";
        let w = new_workspace_from_config(text, "newco", "Newco".into(), &existing, now).unwrap();
        assert_eq!(w.kind, WorkspaceKind::Client);
        assert_eq!(w.ai_enabled, Some(false));
        assert_eq!(w.ai_provider.as_deref(), Some("ollama"));
        assert_eq!(w.parent_id, Some(personal.id));
        assert_eq!(w.color.as_deref(), Some("teal"));

        let err = new_workspace_from_config(
            "[workspaces.newco]\nkind = \"agency\"\n",
            "newco",
            "Newco".into(),
            &existing,
            now,
        )
        .unwrap_err();
        assert!(err.contains("[workspaces.newco]"), "{err}");
    }

    fn tables(
        text: &str,
    ) -> std::collections::BTreeMap<String, muster_core::config::WorkspaceConfig> {
        muster_core::Config::parse_toml(text, "config.toml")
            .unwrap()
            .workspaces
    }

    /// A hand-written `ai = false` (and `ai_provider`) on a workspace that already resolves to
    /// off, once applied to the row, survives a Settings rename and kind change of it: the
    /// mirror writes it back instead of dropping it, and turning the parent on keeps it off.
    #[test]
    fn applied_handwritten_ai_false_survives_rename_and_kind_change() {
        let beta = ws("Beta", "beta", WorkspaceKind::Company);
        let mut app = ws("Beta-app", "beta-app", WorkspaceKind::Product);
        app.parent_id = Some(beta.id);
        let text = "[workspaces.beta]\nkind = \"company\"\n\n\
                    [workspaces.beta-app]\nkind = \"product\"\nparent = \"beta\"\nai = false\n\
                    ai_provider = \"ollama\"\n";
        let before = vec![beta.clone(), app.clone()];
        let plan = muster_core::plan_workspace_config(&tables(text), &before);
        let applied: Vec<Workspace> = before
            .iter()
            .map(|w| {
                plan.updates
                    .iter()
                    .find(|u| u.id == w.id)
                    .cloned()
                    .unwrap_or_else(|| w.clone())
            })
            .collect();
        // The reconcile's own change, mirrored by an open TUI.
        let out = sync_workspaces(text, &before, &applied).unwrap();
        let mut renamed = applied.clone();
        renamed[1].name = "Beta App".into();
        let out = sync_workspaces(&out, &applied, &renamed).unwrap();
        let mut kinded = renamed.clone();
        kinded[1].kind = WorkspaceKind::Client;
        let out = sync_workspaces(&out, &renamed, &kinded).unwrap();
        let t = &tables(&out)["beta-app"];
        assert_eq!(t.ai, Some(false), "{out}");
        assert_eq!(t.ai_provider.as_deref(), Some("ollama"), "{out}");
        assert_eq!(t.kind.as_deref(), Some("client"));

        // The parent turned on (Settings or file): the child keeps its own `false`.
        let mut on = kinded.clone();
        on[0].ai_enabled = Some(true);
        let out2 = sync_workspaces(&out, &kinded, &on).unwrap();
        assert_eq!(tables(&out2)["beta-app"].ai, Some(false));
        assert!(!on[1].resolve_settings(Some(&on[0])).ai_enabled);
    }

    /// A hand-written table whose key differs from the slug only in case seeds the workspace a
    /// capture creates, and the mirror writes into that table instead of adding a second one.
    #[test]
    fn mixed_case_table_seeds_the_new_workspace_and_is_reused() {
        let text = "[workspaces.MixCase]\nkind = \"personal\"\nai = false\n";
        let w = new_workspace_from_config(
            text,
            "mixcase",
            "Mixcase".into(),
            &[],
            Timestamp::UNIX_EPOCH,
        )
        .unwrap();
        assert_eq!(w.kind, WorkspaceKind::Personal);
        assert_eq!(w.ai_enabled, Some(false));
        let out = sync_workspaces(text, &[], std::slice::from_ref(&w)).unwrap();
        assert_eq!(out.matches("[workspaces.").count(), 1, "{out}");
        assert!(out.contains("[workspaces.MixCase]"), "{out}");
        assert!(out.contains("ai = false"), "{out}");
        // Deleting it removes that table.
        let gone = sync_workspaces(&out, std::slice::from_ref(&w), &[]).unwrap();
        assert!(!gone.contains("MixCase"), "{gone}");
    }

    /// R2-1: with tables that differ only in case, the mirror writes into the table the
    /// reconcile reads first (exact key, else byte order), wherever it sits in the file, and a
    /// new workspace is not seeded from either.
    #[test]
    fn duplicate_case_tables_mirror_into_the_reconcile_table() {
        let text = "[workspaces.Twin]\nkind = \"personal\"\nai = false\n\n\
                    [workspaces.TWIN]\nkind = \"personal\"\nai = true\n";
        let mut twin = ws("Twin", "twin", WorkspaceKind::Personal);
        twin.ai_enabled = Some(true);
        let old = vec![twin.clone()];
        // What the reconcile does with this file: AI off, warned.
        let tables = muster_core::Config::parse_toml(text, "config.toml")
            .unwrap()
            .workspaces;
        let plan = muster_core::plan_workspace_config(&tables, &old);
        assert_eq!(plan.warnings.len(), 1);
        let reconciled = plan.updates[0].clone();
        assert_eq!(reconciled.ai_enabled, Some(false));
        let canonical =
            muster_core::workspace_table_keys(tables.keys().map(String::as_str), "twin")[0];
        assert_eq!(canonical, "TWIN");
        // The mirror of that change goes into [workspaces.TWIN], the second table in the file.
        let out = sync_workspaces(text, &old, std::slice::from_ref(&reconciled)).unwrap();
        let cfg = muster_core::Config::parse_toml(&out, "config.toml").unwrap();
        assert_eq!(cfg.workspaces["TWIN"].ai, Some(false), "{out}");
        assert_eq!(cfg.workspaces["Twin"].ai, Some(false), "{out}");
        assert_eq!(
            out.matches("[workspaces.").count(),
            2,
            "no third table: {out}"
        );
        // A second reconcile of the mirrored file agrees and writes nothing more.
        let again = muster_core::plan_workspace_config(&cfg.workspaces, &[reconciled]);
        assert!(again.updates.is_empty(), "{again:?}");
        // The slug cannot be seeded from two tables.
        assert_eq!(
            handwritten_table(text, "twin", |_| true),
            Handwritten::Conflict
        );
    }

    #[test]
    fn work_hours_strings() {
        let h = crate::home::settings::parse_work_hours("09:00-17:30")
            .unwrap()
            .unwrap();
        assert_eq!(work_hours_value(&h), "09:00-17:30");
        assert_eq!(
            work_hours_value(&WorkHours::default_personal()),
            "mon 18:30-21:30, tue 18:30-21:30, wed 18:30-21:30, thu 18:30-21:30, \
fri 18:30-21:30, sat 09:00-17:00, sun 09:00-17:00"
        );
    }
}
