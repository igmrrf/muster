//! Three-tier field-ownership merge for External items (SPEC §9 "System of record per field").
//!
//! - **Remote-owned** (always overwritten on pull): title, remote description, `external_ref`
//!   (`url`, `remote_status`, `synced_at`, assignment).
//! - **Muster-owned** (never touched by a pull): workspace, project, category, scheduling, time
//!   block, defer, estimate, energy, dependencies, waiting-on, local subtasks and local tags.
//! - **Shared** (remote wins unless a local status push is pending): status via the provider's
//!   status map, priority, due date, and remote labels → tags (additive; returned as names for
//!   the caller to resolve).
//!
//! Status rules: a remote status that did not change since the last pull never clobbers local
//! GTD moves; a remote `todo` never demotes local `next` / `in_progress` / `waiting` /
//! `someday`; open remote states never move a task back into Inbox, and an untriaged Inbox item
//! only leaves Inbox when it is closed remotely.

use jiff::Timestamp;
use muster_core::{Task, TaskStatus};

use crate::provider::RemoteItem;

/// Inputs beyond the two records.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MergeContext {
    /// A local status push for this task is pending / in flight.
    pub pending_status_push: bool,
    pub now: Timestamp,
}

/// Result of merging one remote item into its local task.
#[derive(Debug, Clone, PartialEq)]
pub struct Merged {
    pub task: Task,
    /// Fields that changed (for logs / tests).
    pub changed: Vec<&'static str>,
    /// Remote labels to add as tags (additive).
    pub add_labels: Vec<String>,
    /// Status changed because the item closed remotely (done / cancelled).
    pub closed_remotely: bool,
}

/// Merge `remote` into `local` (which must be the task linked to the same remote id).
#[must_use]
pub fn merge(local: &Task, remote: &RemoteItem, ctx: MergeContext) -> Merged {
    let mut task = local.clone();
    let mut changed = Vec::new();

    // Remote-owned.
    if task.title != remote.title {
        task.title.clone_from(&remote.title);
        changed.push("title");
    }
    if task.description != remote.body {
        task.description.clone_from(&remote.body);
        changed.push("description");
    }
    let previous_remote_status = local
        .external_ref
        .as_ref()
        .and_then(|e| e.remote_status.clone());
    if let Some(ext) = task.external_ref.as_mut() {
        if ext.remote_status.as_deref() != Some(remote.remote_status.as_str()) {
            ext.remote_status = Some(remote.remote_status.clone());
            changed.push("remote_status");
        }
        if ext.url != remote.url {
            ext.url.clone_from(&remote.url);
            changed.push("url");
        }
        ext.assigned_to_me = remote.assigned_to_me;
        ext.synced_at = Some(ctx.now);
    }

    // Shared: status.
    let remote_changed = previous_remote_status.as_deref() != Some(remote.remote_status.as_str());
    let mut closed_remotely = false;
    if !ctx.pending_status_push
        && remote_changed
        && let Some(target) = status_target(local.status, remote.mapped_status)
        && target != task.status
        && task.status.can_transition_to(target)
    {
        let _ = task.transition_status(target, ctx.now);
        closed_remotely = !target.is_open();
        changed.push("status");
    }

    // Shared: priority and due date (remote wins unless a local push is pending).
    if !ctx.pending_status_push {
        if let Some(p) = remote.priority
            && task.priority != p
        {
            task.priority = p;
            changed.push("priority");
        }
        if remote.due_at.is_some() && task.due_at != remote.due_at {
            task.due_at = remote.due_at;
            changed.push("due_at");
        }
    }

    Merged {
        task,
        changed,
        add_labels: remote.labels.clone(),
        closed_remotely,
    }
}

/// Local status a changed remote state maps to, or `None` to keep the local status.
#[must_use]
pub fn status_target(local: TaskStatus, mapped: TaskStatus) -> Option<TaskStatus> {
    if !mapped.is_open() {
        // Completed / merged → done; cancelled / not planned → cancelled.
        return Some(mapped);
    }
    match local {
        // Untriaged: stay in Inbox until the user triages it.
        TaskStatus::Inbox => None,
        // Reopened remotely.
        TaskStatus::Done | TaskStatus::Cancelled => Some(TaskStatus::Todo),
        // Remote "open" never demotes local GTD refinements.
        TaskStatus::Next | TaskStatus::InProgress | TaskStatus::Waiting | TaskStatus::Someday
            if mapped == TaskStatus::Todo =>
        {
            None
        }
        _ if mapped == TaskStatus::Inbox => None,
        _ => Some(mapped),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use muster_core::{DisplayId, ExternalRef, Priority, WorkspaceId};

    fn ts(s: i64) -> Timestamp {
        Timestamp::from_second(1_800_000_000 + s).unwrap()
    }

    fn local(status: TaskStatus, remote_status: &str) -> Task {
        let mut t = Task::new(
            DisplayId::new(1).unwrap(),
            "Old title",
            WorkspaceId::new(),
            ts(0),
        )
        .unwrap();
        t.status = status;
        t.external_ref = Some(ExternalRef {
            provider: "fixture".into(),
            account_id: Some("a".into()),
            id: "r1".into(),
            url: None,
            synced_at: None,
            remote_status: Some(remote_status.into()),
            assigned_to_me: true,
        });
        t
    }

    fn remote(remote_status: &str, mapped: TaskStatus) -> RemoteItem {
        RemoteItem {
            remote_id: "r1".into(),
            key: Some("acme/web#1".into()),
            title: "New title".into(),
            body: "Remote body".into(),
            url: Some("https://example.invalid/1".into()),
            remote_status: remote_status.into(),
            mapped_status: mapped,
            priority: Some(Priority::High),
            due_at: Some(ts(86_400)),
            labels: vec!["bug".into()],
            scope: "acme/web".into(),
            assigned_to_me: true,
            etag: None,
        }
    }

    fn ctx(pending: bool) -> MergeContext {
        MergeContext {
            pending_status_push: pending,
            now: ts(10),
        }
    }

    #[test]
    fn remote_owned_overwritten_muster_owned_preserved() {
        let mut l = local(TaskStatus::Todo, "open");
        let ws = WorkspaceId::new();
        l.workspace_id = ws;
        l.estimate_min = Some(45);
        l.scheduled_for = Some(jiff::civil::date(2027, 1, 2));
        l.waiting_on = Some("design".into());
        let m = merge(&l, &remote("open", TaskStatus::Todo), ctx(false));
        assert_eq!(m.task.title, "New title");
        assert_eq!(m.task.description, "Remote body");
        let ext = m.task.external_ref.as_ref().unwrap();
        assert_eq!(ext.url.as_deref(), Some("https://example.invalid/1"));
        assert_eq!(ext.synced_at, Some(ts(10)));
        assert_eq!(m.task.workspace_id, ws);
        assert_eq!(m.task.estimate_min, Some(45));
        assert_eq!(m.task.scheduled_for, Some(jiff::civil::date(2027, 1, 2)));
        assert_eq!(m.task.waiting_on.as_deref(), Some("design"));
        assert_eq!(m.add_labels, vec!["bug".to_owned()]);
        assert_eq!(m.task.priority, Priority::High);
    }

    #[test]
    fn unchanged_remote_status_keeps_local_gtd_moves() {
        let l = local(TaskStatus::Someday, "in_progress");
        let m = merge(
            &l,
            &remote("in_progress", TaskStatus::InProgress),
            ctx(false),
        );
        assert_eq!(m.task.status, TaskStatus::Someday);
    }

    #[test]
    fn remote_open_never_demotes_local_refinements() {
        for s in [
            TaskStatus::Next,
            TaskStatus::InProgress,
            TaskStatus::Waiting,
            TaskStatus::Someday,
        ] {
            let l = local(s, "closed");
            let m = merge(&l, &remote("open", TaskStatus::Todo), ctx(false));
            assert_eq!(m.task.status, s, "{s}");
        }
    }

    #[test]
    fn remote_close_and_reopen() {
        let l = local(TaskStatus::InProgress, "open");
        let m = merge(&l, &remote("closed", TaskStatus::Done), ctx(false));
        assert_eq!(m.task.status, TaskStatus::Done);
        assert!(m.closed_remotely);
        assert!(m.task.completed_at.is_some());
        let m2 = merge(&m.task, &remote("open", TaskStatus::Todo), ctx(false));
        assert_eq!(m2.task.status, TaskStatus::Todo);
        let l = local(TaskStatus::Todo, "open");
        let m = merge(
            &l,
            &remote("not_planned", TaskStatus::Cancelled),
            ctx(false),
        );
        assert_eq!(m.task.status, TaskStatus::Cancelled);
    }

    #[test]
    fn pending_push_protects_shared_fields() {
        let l = local(TaskStatus::Done, "open");
        let m = merge(
            &l,
            &remote("in_progress", TaskStatus::InProgress),
            ctx(true),
        );
        assert_eq!(m.task.status, TaskStatus::Done);
        assert_eq!(m.task.priority, Priority::None);
        // Remote-owned still updates.
        assert_eq!(m.task.title, "New title");
    }

    #[test]
    fn inbox_item_stays_until_triaged_unless_closed() {
        let l = local(TaskStatus::Inbox, "open");
        let m = merge(
            &l,
            &remote("in_progress", TaskStatus::InProgress),
            ctx(false),
        );
        assert_eq!(m.task.status, TaskStatus::Inbox);
        let m = merge(&l, &remote("closed", TaskStatus::Done), ctx(false));
        assert_eq!(m.task.status, TaskStatus::Done);
        // Triaged items are never moved back into Inbox.
        assert_eq!(status_target(TaskStatus::Todo, TaskStatus::Inbox), None);
    }
}
