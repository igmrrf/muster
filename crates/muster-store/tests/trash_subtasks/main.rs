//! Removing a task for good never takes its subtasks with it: the Trash clean-up, a hard delete
//! and an undo each remove that task only.

use jiff::civil::Date;
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use muster_core::{AuditActor, RecurrenceMode, TaskId, TaskStatus};
use muster_store::{BatchTx, NewTask, SeriesRepo, Store, TasksRepo, UndoToken, WorkspacesRepo};

mod history;
mod old_program;
mod rows;

use rows::{assert_rows, dump, fill, link_accounts, without};

const USER: AuditActor = AuditActor::User;

/// The time of the clean-up in every test.
fn now() -> Timestamp {
    "2027-01-20T12:00:00Z".parse().unwrap()
}

fn ago(days: i64) -> Timestamp {
    now()
        .checked_sub(SignedDuration::from_hours(24 * days))
        .unwrap()
}

fn add(store: &mut Store, title: &str, parent: Option<TaskId>) -> TaskId {
    let ws = WorkspacesRepo::list(store.connection()).unwrap()[0].id;
    let mut input = NewTask::new(title, ws);
    input.status = TaskStatus::Todo;
    input.parent_id = parent;
    let made = store.batch(USER, ago(80), |b| TasksRepo::create(b, input));
    made.unwrap().0.id
}

fn trash(store: &mut Store, id: TaskId, days: i64) -> UndoToken {
    let done = store.batch(USER, ago(days), |b| TasksRepo::soft_delete(b, id));
    done.unwrap().1
}

fn restore(store: &mut Store, id: TaskId, days: i64) {
    let done = store.batch(USER, ago(days), |b| SeriesRepo::restore_instance(b, id));
    done.unwrap();
}

/// The parent of a task, or `None` when the task is gone.
fn parent(store: &Store, id: TaskId) -> Option<Option<TaskId>> {
    let task = TasksRepo::get(store.connection(), id).unwrap();
    task.map(|t| t.parent_id)
}

#[test]
fn live_subtasks_survive_with_everything_that_belongs_to_them() {
    let mut store = Store::open_in_memory().unwrap();
    let top = add(&mut store, "top", None);
    let child = add(&mut store, "child", Some(top));
    let grandchild = add(&mut store, "grandchild", Some(child));
    let deepest = add(&mut store, "deepest", Some(grandchild));
    for id in [top, child, grandchild, deepest] {
        fill(&store, id);
    }
    let needs = |b: &mut BatchTx<'_>| {
        TasksRepo::set_dependencies(b, child, vec![grandchild, top])?;
        TasksRepo::set_dependencies(b, deepest, vec![child])
    };
    store.batch(USER, ago(60), needs).unwrap();
    trash(&mut store, top, 31);
    // From here on, a write to the task through its repository would queue a remote write.
    link_accounts(&store);

    let before = dump(&store);
    assert!(
        before
            .iter()
            .any(|l| l.starts_with("calendar_task_blocks|"))
    );
    // One day less, and nothing at all changes.
    assert_eq!(store.purge_trash(ago(2)).unwrap(), 0);
    assert_rows(&store, &before);

    assert_eq!(store.purge_trash(now()).unwrap(), 1);
    // All other rows are the same: also `updated_at`, the audit log and the sync outbox.
    assert_rows(&store, &without(&before, &[top]));
    assert_eq!(parent(&store, top), None);
    assert_eq!(parent(&store, child), Some(None));
    assert_eq!(parent(&store, grandchild), Some(Some(child)));
    assert_eq!(parent(&store, deepest), Some(Some(grandchild)));
    let found = TasksRepo::search_fts(store.connection(), "grandchild", false).unwrap();
    assert_eq!(found.len(), 1);
}

#[test]
fn every_task_is_judged_by_its_own_time_in_the_trash() {
    let mut store = Store::open_in_memory().unwrap();
    let top = add(&mut store, "top", None);
    let live = add(&mut store, "live", Some(top));
    let old_below_live = add(&mut store, "old below live", Some(live));
    let live_below_old = add(&mut store, "live below old", Some(old_below_live));
    let recent = add(&mut store, "recent", Some(top));
    let below_recent = add(&mut store, "below recent", Some(recent));
    let old = add(&mut store, "old", Some(top));
    let recent_below_old = add(&mut store, "recent below old", Some(old));
    let back = add(&mut store, "restored", Some(top));
    for id in [live, recent, old, back, live_below_old, recent_below_old] {
        fill(&store, id);
    }
    trash(&mut store, back, 50);
    trash(&mut store, old, 45);
    trash(&mut store, old_below_live, 40);
    trash(&mut store, top, 35);
    restore(&mut store, back, 20);
    trash(&mut store, recent, 10);
    trash(&mut store, recent_below_old, 1);

    let before = dump(&store);
    // The count has the subtasks that were due, too.
    assert_eq!(store.purge_trash(now()).unwrap(), 3);
    let gone = [top, old, old_below_live];
    assert_rows(&store, &without(&before, &gone));
    for id in gone {
        assert_eq!(parent(&store, id), None);
    }
    for id in [live, live_below_old, recent, recent_below_old, back] {
        assert_eq!(parent(&store, id), Some(None));
    }
    assert_eq!(parent(&store, below_recent), Some(Some(recent)));

    // What is left in the Trash can be restored, and goes when its own time is up.
    let left: Vec<TaskId> = TasksRepo::list_trash(store.connection())
        .unwrap()
        .iter()
        .map(|t| t.id)
        .collect();
    assert_eq!(left, [recent_below_old, recent]);
    restore(&mut store, recent, 0);
    assert_eq!(store.purge_trash(ago(-28)).unwrap(), 0);
    assert_eq!(store.purge_trash(ago(-30)).unwrap(), 1);
    assert_eq!(parent(&store, recent_below_old), None);
}

#[test]
fn several_parents_at_once_and_a_second_run() {
    let mut store = Store::open_in_memory().unwrap();
    let parents: Vec<TaskId> = (0..5)
        .map(|n| add(&mut store, &format!("parent {n}"), None))
        .collect();
    let mut children = Vec::new();
    for id in &parents {
        children.push(add(&mut store, "first", Some(*id)));
        children.push(add(&mut store, "second", Some(*id)));
    }
    for (n, id) in (0..).zip(&parents) {
        // The last one has been there for exactly 30 days, which is not longer than that.
        trash(&mut store, *id, 34 - n);
    }
    let before = dump(&store);
    assert_eq!(store.purge_trash(now()).unwrap(), 4);
    let after = without(&before, &parents[..4]);
    assert_rows(&store, &after);
    for id in &children[..8] {
        assert_eq!(parent(&store, *id), Some(None));
    }
    assert_eq!(parent(&store, children[9]), Some(Some(parents[4])));
    assert_eq!(store.purge_trash(now()).unwrap(), 0);
    assert_rows(&store, &after);
}

#[test]
fn a_parent_that_is_restored_in_time_still_has_its_subtasks() {
    let mut store = Store::open_in_memory().unwrap();
    let top = add(&mut store, "top", None);
    let child = add(&mut store, "child", Some(top));
    trash(&mut store, top, 29);
    assert_eq!(store.purge_trash(now()).unwrap(), 0);
    restore(&mut store, top, 0);
    let below = TasksRepo::list_subtasks(store.connection(), top, false).unwrap();
    assert_eq!(below.iter().map(|t| t.id).collect::<Vec<_>>(), [child]);
}

#[test]
fn a_clean_up_that_fails_changes_nothing() {
    let mut store = Store::open_in_memory().unwrap();
    let first = add(&mut store, "first", None);
    let second = add(&mut store, "second", None);
    add(&mut store, "below first", Some(first));
    add(&mut store, "below second", Some(second));
    trash(&mut store, first, 40);
    trash(&mut store, second, 40);
    let fails = "CREATE TEMP TRIGGER fails BEFORE DELETE ON main.tasks WHEN old.title = 'second'
                 BEGIN SELECT RAISE(ABORT, 'no'); END;";
    store.connection().execute_batch(fails).unwrap();
    let before = dump(&store);
    assert!(store.purge_trash(now()).is_err());
    assert_rows(&store, &before);
    store
        .connection()
        .execute_batch("DROP TRIGGER temp.fails;")
        .unwrap();
    assert_eq!(store.purge_trash(now()).unwrap(), 2);
}

#[test]
fn a_recurring_task_and_its_subtasks_go_on() {
    let tz = TimeZone::UTC;
    let today = Date::constant(2026, 12, 1);
    let mut store = Store::open_in_memory().unwrap();
    let ws = WorkspacesRepo::list(store.connection()).unwrap()[0].id;
    let top = add(&mut store, "top", None);
    let recurring = |store: &mut Store, title: &str, parent| {
        let mut input = NewTask::new(title, ws);
        input.status = TaskStatus::Todo;
        input.scheduled_for = Some(today);
        input.parent_id = parent;
        let make = store.batch(USER, ago(50), |b| {
            let daily = "FREQ=DAILY";
            SeriesRepo::create_recurring_task(b, input, daily, RecurrenceMode::Fixed, today, &tz)
        });
        make.unwrap().0
    };
    // An instance with a subtask is deleted: the series makes the next one.
    let instance = recurring(&mut store, "instance", None);
    let below = add(&mut store, "below the instance", Some(instance.id));
    let delete = store.batch(USER, ago(40), |b| {
        SeriesRepo::delete_instance(b, instance.id, today, &tz)
    });
    let next = delete.unwrap().0.next.unwrap();
    // A recurring subtask, whose template still names its parent after that is gone.
    let daily = recurring(&mut store, "daily", Some(top));
    let (done, _) = store
        .batch(USER, ago(45), |b| {
            SeriesRepo::complete_instance(b, daily.id, today, &tz)
        })
        .unwrap();
    let daily = done.next.expect("the next instance");
    assert_eq!(parent(&store, daily.id), Some(Some(top)));
    trash(&mut store, top, 40);

    assert_eq!(store.purge_trash(now()).unwrap(), 2);
    assert_eq!(parent(&store, below), Some(None));
    let open = SeriesRepo::open_instances(store.connection(), next.series_id.unwrap()).unwrap();
    assert_eq!(open.iter().map(|t| t.id).collect::<Vec<_>>(), [next.id]);

    assert_eq!(parent(&store, daily.id), Some(None));
    let (done, token) = store
        .batch(USER, now(), |b| {
            SeriesRepo::complete_instance(b, daily.id, today, &tz)
        })
        .expect("a recurring subtask can be completed after its parent is gone");
    let next = done.next.expect("the next instance");
    assert_eq!(parent(&store, next.id), Some(None));
    store.undo(&token, &USER, now()).unwrap();
    store.redo(&token, &USER, now()).unwrap();
    assert_eq!(parent(&store, next.id), Some(None));
}

#[test]
fn history_and_open_copies_from_before_still_work() {
    let mut store = Store::open_in_memory().unwrap();
    let top = add(&mut store, "top", None);
    let child = add(&mut store, "child", Some(top));
    let deleted = trash(&mut store, top, 40);
    // An editor was opened before the clean-up, and is saved after it.
    let mut copy = TasksRepo::get(store.connection(), child).unwrap().unwrap();
    copy.title = "renamed".to_owned();
    store.purge_trash(now()).unwrap();

    let (saved, rename) = store
        .batch(USER, now(), |b| TasksRepo::update(b, &copy))
        .expect("the text is not lost");
    assert_eq!((saved.title.as_str(), saved.parent_id), ("renamed", None));
    assert_eq!(parent(&store, child), Some(None));
    store.undo(&rename, &USER, now()).unwrap();
    store.redo(&rename, &USER, now()).unwrap();
    store.undo(&deleted, &USER, now()).unwrap();
    assert_eq!(parent(&store, top), None);
    let child = TasksRepo::get(store.connection(), child).unwrap().unwrap();
    assert_eq!((child.title.as_str(), child.parent_id), ("renamed", None));
}

#[test]
fn undoing_a_new_task_keeps_what_was_put_under_it_since() {
    let mut store = Store::open_in_memory().unwrap();
    let ws = WorkspacesRepo::list(store.connection()).unwrap()[0].id;
    let make = store.batch(USER, ago(3), |b| {
        let top = TasksRepo::create(b, NewTask::new("top", ws))?;
        let mut input = NewTask::new("made with it", ws);
        input.parent_id = Some(top.id);
        Ok((top.id, TasksRepo::create(b, input)?.id))
    });
    let ((top, with_it), token) = make.unwrap();
    // Another window, or an agent, adds a subtask. This undo history does not have it.
    let other = add(&mut store, "other", Some(top));
    let below = add(&mut store, "below other", Some(other));
    fill(&store, other);

    let before = dump(&store);
    store.undo(&token, &USER, now()).unwrap();
    assert_eq!((parent(&store, top), parent(&store, with_it)), (None, None));
    let mut after = without(&before, &[with_it, top]);
    // The undo has its own history; nothing but that is new.
    after.extend(
        dump(&store)
            .into_iter()
            .filter(|r| r.starts_with("audit_log|") && !before.contains(r)),
    );
    assert_rows(&store, &after);
    assert_eq!(parent(&store, below), Some(Some(other)));

    store.redo(&token, &USER, now()).unwrap();
    assert_eq!(parent(&store, with_it), Some(Some(top)));
    assert_eq!(parent(&store, other), Some(None));
}

#[test]
fn a_hard_delete_removes_one_task() {
    let mut store = Store::open_in_memory().unwrap();
    let top = add(&mut store, "top", None);
    let child = add(&mut store, "child", Some(top));
    let (_, token) = store
        .batch(USER, now(), |b| TasksRepo::hard_delete(b, top))
        .unwrap();
    assert_eq!(
        (parent(&store, top), parent(&store, child)),
        (None, Some(None))
    );
    store.undo(&token, &USER, now()).unwrap();
    store.redo(&token, &USER, now()).unwrap();
    assert_eq!(
        (parent(&store, top), parent(&store, child)),
        (None, Some(None))
    );
}

#[test]
fn no_other_deletion_reaches_a_task() {
    let store = Store::open_in_memory().unwrap();
    let conn = store.connection();
    let mut stmt = conn
        .prepare(
            "SELECT p.\"table\", p.on_delete FROM sqlite_master m, pragma_foreign_key_list(m.name) p
             WHERE m.type = 'table' AND m.name = 'tasks' ORDER BY 1;",
        )
        .unwrap();
    let rules: Vec<(String, String)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let rules: Vec<(&str, &str)> = rules
        .iter()
        .map(|(t, r)| (t.as_str(), r.as_str()))
        .collect();
    // Only a parent can take a task with it, and the tests above are about that.
    assert_eq!(
        rules,
        [
            ("categories", "SET NULL"),
            ("projects", "SET NULL"),
            ("recurrence_series", "SET NULL"),
            ("tasks", "CASCADE"),
            ("workspaces", "RESTRICT"),
        ]
    );
}
