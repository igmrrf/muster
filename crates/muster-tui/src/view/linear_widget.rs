//! Home `linear` widget (SPEC §7.2; ticket 19): my Linear issues grouped by workflow state for
//! the current cycle, rendered only from the SQLite cache the Linear sync fills
//! (`linear_issues`); never a network call. When none of my open issues is in a running cycle
//! (teams without cycles), the widget lists every open issue assigned to me instead.

use muster_core::Priority;
use muster_core::config::{IconSet, WidgetConfig};
use muster_store::LinearIssue;
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};

use super::board::truncate;
use crate::model::Model;

/// Widget kind implemented here.
pub const KIND: &str = "linear";

/// Default tile title.
pub const TITLE: &str = "Linear";

fn ascii(model: &Model) -> bool {
    model.glyphs.icon_set == IconSet::Ascii
}

fn sep(model: &Model) -> String {
    format!(" {} ", model.glyphs.sep_dot())
}

fn configured(model: &Model) -> bool {
    model
        .config
        .config
        .integrations
        .get("linear")
        .is_some_and(|i| i.accounts.values().any(|a| a.enabled))
}

/// Display order of state types: in flight first.
fn type_rank(state_type: &str) -> u8 {
    match state_type {
        "started" => 0,
        "unstarted" => 1,
        "backlog" => 2,
        "triage" => 3,
        _ => 4,
    }
}

/// What the widget shows.
struct Selection<'a> {
    issues: Vec<&'a LinearIssue>,
    /// `ENG Cycle 12` labels of the running cycles (empty: no cycle, all open issues).
    cycles: Vec<String>,
    /// Smallest whole number of days left in a running cycle.
    days_left: Option<i64>,
}

/// Whether `account_id` is a configured, enabled Linear account (the cache keeps rows of
/// accounts that were later disabled or removed; the widget hides them).
fn account_enabled(model: &Model, account_id: &str) -> bool {
    model
        .config
        .config
        .integrations
        .get("linear")
        .and_then(|i| i.accounts.get(account_id))
        .is_some_and(|a| a.enabled)
}

fn select(model: &Model) -> Selection<'_> {
    let now = model.now_timestamp();
    let all: Vec<&LinearIssue> = model
        .home
        .runtime
        .linear
        .issues
        .iter()
        .filter(|i| account_enabled(model, &i.account_id))
        .collect();
    let in_cycle: Vec<&LinearIssue> = all
        .iter()
        .copied()
        .filter(|i| i.cycle.as_ref().is_some_and(|c| c.is_current(now)))
        .collect();
    if in_cycle.is_empty() {
        return Selection {
            issues: all,
            cycles: Vec::new(),
            days_left: None,
        };
    }
    let mut cycles: Vec<String> = Vec::new();
    let mut days_left: Option<i64> = None;
    for i in &in_cycle {
        let Some(c) = i.cycle.as_ref() else { continue };
        let label = format!("{} {}", i.team_key, c.label());
        if !cycles.contains(&label) {
            cycles.push(label);
        }
        if let Some(end) = c.ends_at {
            let secs = end.as_second() - now.as_second();
            let days = (secs + 86_399).div_euclid(86_400).max(0);
            days_left = Some(days_left.map_or(days, |d| d.min(days)));
        }
    }
    cycles.sort();
    Selection {
        issues: in_cycle,
        cycles,
        days_left,
    }
}

/// Issues grouped by state name, groups ordered by state type then position.
fn groups<'a>(issues: &[&'a LinearIssue]) -> Vec<(String, Vec<&'a LinearIssue>)> {
    let mut sorted: Vec<&LinearIssue> = issues.to_vec();
    sorted.sort_by(|a, b| {
        type_rank(&a.state_type)
            .cmp(&type_rank(&b.state_type))
            .then(a.state_position.total_cmp(&b.state_position))
            .then(a.state_name.cmp(&b.state_name))
            .then(prio_rank(a.priority).cmp(&prio_rank(b.priority)))
            .then(a.identifier.cmp(&b.identifier))
    });
    let mut out: Vec<(String, Vec<&LinearIssue>)> = Vec::new();
    for i in sorted {
        match out.last_mut() {
            Some((name, v)) if *name == i.state_name => v.push(i),
            _ => out.push((i.state_name.clone(), vec![i])),
        }
    }
    out
}

/// Linear priority sort key: urgent first, "no priority" last.
fn prio_rank(p: u8) -> u8 {
    if p == 0 { 5 } else { p }
}

fn priority(p: u8) -> Priority {
    match p {
        1 => Priority::Urgent,
        2 => Priority::High,
        3 => Priority::Medium,
        4 => Priority::Low,
        _ => Priority::None,
    }
}

fn header(model: &Model, sel: &Selection<'_>) -> String {
    let sep = sep(model);
    let n = sel.issues.len();
    let issues = if n == 1 { "issue" } else { "issues" };
    if sel.cycles.is_empty() {
        return format!("No active cycle{sep}{n} open {issues}");
    }
    let mut s = format!("{}{sep}{n} {issues}", sel.cycles.join(", "));
    if let Some(d) = sel.days_left {
        s.push_str(&format!("{sep}{d}d left"));
    }
    s
}

fn empty_state(model: &Model) -> Vec<Line<'static>> {
    let muted = |s: &str| Line::from(Span::styled(s.to_owned(), model.theme.muted_style()));
    if configured(model) {
        vec![
            muted("No open Linear issues assigned to you."),
            muted("Syncs in the background;"),
            muted("`muster sync linear` syncs now."),
        ]
    } else {
        vec![
            muted("Linear is not connected."),
            muted("Run `muster auth linear` and add"),
            muted("[integrations.linear.accounts.<id>]"),
            muted("to config.toml."),
        ]
    }
}

/// Body lines for a tile `width` × `height`.
#[must_use]
pub fn lines(model: &Model, _w: &WidgetConfig, width: u16, height: u16) -> Vec<Line<'static>> {
    let sel = select(model);
    if sel.issues.is_empty() {
        return empty_state(model);
    }
    let width = usize::from(width);
    let height = usize::from(height).max(1);
    let ascii = ascii(model);
    let today = model.today_date();
    let mut out = vec![Line::from(Span::styled(
        truncate(&header(model, &sel), width, ascii),
        model.theme.muted_style(),
    ))];
    let ident_w = sel
        .issues
        .iter()
        .map(|i| i.identifier.chars().count())
        .max()
        .unwrap_or(0);
    let groups = groups(&sel.issues);
    let total = sel.issues.len();
    let mut shown = 0usize;
    'outer: for (name, items) in &groups {
        if out.len() + 1 >= height {
            break;
        }
        out.push(Line::from(Span::styled(
            truncate(
                &format!("{} ({})", model.display_text(name), items.len()),
                width,
                ascii,
            ),
            model.theme.accent_style().add_modifier(Modifier::BOLD),
        )));
        for i in items {
            // Leave the last row for the "+N more" line when something is cut.
            let remaining_after = total - shown - 1;
            if out.len() + 1 >= height && remaining_after > 0 || out.len() >= height {
                break 'outer;
            }
            let due = i.due_date.map(|d| {
                let overdue = d < today;
                let text = if d == today {
                    "today".to_owned()
                } else {
                    d.strftime("%b %d").to_string()
                };
                (text, overdue)
            });
            let due_w = due.as_ref().map_or(0, |(t, _)| t.chars().count() + 1);
            let bar = model.glyphs.priority_bar(priority(i.priority));
            let lead = format!(" {bar} {:<ident_w$} ", i.identifier);
            let title_w = width.saturating_sub(lead.chars().count() + due_w);
            let title = truncate(&model.display_text(&i.title), title_w, ascii);
            let pad = title_w.saturating_sub(title.chars().count());
            let mut spans = vec![
                Span::styled(lead, model.theme.muted_style()),
                Span::styled(title, model.theme.base_style()),
            ];
            if let Some((text, overdue)) = due {
                let style = if overdue {
                    model.theme.danger_style()
                } else {
                    model.theme.muted_style()
                };
                spans.push(Span::raw(" ".repeat(pad + 1)));
                spans.push(Span::styled(text, style));
            }
            out.push(Line::from(spans));
            shown += 1;
        }
    }
    if shown < total {
        if out.len() >= height {
            out.truncate(height.saturating_sub(1));
        }
        out.push(Line::from(Span::styled(
            format!("+{} more", total - shown),
            model.theme.muted_style(),
        )));
    }
    out
}

/// One-line summary for collapsed tiles.
#[must_use]
pub fn summary(model: &Model) -> String {
    let sel = select(model);
    if sel.issues.is_empty() {
        return if configured(model) {
            "no open issues".to_owned()
        } else {
            "not connected (muster auth linear)".to_owned()
        };
    }
    let started = sel
        .issues
        .iter()
        .filter(|i| i.state_type == "started")
        .count();
    format!("{}{}{started} started", header(model, &sel), sep(model))
}
