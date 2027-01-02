//! An older program that still runs after an update removes tasks with its own statements. The
//! database keeps the subtasks then, from the first start of a newer program on.

use std::sync::{Arc, Barrier};
use std::thread;

use jiff::SignedDuration;
use muster_core::TaskId;
use muster_store::migrations::{APPLIED_MIGRATIONS_TABLE, apply_migrations};
use muster_store::repo::ts_to_sql;
use muster_store::{LATEST_VERSION, MIGRATIONS, Migration, Store, TRASH_RETENTION_DAYS, TasksRepo};
use rusqlite::{Connection, params};

use super::rows::{assert_rows, dump, fill, without};
use super::{USER, add, now, parent, trash};

const KEEP_SUBTASKS: i32 = 9;
const OLD_CLEAN_UP: &str = "DELETE FROM tasks WHERE deleted_at IS NOT NULL AND deleted_at < ?1;";
const OLD_UNDO: &str = "DELETE FROM tasks WHERE id = ?1;";

/// The migrations of a program that does not have this one.
fn without_this_one() -> Vec<Migration> {
    let all = MIGRATIONS.iter().copied();
    all.filter(|m| m.version != KEEP_SUBTASKS).collect()
}

fn old_clean_up(conn: &Connection) -> usize {
    let days = SignedDuration::from_hours(24 * TRASH_RETENTION_DAYS);
    let cutoff = ts_to_sql(now().checked_sub(days).unwrap());
    let mut stmt = conn.prepare_cached(OLD_CLEAN_UP).unwrap();
    stmt.execute(params![cutoff]).unwrap()
}

/// How often the trigger and its entry in the bookkeeping table exist.
fn installed(conn: &Connection) -> (i64, i64) {
    let sql = format!(
        "SELECT (SELECT COUNT(*) FROM sqlite_master
                 WHERE type = 'trigger' AND tbl_name = 'tasks' AND sql LIKE '%BEFORE DELETE%'),
                (SELECT COUNT(*) FROM {APPLIED_MIGRATIONS_TABLE} WHERE version = {KEEP_SUBTASKS});"
    );
    conn.query_row(&sql, [], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
}

/// Three tasks below each other, in every combination of "due" and "not in the Trash", made from
/// the top down and from the bottom up. `clean_up` removes those that are due and nothing else.
fn in_every_combination(clean_up: impl Fn(&mut Store) -> usize) {
    for case in 0..16 {
        let mut store = Store::open_in_memory().unwrap();
        let mut ids: Vec<TaskId> = (0..3).map(|_| add(&mut store, "task", None)).collect();
        if case >= 8 {
            ids.reverse();
        }
        for pair in ids.windows(2) {
            let sql = "UPDATE tasks SET parent_id = ?1 WHERE id = ?2;";
            let ids = params![pair[0].to_string(), pair[1].to_string()];
            store.connection().execute(sql, ids).unwrap();
        }
        let mut due = Vec::new();
        for (bit, id) in ids.iter().enumerate() {
            fill(&store, *id);
            if case & (1 << bit) != 0 {
                trash(&mut store, *id, 40);
                due.push(*id);
            }
        }
        let before = dump(&store);
        assert_eq!(clean_up(&mut store), due.len(), "case {case}");
        assert_rows(&store, &without(&before, &due));
    }
}

#[test]
fn the_clean_up_of_an_old_program_keeps_subtasks() {
    in_every_combination(|store| old_clean_up(store.connection()));
}

fn drop_trigger(store: &Store) {
    let sql = "DROP TRIGGER tasks_keep_subtasks;";
    store.connection().execute_batch(sql).unwrap();
}

#[test]
fn this_program_does_not_rely_on_the_trigger() {
    in_every_combination(|store| {
        drop_trigger(store);
        store.purge_trash(now()).unwrap()
    });
    let mut store = Store::open_in_memory().unwrap();
    drop_trigger(&store);
    let top = add(&mut store, "top", None);
    let child = add(&mut store, "child", Some(top));
    let delete = store.batch(USER, now(), |b| TasksRepo::hard_delete(b, top));
    delete.unwrap();
    assert_eq!(parent(&store, child), Some(None));
}

#[test]
fn the_undo_of_an_old_program_keeps_subtasks() {
    let mut store = Store::open_in_memory().unwrap();
    let top = add(&mut store, "top", None);
    let child = add(&mut store, "child", Some(top));
    let below = add(&mut store, "below", Some(child));
    for id in [top, child, below] {
        fill(&store, id);
    }
    let before = dump(&store);
    let conn = store.connection();
    assert_eq!(conn.execute(OLD_UNDO, params![top.to_string()]), Ok(1));
    assert_rows(&store, &without(&before, &[top]));
    // The subtask can be changed and removed like any other task.
    let deleted = trash(&mut store, child, 40);
    store.undo(&deleted, &USER, now()).unwrap();
    assert_eq!(parent(&store, child), Some(None));
}

#[test]
fn every_database_gets_the_trigger_once() {
    let old = without_this_one();
    for from in old.iter().map(|m| m.version) {
        let mut store = Store::open_in_memory_unmigrated().unwrap();
        apply_migrations(store.connection_mut(), &old, Some(from)).unwrap();
        assert_eq!(installed(store.connection()), (0, 0), "{from}");
        for _ in 0..2 {
            assert_eq!(store.migrate().unwrap(), LATEST_VERSION, "{from}");
            assert_eq!(installed(store.connection()), (1, 1), "{from}");
        }
        // The old program has nothing to apply and nothing to refuse.
        let conn = store.connection_mut();
        assert_eq!(apply_migrations(conn, &old, None).unwrap(), LATEST_VERSION);
        store.seed_defaults(now()).unwrap();
        let top = add(&mut store, "top", None);
        let child = add(&mut store, "child", Some(top));
        trash(&mut store, top, 40);
        assert_eq!(old_clean_up(store.connection()), 1, "{from}");
        assert_eq!(parent(&store, child), Some(None), "{from}");
    }
}

#[test]
fn a_database_with_higher_migrations_gets_it_too() {
    let later = Migration {
        version: LATEST_VERSION + 12,
        name: "later",
        sql: "CREATE TABLE later (id TEXT);",
    };
    let (mut old, mut new) = (without_this_one(), MIGRATIONS.to_vec());
    old.push(later);
    new.push(later);
    let mut store = Store::open_in_memory_unmigrated().unwrap();
    for (migrations, count) in [(&old, 0), (&new, 1), (&new, 1), (&old, 1)] {
        let version = apply_migrations(store.connection_mut(), migrations, None).unwrap();
        assert_eq!(version, later.version);
        assert_eq!(installed(store.connection()), (count, count));
    }
}

#[test]
fn an_open_database_gets_it_from_several_new_programs_at_once() {
    for round in 0..5 {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("muster.db");
        let mut store = Store::open_unmigrated(&path).unwrap();
        apply_migrations(store.connection_mut(), &without_this_one(), None).unwrap();
        store.seed_defaults(now()).unwrap();
        let top = add(&mut store, "top", None);
        let child = add(&mut store, "child", Some(top));
        trash(&mut store, top, 20);

        // The old program has used its statement before, and is reading.
        let old = Store::open_unmigrated(&path).unwrap();
        let old = old.connection();
        assert_eq!(old_clean_up(old), 0);
        let read = "BEGIN; SELECT COUNT(*) FROM tasks;";
        old.execute_batch(read).unwrap();

        let barrier = Arc::new(Barrier::new(6));
        let start = |_| {
            let (path, barrier) = (path.clone(), Arc::clone(&barrier));
            thread::spawn(move || {
                barrier.wait();
                let opened = Store::open(&path).map_err(|e| e.to_string());
                opened.map(|s| installed(s.connection()))
            })
        };
        let new: Vec<_> = (0..6).map(start).collect();
        for program in new {
            assert_eq!(program.join().unwrap(), Ok((1, 1)), "round {round}");
        }

        let count = |sql: &str| old.query_row(sql, [], |r| r.get::<_, i64>(0));
        assert_eq!(count("SELECT COUNT(*) FROM tasks;"), Ok(2));
        old.execute_batch("COMMIT;").unwrap();
        trash_again(&mut store, top);
        assert_eq!(old_clean_up(old), 1);
        assert_eq!(parent(&store, child), Some(None), "round {round}");
    }
}

/// Moves the deletion of a task back, so that it is due.
fn trash_again(store: &mut Store, id: TaskId) {
    let due = ts_to_sql(super::ago(40));
    let sql = "UPDATE tasks SET deleted_at = ?1 WHERE id = ?2;";
    let conn = store.connection();
    conn.execute(sql, params![due, id.to_string()]).unwrap();
}
