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
                insta::assert_snapshot!(render_buf(&m, $w, $h));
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
