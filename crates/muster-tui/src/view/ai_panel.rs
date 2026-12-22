//! Settings → AI tab and the AI dialog (consent, budget soft stop, `ctrl-p` payload preview,
//! streamed reply) with its scope pill title (SPEC §10.2).

use muster_ai::budget::{BudgetLevel, human_tokens};
use muster_ai::credentials::CredentialSource;
use muster_ai::pricing;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};

use crate::ai_ui::{AiDialog, AiStage};
use crate::model::Model;
use crate::view::Breakpoint;

fn warn_glyph(model: &Model) -> &'static str {
    match model.glyphs.icon_set {
        muster_core::config::IconSet::Ascii => "!",
        _ => "⚠",
    }
}

/// `[████░░░░] 82%` budget bar.
fn bar(model: &Model, pct: u32, width: usize) -> Vec<Span<'static>> {
    let filled = (pct.min(100) as usize * width) / 100;
    let (full, empty) = match model.glyphs.icon_set {
        muster_core::config::IconSet::Ascii => ("#", "."),
        _ => ("█", "░"),
    };
    let style = if pct >= 100 {
        model.theme.danger_style()
    } else if pct >= 80 {
        model.theme.warn_style()
    } else {
        model.theme.ok_style()
    };
    vec![
        Span::styled(full.repeat(filled), style),
        Span::styled(empty.repeat(width - filled), model.theme.muted_style()),
    ]
}

fn banner_line(model: &Model) -> Option<Line<'static>> {
    let status = model.ai_budget();
    let text = status.banner()?;
    let style = if matches!(status.level, BudgetLevel::Exceeded(_)) {
        model.theme.danger_style()
    } else {
        model.theme.warn_style()
    };
    Some(Line::from(Span::styled(
        format!("{} {text}", warn_glyph(model)),
        style.add_modifier(Modifier::BOLD),
    )))
}

fn cred_label(c: &Result<CredentialSource, String>) -> String {
    match c {
        Ok(c) => c.label(),
        Err(e) => format!("invalid: {e}"),
    }
}

fn trunc(model: &Model, s: &str, max: usize) -> String {
    super::fit::ellipsize_with(s, max, model.glyphs.ellipsis())
}

/// Settings → AI.
pub fn render_ai_tab(frame: &mut Frame<'_>, model: &Model, area: Rect, bp: Breakpoint) {
    // One-column left inset, like the Sync tab and the tab header row.
    let area = Rect::new(
        area.x.saturating_add(1).min(area.right()),
        area.y,
        area.width.saturating_sub(1),
        area.height,
    );
    let ai = &model.config.config.ai;
    let muted = model.theme.muted_style();
    let accent = model.theme.accent_style();
    let wide = bp == Breakpoint::Wide || area.width >= 110;
    let mut lines: Vec<Line<'static>> = Vec::new();

    let resolved = model
        .ai
        .panel
        .routes
        .iter()
        .find(|(f, _)| *f == muster_ai::Feature::Brief)
        .map(|(_, r)| match r {
            Ok((p, m, _)) => format!("{p} / {m}"),
            Err(e) => e.clone(),
        })
        .unwrap_or_else(|| {
            if model.glyphs.icon_set == muster_core::config::IconSet::Ascii {
                "loading...".to_owned()
            } else {
                "loading…".to_owned()
            }
        });
    lines.push(Line::from(vec![
        Span::styled("Provider ", muted),
        Span::styled(format!("{} ", ai.provider), accent),
        Span::styled(
            format!(
                "{} {}",
                model.glyphs.arrow(),
                trunc(model, &resolved, area.width.saturating_sub(24) as usize)
            ),
            model.theme.base_style(),
        ),
    ]));
    let mut flags = vec![
        Span::styled("AI ", muted),
        Span::styled(if ai.enabled { "on" } else { "off" }, accent),
        Span::styled("  always preview ", muted),
        Span::styled(if ai.always_preview { "on" } else { "off" }, accent),
    ];
    if wide {
        flags.push(Span::styled("  auto order ", muted));
        flags.push(Span::styled(
            [
                "anthropic",
                "openai",
                "gemini",
                "xai",
                "deepseek",
                "openrouter",
            ]
            .join(&format!(" {} ", model.glyphs.chevron())),
            muted,
        ));
    }
    lines.push(Line::from(flags));
    if let Some(b) = banner_line(model) {
        lines.push(b);
    }
    let status = model.ai_budget();
    let mut budget = vec![Span::styled("Budget   ", muted)];
    budget.extend(bar(model, status.percent(), if wide { 30 } else { 16 }));
    budget.push(Span::styled(
        format!(
            " {} / {} weighted ({}%)",
            human_tokens(status.used),
            human_tokens(status.budget),
            status.percent()
        ),
        model.theme.base_style(),
    ));
    lines.push(Line::from(budget));
    if wide {
        lines.push(Line::from(""));
    }

    // Providers with this month's usage and estimate.
    lines.push(Line::from(Span::styled(
        if wide {
            format!(
                "{:<12}{:<15}{:<26}{:<30}{}",
                "Provider", "Kind", "Credential", "This month in/out/cache", "Est."
            )
        } else {
            format!(
                "{:<11}{:<25}Month in/out/cache {} est.",
                "Provider",
                "Credential",
                model.glyphs.sep_dot()
            )
        },
        muted.add_modifier(Modifier::BOLD),
    )));
    let mut unset = Vec::new();
    for row in &model.ai.panel.providers {
        let has_usage = model
            .ai
            .data
            .month_usage
            .iter()
            .any(|u| u.provider == row.id);
        let has_cred = matches!(row.credential, Ok(ref c)
            if c.is_usable() && (*c != CredentialSource::NotRequired || row.model.is_some()));
        // Narrow: providers without a key or usage collapse into one line.
        if !wide && !has_usage && !has_cred {
            unset.push(row.id.clone());
            continue;
        }
        let usage: Vec<_> = model
            .ai
            .data
            .month_usage
            .iter()
            .filter(|u| u.provider == row.id)
            .collect();
        let (i, o, c) = usage.iter().fold((0, 0, 0), |acc, u| {
            (
                acc.0 + u.input_tokens,
                acc.1 + u.output_tokens,
                acc.2 + u.cache_read_tokens,
            )
        });
        let est = usage
            .iter()
            .fold(None, |acc: Option<pricing::Estimate>, u| {
                let e = pricing::estimate(
                    ai,
                    row.local,
                    &u.model,
                    u.input_tokens,
                    u.output_tokens,
                    u.cache_read_tokens,
                );
                Some(acc.map_or(e, |a| a.combine(e)))
            });
        let est = est.map_or_else(
            || {
                if row.local {
                    "$0 (local)".to_owned()
                } else {
                    model.glyphs.dash().to_owned()
                }
            },
            |e| match e {
                pricing::Estimate::Unknown => model.glyphs.dash().to_owned(),
                pricing::Estimate::Local | pricing::Estimate::Usd(_) => e.label(),
            },
        );
        let month = if usage.is_empty() {
            model.glyphs.dash().to_owned()
        } else {
            format!(
                "{}/{}/{}",
                human_tokens(i),
                human_tokens(o),
                human_tokens(c)
            )
        };
        let usable = matches!(row.credential, Ok(ref c) if c.is_usable());
        let cred_style = if usable {
            model.theme.ok_style()
        } else {
            muted
        };
        let text = if wide {
            vec![
                Span::styled(
                    format!("{:<12}", trunc(model, &row.id, 11)),
                    model.theme.base_style(),
                ),
                Span::styled(format!("{:<15}", row.kind), muted),
                Span::styled(
                    format!("{:<26}", trunc(model, &cred_label(&row.credential), 25)),
                    cred_style,
                ),
                Span::styled(format!("{month:<30}"), model.theme.base_style()),
                Span::styled(est, muted),
            ]
        } else {
            vec![
                Span::styled(
                    format!("{:<11}", trunc(model, &row.id, 10)),
                    model.theme.base_style(),
                ),
                Span::styled(
                    format!("{:<25}", trunc(model, &cred_label(&row.credential), 24)),
                    cred_style,
                ),
                Span::styled(format!("{month} {} {est}", model.glyphs.sep_dot()), muted),
            ]
        };
        lines.push(Line::from(text));
    }
    if !unset.is_empty() {
        lines.push(Line::from(vec![
            Span::styled("Not set:   ", muted),
            Span::styled(unset.join(" "), muted),
        ]));
    }
    if wide {
        lines.push(Line::from(""));
    }
    lines.push(Line::from(Span::styled(
        if wide {
            format!(
                "Routing (feature {} provider / model / effort)",
                model.glyphs.arrow()
            )
        } else {
            "Routing".to_owned()
        },
        muted.add_modifier(Modifier::BOLD),
    )));
    let routes = &model.ai.panel.routes;
    if wide {
        for pair in routes.chunks(2) {
            let mut spans = Vec::new();
            for (f, r) in pair {
                let text = match r {
                    Ok((p, m, e)) => format!("{p} / {m} / {e}"),
                    Err(e) => e.clone(),
                };
                spans.push(Span::styled(format!("{:<10}", f.key()), accent));
                spans.push(Span::styled(
                    format!("{:<48}", trunc(model, &text, 46)),
                    model.theme.base_style(),
                ));
            }
            lines.push(Line::from(spans));
        }
    } else {
        // Group features that share a provider / model.
        let mut groups: Vec<(String, Vec<&str>)> = Vec::new();
        for (f, r) in routes {
            let target = match r {
                Ok((p, m, _)) => format!("{p} / {m}"),
                Err(e) => e.clone(),
            };
            match groups.iter_mut().find(|(t, _)| *t == target) {
                Some((_, fs)) => fs.push(f.key()),
                None => groups.push((target, vec![f.key()])),
            }
        }
        for (target, fs) in groups {
            lines.push(Line::from(vec![
                Span::styled(format!("{} ", fs.join(" ")), accent),
                Span::styled(
                    format!("{} {target}", model.glyphs.arrow()),
                    model.theme.base_style(),
                ),
            ]));
        }
    }
    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .style(model.theme.base_style()),
        area,
    );
}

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

fn key_hint(model: &Model, keys: &[(&str, &str)]) -> Line<'static> {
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

/// The AI dialog (drawn above every other overlay). Short stages (consent, budget, done) get a
/// compact box; the preview and the streamed reply use the full height.
pub fn render_ai_dialog(frame: &mut Frame<'_>, model: &Model, area: Rect) {
    let Some(d) = model.ai.dialog.as_ref() else {
        return;
    };
    let w = (area.width.saturating_sub(4)).clamp(40, 100);
    let inner_w = usize::from(w.saturating_sub(2)).max(1);
    let mut lines: Vec<Line<'static>> = Vec::new();
    if let Some(b) = banner_line(model) {
        lines.push(b);
    }
    let (body, footer, scroll) = stage_lines(model, d);
    lines.extend(body);
    let tall = matches!(d.stage, AiStage::Preview { .. } | AiStage::Running { .. });
    let wrapped: usize = lines
        .iter()
        .map(|l| l.width().max(1).div_ceil(inner_w))
        .sum();
    let max_h = area.height.saturating_sub(2).clamp(8, 32);
    let h = if tall {
        max_h
    } else {
        u16::try_from(wrapped + 4).unwrap_or(max_h).clamp(8, max_h)
    };
    let popup = centered(area, w, h);
    frame.render_widget(Clear, popup);
    let title = format!(
        " {} ",
        trunc(
            model,
            &d.prepared.pill_with(model.glyphs.sep_dot()),
            w.saturating_sub(4) as usize
        )
    );
    let block = Block::default()
        .borders(Borders::ALL)
        .border_set(model.glyphs.rounded_borders())
        .border_style(model.theme.border_style(true))
        .title(Span::styled(title, model.theme.accent_style()))
        .style(model.theme.surface_style());
    let inner = block.inner(popup);
    frame.render_widget(block, popup);
    let footer_h = 1;
    let body_area = Rect::new(
        inner.x,
        inner.y,
        inner.width,
        inner.height.saturating_sub(footer_h),
    );
    let foot_area = Rect::new(
        inner.x,
        inner.y + inner.height.saturating_sub(footer_h),
        inner.width,
        footer_h,
    );
    // Long JSON strings (the redacted context) wrap so the whole payload is readable.
    let para = Paragraph::new(lines)
        .style(model.theme.surface_style())
        .wrap(Wrap { trim: false });
    let mut scroll = scroll;
    if matches!(d.stage, AiStage::Preview { .. }) {
        // Never scroll past the last line; the key handler clamps to this value.
        let total = u16::try_from(para.line_count(body_area.width)).unwrap_or(u16::MAX);
        let max = total.saturating_sub(body_area.height);
        d.preview_max_scroll.set(max);
        scroll = scroll.min(max);
    }
    frame.render_widget(para.scroll((scroll, 0)), body_area);
    frame.render_widget(
        Paragraph::new(footer).style(model.theme.surface_style()),
        foot_area,
    );
}

fn stage_lines(model: &Model, d: &AiDialog) -> (Vec<Line<'static>>, Line<'static>, u16) {
    let muted = model.theme.muted_style();
    let base = model.theme.base_style();
    let accent = model.theme.accent_style();
    let p = &d.prepared;
    let provider = &p.route.spec;
    let mut out = Vec::new();
    match &d.stage {
        AiStage::Consent(reason) => {
            out.push(Line::from(Span::styled(
                reason.headline(),
                accent.add_modifier(Modifier::BOLD),
            )));
            out.push(Line::from(Span::styled(
                format!(
                    "{}: this request goes to {} ({}{}).",
                    d.title,
                    provider.display_name,
                    provider.base_url,
                    if provider.is_external() {
                        ""
                    } else {
                        ", on this machine"
                    }
                ),
                base,
            )));
            out.push(Line::from(""));
            let included: Vec<String> = p.scope.included.iter().map(|e| e.name.clone()).collect();
            out.push(Line::from(vec![
                Span::styled("Sent:               ", muted),
                Span::styled(
                    format!(
                        "{} task(s), {} event(s) from {}",
                        p.payload.tasks.len(),
                        p.payload.events.len(),
                        included.join(", ")
                    ),
                    base,
                ),
            ]));
            if !p.payload.busy.is_empty() {
                out.push(Line::from(vec![
                    Span::styled("Sent as \"Busy\":     ", muted),
                    Span::styled(
                        format!(
                            "{} interval(s), start/end without titles",
                            p.payload.busy.len()
                        ),
                        base,
                    ),
                ]));
            }
            if p.scope.excluded.is_empty() {
                out.push(Line::from(vec![
                    Span::styled("Excluded:           ", muted),
                    Span::styled("none", base),
                ]));
            }
            for (ws, why) in &p.scope.excluded {
                out.push(Line::from(vec![
                    Span::styled("Excluded:           ", muted),
                    Span::styled(format!("{} ({})", ws.name, why.label()), base),
                ]));
            }
            out.push(Line::from(vec![
                Span::styled("Never sent:         ", muted),
                Span::styled("API keys, file paths, emails, links, audit log", base),
            ]));
            (
                out,
                key_hint(
                    model,
                    &[
                        ("y", "allow & send"),
                        ("ctrl-p", "preview payload"),
                        ("esc", "cancel"),
                    ],
                ),
                0,
            )
        }
        AiStage::BudgetStop => {
            out.push(Line::from(Span::styled(
                "Monthly AI budget reached: nothing was sent.",
                model.theme.danger_style().add_modifier(Modifier::BOLD),
            )));
            out.push(Line::from(Span::styled(
                format!(
                    "Automatic AI calls are paused until next month. Send this request anyway, or raise ai.monthly_token_budget in Settings {} AI.",
                    model.glyphs.arrow()
                ),
                base,
            )));
            (
                out,
                key_hint(
                    model,
                    &[
                        ("o", "Allow once"),
                        ("s", "Raise budget in Settings"),
                        ("ctrl-p", "preview"),
                        ("esc", "cancel"),
                    ],
                ),
                0,
            )
        }
        AiStage::Preview { back, scroll } => {
            out.push(Line::from(Span::styled(
                "Exact request (redacted; keys shown as [REDACTED]):",
                accent,
            )));
            for l in p.preview().lines() {
                out.push(Line::from(Span::styled(l.to_owned(), base)));
            }
            let enter = if back.is_some() { "back" } else { "send" };
            (
                out,
                key_hint(
                    model,
                    &[
                        ("j/k", "scroll"),
                        ("enter", enter),
                        ("esc", "back / cancel"),
                    ],
                ),
                *scroll,
            )
        }
        AiStage::Running { text } => {
            let dots = if model.glyphs.icon_set == muster_core::config::IconSet::Ascii {
                "..."
            } else {
                "…"
            };
            out.push(Line::from(Span::styled(
                format!(
                    "{} {} {} {dots}",
                    provider.display_name,
                    model.glyphs.sep_dot(),
                    p.route.model
                ),
                muted,
            )));
            out.push(Line::from(""));
            for l in text.lines() {
                out.push(Line::from(Span::styled(l.to_owned(), base)));
            }
            (out, key_hint(model, &[("esc", "cancel")]), 0)
        }
        AiStage::Done {
            text,
            finish,
            usage,
        } => {
            for l in text.lines() {
                out.push(Line::from(Span::styled(l.to_owned(), base)));
            }
            out.push(Line::from(""));
            let style = if matches!(finish, muster_ai::FinishReason::Stop) {
                muted
            } else {
                model.theme.warn_style()
            };
            out.push(Line::from(Span::styled(
                format!(
                    "finish {} {sep} {} in / {} out / {} cache-read tokens {sep} logged to ai_usage",
                    finish.as_str(),
                    usage.input_tokens,
                    usage.output_tokens,
                    usage.cache_read_tokens,
                    sep = model.glyphs.sep_dot(),
                ),
                style,
            )));
            (out, key_hint(model, &[("enter/esc", "close")]), 0)
        }
        AiStage::Failed(msg) => {
            out.push(Line::from(Span::styled(
                msg.clone(),
                model.theme.danger_style(),
            )));
            (out, key_hint(model, &[("enter/esc", "close")]), 0)
        }
    }
}
