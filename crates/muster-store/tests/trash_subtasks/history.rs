//! Undo, redo and saving a copy, when the parent that they name is gone or has never existed.

use jiff::civil::Date;
use jiff::tz::TimeZone;
use muster_core::{RecurrenceMode, Task, TaskId, TaskStatus};
use muster_store::{NewTask, SeriesRepo, Store, TasksRepo, UndoToken, WorkspacesRepo};

use super::{USER, add, ago, now, parent, trash};

fn get(store: &Store, id: TaskId) -> Option<Task> {
    TasksRepo::get(store.connection(), id).unwrap()
}

fn create(store: &mut Store, title: &str, parent: Option<TaskId>) -> (TaskId, UndoToken) {
    let ws = WorkspacesRepo::list(store.connection()).unwrap()[0].id;
    let mut input = NewTask::new(title, ws);
    input.parent_id = parent;
    let made = store.batch(USER, ago(50), |b| TasksRepo::create(b, input));
    let (task, token) = made.unwrap();
    (task.id, token)
}

fn write(store: &mut Store, id: TaskId, text: &str) -> UndoToken {
    let mut task = get(store, id).unwrap();
    task.title = format!("{text}, title");
    task.description = text.to_owned();
    let saved = store.batch(USER, ago(45), |b| TasksRepo::update(b, &task));
    saved.unwrap().1
}

/// Takes the new subtask and its edit back, and does both again.
fn there_and_back(store: &mut Store, id: TaskId, made: &UndoToken, edited: &UndoToken) {
    store.undo(edited, &USER, now()).unwrap();
    store.undo(made, &USER, now()).unwrap();
    assert_eq!(parent(store, id), None);
    store
        .redo(made, &USER, now())
        .expect("the subtask comes back");
    store.redo(edited, &USER, now()).unwrap();
    let task = get(store, id).unwrap();
    assert_eq!(task.parent_id, None);
    assert_eq!(
        (task.title.as_str(), task.description.as_str()),
        ("a long text, title", "a long text")
    );
}

#[test]
fn a_subtask_is_redone_after_another_window_took_its_parent_back() {
    let mut store = Store::open_in_memory().unwrap();
    let (top, made_top) = create(&mut store, "top", None);
    // The other window.
    let (child, made) = create(&mut store, "child", Some(top));
    let edited = write(&mut store, child, "a long text");

    store.undo(&made_top, &USER, now()).unwrap();
    assert_eq!(parent(&store, child), Some(None));
    there_and_back(&mut store, child, &made, &edited);
}

#[test]
fn a_subtask_is_redone_in_a_window_from_before_the_clean_up() {
    let mut store = Store::open_in_memory().unwrap();
    let top = add(&mut store, "top", None);
    let (child, made) = create(&mut store, "child", Some(top));
    let edited = write(&mut store, child, "a long text");
    trash(&mut store, top, 40);
    assert_eq!(store.purge_trash(now()).unwrap(), 1);
    there_and_back(&mut store, child, &made, &edited);
}

#[test]
fn completing_a_recurring_subtask_is_redone_after_the_clean_up() {
    let today = Date::constant(2026, 12, 1);
    for undone_before in [true, false] {
        let mut store = Store::open_in_memory().unwrap();
        let ws = WorkspacesRepo::list(store.connection()).unwrap()[0].id;
        let top = add(&mut store, "top", None);
        let mut input = NewTask::new("daily", ws);
        input.status = TaskStatus::Todo;
        input.scheduled_for = Some(today);
        input.parent_id = Some(top);
        let tz = TimeZone::UTC;
        let (daily, _) = store
            .batch(USER, ago(50), |b| {
                let (rule, mode) = ("FREQ=DAILY", RecurrenceMode::Fixed);
                SeriesRepo::create_recurring_task(b, input, rule, mode, today, &tz)
            })
            .unwrap();
        let (done, token) = store
            .batch(USER, ago(45), |b| {
                SeriesRepo::complete_instance(b, daily.id, today, &tz)
            })
            .unwrap();
        let next = done.next.unwrap().id;
        assert_eq!(parent(&store, next), Some(Some(top)));
        trash(&mut store, top, 40);

        if undone_before {
            store.undo(&token, &USER, ago(39)).unwrap();
        }
        assert_eq!(store.purge_trash(now()).unwrap(), 1);
        if !undone_before {
            store.undo(&token, &USER, now()).unwrap();
        }
        assert_eq!(parent(&store, next), None);
        store
            .redo(&token, &USER, now())
            .expect("the next instance comes back");
        assert_eq!(parent(&store, next), Some(None));
        assert_eq!(get(&store, daily.id).unwrap().status, TaskStatus::Done);
    }
}

#[test]
fn an_unknown_parent_does_not_replace_a_valid_one() {
    let mut store = Store::open_in_memory().unwrap();
    let top = add(&mut store, "top", None);
    let other = add(&mut store, "other", None);
    let child = add(&mut store, "child", Some(top));
    let mut save = |parent_id| {
        let mut task = get(&store, child).unwrap();
        task.parent_id = parent_id;
        let saved = store.batch(USER, now(), |b| TasksRepo::update(b, &task));
        let saved = saved.unwrap().0;
        assert_eq!(get(&store, child).unwrap().parent_id, saved.parent_id);
        saved.parent_id
    };
    assert_eq!(save(Some(TaskId::new())), Some(top));
    assert_eq!(save(Some(other)), Some(other));
    assert_eq!(save(None), None);
    assert_eq!(save(Some(TaskId::new())), None);
}
