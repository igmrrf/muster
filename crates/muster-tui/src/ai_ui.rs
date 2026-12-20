//! AI surfaces in the TUI (SPEC §10.2; ticket 22): the one-time **consent dialog**, the
//! compact **scope pill** (`AI · <Provider> · <Scope> · N excluded`), the `ctrl-p` **payload
//! preview** (exact redacted request), the **budget** banner / soft stop with "Allow once",
//! and **Settings → AI** (credentials, routing, monthly usage, budget, `t` test request).
//!
//! Every call goes through [`muster_ai::session::prepare`]; the dialog then walks
//! consent → budget gate → (preview) → running (streamed, `esc` cancels) → done, and the usage
//! row / consent grant are persisted through the DB worker ([`AiDbOp`]). Feature tickets
//! (23, 24) start their calls with [`Model::ai_open`] or [`Model::ai_open_request`].
//!
//! Calendar events are loaded per request (P-99, ticket 23): every request names the
//! [`EventWindow`] of its own period, the DB worker loads exactly the events overlapping it
//! ([`AiDbResult::events`]) and [`session::prepare`] receives those, never whatever range the
//! Calendar screen last displayed. [`Model::ai_open`] uses today's local day.

use std::sync::Arc;
use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use jiff::Timestamp;
use muster_ai::budget::{Gate, Trigger};
use muster_ai::consent::ConsentReason;
use muster_ai::credentials::{self, CredentialSource, EnvSource};
use muster_ai::preset;
use muster_ai::privacy::Limits;
use muster_ai::route::{self, Feature, Overrides};
use muster_ai::session::{self, PrepareInput, Prepared, Prompt};
use muster_ai::{CancelToken, FinishReason, MapEnv, Usage};
use muster_core::{Event, WorkspaceId};
use muster_store::{AiConsent, AiRepo, AiUsageTotals, EventsRepo, NewAiUsage, Store};
use muster_sync::SecretStore;
use muster_sync::secrets::MemoryStore;

use crate::ai_worker::{AiEvent, AiJob};
use crate::db::{DbRequest, DbResponse};
use crate::home::config_watch::WorkspaceConfigState;
use crate::home::persist;
use crate::home::settings::SettingsTab;
use crate::model::{EffectCmd, Model, Screen, ToastLevel};

/// Budget step for `+` / `-` in Settings → AI.
pub const BUDGET_STEP: u64 = 1_000_000;

/// Usage and consent rows loaded from SQLite.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AiData {
    /// This month's `ai_usage` totals.
    pub month_usage: Vec<AiUsageTotals>,
    pub grants: Vec<AiConsent>,
}

/// The calendar window an AI request may draw events from (half-open `[from, to)`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EventWindow {
    pub from: Timestamp,
    pub to: Timestamp,
}

/// One AI request waiting for fresh usage / consent rows and its period's events.
#[derive(Debug, Clone)]
pub struct AiRequest {
    pub feature: Feature,
    pub prompt: Prompt,
    pub title: String,
    /// Events overlapping this window are loaded and offered to the payload; `None` = none.
    pub window: Option<EventWindow>,
    /// Ticket 23 summaries: payload rebuilt from the snapshot, reply shown in the summary
    /// overlay, template fallback when nothing is sent.
    pub summary: Option<crate::ai_summary_ui::SummaryHook>,
}

/// DB worker operations.
#[derive(Debug, Clone, PartialEq)]
pub enum AiDbOp {
    /// Read usage + consent; `start` = then prepare the pending call with the events
    /// overlapping `window` (P-99).
    Load {
        start: bool,
        window: Option<EventWindow>,
    },
    GrantConsent {
        provider: String,
        workspace_ids: Vec<WorkspaceId>,
    },
    RecordUsage(NewAiUsage),
}

/// Result of an [`AiDbOp`].
#[derive(Debug, Clone, PartialEq)]
pub struct AiDbResult {
    pub data: Result<AiData, String>,
    pub start: bool,
    /// Events of the requested [`EventWindow`] (empty without a window).
    pub events: Vec<Event>,
}

/// Visible events overlapping `w` (half-open).
pub fn load_window_events(
    store: &Store,
    w: EventWindow,
) -> Result<Vec<Event>, muster_store::StoreError> {
    Ok(EventsRepo::list_range(store.connection(), w.from, w.to)?
        .into_iter()
        .filter(|e| e.end > w.from && e.start < w.to)
        .collect())
}

/// Run an [`AiDbOp`] on the DB worker.
pub fn handle_ai_op(store: &mut Store, op: AiDbOp) -> DbResponse {
    let conn = store.connection();
    let now = jiff::Timestamp::now();
    let write = match &op {
        AiDbOp::Load { .. } => Ok(()),
        AiDbOp::GrantConsent {
            provider,
            workspace_ids,
        } => AiRepo::grant_consent(conn, provider, workspace_ids, now),
        AiDbOp::RecordUsage(row) => AiRepo::record_usage(conn, row, now),
    };
    let window = match &op {
        AiDbOp::Load {
            window: Some(w), ..
        } => Some(*w),
        _ => None,
    };
    let mut events = Vec::new();
    let data = write
        .and_then(|()| {
            if let Some(w) = window {
                events = load_window_events(store, w)?;
            }
            Ok(AiData {
                month_usage: session::month_totals(conn, now, &jiff::tz::TimeZone::system())?,
                grants: AiRepo::consents(conn)?,
            })
        })
        .map_err(|e| e.to_string());
    DbResponse::Ai(AiDbResult {
        data,
        start: matches!(op, AiDbOp::Load { start: true, .. }),
        events,
    })
}

/// A provider row of Settings → AI (credentials are resolved once per refresh, not per frame).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderRow {
    pub id: String,
    pub name: String,
    pub kind: &'static str,
    pub credential: Result<CredentialSource, String>,
    pub model: Option<String>,
    pub local: bool,
}

/// `(feature, Ok((provider, model, effort)) | Err(reason))`.
pub type RouteRow = (Feature, Result<(String, String, &'static str), String>);

/// Cached panel data.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AiPanelInfo {
    pub providers: Vec<ProviderRow>,
    /// `(feature, Ok("provider / model / effort") | Err(reason))`.
    pub routes: Vec<RouteRow>,
}

/// Dialog stage.
#[derive(Debug, Clone, PartialEq)]
pub enum AiStage {
    Consent(ConsentReason),
    /// 100 % of the monthly budget: "Allow once" / "Raise budget in Settings".
    BudgetStop,
    /// Exact payload; `back` = the stage to return to (consent / budget), `None` = send on enter.
    Preview {
        back: Option<Box<AiStage>>,
        scroll: u16,
    },
    Running {
        text: String,
    },
    Done {
        text: String,
        finish: FinishReason,
        usage: Usage,
    },
    Failed(String),
}

/// An AI dialog (one call).
#[derive(Debug, Clone)]
pub struct AiDialog {
    pub job: u64,
    pub title: String,
    pub prepared: Box<Prepared>,
    pub stage: AiStage,
    pub consent_pending: Option<ConsentReason>,
    pub allow_once: bool,
    pub previewed: bool,
    pub cancel: CancelToken,
    /// Ticket 23: a summary call (handed to the summary overlay once it is sent).
    pub summary: Option<crate::ai_summary_ui::SummaryHook>,
    /// Largest preview scroll that still shows text, written by the last render (P-92).
    /// `u16::MAX` until the preview was drawn once.
    pub preview_max_scroll: std::cell::Cell<u16>,
    /// Workspace list generation the request was prepared under
    /// ([`crate::home::config_watch::WorkspaceConfigWatch::generation`]).
    pub workspaces_gen: u64,
}

/// AI state kept on the model.
#[derive(Clone)]
pub struct AiUiState {
    /// Environment for credentials (the process env in the app; empty in tests).
    pub env: Arc<dyn EnvSource>,
    /// Secret store (Keychain in release; memory / file in dev builds and tests).
    pub secrets: Arc<dyn SecretStore>,
    pub data: AiData,
    /// Settings → AI loaded its data for the current visit.
    pub tab_loaded: bool,
    pub panel: AiPanelInfo,
    pub dialog: Option<AiDialog>,
    /// A request waiting for fresh usage / consent data and its period's events.
    pub pending: Option<AiRequest>,
    pub next_job: u64,
}

impl std::fmt::Debug for AiUiState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AiUiState")
            .field("data", &self.data)
            .field("dialog", &self.dialog.as_ref().map(|d| &d.stage))
            .finish_non_exhaustive()
    }
}

impl Default for AiUiState {
    fn default() -> Self {
        Self {
            env: Arc::new(MapEnv::new()),
            secrets: Arc::new(MemoryStore::new()),
            data: AiData::default(),
            tab_loaded: false,
            panel: AiPanelInfo::default(),
            dialog: None,
            pending: None,
            next_job: 1,
        }
    }
}

fn is_ctrl_p(key: &KeyEvent) -> bool {
    key.modifiers.contains(KeyModifiers::CONTROL) && matches!(key.code, KeyCode::Char('p' | 'P'))
}

impl Model {
    /// Current budget status from the loaded usage.
    #[must_use]
    pub fn ai_budget(&self) -> muster_ai::budget::BudgetStatus {
        let ai = &self.config.config.ai;
        muster_ai::budget::status(
            &self.ai.data.month_usage,
            ai.monthly_token_budget,
            ai.cache_read_weight,
        )
    }

    /// Re-resolve credentials and routing for Settings → AI.
    pub fn ai_refresh_panel(&mut self) {
        let ai = &self.config.config.ai;
        let env = self.ai.env.as_ref();
        let secrets = self.ai.secrets.as_ref();
        let providers = preset::all_specs(ai)
            .into_iter()
            .map(|(id, spec)| match spec {
                Ok(spec) => ProviderRow {
                    credential: Ok(credentials::resolve(&spec, env, secrets).source),
                    id: spec.id.clone(),
                    name: spec.display_name.clone(),
                    kind: spec.kind.as_str(),
                    model: spec.default_model.clone(),
                    local: !spec.count_toward_budget,
                },
                Err(e) => ProviderRow {
                    id: id.clone(),
                    name: id,
                    kind: "?",
                    credential: Err(e.to_string()),
                    model: None,
                    local: false,
                },
            })
            .collect();
        let routes = Feature::ALL
            .into_iter()
            .map(|f| {
                let r = route::route(ai, f, &Overrides::default(), env, secrets)
                    .map(|r| (r.spec.id, r.model, r.effort.as_str()))
                    .map_err(|e| e.to_string());
                (f, r)
            })
            .collect();
        self.ai.panel = AiPanelInfo { providers, routes };
        self.dirty = true;
    }

    /// Per-tick hook: Settings → AI loads usage / credentials when it becomes visible.
    pub(crate) fn ai_tick(&mut self) -> Option<EffectCmd> {
        let visible = self.screen == Screen::Settings && self.home.settings.tab == SettingsTab::Ai;
        if !visible {
            self.ai.tab_loaded = false;
            return None;
        }
        if self.ai.tab_loaded {
            return None;
        }
        self.ai.tab_loaded = true;
        self.ai_refresh_panel();
        Some(EffectCmd::Db(DbRequest::Ai(AiDbOp::Load {
            start: false,
            window: None,
        })))
    }

    /// Today's local day as an [`EventWindow`].
    #[must_use]
    pub fn ai_today_window(&self) -> EventWindow {
        let now = self.now_timestamp();
        let tz = &self.calendar.tz;
        let today = now.to_zoned_datetime(tz.clone()).date();
        muster_core::day_bounds(today, tz).map_or(EventWindow { from: now, to: now }, |b| {
            EventWindow {
                from: b.start,
                to: b.end,
            }
        })
    }

    /// Start an AI call for `feature` over today's events: loads fresh usage / consent rows
    /// and the events of today, then prepares it.
    pub fn ai_open(
        &mut self,
        feature: Feature,
        prompt: Prompt,
        title: impl Into<String>,
    ) -> Vec<EffectCmd> {
        let window = Some(self.ai_today_window());
        self.ai_open_request(AiRequest {
            feature,
            prompt,
            title: title.into(),
            window,
            summary: None,
        })
    }

    /// Start an AI request with its own event window (P-99). Returns no commands while another
    /// AI dialog or summary stream is active.
    pub fn ai_open_request(&mut self, req: AiRequest) -> Vec<EffectCmd> {
        if self.ai.dialog.is_some() || self.ai_summary.running.is_some() {
            return Vec::new();
        }
        let window = req.window;
        self.ai.pending = Some(req);
        vec![EffectCmd::Db(DbRequest::Ai(AiDbOp::Load {
            start: true,
            window,
        }))]
    }

    /// Settings → AI `t`: connection test through the full consent / preview / budget path.
    pub fn ai_start_test(&mut self) -> Vec<EffectCmd> {
        self.ai_open(Feature::Test, session::test_prompt(), "Test request")
    }

    /// DB worker result.
    pub(crate) fn ai_db_result(&mut self, res: AiDbResult, now: Instant) -> Vec<EffectCmd> {
        match res.data {
            Ok(data) => self.ai.data = data,
            Err(e) => {
                self.push_toast(ToastLevel::Error, format!("AI data: {e}"), now);
                self.ai.pending = None;
                return Vec::new();
            }
        }
        self.dirty = true;
        if res.start
            && let Some(req) = self.ai.pending.take()
        {
            // A summary whose overlay was closed meanwhile is dropped unsent (R1-5).
            if req
                .summary
                .as_ref()
                .is_some_and(|hook| !self.summary_request_live(hook))
            {
                return Vec::new();
            }
            return self.ai_begin(req, &res.events, now);
        }
        Vec::new()
    }

    fn ai_begin(&mut self, req: AiRequest, events: &[Event], now: Instant) -> Vec<EffectCmd> {
        let AiRequest {
            feature,
            prompt,
            title,
            summary,
            window,
        } = req;
        let label = self.active_context_label();
        let result = {
            let input = PrepareInput {
                cfg: &self.config.config.ai,
                feature,
                overrides: &Overrides::default(),
                env: self.ai.env.as_ref(),
                secrets: self.ai.secrets.as_ref(),
                workspaces: &self.workspaces,
                context: &self.active_context,
                context_label: &label,
                tasks: &self.tasks,
                // P-99: only the events of this request's own window.
                events,
                grants: &self.ai.data.grants,
                month_usage: &self.ai.data.month_usage,
                trigger: Trigger::OnDemand,
                allow_once: false,
                // P-97: excluded time blocks in the same window become `Busy`.
                limits: Limits {
                    busy_window: window.map(|w| (w.from, w.to)),
                    ..Limits::default()
                },
            };
            session::prepare(&input, prompt)
        };
        let mut prepared = match result {
            Ok(p) => p,
            Err(e) => {
                if let Some(hook) = summary {
                    return self.summary_prepare_failed(&hook, &e);
                }
                self.push_toast(ToastLevel::Warn, e.to_string(), now);
                return Vec::new();
            }
        };
        if let Some(hook) = &summary {
            muster_ai::features::summary::finalize(&mut prepared, &hook.data);
        }
        let job = self.ai.next_job;
        self.ai.next_job += 1;
        let mut dialog = AiDialog {
            job,
            title,
            consent_pending: prepared.consent.clone(),
            prepared: Box::new(prepared),
            stage: AiStage::Failed(String::new()),
            allow_once: false,
            previewed: false,
            cancel: CancelToken::new(),
            summary,
            preview_max_scroll: std::cell::Cell::new(u16::MAX),
            workspaces_gen: self.home.settings.config_watch.generation,
        };
        let cmds = self.ai_advance(&mut dialog);
        self.ai_keep_dialog(dialog);
        self.dirty = true;
        cmds
    }

    /// Keep the dialog, or hand a sent summary call to the summary overlay (ticket 23).
    fn ai_keep_dialog(&mut self, d: AiDialog) {
        if d.summary.is_some() && matches!(d.stage, AiStage::Running { .. }) {
            self.summary_handoff(d);
        } else {
            self.ai.dialog = Some(d);
        }
    }

    /// Move to the next pre-send stage, or send.
    pub(crate) fn ai_advance(&mut self, d: &mut AiDialog) -> Vec<EffectCmd> {
        if let Some(reason) = &d.consent_pending {
            d.stage = AiStage::Consent(reason.clone());
            return Vec::new();
        }
        if d.prepared.gate == Gate::NeedsAllowOnce && !d.allow_once {
            d.stage = AiStage::BudgetStop;
            return Vec::new();
        }
        if self.config.config.ai.always_preview && !d.previewed {
            d.previewed = true;
            d.stage = AiStage::Preview {
                back: None,
                scroll: 0,
            };
            return Vec::new();
        }
        // Hand edits to config.toml `[workspaces.*]` privacy keys apply before anything is sent,
        // and a request prepared under an older workspace list is not sent (home::config_watch).
        let (state, cmds) = self.workspace_config_check(Instant::now());
        let refused = match state {
            WorkspaceConfigState::Current
                if d.workspaces_gen == self.home.settings.config_watch.generation =>
            {
                None
            }
            WorkspaceConfigState::Current | WorkspaceConfigState::Applying => Some(
                "Not sent: workspace privacy settings changed (config.toml); run it again"
                    .to_owned(),
            ),
            WorkspaceConfigState::Invalid(err) => Some(format!(
                "Not sent: config.toml does not load, so workspace privacy is unknown: {err}"
            )),
        };
        if let Some(msg) = refused {
            d.stage = AiStage::Failed(msg);
            return cmds;
        }
        d.stage = AiStage::Running {
            text: String::new(),
        };
        vec![EffectCmd::Ai(AiJob {
            job: d.job,
            prepared: d.prepared.clone(),
            cancel: d.cancel.clone(),
        })]
    }

    /// Keys while an AI dialog is open (it is modal).
    pub(crate) fn ai_pre_key(&mut self, key: KeyEvent, now: Instant) -> Option<Vec<EffectCmd>> {
        let mut d = self.ai.dialog.take()?;
        self.dirty = true;
        let mut cmds = Vec::new();
        let mut keep = true;
        // Why a summary call ends without sending (template fallback; ticket 23).
        let mut not_sent = None;
        let ctrl_p = is_ctrl_p(&key);
        match &mut d.stage {
            AiStage::Consent(_) | AiStage::BudgetStop if ctrl_p => {
                let back = Box::new(d.stage.clone());
                d.stage = AiStage::Preview {
                    back: Some(back),
                    scroll: 0,
                };
            }
            AiStage::Consent(_) => match key.code {
                KeyCode::Char('y' | 'Y') | KeyCode::Enter => {
                    let ids = d
                        .prepared
                        .scope
                        .included
                        .iter()
                        .map(|e| e.id)
                        .collect::<Vec<_>>();
                    let provider = d.prepared.route.spec.id.clone();
                    // Optimistic: later calls in this session do not re-prompt. Merge like
                    // the store does (P-90), so a narrower call keeps the wider grant.
                    let granted_at = self.now_timestamp();
                    match self
                        .ai
                        .data
                        .grants
                        .iter_mut()
                        .find(|g| g.provider == provider)
                    {
                        Some(g) => {
                            for id in &ids {
                                if !g.workspace_ids.contains(id) {
                                    g.workspace_ids.push(*id);
                                }
                            }
                            g.granted_at = granted_at;
                        }
                        None => self.ai.data.grants.push(AiConsent {
                            provider: provider.clone(),
                            workspace_ids: ids.clone(),
                            granted_at,
                        }),
                    }
                    cmds.push(EffectCmd::Db(DbRequest::Ai(AiDbOp::GrantConsent {
                        provider,
                        workspace_ids: ids,
                    })));
                    d.consent_pending = None;
                    cmds.extend(self.ai_advance(&mut d));
                }
                KeyCode::Char('n' | 'N' | 'q') | KeyCode::Esc => {
                    keep = false;
                    not_sent = Some(muster_ai::features::summary::Fallback::ConsentDeclined);
                    self.push_toast(
                        ToastLevel::Info,
                        "AI request cancelled; nothing was sent",
                        now,
                    );
                }
                _ => {}
            },
            AiStage::BudgetStop => match key.code {
                KeyCode::Char('o' | 'O') => {
                    d.allow_once = true;
                    cmds.extend(self.ai_advance(&mut d));
                }
                KeyCode::Char('s' | 'S') => {
                    keep = false;
                    not_sent = Some(muster_ai::features::summary::Fallback::BudgetStop);
                    cmds.extend(self.navigate_to(Screen::Settings));
                    self.home.settings.tab = SettingsTab::Ai;
                }
                KeyCode::Esc | KeyCode::Char('q') => {
                    keep = false;
                    not_sent = Some(muster_ai::features::summary::Fallback::BudgetStop);
                    self.push_toast(
                        ToastLevel::Info,
                        "Monthly AI budget reached; nothing was sent",
                        now,
                    );
                }
                _ => {}
            },
            AiStage::Preview { back, scroll } => match key.code {
                // Clamped to the last rendered length, so `k` moves at once after a long `j`.
                KeyCode::Char('j') | KeyCode::Down => {
                    *scroll = scroll.saturating_add(1).min(d.preview_max_scroll.get());
                }
                KeyCode::Char('k') | KeyCode::Up => *scroll = scroll.saturating_sub(1),
                KeyCode::PageDown | KeyCode::Char(' ') => {
                    *scroll = scroll.saturating_add(10).min(d.preview_max_scroll.get());
                }
                KeyCode::PageUp => *scroll = scroll.saturating_sub(10),
                KeyCode::Char('g') | KeyCode::Home => *scroll = 0,
                KeyCode::Enter => match back.take() {
                    Some(prev) => d.stage = *prev,
                    None => cmds.extend(self.ai_advance(&mut d)),
                },
                KeyCode::Esc | KeyCode::Char('q') => match back.take() {
                    Some(prev) => d.stage = *prev,
                    None => {
                        keep = false;
                        not_sent = Some(muster_ai::features::summary::Fallback::Cancelled);
                        self.push_toast(
                            ToastLevel::Info,
                            "AI request cancelled; nothing was sent",
                            now,
                        );
                    }
                },
                _ if ctrl_p => {
                    if let Some(prev) = back.take() {
                        d.stage = *prev;
                    }
                }
                _ => {}
            },
            AiStage::Running { .. } => {
                if key.code == KeyCode::Esc {
                    d.cancel.cancel();
                    d.stage = AiStage::Failed("Cancelled (esc); nothing was recorded".to_owned());
                }
            }
            AiStage::Done { .. } | AiStage::Failed(_) => {
                if matches!(key.code, KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q')) {
                    keep = false;
                }
            }
        }
        if keep {
            self.ai_keep_dialog(d);
        } else if let (Some(hook), Some(fb)) = (&d.summary, not_sent) {
            self.summary_not_sent(hook, fb);
        }
        Some(cmds)
    }

    /// Worker progress.
    pub(crate) fn ai_event(&mut self, ev: AiEvent) -> Vec<EffectCmd> {
        if let Some(cmds) = self.summary_ai_event(&ev) {
            return cmds;
        }
        let Some(d) = self.ai.dialog.as_mut() else {
            return Vec::new();
        };
        match ev {
            AiEvent::Delta { job, text } if job == d.job => {
                if let AiStage::Running { text: acc } = &mut d.stage {
                    acc.push_str(&text);
                    self.dirty = true;
                }
                Vec::new()
            }
            AiEvent::Finished {
                job,
                result,
                cancelled,
            } if job == d.job => {
                self.dirty = true;
                if cancelled {
                    d.stage = AiStage::Failed("Cancelled (esc); nothing was recorded".to_owned());
                    return Vec::new();
                }
                match result {
                    Ok(resp) => {
                        let row = d.prepared.usage_row(&self.config.config.ai, &resp);
                        d.stage = AiStage::Done {
                            text: resp.text,
                            finish: resp.finish,
                            usage: resp.usage,
                        };
                        vec![EffectCmd::Db(DbRequest::Ai(AiDbOp::RecordUsage(row)))]
                    }
                    Err(e) => {
                        d.stage = AiStage::Failed(e);
                        Vec::new()
                    }
                }
            }
            _ => Vec::new(),
        }
    }

    fn persist_ai(&mut self, key: &str, value: toml_edit::Value, now: Instant) -> &'static str {
        let Some(path) = self.home.paths.config_file.clone() else {
            return " (session only)";
        };
        match persist::update_file(&path, |text| {
            persist::set_config_value(text, &["ai", key], value)
        }) {
            Ok(()) => " - saved to config.toml",
            Err(err) => {
                self.push_toast(ToastLevel::Error, format!("Settings not saved: {err}"), now);
                ""
            }
        }
    }

    /// Settings → AI keys (`None` lets Settings / global bindings run).
    pub(crate) fn ai_panel_key(&mut self, key: KeyEvent, now: Instant) -> Option<Vec<EffectCmd>> {
        match key.code {
            KeyCode::Char('t') => Some(self.ai_start_test()),
            KeyCode::Char('+' | '=') | KeyCode::Char('-') => {
                let ai = &mut self.config.config.ai;
                let up = key.code != KeyCode::Char('-');
                ai.monthly_token_budget = if up {
                    ai.monthly_token_budget.saturating_add(BUDGET_STEP)
                } else {
                    ai.monthly_token_budget
                        .saturating_sub(BUDGET_STEP)
                        .max(BUDGET_STEP)
                };
                let value = ai.monthly_token_budget;
                let suffix = self.persist_ai(
                    "monthly_token_budget",
                    toml_edit::Value::from(i64::try_from(value).unwrap_or(i64::MAX)),
                    now,
                );
                self.push_toast(
                    ToastLevel::Success,
                    format!(
                        "Monthly AI budget: {} weighted tokens{suffix}",
                        muster_ai::budget::human_tokens(value)
                    ),
                    now,
                );
                Some(Vec::new())
            }
            KeyCode::Char('p') => {
                let ai = &mut self.config.config.ai;
                ai.always_preview = !ai.always_preview;
                let on = ai.always_preview;
                let suffix = self.persist_ai("always_preview", toml_edit::Value::from(on), now);
                self.push_toast(
                    ToastLevel::Success,
                    format!(
                        "Always preview AI payloads: {}{suffix}",
                        if on { "on" } else { "off" }
                    ),
                    now,
                );
                Some(Vec::new())
            }
            KeyCode::Char('r') => {
                self.ai_refresh_panel();
                Some(vec![EffectCmd::Db(DbRequest::Ai(AiDbOp::Load {
                    start: false,
                    window: None,
                }))])
            }
            _ => None,
        }
    }
}
