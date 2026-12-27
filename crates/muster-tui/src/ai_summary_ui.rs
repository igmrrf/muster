//! AI summaries in the TUI: the **Brief overlay** (`b`), the Home `brief` and `digest` widgets
//! (`r` regenerates), and the summary hooks the Shutdown / Weekly reviews call
//! ([`Model::summary_open`] with [`SummaryKind::Standup`] / [`SummaryKind::Weekly`]).
//!
//! Flow: the DB worker loads a [`SummaryData`] snapshot for the kind's own period
//! ([`SummaryDbOp::Gather`]). A valid cached AI output renders at once with zero requests.
//! Otherwise the call goes through the shared AI pipeline ([`Model::ai_open_request`]: consent,
//! budget, `ctrl-p` preview) with the request's event window; once sent, the reply streams
//! into the overlay (`esc` cancels). Unconfigured AI, an all-excluded context, consent
//! declined, the budget soft stop, refusal, truncation, timeout, failure and cancel all show
//! the deterministic template with its label instead. Successful replies are cached
//! ([`SummaryDbOp::Put`]); the Home widgets re-read the cache whenever the database changes
//! and validate each row against the current workspace settings before showing it.

use std::collections::HashMap;
use std::sync::Arc;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use jiff::Timestamp;
use muster_ai::features::summary::{
    Fallback, SummaryData, SummaryKind, ai_label_with, cache_lookup, cache_row, excluded_footer,
    period, prompt,
};
use muster_ai::features::template;
use muster_ai::session::{PrepareError, Prepared};
use muster_ai::{CancelToken, FinishReason};
use muster_core::{Context, FeedsConfig, Workspace};
use muster_store::{AiSummariesRepo, AiSummaryRow, Store};

use crate::ai_ui::{AiDbOp, AiDialog, AiRequest, EventWindow};
use crate::ai_worker::AiEvent;
use crate::db::{DbRequest, DbResponse};
use crate::keymap::Action;
use crate::model::{EffectCmd, Model, Screen, ToastLevel};

/// Kinds shown on Home (cache rows are kept in memory for these).
pub const HOME_KINDS: [SummaryKind; 2] = [SummaryKind::Brief, SummaryKind::Digest];

/// A summary call travelling through the AI pipeline.
#[derive(Debug, Clone)]
pub struct SummaryHook {
    pub kind: SummaryKind,
    pub data: Arc<SummaryData>,
}

impl PartialEq for SummaryHook {
    fn eq(&self, other: &Self) -> bool {
        self.kind == other.kind && Arc::ptr_eq(&self.data, &other.data)
    }
}

/// What the overlay shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OverlayBody {
    /// Loading the snapshot / waiting for consent or preview.
    Loading,
    Streaming(String),
    Ai {
        text: String,
        cached: bool,
    },
    Template {
        text: String,
    },
}

/// The summary overlay (Brief overlay for `b`; also standup / weekly / digest).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SummaryOverlay {
    pub kind: SummaryKind,
    pub body: OverlayBody,
    /// `AI · <Provider> · <model>` or `Template · <why>`.
    pub label: String,
    /// Local-only excluded-workspace lines (never sent).
    pub footer: Vec<String>,
    pub scroll: u16,
}

impl SummaryOverlay {
    /// Text `y` copies (reply or template, plus the footer).
    #[must_use]
    pub fn copy_text(&self) -> Option<String> {
        let main = match &self.body {
            OverlayBody::Ai { text, .. } | OverlayBody::Template { text } => text.clone(),
            OverlayBody::Loading | OverlayBody::Streaming(_) => return None,
        };
        if self.footer.is_empty() {
            Some(main)
        } else {
            Some(format!("{main}\n\n{}", self.footer.join("\n")))
        }
    }
}

/// The call whose reply is streaming.
#[derive(Debug, Clone)]
pub struct RunningSummary {
    pub job: u64,
    pub hook: SummaryHook,
    pub prepared: Box<Prepared>,
    pub cancel: CancelToken,
}

/// Summary state on the model.
#[derive(Debug, Clone, Default)]
pub struct SummaryUiState {
    pub overlay: Option<SummaryOverlay>,
    pub running: Option<RunningSummary>,
    /// Cached rows per Home kind (newest first), for the current period.
    pub cache: HashMap<SummaryKind, Vec<AiSummaryRow>>,
    /// Re-read the cache on the next tick.
    pub cache_stale: bool,
    pub cache_loading: bool,
    /// The first cache read happened.
    pub cache_ready: bool,
}

/// DB worker operations.
#[derive(Debug, Clone, PartialEq)]
pub enum SummaryDbOp {
    /// Load the snapshot for `kind` (and its cached rows); `regenerate` skips the cache.
    Gather {
        kind: SummaryKind,
        context: Context,
        feeds: Box<FeedsConfig>,
        now: Timestamp,
        regenerate: bool,
        /// Zone of the summary period; `None` = the system zone (Home, `b`). The review
        /// wizards pass `calendar.tz`, the zone of their own data.
        tz: Option<jiff::tz::TimeZone>,
    },
    /// Read the cached Home rows (brief for today, latest digest).
    LoadCache { now: Timestamp },
    /// Store an AI reply.
    Put(AiSummaryRow),
}

/// Result of a [`SummaryDbOp`].
#[derive(Debug, Clone)]
pub enum SummaryDbResult {
    Gathered {
        kind: SummaryKind,
        data: Result<Arc<SummaryData>, String>,
        rows: Vec<AiSummaryRow>,
        regenerate: bool,
    },
    Cache(Result<HashMap<SummaryKind, Vec<AiSummaryRow>>, String>),
    Stored(Result<(), String>),
}

impl PartialEq for SummaryDbResult {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Cache(a), Self::Cache(b)) => a == b,
            (Self::Stored(a), Self::Stored(b)) => a == b,
            _ => false,
        }
    }
}

fn load_cache(
    store: &Store,
    now: Timestamp,
    tz: &jiff::tz::TimeZone,
) -> Result<HashMap<SummaryKind, Vec<AiSummaryRow>>, muster_store::StoreError> {
    let mut out = HashMap::new();
    for kind in HOME_KINDS {
        let p = period(kind, now, tz);
        out.insert(
            kind,
            AiSummariesRepo::list(store.connection(), kind.key(), &p.key)?,
        );
    }
    Ok(out)
}

/// Run a [`SummaryDbOp`] on the DB worker.
pub fn handle_summary_op(store: &mut Store, op: SummaryDbOp) -> DbResponse {
    let conn = store.connection();
    let tz = jiff::tz::TimeZone::system();
    let res = match op {
        SummaryDbOp::Gather {
            kind,
            context,
            feeds,
            now,
            regenerate,
            tz: period_tz,
        } => {
            let tz = period_tz.unwrap_or(tz);
            let items = if kind == SummaryKind::Digest {
                muster_daemon::ai_jobs::digest_items(conn, &feeds, now).unwrap_or_default()
            } else {
                Vec::new()
            };
            let data = muster_ai::features::gather::gather(
                conn,
                kind,
                now,
                &tz,
                context,
                items,
                feeds.interests.clone(),
            )
            .map_err(|e| e.to_string());
            let rows = match &data {
                Ok(d) => AiSummariesRepo::list(conn, kind.key(), &d.period.key).unwrap_or_default(),
                Err(_) => Vec::new(),
            };
            SummaryDbResult::Gathered {
                kind,
                data: data.map(Arc::new),
                rows,
                regenerate,
            }
        }
        SummaryDbOp::LoadCache { now } => {
            SummaryDbResult::Cache(load_cache(store, now, &tz).map_err(|e| e.to_string()))
        }
        SummaryDbOp::Put(row) => SummaryDbResult::Stored(
            AiSummariesRepo::put(conn, &row)
                .map(|_| ())
                .map_err(|e| e.to_string()),
        ),
    };
    DbResponse::AiSummary(res)
}

/// A worker error message mapped to a fallback.
fn fallback_from_message(msg: &str) -> Fallback {
    if msg.contains("timed out") {
        Fallback::Timeout
    } else {
        Fallback::Failed(msg.to_owned())
    }
}

/// Resolved AI settings of every workspace (`ai`, `ai_provider` with parents applied).
fn ai_settings(workspaces: &[Workspace]) -> Vec<(muster_core::WorkspaceId, bool, Option<String>)> {
    workspaces
        .iter()
        .map(|w| {
            let parent = w
                .parent_id
                .and_then(|p| workspaces.iter().find(|x| x.id == p));
            let s = w.resolve_settings(parent);
            (w.id, s.ai_enabled, s.ai_provider)
        })
        .collect()
}

impl Model {
    /// Open the summary overlay for `kind`: cached AI output when valid (unless
    /// `regenerate`), otherwise a new AI call or the template. The Shutdown / Weekly reviews
    /// call this with [`SummaryKind::Daily`] / [`SummaryKind::Weekly`].
    pub fn summary_open(&mut self, kind: SummaryKind, regenerate: bool) -> Vec<EffectCmd> {
        self.summary_open_with(kind, regenerate, None)
    }

    /// [`Model::summary_open`] for a period in `tz` (the review wizards' `calendar.tz`).
    pub fn summary_open_in(
        &mut self,
        kind: SummaryKind,
        regenerate: bool,
        tz: jiff::tz::TimeZone,
    ) -> Vec<EffectCmd> {
        self.summary_open_with(kind, regenerate, Some(tz))
    }

    fn summary_open_with(
        &mut self,
        kind: SummaryKind,
        regenerate: bool,
        tz: Option<jiff::tz::TimeZone>,
    ) -> Vec<EffectCmd> {
        if self.ai.dialog.is_some() || self.ai_summary.running.is_some() {
            self.push_toast(
                ToastLevel::Info,
                "An AI request is already running",
                std::time::Instant::now(),
            );
            return Vec::new();
        }
        self.ai_summary.overlay = Some(SummaryOverlay {
            kind,
            body: OverlayBody::Loading,
            label: String::new(),
            footer: Vec::new(),
            scroll: 0,
        });
        self.dirty = true;
        vec![EffectCmd::Db(DbRequest::AiSummary(SummaryDbOp::Gather {
            kind,
            context: self.active_context,
            feeds: Box::new(self.config.feeds.clone()),
            now: self.now_timestamp(),
            regenerate,
            tz,
        }))]
    }

    /// Cached rows of `kind` valid for the current workspaces / context.
    #[must_use]
    pub fn summary_cached(
        &self,
        kind: SummaryKind,
    ) -> Option<muster_ai::features::summary::CacheHit> {
        let rows = self.ai_summary.cache.get(&kind)?;
        let label = self.active_context_label();
        cache_lookup(
            rows,
            &self.config.config.ai,
            &self.workspaces,
            &self.active_context,
            &label,
        )
    }

    fn summary_show_template(&mut self, data: &SummaryData, fb: &Fallback) {
        let t = template::render(data);
        let mut label = fb.label_with(self.glyphs.sep_dot());
        if let Some(d) = fb.detail() {
            label.push_str(&format!(" ({d})"));
        }
        self.ai_summary.overlay = Some(SummaryOverlay {
            kind: data.kind,
            body: OverlayBody::Template { text: t.text },
            label,
            footer: Vec::new(),
            scroll: 0,
        });
        self.dirty = true;
    }

    /// The DB worker answered a [`SummaryDbOp`].
    pub(crate) fn summary_db_result(&mut self, res: SummaryDbResult) -> Vec<EffectCmd> {
        self.dirty = true;
        match res {
            SummaryDbResult::Cache(Ok(cache)) => {
                self.ai_summary.cache = cache;
                self.ai_summary.cache_loading = false;
                self.ai_summary.cache_ready = true;
                Vec::new()
            }
            SummaryDbResult::Cache(Err(e)) => {
                self.ai_summary.cache_loading = false;
                tracing::warn!(error = %e, "summary cache read failed");
                Vec::new()
            }
            SummaryDbResult::Stored(r) => {
                if let Err(e) = r {
                    tracing::warn!(error = %e, "summary cache write failed");
                }
                self.ai_summary.cache_stale = true;
                Vec::new()
            }
            SummaryDbResult::Gathered {
                kind,
                data,
                rows,
                regenerate,
            } => {
                if self.ai_summary.overlay.as_ref().map(|o| o.kind) != Some(kind) {
                    return Vec::new();
                }
                let data = match data {
                    Ok(d) => d,
                    Err(e) => {
                        self.ai_summary.overlay = None;
                        self.push_toast(
                            ToastLevel::Error,
                            format!("Summary data: {e}"),
                            std::time::Instant::now(),
                        );
                        return Vec::new();
                    }
                };
                if !regenerate {
                    let label = self.active_context_label();
                    if let Some(hit) = cache_lookup(
                        &rows,
                        &self.config.config.ai,
                        &self.workspaces,
                        &self.active_context,
                        &label,
                    ) {
                        let provider = muster_ai::preset::resolve_spec(
                            &self.config.config.ai,
                            &hit.row.provider,
                        )
                        .map_or_else(|_| hit.row.provider.clone(), |s| s.display_name);
                        let at = hit
                            .row
                            .created_at
                            .to_zoned_datetime(self.calendar.tz.clone())
                            .strftime("%H:%M");
                        self.ai_summary.overlay = Some(SummaryOverlay {
                            kind,
                            body: OverlayBody::Ai {
                                text: hit.row.body.clone(),
                                cached: true,
                            },
                            label: format!(
                                "{} {} cached {at}",
                                ai_label_with(&provider, &hit.row.model, self.glyphs.sep_dot()),
                                self.glyphs.sep_dot()
                            ),
                            footer: excluded_footer(&hit.scope, &data),
                            scroll: 0,
                        });
                        return Vec::new();
                    }
                }
                if kind == SummaryKind::Digest && data.feed_items.is_empty() {
                    self.summary_show_template(&data, &Fallback::NoItems);
                    return Vec::new();
                }
                let window = (kind != SummaryKind::Digest).then_some(EventWindow {
                    from: data.period.events_from,
                    to: data.period.events_to,
                });
                let hook = SummaryHook {
                    kind,
                    data: Arc::clone(&data),
                };
                let cmds = self.ai_open_request(AiRequest {
                    feature: kind.feature(),
                    prompt: prompt(kind),
                    title: kind.title().to_owned(),
                    window,
                    summary: Some(hook),
                });
                if cmds.is_empty() {
                    self.summary_show_template(&data, &Fallback::Failed("AI busy".into()));
                }
                cmds
            }
        }
    }

    /// `prepare` failed for a summary call: show the template (no error banner).
    pub(crate) fn summary_prepare_failed(
        &mut self,
        hook: &SummaryHook,
        err: &PrepareError,
    ) -> Vec<EffectCmd> {
        let fb = Fallback::from_prepare(err, &hook.data.context_label());
        self.summary_show_template(&hook.data, &fb);
        Vec::new()
    }

    /// The pre-send dialog closed without sending (consent declined, budget stop, cancel).
    pub(crate) fn summary_not_sent(&mut self, hook: &SummaryHook, fb: Fallback) {
        self.summary_show_template(&hook.data, &fb);
    }

    /// A summary call was sent: its reply streams into the overlay.
    pub(crate) fn summary_handoff(&mut self, d: AiDialog) {
        let Some(hook) = d.summary else {
            return;
        };
        self.ai_summary.overlay = Some(SummaryOverlay {
            kind: hook.kind,
            body: OverlayBody::Streaming(String::new()),
            label: d.prepared.pill_with(self.glyphs.sep_dot()),
            footer: excluded_footer(&d.prepared.scope, &hook.data),
            scroll: 0,
        });
        self.ai_summary.running = Some(RunningSummary {
            job: d.job,
            hook,
            prepared: d.prepared,
            cancel: d.cancel,
        });
        self.dirty = true;
    }

    /// Worker events for the running summary (`None` = not ours).
    pub(crate) fn summary_ai_event(&mut self, ev: &AiEvent) -> Option<Vec<EffectCmd>> {
        let running = self.ai_summary.running.as_ref()?;
        match ev {
            AiEvent::Delta { job, text } if *job == running.job => {
                if let Some(SummaryOverlay {
                    body: OverlayBody::Streaming(acc),
                    ..
                }) = self.ai_summary.overlay.as_mut()
                {
                    acc.push_str(text);
                    self.dirty = true;
                }
                Some(Vec::new())
            }
            AiEvent::Finished {
                job,
                result,
                cancelled,
            } if *job == running.job => {
                let run = self.ai_summary.running.take()?;
                self.dirty = true;
                let data = Arc::clone(&run.hook.data);
                if *cancelled {
                    self.summary_show_template(&data, &Fallback::Cancelled);
                    return Some(Vec::new());
                }
                let mut cmds = Vec::new();
                match result {
                    Ok(resp) => {
                        let usage = run.prepared.usage_row(&self.config.config.ai, resp);
                        cmds.push(EffectCmd::Db(DbRequest::Ai(AiDbOp::RecordUsage(usage))));
                        let fb = Fallback::from_finish(resp.finish).or_else(|| {
                            resp.text
                                .trim()
                                .is_empty()
                                .then(|| Fallback::Failed("empty reply".into()))
                        });
                        if let Some(fb) = fb {
                            self.summary_show_template(&data, &fb);
                        } else {
                            let row =
                                cache_row(&data, &run.prepared, &resp.text, self.now_timestamp());
                            let footer = excluded_footer(&run.prepared.scope, &data);
                            self.ai_summary.overlay = Some(SummaryOverlay {
                                kind: data.kind,
                                body: OverlayBody::Ai {
                                    text: resp.text.trim().to_owned(),
                                    cached: false,
                                },
                                label: ai_label_with(
                                    &run.prepared.route.spec.display_name,
                                    &run.prepared.route.model,
                                    self.glyphs.sep_dot(),
                                ),
                                footer,
                                scroll: 0,
                            });
                            debug_assert_eq!(resp.finish, FinishReason::Stop);
                            cmds.push(EffectCmd::Db(DbRequest::AiSummary(SummaryDbOp::Put(row))));
                        }
                    }
                    Err(e) => self.summary_show_template(&data, &fallback_from_message(e)),
                }
                Some(cmds)
            }
            _ => None,
        }
    }

    /// `b`: jump to the Home brief and open the Brief overlay over it.
    pub(crate) fn summary_action(
        &mut self,
        action: Action,
        now: std::time::Instant,
    ) -> Option<Vec<EffectCmd>> {
        if action != Action::OpenDailyBrief {
            return None;
        }
        let mut cmds = self.home_action(action, now).unwrap_or_default();
        cmds.extend(self.summary_open(SummaryKind::Brief, false));
        Some(cmds)
    }

    /// Keys for the overlay (modal) and Home `r` on a focused `brief` / `digest` widget.
    pub(crate) fn summary_pre_key(&mut self, key: KeyEvent) -> Option<Vec<EffectCmd>> {
        let plain = key.modifiers.is_empty() || key.modifiers == KeyModifiers::SHIFT;
        if self.ai_summary.overlay.is_none() {
            if self.screen != Screen::Home
                || self.pending_prefix.is_some()
                || self.home.editor.is_some()
                || !plain
                || key.code != KeyCode::Char('r')
            {
                return None;
            }
            let kind = match self.focused_widget().map(|w| w.kind.as_str()) {
                Some("brief") => SummaryKind::Brief,
                Some("digest") => SummaryKind::Digest,
                _ => return None,
            };
            return Some(self.summary_open(kind, true));
        }
        self.dirty = true;
        let streaming = self.ai_summary.running.is_some();
        let mut cmds = Vec::new();
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => {
                if let Some(run) = self.ai_summary.running.take() {
                    run.cancel.cancel();
                    let data = Arc::clone(&run.hook.data);
                    self.summary_show_template(&data, &Fallback::Cancelled);
                    self.push_toast(
                        ToastLevel::Info,
                        "AI request cancelled; nothing was cached",
                        std::time::Instant::now(),
                    );
                } else {
                    self.summary_close();
                }
            }
            KeyCode::Enter if !streaming => self.summary_close(),
            KeyCode::Char('y') if !streaming => {
                if let Some(text) = self
                    .ai_summary
                    .overlay
                    .as_ref()
                    .and_then(SummaryOverlay::copy_text)
                {
                    cmds.push(EffectCmd::CopyOsc52(text));
                    self.push_toast(
                        ToastLevel::Success,
                        "Copied to clipboard (OSC 52)",
                        std::time::Instant::now(),
                    );
                }
            }
            KeyCode::Char('r') if !streaming => {
                let kind = self.ai_summary.overlay.as_ref().map(|o| o.kind)?;
                // Regenerating from a review wizard keeps the wizard's zone.
                if self.screen == Screen::Review && self.review.wizard.is_some() {
                    let tz = self.calendar.tz.clone();
                    return Some(self.summary_open_in(kind, true, tz));
                }
                return Some(self.summary_open(kind, true));
            }
            KeyCode::Char('j') | KeyCode::Down => {
                if let Some(o) = self.ai_summary.overlay.as_mut() {
                    o.scroll = o.scroll.saturating_add(1);
                }
            }
            KeyCode::Char('k') | KeyCode::Up => {
                if let Some(o) = self.ai_summary.overlay.as_mut() {
                    o.scroll = o.scroll.saturating_sub(1);
                }
            }
            _ => {}
        }
        Some(cmds)
    }

    /// Close the overlay. While it still shows "Preparing…" (snapshot gathered, AI data
    /// loading), the queued summary request is dropped too, so nothing is sent when the
    /// `AiDbOp::Load` result arrives.
    fn summary_close(&mut self) {
        self.ai_summary.overlay = None;
        if self
            .ai
            .pending
            .as_ref()
            .is_some_and(|req| req.summary.is_some())
        {
            self.ai.pending = None;
        }
    }

    /// Whether a queued summary request still has its "Preparing…" overlay open; a request
    /// whose overlay was closed or replaced must not be sent.
    pub(crate) fn summary_request_live(&self, hook: &SummaryHook) -> bool {
        self.ai_summary
            .overlay
            .as_ref()
            .is_some_and(|o| o.kind == hook.kind && matches!(o.body, OverlayBody::Loading))
    }

    /// Per-tick: (re)load the Home cache when the database changed.
    pub(crate) fn summary_tick(&mut self) -> Option<EffectCmd> {
        let s = &mut self.ai_summary;
        if s.cache_loading || (s.cache_ready && !s.cache_stale) {
            return None;
        }
        s.cache_loading = true;
        s.cache_stale = false;
        Some(EffectCmd::Db(DbRequest::AiSummary(
            SummaryDbOp::LoadCache {
                now: self.now_timestamp(),
            },
        )))
    }

    /// After a snapshot: the cache may have changed. A workspace `ai` / `ai_provider` flip
    /// drops the in-memory rows that included it at once (the store trigger already deleted
    /// them on disk; this keeps the screen in step before the re-read).
    pub(crate) fn summary_after_snapshot(&mut self, previous: &[Workspace]) {
        self.ai_summary.cache_stale = true;
        if previous.is_empty() {
            return;
        }
        let before = ai_settings(previous);
        let after = ai_settings(&self.workspaces);
        let changed: Vec<_> = before
            .iter()
            .filter(|b| !after.contains(b))
            .map(|b| b.0)
            .collect();
        if changed.is_empty() {
            return;
        }
        for rows in self.ai_summary.cache.values_mut() {
            rows.retain(|r| !r.workspace_ids.iter().any(|id| changed.contains(id)));
        }
        self.dirty = true;
    }
}
