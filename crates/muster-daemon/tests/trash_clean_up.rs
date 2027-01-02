//! The daily clean-up of the daemon and its subtasks, on a database from an earlier version:
//! real scheduler, real file, a clock that the test sets.

use std::path::Path;
use std::sync::Arc;

use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use muster_core::{AuditActor, FeedsConfig, MusterConfig, TaskId};
use muster_daemon::ipc::EventKind;
use muster_daemon::scheduler::{
    FeedRefresher, Job, JobSet, NoIntegrations, Role, Scheduler, SchedulerSettings,
};
use muster_daemon::{FakeClock, RecordingNotifier};
use muster_feeds::{FeedError, RefreshOptions, RefreshReport};
use muster_store::{NewTask, SchedulerRunsRepo, Store, TasksRepo, WorkspacesRepo};
use rusqlite::Connection;

/// No feed is due in these tests.
struct NoFeeds;

impl FeedRefresher for NoFeeds {
    fn refresh(
        &mut self,
        _conn: &mut Connection,
        _cfg: &FeedsConfig,
        _opts: &RefreshOptions,
    ) -> Result<RefreshReport, FeedError> {
        Ok(RefreshReport::default())
    }
}

fn day(n: i64) -> Timestamp {
    let first: Timestamp = "2027-01-20T12:00:00Z".parse().unwrap();
    first
        .checked_add(SignedDuration::from_hours(24 * n))
        .unwrap()
}

fn scheduler(role: Role, clock: &FakeClock) -> Scheduler {
    let mut settings = SchedulerSettings::from_config(role, &MusterConfig::default());
    settings.jobs = JobSet {
        sync: false,
        reminders: false,
        feeds: false,
        housekeeping: true,
    };
    Scheduler::new(
        settings,
        Arc::new(clock.clone()),
        TimeZone::UTC,
        Box::new(RecordingNotifier::new()),
        Box::new(NoIntegrations),
        Box::new(NoFeeds),
        "test",
    )
}

/// A parent that has been in the Trash for 40 days, a live subtask with a live subtask of its
/// own, and one that was trashed 5 days ago.
fn existing(db: &Path) -> [TaskId; 4] {
    let mut store = Store::open(db).unwrap();
    let ws = WorkspacesRepo::list(store.connection()).unwrap()[0].id;
    let (ids, _) = store
        .batch(AuditActor::User, day(-50), |b| {
            let mut add = |title: &str, parent| {
                let mut input = NewTask::new(title, ws);
                input.parent_id = parent;
                TasksRepo::create(b, input).map(|t| t.id)
            };
            let parent = add("parent", None)?;
            let live = add("live", Some(parent))?;
            let below = add("below live", Some(live))?;
            Ok([parent, live, below, add("recent", Some(parent))?])
        })
        .unwrap();
    for (id, at) in [(ids[0], day(-40)), (ids[3], day(-5))] {
        store
            .batch(AuditActor::User, at, |b| TasksRepo::soft_delete(b, id))
            .unwrap();
    }
    ids
}

#[test]
fn the_first_clean_up_of_an_existing_database_keeps_the_subtasks() {
    for role in [Role::Daemon, Role::Tui] {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("muster.db");
        let [parent, live, below, recent] = existing(&db);

        let mut store = Store::open(&db).unwrap();
        let clock = FakeClock::new(day(0));
        let mut scheduler = scheduler(role, &clock);
        let events = scheduler.tick(&mut store);

        let get = |store: &Store, id| TasksRepo::get(store.connection(), id).unwrap();
        assert!(get(&store, parent).is_none());
        assert_eq!(get(&store, live).expect("a live subtask").parent_id, None);
        assert_eq!(
            get(&store, below).expect("its subtask").parent_id,
            Some(live)
        );
        let kept = get(&store, recent).expect("5 days in the Trash");
        assert_eq!((kept.parent_id, kept.deleted_at), (None, Some(day(-5))));

        // The log has what was removed, and open windows hear of it.
        let run = SchedulerRunsRepo::last(store.connection(), Job::Prune.as_str());
        let run = run.unwrap().unwrap();
        assert_eq!(run.outcome, "ok");
        assert!(run.detail.unwrap().starts_with("trash 1,"));
        let heard = |e: &muster_daemon::scheduler::SchedulerEvent| {
            e.kind == EventKind::DbChanged && e.data["source"] == Job::Prune.as_str()
        };
        assert!(events.iter().any(heard), "{events:?}");

        // Later the subtask that was trashed goes, too, and nothing else.
        clock.set(day(26));
        scheduler.tick(&mut store);
        assert!(get(&store, recent).is_none());
        assert!(get(&store, live).is_some() && get(&store, below).is_some());
    }
}
