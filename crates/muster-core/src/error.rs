//! Typed domain errors for `muster-core`.

use thiserror::Error;

use crate::id::WorkspaceId;
use crate::status::TaskStatus;

/// Domain-level validation and invariant errors across Muster entities.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum DomainError {
    /// Failed to parse a strongly typed entity identifier.
    #[error("invalid {kind} `{value}`: {reason}")]
    InvalidId {
        /// Identifier type name (e.g. `"TaskId"`, `"DisplayId"`).
        kind: &'static str,
        /// Offending input string.
        value: String,
        /// Explanation of why parsing failed.
        reason: String,
    },

    /// A required textual field was empty or whitespace-only.
    #[error("{entity}.{field} must not be empty")]
    EmptyField {
        /// Entity name.
        entity: &'static str,
        /// Field name.
        field: &'static str,
    },

    /// A workspace or project slug failed validation.
    #[error("invalid slug `{value}`: {reason}")]
    InvalidSlug {
        /// Offending slug string.
        value: String,
        /// Validation reason.
        reason: String,
    },

    /// Attempted to attach a workspace beneath a child workspace (exceeding the 2-level cap; ADR-0001).
    #[error(
        "workspace `{workspace}` cannot be nested under `{parent}`: maximum workspace nesting depth is 2 levels"
    )]
    WorkspaceNestingTooDeep {
        /// Workspace being attached.
        workspace: String,
        /// Proposed parent workspace.
        parent: String,
    },

    /// Attempted to set a workspace as its own parent.
    #[error("workspace `{workspace}` cannot be its own parent")]
    WorkspaceSelfParent {
        /// Offending workspace name or identifier.
        workspace: String,
    },

    /// Referenced parent workspace does not exist in the provided workspace set.
    #[error("workspace `{workspace}` references missing parent workspace `{parent_id}`")]
    WorkspaceParentNotFound {
        /// Child workspace name or identifier.
        workspace: String,
        /// Missing parent identifier.
        parent_id: WorkspaceId,
    },

    /// Disallowed status transition under the fixed §5.4 workflow (ADR-0002).
    #[error("invalid status transition from `{from}` to `{to}`")]
    InvalidStatusTransition {
        /// Current stored status.
        from: TaskStatus,
        /// Requested target status.
        to: TaskStatus,
    },

    /// Invalid work-hours schedule definition.
    #[error("invalid work hours: {reason}")]
    InvalidWorkHours {
        /// Explanation of the invalid schedule.
        reason: String,
    },

    /// Invalid tag name or hierarchy path.
    #[error("invalid tag `{value}`: {reason}")]
    InvalidTagName {
        /// Offending tag input.
        value: String,
        /// Explanation of why the tag is invalid.
        reason: String,
    },

    /// Invalid fractional ordering position or exhausted precision requiring rebalance.
    #[error("invalid position: {reason}")]
    InvalidPosition {
        /// Explanation of the ordering error.
        reason: String,
    },

    /// Invalid recurrence rule or series state.
    #[error("invalid recurrence: {reason}")]
    InvalidRecurrence {
        /// Explanation of the recurrence error.
        reason: String,
    },

    /// Invalid task priority string.
    #[error("invalid priority `{value}`")]
    InvalidPriority {
        /// Offending priority string.
        value: String,
    },

    /// Invalid task status string.
    #[error("invalid task status `{value}`")]
    InvalidStatus {
        /// Offending status string.
        value: String,
    },

    /// Invalid audit actor string.
    #[error("invalid audit actor `{value}`")]
    InvalidAuditActor {
        /// Offending actor string.
        value: String,
    },

    /// Invalid time block (e.g. `end <= start`, below the minimum length, or out of range).
    #[error("invalid time block: {reason}")]
    InvalidTimeBlock {
        /// Explanation of the invalid block.
        reason: String,
    },
}
