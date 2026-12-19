//! Ticket 28 batch a: store regressions (migration order P-08, trash restore lineage P-07).

use muster_store::migrations::{APPLIED_MIGRATIONS_TABLE, Migration, apply_migrations};
use muster_store::{MIGRATIONS, Store};

fn table_exists(store: &Store, name: &str) -> bool {
    store
        .connection()
        .query_row(
            "SELECT COUNT(*) > 0 FROM sqlite_master WHERE type = 'table' AND name = ?1;",
            [name],
            |r| r.get(0),
        )
        .unwrap()
}

/// P-08: a lower-numbered migration that lands after a higher one (a parallel branch merged
/// later) is still applied; `user_version` stays at the highest version.
#[test]
fn p08_lower_version_merged_later_is_applied() {
    let mut store = Store::open_in_memory_unmigrated().unwrap();
    let first_build = [
        MIGRATIONS[0],
        Migration {
            version: 3,
            name: "0003_merged_first",
            sql: "CREATE TABLE probe_three (id INTEGER PRIMARY KEY);",
        },
    ];
    assert_eq!(
        apply_migrations(store.connection_mut(), &first_build, None).unwrap(),
        3
    );
    assert!(!table_exists(&store, "probe_two"));

    // The next build registers slot 2, which merged after slot 3.
    let second_build = [
        MIGRATIONS[0],
        Migration {
            version: 2,
            name: "0002_merged_later",
            sql: "CREATE TABLE probe_two (id INTEGER PRIMARY KEY);",
        },
        first_build[1],
    ];
    assert_eq!(
        apply_migrations(store.connection_mut(), &second_build, None).unwrap(),
        3
    );
    assert!(table_exists(&store, "probe_two"), "slot 2 was skipped");
    assert_eq!(store.user_version().unwrap(), 3);
    let versions: Vec<i32> = store
        .connection()
        .prepare(&format!(
            "SELECT version FROM {APPLIED_MIGRATIONS_TABLE} ORDER BY version;"
        ))
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(versions, vec![1, 2, 3]);
    // Idempotent: nothing runs twice.
    assert_eq!(
        apply_migrations(store.connection_mut(), &second_build, None).unwrap(),
        3
    );
}

/// P-08: the real migration list applies every slot in order on a fresh database and records
/// each one; a database from before the bookkeeping table is backfilled, not re-migrated.
#[test]
fn p08_real_migrations_are_recorded_and_legacy_databases_backfill() {
    let store = Store::open_in_memory().unwrap();
    let n: i64 = store
        .connection()
        .query_row(
            &format!("SELECT COUNT(*) FROM {APPLIED_MIGRATIONS_TABLE};"),
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(usize::try_from(n).unwrap(), MIGRATIONS.len());

    // Legacy: migrated by the old version-only runner (no bookkeeping table).
    let mut store = Store::open_in_memory().unwrap();
    store
        .connection()
        .execute_batch(&format!("DROP TABLE {APPLIED_MIGRATIONS_TABLE};"))
        .unwrap();
    store.migrate().unwrap();
    assert!(table_exists(&store, APPLIED_MIGRATIONS_TABLE));
    assert_eq!(store.user_version().unwrap(), muster_store::LATEST_VERSION);
}

// ---------------------------------------------------------------------------
// P-105 / P-90: effective AI setting changes on a workspace update.
// ---------------------------------------------------------------------------

use jiff::Timestamp;
use muster_core::{AuditActor, Workspace, WorkspaceId, WorkspaceKind};
use muster_store::{AiRepo, AiSummariesRepo, AiSummaryRow, WorkspacesRepo};

fn at() -> Timestamp {
    Timestamp::from_second(1_800_000_000).unwrap()
}

fn workspace(store: &mut Store, slug: &str, parent: Option<WorkspaceId>) -> Workspace {
    let w = Workspace::new(slug, slug, WorkspaceKind::Personal, parent, at()).unwrap();
    store
        .batch(AuditActor::User, at(), |b| WorkspacesRepo::create(b, &w))
        .unwrap()
        .0
}

fn cache(store: &Store, ids: &[WorkspaceId]) {
    AiSummariesRepo::put(
        store.connection(),
        &AiSummaryRow {
            kind: "brief".into(),
            period: "2026-12-19".into(),
            workspace_ids: ids.to_vec(),
            body: "cached".into(),
            provider: "fixture".into(),
            model: "m".into(),
            created_at: at(),
        },
    )
    .unwrap();
}

fn cached(store: &Store) -> usize {
    AiSummariesRepo::list(store.connection(), "brief", "2026-12-19")
        .unwrap()
        .len()
}

fn update(store: &mut Store, w: &Workspace) {
    store
        .batch(AuditActor::User, at(), |b| WorkspacesRepo::update(b, w))
        .unwrap();
}

/// P-105: `inherit (on)` -> explicit `on` (NULL -> 1) is an effective no-op and keeps the
/// cached summaries; a real flip still purges them.
#[test]
fn p105_effective_noop_ai_change_keeps_cached_summaries() {
    let mut store = Store::open_in_memory().unwrap();
    let parent = workspace(&mut store, "home", None);
    let child = workspace(&mut store, "garden", Some(parent.id));
    cache(&store, &[parent.id]);
    cache(&store, &[child.id]);
    assert_eq!(cached(&store), 2);

    let mut explicit = parent.clone();
    explicit.ai_enabled = Some(true); // personal default is on
    update(&mut store, &explicit);
    assert_eq!(cached(&store), 2, "no-op flip purged the cache");

    let mut child_explicit = child.clone();
    child_explicit.ai_enabled = Some(true); // inherits on
    update(&mut store, &child_explicit);
    assert_eq!(cached(&store), 2);

    // A real flip still purges (the 0016 trigger also clears its children's rows).
    let mut off = explicit.clone();
    off.ai_enabled = Some(false);
    update(&mut store, &off);
    assert_eq!(cached(&store), 0);
}

/// P-90 (a): turning a workspace's effective `ai` off removes it from every stored grant, so
/// turning it back on asks for consent again; untouched workspaces keep their grant.
#[test]
fn p90_ai_off_revokes_the_workspace_from_stored_consent() {
    let mut store = Store::open_in_memory().unwrap();
    let personal = workspace(&mut store, "mine", None);
    let acme = workspace(&mut store, "acme", None);
    let child = workspace(&mut store, "acme-lab", Some(acme.id));
    for provider in ["anthropic", "fixture"] {
        AiRepo::grant_consent(
            store.connection(),
            provider,
            &[personal.id, acme.id, child.id],
            at(),
        )
        .unwrap();
    }
    let mut off = acme.clone();
    off.ai_enabled = Some(false);
    update(&mut store, &off);
    for grant in AiRepo::consents(store.connection()).unwrap() {
        assert_eq!(
            grant.workspace_ids,
            vec![personal.id],
            "{}: acme and its inheriting child are revoked",
            grant.provider
        );
    }
    // Back on: not re-granted by the update itself.
    let mut on = off.clone();
    on.ai_enabled = Some(true);
    update(&mut store, &on);
    let grant = &AiRepo::consents(store.connection()).unwrap()[0];
    assert!(!grant.workspace_ids.contains(&acme.id));
}

// ---------------------------------------------------------------------------
// P-07: restoring a trashed completed instance keeps its series lineage.
// ---------------------------------------------------------------------------

use jiff::civil::{Date, Time};
use jiff::tz::TimeZone;
use muster_core::{RecurrenceMode, TaskStatus, local_timestamp};
use muster_store::{NewTask, SeriesRepo, TasksRepo};

#[test]
fn p07_restored_done_instance_keeps_its_series_id() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(dir.path().join("muster.db")).unwrap();
    let ws = WorkspacesRepo::get_by_slug(store.connection(), "personal")
        .unwrap()
        .unwrap()
        .id;
    let day = Date::constant(2026, 12, 1);
    let tz = TimeZone::UTC;
    let now = local_timestamp(day, Time::constant(10, 0, 0, 0), &tz).unwrap();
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
    let series = task.series_id.unwrap();
    store
        .batch(AuditActor::User, now, |b| {
            SeriesRepo::complete_instance(b, task.id, day, &tz)
        })
        .unwrap();
    // The series now has a different open instance.
    assert_eq!(
        SeriesRepo::open_instances(store.connection(), series)
            .unwrap()
            .len(),
        1
    );
    store
        .batch(AuditActor::User, now, |b| {
            TasksRepo::soft_delete(b, task.id)
        })
        .unwrap();
    store
        .batch(AuditActor::User, now, |b| {
            SeriesRepo::restore_instance(b, task.id)
        })
        .unwrap();
    let restored = TasksRepo::get(store.connection(), task.id)
        .unwrap()
        .unwrap();
    assert!(restored.deleted_at.is_none());
    assert_eq!(restored.status, TaskStatus::Done);
    assert_eq!(
        restored.series_id,
        Some(series),
        "history lost its series link"
    );
}

// ---------------------------------------------------------------------------
// P-114: waiting age / someday staleness survive unrelated edits and undo.
// ---------------------------------------------------------------------------

use muster_core::Context;
use muster_store::review::{stale_someday, waiting_tasks};

fn day_n(n: i64) -> Timestamp {
    Timestamp::from_second(1_800_000_000 + n * 86_400).unwrap()
}

#[test]
fn p114_status_age_is_not_reset_by_an_edit_or_an_undo() {
    let mut store = Store::open_in_memory().unwrap();
    let ws = WorkspacesRepo::get_by_slug(store.connection(), "personal")
        .unwrap()
        .unwrap()
        .id;
    let create = |store: &mut Store, title: &str, status: TaskStatus| {
        store
            .batch(AuditActor::User, day_n(0), |b| {
                let mut t = NewTask::new(title, ws);
                t.status = TaskStatus::Todo;
                let t = TasksRepo::create(b, t)?;
                TasksRepo::transition_status(b, t.id, status)
            })
            .unwrap()
            .0
    };
    let waiting = create(&mut store, "Vendor reply", TaskStatus::Waiting);
    let someday = create(&mut store, "Learn cello", TaskStatus::Someday);

    // Day 9: a follow-up edit on the waiting task, then `u`.
    let (_, token) = store
        .batch(AuditActor::User, day_n(9), |b| {
            let mut t = TasksRepo::get(b.tx(), waiting.id)?.unwrap();
            t.description = "pinged again".into();
            TasksRepo::update(b, &t)
        })
        .unwrap();
    store.undo(&token, &AuditActor::User, day_n(9)).unwrap();
    let w = waiting_tasks(store.connection(), Context::All, day_n(9)).unwrap();
    assert_eq!(w.len(), 1);
    assert_eq!(w[0].days, 9, "waiting since day 0");

    // Day 40: archive the someday task, then `u`: it is still stale (40 days).
    let (_, token) = store
        .batch(AuditActor::User, day_n(40), |b| {
            TasksRepo::transition_status(b, someday.id, TaskStatus::Cancelled)
        })
        .unwrap();
    store.undo(&token, &AuditActor::User, day_n(40)).unwrap();
    let s = stale_someday(store.connection(), Context::All, day_n(40)).unwrap();
    assert_eq!(
        s.len(),
        1,
        "undone archive keeps the task on the stale list"
    );
    assert_eq!(s[0].days, 40);

    // A real status change does restart the age.
    store
        .batch(AuditActor::User, day_n(41), |b| {
            TasksRepo::transition_status(b, waiting.id, TaskStatus::Todo)?;
            TasksRepo::transition_status(b, waiting.id, TaskStatus::Waiting)
        })
        .unwrap();
    let w = waiting_tasks(store.connection(), Context::All, day_n(43)).unwrap();
    assert_eq!(w[0].days, 2);
}

/// t28 R1-3: once the daemon prunes `audit_log` (90 days), a long-waiting task's status rows
/// are gone. Its age is then the lower bound `90d+`, not the age since creation (700 days).
#[test]
fn p114_pruned_status_rows_give_a_lower_bound_not_the_creation_age() {
    let mut store = Store::open_in_memory().unwrap();
    let ws = WorkspacesRepo::get_by_slug(store.connection(), "personal")
        .unwrap()
        .unwrap()
        .id;
    let (old, _) = store
        .batch(AuditActor::User, day_n(0), |b| {
            let mut t = NewTask::new("Old vendor reply", ws);
            t.status = TaskStatus::Todo;
            TasksRepo::create(b, t)
        })
        .unwrap();
    store
        .batch(AuditActor::User, day_n(600), |b| {
            TasksRepo::transition_status(b, old.id, TaskStatus::Waiting)
        })
        .unwrap();
    // A young waiting task with no status row (created in `waiting`) keeps its real age.
    store
        .batch(AuditActor::User, day_n(680), |b| {
            let mut t = NewTask::new("Fresh vendor reply", ws);
            t.status = TaskStatus::Waiting;
            TasksRepo::create(b, t)
        })
        .unwrap();

    let before = waiting_tasks(store.connection(), Context::All, day_n(700)).unwrap();
    assert_eq!(
        before
            .iter()
            .map(|a| (a.task.title.as_str(), a.days, a.at_least))
            .collect::<Vec<_>>(),
        [
            ("Old vendor reply", 100, false),
            ("Fresh vendor reply", 20, false)
        ]
    );

    store.prune_audit_log(day_n(700)).unwrap();
    let after = waiting_tasks(store.connection(), Context::All, day_n(700)).unwrap();
    assert_eq!(after[0].task.title, "Old vendor reply");
    assert_eq!((after[0].days, after[0].at_least), (90, true), "not 700");
    assert_eq!(after[0].days_label(), "90d+");
    assert_eq!(after[1].days_label(), "20d");
}
