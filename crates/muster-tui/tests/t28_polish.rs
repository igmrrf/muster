//! Ticket 28 batch a: TUI-side regressions for the snapshot event window (P-10) and Ask's
//! FTS5 eligibility filter (P-110, P-111).

use std::collections::HashSet;
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use muster_core::{
    AuditActor, DisplayId, Event, EventId, EventStatus, EventTransparency, Interval, Task,
    WorkspaceId,
};
use muster_store::{NewLocalEvent, Store, TimeBlocksRepo, WorkspacesRepo};
use muster_tui::ai_interactive_ui::{ASK_FTS_HITS, eligible_fts_hits};
use muster_tui::calendar_state::EVENT_WINDOW_DAYS;
use muster_tui::db::{DbRequest, DbResponse, DbWorker};

fn now() -> Timestamp {
    Timestamp::from_second(1_797_325_920).unwrap()
}

fn task(n: u64, title: &str, ws: WorkspaceId) -> Task {
    Task::new(DisplayId::new(n).unwrap(), title, ws, now()).unwrap()
}

fn event(title: &str, ws: WorkspaceId, visible: bool) -> Event {
    Event {
        id: EventId::new(),
        workspace_id: ws,
        calendar_id: "local".into(),
        provider_id: title.into(),
        etag: None,
        title: title.into(),
        start: now(),
        end: now() + SignedDuration::from_mins(30),
        all_day: false,
        location: None,
        meet_url: None,
        attendees: Vec::new(),
        status: EventStatus::Confirmed,
        transparency: EventTransparency::Opaque,
        blocks_planner: true,
        linked_task_id: None,
        updated_at: now(),
        visible,
    }
}

/// P-110: 40 excluded task hits ahead of one eligible hit no longer push the eligible one
/// past the cap. P-111: the filter alone drops excluded task and event hits (and hidden
/// events), before any request guard runs.
#[test]
fn p110_p111_ask_hits_are_filtered_by_eligibility_before_the_cap() {
    let personal = WorkspaceId::new();
    let acme = WorkspaceId::new();
    let eligible: HashSet<WorkspaceId> = HashSet::from([personal]);
    let mut tasks: Vec<Task> = (1..=40).map(|n| task(n, "ACME match", acme)).collect();
    tasks.push(task(41, "Personal match", personal));
    let events = vec![
        event("ACME-EVT", acme, true),
        event("HIDDEN-EVT", personal, false),
        event("OWN-EVT", personal, true),
    ];
    let (t, e) = eligible_fts_hits(&tasks, &events, &eligible);
    assert_eq!(t.len(), 1, "{t:?}");
    assert_eq!(t[0].title, "Personal match");
    assert!(t.iter().all(|t| t.workspace_id == personal));
    assert_eq!(
        e.iter().map(|e| e.title.as_str()).collect::<Vec<_>>(),
        ["OWN-EVT"]
    );

    // The cap still applies to eligible hits.
    let many: Vec<Task> = (1..=50).map(|n| task(n, "match", personal)).collect();
    assert_eq!(
        eligible_fts_hits(&many, &[], &eligible).0.len(),
        ASK_FTS_HITS
    );
}

/// P-10: the snapshot loads events of a bounded window around now, not every event row.
#[test]
fn p10_snapshot_loads_only_events_near_now() {
    let dir = std::env::temp_dir().join(format!(
        "muster-t28a-p10-{}-{}",
        std::process::id(),
        Timestamp::now().as_nanosecond()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("muster.db");
    {
        let mut store = Store::open(&path).unwrap();
        let ws = WorkspacesRepo::get_by_slug(store.connection(), "personal")
            .unwrap()
            .unwrap()
            .id;
        let real_now = Timestamp::now();
        let day = |d: i64| real_now + SignedDuration::from_hours(24 * d);
        for (title, at) in [
            ("NEAR", day(3)),
            ("PAST-IN", day(-(EVENT_WINDOW_DAYS - 5))),
            ("FAR-FUTURE", day(EVENT_WINDOW_DAYS + 30)),
            ("FAR-PAST", day(-(EVENT_WINDOW_DAYS + 30))),
        ] {
            store
                .batch(AuditActor::User, real_now, |b| {
                    TimeBlocksRepo::create_local_event(
                        b,
                        &NewLocalEvent {
                            workspace_id: ws,
                            title: title.to_owned(),
                            block: Interval::new(at, at + SignedDuration::from_hours(1)).unwrap(),
                            meet_url: None,
                        },
                    )
                })
                .unwrap();
        }
    }
    let db = DbWorker::spawn_path(path).unwrap();
    db.send(DbRequest::LoadSnapshot);
    let Some(DbResponse::SnapshotLoaded(snap)) = db.recv_timeout(Duration::from_secs(5)) else {
        panic!("snapshot expected");
    };
    db.send(DbRequest::Shutdown);
    let mut titles: Vec<&str> = snap
        .calendar
        .events
        .iter()
        .map(|e| e.title.as_str())
        .collect();
    titles.sort_unstable();
    assert_eq!(titles, ["NEAR", "PAST-IN"]);
    let _ = std::fs::remove_dir_all(dir);
}

/// P-115: editing a focus time entry (Shutdown step 3 or the time-entries overlay) keeps its
/// `focus` source; the edit changes the times and the note only.
#[test]
fn p115_editing_a_focus_entry_keeps_its_source() {
    use muster_core::{TimeEntry, TimeEntryId, TimeEntrySource};
    use muster_store::{NewTask, TasksRepo, TimeEntriesRepo};
    use muster_tui::time_db::TimeRequest;

    let dir = std::env::temp_dir().join(format!(
        "muster-t28a-p115-{}-{}",
        std::process::id(),
        Timestamp::now().as_nanosecond()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("muster.db");
    let start = Timestamp::now() - SignedDuration::from_hours(2);
    let entry = {
        let mut store = Store::open(&path).unwrap();
        let ws = WorkspacesRepo::get_by_slug(store.connection(), "personal")
            .unwrap()
            .unwrap()
            .id;
        store
            .batch(AuditActor::User, start, |b| {
                let t = TasksRepo::create(b, NewTask::new("Deep work", ws))?;
                TimeEntriesRepo::create(
                    b,
                    &TimeEntry {
                        id: TimeEntryId::new(),
                        task_id: t.id,
                        start,
                        end: Some(start + SignedDuration::from_mins(45)),
                        source: TimeEntrySource::Focus,
                        note: None,
                    },
                )
            })
            .unwrap()
            .0
    };
    let db = DbWorker::spawn_path(path.clone()).unwrap();
    // The Shutdown edit prompt has no overlay row to copy the source from: it sends `Manual`.
    db.send(DbRequest::Time(TimeRequest::UpdateEntry(TimeEntry {
        end: Some(start + SignedDuration::from_mins(50)),
        source: TimeEntrySource::Manual,
        note: Some("edited".into()),
        ..entry.clone()
    })));
    let resp = db.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(!matches!(resp, DbResponse::Error(_)), "{resp:?}");
    db.send(DbRequest::Shutdown);
    let store = Store::open_unmigrated(&path).unwrap();
    let after = TimeEntriesRepo::get(store.connection(), entry.id)
        .unwrap()
        .unwrap();
    assert_eq!(after.source, TimeEntrySource::Focus);
    assert_eq!(after.end, Some(start + SignedDuration::from_mins(50)));
    assert_eq!(after.note.as_deref(), Some("edited"));
    drop(store);
    let _ = std::fs::remove_dir_all(dir);
}

/// P-07 through the Trash restore path: a completed recurring instance restored while its
/// series has another open instance keeps its `series_id` (history keeps its lineage).
#[test]
fn p07_trash_restore_of_a_done_instance_keeps_the_series_link() {
    use jiff::civil::Date;
    use jiff::tz::TimeZone;
    use muster_core::{RecurrenceMode, TaskStatus};
    use muster_store::{NewTask, SeriesRepo, TasksRepo};

    let dir = std::env::temp_dir().join(format!(
        "muster-t28a-p07-{}-{}",
        std::process::id(),
        Timestamp::now().as_nanosecond()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("muster.db");
    let (task, series) = {
        let mut store = Store::open(&path).unwrap();
        let ws = WorkspacesRepo::get_by_slug(store.connection(), "personal")
            .unwrap()
            .unwrap()
            .id;
        let day = Date::constant(2026, 12, 1);
        let tz = TimeZone::UTC;
        let now = Timestamp::now();
        let (task, _) = store
            .batch(AuditActor::User, now, |b| {
                let mut input = NewTask::new("Journal", ws);
                input.status = TaskStatus::Todo;
                input.scheduled_for = Some(day);
                SeriesRepo::create_recurring_task(
                    b,
                    input,
                    "FREQ=DAILY",
                    RecurrenceMode::Fixed,
                    day,
                    &tz,
                )
            })
            .unwrap();
        store
            .batch(AuditActor::User, now, |b| {
                SeriesRepo::complete_instance(b, task.id, day, &tz)
            })
            .unwrap();
        store
            .batch(AuditActor::User, now, |b| {
                TasksRepo::soft_delete(b, task.id)
            })
            .unwrap();
        (task.id, task.series_id.unwrap())
    };
    let db = DbWorker::spawn_path(path.clone()).unwrap();
    db.send(DbRequest::RestoreTasks {
        task_ids: vec![task],
        urgency_config: muster_core::config::UrgencyConfig::default(),
    });
    let resp = db.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(!matches!(resp, DbResponse::Error(_)), "{resp:?}");
    db.send(DbRequest::Shutdown);
    let store = Store::open_unmigrated(&path).unwrap();
    let restored = TasksRepo::get(store.connection(), task).unwrap().unwrap();
    assert!(restored.deleted_at.is_none());
    assert_eq!(restored.status, TaskStatus::Done);
    assert_eq!(restored.series_id, Some(series));
    drop(store);
    let _ = std::fs::remove_dir_all(dir);
}

/// P-06: the live `/` filter folds diacritics like FTS5 search: `cafe` finds "café menu" and
/// `café` finds "Cafe hours", per keystroke, with the prompt's match count to match.
#[test]
fn p06_live_filter_folds_diacritics() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use muster_core::{MusterConfig, Workspace, WorkspaceKind};
    use muster_tui::{ColorCapability, Message, Model, Overlay, StoreSnapshot};

    let press = |m: &mut Model, code: KeyCode| {
        m.update(
            Message::Key(KeyEvent::new(code, KeyModifiers::NONE)),
            std::time::Instant::now(),
        );
    };
    let personal =
        Workspace::new("Personal", "personal", WorkspaceKind::Personal, None, now()).unwrap();
    let mut m = Model::new(
        MusterConfig::default(),
        None,
        ColorCapability::TrueColor,
        std::time::Instant::now(),
    );
    m.reference_now = Some(now());
    m.apply_snapshot(StoreSnapshot {
        tasks: vec![
            task(1, "café menu", personal.id),
            task(2, "Cafe hours", personal.id),
            task(3, "Coffee beans", personal.id),
            task(4, "Купить йогурт", personal.id),
            task(5, "Купить иогурт", personal.id),
        ],
        workspaces: vec![personal],
        data_version: 1,
        ..StoreSnapshot::default()
    });
    press(&mut m, KeyCode::Char('4'));
    assert_eq!(m.ordered_visible_tasks().len(), 5);
    let titles = |m: &Model| {
        let mut t: Vec<String> = m
            .ordered_visible_tasks()
            .iter()
            .map(|t| t.title.clone())
            .collect();
        t.sort();
        t
    };
    // Review-2 R2-1: Cyrillic й and и stay distinct, as in FTS5 search.
    for (typed, want) in [
        ("cafe", vec!["Cafe hours", "café menu"]),
        ("café", vec!["Cafe hours", "café menu"]),
        ("йогурт", vec!["Купить йогурт"]),
        ("иогурт", vec!["Купить иогурт"]),
    ] {
        press(&mut m, KeyCode::Char('/'));
        for c in typed.chars() {
            press(&mut m, KeyCode::Char(c));
        }
        assert_eq!(titles(&m), want, "typed `{typed}`");
        let Overlay::InlinePrompt(p) = &m.overlay else {
            panic!("filter prompt closed")
        };
        assert_eq!(
            p.hint,
            format!("{} match(es)", want.len()),
            "typed `{typed}`"
        );
        press(&mut m, KeyCode::Esc);
    }
}
