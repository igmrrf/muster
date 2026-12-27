//! One AI call end to end: route → privacy scope → redacted payload → consent check → budget
//! gate → (optional preview) → send → usage row. Every AI surface (TUI dialogs, `--preview`,
//! later feature commands) goes through [`prepare`], so the preview shows exactly the bytes
//! that [`run`] sends.

use jiff::Timestamp;
use muster_core::config::AiConfig;
use muster_core::{Context, Event, Task, Workspace};
use muster_store::{AiConsent, AiUsageTotals, NewAiUsage};
use muster_sync::SecretStore;
use serde_json::Value;

use crate::AiError;
use crate::budget::{self, BudgetStatus, Gate, Trigger};
use crate::consent::{ConsentReason, needs_consent};
use crate::credentials::EnvSource;
use crate::pricing;
use crate::privacy::{self, ContextPayload, Limits, Scope};
use crate::route::{self, Feature, Overrides, Route, RouteError};
use crate::transport::{CancelToken, Transport};
use crate::wire::{self, ChatRequest, ChatResponse, adapter};

/// Inputs of [`prepare`] (local data comes from the caller's snapshot).
#[derive(Clone, Copy)]
pub struct PrepareInput<'a> {
    pub cfg: &'a AiConfig,
    pub feature: Feature,
    pub overrides: &'a Overrides,
    pub env: &'a dyn EnvSource,
    pub secrets: &'a dyn SecretStore,
    pub workspaces: &'a [Workspace],
    pub context: &'a Context,
    pub context_label: &'a str,
    pub tasks: &'a [Task],
    pub events: &'a [Event],
    pub grants: &'a [AiConsent],
    /// This month's `ai_usage` totals.
    pub month_usage: &'a [AiUsageTotals],
    pub trigger: Trigger,
    pub allow_once: bool,
    pub limits: Limits,
}

/// Prompt pieces supplied by a feature.
#[derive(Debug, Clone, PartialEq)]
pub struct Prompt {
    /// Stable instructions (sent first; cache prefix).
    pub system: String,
    /// The user request appended after the context JSON.
    pub question: String,
    pub schema: Option<(String, Value)>,
    pub max_tokens: u32,
}

/// Why a call cannot be prepared.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PrepareError {
    #[error(transparent)]
    Route(#[from] RouteError),
    /// The active context has no workspace eligible for this provider.
    #[error(
        "AI off for {context}: no workspace in this context allows {provider} (see Settings > Workspaces)"
    )]
    NothingEligible { context: String, provider: String },
    /// Background call paused at 100 % of the budget.
    #[error("monthly AI budget reached: background AI calls are paused")]
    BudgetPaused,
}

/// A prepared, not yet sent, call.
#[derive(Debug, Clone)]
pub struct Prepared {
    pub route: Route,
    pub scope: Scope,
    pub payload: ContextPayload,
    pub request: ChatRequest,
    pub consent: Option<ConsentReason>,
    pub budget: BudgetStatus,
    pub gate: Gate,
}

impl Prepared {
    /// Scope pill (`AI · Anthropic · Personal · 1 workspace excluded`).
    #[must_use]
    pub fn pill(&self) -> String {
        self.scope.pill()
    }

    /// Scope pill with another separator (see [`Scope::pill_with`]).
    #[must_use]
    pub fn pill_with(&self, sep: &str) -> String {
        self.scope.pill_with(sep)
    }

    /// The exact JSON body that will be sent.
    #[must_use]
    pub fn body(&self) -> Value {
        wire::request_body(&self.route, &self.request)
    }

    /// Request URL.
    #[must_use]
    pub fn url(&self) -> String {
        wire::request_url(&self.route, &self.request)
    }

    /// The `ctrl-p` / `--preview` inspector text: method, URL, headers (secrets shown as
    /// `[REDACTED]`) and the pretty-printed body.
    #[must_use]
    pub fn preview(&self) -> String {
        let headers =
            adapter(self.route.spec.kind).headers(&self.route.spec, self.route.key.as_ref());
        let mut out = format!("POST {}\n", self.url());
        for (name, value) in &headers {
            let shown = if value.is_sensitive() {
                muster_core::secret::REDACTED.to_owned()
            } else {
                value.to_str().unwrap_or("?").to_owned()
            };
            out.push_str(&format!("{name}: {shown}\n"));
        }
        out.push('\n');
        out.push_str(&serde_json::to_string_pretty(&self.body()).unwrap_or_default());
        out
    }

    /// `ai_usage` row for a completed call.
    #[must_use]
    pub fn usage_row(&self, cfg: &AiConfig, resp: &ChatResponse) -> NewAiUsage {
        let counted = self.route.spec.count_toward_budget;
        let est = pricing::estimate(
            cfg,
            !counted,
            &self.route.model,
            resp.usage.input_tokens,
            resp.usage.output_tokens,
            resp.usage.cache_read_tokens,
        );
        NewAiUsage {
            provider: self.route.spec.id.clone(),
            model: self.route.model.clone(),
            feature: self.route.feature.key().to_owned(),
            input_tokens: resp.usage.input_tokens,
            output_tokens: resp.usage.output_tokens,
            cache_read_tokens: resp.usage.cache_read_tokens,
            counts_toward_budget: counted,
            cost_usd: est.usd(),
        }
    }
}

/// Build the user message: redacted context JSON first, the request last.
#[must_use]
pub fn user_message(payload: &ContextPayload, question: &str) -> String {
    let ctx = serde_json::to_string(payload).unwrap_or_else(|_| "{}".to_owned());
    format!("Context (JSON, redacted by Muster):\n{ctx}\n\nRequest: {question}")
}

/// Resolve everything needed to show consent / preview and send.
pub fn prepare(input: &PrepareInput<'_>, prompt: Prompt) -> Result<Prepared, PrepareError> {
    let route = route::route(
        input.cfg,
        input.feature,
        input.overrides,
        input.env,
        input.secrets,
    )?;
    let scope = privacy::scope(
        input.workspaces,
        input.context,
        &route.spec,
        input.context_label,
    );
    if scope.is_empty() {
        return Err(PrepareError::NothingEligible {
            context: input.context_label.to_owned(),
            provider: route.spec.display_name.clone(),
        });
    }
    let budget = budget::status(
        input.month_usage,
        input.cfg.monthly_token_budget,
        input.cfg.cache_read_weight,
    );
    let gate = budget::gate(
        &budget,
        route.spec.count_toward_budget,
        input.trigger,
        input.allow_once,
    );
    if gate == Gate::Paused {
        return Err(PrepareError::BudgetPaused);
    }
    let mut limits = input.limits;
    // Plan assist keeps hidden-calendar events, since the planner counts them as
    // busy; every other feature masks them (`Busy` when they block time).
    limits.include_hidden_events |= input.feature == Feature::Plan;
    let payload = privacy::build_payload(&scope, input.tasks, input.events, limits);
    let request = ChatRequest {
        system: prompt.system,
        user: user_message(&payload, &prompt.question),
        max_tokens: prompt.max_tokens,
        schema: prompt.schema,
        stream: input.feature.streams(),
    };
    let consent = needs_consent(input.grants, &route.spec, &scope);
    Ok(Prepared {
        route,
        scope,
        payload,
        request,
        consent,
        budget,
        gate,
    })
}

/// The Settings → AI connection test prompt (streams a one-line reply).
#[must_use]
pub fn test_prompt() -> Prompt {
    Prompt {
        system: "You are Muster, a terminal task manager assistant. Answer in one short sentence \
                 of plain text."
            .to_owned(),
        question: "Connection test: confirm you can read the context by stating how many tasks, \
                   events and busy intervals it contains."
            .to_owned(),
        schema: None,
        max_tokens: 200,
    }
}

/// Send a prepared call (async).
pub async fn run(
    transport: &Transport,
    prepared: &Prepared,
    on_delta: &mut (dyn FnMut(&str) + Send),
    cancel: &CancelToken,
) -> Result<ChatResponse, AiError> {
    transport
        .chat(&prepared.route, &prepared.request, on_delta, cancel)
        .await
}

fn runtime() -> Result<tokio::runtime::Runtime, AiError> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| AiError::Network(format!("cannot start the async runtime: {e}")))
}

/// Blocking [`run`] on a private current-thread runtime (for synchronous callers such as the
/// CLI, which never constructs a runtime itself).
pub fn run_blocking(
    prepared: &Prepared,
    on_delta: &mut (dyn FnMut(&str) + Send),
    cancel: &CancelToken,
) -> Result<ChatResponse, AiError> {
    let rt = runtime()?;
    rt.block_on(async {
        let transport = Transport::new()?;
        run(&transport, prepared, on_delta, cancel).await
    })
}

/// Blocking key verification against the provider's model-list endpoint (`muster auth ai`).
pub fn verify_blocking(
    spec: &crate::preset::ProviderSpec,
    key: Option<&muster_core::SecretString>,
) -> Result<(), AiError> {
    let rt = runtime()?;
    rt.block_on(async {
        let transport = Transport::new()?;
        transport.verify(spec, key, &CancelToken::new()).await
    })
}

/// `ai_usage` totals since the start of the current local month.
pub fn month_totals(
    conn: &rusqlite::Connection,
    now: Timestamp,
    tz: &jiff::tz::TimeZone,
) -> Result<Vec<AiUsageTotals>, muster_store::StoreError> {
    muster_store::AiRepo::totals_since(conn, budget::month_start(now, tz))
}
