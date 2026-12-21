//! Store tests: the read queries behind the Shutdown and Weekly review wizards (incomplete
//! today, stale rolled, today's time + focus total, tomorrow preview with events, inbox
//! count, waiting with age, stale someday, project health with the zero-`next` flag, weekly
//! stats by workspace / project / category and the completion streak), all scoped to a
//! workspace context.

use std::collections::HashSet;

use jiff::civil::{Date, date};
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use muster_core::{
    AuditActor, CategoryId, Context, DEFAULT_STEP, Interval, Project, ProjectId, TaskId,
    TaskStatus, TimeEntry, TimeEntryId, TimeEntrySource, Workspace, WorkspaceId, WorkspaceKind,
};
use muster_store::review::{
    completion_streak, inbox_count, incomplete_today, project_health, stale_rolled, stale_someday,
    waiting_tasks, weekly_stats,
};
use muster_store::{
    CategoriesRepo, DEFAULT_WORKSPACE_SLUG, NewLocalEvent, NewTask, ProjectsRepo,
    STALE_SOMEDAY_DAYS, Store, TasksRepo, TimeBlocksRepo, TimeEntriesRepo, WorkspacesRepo,
    shutdown_review, weekly_review,
};

const TODAY: Date = date(2026, 12, 17);

fn tz() -> TimeZone {
    TimeZone::UTC
}

/// Thursday 2026-12-17 at `h:m` UTC.
fn at(d: Date, h: i8, m: i8) -> Timestamp {
    tz().to_ambiguous_timestamp(d.at(h, m, 0, 0))
        .compatible()
        .unwrap()
}

fn now() -> Timestamp {
    at(TODAY, 17, 0)
}

fn days_before(n: i64) -> Timestamp {
    now()
        .checked_sub(SignedDuration::from_hours(24 * n))
        .unwrap()
}

/// Week window the weekly AI summary uses: Monday 00:00 to next Monday 00:00.
fn week() -> (Timestamp, Timestamp) {
    (at(date(2026, 12, 14), 0, 0), at(date(2026, 12, 21), 0, 0))
}

struct World {
    store: Store,
    personal: WorkspaceId,
    acme: WorkspaceId,
    project_a: ProjectId,
    project_b: ProjectId,
    project_acme: ProjectId,
    category: CategoryId,
}

fn task(store: &mut Store, when: Timestamp, input: NewTask) -> TaskId {
    store
        .batch(AuditActor::User, when, |b| TasksRepo::create(b, input))
        .unwrap()
        .0
        .id
}

fn status(store: &mut Store, when: Timestamp, id: TaskId, target: TaskStatus) {
    store
        .batch(AuditActor::User, when, |b| {
            TasksRepo::transition_status(b, id, target)
        })
        .unwrap();
}

fn project(ws: WorkspaceId, name: &str) -> Project {
    Project {
        id: ProjectId::new(),
        workspace_id: ws,
        name: name.to_owned(),
        slug: name.to_lowercase(),
        description: String::new(),
        color: None,
        icon: None,
        archived: false,
        position: DEFAULT_STEP,
        created_at: days_before(60),
        updated_at: days_before(60),
    }
}

fn entry(task_id: TaskId, start: Timestamp, mins: i64, source: TimeEntrySource) -> TimeEntry {
    TimeEntry {
        id: TimeEntryId::new(),
        task_id,
        start,
        end: Some(start.checked_add(SignedDuration::from_mins(mins)).unwrap()),
        source,
        note: None,
    }
}

fn world() -> World {
    let mut store = Store::open_in_memory().unwrap();
    let personal = WorkspacesRepo::get_by_slug(store.connection(), DEFAULT_WORKSPACE_SLUG)
        .unwrap()
        .unwrap()
        .id;
    let acme = Workspace::new(
        "Acme",
        "acme",
        WorkspaceKind::Company,
        None,
        days_before(60),
    )
    .unwrap();
    let acme_id = acme.id;
    let (a, b, c) = (
        project(personal, "Garden"),
        project(personal, "Taxes"),
        project(acme_id, "Launch"),
    );
    let mut archived = project(personal, "Archived");
    archived.archived = true;
    let category = CategoriesRepo::list(store.connection()).unwrap()[0].id;
    store
        .batch(AuditActor::User, days_before(60), |bt| {
            WorkspacesRepo::create(bt, &acme)?;
            for p in [&a, &b, &c, &archived] {
                ProjectsRepo::create(bt, p)?;
            }
            Ok(())
        })
        .unwrap();
    World {
        store,
        personal,
        acme: acme_id,
        project_a: a.id,
        project_b: b.id,
        project_acme: c.id,
        category,
    }
}

fn new(title: &str, ws: WorkspaceId, status: TaskStatus) -> NewTask {
    let mut t = NewTask::new(title, ws);
    t.status = status;
    t
}

fn titles(tasks: &[muster_core::Task]) -> Vec<String> {
    tasks.iter().map(|t| t.title.clone()).collect()
}

#[test]
fn shutdown_steps_load_today_stale_time_and_tomorrow() {
    let mut w = world();
    let (p, acme) = (w.personal, w.acme);
    let s = &mut w.store;
    let mut sched = new("Scheduled today", p, TaskStatus::Todo);
    sched.scheduled_for = Some(TODAY);
    let sched = task(s, days_before(2), sched);
    let mut due = new("Due today", p, TaskStatus::Next);
    due.due_at = Some(at(TODAY, 23, 0));
    task(s, days_before(2), due);
    let mut overdue = new("Overdue", p, TaskStatus::Todo);
    overdue.due_at = Some(at(date(2026, 12, 15), 12, 0));
    task(s, days_before(2), overdue);
    let mut deferred = new("Deferred", p, TaskStatus::Todo);
    deferred.scheduled_for = Some(TODAY);
    deferred.defer_until = Some(at(date(2026, 12, 18), 9, 0));
    task(s, days_before(2), deferred);
    let mut someday = new("Someday today", p, TaskStatus::Someday);
    someday.scheduled_for = Some(TODAY);
    task(s, days_before(2), someday);
    let mut future = new("Next week", p, TaskStatus::Todo);
    future.scheduled_for = Some(date(2026, 12, 24));
    task(s, days_before(2), future);
    let mut rolled = new("Rolled four times", p, TaskStatus::Todo);
    rolled.scheduled_for = Some(TODAY);
    rolled.rollover_count = 4;
    let rolled = task(s, days_before(2), rolled);
    let mut rolled3 = new("Rolled three times", p, TaskStatus::Todo);
    rolled3.scheduled_for = Some(TODAY);
    rolled3.rollover_count = 3;
    task(s, days_before(2), rolled3);
    let mut rolled2 = new("Rolled twice", p, TaskStatus::Todo);
    rolled2.scheduled_for = Some(TODAY);
    rolled2.rollover_count = 2;
    task(s, days_before(2), rolled2);
    let mut acme_today = new("ACME today", acme, TaskStatus::Todo);
    acme_today.scheduled_for = Some(TODAY);
    let acme_today = task(s, days_before(2), acme_today);
    let done = task(s, days_before(2), new("Done today", p, TaskStatus::Todo));
    status(s, at(TODAY, 15, 0), done, TaskStatus::Done);
    let mut tomorrow = new("Due tomorrow", p, TaskStatus::Todo);
    tomorrow.due_at = Some(at(date(2026, 12, 18), 10, 0));
    task(s, days_before(2), tomorrow);
    let mut sched_tomorrow = new("Scheduled tomorrow", p, TaskStatus::Next);
    sched_tomorrow.scheduled_for = Some(date(2026, 12, 18));
    task(s, days_before(2), sched_tomorrow);

    // Time: two entries today (one focus), one yesterday, one acme today.
    for e in [
        entry(sched, at(TODAY, 9, 0), 45, TimeEntrySource::Focus),
        entry(done, at(TODAY, 13, 0), 30, TimeEntrySource::Manual),
        entry(
            sched,
            at(date(2026, 12, 16), 9, 0),
            60,
            TimeEntrySource::Manual,
        ),
        entry(acme_today, at(TODAY, 10, 0), 20, TimeEntrySource::Timer),
    ] {
        s.batch(AuditActor::User, now(), |b| TimeEntriesRepo::create(b, &e))
            .unwrap();
    }
    // Events: tomorrow (personal + acme), a cancelled one is not stored here, today one.
    s.batch(AuditActor::User, now(), |b| {
        for (title, ws, start) in [
            ("Standup tomorrow", p, at(date(2026, 12, 18), 9, 30)),
            ("Acme review", acme, at(date(2026, 12, 18), 14, 0)),
            ("Today sync", p, at(TODAY, 16, 0)),
        ] {
            TimeBlocksRepo::create_local_event(
                b,
                &NewLocalEvent {
                    workspace_id: ws,
                    title: title.into(),
                    block: Interval::new(
                        start,
                        start.checked_add(SignedDuration::from_mins(30)).unwrap(),
                    )
                    .unwrap(),
                    meet_url: None,
                },
            )?;
        }
        Ok(())
    })
    .unwrap();

    let all = shutdown_review(s.connection(), Context::All, now(), &tz()).unwrap();
    assert_eq!(all.today, TODAY);
    assert_eq!(all.tomorrow, date(2026, 12, 18));
    let inc: HashSet<String> = titles(&all.incomplete).into_iter().collect();
    let expected: HashSet<String> = [
        "Scheduled today",
        "Due today",
        "Overdue",
        "Rolled twice",
        "ACME today",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    assert_eq!(
        inc, expected,
        "deferred / someday / future / stale excluded"
    );
    assert_eq!(
        titles(&all.stale),
        ["Rolled four times", "Rolled three times"],
        "rollover >= 3, most rolled first"
    );
    assert_eq!(all.entries.len(), 3, "yesterday's entry excluded");
    assert_eq!(all.tracked_secs, (45 + 30 + 20) * 60);
    assert_eq!(all.focus_secs, 45 * 60);
    assert!(
        !all.untracked.iter().any(|t| t.id == sched || t.id == done),
        "tasks with an entry today are not offered for a new entry"
    );
    assert!(all.untracked.iter().any(|t| t.title == "Overdue"));
    assert_eq!(
        all.tomorrow_events
            .iter()
            .map(|e| e.title.as_str())
            .collect::<Vec<_>>(),
        ["Standup tomorrow", "Acme review"]
    );
    assert_eq!(
        titles(&all.tomorrow_tasks)
            .into_iter()
            .collect::<HashSet<_>>(),
        ["Due tomorrow", "Scheduled tomorrow"]
            .into_iter()
            .map(str::to_owned)
            .collect()
    );

    // Context scoping: Personal hides Acme tasks, entries and events.
    let personal = shutdown_review(s.connection(), Context::Workspace(p), now(), &tz()).unwrap();
    assert!(!titles(&personal.incomplete).contains(&"ACME today".to_owned()));
    assert_eq!(personal.tracked_secs, (45 + 30) * 60);
    assert!(personal.tomorrow_events.iter().all(|e| e.workspace_id == p));

    // Individual queries agree with the composed one.
    assert_eq!(
        incomplete_today(s.connection(), Context::All, now(), &tz())
            .unwrap()
            .len(),
        5
    );
    assert_eq!(
        stale_rolled(s.connection(), Context::All, now())
            .unwrap()
            .first()
            .map(|t| t.id),
        Some(rolled)
    );

    // Deferring a stale task removes it from step 2; its rollover_count is unchanged.
    let mut t = TasksRepo::get(s.connection(), rolled).unwrap().unwrap();
    t.defer_until = Some(at(date(2026, 12, 24), 9, 0));
    s.batch(AuditActor::User, now(), |b| TasksRepo::update(b, &t))
        .unwrap();
    let after = stale_rolled(s.connection(), Context::All, now()).unwrap();
    assert_eq!(titles(&after), ["Rolled three times"]);
    // Moving a stale task to someday parks it: it leaves step 2 too.
    let three = after[0].id;
    s.batch(AuditActor::User, now(), |b| {
        TasksRepo::transition_status(b, three, TaskStatus::Someday)
    })
    .unwrap();
    assert!(
        stale_rolled(s.connection(), Context::All, now())
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        TasksRepo::get(s.connection(), rolled)
            .unwrap()
            .unwrap()
            .rollover_count,
        4
    );
}

#[test]
fn weekly_steps_load_inbox_waiting_someday_projects_and_stats() {
    let mut w = world();
    let (p, acme) = (w.personal, w.acme);
    let (pa, pb, pacme, cat) = (w.project_a, w.project_b, w.project_acme, w.category);
    let s = &mut w.store;
    task(s, now(), new("Inbox one", p, TaskStatus::Inbox));
    task(s, now(), new("Inbox two", p, TaskStatus::Inbox));
    task(s, now(), new("Acme inbox", acme, TaskStatus::Inbox));
    let mut waiting = new("Waiting on vendor", p, TaskStatus::Waiting);
    waiting.waiting_on = Some("vendor".into());
    task(s, days_before(9), waiting);
    task(
        s,
        days_before(2),
        new("Waiting recent", p, TaskStatus::Waiting),
    );
    task(
        s,
        days_before(STALE_SOMEDAY_DAYS + 5),
        new("Old someday", p, TaskStatus::Someday),
    );
    task(
        s,
        days_before(3),
        new("Fresh someday", p, TaskStatus::Someday),
    );
    // Projects: Garden has a next action, Taxes has none (only todo), Launch (acme) none.
    let mut g1 = new("Prune roses", p, TaskStatus::Next);
    g1.project_id = Some(pa);
    g1.category_id = Some(cat);
    let g1 = task(s, days_before(10), g1);
    let mut g2 = new("Order seeds", p, TaskStatus::Todo);
    g2.project_id = Some(pa);
    let g2 = task(s, days_before(10), g2);
    let mut t1 = new("Collect receipts", p, TaskStatus::Todo);
    t1.project_id = Some(pb);
    let t1 = task(s, days_before(10), t1);
    let mut l1 = new("Write launch post", acme, TaskStatus::Todo);
    l1.project_id = Some(pacme);
    let l1 = task(s, days_before(10), l1);
    // Completions: Mon, Tue, Wed, Thu this week (streak 4), plus one last week.
    status(s, at(date(2026, 12, 14), 10, 0), g2, TaskStatus::Done);
    let d2 = task(s, days_before(10), new("Tue thing", p, TaskStatus::Todo));
    status(s, at(date(2026, 12, 15), 10, 0), d2, TaskStatus::Done);
    let d3 = task(s, days_before(10), new("Wed thing", p, TaskStatus::Todo));
    status(s, at(date(2026, 12, 16), 10, 0), d3, TaskStatus::Done);
    let d4 = task(s, days_before(10), new("Thu thing", p, TaskStatus::Todo));
    status(s, at(TODAY, 10, 0), d4, TaskStatus::Done);
    let d0 = task(s, days_before(10), new("Last week", p, TaskStatus::Todo));
    status(s, at(date(2026, 12, 10), 10, 0), d0, TaskStatus::Done);
    // Time this week: Garden 60m (categorised), Taxes 30m, Acme 15m; one entry last week.
    for e in [
        entry(g1, at(date(2026, 12, 14), 9, 0), 60, TimeEntrySource::Focus),
        entry(
            t1,
            at(date(2026, 12, 15), 9, 0),
            30,
            TimeEntrySource::Manual,
        ),
        entry(l1, at(date(2026, 12, 16), 9, 0), 15, TimeEntrySource::Timer),
        entry(
            t1,
            at(date(2026, 12, 10), 9, 0),
            90,
            TimeEntrySource::Manual,
        ),
    ] {
        s.batch(AuditActor::User, now(), |b| TimeEntriesRepo::create(b, &e))
            .unwrap();
    }
    let (from, to) = week();
    let conn = s.connection();

    assert_eq!(inbox_count(conn, Context::All).unwrap(), 3);
    assert_eq!(inbox_count(conn, Context::Workspace(p)).unwrap(), 2);

    let waiting = waiting_tasks(conn, Context::All, now()).unwrap();
    assert_eq!(
        waiting
            .iter()
            .map(|a| (a.task.title.as_str(), a.days))
            .collect::<Vec<_>>(),
        [("Waiting on vendor", 9), ("Waiting recent", 2)],
        "oldest first, age in days"
    );
    assert_eq!(waiting[0].task.waiting_on.as_deref(), Some("vendor"));

    let someday = stale_someday(conn, Context::All, now()).unwrap();
    assert_eq!(
        someday
            .iter()
            .map(|a| (a.task.title.as_str(), a.days))
            .collect::<Vec<_>>(),
        [("Old someday", STALE_SOMEDAY_DAYS + 5)],
        "only someday items idle for 30+ days"
    );

    let health = project_health(conn, Context::All).unwrap();
    let rows: Vec<(&str, &str, usize, usize, usize, bool)> = health
        .iter()
        .map(|h| {
            (
                h.workspace.as_str(),
                h.project.name.as_str(),
                h.open,
                h.next,
                h.done,
                h.needs_next_action(),
            )
        })
        .collect();
    assert_eq!(
        rows,
        [
            ("Acme", "Launch", 1, 0, 0, true),
            ("Personal", "Garden", 1, 1, 1, false),
            ("Personal", "Taxes", 1, 0, 0, true),
        ],
        "archived projects hidden; zero-next flagged"
    );
    assert_eq!(
        project_health(conn, Context::Workspace(p)).unwrap().len(),
        2
    );

    let stats = weekly_stats(conn, Context::All, from, to, now(), &tz()).unwrap();
    assert_eq!(stats.completed, 4, "last week's completion excluded");
    assert_eq!(stats.streak_days, 4);
    assert_eq!(stats.total_secs, (60 + 30 + 15) * 60);
    let labels = |b: &[muster_store::TimeBucket]| -> Vec<(String, i64)> {
        b.iter().map(|x| (x.label.clone(), x.secs / 60)).collect()
    };
    assert_eq!(
        labels(&stats.by_workspace),
        [("Personal".to_owned(), 90), ("Acme".to_owned(), 15)]
    );
    assert_eq!(
        labels(&stats.by_project),
        [
            ("Personal / Garden".to_owned(), 60),
            ("Personal / Taxes".to_owned(), 30),
            ("Acme / Launch".to_owned(), 15)
        ]
    );
    assert_eq!(
        stats.by_category.len(),
        2,
        "one category plus (no category)"
    );
    assert!(
        stats
            .by_category
            .iter()
            .any(|b| b.label == "(no category)" && b.secs == 45 * 60)
    );

    let personal = weekly_stats(conn, Context::Workspace(p), from, to, now(), &tz()).unwrap();
    assert_eq!(personal.total_secs, 90 * 60);

    let review = weekly_review(conn, Context::All, from, to, now(), &tz()).unwrap();
    assert_eq!(review.inbox_count, 3);
    assert_eq!(review.waiting.len(), 2);
    assert_eq!(review.stale_someday.len(), 1);
    assert_eq!(review.projects.len(), 3);
    assert_eq!(review.stats, stats);
}

#[test]
fn streak_counts_back_from_today_or_yesterday() {
    let d = |n: i8| date(2026, 12, n);
    let set = |days: &[i8]| days.iter().map(|n| d(*n)).collect::<HashSet<_>>();
    assert_eq!(completion_streak(&set(&[]), d(17)), 0);
    assert_eq!(completion_streak(&set(&[17]), d(17)), 1);
    assert_eq!(
        completion_streak(&set(&[15, 16]), d(17)),
        2,
        "nothing yet today"
    );
    assert_eq!(
        completion_streak(&set(&[13, 15, 16, 17]), d(17)),
        3,
        "gap stops it"
    );
    assert_eq!(
        completion_streak(&set(&[14, 15]), d(17)),
        0,
        "yesterday empty"
    );
}
