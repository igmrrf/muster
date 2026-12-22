//! Tasks list grouping (`ctrl-g`), inline edit prompt state, and relative/input date helpers.

use jiff::civil::{Date, Time};
use jiff::tz::TimeZone;
use jiff::{Timestamp, ZonedDateTime};
use muster_core::{Task, TaskId};

/// Grouping modes for Tasks list view cycled via `ctrl-g` (SPEC §6.4).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum GroupBy {
    #[default]
    None,
    Status,
    DueBucket,
    Project,
    Workspace,
    Category,
    Tag,
}

impl GroupBy {
    /// Cycle to the next grouping mode.
    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::None => Self::Status,
            Self::Status => Self::DueBucket,
            Self::DueBucket => Self::Project,
            Self::Project => Self::Workspace,
            Self::Workspace => Self::Category,
            Self::Category => Self::Tag,
            Self::Tag => Self::None,
        }
    }

    /// Short display label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::Status => "Status",
            Self::DueBucket => "Due bucket",
            Self::Project => "Project",
            Self::Workspace => "Workspace",
            Self::Category => "Category",
            Self::Tag => "Tag",
        }
    }
}

/// Kind of inline prompt modal used for fast §6.2 edits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InlinePromptKind {
    EditTitle,
    SetDue,
    SetScheduled,
    EditTags,
    MoveWorkspaceProject,
    SetCategory,
    SnoozeCustom,
    SetEstimate,
    AddSubtask,
    AddDependency,
    FilterTasks,
    /// Detail "Repeat" field: set / change / clear the recurrence rule (§6.7).
    SetRecurrence,
    /// Manual time entry for the target task.
    AddTimeEntry,
    /// Edit an existing time entry.
    EditTimeEntry(muster_core::TimeEntryId),
    SaveView,
    EditViewQuery,
    RenameView,
    /// Title for a new time block created with `a` at the cursor slot (§8.1).
    NewTimeBlock,
    /// `gd` jump to date on Today / Calendar (§6.3).
    JumpToDate,
    /// Detail "Project" row: a project name in the task's workspace (`@ws +proj` still moves).
    SetProject,
    /// Confirm-to-create a category typed in `c` / the detail Category row that does not exist.
    ConfirmCreateCategory {
        name: String,
        suggestion: Option<String>,
    },
    /// Confirm-to-create a project typed on the detail Project row that does not exist in
    /// `workspace_id` (the task's workspace, or the `@ws` typed with it).
    ConfirmCreateProject {
        workspace_id: muster_core::WorkspaceId,
        name: String,
        suggestion: Option<String>,
    },
}

impl InlinePromptKind {
    /// Whether this prompt is a y / n confirm-to-create step rather than a text input.
    #[must_use]
    pub const fn is_confirm_create(&self) -> bool {
        matches!(
            self,
            Self::ConfirmCreateCategory { .. } | Self::ConfirmCreateProject { .. }
        )
    }

    /// Prompt title, naming the key that opens the prompt from a list when one is bound.
    #[must_use]
    pub fn title(&self, model: &crate::model::Model) -> String {
        use crate::keymap::{Action, KeyScope};

        // Triage binds its own due / move keys.
        let triage_or_lists = if model.triage_active() {
            KeyScope::Triage
        } else {
            KeyScope::Lists
        };
        let (lists, global) = (KeyScope::Lists, KeyScope::Global);
        let (name, scope, action, detail) = match self {
            Self::EditTitle => ("Edit Title", lists, Action::EditInline, ""),
            Self::SetDue => (
                "Set Due Date",
                triage_or_lists,
                Action::SetDue,
                " - YYYY-MM-DD, tomorrow, +3d, or empty to clear",
            ),
            Self::SetScheduled => (
                "Set Scheduled Date",
                lists,
                Action::SetScheduled,
                " - YYYY-MM-DD, tomorrow, +1d, or empty",
            ),
            Self::EditTags => (
                "Edit Tags",
                lists,
                Action::EditTags,
                " - comma or space separated (auto-creates new)",
            ),
            Self::MoveWorkspaceProject => (
                "Move (@workspace +project)",
                triage_or_lists,
                Action::MoveTask,
                "",
            ),
            Self::SetCategory => (
                "Set Category",
                lists,
                Action::SetCategory,
                " - name or empty to clear",
            ),
            Self::SnoozeCustom => (
                "Snooze / Defer Until",
                lists,
                Action::SnoozeCustom,
                " - YYYY-MM-DD, tomorrow, +3d",
            ),
            Self::FilterTasks => (
                "Filter",
                global,
                Action::Filter,
                " - e.g. status:open #review due:<=eow",
            ),
            Self::JumpToDate => (
                "Jump to date",
                global,
                Action::GoDate,
                " - YYYY-MM-DD, today, tomorrow, +3d",
            ),
            Self::SetEstimate => {
                return "Set Estimate (minutes, e.g. 45 or 1h30m, empty to clear)".to_owned();
            }
            Self::AddSubtask => return "New Subtask Title".to_owned(),
            Self::AddDependency => return "Add Dependency (display ID, e.g. #1 or 1)".to_owned(),
            Self::SetRecurrence => {
                return "Repeat - every:<phrase>, every!:<phrase>, blank clears".to_owned();
            }
            Self::AddTimeEntry => {
                return "Log Time - 45m, 09:00-10:30, or YYYY-MM-DD 09:00 45m".to_owned();
            }
            Self::EditTimeEntry(_) => {
                return "Edit Time Entry - YYYY-MM-DD HH:MM-HH:MM note".to_owned();
            }
            Self::SaveView => return "Save current filter as view - name".to_owned(),
            Self::EditViewQuery => return "Edit view query".to_owned(),
            Self::RenameView => return "Rename view".to_owned(),
            Self::NewTimeBlock => {
                return "New block - title (t: prefix = task, https:// link = meeting)".to_owned();
            }
            Self::SetProject => return "Set Project - name or empty to clear".to_owned(),
            Self::ConfirmCreateCategory { .. } => return "New category".to_owned(),
            Self::ConfirmCreateProject { .. } => return "New project".to_owned(),
        };
        let key = model
            .scoped_key(scope, action)
            .map_or_else(String::new, |k| format!(" ({k})"));
        format!("{name}{key}{detail}")
    }
}

/// State of an inline edit / filter prompt.
#[derive(Debug, Clone)]
pub struct InlinePromptState {
    pub kind: InlinePromptKind,
    pub target_ids: Vec<TaskId>,
    pub input: String,
    pub hint: String,
}

/// Parse a flexible user date string (`today`, `tomorrow`, `+3d`, `+1w`, `YYYY-MM-DD`) into a [`Date`].
#[must_use]
pub fn parse_date_input(raw: &str, today: Date) -> Option<Date> {
    let s = raw.trim().to_ascii_lowercase();
    if s.is_empty() {
        return None;
    }
    match s.as_str() {
        "tod" | "today" => return Some(today),
        "tom" | "tmr" | "tomorrow" => return today.tomorrow().ok(),
        "next week" | "1w" | "+1w" => return shift_days(today, 7),
        "next month" | "1m" | "+1m" => return shift_days(today, 30),
        _ => {}
    }
    if let Some(rest) = s.strip_prefix('+') {
        if let Some(d_str) = rest.strip_suffix('d')
            && let Ok(n) = d_str.parse::<i64>()
        {
            return shift_days(today, n);
        }
        if let Some(w_str) = rest.strip_suffix('w')
            && let Ok(n) = w_str.parse::<i64>()
        {
            return shift_days(today, n * 7);
        }
    }
    s.parse::<Date>().ok()
}

/// Parse a flexible estimate string (`45`, `45m`, `2h`, `1h30m`) into minutes.
#[must_use]
pub fn parse_estimate_input(raw: &str) -> Option<u32> {
    let s = raw.trim().to_ascii_lowercase();
    if s.is_empty() {
        return None;
    }
    if let Ok(mins) = s.parse::<u32>() {
        return Some(mins);
    }
    let mut total: u32 = 0;
    let mut num = String::new();
    let mut matched = false;
    for ch in s.chars() {
        if ch.is_ascii_digit() {
            num.push(ch);
        } else if ch == 'h' && !num.is_empty() {
            total = total.saturating_add(num.parse::<u32>().ok()?.saturating_mul(60));
            num.clear();
            matched = true;
        } else if ch == 'm' && !num.is_empty() {
            total = total.saturating_add(num.parse::<u32>().ok()?);
            num.clear();
            matched = true;
        } else {
            return None;
        }
    }
    if !num.is_empty() && matched {
        total = total.saturating_add(num.parse::<u32>().ok()?);
    }
    if matched && total > 0 {
        Some(total)
    } else {
        None
    }
}

/// Shift a civil [`Date`] by `days` (positive or negative).
#[must_use]
pub fn shift_days(date: Date, days: i64) -> Option<Date> {
    let mut cur = date;
    if days >= 0 {
        for _ in 0..days {
            cur = cur.tomorrow().ok()?;
        }
    } else {
        for _ in 0..(-days) {
            cur = cur.yesterday().ok()?;
        }
    }
    Some(cur)
}

/// Convert a [`Timestamp`] to the local system [`ZonedDateTime`].
#[must_use]
pub fn ts_to_local_zoned(ts: Timestamp) -> ZonedDateTime {
    ZonedDateTime::new(ts, TimeZone::system())
}

/// Convert a civil [`Date`] + `(hour, minute)` in local timezone to a [`Timestamp`].
#[must_use]
pub fn date_time_to_timestamp(date: Date, hour: i8, minute: i8) -> Option<Timestamp> {
    let time = Time::new(hour, minute, 0, 0).ok()?;
    TimeZone::system()
        .to_ambiguous_zoned_datetime(date.to_datetime(time))
        .compatible()
        .ok()
        .map(|z| z.timestamp())
}

/// Convert a [`Date`] to a local EOD (`17:00`) [`Timestamp`].
#[must_use]
pub fn date_to_eod_timestamp(date: Date) -> Option<Timestamp> {
    date_time_to_timestamp(date, 17, 0)
}

/// SPEC §6.1 overdue rule in the system time zone (see [`Task::is_overdue_at`]).
#[must_use]
pub fn is_overdue_local(task: &Task, now: Timestamp) -> bool {
    task.is_overdue_at(now, ts_to_local_zoned(now).date(), &TimeZone::system())
}

/// Format a relative due label (`-2d`, `today`, `in 3h`, `tom`, `Dec 20`) and whether it is overdue.
#[must_use]
pub fn format_relative_due(task: &Task, now: Timestamp) -> Option<(String, bool)> {
    let due = task.due_at?;
    let diff_secs = due.as_second() - now.as_second();
    let overdue = is_overdue_local(task, now);

    let label = if !task.due_has_time {
        // A date-only due is a civil date: count local calendar days, not elapsed seconds, so
        // a due two days out reads `in 2d` in the morning too.
        let days = (ts_to_local_zoned(due).date() - ts_to_local_zoned(now).date()).get_days();
        match days {
            d if d < 0 => format!("-{}d", -d),
            0 => "today".to_owned(),
            1 => "tom".to_owned(),
            d if d <= 7 => format!("in {d}d"),
            _ => {
                let d = ts_to_local_zoned(due).date();
                format!("{}-{:02}-{:02}", d.year(), d.month(), d.day())
            }
        }
    } else if diff_secs < 0 {
        let abs = -diff_secs;
        if abs < 3600 {
            format!("-{}m", (abs / 60).max(1))
        } else if abs < 86_400 {
            format!("-{}h", abs / 3600)
        } else {
            format!("-{}d", abs / 86_400)
        }
    } else if diff_secs < 3600 {
        format!("in {}m", (diff_secs / 60).max(1))
    } else if diff_secs < 86_400 {
        format!("in {}h", diff_secs / 3600)
    } else {
        let days = diff_secs / 86_400;
        if days == 1 {
            "tom".to_owned()
        } else if days <= 7 {
            format!("in {days}d")
        } else {
            let d = ts_to_local_zoned(due).date();
            format!("{}-{:02}-{:02}", d.year(), d.month(), d.day())
        }
    };

    Some((label, overdue))
}

/// Compute due bucket name for `GroupBy::DueBucket`.
#[must_use]
pub fn due_bucket_label(task: &Task, now: Timestamp) -> &'static str {
    let Some(due) = task.due_at else {
        return "No Due Date";
    };
    if is_overdue_local(task, now) {
        return "Overdue";
    }
    let days = (ts_to_local_zoned(due).date() - ts_to_local_zoned(now).date()).get_days();
    if days <= 0 {
        "Due Today"
    } else if days <= 7 {
        "This Week"
    } else {
        "Later"
    }
}

/// Chronological sort rank for `GroupBy::DueBucket` labels.
#[must_use]
pub fn due_bucket_sort_rank(label: &str) -> usize {
    match label {
        "Overdue" => 0,
        "Due Today" => 1,
        "This Week" => 2,
        "Later" => 3,
        "No Due Date" => 4,
        _ => 5,
    }
}

/// Canonical workflow sort rank for `GroupBy::Status` labels (`TaskStatus::ALL`).
#[must_use]
pub fn status_sort_rank(label: &str) -> usize {
    muster_core::TaskStatus::ALL
        .iter()
        .position(|s| s.as_str() == label)
        .unwrap_or(usize::MAX)
}

/// Format estimate minutes as `~45m` or `~1h30m`.
#[must_use]
pub fn format_estimate(mins: u32) -> String {
    if mins < 60 {
        format!("~{mins}m")
    } else if mins.is_multiple_of(60) {
        format!("~{}h", mins / 60)
    } else {
        format!("~{}h{}m", mins / 60, mins % 60)
    }
}

#[cfg(test)]
mod relative_due_tests {
    use jiff::civil::date;
    use muster_core::{DisplayId, Task, WorkspaceId};

    use super::{date_time_to_timestamp, format_relative_due};

    fn date_only_due(y: i16, m: i8, d: i8, now: jiff::Timestamp) -> Task {
        let mut t = Task::new(DisplayId::new(1).unwrap(), "Due", WorkspaceId::new(), now).unwrap();
        t.due_at = date_time_to_timestamp(date(y, m, d), 0, 0);
        t.due_has_time = false;
        t
    }

    /// A date-only due is labelled by civil days in the local zone, not by elapsed seconds:
    /// on Sat 19 Dec at 06:01, a due of Mon 21 Dec is 2 days out, not `tom`.
    #[test]
    fn p100_date_only_due_two_days_out_in_the_morning_is_not_tomorrow() {
        let now = date_time_to_timestamp(date(2026, 12, 19), 6, 1).unwrap();
        let label = |d| format_relative_due(&date_only_due(2026, 12, d, now), now).unwrap();
        assert_eq!(label(19), ("today".to_owned(), false));
        assert_eq!(label(20), ("tom".to_owned(), false));
        assert_eq!(label(21), ("in 2d".to_owned(), false));
        assert_eq!(label(26), ("in 7d".to_owned(), false));
        assert_eq!(label(18), ("-1d".to_owned(), true));
        // Late evening: tomorrow is still `tom`, not `in 1h`.
        let late = date_time_to_timestamp(date(2026, 12, 19), 23, 0).unwrap();
        assert_eq!(
            format_relative_due(&date_only_due(2026, 12, 20, late), late).unwrap(),
            ("tom".to_owned(), false)
        );
    }

    #[test]
    fn b12_due_bucket_label_uses_local_civil_date() {
        let late = date_time_to_timestamp(date(2026, 12, 19), 23, 0).unwrap();

        let mut no_due = Task::new(
            DisplayId::new(1).unwrap(),
            "NoDue",
            WorkspaceId::new(),
            late,
        )
        .unwrap();
        no_due.due_at = None;
        assert_eq!(super::due_bucket_label(&no_due, late), "No Due Date");

        assert_eq!(
            super::due_bucket_label(&date_only_due(2026, 12, 18, late), late),
            "Overdue"
        );
        assert_eq!(
            super::due_bucket_label(&date_only_due(2026, 12, 19, late), late),
            "Due Today"
        );
        // Tomorrow (even < 24h from 23:00) must be This Week, not Due Today.
        assert_eq!(
            super::due_bucket_label(&date_only_due(2026, 12, 20, late), late),
            "This Week"
        );
        let mut timed_tomorrow = Task::new(
            DisplayId::new(2).unwrap(),
            "TimedTom",
            WorkspaceId::new(),
            late,
        )
        .unwrap();
        timed_tomorrow.due_at = date_time_to_timestamp(date(2026, 12, 20), 9, 0);
        timed_tomorrow.due_has_time = true;
        assert_eq!(super::due_bucket_label(&timed_tomorrow, late), "This Week");

        let mut timed_earlier_today = Task::new(
            DisplayId::new(3).unwrap(),
            "TimedPast",
            WorkspaceId::new(),
            late,
        )
        .unwrap();
        timed_earlier_today.due_at = date_time_to_timestamp(date(2026, 12, 19), 22, 0);
        timed_earlier_today.due_has_time = true;
        assert_eq!(
            super::due_bucket_label(&timed_earlier_today, late),
            "Overdue"
        );

        assert_eq!(
            super::due_bucket_label(&date_only_due(2026, 12, 26, late), late),
            "This Week"
        );
        assert_eq!(
            super::due_bucket_label(&date_only_due(2026, 12, 27, late), late),
            "Later"
        );
    }
}
