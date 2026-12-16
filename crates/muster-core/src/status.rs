//! Fixed 8-status workflow and derived-only `blocked` helper (§5.4, ADR-0002).

use std::collections::HashSet;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::error::DomainError;
use crate::id::TaskId;
use crate::task::Task;

/// Fixed set of 8 stored task statuses in Muster v1 (§5.4, ADR-0002).
///
/// `blocked` is intentionally NOT a variant of this enum; it is strictly derived
/// at read/evaluation time from open `depends_on` tasks via [`is_blocked`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    /// Captured, not yet triaged.
    #[default]
    Inbox,
    /// Accepted, not started.
    Todo,
    /// Chosen for soon (GTD "next action").
    Next,
    /// Actively working; at most one task may have a running timer.
    InProgress,
    /// Delegated or blocked on someone/something external (`waiting_on`).
    Waiting,
    /// Parked; hidden from default views.
    Someday,
    /// Completed (`x` key).
    Done,
    /// Won't do (retains task history and logged time).
    Cancelled,
}

impl TaskStatus {
    /// All 8 stored v1 statuses in canonical workflow order.
    pub const ALL: [Self; 8] = [
        Self::Inbox,
        Self::Todo,
        Self::Next,
        Self::InProgress,
        Self::Waiting,
        Self::Someday,
        Self::Done,
        Self::Cancelled,
    ];

    /// Return `true` for terminal statuses (`done` or `cancelled`).
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Done | Self::Cancelled)
    }

    /// Return `true` for any non-terminal status (counts as an open dependency).
    #[must_use]
    pub const fn is_open(self) -> bool {
        !self.is_terminal()
    }

    /// Return `true` if transitioning from `self` to `target` is valid under §5.4.
    ///
    /// Rules:
    /// - Staying in the same status is an idempotent no-op (`true`).
    /// - Any status may transition to `cancelled` (`any -> cancelled`).
    /// - `done` and `cancelled` may only reopen to `todo` (`done/cancelled -> todo`).
    /// - `inbox` may triage to any non-inbox status.
    /// - Active/parked open statuses (`todo`, `next`, `in_progress`, `waiting`, `someday`) may
    ///   transition among themselves or to `done`/`cancelled`, but not back to `inbox`.
    #[must_use]
    pub const fn can_transition_to(self, target: Self) -> bool {
        if self as u8 == target as u8 {
            return true;
        }
        if matches!(target, Self::Cancelled) {
            return true;
        }
        match self {
            Self::Done | Self::Cancelled => matches!(target, Self::Todo),
            Self::Inbox => true,
            Self::Todo | Self::Next | Self::InProgress | Self::Waiting | Self::Someday => {
                !matches!(target, Self::Inbox)
            }
        }
    }

    /// Validate a status transition, returning [`DomainError::InvalidStatusTransition`] on error.
    pub fn validate_transition(self, target: Self) -> Result<(), DomainError> {
        if self.can_transition_to(target) {
            Ok(())
        } else {
            Err(DomainError::InvalidStatusTransition {
                from: self,
                to: target,
            })
        }
    }

    /// Canonical snake_case representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Inbox => "inbox",
            Self::Todo => "todo",
            Self::Next => "next",
            Self::InProgress => "in_progress",
            Self::Waiting => "waiting",
            Self::Someday => "someday",
            Self::Done => "done",
            Self::Cancelled => "cancelled",
        }
    }
}

impl fmt::Display for TaskStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for TaskStatus {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "inbox" => Ok(Self::Inbox),
            "todo" => Ok(Self::Todo),
            "next" => Ok(Self::Next),
            "in_progress" | "in-progress" | "inprogress" => Ok(Self::InProgress),
            "waiting" => Ok(Self::Waiting),
            "someday" => Ok(Self::Someday),
            "done" => Ok(Self::Done),
            "cancelled" | "canceled" => Ok(Self::Cancelled),
            _ => Err(DomainError::InvalidStatus {
                value: s.to_owned(),
            }),
        }
    }
}

/// Collect the IDs of all non-deleted tasks whose status is open (not `done`/`cancelled`).
#[must_use]
pub fn open_task_ids(tasks: &[Task]) -> HashSet<TaskId> {
    tasks
        .iter()
        .filter(|t| !t.is_deleted() && t.status.is_open())
        .map(|t| t.id)
        .collect()
}

/// Compute the derived-only `blocked` state for `task` given the set of currently open task IDs
/// (§5.4, ADR-0002, AC3).
///
/// Returns `true` iff `task.depends_on` contains at least one task ID present in `open_dep_ids`
/// (i.e. a dependency whose status is neither `done` nor `cancelled`).
#[must_use]
pub fn is_blocked(task: &Task, open_dep_ids: &HashSet<TaskId>) -> bool {
    task.depends_on
        .iter()
        .any(|dep_id| open_dep_ids.contains(dep_id))
}

/// Compute derived `blocked` directly from a dependency status lookup closure (AC3).
#[must_use]
pub fn is_blocked_by_statuses(
    task: &Task,
    mut status_of: impl FnMut(&TaskId) -> Option<TaskStatus>,
) -> bool {
    task.depends_on
        .iter()
        .any(|dep_id| status_of(dep_id).is_some_and(TaskStatus::is_open))
}

#[cfg(test)]
mod tests {
    use jiff::Timestamp;

    use super::*;
    use crate::id::{DisplayId, WorkspaceId};

    #[test]
    fn ac3_fixed_eight_statuses_and_blocked_not_parseable() {
        assert_eq!(TaskStatus::ALL.len(), 8);
        assert!("blocked".parse::<TaskStatus>().is_err());
        let json_res: Result<TaskStatus, _> = serde_json::from_str("\"blocked\"");
        assert!(json_res.is_err());

        for status in TaskStatus::ALL {
            let s = status.as_str();
            assert_eq!(s.parse::<TaskStatus>().unwrap(), status);
        }
    }

    #[test]
    fn status_transitions_follow_spec_workflow() {
        // Reopen from Done / Cancelled only goes to Todo (plus Cancelled from Done).
        assert!(TaskStatus::Done.can_transition_to(TaskStatus::Todo));
        assert!(TaskStatus::Cancelled.can_transition_to(TaskStatus::Todo));
        assert!(!TaskStatus::Done.can_transition_to(TaskStatus::InProgress));
        assert!(!TaskStatus::Cancelled.can_transition_to(TaskStatus::Next));
        assert!(!TaskStatus::Done.can_transition_to(TaskStatus::Inbox));

        // Any status can be cancelled.
        for status in TaskStatus::ALL {
            assert!(status.can_transition_to(TaskStatus::Cancelled));
        }

        // Open non-inbox statuses cannot return to inbox.
        assert!(!TaskStatus::Todo.can_transition_to(TaskStatus::Inbox));
        assert!(!TaskStatus::Next.can_transition_to(TaskStatus::Inbox));

        // Normal progression works.
        assert!(TaskStatus::Inbox.can_transition_to(TaskStatus::Todo));
        assert!(TaskStatus::Todo.can_transition_to(TaskStatus::Next));
        assert!(TaskStatus::Next.can_transition_to(TaskStatus::InProgress));
        assert!(TaskStatus::InProgress.can_transition_to(TaskStatus::Done));
        assert!(TaskStatus::Next.can_transition_to(TaskStatus::Waiting));
        assert!(TaskStatus::Todo.can_transition_to(TaskStatus::Someday));
    }

    #[test]
    fn ac3_derived_blocked_matches_open_dependencies() {
        let ws = WorkspaceId::new();
        let now = Timestamp::UNIX_EPOCH;
        let mut dep_open = Task::new(DisplayId::new(1).unwrap(), "Dep open", ws, now).unwrap();
        dep_open.status = TaskStatus::Todo;

        let mut dep_done = Task::new(DisplayId::new(2).unwrap(), "Dep done", ws, now).unwrap();
        dep_done.status = TaskStatus::Done;

        let mut dep_cancelled =
            Task::new(DisplayId::new(3).unwrap(), "Dep cancelled", ws, now).unwrap();
        dep_cancelled.status = TaskStatus::Cancelled;

        let mut target = Task::new(DisplayId::new(4).unwrap(), "Target", ws, now).unwrap();
        target.status = TaskStatus::Next;

        let all = vec![
            dep_open.clone(),
            dep_done.clone(),
            dep_cancelled.clone(),
            target.clone(),
        ];
        let open_ids = open_task_ids(&all);

        // No deps -> not blocked.
        assert!(!is_blocked(&target, &open_ids));

        // Only done & cancelled deps -> not blocked.
        target.depends_on = vec![dep_done.id, dep_cancelled.id];
        assert!(!is_blocked(&target, &open_ids));

        // Adding an open dep -> blocked.
        target.depends_on.push(dep_open.id);
        assert!(is_blocked(&target, &open_ids));

        // Same check via status lookup closure.
        assert!(is_blocked_by_statuses(&target, |id| {
            all.iter().find(|t| &t.id == id).map(|t| t.status)
        }));
    }
}
