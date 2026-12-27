//! Reminder & notification scheduler with sleep/wake coalescing (SPEC §6.8).
//!
//! The scheduler is synchronous (no Tokio) so it can run on the TUI's SQLite worker thread or
//! inside the daemon. Each tick:
//!
//! 1. [`collect_candidates`] derives reminder candidates from SQLite: task due dates
//!    (default lead before a timed due date, or `date_only_hour` on a date-only due date),
//!    task time blocks, upcoming events, and the active focus session's planned end.
//! 2. [`plan_notifications`] keeps candidates whose fire time has passed (within
//!    `max_lookback_hours`). Candidates that fired within `missed_grace_min` are "fresh" and
//!    notify individually; older ones were missed (e.g. the Mac slept or Muster was closed).
//!    Two or more missed reminders coalesce into a single summary notification.
//! 3. Keys are claimed in `notification_log` so every reminder fires once, across restarts and
//!    across processes sharing the database.

use std::sync::{Arc, Mutex};

use jiff::civil::{Date, Time};
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp, ZonedDateTime};
use muster_core::EventStatus;
use muster_core::config::NotificationsConfig;
use muster_store::{
    EventsRepo, FocusKind, FocusRepo, NotificationLogRepo, Store, StoreError, TaskFilter, TasksRepo,
};
use thiserror::Error;

use crate::notifier::{Notification, NotificationKind, Notifier};

/// Notification log rows older than this are pruned on each tick.
const LOG_RETENTION_DAYS: i64 = 30;
/// Maximum titles listed in a coalesced summary body.
const SUMMARY_MAX_TITLES: usize = 5;

/// Errors produced while computing or delivering reminders.
#[derive(Debug, Error)]
pub enum SchedulerError {
    #[error(transparent)]
    Store(#[from] StoreError),
}

/// Source of "now" for the scheduler (a fake clock in tests).
pub trait Clock: Send + Sync {
    fn now(&self) -> Timestamp;
}

/// Wall-clock [`Clock`].
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Timestamp {
        Timestamp::now()
    }
}

/// Manually driven [`Clock`] for deterministic tests.
#[derive(Debug, Clone)]
pub struct FakeClock {
    now: Arc<Mutex<Timestamp>>,
}

impl FakeClock {
    #[must_use]
    pub fn new(start: Timestamp) -> Self {
        Self {
            now: Arc::new(Mutex::new(start)),
        }
    }

    /// Set the current time.
    pub fn set(&self, ts: Timestamp) {
        if let Ok(mut g) = self.now.lock() {
            *g = ts;
        }
    }

    /// Advance the current time by `secs` seconds (e.g. to simulate sleep).
    pub fn advance_secs(&self, secs: i64) {
        if let Ok(mut g) = self.now.lock()
            && let Ok(next) = g.checked_add(SignedDuration::from_secs(secs))
        {
            *g = next;
        }
    }
}

impl Clock for FakeClock {
    fn now(&self) -> Timestamp {
        self.now.lock().map(|g| *g).unwrap_or(Timestamp::UNIX_EPOCH)
    }
}

/// A potential notification with its scheduled fire time and de-duplication key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReminderCandidate {
    /// Unique key; re-keyed when the underlying time changes so rescheduling re-arms it.
    pub key: String,
    pub kind: NotificationKind,
    pub fire_at: Timestamp,
    pub title: String,
    pub body: String,
}

/// A planned notification and the candidate keys it consumes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedNotification {
    pub keys: Vec<String>,
    pub notification: Notification,
}

fn minus_min(ts: Timestamp, min: u32) -> Timestamp {
    ts.checked_sub(SignedDuration::from_mins(i64::from(min)))
        .unwrap_or(ts)
}

fn local_hhmm(ts: Timestamp, tz: &TimeZone) -> String {
    let z = ZonedDateTime::new(ts, tz.clone());
    format!("{:02}:{:02}", z.hour(), z.minute())
}

fn date_at_hour(date: Date, hour: u8, tz: &TimeZone) -> Option<Timestamp> {
    let h = i8::try_from(hour).ok()?;
    let time = Time::new(h, 0, 0, 0).ok()?;
    tz.to_ambiguous_zoned_datetime(date.to_datetime(time))
        .compatible()
        .ok()
        .map(|z| z.timestamp())
}

/// Fire time of a task reminder: one rule for timed due dates, date-only due dates and time
/// blocks (B17).
///
/// `subject` is the moment the reminder is about: the due time, the block start, or for a
/// date-only due date the `date_only_hour` reminder itself. A subject before the task existed
/// is skipped. A lead time that had already started when the task was created fires from the
/// creation time, never earlier, so a reminder is only "missed" (and coalesced into an
/// "N missed reminders" summary) after the task existed and nothing delivered it.
fn reminder_fire_at(
    fire_at: Timestamp,
    subject: Timestamp,
    created: Timestamp,
) -> Option<Timestamp> {
    (subject >= created).then(|| fire_at.max(created))
}

fn task_label(display_id: u64, title: &str) -> String {
    format!("#{display_id} {title}")
}

/// Derive reminder candidates from SQLite as of `now` using the local `tz`.
///
/// Only candidates with `fire_at` within `[now - max_lookback_hours, now + 1 day]` are returned.
pub fn collect_candidates(
    store: &Store,
    now: Timestamp,
    cfg: &NotificationsConfig,
    tz: &TimeZone,
) -> Result<Vec<ReminderCandidate>, SchedulerError> {
    let conn = store.connection();
    let lookback = now
        .checked_sub(SignedDuration::from_hours(i64::from(
            cfg.max_lookback_hours,
        )))
        .unwrap_or(now);
    let horizon = now
        .checked_add(SignedDuration::from_hours(24))
        .unwrap_or(now);
    let in_window = |ts: Timestamp| ts >= lookback && ts <= horizon;
    let mut out = Vec::new();

    let tasks = TasksRepo::list(conn, &TaskFilter::default())?;
    for task in tasks
        .iter()
        .filter(|t| t.status.is_open() && t.deleted_at.is_none())
    {
        let label = task_label(task.display_id.get(), &task.title);
        if let Some(due) = task.due_at {
            if task.due_has_time {
                if let Some(fire_at) =
                    reminder_fire_at(minus_min(due, cfg.default_lead_min), due, task.created_at)
                    && in_window(fire_at)
                {
                    out.push(ReminderCandidate {
                        key: format!("due:{}:{}", task.id, due.as_second()),
                        kind: NotificationKind::TaskDue,
                        fire_at,
                        title: format!("Due at {}: {}", local_hhmm(due, tz), task.title),
                        body: label.clone(),
                    });
                }
            } else {
                let due_date = ZonedDateTime::new(due, tz.clone()).date();
                if let Some(fire_at) = date_at_hour(due_date, cfg.date_only_hour, tz)
                    .and_then(|fire| reminder_fire_at(fire, fire, task.created_at))
                    && in_window(fire_at)
                {
                    out.push(ReminderCandidate {
                        key: format!("due-date:{}:{due_date}", task.id),
                        kind: NotificationKind::TaskDue,
                        fire_at,
                        title: format!("Due today: {}", task.title),
                        body: label.clone(),
                    });
                }
            }
        }
        if let Some(start) = task.start_at
            && let Some(fire_at) = reminder_fire_at(
                minus_min(start, cfg.default_lead_min),
                start,
                task.created_at,
            )
            && in_window(fire_at)
        {
            out.push(ReminderCandidate {
                key: format!("block:{}:{}", task.id, start.as_second()),
                kind: NotificationKind::TimeBlock,
                fire_at,
                title: format!("Starts at {}: {}", local_hhmm(start, tz), task.title),
                body: label,
            });
        }
    }

    let events = EventsRepo::list_range(conn, lookback, horizon)?;
    for ev in events
        .iter()
        .filter(|e| !e.all_day && e.status != EventStatus::Cancelled)
    {
        let fire_at = minus_min(ev.start, cfg.event_lead_min);
        if in_window(fire_at) {
            let body = ev
                .location
                .clone()
                .or_else(|| ev.meet_url.clone())
                .unwrap_or_default();
            out.push(ReminderCandidate {
                key: format!("event:{}:{}", ev.id, ev.start.as_second()),
                kind: NotificationKind::EventStart,
                fire_at,
                title: format!("{} at {}", ev.title, local_hhmm(ev.start, tz)),
                body,
            });
        }
    }

    if cfg.focus_end
        && let Some(session) = FocusRepo::active(conn)?
        && let Some(end) = session.planned_end()
        && in_window(end)
    {
        let task_title = TasksRepo::get(conn, session.task_id)?
            .map(|t| task_label(t.display_id.get(), &t.title))
            .unwrap_or_default();
        let title = match session.kind {
            FocusKind::Work => "Focus session complete".to_owned(),
            FocusKind::ShortBreak | FocusKind::LongBreak => {
                format!("{} over", session.kind.label())
            }
        };
        out.push(ReminderCandidate {
            key: format!("focus-end:{}:{}", session.id, session.planned_secs),
            kind: NotificationKind::FocusEnd,
            fire_at: end,
            title,
            body: task_title,
        });
    }

    Ok(out)
}

/// Pure planning step: decide which notifications to post at `now`.
///
/// `already_fired` filters keys that were delivered previously.
#[must_use]
pub fn plan_notifications(
    candidates: Vec<ReminderCandidate>,
    already_fired: impl Fn(&str) -> bool,
    now: Timestamp,
    cfg: &NotificationsConfig,
) -> Vec<PlannedNotification> {
    let grace_start = minus_min(now, cfg.missed_grace_min);
    let lookback = now
        .checked_sub(SignedDuration::from_hours(i64::from(
            cfg.max_lookback_hours,
        )))
        .unwrap_or(now);

    let mut due: Vec<ReminderCandidate> = candidates
        .into_iter()
        .filter(|c| c.fire_at <= now && c.fire_at >= lookback && !already_fired(&c.key))
        .collect();
    due.sort_by(|a, b| a.fire_at.cmp(&b.fire_at).then_with(|| a.key.cmp(&b.key)));
    due.dedup_by(|a, b| a.key == b.key);

    let (missed, fresh): (Vec<_>, Vec<_>) = due
        .into_iter()
        .partition(|c| c.kind.coalescible() && c.fire_at < grace_start);

    let mut out = Vec::new();
    if missed.len() >= 2 {
        let mut body_lines: Vec<String> = missed
            .iter()
            .take(SUMMARY_MAX_TITLES)
            .map(|c| format!("- {}", c.title))
            .collect();
        if missed.len() > SUMMARY_MAX_TITLES {
            body_lines.push(format!("+ {} more", missed.len() - SUMMARY_MAX_TITLES));
        }
        out.push(PlannedNotification {
            keys: missed.iter().map(|c| c.key.clone()).collect(),
            notification: Notification {
                kind: NotificationKind::MissedSummary,
                title: format!("{} missed reminders", missed.len()),
                body: body_lines.join("\n"),
            },
        });
    } else {
        out.extend(missed.into_iter().map(single));
    }
    out.extend(fresh.into_iter().map(single));
    out
}

fn single(c: ReminderCandidate) -> PlannedNotification {
    PlannedNotification {
        keys: vec![c.key],
        notification: Notification {
            kind: c.kind,
            title: c.title,
            body: c.body,
        },
    }
}

/// Compute, claim, and return the notifications due at `now` (does not post them).
///
/// Claiming happens in `notification_log`; a planned notification is returned only if at least
/// one of its keys was newly claimed, so concurrent processes never double-notify.
pub fn due_notifications(
    store: &Store,
    now: Timestamp,
    cfg: &NotificationsConfig,
    tz: &TimeZone,
) -> Result<Vec<Notification>, SchedulerError> {
    if !cfg.enabled {
        return Ok(Vec::new());
    }
    let conn = store.connection();
    let candidates = collect_candidates(store, now, cfg, tz)?;
    let planned = plan_notifications(
        candidates,
        |key| NotificationLogRepo::is_fired(conn, key).unwrap_or(false),
        now,
        cfg,
    );
    let mut out = Vec::new();
    for p in planned {
        let mut claimed_any = false;
        for key in &p.keys {
            claimed_any |=
                NotificationLogRepo::claim(conn, key, p.notification.kind.as_str(), now)?;
        }
        if claimed_any {
            out.push(p.notification);
        }
    }
    let cutoff = now
        .checked_sub(SignedDuration::from_hours(LOG_RETENTION_DAYS * 24))
        .unwrap_or(now);
    NotificationLogRepo::prune(conn, cutoff)?;
    Ok(out)
}

/// Claim and build the "Daily Brief ready" notification for `date` (once per day).
pub fn brief_ready_notification(
    store: &Store,
    date: Date,
    now: Timestamp,
    cfg: &NotificationsConfig,
) -> Result<Option<Notification>, SchedulerError> {
    if !cfg.enabled || !cfg.daily_brief {
        return Ok(None);
    }
    let kind = NotificationKind::DailyBrief;
    if !NotificationLogRepo::claim(
        store.connection(),
        &format!("brief:{date}"),
        kind.as_str(),
        now,
    )? {
        return Ok(None);
    }
    Ok(Some(Notification {
        kind,
        title: "Daily Brief ready".to_owned(),
        // The daemon does not read `keys.toml`, so the text names no key.
        body: format!("Your brief for {date} is ready in Muster"),
    }))
}

/// Ticking scheduler combining a [`Clock`], a [`Notifier`], and notification settings.
pub struct NotificationScheduler<C: Clock, N: Notifier> {
    clock: C,
    notifier: N,
    cfg: NotificationsConfig,
    tz: TimeZone,
}

impl<C: Clock, N: Notifier> NotificationScheduler<C, N> {
    /// Create a scheduler using the given local time zone.
    pub fn new(clock: C, notifier: N, cfg: NotificationsConfig, tz: TimeZone) -> Self {
        Self {
            clock,
            notifier,
            cfg,
            tz,
        }
    }

    /// Run one scheduler tick, posting due notifications. Returns what was posted.
    pub fn tick(&self, store: &Store) -> Result<Vec<Notification>, SchedulerError> {
        let due = due_notifications(store, self.clock.now(), &self.cfg, &self.tz)?;
        for n in &due {
            if let Err(err) = self.notifier.notify(n) {
                tracing::warn!(%err, "failed to post notification");
            }
        }
        Ok(due)
    }

    /// Post the Daily Brief ready notification for `date` (once per day).
    pub fn brief_ready(&self, store: &Store, date: Date) -> Result<bool, SchedulerError> {
        let Some(n) = brief_ready_notification(store, date, self.clock.now(), &self.cfg)? else {
            return Ok(false);
        };
        if let Err(err) = self.notifier.notify(&n) {
            tracing::warn!(%err, "failed to post notification");
        }
        Ok(true)
    }
}
