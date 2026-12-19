//! Ticket 20: migration 0015 on a populated v11 database (existing Atlassian accounts / sites
//! and time entries survive; the same site can be registered by two accounts) and the registry
//! / widget-cache / reconcile queries.

use jiff::Timestamp;
use muster_store::migrations::migrate_to;
use muster_store::{
    AtlassianAccountUpsert, AtlassianRepo, AtlassianSiteUpsert, LATEST_VERSION, NewOutboxOp, Store,
    SyncRepo, WorklogsRepo,
};
use rusqlite::params;
use serde_json::json;

fn t(s: i64) -> Timestamp {
    Timestamp::from_second(1_800_000_000 + s).unwrap()
}

#[test]
fn migration_0015_preserves_existing_rows_and_allows_shared_sites() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("muster.db");
    let mut store = Store::open_unmigrated(&path).unwrap();
    migrate_to(store.connection_mut(), 11).unwrap();
    assert_eq!(store.user_version().unwrap(), 11);
    store.seed_defaults(t(0)).unwrap();
    let conn = store.connection();
    conn.execute(
        "INSERT INTO atlassian_accounts (id, label, account_email, created_at, updated_at)
         VALUES ('work', 'Work', 'me@example.com', ?1, ?1)",
        params!["2027-01-15T08:00:00.000000000Z"],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO atlassian_sites (id, account_id, cloud_id, site_url, site_name, updated_at)
         VALUES ('s1', 'work', 'cloud-acme', 'https://acme.atlassian.net', 'acme', ?1)",
        params!["2027-01-15T08:00:00.000000000Z"],
    )
    .unwrap();
    drop(store);

    let store = Store::open(&path).unwrap();
    assert_eq!(store.user_version().unwrap(), LATEST_VERSION);
    let conn = store.connection();
    let a = AtlassianRepo::get_account(conn, "work").unwrap().unwrap();
    assert_eq!(a.auth_mode, "scoped_api_token", "default for existing rows");
    assert_eq!(a.email.as_deref(), Some("me@example.com"));
    let sites = AtlassianRepo::sites(conn, "work").unwrap();
    assert_eq!(sites.len(), 1);
    assert_eq!(sites[0].id, "s1");
    assert!(sites[0].products.is_empty());

    // A second account can now register the same site; the pair stays unique.
    AtlassianRepo::upsert_account(
        conn,
        &AtlassianAccountUpsert {
            id: "cloud".into(),
            label: "Cloud".into(),
            auth_mode: "oauth_3lo".into(),
            ..AtlassianAccountUpsert::default()
        },
        t(1),
    )
    .unwrap();
    let site = AtlassianSiteUpsert {
        account_id: "cloud".into(),
        cloud_id: "cloud-acme".into(),
        site_url: "https://acme.atlassian.net".into(),
        site_name: "acme".into(),
        products: vec!["jira".into()],
        scopes: vec!["read:jira-work".into()],
    };
    AtlassianRepo::upsert_site(conn, &site, t(1)).unwrap();
    AtlassianRepo::upsert_site(conn, &site, t(2)).unwrap();
    AtlassianRepo::set_site_profile(conn, "cloud", "cloud-acme", Some("acct"), Some("UTC"))
        .unwrap();
    AtlassianRepo::set_sprint_field(conn, "cloud", "cloud-acme", "customfield_10020").unwrap();
    let all = AtlassianRepo::all_sites(conn).unwrap();
    assert_eq!(all.len(), 2);
    let c = AtlassianRepo::sites(conn, "cloud").unwrap();
    assert_eq!(c[0].products, vec!["jira".to_owned()]);
    assert_eq!(c[0].time_zone.as_deref(), Some("UTC"));
    assert_eq!(c[0].sprint_field.as_deref(), Some("customfield_10020"));
    // Upsert keeps the profile fields.
    AtlassianRepo::upsert_site(conn, &site, t(3)).unwrap();
    assert_eq!(
        AtlassianRepo::sites(conn, "cloud").unwrap()[0]
            .self_account_id
            .as_deref(),
        Some("acct")
    );
    // Optional account fields are kept when an upsert omits them.
    AtlassianRepo::upsert_account(
        conn,
        &AtlassianAccountUpsert {
            id: "work".into(),
            label: "Work".into(),
            auth_mode: "classic_api_token".into(),
            ..AtlassianAccountUpsert::default()
        },
        t(4),
    )
    .unwrap();
    let a = AtlassianRepo::get_account(conn, "work").unwrap().unwrap();
    assert_eq!(a.email.as_deref(), Some("me@example.com"));
    assert_eq!(a.auth_mode, "classic_api_token");
}

#[test]
fn widget_cache_and_recently_pushed_ids() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("muster.db")).unwrap();
    let conn = store.connection();
    AtlassianRepo::put_widget_cache(conn, "work", &json!({"issues": [1]}), t(0)).unwrap();
    AtlassianRepo::put_widget_cache(conn, "work", &json!({"issues": [1, 2]}), t(5)).unwrap();
    let caches = AtlassianRepo::widget_caches(conn).unwrap();
    assert_eq!(caches.len(), 1);
    assert_eq!(caches[0].1["issues"], json!([1, 2]));
    assert_eq!(caches[0].2, t(5));

    let mut ids = Vec::new();
    for (i, remote) in ["c/1", "c/2", "c/1"].iter().enumerate() {
        let id = SyncRepo::enqueue(
            conn,
            &NewOutboxOp {
                provider: "atlassian".into(),
                account_id: Some("work".into()),
                entity_type: "task".into(),
                entity_id: format!("task-{i}"),
                operation: "comment".into(),
                payload: json!({"remote_id": remote, "body": "x"}),
            },
            t(0),
        )
        .unwrap();
        ids.push(id);
    }
    SyncRepo::mark_completed(conn, &ids[0], t(10)).unwrap();
    SyncRepo::mark_completed(conn, &ids[1], t(3700)).unwrap();
    // ids[2] still pending: not reconciled.
    let recent =
        AtlassianRepo::recently_pushed_remote_ids(conn, "atlassian", "work", t(100), 50).unwrap();
    assert_eq!(recent, vec!["c/2".to_owned()]);
    let all =
        AtlassianRepo::recently_pushed_remote_ids(conn, "atlassian", "work", t(0), 50).unwrap();
    assert_eq!(all, vec!["c/2".to_owned(), "c/1".to_owned()]);
    assert!(
        AtlassianRepo::recently_pushed_remote_ids(conn, "atlassian", "other", t(0), 50)
            .unwrap()
            .is_empty()
    );
    // remote_worklog_id round trip on a missing entry is a no-op.
    let missing = muster_core::TimeEntryId::new();
    WorklogsRepo::set_remote_worklog_id(conn, missing, "wl-1").unwrap();
    assert_eq!(
        WorklogsRepo::remote_worklog_id(conn, missing).unwrap(),
        None
    );
}
