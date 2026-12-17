//! Responsive Ratatui view layer supporting `rail`, `bento`, and `cockpit` presets,
//! all screens (`1`–`7` + `,`), and global overlays (SPEC §4.1–§4.3, §12.1).

pub mod bento;
pub mod calendar;
pub mod cockpit;
pub mod overlays;
pub mod rail;
pub mod recurrence;
pub mod screens;
pub mod timeline;
pub mod today;

use muster_core::config::UiPreset;
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};

use crate::model::{Model, Overlay};

/// Responsive terminal width breakpoints (SPEC §4.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Breakpoint {
    /// `>= 160` cols: 3-column Home, side-by-side list + detail pane.
    Wide,
    /// `100..=159` cols: 2-column Home, detail pane as overlay.
    Medium,
    /// `60..=99` cols: 1-column, collapsed rail strip, widget tabs.
    Narrow,
    /// `< 60` cols: Compact mode (Today list + quick-add hint only).
    Compact,
}

impl Breakpoint {
    #[must_use]
    pub const fn from_width(width: u16) -> Self {
        match width {
            160.. => Self::Wide,
            100..=159 => Self::Medium,
            60..=99 => Self::Narrow,
            _ => Self::Compact,
        }
    }
}

/// Top-level Elm `view` entry point.
pub fn render(frame: &mut Frame<'_>, model: &Model) {
    let area = frame.area();
    frame.render_widget(Block::default().style(model.theme.base_style()), area);

    let bp = Breakpoint::from_width(area.width);
    if bp == Breakpoint::Compact {
        render_compact(frame, model, area);
    } else {
        match model.preset {
            UiPreset::Rail => rail::render(frame, model, area, bp),
            UiPreset::Bento => bento::render(frame, model, area, bp),
            UiPreset::Cockpit => cockpit::render(frame, model, area, bp),
        }
    }

    // Detail overlay when viewport < 160 cols (`Medium`/`Narrow`/`Compact`)
    if bp != Breakpoint::Wide && model.detail.is_some() && matches!(model.overlay, Overlay::None) {
        overlays::render_detail_overlay(frame, model, area);
    }

    // Which-key popup (after 300ms prefix wait)
    if let Some(pending) = model.pending_prefix
        && pending.show_which_key
        && matches!(model.overlay, Overlay::None)
    {
        overlays::render_which_key(frame, model, area, pending.prefix);
    }

    // Active global overlay (Modal layer)
    overlays::render_overlay(frame, model, area);

    // Floating toast pill (when not obscured by full modal)
    if matches!(model.overlay, Overlay::None) && !model.toasts.is_empty() {
        overlays::render_toasts(frame, model, area);
    }
}

/// Compact mode (`< 60` cols, SPEC §4.3): Today list + quick-add hint only.
fn render_compact(frame: &mut Frame<'_>, model: &Model, area: Rect) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(1),
        ])
        .split(area);

    let header = Line::from(vec![
        Span::styled("Muster", model.theme.accent_style()),
        Span::styled(
            format!(" {} Today ", model.glyphs.sep_dot()),
            model.theme.muted_style(),
        ),
        Span::styled(
            format!(
                "{} {}",
                model.glyphs.context_dot(),
                model.active_context_label()
            ),
            model.theme.info_style(),
        ),
    ]);
    frame.render_widget(
        Paragraph::new(header).style(model.theme.surface_style()),
        chunks[0],
    );

    screens::render_task_list(frame, model, chunks[1], Breakpoint::Compact);

    let footer = Line::from(vec![
        Span::styled("a", model.theme.accent_style()),
        Span::styled(" add  ", model.theme.muted_style()),
        Span::styled("?", model.theme.accent_style()),
        Span::styled(" help  ", model.theme.muted_style()),
        Span::styled("q", model.theme.accent_style()),
        Span::styled(" quit", model.theme.muted_style()),
    ]);
    frame.render_widget(
        Paragraph::new(footer).style(model.theme.surface_style()),
        chunks[2],
    );
}

/// Shared helper to build a status-bar summary line.
pub fn status_bar_line(model: &Model) -> Line<'static> {
    let g = model.glyphs;
    let sep = format!(" {} ", g.sep_dot());
    let mut spans = Vec::new();

    if let Some(timer) = &model.running_timer {
        let task_title = model
            .tasks
            .iter()
            .find(|t| t.id == timer.task_id)
            .map(|t| model.display_text(&t.title))
            .unwrap_or_else(|| "Focus".to_owned());
        spans.push(Span::styled(
            format!("{} {task_title}", g.timer_play()),
            model.theme.ok_style(),
        ));
        spans.push(Span::styled(sep.clone(), model.theme.muted_style()));
    }

    spans.push(Span::styled(
        format!("{} open", model.open_count()),
        model.theme.base_style(),
    ));
    spans.push(Span::styled(sep.clone(), model.theme.muted_style()));
    spans.push(Span::styled(
        format!("{} inbox", model.inbox_count()),
        model.theme.muted_style(),
    ));

    if model.scramble {
        spans.push(Span::styled(sep.clone(), model.theme.muted_style()));
        spans.push(Span::styled("SCRAMBLE", model.theme.warn_style()));
    }

    if let Some(pending) = model.pending_prefix {
        spans.push(Span::styled(sep, model.theme.muted_style()));
        spans.push(Span::styled(
            format!("prefix: {}_", pending.prefix),
            model.theme.accent_style(),
        ));
    }

    Line::from(spans)
}
