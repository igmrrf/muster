//! Pure domain types, configuration schemas, XDG path resolution, and secret redaction.
//!
//! `muster-core` enforces a strict zero-I/O boundary: no filesystem access, no network
//! access, and no async runtime dependencies.

pub mod atlassian_config;
pub mod calendar_config;
pub mod config;
pub mod config_time;
pub mod entities;
pub mod error;
pub mod id;
pub mod linear_config;
pub mod panic_guard;
pub mod paths;
pub mod planner;
pub mod position;
pub mod query;
pub mod quick_add;
pub mod recurrence;
pub mod rollover;
pub mod secret;
pub mod status;
pub mod sync_config;
pub mod task;
pub mod timeblock;
pub mod urgency;
pub mod workspace;
pub mod workspace_config;

pub use config::{
    BoardConfig, Config, ConfigError, FeedsConfig, HomeConfig, KeysConfig, MusterConfig,
    UrgencyConfig,
};
pub use entities::{
    AttachmentKind, AttachmentRef, AuditActor, AuditLog, Category, CategorySeed, Event,
    EventAttendee, EventStatus, EventTransparency, FeedItem, FeedSource, FeedSourceKind, Habit,
    JournalEntry, Project, SEEDED_CATEGORIES, SavedView, Summary, SummaryGenerator, SummaryKind,
    Tag, TaskNote, Template, TimeEntry, TimeEntrySource, ViewLayout,
};
pub use error::DomainError;
pub use id::{
    AttachmentId, AuditLogId, CategoryId, DisplayId, EventId, FeedItemId, FeedSourceId, HabitId,
    JournalEntryId, NoteId, ProjectId, SavedViewId, SeriesId, SummaryId, TagId, TaskId, TemplateId,
    TimeEntryId, WorkspaceId,
};
pub use paths::{MusterPaths, PathError};
pub use planner::{
    DayLoad, PlanInput, PlanSpan, PlanWorkspace, PlannerConfig, Proposal, ProposalViolation,
    ProposedBlock, UnplacedReason, UnplacedTask, plan, schedule_next_slot, validate_proposal,
};
pub use position::{
    DEFAULT_STEP, MIN_GAP, needs_rebalance, position_after, position_before, position_between,
    position_first, rebalance_positions,
};
pub use query::{
    BUILTIN_SMART_LISTS, CmpOp, DateField, DateMatch, DateValue, EstMatch, EvalContext, Expr,
    ExtMatch, IsFlag, OffsetUnit, Predicate, Query, QueryError, SmartListDef, SortKey, StatusMatch,
    is_builtin_smart_list, parse_query,
};
pub use quick_add::{
    DEFAULT_EOD_TIME, KnownProject, KnownWorkspace, ParsedQuickAdd, ParsedTag, ParsedTimeBlock,
    QuickAddContext, QuickAddError, QuickAddWarning, RecurrenceSpec, TokenKind, TokenSpan,
    UnresolvedEntities, UnresolvedEntity, parse_quick_add,
};
pub use recurrence::{
    InstanceDates, PREVIEW_COUNT, RRuleRecurrence, Recurrence, RecurrenceMode, RecurrenceSeries,
    describe_rrule, instance_date, local_timestamp, normalize_rrule, project_instance,
    recurrence_token_label,
};
pub use rollover::{
    ROLLOVER_REVIEW_THRESHOLD, apply_rollover, is_rollover_candidate, needs_rollover_review,
};
pub use secret::SecretString;
pub use status::{TaskStatus, is_blocked, is_blocked_by_statuses, open_task_ids};
pub use sync_config::{AccountConfig, ProviderIntegration, RouteRuleConfig, SyncConfig};
pub use task::{Energy, ExternalRef, Priority, Task};
pub use timeblock::{
    BLOCK_STEP_MIN, Capacity, DEFAULT_NEW_BLOCK_MIN, EVENT_BUFFER_MIN, Interval, LaneSlot,
    MIN_BLOCK_MIN, all_day_covers, all_day_dates, day_bounds, format_duration_min,
    layout_overlap_columns, resize_block, shift_block, shift_block_days, subtract_busy,
    work_windows_for_day,
};
pub use urgency::{
    AGE_SATURATION_DAYS, DUE_PROXIMITY_HORIZON_DAYS, UrgencyBreakdown, UrgencyContext, age_norm,
    blocking_task_ids, compute_urgency, due_proximity, effective_due,
};
pub use workspace::{
    Context, DaySchedule, LinkedAccountRef, ResolvedWorkspaceSettings, TimeWindow, Weekday,
    WorkHours, Workspace, WorkspaceKind, validate_slug, validate_workspace_hierarchy,
};
pub use workspace_config::{
    WORKSPACE_KIND_NAMES, WorkspaceConfigPlan, parse_workspace_kind, plan_workspace_config,
    workspace_kind_name, workspace_table_keys,
};
