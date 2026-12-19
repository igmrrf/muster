//! Home `jira` widget (SPEC §7.2; ticket 20): my open issues from the account's widget JQL
//! and the active sprint's progress, rendered from the cache each Jira sync writes. `sources`
//! in `home.toml` limits it to some Atlassian account ids (default: every account).

use muster_core::config::WidgetConfig;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use crate::home::jira::{JiraAccountCache, JiraIssueRow, SprintRow};
use crate::model::Model;
use crate::view::board::truncate;
use muster_core::config::IconSet;

/// Widget kind.
pub const KIND: &str = "jira";

fn accounts<'a>(model: &'a Model, w: &WidgetConfig) -> Vec<&'a JiraAccountCache> {
    model
        .home
        .runtime
        .jira
        .accounts
        .iter()
        .filter(|a| w.sources.is_empty() || w.sources.iter().any(|s| s == &a.account))
        .collect()
}

fn age(model: &Model, a: &JiraAccountCache) -> String {
    let Some(at) = a.fetched_at else {
        return "never synced".to_owned();
    };
    let secs = (model.now_timestamp().as_second() - at.as_second()).max(0);
    let label = match secs {
        0..60 => "just now".to_owned(),
        60..3600 => format!("{}m ago", secs / 60),
        3600..86_400 => format!("{}h ago", secs / 3600),
        _ => format!("{}d ago", secs / 86_400),
    };
    format!("synced {label}")
}

fn status_style(model: &Model, category: &str) -> Style {
    match category {
        "done" => model.theme.ok_style(),
        "indeterminate" => model.theme.accent_style(),
        _ => model.theme.muted_style(),
    }
}

/// One-line summary (collapsed tiles, rail).
#[must_use]
pub fn summary(model: &Model, w: &WidgetConfig) -> String {
    let accts = accounts(model, w);
    if accts.is_empty() {
        return "no Jira data yet (muster auth jira, then muster sync)".to_owned();
    }
    let open: usize = accts.iter().map(|a| a.issues.len()).sum();
    let sep = format!(" {} ", model.glyphs.sep_dot());
    let mut out = format!("{open} open issue(s)");
    if let Some(s) = accts.iter().find_map(|a| a.sprint.as_ref()) {
        out.push_str(&format!("{sep}{} {}/{} done", s.name, s.done, s.total()));
    }
    out
}

fn sprint_line(model: &Model, s: &SprintRow, width: usize, ascii: bool) -> Line<'static> {
    let total = s.total().max(1);
    let label = format!(" {}/{} done", s.done, s.total());
    let name = truncate(
        &s.name,
        width.saturating_sub(label.len() + 8).clamp(6, 24),
        ascii,
    );
    let bar_w = width
        .saturating_sub(name.chars().count() + label.len() + 1)
        .clamp(0, 20);
    let filled = usize::try_from(s.done * bar_w as u64 / total).unwrap_or(0);
    let doing = usize::try_from(s.in_progress * bar_w as u64 / total)
        .unwrap_or(0)
        .min(bar_w - filled.min(bar_w));
    let (full, part, empty) = if ascii {
        ("#", "+", ".")
    } else {
        ("█", "▓", "░")
    };
    Line::from(vec![
        Span::styled(
            format!("{name} "),
            model.theme.accent_style().add_modifier(Modifier::BOLD),
        ),
        Span::styled(full.repeat(filled), model.theme.ok_style()),
        Span::styled(part.repeat(doing), model.theme.accent_style()),
        Span::styled(
            empty.repeat(bar_w.saturating_sub(filled + doing)),
            model.theme.muted_style(),
        ),
        Span::styled(label, model.theme.muted_style()),
    ])
}

fn issue_line(
    model: &Model,
    i: &JiraIssueRow,
    width: usize,
    key_w: usize,
    status_w: usize,
    ascii: bool,
) -> Line<'static> {
    let title_w = width.saturating_sub(key_w + status_w + 2);
    let mut spans = vec![Span::styled(
        format!("{:<key_w$} ", truncate(&i.key, key_w, ascii)),
        model.theme.accent_style(),
    )];
    if status_w > 0 {
        spans.push(Span::styled(
            format!("{:<status_w$} ", truncate(&i.status, status_w, ascii)),
            status_style(model, &i.category),
        ));
    }
    spans.push(Span::styled(
        truncate(&model.display_text(&i.summary), title_w, ascii),
        model.theme.base_style(),
    ));
    Line::from(spans)
}

/// Body lines for a tile of `width` x `height`.
#[must_use]
pub fn lines(model: &Model, w: &WidgetConfig, width: u16, height: u16) -> Vec<Line<'static>> {
    let width = usize::from(width);
    let height = usize::from(height);
    let ascii = model.glyphs.icon_set == IconSet::Ascii;
    let accts = accounts(model, w);
    if accts.is_empty() {
        return vec![
            Line::from(Span::styled(
                "No Jira issues cached yet.",
                model.theme.muted_style(),
            )),
            Line::from(Span::styled(
                truncate(
                    "Sign in with `muster auth jira`, then `muster sync`.",
                    width,
                    ascii,
                ),
                model.theme.muted_style(),
            )),
        ];
    }
    let mut out = Vec::new();
    if let Some(s) = accts.iter().find_map(|a| a.sprint.as_ref()) {
        out.push(sprint_line(model, s, width, ascii));
        if let Some(end) = &s.end
            && height > 4
        {
            out.push(Line::from(Span::styled(
                format!("ends {end}"),
                model.theme.muted_style(),
            )));
        }
    }
    let issues: Vec<&JiraIssueRow> = accts.iter().flat_map(|a| a.issues.iter()).collect();
    let footer = 1;
    let room = height.saturating_sub(out.len() + footer).max(1);
    if issues.is_empty() {
        out.push(Line::from(Span::styled(
            "No open issues. Nice.",
            model.theme.ok_style(),
        )));
    } else {
        let key_w = issues
            .iter()
            .map(|i| i.key.chars().count())
            .max()
            .unwrap_or(0)
            .clamp(4, 12);
        let status_w = if width >= 50 {
            issues
                .iter()
                .map(|i| i.status.chars().count())
                .max()
                .unwrap_or(0)
                .clamp(4, 14)
        } else {
            0
        };
        let shown = if issues.len() > room {
            room.saturating_sub(1)
        } else {
            room
        };
        for i in issues.iter().take(shown) {
            out.push(issue_line(model, i, width, key_w, status_w, ascii));
        }
        if issues.len() > shown {
            out.push(Line::from(Span::styled(
                format!("+{} more", issues.len() - shown),
                model.theme.muted_style(),
            )));
        }
    }
    if out.len() < height {
        let sep = format!(" {} ", model.glyphs.sep_dot());
        let label = accts
            .iter()
            .map(|a| {
                let sites = if a.sites.is_empty() {
                    a.label.clone()
                } else {
                    a.sites.join(",")
                };
                format!("{sites}{sep}{}", age(model, a))
            })
            .collect::<Vec<_>>()
            .join("; ");
        out.push(Line::from(Span::styled(
            truncate(&label, width, ascii),
            model.theme.muted_style(),
        )));
    }
    out
}
