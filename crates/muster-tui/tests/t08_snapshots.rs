//! Ticket 08 `insta` snapshots (`80x24`, `120x40`, `200x60` x Dark `dusk` / Light on `rail`):
//! `↻ rolled n×` badges in task rows, recurring Detail "Repeat" + next-5 preview with the
//! rollover flag, Quick-add `every:month on last` preview, the "this instance / this and
//! following" scope prompt, and the Detail "Repeat" editor; plus ASCII-mode verification.

use std::collections::HashMap;
use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use jiff::Timestamp;
use jiff::civil::Date;
use muster_core::config::{IconSet, UiPreset};
use muster_core::{
    DisplayId, MusterConfig, Priority, RecurrenceMode, RecurrenceSeries, Task, TaskStatus,
    Workspace, WorkspaceKind,
};
use muster_tui::{
    ColorCapability, DetailState, FocusPane, InlinePromptKind, InlinePromptState, Message, Model,
    Overlay, Screen, SeriesScopeState, StoreSnapshot, view,
};
use ratatui::Terminal;
use ratatui::backend::TestBackend;

fn key(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
}

/// Fixed reference `now`: 2026-12-15T09:12:00Z.
fn ref_ts() -> Timestamp {
    Timestamp::from_second(1_797_325_920).unwrap()
}

fn fixture(theme: &str, icons: IconSet) -> Model {
    let mut cfg = MusterConfig::default();
    cfg.config.ui.preset = UiPreset::Rail;
    cfg.config.ui.theme = theme.to_owned();
    cfg.config.ui.icons = icons;
    cfg.config.ui.animations = false;
    let mut model = Model::new(cfg, None, ColorCapability::TrueColor, Instant::now());
    let now = ref_ts();
    model.reference_now = Some(now);
    model.clock_label = "Tue 15 Dec 09:12".to_owned();
    model.sync_status = "local".to_owned();
    // Rollover already ran today (keeps the fixture free of DB effects).
    model.last_rollover_date = Some(model.today_date());

    let personal =
        Workspace::new("Personal", "personal", WorkspaceKind::Personal, None, now).unwrap();
    let today = model.today_date();

    // Recurring: "Pay rent every:month on last".
    let rent_due = Date::constant(2026, 12, 31);
    let mut series = RecurrenceSeries::new(
        "FREQ=MONTHLY;BYMONTHDAY=-1",
        RecurrenceMode::Fixed,
        rent_due,
    )
    .unwrap();
    series.current_occurrence = Some(rent_due);
    let mut rent = Task::new(DisplayId::new(1).unwrap(), "Pay rent", personal.id, now).unwrap();
    rent.status = TaskStatus::Todo;
    rent.priority = Priority::High;
    rent.series_id = Some(series.id);
    rent.due_at = Some(
        muster_core::local_timestamp(
            rent_due,
            jiff::civil::Time::midnight(),
            &jiff::tz::TimeZone::system(),
        )
        .unwrap(),
    );
    rent.position = 1000.0;

    // Rolled three times -> flagged for Shutdown review.
    let mut report = Task::new(
        DisplayId::new(2).unwrap(),
        "Draft Q1 report",
        personal.id,
        now,
    )
    .unwrap();
    report.status = TaskStatus::Todo;
    report.scheduled_for = Some(today);
    report.rollover_count = 3;
    report.position = 2000.0;

    // Rolled once.
    let mut call = Task::new(
        DisplayId::new(3).unwrap(),
        "Call the bank",
        personal.id,
        now,
    )
    .unwrap();
    call.status = TaskStatus::Next;
    call.scheduled_for = Some(today);
    call.rollover_count = 1;
    call.position = 3000.0;

    let mut series_map = HashMap::new();
    series_map.insert(series.id, series);
    model.apply_snapshot(StoreSnapshot {
        workspaces: vec![personal],
        tasks: vec![rent, report, call],
        recurrence_series: series_map,
        data_version: 1,
        ..StoreSnapshot::default()
    });
    model.screen = Screen::Tasks;
    model
}

fn render_buf(model: &Model, width: u16, height: u16) -> String {
    let backend = TestBackend::new(width, height);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| view::render(frame, model)).unwrap();
    let buf = terminal.backend().buffer();
    muster_tui::snapshot::remember(buf);
    let mut out = String::new();
    for y in 0..height {
        for x in 0..width {
            out.push_str(buf[(x, y)].symbol());
        }
        if y + 1 < height {
            out.push('\n');
        }
    }
    out
}

fn tasks_view(theme: &str, icons: IconSet) -> Model {
    fixture(theme, icons)
}

fn detail_view(theme: &str, icons: IconSet) -> Model {
    let mut m = fixture(theme, icons);
    let rent = m
        .ordered_visible_tasks()
        .into_iter()
        .find(|t| t.series_id.is_some())
        .unwrap()
        .clone();
    let mut d = DetailState::for_task(&rent);
    d.field_idx = 10; // Repeat field focused
    m.detail = Some(d);
    m.focus = FocusPane::Secondary;
    m
}

fn rolled_detail_view(theme: &str, icons: IconSet) -> Model {
    let mut m = fixture(theme, icons);
    let report = m
        .ordered_visible_tasks()
        .into_iter()
        .find(|t| t.rollover_count == 3)
        .unwrap()
        .clone();
    m.detail = Some(DetailState::for_task(&report));
    m.focus = FocusPane::Secondary;
    m
}

fn quick_add_view(theme: &str, icons: IconSet) -> Model {
    let mut m = fixture(theme, icons);
    let now = Instant::now();
    m.update(Message::Key(key('a')), now);
    for ch in "Pay rent @personal every:month on last".chars() {
        m.update(Message::Key(key(ch)), now);
    }
    m
}

fn scope_prompt_view(theme: &str, icons: IconSet) -> Model {
    let mut m = fixture(theme, icons);
    let mut rent = m
        .ordered_visible_tasks()
        .into_iter()
        .find(|t| t.series_id.is_some())
        .unwrap()
        .clone();
    rent.title = "Pay rent + utilities".to_owned();
    m.overlay = Overlay::SeriesScope(SeriesScopeState {
        tasks: vec![rent],
        summary: "Updated title".to_owned(),
        selected: 1,
    });
    m
}

fn repeat_prompt_view(theme: &str, icons: IconSet) -> Model {
    let mut m = fixture(theme, icons);
    let call = m
        .ordered_visible_tasks()
        .into_iter()
        .find(|t| t.rollover_count == 1)
        .unwrap()
        .id;
    m.overlay = Overlay::InlinePrompt(InlinePromptState {
        kind: InlinePromptKind::SetRecurrence,
        target_ids: vec![call],
        input: "every:month on 1st mon".to_owned(),
        hint: String::new(),
    });
    m
}

macro_rules! snapshot_set {
    ($builder:ident: $($name:ident => ($theme:literal, $w:literal, $h:literal)),+ $(,)?) => {
        $(
            #[test]
            fn $name() {
                let m = $builder($theme, IconSet::Unicode);
                insta::assert_snapshot!(muster_tui::snapshot::styled(render_buf(&m, $w, $h)));
            }
        )+
    };
}

snapshot_set!(tasks_view:
    t08_tasks_badges_80x24_dusk => ("dusk", 80, 24),
    t08_tasks_badges_80x24_light => ("light", 80, 24),
    t08_tasks_badges_120x40_dusk => ("dusk", 120, 40),
    t08_tasks_badges_120x40_light => ("light", 120, 40),
    t08_tasks_badges_200x60_dusk => ("dusk", 200, 60),
    t08_tasks_badges_200x60_light => ("light", 200, 60),
);

snapshot_set!(detail_view:
    t08_detail_repeat_80x24_dusk => ("dusk", 80, 24),
    t08_detail_repeat_80x24_light => ("light", 80, 24),
    t08_detail_repeat_120x40_dusk => ("dusk", 120, 40),
    t08_detail_repeat_120x40_light => ("light", 120, 40),
    t08_detail_repeat_200x60_dusk => ("dusk", 200, 60),
    t08_detail_repeat_200x60_light => ("light", 200, 60),
);

snapshot_set!(rolled_detail_view:
    t08_detail_rolled_80x24_dusk => ("dusk", 80, 24),
    t08_detail_rolled_80x24_light => ("light", 80, 24),
    t08_detail_rolled_120x40_dusk => ("dusk", 120, 40),
    t08_detail_rolled_120x40_light => ("light", 120, 40),
    t08_detail_rolled_200x60_dusk => ("dusk", 200, 60),
    t08_detail_rolled_200x60_light => ("light", 200, 60),
);

snapshot_set!(quick_add_view:
    t08_quick_add_preview_80x24_dusk => ("dusk", 80, 24),
    t08_quick_add_preview_80x24_light => ("light", 80, 24),
    t08_quick_add_preview_120x40_dusk => ("dusk", 120, 40),
    t08_quick_add_preview_120x40_light => ("light", 120, 40),
    t08_quick_add_preview_200x60_dusk => ("dusk", 200, 60),
    t08_quick_add_preview_200x60_light => ("light", 200, 60),
);

snapshot_set!(scope_prompt_view:
    t08_scope_prompt_80x24_dusk => ("dusk", 80, 24),
    t08_scope_prompt_80x24_light => ("light", 80, 24),
    t08_scope_prompt_120x40_dusk => ("dusk", 120, 40),
    t08_scope_prompt_120x40_light => ("light", 120, 40),
    t08_scope_prompt_200x60_dusk => ("dusk", 200, 60),
    t08_scope_prompt_200x60_light => ("light", 200, 60),
);

snapshot_set!(repeat_prompt_view:
    t08_repeat_prompt_80x24_dusk => ("dusk", 80, 24),
    t08_repeat_prompt_80x24_light => ("light", 80, 24),
    t08_repeat_prompt_120x40_dusk => ("dusk", 120, 40),
    t08_repeat_prompt_120x40_light => ("light", 120, 40),
    t08_repeat_prompt_200x60_dusk => ("dusk", 200, 60),
    t08_repeat_prompt_200x60_light => ("light", 200, 60),
);

/// P-14: quick-add with a `defer:` token shows the `[defer:<date>]` chip.
fn quick_add_defer_view(theme: &str, icons: IconSet) -> Model {
    let mut m = fixture(theme, icons);
    let now = Instant::now();
    m.update(Message::Key(key('a')), now);
    for ch in "Renew passport @personal defer:2026-12-21 due:2027-01-08".chars() {
        m.update(Message::Key(key(ch)), now);
    }
    m
}

snapshot_set!(quick_add_defer_view:
    p14_quick_add_defer_80x24_dusk => ("dusk", 80, 24),
    p14_quick_add_defer_80x24_light => ("light", 80, 24),
    p14_quick_add_defer_120x40_dusk => ("dusk", 120, 40),
    p14_quick_add_defer_120x40_light => ("light", 120, 40),
    p14_quick_add_defer_200x60_dusk => ("dusk", 200, 60),
    p14_quick_add_defer_200x60_light => ("light", 200, 60),
);

#[test]
fn ascii_mode_has_zero_non_ascii_for_ticket_08_views() {
    for build in [
        tasks_view,
        detail_view,
        rolled_detail_view,
        quick_add_view,
        scope_prompt_view,
        repeat_prompt_view,
    ] {
        let m = build("dusk", IconSet::Ascii);
        for (w, h) in [(80, 24), (120, 40), (200, 60)] {
            let out = render_buf(&m, w, h);
            assert!(out.is_ascii(), "non-ASCII glyph at {w}x{h}:\n{out}");
        }
    }
}

#[test]
fn editing_a_recurring_instance_asks_for_scope_and_skip_requires_series() {
    let mut m = fixture("dusk", IconSet::Unicode);
    let now = Instant::now();
    let order = m.ordered_visible_tasks();
    let rec_idx = order.iter().position(|t| t.series_id.is_some()).unwrap();
    let plain_idx = order.iter().position(|t| t.series_id.is_none()).unwrap();
    // `p4` on the recurring task -> scope prompt instead of an immediate UpdateTasks.
    m.selected_index = rec_idx;
    m.update(Message::Key(key('p')), now);
    let cmds = m.update(Message::Key(key('4')), now);
    assert!(cmds.is_empty(), "edit must wait for scope choice: {cmds:?}");
    assert!(matches!(m.overlay, Overlay::SeriesScope(_)));
    let cmds = m.update(Message::Key(key('f')), now);
    assert!(matches!(m.overlay, Overlay::None));
    assert!(
        format!("{cmds:?}").contains("EditRecurring")
            && format!("{cmds:?}").contains("ThisAndFollowing"),
        "{cmds:?}"
    );

    // Non-recurring task edits are not intercepted.
    m.selected_index = plain_idx;
    m.update(Message::Key(key('p')), now);
    let cmds = m.update(Message::Key(key('1')), now);
    assert!(format!("{cmds:?}").contains("UpdateTasks"), "{cmds:?}");

    // `zs` on a non-recurring task is a no-op toast; on a recurring one it skips.
    m.update(Message::Key(key('z')), now);
    let cmds = m.update(Message::Key(key('s')), now);
    assert!(!format!("{cmds:?}").contains("SkipInstances"));
    m.selected_index = rec_idx;
    m.update(Message::Key(key('z')), now);
    let cmds = m.update(Message::Key(key('s')), now);
    assert!(format!("{cmds:?}").contains("SkipInstances"), "{cmds:?}");
}

#[test]
fn rollover_runs_once_per_local_day_from_tick() {
    let mut m = fixture("dusk", IconSet::Unicode);
    m.last_rollover_date = None;
    let now = Instant::now();
    let first = m.update(Message::Tick(now), now);
    assert!(
        format!("{first:?}").contains("RunDailyRollover"),
        "{first:?}"
    );
    let second = m.update(Message::Tick(now), now);
    assert!(!format!("{second:?}").contains("RunDailyRollover"));
}

/// Review R1-1 regression: Detail "Repeat" is refused on a completed recurring instance (a
/// toast explains why, no `SetRecurrence` request is sent), but still opens on an open one.
#[test]
fn detail_repeat_is_refused_on_completed_instance() {
    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
    let now = Instant::now();

    // Open instance: Enter on Repeat opens the prefilled editor.
    let mut m = detail_view("dusk", IconSet::Unicode);
    m.update(Message::Key(enter), now);
    match &m.overlay {
        Overlay::InlinePrompt(p) => {
            assert_eq!(p.kind, InlinePromptKind::SetRecurrence);
            assert!(p.input.contains("FREQ=MONTHLY"), "{}", p.input);
        }
        other => panic!("expected Repeat prompt, got {other:?}"),
    }

    // Completed instance: Enter on Repeat is refused with a warning toast.
    let mut m = detail_view("dusk", IconSet::Unicode);
    let rent_id = m.detail.as_ref().unwrap().task_id;
    let rent = m.tasks.iter_mut().find(|t| t.id == rent_id).unwrap();
    rent.status = TaskStatus::Done;
    let cmds = m.update(Message::Key(enter), now);
    assert!(matches!(m.overlay, Overlay::None), "{:?}", m.overlay);
    assert!(!format!("{cmds:?}").contains("SetRecurrence"), "{cmds:?}");
    assert!(
        m.toasts.iter().any(|t| t
            .message
            .contains("Repeat can only be changed on an open task")),
        "{:?}",
        m.toasts
    );
}

// ---- Ticket 28 batch b regressions -------------------------------------------------------

/// P-12: the header clock follows the (fake) clock on the tick, not only the launch time.
#[test]
fn p12_header_clock_refreshes_on_tick_when_the_minute_changes() {
    let mut m = fixture("dusk", IconSet::Unicode);
    let now = Instant::now();
    let label = |ts: Timestamp| {
        ts.to_zoned_datetime(jiff::tz::TimeZone::system())
            .strftime("%a %d %b %H:%M")
            .to_string()
    };
    m.update(Message::Tick(now), now);
    assert_eq!(m.clock_label, label(ref_ts()));
    // Two minutes later (same Instant base; the fake wall clock moved).
    let later = ref_ts()
        .checked_add(jiff::SignedDuration::from_mins(2))
        .unwrap();
    m.reference_now = Some(later);
    m.dirty = false;
    m.update(Message::Tick(now), now);
    assert_eq!(m.clock_label, label(later));
    assert!(m.dirty, "a new minute redraws the header");
    // Same minute: no extra redraw.
    m.dirty = false;
    m.update(Message::Tick(now), now);
    assert!(!m.dirty);
}

/// P-13: the Detail `Due:` row shows the local date (no raw UTC instant).
#[test]
fn p13_detail_due_row_shows_local_date_not_utc_instant() {
    let m = detail_view("dusk", IconSet::Unicode);
    let out = render_buf(&m, 120, 40);
    let due = out
        .lines()
        .find_map(|l| l.split_once("Due:").map(|(_, r)| r.trim().to_owned()))
        .unwrap();
    assert!(!due.contains("T23:00:00Z"), "{due}");
    // Beyond a week the relative label is the same date, so it is not repeated.
    assert!(due.starts_with("Thu 31 Dec 2026"), "{due}");
    assert!(!due.contains('('), "{due}");
}

/// P-13: a timed due also shows the local time.
#[test]
fn p13_detail_due_row_shows_local_time_for_timed_due() {
    let mut m = detail_view("dusk", IconSet::Unicode);
    let rent_id = m.detail.as_ref().unwrap().task_id;
    let ts = muster_core::local_timestamp(
        Date::constant(2026, 12, 16),
        jiff::civil::Time::constant(14, 30, 0, 0),
        &jiff::tz::TimeZone::system(),
    )
    .unwrap();
    let rent = m.tasks.iter_mut().find(|t| t.id == rent_id).unwrap();
    rent.due_at = Some(ts);
    rent.due_has_time = true;
    let out = render_buf(&m, 120, 40);
    assert!(out.contains("Due:       Wed 16 Dec 2026 14:30"), "{out}");
}

/// P-14: the quick-add preview shows a `[defer:<date>]` chip.
#[test]
fn p14_quick_add_preview_shows_defer_chip() {
    let mut m = fixture("dusk", IconSet::Unicode);
    let now = Instant::now();
    m.update(Message::Key(key('a')), now);
    for ch in "Task defer:2026-12-21".chars() {
        m.update(Message::Key(key(ch)), now);
    }
    let out = render_buf(&m, 120, 40);
    assert!(out.contains("[defer:2026-12-21]"), "{out}");
}

/// P-16: the Detail `Next 5:` line wraps with a hanging indent, never back to column 0.
#[test]
fn p16_detail_next5_wraps_with_hanging_indent() {
    let m = detail_view("dusk", IconSet::Unicode);
    let out = render_buf(&m, 80, 24);
    let lines: Vec<&str> = out.lines().collect();
    let i = lines.iter().position(|l| l.contains("Next 5:")).unwrap();
    let next = lines[i + 1];
    let at = next
        .find("31 May")
        .expect("last date on the continuation row");
    let inner = next[..at].rsplit('│').next().unwrap();
    assert!(
        inner.starts_with("           ") && inner.trim() == "Mon",
        "continuation is indented under the dates, dates are not split: {next:?}"
    );
}

/// P-17: a failed rollover run is retried (the date is only recorded on success).
#[test]
fn p17_failed_rollover_is_retried_and_date_set_only_on_success() {
    let mut m = fixture("dusk", IconSet::Unicode);
    m.last_rollover_date = None;
    let now = Instant::now();
    let first = m.update(Message::Tick(now), now);
    assert!(format!("{first:?}").contains("RunDailyRollover"));
    assert_eq!(
        m.last_rollover_date, None,
        "not recorded before the job succeeds"
    );
    // In flight: no duplicate request.
    let again = m.update(Message::Tick(now), now);
    assert!(!format!("{again:?}").contains("RunDailyRollover"));
    // The job fails.
    m.update(
        Message::Db(muster_tui::DbResponse::Error("disk I/O error".to_owned())),
        now,
    );
    assert_eq!(m.last_rollover_date, None);
    let later = now + std::time::Duration::from_secs(61);
    let retry = m.update(Message::Tick(later), later);
    assert!(
        format!("{retry:?}").contains("RunDailyRollover"),
        "rollover retried after a failure: {retry:?}"
    );
    // Success records the date.
    m.update(
        Message::Db(muster_tui::DbResponse::RolloverApplied {
            snapshot: StoreSnapshot::default(),
            rolled: 0,
        }),
        later,
    );
    assert_eq!(m.last_rollover_date, Some(m.today_date()));
    let done = m.update(Message::Tick(later), later);
    assert!(!format!("{done:?}").contains("RunDailyRollover"));
}

/// P-17: an overdue Fixed instance previews only dates that completion today can produce.
#[test]
fn p17_fixed_preview_of_overdue_instance_starts_after_today() {
    let mut m = fixture("dusk", IconSet::Unicode);
    let today = m.today_date();
    let rent_id = m
        .ordered_visible_tasks()
        .into_iter()
        .find(|t| t.series_id.is_some())
        .unwrap()
        .id;
    let sid = m.task_by_id(rent_id).unwrap().series_id.unwrap();
    let past = today.checked_sub(jiff::Span::new().days(14)).unwrap();
    let mut weekly = RecurrenceSeries::new("FREQ=WEEKLY", RecurrenceMode::Fixed, past).unwrap();
    weekly.id = sid;
    weekly.current_occurrence = Some(past);
    m.recurrence_series.insert(sid, weekly);
    let task = m.task_by_id(rent_id).unwrap().clone();
    let (_, dates, active) = m.series_preview(&task).unwrap();
    assert!(active);
    assert!(
        dates.iter().all(|d| *d > today),
        "no past (or today) dates: {dates:?} today {today}"
    );
    assert_eq!(dates.len(), 5);
}

/// P-18: submitting the Repeat editor unchanged sends nothing and says `Repeat unchanged`.
#[test]
fn p18_unchanged_repeat_submit_is_a_no_op_with_unchanged_toast() {
    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
    let now = Instant::now();
    let mut m = detail_view("dusk", IconSet::Unicode);
    m.update(Message::Key(enter), now);
    assert!(matches!(m.overlay, Overlay::InlinePrompt(_)));
    let cmds = m.update(Message::Key(enter), now);
    assert!(!format!("{cmds:?}").contains("SetRecurrence"), "{cmds:?}");
    assert!(
        m.toasts.iter().any(|t| t.message == "Repeat unchanged"),
        "{:?}",
        m.toasts
    );
    // An edited rule is still sent.
    let mut m = detail_view("dusk", IconSet::Unicode);
    m.update(Message::Key(enter), now);
    if let Overlay::InlinePrompt(p) = &mut m.overlay {
        p.input = "every:weekday".to_owned();
    }
    let cmds = m.update(Message::Key(enter), now);
    assert!(format!("{cmds:?}").contains("SetRecurrence"), "{cmds:?}");
}
