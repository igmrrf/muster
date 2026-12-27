//! GitHub Home widgets (SPEC §7.2), rendered only from the SQLite cache the GitHub sync fills
//! (`github_items`, `github_notifications`, `github_repo_pulse`):
//!
//! - `github_inbox`: review requests, assigned issues / PRs, mentions and my PRs with failing
//!   CI, each with its `PR ✓/✗/●` or `issue` badge;
//! - `github_notifications`: unread notifications grouped by repo (never tasks);
//! - `repo_pulse`: stars / open issues / open PRs per repo with deltas and a star sparkline.

use std::collections::BTreeMap;

use muster_core::config::{IconSet, WidgetConfig};
use muster_store::{CiState, GithubItem, GithubItemKind, PulseSample};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use crate::keymap::Action;
use crate::model::Model;

/// Widget kinds implemented here.
pub const KINDS: [&str; 3] = ["github_inbox", "github_notifications", "repo_pulse"];

/// Default tile title.
#[must_use]
pub fn title(kind: &str) -> Option<&'static str> {
    match kind {
        "github_inbox" => Some("GitHub Inbox"),
        "github_notifications" => Some("GitHub Notifications"),
        "repo_pulse" => Some("Repo Pulse"),
        _ => None,
    }
}

fn ascii(model: &Model) -> bool {
    model.glyphs.icon_set == IconSet::Ascii
}

fn sep(model: &Model) -> &'static str {
    if ascii(model) { " | " } else { " · " }
}

fn ci_glyph(model: &Model, ci: CiState) -> &'static str {
    match (ascii(model), ci) {
        (false, c) => c.glyph(),
        (true, CiState::Success) => "ok",
        (true, CiState::Failure) => "x",
        (true, CiState::Pending) => "*",
    }
}

fn ci_style(model: &Model, ci: CiState) -> Style {
    match ci {
        CiState::Success => model.theme.ok_style(),
        CiState::Failure => model.theme.danger_style(),
        CiState::Pending => model.theme.warn_style(),
    }
}

fn configured(model: &Model) -> bool {
    model
        .config
        .config
        .integrations
        .get("github")
        .is_some_and(|i| i.accounts.values().any(|a| a.enabled))
}

fn empty_state(model: &Model, what: &str) -> Vec<Line<'static>> {
    if configured(model) {
        vec![
            Line::from(Span::styled(
                format!("No {what} yet."),
                model.theme.muted_style(),
            )),
            Line::from(Span::styled(
                model.global_key(Action::RefreshNow).map_or_else(
                    || "Syncs every few minutes.".to_owned(),
                    |k| format!("Syncs every few minutes; {k} syncs now."),
                ),
                model.theme.muted_style(),
            )),
        ]
    } else {
        vec![
            Line::from(Span::styled(
                "GitHub is not connected.",
                model.theme.muted_style(),
            )),
            Line::from(Span::styled(
                "Run `muster auth github` and add",
                model.theme.muted_style(),
            )),
            Line::from(Span::styled(
                "[integrations.github.accounts.<id>]",
                model.theme.muted_style(),
            )),
            Line::from(Span::styled("to config.toml.", model.theme.muted_style())),
        ]
    }
}

/// Why an item is in the inbox, in display order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Why {
    Review,
    Assigned,
    FailingCi,
    Mention,
}

impl Why {
    const fn label(self) -> &'static str {
        match self {
            Self::Review => "review",
            Self::Assigned => "assigned",
            Self::FailingCi => "CI",
            Self::Mention => "mention",
        }
    }
}

fn why(it: &GithubItem) -> Option<Why> {
    // Failing CI on my own PR wins over "assigned" (a PR can be both), so the header's
    // "failing CI" group counts every one of them (SPEC §7.2).
    if it.review_requested {
        Some(Why::Review)
    } else if it.authored
        && it.kind == GithubItemKind::PullRequest
        && it.ci == Some(CiState::Failure)
    {
        Some(Why::FailingCi)
    } else if it.assigned {
        Some(Why::Assigned)
    } else if it.mentioned {
        Some(Why::Mention)
    } else {
        None
    }
}

/// Inbox rows (open items only) in display order.
fn inbox_rows(model: &Model) -> Vec<(Why, &GithubItem)> {
    let mut rows: Vec<(Why, &GithubItem)> = model
        .home
        .runtime
        .github
        .items
        .iter()
        .filter(|i| i.is_open())
        .filter_map(|i| why(i).map(|w| (w, i)))
        .collect();
    rows.sort_by_key(|(w, i)| (*w, std::cmp::Reverse(i.updated_at)));
    rows
}

fn badge_spans(model: &Model, it: &GithubItem) -> Vec<Span<'static>> {
    match it.kind {
        GithubItemKind::Issue => vec![Span::styled("issue", model.theme.muted_style())],
        GithubItemKind::PullRequest => {
            let mut v = vec![Span::styled("PR", model.theme.accent_style())];
            if let Some(ci) = it.ci {
                v.push(Span::raw(" "));
                v.push(Span::styled(ci_glyph(model, ci), ci_style(model, ci)));
            }
            v
        }
    }
}

fn count(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// Counts per reason; `compact` abbreviates for narrow tiles (`2 rev`, `1 asg`, `1 CI`, `1 @`).
fn inbox_counts(rows: &[(Why, &GithubItem)], compact: bool) -> Vec<String> {
    let n = |w: Why| rows.iter().filter(|(x, _)| *x == w).count();
    let mut parts = Vec::new();
    if n(Why::Review) > 0 {
        parts.push(if compact {
            format!("{} rev", n(Why::Review))
        } else {
            count(n(Why::Review), "review", "reviews")
        });
    }
    if n(Why::Assigned) > 0 {
        let label = if compact { "asg" } else { "assigned" };
        parts.push(format!("{} {label}", n(Why::Assigned)));
    }
    if n(Why::FailingCi) > 0 {
        let label = if compact { "CI fail" } else { "failing CI" };
        parts.push(format!("{} {label}", n(Why::FailingCi)));
    }
    if n(Why::Mention) > 0 {
        parts.push(if compact {
            format!("{} @", n(Why::Mention))
        } else {
            count(n(Why::Mention), "mention", "mentions")
        });
    }
    parts
}

fn inbox_header(model: &Model, rows: &[(Why, &GithubItem)], width: u16) -> String {
    let full = inbox_counts(rows, false).join(sep(model));
    if full.chars().count() <= usize::from(width) {
        full
    } else {
        inbox_counts(rows, true).join(sep(model))
    }
}

fn inbox_lines(model: &Model, width: u16, height: u16) -> Vec<Line<'static>> {
    let rows = inbox_rows(model);
    if rows.is_empty() {
        return if model.home.runtime.github.items.is_empty() {
            empty_state(model, "GitHub work")
        } else {
            vec![Line::from(Span::styled(
                "Nothing waiting on you on GitHub.",
                model.theme.ok_style(),
            ))]
        };
    }
    let mut lines = vec![Line::from(Span::styled(
        inbox_header(model, &rows, width),
        model.theme.base_style().add_modifier(Modifier::BOLD),
    ))];
    let room = usize::from(height.saturating_sub(1));
    let shown = rows.len().min(room);
    for (w, it) in rows.iter().take(if shown < rows.len() {
        shown.saturating_sub(1)
    } else {
        shown
    }) {
        let mut spans = vec![
            Span::styled(format!("{:<8} ", w.label()), model.theme.muted_style()),
            Span::styled(format!("{} ", it.key()), model.theme.info_style()),
        ];
        spans.extend(badge_spans(model, it));
        spans.push(Span::styled(
            format!("  {}", it.title),
            model.theme.base_style(),
        ));
        lines.push(Line::from(spans));
    }
    if shown < rows.len() {
        lines.push(Line::from(Span::styled(
            format!("+{} more", rows.len() - shown + 1),
            model.theme.muted_style(),
        )));
    }
    lines
}

fn reason_label(reason: &str) -> String {
    match reason {
        "review_requested" => "review requested".to_owned(),
        "ci_activity" => "CI".to_owned(),
        "assign" => "assigned".to_owned(),
        "security_alert" => "security".to_owned(),
        other => other.replace('_', " "),
    }
}

fn notification_lines(model: &Model, height: u16) -> Vec<Line<'static>> {
    let list = &model.home.runtime.github.notifications;
    if list.is_empty() {
        return if configured(model) && !model.home.runtime.github.is_empty() {
            vec![Line::from(Span::styled(
                "All caught up: no unread notifications.",
                model.theme.ok_style(),
            ))]
        } else {
            empty_state(model, "notifications")
        };
    }
    let mut groups: BTreeMap<&str, Vec<&muster_store::GithubNotification>> = BTreeMap::new();
    for n in list {
        groups.entry(n.repo.as_str()).or_default().push(n);
    }
    let mut lines = vec![Line::from(Span::styled(
        format!(
            "{} in {}",
            count(list.len(), "unread", "unread"),
            count(groups.len(), "repo", "repos")
        ),
        model.theme.base_style().add_modifier(Modifier::BOLD),
    ))];
    let budget = usize::from(height);
    let bullet = if ascii(model) { "-" } else { "•" };
    'outer: for (repo, items) in &groups {
        if lines.len() + 1 >= budget {
            break;
        }
        lines.push(Line::from(vec![
            Span::styled((*repo).to_owned(), model.theme.info_style()),
            Span::styled(format!(" ({})", items.len()), model.theme.muted_style()),
        ]));
        for n in items {
            if lines.len() >= budget {
                break 'outer;
            }
            lines.push(Line::from(vec![
                Span::styled(format!("  {bullet} "), model.theme.muted_style()),
                Span::styled(n.title.clone(), model.theme.base_style()),
                Span::styled(
                    format!("  {}", reason_label(&n.reason)),
                    model.theme.muted_style(),
                ),
            ]));
        }
    }
    lines
}

const BARS: [&str; 8] = ["▁", "▂", "▃", "▄", "▅", "▆", "▇", "█"];
const ASCII_BARS: [&str; 4] = ["_", ".", "-", "="];

/// Text sparkline of `values` (flat series render as the lowest bar).
fn sparkline(values: &[u64], ascii: bool) -> String {
    let (Some(min), Some(max)) = (values.iter().min(), values.iter().max()) else {
        return String::new();
    };
    let bars: &[&str] = if ascii { &ASCII_BARS } else { &BARS };
    let span = max - min;
    values
        .iter()
        .map(|v| {
            let idx = ((v - min) * (bars.len() as u64 - 1))
                .checked_div(span)
                .map_or(0, |q| usize::try_from(q).unwrap_or(0));
            bars[idx.min(bars.len() - 1)]
        })
        .collect()
}

fn delta(now: u64, then: u64) -> String {
    match now.cmp(&then) {
        std::cmp::Ordering::Greater => format!("+{}", now - then),
        std::cmp::Ordering::Less => format!("-{}", then - now),
        std::cmp::Ordering::Equal => "+0".to_owned(),
    }
}

/// Samples per repo (oldest first).
fn pulse_by_repo(model: &Model) -> BTreeMap<&str, Vec<&PulseSample>> {
    let mut by: BTreeMap<&str, Vec<&PulseSample>> = BTreeMap::new();
    for s in &model.home.runtime.github.pulse {
        by.entry(s.repo.as_str()).or_default().push(s);
    }
    for v in by.values_mut() {
        v.sort_by_key(|s| s.day);
    }
    by
}

fn pulse_lines(model: &Model, width: u16, height: u16) -> Vec<Line<'static>> {
    let by = pulse_by_repo(model);
    if by.is_empty() {
        return empty_state(model, "repo samples");
    }
    let star = if ascii(model) { "*" } else { "★" };
    let mut lines = Vec::new();
    let two_line = width < 60;
    // Every metric and its delta padded to the widest value across the repos, so the `issues`
    // and `PRs` columns line up row to row.
    let cells: Vec<[String; 6]> = by
        .values()
        .filter_map(|samples| Some((samples.first()?, samples.last()?)))
        .map(|(first, last)| {
            [
                last.stars.to_string(),
                format!("({})", delta(last.stars, first.stars)),
                last.open_issues.to_string(),
                format!("({})", delta(last.open_issues, first.open_issues)),
                last.open_prs.to_string(),
                format!("({})", delta(last.open_prs, first.open_prs)),
            ]
        })
        .collect();
    let widths: [usize; 6] =
        std::array::from_fn(|i| cells.iter().map(|c| c[i].len()).max().unwrap_or(0));
    for ((repo, samples), cell) in by.iter().filter(|(_, s)| !s.is_empty()).zip(&cells) {
        let stars: Vec<u64> = samples.iter().map(|s| s.stars).collect();
        let [w_stars, w_dstars, w_issues, w_dissues, w_prs, w_dprs] = widths;
        let stats = vec![
            Span::styled(
                format!("{star} {:>w_stars$}", cell[0]),
                model.theme.warn_style(),
            ),
            Span::styled(
                format!(" {:<w_dstars$}", cell[1]),
                model.theme.muted_style(),
            ),
            Span::styled(
                format!("  issues {:>w_issues$}", cell[2]),
                model.theme.base_style(),
            ),
            Span::styled(
                format!(" {:<w_dissues$}", cell[3]),
                model.theme.muted_style(),
            ),
            Span::styled(
                format!("  PRs {:>w_prs$}", cell[4]),
                model.theme.base_style(),
            ),
            Span::styled(format!(" {:<w_dprs$}", cell[5]), model.theme.muted_style()),
        ];
        let spark = Span::styled(
            format!("  {}", sparkline(&stars, ascii(model))),
            model.theme.accent_style(),
        );
        if two_line {
            lines.push(Line::from(vec![
                Span::styled((*repo).to_owned(), model.theme.info_style()),
                spark,
            ]));
            let mut indented = vec![Span::raw("  ")];
            indented.extend(stats);
            lines.push(Line::from(indented));
        } else {
            let mut spans = vec![Span::styled(
                format!("{repo:<22} "),
                model.theme.info_style(),
            )];
            spans.extend(stats);
            spans.push(spark);
            lines.push(Line::from(spans));
        }
        if lines.len() >= usize::from(height) {
            break;
        }
    }
    let days = by.values().map(Vec::len).max().unwrap_or(0);
    if lines.len() < usize::from(height) {
        lines.push(Line::from(Span::styled(
            format!("deltas over the last {}", count(days, "day", "days")),
            model.theme.muted_style(),
        )));
    }
    lines
}

/// Widget body lines for `w` sized to `width` × `height`.
#[must_use]
pub fn lines(model: &Model, w: &WidgetConfig, width: u16, height: u16) -> Vec<Line<'static>> {
    match w.kind.as_str() {
        "github_inbox" => inbox_lines(model, width, height),
        "github_notifications" => notification_lines(model, height),
        "repo_pulse" => pulse_lines(model, width, height),
        _ => Vec::new(),
    }
}

/// One-line summary for collapsed tiles.
#[must_use]
pub fn summary(model: &Model, w: &WidgetConfig) -> String {
    match w.kind.as_str() {
        "github_inbox" => {
            let rows = inbox_rows(model);
            if rows.is_empty() {
                "nothing waiting".to_owned()
            } else {
                inbox_counts(&rows, false).join(sep(model))
            }
        }
        "github_notifications" => {
            let n = model.home.runtime.github.notifications.len();
            if n == 0 {
                "no unread".to_owned()
            } else {
                count(n, "unread", "unread")
            }
        }
        "repo_pulse" => pulse_by_repo(model)
            .iter()
            .next()
            .and_then(|(repo, s)| {
                let (first, last) = (s.first()?, s.last()?);
                Some(format!(
                    "{repo} {} {} ({})",
                    if ascii(model) { "*" } else { "★" },
                    last.stars,
                    delta(last.stars, first.stars)
                ))
            })
            .unwrap_or_else(|| "no samples yet".to_owned()),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sparkline_scales_and_handles_flat_series() {
        assert_eq!(sparkline(&[1, 1, 1], false), "▁▁▁");
        assert_eq!(sparkline(&[0, 7], false), "▁█");
        assert_eq!(sparkline(&[10, 13, 16], true), "_.=");
        assert_eq!(sparkline(&[], false), "");
        assert_eq!(delta(5, 3), "+2");
        assert_eq!(delta(3, 5), "-2");
        assert_eq!(delta(3, 3), "+0");
    }

    #[test]
    fn failing_ci_on_my_pr_wins_over_assigned() {
        let it = |assigned, authored, review_requested, ci| GithubItem {
            account_id: "work".into(),
            node_id: "PR_7".into(),
            repo: "acme/web".into(),
            number: 7,
            kind: GithubItemKind::PullRequest,
            title: "PR 7".into(),
            url: None,
            state: "open".into(),
            assigned,
            authored,
            review_requested,
            mentioned: false,
            ci,
            updated_at: None,
        };
        let fail = Some(CiState::Failure);
        assert_eq!(why(&it(true, true, false, fail)), Some(Why::FailingCi));
        assert_eq!(
            why(&it(true, true, false, Some(CiState::Success))),
            Some(Why::Assigned)
        );
        assert_eq!(why(&it(true, false, false, fail)), Some(Why::Assigned));
        assert_eq!(why(&it(false, false, true, fail)), Some(Why::Review));
    }
}
