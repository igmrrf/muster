//! Time-block create / move / resize persistence and undo on a temp SQLite file.

use jiff::{SignedDuration, Timestamp};
use muster_core::{
    AuditActor, DomainError, Event, EventId, Interval, TaskStatus, TimeEntry, TimeEntryId,
    TimeEntrySource, Workspace, WorkspaceKind, resize_block, shift_block,
};
use muster_store::{
    DEFAULT_WORKSPACE_SLUG, EventsRepo, LOCAL_CALENDAR_ID, NewLocalEvent, NewTask, Store,
    StoreError, TasksRepo, TimeBlocksRepo, TimeEntriesRepo, WorkspacesRepo,
};
use rusqlite::params;
use tempfile::tempdir;

fn ts(secs: i64) -> Timestamp {
    Timestamp::from_second(secs).unwrap()
}

/// 2026-12-15T14:00:00Z.
fn base() -> Timestamp {
    ts(1_797_343_200)
}

fn mins(m: i64) -> SignedDuration {
    SignedDuration::from_mins(m)
}

fn block(start_off: i64, len: i64) -> Interval {
    let s = base().checked_add(mins(start_off)).unwrap();
    Interval::new(s, s.checked_add(mins(len)).unwrap()).unwrap()
}

fn raw_event_times(store: &Store, id: &str) -> (String, String) {
    store
        .connection()
        .query_row(
            "SELECT start_at, end_at FROM events WHERE id = ?1;",
            params![id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
}

fn open_temp() -> (tempfile::TempDir, Store) {
    let dir = tempdir().unwrap();
    let store = Store::open(dir.path().join("muster.db")).unwrap();
    (dir, store)
}

#[test]
fn create_move_resize_event_persist_and_undo() {
    let (_dir, mut store) = open_temp();
    let ws = WorkspacesRepo::get_by_slug(store.connection(), DEFAULT_WORKSPACE_SLUG)
        .unwrap()
        .unwrap()
        .id;

    // Create at cursor slot.
    let (event, create_tok) = store
        .batch(AuditActor::User, base(), |b| {
            TimeBlocksRepo::create_local_event(
                b,
                &NewLocalEvent {
                    workspace_id: ws,
                    title: "Design review".to_owned(),
                    block: block(0, 30),
                    meet_url: Some("https://meet.example.test/abc".to_owned()),
                },
            )
        })
        .unwrap();
    assert_eq!(event.calendar_id, LOCAL_CALENDAR_ID);
    let id = event.id.to_string();
    let original = raw_event_times(&store, &id);

    // Move +15m (one `j` step in move mode).
    let moved = shift_block(block(0, 30), 15).unwrap();
    let (_, move_tok) = store
        .batch(AuditActor::User, base(), |b| {
            TimeBlocksRepo::set_event_block(b, event.id, moved)
        })
        .unwrap();
    let after_move = raw_event_times(&store, &id);
    assert_ne!(after_move, original);
    let got = EventsRepo::get(store.connection(), event.id)
        .unwrap()
        .unwrap();
    assert_eq!((got.start, got.end), (moved.start, moved.end));

    // Resize +15m (`+`).
    let grown = resize_block(moved, 15).unwrap();
    let (_, resize_tok) = store
        .batch(AuditActor::User, base(), |b| {
            TimeBlocksRepo::set_event_block(b, event.id, grown)
        })
        .unwrap();
    let got = EventsRepo::get(store.connection(), event.id)
        .unwrap()
        .unwrap();
    assert_eq!(got.end.duration_since(got.start), mins(45));

    // Undo resize -> back to moved; undo move -> back to original; undo create -> gone.
    store.undo(&resize_tok, &AuditActor::User, base()).unwrap();
    assert_eq!(raw_event_times(&store, &id), after_move);
    store.undo(&move_tok, &AuditActor::User, base()).unwrap();
    assert_eq!(raw_event_times(&store, &id), original);
    store.undo(&create_tok, &AuditActor::User, base()).unwrap();
    assert!(
        EventsRepo::get(store.connection(), event.id)
            .unwrap()
            .is_none()
    );

    // Redo create restores the row.
    store.redo(&create_tok, &AuditActor::User, base()).unwrap();
    assert!(
        EventsRepo::get(store.connection(), event.id)
            .unwrap()
            .is_some()
    );
}

#[test]
fn task_block_create_move_and_undo() {
    let (_dir, mut store) = open_temp();
    let ws = WorkspacesRepo::get_by_slug(store.connection(), DEFAULT_WORKSPACE_SLUG)
        .unwrap()
        .unwrap()
        .id;
    let day = jiff::civil::date(2026, 12, 15);

    let (task, _) = store
        .batch(AuditActor::User, base(), |b| {
            TimeBlocksRepo::create_task_block(b, ws, "Write Q1 plan", block(60, 45), day)
        })
        .unwrap();
    assert_eq!(task.status, TaskStatus::Todo);
    assert_eq!(task.estimate_min, Some(45));
    assert_eq!(task.scheduled_for, Some(day));

    let moved = shift_block(block(60, 45), -30).unwrap();
    let (_, tok) = store
        .batch(AuditActor::User, base(), |b| {
            TimeBlocksRepo::set_task_block(b, task.id, moved, None)
        })
        .unwrap();
    let got = TasksRepo::get(store.connection(), task.id)
        .unwrap()
        .unwrap();
    assert_eq!(got.start_at, Some(moved.start));
    assert_eq!(got.end_at, Some(moved.end));
    let (start_sql, end_sql): (String, String) = store
        .connection()
        .query_row(
            "SELECT start_at, end_at FROM tasks WHERE id = ?1;",
            params![task.id.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert!(start_sql < end_sql);

    store.undo(&tok, &AuditActor::User, base()).unwrap();
    let got = TasksRepo::get(store.connection(), task.id)
        .unwrap()
        .unwrap();
    assert_eq!(got.start_at, Some(block(60, 45).start));
}

#[test]
fn invalid_blocks_are_rejected_and_roll_back() {
    let (_dir, mut store) = open_temp();
    let ws = WorkspacesRepo::get_by_slug(store.connection(), DEFAULT_WORKSPACE_SLUG)
        .unwrap()
        .unwrap()
        .id;
    let (event, _) = store
        .batch(AuditActor::User, base(), |b| {
            TimeBlocksRepo::create_local_event(
                b,
                &NewLocalEvent {
                    workspace_id: ws,
                    title: "Standup".to_owned(),
                    block: block(0, 15),
                    meet_url: None,
                },
            )
        })
        .unwrap();
    let before = raw_event_times(&store, &event.id.to_string());

    // An inverted interval cannot even be constructed...
    assert!(matches!(
        Interval::new(block(0, 15).end, block(0, 15).start),
        Err(DomainError::InvalidTimeBlock { .. })
    ));
    // ...and shrinking a 15m block is refused before it reaches SQLite.
    assert!(resize_block(block(0, 15), -15).is_err());

    // A forged inverted interval passed to the repo is rejected and rolled back.
    let forged = Interval {
        start: block(0, 15).end,
        end: block(0, 15).start,
    };
    let err = store
        .batch(AuditActor::User, base(), |b| {
            TimeBlocksRepo::set_event_block(b, event.id, forged)
        })
        .unwrap_err();
    assert!(matches!(
        err,
        StoreError::Domain(DomainError::InvalidTimeBlock { .. })
    ));
    assert_eq!(raw_event_times(&store, &event.id.to_string()), before);

    // Empty titles are rejected.
    let err = store
        .batch(AuditActor::User, base(), |b| {
            TimeBlocksRepo::create_local_event(
                b,
                &NewLocalEvent {
                    workspace_id: ws,
                    title: "   ".to_owned(),
                    block: block(0, 15),
                    meet_url: None,
                },
            )
        })
        .unwrap_err();
    assert!(matches!(
        err,
        StoreError::Domain(DomainError::EmptyField { .. })
    ));
}

#[test]
fn list_events_and_time_entries_since() {
    let (_dir, mut store) = open_temp();
    let ws = WorkspacesRepo::get_by_slug(store.connection(), DEFAULT_WORKSPACE_SLUG)
        .unwrap()
        .unwrap()
        .id;
    let (task, _) = store
        .batch(AuditActor::User, base(), |b| {
            let t = TasksRepo::create(b, NewTask::new("Focus work", ws))?;
            for (off, title) in [(120, "Later"), (0, "Earlier")] {
                TimeBlocksRepo::create_local_event(
                    b,
                    &NewLocalEvent {
                        workspace_id: ws,
                        title: title.to_owned(),
                        block: block(off, 30),
                        meet_url: None,
                    },
                )?;
            }
            for off in [-2000, 10] {
                let start = base().checked_add(mins(off)).unwrap();
                TimeEntriesRepo::create(
                    b,
                    &TimeEntry {
                        id: TimeEntryId::new(),
                        task_id: t.id,
                        start,
                        end: Some(start.checked_add(mins(25)).unwrap()),
                        source: TimeEntrySource::Focus,
                        note: None,
                    },
                )?;
            }
            Ok(t)
        })
        .unwrap();

    let events = TimeBlocksRepo::list_events(store.connection()).unwrap();
    let titles: Vec<&str> = events.iter().map(|e| e.title.as_str()).collect();
    assert_eq!(titles, vec!["Earlier", "Later"]);

    let entries = TimeBlocksRepo::list_time_entries_since(store.connection(), base()).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].task_id, task.id);
}

/// Mirrors of one shared calendar in two workspaces: the unscoped queries keep one copy by
/// calendar id; the scoped ones pick among the given workspaces only.
#[test]
fn scoped_event_queries_ignore_copies_in_other_workspaces() {
    let (_dir, mut store) = open_temp();
    let home = WorkspacesRepo::get_by_slug(store.connection(), DEFAULT_WORKSPACE_SLUG)
        .unwrap()
        .unwrap()
        .id;
    let other = Workspace::new("Other", "other", WorkspaceKind::Company, None, base()).unwrap();
    store
        .batch(AuditActor::User, base(), |b| {
            WorkspacesRepo::create(b, &other)
        })
        .unwrap();
    let conn = store.connection();
    let text = |t: Timestamp| t.strftime("%Y-%m-%dT%H:%M:%S.000000000Z").to_string();
    let (from, to) = (base(), base().checked_add(mins(60)).unwrap());
    let (start, end) = (text(from), text(to));
    for (calendar, ws) in [("cal-1", other.id), ("cal-2", home)] {
        conn.execute(
            "INSERT INTO calendars (id, workspace_id, provider, external_id, name, updated_at,
                                    account_id)
             VALUES (?1, ?2, 'google', 'shared', 'Shared', ?3, ?1);",
            params![calendar, ws.to_string(), start],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO events (id, workspace_id, calendar_id, provider_id, title, start_at,
                                 end_at, updated_at)
             VALUES (?1, ?2, ?3, 'e1', 'Shared review', ?4, ?5, ?4);",
            params![
                EventId::new().to_string(),
                ws.to_string(),
                calendar,
                start,
                end
            ],
        )
        .unwrap();
    }
    let calendars =
        |events: Vec<Event>| -> Vec<String> { events.into_iter().map(|e| e.calendar_id).collect() };
    assert_eq!(
        calendars(EventsRepo::list_range(conn, from, to).unwrap()),
        ["cal-1"]
    );
    assert_eq!(
        calendars(EventsRepo::search_fts(conn, "shared").unwrap()),
        ["cal-1"]
    );
    assert_eq!(
        calendars(TimeBlocksRepo::list_events(conn).unwrap()),
        ["cal-1"]
    );
    for (scope, want) in [
        (vec![home], vec!["cal-2"]),
        (vec![other.id], vec!["cal-1"]),
        (vec![home, other.id], vec!["cal-1"]),
        (vec![], vec![]),
    ] {
        assert_eq!(
            calendars(EventsRepo::list_range_within(conn, &scope, from, to).unwrap()),
            want
        );
        assert_eq!(
            calendars(EventsRepo::search_fts_within(conn, &scope, "shared").unwrap()),
            want
        );
        assert_eq!(
            calendars(TimeBlocksRepo::list_events_within(conn, &scope).unwrap()),
            want
        );
    }
}
