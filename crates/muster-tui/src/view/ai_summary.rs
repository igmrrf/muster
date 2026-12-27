//! AI summary views: the summary overlay (Brief overlay for `b`; also standup / weekly / digest)
//! and the Home `brief` / `digest` widget bodies when an AI output is cached.

use muster_ai::features::summary::{
    DigestItem, Period, SummaryData, SummaryKind, ai_label_with, period,
};
use muster_ai::features::template;
use muster_core::Context;
use muster_feeds::view::FeedSort;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};

use crate::ai_summary_ui::{OverlayBody, SummaryOverlay};
use crate::feeds::widgets::{ReaderSource, reader_items};
use crate::model::Model;

fn centered(area: Rect, w: u16, h: u16) -> Rect {
    let w = w.min(area.width);
    let h = h.min(area.height);
    Rect::new(
        area.x + area.width.saturating_sub(w) / 2,
        area.y + area.height.saturating_sub(h) / 2,
        w,
        h,
    )
}

fn hint(model: &Model, keys: &[(&str, &str)]) -> Line<'static> {
    let mut spans = Vec::new();
    for (i, (k, label)) in keys.iter().enumerate() {
        if i > 0 {
            spans.push(Span::styled("  ", model.theme.muted_style()));
        }
        spans.push(Span::styled((*k).to_owned(), model.theme.accent_style()));
        spans.push(Span::styled(format!(" {label}"), model.theme.muted_style()));
    }
    Line::from(spans)
}

fn text_lines(model: &Model, text: &str) -> Vec<Line<'static>> {
    text.lines()
        .map(|l| {
            Line::from(Span::styled(
                model.display_text(l),
                model.theme.base_style(),
            ))
        })
        .collect()
}

fn overlay_lines(model: &Model, o: &SummaryOverlay) -> Vec<Line<'static>> {
    let muted = model.theme.muted_style();
    let mut out = Vec::new();
    let label_style = match &o.body {
        OverlayBody::Template { .. } => model.theme.warn_style(),
        _ => model.theme.accent_style(),
    };
    if !o.label.is_empty() {
        out.push(Line::from(Span::styled(
            model.display_text(&o.label),
            label_style,
        )));
        out.push(Line::from(""));
    }
    let ascii = model.glyphs.icon_set == muster_core::config::IconSet::Ascii;
    match &o.body {
        OverlayBody::Loading => out.push(Line::from(Span::styled(
            format!(
                "Preparing the {}{}",
                o.kind.title().to_lowercase(),
                if ascii { "..." } else { "…" }
            ),
            muted,
        ))),
        OverlayBody::Streaming(text) => {
            out.extend(text_lines(model, text));
            out.push(Line::from(Span::styled(
                if ascii { "|" } else { "▍" },
                model.theme.accent_style(),
            )));
        }
        OverlayBody::Ai { text, .. } | OverlayBody::Template { text } => {
            out.extend(text_lines(model, text));
        }
    }
    if !o.footer.is_empty() {
        out.push(Line::from(""));
        for (i, l) in o.footer.iter().enumerate() {
            let style = if i == 0 {
                muted.add_modifier(Modifier::BOLD)
            } else {
                muted
            };
            out.push(Line::from(Span::styled(model.display_text(l), style)));
        }
    }
    out
}

/// The summary overlay (drawn above overlays, below the AI consent / preview dialog).
pub fn render_summary_overlay(frame: &mut Frame<'_>, model: &Model, area: Rect) {
    let Some(o) = model.ai_summary.overlay.as_ref() else {
        return;
    };
    let w = (area.width.saturating_sub(4)).clamp(40, 96);
    let inner_w = usize::from(w.saturating_sub(4)).max(1);
    let lines = overlay_lines(model, o);
    let wrapped: usize = lines
        .iter()
        .map(|l| l.width().max(1).div_ceil(inner_w))
        .sum();
    let max_h = area.height.saturating_sub(2).clamp(8, 36);
    let h = u16::try_from(wrapped + 4).unwrap_or(max_h).clamp(8, max_h);
    let popup = centered(area, w, h);
    frame.render_widget(Clear, popup);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_set(model.glyphs.rounded_borders())
        .border_style(model.theme.border_style(true))
        .title(Span::styled(
            format!(" {} ", o.kind.title()),
            model.theme.accent_style().add_modifier(Modifier::BOLD),
        ))
        .style(model.theme.surface_style());
    let inner = block.inner(popup);
    frame.render_widget(block, popup);
    if inner.height < 2 || inner.width < 4 {
        return;
    }
    let body = Rect::new(
        inner.x + 1,
        inner.y,
        inner.width.saturating_sub(2),
        inner.height - 1,
    );
    let foot = Rect::new(inner.x + 1, inner.y + inner.height - 1, body.width, 1);
    frame.render_widget(
        Paragraph::new(lines)
            .style(model.theme.surface_style())
            .wrap(Wrap { trim: false })
            .scroll((o.scroll, 0)),
        body,
    );
    let keys: &[(&str, &str)] = match &o.body {
        OverlayBody::Loading => &[("esc", "close")],
        OverlayBody::Streaming(_) => &[("esc", "cancel")],
        _ => &[
            ("y", "copy"),
            ("r", "regenerate"),
            ("j/k", "scroll"),
            ("esc", "close"),
        ],
    };
    frame.render_widget(
        Paragraph::new(hint(model, keys)).style(model.theme.surface_style()),
        foot,
    );
}

/// Cached AI output for a Home widget: `(label, text, footer)`.
fn cached(model: &Model, kind: SummaryKind) -> Option<(String, String, Vec<String>)> {
    let hit = model.summary_cached(kind)?;
    let provider = muster_ai::preset::resolve_spec(&model.config.config.ai, &hit.row.provider)
        .map_or_else(|_| hit.row.provider.clone(), |s| s.display_name);
    let at = hit
        .row
        .created_at
        .to_zoned_datetime(model.calendar.tz.clone())
        .strftime("%H:%M");
    let footer = if kind.has_footer() {
        hit.scope
            .excluded
            .iter()
            .map(|(e, why)| format!("@{} not sent ({})", model.workspace_slug(e.id), why.label()))
            .collect()
    } else {
        Vec::new()
    };
    Some((
        format!(
            "{} {} {at}",
            ai_label_with(&provider, &hit.row.model, model.glyphs.sep_dot()),
            model.glyphs.sep_dot()
        ),
        hit.row.body.clone(),
        footer,
    ))
}

/// Home `brief` widget with a cached AI brief (`None` = render the template widget).
#[must_use]
pub fn brief_widget_lines(model: &Model) -> Option<Vec<Line<'static>>> {
    let (label, text, footer) = cached(model, SummaryKind::Brief)?;
    let mut out = text_lines(model, &text);
    for f in footer {
        out.push(Line::from(Span::styled(
            model.display_text(&f),
            model.theme.muted_style(),
        )));
    }
    out.push(Line::from(Span::styled(
        format!("{label} {} r regenerate", model.glyphs.sep_dot()),
        model.theme.muted_style(),
    )));
    Some(out)
}

/// One-line rail summary of a cached brief.
#[must_use]
pub fn brief_summary(model: &Model) -> Option<String> {
    let (_, text, _) = cached(model, SummaryKind::Brief)?;
    text.lines()
        .find(|l| !l.trim().is_empty())
        .map(|l| model.display_text(l.trim()))
}

/// Unread, unmuted feed items from the in-memory cache, ranked (the digest template input).
fn digest_items(model: &Model) -> Vec<DigestItem> {
    let Some(cache) = model.feeds.cache.as_ref() else {
        return Vec::new();
    };
    reader_items(
        cache,
        &model.config.feeds,
        &ReaderSource::All,
        FeedSort::Ranked,
        model.now_timestamp(),
    )
    .into_iter()
    .filter(|v| !v.item.read)
    .take(30)
    .map(|v| DigestItem {
        id: v.item.id.clone(),
        source: v
            .badges
            .first()
            .map(|b| b.label.clone())
            .or_else(|| v.domain.clone())
            .unwrap_or_else(|| "feed".to_owned()),
        title: v.item.title.clone(),
        snippet: None,
        interests: v.interests.clone(),
        published: v.item.published_at,
    })
    .collect()
}

fn digest_template(model: &Model) -> template::TemplateOutput {
    let now = model.now_timestamp();
    let tz = model.calendar.tz.clone();
    let p: Period = period(SummaryKind::Digest, now, &tz);
    let data = SummaryData {
        kind: SummaryKind::Digest,
        period: p,
        now,
        tz,
        workspaces: Vec::new(),
        context: Context::All,
        tasks: Vec::new(),
        events: Vec::new(),
        tracked: Vec::new(),
        feed_items: digest_items(model),
        interests: model.config.feeds.interests.clone(),
    };
    template::render(&data)
}

/// Home `digest` widget body: the cached AI digest, else the template (top 5 by interest).
pub fn render_digest_widget(frame: &mut Frame<'_>, model: &Model, area: Rect) {
    let muted = model.theme.muted_style();
    let mut lines: Vec<Line<'static>> = Vec::new();
    if let Some((label, text, _)) = cached(model, SummaryKind::Digest) {
        lines.extend(text_lines(model, &text));
        lines.push(Line::from(Span::styled(
            format!("{label} {} r regenerate", model.glyphs.sep_dot()),
            muted,
        )));
    } else {
        let t = digest_template(model);
        let empty = t.sections.iter().all(|(_, items)| items.is_empty());
        if empty {
            lines.push(Line::from(Span::styled(
                model
                    .global_key(crate::keymap::Action::RefreshNow)
                    .map_or_else(
                        || "No unread feed items yet.".to_owned(),
                        |k| format!("No unread feed items yet ({k} refreshes feeds)."),
                    ),
                muted,
            )));
        } else {
            for (topic, items) in &t.sections {
                lines.push(Line::from(Span::styled(
                    model.display_text(topic),
                    model.theme.accent_style(),
                )));
                for i in items {
                    lines.push(Line::from(Span::styled(
                        format!("  {}", model.display_text(i)),
                        model.theme.base_style(),
                    )));
                }
            }
        }
        lines.push(Line::from(Span::styled(
            format!("Template {} r for an AI digest", model.glyphs.sep_dot()),
            model.theme.warn_style(),
        )));
    }
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), area);
}

/// One-line rail summary of the digest widget.
#[must_use]
pub fn digest_summary(model: &Model) -> String {
    if let Some((_, text, _)) = cached(model, SummaryKind::Digest) {
        return text
            .lines()
            .find(|l| !l.trim().is_empty())
            .map_or_else(String::new, |l| model.display_text(l.trim()));
    }
    let t = digest_template(model);
    t.sections
        .iter()
        .flat_map(|(_, items)| items.first())
        .next()
        .map_or_else(
            || {
                format!(
                    "no unread items {} r for an AI digest",
                    model.glyphs.sep_dot()
                )
            },
            |first| {
                format!(
                    "top: {} {} r for AI",
                    model.display_text(first),
                    model.glyphs.sep_dot()
                )
            },
        )
}
