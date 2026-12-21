//! Feeds reader screen (`6`) and Home news widgets (SPEC §7.2, §7.3, §12.4).
//!
//! - Three-pane reader: sources (+ Saved / Read later) → deduplicated items with combined source
//!   badges and interest badges → lazily loaded readability preview, HN / Lobsters comment trees
//!   (`c`, with a picker when an item has both), `s` read-later, `a` reading task, `m` compact mute
//!   picker (applied at once, optional save back to `feeds.toml`), `o` open, `r` refresh and a
//!   `Ranked` / `Newest` toggle (`t`).
//! - Home news widgets (`feed`, `oss_news`, `github_trending`, `releases`, `arxiv`) render from the
//!   SQLite cache; the first visit to Home (or Feeds) starts a non-blocking background refresh.
//!
//! The model never touches the network or SQLite for feeds: it emits [`EffectCmd::Feed`] requests
//! handled by [`worker::FeedWorker`] and applies the [`worker::FeedResponse`]s it gets back.

pub mod images;
pub mod markdown;
pub mod task_db;
pub mod widgets;
pub mod worker;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use muster_core::config::WidgetConfig;
use muster_feeds::view::FeedSort;
use muster_feeds::{
    CommentThread, Discussion, DiscussionKind, FeedItemView, MuteKind, MuteRule, RefreshMode,
    discussions,
};
use muster_store::FeedMuteRecord;
use ratatui::layout::Rect;

use crate::feeds::widgets::{
    ReaderSource, is_feed_widget, reader_items, reader_sources, widget_items,
};
use crate::feeds::worker::{FeedRequest, FeedResponse, LoadedArticle, NewsCache, RefreshSummary};
use crate::keymap::Action;
use crate::model::{EffectCmd, Model, Screen, ToastLevel};
use crate::motion::MotionEvent;
use crate::opener::validate_open_url;
use crate::pane_search::{PaneSearch, SearchKeyOutcome};

/// Non-blocking hint shown by news widgets when the last refresh could not reach any source.
pub const OFFLINE_HINT: &str = "Offline — press R to refresh when connected";

/// How often scheduled (`Due`) refreshes are considered while Home or Feeds is visible.
pub const SCHEDULE_CHECK: Duration = Duration::from_secs(5 * 60);

/// Focused reader pane.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ReaderPane {
    Sources,
    #[default]
    Items,
    Preview,
}

/// Article load state of one item (lazy: only after `enter`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArticleState {
    Loading,
    Ready(LoadedArticle),
    Failed(String),
}

/// Comment thread load state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommentsLoad {
    Loading,
    Ready(Box<CommentThread>),
    Failed(String),
}

/// The comment tree shown in the preview pane (`c`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommentsView {
    pub item_id: String,
    pub discussion: Discussion,
    pub load: CommentsLoad,
    pub scroll: u16,
}

/// Picker shown when an item has several discussion sources.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscussionPicker {
    pub item_id: String,
    pub options: Vec<Discussion>,
    pub cursor: usize,
}

/// Compact mute picker (`m`): source / domain / editable keyword.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MutePicker {
    pub item_title: String,
    /// `(source key, label)`.
    pub source: Option<(String, String)>,
    pub domain: Option<String>,
    pub keyword: String,
    /// 0 = source, 1 = domain, 2 = keyword.
    pub cursor: usize,
    /// Set once a rule was applied: the picker then offers saving to `feeds.toml`.
    pub applied: Option<String>,
}

impl MutePicker {
    /// Rows as `(kind, value, enabled)`.
    #[must_use]
    pub fn rows(&self) -> [(MuteKind, String, bool); 3] {
        [
            (
                MuteKind::Source,
                self.source
                    .as_ref()
                    .map(|s| s.0.clone())
                    .unwrap_or_default(),
                self.source.is_some(),
            ),
            (
                MuteKind::Domain,
                self.domain.clone().unwrap_or_default(),
                self.domain.is_some(),
            ),
            (MuteKind::Keyword, self.keyword.clone(), true),
        ]
    }
}

/// Feeds reader + news widget state carried by [`Model`].
#[derive(Debug, Clone, Default)]
pub struct FeedsUiState {
    /// A [`worker::FeedWorker`] is attached (background refreshes are scheduled).
    pub worker_attached: bool,
    /// `feeds.toml` (target of the mute picker's save-back).
    pub feeds_file: Option<PathBuf>,
    pub cache: Option<NewsCache>,
    pub cache_error: Option<String>,
    /// The last refresh reached no source (network errors only).
    pub offline: bool,
    pub refreshing: bool,
    /// The running refresh was requested by the user (`r` / `R`): report its outcome.
    pub manual_refresh: bool,
    pub initial_refresh_sent: bool,
    pub last_refresh_at: Option<Instant>,
    /// Items new in the latest refresh (fade-in).
    pub new_ids: HashSet<String>,
    /// Memoised widget rows, keyed by [`widget_key`].
    pub widget_views: HashMap<String, Vec<FeedItemView>>,
    /// Selected row inside the focused Home news widget.
    pub widget_cursor: usize,
    // Reader
    pub pane: ReaderPane,
    pub sources: Vec<ReaderSource>,
    /// Rows each source lists (mutes applied, saved items exempt), parallel to `sources`.
    pub source_counts: Vec<usize>,
    pub source_idx: usize,
    pub source_search: PaneSearch,
    pub list: Vec<FeedItemView>,
    pub item_idx: usize,
    pub item_search: PaneSearch,
    /// `t` override of the selected source's default sort.
    pub sort_override: Option<FeedSort>,
    pub preview_scroll: u16,
    pub articles: HashMap<String, ArticleState>,
    pub comments: Option<CommentsView>,
    pub picker: Option<DiscussionPicker>,
    pub mute: Option<MutePicker>,
    /// Optional inline images of the opened article (Kitty / Sixel / iTerm2 terminals only).
    pub images: images::InlineImages,
    /// Screen rects of the news widgets drawn in the last frame (target of the refresh fade-in).
    pub news_rects: RefCell<Vec<Rect>>,
}

impl FeedsUiState {
    /// Selected reader source.
    #[must_use]
    pub fn current_source(&self) -> ReaderSource {
        self.sources
            .get(self.source_idx)
            .cloned()
            .unwrap_or(ReaderSource::All)
    }

    /// Active sort of the reader list.
    #[must_use]
    pub fn sort(&self) -> FeedSort {
        self.sort_override
            .unwrap_or_else(|| self.current_source().default_sort())
    }

    /// Selected reader item.
    #[must_use]
    pub fn selected(&self) -> Option<&FeedItemView> {
        self.list.get(self.item_idx)
    }
}

/// Memo key for a news widget's rows.
#[must_use]
pub fn widget_key(w: &WidgetConfig) -> String {
    format!(
        "{}|{}|{}",
        w.kind,
        w.sources.join(","),
        w.language.join(",")
    )
}

/// Text the reader's item `/` search matches against.
fn item_search_text(v: &FeedItemView) -> String {
    format!(
        "{} {} {}",
        v.item.title,
        v.domain.as_deref().unwrap_or(""),
        v.badge_line()
    )
}

fn plain(key: KeyEvent) -> bool {
    key.modifiers.is_empty() || key.modifiers == KeyModifiers::SHIFT
}

impl Model {
    /// Attach the background feed worker (`feeds_file` is the save-back target for mutes).
    pub fn init_feeds(&mut self, feeds_file: Option<PathBuf>) {
        self.feeds.worker_attached = true;
        self.feeds.feeds_file = feeds_file;
    }

    /// Recompute the reader list (keeping the selected item) and every news widget's rows.
    pub fn refresh_feed_views(&mut self) {
        let now = self.now_timestamp();
        let Some(cache) = self.feeds.cache.as_ref() else {
            return;
        };
        let cfg = &self.config.feeds;
        let sources = reader_sources(cache);
        let current = self.feeds.current_source();
        self.feeds.source_idx = sources.iter().position(|s| *s == current).unwrap_or(0);
        let source = sources
            .get(self.feeds.source_idx)
            .cloned()
            .unwrap_or(ReaderSource::All);
        let sort = self
            .feeds
            .sort_override
            .unwrap_or_else(|| source.default_sort());
        let selected_id = self.feeds.selected().map(|v| v.item.id.clone());
        let list = reader_items(cache, cfg, &source, sort, now);
        self.feeds.item_idx = selected_id
            .and_then(|id| list.iter().position(|v| v.item.id == id))
            .unwrap_or_else(|| self.feeds.item_idx.min(list.len().saturating_sub(1)));
        let mut views = HashMap::new();
        for page in &self.config.home.page {
            for w in page.widget.iter().filter(|w| is_feed_widget(&w.kind)) {
                views
                    .entry(widget_key(w))
                    .or_insert_with(|| widget_items(w, cache, cfg, now));
            }
        }
        // Counts match the rows the reader shows (mute-filtered, saved items exempt).
        self.feeds.source_counts = sources
            .iter()
            .map(|s| {
                if *s == source {
                    list.len()
                } else {
                    reader_items(cache, cfg, s, FeedSort::Newest, now).len()
                }
            })
            .collect();
        self.feeds.sources = sources;
        self.feeds.list = list;
        self.feeds.widget_views = views;
        self.refresh_feed_searches();
        let max = self.focused_news_rows().len().saturating_sub(1);
        self.feeds.widget_cursor = self.feeds.widget_cursor.min(max);
        self.dirty = true;
    }

    /// Rows of the focused Home widget when it is a news widget.
    #[must_use]
    pub fn focused_news_rows(&self) -> &[FeedItemView] {
        self.focused_widget()
            .filter(|w| is_feed_widget(&w.kind))
            .and_then(|w| self.feeds.widget_views.get(&widget_key(w)))
            .map_or(&[], Vec::as_slice)
    }

    /// The item `o` / `s` / `a` / `c` / `m` act on: the reader selection on Feeds, the selected
    /// row of the focused news widget on Home.
    #[must_use]
    pub fn feed_target(&self) -> Option<FeedItemView> {
        match self.screen {
            Screen::Feeds => self.feeds.selected().cloned(),
            Screen::Home => self
                .focused_news_rows()
                .get(self.feeds.widget_cursor)
                .cloned(),
            _ => None,
        }
    }

    /// Queue a refresh. A manual `r` on Feeds with one source selected polls only that source.
    fn request_refresh(&mut self, mode: RefreshMode, manual: bool, now: Instant) -> Vec<EffectCmd> {
        self.request_refresh_scoped(mode, manual, manual, now)
    }

    fn request_refresh_scoped(
        &mut self,
        mode: RefreshMode,
        manual: bool,
        selected_only: bool,
        now: Instant,
    ) -> Vec<EffectCmd> {
        if !self.feeds.worker_attached {
            return Vec::new();
        }
        // With a daemon connected, manual refreshes run there; new items arrive
        // through its `db_changed` event.
        if manual && let Some(cmd) = self.daemon_refresh_effects(now) {
            return vec![cmd];
        }
        if self.feeds.refreshing {
            // One refresh at a time: a manual request just asks for the running one's outcome.
            if manual {
                self.feeds.manual_refresh = true;
                self.push_toast(ToastLevel::Info, "A feed refresh is already running", now);
            }
            return Vec::new();
        }
        self.feeds.initial_refresh_sent = true;
        self.feeds.refreshing = true;
        self.feeds.manual_refresh |= manual;
        self.feeds.last_refresh_at = Some(now);
        self.dirty = true;
        let source_ids = match (&self.screen, self.feeds.current_source()) {
            (Screen::Feeds, ReaderSource::Source { id, .. }) if selected_only => Some(vec![id]),
            _ => None,
        };
        if manual {
            self.push_toast(ToastLevel::Info, "Refreshing feeds...", now);
        }
        vec![EffectCmd::Feed(FeedRequest::Refresh { mode, source_ids })]
    }

    /// First visit to Home / Feeds starts a background refresh; later, due sources are polled
    /// every few minutes while either screen is visible. Never blocks.
    pub(crate) fn feeds_tick(&mut self, now: Instant) -> Vec<EffectCmd> {
        // Scheduled refreshes run only in the scheduler-lease holder, never alongside a daemon.
        // Other TUIs reload the cache on `db_changed` / `data_version`.
        if !self.feeds.worker_attached
            || !self.daemon.lease_held
            || self.daemon.connected
            || self.time.focus_mode
            || !matches!(self.screen, Screen::Home | Screen::Feeds)
            || self.feeds.refreshing
        {
            return Vec::new();
        }
        if !self.feeds.initial_refresh_sent {
            return self.request_refresh(RefreshMode::Due, false, now);
        }
        if self
            .feeds
            .last_refresh_at
            .is_some_and(|t| now.saturating_duration_since(t) >= SCHEDULE_CHECK)
        {
            return self.request_refresh(RefreshMode::Due, false, now);
        }
        Vec::new()
    }

    /// Apply a [`FeedResponse`] from the worker.
    pub fn apply_feed_response(&mut self, resp: FeedResponse, now: Instant) -> Vec<EffectCmd> {
        self.dirty = true;
        match resp {
            FeedResponse::Cache(Ok(cache)) => {
                self.feeds.cache = Some(*cache);
                self.feeds.cache_error = None;
                self.refresh_feed_views();
                Vec::new()
            }
            FeedResponse::Cache(Err(err)) => {
                self.feeds.cache_error = Some(err);
                Vec::new()
            }
            FeedResponse::Refreshed(result) => self.apply_refresh(result, now),
            FeedResponse::Article { item_id, result } => {
                let state = match result {
                    Ok(a) => ArticleState::Ready(a),
                    Err(e) => ArticleState::Failed(e),
                };
                self.feeds.articles.insert(item_id.clone(), state);
                let open = self.feeds.pane == ReaderPane::Preview
                    && self.feeds.comments.is_none()
                    && self.feeds.selected().is_some_and(|v| v.item.id == item_id);
                if open {
                    self.load_article_images(&item_id)
                } else {
                    Vec::new()
                }
            }
            FeedResponse::Image {
                item_id,
                url,
                result,
            } => {
                let imgs = &mut self.feeds.images;
                if imgs.item_id.as_deref() == Some(item_id.as_str())
                    && let Some(entry) = imgs.entries.get_mut(&url)
                {
                    *entry = match result {
                        Ok(image) => images::InlineImage::Ready {
                            image,
                            encoded: RefCell::new(None),
                        },
                        Err(e) => images::InlineImage::Failed(e),
                    };
                }
                Vec::new()
            }
            FeedResponse::Comments { item_id, result } => {
                if let Some(c) = self.feeds.comments.as_mut()
                    && c.item_id == item_id
                {
                    c.load = match result {
                        Ok(t) => CommentsLoad::Ready(t),
                        Err(e) => CommentsLoad::Failed(e),
                    };
                }
                Vec::new()
            }
            FeedResponse::Saved { saved, result, .. } => {
                match result {
                    Ok(()) => self.push_toast(
                        ToastLevel::Success,
                        if saved {
                            "Saved to read-later (kept forever, readable offline)"
                        } else {
                            "Removed from read-later"
                        },
                        now,
                    ),
                    Err(e) => {
                        self.push_toast(ToastLevel::Error, format!("Save failed: {e}"), now);
                    }
                }
                vec![EffectCmd::TriggerMotion(MotionEvent::ToastAppear)]
            }
            FeedResponse::MuteAdded { rule, result } => {
                match result {
                    Ok(_) => {
                        if let Some(p) = self.feeds.mute.as_mut() {
                            p.applied = Some(rule.clone());
                        }
                        self.push_toast(ToastLevel::Success, format!("Muted {rule}"), now);
                    }
                    Err(e) => {
                        self.feeds.mute = None;
                        self.push_toast(ToastLevel::Error, format!("Mute failed: {e}"), now);
                    }
                }
                vec![EffectCmd::TriggerMotion(MotionEvent::ToastAppear)]
            }
            FeedResponse::ConfigExported(result) => {
                match result {
                    Ok(msg) => self.push_toast(ToastLevel::Success, msg, now),
                    Err(e) => self.push_toast(
                        ToastLevel::Error,
                        format!("feeds.toml not saved: {e}"),
                        now,
                    ),
                }
                vec![EffectCmd::TriggerMotion(MotionEvent::ToastAppear)]
            }
        }
    }

    fn apply_refresh(
        &mut self,
        result: Result<RefreshSummary, String>,
        now: Instant,
    ) -> Vec<EffectCmd> {
        let manual = std::mem::take(&mut self.feeds.manual_refresh);
        self.feeds.refreshing = false;
        self.feeds.last_refresh_at = Some(now);
        let mut cmds = Vec::new();
        match result {
            Ok(sum) => {
                self.feeds.offline = sum.offline;
                if !sum.new_item_ids.is_empty() {
                    self.feeds.new_ids = sum.new_item_ids.iter().cloned().collect();
                    if self.screen == Screen::Home {
                        cmds.push(EffectCmd::TriggerMotion(MotionEvent::NewsRefresh));
                    }
                }
                if manual {
                    let msg = if sum.offline {
                        OFFLINE_HINT.to_owned()
                    } else if sum.attempted == 0 {
                        "Feeds are up to date (polled recently)".to_owned()
                    } else if sum.failed > 0 {
                        format!(
                            "Feeds refreshed: {} new; {} of {} sources failed (cached items kept)",
                            sum.inserted, sum.failed, sum.attempted
                        )
                    } else {
                        format!("Feeds refreshed: {} new", sum.inserted)
                    };
                    self.push_toast(ToastLevel::Info, msg, now);
                    cmds.push(EffectCmd::TriggerMotion(MotionEvent::ToastAppear));
                }
            }
            Err(err) => {
                tracing::warn!(%err, "feed refresh failed");
                if manual {
                    self.push_toast(ToastLevel::Warn, format!("Refresh failed: {err}"), now);
                    cmds.push(EffectCmd::TriggerMotion(MotionEvent::ToastAppear));
                }
            }
        }
        cmds
    }

    fn feed_open_external(&mut self, now: Instant) -> Vec<EffectCmd> {
        let Some(v) = self.feed_target() else {
            self.push_toast(ToastLevel::Info, "No feed item selected", now);
            return Vec::new();
        };
        match validate_open_url(&v.item.canonical_url) {
            Ok(url) => {
                let mut cmds = self.mark_read(&v.item.id);
                self.push_toast(ToastLevel::Info, format!("Opening {url}"), now);
                cmds.push(EffectCmd::OpenUrl(url));
                cmds
            }
            Err(e) => {
                self.push_toast(ToastLevel::Warn, format!("Cannot open link: {e}"), now);
                Vec::new()
            }
        }
    }

    fn mark_read(&mut self, item_id: &str) -> Vec<EffectCmd> {
        let mut changed = false;
        if let Some(cache) = self.feeds.cache.as_mut()
            && let Some(item) = cache.items.iter_mut().find(|i| i.id == item_id)
            && !item.read
        {
            item.read = true;
            changed = true;
        }
        if changed {
            self.feeds.new_ids.remove(item_id);
            self.refresh_feed_views();
            return vec![EffectCmd::Feed(FeedRequest::MarkRead {
                item_id: item_id.to_owned(),
            })];
        }
        Vec::new()
    }

    fn feed_toggle_saved(&mut self, now: Instant) -> Vec<EffectCmd> {
        let Some(v) = self.feed_target() else {
            self.push_toast(ToastLevel::Info, "No feed item selected", now);
            return Vec::new();
        };
        let saved = !v.item.saved;
        if let Some(cache) = self.feeds.cache.as_mut()
            && let Some(item) = cache.items.iter_mut().find(|i| i.id == v.item.id)
        {
            item.saved = saved;
        }
        self.refresh_feed_views();
        vec![EffectCmd::Feed(FeedRequest::SetSaved {
            item_id: v.item.id,
            saved,
        })]
    }

    fn feed_to_task(&mut self, now: Instant) -> Vec<EffectCmd> {
        let Some(v) = self.feed_target() else {
            self.push_toast(ToastLevel::Info, "No feed item selected", now);
            return Vec::new();
        };
        vec![EffectCmd::Db(crate::db::DbRequest::CreateReadingTask(
            task_db::ReadingTaskRequest {
                title: v.item.title.clone(),
                url: v.item.canonical_url.clone(),
                context: self.active_context,
                urgency_config: self.config.config.urgency.clone(),
            },
        ))]
    }

    fn feed_comments(&mut self, now: Instant) -> Vec<EffectCmd> {
        let Some(v) = self.feed_target() else {
            self.push_toast(ToastLevel::Info, "No feed item selected", now);
            return Vec::new();
        };
        let options = discussions(&v);
        match options.len() {
            0 => {
                self.push_toast(
                    ToastLevel::Info,
                    "No Hacker News or Lobsters discussion for this item",
                    now,
                );
                Vec::new()
            }
            1 => self.load_comments(v.item.id.clone(), options[0].clone()),
            _ => {
                self.feeds.picker = Some(DiscussionPicker {
                    item_id: v.item.id.clone(),
                    options,
                    cursor: 0,
                });
                self.dirty = true;
                Vec::new()
            }
        }
    }

    fn load_comments(&mut self, item_id: String, discussion: Discussion) -> Vec<EffectCmd> {
        if self.screen != Screen::Feeds {
            self.open_in_reader(&item_id);
        }
        self.feeds.picker = None;
        self.feeds.pane = ReaderPane::Preview;
        self.feeds.comments = Some(CommentsView {
            item_id: item_id.clone(),
            discussion: discussion.clone(),
            load: CommentsLoad::Loading,
            scroll: 0,
        });
        self.dirty = true;
        vec![EffectCmd::Feed(FeedRequest::LoadComments {
            item_id,
            discussion,
        })]
    }

    fn feed_open_mute(&mut self, now: Instant) -> Vec<EffectCmd> {
        let Some(v) = self.feed_target() else {
            self.push_toast(ToastLevel::Info, "No feed item selected", now);
            return Vec::new();
        };
        // Prefer the source selected in the reader, else the item's first source.
        let source = match self.feeds.current_source() {
            ReaderSource::Source { key, label, .. } if self.screen == Screen::Feeds => {
                Some((key, label))
            }
            _ => v
                .badges
                .first()
                .map(|b| (b.source_key.clone(), b.label.clone())),
        };
        let keyword = v
            .interests
            .first()
            .cloned()
            .or_else(|| v.item.tags.first().cloned())
            .unwrap_or_default();
        self.feeds.mute = Some(MutePicker {
            item_title: v.item.title.clone(),
            source,
            domain: v.domain.clone(),
            keyword,
            cursor: if v.domain.is_some() { 1 } else { 2 },
            applied: None,
        });
        self.dirty = true;
        Vec::new()
    }

    /// Apply the picker's selected rule (optimistically hides matching items at once).
    fn apply_mute_row(&mut self, now: Instant) -> Vec<EffectCmd> {
        let Some(p) = self.feeds.mute.as_ref() else {
            return Vec::new();
        };
        let (kind, value, enabled) = p.rows()[p.cursor.min(2)].clone();
        if !enabled || value.trim().is_empty() {
            self.push_toast(ToastLevel::Warn, "Nothing to mute on this row", now);
            return Vec::new();
        }
        match MuteRule::new(kind, &value) {
            Ok(rule) => {
                let created_at = self.now_timestamp();
                if let Some(cache) = self.feeds.cache.as_mut()
                    && !cache
                        .mutes
                        .iter()
                        .any(|m| m.kind == rule.kind.as_str() && m.pattern == rule.pattern)
                {
                    cache.mutes.push(FeedMuteRecord {
                        id: "pending".to_owned(),
                        kind: rule.kind.as_str().to_owned(),
                        pattern: rule.pattern.clone(),
                        created_at,
                    });
                }
                self.feeds.comments = None;
                self.refresh_feed_views();
                vec![EffectCmd::Feed(FeedRequest::AddMute {
                    kind,
                    pattern: value,
                })]
            }
            Err(e) => {
                self.push_toast(ToastLevel::Warn, e.to_string(), now);
                Vec::new()
            }
        }
    }

    /// Navigate to Feeds with `item_id` selected in the merged view.
    fn open_in_reader(&mut self, item_id: &str) {
        if self.screen != Screen::Feeds {
            self.navigate_to(Screen::Feeds);
        }
        self.feeds.source_idx = 0;
        self.feeds.sort_override = None;
        self.feeds.list.clear();
        self.refresh_feed_views();
        if let Some(i) = self.feeds.list.iter().position(|v| v.item.id == item_id) {
            self.feeds.item_idx = i;
        }
    }

    /// Use `picker` (from the startup graphics probe; `None` = text fallback) for inline images.
    pub fn set_image_picker(&mut self, picker: Option<ratatui_image::picker::Picker>) {
        self.feeds.images = images::InlineImages {
            picker,
            ..images::InlineImages::default()
        };
        self.dirty = true;
    }

    /// Queue the opened article's inline images (graphics terminals only; at most
    /// [`images::MAX_IMAGES_PER_ARTICLE`]). The previous article's images are dropped, so only one
    /// article's images are ever held in memory.
    fn load_article_images(&mut self, item_id: &str) -> Vec<EffectCmd> {
        let imgs = &mut self.feeds.images;
        if !imgs.enabled() || imgs.item_id.as_deref() == Some(item_id) {
            return Vec::new();
        }
        let Some(ArticleState::Ready(article)) = self.feeds.articles.get(item_id) else {
            return Vec::new();
        };
        imgs.item_id = Some(item_id.to_owned());
        imgs.entries.clear();
        let mut cmds = Vec::new();
        for (_, url) in images::image_refs(&article.markdown) {
            if imgs.entries.len() >= images::MAX_IMAGES_PER_ARTICLE {
                break;
            }
            if !(url.starts_with("http://") || url.starts_with("https://"))
                || imgs.entries.contains_key(&url)
            {
                continue;
            }
            imgs.entries
                .insert(url.clone(), images::InlineImage::Loading);
            cmds.push(EffectCmd::Feed(FeedRequest::LoadImage {
                item_id: item_id.to_owned(),
                url,
            }));
        }
        cmds
    }

    /// `enter` on an item: lazily load its article (cache first; never prefetched).
    fn feed_open_article(&mut self) -> Vec<EffectCmd> {
        let Some(v) = self.feeds.selected().cloned() else {
            return Vec::new();
        };
        self.feeds.comments = None;
        self.feeds.pane = ReaderPane::Preview;
        self.feeds.preview_scroll = 0;
        self.dirty = true;
        let mut cmds = self.mark_read(&v.item.id);
        let reload = !matches!(
            self.feeds.articles.get(&v.item.id),
            Some(ArticleState::Ready(_) | ArticleState::Loading)
        );
        if reload {
            self.feeds
                .articles
                .insert(v.item.id.clone(), ArticleState::Loading);
            cmds.push(EffectCmd::Feed(FeedRequest::OpenArticle {
                item_id: v.item.id.clone(),
                url: v.item.canonical_url.clone(),
            }));
        } else {
            cmds.extend(self.load_article_images(&v.item.id));
        }
        cmds
    }

    /// B6: re-run both reader searches against the rebuilt source and item lists (refresh,
    /// source switch, mute) so their match indices always point into the current lists.
    fn refresh_feed_searches(&mut self) {
        let FeedsUiState {
            source_search,
            item_search,
            sources,
            list,
            ..
        } = &mut self.feeds;
        source_search.refresh_matches(sources.iter().map(ReaderSource::label));
        item_search.refresh_matches(list.iter().map(item_search_text));
    }

    fn select_source(&mut self, idx: usize) {
        let max = self.feeds.sources.len().saturating_sub(1);
        let idx = idx.min(max);
        if idx != self.feeds.source_idx {
            self.feeds.source_idx = idx;
            self.feeds.sort_override = None;
            self.feeds.item_idx = 0;
            self.feeds.list.clear();
            self.feeds.comments = None;
            // The item query and its indices belonged to the previous source's list.
            self.feeds.item_search.clear();
            self.refresh_feed_views();
            self.feeds.item_idx = 0;
            self.feeds.preview_scroll = 0;
        }
        self.dirty = true;
    }

    fn move_item(&mut self, delta: isize) {
        let len = self.feeds.list.len();
        if len == 0 {
            return;
        }
        let next = (self.feeds.item_idx as isize + delta).clamp(0, len as isize - 1) as usize;
        if next != self.feeds.item_idx {
            self.feeds.item_idx = next;
            self.feeds.preview_scroll = 0;
            self.feeds.comments = None;
        }
        self.dirty = true;
    }

    fn scroll_preview(&mut self, delta: i32) {
        let target = match self.feeds.comments.as_mut() {
            Some(c) => &mut c.scroll,
            None => &mut self.feeds.preview_scroll,
        };
        *target = (i32::from(*target) + delta).clamp(0, i32::from(u16::MAX)) as u16;
        self.dirty = true;
    }

    /// Feeds-screen and Home-news-widget key interception (runs before keymap dispatch).
    pub(crate) fn feeds_pre_key(&mut self, key: KeyEvent, now: Instant) -> Option<Vec<EffectCmd>> {
        if self.pending_prefix.is_some() || self.time.focus_mode {
            return None;
        }
        if self.screen == Screen::Home {
            return self.home_news_key(key, now);
        }
        if self.screen != Screen::Feeds {
            return None;
        }
        if self.feeds.mute.is_some() {
            return Some(self.mute_picker_key(key, now));
        }
        if let Some(p) = self.feeds.picker.as_mut() {
            self.dirty = true;
            match key.code {
                KeyCode::Char('j') | KeyCode::Down => {
                    p.cursor = (p.cursor + 1).min(p.options.len().saturating_sub(1));
                }
                KeyCode::Char('k') | KeyCode::Up => p.cursor = p.cursor.saturating_sub(1),
                KeyCode::Char(c @ '1'..='9') => {
                    let i = usize::from(c as u8 - b'1');
                    if let Some(d) = p.options.get(i).cloned() {
                        let id = p.item_id.clone();
                        return Some(self.load_comments(id, d));
                    }
                }
                KeyCode::Enter => {
                    if let Some(d) = p.options.get(p.cursor).cloned() {
                        let id = p.item_id.clone();
                        return Some(self.load_comments(id, d));
                    }
                }
                KeyCode::Esc | KeyCode::Char('q') => self.feeds.picker = None,
                _ => {}
            }
            return Some(Vec::new());
        }
        if self.feeds.pane == ReaderPane::Sources {
            let FeedsUiState {
                source_search,
                sources,
                ..
            } = &mut self.feeds;
            source_search.refresh_matches(sources.iter().map(ReaderSource::label));
            if let SearchKeyOutcome::Consumed { jump_to } =
                source_search.handle_key(key, || sources.iter().map(ReaderSource::label))
            {
                if let Some(idx) = jump_to {
                    self.select_source(idx);
                }
                self.dirty = true;
                return Some(Vec::new());
            }
        } else if self.feeds.pane == ReaderPane::Items {
            let FeedsUiState {
                item_search, list, ..
            } = &mut self.feeds;
            item_search.refresh_matches(list.iter().map(item_search_text));
            if let SearchKeyOutcome::Consumed { jump_to } =
                item_search.handle_key(key, || list.iter().map(item_search_text))
            {
                if let Some(idx) = jump_to.filter(|i| *i < self.feeds.list.len()) {
                    self.feeds.item_idx = idx;
                }
                self.dirty = true;
                return Some(Vec::new());
            }
        }
        if !plain(key) {
            return None;
        }
        let pane = self.feeds.pane;
        let cmds = match (key.code, pane) {
            (KeyCode::Char('j') | KeyCode::Down, ReaderPane::Sources) => {
                self.select_source(self.feeds.source_idx + 1);
                Vec::new()
            }
            (KeyCode::Char('k') | KeyCode::Up, ReaderPane::Sources) => {
                self.select_source(self.feeds.source_idx.saturating_sub(1));
                Vec::new()
            }
            (KeyCode::Char('j') | KeyCode::Down, ReaderPane::Items) => {
                self.move_item(1);
                Vec::new()
            }
            (KeyCode::Char('k') | KeyCode::Up, ReaderPane::Items) => {
                self.move_item(-1);
                Vec::new()
            }
            (KeyCode::Char('G'), ReaderPane::Items) => {
                self.move_item(isize::MAX / 2);
                Vec::new()
            }
            (KeyCode::Char('j') | KeyCode::Down, ReaderPane::Preview) => {
                self.scroll_preview(1);
                Vec::new()
            }
            (KeyCode::Char('k') | KeyCode::Up, ReaderPane::Preview) => {
                self.scroll_preview(-1);
                Vec::new()
            }
            (KeyCode::PageDown | KeyCode::Char(' '), ReaderPane::Preview) => {
                self.scroll_preview(10);
                Vec::new()
            }
            (KeyCode::PageUp, ReaderPane::Preview) => {
                self.scroll_preview(-10);
                Vec::new()
            }
            (KeyCode::Enter | KeyCode::Char('l') | KeyCode::Right, ReaderPane::Sources) => {
                self.feeds.pane = ReaderPane::Items;
                self.dirty = true;
                Vec::new()
            }
            (KeyCode::Enter, ReaderPane::Items | ReaderPane::Preview) => self.feed_open_article(),
            (KeyCode::Char('l') | KeyCode::Right, ReaderPane::Items) => {
                self.feeds.pane = ReaderPane::Preview;
                self.dirty = true;
                Vec::new()
            }
            (KeyCode::Char('h') | KeyCode::Left, ReaderPane::Items) => {
                self.feeds.pane = ReaderPane::Sources;
                self.dirty = true;
                Vec::new()
            }
            (KeyCode::Char('h') | KeyCode::Left | KeyCode::Esc, ReaderPane::Preview) => {
                if self.feeds.comments.take().is_none() || key.code != KeyCode::Esc {
                    self.feeds.pane = ReaderPane::Items;
                }
                self.dirty = true;
                Vec::new()
            }
            _ => return None,
        };
        Some(cmds)
    }

    fn home_news_key(&mut self, key: KeyEvent, now: Instant) -> Option<Vec<EffectCmd>> {
        if self.home.editor.is_some() || !plain(key) {
            return None;
        }
        let rows = self.focused_news_rows().len();
        if !self
            .focused_widget()
            .is_some_and(|w| is_feed_widget(&w.kind))
        {
            return None;
        }
        match key.code {
            KeyCode::Char('j') | KeyCode::Down => {
                self.feeds.widget_cursor =
                    (self.feeds.widget_cursor + 1).min(rows.saturating_sub(1));
                self.dirty = true;
                Some(Vec::new())
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.feeds.widget_cursor = self.feeds.widget_cursor.saturating_sub(1);
                self.dirty = true;
                Some(Vec::new())
            }
            KeyCode::Enter if rows > 0 => {
                let v = self.feed_target()?;
                self.open_in_reader(&v.item.id);
                self.feeds.pane = ReaderPane::Items;
                let mut cmds = vec![EffectCmd::TriggerMotion(MotionEvent::ScreenSwitch)];
                cmds.extend(self.feed_open_article());
                let _ = now;
                Some(cmds)
            }
            _ => None,
        }
    }

    fn mute_picker_key(&mut self, key: KeyEvent, now: Instant) -> Vec<EffectCmd> {
        self.dirty = true;
        let Some(p) = self.feeds.mute.as_mut() else {
            return Vec::new();
        };
        if p.applied.is_some() {
            return match key.code {
                KeyCode::Char('y' | 'Y' | 'S') => {
                    self.feeds.mute = None;
                    vec![EffectCmd::Feed(FeedRequest::ExportConfig)]
                }
                _ => {
                    self.feeds.mute = None;
                    Vec::new()
                }
            };
        }
        match key.code {
            KeyCode::Esc => self.feeds.mute = None,
            KeyCode::Down | KeyCode::Tab => p.cursor = (p.cursor + 1).min(2),
            KeyCode::Up | KeyCode::BackTab => p.cursor = p.cursor.saturating_sub(1),
            KeyCode::Char('j') if p.cursor < 2 => p.cursor += 1,
            KeyCode::Char('k') if p.cursor < 2 => p.cursor = p.cursor.saturating_sub(1),
            KeyCode::Enter => return self.apply_mute_row(now),
            KeyCode::Char('u')
                if p.cursor == 2
                    && key.modifiers.contains(KeyModifiers::CONTROL)
                    && !key.modifiers.contains(KeyModifiers::ALT) =>
            {
                p.keyword.clear();
            }
            KeyCode::Backspace if p.cursor == 2 => {
                p.keyword.pop();
            }
            KeyCode::Char(c) if p.cursor == 2 && !key.modifiers.contains(KeyModifiers::CONTROL) => {
                p.keyword.push(c);
            }
            _ => {}
        }
        Vec::new()
    }

    /// Action overrides for Feeds (and for news widgets focused on Home).
    pub(crate) fn feeds_action(&mut self, action: Action, now: Instant) -> Option<Vec<EffectCmd>> {
        let on_feeds = self.screen == Screen::Feeds;
        let on_news_widget = self.screen == Screen::Home
            && self.home.editor.is_none()
            && self
                .focused_widget()
                .is_some_and(|w| is_feed_widget(&w.kind));
        if action == Action::RefreshNow
            && self.feeds.worker_attached
            && (on_feeds || self.screen == Screen::Home)
        {
            let mut cmds = self.request_refresh_scoped(RefreshMode::Manual, true, false, now);
            // `R` keeps refreshing the local store too.
            cmds.push(EffectCmd::Db(crate::db::DbRequest::LoadSnapshot));
            return Some(cmds);
        }
        if !on_feeds && !on_news_widget {
            return None;
        }
        let cmds = match action {
            Action::OpenExternalUrl => self.feed_open_external(now),
            Action::SaveReadLater => self.feed_toggle_saved(now),
            Action::ItemToTask => self.feed_to_task(now),
            Action::OpenComments => self.feed_comments(now),
            Action::MuteFeed => self.feed_open_mute(now),
            Action::RefreshWidget => self.request_refresh(RefreshMode::Manual, true, now),
            Action::FeedToggleSort if on_feeds => {
                let next = match self.feeds.sort() {
                    FeedSort::Ranked => FeedSort::Newest,
                    FeedSort::Newest => FeedSort::Ranked,
                };
                self.feeds.sort_override = Some(next);
                self.feeds.item_idx = 0;
                self.feeds.list.clear();
                self.refresh_feed_views();
                self.feeds.item_idx = 0;
                Vec::new()
            }
            Action::CyclePaneNext | Action::CyclePanePrev if on_feeds => {
                let fwd = action == Action::CyclePaneNext;
                self.feeds.pane = match (self.feeds.pane, fwd) {
                    (ReaderPane::Sources, true) | (ReaderPane::Preview, false) => ReaderPane::Items,
                    (ReaderPane::Items, true) | (ReaderPane::Sources, false) => ReaderPane::Preview,
                    (ReaderPane::Preview, true) | (ReaderPane::Items, false) => ReaderPane::Sources,
                };
                self.dirty = true;
                Vec::new()
            }
            _ => return None,
        };
        Some(cmds)
    }
}

/// Discussion kinds of an item (for badges / hints).
#[must_use]
pub fn discussion_kinds(v: &FeedItemView) -> Vec<DiscussionKind> {
    discussions(v).into_iter().map(|d| d.kind).collect()
}

#[cfg(test)]
mod tests {
    use jiff::Timestamp;
    use muster_core::MusterConfig;
    use muster_store::{FeedItemRecord, FeedItemSourceRecord};

    use super::*;
    use crate::model::Message;
    use crate::theme::ColorCapability;

    #[test]
    fn b31_enter_in_preview_pane_opens_article() {
        let now = Instant::now();
        let mut model = Model::new(
            MusterConfig::default(),
            None,
            ColorCapability::TrueColor,
            now,
        );
        let ts: Timestamp = "2025-12-15T09:00:00Z".parse().unwrap();
        let cache = NewsCache {
            items: vec![FeedItemRecord {
                id: "item-1".to_owned(),
                canonical_url: "https://example.com/article".to_owned(),
                title: "Test Article".to_owned(),
                author: None,
                published_at: Some(ts),
                fetched_at: ts,
                summary: Some("Summary".to_owned()),
                tags: vec![],
                read: false,
                saved: false,
                sources: vec![FeedItemSourceRecord {
                    source_id: "src-1".to_owned(),
                    source_key: "hn:top".to_owned(),
                    source_name: "HN".to_owned(),
                    fetcher: "hn".to_owned(),
                    external_id: Some("123".to_owned()),
                    score: Some(100),
                    comments_count: Some(20),
                    discussion_url: None,
                    seen_at: ts,
                    position: Some(1),
                }],
            }],
            sources: vec![],
            mutes: vec![],
        };
        model.apply_feed_response(FeedResponse::Cache(Ok(Box::new(cache))), now);
        model.screen = Screen::Feeds;
        model.feeds.pane = ReaderPane::Preview;

        let cmds = model.update(
            Message::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            now,
        );

        assert!(
            cmds.iter().any(|c| matches!(
                c,
                EffectCmd::Feed(FeedRequest::OpenArticle { item_id, .. }) if item_id == "item-1"
            )),
            "pressing Enter with Preview pane focused should open the article; got {cmds:?}"
        );
        assert!(
            model.feeds.selected().unwrap().item.read,
            "pressing Enter with Preview pane focused should mark the item read"
        );
    }

    fn cache_with(titles: &[&str]) -> NewsCache {
        let ts: Timestamp = "2025-12-15T09:00:00Z".parse().unwrap();
        NewsCache {
            items: titles
                .iter()
                .enumerate()
                .map(|(i, title)| FeedItemRecord {
                    id: format!("item-{i}"),
                    canonical_url: format!("https://example.com/{i}"),
                    title: (*title).to_owned(),
                    author: None,
                    published_at: Some(ts),
                    fetched_at: ts,
                    summary: None,
                    tags: vec![],
                    read: false,
                    saved: false,
                    sources: vec![FeedItemSourceRecord {
                        source_id: "src-1".to_owned(),
                        source_key: "hn:top".to_owned(),
                        source_name: "HN".to_owned(),
                        fetcher: "hn".to_owned(),
                        external_id: Some(i.to_string()),
                        score: Some(100),
                        comments_count: Some(1),
                        discussion_url: None,
                        seen_at: ts,
                        position: Some(i as i64 + 1),
                    }],
                })
                .collect(),
            sources: vec![],
            mutes: vec![],
        }
    }

    fn press(model: &mut Model, code: KeyCode, now: Instant) {
        model.update(Message::Key(KeyEvent::new(code, KeyModifiers::NONE)), now);
    }

    /// AC-S1: a feed refresh that changes the item list recomputes the item search, so its
    /// matches (and `n`) never point past the end of the new list.
    #[test]
    fn b6_item_search_recomputed_when_list_refreshes() {
        let now = Instant::now();
        let mut model = Model::new(
            MusterConfig::default(),
            None,
            ColorCapability::TrueColor,
            now,
        );
        let titles: Vec<String> = (0..12)
            .map(|i| {
                if i % 5 == 4 {
                    format!("needle story {i}")
                } else {
                    format!("plain story {i}")
                }
            })
            .collect();
        let refs: Vec<&str> = titles.iter().map(String::as_str).collect();
        model.apply_feed_response(FeedResponse::Cache(Ok(Box::new(cache_with(&refs)))), now);
        model.screen = Screen::Feeds;
        model.feeds.pane = ReaderPane::Items;
        assert_eq!(model.feeds.list.len(), 12);

        press(&mut model, KeyCode::Char('/'), now);
        for c in "needle".chars() {
            press(&mut model, KeyCode::Char(c), now);
        }
        press(&mut model, KeyCode::Enter, now);
        assert_eq!(model.feeds.item_search.matches.len(), 2);

        // Refresh: a shorter list with one needle.
        model.apply_feed_response(
            FeedResponse::Cache(Ok(Box::new(cache_with(&[
                "plain a",
                "needle fresh",
                "plain b",
            ])))),
            now,
        );
        let len = model.feeds.list.len();
        assert_eq!(len, 3);
        assert_eq!(model.feeds.item_search.matches.len(), 1);
        assert!(model.feeds.item_search.matches.iter().all(|m| *m < len));
        press(&mut model, KeyCode::Char('n'), now);
        assert!(model.feeds.item_idx < len);
        assert!(
            model
                .feeds
                .selected()
                .unwrap()
                .item
                .title
                .contains("needle"),
            "n should land on the refreshed match"
        );
    }

    /// AC-S5: `ctrl-u` clears the mute picker's keyword input.
    #[test]
    fn b21_mute_keyword_ctrl_u_clears() {
        let now = Instant::now();
        let mut model = Model::new(
            MusterConfig::default(),
            None,
            ColorCapability::TrueColor,
            now,
        );
        model.screen = Screen::Feeds;
        model.feeds.mute = Some(MutePicker {
            item_title: "Item".to_owned(),
            source: None,
            domain: None,
            keyword: "crypto".to_owned(),
            cursor: 2,
            applied: None,
        });
        model.update(
            Message::Key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL)),
            now,
        );
        assert_eq!(
            model.feeds.mute.as_ref().map(|p| p.keyword.as_str()),
            Some("")
        );
        press(&mut model, KeyCode::Char('a'), now);
        assert_eq!(
            model.feeds.mute.as_ref().map(|p| p.keyword.as_str()),
            Some("a")
        );
    }
}
