//! Ticket 07 store tests: query -> SQL compiler (bound parameters only, injection-safe), FTS5
//! text + global search, the 11 seeded smart lists, SavedView persistence, and a differential
//! property test proving SQL results == `muster_core::Query::matches` (SPEC §6.5, §11 #9).

use std::collections::BTreeSet;

use jiff::civil::{Date, date};
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use muster_core::{
    AuditActor, BUILTIN_SMART_LISTS, CategoryId, DEFAULT_STEP, Energy, EvalContext, ExternalRef,
    Priority, Project, ProjectId, SavedView, SavedViewId, SortKey, Tag, TagId, Task, TaskStatus,
    ViewLayout, Workspace, WorkspaceId, WorkspaceKind, parse_query,
};
use muster_store::migrations::{Migration, apply_migrations};
use muster_store::{
    CategoriesRepo, LATEST_VERSION, NewTask, ProjectsRepo, QueryClock, QueryOptions,
    SavedViewsRepo, SearchKind, Store, TagsRepo, TaskFilter, TasksRepo, WorkspacesRepo,
    compile_task_query, fts5_all_terms, fts5_phrase, global_search, query_tasks,
};
use proptest::prelude::*;
use rusqlite::params;
use tempfile::tempdir;

const TODAY: Date = date(2026, 12, 16);

fn now() -> Timestamp {
    "2026-12-16T12:00:00Z".parse().unwrap()
}

fn clock() -> QueryClock {
    QueryClock {
        now: now(),
        today: TODAY,
        tz: TimeZone::UTC,
    }
}

fn days(n: i64) -> Timestamp {
    now()
        .checked_add(SignedDuration::from_hours(24 * n))
        .unwrap()
}

/// Seeded store with workspaces (personal, acme + child acme/api), one project, two categories,
/// and tags (`review`, `area`, `area/sub`, `odd%_tag`).
struct Fx {
    store: Store,
    personal: WorkspaceId,
    acme: WorkspaceId,
    api: WorkspaceId,
    project: ProjectId,
    tech: CategoryId,
    tags: Vec<Tag>,
}

impl Fx {
    fn new() -> Self {
        let mut store = Store::open_in_memory().unwrap();
        let personal = WorkspacesRepo::get_by_slug(store.connection(), "personal")
            .unwrap()
            .unwrap()
            .id;
        let ((acme, api, project, tech, tags), _) = store
            .batch(AuditActor::User, now(), |b| {
                let acme = WorkspacesRepo::create(
                    b,
                    &Workspace::new("Acme Corp", "acme", WorkspaceKind::Company, None, now())?,
                )?;
                let api = WorkspacesRepo::create(
                    b,
                    &Workspace::new(
                        "Api Service",
                        "acme/api",
                        WorkspaceKind::Product,
                        Some(acme.id),
                        now(),
                    )?,
                )?;
                let project = ProjectsRepo::create(
                    b,
                    &Project {
                        id: ProjectId::new(),
                        workspace_id: acme.id,
                        name: "Payments V2".to_owned(),
                        slug: "payments".to_owned(),
                        description: String::new(),
                        color: None,
                        icon: None,
                        archived: false,
                        position: DEFAULT_STEP,
                        created_at: now(),
                        updated_at: now(),
                    },
                )?;
                let tech = CategoriesRepo::get_by_name(b.tx(), "Technical")?.unwrap();
                let mut tags = Vec::new();
                for name in ["review", "area", "area/sub", "odd%_tag"] {
                    tags.push(TagsRepo::get_or_create(b, name, None)?);
                }
                Ok((acme.id, api.id, project.id, tech.id, tags))
            })
            .unwrap();
        Self {
            store,
            personal,
            acme,
            api,
            project,
            tech,
            tags,
        }
    }

    fn tag(&self, name: &str) -> TagId {
        self.tags.iter().find(|t| t.name == name).unwrap().id
    }

    fn add(&mut self, title: &str, f: impl FnOnce(&mut NewTask)) -> Task {
        let mut input = NewTask::new(title, self.personal);
        input.status = TaskStatus::Todo;
        f(&mut input);
        let created_at = days(-10);
        let (task, _) = self
            .store
            .batch(AuditActor::User, created_at, |b| {
                TasksRepo::create(b, input)
            })
            .unwrap();
        task
    }

    fn set_sql(&self, task: &Task, column: &str, value: &str) {
        let sql = format!("UPDATE tasks SET {column} = ?1 WHERE id = ?2;");
        self.store
            .connection()
            .execute(&sql, params![value, task.id.to_string()])
            .unwrap();
    }

    /// Raw operator semantics: every non-deleted row, snoozed ones included,
    /// so results compare 1:1 with the in-memory evaluator over all tasks.
    fn ids(&self, query: &str) -> Vec<u64> {
        self.ids_with(
            query,
            QueryOptions {
                include_deferred: true,
                ..QueryOptions::default()
            },
        )
    }

    /// Active-view semantics (`QueryOptions::default()`): snoozed rows hidden.
    fn view_ids(&self, query: &str) -> Vec<u64> {
        self.ids_with(query, QueryOptions::default())
    }

    fn ids_with(&self, query: &str, options: QueryOptions) -> Vec<u64> {
        self.ids_at(query, options, &clock())
    }

    fn ids_at(&self, query: &str, options: QueryOptions, clock: &QueryClock) -> Vec<u64> {
        let parsed = parse_query(query).unwrap_or_else(|e| panic!("`{query}`: {e}"));
        query_tasks(self.store.connection(), &parsed, clock, options)
            .unwrap_or_else(|e| panic!("`{query}` failed in SQL: {e}"))
            .into_iter()
            .map(|t| t.display_id.get())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    fn eval_ctx(&self) -> (Vec<Task>, EvalContext) {
        self.eval_ctx_at(&clock())
    }

    fn eval_ctx_at(&self, clock: &QueryClock) -> (Vec<Task>, EvalContext) {
        let conn = self.store.connection();
        let tasks = TasksRepo::list(conn, &TaskFilter::default()).unwrap();
        let ctx = EvalContext::new(
            clock.now,
            clock.today,
            clock.tz.clone(),
            &WorkspacesRepo::list(conn).unwrap(),
            &ProjectsRepo::list_all(conn, true).unwrap(),
            &CategoriesRepo::list(conn).unwrap(),
            &TagsRepo::list(conn).unwrap(),
            &tasks,
        );
        (tasks, ctx)
    }

    fn mem_ids(&self, query: &str) -> Vec<u64> {
        self.mem_ids_where(query, |_| true)
    }

    /// What the TUI shows: `Model::visible_tasks` drops snoozed tasks
    /// (`is_deferred_at(now)`) before the query evaluator runs.
    fn mem_view_ids(&self, query: &str) -> Vec<u64> {
        self.mem_ids_where(query, |t| !t.is_deferred_at(now()))
    }

    fn mem_ids_where(&self, query: &str, keep: impl Fn(&Task) -> bool) -> Vec<u64> {
        self.mem_ids_where_at(query, keep, &clock())
    }

    fn mem_ids_at(&self, query: &str, clock: &QueryClock) -> Vec<u64> {
        self.mem_ids_where_at(query, |_| true, clock)
    }

    fn mem_ids_where_at(
        &self,
        query: &str,
        keep: impl Fn(&Task) -> bool,
        clock: &QueryClock,
    ) -> Vec<u64> {
        let parsed = parse_query(query).unwrap();
        let (tasks, ctx) = self.eval_ctx_at(clock);
        tasks
            .iter()
            .filter(|t| keep(t) && parsed.matches(t, &ctx))
            .map(|t| t.display_id.get())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    fn task_count(&self) -> i64 {
        self.store
            .connection()
            .query_row("SELECT COUNT(*) FROM tasks;", [], |r| r.get(0))
            .unwrap()
    }
}

fn ext(provider: &str, assigned: bool) -> ExternalRef {
    ExternalRef {
        provider: provider.to_owned(),
        account_id: None,
        id: "org/repo#7".to_owned(),
        url: Some("https://example.invalid/item/7".to_owned()),
        synced_at: None,
        remote_status: None,
        remote_mapped: None,
        assigned_to_me: assigned,
    }
}

/// A broad fixture of tasks exercising every predicate dimension.
fn rich_fixture() -> Fx {
    let mut fx = Fx::new();
    let (acme, api, project, tech) = (fx.acme, fx.api, fx.project, fx.tech);
    let (review, area_sub, odd) = (fx.tag("review"), fx.tag("area/sub"), fx.tag("odd%_tag"));

    let t1 = fx.add("Fix webhook retry backoff", |t| {
        t.workspace_id = api;
        t.project_id = Some(project);
        t.category_id = Some(tech);
        t.tags = vec![review, area_sub];
        t.priority = Priority::High;
        t.due_at = Some("2026-12-16T17:00:00Z".parse().unwrap());
        t.estimate_min = Some(10);
        t.energy = Some(Energy::Low);
        t.external_ref = Some(ext("GitHub", true));
    });
    let _t2 = fx.add("Write quarterly plan", |t| {
        t.status = TaskStatus::Waiting;
        t.due_at = Some(days(-6));
        t.description = "Draft for the webhooks team; the lead's note: \"ship it\"".to_owned();
        t.depends_on = vec![t1.id];
        t.parent_id = Some(t1.id);
    });
    let t3 = fx.add("Renew passport", |t| {
        t.status = TaskStatus::Done;
        t.scheduled_for = Some(TODAY);
    });
    fx.set_sql(&t3, "completed_at", "2026-12-14T10:00:00.000000000Z");
    let _t4 = fx.add("Learn piano", |t| {
        t.status = TaskStatus::Someday;
        t.workspace_id = acme;
        t.tags = vec![odd];
        t.estimate_min = Some(120);
        t.energy = Some(Energy::High);
    });
    let _t5 = fx.add("Inbox capture", |t| {
        t.status = TaskStatus::Inbox;
        t.scheduled_for = Some(date(2026, 12, 18));
        t.defer_until = Some(days(3));
        t.external_ref = Some(ext("jira", false));
    });
    let t6 = fx.add("Old shipped thing", |t| {
        t.status = TaskStatus::Done;
    });
    fx.set_sql(&t6, "completed_at", "2026-11-01T10:00:00.000000000Z");
    let t7 = fx.add("Deleted task with webhook", |_| {});
    fx.set_sql(&t7, "deleted_at", "2026-12-15T10:00:00.000000000Z");
    let _t8 = fx.add("Next action review", |t| {
        t.status = TaskStatus::Next;
        t.priority = Priority::Urgent;
        t.due_at = Some(days(2));
        t.estimate_min = Some(45);
    });
    fx
}

/// Ticket 28 P-102: Jira issues are stored under the `atlassian` provider id, so `ext:jira`
/// and `ext:atlassian` must match them (and each other), in SQL and in memory alike.
#[test]
fn p102_ext_jira_matches_atlassian_linked_tasks() {
    let mut fx = rich_fixture();
    let _t9 = fx.add("Jira-linked story", |t| {
        t.external_ref = Some(ext("atlassian", true));
    });
    for (query, expected) in [
        ("ext:jira", vec![5, 9]),
        ("ext:JIRA", vec![5, 9]),
        ("ext:atlassian", vec![5, 9]),
        ("ext:github", vec![1]),
        ("-ext:jira", vec![1, 2, 3, 4, 6, 8]),
    ] {
        assert_eq!(fx.ids(query), expected, "{query}");
    }
}

// ---------------------------------------------------------------------------
// AC2: migrations & seeded smart lists
// ---------------------------------------------------------------------------

#[test]
fn seeded_smart_lists_match_core_definitions_exactly() {
    let store = Store::open_in_memory().unwrap();
    assert_eq!(store.user_version().unwrap(), LATEST_VERSION);
    // v2 seeds the smart lists; later tickets' migrations (v3, v4, ...) may follow it.
    // LATEST_VERSION is the highest registered version, so it is >= 2.
    assert_eq!(
        muster_store::MIGRATIONS.iter().map(|m| m.version).max(),
        Some(LATEST_VERSION)
    );
    assert!(muster_store::MIGRATIONS.iter().any(|m| m.version == 2));
    let views = SavedViewsRepo::list(store.connection()).unwrap();
    assert_eq!(views.len(), 11);
    for (view, def) in views.iter().zip(BUILTIN_SMART_LISTS.iter()) {
        assert_eq!(view.id.to_string(), def.id);
        assert_eq!(view.name, def.name);
        assert_eq!(view.query, def.query);
        assert_eq!(view.layout, def.layout);
        assert_eq!(SortKey::from_stored(view.sort_by.as_deref()), def.sort);
        parse_query(&view.query).unwrap();
    }
}

#[test]
fn smart_list_migration_upgrades_v1_db_and_keeps_user_view_with_same_name() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("v1.db");
    let mut store = Store::open_unmigrated(&path).unwrap();
    store.migrate_to(1).unwrap();
    store.seed_defaults(now()).unwrap();
    let mine = SavedView {
        id: SavedViewId::new(),
        name: "Today".to_owned(),
        query: "#mine".to_owned(),
        layout: ViewLayout::Board,
        group_by: None,
        sort_by: None,
        pinned_to_home: true,
        position: 1000.0,
    };
    store
        .batch(AuditActor::User, now(), |b| {
            SavedViewsRepo::create(b, &mine)
        })
        .unwrap();
    drop(store);

    let store = Store::open(&path).unwrap();
    assert_eq!(store.user_version().unwrap(), LATEST_VERSION);
    let views = SavedViewsRepo::list(store.connection()).unwrap();
    assert_eq!(views.len(), 11, "10 seeded + the user's own `Today`");
    let today = SavedViewsRepo::get_by_name(store.connection(), "today")
        .unwrap()
        .unwrap();
    assert_eq!(today.id, mine.id, "user view preserved, built-in skipped");
    // Re-opening is idempotent.
    drop(store);
    let store = Store::open(&path).unwrap();
    assert_eq!(SavedViewsRepo::list(store.connection()).unwrap().len(), 11);
}

#[test]
fn migration_runner_tolerates_version_gaps_from_parallel_branches() {
    let mut store = Store::open_in_memory_unmigrated().unwrap();
    let gapped = [
        muster_store::MIGRATIONS[0],
        muster_store::MIGRATIONS[1],
        Migration {
            version: 4,
            name: "0004_other_branch",
            sql: "CREATE TABLE gap_probe (id INTEGER PRIMARY KEY);",
        },
    ];
    let v = apply_migrations(store.connection_mut(), &gapped, None).unwrap();
    assert_eq!(v, 4);
    assert_eq!(store.user_version().unwrap(), 4);
}

#[test]
fn smart_lists_return_correct_rows_via_sql() {
    let fx = rich_fixture();
    let list = |name: &str| {
        let def = BUILTIN_SMART_LISTS.iter().find(|d| d.name == name).unwrap();
        let sql = fx.view_ids(def.query);
        assert_eq!(sql, fx.mem_view_ids(def.query), "SQL vs TUI for {name}");
        sql
    };
    assert_eq!(list("Next up"), vec![1, 8]);
    assert_eq!(list("Today"), vec![1]);
    assert_eq!(list("Overdue"), vec![2]);
    // t5 is snoozed (defer_until = +3d): hidden from active views (SPEC §5.2).
    assert_eq!(list("This week"), vec![1, 2, 8]);
    assert_eq!(list("Waiting"), vec![2]);
    assert_eq!(list("Someday"), vec![4]);
    assert_eq!(list("No due date"), Vec::<u64>::new());
    assert_eq!(list("Quick wins"), vec![1]);
    assert_eq!(list("Low energy"), vec![1]);
    assert_eq!(list("Assigned to me (external)"), vec![1]);
    assert_eq!(list("Recently completed"), vec![3]);
}

#[test]
fn smart_lists_hide_snoozed_tasks_until_defer_until_passes() {
    let fx = rich_fixture();
    // t5 "Inbox capture" is snoozed for 3 days; t5 matches the raw queries.
    assert!(fx.ids("due:none status:open").contains(&5));
    for def in BUILTIN_SMART_LISTS {
        let rows = fx.view_ids(def.query);
        assert!(!rows.contains(&5), "snoozed task leaked into {}", def.name);
        assert_eq!(
            rows,
            fx.mem_view_ids(def.query),
            "SQL vs TUI for {}",
            def.name
        );
    }
    // Explicit opt-in still reaches snoozed rows (e.g. a "Snoozed" listing).
    assert_eq!(
        fx.ids_with(
            "is:deferred",
            QueryOptions {
                include_deferred: true,
                ..QueryOptions::default()
            }
        ),
        vec![5]
    );
    assert_eq!(fx.view_ids("is:deferred"), Vec::<u64>::new());

    // Once the snooze has expired the task is back in its active lists.
    let past = "2026-12-01T00:00:00.000000000Z";
    fx.store
        .connection()
        .execute(
            "UPDATE tasks SET defer_until = ?1 WHERE short_id = 5;",
            params![past],
        )
        .unwrap();
    let def = |name: &str| BUILTIN_SMART_LISTS.iter().find(|d| d.name == name).unwrap();
    assert_eq!(fx.view_ids(def("No due date").query), vec![5]);
    assert_eq!(fx.view_ids(def("This week").query), vec![1, 2, 5, 8]);
    assert_eq!(
        fx.view_ids(def("This week").query),
        fx.mem_view_ids(def("This week").query)
    );
}

#[test]
fn query_operators_return_correct_rows_via_sql_and_memory() {
    let fx = rich_fixture();
    for (query, expected) in [
        ("@acme", vec![1, 4]),
        ("@acme/api", vec![1]),
        ("@ACME", vec![1, 4]),
        ("@\"Acme Corp\"", vec![1, 4]),
        ("+payments", vec![1]),
        ("+\"payments v2\"", vec![1]),
        ("proj:none", vec![2, 3, 4, 5, 6, 8]),
        ("#area", vec![1]),
        ("#area/sub", vec![1]),
        ("#are", vec![]),
        ("tag:\"odd%_tag\"", vec![4]),
        ("tag:none", vec![2, 3, 5, 6, 8]),
        ("^technical", vec![1]),
        ("cat:none", vec![2, 3, 4, 5, 6, 8]),
        ("priority:>=high", vec![1, 8]),
        ("priority:<=none", vec![2, 3, 4, 5, 6]),
        ("due:today", vec![1]),
        ("due:<today", vec![2]),
        ("due:<=eow", vec![1, 2, 8]),
        ("due:>eow", vec![]),
        ("due:none", vec![3, 4, 5, 6]),
        ("-due:<today", vec![1, 3, 4, 5, 6, 8]),
        ("sched:today", vec![3]),
        ("sched:>=tomorrow", vec![5]),
        ("est:<30m", vec![1]),
        ("est:>=45", vec![4, 8]),
        ("est:none", vec![2, 3, 5, 6]),
        ("energy:low", vec![1]),
        ("ext:github", vec![1]),
        ("ext:any", vec![1, 5]),
        ("ext:none", vec![2, 3, 4, 6, 8]),
        ("is:assigned", vec![1]),
        ("is:blocked", vec![2]),
        ("is:overdue", vec![2]),
        ("is:subtask", vec![2]),
        ("is:deferred", vec![5]),
        ("is:external", vec![1, 5]),
        ("status:open", vec![1, 2, 4, 5, 8]),
        ("status:closed", vec![3, 6]),
        ("completed:>=-7d", vec![3]),
        ("created:<today", vec![1, 2, 3, 4, 5, 6, 8]),
        ("text:\"webhook\"", vec![1, 2]),
        ("\"webhook retry\"", vec![1]),
        ("webhook -#review", vec![2]),
        ("priority:>=high and (due:today or sched:today)", vec![1]),
        (
            "(status:waiting or status:done) -completed:<-7d",
            vec![2, 3],
        ),
        ("", vec![1, 2, 3, 4, 5, 6, 8]),
    ] {
        assert_eq!(fx.ids(query), expected, "SQL `{query}`");
        assert_eq!(fx.mem_ids(query), expected, "memory `{query}`");
    }
}

// ---------------------------------------------------------------------------
// AC2: injection safety
// ---------------------------------------------------------------------------

#[test]
fn compiled_sql_binds_every_user_value_and_resists_injection() {
    let fx = rich_fixture();
    let before = fx.task_count();
    let payloads = [
        "x' OR '1'='1",
        "\"; DROP TABLE tasks; --",
        "'); DELETE FROM tasks; --",
        "%",
        "_",
        "a\\b",
        "NEAR(webhook retry)",
        "webhook OR passport",
        "* AND title:x",
        "\"unbalanced",
        "col:val ^ -x",
    ];
    for payload in payloads {
        let escaped = payload.replace('\\', "\\\\").replace('"', "\\\"");
        for template in [
            "ws:\"{}\"",
            "proj:\"{}\"",
            "tag:\"{}\"",
            "cat:\"{}\"",
            "ext:\"{}\"",
            "text:\"{}\"",
            "\"{}\"",
        ] {
            let query = template.replace("{}", &escaped);
            let Ok(parsed) = parse_query(&query) else {
                // Payloads without any letters/digits are rejected for text: — still safe.
                continue;
            };
            let compiled = compile_task_query(&parsed, &clock());
            // The SQL text never contains the raw payload; it only references parameters.
            assert!(
                payload.len() < 4 || !compiled.where_sql.contains(payload),
                "payload leaked into SQL for `{query}`: {}",
                compiled.where_sql
            );
            assert!(!compiled.params.is_empty(), "`{query}` should bind params");
            let sql_rows = fx.ids(&query);
            assert_eq!(sql_rows, fx.mem_ids(&query), "differential `{query}`");
            if !template.starts_with("text") && !template.starts_with('"') {
                assert!(sql_rows.is_empty(), "`{query}` matched {sql_rows:?}");
            }
        }
    }
    // FTS operator words are plain words: `webhook OR passport` is a phrase that matches nothing.
    assert!(fx.ids("text:\"webhook OR passport\"").is_empty());
    // `%` / `_` are literal in tag prefix matching (LIKE wildcards escaped).
    assert_eq!(fx.ids("tag:\"odd%_tag\""), vec![4]);
    assert!(fx.ids("tag:\"odd__tag\"").is_empty());
    assert_eq!(fx.task_count(), before, "no statement altered the table");
    // Schema intact.
    let tables: i64 = fx
        .store
        .connection()
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'tasks';",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(tables, 1);
}

#[test]
fn fts_query_builders_quote_tokens() {
    assert_eq!(
        fts5_phrase("webhook retry").as_deref(),
        Some("\"webhook retry\"*")
    );
    assert_eq!(
        fts5_all_terms("NEAR(a b) OR *").as_deref(),
        Some("\"near\"* \"a\"* \"b\"* \"or\"*")
    );
    assert_eq!(fts5_phrase("!!! *** \"\""), None);
    assert_eq!(fts5_all_terms("   "), None);
}

// ---------------------------------------------------------------------------
// AC2: global FTS5 search (tasks, feed items, events)
// ---------------------------------------------------------------------------

#[test]
fn global_search_spans_tasks_events_and_feed_items() {
    let fx = rich_fixture();
    let conn = fx.store.connection();
    conn.execute(
        "INSERT INTO events (id, workspace_id, calendar_id, provider_id, title, start_at, end_at,
                             location, updated_at)
         VALUES ('01JEVENT000000000000000001', ?1, 'local', 'evt-1', 'Webhook design review',
                 '2026-12-17T10:00:00.000000000Z', '2026-12-17T11:00:00.000000000Z',
                 'Room 4', '2026-12-16T10:00:00.000000000Z');",
        params![fx.personal.to_string()],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO feed_sources (id, name, kind, url) VALUES
            ('01JSRC00000000000000000001', 'Example feed', 'rss', 'https://example.invalid/feed');",
        [],
    )
    .unwrap();
    for (id, title, muted, url) in [
        (
            "01JFEED0000000000000000001",
            "Webhooks at scale",
            0,
            "https://example.invalid/a",
        ),
        (
            "01JFEED0000000000000000002",
            "Muted webhook rant",
            1,
            "https://example.invalid/b",
        ),
    ] {
        conn.execute(
            "INSERT INTO feed_items (id, source_id, canonical_url, title, fetched_at, summary, is_muted)
             VALUES (?1, '01JSRC00000000000000000001', ?2, ?3, '2026-12-16T09:00:00.000000000Z',
                     'Retry strategies for webhook delivery', ?4);",
            params![id, url, title, muted],
        )
        .unwrap();
    }

    let hits = global_search(conn, "webho", 10).unwrap();
    let kinds: Vec<(SearchKind, &str)> = hits.iter().map(|h| (h.kind, h.title.as_str())).collect();
    assert!(kinds.contains(&(SearchKind::Task, "#1 Fix webhook retry backoff")));
    assert!(kinds.contains(&(SearchKind::Task, "#2 Write quarterly plan")));
    assert!(kinds.contains(&(SearchKind::Event, "Webhook design review")));
    assert!(kinds.contains(&(SearchKind::FeedItem, "Webhooks at scale")));
    assert!(
        !hits.iter().any(|h| h.title.contains("Deleted")),
        "soft-deleted tasks excluded"
    );
    assert!(
        !hits.iter().any(|h| h.title.contains("Muted")),
        "muted feed items excluded"
    );
    let event = hits.iter().find(|h| h.kind == SearchKind::Event).unwrap();
    assert_eq!(event.detail, "2026-12-17 - Room 4");

    // Multi-term AND semantics, prefix on each term.
    let hits = global_search(conn, "fix retr", 10).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].kind, SearchKind::Task);

    // Hostile input never errors.
    for nasty in [
        "\"",
        "NEAR(",
        "a OR",
        "*",
        "'); DROP TABLE tasks; --",
        "title:x",
        "",
    ] {
        global_search(conn, nasty, 10).unwrap();
    }
    assert!(global_search(conn, "zzzz-nothing", 10).unwrap().is_empty());
}

// ---------------------------------------------------------------------------
// AC2: custom SavedView create / edit / persist
// ---------------------------------------------------------------------------

#[test]
fn custom_saved_view_create_edit_persist_and_undo() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("views.db");
    let view_id;
    let edit_token;
    {
        let mut store = Store::open(&path).unwrap();
        let view = SavedView {
            id: SavedViewId::new(),
            name: "Payments board".to_owned(),
            query: "+payments status:open".to_owned(),
            layout: ViewLayout::Board,
            group_by: None,
            sort_by: Some("urgency".to_owned()),
            pinned_to_home: false,
            position: 2000.0,
        };
        view_id = view.id;
        store
            .batch(AuditActor::User, now(), |b| {
                SavedViewsRepo::create(b, &view)
            })
            .unwrap();
        let mut edited = view.clone();
        edited.query = "+payments (status:next or status:in_progress)".to_owned();
        edited.layout = ViewLayout::Tree;
        let (_, token) = store
            .batch(AuditActor::User, now(), |b| {
                SavedViewsRepo::update(b, &edited)
            })
            .unwrap();
        edit_token = token;
    }
    // Persisted across reopen.
    let mut store = Store::open(&path).unwrap();
    let loaded = SavedViewsRepo::get(store.connection(), view_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        loaded.query,
        "+payments (status:next or status:in_progress)"
    );
    assert_eq!(loaded.layout, ViewLayout::Tree);
    parse_query(&loaded.query).unwrap();
    assert_eq!(SavedViewsRepo::list(store.connection()).unwrap().len(), 12);

    // Edits are undoable through the AuditLog.
    store.undo(&edit_token, &AuditActor::User, now()).unwrap();
    let reverted = SavedViewsRepo::get(store.connection(), view_id)
        .unwrap()
        .unwrap();
    assert_eq!(reverted.query, "+payments status:open");
    assert_eq!(reverted.layout, ViewLayout::Board);
}

#[test]
fn query_tasks_sorts_by_view_sort_key() {
    let fx = rich_fixture();
    let conn = fx.store.connection();
    let q = parse_query("status:open").unwrap();
    let by = |sort| -> Vec<u64> {
        query_tasks(
            conn,
            &q,
            &clock(),
            QueryOptions {
                sort,
                ..QueryOptions::default()
            },
        )
        .unwrap()
        .into_iter()
        .map(|t| t.display_id.get())
        .collect()
    };
    // Snoozed t5 is hidden by the default options.
    assert_eq!(by(SortKey::Due), vec![2, 1, 8, 4]);
    assert_eq!(by(SortKey::Priority)[..2], [8, 1]);
    let limited = query_tasks(
        conn,
        &q,
        &clock(),
        QueryOptions {
            limit: Some(2),
            ..QueryOptions::default()
        },
    )
    .unwrap();
    assert_eq!(limited.len(), 2);
}

// ---------------------------------------------------------------------------
// Differential property test: SQL == in-memory evaluator
// ---------------------------------------------------------------------------

/// Ticket 28 P-06: the in-memory evaluator (TUI `/` filter) folds diacritics like FTS5
/// `unicode61`, so `text:cafe` and `text:café` select the same rows in both paths.
#[test]
fn p06_text_filter_folds_diacritics_like_fts5() {
    let mut fx = Fx::new();
    fx.add("café menu", |_| {});
    fx.add("Cafe hours", |_| {});
    fx.add("Crème brûlée recipe", |_| {});
    fx.add("Coffee beans", |_| {});
    for (query, want) in [
        ("text:cafe", vec![1, 2]),
        ("text:café", vec![1, 2]),
        ("text:CAFÉ", vec![1, 2]),
        ("\"cafe menu\"", vec![1]),
        ("text:\"creme brulee\"", vec![3]),
        ("text:brûl", vec![3]),
    ] {
        assert_eq!(fx.ids(query), want, "SQL `{query}`");
        assert_eq!(fx.mem_ids(query), want, "in-memory `{query}`");
    }
}

/// Ticket 28 P-06 (review-2 R2-1): non-Latin exact-text queries find their task in SQL (FTS5) and
/// in memory alike; only Latin letters with one diacritic fold, as in `unicode61`.
#[test]
fn p06_non_latin_text_matches_the_same_in_sql_and_memory() {
    let mut fx = Fx::new();
    fx.add("Купить йогурт", |_| {}); // 1
    fx.add("Купить иогурт", |_| {}); // 2
    fx.add("Μάθημα Ελληνικά", |_| {}); // 3
    fx.add("がっこう に いく", |_| {}); // 4
    fx.add("かっこう の え", |_| {}); // 5
    fx.add("회의록 정리", |_| {}); // 6
    fx.add("हिन्दी पाठ", |_| {}); // 7
    fx.add("Học tiếng Việt", |_| {}); // 8
    fx.add("café menu", |_| {}); // 9
    fx.add("Cafe hours", |_| {}); // 10
    fx.add("Re\u{301}sume\u{301} draft", |_| {}); // 11, stored decomposed (NFD)
    for (query, want) in [
        ("text:йогурт", vec![1]),
        ("text:иогурт", vec![2]),
        ("text:Купить", vec![1, 2]),
        ("text:ελληνικά", vec![3]),
        ("text:ΕΛΛΗΝΙΚΆ", vec![3]),
        ("text:μάθημα", vec![3]),
        ("text:がっこう", vec![4]),
        ("text:かっこう", vec![5]),
        ("text:회의록", vec![6]),
        ("text:\"회의록 정리\"", vec![6]),
        ("text:हिन्दी", vec![7]),
        ("text:\"tiếng việt\"", vec![8]),
        ("text:hoc", vec![8]),
        ("text:tieng", vec![]),
        ("text:cafe", vec![9, 10]),
        ("text:café", vec![9, 10]),
        ("text:résumé", vec![11]),
        ("text:resume", vec![11]),
        ("text:re\u{301}sume\u{301}", vec![11]),
    ] {
        assert_eq!(fx.ids(query), want, "SQL `{query}`");
        assert_eq!(fx.mem_ids(query), want, "in-memory `{query}`");
    }
}

/// Ticket 28 P-117 (characterisation of the documented difference in docs/queries.md): Latin
/// Extended-D capitals added after Unicode 6.1 (U+A796–U+A7F5, e.g. `Ꞗ`) are case-folded by the
/// `/` filter but not by FTS5 `unicode61`. The query is lower-cased before it reaches FTS5, so a
/// lower-case title matches either spelling in both paths; a title stored with the capital is
/// found only by the `/` filter.
#[test]
fn p117_post_unicode_6_1_latin_capitals_fold_only_in_memory() {
    let mut fx = Fx::new();
    fx.add("q\u{A797}q", |_| {}); // 1: qꞗq
    fx.add("Q\u{A796}Q", |_| {}); // 2: QꞖQ
    for query in ["text:q\u{A797}q", "text:Q\u{A796}Q"] {
        assert_eq!(fx.ids(query), vec![1], "SQL `{query}`");
        assert_eq!(fx.mem_ids(query), vec![1, 2], "in-memory `{query}`");
    }
}

/// Deterministic pseudo-random fixture of 40 tasks across every dimension.
fn differential_fixture() -> Fx {
    let mut fx = Fx::new();
    let wss = [fx.personal, fx.acme, fx.api];
    let tag_ids: Vec<TagId> = fx.tags.iter().map(|t| t.id).collect();
    let titles = [
        "Fix webhook retry",
        "Plan quarter",
        "Review webhooks plan",
        "Call the bank",
        "abc def",
    ];
    let mut seed: u64 = 0x5eed;
    let mut next = move |m: u64| {
        seed = seed
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (seed >> 33) % m
    };
    let mut created: Vec<Task> = Vec::new();
    for i in 0..40u64 {
        let status = TaskStatus::ALL[next(8) as usize];
        let ws = wss[next(3) as usize];
        let title = titles[next(titles.len() as u64) as usize];
        let (project, tech) = (fx.project, fx.tech);
        let r: Vec<u64> = (0..12).map(|_| next(1000)).collect();
        let dep = if r[10].is_multiple_of(4) && !created.is_empty() {
            Some(created[(r[11] as usize) % created.len()].id)
        } else {
            None
        };
        let task = fx.add(&format!("{title} {i}"), |t| {
            t.status = status;
            t.workspace_id = ws;
            t.priority = [
                Priority::None,
                Priority::Low,
                Priority::Medium,
                Priority::High,
                Priority::Urgent,
            ][(r[0] % 5) as usize];
            if r[1].is_multiple_of(2) {
                t.project_id = Some(project);
            }
            if r[2].is_multiple_of(3) {
                t.category_id = Some(tech);
            }
            t.tags = tag_ids
                .iter()
                .enumerate()
                .filter(|(k, _)| (r[3] >> k) & 1 == 1)
                .map(|(_, id)| *id)
                .collect();
            if !r[4].is_multiple_of(3) {
                // Day offset -10..=10, shifted by -12h..=+11h so dues land on both sides of the
                // local-midnight boundaries; date-only vs timed varies (§6.1 overdue rule).
                let shift = SignedDuration::from_hours((r[4] / 42 % 24) as i64 - 12);
                t.due_at = Some(days((r[4] % 21) as i64 - 10).checked_add(shift).unwrap());
                t.due_has_time = (r[4] / 21).is_multiple_of(2);
            }
            if r[5].is_multiple_of(3) {
                t.scheduled_for = Some(
                    TODAY
                        .checked_add(jiff::Span::new().days((r[5] % 15) as i64 - 7))
                        .unwrap(),
                );
            }
            if r[6].is_multiple_of(2) {
                t.estimate_min = Some((r[6] % 90) as u32);
            }
            t.energy = [
                None,
                Some(Energy::Low),
                Some(Energy::Medium),
                Some(Energy::High),
            ][(r[7] % 4) as usize];
            if r[8].is_multiple_of(3) {
                t.external_ref = Some(ext(
                    ["github", "Jira"][(r[8] % 2) as usize],
                    r[9].is_multiple_of(2),
                ));
            }
            if r[9].is_multiple_of(5) {
                t.defer_until = Some(days((r[9] % 7) as i64 - 3));
            }
            t.depends_on = dep.into_iter().collect();
            if i % 7 == 3 {
                t.description = "notes about webhook payloads".to_owned();
            }
        });
        if status == TaskStatus::Done {
            fx.set_sql(
                &task,
                "completed_at",
                &format!("2026-12-{:02}T08:00:00.000000000Z", 1 + (i % 16)),
            );
        }
        if i % 6 == 0 {
            fx.set_sql(
                &task,
                "updated_at",
                &format!("2026-12-{:02}T23:30:00.000000000Z", 1 + (i % 16)),
            );
        }
        created.push(task);
    }
    // §6.1 boundary rows: date-only dues stored at local midnight of Dec 16 (UTC and UTC+1)
    // and Dec 17 (UTC+1), plus a timed due just before the UTC+1 midnight.
    for (title, due, has_time) in [
        ("Date-only due Dec 16 UTC", "2026-12-16T00:00:00Z", false),
        ("Date-only due Dec 16 UTC+1", "2026-12-15T23:00:00Z", false),
        ("Date-only due Dec 17 UTC+1", "2026-12-16T23:00:00Z", false),
        ("Timed due 23:45 UTC+1", "2026-12-16T22:45:00Z", true),
    ] {
        fx.add(title, |t| {
            t.due_at = Some(due.parse().unwrap());
            t.due_has_time = has_time;
        });
    }
    // A deleted dependency must not block (both paths ignore deleted tasks).
    let last = created.last().unwrap();
    fx.set_sql(last, "deleted_at", "2026-12-15T00:00:00.000000000Z");
    fx
}

fn atom() -> impl Strategy<Value = String> {
    proptest::sample::select(vec![
        "status:open",
        "status:closed",
        "status:blocked",
        "status:todo",
        "status:done",
        "status:in_progress",
        "priority:>=high",
        "priority:<medium",
        "priority:low",
        "priority:<=2",
        "@acme",
        "@acme/api",
        "@personal",
        "+payments",
        "proj:none",
        "#review",
        "#area",
        "#area/sub",
        "tag:none",
        "^technical",
        "cat:none",
        "due:today",
        "due:<today",
        "due:<=eow",
        "due:>=-3d",
        "due:<+1w",
        "due:eom",
        "due:none",
        "due:any",
        "sched:today",
        "sched:<=tomorrow",
        "sched:>-7d",
        "sched:none",
        "created:<today",
        "updated:>-5d",
        "updated:<=-10d",
        "completed:>=-7d",
        "completed:none",
        "est:<30m",
        "est:>=1h",
        "est:none",
        "energy:low",
        "energy:high",
        "ext:github",
        "ext:jira",
        "ext:any",
        "ext:none",
        "is:assigned",
        "is:blocked",
        "is:overdue",
        "is:external",
        "is:deferred",
        "is:subtask",
        "is:recurring",
        "text:\"webhook\"",
        "\"fix webhook\"",
        "plan",
        "text:\"bank\"",
    ])
    .prop_map(str::to_owned)
}

fn query_string() -> impl Strategy<Value = String> {
    atom().prop_recursive(3, 16, 3, |inner| {
        prop_oneof![
            (inner.clone(), inner.clone()).prop_map(|(a, b)| format!("{a} {b}")),
            (inner.clone(), inner.clone()).prop_map(|(a, b)| format!("({a} or {b})")),
            (inner.clone(), inner.clone()).prop_map(|(a, b)| format!("{a} and {b}")),
            inner.clone().prop_map(|a| format!("-({a})")),
            inner.prop_map(|a| format!("not {a}")),
        ]
    })
}

thread_local! {
    static DIFF_FIXTURE: Fx = differential_fixture();
}

/// Clocks for the differential test: UTC noon, plus a UTC+1 zone just before and just after
/// local midnight (where `today` differs from the UTC calendar date).
fn diff_clocks() -> Vec<QueryClock> {
    let plus_one = TimeZone::fixed(jiff::tz::offset(1));
    let at = |raw: &str, tz: &TimeZone| {
        let now: Timestamp = raw.parse().unwrap();
        QueryClock {
            now,
            today: now.to_zoned_datetime(tz.clone()).date(),
            tz: tz.clone(),
        }
    };
    vec![
        clock(),
        at("2026-12-16T22:30:00Z", &plus_one),
        at("2026-12-16T23:30:00Z", &plus_one),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(300))]

    #[test]
    fn sql_compiler_agrees_with_in_memory_evaluator(query in query_string(), k in 0usize..3) {
        let clock = &diff_clocks()[k];
        DIFF_FIXTURE.with(|fx| {
            let sql = fx.ids_at(
                &query,
                QueryOptions { include_deferred: true, ..QueryOptions::default() },
                clock,
            );
            let mem = fx.mem_ids_at(&query, clock);
            prop_assert_eq!(sql, mem, "query: {} clock: {:?}", query, clock.now);
            Ok(())
        })?;
    }
}

#[test]
fn differential_fixture_varies_due_has_time_around_overdue_boundary() {
    DIFF_FIXTURE.with(|fx| {
        let (tasks, _) = fx.eval_ctx();
        let timed = tasks
            .iter()
            .filter(|t| t.due_at.is_some() && t.due_has_time)
            .count();
        let date_only = tasks
            .iter()
            .filter(|t| t.due_at.is_some() && !t.due_has_time)
            .count();
        assert!(
            timed > 0 && date_only > 0,
            "timed {timed}, date-only {date_only}"
        );
        let opts = QueryOptions {
            include_deferred: true,
            ..QueryOptions::default()
        };
        let mut naive_differs = false;
        for clock in diff_clocks() {
            let sql = fx.ids_at("is:overdue", opts, &clock);
            assert_eq!(sql, fx.mem_ids_at("is:overdue", &clock));
            let naive: Vec<u64> = tasks
                .iter()
                .filter(|t| t.status.is_open() && t.due_at.is_some_and(|d| d < clock.now))
                .map(|t| t.display_id.get())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            naive_differs |= naive != sql;
        }
        assert!(
            naive_differs,
            "fixture must contain a date-only due today that naive `due_at < now` flags"
        );
    });
}

#[test]
fn differential_fixture_is_non_trivial() {
    DIFF_FIXTURE.with(|fx| {
        // Sanity: atoms partition the fixture into non-empty / non-full sets for key predicates.
        let all = fx.ids("").len();
        assert!(all >= 30);
        for q in [
            "status:open",
            "#area",
            "due:<=eow",
            "is:blocked",
            "text:\"webhook\"",
            "@acme",
        ] {
            let n = fx.ids(q).len();
            assert!(n > 0 && n < all, "`{q}` matched {n}/{all}");
        }
    });
}

/// R2-1 regression (SPEC §6.1): a date-only due is overdue from 00:00 local the next day, a
/// timed due once `due_at < now`. Checked through `query_tasks` (SQL) in a UTC+1 zone, across
/// the local-midnight boundary, and against the in-memory evaluator.
#[test]
fn overdue_smart_list_honours_due_has_time_via_sql() {
    let mut fx = Fx::new();
    let plus_one = TimeZone::fixed(jiff::tz::offset(1));
    // Dec 16 00:00 local (UTC+1) = Dec 15 23:00Z.
    fx.add("Date-only due today", |t| {
        t.due_at = Some("2026-12-15T23:00:00Z".parse().unwrap());
    });
    fx.add("Date-only due yesterday", |t| {
        t.due_at = Some("2026-12-14T23:00:00Z".parse().unwrap());
    });
    fx.add("Timed due an hour ago", |t| {
        t.due_at = Some("2026-12-16T11:00:00Z".parse().unwrap());
        t.due_has_time = true;
    });
    fx.add("Timed due later today", |t| {
        t.due_at = Some("2026-12-16T13:00:00Z".parse().unwrap());
        t.due_has_time = true;
    });
    fx.add("Closed, date-only due yesterday", |t| {
        t.status = TaskStatus::Done;
        t.due_at = Some("2026-12-14T23:00:00Z".parse().unwrap());
    });
    let at = |raw: &str| {
        let now: Timestamp = raw.parse().unwrap();
        QueryClock {
            now,
            today: now.to_zoned_datetime(plus_one.clone()).date(),
            tz: plus_one.clone(),
        }
    };
    let overdue = BUILTIN_SMART_LISTS
        .iter()
        .find(|d| d.name == "Overdue")
        .unwrap()
        .query;
    let check = |clock: &QueryClock, expected: Vec<u64>| {
        let sql = fx.ids_at(overdue, QueryOptions::default(), clock);
        let mem = fx.mem_ids_where_at(overdue, |t| !t.is_deferred_at(clock.now), clock);
        assert_eq!(sql, mem, "SQL vs TUI at {}", clock.now);
        assert_eq!(sql, expected, "Overdue at {}", clock.now);
    };
    // 13:00 local Dec 16: the date-only due today is NOT overdue (it is in Today).
    let noon = at("2026-12-16T12:00:00Z");
    check(&noon, vec![2, 3]);
    assert_eq!(
        fx.ids_at("due:today", QueryOptions::default(), &noon),
        vec![1, 3, 4]
    );
    // 23:59:59 local Dec 16: still not overdue; the 14:00 timed due is.
    check(&at("2026-12-16T22:59:59Z"), vec![2, 3, 4]);
    // 00:00 local Dec 17: the date-only Dec 16 due becomes overdue.
    check(&at("2026-12-16T23:00:00Z"), vec![1, 2, 3, 4]);
}
