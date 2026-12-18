//! Ticket 21: atomic planner block writes, undo/redo, stale-proposal rollback, and Google
//! calendar outbox enqueueing (only for workspaces with a linked Google calendar).

use jiff::Timestamp;
use jiff::civil::date;
use muster_core::{AuditActor, Interval, TaskId, TaskStatus, WorkspaceId};
use muster_store::{
    DEFAULT_WORKSPACE_SLUG, NewTask, PlanBlocksRepo, PlannedBlock, Store, TasksRepo, WorkspacesRepo,
};

fn ts(h: i64, m: i64) -> Timestamp {
    Timestamp::from_second(1_797_843_600 + h * 3600 + m * 60).unwrap() // 2026-12-21T09:00Z base
}

fn setup() -> (Store, WorkspaceId, Vec<TaskId>) {
    let mut store = Store::open_in_memory().unwrap();
    let ws = WorkspacesRepo::get_by_slug(store.connection(), DEFAULT_WORKSPACE_SLUG)
        .unwrap()
        .unwrap()
        .id;
    let (ids, _) = store
        .batch(AuditActor::User, ts(0, 0), |b| {
            let mut ids = Vec::new();
            for title in ["Alpha", "Beta", "Gamma"] {
                let mut input = NewTask::new(title, ws);
                input.status = TaskStatus::Next;
                input.estimate_min = Some(30);
                ids.push(TasksRepo::create(b, input)?.id);
            }
            Ok(ids)
        })
        .unwrap();
    (store, ws, ids)
}

fn blocks(ids: &[TaskId]) -> Vec<PlannedBlock> {
    ids.iter()
        .enumerate()
        .map(|(i, id)| PlannedBlock {
            task_id: *id,
            block: Interval::new(ts(i as i64, 0), ts(i as i64, 30)).unwrap(),
            scheduled_for: date(2026, 12, 21),
        })
        .collect()
}

fn blocked_count(store: &Store) -> i64 {
    store
        .connection()
        .query_row(
            "SELECT COUNT(*) FROM tasks WHERE start_at IS NOT NULL AND end_at IS NOT NULL;",
            [],
            |r| r.get(0),
        )
        .unwrap()
}

fn outbox_count(store: &Store) -> i64 {
    store
        .connection()
        .query_row("SELECT COUNT(*) FROM sync_outbox;", [], |r| r.get(0))
        .unwrap()
}

#[test]
fn apply_writes_all_blocks_in_one_undoable_batch() {
    let (mut store, _ws, ids) = setup();
    let (report, token) = store
        .batch(AuditActor::User, ts(0, 1), |b| {
            PlanBlocksRepo::apply(b, &blocks(&ids))
        })
        .unwrap();
    assert_eq!(report.written, 3);
    assert_eq!(
        report.outbox_enqueued, 0,
        "no linked calendar: nothing enqueued"
    );
    assert_eq!(blocked_count(&store), 3);
    assert_eq!(outbox_count(&store), 0);
    let t = TasksRepo::get(store.connection(), ids[1]).unwrap().unwrap();
    assert_eq!(t.start_at, Some(ts(1, 0)));
    assert_eq!(t.end_at, Some(ts(1, 30)));
    assert_eq!(t.scheduled_for, Some(date(2026, 12, 21)));

    // One undo removes every block; redo restores them.
    store.undo(&token, &AuditActor::User, ts(0, 2)).unwrap();
    assert_eq!(blocked_count(&store), 0);
    let t = TasksRepo::get(store.connection(), ids[1]).unwrap().unwrap();
    assert_eq!((t.start_at, t.scheduled_for), (None, None));
    store.redo(&token, &AuditActor::User, ts(0, 3)).unwrap();
    assert_eq!(blocked_count(&store), 3);
}

#[test]
fn stale_proposal_rolls_back_everything() {
    let (mut store, _ws, ids) = setup();
    // Gamma got scheduled elsewhere after the proposal was computed.
    store
        .batch(AuditActor::User, ts(0, 1), |b| {
            let mut t = TasksRepo::get(b.tx(), ids[2])?.unwrap();
            t.start_at = Some(ts(5, 0));
            t.end_at = Some(ts(5, 30));
            TasksRepo::update(b, &t).map(|_| ())
        })
        .unwrap();
    let err = store
        .batch(AuditActor::User, ts(0, 2), |b| {
            PlanBlocksRepo::apply(b, &blocks(&ids))
        })
        .unwrap_err();
    assert!(
        err.to_string().contains("changed since the proposal"),
        "{err}"
    );
    assert_eq!(
        blocked_count(&store),
        1,
        "only the pre-existing block remains"
    );
    // Unknown task also rolls back.
    let mut bad = blocks(&ids[..2]);
    bad.push(PlannedBlock {
        task_id: TaskId::new(),
        block: Interval::new(ts(7, 0), ts(7, 30)).unwrap(),
        scheduled_for: date(2026, 12, 21),
    });
    assert!(
        store
            .batch(AuditActor::User, ts(0, 3), |b| PlanBlocksRepo::apply(
                b, &bad
            ))
            .is_err()
    );
    assert_eq!(blocked_count(&store), 1);
}

#[test]
fn google_calendar_workspace_enqueues_outbox_and_undo_removes_it() {
    let (mut store, ws, ids) = setup();
    store
        .connection()
        .execute(
            "INSERT INTO calendars (id, workspace_id, provider, external_id, name, is_primary, updated_at)
             VALUES ('cal-1', ?1, 'google', 'primary', 'Work', 1, '2026-12-01T00:00:00.000000000Z');",
            [ws.to_string()],
        )
        .unwrap();
    // A read-only ICS calendar never receives pushes.
    store
        .connection()
        .execute(
            "INSERT INTO calendars (id, workspace_id, provider, external_id, name, read_only, updated_at)
             VALUES ('cal-2', ?1, 'ics', 'holidays', 'Holidays', 1, '2026-12-01T00:00:00.000000000Z');",
            [ws.to_string()],
        )
        .unwrap();
    let (report, token) = store
        .batch(AuditActor::User, ts(0, 1), |b| {
            PlanBlocksRepo::apply(b, &blocks(&ids))
        })
        .unwrap();
    assert_eq!(report.outbox_enqueued, 3);
    assert_eq!(outbox_count(&store), 3);
    assert_eq!(
        PlanBlocksRepo::pending_outbox_for(store.connection(), &ids[0].to_string()).unwrap(),
        1
    );
    let (provider, op, payload): (String, String, String) = store
        .connection()
        .query_row(
            "SELECT provider, operation, payload_json FROM sync_outbox WHERE entity_id = ?1;",
            [ids[0].to_string()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(
        (provider.as_str(), op.as_str()),
        ("google", "upsert_time_block")
    );
    assert!(payload.contains("\"calendar_id\":\"cal-1\""));
    store.undo(&token, &AuditActor::User, ts(0, 2)).unwrap();
    assert_eq!(outbox_count(&store), 0);
    assert_eq!(blocked_count(&store), 0);
    store.redo(&token, &AuditActor::User, ts(0, 3)).unwrap();
    assert_eq!(outbox_count(&store), 3);
}
