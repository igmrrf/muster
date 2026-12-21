//! `muster category list | add | rename | rm`: manage task categories from the shell.
//!
//! Names are unique ignoring case (SQLite `UNIQUE COLLATE NOCASE`): `add` refuses a name that
//! exists in any case, and every lookup ignores case. Writes go through `CategoriesRepo` /
//! `TasksRepo` inside one audited batch per command. `rm` first clears the category from every
//! task that uses it (audited per task) and then deletes the category, so the audit log holds
//! the whole change. Local commands: no async runtime.

use jiff::Timestamp;
use muster_core::{AuditActor, Category, Task};
use muster_store::{CategoriesRepo, Store, TaskFilter, TasksRepo};
use serde_json::{Value, json};

use crate::error::{CliError, closest_match};
use crate::output::Output;

fn category_json(c: &Category, tasks: usize) -> Value {
    json!({
        "id": c.id.to_string(),
        "name": c.name,
        "color": c.color,
        "icon": c.icon,
        "position": c.position,
        "tasks": tasks,
    })
}

/// Every task (Trash included) filed under the category `id`.
fn tasks_in(store: &Store, cat: &Category) -> Result<Vec<Task>, CliError> {
    let filter = TaskFilter {
        include_deleted: true,
        ..TaskFilter::default()
    };
    Ok(TasksRepo::list(store.connection(), &filter)?
        .into_iter()
        .filter(|t| t.category_id == Some(cat.id))
        .collect())
}

/// Open (not trashed) task count per category, for `list`.
fn open_count(store: &Store, cat: &Category) -> Result<usize, CliError> {
    Ok(tasks_in(store, cat)?
        .iter()
        .filter(|t| t.deleted_at.is_none())
        .count())
}

/// A trimmed category name; a leading `^` (quick-add sigil) is dropped.
fn clean_name(raw: &str, what: &str) -> Result<String, CliError> {
    let name = raw.trim().trim_start_matches('^').trim();
    if name.is_empty() {
        return Err(CliError::user(format!("{what} must not be empty")));
    }
    Ok(name.to_owned())
}

/// Find an existing category by name (any case) or fail with a closest-match hint.
fn find(store: &Store, raw: &str) -> Result<Category, CliError> {
    let name = clean_name(raw, "category name")?;
    if let Some(c) = CategoriesRepo::get_by_name(store.connection(), &name)? {
        return Ok(c);
    }
    let all = CategoriesRepo::list(store.connection())?;
    let err = CliError::user(format!("unknown category ^{name}"));
    Err(
        match closest_match(&name, all.iter().map(|c| c.name.as_str())) {
            Some(s) => err.with_hint(format!("did you mean ^{s}? See `muster category list`")),
            None => err.with_hint("see `muster category list`"),
        },
    )
}

fn validate_color(raw: Option<String>) -> Result<Option<String>, CliError> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let color = raw.trim().to_owned();
    if muster_tui::theme::parse_color(&color).is_none() {
        return Err(CliError::user(format!("invalid colour `{raw}`")).with_hint(
            "use #rrggbb or a named colour: red, green, yellow, blue, magenta, cyan, gray, white, ...",
        ));
    }
    Ok(Some(color))
}

fn validate_icon(raw: Option<String>) -> Result<Option<String>, CliError> {
    match raw {
        None => Ok(None),
        Some(icon) if icon.trim().is_empty() => Err(CliError::user("icon must not be empty")),
        Some(icon) => Ok(Some(icon.trim().to_owned())),
    }
}

/// `muster category list`.
pub fn list(store: &Store) -> Result<Output, CliError> {
    let cats = CategoriesRepo::list(store.connection())?;
    let mut rows = Vec::new();
    let mut human = Vec::new();
    for c in &cats {
        let n = open_count(store, c)?;
        rows.push(category_json(c, n));
        let mut line = format!("^{}", c.name);
        if let Some(icon) = &c.icon {
            line = format!("{icon} {line}");
        }
        let mut extra = vec![format!("{n} task(s)")];
        if let Some(color) = &c.color {
            extra.push(color.clone());
        }
        human.push(format!("{line}  ({})", extra.join(", ")));
    }
    if human.is_empty() {
        human.push("No categories. Add one with `muster category add <name>`.".to_owned());
    }
    Ok(Output::new(human.join("\n"), Value::Array(rows)))
}

/// `muster category add <name> [--color] [--icon]`.
pub fn add(
    store: &mut Store,
    raw_name: &str,
    color: Option<String>,
    icon: Option<String>,
) -> Result<Output, CliError> {
    let name = clean_name(raw_name, "category name")?;
    let color = validate_color(color)?;
    let icon = validate_icon(icon)?;
    if let Some(existing) = CategoriesRepo::get_by_name(store.connection(), &name)? {
        return Err(
            CliError::user(format!("category ^{} already exists", existing.name)).with_hint(
                "names are unique ignoring case; rename it with `muster category rename`",
            ),
        );
    }
    let existing = CategoriesRepo::list(store.connection())?;
    let mut cat = muster_tui::db::new_category(&name, &existing);
    cat.color = color;
    cat.icon = icon;
    let (created, _) = store.batch(AuditActor::User, Timestamp::now(), |batch| {
        CategoriesRepo::create(batch, &cat)
    })?;
    Ok(Output::new(
        format!("Created category ^{}", created.name),
        json!({ "created": category_json(&created, 0) }),
    ))
}

/// `muster category rename <old> <new>` (a case-only change of the same category is allowed).
pub fn rename(store: &mut Store, old: &str, new: &str) -> Result<Output, CliError> {
    let cat = find(store, old)?;
    let new_name = clean_name(new, "new category name")?;
    if let Some(other) = CategoriesRepo::get_by_name(store.connection(), &new_name)?
        && other.id != cat.id
    {
        return Err(
            CliError::user(format!("category ^{} already exists", other.name))
                .with_hint("names are unique ignoring case"),
        );
    }
    let mut updated = cat.clone();
    updated.name = new_name;
    let (renamed, _) = store.batch(AuditActor::User, Timestamp::now(), |batch| {
        CategoriesRepo::update(batch, &updated)
    })?;
    let n = open_count(store, &renamed)?;
    Ok(Output::new(
        format!("Renamed category ^{} to ^{}", cat.name, renamed.name),
        json!({ "renamed": category_json(&renamed, n), "from": cat.name }),
    ))
}

/// `muster category rm <name> [--yes]`: refuses without `--yes` while tasks use it; those
/// tasks stay and lose their category.
pub fn rm(store: &mut Store, raw_name: &str, yes: bool) -> Result<Output, CliError> {
    let cat = find(store, raw_name)?;
    let tasks = tasks_in(store, &cat)?;
    if !tasks.is_empty() && !yes {
        return Err(CliError::user(format!(
            "category ^{} is used by {} task(s)",
            cat.name,
            tasks.len()
        ))
        .with_hint("pass --yes to delete it; the tasks are kept without a category"));
    }
    let uncategorised = tasks.len();
    store.batch(AuditActor::User, Timestamp::now(), |batch| {
        for mut t in tasks {
            t.category_id = None;
            TasksRepo::update(batch, &t)?;
        }
        CategoriesRepo::delete(batch, cat.id)
    })?;
    Ok(Output::new(
        format!(
            "Deleted category ^{} ({uncategorised} task(s) uncategorised)",
            cat.name
        ),
        json!({ "deleted": category_json(&cat, 0), "uncategorised": uncategorised }),
    ))
}
