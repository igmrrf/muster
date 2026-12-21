//! Pure data mapping for the local Productivity widgets (SPEC §7.2): every function reads only
//! the in-memory store snapshot / config already held by [`Model`] — no I/O, no network.

use jiff::Timestamp;
use jiff::civil::{Date, Weekday};
use muster_core::config::WidgetConfig;
use muster_core::query::{BUILTIN_SMART_LISTS, SortKey, parse_query};
use muster_core::timeblock::{local_date, local_minute_of_day};
use muster_core::{Capacity, Task, TaskStatus, WorkspaceId};

use crate::calendar_state::{BlockRef, add_days, week_start};
use crate::model::Model;

/// One agenda row (event or time-blocked task).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgendaItem {
    pub date: Date,
    /// `HH:MM` start, or `all day`.
    pub time: String,
    pub title: String,
    pub is_event: bool,
    /// Currently in progress.
    pub now: bool,
    pub done: bool,
}

/// Agenda widget data: rows + countdown to the next upcoming item today.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AgendaData {
    pub items: Vec<AgendaItem>,
    /// `(title, minutes until start)` for the next item that has not started yet.
    pub next: Option<(String, i64)>,
}

/// Daily Brief (deterministic template mode).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BriefData {
    pub greeting: &'static str,
    pub date_label: String,
    pub meetings: usize,
    pub next_meeting: Option<(String, String)>,
    pub top3: Vec<String>,
    pub overdue: usize,
    pub due_today: usize,
    /// Tasks captured from feeds (`provider = "feed"`) in the last 24h; synced
    /// GitHub/Jira/Linear issues are not captures and are not counted.
    pub from_feeds: usize,
    pub wins_yesterday: usize,
}

/// Inbox widget data.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct InboxData {
    pub count: usize,
    pub latest: Vec<String>,
}

/// Focus widget data.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FocusData {
    /// `(kind label, remaining secs, paused, task title)` when a session is active.
    pub session: Option<(String, i64, bool, String)>,
    pub today_min: i64,
    /// Task that `enter` would start a session on (top of Next up).
    pub suggested: Option<String>,
}

/// Capacity widget data.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CapacityData {
    pub today: Capacity,
    pub week_planned_min: i64,
    pub week_available_min: i64,
    /// Remaining planned minutes at the start of each day Mon..Sun (burndown series).
    pub burndown: Vec<u64>,
    /// Index of today in `burndown` (0 = Monday).
    pub today_index: usize,
}

/// Stats widget data.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StatsData {
    pub completed_week: usize,
    pub completed_today: usize,
    pub streak_days: usize,
    /// `(workspace name, minutes)` this week, highest first.
    pub per_workspace: Vec<(String, i64)>,
}

/// One countdown row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CountdownItem {
    pub name: String,
    /// Days until the date (negative = past); `None` = unparsable date.
    pub days: Option<i64>,
    pub raw: String,
}

fn local_hm(ts: Timestamp, model: &Model) -> String {
    let m = local_minute_of_day(ts, &model.calendar.tz);
    format!("{:02}:{:02}", m / 60, m % 60)
}

fn in_context(model: &Model, ws: WorkspaceId) -> bool {
    model.active_context.matches(ws, &model.workspaces)
}

/// Live (non-deleted, non-deferred) tasks in the active context.
fn live_tasks(model: &Model) -> impl Iterator<Item = &Task> {
    let now = model.now_timestamp();
    model.tasks.iter().filter(move |t| {
        !t.is_deleted() && !t.is_deferred_at(now) && in_context(model, t.workspace_id)
    })
}

/// Agenda rows for `days` days starting today, plus the next-item countdown.
#[must_use]
pub fn agenda(model: &Model, days: u16) -> AgendaData {
    let today = model.cal_today();
    let now = model.now_timestamp();
    let mut out = AgendaData::default();
    for offset in 0..i64::from(days.clamp(1, 14)) {
        let date = add_days(today, offset);
        let (blocks, all_day) = model.blocks_for_day(date);
        for a in all_day.iter().filter(|a| !a.dimmed) {
            out.items.push(AgendaItem {
                date,
                time: ALL_DAY.to_owned(),
                title: a.title.clone(),
                is_event: true,
                now: false,
                done: false,
            });
        }
        let mut timed: Vec<_> = blocks.into_iter().filter(|b| !b.dimmed).collect();
        timed.sort_by_key(|b| b.interval.start);
        for b in timed {
            let running = b.interval.start <= now && now < b.interval.end;
            out.items.push(AgendaItem {
                date,
                time: local_hm(b.interval.start, model),
                title: b.title.clone(),
                is_event: matches!(b.block_ref, BlockRef::Event(_)),
                now: running,
                done: b.status == Some(TaskStatus::Done),
            });
            if out.next.is_none() && b.interval.start > now && date == today {
                let mins = (b.interval.start.as_second() - now.as_second()) / 60;
                out.next = Some((b.title.clone(), mins));
            }
        }
    }
    out
}

/// [`AgendaItem::time`] of an all-day item.
const ALL_DAY: &str = "all day";

/// Deterministic Daily Brief (template mode, SPEC §7.2 / §10.1 fallback).
#[must_use]
pub fn brief(model: &Model) -> BriefData {
    let now = model.now_timestamp();
    let tz = &model.calendar.tz;
    let today = model.cal_today();
    let yesterday = add_days(today, -1);
    let minute = local_minute_of_day(now, tz);
    let greeting = match minute / 60 {
        0..=4 => "Good night",
        5..=11 => "Good morning",
        12..=17 => "Good afternoon",
        _ => "Good evening",
    };
    let agenda = agenda(model, 1);
    // Meetings are timed events: all-day items (holidays, trips) are not counted.
    let events: Vec<&AgendaItem> = agenda
        .items
        .iter()
        .filter(|i| i.is_event && i.time != ALL_DAY)
        .collect();
    let next_meeting = agenda
        .items
        .iter()
        .find(|i| {
            i.is_event && i.time != ALL_DAY && !i.now && {
                agenda.next.as_ref().is_some_and(|(t, _)| *t == i.title)
            }
        })
        .map(|i| (i.time.clone(), i.title.clone()));

    let mut open: Vec<&Task> = live_tasks(model)
        .filter(|t| t.status.is_open() && t.status != TaskStatus::Inbox)
        .filter(|t| !matches!(t.status, TaskStatus::Waiting | TaskStatus::Someday))
        .collect();
    open.sort_by(|a, b| {
        b.urgency
            .total_cmp(&a.urgency)
            .then_with(|| a.display_id.cmp(&b.display_id))
    });
    let top3 = open
        .iter()
        .take(3)
        .map(|t| model.display_text(&t.title))
        .collect();
    let overdue = live_tasks(model)
        .filter(|t| t.status.is_open() && t.is_overdue_at(now, today, tz))
        .count();
    let due_today = live_tasks(model)
        .filter(|t| t.status.is_open() && t.due_at.is_some_and(|d| local_date(d, tz) == today))
        .count();
    let day_ago = now.as_second() - 86_400;
    let from_feeds = live_tasks(model)
        .filter(|t| {
            t.external_ref
                .as_ref()
                .is_some_and(|r| r.provider == "feed")
                && t.created_at.as_second() >= day_ago
        })
        .count();
    let wins_yesterday = live_tasks(model)
        .filter(|t| {
            t.status == TaskStatus::Done
                && t.completed_at
                    .is_some_and(|c| local_date(c, tz) == yesterday)
        })
        .count();
    BriefData {
        greeting,
        date_label: today.strftime("%A %-d %B").to_string(),
        meetings: events.len(),
        next_meeting,
        top3,
        overdue,
        due_today,
        from_feeds,
        wins_yesterday,
    }
}

/// Resolve the `tasks` widget view (saved view by name, else built-in smart list, else Next up).
/// Returns `(display name, saved view id if stored, query text, sort)`.
#[must_use]
pub fn resolve_view(
    model: &Model,
    name: Option<&str>,
) -> (String, Option<muster_core::SavedViewId>, String, SortKey) {
    let wanted = name.unwrap_or("Next up");
    if let Some(v) = model
        .views
        .saved_views
        .iter()
        .find(|v| v.name.eq_ignore_ascii_case(wanted))
    {
        return (
            v.name.clone(),
            Some(v.id),
            v.query.clone(),
            SortKey::from_stored(v.sort_by.as_deref()),
        );
    }
    let def = BUILTIN_SMART_LISTS
        .iter()
        .find(|d| d.name.eq_ignore_ascii_case(wanted))
        .unwrap_or(&BUILTIN_SMART_LISTS[0]);
    let display = if def.name.eq_ignore_ascii_case(wanted) {
        def.name.to_owned()
    } else {
        format!("{wanted} (unknown view: showing Next up)")
    };
    (display, None, def.query.to_owned(), def.sort)
}

/// Tasks for the `tasks` widget: the view's query over live tasks in context, view-sorted.
#[must_use]
pub fn view_tasks<'a>(model: &'a Model, query: &str, sort: SortKey) -> Vec<&'a Task> {
    let mut out: Vec<&Task> = live_tasks(model).collect();
    if let Ok(q) = parse_query(query)
        && !q.is_empty()
    {
        let ctx = model.eval_context();
        out.retain(|t| q.matches(t, &ctx));
    }
    crate::task_views::sort_tasks(&mut out, sort);
    out
}

/// Inbox widget: untriaged count + latest captures.
#[must_use]
pub fn inbox(model: &Model) -> InboxData {
    let mut items: Vec<&Task> = live_tasks(model)
        .filter(|t| t.status == TaskStatus::Inbox)
        .collect();
    items.sort_by(|a, b| {
        b.created_at
            .cmp(&a.created_at)
            .then_with(|| b.display_id.cmp(&a.display_id))
    });
    InboxData {
        count: items.len(),
        latest: items
            .iter()
            .take(5)
            .map(|t| model.display_text(&t.title))
            .collect(),
    }
}

/// Top task of "Next up" (the `focus` widget's `enter` target).
#[must_use]
pub fn next_up_task(model: &Model) -> Option<&Task> {
    let def = &BUILTIN_SMART_LISTS[0];
    view_tasks(model, def.query, def.sort).into_iter().next()
}

/// Focus widget: active session + today's focus total.
#[must_use]
pub fn focus(model: &Model) -> FocusData {
    let now = model.now_timestamp();
    let session = model.time.focus_session.as_ref().map(|s| {
        let title = model
            .task_by_id(s.task_id)
            .map(|t| model.display_text(&t.title))
            .unwrap_or_else(|| "Focus".to_owned());
        (
            s.kind.label().to_owned(),
            s.remaining_secs(now),
            s.is_paused(),
            title,
        )
    });
    FocusData {
        session,
        today_min: model.capacity_for_day(model.cal_today()).focus_min,
        suggested: next_up_task(model).map(|t| model.display_text(&t.title)),
    }
}

/// Capacity widget: today's planned vs available + this week's burndown.
#[must_use]
pub fn capacity(model: &Model) -> CapacityData {
    let today = model.cal_today();
    let monday = week_start(today);
    let days: Vec<(Date, Capacity)> = (0..7)
        .map(|i| {
            let d = add_days(monday, i);
            (d, model.capacity_for_day(d))
        })
        .collect();
    let week_planned_min: i64 = days.iter().map(|(_, c)| c.planned_min).sum();
    let week_available_min: i64 = days.iter().map(|(_, c)| c.available_min).sum();
    // Remaining planned work at the start of each day (classic burndown from the week total).
    let mut remaining = week_planned_min;
    let burndown = days
        .iter()
        .map(|(_, c)| {
            let start = u64::try_from(remaining.max(0)).unwrap_or(0);
            remaining -= c.planned_min;
            start
        })
        .collect();
    let today_index = usize::try_from(today.weekday().to_monday_zero_offset()).unwrap_or(0);
    CapacityData {
        today: model.capacity_for_day(today),
        week_planned_min,
        week_available_min,
        burndown,
        today_index,
    }
}

/// Stats widget: completions this week, streak, time per workspace this week.
#[must_use]
pub fn stats(model: &Model) -> StatsData {
    let tz = &model.calendar.tz;
    let today = model.cal_today();
    let monday = week_start(today);
    let now = model.now_timestamp();
    let done_dates: Vec<Date> = live_tasks(model)
        .filter(|t| t.status == TaskStatus::Done)
        .filter_map(|t| t.completed_at.map(|c| local_date(c, tz)))
        .collect();
    let completed_week = done_dates
        .iter()
        .filter(|d| **d >= monday && **d <= today)
        .count();
    let completed_today = done_dates.iter().filter(|d| **d == today).count();
    let has = |d: Date| done_dates.contains(&d);
    // Streak counts back from today (or yesterday if nothing is done yet today).
    let mut day = if has(today) {
        today
    } else {
        add_days(today, -1)
    };
    let mut streak_days = 0;
    while has(day) && streak_days < 3650 {
        streak_days += 1;
        day = add_days(day, -1);
    }

    let week_from = tz
        .to_ambiguous_zoned_datetime(monday.to_datetime(jiff::civil::Time::midnight()))
        .compatible()
        .map_or(Timestamp::UNIX_EPOCH, |z| z.timestamp());
    let week_to = tz
        .to_ambiguous_zoned_datetime(add_days(monday, 7).to_datetime(jiff::civil::Time::midnight()))
        .compatible()
        .map_or(Timestamp::MAX, |z| z.timestamp());

    let mut per_ws_secs: std::collections::BTreeMap<WorkspaceId, i64> = Default::default();
    for te in &model.calendar.data.time_entries {
        let Some(task) = model.task_by_id(te.task_id) else {
            continue;
        };
        if !in_context(model, task.workspace_id) {
            continue;
        }
        let end = te.end.unwrap_or(now).max(te.start);
        let clipped_start = te.start.max(week_from);
        let clipped_end = end.min(week_to);
        let secs = (clipped_end.as_second() - clipped_start.as_second()).max(0);
        if secs > 0 {
            *per_ws_secs.entry(task.workspace_id).or_default() += secs;
        }
    }
    let mut per_workspace: Vec<(String, i64)> = per_ws_secs
        .into_iter()
        .filter(|(_, secs)| *secs > 0)
        .map(|(id, secs)| (model.display_text(&model.workspace_name(id)), secs / 60))
        .collect();
    per_workspace.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    StatsData {
        completed_week,
        completed_today,
        streak_days,
        per_workspace,
    }
}

/// Countdown rows from the widget's `dates` table, soonest first (past dates last).
#[must_use]
pub fn countdown(model: &Model, widget: &WidgetConfig) -> Vec<CountdownItem> {
    let today = model.cal_today();
    let mut items: Vec<CountdownItem> = widget
        .dates
        .iter()
        .map(|(name, raw)| {
            let days = raw
                .trim()
                .parse::<Date>()
                .ok()
                .and_then(|d| today.until(d).ok())
                .map(|span| i64::from(span.get_days()));
            CountdownItem {
                name: name.clone(),
                days,
                raw: raw.clone(),
            }
        })
        .collect();
    items.sort_by_key(|i| match i.days {
        Some(d) if d >= 0 => (0, d),
        Some(d) => (1, -d),
        None => (2, 0),
    });
    items
}

/// `(label, HH:MM)` world clocks; unknown zones render `--:--`.
#[must_use]
pub fn world_clocks(model: &Model, zones: &[String]) -> Vec<(String, String)> {
    let now = model.now_timestamp();
    zones
        .iter()
        .map(|z| {
            let label = z.rsplit('/').next().unwrap_or(z).replace('_', " ");
            let time = jiff::tz::TimeZone::get(z).map_or_else(
                |_| "--:--".to_owned(),
                |tz| now.to_zoned_datetime(tz).strftime("%H:%M").to_string(),
            );
            (label, time)
        })
        .collect()
}

/// Local `(HH:MM, weekday + date)` for the big clock.
#[must_use]
pub fn local_clock(model: &Model) -> (String, String) {
    let z = model
        .now_timestamp()
        .to_zoned_datetime(model.calendar.tz.clone());
    (
        z.strftime("%H:%M").to_string(),
        z.strftime("%a %-d %b").to_string(),
    )
}

/// Muster key tips rotated daily by the `tip` widget.
pub const TIPS: [&str; 12] = [
    "Press `a` anywhere to quick-add: `Ship docs @work +v1 tomorrow !3`.",
    "`gv` opens saved views and smart lists such as Next up and Overdue.",
    "`T` on the Inbox starts one-at-a-time triage: t todo, n next, s someday.",
    "`f` starts a Pomodoro focus session on the selected task.",
    "`[` / `]` (or H / L) switch Home pages; `e` edits the layout.",
    "`ctrl-k` opens the command palette; type /words to search everything.",
    "`w` cycles the Tasks layout: List, Board, Tree.",
    "`@` switches context to one workspace (and its children).",
    "`u` undoes any change; `ctrl-r` redoes it.",
    "`ctrl-s` scrambles titles for screen sharing.",
    "`S` on Today schedules the selected task at the next free slot.",
    "`,` opens Settings: presets, themes, workspaces, layout presets.",
];

/// Day-of-year index used to rotate tips / quotes deterministically.
#[must_use]
pub fn day_index(model: &Model) -> usize {
    usize::try_from(model.cal_today().day_of_year()).unwrap_or(0)
}

/// Pick today's quote from a quotes file (blank-line or line separated).
#[must_use]
pub fn pick_quote(text: &str, day: usize) -> Option<String> {
    let blocks: Vec<String> = if text.contains("\n\n") {
        text.split("\n\n")
            .map(|b| b.trim().to_owned())
            .filter(|b| !b.is_empty())
            .collect()
    } else {
        text.lines()
            .map(|l| l.trim().to_owned())
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .collect()
    };
    if blocks.is_empty() {
        return None;
    }
    Some(blocks[day % blocks.len()].clone())
}

/// Whether `date` is a weekend day (used to dim burndown bars).
#[must_use]
pub fn is_weekend(date: Date) -> bool {
    matches!(date.weekday(), Weekday::Saturday | Weekday::Sunday)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_rotate_by_day() {
        let text = "One\nTwo\n# comment\nThree\n";
        assert_eq!(pick_quote(text, 0).as_deref(), Some("One"));
        assert_eq!(pick_quote(text, 4).as_deref(), Some("Two"));
        let para = "First line\nstill first\n\nSecond";
        assert_eq!(pick_quote(para, 1).as_deref(), Some("Second"));
        assert_eq!(pick_quote("  \n", 3), None);
    }

    #[test]
    fn b25_stats_aggregates_seconds_consistently_and_shows_sub_minute_entries() {
        use crate::theme::ColorCapability;
        use jiff::Timestamp;
        use muster_core::{
            DisplayId, MusterConfig, Task, TaskId, TimeEntry, TimeEntryId, TimeEntrySource,
            Workspace, WorkspaceKind,
        };
        use std::time::Instant;

        let mut model = Model::new(
            MusterConfig::default(),
            None,
            ColorCapability::TrueColor,
            Instant::now(),
        );
        let workspace = Workspace::new(
            "Personal",
            "personal",
            WorkspaceKind::Personal,
            None,
            Timestamp::UNIX_EPOCH,
        )
        .unwrap();
        let ws = workspace.id;
        model.workspaces.push(workspace);
        let tid = TaskId::new();
        let mut task = Task::new(
            DisplayId::new(1).unwrap(),
            "Timed",
            ws,
            Timestamp::UNIX_EPOCH,
        )
        .unwrap();
        task.id = tid;
        model.tasks.push(task);

        let today = model.cal_today();
        let start = model
            .calendar
            .tz
            .to_ambiguous_zoned_datetime(today.to_datetime(jiff::civil::time(9, 0, 0, 0)))
            .compatible()
            .unwrap()
            .timestamp();

        // Single 45s entry: Stats must NOT say "No time tracked" (per_workspace non-empty).
        model.calendar.data.time_entries = vec![TimeEntry {
            id: TimeEntryId::new(),
            task_id: tid,
            start,
            end: Some(Timestamp::from_second(start.as_second() + 45).unwrap()),
            source: TimeEntrySource::Manual,
            note: None,
        }];
        let s1 = stats(&model);
        assert_eq!(s1.per_workspace.len(), 1, "45s entry must appear in stats");

        // 25m40s + 20m30s = 46m10s -> 46m (same as Weekly report, not 25+20 = 45m).
        model.calendar.data.time_entries = vec![
            TimeEntry {
                id: TimeEntryId::new(),
                task_id: tid,
                start,
                end: Some(Timestamp::from_second(start.as_second() + 25 * 60 + 40).unwrap()),
                source: TimeEntrySource::Manual,
                note: None,
            },
            TimeEntry {
                id: TimeEntryId::new(),
                task_id: tid,
                start: Timestamp::from_second(start.as_second() + 3600).unwrap(),
                end: Some(Timestamp::from_second(start.as_second() + 3600 + 20 * 60 + 30).unwrap()),
                source: TimeEntrySource::Manual,
                note: None,
            },
        ];
        let s2 = stats(&model);
        assert_eq!(s2.per_workspace[0].1, 46);
        assert_eq!(model.capacity_for_day(today).focus_min, 46);
    }
}
