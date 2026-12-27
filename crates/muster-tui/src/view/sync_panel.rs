//! Settings → Sync panel and the status-bar sync pill (SPEC §9.4).

use muster_core::TaskId;
use muster_core::config::IconSet;
use muster_store::{AuthState, OutboxStatus};
use muster_sync::status::{PillState, countdown};
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};

use crate::model::Model;
use crate::sync_ui::PanelRow;
use crate::view::Breakpoint;

/// Pill glyphs per icon set: syncing, errors, rate-limited, auth.
fn pill_glyphs(set: IconSet) -> [&'static str; 4] {
    match set {
        IconSet::Ascii => ["~", "!", "||", "*"],
        IconSet::Nerd | IconSet::Unicode => ["↻", "⚠", "⏸", "🔑"],
    }
}

/// Status-bar pill spans (empty while healthy).
#[must_use]
pub fn pill_spans(model: &Model) -> Vec<Span<'static>> {
    let state = model.sync_pill();
    let Some(label) = state.label() else {
        return Vec::new();
    };
    let [syncing, errors, rate, auth] = pill_glyphs(model.glyphs.icon_set);
    let (glyph, style) = match state {
        PillState::Hidden => return Vec::new(),
        PillState::Syncing => (syncing, model.theme.info_style()),
        PillState::Errors(_) => (errors, model.theme.danger_style()),
        PillState::RateLimited { .. } => (rate, model.theme.warn_style()),
        PillState::AuthExpired { .. } => (auth, model.theme.danger_style()),
    };
    vec![Span::styled(format!("{glyph} {label}"), style)]
}

fn ago(model: &Model, ts: Option<jiff::Timestamp>) -> String {
    ts.map_or_else(
        || "never".to_owned(),
        |t| {
            format!(
                "{} ago",
                countdown(model.now_timestamp().as_second() - t.as_second())
            )
        },
    )
}

fn task_label(model: &Model, entity_id: &str) -> String {
    TaskId::parse(entity_id)
        .ok()
        .and_then(|id| model.task_by_id(id))
        .map_or_else(
            || entity_id.chars().take(10).collect(),
            |t| format!("#{} {}", t.display_id.get(), model.display_text(&t.title)),
        )
}

fn truncate(model: &Model, s: &str, max: usize) -> String {
    super::fit::ellipsize_with(s, max, model.glyphs.ellipsis())
}

/// Render the Sync tab body.
pub fn render_sync_tab(frame: &mut Frame<'_>, model: &Model, area: Rect, bp: Breakpoint) {
    let h = &model.sync.health;
    let now = model.now_timestamp();
    let width = usize::from(area.width);
    let mut top = vec![Line::from(Span::styled(
        format!(" Accounts ({})", h.accounts.len()),
        model.theme.muted_style().add_modifier(Modifier::BOLD),
    ))];
    if h.accounts.is_empty() {
        top.push(Line::from(Span::styled(
            " No integrations configured - add [integrations.<provider>.accounts.<id>] to config.toml",
            model.theme.muted_style(),
        )));
    }
    for a in &h.accounts {
        let (auth_label, auth_style) = match a.auth_state {
            AuthState::Ok => ("auth ok", model.theme.ok_style()),
            AuthState::Unknown => ("auth unknown", model.theme.muted_style()),
            AuthState::Missing => ("no credential", model.theme.danger_style()),
            AuthState::Expired => ("auth expired", model.theme.danger_style()),
        };
        let mut spans = vec![
            Span::styled(
                format!(
                    " {} {}/{}",
                    model.glyphs.workspace_dot(),
                    a.provider,
                    a.account_id
                ),
                model.theme.base_style(),
            ),
            Span::styled(format!("  {auth_label}"), auth_style),
            Span::styled(
                format!("  last sync {}", ago(model, a.last_sync())),
                model.theme.muted_style(),
            ),
        ];
        if let Some(until) = a.rate_limited_at(now) {
            spans.push(Span::styled(
                format!(
                    "  rate-limited {}",
                    countdown(until.as_second() - now.as_second())
                ),
                model.theme.warn_style(),
            ));
        } else if let Some(err) = &a.last_error
            && width >= 90
        {
            spans.push(Span::styled(
                format!("  {}", truncate(model, err, 48)),
                model.theme.muted_style(),
            ));
        }
        top.push(Line::from(spans));
    }
    calendar_lines(model, width, area.height < 30, &mut top);
    top.push(Line::from(vec![
        Span::styled(
            format!(
                " Outbox: {} pending, {} in flight, {} failed",
                h.pending, h.in_flight, h.failed
            ),
            model.theme.base_style(),
        ),
        Span::styled(
            format!("   Conflicts: {}", h.conflicts.len()),
            if h.conflicts.is_empty() {
                model.theme.muted_style()
            } else {
                model.theme.warn_style()
            },
        ),
    ]));
    let top_h = u16::try_from(top.len() + 1)
        .unwrap_or(u16::MAX)
        .min(area.height / 2)
        .max(2);
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(top_h), Constraint::Min(1)])
        .split(area);
    frame.render_widget(Paragraph::new(top), rows[0]);

    let side_by_side = model.sync.inspect && bp == Breakpoint::Wide && area.width >= 120;
    let (list_area, detail_area) = if side_by_side {
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Percentage(55),
                Constraint::Length(1),
                Constraint::Min(20),
            ])
            .split(rows[1]);
        (cols[0], Some(cols[2]))
    } else if model.sync.inspect {
        (Rect::new(0, 0, 0, 0), Some(rows[1]))
    } else {
        (rows[1], None)
    };
    if list_area.height > 0 {
        render_list(frame, model, list_area);
    }
    if let Some(d) = detail_area {
        render_detail(frame, model, d);
    }
}

/// Mirrored Google / ICS calendars with their `visible` / `blocks_planner` flags.
/// Flags are set in `config.toml`; only `primary` and `Muster` are enabled by default.
/// Short terminals get a one-line summary so the outbox line stays visible.
fn calendar_lines(model: &Model, width: usize, compact: bool, top: &mut Vec<Line<'static>>) {
    let cals = &model.sync.health.calendars;
    if cals.is_empty() {
        return;
    }
    if compact {
        let on = cals.iter().filter(|c| c.enabled).count();
        let hidden = cals.iter().filter(|c| c.enabled && !c.visible).count();
        let read_only = cals.iter().filter(|c| c.enabled && c.read_only).count();
        top.push(Line::from(vec![
            Span::styled(format!(" Calendars: {on} on"), model.theme.base_style()),
            Span::styled(
                format!(
                    " ({hidden} hidden, {read_only} read-only), {} opt-in off",
                    cals.len() - on
                ),
                model.theme.muted_style(),
            ),
        ]));
        return;
    }
    top.push(Line::from(Span::styled(
        format!(" Calendars ({})", cals.len()),
        model.theme.muted_style().add_modifier(Modifier::BOLD),
    )));
    for c in cals {
        let name = truncate(model, &c.name, if width >= 100 { 32 } else { 18 });
        let account = format!("{}/{}", c.provider, c.account_id.as_deref().unwrap_or("-"));
        let mut flags = Vec::new();
        if c.enabled {
            flags.push(if c.visible { "visible" } else { "hidden" });
            flags.push(if c.blocks_planner {
                "blocks planner"
            } else {
                "free"
            });
            flags.push(if c.read_only { "read-only" } else { "writable" });
        } else {
            flags.push("off (opt-in)");
        }
        let style = if c.enabled {
            model.theme.base_style()
        } else {
            model.theme.muted_style()
        };
        top.push(Line::from(vec![
            Span::styled(
                format!(" {} {account}  {name}", model.glyphs.workspace_dot()),
                style,
            ),
            Span::styled(
                format!("  {}", flags.join(&format!(" {} ", model.glyphs.sep_dot()))),
                model.theme.muted_style(),
            ),
        ]));
    }
}

fn render_list(frame: &mut Frame<'_>, model: &Model, area: Rect) {
    let rows = model.sync_rows();
    let width = usize::from(area.width);
    let mut lines = Vec::new();
    if rows.is_empty() {
        lines.push(Line::from(Span::styled(
            " Nothing queued - local changes to linked tasks push here first.",
            model.theme.muted_style(),
        )));
    }
    let now = model.now_timestamp();
    let visible = usize::from(area.height).max(1);
    let start = model.sync.row.saturating_sub(visible.saturating_sub(1));
    for (i, row) in rows.iter().enumerate().skip(start).take(visible) {
        let selected = i == model.sync.row;
        let marker = if selected {
            model.glyphs.chevron()
        } else {
            " "
        };
        let base: Style = if selected {
            model.theme.selected_style()
        } else {
            model.theme.base_style()
        };
        let line = match row {
            PanelRow::Conflict(c) => Line::from(vec![
                Span::styled(format!("{marker} conflict  "), model.theme.warn_style()),
                Span::styled(truncate(model, &task_label(model, &c.entity_id), 28), base),
                Span::styled(
                    format!(
                        "  {}",
                        truncate(model, &c.summary, width.saturating_sub(44))
                    ),
                    model.theme.muted_style(),
                ),
            ]),
            PanelRow::Op(o) => {
                let (label, style) = match o.status {
                    OutboxStatus::Failed => ("failed ", model.theme.danger_style()),
                    OutboxStatus::InFlight => ("sending", model.theme.info_style()),
                    _ => ("pending", model.theme.muted_style()),
                };
                let mut extra = format!("  attempts {}", o.attempts);
                if let Some(t) = o.next_retry_at.filter(|t| *t > now) {
                    extra.push_str(&format!(
                        "  retry in {}",
                        countdown(t.as_second() - now.as_second())
                    ));
                }
                if let Some(e) = &o.last_error {
                    extra.push_str(&format!("  {e}"));
                }
                Line::from(vec![
                    Span::styled(format!("{marker} {label}  "), style),
                    Span::styled(format!("{:<7} ", o.operation), model.theme.accent_style()),
                    Span::styled(truncate(model, &task_label(model, &o.entity_id), 28), base),
                    Span::styled(
                        truncate(model, &extra, width.saturating_sub(48)),
                        model.theme.muted_style(),
                    ),
                ])
            }
        };
        lines.push(line);
    }
    frame.render_widget(Paragraph::new(lines), area);
}

fn render_detail(frame: &mut Frame<'_>, model: &Model, area: Rect) {
    let rows = model.sync_rows();
    let Some(row) = rows.get(model.sync.row) else {
        return;
    };
    let label = |k: &str, v: String| {
        Line::from(vec![
            Span::styled(format!(" {k:<11}"), model.theme.muted_style()),
            Span::styled(v, model.theme.base_style()),
        ])
    };
    let mut lines = vec![Line::from(Span::styled(
        " Inspect (enter/esc closes)",
        model.theme.reversed_accent_style(),
    ))];
    match row {
        PanelRow::Conflict(c) => {
            lines.push(label("conflict", c.id.clone()));
            lines.push(label(
                "account",
                format!("{}/{}", c.provider, c.account_id.as_deref().unwrap_or("-")),
            ));
            lines.push(label("task", task_label(model, &c.entity_id)));
            lines.push(label("summary", c.summary.clone()));
            lines.push(label("local", c.local_json.clone()));
            lines.push(label("remote", c.remote_json.clone()));
            lines.push(label("actions", "1 keep local  2 keep remote".to_owned()));
        }
        PanelRow::Op(o) => {
            lines.push(label("op", o.id.clone()));
            lines.push(label(
                "account",
                format!("{}/{}", o.provider, o.account_key()),
            ));
            lines.push(label("operation", o.operation.clone()));
            lines.push(label("task", task_label(model, &o.entity_id)));
            lines.push(label("status", o.status.as_str().to_owned()));
            lines.push(label(
                "attempts",
                format!("{} ({} of 5 automatic retries used)", o.attempts, o.retries),
            ));
            lines.push(label(
                "next retry",
                o.next_retry_at
                    .map_or_else(|| "-".to_owned(), |t| t.to_string()),
            ));
            lines.push(label("created", o.created_at.to_string()));
            lines.push(label(
                "last error",
                o.last_error.clone().unwrap_or_else(|| "-".to_owned()),
            ));
            lines.push(label("payload", o.payload().to_string()));
            lines.push(label(
                "actions",
                "r retry  d discard  R retry all".to_owned(),
            ));
        }
    }
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), area);
}
