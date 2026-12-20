//! `muster add --ai` and `muster plan --ai` (SPEC §10.1, §14; ticket 24).
//!
//! Both reuse ticket 22's [`muster_ai::session::prepare`] (routing, privacy scope, budget,
//! consent) and then add the feature question. `--preview` prints the exact redacted request
//! and sends nothing. Otherwise the call runs on the AI crate's private blocking runtime
//! (this crate never builds one), the usage row is logged, and the reply is validated:
//!
//! - `add --ai`: the validated task is rewritten as canonical quick-add text and saved through
//!   the normal `add` path (unknown entities still need `--create`). A workspace with
//!   `ai = false` (or pinned to another provider) is refused before anything is sent.
//! - `plan --ai`: the reply must pass `validate_proposal` against the same planner input as the
//!   deterministic proposal. Any send failure, refusal, schema error or invariant violation
//!   falls back to the deterministic proposal (printed, exit 0) and nothing is applied, even
//!   with `--apply`.
//!
//! Consent cannot be asked non-interactively: when the provider / workspace set has no consent
//! yet, the command stops with a hint to confirm it once in the TUI (or to inspect the request
//! with `--preview`).

use jiff::Timestamp;
use muster_ai::budget::{Gate, Trigger};
use muster_ai::features::{self, parse, plan};
use muster_ai::privacy::{Limits, Scope};
use muster_ai::route::{Feature, Overrides};
use muster_ai::session::{self, PrepareInput, Prepared, Prompt};
use muster_ai::{CancelToken, ChatResponse, EnvSource};
use muster_core::{Config, Context, Event, Task, WorkspaceId};
use muster_store::{AiRepo, Store, TagsRepo, WorkspacesRepo};
use muster_sync::SecretStore;
use serde_json::json;

use crate::error::CliError;
use crate::output::{Clock, Output};

/// One-shot AI options shared by `add --ai` and `plan --ai`.
#[derive(Debug, Clone, Default)]
pub struct AiOptions {
    pub provider: Option<String>,
    pub model: Option<String>,
    pub preview: bool,
}

impl AiOptions {
    fn overrides(&self) -> Overrides {
        Overrides {
            provider: self.provider.clone(),
            model: self.model.clone(),
        }
    }
}

/// Credentials for a call (process env + the default secret store in the binary; fakes in
/// tests).
#[derive(Clone, Copy)]
pub struct AiEnv<'a> {
    pub env: &'a dyn EnvSource,
    pub secrets: &'a dyn SecretStore,
}

#[allow(clippy::too_many_arguments)]
fn prepare_call(
    store: &Store,
    config: &Config,
    feature: Feature,
    prompt: Prompt,
    tasks: &[Task],
    events: &[Event],
    opts: &AiOptions,
    ai: AiEnv<'_>,
    clock: &Clock,
) -> Result<Prepared, CliError> {
    let conn = store.connection();
    let workspaces = WorkspacesRepo::list(conn)?;
    let grants = AiRepo::consents(conn)?;
    let usage = session::month_totals(conn, clock.now, &clock.tz)?;
    let overrides = opts.overrides();
    let input = PrepareInput {
        cfg: &config.ai,
        feature,
        overrides: &overrides,
        env: ai.env,
        secrets: ai.secrets,
        workspaces: &workspaces,
        context: &Context::All,
        context_label: "All",
        tasks,
        events,
        grants: &grants,
        month_usage: &usage,
        trigger: Trigger::OnDemand,
        allow_once: false,
        limits: Limits::default(),
    };
    session::prepare(&input, prompt).map_err(|e| {
        CliError::user(e.to_string())
            .with_hint("check `muster auth ai` and the workspace `ai` settings (docs/ai.md)")
    })
}

/// Consent / budget checks, then send and log the usage row.
fn send(store: &Store, config: &Config, prepared: &Prepared) -> Result<ChatResponse, CliError> {
    if let Some(reason) = &prepared.consent {
        return Err(
            CliError::user(format!("AI consent needed first: {}", reason.headline())).with_hint(
                "confirm it once in the TUI (any AI action, or Settings > AI `t`), or inspect the \
             request with --preview",
            ),
        );
    }
    if prepared.gate == Gate::NeedsAllowOnce {
        return Err(
            CliError::user("monthly AI budget reached: nothing was sent".to_owned())
                .with_hint("raise ai.monthly_token_budget, or use \"Allow once\" in the TUI"),
        );
    }
    let resp = session::run_blocking(prepared, &mut |_| {}, &CancelToken::new()).map_err(|e| {
        if e.is_network() {
            CliError::sync(format!("AI request failed: {e}"))
        } else {
            CliError::user(format!("AI request failed: {e}"))
        }
    })?;
    AiRepo::record_usage(
        store.connection(),
        &prepared.usage_row(&config.ai, &resp),
        Timestamp::now(),
    )?;
    Ok(resp)
}

fn preview(prepared: &Prepared, note: &str) -> Output {
    let mut out = crate::ai::preview_output(prepared);
    out.human = format!("{note}\n{}", out.human);
    out.json["sent"] = json!(false);
    out
}

fn excluded_reason(scope: &Scope, ws: WorkspaceId) -> Option<String> {
    scope
        .excluded
        .iter()
        .find(|(e, _)| e.id == ws)
        .map(|(e, why)| format!("{} ({})", e.name, why.label()))
}

/// `muster add --ai "<text>" [--provider] [--model] [--preview] [--create]`.
pub fn add(
    store: &mut Store,
    config: &Config,
    text: &str,
    create: bool,
    opts: &AiOptions,
    ai: AiEnv<'_>,
) -> Result<Output, CliError> {
    let clock = Clock::system();
    let conn = store.connection();
    let workspaces = WorkspacesRepo::list(conn)?;
    // The deterministic parse runs first: its @workspace decides whether AI may be used.
    let parsed = crate::tasks::parse_against_store(store, text)?;
    let target = workspaces
        .iter()
        .find(|w| w.slug.eq_ignore_ascii_case(&parsed.workspace));
    if let Some(ws) = target
        && !ws
            .resolve_settings_in(&workspaces)
            .is_ok_and(|s| s.ai_enabled)
    {
        return Err(CliError::user(format!(
            "AI parsing declined: @{} has ai = false; nothing was sent",
            ws.slug
        ))
        .with_hint("drop --ai (the deterministic parser always runs), or allow AI for that workspace in Settings > Workspaces"));
    }
    let mut prepared = prepare_call(
        store,
        config,
        Feature::Parse,
        parse::prompt(),
        &[],
        &[],
        opts,
        ai,
        &clock,
    )?;
    // Fail closed (SPEC §10.2): the target workspace must be in this call's eligible scope
    // (`ai = true` and any `ai_provider` pin equal to the routed provider).
    let Some(target) = target else {
        return Err(CliError::user(format!(
            "AI parsing declined: @{} is not an existing workspace; nothing was sent",
            parsed.workspace
        ))
        .with_hint("create the workspace first, or drop --ai"));
    };
    if !prepared.scope.included_ids().contains(&target.id) {
        let why = excluded_reason(&prepared.scope, target.id)
            .unwrap_or_else(|| format!("{} (not eligible for this provider)", target.name));
        return Err(
            CliError::user(format!("AI parsing declined: {why}; nothing was sent")).with_hint(
                "drop --ai, or use the provider this workspace is pinned to (--provider)",
            ),
        );
    }
    let catalog = catalog(store, &prepared.scope)?;
    let now = clock.now.to_zoned_datetime(clock.tz.clone());
    features::set_question(&mut prepared, &parse::question(text, &now, &catalog));
    if opts.preview {
        return Ok(preview(
            &prepared,
            "Preview: nothing was sent and nothing was saved.",
        ));
    }
    let resp = send(store, config, &prepared)?;
    let mut task = parse::decode(&resp).map_err(|e| {
        CliError::user(format!("AI parse failed: {e}; nothing was saved"))
            .with_hint("drop --ai to use the deterministic parser")
    })?;
    // Only names that were offered: the task is never filed outside the checked target's
    // eligible set (an unknown workspace falls back to the target, an unknown project is dropped).
    // P-108: an explicit `@workspace` in the input stays where the user put it.
    let explicit = parsed
        .spans
        .iter()
        .any(|s| s.kind == muster_core::TokenKind::Workspace);
    task.restrict_to(&catalog, Some(&target.slug), explicit);
    let rewritten = parse::to_quick_add(&task);
    // The target workspace exists (checked above), so this never creates one.
    let mut out = crate::tasks::add(store, &rewritten, create, false, &config.urgency, None)?;
    out.human = format!(
        "Parsed with AI ({}): {rewritten}\n{}",
        prepared.pill(),
        out.human
    );
    out.json["ai"] = json!({
        "provider": prepared.route.spec.id,
        "model": prepared.route.model,
        "quick_add": rewritten,
        "pill": prepared.pill(),
    });
    Ok(out)
}

fn catalog(store: &Store, scope: &Scope) -> Result<parse::Catalog, CliError> {
    let conn = store.connection();
    let workspaces = WorkspacesRepo::list(conn)?;
    let ids = scope.included_ids();
    let slug = |id: WorkspaceId| {
        workspaces
            .iter()
            .find(|w| w.id == id)
            .map(|w| w.slug.clone())
    };
    let mut projects = Vec::new();
    for w in workspaces.iter().filter(|w| ids.contains(&w.id)) {
        for p in muster_store::ProjectsRepo::list_by_workspace(conn, w.id, false)? {
            projects.push((w.slug.clone(), p.name));
        }
    }
    projects.truncate(100);
    let all_tags = TagsRepo::list(conn)?;
    let tasks = muster_store::TasksRepo::list(conn, &muster_store::TaskFilter::default())?;
    let mut tags: Vec<String> = Vec::new();
    for t in tasks.iter().filter(|t| ids.contains(&t.workspace_id)) {
        for id in &t.tags {
            if let Some(tag) = all_tags.iter().find(|x| x.id == *id)
                && !tags.contains(&tag.name)
            {
                tags.push(tag.name.clone());
            }
        }
    }
    tags.sort();
    tags.truncate(100);
    Ok(parse::Catalog {
        workspaces: scope.included.iter().filter_map(|e| slug(e.id)).collect(),
        projects,
        tags,
    })
}

/// `muster plan --ai [--day DATE | --week] [--apply] [--provider] [--model] [--preview]`.
pub fn plan(
    store: &mut Store,
    config: &Config,
    day: Option<&str>,
    week: bool,
    apply: bool,
    opts: &AiOptions,
    ai: AiEnv<'_>,
) -> Result<Output, CliError> {
    plan_with_clock(store, config, day, week, apply, opts, ai, &Clock::system())
}

/// [`plan`] with an injected clock (tests).
#[allow(clippy::too_many_arguments)]
pub fn plan_with_clock(
    store: &mut Store,
    config: &Config,
    day: Option<&str>,
    week: bool,
    apply: bool,
    opts: &AiOptions,
    ai: AiEnv<'_>,
    clock: &Clock,
) -> Result<Output, CliError> {
    let planned = crate::plan::compute(store, config, day, week, clock)?;
    let det = planned.proposal.clone();
    if det.is_empty() {
        return crate::plan::emit(store, config, &planned, &det, false, clock);
    }
    let tasks = plan::proposal_tasks(&det, &planned.tasks);
    let tz = &clock.tz;
    let from = muster_core::day_bounds(planned.span.start, tz).map(|d| d.start);
    let to = muster_core::day_bounds(planned.span.end(), tz).map(|d| d.end);
    let events: Vec<Event> = match (from, to) {
        (Ok(a), Ok(b)) => planned
            .events
            .iter()
            .filter(|e| e.end > a && e.start < b)
            .cloned()
            .collect(),
        _ => Vec::new(),
    };
    let mut prepared = prepare_call(
        store,
        config,
        Feature::Plan,
        plan::prompt(),
        &tasks,
        &events,
        opts,
        ai,
        clock,
    )?;
    let input = planned.input(config, clock);
    let question = {
        let ctx = plan::PlanContext {
            input: &input,
            span: planned.span,
            proposal: &det,
            scope: &prepared.scope,
        };
        (!ctx.payload_tasks().is_empty()).then(|| plan::question(&ctx))
    };
    let Some(question) = question else {
        return fallback(
            store,
            config,
            &planned,
            "no task in an AI-enabled workspace to re-roll",
            clock,
        );
    };
    features::set_question(&mut prepared, &question);
    if opts.preview {
        return Ok(preview(
            &prepared,
            "Preview: nothing was sent and nothing was applied.",
        ));
    }
    let resp = match send(store, config, &prepared) {
        Ok(r) => r,
        Err(e) if e.kind == crate::error::ErrorKind::Sync => {
            return fallback(store, config, &planned, &e.message, clock);
        }
        Err(e) => return Err(e),
    };
    let ctx = plan::PlanContext {
        input: &input,
        span: planned.span,
        proposal: &det,
        scope: &prepared.scope,
    };
    match plan::decode(&ctx, &resp) {
        Ok(revised) => {
            let mut out =
                crate::plan::emit(store, config, &planned, &revised.proposal, apply, clock)?;
            out.human = format!(
                "AI re-roll ({}) validated{}\n{}",
                prepared.pill(),
                if revised.rationale.is_empty() {
                    String::new()
                } else {
                    format!(": {}", revised.rationale)
                },
                out.human
            );
            out.json["ai"] = json!({
                "status": "revised",
                "provider": prepared.route.spec.id,
                "model": prepared.route.model,
                "rationale": revised.rationale,
            });
            Ok(out)
        }
        Err(rej) => fallback(store, config, &planned, &rej.to_string(), clock),
    }
}

/// Print the deterministic proposal with the rejection reason; never apply it.
fn fallback(
    store: &mut Store,
    config: &Config,
    planned: &crate::plan::Planned,
    reason: &str,
    clock: &Clock,
) -> Result<Output, CliError> {
    let det = planned.proposal.clone();
    let mut out = crate::plan::emit(store, config, planned, &det, false, clock)?;
    out.human = format!(
        "AI plan not used ({reason}); showing the deterministic proposal. Nothing was applied \
         (run without --ai to apply it).\n{}",
        out.human
    );
    out.json["ai"] = json!({ "status": "fallback", "reason": reason });
    Ok(out)
}
