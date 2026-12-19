//! Load a [`SummaryData`] snapshot from SQLite for a kind's own period (SPEC §10.1; P-99: each
//! feature loads the events of its period, never whatever range a screen last displayed).

use std::collections::{BTreeMap, HashMap};

use jiff::Timestamp;
use jiff::tz::TimeZone;
use muster_core::{Context, TaskId, WorkspaceId};
use muster_store::report::report_entries;
use muster_store::{EventsRepo, StoreError, TaskFilter, TasksRepo, WorkspacesRepo};
use rusqlite::Connection;

use super::summary::{DigestItem, SummaryData, SummaryKind, period};

/// Snapshot for `kind` at `now` under `context`. `feed_items` / `interests` are only used by
/// the digest (callers that render feeds pass them in; this crate does not read feeds).
pub fn gather(
    conn: &Connection,
    kind: SummaryKind,
    now: Timestamp,
    tz: &TimeZone,
    context: Context,
    feed_items: Vec<DigestItem>,
    interests: Vec<String>,
) -> Result<SummaryData, StoreError> {
    let period = period(kind, now, tz);
    let workspaces = WorkspacesRepo::list(conn)?;
    let tasks = TasksRepo::list(conn, &TaskFilter::default())?;
    let events = if kind == SummaryKind::Digest {
        Vec::new()
    } else {
        EventsRepo::list_range(conn, period.events_from, period.events_to)?
            .into_iter()
            .filter(|e| e.end > period.events_from && e.start < period.events_to)
            .collect()
    };
    let task_ws: HashMap<TaskId, WorkspaceId> =
        tasks.iter().map(|t| (t.id, t.workspace_id)).collect();
    let mut tracked: BTreeMap<String, (WorkspaceId, i64)> = BTreeMap::new();
    if kind != SummaryKind::Digest {
        for e in report_entries(conn, period.from, period.to.max(period.from), now)? {
            if let Some(ws) = task_ws.get(&e.task_id) {
                tracked.entry(ws.to_string()).or_insert((*ws, 0)).1 += e.secs_in_window;
            }
        }
    }
    let (feed_items, interests) = if kind == SummaryKind::Digest {
        (feed_items, interests)
    } else {
        (Vec::new(), Vec::new())
    };
    Ok(SummaryData {
        kind,
        period,
        now,
        tz: tz.clone(),
        workspaces,
        context,
        tasks,
        events,
        tracked: tracked.into_values().collect(),
        feed_items,
        interests,
    })
}
