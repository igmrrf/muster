//! Time-tracking store tests: single active timer, focus sessions with pause accounting, manual
//! `TimeEntry` CRUD, weekly aggregation, CSV export and the 0004 migration.

use jiff::Timestamp;
use muster_core::{
    AuditActor, DEFAULT_STEP, Project, ProjectId, TaskId, TimeEntry, TimeEntryId, TimeEntrySource,
    Workspace, WorkspaceKind,
};
use muster_store::{
    CategoriesRepo, DEFAULT_WORKSPACE_SLUG, FocusKind, FocusRepo, NewTask, NotificationLogRepo,
    ProjectsRepo, Store, StoreError, TasksRepo, TimeEntriesRepo, WorkspacesRepo, time_entries_csv,
    time_report,
};
use rusqlite::params;
use tempfile::tempdir;

const MIN: i64 = 60;

fn ts(epoch_secs: i64) -> Timestamp {
    Timestamp::from_second(epoch_secs).unwrap()
}

/// 2026-12-14T00:00:00Z (a Monday).
const WEEK_START: i64 = 1_797_206_400;

fn t0() -> Timestamp {
    ts(WEEK_START + 9 * 3600)
}

fn at(offset_min: i64) -> Timestamp {
    ts(t0().as_second() + offset_min * MIN)
}

fn personal(store: &Store) -> muster_core::WorkspaceId {
    WorkspacesRepo::get_by_slug(store.connection(), DEFAULT_WORKSPACE_SLUG)
        .unwrap()
        .unwrap()
        .id
}

fn new_task(store: &mut Store, title: &str) -> TaskId {
    let ws = personal(store);
    store
        .batch(AuditActor::User, t0(), |b| {
            TasksRepo::create(b, NewTask::new(title, ws))
        })
        .unwrap()
        .0
        .id
}

fn running(store: &Store) -> Option<TimeEntry> {
    TimeEntriesRepo::get_running(store.connection()).unwrap()
}

fn tracked(store: &Store, task: TaskId, now: Timestamp) -> i64 {
    TimeEntriesRepo::tracked_secs_by_task(store.connection(), now)
        .unwrap()
        .get(&task)
        .copied()
        .unwrap_or(0)
}

#[test]
fn starting_a_timer_auto_stops_the_previous_one() {
    let mut store = Store::open_in_memory().unwrap();
    let a = new_task(&mut store, "Task A");
    let b = new_task(&mut store, "Task B");

    store
        .batch(AuditActor::User, at(0), |bt| {
            TimeEntriesRepo::start(bt, a, TimeEntrySource::Timer, None)
        })
        .unwrap();
    assert_eq!(running(&store).unwrap().task_id, a);

    store
        .batch(AuditActor::User, at(30), |bt| {
            TimeEntriesRepo::start(bt, b, TimeEntrySource::Timer, None)
        })
        .unwrap();
    let run = running(&store).unwrap();
    assert_eq!(run.task_id, b);
    assert_eq!(run.start, at(30));

    let a_entries = TimeEntriesRepo::list_by_task(store.connection(), a).unwrap();
    assert_eq!(a_entries.len(), 1);
    assert_eq!(
        a_entries[0].end,
        Some(at(30)),
        "previous timer auto-stopped"
    );
    assert_eq!(tracked(&store, a, at(60)), 30 * MIN);
    assert_eq!(
        tracked(&store, b, at(60)),
        30 * MIN,
        "running counts up to now"
    );

    let count: i64 = store
        .connection()
        .query_row(
            "SELECT COUNT(*) FROM time_entries WHERE end_at IS NULL;",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count, 1, "at most one running timer");
}

#[test]
fn creating_a_running_entry_auto_stops_and_db_rejects_raw_duplicates() {
    let mut store = Store::open_in_memory().unwrap();
    let a = new_task(&mut store, "Task A");
    let b = new_task(&mut store, "Task B");
    let mk = |task, start| TimeEntry {
        id: TimeEntryId::new(),
        task_id: task,
        start,
        end: None,
        source: TimeEntrySource::Timer,
        note: None,
    };
    let first = mk(a, at(0));
    let second = mk(b, at(10));
    store
        .batch(AuditActor::User, at(0), |bt| {
            TimeEntriesRepo::create(bt, &first)
        })
        .unwrap();
    store
        .batch(AuditActor::User, at(10), |bt| {
            TimeEntriesRepo::create(bt, &second)
        })
        .unwrap();
    assert_eq!(running(&store).unwrap().id, second.id);
    assert_eq!(
        TimeEntriesRepo::get(store.connection(), first.id)
            .unwrap()
            .unwrap()
            .end,
        Some(at(10))
    );

    // The unique partial index is a database-level backstop against bypassing the repository.
    let err = store
        .connection()
        .execute(
            "INSERT INTO time_entries (id, task_id, start_at, end_at, source)
             VALUES (?1, ?2, '2026-12-14T10:00:00.000000000Z', NULL, 'timer');",
            params![TimeEntryId::new().to_string(), a.to_string()],
        )
        .unwrap_err();
    assert!(err.to_string().contains("UNIQUE"), "{err}");
}

#[test]
fn manual_entry_crud_with_audit_and_undo() {
    let mut store = Store::open_in_memory().unwrap();
    let a = new_task(&mut store, "Write report");
    let entry = TimeEntry {
        id: TimeEntryId::new(),
        task_id: a,
        start: at(0),
        end: Some(at(45)),
        source: TimeEntrySource::Manual,
        note: Some("draft".to_owned()),
    };
    let (_, create_tok) = store
        .batch(AuditActor::User, at(50), |bt| {
            TimeEntriesRepo::create(bt, &entry)
        })
        .unwrap();
    assert_eq!(tracked(&store, a, at(60)), 45 * MIN);

    // Edit: extend to 60 minutes.
    let mut edited = entry.clone();
    edited.end = Some(at(60));
    edited.note = Some("draft, with \"quotes\"".to_owned());
    let (_, edit_tok) = store
        .batch(AuditActor::User, at(61), |bt| {
            TimeEntriesRepo::update(bt, &edited)
        })
        .unwrap();
    assert_eq!(tracked(&store, a, at(90)), 60 * MIN);

    // Undo the edit restores 45 minutes.
    store.undo(&edit_tok, &AuditActor::User, at(62)).unwrap();
    assert_eq!(tracked(&store, a, at(90)), 45 * MIN);

    // Delete then undo restores the entry.
    let (_, del_tok) = store
        .batch(AuditActor::User, at(63), |bt| {
            TimeEntriesRepo::delete(bt, entry.id)
        })
        .unwrap();
    assert_eq!(tracked(&store, a, at(90)), 0);
    store.undo(&del_tok, &AuditActor::User, at(64)).unwrap();
    assert_eq!(tracked(&store, a, at(90)), 45 * MIN);

    // Undo the create removes it entirely.
    store.undo(&create_tok, &AuditActor::User, at(65)).unwrap();
    assert!(
        TimeEntriesRepo::list_by_task(store.connection(), a)
            .unwrap()
            .is_empty()
    );

    // An entry ending before it starts is rejected and the batch rolls back.
    let bad = TimeEntry {
        id: TimeEntryId::new(),
        task_id: a,
        start: at(30),
        end: Some(at(10)),
        source: TimeEntrySource::Manual,
        note: None,
    };
    let err = store
        .batch(AuditActor::User, at(66), |bt| {
            TimeEntriesRepo::create(bt, &bad)
        })
        .unwrap_err();
    assert!(matches!(err, StoreError::InvalidData { .. }), "{err}");
    assert!(
        TimeEntriesRepo::get(store.connection(), bad.id)
            .unwrap()
            .is_none()
    );
}

#[test]
fn focus_session_pause_resume_excludes_paused_time() {
    let mut store = Store::open_in_memory().unwrap();
    let a = new_task(&mut store, "Deep work");

    let session = store
        .batch(AuditActor::User, at(0), |bt| {
            FocusRepo::start(bt, a, FocusKind::Work, 25 * MIN, 0)
        })
        .unwrap()
        .0;
    assert_eq!(session.planned_end(), Some(at(25)));
    let run = running(&store).unwrap();
    assert_eq!(run.source, TimeEntrySource::Focus);
    assert_eq!(run.task_id, a);

    // Pause after 10 minutes, stay paused for 10 minutes.
    let paused = store
        .batch(AuditActor::User, at(10), FocusRepo::pause)
        .unwrap()
        .0
        .unwrap();
    assert!(paused.is_paused());
    assert!(running(&store).is_none(), "pause closes the logged segment");
    assert_eq!(
        paused.elapsed_secs(at(20)),
        10 * MIN,
        "paused time excluded"
    );
    assert_eq!(paused.planned_end(), None);

    let resumed = store
        .batch(AuditActor::User, at(20), FocusRepo::resume)
        .unwrap()
        .0
        .unwrap();
    assert_eq!(
        resumed.planned_end(),
        Some(at(35)),
        "end shifts by paused time"
    );
    assert_eq!(resumed.remaining_secs(at(30)), 5 * MIN);

    // Extend by 5 minutes, then finish at 40 minutes wall clock.
    store
        .batch(AuditActor::User, at(25), |bt| {
            FocusRepo::extend(bt, 5 * MIN)
        })
        .unwrap();
    let done = store
        .batch(AuditActor::User, at(40), |bt| FocusRepo::finish(bt, true))
        .unwrap()
        .0
        .unwrap();
    assert!(done.completed);
    assert_eq!(done.ended_at, Some(at(40)));
    assert_eq!(done.accumulated_secs, 30 * MIN);
    assert!(FocusRepo::active(store.connection()).unwrap().is_none());
    assert!(running(&store).is_none());

    let entries = TimeEntriesRepo::list_by_task(store.connection(), a).unwrap();
    assert_eq!(entries.len(), 2, "one entry per un-paused segment");
    assert!(entries.iter().all(|e| e.source == TimeEntrySource::Focus));
    assert_eq!(
        tracked(&store, a, at(90)),
        30 * MIN,
        "logged time excludes the 10 paused minutes"
    );
}

#[test]
fn breaks_do_not_log_time_and_plain_timer_ends_focus() {
    let mut store = Store::open_in_memory().unwrap();
    let a = new_task(&mut store, "Focus task");
    let b = new_task(&mut store, "Other task");

    store
        .batch(AuditActor::User, at(0), |bt| {
            FocusRepo::start(bt, a, FocusKind::Work, 25 * MIN, 0)
        })
        .unwrap();
    // Starting a break ends the work session and stops its timer.
    let brk = store
        .batch(AuditActor::User, at(25), |bt| {
            FocusRepo::start(bt, a, FocusKind::ShortBreak, 5 * MIN, 1)
        })
        .unwrap()
        .0;
    assert_eq!(brk.kind, FocusKind::ShortBreak);
    assert!(running(&store).is_none(), "breaks log no time");
    assert_eq!(tracked(&store, a, at(60)), 25 * MIN);

    // New work session, then a plain `space` timer on another task ends the focus session.
    store
        .batch(AuditActor::User, at(30), |bt| {
            FocusRepo::start(bt, a, FocusKind::Work, 25 * MIN, 1)
        })
        .unwrap();
    store
        .batch(AuditActor::User, at(40), |bt| {
            TimeEntriesRepo::start(bt, b, TimeEntrySource::Timer, None)
        })
        .unwrap();
    assert!(FocusRepo::active(store.connection()).unwrap().is_none());
    assert_eq!(running(&store).unwrap().task_id, b);
    assert_eq!(tracked(&store, a, at(60)), 35 * MIN);

    // `[s] Stop timer & quit` path: stop_running stops the timer and any focus session.
    store
        .batch(AuditActor::User, at(45), |bt| {
            FocusRepo::start(bt, a, FocusKind::Work, 25 * MIN, 1)
        })
        .unwrap();
    let stopped = store
        .batch(AuditActor::User, at(50), TimeEntriesRepo::stop_running)
        .unwrap()
        .0
        .unwrap();
    assert_eq!(stopped.end, Some(at(50)));
    assert!(FocusRepo::active(store.connection()).unwrap().is_none());
    assert!(running(&store).is_none());

    // Only one active focus session is allowed at the database level.
    let err = store
        .connection()
        .execute(
            "INSERT INTO focus_sessions (id, task_id, kind, planned_secs, started_at)
             VALUES ('a', ?1, 'work', 60, '2026-12-14T10:00:00.000000000Z'),
                    ('b', ?1, 'work', 60, '2026-12-14T10:00:00.000000000Z');",
            params![a.to_string()],
        )
        .unwrap_err();
    assert!(err.to_string().contains("UNIQUE"), "{err}");
}

#[test]
fn running_timer_and_focus_survive_restart() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("muster.db");
    let task = {
        let mut store = Store::open(&path).unwrap();
        let task = new_task(&mut store, "Survives restart");
        store
            .batch(AuditActor::User, at(0), |bt| {
                FocusRepo::start(bt, task, FocusKind::Work, 25 * MIN, 2)
            })
            .unwrap();
        task
        // store dropped here: simulates `Q` / crash with the timer still running.
    };
    let store = Store::open(&path).unwrap();
    let session = FocusRepo::active(store.connection()).unwrap().unwrap();
    assert_eq!(session.task_id, task);
    assert_eq!(session.cycle_index, 2);
    assert_eq!(
        session.segment_start,
        Some(at(0)),
        "persisted start timestamp"
    );
    assert_eq!(session.remaining_secs(at(15)), 10 * MIN);
    let run = running(&store).unwrap();
    assert_eq!(run.task_id, task);
    assert_eq!(run.start, at(0));
}

#[test]
fn weekly_report_aggregates_by_workspace_project_category() {
    let mut store = Store::open_in_memory().unwrap();
    let personal_ws = personal(&store);
    let tech = CategoriesRepo::get_by_name(store.connection(), "Technical")
        .unwrap()
        .unwrap()
        .id;
    let admin = CategoriesRepo::get_by_name(store.connection(), "Admin")
        .unwrap()
        .unwrap()
        .id;

    let (ids, _) = store
        .batch(AuditActor::User, t0(), |bt| {
            let acme = WorkspacesRepo::create(
                bt,
                &Workspace::new("Acme", "acme", WorkspaceKind::Company, None, t0())?,
            )?;
            let api = ProjectsRepo::create(
                bt,
                &Project {
                    id: ProjectId::new(),
                    workspace_id: acme.id,
                    name: "API".to_owned(),
                    slug: "api".to_owned(),
                    description: String::new(),
                    color: None,
                    icon: None,
                    archived: false,
                    position: DEFAULT_STEP,
                    created_at: t0(),
                    updated_at: t0(),
                },
            )?;
            let mut t1 = NewTask::new("Fix \"retry\", backoff", acme.id);
            t1.project_id = Some(api.id);
            t1.category_id = Some(tech);
            let t1 = TasksRepo::create(bt, t1)?;
            let mut t2 = NewTask::new("Pay bills", personal_ws);
            t2.category_id = Some(admin);
            let t2 = TasksRepo::create(bt, t2)?;
            Ok((t1.id, t2.id))
        })
        .unwrap();
    let (fix, bills) = ids;

    let entry = |task, start: Timestamp, end: Option<Timestamp>, note: Option<&str>| TimeEntry {
        id: TimeEntryId::new(),
        task_id: task,
        start,
        end,
        source: TimeEntrySource::Manual,
        note: note.map(str::to_owned),
    };
    let week_from = ts(WEEK_START);
    let week_to = ts(WEEK_START + 7 * 86_400);
    let entries = vec![
        // 60 min Acme/API/Technical inside the week.
        entry(fix, at(0), Some(at(60)), Some("pairing, review")),
        // Straddles the week start: only 30 of 90 minutes count.
        entry(
            fix,
            ts(WEEK_START - 60 * MIN),
            Some(ts(WEEK_START + 30 * MIN)),
            None,
        ),
        // 15 min Personal/Admin.
        entry(bills, at(120), Some(at(135)), None),
        // Previous week entirely: excluded.
        entry(
            bills,
            ts(WEEK_START - 3 * 86_400),
            Some(ts(WEEK_START - 3 * 86_400 + 600)),
            None,
        ),
    ];
    store
        .batch(AuditActor::User, t0(), |bt| {
            for e in &entries {
                TimeEntriesRepo::create(bt, e)?;
            }
            // Running timer started 20 minutes before `now` counts up to `now`.
            let mut run = entry(bills, at(200), None, None);
            run.source = TimeEntrySource::Timer;
            TimeEntriesRepo::create(bt, &run)?;
            Ok(())
        })
        .unwrap();

    let now = at(220);
    let report = time_report(store.connection(), week_from, week_to, now).unwrap();
    assert_eq!(report.total_secs, (60 + 30 + 15 + 20) * MIN);
    assert_eq!(report.entries.len(), 4);
    let get = |v: &[muster_store::TimeBucket], label: &str| {
        v.iter().find(|b| b.label == label).map(|b| b.secs)
    };
    assert_eq!(get(&report.by_workspace, "Acme"), Some(90 * MIN));
    assert_eq!(get(&report.by_workspace, "Personal"), Some(35 * MIN));
    assert_eq!(report.by_workspace[0].label, "Acme", "sorted largest first");
    assert_eq!(get(&report.by_project, "Acme / API"), Some(90 * MIN));
    assert_eq!(
        get(&report.by_project, "Personal / (no project)"),
        Some(35 * MIN)
    );
    assert_eq!(get(&report.by_category, "Technical"), Some(90 * MIN));
    assert_eq!(get(&report.by_category, "Admin"), Some(35 * MIN));

    // CSV export: header, CRLF endings, quoting of commas/quotes in titles and notes.
    let csv = time_entries_csv(store.connection(), week_from, week_to, now).unwrap();
    let lines: Vec<&str> = csv.split("\r\n").filter(|l| !l.is_empty()).collect();
    assert_eq!(lines.len(), 5, "{csv}");
    assert!(lines[0].starts_with("entry_id,task_id,task_title,workspace"));
    assert!(
        csv.contains(",\"Fix \"\"retry\"\", backoff\",Acme,API,Technical,"),
        "{csv}"
    );
    assert!(csv.contains(",\"pairing, review\"\r\n"), "{csv}");
    assert!(csv.contains(",60.00,manual,"), "{csv}");
    assert!(
        csv.contains(",30.00,manual,"),
        "straddling entry clipped: {csv}"
    );
    // Running entry: empty end, minutes up to now.
    assert!(csv.contains(",,20.00,timer,"), "{csv}");
}

#[test]
fn migration_0004_closes_duplicate_running_entries() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("legacy.db");
    let mut store = Store::open_unmigrated(&path).unwrap();
    store.migrate_to(1).unwrap();
    store.seed_defaults(t0()).unwrap();
    let a = new_task(&mut store, "Legacy A");
    for (id, start) in [
        (
            "01AAAAAAAAAAAAAAAAAAAAAAAA",
            "2026-12-14T09:00:00.000000000Z",
        ),
        (
            "01BBBBBBBBBBBBBBBBBBBBBBBB",
            "2026-12-14T10:00:00.000000000Z",
        ),
    ] {
        store
            .connection()
            .execute(
                "INSERT INTO time_entries (id, task_id, start_at, end_at, source)
                 VALUES (?1, ?2, ?3, NULL, 'timer');",
                params![id, a.to_string(), start],
            )
            .unwrap();
    }
    assert_eq!(store.migrate().unwrap(), muster_store::LATEST_VERSION);
    let run = running(&store).unwrap();
    assert_eq!(
        run.id.to_string(),
        "01BBBBBBBBBBBBBBBBBBBBBBBB",
        "newest kept running"
    );
    let all = TimeEntriesRepo::list_by_task(store.connection(), a).unwrap();
    assert_eq!(all.iter().filter(|e| e.end.is_none()).count(), 1);
}

#[test]
fn notification_log_claims_once() {
    let store = Store::open_in_memory().unwrap();
    let conn = store.connection();
    assert!(NotificationLogRepo::claim(conn, "task-due:1", "reminder", at(0)).unwrap());
    assert!(!NotificationLogRepo::claim(conn, "task-due:1", "reminder", at(1)).unwrap());
    assert!(NotificationLogRepo::is_fired(conn, "task-due:1").unwrap());
    assert_eq!(NotificationLogRepo::prune(conn, at(10)).unwrap(), 1);
    assert!(!NotificationLogRepo::is_fired(conn, "task-due:1").unwrap());
}

/// B4: the Notifications modal shows what a fired reminder was about, not its raw key.
#[test]
fn notification_log_list_recent_resolves_subject_titles() {
    let mut store = Store::open_in_memory().unwrap();
    let task = new_task(&mut store, "Send the report");
    let conn = store.connection();
    let due_key = format!("due:{task}:1797408000");
    let block_key = format!("block:{task}:1797408600");
    NotificationLogRepo::claim(conn, &due_key, "task_due", at(0)).unwrap();
    NotificationLogRepo::claim(conn, &block_key, "time_block", at(1)).unwrap();
    NotificationLogRepo::claim(conn, "brief:2026-12-14", "daily_brief", at(2)).unwrap();
    NotificationLogRepo::claim(conn, "due:gone-task:1", "task_due", at(3)).unwrap();

    let list = NotificationLogRepo::list_recent(conn, 10).unwrap();
    let title = |key: &str| {
        list.iter()
            .find(|e| e.key == key)
            .map(|e| e.title.clone())
            .unwrap()
    };
    assert_eq!(title(&due_key).as_deref(), Some("Send the report"));
    assert_eq!(title(&block_key).as_deref(), Some("Send the report"));
    assert_eq!(title("brief:2026-12-14").as_deref(), Some("Daily brief"));
    assert_eq!(title("due:gone-task:1"), None, "deleted subject: no title");
    assert_eq!(list[0].key, "due:gone-task:1", "newest first");
}

#[test]
fn undo_of_an_auto_stopping_start_restores_the_previous_timer() {
    let mut store = Store::open_in_memory().unwrap();
    let a = new_task(&mut store, "Task A");
    let b = new_task(&mut store, "Task B");
    store
        .batch(AuditActor::User, at(0), |bt| {
            TimeEntriesRepo::start(bt, a, TimeEntrySource::Timer, None)
        })
        .unwrap();
    let (_, tok) = store
        .batch(AuditActor::User, at(10), |bt| {
            TimeEntriesRepo::start(bt, b, TimeEntrySource::Timer, None)
        })
        .unwrap();
    store.undo(&tok, &AuditActor::User, at(11)).unwrap();
    let run = running(&store).unwrap();
    assert_eq!(run.task_id, a, "A runs again after undo");
    assert!(
        TimeEntriesRepo::list_by_task(store.connection(), b)
            .unwrap()
            .is_empty()
    );
}

/// Regression: undoing a `space` timer start that ended a focus session must not leave an
/// orphan running `source = focus` entry without its session; redo ends the session again.
#[test]
fn undo_of_timer_start_that_ended_focus_restores_the_session() {
    let mut store = Store::open_in_memory().unwrap();
    let a = new_task(&mut store, "Focus task");
    let b = new_task(&mut store, "Other task");

    let session = store
        .batch(AuditActor::User, at(0), |bt| {
            FocusRepo::start(bt, a, FocusKind::Work, 25 * MIN, 0)
        })
        .unwrap()
        .0;
    let (_, tok) = store
        .batch(AuditActor::User, at(10), |bt| {
            TimeEntriesRepo::start(bt, b, TimeEntrySource::Timer, None)
        })
        .unwrap();
    assert!(FocusRepo::active(store.connection()).unwrap().is_none());

    store.undo(&tok, &AuditActor::User, at(12)).unwrap();
    let run = running(&store).expect("A's focus entry runs again");
    assert_eq!((run.task_id, run.source), (a, TimeEntrySource::Focus));
    let active = FocusRepo::active(store.connection())
        .unwrap()
        .expect("focus session restored with its re-opened entry (no orphan timer)");
    assert_eq!(active.id, session.id);
    assert_eq!(active.kind, FocusKind::Work);
    assert_eq!(active.segment_start, Some(run.start), "segment re-opened");
    assert_eq!(
        active.accumulated_secs, 0,
        "re-opened segment not double counted"
    );
    assert_eq!(active.elapsed_secs(at(12)), tracked(&store, a, at(12)));

    // Redo ends the session again; the timer on B is the only running entry.
    store.redo(&tok, &AuditActor::User, at(13)).unwrap();
    assert_eq!(running(&store).unwrap().task_id, b);
    let ended = FocusRepo::get(store.connection(), &session.id)
        .unwrap()
        .unwrap();
    assert!(
        ended.ended_at.is_some(),
        "no orphan active session after redo"
    );
    assert!(FocusRepo::active(store.connection()).unwrap().is_none());
    assert_eq!(ended.accumulated_secs, 10 * MIN);
}
