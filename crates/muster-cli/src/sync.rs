//! `muster sync [provider] [--full] [--status]` and `muster auth status` (SPEC §9.4, §14;
//! ticket 16).
//!
//! - `muster sync` delegates to a running daemon over IPC; otherwise it runs the sync engine
//!   inline (pull, then an immediate outbox flush). Exit `3` when an account ends in an error
//!   state (auth expired / missing, rate-limited, network), an op failed or ended in a
//!   conflict. An account whose outbox another process is draining reports `busy` (exit 0).
//! - `muster sync --status` reads the persisted health straight from SQLite (no network):
//!   per-account last sync, rate-limit countdown, auth health, open conflicts and outbox ops.
//! - `muster auth status` lists configured accounts, whether a credential exists in the secret
//!   store (never its value) and the last observed auth state.

use std::collections::BTreeMap;

use jiff::Timestamp;
use muster_core::{MusterConfig, MusterPaths, TaskId};
use muster_store::{GithubRepo, GithubSkip, Store, SyncAccount, SyncHealth, SyncRepo, TasksRepo};
use muster_sync::secrets::SecretStore;
use muster_sync::status::countdown;
use muster_sync::{SyncEngine, SyncOptions, SyncReport, token_key};
use serde_json::{Value, json};

use crate::bootstrap;
use crate::error::CliError;
use crate::output::Output;

fn ago(now: Timestamp, then: Option<Timestamp>) -> String {
    match then {
        None => "never".to_owned(),
        Some(t) => format!("{} ago", countdown(now.as_second() - t.as_second())),
    }
}

/// Configured accounts (`provider/account` → enabled) from `config.toml`.
fn configured(config: &MusterConfig) -> Vec<(String, String, bool, Option<String>)> {
    let mut out = Vec::new();
    for (provider, integration) in &config.config.integrations {
        for (id, acct) in &integration.accounts {
            out.push((
                provider.clone(),
                id.clone(),
                acct.enabled,
                acct.label.clone(),
            ));
        }
    }
    out
}

/// Optional GitHub side data the last pulls skipped, per account (ticket 18): the account
/// synced, but e.g. its token cannot read notifications.
fn github_skips(store: &Store) -> BTreeMap<String, Vec<GithubSkip>> {
    let mut out: BTreeMap<String, Vec<GithubSkip>> = BTreeMap::new();
    for s in GithubRepo::skips(store.connection()).unwrap_or_default() {
        out.entry(s.account_id.clone()).or_default().push(s);
    }
    out
}

fn report_lines(report: &SyncReport) -> Vec<String> {
    report
        .accounts
        .iter()
        .map(|a| {
            let mut line = format!("{}/{}: {}", a.provider, a.account_id, a.state);
            // Calendar providers mirror events, which the task counts do not cover
            // (ticket 28 P-73): report the events listed instead of `+0 new, 0 updated`.
            let mirrors_events = matches!(
                a.provider.as_str(),
                muster_sync::google::PROVIDER | muster_sync::ics::PROVIDER
            );
            if let Some(n) = a.pulled.filter(|_| mirrors_events) {
                line.push_str(&format!(
                    "; pulled {n} event{}{}",
                    if n == 1 { "" } else { "s" },
                    if a.full { " (full reconcile)" } else { "" },
                ));
            } else if let Some(n) = a.pulled {
                line.push_str(&format!(
                    "; pulled {n}{} (+{} new, {} updated, {} closed)",
                    if a.full { " (full reconcile)" } else { "" },
                    a.applied.created,
                    a.applied.updated,
                    a.applied.closed + a.applied.removed
                ));
            }
            line.push_str(&format!(
                "; outbox: {} pushed, {} retrying, {} failed",
                a.pushed, a.retrying, a.failed
            ));
            if a.coalesced > 0 {
                line.push_str(&format!(", {} coalesced", a.coalesced));
            }
            if a.conflicts > 0 {
                line.push_str(&format!(", {} conflict(s)", a.conflicts));
            }
            if let Some(u) = &a.rate_limited_until {
                line.push_str(&format!("; rate-limited until {u}"));
            }
            if let Some(e) = &a.error {
                line.push_str(&format!("; {e}"));
            }
            line
        })
        .collect()
}

/// Inline `muster sync` (no daemon). Returns the output and the exit code (`3` on errors).
pub fn run_inline(
    paths: &MusterPaths,
    provider: Option<String>,
    full: bool,
    secrets: &std::sync::Arc<dyn SecretStore>,
) -> Result<(Output, u8), CliError> {
    let (mut store, _) = bootstrap::bootstrap(paths)?;
    let config = bootstrap::load_config(paths)?;
    let mut engine = SyncEngine::from_config(&config.config, secrets);
    if engine.accounts().is_empty() {
        return Ok((
            Output::new(
                "sync: no integrations configured (add [integrations.<provider>.accounts.<id>] to config.toml; see docs/sync.md)",
                json!({ "via": "inline", "ok": true, "integrations": 0, "report": { "accounts": [] } }),
            ),
            0,
        ));
    }
    if let Some(p) = provider.as_deref()
        && !engine.matches(p)
    {
        let known: Vec<String> = engine
            .accounts()
            .iter()
            .map(|a| format!("{}/{}", a.provider, a.account_id))
            .collect();
        return Err(
            CliError::not_found(format!("no configured integration `{p}`"))
                .with_hint(format!("configured: {}", known.join(", "))),
        );
    }
    let opts = SyncOptions {
        provider,
        full,
        flush: true,
        manual: true,
    };
    let now = Timestamp::now();
    let report = engine.sync_blocking(&mut store, &opts, now)?;
    crate::daemon::notify_changed(paths);
    let ok = !report.has_errors();
    let mut lines = vec![format!(
        "sync (inline): {} account(s)",
        report.accounts.len()
    )];
    lines.extend(report_lines(&report).into_iter().map(|l| format!("  {l}")));
    // Config that parses but is not in force (ticket 28 P-71, P-76, P-84).
    let workspaces: std::collections::BTreeSet<String> =
        muster_store::WorkspacesRepo::list(store.connection())?
            .into_iter()
            .map(|w| w.slug)
            .collect();
    let warnings =
        muster_sync::config_check::integration_warnings(&config.config, Some(&workspaces));
    lines.extend(
        warnings
            .iter()
            .map(|w| format!("  warning: {}: {}", w.account, w.message)),
    );
    let skips = github_skips(&store);
    // Only accounts whose pull completed this run: an aborted pull (e.g. `401`) recorded no
    // skips, so older rows would be stale. The age tells a carried-over skip from a fresh one.
    for a in report
        .accounts
        .iter()
        .filter(|a| a.provider == "github" && a.pulled.is_some())
    {
        for s in skips.get(&a.account_id).into_iter().flatten() {
            lines.push(format!(
                "  github/{}: skipped {} ({} ago): {}",
                a.account_id,
                s.source,
                countdown(now.as_second() - s.skipped_at.as_second()),
                s.message
            ));
        }
    }
    if !ok {
        lines.push("  see `muster sync --status` for details".to_owned());
    }
    let out = Output::new(
        lines.join("\n"),
        json!({
            "via": "inline",
            "ok": ok,
            "integrations": engine.integrations(),
            "report": report,
            "warnings": warnings
                .iter()
                .map(|w| json!({ "account": w.account, "message": w.message }))
                .collect::<Vec<_>>(),
        }),
    );
    Ok((out, if ok { 0 } else { 3 }))
}

/// Human + JSON rendering of a daemon `sync` reply.
#[must_use]
pub fn delegated_output(
    data: &Value,
    warnings: &[muster_sync::config_check::ConfigWarning],
) -> (Output, u8) {
    let ok = data["ok"].as_bool().unwrap_or(true);
    let mut lines = vec![format!(
        "sync (via daemon): {}",
        data["message"].as_str().unwrap_or("")
    )];
    if let Some(accounts) = data["report"]["accounts"].as_array() {
        lines.extend(accounts.iter().map(|a| {
            format!(
                "  {}/{}: {}; outbox: {} pushed, {} retrying, {} failed",
                a["provider"].as_str().unwrap_or("?"),
                a["account_id"].as_str().unwrap_or("?"),
                a["state"].as_str().unwrap_or("?"),
                a["pushed"].as_u64().unwrap_or(0),
                a["retrying"].as_u64().unwrap_or(0),
                a["failed"].as_u64().unwrap_or(0)
            )
        }));
    }
    // The same config warnings as the inline path (t28e R1-7).
    lines.extend(
        warnings
            .iter()
            .map(|w| format!("  warning: {}: {}", w.account, w.message)),
    );
    if !ok {
        lines.push("  see `muster sync --status` for details".to_owned());
    }
    let mut json = data.clone();
    json["via"] = json!("daemon");
    json["warnings"] = warnings
        .iter()
        .map(|w| json!({ "account": w.account, "message": w.message }))
        .collect();
    (Output::new(lines.join("\n"), json), if ok { 0 } else { 3 })
}

fn account_json(
    provider: &str,
    account_id: &str,
    label: Option<&str>,
    row: Option<&SyncAccount>,
    now: Timestamp,
) -> Value {
    let rate = row.and_then(|r| r.rate_limited_at(now));
    json!({
        "provider": provider,
        "account_id": account_id,
        "label": label,
        "auth": row.map_or("unknown", |r| r.auth_state.as_str()),
        "last_sync": row.and_then(SyncAccount::last_sync).map(|t| t.to_string()),
        "last_pull": row.and_then(|r| r.last_pull_at).map(|t| t.to_string()),
        "last_full_reconcile": row.and_then(|r| r.last_full_at).map(|t| t.to_string()),
        "last_push": row.and_then(|r| r.last_push_at).map(|t| t.to_string()),
        "rate_limited_until": rate.map(|t| t.to_string()),
        "rate_limited_secs": rate.map(|t| t.as_second() - now.as_second()),
        "last_error": row.and_then(|r| r.last_error.clone()),
    })
}

fn task_label(store: &Store, entity_id: &str) -> String {
    TaskId::parse(entity_id)
        .ok()
        .and_then(|id| TasksRepo::get(store.connection(), id).ok().flatten())
        .map_or_else(
            || entity_id.to_owned(),
            |t| format!("#{} {}", t.display_id.get(), t.title),
        )
}

/// `muster sync --status [--json]`: persisted health, no network.
pub fn status(paths: &MusterPaths, daemon_connected: bool) -> Result<Output, CliError> {
    let (store, _) = bootstrap::bootstrap(paths)?;
    let config = bootstrap::load_config(paths)?;
    let now = Timestamp::now();
    let health: SyncHealth = SyncRepo::health(store.connection())?;
    let rows: BTreeMap<(String, String), &SyncAccount> = health
        .accounts
        .iter()
        .map(|a| ((a.provider.clone(), a.account_id.clone()), a))
        .collect();

    let skips = github_skips(&store);
    // Live outbox drain leases: another process is sending this account's ops (P-62).
    let leases: BTreeMap<(String, String), (String, Timestamp)> =
        SyncRepo::live_drain_locks(store.connection(), now)?
            .into_iter()
            .map(|(p, a, owner, until)| ((p, a), (owner, until)))
            .collect();
    let mut accounts = Vec::new();
    let mut lines = vec!["Accounts".to_owned()];
    let cfg = configured(&config);
    if cfg.is_empty() {
        lines.push(
            "  none configured ([integrations.<provider>.accounts.<id>] in config.toml)".to_owned(),
        );
    }
    for (provider, id, enabled, label) in &cfg {
        let row = rows.get(&(provider.clone(), id.clone())).copied();
        let mut j = account_json(provider, id, label.as_deref(), row, now);
        j["enabled"] = json!(enabled);
        let mut line = format!(
            "  {provider}/{id}{}  auth {}  last sync {}",
            if *enabled { "" } else { " (disabled)" },
            j["auth"].as_str().unwrap_or("unknown"),
            ago(now, row.and_then(SyncAccount::last_sync)),
        );
        if let Some(secs) = j["rate_limited_secs"].as_i64() {
            line.push_str(&format!("  rate-limited ({} left)", countdown(secs)));
        }
        if let Some(e) = j["last_error"].as_str() {
            line.push_str(&format!("  last error: {e}"));
        }
        if let Some((owner, until)) = leases.get(&(provider.clone(), id.clone())) {
            line.push_str(&format!(
                "  busy: outbox draining elsewhere ({owner}) for {}",
                countdown(until.as_second() - now.as_second())
            ));
            j["drain_lease"] = json!({ "owner": owner, "until": until.to_string() });
        }
        lines.push(line);
        let skipped: &[GithubSkip] = if provider == "github" {
            skips.get(id).map_or(&[], Vec::as_slice)
        } else {
            &[]
        };
        for s in skipped {
            lines.push(format!(
                "    skipped {} ({} ago): {}",
                s.source,
                countdown(now.as_second() - s.skipped_at.as_second()),
                s.message
            ));
        }
        if !skipped.is_empty() {
            j["skipped"] = skipped
                .iter()
                .map(|s| {
                    json!({
                        "source": s.source,
                        "message": s.message,
                        "at": s.skipped_at.to_string(),
                    })
                })
                .collect();
        }
        accounts.push(j);
    }

    lines.push(format!(
        "Outbox: {} pending, {} in flight, {} failed",
        health.pending, health.in_flight, health.failed
    ));
    let mut ops = Vec::new();
    for op in &health.ops {
        let target = task_label(&store, &op.entity_id);
        let next = op
            .next_retry_at
            .filter(|t| *t > now)
            .map(|t| t.as_second() - now.as_second());
        let mut line = format!(
            "  {}  {}/{}  {}  {}  {}  attempts {}",
            op.id,
            op.provider,
            op.account_key(),
            op.operation,
            target,
            op.status.as_str(),
            op.attempts
        );
        if let Some(n) = next {
            line.push_str(&format!("  next retry in {}", countdown(n)));
        }
        if let Some(e) = &op.last_error {
            line.push_str(&format!("  {e}"));
        }
        lines.push(line);
        ops.push(json!({
            "id": op.id,
            "provider": op.provider,
            "account_id": op.account_id,
            "operation": op.operation,
            "entity_type": op.entity_type,
            "entity_id": op.entity_id,
            "target": target,
            "status": op.status.as_str(),
            "attempts": op.attempts,
            "retries": op.retries,
            "next_retry_at": op.next_retry_at.map(|t| t.to_string()),
            "next_retry_secs": next,
            "last_error": op.last_error,
            "created_at": op.created_at.to_string(),
            "payload": op.payload(),
        }));
    }
    lines.push(format!("Conflicts: {}", health.conflicts.len()));
    let mut conflicts = Vec::new();
    for c in &health.conflicts {
        lines.push(format!(
            "  {}  {}  {}  (Keep Local / Keep Remote in Settings > Sync)",
            c.id,
            task_label(&store, &c.entity_id),
            c.summary
        ));
        conflicts.push(json!({
            "id": c.id,
            "provider": c.provider,
            "account_id": c.account_id,
            "outbox_id": c.outbox_id,
            "entity_id": c.entity_id,
            "summary": c.summary,
            "detected_at": c.detected_at.to_string(),
        }));
    }
    let calendars = calendar_lines(&health, &mut lines);
    if daemon_connected {
        lines.push(
            "Daemon: running (runs sync on its cadence; `muster sync` delegates to it)".to_owned(),
        );
    }
    Ok(Output::new(
        lines.join("\n"),
        json!({
            "accounts": accounts,
            "outbox": {
                "pending": health.pending,
                "in_flight": health.in_flight,
                "failed": health.failed,
                "ops": ops,
            },
            "conflicts": conflicts,
            "calendars": calendars,
            "daemon": { "connected": daemon_connected },
        }),
    ))
}

/// Mirrored calendars (Google / ICS) with their flags, for `muster sync --status` (ticket 17).
fn calendar_lines(health: &SyncHealth, lines: &mut Vec<String>) -> Vec<serde_json::Value> {
    if health.calendars.is_empty() {
        return Vec::new();
    }
    lines.push(format!("Calendars: {}", health.calendars.len()));
    health
        .calendars
        .iter()
        .map(|c| {
            let flags = [
                (c.enabled, "enabled", "disabled"),
                (c.visible, "visible", "hidden"),
                (c.blocks_planner, "blocks planner", "free for planner"),
                (!c.read_only, "writable", "read-only"),
            ]
            .iter()
            .map(|(on, yes, no)| if *on { *yes } else { *no })
            .collect::<Vec<_>>()
            .join(", ");
            lines.push(format!(
                "  {}/{}  {}  ({})",
                c.provider,
                c.account_id.as_deref().unwrap_or("-"),
                c.name,
                flags
            ));
            json!({
                "id": c.id,
                "provider": c.provider,
                "account_id": c.account_id,
                "external_id": c.external_id,
                "name": c.name,
                "primary": c.is_primary,
                "enabled": c.enabled,
                "visible": c.visible,
                "blocks_planner": c.blocks_planner,
                "read_only": c.read_only,
            })
        })
        .collect()
}

/// `muster auth status [--json]`: credential presence (never values) and auth health.
pub fn auth_status(
    paths: &MusterPaths,
    secrets: &std::sync::Arc<dyn SecretStore>,
) -> Result<Output, CliError> {
    let (store, _) = bootstrap::bootstrap(paths)?;
    let config = bootstrap::load_config(paths)?;
    let health = secrets.health();
    let rows: BTreeMap<(String, String), SyncAccount> =
        SyncRepo::list_accounts(store.connection())?
            .into_iter()
            .map(|a| ((a.provider.clone(), a.account_id.clone()), a))
            .collect();
    let mut lines = vec![format!("Secret store: {} - {}", health.kind, health.detail)];
    let mut accounts = Vec::new();
    let cfg = configured(&config);
    if cfg.is_empty() {
        lines.push("No integrations configured.".to_owned());
    }
    for (provider, id, enabled, label) in cfg {
        let key = token_key(&provider, &id);
        let credential = match secrets.get(&key) {
            // Read-only ICS subscriptions need no credential (ticket 17).
            _ if provider == "ics" => "not needed",
            Ok(Some(s)) if !s.is_empty() => "present",
            Ok(_) => "missing",
            Err(_) => "error",
        };
        let auth = rows
            .get(&(provider.clone(), id.clone()))
            .map_or("unknown", |r| r.auth_state.as_str());
        let last_error = rows
            .get(&(provider.clone(), id.clone()))
            .and_then(|r| r.last_error.clone());
        lines.push(format!(
            "  {provider}/{id}{}  credential {credential} (key `{key}`)  auth {auth}",
            if enabled { "" } else { " (disabled)" }
        ));
        accounts.push(json!({
            "provider": provider,
            "account_id": id,
            "label": label,
            "enabled": enabled,
            "key": key,
            "credential": credential,
            "auth": auth,
            "last_error": last_error,
        }));
    }
    Ok(Output::new(
        lines.join("\n"),
        json!({
            "store": { "kind": health.kind, "ok": health.ok, "detail": health.detail },
            "service": muster_sync::secrets::SERVICE,
            "accounts": accounts,
        }),
    ))
}

#[cfg(test)]
mod tests {
    use muster_sync::{AccountReport, SyncReport};

    use super::{delegated_output, report_lines};

    fn account(provider: &str, pulled: usize) -> AccountReport {
        AccountReport {
            provider: provider.to_owned(),
            account_id: "work".to_owned(),
            state: "ok".to_owned(),
            pulled: Some(pulled),
            ..AccountReport::default()
        }
    }

    /// Ticket 28 P-73: calendar accounts report the events they listed, not task counts that
    /// are always `+0 new, 0 updated`; task providers keep the task counts.
    #[test]
    fn p73_calendar_accounts_report_events_not_task_counts() {
        let report = SyncReport {
            accounts: vec![
                account("google", 12),
                account("ics", 1),
                account("github", 3),
            ],
        };
        let lines = report_lines(&report);
        assert!(
            lines[0].starts_with("google/work: ok; pulled 12 events; outbox"),
            "{lines:?}"
        );
        assert!(
            lines[1].starts_with("ics/work: ok; pulled 1 event; outbox"),
            "{lines:?}"
        );
        assert!(
            lines[2].contains("pulled 3 (+0 new, 0 updated, 0 closed)"),
            "{lines:?}"
        );
        assert!(lines.iter().take(2).all(|l| !l.contains("new,")));
    }

    /// t28e R1-7: `muster sync` delegated to the daemon prints (and `--json` carries) the same
    /// config warnings as the inline run.
    #[test]
    fn r1_7_delegated_sync_prints_the_config_warnings() {
        let data = serde_json::json!({
            "ok": true,
            "message": "synced 1 account(s)",
            "report": { "accounts": [] },
        });
        let warnings = [muster_sync::config_check::ConfigWarning {
            account: "google/alpha".to_owned(),
            message: "routes to workspace `acme`, which does not exist".to_owned(),
        }];
        let (out, code) = delegated_output(&data, &warnings);
        assert_eq!(code, 0);
        assert!(
            out.human
                .contains("  warning: google/alpha: routes to workspace `acme`"),
            "{}",
            out.human
        );
        assert_eq!(out.json["via"], "daemon");
        assert_eq!(out.json["warnings"][0]["account"], "google/alpha");
        let (out, _) = delegated_output(&data, &[]);
        assert!(!out.human.contains("warning"));
        assert_eq!(out.json["warnings"], serde_json::json!([]));
    }
}
