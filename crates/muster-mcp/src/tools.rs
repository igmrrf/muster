//! The tool table: names, descriptions, input schemas and handlers, plus argument checking.
//!
//! Each tool's JSON Schema is the single description of its arguments: `tools/list` publishes
//! it, and a call is rejected when it names a property the schema does not have.

use std::collections::{HashMap, HashSet};

use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::TimeZone;
use muster_core::urgency::{UrgencyContext, compute_urgency};
use muster_core::{TagId, Task, TaskId};
use muster_store::{Store, StoreError, TagsRepo, TaskFilter, TasksRepo};
use rusqlite::Connection;
use serde_json::{Map, Value, json};

use crate::Settings;
use crate::visibility::Visibility;
use crate::{read, write};

/// The moment a request is handled at, in the user's time zone.
#[derive(Debug, Clone)]
pub struct Clock {
    pub now: Timestamp,
    pub tz: TimeZone,
    pub today: Date,
}

impl Clock {
    /// The system clock and time zone.
    #[must_use]
    pub fn system() -> Self {
        Self::at(Timestamp::now(), TimeZone::system())
    }

    /// A fixed moment (tests).
    #[must_use]
    pub fn at(now: Timestamp, tz: TimeZone) -> Self {
        let today = now.to_zoned_datetime(tz.clone()).date();
        Self { now, tz, today }
    }

    pub(crate) fn date_of(&self, ts: Timestamp) -> Date {
        ts.to_zoned_datetime(self.tz.clone()).date()
    }

    pub(crate) fn hm(&self, ts: Timestamp) -> String {
        let z = ts.to_zoned_datetime(self.tz.clone());
        format!("{:02}:{:02}", z.hour(), z.minute())
    }

    /// 00:00 local on `date`.
    pub(crate) fn start_of(&self, date: Date) -> Timestamp {
        self.tz
            .to_ambiguous_zoned_datetime(date.to_datetime(jiff::civil::Time::midnight()))
            .compatible()
            .map_or(self.now, |z| z.timestamp())
    }
}

/// Why a tool call did not produce a result.
#[derive(Debug)]
pub enum ToolError {
    /// The arguments break the tool's schema: answered with JSON-RPC `-32602`.
    InvalidParams(String),
    /// The call was well formed but could not be carried out: a result with `isError: true`.
    Failed(String),
}

impl ToolError {
    pub(crate) fn failed(message: impl Into<String>) -> Self {
        Self::Failed(message.into())
    }
}

impl From<StoreError> for ToolError {
    fn from(e: StoreError) -> Self {
        match e {
            // Validation messages about the caller's own input (empty title, bad transition).
            StoreError::Domain(d) => Self::Failed(d.to_string()),
            other => {
                // Storage detail stays on stderr: it can name rows the caller may not see.
                eprintln!("muster mcp: storage error: {other}");
                Self::Failed("storage error".to_owned())
            }
        }
    }
}

pub(crate) type ToolResult = Result<Value, ToolError>;

/// The one message for a task the caller cannot reach, whether it is missing, deleted or in a
/// hidden workspace.
pub(crate) const TASK_NOT_FOUND: &str = "task not found";

/// Everything a handler needs for one call.
pub(crate) struct Ctx<'a> {
    pub store: &'a mut Store,
    pub settings: &'a Settings,
    pub vis: Visibility,
    pub clock: Clock,
    /// Set by a handler once it has changed the database.
    pub mutated: bool,
}

impl Ctx<'_> {
    pub(crate) fn conn(&self) -> &Connection {
        self.store.connection()
    }

    /// Live tasks of the exposed workspaces, as if nothing else existed: links to tasks the
    /// caller cannot see are dropped and urgency is scored from the visible tasks alone. The
    /// stored score counts hidden dependencies, so showing it would reveal them.
    ///
    /// For reading only. A task that is written back must come from [`Self::find_task`], which
    /// keeps every link.
    pub(crate) fn visible_tasks(&self) -> Result<Vec<Task>, ToolError> {
        let mut tasks: Vec<Task> = TasksRepo::list(self.conn(), &TaskFilter::default())?
            .into_iter()
            .filter(|t| !t.is_deleted() && self.vis.allows(t.workspace_id))
            .collect();
        let ids: HashSet<TaskId> = tasks.iter().map(|t| t.id).collect();
        for task in &mut tasks {
            task.depends_on.retain(|id| ids.contains(id));
            task.parent_id = task.parent_id.filter(|id| ids.contains(id));
        }
        let tags: HashMap<TagId, String> = TagsRepo::list(self.conn())?
            .into_iter()
            .map(|t| (t.id, t.name))
            .collect();
        let open = muster_core::open_task_ids(&tasks);
        let blocking = muster_core::urgency::blocking_task_ids(&tasks);
        for task in &mut tasks {
            let tag_names: Vec<String> = task
                .tags
                .iter()
                .filter_map(|id| tags.get(id).cloned())
                .collect();
            let scope = UrgencyContext {
                now: self.clock.now,
                today: self.clock.today,
                open_task_ids: &open,
                is_blocking: blocking.contains(&task.id),
                tag_names: &tag_names,
            };
            task.urgency = compute_urgency(task, &scope, &self.settings.urgency).total;
        }
        Ok(tasks)
    }

    /// Resolve a task reference (`12`, `"12"`, `"#12"` or a ULID) to a live, visible task, as
    /// stored.
    pub(crate) fn find_task(&self, reference: &TaskRef) -> Result<Task, ToolError> {
        let found = match reference {
            TaskRef::Display(n) => match muster_core::DisplayId::new(*n) {
                Ok(id) => TasksRepo::get_by_display_id(self.conn(), id)?,
                Err(_) => None,
            },
            TaskRef::Ulid(id) => TasksRepo::get(self.conn(), *id)?,
            TaskRef::Unparsed => None,
        };
        found
            .filter(|t| !t.is_deleted() && self.vis.allows(t.workspace_id))
            .ok_or_else(|| ToolError::failed(TASK_NOT_FOUND))
    }
}

/// A task reference as given by the caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TaskRef {
    Display(u64),
    Ulid(muster_core::TaskId),
    /// Well typed but not an id: resolves to nothing, like any other missing task.
    Unparsed,
}

/// One tool.
pub(crate) struct ToolDef {
    pub name: &'static str,
    /// Mutates the database: hidden and refused while `read_only = true`.
    pub write: bool,
    pub description: &'static str,
    pub schema: fn() -> Value,
    pub run: fn(&mut Ctx<'_>, &Args<'_>) -> ToolResult,
}

fn object(properties: Value, required: &[&str]) -> Value {
    json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false,
    })
}

fn task_id_schema() -> Value {
    json!({
        "type": ["integer", "string"],
        "description": "Task id: the number shown as #12 (12, \"12\" or \"#12\") or the task's ULID.",
    })
}

/// Every tool, read tools first.
pub(crate) const TOOLS: &[ToolDef] = &[
    ToolDef {
        name: "list_tasks",
        write: false,
        description: "List tasks matching a Muster query (e.g. `status:open @personal #review due:<=eow priority:>=high text:\"phrase\"`). Without a status term only open tasks are returned.",
        schema: || {
            object(
                json!({
                    "query": { "type": "string", "description": "Muster query expression; empty lists open tasks." },
                    "sort": { "type": "string", "enum": ["urgency", "due", "priority", "position", "completed"], "description": "Order of the result (default urgency)." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": read::MAX_LIST_LIMIT, "description": "Maximum number of tasks (default 50)." },
                }),
                &[],
            )
        },
        run: read::list_tasks,
    },
    ToolDef {
        name: "get_task",
        write: false,
        description: "Get one task with its description, dependencies, subtasks and tracked time.",
        schema: || object(json!({ "id": task_id_schema() }), &["id"]),
        run: read::get_task,
    },
    ToolDef {
        name: "get_today",
        write: false,
        description: "Today's agenda: overdue, due today, scheduled today, calendar events, tasks finished today, the suggested next task and the running timer.",
        schema: || object(json!({}), &[]),
        run: read::get_today,
    },
    ToolDef {
        name: "get_calendar",
        write: false,
        description: "Calendar agenda (events, task time blocks, scheduled tasks) for one or more days.",
        schema: || {
            object(
                json!({
                    "from": { "type": "string", "description": "First day: YYYY-MM-DD, today or tomorrow (default today)." },
                    "days": { "type": "integer", "minimum": 1, "maximum": read::MAX_CALENDAR_DAYS, "description": "Number of days (default 1)." },
                }),
                &[],
            )
        },
        run: read::get_calendar,
    },
    ToolDef {
        name: "search",
        write: false,
        description: "Full-text search over task titles and descriptions, calendar event titles and locations, and cached feed items.",
        schema: || {
            object(
                json!({
                    "query": { "type": "string", "description": "Words to search for; every word must match (prefix match)." },
                    "kinds": { "type": "array", "items": { "type": "string", "enum": ["task", "event", "feed"] }, "description": "Restrict the search to these kinds (default all three)." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": read::MAX_SEARCH_LIMIT, "description": "Maximum hits per kind (default 10)." },
                }),
                &["query"],
            )
        },
        run: read::search,
    },
    ToolDef {
        name: "get_summary",
        write: false,
        description: "Deterministic summary of a period: finished, in progress, due, overdue and waiting tasks, events and tracked time per workspace. No AI is involved.",
        schema: || {
            object(
                json!({
                    "period": { "type": "string", "enum": ["daily", "weekly", "standup"], "description": "daily = today (default), weekly = this Monday-Sunday week, standup = yesterday and today." },
                }),
                &[],
            )
        },
        run: read::get_summary,
    },
    ToolDef {
        name: "list_workspaces",
        write: false,
        description: "List the workspaces this server exposes, with their projects and open task counts.",
        schema: || object(json!({}), &[]),
        run: read::list_workspaces,
    },
    ToolDef {
        name: "propose_plan",
        write: false,
        description: "Run the deterministic planner and return its proposal of time blocks. Nothing is written; the user applies a proposal in Muster.",
        schema: || {
            object(
                json!({
                    "day": { "type": "string", "description": "Day to plan: YYYY-MM-DD, today or tomorrow (default today)." },
                    "week": { "type": "boolean", "description": "Plan the Monday-Sunday week containing the day instead of one day." },
                }),
                &[],
            )
        },
        run: read::propose_plan,
    },
    ToolDef {
        name: "create_task",
        write: true,
        description: "Create a task from quick-add text, e.g. `Review webhook PR @personal +payments #review !3 due:fri 5pm ~45m`. Unknown #tags are created; an unknown @workspace, +project or ^category is refused.",
        schema: || {
            object(
                json!({
                    "text": { "type": "string", "description": "Quick-add text: title plus optional @workspace +project ^category #tag !priority due: sched: ~estimate every: tokens." },
                }),
                &["text"],
            )
        },
        run: write::create_task,
    },
    ToolDef {
        name: "update_task",
        write: true,
        description: "Change fields of a task. Only the given fields change. A task cannot be moved to another workspace.",
        schema: || {
            object(
                json!({
                    "id": task_id_schema(),
                    "title": { "type": "string" },
                    "description": { "type": "string", "description": "Markdown description (replaces the current one)." },
                    "status": { "type": "string", "enum": ["inbox", "todo", "next", "in_progress", "waiting", "someday", "done", "cancelled"] },
                    "priority": { "type": "integer", "minimum": 0, "maximum": 4, "description": "0 none, 1 low, 2 medium, 3 high, 4 urgent." },
                    "due": { "type": ["string", "null"], "description": "Due date in quick-add form (`2026-12-20`, `fri 5pm`, `+3d`, `eow`); null clears it." },
                    "scheduled": { "type": ["string", "null"], "description": "Do-on date in quick-add form (`2026-12-20`, `mon`, `tomorrow`); null clears it." },
                    "tags": { "type": "array", "items": { "type": "string" }, "description": "Replaces all tags; unknown tags are created." },
                    "project": { "type": ["string", "null"], "description": "Existing project of the task's workspace; null clears it." },
                    "category": { "type": ["string", "null"], "description": "Existing category; null clears it." },
                }),
                &["id"],
            )
        },
        run: write::update_task,
    },
    ToolDef {
        name: "complete_task",
        write: true,
        description: "Mark a task done. Completing a recurring task creates its next occurrence.",
        schema: || object(json!({ "id": task_id_schema() }), &["id"]),
        run: write::complete_task,
    },
    ToolDef {
        name: "start_timer",
        write: true,
        description: "Start the timer on a task and set it in progress. Any other running timer is stopped.",
        schema: || object(json!({ "id": task_id_schema() }), &["id"]),
        run: write::start_timer,
    },
    ToolDef {
        name: "stop_timer",
        write: true,
        description: "Stop the running timer, if any.",
        schema: || object(json!({}), &[]),
        run: write::stop_timer,
    },
    ToolDef {
        name: "log_time",
        write: true,
        description: "Log finished work on a task: a time entry of the given length ending now.",
        schema: || {
            object(
                json!({
                    "id": task_id_schema(),
                    "minutes": { "type": "integer", "minimum": 1, "maximum": write::MAX_LOG_MINUTES, "description": "Minutes worked." },
                    "note": { "type": "string", "description": "Optional note stored with the entry." },
                }),
                &["id", "minutes"],
            )
        },
        run: write::log_time,
    },
];

/// Find a callable tool. A write tool does not exist while the server is read-only.
pub(crate) fn find(name: &str, read_only: bool) -> Option<&'static ToolDef> {
    TOOLS
        .iter()
        .find(|t| t.name == name && !(read_only && t.write))
}

/// The `tools/list` entries.
pub(crate) fn list(read_only: bool) -> Vec<Value> {
    TOOLS
        .iter()
        .filter(|t| !(read_only && t.write))
        .map(|t| {
            json!({
                "name": t.name,
                "description": t.description,
                "inputSchema": (t.schema)(),
                "annotations": {
                    "readOnlyHint": !t.write,
                    "destructiveHint": false,
                    "openWorldHint": false,
                },
            })
        })
        .collect()
}

/// Checked view of a call's `arguments`.
pub(crate) struct Args<'a> {
    map: &'a Map<String, Value>,
}

impl<'a> Args<'a> {
    /// Accept `arguments` when it only names properties of `schema` and has every required one.
    pub(crate) fn check(map: &'a Map<String, Value>, schema: &Value) -> Result<Self, ToolError> {
        let known = schema["properties"].as_object();
        for key in map.keys() {
            if !known.is_some_and(|p| p.contains_key(key)) {
                return Err(ToolError::InvalidParams(format!(
                    "unknown argument `{key}`"
                )));
            }
        }
        for required in schema["required"].as_array().into_iter().flatten() {
            let key = required.as_str().unwrap_or_default();
            if map.get(key).is_none_or(Value::is_null) {
                return Err(ToolError::InvalidParams(format!(
                    "missing argument `{key}`"
                )));
            }
        }
        Ok(Self { map })
    }

    fn wrong(key: &str, expected: &str) -> ToolError {
        ToolError::InvalidParams(format!("argument `{key}` must be {expected}"))
    }

    /// Optional string; `null` is treated as absent.
    pub(crate) fn opt_str(&self, key: &str) -> Result<Option<&'a str>, ToolError> {
        match self.map.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) => Ok(Some(s)),
            Some(_) => Err(Self::wrong(key, "a string")),
        }
    }

    /// Required string.
    pub(crate) fn str(&self, key: &str) -> Result<&'a str, ToolError> {
        self.opt_str(key)?
            .ok_or_else(|| Self::wrong(key, "a string"))
    }

    /// A string that may be cleared: `None` = absent, `Some(None)` = `null`.
    pub(crate) fn nullable_str(&self, key: &str) -> Result<Option<Option<&'a str>>, ToolError> {
        match self.map.get(key) {
            None => Ok(None),
            Some(Value::Null) => Ok(Some(None)),
            Some(Value::String(s)) => Ok(Some(Some(s))),
            Some(_) => Err(Self::wrong(key, "a string or null")),
        }
    }

    /// Optional integer within `min..=max`.
    pub(crate) fn opt_int(&self, key: &str, min: u64, max: u64) -> Result<Option<u64>, ToolError> {
        match self.map.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(v) => v
                .as_u64()
                .filter(|n| (min..=max).contains(n))
                .map(Some)
                .ok_or_else(|| Self::wrong(key, &format!("an integer from {min} to {max}"))),
        }
    }

    /// Optional boolean.
    pub(crate) fn opt_bool(&self, key: &str) -> Result<Option<bool>, ToolError> {
        match self.map.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::Bool(b)) => Ok(Some(*b)),
            Some(_) => Err(Self::wrong(key, "a boolean")),
        }
    }

    /// Optional array of strings.
    pub(crate) fn opt_str_list(&self, key: &str) -> Result<Option<Vec<&'a str>>, ToolError> {
        match self.map.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::Array(items)) => items
                .iter()
                .map(|v| v.as_str())
                .collect::<Option<Vec<_>>>()
                .map(Some)
                .ok_or_else(|| Self::wrong(key, "an array of strings")),
            Some(_) => Err(Self::wrong(key, "an array of strings")),
        }
    }

    /// Required task reference: an integer or a string.
    pub(crate) fn task_ref(&self, key: &str) -> Result<TaskRef, ToolError> {
        match self.map.get(key) {
            Some(Value::Number(n)) => n
                .as_u64()
                .map(TaskRef::Display)
                .ok_or_else(|| Self::wrong(key, "a positive integer or a string")),
            Some(Value::String(s)) => {
                let trimmed = s.trim().trim_start_matches('#');
                Ok(if let Ok(n) = trimmed.parse::<u64>() {
                    TaskRef::Display(n)
                } else if let Ok(id) = trimmed.parse::<muster_core::TaskId>() {
                    TaskRef::Ulid(id)
                } else {
                    TaskRef::Unparsed
                })
            }
            _ => Err(Self::wrong(key, "a positive integer or a string")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_schema_is_a_closed_object_whose_required_keys_exist() {
        for tool in TOOLS {
            let schema = (tool.schema)();
            assert_eq!(schema["type"], "object", "{}", tool.name);
            assert_eq!(schema["additionalProperties"], false, "{}", tool.name);
            let props = schema["properties"].as_object().unwrap();
            for key in schema["required"].as_array().unwrap() {
                assert!(props.contains_key(key.as_str().unwrap()), "{}", tool.name);
            }
        }
    }

    #[test]
    fn tool_names_are_unique_and_six_are_writes() {
        let mut names: Vec<_> = TOOLS.iter().map(|t| t.name).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), TOOLS.len());
        assert_eq!(TOOLS.iter().filter(|t| t.write).count(), 6);
        assert_eq!(list(true).len(), 8);
        assert_eq!(list(false).len(), 14);
    }
}
