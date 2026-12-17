//! `mr summary --no-ai`: deterministic template summaries from local data (SPEC §10.1 template
//! fallback, §14). No AI provider and no network are involved.

use std::io::Write as _;
use std::process::{Command, Stdio};

use jiff::ToSpan;
use muster_core::{Task, TaskStatus};
use muster_store::{Store, TaskFilter, TasksRepo, time_report};
use serde_json::json;

use crate::error::CliError;
use crate::output::{Clock, Output, format_secs};
use crate::tasks::lookups;

/// Summary period.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Period {
    Daily,
    Weekly,
    Standup,
}

impl Period {
    const fn name(self) -> &'static str {
        match self {
            Self::Daily => "daily",
            Self::Weekly => "weekly",
            Self::Standup => "standup",
        }
    }
}

struct Section {
    title: &'static str,
    items: Vec<String>,
}

fn label(t: &Task) -> String {
    format!("#{} {}", t.display_id.get(), t.title)
}

/// Build the summary text + JSON.
pub fn summary(store: &Store, period: Period) -> Result<Output, CliError> {
    let clock = Clock::system();
    let tasks = TasksRepo::list(store.connection(), &TaskFilter::default())?;
    let lk = lookups(store)?;
    let today_start = clock.start_of(clock.today);
    let (from, to) = match period {
        Period::Daily => (today_start, clock.now),
        Period::Weekly => {
            let offset = i64::from(clock.today.weekday().to_monday_zero_offset());
            let monday = clock
                .today
                .checked_sub(offset.days())
                .unwrap_or(clock.today);
            (clock.start_of(monday), clock.now)
        }
        Period::Standup => {
            let yesterday = clock.today.yesterday().unwrap_or(clock.today);
            (clock.start_of(yesterday), today_start)
        }
    };
    let completed: Vec<&Task> = tasks
        .iter()
        .filter(|t| {
            t.status == TaskStatus::Done
                && t.completed_at
                    .is_some_and(|c| c >= from && c <= to.max(from))
        })
        .collect();
    let in_progress: Vec<&Task> = tasks
        .iter()
        .filter(|t| t.status == TaskStatus::InProgress)
        .collect();
    let due_today: Vec<&Task> = tasks
        .iter()
        .filter(|t| {
            t.status.is_open()
                && (t.is_overdue_at(clock.now, clock.today, &clock.tz)
                    || t.due_at.is_some_and(|d| clock.date_of(d) == clock.today)
                    || t.scheduled_for == Some(clock.today))
        })
        .collect();
    let open = muster_core::open_task_ids(&tasks);
    let blockers: Vec<&Task> = tasks
        .iter()
        .filter(|t| {
            t.status.is_open()
                && (t.status == TaskStatus::Waiting || muster_core::is_blocked(t, &open))
        })
        .collect();
    let report = time_report(store.connection(), from, to.max(from), clock.now)?;

    let names = |v: &[&Task]| v.iter().map(|t| label(t)).collect::<Vec<_>>();
    let sections = match period {
        Period::Daily => vec![
            Section {
                title: "Done today",
                items: names(&completed),
            },
            Section {
                title: "In progress",
                items: names(&in_progress),
            },
            Section {
                title: "Due / scheduled today",
                items: names(&due_today),
            },
        ],
        Period::Weekly => {
            let mut by_ws: std::collections::BTreeMap<String, usize> =
                std::collections::BTreeMap::new();
            for t in &completed {
                let slug = lk
                    .workspaces
                    .get(&t.workspace_id)
                    .map_or_else(|| "?".to_owned(), |w| w.slug.clone());
                *by_ws.entry(slug).or_default() += 1;
            }
            vec![
                Section {
                    title: "Completed this week",
                    items: names(&completed),
                },
                Section {
                    title: "By workspace",
                    items: by_ws
                        .into_iter()
                        .map(|(ws, n)| format!("@{ws}: {n} done"))
                        .collect(),
                },
                Section {
                    title: "Still in progress",
                    items: names(&in_progress),
                },
            ]
        }
        Period::Standup => {
            let mut today_items = names(&in_progress);
            for t in &due_today {
                let l = label(t);
                if !today_items.contains(&l) {
                    today_items.push(l);
                }
            }
            vec![
                Section {
                    title: "Yesterday",
                    items: names(&completed),
                },
                Section {
                    title: "Today",
                    items: today_items,
                },
                Section {
                    title: "Blockers",
                    items: names(&blockers),
                },
            ]
        }
    };

    let heading = match period {
        Period::Daily => format!("Daily summary - {}", clock.today),
        Period::Weekly => format!("Weekly summary - week of {}", clock.date_of(from)),
        Period::Standup => format!("Standup - {}", clock.today),
    };
    let mut text = vec![heading.clone()];
    for s in &sections {
        text.push(String::new());
        text.push(format!("{}:", s.title));
        if s.items.is_empty() {
            text.push("  - (none)".to_owned());
        } else {
            text.extend(s.items.iter().map(|i| format!("  - {i}")));
        }
    }
    text.push(String::new());
    text.push(format!("Time tracked: {}", format_secs(report.total_secs)));
    let text = text.join("\n");
    let j = json!({
        "period": period.name(),
        "mode": "template",
        "from": from.to_string(),
        "to": to.max(from).to_string(),
        "heading": heading,
        "sections": sections.iter().map(|s| json!({"title": s.title, "items": s.items})).collect::<Vec<_>>(),
        "tracked_secs": report.total_secs,
        "text": text,
    });
    Ok(Output::new(text, j))
}

/// Copy `text` to the clipboard via `$MUSTER_COPY_COMMAND` (split on whitespace) or `pbcopy`.
pub fn copy_to_clipboard(text: &str) -> Result<String, CliError> {
    let cmdline = std::env::var("MUSTER_COPY_COMMAND")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| "pbcopy".to_owned());
    let mut parts = cmdline.split_whitespace();
    let bin = parts
        .next()
        .ok_or_else(|| CliError::user("empty MUSTER_COPY_COMMAND"))?;
    let mut child = Command::new(bin)
        .args(parts)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .map_err(|e| CliError::user(format!("clipboard command `{bin}` failed: {e}")))?;
    if let Some(stdin) = child.stdin.as_mut() {
        stdin.write_all(text.as_bytes())?;
    }
    let status = child.wait()?;
    if !status.success() {
        return Err(CliError::user(format!(
            "clipboard command `{bin}` exited with {status}"
        )));
    }
    Ok(bin.to_owned())
}
