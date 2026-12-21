//! Recurrence & rollover TUI behaviour (§6.7): "this instance" / "this and following" edit
//! scope prompt, skip-occurrence action, Detail "Repeat" editor with next-5-dates preview,
//! Quick-add recurrence preview, and the day-start rollover trigger.
//!
//! Kept in its own module so the shared `model.rs` only carries small registration hunks.

use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent};
use jiff::Timestamp;
use jiff::civil::{Date, Weekday};
use jiff::tz::TimeZone;
use muster_core::{
    PREVIEW_COUNT, ParsedQuickAdd, QuickAddContext, RRuleRecurrence, RecurrenceMode, Task, TaskId,
    WorkspaceId, describe_rrule, instance_date, normalize_rrule, parse_quick_add,
};
use muster_store::SeriesEditScope;

use crate::db::DbRequest;
use crate::model::{EffectCmd, Model, Overlay, ToastLevel};
use crate::motion::MotionEvent;
use crate::tasks_state::{InlinePromptKind, InlinePromptState, ts_to_local_zoned};

/// Pending recurring-instance edit awaiting a scope choice (§6.7).
#[derive(Debug, Clone)]
pub struct SeriesScopeState {
    /// Edited task(s) exactly as they would have been saved.
    pub tasks: Vec<Task>,
    /// Toast summary of the edit.
    pub summary: String,
    /// Highlighted option: `0` = this instance, `1` = this and following.
    pub selected: usize,
    /// When set, the chosen scope applies to a `CreateProjectAndAssign` request instead of
    /// `EditRecurring`.
    pub pending_create_project: Option<(WorkspaceId, String)>,
}

/// Format a recurrence rule as a quick-add style token (`every:<desc>` / `every!:<desc>`),
/// stripping any leading `"every "` from `describe_rrule` so `every weekday` becomes
/// `every:weekday` rather than `every:every weekday`.
fn format_recurrence_token(mode: RecurrenceMode, rrule: &str) -> String {
    let desc = describe_rrule(rrule);
    let rest = desc.strip_prefix("every ").unwrap_or(&desc);
    format!("{}{rest}", mode.token_prefix())
}

/// A parsed Detail "Repeat" input: `None` clears the recurrence.
pub type RecurrenceInput = Option<(String, RecurrenceMode)>;

/// Parse a Detail "Repeat" input: `every:<phrase>` / `every!:<phrase>` (§6.1 vocabulary),
/// a bare phrase (`month on last`, fixed), a raw RRULE (`FREQ=...`), or blank / `none` to clear.
pub fn parse_recurrence_input(raw: &str, now: Timestamp) -> Result<RecurrenceInput, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || matches!(trimmed.to_ascii_lowercase().as_str(), "none" | "never") {
        return Ok(None);
    }
    let lower = trimmed.to_ascii_lowercase();
    let (mode, body) = if let Some(rest) = lower.strip_prefix("every!:") {
        (
            RecurrenceMode::AfterCompletion,
            &trimmed[trimmed.len() - rest.len()..],
        )
    } else if let Some(rest) = lower.strip_prefix("every:") {
        (
            RecurrenceMode::Fixed,
            &trimmed[trimmed.len() - rest.len()..],
        )
    } else {
        (RecurrenceMode::Fixed, trimmed)
    };
    let body = body.trim();
    let body_upper = body.to_ascii_uppercase();
    if body_upper.starts_with("FREQ=") || body_upper.starts_with("RRULE:") {
        let rule = normalize_rrule(body).map_err(|e| e.to_string())?;
        RRuleRecurrence::new(&rule, mode, Date::constant(2026, 1, 1), Vec::new())
            .map_err(|e| e.to_string())?;
        return Ok(Some((rule, mode)));
    }
    let ctx = QuickAddContext::new(ts_to_local_zoned(now));
    let prefix = mode.token_prefix();
    let parsed = parse_quick_add(&format!("x {prefix}{body}"), &ctx).map_err(|e| e.to_string())?;
    match parsed.recurrence {
        Some(spec) => Ok(Some((spec.rrule, spec.mode))),
        None => Err(format!(
            "Unrecognised recurrence '{body}' (try: weekday, 2w, mon,wed, month on last)"
        )),
    }
}

/// Format a preview date as `Thu 31 Dec` (adding `'27` when outside `reference`'s year).
#[must_use]
pub fn format_preview_date(date: Date, reference: Date) -> String {
    let wd = match date.weekday() {
        Weekday::Monday => "Mon",
        Weekday::Tuesday => "Tue",
        Weekday::Wednesday => "Wed",
        Weekday::Thursday => "Thu",
        Weekday::Friday => "Fri",
        Weekday::Saturday => "Sat",
        Weekday::Sunday => "Sun",
    };
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let mon = MONTHS[usize::try_from(date.month() - 1).unwrap_or(0)];
    if date.year() == reference.year() {
        format!("{wd} {} {mon}", date.day())
    } else {
        format!(
            "{wd} {} {mon} '{:02}",
            date.day(),
            date.year().rem_euclid(100)
        )
    }
}

/// Dates a new recurring task would materialise: its first instance then the next 4.
pub fn first_instances_preview(
    rrule: &str,
    mode: RecurrenceMode,
    first_given: Option<Date>,
    today: Date,
) -> Result<Vec<Date>, String> {
    let eval = RRuleRecurrence::new(rrule, mode, first_given.unwrap_or(today), Vec::new())
        .map_err(|e| e.to_string())?;
    let first = match first_given {
        Some(d) => d,
        None => match eval.first_on_or_after(today).map_err(|e| e.to_string())? {
            Some(d) => d,
            None => return Ok(Vec::new()),
        },
    };
    let anchored = eval.reanchored(first);
    let mut dates = vec![first];
    dates.extend(
        anchored
            .occurrences_after(first, PREVIEW_COUNT - 1)
            .map_err(|e| e.to_string())?,
    );
    Ok(dates)
}

/// Wait before retrying a failed daily rollover run.
pub const ROLLOVER_RETRY: std::time::Duration = std::time::Duration::from_secs(60);

/// Daily rollover run bookkeeping.
#[derive(Debug, Clone, Default)]
pub struct RolloverPending {
    /// Local day of the run sent to the DB worker and not answered yet.
    pub in_flight: Option<Date>,
    /// A failed run is retried at or after this instant.
    pub retry_at: Option<Instant>,
}

impl Model {
    /// Local IANA zone used for recurrence projection.
    #[must_use]
    pub fn local_tz(&self) -> TimeZone {
        TimeZone::system()
    }

    /// Next-5 preview for a Quick-add parse that carries `every:` / `every!:`.
    #[must_use]
    pub fn quick_add_recurrence_preview(
        &self,
        parsed: &ParsedQuickAdd,
    ) -> Option<Result<Vec<Date>, String>> {
        let rec = parsed.recurrence.as_ref()?;
        let given = parsed
            .scheduled_for
            .or_else(|| parsed.due_at.as_ref().map(jiff::ZonedDateTime::date));
        Some(first_instances_preview(
            &rec.rrule,
            rec.mode,
            given,
            self.today_date(),
        ))
    }

    /// `(label, upcoming dates)` for a recurring task's series, after its current instance.
    #[must_use]
    pub fn series_preview(&self, task: &Task) -> Option<(String, Vec<Date>, bool)> {
        let sid = task.series_id?;
        let series = self.recurrence_series.get(&sid)?;
        let label = format_recurrence_token(series.mode, &series.rrule);
        if !series.active {
            return Some((label, Vec::new(), false));
        }
        let eval = series.evaluator().ok()?;
        let tz = self.local_tz();
        let today = self.today_date();
        let dates = match series.mode {
            RecurrenceMode::Fixed => {
                let current = series
                    .current_occurrence
                    .or_else(|| instance_date(task, &tz))
                    .unwrap_or(series.anchor);
                // Completing an overdue instance today jumps past today (`next_after_completion`
                // uses `max(current, completed_on)`), so preview the same dates.
                eval.occurrences_after(current.max(today), PREVIEW_COUNT)
                    .ok()?
            }
            RecurrenceMode::AfterCompletion => eval
                .reanchored(today)
                .occurrences_after(today, PREVIEW_COUNT)
                .ok()?,
        };
        Some((label, dates, true))
    }

    /// Live preview for the Detail "Repeat" prompt input.
    pub fn recurrence_prompt_preview(
        &self,
        prompt: &InlinePromptState,
    ) -> Result<(String, Vec<Date>), String> {
        let today = self.today_date();
        match parse_recurrence_input(&prompt.input, self.now_timestamp())? {
            None => Ok(("No repeat (clears recurrence)".to_owned(), Vec::new())),
            Some((rule, mode)) => {
                let tz = self.local_tz();
                let given = prompt
                    .target_ids
                    .first()
                    .and_then(|id| self.task_by_id(*id))
                    .and_then(|t| instance_date(t, &tz));
                let dates = first_instances_preview(&rule, mode, given, today)?;
                Ok((format_recurrence_token(mode, &rule), dates))
            }
        }
    }

    /// Replace `UpdateTasks` edits of open recurring instances with the scope prompt overlay.
    pub(crate) fn intercept_series_edits(&mut self, cmds: Vec<EffectCmd>) -> Vec<EffectCmd> {
        let mut out = Vec::with_capacity(cmds.len());
        for cmd in cmds {
            match cmd {
                EffectCmd::Db(DbRequest::UpdateTasks {
                    tasks,
                    summary,
                    urgency_config,
                }) => {
                    if self.needs_scope_prompt(&tasks) {
                        self.overlay = Overlay::SeriesScope(SeriesScopeState {
                            tasks,
                            summary,
                            selected: 0,
                            pending_create_project: None,
                        });
                        self.dirty = true;
                    } else {
                        out.push(EffectCmd::Db(DbRequest::UpdateTasks {
                            tasks,
                            summary,
                            urgency_config,
                        }));
                    }
                }
                EffectCmd::Db(DbRequest::CreateProjectAndAssign {
                    task_ids,
                    workspace_id,
                    name,
                    urgency_config,
                    scope: None,
                }) => {
                    if self.has_open_recurring_task(&task_ids) {
                        let tasks = task_ids
                            .iter()
                            .filter_map(|id| self.task_by_id(*id).cloned())
                            .collect();
                        self.overlay = Overlay::SeriesScope(SeriesScopeState {
                            tasks,
                            summary: format!("Set project +{name}"),
                            selected: 0,
                            pending_create_project: Some((workspace_id, name)),
                        });
                        self.dirty = true;
                    } else {
                        out.push(EffectCmd::Db(DbRequest::CreateProjectAndAssign {
                            task_ids,
                            workspace_id,
                            name,
                            urgency_config,
                            scope: None,
                        }));
                    }
                }
                other => out.push(other),
            }
        }
        out
    }

    fn has_open_recurring_task(&self, task_ids: &[TaskId]) -> bool {
        task_ids.iter().any(|id| {
            self.task_by_id(*id)
                .is_some_and(|t| t.series_id.is_some() && t.status.is_open() && !t.is_deleted())
        })
    }

    fn needs_scope_prompt(&self, tasks: &[Task]) -> bool {
        tasks.iter().any(|edited| {
            let Some(orig) = self.task_by_id(edited.id) else {
                return false;
            };
            if orig.series_id.is_none() || !orig.status.is_open() || orig.is_deleted() {
                return false;
            }
            // Only content edits ask for a scope; reorders and status changes do not.
            let mut normalized = edited.clone();
            normalized.position = orig.position;
            normalized.urgency = orig.urgency;
            normalized.updated_at = orig.updated_at;
            normalized.status = orig.status;
            normalized.completed_at = orig.completed_at;
            normalized.deleted_at = orig.deleted_at;
            &normalized != orig
        })
    }

    /// Keys for the "this instance / this and following" prompt.
    pub(crate) fn handle_series_scope_key(
        &mut self,
        key: KeyEvent,
        now: Instant,
    ) -> Vec<EffectCmd> {
        let Overlay::SeriesScope(mut state) = std::mem::take(&mut self.overlay) else {
            return Vec::new();
        };
        self.dirty = true;
        let scope = match key.code {
            KeyCode::Char('i') | KeyCode::Char('1') => SeriesEditScope::ThisInstance,
            KeyCode::Char('f') | KeyCode::Char('2') => SeriesEditScope::ThisAndFollowing,
            KeyCode::Enter => {
                if state.selected == 0 {
                    SeriesEditScope::ThisInstance
                } else {
                    SeriesEditScope::ThisAndFollowing
                }
            }
            KeyCode::Char('j') | KeyCode::Down | KeyCode::Tab => {
                state.selected = (state.selected + 1).min(1);
                self.overlay = Overlay::SeriesScope(state);
                return Vec::new();
            }
            KeyCode::Char('k') | KeyCode::Up | KeyCode::BackTab => {
                state.selected = state.selected.saturating_sub(1);
                self.overlay = Overlay::SeriesScope(state);
                return Vec::new();
            }
            KeyCode::Esc | KeyCode::Char('q') => {
                self.push_toast(ToastLevel::Info, "Edit cancelled", now);
                return Vec::new();
            }
            _ => {
                self.overlay = Overlay::SeriesScope(state);
                return Vec::new();
            }
        };
        if let Some((workspace_id, name)) = state.pending_create_project {
            return vec![EffectCmd::Db(DbRequest::CreateProjectAndAssign {
                task_ids: state.tasks.iter().map(|t| t.id).collect(),
                workspace_id,
                name,
                urgency_config: self.config.config.urgency.clone(),
                scope: Some(scope),
            })];
        }
        vec![EffectCmd::Db(DbRequest::EditRecurring {
            tasks: state.tasks,
            scope,
            summary: state.summary,
            urgency_config: self.config.config.urgency.clone(),
        })]
    }

    /// `zs`: skip the selected recurring occurrence(s) (EXDATE + next instance).
    pub(crate) fn skip_occurrence_action(&mut self, now: Instant) -> Vec<EffectCmd> {
        let ids: Vec<TaskId> = self
            .target_task_ids()
            .into_iter()
            .filter(|id| {
                self.task_by_id(*id)
                    .is_some_and(|t| t.series_id.is_some() && t.status.is_open() && !t.is_deleted())
            })
            .collect();
        if ids.is_empty() {
            self.push_toast(
                ToastLevel::Info,
                "Not a recurring task - nothing to skip",
                now,
            );
            return vec![EffectCmd::TriggerMotion(MotionEvent::ToastAppear)];
        }
        vec![EffectCmd::Db(DbRequest::SkipInstances {
            task_ids: ids,
            urgency_config: self.config.config.urgency.clone(),
        })]
    }

    /// Open the Detail "Repeat" prompt prefilled with the task's current rule.
    ///
    /// Only open, non-deleted tasks can change their rule: a completed, cancelled, or
    /// trashed instance is history (ADR-0003), so the prompt is refused with a toast.
    pub(crate) fn open_recurrence_prompt(&mut self, tid: TaskId, now: Instant) -> Vec<EffectCmd> {
        let Some(task) = self.task_by_id(tid) else {
            return Vec::new();
        };
        if !task.status.is_open() || task.is_deleted() {
            let what = if task.is_deleted() {
                "deleted"
            } else {
                task.status.as_str()
            };
            self.push_toast(
                ToastLevel::Warn,
                format!("Repeat can only be changed on an open task (this one is {what})"),
                now,
            );
            return vec![EffectCmd::TriggerMotion(MotionEvent::ToastAppear)];
        }
        let initial = self
            .task_by_id(tid)
            .and_then(|t| t.series_id)
            .and_then(|sid| self.recurrence_series.get(&sid))
            .filter(|s| s.active)
            .map(|s| format!("{}{}", s.mode.token_prefix(), s.rrule))
            .unwrap_or_default();
        self.overlay = Overlay::InlinePrompt(InlinePromptState {
            kind: InlinePromptKind::SetRecurrence,
            target_ids: vec![tid],
            input: initial,
            hint: "every:<phrase> / every!:<phrase> / FREQ=... / blank clears".to_owned(),
        });
        self.dirty = true;
        Vec::new()
    }

    /// Submit the Detail "Repeat" prompt.
    pub(crate) fn submit_recurrence_prompt(
        &mut self,
        target_ids: &[TaskId],
        raw: &str,
        now: Instant,
    ) -> Vec<EffectCmd> {
        let Some(&task_id) = target_ids.first() else {
            return Vec::new();
        };
        match parse_recurrence_input(raw, self.now_timestamp()) {
            Ok(rule) if self.recurrence_unchanged(task_id, rule.as_ref()) => {
                // The store treats it as a no-op; say so instead of `Repeat set`.
                self.push_toast(ToastLevel::Info, "Repeat unchanged", now);
                vec![EffectCmd::TriggerMotion(MotionEvent::ToastAppear)]
            }
            Ok(rule) => {
                let summary = match &rule {
                    Some((r, m)) => {
                        format!("Repeat set: {}", format_recurrence_token(*m, r))
                    }
                    None => "Repeat cleared".to_owned(),
                };
                vec![EffectCmd::Db(DbRequest::SetRecurrence {
                    task_id,
                    rule,
                    summary,
                    urgency_config: self.config.config.urgency.clone(),
                })]
            }
            Err(err) => {
                self.push_toast(ToastLevel::Warn, err, now);
                vec![EffectCmd::TriggerMotion(MotionEvent::ToastAppear)]
            }
        }
    }

    /// Whether `rule` equals the task's current active series rule (or clears a non-recurring task).
    fn recurrence_unchanged(
        &self,
        task_id: TaskId,
        rule: Option<&(String, RecurrenceMode)>,
    ) -> bool {
        let current = self
            .task_by_id(task_id)
            .and_then(|t| t.series_id)
            .and_then(|sid| self.recurrence_series.get(&sid))
            .filter(|s| s.active);
        match (current, rule) {
            (None, None) => true,
            (Some(series), Some((rrule, mode))) => series.rrule == *rrule && series.mode == *mode,
            _ => false,
        }
    }

    /// Ask the DB worker to run the rollover job once per local day (startup + midnight).
    ///
    /// The day is recorded only when the job succeeded: while a run is in flight no
    /// second one is sent, and a failed run is retried after [`ROLLOVER_RETRY`].
    pub(crate) fn rollover_tick(&mut self, now: Instant) -> Option<EffectCmd> {
        let today = self.today_date();
        if self.last_rollover_date == Some(today) || self.rollover_pending.in_flight.is_some() {
            return None;
        }
        if self.rollover_pending.retry_at.is_some_and(|at| now < at) {
            return None;
        }
        self.rollover_pending = RolloverPending {
            in_flight: Some(today),
            retry_at: None,
        };
        Some(EffectCmd::Db(DbRequest::RunDailyRollover {
            today,
            urgency_config: self.config.config.urgency.clone(),
        }))
    }

    /// The in-flight rollover run finished: record its day.
    pub(crate) fn rollover_succeeded(&mut self) {
        let day = self
            .rollover_pending
            .in_flight
            .take()
            .unwrap_or_else(|| self.today_date());
        self.last_rollover_date = Some(day);
        self.rollover_pending.retry_at = None;
    }

    /// A DB error arrived while a rollover run was in flight. The worker answers in order and
    /// the job is idempotent, so treat it as the rollover failing and retry later.
    pub(crate) fn rollover_failed(&mut self, now: Instant) {
        if self.rollover_pending.in_flight.take().is_some() {
            self.rollover_pending.retry_at = Some(now + ROLLOVER_RETRY);
        }
    }

    /// Toast after a rollover run that moved tasks.
    pub(crate) fn announce_rollover(&mut self, rolled: usize, now: Instant) -> Vec<EffectCmd> {
        if rolled == 0 {
            return Vec::new();
        }
        let glyph = self.glyphs.rollover();
        self.push_toast(
            ToastLevel::Info,
            format!("{glyph} Rolled {rolled} task(s) forward to today"),
            now,
        );
        vec![EffectCmd::TriggerMotion(MotionEvent::ToastAppear)]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_prefixed_bare_raw_and_clear_inputs() {
        let now = Timestamp::from_second(1_797_325_920).unwrap();
        assert_eq!(
            parse_recurrence_input("every:month on last", now).unwrap(),
            Some((
                "FREQ=MONTHLY;BYMONTHDAY=-1".to_owned(),
                RecurrenceMode::Fixed
            ))
        );
        assert_eq!(
            parse_recurrence_input("every!:3d", now).unwrap(),
            Some((
                "FREQ=DAILY;INTERVAL=3".to_owned(),
                RecurrenceMode::AfterCompletion
            ))
        );
        assert_eq!(
            parse_recurrence_input("month on 1st mon", now).unwrap(),
            Some(("FREQ=MONTHLY;BYDAY=1MO".to_owned(), RecurrenceMode::Fixed))
        );
        assert_eq!(
            parse_recurrence_input("every:FREQ=WEEKLY;BYDAY=TU", now).unwrap(),
            Some(("FREQ=WEEKLY;BYDAY=TU".to_owned(), RecurrenceMode::Fixed))
        );
        assert_eq!(parse_recurrence_input("  ", now).unwrap(), None);
        assert_eq!(parse_recurrence_input("none", now).unwrap(), None);
        assert!(parse_recurrence_input("every:fortnightly-ish", now).is_err());
        assert!(parse_recurrence_input("FREQ=HOURLY", now).is_err());
    }

    #[test]
    fn preview_starts_at_first_instance() {
        let today = Date::constant(2026, 12, 16);
        let dates = first_instances_preview(
            "FREQ=MONTHLY;BYMONTHDAY=-1",
            RecurrenceMode::Fixed,
            None,
            today,
        )
        .unwrap();
        assert_eq!(
            dates,
            vec![
                Date::constant(2026, 12, 31),
                Date::constant(2027, 1, 31),
                Date::constant(2027, 2, 28),
                Date::constant(2027, 3, 31),
                Date::constant(2027, 4, 30),
            ]
        );
        assert_eq!(format_preview_date(dates[0], today), "Thu 31 Dec");
        assert_eq!(format_preview_date(dates[1], today), "Sun 31 Jan '27");
    }
}
