//! `muster doctor` calls the schema up to date only when no migration is missing, also one whose
//! number is below the version of the database.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use muster_store::LATEST_VERSION;
use rusqlite::Connection;
use serde_json::Value;
use tempfile::TempDir;

/// The output of a command that must succeed.
fn run(root: &Path, args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_muster"))
        .args(args)
        .env_clear()
        .env("HOME", root.join("home"))
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_DATA_HOME", root.join("data"))
        .env("XDG_STATE_HOME", root.join("state"))
        .env("MUSTER_LAUNCH_AGENTS_DIR", root.join("agents"))
        .env("MUSTER_LAUNCHCTL", "/usr/bin/false")
        .env("MUSTER_SECRET_STORE", "memory")
        .env("TZ", "UTC")
        .env("PATH", "/usr/bin:/bin")
        .output()
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(out.status.success(), "{args:?}: {text}");
    text
}

/// Status and detail of the schema in `muster doctor`.
fn schema(root: &Path) -> (String, String) {
    let report: Value = serde_json::from_str(&run(root, &["doctor", "--json"])).unwrap();
    let checks = report["checks"].as_array().unwrap();
    let check = checks.iter().find(|c| c["name"] == "migrations").unwrap();
    let text = |key: &str| check[key].as_str().unwrap().to_owned();
    (text("status"), text("detail"))
}

/// Every file in the folder of the database, with its content.
fn files(db: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let entries = fs::read_dir(db.parent().unwrap()).unwrap();
    let paths = entries.map(|e| e.unwrap().path());
    let mut files: Vec<_> = paths.map(|p| (p.clone(), fs::read(p).unwrap())).collect();
    files.sort();
    files
}

/// The same for a database that nobody has open. Doctor must leave every file as it is.
fn schema_of_closed(root: &Path, db: &Path) -> (String, String) {
    let before = files(db);
    let schema = schema(root);
    assert!(files(db) == before, "doctor has changed something");
    schema
}

#[test]
fn a_missing_migration_is_pending_at_the_latest_version_too() {
    let latest = (
        "ok".to_owned(),
        format!("schema v{LATEST_VERSION} (latest)"),
    );
    let pending = (
        "warn".to_owned(),
        format!(
            "schema v{LATEST_VERSION}, latest v{LATEST_VERSION}: pending migrations run on next open"
        ),
    );
    // What 0.1.1 leaves behind, and a database from before the list of migrations.
    for older in [
        "DROP TRIGGER tasks_keep_subtasks; DELETE FROM schema_migrations WHERE version = 9;",
        "DROP TABLE schema_migrations;",
    ] {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        let db = root.join("data/muster/muster.db");
        run(root, &["ls"]);
        assert_eq!(schema_of_closed(root, &db), latest);

        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(older).unwrap();
        conn.close().unwrap();
        assert_eq!(schema_of_closed(root, &db), pending, "{older}");
        // While another program has the database open, too.
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch("SELECT * FROM tasks;").unwrap();
        assert_eq!(schema(root), pending, "{older}");
        conn.close().unwrap();

        run(root, &["ls"]);
        assert_eq!(schema_of_closed(root, &db), latest, "{older}");
    }
}
