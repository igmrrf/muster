//! Concurrency regressions: the daemon, several TUIs and CLI invocations share one SQLite file.
//!
//! Write transactions must take the write lock up front (`BEGIN IMMEDIATE`) so concurrent writers
//! wait on `busy_timeout` instead of failing with `SQLITE_BUSY` on a read-to-write upgrade, and
//! the first open of a fresh database must not race the schema migrations.

use std::path::Path;
use std::sync::{Arc, Barrier};
use std::thread;

use jiff::Timestamp;
use muster_core::AuditActor;
use muster_store::{
    DEFAULT_WORKSPACE_SLUG, LATEST_VERSION, NewTask, Store, TaskFilter, TasksRepo, WorkspacesRepo,
};
use tempfile::tempdir;

const WRITERS: usize = 16;
const WRITES_PER_WRITER: usize = 15;

fn write_tasks(db_path: &Path, writer: usize, barrier: &Barrier) -> Result<(), String> {
    let mut store = Store::open(db_path).map_err(|e| format!("open: {e}"))?;
    let ws_id = WorkspacesRepo::get_by_slug(store.connection(), DEFAULT_WORKSPACE_SLUG)
        .map_err(|e| format!("workspace: {e}"))?
        .ok_or("missing Personal workspace")?
        .id;
    barrier.wait();
    for n in 0..WRITES_PER_WRITER {
        store
            .batch(AuditActor::User, Timestamp::now(), |tx| {
                // Read before writing, as real mutation paths do (load the row, then update it):
                // under a DEFERRED transaction this read snapshot goes stale when another writer
                // commits, and the later write fails with SQLITE_BUSY despite busy_timeout.
                let _: i64 = tx
                    .tx()
                    .query_row("SELECT COUNT(*) FROM tasks;", [], |r| r.get(0))?;
                TasksRepo::create(tx, NewTask::new(format!("w{writer}-{n}"), ws_id))
            })
            .map_err(|e| format!("writer {writer} write {n}: {e}"))?;
    }
    Ok(())
}

#[test]
fn concurrent_writers_on_one_file_all_succeed() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("muster.db");
    drop(Store::open(&db_path).unwrap());

    let barrier = Arc::new(Barrier::new(WRITERS));
    let handles: Vec<_> = (0..WRITERS)
        .map(|writer| {
            let db_path = db_path.clone();
            let barrier = Arc::clone(&barrier);
            thread::spawn(move || write_tasks(&db_path, writer, &barrier))
        })
        .collect();
    let failures: Vec<String> = handles
        .into_iter()
        .filter_map(|h| h.join().unwrap().err())
        .collect();
    assert!(
        failures.is_empty(),
        "concurrent writes failed: {failures:?}"
    );

    let store = Store::open(&db_path).unwrap();
    let tasks = TasksRepo::list(store.connection(), &TaskFilter::default()).unwrap();
    assert_eq!(tasks.len(), WRITERS * WRITES_PER_WRITER);
}

#[test]
fn concurrent_first_open_of_fresh_database_migrates_once() {
    for round in 0..5 {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join(format!("fresh-{round}.db"));
        let barrier = Arc::new(Barrier::new(WRITERS));
        let handles: Vec<_> = (0..WRITERS)
            .map(|_| {
                let db_path = db_path.clone();
                let barrier = Arc::clone(&barrier);
                thread::spawn(move || {
                    barrier.wait();
                    Store::open(&db_path)
                        .map(|s| s.user_version().unwrap())
                        .map_err(|e| e.to_string())
                })
            })
            .collect();
        for h in handles {
            assert_eq!(h.join().unwrap(), Ok(LATEST_VERSION), "round {round}");
        }
        let store = Store::open(&db_path).unwrap();
        let personal: i64 = store
            .connection()
            .query_row("SELECT COUNT(*) FROM workspaces;", [], |r| r.get(0))
            .unwrap();
        assert_eq!(personal, 1, "seeded exactly once (round {round})");
    }
}

/// Ticket 28 P-48: opening an up-to-date, seeded database only reads, so a read-only command
/// (`muster ls`) does not queue behind another process holding the write lock.
#[test]
fn p48_open_of_a_migrated_database_does_not_wait_for_the_write_lock() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("muster.db");
    drop(Store::open(&db_path).unwrap());

    let writer = rusqlite::Connection::open(&db_path).unwrap();
    writer.execute_batch("BEGIN IMMEDIATE;").unwrap();
    let started = std::time::Instant::now();
    let opened = Store::open(&db_path);
    let waited = started.elapsed();
    writer.execute_batch("ROLLBACK;").unwrap();

    let store = opened.expect("open succeeds while another connection holds the write lock");
    assert!(
        waited < std::time::Duration::from_secs(1),
        "open waited {waited:?} for the write lock"
    );
    assert_eq!(store.user_version().unwrap(), LATEST_VERSION);
    assert!(
        WorkspacesRepo::get_by_slug(store.connection(), DEFAULT_WORKSPACE_SLUG)
            .unwrap()
            .is_some()
    );
}
