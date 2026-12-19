//! Core `Task` entity and associated enums (§5.2).

use std::fmt;
use std::str::FromStr;

use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::TimeZone;
use serde::{Deserialize, Serialize};

use crate::error::DomainError;
use crate::id::{CategoryId, DisplayId, ProjectId, SeriesId, TagId, TaskId, WorkspaceId};
use crate::position::DEFAULT_STEP;
use crate::status::TaskStatus;

/// Task priority levels (`!0`–`!4`; §5.2).
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum Priority {
    /// `!0` — No explicit priority.
    #[default]
    None = 0,
    /// `!1` — Low priority.
    Low = 1,
    /// `!2` — Medium priority.
    Medium = 2,
    /// `!3` — High priority.
    High = 3,
    /// `!4` — Urgent priority.
    Urgent = 4,
}

impl Priority {
    /// Normalized priority score in `[0.0, 1.0]` used by the §5.5 urgency engine.
    #[must_use]
    pub const fn normalized(self) -> f64 {
        match self {
            Self::None => 0.0,
            Self::Low => 0.25,
            Self::Medium => 0.5,
            Self::High => 0.75,
            Self::Urgent => 1.0,
        }
    }

    /// Numeric level `0..=4`.
    #[must_use]
    pub const fn level(self) -> u8 {
        self as u8
    }

    /// Canonical lowercase string representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Urgent => "urgent",
        }
    }
}

impl fmt::Display for Priority {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Priority {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "none" | "0" | "!0" => Ok(Self::None),
            "low" | "1" | "!1" => Ok(Self::Low),
            "medium" | "med" | "2" | "!2" => Ok(Self::Medium),
            "high" | "3" | "!3" => Ok(Self::High),
            "urgent" | "4" | "!4" => Ok(Self::Urgent),
            _ => Err(DomainError::InvalidPriority {
                value: s.to_owned(),
            }),
        }
    }
}

/// Cognitive energy level required for a task (used by the §6.6 planner).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Energy {
    Low,
    Medium,
    High,
}

/// Reference linking a mirrored external item to its remote provider (§5.2, §9).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalRef {
    /// Provider identifier (`"github"`, `"linear"`, `"jira"`, etc.).
    pub provider: String,
    /// Configured account id within the provider (`[integrations.<provider>.accounts.<id>]`);
    /// `None` for refs created before multi-account sync (treated as the default account).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    /// Remote item identifier (e.g. `"owner/repo#42"`, `"ENG-123"`).
    pub id: String,
    /// Optional web URL for opening the item in a browser.
    pub url: Option<String>,
    /// Timestamp of the last successful sync.
    pub synced_at: Option<Timestamp>,
    /// Raw status name reported by the remote provider.
    pub remote_status: Option<String>,
    /// Local status the provider's status map gave `remote_status` when it was recorded, so a
    /// later pull can tell a real remote move (e.g. In Progress → To Do) from an unchanged or
    /// same-family state (SPEC §9 shared status). `None` for refs recorded before it existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_mapped: Option<TaskStatus>,
    /// Whether this external item is assigned to the user (drives `+1.5` urgency boost).
    #[serde(default)]
    pub assigned_to_me: bool,
}

/// A single actionable work item in Muster (§5.2).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Task {
    /// Stable, sortable ULID primary identifier.
    pub id: TaskId,
    /// Short per-database display sequence (`#123`).
    pub display_id: DisplayId,
    /// Task title (required; inline Markdown allowed).
    pub title: String,
    /// Long-form Markdown description.
    pub description: String,
    /// Stored status (one of the 8 fixed v1 statuses; `blocked` is derived-only).
    pub status: TaskStatus,
    /// Priority (`!0`–`!4`).
    pub priority: Priority,
    /// Owning workspace (every task belongs to exactly one).
    pub workspace_id: WorkspaceId,
    /// Optional project within the workspace.
    pub project_id: Option<ProjectId>,
    /// Optional single activity category (0..1 per task).
    pub category_id: Option<CategoryId>,
    /// Associated tag IDs (M:N).
    pub tags: Vec<TagId>,
    /// Optional hard deadline.
    pub due_at: Option<Timestamp>,
    /// Whether `due_at` carries a specific clock time (`true`) or is date-only (`false`).
    pub due_has_time: bool,
    /// Optional "do on" date.
    pub scheduled_for: Option<Date>,
    /// Optional calendar time-block start.
    pub start_at: Option<Timestamp>,
    /// Optional calendar time-block end.
    pub end_at: Option<Timestamp>,
    /// Optional snooze timestamp; task is hidden from active views until then.
    pub defer_until: Option<Timestamp>,
    /// Estimated effort in minutes.
    pub estimate_min: Option<u32>,
    /// Optional cognitive energy band for planning.
    pub energy: Option<Energy>,
    /// Optional parent task for subtasks.
    pub parent_id: Option<TaskId>,
    /// Prerequisite task IDs that must complete before this task is unblocked.
    pub depends_on: Vec<TaskId>,
    /// Optional link to a recurring series template (§6.7).
    pub series_id: Option<SeriesId>,
    /// Number of days a non-recurring `scheduled_for` task has rolled forward (§6.7).
    pub rollover_count: u32,
    /// Person or external entity waited on when `status == TaskStatus::Waiting`.
    pub waiting_on: Option<String>,
    /// Optional mirror link to GitHub, Linear, or Jira.
    pub external_ref: Option<ExternalRef>,
    /// Cached computed urgency score (§5.5); not directly user-editable.
    pub urgency: f64,
    /// Manual ordering coordinate within lists/columns (fractional indexing).
    pub position: f64,
    /// Creation timestamp.
    pub created_at: Timestamp,
    /// Last modification timestamp.
    pub updated_at: Timestamp,
    /// Completion timestamp (set when `status == TaskStatus::Done`).
    pub completed_at: Option<Timestamp>,
    /// Soft-delete timestamp (Trash auto-purges after 30 days).
    pub deleted_at: Option<Timestamp>,
}

impl Task {
    /// Construct a new task with sensible defaults (`Inbox`, `Priority::None`, default position).
    pub fn new(
        display_id: DisplayId,
        title: impl Into<String>,
        workspace_id: WorkspaceId,
        now: Timestamp,
    ) -> Result<Self, DomainError> {
        let title = title.into();
        if title.trim().is_empty() {
            return Err(DomainError::EmptyField {
                entity: "Task",
                field: "title",
            });
        }
        Ok(Self {
            id: TaskId::new(),
            display_id,
            title,
            description: String::new(),
            status: TaskStatus::Inbox,
            priority: Priority::None,
            workspace_id,
            project_id: None,
            category_id: None,
            tags: Vec::new(),
            due_at: None,
            due_has_time: false,
            scheduled_for: None,
            start_at: None,
            end_at: None,
            defer_until: None,
            estimate_min: None,
            energy: None,
            parent_id: None,
            depends_on: Vec::new(),
            series_id: None,
            rollover_count: 0,
            waiting_on: None,
            external_ref: None,
            urgency: 0.0,
            position: DEFAULT_STEP,
            created_at: now,
            updated_at: now,
            completed_at: None,
            deleted_at: None,
        })
    }

    /// Return `true` if the task is soft-deleted (in Trash).
    #[must_use]
    pub const fn is_deleted(&self) -> bool {
        self.deleted_at.is_some()
    }

    /// Return `true` if the task is actively deferred at `now`.
    #[must_use]
    pub fn is_deferred_at(&self, now: Timestamp) -> bool {
        self.defer_until.is_some_and(|until| until > now)
    }

    /// Return `true` if the task is overdue (SPEC §6.1).
    ///
    /// Only open tasks with a due date can be overdue. A timed due (`due_has_time`) is overdue
    /// once `due_at < now`. A date-only due is overdue from `00:00` local time on the day after
    /// its due date, i.e. when its calendar date in `tz` is before `today`.
    #[must_use]
    pub fn is_overdue_at(&self, now: Timestamp, today: Date, tz: &TimeZone) -> bool {
        if !self.status.is_open() {
            return false;
        }
        let Some(due) = self.due_at else {
            return false;
        };
        if self.due_has_time {
            due < now
        } else {
            due.to_zoned_datetime(tz.clone()).date() < today
        }
    }

    /// Transition the task to `target` using §5.4 workflow validation, updating timestamps.
    pub fn transition_status(
        &mut self,
        target: TaskStatus,
        now: Timestamp,
    ) -> Result<(), DomainError> {
        self.status.validate_transition(target)?;
        self.status = target;
        self.updated_at = now;
        if target == TaskStatus::Done {
            self.completed_at = Some(now);
        } else if target.is_open() {
            self.completed_at = None;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn priority_ordering_and_normalization() {
        assert!(Priority::None < Priority::Low);
        assert!(Priority::Low < Priority::Medium);
        assert!(Priority::Medium < Priority::High);
        assert!(Priority::High < Priority::Urgent);

        assert_eq!(Priority::None.normalized(), 0.0);
        assert_eq!(Priority::Low.normalized(), 0.25);
        assert_eq!(Priority::Medium.normalized(), 0.5);
        assert_eq!(Priority::High.normalized(), 0.75);
        assert_eq!(Priority::Urgent.normalized(), 1.0);
        assert_eq!("!3".parse::<Priority>().unwrap(), Priority::High);
        assert!("invalid".parse::<Priority>().is_err());
    }

    #[test]
    fn task_new_rejects_empty_title() {
        let ws = WorkspaceId::new();
        let err =
            Task::new(DisplayId::new(1).unwrap(), "   ", ws, Timestamp::UNIX_EPOCH).unwrap_err();
        assert_eq!(
            err,
            DomainError::EmptyField {
                entity: "Task",
                field: "title"
            }
        );
    }
}
