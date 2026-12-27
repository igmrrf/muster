//! Feeds reader (`6`) and Home news widget renderers (SPEC §7.2, §7.3).
//!
//! Three panes at `>= 90` content columns (sources → items → preview); below that the focused
//! pane fills the screen under a one-line source strip. Everything renders from memory: the
//! cache, lazily loaded articles and comment threads arrive from the feed worker.

use muster_core::config::{IconSet, WidgetConfig};
use muster_feeds::FeedItemView;
use muster_feeds::view::FeedSort;
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};

use crate::feeds::images::{ImageSlot, draw_slots};
use crate::feeds::markdown::{
    render_markdown, render_markdown_with_images, render_thread, wrap_plain,
};
use crate::feeds::widgets::{age_label, widget_source_ids};
use crate::feeds::{ArticleState, CommentsLoad, ReaderPane, widget_key};
use crate::key_labels::with_hint;
use crate::keymap::{Action, KeyScope};
use crate::model::Model;
use crate::view::Breakpoint;
use crate::view::screens::panel_block;

fn truncate(model: &Model, s: &str, max: usize) -> String {
    if max == 0 {
        return String::new();
    }
    if Span::raw(s).width() <= max {
        return s.to_owned();
    }
    let mut out = String::new();
    let mut w = 0;
    for c in s.chars() {
        let cw = Span::raw(c.to_string()).width();
        if w + cw + 1 > max {
            break;
        }
        out.push(c);
        w += cw;
    }
    out.push_str(model.glyphs.ellipsis());
    out
}

fn unread_dot(model: &Model) -> &'static str {
    match model.glyphs.icon_set {
        IconSet::Ascii => "*",
        IconSet::Nerd | IconSet::Unicode => "●",
    }
}

/// Meta spans fitted to `max` columns, keeping `age` and `saved` visible.
fn fit_meta_spans(
    model: &Model,
    v: &FeedItemView,
    indent: Option<Span<'static>>,
    max: usize,
) -> Vec<Span<'static>> {
    let t = &model.theme;
    let sep = model.glyphs.sep_dot();

    let mut left = Vec::new();
    let badges = v.badge_line_with(sep);
    if !badges.is_empty() {
        left.push(Span::styled(badges, t.info_style()));
    }
    if !v.interests.is_empty() {
        let prefix = if left.is_empty() { "" } else { "  " };
        left.push(Span::styled(
            format!(
                "{prefix}{} {}",
                model.glyphs.interest_badge(),
                v.interests.join(" ")
            ),
            t.accent_style(),
        ));
    }
    if let Some(d) = &v.domain {
        let prefix = if left.is_empty() {
            String::new()
        } else {
            format!(" {sep} ")
        };
        left.push(Span::styled(format!("{prefix}{d}"), t.muted_style()));
    }

    let age = age_label(v.when(), model.now_timestamp());
    let mut right_plain = vec![Span::styled(age.clone(), t.muted_style())];
    if v.item.saved {
        right_plain.push(Span::styled(format!(" {sep} saved"), t.ok_style()));
    }

    let mut out = Vec::new();
    let indent_w = indent.as_ref().map_or(0, Span::width);
    if let Some(ind) = indent {
        out.push(ind);
    }
    let avail = max.saturating_sub(indent_w);
    if left.is_empty() {
        out.extend(clip_spans(model, right_plain, avail));
        return out;
    }

    let mut right_with_sep = vec![Span::styled(format!(" {sep} {age}"), t.muted_style())];
    if v.item.saved {
        right_with_sep.push(Span::styled(format!(" {sep} saved"), t.ok_style()));
    }
    let right_w: usize = right_with_sep.iter().map(Span::width).sum();

    if avail > right_w + 1 {
        let clipped_left = clip_spans(model, left, avail - right_w);
        if !clipped_left.is_empty() {
            out.extend(clipped_left);
            out.extend(right_with_sep);
            return out;
        }
    }

    out.extend(clip_spans(model, right_plain, avail));
    out
}

fn clip_spans(model: &Model, spans: Vec<Span<'static>>, max: usize) -> Vec<Span<'static>> {
    let mut out = Vec::new();
    let mut used = 0;
    for s in spans {
        let w = s.width();
        if used + w <= max {
            used += w;
            out.push(s);
        } else {
            let room = max.saturating_sub(used);
            if room > 1 {
                out.push(Span::styled(truncate(model, &s.content, room), s.style));
            }
            break;
        }
    }
    out
}

/// Item rows (2 lines each, or 1 when `compact`).
fn item_lines(
    model: &Model,
    v: &FeedItemView,
    width: u16,
    selected: bool,
    compact: bool,
) -> Vec<Line<'static>> {
    let t = &model.theme;
    let w = usize::from(width);
    let unread = !v.item.read;
    let is_new = model.feeds.new_ids.contains(&v.item.id);
    let dot = if unread {
        Span::styled(
            format!("{} ", unread_dot(model)),
            if is_new {
                t.ok_style()
            } else {
                t.accent_style()
            },
        )
    } else {
        Span::raw("  ")
    };
    let title_style = if selected {
        t.selected_style().add_modifier(Modifier::BOLD)
    } else if unread {
        t.base_style().add_modifier(Modifier::BOLD)
    } else {
        t.base_style()
    };
    let title = model.display_text(&v.item.title);
    if compact {
        let badge = v.badge_line_with(model.glyphs.sep_dot());
        let title_w = w.saturating_sub(2).saturating_sub(if badge.is_empty() {
            0
        } else {
            (Span::raw(badge.as_str()).width() + 2).min(w / 3)
        });
        let mut spans = vec![
            dot,
            Span::styled(truncate(model, &title, title_w), title_style),
        ];
        let used: usize = spans.iter().map(Span::width).sum();
        if !badge.is_empty() && w > used + 3 {
            spans.push(Span::styled(
                format!("  {}", truncate(model, &badge, w - used - 2)),
                t.info_style(),
            ));
        }
        return vec![Line::from(clip_spans(model, spans, w))];
    }
    vec![
        Line::from(vec![
            dot,
            Span::styled(truncate(model, &title, w.saturating_sub(2)), title_style),
        ]),
        Line::from(fit_meta_spans(model, v, Some(Span::raw("  ")), w)),
    ]
}

/// Visible window start so `selected` stays on screen.
fn window_start(selected: usize, per_item: usize, height: usize) -> usize {
    let visible = (height / per_item.max(1)).max(1);
    selected.saturating_sub(visible - 1)
}

// ---------------------------------------------------------------------------
// Home news widgets
// ---------------------------------------------------------------------------

/// One-line summary for collapsed rail tiles.
#[must_use]
pub fn news_summary(model: &Model, w: &WidgetConfig) -> String {
    if w.kind == "digest" {
        return super::ai_summary::digest_summary(model);
    }
    let Some(rows) = model.feeds.widget_views.get(&widget_key(w)) else {
        return if model.feeds.offline {
            model.offline_hint()
        } else {
            "loading cached items...".to_owned()
        };
    };
    let unread = rows.iter().filter(|r| !r.item.read).count();
    match rows.first() {
        Some(top) => format!(
            "{} {} {unread} unread",
            model.display_text(&top.item.title),
            model.glyphs.sep_dot()
        ),
        // A widget without sources says so even offline: `R` would never fill it.
        None if model
            .feeds
            .cache
            .as_ref()
            .is_some_and(|c| widget_source_ids(w, c, &model.config.feeds).is_empty()) =>
        {
            "no sources in feeds.toml".to_owned()
        }
        None if model.feeds.offline => model.offline_hint(),
        None => "no items yet".to_owned(),
    }
}

/// Render a news widget body (`feed`, `oss_news`, `github_trending`, `releases`, `arxiv`).
pub fn render_news_widget(
    frame: &mut Frame<'_>,
    model: &Model,
    area: Rect,
    w: &WidgetConfig,
    focused: bool,
) {
    let t = &model.theme;
    let muted = |s: String| Line::from(Span::styled(s, t.muted_style()));
    if w.kind == "digest" {
        super::ai_summary::render_digest_widget(frame, model, area);
        return;
    }
    let mut lines: Vec<Line<'static>> = Vec::new();
    let rows = model.feeds.widget_views.get(&widget_key(w));
    // No configured source: show the configuration hint, never the offline hint (`R` would
    // never fill this widget).
    let unconfigured = rows.is_none_or(Vec::is_empty)
        && model
            .feeds
            .cache
            .as_ref()
            .is_some_and(|c| widget_source_ids(w, c, &model.config.feeds).is_empty());
    let footer: Vec<Line<'static>> = if model.feeds.offline && !unconfigured {
        wrap_plain(&model.offline_hint(), area.width, t.info_style())
    } else if model.feeds.refreshing && rows.is_some_and(|r| !r.is_empty()) {
        vec![muted(format!("{} refreshing...", model.glyphs.sync()))]
    } else {
        Vec::new()
    };
    let body_h = usize::from(area.height).saturating_sub(footer.len());
    match (rows, &model.feeds.cache) {
        (_, None) => {
            if let Some(err) = &model.feeds.cache_error {
                lines.push(Line::from(Span::styled(
                    format!("Feed cache unavailable: {err}"),
                    t.warn_style(),
                )));
            } else {
                lines.push(muted("Loading cached items...".to_owned()));
            }
        }
        (Some(rows), Some(_)) if !rows.is_empty() => {
            let compact = area.height < 6 || area.width < 28;
            let per = if compact { 1 } else { 2 };
            let cursor = if focused {
                model.feeds.widget_cursor.min(rows.len() - 1)
            } else {
                usize::MAX
            };
            let start = if focused {
                window_start(cursor, per, body_h)
            } else {
                0
            };
            for (i, v) in rows.iter().enumerate().skip(start) {
                if lines.len() + per > body_h {
                    break;
                }
                lines.extend(item_lines(model, v, area.width, i == cursor, compact));
            }
        }
        (_, Some(cache)) => {
            let configured = !widget_source_ids(w, cache, &model.config.feeds).is_empty();
            let msg = if !configured {
                match w.kind.as_str() {
                    "releases" => {
                        "No watched repos: add `releases = [\"owner/repo\"]` to feeds.toml"
                            .to_owned()
                    }
                    "arxiv" => "arXiv is off: set `arxiv_enabled = true` in feeds.toml".to_owned(),
                    _ => "No sources for this widget in feeds.toml".to_owned(),
                }
            } else if model.feeds.offline {
                String::new()
            } else if model.feeds.refreshing {
                format!("{} Fetching items...", model.glyphs.sync())
            } else {
                let refresh = model
                    .scoped_key(KeyScope::Home, Action::RefreshWidget)
                    .map(|k| format!("press {k} to refresh"));
                with_hint("No items yet", refresh)
            };
            if !msg.is_empty() {
                lines.extend(wrap_plain(&msg, area.width, t.muted_style()));
            }
        }
    }
    if !footer.is_empty() {
        while lines.len() < body_h {
            lines.push(Line::default());
        }
        lines.truncate(body_h);
        lines.extend(footer);
    }
    frame.render_widget(Paragraph::new(lines), area);
}

// ---------------------------------------------------------------------------
// Feeds reader screen
// ---------------------------------------------------------------------------

/// Render the Feeds screen.
pub fn render_feeds(frame: &mut Frame<'_>, model: &Model, area: Rect, _bp: Breakpoint) {
    if area.height < 4 || area.width < 20 {
        return;
    }
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(3), Constraint::Length(1)])
        .split(area);
    let (main, footer) = (rows[0], rows[1]);
    render_footer(frame, model, footer);

    let f = &model.feeds;
    if area.width >= 90 {
        let side = if area.width >= 140 { 26 } else { 20 };
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Length(side),
                Constraint::Percentage(40),
                Constraint::Min(30),
            ])
            .split(main);
        render_sources(frame, model, cols[0]);
        render_items(frame, model, cols[1]);
        render_preview(frame, model, cols[2]);
    } else {
        let parts = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(1), Constraint::Min(2)])
            .split(main);
        render_source_strip(frame, model, parts[0]);
        match f.pane {
            ReaderPane::Sources => render_sources(frame, model, parts[1]),
            ReaderPane::Items => render_items(frame, model, parts[1]),
            ReaderPane::Preview => render_preview(frame, model, parts[1]),
        }
    }
    if let Some(p) = &f.picker {
        let lines: Vec<Line<'static>> = p
            .options
            .iter()
            .enumerate()
            .map(|(i, d)| {
                let style = if i == p.cursor {
                    model.theme.selected_style()
                } else {
                    model.theme.base_style()
                };
                Line::from(Span::styled(
                    format!(" {}  {} ", i + 1, d.label_with(model.glyphs.sep_dot())),
                    style,
                ))
            })
            .collect();
        popup(
            frame,
            model,
            main,
            "Open discussion",
            lines,
            "enter open  esc cancel",
        );
    }
    if let Some(p) = &f.mute {
        render_mute_picker(frame, model, main, p);
    }
}

fn render_footer(frame: &mut Frame<'_>, model: &Model, area: Rect) {
    let t = &model.theme;
    let active_search = match model.feeds.pane {
        ReaderPane::Sources => Some(&model.feeds.source_search),
        ReaderPane::Items => Some(&model.feeds.item_search),
        ReaderPane::Preview => None,
    };
    if let Some(search) = active_search.filter(|s| s.is_visible()) {
        frame.render_widget(Paragraph::new(search.render_bar(t)), area);
        return;
    }
    let status = if model.feeds.offline {
        Some(Span::styled(
            format!("{}  ", model.offline_hint()),
            t.info_style(),
        ))
    } else if model.feeds.refreshing {
        Some(Span::styled(
            format!("{} refreshing  ", model.glyphs.sync()),
            t.muted_style(),
        ))
    } else {
        None
    };
    // Status only: the reader keys are in the bottom hint line (one hint line per screen).
    let mut spans = vec![Span::raw(" ")];
    if let Some(s) = status {
        spans.push(s);
    }
    frame.render_widget(
        Paragraph::new(Line::from(clip_spans(
            model,
            spans,
            usize::from(area.width),
        ))),
        area,
    );
}

fn pane_block(model: &Model, title: String, focused: bool) -> Block<'static> {
    let mut b = panel_block(model, title, focused);
    if model.preset == muster_core::config::UiPreset::Rail {
        b = b
            .borders(Borders::TOP)
            .border_set(model.glyphs.plain_borders())
            .border_style(model.theme.border_style(focused));
    }
    b
}

fn inner_pad(inner: Rect) -> Rect {
    if inner.width > 2 {
        Rect::new(inner.x + 1, inner.y, inner.width - 1, inner.height)
    } else {
        inner
    }
}

/// Rows the reader lists for source `idx` (mutes applied, saved items exempt), as computed by
/// [`Model::refresh_feed_views`].
fn source_count(model: &Model, idx: usize) -> Option<usize> {
    model.feeds.cache.as_ref()?;
    model.feeds.source_counts.get(idx).copied()
}

fn render_sources(frame: &mut Frame<'_>, model: &Model, area: Rect) {
    let f = &model.feeds;
    let focused = f.pane == ReaderPane::Sources;
    let block = pane_block(model, "Sources".to_owned(), focused);
    let inner = inner_pad(block.inner(area));
    frame.render_widget(Clear, area);
    frame.render_widget(block, area);
    let t = &model.theme;
    let w = usize::from(inner.width);
    let mut lines = Vec::new();
    if f.sources.is_empty() {
        lines.push(Line::from(Span::styled(
            if f.cache.is_none() {
                "Loading..."
            } else {
                "No sources"
            },
            t.muted_style(),
        )));
    }
    let start = window_start(f.source_idx, 1, usize::from(inner.height));
    for (i, s) in f.sources.iter().enumerate().skip(start) {
        if lines.len() >= usize::from(inner.height) {
            break;
        }
        let count = source_count(model, i)
            .map(|n| n.to_string())
            .unwrap_or_default();
        let label_w = w.saturating_sub(count.len() + 1);
        let label = truncate(model, s.label(), label_w);
        let pad = w.saturating_sub(Span::raw(label.as_str()).width() + count.len());
        let style = if i == f.source_idx {
            if focused {
                t.selected_style()
            } else {
                t.accent_style()
            }
        } else if i < 2 {
            t.base_style().add_modifier(Modifier::BOLD)
        } else {
            t.base_style()
        };
        lines.push(Line::from(vec![
            Span::styled(label, style),
            Span::styled(" ".repeat(pad), style),
            Span::styled(count, t.muted_style()),
        ]));
        if i == 1 && f.sources.len() > 2 && lines.len() < usize::from(inner.height) {
            lines.push(Line::from(Span::styled(
                model.glyphs.h_rule().repeat(w),
                t.border_style(false),
            )));
        }
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_source_strip(frame: &mut Frame<'_>, model: &Model, area: Rect) {
    let f = &model.feeds;
    let t = &model.theme;
    let src = f.current_source();
    let count = source_count(model, f.source_idx).unwrap_or(0);
    let sort = sort_label(f.sort());
    let noun = if count == 1 { "item" } else { "items" };
    let line = Line::from(vec![
        Span::styled(format!(" {} ", src.label()), t.reversed_accent_style()),
        Span::styled(
            // Pane keys are in the bottom hint line (one hint line per screen).
            format!(" {count} {noun} {} {sort}", model.glyphs.sep_dot()),
            t.muted_style(),
        ),
    ]);
    frame.render_widget(
        Paragraph::new(Line::from(clip_spans(
            model,
            line.spans,
            usize::from(area.width),
        ))),
        area,
    );
}

fn sort_label(s: FeedSort) -> &'static str {
    match s {
        FeedSort::Ranked => "Ranked",
        FeedSort::Newest => "Newest",
    }
}

fn render_items(frame: &mut Frame<'_>, model: &Model, area: Rect) {
    let f = &model.feeds;
    let focused = f.pane == ReaderPane::Items;
    let title = format!(
        "{} {} {}",
        f.current_source().label(),
        model.glyphs.sep_dot(),
        sort_label(f.sort())
    );
    let block = pane_block(model, title, focused);
    let inner = inner_pad(block.inner(area));
    frame.render_widget(Clear, area);
    frame.render_widget(block, area);
    let t = &model.theme;
    let h = usize::from(inner.height);
    let mut lines: Vec<Line<'static>> = Vec::new();
    if f.list.is_empty() {
        let msg = match (&f.cache, f.current_source()) {
            (None, _) => "Loading cached items...".to_owned(),
            (_, crate::feeds::widgets::ReaderSource::Saved) => {
                let save = model
                    .scoped_key(KeyScope::Feeds, Action::SaveReadLater)
                    .map(|k| format!("press {k} on an item to read it later"));
                format!("{}.", with_hint("Nothing saved yet", save))
            }
            _ if f.offline => model.offline_hint(),
            _ if f.refreshing => format!("{} Fetching items...", model.glyphs.sync()),
            _ => {
                let refresh = model
                    .scoped_key(KeyScope::Feeds, Action::RefreshWidget)
                    .map(|k| format!("press {k} to refresh"));
                format!("{}.", with_hint("No items", refresh))
            }
        };
        lines.extend(wrap_plain(&msg, inner.width, t.muted_style()));
    } else {
        let start = window_start(f.item_idx, 2, h);
        for (i, v) in f.list.iter().enumerate().skip(start) {
            if lines.len() + 2 > h {
                break;
            }
            let sel = i == f.item_idx;
            let mut row = item_lines(model, v, inner.width, sel && focused, false);
            if sel
                && !focused
                && let Some(first) = row.first_mut()
            {
                for s in &mut first.spans {
                    s.style = s.style.add_modifier(Modifier::UNDERLINED);
                }
            }
            lines.extend(row);
        }
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_preview(frame: &mut Frame<'_>, model: &Model, area: Rect) {
    let f = &model.feeds;
    let focused = f.pane == ReaderPane::Preview;
    let t = &model.theme;
    let title = match &f.comments {
        Some(c) => format!(
            "Comments {} {}",
            model.glyphs.sep_dot(),
            c.discussion.kind.label()
        ),
        None => "Preview".to_owned(),
    };
    let block = pane_block(model, title, focused);
    let inner = inner_pad(block.inner(area));
    frame.render_widget(Clear, area);
    frame.render_widget(block, area);
    let width = inner.width.saturating_sub(1).max(10);
    let now = model.now_timestamp();
    let muted = |s: String| wrap_plain(&s, width, t.muted_style());
    let warn = |s: String| wrap_plain(&s, width, t.warn_style());

    let mut slots: Vec<ImageSlot> = Vec::new();
    let (lines, scroll): (Vec<Line<'static>>, u16) = if let Some(c) = &f.comments {
        let lines = match &c.load {
            CommentsLoad::Loading => muted(format!(
                "{} Loading {} comments...",
                model.glyphs.sync(),
                c.discussion.kind.label()
            )),
            CommentsLoad::Failed(e) => {
                let mut l = warn(format!("Couldn't load comments: {e}"));
                l.push(Line::default());
                if let Some(u) = &c.discussion.url {
                    l.extend(muted(format!("Thread: {u}")));
                }
                l.extend(muted("esc back to the article".to_owned()));
                l
            }
            CommentsLoad::Ready(thread) => render_thread(thread, width, model, now),
        };
        (lines, c.scroll)
    } else if let Some(v) = f.selected() {
        let lines = match f.articles.get(&v.item.id) {
            Some(ArticleState::Ready(a)) => {
                let mut l = muted(format!(
                    "{}{}",
                    v.domain.clone().unwrap_or_default(),
                    if a.from_cache {
                        format!(" {} from cache", model.glyphs.sep_dot())
                    } else {
                        String::new()
                    }
                ));
                let item_id = v.item.id.as_str();
                let size = |url: &str| f.images.rows_for(item_id, url, width);
                let (body, article_slots) =
                    render_markdown_with_images(&a.markdown, width, model, &size);
                let offset = l.len();
                slots = article_slots
                    .into_iter()
                    .map(|s| ImageSlot {
                        line: s.line + offset,
                        ..s
                    })
                    .collect();
                l.extend(body);
                l
            }
            Some(ArticleState::Loading) => {
                let mut l = vec![item_header(model, v, width), Line::default()];
                l.extend(muted(format!("{} Loading article...", model.glyphs.sync())));
                l
            }
            Some(ArticleState::Failed(e)) => {
                let mut l = vec![item_header(model, v, width), Line::default()];
                l.extend(warn(format!("Couldn't load the article: {e}")));
                l.push(Line::default());
                l.extend(muted(format!("Link: {}", v.item.canonical_url)));
                if let Some(k) = model.scoped_key(KeyScope::Feeds, Action::OpenExternalUrl) {
                    l.extend(muted(format!("Press {k} to open it in the browser.")));
                }
                l
            }
            None => {
                let mut l = vec![item_header(model, v, width)];
                l.push(Line::from(fit_meta_spans(
                    model,
                    v,
                    None,
                    usize::from(width),
                )));
                if let Some(a) = &v.item.author {
                    l.extend(muted(format!("by {a}")));
                }
                l.push(Line::default());
                if let Some(s) = v.item.summary.as_deref().filter(|s| !s.trim().is_empty()) {
                    l.extend(render_markdown(s, width, model));
                    l.push(Line::default());
                }
                l.extend(muted(v.item.canonical_url.clone()));
                l.push(Line::default());
                l.extend(muted(
                    "enter loads the article (fetched once, cached 7 days; forever when saved)"
                        .to_owned(),
                ));
                if !crate::feeds::discussion_kinds(v).is_empty()
                    && let Some(k) = model.scoped_key(KeyScope::Feeds, Action::OpenComments)
                {
                    l.extend(muted(format!("{k} opens the discussion")));
                }
                l
            }
        };
        (lines, f.preview_scroll)
    } else {
        (muted("Select an item to preview it.".to_owned()), 0)
    };
    let max_scroll = lines.len().saturating_sub(usize::from(inner.height));
    let scroll = usize::from(scroll).min(max_scroll);
    let visible: Vec<Line<'static>> = lines
        .into_iter()
        .skip(scroll)
        .take(usize::from(inner.height))
        .collect();
    frame.render_widget(Paragraph::new(visible), inner);
    draw_slots(frame, &f.images, &slots, inner, scroll);
}

fn item_header(model: &Model, v: &FeedItemView, width: u16) -> Line<'static> {
    Line::from(Span::styled(
        truncate(
            model,
            &model.display_text(&v.item.title),
            usize::from(width),
        ),
        model.theme.accent_style().add_modifier(Modifier::BOLD),
    ))
}

fn popup(
    frame: &mut Frame<'_>,
    model: &Model,
    area: Rect,
    title: &str,
    mut lines: Vec<Line<'static>>,
    hint: &str,
) {
    let t = &model.theme;
    let w = area.width.saturating_sub(4).min(64);
    let h = (lines.len() as u16 + 4).min(area.height);
    let rect = Rect::new(
        area.x + (area.width.saturating_sub(w)) / 2,
        area.y + (area.height.saturating_sub(h)) / 2,
        w,
        h,
    );
    let block = Block::default()
        .borders(Borders::ALL)
        .border_set(model.glyphs.rounded_borders())
        .border_style(t.border_style(true))
        .title(Span::styled(format!(" {title} "), t.accent_style()))
        .style(t.surface_style());
    let inner = inner_pad(block.inner(rect));
    frame.render_widget(Clear, rect);
    frame.render_widget(block, rect);
    lines.push(Line::default());
    lines.push(Line::from(Span::styled(hint.to_owned(), t.muted_style())));
    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_mute_picker(
    frame: &mut Frame<'_>,
    model: &Model,
    area: Rect,
    p: &crate::feeds::MutePicker,
) {
    let t = &model.theme;
    let width = usize::from(area.width.saturating_sub(8).min(60));
    let mut lines = vec![Line::from(Span::styled(
        truncate(model, &p.item_title, width),
        t.muted_style(),
    ))];
    lines.push(Line::default());
    if let Some(rule) = &p.applied {
        lines.push(Line::from(Span::styled(
            format!("Muted {rule} (applied now)."),
            t.ok_style(),
        )));
        lines.push(Line::from(Span::styled(
            "Save this rule to feeds.toml?",
            t.base_style(),
        )));
        lines.push(Line::from(Span::styled(
            "y save   n keep it in the database only",
            t.accent_style(),
        )));
        popup(
            frame,
            model,
            area,
            "Mute",
            lines,
            "comments and layout of feeds.toml are kept",
        );
        return;
    }
    for (i, (kind, value, enabled)) in p.rows().iter().enumerate() {
        let sel = i == p.cursor;
        let style: Style = if !enabled {
            t.muted_style()
        } else if sel {
            t.selected_style()
        } else {
            t.base_style()
        };
        let shown = if *enabled {
            if i == 2 && sel {
                format!("{value}_")
            } else if value.is_empty() {
                "(type a keyword)".to_owned()
            } else {
                value.clone()
            }
        } else {
            "(none)".to_owned()
        };
        lines.push(Line::from(vec![
            Span::styled(if sel { "> " } else { "  " }, t.accent_style()),
            Span::styled(format!("{:<8}", kind.as_str()), style),
            Span::styled(truncate(model, &shown, width.saturating_sub(10)), style),
        ]));
    }
    popup(
        frame,
        model,
        area,
        "Mute",
        lines,
        "j/k row  type to edit keyword  enter mute  esc cancel",
    );
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use jiff::Timestamp;
    use muster_core::MusterConfig;
    use muster_store::{FeedItemRecord, FeedItemSourceRecord};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    use super::*;
    use crate::feeds::worker::{FeedResponse, NewsCache};
    use crate::model::Screen;
    use crate::theme::ColorCapability;

    fn render_feeds_screen(model: &Model, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|f| crate::view::render(f, model)).unwrap();
        let buf = terminal.backend().buffer();
        let mut out = String::new();
        for y in 0..height {
            for x in 0..width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    fn seed_model_with_item(
        source_name: &str,
        domain_url: &str,
        tags: Vec<String>,
        saved: bool,
    ) -> Model {
        let now = Instant::now();
        let mut cfg = MusterConfig::default();
        if !tags.is_empty() {
            cfg.feeds.interests = tags.clone();
        }
        let mut model = Model::new(cfg, None, ColorCapability::TrueColor, now);
        let ts = model
            .now_timestamp()
            .checked_sub(jiff::SignedDuration::from_hours(2))
            .unwrap_or(Timestamp::UNIX_EPOCH);
        let cache = NewsCache {
            items: vec![FeedItemRecord {
                id: "item-1".to_owned(),
                canonical_url: domain_url.to_owned(),
                title: "A deeply technical systems engineering post".to_owned(),
                author: None,
                published_at: Some(ts),
                fetched_at: ts,
                summary: None,
                tags,
                read: false,
                saved,
                sources: vec![FeedItemSourceRecord {
                    source_id: "src-1".to_owned(),
                    source_key: "hn:top".to_owned(),
                    source_name: source_name.to_owned(),
                    fetcher: "hn".to_owned(),
                    external_id: Some("123".to_owned()),
                    score: Some(420),
                    comments_count: Some(88),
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
        model
    }

    #[test]
    fn b31_metadata_at_120_cols_keeps_age_and_saved_visible() {
        let model = seed_model_with_item(
            "lobsters",
            "https://engineering.very-long-domain-example.org/posts/sqlite",
            vec!["rust".to_owned(), "systems".to_owned()],
            true,
        );
        let screen = render_feeds_screen(&model, 120, 40);
        // Extract the Items pane column (middle pane) or check the rendered item metadata row.
        // At 120 cols, the Items pane must show both the age ("2h") and the "saved" badge.
        let items_meta_line = screen
            .lines()
            .find(|l| l.contains("lobsters") || l.contains("420"))
            .expect("expected item metadata line in rendered output");
        assert!(
            items_meta_line.contains("2h") && items_meta_line.contains("saved"),
            "expected age ('2h') and 'saved' badge to stay visible at 120 cols, got: {items_meta_line:?}"
        );
    }

    #[test]
    fn b31_narrow_mode_uses_singular_1_item() {
        let model = seed_model_with_item("HN", "https://example.com/post", vec![], false);
        let screen = render_feeds_screen(&model, 70, 30);
        assert!(
            screen.contains("1 item ") && !screen.contains("1 items"),
            "expected singular '1 item' in narrow mode, got:\n{screen}"
        );
    }
}
