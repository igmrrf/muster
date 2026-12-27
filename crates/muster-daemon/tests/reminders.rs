//! Notification scheduler tests with a mock notifier and fake clock. No real
//! desktop notifications are ever posted: only `RecordingNotifier` is used.

use jiff::civil::date;
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use muster_core::config::NotificationsConfig;
use muster_core::{
    AuditActor, Event, EventId, EventStatus, EventTransparency, TaskId, WorkspaceId,
};
use muster_daemon::{
    FakeClock, NotificationKind, NotificationScheduler, RecordingNotifier, ReminderCandidate,
    plan_notifications,
};
use muster_store::{
    DEFAULT_WORKSPACE_SLUG, EventsRepo, FocusKind, FocusRepo, NewTask, Store, TasksRepo,
    WorkspacesRepo,
};

const MIN: i64 = 60;

/// 2026-12-16T08:00:00Z.
fn base() -> Timestamp {
    Timestamp::from_second(1_797_408_000).unwrap()
}

fn at(min: i64) -> Timestamp {
    base().checked_add(SignedDuration::from_mins(min)).unwrap()
}

fn ws(store: &Store) -> WorkspaceId {
    WorkspacesRepo::get_by_slug(store.connection(), DEFAULT_WORKSPACE_SLUG)
        .unwrap()
        .unwrap()
        .id
}

fn add_task(store: &mut Store, title: &str, f: impl FnOnce(&mut NewTask)) -> TaskId {
    let w = ws(store);
    let mut input = NewTask::new(title, w);
    f(&mut input);
    store
        .batch(AuditActor::User, at(-600), |b| TasksRepo::create(b, input))
        .unwrap()
        .0
        .id
}

fn scheduler(
    clock: &FakeClock,
    cfg: NotificationsConfig,
) -> (
    NotificationScheduler<FakeClock, RecordingNotifier>,
    RecordingNotifier,
) {
    let rec = RecordingNotifier::new();
    (
        NotificationScheduler::new(clock.clone(), rec.clone(), cfg, TimeZone::UTC),
        rec,
    )
}

#[test]
fn due_reminder_fires_once_at_default_lead() {
    let mut store = Store::open_in_memory().unwrap();
    add_task(&mut store, "Ship release", |t| {
        t.due_at = Some(at(60));
        t.due_has_time = true;
    });
    let clock = FakeClock::new(at(0));
    let (sched, rec) = scheduler(&clock, NotificationsConfig::default());

    assert!(sched.tick(&store).unwrap().is_empty(), "too early");
    clock.set(at(49));
    assert!(sched.tick(&store).unwrap().is_empty(), "lead is 10 minutes");
    clock.set(at(50));
    let fired = sched.tick(&store).unwrap();
    assert_eq!(fired.len(), 1);
    assert_eq!(fired[0].kind, NotificationKind::TaskDue);
    assert_eq!(fired[0].title, "Due at 09:00: Ship release");
    assert!(fired[0].body.starts_with('#'));

    clock.set(at(51));
    assert!(sched.tick(&store).unwrap().is_empty(), "fires only once");
    assert_eq!(rec.sent().len(), 1);

    // A fresh scheduler (e.g. after restart) on the same DB does not re-fire.
    let (again, rec2) = scheduler(&clock, NotificationsConfig::default());
    assert!(again.tick(&store).unwrap().is_empty());
    assert!(rec2.sent().is_empty());
}

#[test]
fn time_block_event_and_focus_end_reminders() {
    let mut store = Store::open_in_memory().unwrap();
    let w = ws(&store);
    let task = add_task(&mut store, "Write spec", |t| {
        t.start_at = Some(at(30));
        t.end_at = Some(at(90));
    });
    let event = Event {
        id: EventId::new(),
        workspace_id: w,
        calendar_id: "local".to_owned(),
        provider_id: "ev-1".to_owned(),
        etag: None,
        title: "Standup".to_owned(),
        start: at(40),
        end: at(55),
        all_day: false,
        location: Some("Room 2".to_owned()),
        meet_url: None,
        attendees: vec![],
        status: EventStatus::Confirmed,
        transparency: EventTransparency::Opaque,
        blocks_planner: true,
        linked_task_id: None,
        updated_at: at(0),
        visible: true,
    };
    store
        .batch(AuditActor::User, at(0), |b| EventsRepo::create(b, &event))
        .unwrap();
    store
        .batch(AuditActor::User, at(0), |b| {
            FocusRepo::start(b, task, FocusKind::Work, 25 * MIN, 0)
        })
        .unwrap();

    let clock = FakeClock::new(at(20));
    let (sched, rec) = scheduler(&clock, NotificationsConfig::default());
    let fired = sched.tick(&store).unwrap();
    assert_eq!(fired.len(), 1);
    assert_eq!(fired[0].kind, NotificationKind::TimeBlock);
    assert_eq!(fired[0].title, "Starts at 08:30: Write spec");

    clock.set(at(25));
    let fired = sched.tick(&store).unwrap();
    assert_eq!(fired.len(), 1);
    assert_eq!(fired[0].kind, NotificationKind::FocusEnd);
    assert_eq!(fired[0].title, "Focus session complete");
    assert!(fired[0].body.contains("Write spec"));

    clock.set(at(35));
    let fired = sched.tick(&store).unwrap();
    assert_eq!(fired.len(), 1);
    assert_eq!(fired[0].kind, NotificationKind::EventStart);
    assert_eq!(fired[0].title, "Standup at 08:40");
    assert_eq!(fired[0].body, "Room 2");
    assert_eq!(rec.sent().len(), 3);
}

#[test]
fn paused_focus_session_does_not_notify_and_extend_rearms() {
    let mut store = Store::open_in_memory().unwrap();
    let task = add_task(&mut store, "Deep work", |_| {});
    store
        .batch(AuditActor::User, at(0), |b| {
            FocusRepo::start(b, task, FocusKind::Work, 25 * MIN, 0)
        })
        .unwrap();
    store
        .batch(AuditActor::User, at(10), FocusRepo::pause)
        .unwrap();
    let clock = FakeClock::new(at(30));
    let (sched, _rec) = scheduler(&clock, NotificationsConfig::default());
    assert!(
        sched.tick(&store).unwrap().is_empty(),
        "paused: no end time"
    );

    store
        .batch(AuditActor::User, at(30), FocusRepo::resume)
        .unwrap();
    clock.set(at(45));
    let fired = sched.tick(&store).unwrap();
    assert_eq!(fired.len(), 1, "15 remaining minutes elapsed");
    assert_eq!(fired[0].kind, NotificationKind::FocusEnd);

    // Extending re-arms the end notification for the new planned end.
    store
        .batch(AuditActor::User, at(45), |b| FocusRepo::extend(b, 5 * MIN))
        .unwrap();
    clock.set(at(49));
    assert!(sched.tick(&store).unwrap().is_empty());
    clock.set(at(50));
    assert_eq!(sched.tick(&store).unwrap().len(), 1);
}

#[test]
fn missed_reminders_after_sleep_coalesce_into_one_summary() {
    let mut store = Store::open_in_memory().unwrap();
    for (i, title) in ["Pay invoice", "Call bank", "Review PR"].iter().enumerate() {
        let due = at(30 + 20 * i64::try_from(i).unwrap());
        add_task(&mut store, title, |t| {
            t.due_at = Some(due);
            t.due_has_time = true;
        });
    }
    // A reminder that becomes due exactly at wake time stays individual.
    add_task(&mut store, "Stand up", |t| {
        t.due_at = Some(at(190));
        t.due_has_time = true;
    });

    let clock = FakeClock::new(at(0));
    let (sched, rec) = scheduler(&clock, NotificationsConfig::default());
    assert!(sched.tick(&store).unwrap().is_empty());

    // Laptop sleeps for 3 hours: three reminders (fire at 20, 40, 60 min) are missed.
    clock.advance_secs(3 * 3600);
    let fired = sched.tick(&store).unwrap();
    assert_eq!(fired.len(), 2, "{fired:?}");
    let summary = &fired[0];
    assert_eq!(summary.kind, NotificationKind::MissedSummary);
    assert_eq!(summary.title, "3 missed reminders");
    assert!(summary.body.contains("Pay invoice"));
    assert!(summary.body.contains("Call bank"));
    assert!(summary.body.contains("Review PR"));
    assert_eq!(fired[1].kind, NotificationKind::TaskDue);
    assert!(fired[1].title.contains("Stand up"));

    // Nothing repeats on the next ticks.
    clock.advance_secs(60);
    assert!(sched.tick(&store).unwrap().is_empty());
    assert_eq!(rec.sent().len(), 2);
}

#[test]
fn single_missed_reminder_is_not_summarised_and_ancient_ones_are_ignored() {
    let mut store = Store::open_in_memory().unwrap();
    add_task(&mut store, "Water plants", |t| {
        t.due_at = Some(at(30));
        t.due_has_time = true;
    });
    add_task(&mut store, "Ancient overdue", |t| {
        t.due_at = Some(at(-3 * 24 * 60));
        t.due_has_time = true;
    });
    let clock = FakeClock::new(at(120));
    let (sched, _rec) = scheduler(&clock, NotificationsConfig::default());
    let fired = sched.tick(&store).unwrap();
    assert_eq!(fired.len(), 1);
    assert_eq!(fired[0].kind, NotificationKind::TaskDue);
    assert!(fired[0].title.contains("Water plants"));
}

#[test]
fn date_only_due_reminds_at_configured_hour_and_reschedule_rearms() {
    let mut store = Store::open_in_memory().unwrap();
    // Date-only due (stored as local EOD) on 2026-12-16.
    let task = add_task(&mut store, "Renew passport", |t| {
        t.due_at = Some(at(9 * 60));
        t.due_has_time = false;
    });
    let clock = FakeClock::new(at(59));
    let (sched, _rec) = scheduler(&clock, NotificationsConfig::default());
    assert!(sched.tick(&store).unwrap().is_empty());
    clock.set(at(60)); // 09:00 UTC
    let fired = sched.tick(&store).unwrap();
    assert_eq!(fired.len(), 1);
    assert_eq!(fired[0].title, "Due today: Renew passport");

    // Rescheduling to a timed due date re-arms a new reminder.
    let mut t = TasksRepo::get(store.connection(), task).unwrap().unwrap();
    t.due_at = Some(at(120));
    t.due_has_time = true;
    store
        .batch(AuditActor::User, at(61), |b| TasksRepo::update(b, &t))
        .unwrap();
    clock.set(at(110));
    assert_eq!(sched.tick(&store).unwrap().len(), 1);
}

#[test]
fn done_tasks_and_disabled_config_never_notify() {
    let mut store = Store::open_in_memory().unwrap();
    add_task(&mut store, "Already done", |t| {
        t.status = muster_core::TaskStatus::Done;
        t.due_at = Some(at(10));
        t.due_has_time = true;
    });
    add_task(&mut store, "Open task", |t| {
        t.due_at = Some(at(10));
        t.due_has_time = true;
    });
    let clock = FakeClock::new(at(5));
    let cfg = NotificationsConfig {
        enabled: false,
        ..NotificationsConfig::default()
    };
    let (off, rec_off) = scheduler(&clock, cfg);
    assert!(off.tick(&store).unwrap().is_empty());
    assert!(rec_off.sent().is_empty());

    let (on, _rec) = scheduler(&clock, NotificationsConfig::default());
    let fired = on.tick(&store).unwrap();
    assert_eq!(fired.len(), 1);
    assert!(fired[0].title.contains("Open task"));
}

#[test]
fn daily_brief_ready_fires_once_per_day() {
    let store = Store::open_in_memory().unwrap();
    let clock = FakeClock::new(at(0));
    let (sched, rec) = scheduler(&clock, NotificationsConfig::default());
    assert!(sched.brief_ready(&store, date(2026, 12, 16)).unwrap());
    assert!(!sched.brief_ready(&store, date(2026, 12, 16)).unwrap());
    assert!(sched.brief_ready(&store, date(2026, 12, 17)).unwrap());
    let sent = rec.sent();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0].kind, NotificationKind::DailyBrief);
    // The daemon cannot know the key bound to the brief, so the text names none.
    assert_eq!(sent[0].body, "Your brief for 2026-12-16 is ready in Muster");

    let cfg = NotificationsConfig {
        daily_brief: false,
        ..NotificationsConfig::default()
    };
    let (off, _) = scheduler(&clock, cfg);
    assert!(!off.brief_ready(&store, date(2026, 12, 18)).unwrap());
}

#[test]
fn plan_never_coalesces_focus_end() {
    let cfg = NotificationsConfig::default();
    let cand = |key: &str, kind, min| ReminderCandidate {
        key: key.to_owned(),
        kind,
        fire_at: at(min),
        title: key.to_owned(),
        body: String::new(),
    };
    let planned = plan_notifications(
        vec![
            cand("focus", NotificationKind::FocusEnd, 0),
            cand("a", NotificationKind::TaskDue, 1),
            cand("b", NotificationKind::EventStart, 2),
            cand("future", NotificationKind::TaskDue, 500),
            cand("fired", NotificationKind::TaskDue, 3),
        ],
        |k| k == "fired",
        at(120),
        &cfg,
    );
    assert_eq!(planned.len(), 2);
    assert_eq!(
        planned[0].notification.kind,
        NotificationKind::MissedSummary
    );
    assert_eq!(planned[0].keys, vec!["a".to_owned(), "b".to_owned()]);
    assert_eq!(planned[1].notification.kind, NotificationKind::FocusEnd);
}

#[test]
fn missed_reminders_skip_tasks_created_after_reminder_time() {
    let mut store = Store::open_in_memory().unwrap();
    let w = ws(&store);

    // Task created at 07:00 UTC with date-only due today -> 09:00 UTC reminder (>= created_at).
    let mut earlier = NewTask::new("Earlier task", w);
    earlier.due_at = Some(at(60));
    earlier.due_has_time = false;
    store
        .batch(AuditActor::User, at(-60), |b| TasksRepo::create(b, earlier))
        .unwrap();

    // Task created at 15:00 UTC with date-only due today -> 09:00 UTC reminder (< created_at).
    let mut later = NewTask::new("Created after 09:00", w);
    later.due_at = Some(at(60));
    later.due_has_time = false;
    store
        .batch(AuditActor::User, at(7 * 60), |b| {
            TasksRepo::create(b, later)
        })
        .unwrap();

    // Timed task created at 15:00 UTC with due_at 14:00 UTC -> 13:45 UTC (< created_at).
    let mut timed_later = NewTask::new("Timed in past", w);
    timed_later.due_at = Some(at(6 * 60));
    timed_later.due_has_time = true;
    store
        .batch(AuditActor::User, at(7 * 60), |b| {
            TasksRepo::create(b, timed_later)
        })
        .unwrap();

    let clock = FakeClock::new(at(7 * 60 + 5)); // 15:05 UTC
    let (sched, _rec) = scheduler(&clock, NotificationsConfig::default());
    let fired = sched.tick(&store).unwrap();
    assert_eq!(fired.len(), 1, "expected only Earlier task, got: {fired:?}");
    assert!(fired[0].title.contains("Earlier task"));
}

/// B17 nit: timed due dates, time blocks and date-only due dates share one rule. A reminder whose
/// lead time started before the task existed fires from the creation time, so a task created a
/// moment ago never shows up in an "N missed reminders" summary; a date-only reminder hour
/// before creation is skipped.
#[test]
fn missed_count_rule_is_the_same_for_timed_due_start_and_date_only() {
    let mut store = Store::open_in_memory().unwrap();
    let w = ws(&store);

    // Genuinely missed: created 07:00, due 09:00 (fire 08:50).
    let mut missed = NewTask::new("Really missed", w);
    missed.due_at = Some(at(60));
    missed.due_has_time = true;
    store
        .batch(AuditActor::User, at(-60), |b| TasksRepo::create(b, missed))
        .unwrap();

    // Created 15:02, due 15:10 (lead starts 15:00, before creation).
    let mut timed = NewTask::new("Timed soon", w);
    timed.due_at = Some(at(7 * 60 + 10));
    timed.due_has_time = true;
    store
        .batch(AuditActor::User, at(7 * 60 + 2), |b| {
            TasksRepo::create(b, timed)
        })
        .unwrap();

    // Created 15:02, starts 15:10 (lead starts 15:00, before creation).
    let mut block = NewTask::new("Block soon", w);
    block.start_at = Some(at(7 * 60 + 10));
    store
        .batch(AuditActor::User, at(7 * 60 + 2), |b| {
            TasksRepo::create(b, block)
        })
        .unwrap();

    // Created 15:02, date-only due today (09:00 reminder hour, before creation): skipped.
    let mut dated = NewTask::new("Date only", w);
    dated.due_at = Some(at(60));
    dated.due_has_time = false;
    store
        .batch(AuditActor::User, at(7 * 60 + 2), |b| {
            TasksRepo::create(b, dated)
        })
        .unwrap();

    // 15:03 is within the 2 min grace of the 15:02 creation, past it for the 15:00 lead start.
    let clock = FakeClock::new(at(7 * 60 + 3));
    let (sched, _rec) = scheduler(&clock, NotificationsConfig::default());
    let fired = sched.tick(&store).unwrap();
    assert!(
        fired
            .iter()
            .all(|n| n.kind != NotificationKind::MissedSummary),
        "nothing created a moment ago is counted as missed: {fired:?}"
    );
    let titles: Vec<&str> = fired.iter().map(|n| n.title.as_str()).collect();
    assert_eq!(fired.len(), 3, "{titles:?}");
    assert!(titles.iter().any(|t| t.contains("Really missed")));
    assert!(titles.iter().any(|t| t.contains("Timed soon")));
    assert!(titles.iter().any(|t| t.contains("Block soon")));
    assert!(!titles.iter().any(|t| t.contains("Date only")));
}
