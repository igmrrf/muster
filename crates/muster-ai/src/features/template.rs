//! Deterministic template output for every summary kind (SPEC §10.1 fallback, §14
//! `--no-ai`). Built from local data only, for the workspaces of the active context; nothing
//! here is sent anywhere or cached.

use std::collections::{BTreeMap, HashSet};

use muster_core::{Task, WorkspaceId};

use super::summary::{SummaryData, SummaryKind, section_titles, sections};

/// A rendered template.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TemplateOutput {
    pub heading: String,
    /// `(title, items)` in display order.
    pub sections: Vec<(String, Vec<String>)>,
    /// Tracked seconds in the activity window (context workspaces).
    pub tracked_secs: i64,
    /// Plain-text rendering (what `--copy` / `y` copies).
    pub text: String,
}

/// `#12 Title`.
#[must_use]
pub fn task_label(t: &Task) -> String {
    format!("#{} {}", t.display_id.get(), t.title)
}

/// `1h05m` / `45m`.
#[must_use]
pub fn format_secs(secs: i64) -> String {
    let mins = secs.max(0) / 60;
    if mins >= 60 {
        format!("{}h{:02}m", mins / 60, mins % 60)
    } else {
        format!("{mins}m")
    }
}

const DIGEST_TOP: usize = 5;

fn names(list: &[&Task]) -> Vec<String> {
    list.iter().map(|t| task_label(t)).collect()
}

/// Render the template for `data` (active-context workspaces only).
#[must_use]
pub fn render(data: &SummaryData) -> TemplateOutput {
    let ctx = data.context_ids();
    let tracked_secs: i64 = data
        .tracked
        .iter()
        .filter(|(ws, _)| ctx.contains(ws))
        .map(|(_, s)| *s)
        .sum();
    let today = data.period.today;
    let (heading, secs) = match data.kind {
        SummaryKind::Brief => (
            format!("Daily Brief - {}", today.strftime("%A %-d %B")),
            brief_sections(data, &ctx),
        ),
        SummaryKind::Daily => (
            format!("Daily summary - {today}"),
            plain_sections(data, &ctx),
        ),
        SummaryKind::Standup => (format!("Standup - {today}"), plain_sections(data, &ctx)),
        SummaryKind::Weekly => (
            format!(
                "Weekly summary - week of {}",
                data.period.from.to_zoned_datetime(data.tz.clone()).date()
            ),
            weekly_sections(data, &ctx),
        ),
        SummaryKind::Digest => (format!("Feed digest - {today}"), digest_sections(data)),
    };
    let mut text = vec![heading.clone()];
    for (title, items) in &secs {
        text.push(String::new());
        text.push(format!("{title}:"));
        if items.is_empty() {
            text.push("  - (none)".to_owned());
        } else {
            text.extend(items.iter().map(|i| format!("  - {i}")));
        }
    }
    if data.kind != SummaryKind::Digest && data.kind != SummaryKind::Brief {
        text.push(String::new());
        text.push(format!("Time tracked: {}", format_secs(tracked_secs)));
    }
    TemplateOutput {
        heading,
        sections: secs,
        tracked_secs,
        text: text.join("\n"),
    }
}

fn plain_sections(data: &SummaryData, ctx: &HashSet<WorkspaceId>) -> Vec<(String, Vec<String>)> {
    section_titles(data.kind)
        .iter()
        .zip(sections(data, ctx))
        .map(|((_, title), (_, list))| ((*title).to_owned(), names(&list)))
        .collect()
}

fn brief_sections(data: &SummaryData, ctx: &HashSet<WorkspaceId>) -> Vec<(String, Vec<String>)> {
    let mut events: Vec<_> = data
        .events
        .iter()
        .filter(|e| ctx.contains(&e.workspace_id))
        .collect();
    events.sort_by_key(|e| e.start);
    let meetings = events
        .iter()
        .map(|e| {
            if e.all_day {
                format!("all day {}", e.title)
            } else {
                format!(
                    "{} {}",
                    e.start.to_zoned_datetime(data.tz.clone()).strftime("%H:%M"),
                    e.title
                )
            }
        })
        .collect();
    let mut out = vec![("Meetings".to_owned(), meetings)];
    for ((key, title), (_, mut list)) in section_titles(data.kind).iter().zip(sections(data, ctx)) {
        if *key == "top" {
            list.truncate(3);
        }
        out.push(((*title).to_owned(), names(&list)));
    }
    out
}

fn weekly_sections(data: &SummaryData, ctx: &HashSet<WorkspaceId>) -> Vec<(String, Vec<String>)> {
    let secs = sections(data, ctx);
    let completed = &secs[0].1;
    let mut by_ws: BTreeMap<String, (usize, i64)> = BTreeMap::new();
    for t in completed {
        by_ws.entry(data.slug(t.workspace_id)).or_default().0 += 1;
    }
    for (ws, s) in data.tracked.iter().filter(|(ws, _)| ctx.contains(ws)) {
        by_ws.entry(data.slug(*ws)).or_default().1 += s;
    }
    let ws_lines = by_ws
        .into_iter()
        .map(|(ws, (n, s))| format!("@{ws}: {n} done, {} tracked", format_secs(s)))
        .collect();
    let titles = section_titles(SummaryKind::Weekly);
    vec![
        (titles[0].1.to_owned(), names(&secs[0].1)),
        (titles[1].1.to_owned(), names(&secs[1].1)),
        ("By workspace".to_owned(), ws_lines),
        (titles[2].1.to_owned(), names(&secs[2].1)),
    ]
}

fn digest_sections(data: &SummaryData) -> Vec<(String, Vec<String>)> {
    // Interest matches first (feed order otherwise), top 5, clustered by first interest or
    // source.
    let mut items: Vec<_> = data.feed_items.iter().enumerate().collect();
    items.sort_by_key(|(i, it)| (it.interests.is_empty(), *i));
    let mut clusters: Vec<(String, Vec<String>)> = Vec::new();
    for (_, it) in items.into_iter().take(DIGEST_TOP) {
        let topic = it
            .interests
            .first()
            .map_or_else(|| it.source.clone(), Clone::clone);
        let line = format!("{} ({})", it.title, it.source);
        match clusters.iter_mut().find(|(t, _)| *t == topic) {
            Some((_, v)) => v.push(line),
            None => clusters.push((topic, vec![line])),
        }
    }
    if clusters.is_empty() {
        clusters.push(("New items".to_owned(), Vec::new()));
    }
    clusters
}
