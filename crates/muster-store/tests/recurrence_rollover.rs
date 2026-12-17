//! Ticket 08 store tests on a real temp-file SQLite DB: single-open-instance invariant,
//! `fixed`/`after_completion` generation, EXDATE on skip/delete, "this and following" split,
//! undo, and daily rollover idempotency (§6.7, ADR-0003).

use jiff::civil::{Date, Time};
use jiff::tz::TimeZone;
use jiff::{Timestamp, ToSpan};
use muster_core::{AuditActor, RecurrenceMode, TaskStatus, WorkspaceId, local_timestamp};
use muster_store::{
    LATEST_VERSION, NewTask, SeriesEditScope, SeriesRepo, Store, TasksRepo, WorkspacesRepo,
};
use tempfile::TempDir;

fn get(store: &Store, id: muster_core::TaskId) -> muster_core::Task {
    TasksRepo::get(store.connection(), id).unwrap().unwrap()
}

fn open_store() -> (TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("muster.db")).unwrap();
    (dir, store)
}

fn personal(store: &Store) -> WorkspaceId {
    WorkspacesRepo::get_by_slug(store.connection(), "personal")
        .unwrap()
        .unwrap()
        .id
}

fn now_on(date: Date) -> Timestamp {
    local_timestamp(date, Time::constant(10, 0, 0, 0), &TimeZone::UTC).unwrap()
}

fn open_in_series(store: &Store, task: &muster_core::Task) -> Vec<muster_core::Task> {
    SeriesRepo::open_instances(store.connection(), task.series_id.unwrap()).unwrap()
}

fn create_recurring(
    store: &mut Store,
    title: &str,
    sched: Option<Date>,
    rrule: &str,
    mode: RecurrenceMode,
    today: Date,
) -> muster_core::Task {
    let ws = personal(store);
    let tz = TimeZone::UTC;
    let (task, _) = store
        .batch(AuditActor::User, now_on(today), |b| {
            let mut input = NewTask::new(title, ws);
            input.status = TaskStatus::Todo;
            input.scheduled_for = sched;
            SeriesRepo::create_recurring_task(b, input, rrule, mode, today, &tz)
        })
        .unwrap();
    task
}

#[test]
fn migration_version_three_applies_with_gap() {
    let (_dir, store) = open_store();
    // v3 is registered; later tickets' migrations (e.g. v4) may follow it.
    // LATEST_VERSION is the highest registered version, so it is >= 3.
    assert_eq!(
        muster_store::migrations::MIGRATIONS
            .iter()
            .map(|m| m.version)
            .max(),
        Some(LATEST_VERSION)
    );
    assert!(
        muster_store::migrations::MIGRATIONS
            .iter()
            .any(|m| m.version == 3)
    );
    assert_eq!(store.user_version().unwrap(), LATEST_VERSION);
    let has_index: i64 = store
        .connection()
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE name = 'idx_tasks_series_single_open';",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(has_index, 1);
}

#[test]
fn fixed_overdue_by_five_days_creates_exactly_one_future_instance() {
    let (_dir, mut store) = open_store();
    let start = Date::constant(2026, 12, 1);
    let task = create_recurring(
        &mut store,
        "Water plants",
        Some(start),
        "FREQ=DAILY",
        RecurrenceMode::Fixed,
        start,
    );
    let today = Date::constant(2026, 12, 6); // 5 days overdue
    let tz = TimeZone::UTC;
    let (outcome, _) = store
        .batch(AuditActor::User, now_on(today), |b| {
            SeriesRepo::complete_instance(b, task.id, today, &tz)
        })
        .unwrap();
    assert_eq!(outcome.instance.status, TaskStatus::Done);
    let next = outcome.next.expect("next instance");
    assert_eq!(next.scheduled_for, Some(Date::constant(2026, 12, 7)));
    assert_eq!(next.title, "Water plants");
    assert_eq!(next.series_id, task.series_id);

    let open = open_in_series(&store, &task);
    assert_eq!(open.len(), 1, "never more than one open instance");
    let all_in_series: i64 = store
        .connection()
        .query_row(
            "SELECT COUNT(*) FROM tasks WHERE series_id = ?1;",
            [task.series_id.unwrap().to_string()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(all_in_series, 2, "no pile-up of missed dates");

    // Completing the already-done instance again never creates a second successor.
    let (again, _) = store
        .batch(AuditActor::User, now_on(today), |b| {
            SeriesRepo::complete_instance(b, task.id, today, &tz)
        })
        .unwrap();
    assert!(again.next.is_none());
    assert_eq!(open_in_series(&store, &task).len(), 1);
}

#[test]
fn db_constraint_rejects_second_open_instance() {
    let (_dir, mut store) = open_store();
    let day = Date::constant(2026, 12, 1);
    let task = create_recurring(
        &mut store,
        "Standup",
        Some(day),
        "FREQ=WEEKLY",
        RecurrenceMode::Fixed,
        day,
    );
    let ws = personal(&store);
    let err = store
        .batch(AuditActor::User, now_on(day), |b| {
            let mut dup = NewTask::new("Standup copy", ws);
            dup.series_id = task.series_id;
            TasksRepo::create(b, dup)
        })
        .unwrap_err();
    assert!(err.to_string().contains("UNIQUE"), "{err}");
}

#[test]
fn after_completion_anchors_on_completion_date_and_keeps_due_time() {
    let (_dir, mut store) = open_store();
    let ws = personal(&store);
    let tz = TimeZone::get("America/New_York").unwrap();
    let created = Date::constant(2026, 3, 2);
    let due = local_timestamp(created, Time::constant(9, 0, 0, 0), &tz).unwrap();
    let (task, _) = store
        .batch(AuditActor::User, now_on(created), |b| {
            let mut input = NewTask::new("Stretch", ws);
            input.status = TaskStatus::Todo;
            input.due_at = Some(due);
            input.due_has_time = true;
            SeriesRepo::create_recurring_task(
                b,
                input,
                "FREQ=DAILY;INTERVAL=3",
                RecurrenceMode::AfterCompletion,
                created,
                &tz,
            )
        })
        .unwrap();
    // Completed late on 7 Mar; DST starts 8 Mar -> next due 10 Mar 09:00 EDT.
    let completed_on = Date::constant(2026, 3, 7);
    let (outcome, _) = store
        .batch(AuditActor::User, now_on(completed_on), |b| {
            SeriesRepo::complete_instance(b, task.id, completed_on, &tz)
        })
        .unwrap();
    let next = outcome.next.unwrap();
    let z = next.due_at.unwrap().to_zoned_datetime(tz.clone());
    assert_eq!(z.date(), Date::constant(2026, 3, 10));
    assert_eq!((z.hour(), z.minute()), (9, 0));
    assert!(next.due_has_time);
}

#[test]
fn skip_and_delete_record_exdate_and_keep_series_active() {
    let (_dir, mut store) = open_store();
    let day = Date::constant(2026, 12, 7); // Monday
    let task = create_recurring(
        &mut store,
        "Review inbox",
        Some(day),
        "FREQ=WEEKLY;BYDAY=MO",
        RecurrenceMode::Fixed,
        day,
    );
    let sid = task.series_id.unwrap();
    let tz = TimeZone::UTC;

    let (skipped, _) = store
        .batch(AuditActor::User, now_on(day), |b| {
            SeriesRepo::skip_instance(b, task.id, day, &tz)
        })
        .unwrap();
    assert_eq!(skipped.instance.status, TaskStatus::Cancelled);
    let second = skipped.next.unwrap();
    assert_eq!(second.scheduled_for, Some(Date::constant(2026, 12, 14)));
    let s = SeriesRepo::get(store.connection(), sid).unwrap().unwrap();
    assert!(s.series.active);
    assert_eq!(s.series.exdates, vec![day]);

    let (deleted, _) = store
        .batch(AuditActor::User, now_on(day), |b| {
            SeriesRepo::delete_instance(b, second.id, day, &tz)
        })
        .unwrap();
    assert!(deleted.instance.deleted_at.is_some());
    let third = deleted.next.unwrap();
    assert_eq!(third.scheduled_for, Some(Date::constant(2026, 12, 21)));
    let s = SeriesRepo::get(store.connection(), sid).unwrap().unwrap();
    assert!(s.series.active);
    assert_eq!(s.series.exdates, vec![day, Date::constant(2026, 12, 14)]);
    assert_eq!(
        s.series.current_occurrence,
        Some(Date::constant(2026, 12, 21))
    );
    assert_eq!(open_in_series(&store, &task).len(), 1);
}

#[test]
fn this_and_following_splits_without_touching_history() {
    let (_dir, mut store) = open_store();
    let day = Date::constant(2026, 12, 1);
    let tz = TimeZone::UTC;
    let first = create_recurring(
        &mut store,
        "Weekly report",
        Some(day),
        "FREQ=WEEKLY",
        RecurrenceMode::Fixed,
        day,
    );
    let old_sid = first.series_id.unwrap();
    let (out, _) = store
        .batch(AuditActor::User, now_on(day), |b| {
            SeriesRepo::complete_instance(b, first.id, day, &tz)
        })
        .unwrap();
    let completed_before = TasksRepo::get(store.connection(), first.id)
        .unwrap()
        .unwrap();
    let mut second = out.next.unwrap();

    // "This instance" override: template unchanged.
    second.priority = muster_core::Priority::High;
    store
        .batch(AuditActor::User, now_on(day), |b| {
            SeriesRepo::edit_instance(b, &second, SeriesEditScope::ThisInstance, &tz)
        })
        .unwrap();
    let s = SeriesRepo::get(store.connection(), old_sid)
        .unwrap()
        .unwrap();
    assert_eq!(
        s.template.as_ref().unwrap().task.priority,
        muster_core::Priority::None
    );
    assert!(s.series.active);

    // "This and following": split.
    second.title = "Weekly report v2".to_owned();
    let (edited, _) = store
        .batch(AuditActor::User, now_on(day), |b| {
            SeriesRepo::edit_instance(b, &second, SeriesEditScope::ThisAndFollowing, &tz)
        })
        .unwrap();
    let new_sid = edited.series_id.unwrap();
    assert_ne!(new_sid, old_sid);
    let old = SeriesRepo::get(store.connection(), old_sid)
        .unwrap()
        .unwrap();
    assert!(!old.series.active);
    let new = SeriesRepo::get(store.connection(), new_sid)
        .unwrap()
        .unwrap();
    assert!(new.series.active);
    assert_eq!(new.series.split_from, Some(old_sid));
    assert_eq!(new.series.anchor, Date::constant(2026, 12, 8));
    assert_eq!(
        new.template.as_ref().unwrap().task.title,
        "Weekly report v2"
    );

    // Historical completed instance is untouched.
    let completed_after = TasksRepo::get(store.connection(), first.id)
        .unwrap()
        .unwrap();
    assert_eq!(completed_before, completed_after);
    assert_eq!(completed_after.series_id, Some(old_sid));
    assert_eq!(completed_after.title, "Weekly report");

    // The continuing series generates from the edited template.
    let (out, _) = store
        .batch(AuditActor::User, now_on(day), |b| {
            SeriesRepo::complete_instance(b, edited.id, Date::constant(2026, 12, 8), &tz)
        })
        .unwrap();
    let third = out.next.unwrap();
    assert_eq!(third.title, "Weekly report v2");
    assert_eq!(third.priority, muster_core::Priority::High);
    assert_eq!(third.scheduled_for, Some(Date::constant(2026, 12, 15)));
}

#[test]
fn undo_of_completion_removes_generated_instance_and_restores_series() {
    let (_dir, mut store) = open_store();
    let day = Date::constant(2026, 12, 1);
    let tz = TimeZone::UTC;
    let task = create_recurring(
        &mut store,
        "Backup",
        Some(day),
        "FREQ=DAILY",
        RecurrenceMode::Fixed,
        day,
    );
    let sid = task.series_id.unwrap();
    let before = SeriesRepo::get(store.connection(), sid).unwrap().unwrap();
    let (out, token) = store
        .batch(AuditActor::User, now_on(day), |b| {
            SeriesRepo::complete_instance(b, task.id, day, &tz)
        })
        .unwrap();
    let next_id = out.next.unwrap().id;
    store.undo(&token, &AuditActor::User, now_on(day)).unwrap();
    assert!(
        TasksRepo::get(store.connection(), next_id)
            .unwrap()
            .is_none()
    );
    let reopened = TasksRepo::get(store.connection(), task.id)
        .unwrap()
        .unwrap();
    assert_eq!(reopened.status, TaskStatus::Todo);
    let after = SeriesRepo::get(store.connection(), sid).unwrap().unwrap();
    assert_eq!(after.series, before.series);
    // Redo re-applies cleanly under the single-open-instance index.
    store.redo(&token, &AuditActor::User, now_on(day)).unwrap();
    assert_eq!(open_in_series(&store, &task).len(), 1);
}

#[test]
fn quick_add_without_dates_gets_first_occurrence_as_due() {
    let (_dir, mut store) = open_store();
    let today = Date::constant(2026, 12, 16);
    let task = create_recurring(
        &mut store,
        "Pay rent",
        None,
        "FREQ=MONTHLY;BYMONTHDAY=-1",
        RecurrenceMode::Fixed,
        today,
    );
    let due = task.due_at.unwrap().to_zoned_datetime(TimeZone::UTC);
    assert_eq!(due.date(), Date::constant(2026, 12, 31));
    assert!(!task.due_has_time);
    let s = SeriesRepo::get(store.connection(), task.series_id.unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(
        s.series.current_occurrence,
        Some(Date::constant(2026, 12, 31))
    );
    assert_eq!(s.template.unwrap().task.title, "Pay rent");
}

#[test]
fn set_rule_creates_changes_and_clears_recurrence() {
    let (_dir, mut store) = open_store();
    let ws = personal(&store);
    let today = Date::constant(2026, 12, 16);
    let tz = TimeZone::UTC;
    let (plain, _) = store
        .batch(AuditActor::User, now_on(today), |b| {
            let mut input = NewTask::new("Plain", ws);
            input.scheduled_for = Some(today);
            TasksRepo::create(b, input)
        })
        .unwrap();
    let (rec, _) = store
        .batch(AuditActor::User, now_on(today), |b| {
            SeriesRepo::set_rule(
                b,
                plain.id,
                Some(("FREQ=WEEKLY", RecurrenceMode::Fixed)),
                today,
                &tz,
            )
        })
        .unwrap();
    let sid = rec.series_id.unwrap();
    let (changed, _) = store
        .batch(AuditActor::User, now_on(today), |b| {
            SeriesRepo::set_rule(
                b,
                plain.id,
                Some(("FREQ=DAILY", RecurrenceMode::AfterCompletion)),
                today,
                &tz,
            )
        })
        .unwrap();
    assert_ne!(changed.series_id, Some(sid));
    assert!(
        !SeriesRepo::get(store.connection(), sid)
            .unwrap()
            .unwrap()
            .series
            .active
    );
    let (cleared, _) = store
        .batch(AuditActor::User, now_on(today), |b| {
            SeriesRepo::set_rule(b, plain.id, None, today, &tz)
        })
        .unwrap();
    assert!(cleared.series_id.is_none());
    let err = store
        .batch(AuditActor::User, now_on(today), |b| {
            SeriesRepo::set_rule(
                b,
                plain.id,
                Some(("FREQ=HOURLY", RecurrenceMode::Fixed)),
                today,
                &tz,
            )
        })
        .unwrap_err();
    assert!(err.to_string().contains("recurrence"), "{err}");
}

#[test]
fn restore_or_reopen_detaches_when_series_has_open_instance() {
    let (_dir, mut store) = open_store();
    let day = Date::constant(2026, 12, 1);
    let tz = TimeZone::UTC;
    let task = create_recurring(
        &mut store,
        "Journal",
        Some(day),
        "FREQ=DAILY",
        RecurrenceMode::Fixed,
        day,
    );
    store
        .batch(AuditActor::User, now_on(day), |b| {
            SeriesRepo::complete_instance(b, task.id, day, &tz)
        })
        .unwrap();
    let (detached, _) = store
        .batch(AuditActor::User, now_on(day), |b| {
            let d = SeriesRepo::detach_if_conflicting(b, task.id)?;
            TasksRepo::transition_status(b, task.id, TaskStatus::Todo)?;
            Ok(d)
        })
        .unwrap();
    assert!(detached);
    let reopened = TasksRepo::get(store.connection(), task.id)
        .unwrap()
        .unwrap();
    assert!(reopened.series_id.is_none());
    assert_eq!(reopened.status, TaskStatus::Todo);
}

#[test]
fn rollover_moves_only_eligible_tasks_preserves_due_and_is_idempotent() {
    let (_dir, mut store) = open_store();
    let ws = personal(&store);
    let today = Date::constant(2026, 12, 16);
    let past = Date::constant(2026, 12, 14);
    let due = Timestamp::from_second(1_800_000_000).unwrap();
    let mk = |store: &mut Store, title: &str, status: TaskStatus, sched: Option<Date>| {
        store
            .batch(AuditActor::User, now_on(past), |b| {
                let mut input = NewTask::new(title, ws);
                input.status = status;
                input.scheduled_for = sched;
                input.due_at = Some(due);
                TasksRepo::create(b, input)
            })
            .unwrap()
            .0
    };
    let eligible = mk(&mut store, "Eligible", TaskStatus::Todo, Some(past));
    let waiting = mk(&mut store, "Waiting", TaskStatus::Waiting, Some(past));
    let done = mk(&mut store, "Done", TaskStatus::Done, Some(past));
    let future = mk(
        &mut store,
        "Future",
        TaskStatus::Todo,
        Some(today.checked_add(2.days()).unwrap()),
    );
    let todays = mk(&mut store, "Today", TaskStatus::Todo, Some(today));
    let deleted = mk(&mut store, "Deleted", TaskStatus::Todo, Some(past));
    store
        .batch(AuditActor::User, now_on(past), |b| {
            TasksRepo::soft_delete(b, deleted.id)
        })
        .unwrap();
    let recurring = create_recurring(
        &mut store,
        "Recurring",
        Some(past),
        "FREQ=DAILY",
        RecurrenceMode::Fixed,
        past,
    );

    let report = store.run_daily_rollover(today, now_on(today)).unwrap();
    let mut rolled = report.rolled.clone();
    rolled.sort();
    let mut want = vec![eligible.id, waiting.id];
    want.sort();
    assert_eq!(rolled, want);

    for id in [eligible.id, waiting.id] {
        let t = get(&store, id);
        assert_eq!(t.scheduled_for, Some(today));
        assert_eq!(t.rollover_count, 1);
        assert_eq!(t.due_at, Some(due), "due_at must never change");
    }
    for (t, sched) in [
        (&done, Some(past)),
        (&future, future.scheduled_for),
        (&todays, Some(today)),
        (&deleted, Some(past)),
        (&recurring, Some(past)),
    ] {
        let now = get(&store, t.id);
        assert_eq!(now.scheduled_for, sched, "{}", now.title);
        assert_eq!(now.rollover_count, 0, "{}", now.title);
    }

    // Idempotent on the same day.
    let again = store.run_daily_rollover(today, now_on(today)).unwrap();
    assert!(again.rolled.is_empty());
    assert_eq!(get(&store, eligible.id).rollover_count, 1);

    // Three consecutive days -> flagged for Shutdown review.
    for d in 1..=2 {
        let next_day = today.checked_add(d.days()).unwrap();
        store
            .run_daily_rollover(next_day, now_on(next_day))
            .unwrap();
    }
    let flagged = store.list_rollover_review().unwrap();
    let ids: Vec<_> = flagged.iter().map(|t| t.id).collect();
    assert!(ids.contains(&eligible.id));
    assert_eq!(get(&store, eligible.id).rollover_count, 3);
    assert!(!ids.contains(&future.id));
}

fn series_count(store: &Store) -> i64 {
    store
        .connection()
        .query_row("SELECT COUNT(*) FROM recurrence_series;", [], |r| r.get(0))
        .unwrap()
}

/// Review R1-1 regression: changing or clearing Repeat on a completed instance must neither
/// rewrite that historical row nor deactivate the live series (which would orphan its open
/// instance and silently end the recurrence).
#[test]
fn set_rule_on_completed_instance_is_rejected_and_live_series_continues() {
    let (_dir, mut store) = open_store();
    let ws = personal(&store);
    let day = Date::constant(2026, 12, 31);
    let tz = TimeZone::UTC;
    let first = create_recurring(
        &mut store,
        "Pay rent",
        Some(day),
        "FREQ=MONTHLY;BYMONTHDAY=-1",
        RecurrenceMode::Fixed,
        day,
    );
    let sid = first.series_id.unwrap();
    let (out, _) = store
        .batch(AuditActor::User, now_on(day), |b| {
            SeriesRepo::complete_instance(b, first.id, day, &tz)
        })
        .unwrap();
    let second = out.next.expect("successor");
    let completed_before = get(&store, first.id);
    let series_before = SeriesRepo::get(store.connection(), sid).unwrap().unwrap();
    let count_before = series_count(&store);

    // Change the rule from the completed instance: rejected.
    let err = store
        .batch(AuditActor::User, now_on(day), |b| {
            SeriesRepo::set_rule(
                b,
                first.id,
                Some(("FREQ=MONTHLY;BYDAY=1MO", RecurrenceMode::Fixed)),
                day,
                &tz,
            )
        })
        .unwrap_err();
    assert!(err.to_string().contains("open task"), "{err}");
    // Clear the rule from the completed instance: rejected too.
    let err = store
        .batch(AuditActor::User, now_on(day), |b| {
            SeriesRepo::set_rule(b, first.id, None, day, &tz)
        })
        .unwrap_err();
    assert!(err.to_string().contains("open task"), "{err}");

    // History and the live series are byte-identical; no stray series was created.
    assert_eq!(get(&store, first.id), completed_before);
    assert_eq!(
        SeriesRepo::get(store.connection(), sid).unwrap().unwrap(),
        series_before
    );
    assert!(series_before.series.active);
    assert_eq!(series_count(&store), count_before);

    // "This and following" from the completed instance never splits the live series.
    let mut retitled = completed_before.clone();
    retitled.title = "Pay rent (paid late)".to_owned();
    let (edited, _) = store
        .batch(AuditActor::User, now_on(day), |b| {
            SeriesRepo::edit_instance(b, &retitled, SeriesEditScope::ThisAndFollowing, &tz)
        })
        .unwrap();
    assert_eq!(edited.series_id, Some(sid));
    assert_eq!(edited.status, TaskStatus::Done);
    assert_eq!(
        SeriesRepo::get(store.connection(), sid).unwrap().unwrap(),
        series_before
    );
    assert_eq!(series_count(&store), count_before);

    // The live series' open instance still generates its successor.
    assert_eq!(open_in_series(&store, &first).len(), 1);
    let next_day = Date::constant(2027, 1, 31);
    let (out, _) = store
        .batch(AuditActor::User, now_on(next_day), |b| {
            SeriesRepo::complete_instance(b, second.id, next_day, &tz)
        })
        .unwrap();
    let third = out
        .next
        .expect("series continues after completing the open instance");
    assert_eq!(third.series_id, Some(sid));
    assert_eq!(third.scheduled_for, Some(Date::constant(2027, 2, 28)));

    // A completed standalone task cannot become recurring (no orphan series).
    let (plain, _) = store
        .batch(AuditActor::User, now_on(day), |b| {
            let mut input = NewTask::new("One-off", ws);
            input.status = TaskStatus::Todo;
            input.scheduled_for = Some(day);
            TasksRepo::create(b, input)
        })
        .unwrap();
    store
        .batch(AuditActor::User, now_on(day), |b| {
            TasksRepo::transition_status(b, plain.id, TaskStatus::Done)
        })
        .unwrap();
    let count_before = series_count(&store);
    let err = store
        .batch(AuditActor::User, now_on(day), |b| {
            SeriesRepo::set_rule(
                b,
                plain.id,
                Some(("FREQ=WEEKLY", RecurrenceMode::Fixed)),
                day,
                &tz,
            )
        })
        .unwrap_err();
    assert!(err.to_string().contains("open task"), "{err}");
    assert_eq!(series_count(&store), count_before);
    assert!(get(&store, plain.id).series_id.is_none());
    // Clearing an already non-recurring finished task is a harmless no-op.
    store
        .batch(AuditActor::User, now_on(day), |b| {
            SeriesRepo::set_rule(b, plain.id, None, day, &tz)
        })
        .unwrap();
}

/// Re-submitting the series' current rule on its open instance does not split it (R1-2).
#[test]
fn set_rule_with_unchanged_rule_is_a_no_op() {
    let (_dir, mut store) = open_store();
    let day = Date::constant(2026, 12, 1);
    let tz = TimeZone::UTC;
    let task = create_recurring(
        &mut store,
        "Standup",
        Some(day),
        "FREQ=WEEKLY",
        RecurrenceMode::Fixed,
        day,
    );
    let sid = task.series_id.unwrap();
    let stored = SeriesRepo::get(store.connection(), sid).unwrap().unwrap();
    let count_before = series_count(&store);
    let rule = stored.series.rrule.clone();
    let (same, _) = store
        .batch(AuditActor::User, now_on(day), |b| {
            SeriesRepo::set_rule(b, task.id, Some((&rule, RecurrenceMode::Fixed)), day, &tz)
        })
        .unwrap();
    assert_eq!(same.series_id, Some(sid));
    assert_eq!(series_count(&store), count_before);
    assert_eq!(
        SeriesRepo::get(store.connection(), sid).unwrap().unwrap(),
        stored
    );
}
