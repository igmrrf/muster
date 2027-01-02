//! Comprehensive integration tests for `muster-store`.

use jiff::civil::Date;
use jiff::{SignedDuration, Timestamp};
use muster_core::{
    AuditActor, Category, CategoryId, DEFAULT_STEP, DomainError, Event, EventId, EventStatus,
    EventTransparency, Priority, Project, ProjectId, SavedView, SavedViewId, TaskStatus, TimeEntry,
    TimeEntryId, TimeEntrySource, UrgencyConfig, ViewLayout, Workspace, WorkspaceKind,
};
use muster_store::migrations::{Migration, apply_migrations};
use muster_store::{
    AUDIT_FIELD_CREATE, AuditLogRepo, CategoriesRepo, DEFAULT_WORKSPACE_SLUG, EventsRepo,
    LATEST_VERSION, NewTask, ProjectsRepo, SavedViewsRepo, SearchKind, Store, StoreError, TagsRepo,
    TaskFilter, TasksRepo, TimeEntriesRepo, WorkspacesRepo, global_search,
};
use rusqlite::params;
use tempfile::tempdir;

fn ts(epoch_secs: i64) -> Timestamp {
    Timestamp::from_second(epoch_secs).unwrap()
}

fn base_now() -> Timestamp {
    ts(1_765_000_000)
}

fn personal_ws_id(store: &Store) -> muster_core::WorkspaceId {
    WorkspacesRepo::get_by_slug(store.connection(), DEFAULT_WORKSPACE_SLUG)
        .unwrap()
        .expect("seeded Personal workspace")
        .id
}

#[test]
fn ac1_fresh_in_memory_and_temp_file_migrate_and_configure_pragmas() {
    // In-memory DB
    let mem = Store::open_in_memory().unwrap();
    assert_eq!(mem.user_version().unwrap(), LATEST_VERSION);
    let fk: i64 = mem
        .connection()
        .query_row("PRAGMA foreign_keys;", [], |r| r.get(0))
        .unwrap();
    let busy: i64 = mem
        .connection()
        .query_row("PRAGMA busy_timeout;", [], |r| r.get(0))
        .unwrap();
    assert_eq!(fk, 1);
    assert_eq!(busy, 5000);

    // Temp-file DB (verifies WAL mode and multi-connection PRAGMA data_version detection)
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("muster.db");
    let mut store_a = Store::open(&db_path).unwrap();
    assert_eq!(store_a.user_version().unwrap(), LATEST_VERSION);

    let journal: String = store_a
        .connection()
        .query_row("PRAGMA journal_mode;", [], |r| r.get(0))
        .unwrap();
    let sync_mode: i64 = store_a
        .connection()
        .query_row("PRAGMA synchronous;", [], |r| r.get(0))
        .unwrap();
    assert_eq!(journal.to_ascii_lowercase(), "wal");
    assert_eq!(sync_mode, 1); // NORMAL = 1

    // Verify all required v1 tables and FTS5 virtual tables exist.
    let expected_tables = [
        "workspaces",
        "projects",
        "categories",
        "tags",
        "tasks",
        "task_short_id_seq",
        "task_tags",
        "task_deps",
        "task_notes",
        "task_attachments",
        "recurrence_series",
        "recurrence_exdates",
        "time_entries",
        "events",
        "calendars",
        "atlassian_accounts",
        "atlassian_sites",
        "sync_cursors",
        "sync_outbox",
        "feed_sources",
        "feed_items",
        "feed_item_sources",
        "feed_mutes",
        "feed_readability_cache",
        "summaries",
        "saved_views",
        "ai_usage",
        "audit_log",
        "tasks_fts",
        "feed_items_fts",
        "events_fts",
    ];
    for table in expected_tables {
        let exists: i64 = store_a
            .connection()
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE name = ?1;",
                params![table],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(exists, 1, "expected table `{table}` in sqlite_master");
    }

    // Multi-connection PRAGMA data_version increments on reader when another connection commits.
    let store_b = Store::open(&db_path).unwrap();
    let dv_before = store_b.data_version().unwrap();
    let ws_id = personal_ws_id(&store_a);
    store_a
        .batch(AuditActor::User, base_now(), |tx| {
            TasksRepo::create(tx, NewTask::new("Trigger WAL write", ws_id))
        })
        .unwrap();
    let dv_after = store_b.data_version().unwrap();
    assert_ne!(
        dv_before, dv_after,
        "PRAGMA data_version must change after external commit"
    );
}

#[test]
fn ac1_step_by_step_migration_idempotent_and_preserves_data() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("upgrade.db");
    let mut store = Store::open_unmigrated(&db_path).unwrap();
    assert_eq!(store.user_version().unwrap(), 0);

    let step_migrations = [
        Migration {
            version: 1,
            name: "0001_initial",
            sql: muster_store::MIGRATIONS[0].sql,
        },
        Migration {
            version: 2,
            name: "0002_add_task_note_flag",
            sql: "ALTER TABLE tasks ADD COLUMN test_migration_flag INTEGER NOT NULL DEFAULT 42;",
        },
    ];

    // Step 1: migrate only to v1 and insert data.
    let v = apply_migrations(store.connection_mut(), &step_migrations, Some(1)).unwrap();
    assert_eq!(v, 1);
    assert_eq!(store.user_version().unwrap(), 1);
    store.seed_defaults(base_now()).unwrap();
    let ws_id = personal_ws_id(&store);
    let (task, _) = store
        .batch(AuditActor::User, base_now(), |tx| {
            TasksRepo::create(tx, NewTask::new("Survives migration", ws_id))
        })
        .unwrap();

    // Step 2: migrate from v1 -> v2 and verify existing task is preserved + new column applied.
    let v = apply_migrations(store.connection_mut(), &step_migrations, Some(2)).unwrap();
    assert_eq!(v, 2);
    assert_eq!(store.user_version().unwrap(), 2);
    let loaded = TasksRepo::get(store.connection(), task.id)
        .unwrap()
        .expect("task preserved across v1->v2 upgrade");
    assert_eq!(loaded.title, "Survives migration");
    let flag: i64 = store
        .connection()
        .query_row(
            "SELECT test_migration_flag FROM tasks WHERE id = ?1;",
            params![task.id.to_string()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(flag, 42);

    // Step 3: re-running migrations is idempotent.
    let v = apply_migrations(store.connection_mut(), &step_migrations, None).unwrap();
    assert_eq!(v, 2);

    // Step 4: opening a DB newer than this binary's LATEST_VERSION returns
    // UnsupportedSchemaVersion (version numbers may have gaps, so probe LATEST_VERSION + 1).
    let future = LATEST_VERSION + 1;
    store
        .connection()
        .pragma_update(None, "user_version", future)
        .unwrap();
    let err = store.migrate().unwrap_err();
    assert!(matches!(
        err,
        StoreError::UnsupportedSchemaVersion { current, latest }
            if current == future && latest == LATEST_VERSION
    ));
    store
        .connection()
        .pragma_update(None, "user_version", 2)
        .unwrap();

    // Step 5: a failing migration rolls back cleanly without advancing user_version.
    let failing = [
        step_migrations[0],
        step_migrations[1],
        Migration {
            version: 3,
            name: "0003_broken",
            sql: "CREATE TABLE partial_table (x INTEGER); THIS IS INVALID SQL;",
        },
    ];
    let err = apply_migrations(store.connection_mut(), &failing, None).unwrap_err();
    assert!(matches!(err, StoreError::Migration { version: 3, .. }));
    assert_eq!(store.user_version().unwrap(), 2);
    let partial_exists: i64 = store
        .connection()
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE name = 'partial_table';",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(partial_exists, 0);
}

#[test]
fn ac1_default_personal_workspace_and_8_categories_seed_idempotently() {
    let mut store = Store::open_in_memory().unwrap();

    let workspaces = WorkspacesRepo::list(store.connection()).unwrap();
    assert_eq!(workspaces.len(), 1);
    assert_eq!(workspaces[0].name, "Personal");
    assert_eq!(workspaces[0].slug, "personal");
    assert_eq!(workspaces[0].kind, WorkspaceKind::Personal);

    let categories = CategoriesRepo::list(store.connection()).unwrap();
    let names: Vec<&str> = categories.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(
        names,
        vec![
            "Technical",
            "Research",
            "Reviews",
            "Meetings",
            "Admin",
            "Errand",
            "Health",
            "Finance",
        ]
    );

    // Re-running seed_defaults is completely idempotent.
    let report = store.seed_defaults(base_now()).unwrap();
    assert!(!report.created_personal_workspace);
    assert_eq!(report.inserted_categories, 0);
    assert_eq!(report.personal_workspace_id, workspaces[0].id);
    assert_eq!(WorkspacesRepo::list(store.connection()).unwrap().len(), 1);
    assert_eq!(CategoriesRepo::list(store.connection()).unwrap().len(), 8);
}

/// A seeded category the user deleted or renamed is not seeded again on the next open.
#[test]
fn deleted_or_renamed_seeded_category_stays_gone_after_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("muster.db");
    {
        let mut store = Store::open(&path).unwrap();
        let cats = CategoriesRepo::list(store.connection()).unwrap();
        let finance = cats.iter().find(|c| c.name == "Finance").unwrap().id;
        let mut health = cats.iter().find(|c| c.name == "Health").unwrap().clone();
        health.name = "Wellbeing".to_owned();
        store
            .batch(AuditActor::User, base_now(), |tx| {
                CategoriesRepo::delete(tx, finance)?;
                CategoriesRepo::update(tx, &health)
            })
            .unwrap();
    }
    let mut store = Store::open(&path).unwrap();
    let report = store.seed_defaults(base_now()).unwrap();
    assert_eq!(report.inserted_categories, 0);
    let names: Vec<String> = CategoriesRepo::list(store.connection())
        .unwrap()
        .into_iter()
        .map(|c| c.name)
        .collect();
    assert_eq!(names.len(), 7, "{names:?}");
    assert!(
        !names.iter().any(|n| n == "Finance" || n == "Health"),
        "{names:?}"
    );
    assert!(names.iter().any(|n| n == "Wellbeing"));
}

#[test]
fn ac2_task_mutations_write_audit_logs_and_failed_tx_rolls_back_both() {
    let mut store = Store::open_in_memory().unwrap();
    let ws_id = personal_ws_id(&store);
    let now = base_now();

    // Create task -> writes __create__ audit row in same tx.
    let (task, create_tok) = store
        .batch(AuditActor::User, now, |tx| {
            TasksRepo::create(tx, NewTask::new("Ship SQLite store", ws_id))
        })
        .unwrap();
    let create_logs =
        AuditLogRepo::list_by_batch(store.connection(), create_tok.batch_id()).unwrap();
    assert_eq!(create_logs.len(), 1);
    assert_eq!(create_logs[0].entry.entity_type, "task");
    assert_eq!(create_logs[0].entry.entity_id, task.id.to_string());
    assert_eq!(create_logs[0].entry.field, AUDIT_FIELD_CREATE);
    assert_eq!(create_logs[0].entry.actor, AuditActor::User);

    // Update + status transition -> writes matching per-field audit rows.
    let (updated, update_tok) = store
        .batch(AuditActor::Ai, ts(now.as_second() + 10), |tx| {
            let mut t = TasksRepo::get(tx.tx(), task.id)?.unwrap();
            t.title = "Ship SQLite store v1".to_owned();
            t.priority = Priority::High;
            TasksRepo::update(tx, &t)?;
            TasksRepo::transition_status(tx, task.id, TaskStatus::Done)
        })
        .unwrap();
    assert_eq!(updated.status, TaskStatus::Done);
    assert!(updated.completed_at.is_some());

    let update_logs =
        AuditLogRepo::list_by_batch(store.connection(), update_tok.batch_id()).unwrap();
    let fields: Vec<&str> = update_logs.iter().map(|r| r.entry.field.as_str()).collect();
    assert!(fields.contains(&"title"));
    assert!(fields.contains(&"priority"));
    assert!(fields.contains(&"status"));
    assert!(fields.contains(&"completed_at"));

    // Soft-delete -> writes deleted_at audit row.
    let (_, del_tok) = store
        .batch(AuditActor::User, ts(now.as_second() + 20), |tx| {
            TasksRepo::soft_delete(tx, task.id)
        })
        .unwrap();
    let del_logs = AuditLogRepo::list_by_batch(store.connection(), del_tok.batch_id()).unwrap();
    assert_eq!(del_logs.len(), 1);
    assert_eq!(del_logs[0].entry.field, "deleted_at");

    // Failed transaction MUST roll back BOTH the task write AND the audit_log write.
    let tasks_before = TasksRepo::list(
        store.connection(),
        &TaskFilter {
            include_deleted: true,
            ..Default::default()
        },
    )
    .unwrap()
    .len();
    let audit_before = AuditLogRepo::count(store.connection()).unwrap();

    let err = store
        .batch(AuditActor::User, ts(now.as_second() + 30), |tx| {
            let created = TasksRepo::create(tx, NewTask::new("Must roll back", ws_id))?;
            // Force a domain error inside the same transaction (Done -> InProgress is illegal).
            TasksRepo::transition_status(tx, created.id, TaskStatus::Done)?;
            TasksRepo::transition_status(tx, created.id, TaskStatus::InProgress)?;
            Ok(())
        })
        .unwrap_err();
    assert!(matches!(
        err,
        StoreError::Domain(DomainError::InvalidStatusTransition { .. })
    ));

    let tasks_after = TasksRepo::list(
        store.connection(),
        &TaskFilter {
            include_deleted: true,
            ..Default::default()
        },
    )
    .unwrap()
    .len();
    let audit_after = AuditLogRepo::count(store.connection()).unwrap();
    assert_eq!(
        tasks_after, tasks_before,
        "rolled-back tx must not persist tasks"
    );
    assert_eq!(
        audit_after, audit_before,
        "rolled-back tx must not persist audit_log rows"
    );
}

#[test]
fn ac3_single_and_batch_undo_redo_restores_exact_fields_tags_deps_status_and_soft_delete() {
    let mut store = Store::open_in_memory().unwrap();
    let ws_id = personal_ws_id(&store);
    let now = base_now();

    let ((tag_a, tag_b, dep1, dep2), _) = store
        .batch(AuditActor::User, now, |tx| {
            let ta = TagsRepo::get_or_create(tx, "#backend", Some("blue".to_owned()))?;
            let tb = TagsRepo::get_or_create(tx, "urgent", Some("red".to_owned()))?;
            let d1 = TasksRepo::create(tx, NewTask::new("Prereq 1", ws_id))?;
            let d2 = TasksRepo::create(tx, NewTask::new("Prereq 2", ws_id))?;
            Ok((ta, tb, d1, d2))
        })
        .unwrap();

    // 1. Single create -> undo -> redo
    let (task, create_tok) = store
        .batch(AuditActor::User, ts(now.as_second() + 1), |tx| {
            let mut input = NewTask::new("Original title", ws_id);
            input.tags = vec![tag_a.id];
            input.depends_on = vec![dep1.id];
            TasksRepo::create(tx, input)
        })
        .unwrap();
    store
        .undo(&create_tok, &AuditActor::User, ts(now.as_second() + 2))
        .unwrap();
    assert!(
        TasksRepo::get(store.connection(), task.id)
            .unwrap()
            .is_none()
    );

    store
        .redo(&create_tok, &AuditActor::User, ts(now.as_second() + 3))
        .unwrap();
    let restored = TasksRepo::get(store.connection(), task.id)
        .unwrap()
        .unwrap();
    assert_eq!(restored.display_id, task.display_id);
    assert_eq!(restored.title, "Original title");
    assert_eq!(restored.tags, vec![tag_a.id]);
    assert_eq!(restored.depends_on, vec![dep1.id]);

    // 2. Single multi-field update (title, tags, deps, status) -> undo -> redo
    let (updated, edit_tok) = store
        .batch(AuditActor::User, ts(now.as_second() + 10), |tx| {
            let mut t = TasksRepo::get(tx.tx(), task.id)?.unwrap();
            t.title = "Edited title".to_owned();
            t.priority = Priority::Urgent;
            t.tags = vec![tag_b.id];
            t.depends_on = vec![dep1.id, dep2.id];
            TasksRepo::update(tx, &t)?;
            TasksRepo::transition_status(tx, task.id, TaskStatus::Done)
        })
        .unwrap();
    assert_eq!(updated.status, TaskStatus::Done);
    assert_eq!(updated.tags, vec![tag_b.id]);
    assert_eq!(updated.depends_on.len(), 2);

    store
        .undo(&edit_tok, &AuditActor::User, ts(now.as_second() + 11))
        .unwrap();
    let after_undo = TasksRepo::get(store.connection(), task.id)
        .unwrap()
        .unwrap();
    assert_eq!(after_undo.title, "Original title");
    assert_eq!(after_undo.priority, Priority::None);
    assert_eq!(after_undo.status, TaskStatus::Inbox);
    assert_eq!(after_undo.completed_at, None);
    assert_eq!(after_undo.tags, vec![tag_a.id]);
    assert_eq!(after_undo.depends_on, vec![dep1.id]);

    store
        .redo(&edit_tok, &AuditActor::User, ts(now.as_second() + 12))
        .unwrap();
    let after_redo = TasksRepo::get(store.connection(), task.id)
        .unwrap()
        .unwrap();
    assert_eq!(after_redo.title, "Edited title");
    assert_eq!(after_redo.priority, Priority::Urgent);
    assert_eq!(after_redo.status, TaskStatus::Done);
    assert!(after_redo.completed_at.is_some());
    assert_eq!(after_redo.tags, vec![tag_b.id]);
    let mut expected_deps = vec![dep1.id, dep2.id];
    expected_deps.sort();
    assert_eq!(after_redo.depends_on, expected_deps);

    // 3. Batch mutation: reopen task, change tags/deps, create dependent task B, soft-delete task
    let (task_b, batch_tok) = store
        .batch(AuditActor::User, ts(now.as_second() + 20), |tx| {
            TasksRepo::transition_status(tx, task.id, TaskStatus::Todo)?;
            TasksRepo::set_tags(tx, task.id, vec![tag_a.id, tag_b.id])?;
            let mut input_b = NewTask::new("Batch child task", ws_id);
            input_b.depends_on = vec![task.id];
            let b = TasksRepo::create(tx, input_b)?;
            TasksRepo::soft_delete(tx, task.id)?;
            Ok(b)
        })
        .unwrap();
    assert!(
        TasksRepo::get(store.connection(), task.id)
            .unwrap()
            .unwrap()
            .is_deleted()
    );
    assert!(
        TasksRepo::get(store.connection(), task_b.id)
            .unwrap()
            .is_some()
    );

    // Undo entire batch atomically.
    store
        .undo(&batch_tok, &AuditActor::User, ts(now.as_second() + 21))
        .unwrap();
    assert!(
        TasksRepo::get(store.connection(), task_b.id)
            .unwrap()
            .is_none()
    );
    let task_after_batch_undo = TasksRepo::get(store.connection(), task.id)
        .unwrap()
        .unwrap();
    assert!(!task_after_batch_undo.is_deleted());
    assert_eq!(task_after_batch_undo.status, TaskStatus::Done);
    assert_eq!(task_after_batch_undo.tags, vec![tag_b.id]);

    // Redo entire batch atomically.
    store
        .redo(&batch_tok, &AuditActor::User, ts(now.as_second() + 22))
        .unwrap();
    let task_after_batch_redo = TasksRepo::get(store.connection(), task.id)
        .unwrap()
        .unwrap();
    assert!(task_after_batch_redo.is_deleted());
    assert_eq!(task_after_batch_redo.status, TaskStatus::Todo);
    let task_b_redone = TasksRepo::get(store.connection(), task_b.id)
        .unwrap()
        .unwrap();
    assert_eq!(task_b_redone.depends_on, vec![task.id]);
}

#[test]
fn ac4_fts5_syncs_on_insert_update_delete_for_tasks_events_and_feed_items() {
    let mut store = Store::open_in_memory().unwrap();
    let ws_id = personal_ws_id(&store);
    let now = base_now();

    // Tasks FTS5: insert -> search -> update -> search -> delete -> search
    let (task, _) = store
        .batch(AuditActor::User, now, |tx| {
            let mut input = NewTask::new("Refactor webhook verifier", ws_id);
            input.description = "Add HMAC signature validation for Stripe payloads".to_owned();
            TasksRepo::create(tx, input)
        })
        .unwrap();

    let hits = TasksRepo::search_fts(store.connection(), "HMAC", false).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].id, task.id);

    store
        .batch(AuditActor::User, ts(now.as_second() + 1), |tx| {
            let mut t = TasksRepo::get(tx.tx(), task.id)?.unwrap();
            t.title = "Migrate billing ledger".to_owned();
            t.description = "Idempotent double-entry posting".to_owned();
            TasksRepo::update(tx, &t)
        })
        .unwrap();
    assert!(
        TasksRepo::search_fts(store.connection(), "HMAC", false)
            .unwrap()
            .is_empty()
    );
    let updated_hits = TasksRepo::search_fts(store.connection(), "double", false).unwrap();
    assert_eq!(updated_hits.len(), 1);
    assert_eq!(updated_hits[0].id, task.id);

    store
        .batch(AuditActor::User, ts(now.as_second() + 2), |tx| {
            TasksRepo::hard_delete(tx, task.id)
        })
        .unwrap();
    assert!(
        TasksRepo::search_fts(store.connection(), "double", false)
            .unwrap()
            .is_empty()
    );

    // Events FTS5: insert -> update -> delete
    let event = Event {
        id: EventId::new(),
        workspace_id: ws_id,
        calendar_id: "primary".to_owned(),
        provider_id: "gcal-1".to_owned(),
        etag: None,
        title: "Architecture review".to_owned(),
        start: now,
        end: ts(now.as_second() + 3600),
        all_day: false,
        location: Some("Boardroom Alpha".to_owned()),
        meet_url: None,
        attendees: vec![],
        status: EventStatus::Confirmed,
        transparency: EventTransparency::Opaque,
        blocks_planner: true,
        linked_task_id: None,
        updated_at: now,
        visible: true,
    };
    let (created_ev, _) = store
        .batch(AuditActor::User, now, |tx| EventsRepo::create(tx, &event))
        .unwrap();
    assert_eq!(
        EventsRepo::search_fts(store.connection(), "Boardroom")
            .unwrap()
            .len(),
        1
    );
    store
        .batch(AuditActor::User, ts(now.as_second() + 1), |tx| {
            let mut ev = created_ev.clone();
            ev.location = Some("Zoom Lounge".to_owned());
            EventsRepo::update(tx, &ev)
        })
        .unwrap();
    assert!(
        EventsRepo::search_fts(store.connection(), "Boardroom")
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        EventsRepo::search_fts(store.connection(), "Zoom")
            .unwrap()
            .len(),
        1
    );
    store
        .batch(AuditActor::User, ts(now.as_second() + 2), |tx| {
            EventsRepo::delete(tx, created_ev.id)
        })
        .unwrap();
    assert!(
        EventsRepo::search_fts(store.connection(), "Zoom")
            .unwrap()
            .is_empty()
    );

    // Feed items FTS5 triggers: insert -> update -> delete
    store
        .connection()
        .execute(
            "INSERT INTO feed_sources (id, name, kind, url) VALUES ('src1', 'HN', 'aggregator', 'https://news.ycombinator.com');",
            [],
        )
        .unwrap();
    store
        .connection()
        .execute(
            "INSERT INTO feed_items (id, source_id, canonical_url, title, author, fetched_at, summary)
             VALUES ('fi1', 'src1', 'https://example.com/rust', 'Rust 2024 Edition', 'Alice', '2026-12-01T00:00:00.000000000Z', 'Async closures landed');",
            [],
        )
        .unwrap();
    let count: i64 = store
        .connection()
        .query_row(
            "SELECT COUNT(*) FROM feed_items_fts WHERE feed_items_fts MATCH 'closures';",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count, 1);

    store
        .connection()
        .execute(
            "UPDATE feed_items SET summary = 'Polonius borrow checker update' WHERE id = 'fi1';",
            [],
        )
        .unwrap();
    let old_count: i64 = store
        .connection()
        .query_row(
            "SELECT COUNT(*) FROM feed_items_fts WHERE feed_items_fts MATCH 'closures';",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let new_count: i64 = store
        .connection()
        .query_row(
            "SELECT COUNT(*) FROM feed_items_fts WHERE feed_items_fts MATCH 'Polonius';",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(old_count, 0);
    assert_eq!(new_count, 1);

    store
        .connection()
        .execute("DELETE FROM feed_items WHERE id = 'fi1';", [])
        .unwrap();
    let after_del: i64 = store
        .connection()
        .query_row(
            "SELECT COUNT(*) FROM feed_items_fts WHERE feed_items_fts MATCH 'Polonius';",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(after_del, 0);
}

#[test]
fn ac4_housekeeping_trash_purge_audit_prune_and_urgency_recompute() {
    let mut store = Store::open_in_memory().unwrap();
    let ws_id = personal_ws_id(&store);
    let now = base_now();
    let days_ago = |d: i64| now.checked_sub(SignedDuration::from_hours(d * 24)).unwrap();

    // Seed tasks & dependent rows at old timestamps.
    let ((old_deleted, subtask, recent_deleted, cancelled, linked_ev, urgent_tag), _) = store
        .batch(AuditActor::User, days_ago(95), |tx| {
            let tag = TagsRepo::get_or_create(tx, "urgent", None)?;
            let mut t1_in = NewTask::new("Old trashed task", ws_id);
            t1_in.tags = vec![tag.id];
            let t1 = TasksRepo::create(tx, t1_in)?;

            let mut sub_in = NewTask::new("Subtask of trashed", ws_id);
            sub_in.parent_id = Some(t1.id);
            let sub = TasksRepo::create(tx, sub_in)?;

            // Time entry on trashed task (should cascade-delete on purge).
            let te1 = TimeEntry {
                id: TimeEntryId::new(),
                task_id: t1.id,
                start: days_ago(40),
                end: Some(days_ago(40)),
                source: TimeEntrySource::Focus,
                note: None,
            };
            TimeEntriesRepo::create(tx, &te1)?;

            // Event linked to trashed task (linked_task_id should become NULL, event preserved).
            let ev = Event {
                id: EventId::new(),
                workspace_id: ws_id,
                calendar_id: "primary".to_owned(),
                provider_id: "ev-linked".to_owned(),
                etag: None,
                title: "Work block".to_owned(),
                start: days_ago(40),
                end: days_ago(40),
                all_day: false,
                location: None,
                meet_url: None,
                attendees: vec![],
                status: EventStatus::Confirmed,
                transparency: EventTransparency::Opaque,
                blocks_planner: true,
                linked_task_id: Some(t1.id),
                updated_at: days_ago(40),
                visible: true,
            };
            EventsRepo::create(tx, &ev)?;

            let t2 = TasksRepo::create(tx, NewTask::new("Recently trashed", ws_id))?;

            let mut t3_in = NewTask::new("Cancelled task keeps history", ws_id);
            t3_in.status = TaskStatus::Cancelled;
            let t3 = TasksRepo::create(tx, t3_in)?;
            let te3 = TimeEntry {
                id: TimeEntryId::new(),
                task_id: t3.id,
                start: days_ago(60),
                end: Some(days_ago(60)),
                source: TimeEntrySource::Manual,
                note: Some("preserved history".to_owned()),
            };
            TimeEntriesRepo::create(tx, &te3)?;

            Ok((t1, sub, t2, t3, ev, tag))
        })
        .unwrap();

    // Soft-delete t1 at 31 days ago, t2 at 10 days ago.
    store
        .batch(AuditActor::User, days_ago(31), |tx| {
            TasksRepo::soft_delete(tx, old_deleted.id)
        })
        .unwrap();
    store
        .batch(AuditActor::User, days_ago(10), |tx| {
            TasksRepo::soft_delete(tx, recent_deleted.id)
        })
        .unwrap();

    // Run Trash purge at `now`.
    let purged = store.purge_trash(now).unwrap();
    assert_eq!(
        purged, 1,
        "only the >30d soft-deleted task should be purged"
    );

    assert!(
        TasksRepo::get(store.connection(), old_deleted.id)
            .unwrap()
            .is_none()
    );
    // Its subtask was never in Trash: it stays, as a top-level task.
    let subtask_after = TasksRepo::get(store.connection(), subtask.id)
        .unwrap()
        .unwrap();
    assert_eq!(subtask_after.parent_id, None);
    assert!(
        TimeEntriesRepo::list_by_task(store.connection(), old_deleted.id)
            .unwrap()
            .is_empty()
    );

    // Event still exists with linked_task_id cleared to NULL.
    let ev_after = EventsRepo::get(store.connection(), linked_ev.id)
        .unwrap()
        .unwrap();
    assert_eq!(ev_after.linked_task_id, None);

    // Recent soft-deleted task (<30d) still in Trash.
    assert!(
        TasksRepo::get(store.connection(), recent_deleted.id)
            .unwrap()
            .is_some()
    );

    // Cancelled task and its time entry are completely untouched.
    let cancelled_after = TasksRepo::get(store.connection(), cancelled.id)
        .unwrap()
        .unwrap();
    assert_eq!(cancelled_after.status, TaskStatus::Cancelled);
    assert_eq!(
        TimeEntriesRepo::list_by_task(store.connection(), cancelled.id)
            .unwrap()
            .len(),
        1
    );

    // Run AuditLog prune (>90d rows removed, <=90d rows kept).
    let pruned = store.prune_audit_log(now).unwrap();
    assert!(pruned >= 6, "95-day-old batch audit rows should be pruned");
    let remaining_audits = AuditLogRepo::count(store.connection()).unwrap();
    assert_eq!(
        remaining_audits, 2,
        "31d and 10d soft-delete audit rows should remain"
    );

    // Recompute cached urgency scores.
    let (high_task, _) = store
        .batch(AuditActor::User, now, |tx| {
            let mut input = NewTask::new("Urgent overdue task", ws_id);
            input.status = TaskStatus::Next;
            input.priority = Priority::Urgent;
            input.due_at = Some(days_ago(1));
            input.tags = vec![urgent_tag.id];
            TasksRepo::create(tx, input)
        })
        .unwrap();
    assert_eq!(high_task.urgency, 0.0);

    let mut cfg = UrgencyConfig::default();
    cfg.tag_coefficients.insert("urgent".to_owned(), 5.0);
    let today = Date::constant(2026, 12, 16);
    let updated_count = store.recompute_urgency(now, today, &cfg).unwrap();
    assert!(updated_count >= 1);

    let reloaded = TasksRepo::get(store.connection(), high_task.id)
        .unwrap()
        .unwrap();
    // 6.0 (priority) + 12.0 (overdue) + 4.0 (is_next) + 5.0 (#urgent) = 27.0
    assert!(
        (reloaded.urgency - 27.0).abs() < 1e-9,
        "got {}",
        reloaded.urgency
    );
}

#[test]
fn repositories_crud_workspaces_projects_categories_tags_time_entries_saved_views() {
    let mut store = Store::open_in_memory().unwrap();
    let now = base_now();

    // Workspaces: 2-level nesting allowed, 3rd level rejected.
    let ((company, product), _) = store
        .batch(AuditActor::User, now, |tx| {
            let c = Workspace::new("Acme", "@acme", WorkspaceKind::Company, None, now)?;
            let c = WorkspacesRepo::create(tx, &c)?;
            let p = Workspace::new("API", "@acme/api", WorkspaceKind::Product, Some(c.id), now)?;
            let p = WorkspacesRepo::create(tx, &p)?;
            Ok((c, p))
        })
        .unwrap();
    assert_eq!(
        WorkspacesRepo::list_children(store.connection(), company.id)
            .unwrap()
            .len(),
        1
    );

    let grandchild_err = store
        .batch(AuditActor::User, now, |tx| {
            let g = Workspace::new(
                "Grandchild",
                "@acme/api/sub",
                WorkspaceKind::Product,
                Some(product.id),
                now,
            )?;
            WorkspacesRepo::create(tx, &g)
        })
        .unwrap_err();
    assert!(matches!(
        grandchild_err,
        StoreError::Domain(DomainError::WorkspaceNestingTooDeep { .. })
    ));

    // Projects, Categories, Tags, TimeEntries, SavedViews
    store
        .batch(AuditActor::User, now, |tx| {
            let proj = Project {
                id: ProjectId::new(),
                workspace_id: company.id,
                name: "KYB v2".to_owned(),
                slug: "kyb-v2".to_owned(),
                description: "Onboarding flow".to_owned(),
                color: Some("teal".to_owned()),
                icon: None,
                archived: false,
                position: DEFAULT_STEP,
                created_at: now,
                updated_at: now,
            };
            ProjectsRepo::create(tx, &proj)?;
            assert!(ProjectsRepo::get_by_slug(tx.tx(), company.id, "KYB-V2")?.is_some());

            let cat = Category {
                id: CategoryId::new(),
                name: "Deep Work".to_owned(),
                color: Some("indigo".to_owned()),
                icon: None,
                position: 9000.0,
            };
            CategoriesRepo::create(tx, &cat)?;
            assert!(CategoriesRepo::get_by_name(tx.tx(), "deep work")?.is_some());

            let t1 = TagsRepo::get_or_create(tx, "#Auth/OAuth", None)?;
            let t2 = TagsRepo::get_or_create(tx, "auth/oauth", None)?;
            assert_eq!(t1.id, t2.id);

            let task = TasksRepo::create(tx, NewTask::new("Timed task", company.id))?;
            let running = TimeEntry {
                id: TimeEntryId::new(),
                task_id: task.id,
                start: now,
                end: None,
                source: TimeEntrySource::Timer,
                note: None,
            };
            TimeEntriesRepo::create(tx, &running)?;
            assert!(TimeEntriesRepo::get_running(tx.tx())?.is_some());
            let stopped = TimeEntriesRepo::stop_running(tx)?.unwrap();
            assert_eq!(stopped.end, Some(now));
            assert!(TimeEntriesRepo::get_running(tx.tx())?.is_none());

            let view = SavedView {
                id: SavedViewId::new(),
                name: "Next Urgent".to_owned(),
                query: "status:next priority:>=high".to_owned(),
                layout: ViewLayout::Board,
                group_by: Some("workspace".to_owned()),
                sort_by: Some("urgency".to_owned()),
                pinned_to_home: true,
                position: DEFAULT_STEP,
            };
            SavedViewsRepo::create(tx, &view)?;
            assert!(SavedViewsRepo::get_by_name(tx.tx(), "next urgent")?.is_some());
            Ok(())
        })
        .unwrap();
}

#[test]
fn migration_0013_keeps_ai_usage_rows_and_makes_cost_nullable() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("pre13.db");
    let mut store = Store::open_unmigrated(&path).unwrap();
    store.migrate_to(10).unwrap();
    store
        .connection()
        .execute(
            "INSERT INTO ai_usage (id, provider, model, feature, input_tokens, output_tokens,
                 cost_usd, created_at)
             VALUES ('01AAAAAAAAAAAAAAAAAAAAAAAA', 'anthropic', 'claude-opus-5-5', 'brief',
                 120, 30, 0.25, '2026-12-01T09:00:00.000000000Z');",
            [],
        )
        .unwrap();
    // Before 0013 the column is NOT NULL.
    assert!(
        store
            .connection()
            .execute("UPDATE ai_usage SET cost_usd = NULL;", [])
            .is_err()
    );
    store.migrate().unwrap();
    assert_eq!(store.user_version().unwrap(), LATEST_VERSION);
    let row: (String, i64, i64, Option<f64>, i64, i64) = store
        .connection()
        .query_row(
            "SELECT model, input_tokens, output_tokens, cost_usd, cache_read_tokens,
                    counts_toward_budget
             FROM ai_usage;",
            [],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            },
        )
        .unwrap();
    assert_eq!(
        row,
        ("claude-opus-5-5".to_owned(), 120, 30, Some(0.25), 0, 1)
    );
    store
        .connection()
        .execute("UPDATE ai_usage SET cost_usd = NULL;", [])
        .unwrap();
    assert!(
        store
            .connection()
            .execute("UPDATE ai_usage SET cost_usd = -0.5;", [])
            .is_err()
    );
    let indexes: i64 = store
        .connection()
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index'
             AND name IN ('idx_ai_usage_created_at', 'idx_ai_usage_provider_created');",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(indexes, 2);
}

#[test]
fn b8_global_search_handles_null_feed_summary_and_task_description() {
    let mut store = Store::open_in_memory().unwrap();
    let ws_id = personal_ws_id(&store);
    let now = base_now();

    // Seed a matching task (description is empty/NULL-safe).
    let (task, _) = store
        .batch(AuditActor::User, now, |tx| {
            TasksRepo::create(tx, NewTask::new("Nebula task", ws_id))
        })
        .unwrap();

    // Seed a feed source and a feed item whose summary is NULL.
    let conn = store.connection();
    conn.execute(
        "INSERT INTO feed_sources (id, name, kind, url)
         VALUES ('01JSRC00000000000000000099', 'NullSummaryFeed', 'rss', 'https://example.invalid/null');",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO feed_items (id, source_id, canonical_url, title, fetched_at, summary, is_muted)
         VALUES ('01JFEED0000000000000000099', '01JSRC00000000000000000099',
                 'https://example.invalid/nebula', 'Nebula feed item',
                 '2026-12-16T09:00:00.000000000Z', NULL, 0);",
        [],
    )
    .unwrap();

    let hits = global_search(conn, "nebula", 10).unwrap();
    assert!(
        hits.iter()
            .any(|h| h.kind == SearchKind::Task && h.id == task.id.to_string()),
        "expected matching task in global_search results: {hits:?}"
    );
    assert!(
        hits.iter()
            .any(|h| h.kind == SearchKind::FeedItem && h.title == "Nebula feed item"),
        "expected matching feed item with NULL summary in global_search results: {hits:?}"
    );
}
