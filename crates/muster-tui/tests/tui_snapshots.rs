//! `TestBackend` + `insta` snapshot harness and headless behavioral integration tests
//! covering AC1–AC5 (SPEC §12.1, §13.5).

use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use jiff::Timestamp;
use muster_core::config::{IconSet, UiPreset};
use muster_core::{
    DisplayId, MusterConfig, Priority, Task, TaskStatus, TimeEntry, TimeEntryId, TimeEntrySource,
    Workspace, WorkspaceKind,
};
use muster_tui::{
    ColorCapability, EffectCmd, Message, Model, Overlay, Screen, StoreSnapshot, view,
};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::style::Color;

fn key(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
}

fn ctrl(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
}

/// Build a deterministic `Model` populated with realistic synthetic workspaces and tasks.
fn fixture_model(preset: UiPreset, theme: &str, icons: IconSet, cap: ColorCapability) -> Model {
    let mut cfg = MusterConfig::default();
    cfg.config.ui.preset = preset;
    cfg.config.ui.theme = theme.to_owned();
    cfg.config.ui.icons = icons;
    cfg.config.ui.animations = false;

    let now = Instant::now();
    let mut model = Model::new(cfg, None, cap, now);
    model.clock_label = "Mon 15 Dec 09:12".to_owned();
    model.sync_status = "2m ago".to_owned();
    // Fixed clock + zone so the Home widgets (brief greeting, date) render deterministically.
    model.reference_now = Some("2025-12-15T09:12:00Z".parse().unwrap());
    model.calendar.tz = jiff::tz::TimeZone::UTC;

    let ts = Timestamp::UNIX_EPOCH;
    let personal =
        Workspace::new("Personal", "personal", WorkspaceKind::Personal, None, ts).unwrap();
    let mut acme = Workspace::new("Acme Corp", "acme", WorkspaceKind::Company, None, ts).unwrap();
    acme.color = Some("#38bdf8".to_owned());
    let product = Workspace::new(
        "Core API",
        "acme/core-api",
        WorkspaceKind::Product,
        Some(acme.id),
        ts,
    )
    .unwrap();

    let mut t1 = Task::new(
        DisplayId::new(1).unwrap(),
        "Ship webhook retry backoff",
        product.id,
        ts,
    )
    .unwrap();
    t1.status = TaskStatus::InProgress;
    t1.priority = Priority::High;
    t1.urgency = 14.2;

    let mut t2 = Task::new(
        DisplayId::new(2).unwrap(),
        "Review Q1 roadmap draft",
        acme.id,
        ts,
    )
    .unwrap();
    t2.status = TaskStatus::Next;
    t2.priority = Priority::Medium;
    t2.urgency = 9.5;

    let mut t3 = Task::new(
        DisplayId::new(3).unwrap(),
        "Book dentist appointment",
        personal.id,
        ts,
    )
    .unwrap();
    t3.status = TaskStatus::Inbox;
    t3.priority = Priority::Low;
    t3.urgency = 4.0;

    let mut t4 = Task::new(
        DisplayId::new(4).unwrap(),
        "Deploy database migration",
        product.id,
        ts,
    )
    .unwrap();
    t4.status = TaskStatus::Todo;
    t4.priority = Priority::Urgent;
    t4.depends_on = vec![t1.id]; // derived `blocked`
    t4.urgency = 11.0;

    model.apply_snapshot(StoreSnapshot {
        workspaces: vec![personal, acme, product],
        projects: Vec::new(),
        tasks: vec![t1, t2, t3, t4],
        running_timer: None,
        data_version: 1,
        ..StoreSnapshot::default()
    });

    model
}

fn render_to_string(model: &Model, width: u16, height: u16) -> String {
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

// ---------------------------------------------------------------------------
// AC5: `insta` snapshots — `80x24`, `120x40`, `200x60` x Dark/Light (`rail`)
//      plus `bento` and `cockpit` smoke snapshots
// ---------------------------------------------------------------------------

#[test]
fn snapshot_rail_80x24_dusk() {
    let model = fixture_model(
        UiPreset::Rail,
        "dusk",
        IconSet::Unicode,
        ColorCapability::TrueColor,
    );
    insta::assert_snapshot!(muster_tui::snapshot::styled(render_to_string(
        &model, 80, 24
    )));
}

#[test]
fn snapshot_rail_80x24_light() {
    let model = fixture_model(
        UiPreset::Rail,
        "light",
        IconSet::Unicode,
        ColorCapability::TrueColor,
    );
    insta::assert_snapshot!(muster_tui::snapshot::styled(render_to_string(
        &model, 80, 24
    )));
}

#[test]
fn snapshot_rail_120x40_dusk() {
    let model = fixture_model(
        UiPreset::Rail,
        "dusk",
        IconSet::Unicode,
        ColorCapability::TrueColor,
    );
    insta::assert_snapshot!(muster_tui::snapshot::styled(render_to_string(
        &model, 120, 40
    )));
}

#[test]
fn snapshot_rail_120x40_light() {
    let model = fixture_model(
        UiPreset::Rail,
        "light",
        IconSet::Unicode,
        ColorCapability::TrueColor,
    );
    insta::assert_snapshot!(muster_tui::snapshot::styled(render_to_string(
        &model, 120, 40
    )));
}

#[test]
fn snapshot_rail_200x60_dusk() {
    let model = fixture_model(
        UiPreset::Rail,
        "dusk",
        IconSet::Unicode,
        ColorCapability::TrueColor,
    );
    insta::assert_snapshot!(muster_tui::snapshot::styled(render_to_string(
        &model, 200, 60
    )));
}

#[test]
fn snapshot_rail_200x60_light() {
    let model = fixture_model(
        UiPreset::Rail,
        "light",
        IconSet::Unicode,
        ColorCapability::TrueColor,
    );
    insta::assert_snapshot!(muster_tui::snapshot::styled(render_to_string(
        &model, 200, 60
    )));
}

#[test]
fn snapshot_bento_120x40_smoke() {
    let model = fixture_model(
        UiPreset::Bento,
        "dusk",
        IconSet::Unicode,
        ColorCapability::TrueColor,
    );
    insta::assert_snapshot!(muster_tui::snapshot::styled(render_to_string(
        &model, 120, 40
    )));
}

#[test]
fn snapshot_cockpit_120x40_smoke() {
    let mut model = fixture_model(
        UiPreset::Cockpit,
        "dusk",
        IconSet::Unicode,
        ColorCapability::TrueColor,
    );
    model.screen = Screen::Tasks;
    insta::assert_snapshot!(muster_tui::snapshot::styled(render_to_string(
        &model, 120, 40
    )));
}

// ---------------------------------------------------------------------------
// AC1, AC3, AC4: Rendered-buffer behavioral verification
// ---------------------------------------------------------------------------

#[test]
fn ac1_all_screens_contexts_and_overlays_render_cleanly() {
    let now = Instant::now();
    let mut model = fixture_model(
        UiPreset::Rail,
        "dusk",
        IconSet::Unicode,
        ColorCapability::TrueColor,
    );

    // Cycle all screens 1..=7 + `,`
    for (ch, expected) in [
        ('1', Screen::Home),
        ('2', Screen::Today),
        ('3', Screen::Inbox),
        ('4', Screen::Tasks),
        ('5', Screen::Calendar),
        ('6', Screen::Feeds),
        ('7', Screen::Review),
        (',', Screen::Settings),
    ] {
        model.update(Message::Key(key(ch)), now);
        assert_eq!(model.screen, expected);
        let rendered = render_to_string(&model, 120, 40);
        assert!(rendered.contains(expected.title()));
    }

    // Context Switcher via `@`
    model.update(Message::Key(key('@')), now);
    assert!(matches!(model.overlay, Overlay::ContextSwitcher(_)));
    let ctx_buf = render_to_string(&model, 120, 40);
    assert!(ctx_buf.contains("Switch Context"));
    model.update(
        Message::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
        now,
    );

    // Help overlay via `?`
    model.update(Message::Key(key('?')), now);
    assert!(matches!(model.overlay, Overlay::Help(_)));
    let help_buf = render_to_string(&model, 120, 40);
    assert!(help_buf.contains("Help"));
    model.update(
        Message::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
        now,
    );

    // Compact mode (<60 cols)
    let compact = render_to_string(&model, 50, 20);
    assert!(compact.contains("Muster"));
}

#[test]
fn ac3_ascii_mode_renders_zero_non_ascii_characters_across_all_presets() {
    let now = Instant::now();
    for preset in [UiPreset::Rail, UiPreset::Bento, UiPreset::Cockpit] {
        let mut model = fixture_model(preset, "dusk", IconSet::Ascii, ColorCapability::TrueColor);
        for (screen, w, h) in [
            (Screen::Home, 120, 40),
            (Screen::Today, 200, 60),
            (Screen::Tasks, 120, 40),
            (Screen::Settings, 120, 40),
        ] {
            model.screen = screen;
            let rendered = render_to_string(&model, w, h);
            assert!(
                rendered.is_ascii(),
                "non-ASCII character found in {preset:?} / {screen:?} ({w}x{h})"
            );
        }

        // Help overlay (`?`)
        model.update(Message::Key(key('?')), now);
        assert!(render_to_string(&model, 120, 40).is_ascii());
        model.update(
            Message::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
            now,
        );

        // Context Switcher (`@`)
        model.update(Message::Key(key('@')), now);
        assert!(render_to_string(&model, 120, 40).is_ascii());
        model.update(
            Message::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
            now,
        );

        // Quit Prompt (`q`)
        model.update(Message::Key(key('q')), now);
        assert!(render_to_string(&model, 120, 40).is_ascii());
        model.update(
            Message::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
            now,
        );

        // Scramble toast (`ctrl-s`)
        model.update(Message::Key(ctrl('s')), now);
        assert!(render_to_string(&model, 120, 40).is_ascii());
    }

    // Collision toast in `ascii` mode
    let mut cfg = MusterConfig::default();
    cfg.config.ui.icons = IconSet::Ascii;
    cfg.keys =
        muster_core::KeysConfig::parse_toml("[global]\nquick_add = \"q\"\n", "keys.toml").unwrap();
    let mut col_model = Model::new(cfg, None, ColorCapability::TrueColor, now);
    col_model.clock_label = "Mon 15 Dec 09:12".to_owned();
    assert!(render_to_string(&col_model, 120, 40).is_ascii());
}

#[test]
fn r1_1_settings_navigation_cycles_all_rows_with_jk_and_arrows() {
    // Ticket 12: Settings now has tabs; the Appearance tab keeps the live j/k + enter/space rows
    // (preset, theme, icons, animations, scramble).
    let now = Instant::now();
    let mut model = fixture_model(
        UiPreset::Rail,
        "dusk",
        IconSet::Unicode,
        ColorCapability::TrueColor,
    );
    let enter = || Message::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

    model.update(Message::Key(key(',')), now);
    assert_eq!(model.screen, Screen::Settings);
    assert_eq!(model.home.settings.appearance_row, 0);

    // Row 1 (Theme) via `j`, cycle with `Enter`.
    model.update(Message::Key(key('j')), now);
    assert_eq!(model.home.settings.appearance_row, 1);
    model.update(enter(), now);
    assert_eq!(model.theme.name, "light");

    // Row 2 (Icons) via `Down`, cycle with `Space`.
    model.update(
        Message::Key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)),
        now,
    );
    assert_eq!(model.home.settings.appearance_row, 2);
    model.update(Message::Key(key(' ')), now);
    assert_eq!(model.glyphs.icon_set, IconSet::Ascii);

    // Row 3 (Animations) toggles the config flag live.
    model.update(Message::Key(key('j')), now);
    assert_eq!(model.home.settings.appearance_row, 3);
    model.update(enter(), now);
    assert!(model.config.config.ui.animations);

    // Row 4 (Scramble) via `j`, toggle with `Enter`.
    model.update(Message::Key(key('j')), now);
    assert_eq!(model.home.settings.appearance_row, 4);
    model.update(enter(), now);
    assert!(model.scramble);

    // Back up via `k` and `Up`.
    model.update(Message::Key(key('k')), now);
    assert_eq!(model.home.settings.appearance_row, 3);
    model.update(
        Message::Key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE)),
        now,
    );
    assert_eq!(model.home.settings.appearance_row, 2);
}

#[test]
fn r1_4_command_palette_scrolls_past_visible_rows() {
    let now = Instant::now();
    let mut model = fixture_model(
        UiPreset::Rail,
        "dusk",
        IconSet::Unicode,
        ColorCapability::TrueColor,
    );

    model.update(Message::Key(ctrl('k')), now);
    for _ in 0..16 {
        model.update(
            Message::Key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)),
            now,
        );
    }

    let expected_label = match &model.overlay {
        Overlay::CommandPalette(state) => {
            assert_eq!(state.selected, 16);
            state.current_item().unwrap().label.clone()
        }
        other => panic!("expected CommandPalette, got {other:?}"),
    };

    let rendered = render_to_string(&model, 120, 40);
    assert!(
        rendered.contains(&expected_label),
        "scrolled palette item `{expected_label}` should be visible in rendered frame"
    );
}

#[test]
fn r1_2_bento_footer_does_not_truncate_quit_hint() {
    let model = fixture_model(
        UiPreset::Bento,
        "dusk",
        IconSet::Unicode,
        ColorCapability::TrueColor,
    );
    let rendered = render_to_string(&model, 120, 40);
    assert!(rendered.contains("q quit"));
}

#[test]
fn ac3_no_color_leaves_every_cell_with_reset_colors() {
    let model = fixture_model(
        UiPreset::Rail,
        "dusk",
        IconSet::Unicode,
        ColorCapability::NoColor,
    );
    let backend = TestBackend::new(100, 30);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| view::render(frame, &model)).unwrap();
    let buf = terminal.backend().buffer();
    muster_tui::snapshot::remember(buf);
    for y in 0..30 {
        for x in 0..100 {
            let cell = &buf[(x, y)];
            assert_eq!(cell.fg, Color::Reset, "unexpected fg color at ({x},{y})");
            assert_eq!(cell.bg, Color::Reset, "unexpected bg color at ({x},{y})");
        }
    }
}

#[test]
fn ac4_scramble_masks_titles_and_workspaces_and_quit_prompt_is_timer_aware() {
    let now = Instant::now();
    let mut model = fixture_model(
        UiPreset::Rail,
        "dusk",
        IconSet::Unicode,
        ColorCapability::TrueColor,
    );

    let before = render_to_string(&model, 120, 40);
    assert!(before.contains("Ship webhook retry backoff"));
    assert!(before.contains("Acme Corp"));

    // Toggle scramble (`ctrl-s`)
    model.update(Message::Key(ctrl('s')), now);
    let scrambled = render_to_string(&model, 120, 40);
    assert!(!scrambled.contains("Ship webhook retry backoff"));
    assert!(!scrambled.contains("Acme Corp"));
    assert!(scrambled.contains("SCRAMBLE"));

    // Timer-aware quit prompt (`q`)
    model.running_timer = Some(TimeEntry {
        id: TimeEntryId::new(),
        task_id: model.tasks[0].id,
        start: Timestamp::UNIX_EPOCH,
        end: None,
        source: TimeEntrySource::Timer,
        note: None,
    });
    model.update(Message::Key(key('q')), now);
    assert!(matches!(model.overlay, Overlay::QuitPrompt));
    let prompt_buf = render_to_string(&model, 120, 40);
    assert!(prompt_buf.contains("Quit (keep timer running)"));
    assert!(prompt_buf.contains("Stop timer & quit"));

    // `[s]` emits StopRunningTimer DB request
    let cmds = model.update(Message::Key(key('s')), now);
    assert!(cmds.iter().any(|c| matches!(c, EffectCmd::Db(_))));
}
