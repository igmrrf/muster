//! AI credentials and diagnostics (SPEC §10, §14):
//!
//! - `muster auth ai` lists every provider's credential source (env / Keychain / none) and
//!   the resolved provider / model per feature.
//! - `muster auth ai <provider> [--no-verify]` reads an API key from stdin (hidden on a
//!   terminal), verifies it against the provider's model-list endpoint (no tokens spent) and
//!   stores it in the Keychain as `ai_<id>_api_key`.
//! - `muster doctor` gets an `ai` section: credentials, routing and this month's budget,
//!   without inference calls and without reading env values (presence only).
//! - [`preview_output`] renders the `--preview` inspector for the AI summary and
//!   interactive commands.
//!
//! Synchronous: network work runs inside `muster_ai::session::verify_blocking`.

use std::collections::BTreeMap;
use std::sync::Mutex;

use jiff::Timestamp;
use jiff::tz::TimeZone;
use muster_ai::budget::{self, BudgetLevel, human_tokens};
use muster_ai::credentials::{self, CredentialSource, EnvSource};
use muster_ai::preset::{self, AuthMode, ProviderSpec};
use muster_ai::route::{self, Feature, Overrides};
use muster_ai::{Prepared, secret_key};
use muster_core::config::AiConfig;
use muster_core::{MusterPaths, SecretString};
use muster_sync::secrets::{SecretError, SecretStore, StoreHealth};
use serde_json::{Value, json};

use crate::doctor::{Check, Status};
use crate::error::CliError;
use crate::output::Output;

/// Environment view that only knows *whether* a variable is set (doctor never reads values).
#[derive(Debug, Clone, Default)]
pub struct PresenceEnv(std::collections::BTreeSet<String>);

impl PresenceEnv {
    /// Probe every provider env var named by `ai` with `lookup` (presence only).
    pub fn probe(ai: &AiConfig, lookup: &dyn Fn(&str) -> bool) -> Self {
        Self(
            preset::all_specs(ai)
                .into_iter()
                .filter_map(|(_, s)| s.ok().and_then(|s| s.env_var))
                .filter(|v| lookup(v))
                .collect(),
        )
    }
}

impl EnvSource for PresenceEnv {
    fn var(&self, name: &str) -> Option<SecretString> {
        self.0
            .contains(name)
            .then(|| SecretString::new("[present]"))
    }
}

/// Memoizes `get` so one report reads each Keychain item at most once.
struct CachedStore<'a> {
    inner: &'a dyn SecretStore,
    cache: Mutex<BTreeMap<String, Result<Option<SecretString>, SecretError>>>,
}

impl<'a> CachedStore<'a> {
    fn new(inner: &'a dyn SecretStore) -> Self {
        Self {
            inner,
            cache: Mutex::new(BTreeMap::new()),
        }
    }
}

impl SecretStore for CachedStore<'_> {
    fn kind(&self) -> &'static str {
        self.inner.kind()
    }
    fn get(&self, key: &str) -> Result<Option<SecretString>, SecretError> {
        let mut cache = self
            .cache
            .lock()
            .map_err(|_| SecretError::Unavailable("poisoned".into()))?;
        cache
            .entry(key.to_owned())
            .or_insert_with(|| self.inner.get(key))
            .clone()
    }
    fn set(&self, key: &str, value: &SecretString) -> Result<(), SecretError> {
        self.inner.set(key, value)
    }
    fn delete(&self, key: &str) -> Result<(), SecretError> {
        self.inner.delete(key)
    }
    fn health(&self) -> StoreHealth {
        self.inner.health()
    }
}

fn store_label(kind: &str) -> String {
    if kind == "keychain" {
        "the macOS Keychain".to_owned()
    } else {
        format!("the {kind} secret store")
    }
}

/// `muster auth ai [provider] [--no-verify]`. `read_key` supplies the pasted key (stdin).
pub fn auth_ai(
    paths: &MusterPaths,
    provider: Option<&str>,
    no_verify: bool,
    secrets: &dyn SecretStore,
    env: &dyn EnvSource,
    read_key: &mut dyn FnMut(&ProviderSpec) -> Result<String, CliError>,
) -> Result<Output, CliError> {
    let config = crate::bootstrap::load_config(paths)?;
    let ai = &config.config.ai;
    let Some(id) = provider else {
        return Ok(ai_status(ai, env, secrets));
    };
    let spec = preset::resolve_spec(ai, id).map_err(|e| {
        let known: Vec<String> = preset::all_specs(ai)
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        CliError::user(e.to_string()).with_hint(format!("known providers: {}", known.join(", ")))
    })?;
    if spec.auth == AuthMode::None {
        let human = format!(
            "`{}` uses auth = \"none\": no API key is needed ({}).",
            spec.id, spec.base_url
        );
        return Ok(Output::new(
            human,
            json!({ "provider": spec.id, "auth": "none", "stored": false }),
        ));
    }
    let raw = read_key(&spec)?;
    let key = SecretString::new(raw.trim().to_owned());
    if key.is_empty() {
        return Err(CliError::user("no API key entered; nothing stored"));
    }
    let verified = if no_verify {
        false
    } else {
        match muster_ai::session::verify_blocking(&spec, Some(&key)) {
            Ok(()) => true,
            Err(e) if e.is_auth() => {
                return Err(CliError::user(format!(
                    "{} rejected the key ({e}); nothing stored",
                    spec.display_name
                ))
                .with_hint(format!(
                    "check the key, then re-run `muster auth ai {}`",
                    spec.id
                )));
            }
            Err(e) => {
                return Err(CliError::sync(format!(
                    "could not verify the key with {} ({e}); nothing stored",
                    spec.display_name
                ))
                .with_hint(format!(
                    "retry when online, or store it unchecked with `muster auth ai {} --no-verify`",
                    spec.id
                )));
            }
        }
    };
    let account = secret_key(&spec.id);
    secrets
        .set(&account, &key)
        .map_err(|e| CliError::internal(format!("cannot store `{account}`: {e}")))?;
    let env_override = spec.env_var.clone().filter(|v| env.present(v));
    let mut human = format!(
        "Stored the {} API key as `{account}` in {}{}.",
        spec.display_name,
        store_label(secrets.kind()),
        if verified {
            format!(" (verified against {})", spec.base_url)
        } else {
            " (not verified: --no-verify)".to_owned()
        }
    );
    if let Some(var) = &env_override {
        human.push_str(&format!(
            "\nNote: {var} is set in the environment and takes precedence over the stored key."
        ));
    }
    Ok(Output::new(
        human,
        json!({
            "provider": spec.id,
            "account": account,
            "store": secrets.kind(),
            "stored": true,
            "verified": verified,
            "env_override": env_override,
        }),
    ))
}

fn credential_json(src: &CredentialSource) -> Value {
    match src {
        CredentialSource::Env(var) => json!({ "source": "env", "var": var }),
        CredentialSource::Store(kind) => json!({ "source": kind }),
        CredentialSource::NotRequired => json!({ "source": "not_required" }),
        CredentialSource::Missing => json!({ "source": "none" }),
        CredentialSource::Error(e) => json!({ "source": "error", "detail": e }),
    }
}

/// One routing row: `(feature, Ok((provider, model, effort)) | Err(reason))`.
type RouteRow = (
    Feature,
    Result<(String, String, &'static str), route::RouteError>,
);

/// Per-feature routing rows.
fn routing(ai: &AiConfig, env: &dyn EnvSource, secrets: &dyn SecretStore) -> Vec<RouteRow> {
    Feature::ALL
        .into_iter()
        .map(|f| {
            let r = route::route(ai, f, &Overrides::default(), env, secrets)
                .map(|r| (r.spec.id, r.model, r.effort.as_str()));
            (f, r)
        })
        .collect()
}

/// `muster auth ai` without a provider.
#[must_use]
pub fn ai_status(ai: &AiConfig, env: &dyn EnvSource, secrets: &dyn SecretStore) -> Output {
    let secrets = CachedStore::new(secrets);
    let mut lines = vec![format!(
        "AI provider setting: {}{}",
        ai.provider,
        if ai.enabled {
            ""
        } else {
            " (ai.enabled = false)"
        }
    )];
    let mut providers = Vec::new();
    for (id, spec) in preset::all_specs(ai) {
        match spec {
            Ok(spec) => {
                let cred = credentials::resolve(&spec, env, &secrets).source;
                lines.push(format!(
                    "  {:<11} {:<14} {:<22} model {}",
                    spec.id,
                    spec.kind.as_str(),
                    cred.label(),
                    spec.default_model
                        .as_deref()
                        .unwrap_or("(set default_model)")
                ));
                providers.push(json!({
                    "id": spec.id,
                    "kind": spec.kind.as_str(),
                    "credential": credential_json(&cred),
                    "default_model": spec.default_model,
                    "base_url": spec.base_url,
                    "count_toward_budget": spec.count_toward_budget,
                }));
            }
            Err(e) => {
                lines.push(format!("  {id:<11} invalid: {e}"));
                providers.push(json!({ "id": id, "error": e.to_string() }));
            }
        }
    }
    lines.push("Routing:".to_owned());
    let mut features = Vec::new();
    for (f, r) in routing(ai, env, &secrets) {
        match r {
            Ok((p, m, effort)) => {
                lines.push(format!("  {:<10} {p} / {m} / {effort}", f.key()));
                features.push(
                    json!({ "feature": f.key(), "provider": p, "model": m, "effort": effort }),
                );
            }
            Err(e) => {
                lines.push(format!("  {:<10} inactive: {e}", f.key()));
                features.push(json!({ "feature": f.key(), "error": e.to_string() }));
            }
        }
    }
    lines.push("Store a key: muster auth ai <provider> (reads the key from stdin).".to_owned());
    Output::new(
        lines.join("\n"),
        json!({ "provider": ai.provider, "enabled": ai.enabled, "providers": providers, "features": features }),
    )
}

/// The `ai` section of `muster doctor` (no inference calls; env presence only).
pub fn doctor_checks(
    paths: &MusterPaths,
    lookup: &dyn Fn(&str) -> bool,
    secrets: &dyn SecretStore,
) -> Vec<Check> {
    let check = |name: String, status: Status, detail: String| Check {
        group: "ai",
        name,
        status,
        detail,
    };
    let ai = match std::fs::read_to_string(paths.config_file()) {
        Ok(text) => muster_core::Config::parse_toml(&text, "config.toml")
            .map(|c| c.ai)
            .unwrap_or_default(),
        Err(_) => AiConfig::default(),
    };
    let env = PresenceEnv::probe(&ai, lookup);
    let secrets = CachedStore::new(secrets);
    let mut out = Vec::new();
    for (id, spec) in preset::all_specs(&ai) {
        match spec {
            Ok(spec) => {
                let cred = credentials::resolve(&spec, &env, &secrets).source;
                let status = match &cred {
                    CredentialSource::Env(_) | CredentialSource::Store(_) => Status::Ok,
                    CredentialSource::Error(_) => Status::Warn,
                    _ => Status::Info,
                };
                let detail = match &cred {
                    CredentialSource::Env(var) => format!("env {var} ([REDACTED])"),
                    CredentialSource::Store(kind) => {
                        format!(
                            "{} `{}` ([REDACTED])",
                            if *kind == "keychain" {
                                "Keychain"
                            } else {
                                kind
                            },
                            secret_key(&spec.id)
                        )
                    }
                    CredentialSource::NotRequired => format!("auth = none ({})", spec.base_url),
                    CredentialSource::Missing => "none".to_owned(),
                    CredentialSource::Error(e) => format!("cannot read: {e}"),
                };
                out.push(check(format!("credential {}", spec.id), status, detail));
            }
            Err(e) => out.push(check(format!("provider {id}"), Status::Warn, e.to_string())),
        }
    }
    for (f, r) in routing(&ai, &env, &secrets) {
        let (status, detail) = match r {
            Ok((p, m, effort)) => (Status::Ok, format!("{p} / {m} / {effort}")),
            Err(route::RouteError::NoProvider | route::RouteError::Disabled) => {
                (Status::Info, format!("inactive: {}", r_err_short(&ai)))
            }
            Err(route::RouteError::FeatureDisabled(_)) => (Status::Info, "disabled".to_owned()),
            Err(e) => (Status::Warn, e.to_string()),
        };
        out.push(check(format!("feature {}", f.key()), status, detail));
    }
    out.push(budget_check(paths, &ai));
    out
}

fn r_err_short(ai: &AiConfig) -> String {
    if ai.enabled {
        "no AI provider configured (muster auth ai <provider>)".to_owned()
    } else {
        "ai.enabled = false".to_owned()
    }
}

fn budget_check(paths: &MusterPaths, ai: &AiConfig) -> Check {
    let mk = |status, detail| Check {
        group: "ai",
        name: "monthly budget".to_owned(),
        status,
        detail,
    };
    let Some(conn) = crate::doctor::open_read_only(&paths.db_file()) else {
        return mk(Status::Info, "no database yet".to_owned());
    };
    let since = budget::month_start(Timestamp::now(), &TimeZone::system());
    match muster_store::AiRepo::totals_since(&conn, since) {
        Ok(totals) => {
            let s = budget::status(&totals, ai.monthly_token_budget, ai.cache_read_weight);
            let local: u64 = totals
                .iter()
                .filter(|t| !t.counts_toward_budget)
                .map(|t| t.input_tokens + t.output_tokens)
                .sum();
            let detail = format!(
                "{} / {} weighted cloud tokens this month ({}%){}",
                human_tokens(s.used),
                human_tokens(s.budget),
                s.percent(),
                if local > 0 {
                    format!("; {} local tokens (not counted)", human_tokens(local))
                } else {
                    String::new()
                }
            );
            let status = match s.level {
                BudgetLevel::Ok => Status::Info,
                BudgetLevel::Warn(_) | BudgetLevel::Exceeded(_) => Status::Warn,
            };
            mk(status, detail)
        }
        Err(_) => mk(
            Status::Info,
            "usage unavailable until the database migrates (next open)".to_owned(),
        ),
    }
}

/// `--preview` inspector output for an AI command (summaries and interactive features call this
/// before sending).
#[must_use]
pub fn preview_output(prepared: &Prepared) -> Output {
    let mut lines = vec![prepared.pill()];
    if let Some(banner) = prepared.budget.banner() {
        lines.push(format!("! {banner}"));
    }
    if let Some(reason) = &prepared.consent {
        lines.push(format!(
            "Consent required before sending: {} (run in the TUI to confirm)",
            reason.headline()
        ));
    }
    for (ws, why) in &prepared.scope.excluded {
        lines.push(format!(
            "Excluded (local only): {} - {}",
            ws.name,
            why.label()
        ));
    }
    lines.push(String::new());
    lines.push(prepared.preview());
    Output::new(
        lines.join("\n"),
        json!({
            "pill": prepared.pill(),
            "provider": prepared.route.spec.id,
            "model": prepared.route.model,
            "url": prepared.url(),
            "body": prepared.body(),
            "consent_required": prepared.consent.is_some(),
            "budget": {
                "used": prepared.budget.used,
                "budget": prepared.budget.budget,
                "percent": prepared.budget.percent(),
            },
            "excluded": prepared.scope.excluded.iter().map(|(w, why)| json!({"workspace": w.name, "reason": why.label()})).collect::<Vec<_>>(),
        }),
    )
}

/// Read a key from stdin; on a terminal the prompt goes to stderr and echo is turned off.
pub fn read_key_from_stdin(spec: &ProviderSpec) -> Result<String, CliError> {
    use std::io::{BufRead as _, IsTerminal as _, Write as _};
    let stdin = std::io::stdin();
    let tty = stdin.is_terminal();
    if tty {
        eprint!(
            "Paste the {} API key{} (input hidden), then press Enter: ",
            spec.display_name,
            spec.env_var
                .as_deref()
                .map(|v| format!(" ({})", crate::output::shown_line(v)))
                .unwrap_or_default()
        );
        let _ = std::io::stderr().flush();
        set_echo(false);
    }
    let mut line = String::new();
    let res = stdin.lock().read_line(&mut line);
    if tty {
        set_echo(true);
        eprintln!();
    }
    res.map_err(|e| CliError::user(format!("cannot read the key from stdin: {e}")))?;
    Ok(line)
}

fn set_echo(on: bool) {
    let _ = std::process::Command::new("stty")
        .arg(if on { "echo" } else { "-echo" })
        .stdin(std::process::Stdio::inherit())
        .status();
}

#[cfg(test)]
mod tests {
    use super::*;
    use muster_ai::MapEnv;
    use muster_sync::secrets::MemoryStore;

    #[test]
    fn presence_env_never_exposes_values() {
        let lookup = |k: &str| k == "ANTHROPIC_API_KEY";
        let env = PresenceEnv::probe(&AiConfig::default(), &lookup);
        assert_eq!(env.var("ANTHROPIC_API_KEY").unwrap().expose(), "[present]");
        assert!(env.var("OPENAI_API_KEY").is_none());
    }

    #[test]
    fn status_lists_sources_and_routing() {
        let ai = AiConfig::default();
        let store = MemoryStore::with(&[("ai_gemini_api_key", "g-key-secret")]);
        let out = ai_status(
            &ai,
            &MapEnv::with(&[("OPENAI_API_KEY", "o-key-secret")]),
            &store,
        );
        assert!(out.human.contains("env (OPENAI_API_KEY)"), "{}", out.human);
        assert!(out.human.contains("memory store"));
        assert!(!out.human.contains("secret"), "{}", out.human);
        // auto picks openai (env) before gemini, with openai's shipped default model.
        assert!(out.human.contains("gpt-5.1"), "{}", out.human);
        assert!(!out.human.contains("no model configured"), "{}", out.human);
        let text = out.json.to_string();
        assert!(!text.contains("o-key-secret") && !text.contains("g-key-secret"));
    }

    #[test]
    fn preview_output_shows_pill_exclusions_and_redacted_request() {
        use muster_ai::budget::Trigger;
        use muster_ai::privacy::Limits;
        use muster_ai::session::{PrepareInput, prepare, test_prompt};
        use muster_core::{Context, DisplayId, Task, Workspace, WorkspaceKind};
        let now = jiff::Timestamp::UNIX_EPOCH;
        let personal =
            Workspace::new("Personal", "personal", WorkspaceKind::Personal, None, now).unwrap();
        let acme = Workspace::new("Acme", "acme", WorkspaceKind::Company, None, now).unwrap();
        let tasks = vec![
            Task::new(DisplayId::new(1).unwrap(), "Water plants", personal.id, now).unwrap(),
            Task::new(DisplayId::new(2).unwrap(), "ACME-SECRET", acme.id, now).unwrap(),
        ];
        let env = MapEnv::with(&[("ANTHROPIC_API_KEY", "sk-ant-preview-test-key")]);
        let store = MemoryStore::new();
        let p = prepare(
            &PrepareInput {
                cfg: &AiConfig::default(),
                feature: Feature::Brief,
                overrides: &Overrides::default(),
                env: &env,
                secrets: &store,
                workspaces: &[personal, acme],
                context: &Context::All,
                context_label: "All",
                tasks: &tasks,
                events: &[],
                grants: &[],
                month_usage: &[],
                trigger: Trigger::OnDemand,
                allow_once: false,
                limits: Limits::default(),
            },
            test_prompt(),
        )
        .unwrap();
        let out = preview_output(&p);
        assert!(
            out.human
                .starts_with("AI · Anthropic · Personal · 1 workspace excluded")
        );
        assert!(
            out.human
                .contains("Consent required before sending: First AI request")
        );
        assert!(out.human.contains("Excluded (local only): Acme - AI off"));
        assert!(out.human.contains("x-api-key: [REDACTED]"));
        assert!(out.human.contains("Water plants"));
        let all = format!("{}{}", out.human, out.json);
        assert!(!all.contains("ACME-SECRET") && !all.contains("sk-ant-preview-test-key"));
        assert_eq!(out.json["consent_required"], true);
        assert_eq!(out.json["provider"], "anthropic");
    }
}
