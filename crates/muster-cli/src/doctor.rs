//! `muster doctor`: strictly read-only health report (SPEC §13.2, §14).
//!
//! Never creates directories, files, or the database; opens SQLite read-only (or `immutable=1`
//! when no WAL is active so no `-wal`/`-shm` side files appear); never prints secret values —
//! environment keys are reported as `set ([REDACTED])` / `not set`.

use std::fs;
use std::path::Path;

use muster_core::config::McpConfig;
use muster_core::{Config, FeedsConfig, HomeConfig, KeysConfig, MusterPaths};
use muster_store::LATEST_VERSION;
use muster_sync::secrets::SecretStore;
use muster_tui::shell_setup::{AI_KEY_VARS, GhSignal, MrStatus, ShellEnv, ShellProbe};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};

use crate::output::Output;

/// Severity of one check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Ok,
    Info,
    Warn,
    Fail,
}

impl Status {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Info => "info",
            Self::Warn => "warn",
            Self::Fail => "fail",
        }
    }
}

/// One doctor finding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    pub group: &'static str,
    pub name: String,
    pub status: Status,
    pub detail: String,
}

fn check(
    group: &'static str,
    name: impl Into<String>,
    status: Status,
    detail: impl Into<String>,
) -> Check {
    Check {
        group,
        name: name.into(),
        status,
        detail: detail.into(),
    }
}

/// Database facts gathered read-only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DbFacts {
    pub journal_mode: String,
    pub user_version: i32,
    /// Whether every migration is applied. One can be missing below `user_version`.
    pub migrated: bool,
    pub quick_check: String,
    pub tasks: i64,
    pub immutable: bool,
}

/// Inspect `db` without writing: read-only connection when a WAL is active, otherwise
/// `immutable=1` (the DB is fully checkpointed, so nothing is missed and no side files appear).
pub fn inspect_db(db: &Path) -> Result<DbFacts, String> {
    let wal = {
        let mut p = db.as_os_str().to_owned();
        p.push("-wal");
        Path::new(&p).exists()
    };
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
        | OpenFlags::SQLITE_OPEN_URI
        | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = if wal {
        Connection::open_with_flags(db, flags).map_err(|e| e.to_string())?
    } else {
        let uri = format!("file:{}?immutable=1", uri_escape(&db.display().to_string()));
        Connection::open_with_flags(uri, flags).map_err(|e| e.to_string())?
    };
    let journal_mode: String = conn
        .query_row("PRAGMA journal_mode;", [], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    let user_version: i32 = conn
        .query_row("PRAGMA user_version;", [], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    // When the list of migrations cannot be read, they are not known to be applied.
    let migrated = muster_store::migrations::is_current(&conn).unwrap_or(false);
    let quick_check: String = conn
        .query_row("PRAGMA quick_check;", [], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    let tasks: i64 = conn
        .query_row(
            "SELECT count(*) FROM tasks WHERE deleted_at IS NULL;",
            [],
            |r| r.get(0),
        )
        .unwrap_or(-1);
    // A header of 2/2 at offsets 18/19 marks WAL mode even when opened immutable.
    let header_wal = fs::read(db)
        .ok()
        .is_some_and(|b| b.len() > 19 && b[18] == 2 && b[19] == 2);
    let journal_mode = if !wal && header_wal {
        "wal".to_owned()
    } else {
        journal_mode
    };
    Ok(DbFacts {
        journal_mode,
        user_version,
        migrated,
        quick_check,
        tasks,
        immutable: !wal,
    })
}

fn uri_escape(path: &str) -> String {
    path.replace('%', "%25")
        .replace('?', "%3f")
        .replace('#', "%23")
}

fn toml_check(name: &str, path: &Path, parse: impl Fn(&str, &str) -> Result<(), String>) -> Check {
    match fs::read_to_string(path) {
        Ok(text) => match parse(&text, &path.display().to_string()) {
            Ok(()) => check(
                "config",
                name,
                Status::Ok,
                format!("{} (valid)", path.display()),
            ),
            Err(e) => check("config", name, Status::Fail, e),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => check(
            "config",
            name,
            Status::Warn,
            format!(
                "{} missing - built-in defaults in use (created by the first command or `muster init`)",
                path.display()
            ),
        ),
        Err(e) => check(
            "config",
            name,
            Status::Fail,
            format!("{}: {e}", path.display()),
        ),
    }
}

/// Collect every check.
#[must_use]
pub fn collect(paths: &MusterPaths, env: &ShellEnv, lookup: &dyn Fn(&str) -> bool) -> Vec<Check> {
    collect_with_secrets(paths, env, lookup, muster_sync::default_store().as_ref())
}

/// [`collect`] with an explicit secret store (tests inject an in-memory store).
pub fn collect_with_secrets(
    paths: &MusterPaths,
    env: &ShellEnv,
    lookup: &dyn Fn(&str) -> bool,
    secrets: &dyn SecretStore,
) -> Vec<Check> {
    let mut out = vec![
        check(
            "paths",
            "config_dir",
            Status::Info,
            paths.config_dir.display().to_string(),
        ),
        check(
            "paths",
            "data_dir",
            Status::Info,
            paths.data_dir.display().to_string(),
        ),
        check(
            "paths",
            "state_dir",
            Status::Info,
            paths.state_dir.display().to_string(),
        ),
    ];

    out.push(toml_check("config.toml", &paths.config_file(), |t, p| {
        Config::parse_toml(t, p)
            .map(|_| ())
            .map_err(|e| e.to_string())
    }));
    out.push(toml_check("feeds.toml", &paths.feeds_file(), |t, p| {
        FeedsConfig::parse_toml(t, p)
            .map(|_| ())
            .map_err(|e| e.to_string())
    }));
    out.push(toml_check("home.toml", &paths.home_file(), |t, p| {
        HomeConfig::parse_toml(t, p)
            .map(|_| ())
            .map_err(|e| e.to_string())
    }));
    // Keys nothing reads (a typo like `x` for `col` is otherwise silent).
    if let Ok(text) = fs::read_to_string(paths.home_file()) {
        let unknown = HomeConfig::unknown_keys(&text);
        if !unknown.is_empty() {
            out.push(check(
                "config",
                "home.toml keys",
                Status::Warn,
                format!("unknown key(s), ignored: {}", unknown.join(", ")),
            ));
        }
    }
    out.extend(integration_checks(paths));
    let keys_path = paths.keys_file();
    if keys_path.exists() {
        out.push(toml_check("keys.toml", &keys_path, |t, p| {
            let keys = KeysConfig::parse_toml(t, p).map_err(|e| e.to_string())?;
            let collisions = keys.find_collisions();
            if collisions.is_empty() {
                Ok(())
            } else {
                Err(format!(
                    "{} key collision(s), e.g. [{}] {}",
                    collisions.len(),
                    collisions[0].scope,
                    collisions[0].key
                ))
            }
        }));
    } else {
        out.push(check(
            "config",
            "keys.toml",
            Status::Info,
            "not present - default keybindings",
        ));
    }

    let db = paths.db_file();
    if !db.exists() {
        out.push(check(
            "database",
            "muster.db",
            Status::Warn,
            format!(
                "{} missing - created on the first command or `muster init`",
                db.display()
            ),
        ));
    } else {
        match inspect_db(&db) {
            Ok(f) => {
                out.push(check(
                    "database",
                    "muster.db",
                    Status::Ok,
                    format!("{} ({} tasks)", db.display(), f.tasks),
                ));
                out.push(if f.journal_mode.eq_ignore_ascii_case("wal") {
                    check("database", "journal_mode", Status::Ok, "wal")
                } else {
                    check(
                        "database",
                        "journal_mode",
                        Status::Warn,
                        format!("{} (expected wal; fixed on next open)", f.journal_mode),
                    )
                });
                let v = f.user_version;
                out.push(match v.cmp(&LATEST_VERSION) {
                    std::cmp::Ordering::Equal if f.migrated => check("database", "migrations", Status::Ok, format!("schema v{v} (latest)")),
                    std::cmp::Ordering::Equal | std::cmp::Ordering::Less => check("database", "migrations", Status::Warn, format!("schema v{v}, latest v{LATEST_VERSION}: pending migrations run on next open")),
                    std::cmp::Ordering::Greater => check("database", "migrations", Status::Fail, format!("schema v{v} is newer than this build (v{LATEST_VERSION}); upgrade muster")),
                });
                out.push(if f.quick_check == "ok" {
                    check("database", "integrity", Status::Ok, "quick_check ok")
                } else {
                    check(
                        "database",
                        "integrity",
                        Status::Fail,
                        format!("quick_check: {}", f.quick_check),
                    )
                });
            }
            Err(e) => out.push(check(
                "database",
                "muster.db",
                Status::Fail,
                format!("cannot open read-only: {e}"),
            )),
        }
    }

    let probe = ShellProbe::probe(env);
    let shell = probe.shell.map_or("unknown", |s| s.name());
    out.push(match &probe.mr {
        MrStatus::Muster => check(
            "shell",
            "mr alias",
            Status::Ok,
            format!("`mr` runs muster ({shell}, {})", probe.rc_display),
        ),
        MrStatus::Free => check(
            "shell",
            "mr alias",
            Status::Warn,
            format!("not set up - run `muster completions {shell} --install` or `muster init`"),
        ),
        MrStatus::Binary(p) => check(
            "shell",
            "mr alias",
            Status::Warn,
            format!(
                "`mr` is taken by {} (left untouched); consider `alias mst=muster`",
                p.display()
            ),
        ),
        MrStatus::Alias { line, .. } => check(
            "shell",
            "mr alias",
            Status::Warn,
            format!("`mr` already defined ({line}); left untouched"),
        ),
    });
    out.push(if probe.block_installed {
        check(
            "shell",
            "completions",
            Status::Ok,
            format!("managed block in {}", probe.rc_display),
        )
    } else {
        check(
            "shell",
            "completions",
            Status::Warn,
            format!(
                "not wired in {} - `muster completions {shell} --install`",
                probe.rc_display
            ),
        )
    });

    out.extend(secret_checks(paths, secrets));
    // AI credentials, per-feature routing and this month's budget.
    out.extend(crate::ai::doctor_checks(paths, lookup, secrets));

    for name in AI_KEY_VARS {
        out.push(if lookup(name) {
            check("env", name, Status::Ok, "set ([REDACTED])")
        } else {
            check("env", name, Status::Info, "not set")
        });
    }
    for name in ["GH_TOKEN", "GITHUB_TOKEN"] {
        if lookup(name) {
            out.push(check("env", name, Status::Ok, "set ([REDACTED])"));
        }
    }
    let gh = GhSignal::probe(env);
    out.push(if gh.ready() {
        check(
            "env",
            "gh CLI",
            Status::Ok,
            "installed and signed in (hosts file present)",
        )
    } else if gh.binary.is_some() {
        check("env", "gh CLI", Status::Info, "installed, not signed in")
    } else {
        check("env", "gh CLI", Status::Info, "not found")
    });

    out.extend(mcp_checks(paths));
    out.extend(daemon_checks(paths));
    out.push(log_check(&paths.logs_dir()));
    out
}

/// What `muster mcp` would expose: whether `[mcp]` parses, the read-only switch, how many
/// workspaces are exposed, and every listed slug that matches no workspace. An absent section
/// is the default and never a failure. Read-only: `config.toml` and the DB are only read.
fn mcp_checks(paths: &MusterPaths) -> Vec<Check> {
    let text = fs::read_to_string(paths.config_file()).unwrap_or_default();
    if toml::from_str::<toml::Table>(&text).is_err() {
        // One syntax error is one failure, already reported for the file itself.
        return vec![check(
            "mcp",
            "[mcp]",
            Status::Warn,
            "unknown: config.toml is not valid TOML (`muster mcp` will not start)",
        )];
    }
    let (cfg, section) = match McpConfig::parse_section(&text) {
        Ok(Some(cfg)) => (cfg, check("mcp", "[mcp]", Status::Ok, "valid")),
        Ok(None) => (
            McpConfig::default(),
            check(
                "mcp",
                "[mcp]",
                Status::Info,
                "not present - defaults in use (read-only, AI-enabled workspaces only)",
            ),
        ),
        Err(e) => {
            return vec![check(
                "mcp",
                "[mcp]",
                Status::Fail,
                format!("does not parse: {e} (`muster mcp` will not start)"),
            )];
        }
    };
    let mut out = vec![
        section,
        check(
            "mcp",
            "mode",
            Status::Info,
            if cfg.read_only {
                "read-only (write tools disabled)"
            } else {
                "read-write (read_only = false: agents can create and change tasks and time entries)"
            },
        ),
    ];
    let workspaces = open_read_only(&paths.db_file())
        .and_then(|conn| muster_store::WorkspacesRepo::list(&conn).ok());
    let Some(workspaces) = workspaces else {
        out.push(check(
            "mcp",
            "workspaces",
            Status::Info,
            "database not created yet - nothing to expose",
        ));
        return out;
    };
    let exposure = muster_mcp::visibility::exposure(&cfg, &workspaces);
    out.push(check(
        "mcp",
        "workspaces",
        if exposure.exposed.is_empty() {
            Status::Warn
        } else {
            Status::Info
        },
        if exposure.exposed.is_empty() {
            format!("0 of {} exposed", exposure.total)
        } else {
            format!(
                "{} of {} exposed: {}",
                exposure.exposed.len(),
                exposure.total,
                exposure.exposed.join(", ")
            )
        },
    ));
    for (list, slugs) in [
        ("allowed_workspaces", &exposure.unknown_allowed),
        ("excluded_workspaces", &exposure.unknown_excluded),
    ] {
        for slug in slugs {
            out.push(check(
                "mcp",
                list,
                Status::Warn,
                format!("`{slug}` matches no workspace"),
            ));
        }
    }
    out
}

/// Integration accounts whose config parses but does not do what it says: release-ignored
/// Google endpoint overrides, two Google accounts binding one workspace, routing to a
/// workspace missing from the database. Read-only; no secrets, no network.
fn integration_checks(paths: &MusterPaths) -> Vec<Check> {
    config_warnings(paths)
        .into_iter()
        .map(|w| check("sync", w.account, Status::Warn, w.message))
        .collect()
}

/// The config warnings of [`integration_checks`], also printed by `muster sync` when it is
/// delegated to the daemon. Reads `config.toml` and the DB read-only.
pub(crate) fn config_warnings(
    paths: &MusterPaths,
) -> Vec<muster_sync::config_check::ConfigWarning> {
    let Ok(text) = fs::read_to_string(paths.config_file()) else {
        return Vec::new();
    };
    let Ok(config) = Config::parse_toml(&text, paths.config_file().display().to_string()) else {
        return Vec::new();
    };
    let workspaces = open_read_only(&paths.db_file()).and_then(|conn| {
        let mut stmt = conn.prepare("SELECT slug FROM workspaces").ok()?;
        let slugs = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .ok()?
            .flatten()
            .collect::<std::collections::BTreeSet<String>>();
        Some(slugs)
    });
    muster_sync::config_check::integration_warnings(&config, workspaces.as_ref())
}

/// Daemon, socket, scheduler lease and LaunchAgent (read-only: IPC `status`, lock probe).
fn daemon_checks(paths: &MusterPaths) -> Vec<Check> {
    let p = crate::daemon::probe_daemon(paths);
    let sock = paths.socket_file();
    let mut out = Vec::new();
    out.push(match &p.status {
        Some(s) => {
            let running = format!(
                "running (pid {}, socket {}, {} subscriber(s))",
                s["pid"],
                sock.display(),
                s["subscribers"]
            );
            match p.version_warning() {
                None => check("daemon", "daemon", Status::Ok, running),
                Some(warning) => check(
                    "daemon",
                    "daemon",
                    Status::Warn,
                    format!("{running}; {warning}"),
                ),
            }
        }
        None if p.socket == "stale" => check(
            "daemon",
            "daemon",
            Status::Warn,
            format!(
                "not running; stale socket {} (replaced on next `muster daemon start`)",
                sock.display()
            ),
        ),
        None if p.socket == "not_a_socket" => check(
            "daemon",
            "daemon",
            Status::Warn,
            format!("{} exists but is not a socket", sock.display()),
        ),
        None => check(
            "daemon",
            "daemon",
            Status::Info,
            "not running (optional; the TUI runs background jobs itself)",
        ),
    });
    let lease = match &p.status {
        Some(s) if s["lease"]["held"] == true => format!(
            "held by {}",
            s["lease"]["holder"].as_str().unwrap_or("daemon")
        ),
        Some(s) => s["lease"]["holder"].as_str().unwrap_or("?").to_owned(),
        None => p.lease.describe(),
    };
    out.push(check("daemon", "scheduler lease", Status::Info, lease));
    out.push(match &p.installed {
        Some(path) => check(
            "daemon",
            "launchd",
            Status::Ok,
            format!("LaunchAgent installed ({})", path.display()),
        ),
        None => check(
            "daemon",
            "launchd",
            Status::Info,
            "LaunchAgent not installed (`muster daemon install`)",
        ),
    });
    out
}

/// Secret store health plus per-account credential / auth health (SPEC §14 doctor: Keychain,
/// provider auth). Credentials are only checked for presence; values are never printed.
fn secret_checks(paths: &MusterPaths, secrets: &dyn SecretStore) -> Vec<Check> {
    let h = secrets.health();
    let mut out = vec![check(
        "secrets",
        "secret store",
        if h.ok { Status::Ok } else { Status::Warn },
        h.detail,
    )];
    let config = match std::fs::read_to_string(paths.config_file()) {
        Ok(text) => Config::parse_toml(&text, "config.toml").unwrap_or_default(),
        Err(_) => Config::default(),
    };
    let states = account_states(&paths.db_file());
    for (provider, integration) in &config.integrations {
        for (id, acct) in &integration.accounts {
            let name = format!("{provider}/{id}");
            if !acct.enabled {
                out.push(check("accounts", name, Status::Info, "disabled"));
                continue;
            }
            if provider == "ics" {
                // Read-only ICS subscriptions need no credential.
                out.push(check(
                    "accounts",
                    name,
                    Status::Ok,
                    "ICS subscription (no credential needed)",
                ));
                continue;
            }
            let key = muster_sync::token_key(provider, id);
            let credential = secrets.get(&key);
            let (auth, err) = states
                .get(&(provider.clone(), id.clone()))
                .cloned()
                .unwrap_or_else(|| ("unknown".to_owned(), None));
            let c = match (&credential, auth.as_str()) {
                (Err(e), _) => check(
                    "accounts",
                    name,
                    Status::Warn,
                    format!("cannot read `{key}`: {e}"),
                ),
                (Ok(None), _) => check(
                    "accounts",
                    name,
                    Status::Warn,
                    format!("no credential `{key}` in the {} store", h.kind),
                ),
                (Ok(Some(_)), "expired") => check(
                    "accounts",
                    name,
                    Status::Fail,
                    format!(
                        "auth expired ({}); re-run `muster auth {provider} {id}`",
                        err.unwrap_or_else(|| "401/403".to_owned())
                    ),
                ),
                (Ok(Some(_)), state) => check(
                    "accounts",
                    name,
                    Status::Ok,
                    format!("credential present ([REDACTED]); auth {state}"),
                ),
            };
            out.push(c);
        }
    }
    out
}

/// `(provider, account) -> (auth_state, last_error)` from `sync_accounts`, read-only.
fn account_states(
    db: &Path,
) -> std::collections::HashMap<(String, String), (String, Option<String>)> {
    let mut map = std::collections::HashMap::new();
    if !db.exists() {
        return map;
    }
    let Some(conn) = open_read_only(db) else {
        return map;
    };
    let Ok(mut stmt) =
        conn.prepare("SELECT provider, account_id, auth_state, last_error FROM sync_accounts")
    else {
        return map;
    };
    if let Ok(rows) = stmt.query_map([], |r| {
        Ok((
            (r.get::<_, String>(0)?, r.get::<_, String>(1)?),
            (r.get::<_, String>(2)?, r.get::<_, Option<String>>(3)?),
        ))
    }) {
        for (k, v) in rows.flatten() {
            map.insert(k, v);
        }
    }
    map
}

/// Side-file-free read-only open (same as `inspect_db`): immutable when no WAL is active.
pub(crate) fn open_read_only(db: &Path) -> Option<Connection> {
    if !db.exists() {
        return None;
    }
    let wal = {
        let mut p = db.as_os_str().to_owned();
        p.push("-wal");
        Path::new(&p).exists()
    };
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
        | OpenFlags::SQLITE_OPEN_URI
        | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let opened = if wal {
        Connection::open_with_flags(db, flags)
    } else {
        let uri = format!("file:{}?immutable=1", uri_escape(&db.display().to_string()));
        Connection::open_with_flags(uri, flags)
    };
    opened.ok()
}

fn log_check(dir: &Path) -> Check {
    let Ok(entries) = fs::read_dir(dir) else {
        return check(
            "logs",
            "logs",
            Status::Info,
            format!("{} (no logs yet)", dir.display()),
        );
    };
    let latest = entries
        .filter_map(Result::ok)
        .filter(|e| e.path().is_file())
        .max_by_key(|e| e.metadata().and_then(|m| m.modified()).ok());
    let Some(latest) = latest else {
        return check(
            "logs",
            "logs",
            Status::Info,
            format!("{} (no logs yet)", dir.display()),
        );
    };
    let errors = fs::read_to_string(latest.path())
        .map(|t| t.lines().filter(|l| l.contains("ERROR")).count())
        .unwrap_or(0);
    let status = if errors > 0 { Status::Warn } else { Status::Ok };
    check(
        "logs",
        "logs",
        status,
        format!(
            "{}: {errors} error line(s) in latest log",
            latest.path().display()
        ),
    )
}

/// Render checks; returns the output and whether any check failed.
#[must_use]
pub fn render(checks: &[Check]) -> (Output, bool) {
    let count = |s: Status| checks.iter().filter(|c| c.status == s).count();
    let (ok, warn, fail) = (count(Status::Ok), count(Status::Warn), count(Status::Fail));
    let mut lines = vec!["muster doctor (read-only; secrets redacted)".to_owned()];
    let mut group = "";
    // The name column fits the longest check name (`credential openrouter`).
    let width = checks
        .iter()
        .map(|c| c.name.chars().count())
        .max()
        .unwrap_or(0)
        .max(18);
    for c in checks {
        if c.group != group {
            group = c.group;
            lines.push(format!("[{group}]"));
        }
        lines.push(format!(
            "  {:<5} {:<width$} {}",
            c.status.as_str(),
            c.name,
            c.detail
        ));
    }
    lines.push(format!("Summary: {ok} ok, {warn} warn, {fail} fail"));
    let j: Value = json!({
        "read_only": true,
        "checks": checks.iter().map(|c| json!({
            "group": c.group,
            "name": c.name,
            "status": c.status.as_str(),
            "detail": c.detail,
        })).collect::<Vec<_>>(),
        "summary": { "ok": ok, "warn": warn, "fail": fail },
    });
    (Output::new(lines.join("\n"), j), fail > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The detail column starts at the same offset on every row, even when a check name
    /// (`credential openrouter`) is longer than the old fixed 18-column field.
    #[test]
    fn p91_detail_column_is_aligned_for_long_check_names() {
        let checks = vec![
            check("config", "config.toml", Status::Ok, "parsed"),
            check("ai", "credential anthropic", Status::Warn, "not set"),
            check("ai", "credential openrouter", Status::Ok, "env"),
            check("ai", "budget", Status::Ok, "0 of 100000 tokens"),
        ];
        let (out, failed) = render(&checks);
        assert!(!failed);
        let rows: Vec<&str> = out.human.lines().filter(|l| l.starts_with("  ")).collect();
        assert_eq!(rows.len(), 4, "{}", out.human);
        let offsets: Vec<usize> = rows
            .iter()
            .zip(["parsed", "not set", "env", "0 of"])
            .map(|(row, detail)| row.find(detail).unwrap())
            .collect();
        assert!(
            offsets.iter().all(|o| *o == offsets[0]),
            "misaligned detail column {offsets:?}:\n{}",
            out.human
        );
        assert!(
            rows.iter()
                .all(|r| r.contains("credential openrouter ") || !r.contains("openrouter")),
            "{}",
            out.human
        );
    }
}
