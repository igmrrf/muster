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
//! GTD moves; a remote `todo` never demotes local `next` / `someday`, nor `in_progress` /
//! `waiting` unless the remote itself moved back from a state mapped to `in_progress` /
//! `waiting` (remote change wins, ticket 28 P-103); open remote states never move a task back into Inbox, and an untriaged Inbox item
//! only leaves Inbox when it is closed remotely.
//!
//! A remote status change that a pending local push holds back is **deferred**, not dropped:
//! `remote_status` keeps the last-synced value (so the change is still "new" on a later pull)
//! and [`Merged::deferred_status`] tells the engine to keep the old cursor, so the next pull
//! re-delivers the item and the remote state wins once the push has landed (SPEC §9 "Shared …
//! remote updates on pull unless a pending outbox push … exists").

use jiff::Timestamp;
use muster_core::{Task, TaskStatus};

use crate::provider::RemoteItem;

/// Note a full reconcile records on tasks reassigned away from the user.
pub const REASSIGNED_NOTE: &str = "Reassigned remotely";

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
    /// A remote status change was held back by a pending local push; `remote_status` was kept
    /// at its last-synced value so a later pull applies it.
    pub deferred_status: bool,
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
    let previous_mapped = local.external_ref.as_ref().and_then(|e| e.remote_mapped);
    if let Some(ext) = task.external_ref.as_mut() {
        if ext.remote_status.as_deref() != Some(remote.remote_status.as_str()) {
            ext.remote_status = Some(remote.remote_status.clone());
            changed.push("remote_status");
        }
        ext.remote_mapped = Some(remote.mapped_status);
        if ext.url != remote.url {
            ext.url.clone_from(&remote.url);
            changed.push("url");
        }
        ext.assigned_to_me = remote.assigned_to_me;
        ext.synced_at = Some(ctx.now);
    }

    // Shared: status.
    let remote_changed = previous_remote_status.as_deref() != Some(remote.remote_status.as_str());
    // Reassigned back after a reconcile cancelled it (or parked it in `waiting`): reopen the
    // same task by its remote id instead of duplicating it (SPEC §9).
    let reassigned_back = remote.assigned_to_me
        && remote.mapped_status.is_open()
        && local
            .external_ref
            .as_ref()
            .is_some_and(|e| !e.assigned_to_me);
    if reassigned_back && task.waiting_on.as_deref() == Some(REASSIGNED_NOTE) {
        task.waiting_on = None;
        changed.push("waiting_on");
    }
    let mut closed_remotely = false;
    let mut deferred_status = false;
    if (remote_changed || (reassigned_back && local.status == TaskStatus::Cancelled))
        && let Some(target) = status_target_after(
            local.status,
            remote.mapped_status,
            previous_mapped.filter(|_| remote_changed),
        )
        && target != task.status
        && task.status.can_transition_to(target)
    {
        if ctx.pending_status_push {
            // Local wins for now, but the remote change must not be recorded as seen: keep the
            // last-synced `remote_status` so the next pull detects it again.
            deferred_status = true;
            if let Some(ext) = task.external_ref.as_mut() {
                ext.remote_status.clone_from(&previous_remote_status);
                ext.remote_mapped = previous_mapped;
            }
            changed.retain(|f| *f != "remote_status");
        } else {
            let _ = task.transition_status(target, ctx.now);
            closed_remotely = !target.is_open();
            changed.push("status");
        }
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
        deferred_status,
    }
}

/// [`status_target`] for a remote state that changed from one that mapped to `previous`
/// (`None` = unknown, or the remote state did not change).
///
/// Remote change wins (ticket 28 P-103): when the remote moved from a state that mapped to
/// `in_progress` / `waiting` back to a `todo` state (In Progress → To Do), a local
/// `in_progress` / `waiting` is demoted to `todo`. Local-only `next` / `someday` moves, unchanged
/// remote states and moves within the todo family (Backlog → To Do) stay protected.
#[must_use]
pub fn status_target_after(
    local: TaskStatus,
    mapped: TaskStatus,
    previous: Option<TaskStatus>,
) -> Option<TaskStatus> {
    if mapped == TaskStatus::Todo
        && matches!(local, TaskStatus::InProgress | TaskStatus::Waiting)
        && matches!(previous, Some(TaskStatus::InProgress | TaskStatus::Waiting))
    {
        return Some(TaskStatus::Todo);
    }
    status_target(local, mapped)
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
            remote_mapped: None,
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
    fn pending_push_defers_remote_status_instead_of_recording_it() {
        // Started locally (status push pending) while the issue was closed remotely.
        let l = local(TaskStatus::InProgress, "open");
        let m = merge(&l, &remote("closed:completed", TaskStatus::Done), ctx(true));
        assert_eq!(m.task.status, TaskStatus::InProgress);
        assert!(m.deferred_status);
        assert!(!m.closed_remotely);
        let ext = m.task.external_ref.as_ref().unwrap();
        assert_eq!(
            ext.remote_status.as_deref(),
            Some("open"),
            "change kept unseen"
        );
        assert!(!m.changed.contains(&"remote_status"));
        // Once the push has landed, the same remote state is still a change and wins.
        let m2 = merge(
            &m.task,
            &remote("closed:completed", TaskStatus::Done),
            ctx(false),
        );
        assert_eq!(m2.task.status, TaskStatus::Done);
        assert!(m2.closed_remotely);
        assert!(!m2.deferred_status);
        assert_eq!(
            m2.task
                .external_ref
                .as_ref()
                .unwrap()
                .remote_status
                .as_deref(),
            Some("closed:completed")
        );
    }

    #[test]
    fn pending_push_records_remote_status_when_nothing_is_held_back() {
        // Closed locally (close push pending) and remotely: no conflict, record it.
        let l = local(TaskStatus::Done, "open");
        let m = merge(&l, &remote("closed:completed", TaskStatus::Done), ctx(true));
        assert!(!m.deferred_status);
        assert_eq!(
            m.task
                .external_ref
                .as_ref()
                .unwrap()
                .remote_status
                .as_deref(),
            Some("closed:completed")
        );
    }

    /// Ticket 28 P-103: remote change wins for a real In Progress → To Do move.
    #[test]
    fn p103_remote_move_back_to_todo_demotes_in_progress_and_waiting() {
        for s in [TaskStatus::InProgress, TaskStatus::Waiting] {
            let mut l = local(s, "In Progress");
            l.external_ref.as_mut().unwrap().remote_mapped = Some(TaskStatus::InProgress);
            let m = merge(&l, &remote("To Do", TaskStatus::Todo), ctx(false));
            assert_eq!(m.task.status, TaskStatus::Todo, "{s}");
            assert_eq!(
                m.task.external_ref.as_ref().unwrap().remote_mapped,
                Some(TaskStatus::Todo)
            );
        }
        // Local-only next / someday stay protected.
        for s in [TaskStatus::Next, TaskStatus::Someday] {
            let mut l = local(s, "In Progress");
            l.external_ref.as_mut().unwrap().remote_mapped = Some(TaskStatus::InProgress);
            let m = merge(&l, &remote("To Do", TaskStatus::Todo), ctx(false));
            assert_eq!(m.task.status, s);
        }
        // Same-family (Backlog → To Do) and unknown previous mapping keep the protection.
        let mut l = local(TaskStatus::InProgress, "Backlog");
        l.external_ref.as_mut().unwrap().remote_mapped = Some(TaskStatus::Todo);
        let m = merge(&l, &remote("To Do", TaskStatus::Todo), ctx(false));
        assert_eq!(m.task.status, TaskStatus::InProgress);
        let l = local(TaskStatus::InProgress, "In Progress");
        let m = merge(&l, &remote("To Do", TaskStatus::Todo), ctx(false));
        assert_eq!(m.task.status, TaskStatus::InProgress);
        // A pending local push still defers it, keeping the old mapping.
        let mut l = local(TaskStatus::InProgress, "In Progress");
        l.external_ref.as_mut().unwrap().remote_mapped = Some(TaskStatus::InProgress);
        let m = merge(&l, &remote("To Do", TaskStatus::Todo), ctx(true));
        assert_eq!(m.task.status, TaskStatus::InProgress);
        assert!(m.deferred_status);
        assert_eq!(
            m.task.external_ref.as_ref().unwrap().remote_mapped,
            Some(TaskStatus::InProgress)
        );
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
