//! The three fixed resources. Each is a JSON document built by the same code as its tool.

use serde_json::{Value, json};

use crate::read;
use crate::tools::{Ctx, ToolResult};

struct ResourceDef {
    uri: &'static str,
    name: &'static str,
    description: &'static str,
    read: fn(&Ctx<'_>) -> ToolResult,
}

const RESOURCES: &[ResourceDef] = &[
    ResourceDef {
        uri: "muster://today",
        name: "Today",
        description: "Today's agenda: overdue, due, scheduled, events, finished tasks, next task and the running timer.",
        read: read::today,
    },
    ResourceDef {
        uri: "muster://focus/current",
        name: "Current focus",
        description: "The running timer and focus session, if any.",
        read: read::focus,
    },
    ResourceDef {
        uri: "muster://workspaces",
        name: "Workspaces",
        description: "The exposed workspaces with their projects and open task counts.",
        read: read::workspaces,
    },
];

/// The `resources/list` entries.
pub(crate) fn list() -> Vec<Value> {
    RESOURCES
        .iter()
        .map(|r| {
            json!({
                "uri": r.uri,
                "name": r.name,
                "description": r.description,
                "mimeType": "application/json",
            })
        })
        .collect()
}

/// Read `uri`; `None` when the server does not serve it.
pub(crate) fn read(ctx: &Ctx<'_>, uri: &str) -> Option<ToolResult> {
    RESOURCES
        .iter()
        .find(|r| r.uri == uri)
        .map(|r| (r.read)(ctx))
}
