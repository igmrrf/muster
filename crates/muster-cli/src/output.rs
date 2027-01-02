//! Shared output plumbing: every command returns an [`Output`] with a human rendering and a JSON
//! value; `main` prints one of them depending on `--json`.

use std::collections::HashMap;

use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::TimeZone;
use muster_core::{
    Category, CategoryId, Priority, Project, ProjectId, Tag, TagId, Task, Workspace, WorkspaceId,
};
use serde_json::{Value, json};

/// Result of a successful command.
#[derive(Debug, Clone, PartialEq)]
pub struct Output {
    /// Text printed to stdout without `--json` (a trailing newline is added when non-empty).
    pub human: String,
    /// Value printed (pretty) with `--json`.
    pub json: Value,
}

impl Output {
    /// Build an output from both renderings.
    pub fn new(human: impl Into<String>, json: Value) -> Self {
        Self {
            human: human.into(),
            json,
        }
    }
}

/// Local clock used by commands (`TZ` respected via [`TimeZone::system`]).
#[derive(Debug, Clone)]
pub struct Clock {
    pub now: Timestamp,
    pub tz: TimeZone,
    pub today: Date,
}

impl Clock {
    /// System clock.
    #[must_use]
    pub fn system() -> Self {
        let now = Timestamp::now();
        let tz = TimeZone::system();
        let today = now.to_zoned_datetime(tz.clone()).date();
        Self { now, tz, today }
    }

    /// Local calendar date of `ts`.
    #[must_use]
    pub fn date_of(&self, ts: Timestamp) -> Date {
        ts.to_zoned_datetime(self.tz.clone()).date()
    }

    /// Local `HH:MM` of `ts`.
    #[must_use]
    pub fn hm(&self, ts: Timestamp) -> String {
        let z = ts.to_zoned_datetime(self.tz.clone());
        format!("{:02}:{:02}", z.hour(), z.minute())
    }

    /// Start of `date` (00:00 local) as a timestamp.
    #[must_use]
    pub fn start_of(&self, date: Date) -> Timestamp {
        self.tz
            .to_ambiguous_zoned_datetime(date.to_datetime(jiff::civil::Time::midnight()))
            .compatible()
            .map(|z| z.timestamp())
            .unwrap_or(self.now)
    }
}

/// Name lookups for rendering tasks.
#[derive(Debug, Default)]
pub struct Lookups {
    pub workspaces: HashMap<WorkspaceId, Workspace>,
    pub projects: HashMap<ProjectId, Project>,
    pub categories: HashMap<CategoryId, Category>,
    pub tags: HashMap<TagId, Tag>,
    /// Remote badges by external id (`PR ✓ acme/web#7`; GitHub widget cache).
    pub badges: HashMap<String, String>,
}

impl Lookups {
    /// Build lookups from entity lists.
    #[must_use]
    pub fn new(
        workspaces: &[Workspace],
        projects: &[Project],
        categories: &[Category],
        tags: &[Tag],
    ) -> Self {
        Self {
            workspaces: workspaces.iter().map(|w| (w.id, w.clone())).collect(),
            projects: projects.iter().map(|p| (p.id, p.clone())).collect(),
            categories: categories.iter().map(|c| (c.id, c.clone())).collect(),
            tags: tags.iter().map(|t| (t.id, t.clone())).collect(),
            badges: HashMap::new(),
        }
    }

    fn ws_slug(&self, id: WorkspaceId) -> String {
        self.workspaces
            .get(&id)
            .map_or_else(|| "?".to_owned(), |w| w.slug.clone())
    }

    fn tag_names(&self, task: &Task) -> Vec<String> {
        task.tags
            .iter()
            .filter_map(|id| self.tags.get(id).map(|t| t.name.clone()))
            .collect()
    }
}

/// Stable JSON object for a task.
#[must_use]
pub fn task_json(task: &Task, lk: &Lookups, clock: &Clock) -> Value {
    json!({
        "id": task.display_id.get(),
        "ulid": task.id.to_string(),
        "title": task.title,
        "description": task.description,
        "status": task.status.as_str(),
        "priority": task.priority.level(),
        "workspace": lk.ws_slug(task.workspace_id),
        "project": task.project_id.and_then(|id| lk.projects.get(&id)).map(|p| p.name.clone()),
        "category": task.category_id.and_then(|id| lk.categories.get(&id)).map(|c| c.name.clone()),
        "tags": lk.tag_names(task),
        "due_at": task.due_at.map(|t| t.to_string()),
        "due_has_time": task.due_has_time,
        "scheduled_for": task.scheduled_for.map(|d| d.to_string()),
        "start_at": task.start_at.map(|t| t.to_string()),
        "end_at": task.end_at.map(|t| t.to_string()),
        "estimate_min": task.estimate_min,
        "waiting_on": task.waiting_on,
        "urgency": (task.urgency * 100.0).round() / 100.0,
        "overdue": task.is_overdue_at(clock.now, clock.today, &clock.tz),
        "completed_at": task.completed_at.map(|t| t.to_string()),
        "external": task.external_ref.as_ref().map(|e| json!({
            "provider": e.provider,
            "account_id": e.account_id,
            "id": e.id,
            "url": e.url,
            "remote_status": e.remote_status,
            "badge": lk.badges.get(&e.id),
        })),
    })
}

/// Human due label relative to today (`today 17:00`, `tomorrow`, `2026-12-20`).
#[must_use]
pub fn due_label(task: &Task, clock: &Clock) -> Option<String> {
    let due = task.due_at?;
    let date = clock.date_of(due);
    let day = if date == clock.today {
        "today".to_owned()
    } else if Some(date) == clock.today.tomorrow().ok() {
        "tomorrow".to_owned()
    } else if Some(date) == clock.today.yesterday().ok() {
        "yesterday".to_owned()
    } else {
        date.to_string()
    };
    Some(if task.due_has_time {
        format!("{day} {}", clock.hm(due))
    } else {
        day
    })
}

/// One-line human rendering: `#12 [todo] Title @ws +proj #tag !3 due today`.
#[must_use]
pub fn task_line(task: &Task, lk: &Lookups, clock: &Clock) -> String {
    let mut out = format!(
        "#{:<4} {:<11} {}",
        task.display_id.get(),
        format!("[{}]", task.status.as_str()),
        task.title
    );
    out.push_str(&format!("  @{}", lk.ws_slug(task.workspace_id)));
    if let Some(p) = task.project_id.and_then(|id| lk.projects.get(&id)) {
        out.push_str(&format!(" +{}", p.slug));
    }
    if let Some(c) = task.category_id.and_then(|id| lk.categories.get(&id)) {
        out.push_str(&format!(" ^{}", c.name));
    }
    for t in lk.tag_names(task) {
        out.push_str(&format!(" #{t}"));
    }
    if task.priority != Priority::None {
        out.push_str(&format!(" !{}", task.priority.level()));
    }
    if let Some(due) = due_label(task, clock) {
        if task.is_overdue_at(clock.now, clock.today, &clock.tz) {
            out.push_str(&format!(" due {due} (overdue)"));
        } else {
            out.push_str(&format!(" due {due}"));
        }
    }
    if let Some(badge) = task
        .external_ref
        .as_ref()
        .and_then(|e| lk.badges.get(&e.id))
    {
        out.push_str(&format!("  [{badge}]"));
    }
    out
}

/// Format seconds as `1h05m` / `12m`.
#[must_use]
pub fn format_secs(secs: i64) -> String {
    let mins = secs.max(0) / 60;
    if mins >= 60 {
        format!("{}h{:02}m", mins / 60, mins % 60)
    } else {
        format!("{mins}m")
    }
}

/// `raw` for a terminal: without control characters other than line breaks and tabs, and without
/// the characters that change the direction of the text or hide a part of it.
#[must_use]
pub fn shown_text(raw: &str) -> String {
    let turns = |c: char| matches!(c, '\u{61C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{206F}');
    raw.chars()
        .filter(|c| matches!(c, '\n' | '\t') || !(c.is_control() || turns(*c)))
        .collect()
}

/// [`shown_text`] on one line.
#[must_use]
pub fn shown_line(raw: &str) -> String {
    shown_text(raw)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// The JSON text `json` for a terminal: what [`shown_text`] leaves out is written as an escape
/// there. It is the same value, and the terminal does not act on it.
#[must_use]
pub(crate) fn shown_json(json: &str) -> String {
    let mut shown = String::with_capacity(json.len());
    for c in json.chars() {
        if shown_text(c.encode_utf8(&mut [0; 4])).is_empty() {
            for unit in c.encode_utf16(&mut [0; 2]) {
                shown.push_str(&format!("\\u{unit:04x}"));
            }
        } else {
            shown.push(c);
        }
    }
    shown
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_for_a_terminal_keeps_its_value_and_is_only_text() {
        for c in '\0'..='\u{ffff}' {
            let json = Value::from(format!("a{c}b")).to_string();
            let shown = shown_json(&json);
            assert_eq!(shown_text(&shown), shown, "{c:?}");
            assert_eq!(
                serde_json::from_str::<String>(&shown).unwrap(),
                format!("a{c}b")
            );
        }
        let plain = "{\n  \"a\": \"\u{e9}\u{200d}\u{1f4bb}\"\n}";
        assert_eq!(shown_json(plain), plain);
    }
}
