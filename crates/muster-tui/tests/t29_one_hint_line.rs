//! One key-hint line per screen (B2 / B18) and footers that follow `keys.toml` (B22):
//!
//! - Every screen, on every frame preset (`rail`, `bento`, `cockpit`) at `120x40` and
//!   `80x24`, shows exactly one row of key hints: the screen's keys merged with the global
//!   keys at the bottom. No hint text is left in a title / period / tab row.
//! - Calendar: the period line holds only the period label.
//! - Cockpit Home: one hint row (the page keys are in the cockpit key row).
//! - Layout editor: the footer hints hide while the editor's own entry toast shows, tracked
//!   by the toast id (not by matching the toast text), and come back when it expires.
//! - A `keys.toml` remap of palette / help / quit / redo shows in every frame footer and in
//!   the undo toast.

use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use muster_core::config::{IconSet, UiPreset};
use muster_core::{KeysConfig, MusterConfig};
use muster_tui::calendar_state::CalendarView;
use muster_tui::db::DbResponse;
use muster_tui::model::ToastLevel;
use muster_tui::{ColorCapability, Message, Model, Screen, StoreSnapshot, view};
use ratatui::Terminal;
use ratatui::backend::TestBackend;

const PRESETS: [UiPreset; 3] = [UiPreset::Rail, UiPreset::Bento, UiPreset::Cockpit];
const SIZES: [(u16, u16); 2] = [(120, 40), (80, 24)];

/// Text that only a key-hint row contains.
const HINT_MARKERS: [&str; 14] = [
    "? help",
    "ctrl-k",
    "[ ] period",
    "[ ] pages",
    "v Month",
    "v Year",
    "v 3-day",
    "enter read",
    "h/l",
    "s shutdown",
    "hjkl",
    "tab focus",
    "esc cancel",
    "T today",
];

fn model_with(preset: UiPreset, keys: Option<&str>) -> Model {
    let mut cfg = MusterConfig::default();
    cfg.config.ui.preset = preset;
    cfg.config.ui.theme = "dusk".to_owned();
    cfg.config.ui.icons = IconSet::Unicode;
    cfg.config.ui.animations = false;
    if let Some(toml) = keys {
        cfg.keys = KeysConfig::parse_toml(toml, "keys.toml").unwrap();
    }
    let mut m = Model::new(cfg, None, ColorCapability::TrueColor, Instant::now());
    m.toasts.clear();
    m
}

fn key(c: char) -> Message {
    Message::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE))
}

fn rows(model: &Model, width: u16, height: u16) -> Vec<String> {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| view::render(frame, model)).unwrap();
    let buf = terminal.backend().buffer();
    (0..height)
        .map(|y| (0..width).map(|x| buf[(x, y)].symbol()).collect())
        .collect()
}

/// Rows that carry any key-hint text.
fn hint_rows(rows: &[String]) -> Vec<usize> {
    rows.iter()
        .enumerate()
        .filter(|(_, r)| HINT_MARKERS.iter().any(|m| r.contains(m)))
        .map(|(i, _)| i)
        .collect()
}

/// Puts a fresh model into one screen state.
type Setup = fn(&mut Model);

/// (name, setup) for each screen state checked.
fn screens() -> Vec<(&'static str, Setup)> {
    vec![
        ("home", |m| m.screen = Screen::Home),
        ("today", |m| m.screen = Screen::Today),
        ("inbox", |m| m.screen = Screen::Inbox),
        ("tasks", |m| m.screen = Screen::Tasks),
        ("projects", |m| m.screen = Screen::Projects),
        ("calendar_week", |m| {
            m.screen = Screen::Calendar;
            m.calendar.view = CalendarView::Week;
        }),
        ("calendar_3day", |m| {
            m.screen = Screen::Calendar;
            m.calendar.view = CalendarView::ThreeDay;
        }),
        ("calendar_month", |m| {
            m.screen = Screen::Calendar;
            m.calendar.view = CalendarView::Month;
        }),
        ("calendar_year", |m| {
            m.screen = Screen::Calendar;
            m.calendar.view = CalendarView::Year;
        }),
        ("feeds", |m| m.screen = Screen::Feeds),
        ("review", |m| m.screen = Screen::Review),
        ("settings", |m| m.screen = Screen::Settings),
    ]
}

#[test]
fn b18_every_screen_has_exactly_one_hint_row_on_every_preset() {
    let mut failures = Vec::new();
    for preset in PRESETS {
        for (name, setup) in screens() {
            for (w, h) in SIZES {
                let mut m = model_with(preset, None);
                setup(&mut m);
                let out = rows(&m, w, h);
                let found = hint_rows(&out);
                if found.len() != 1 {
                    failures.push(format!(
                        "{preset:?} {name} {w}x{h}: hint rows {found:?}\n{}",
                        out.join("\n")
                    ));
                    continue;
                }
                // The one hint row is the bottom-most hint text and still names the help key.
                let row = &out[found[0]];
                if !row.contains("? help") {
                    failures.push(format!("{preset:?} {name} {w}x{h}: no help key: {row}"));
                }
                if found[0] + 3 < out.len() {
                    failures.push(format!(
                        "{preset:?} {name} {w}x{h}: hint row {} is not at the bottom",
                        found[0]
                    ));
                }
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

#[test]
fn b18_calendar_period_line_has_no_hints_and_keys_merge_into_the_bottom_line() {
    for preset in PRESETS {
        for (w, h) in SIZES {
            let mut m = model_with(preset, None);
            m.screen = Screen::Calendar;
            m.calendar.view = CalendarView::Week;
            let out = rows(&m, w, h);
            let period = out
                .iter()
                .find(|r| r.contains(" – ") || r.contains(" - "))
                .unwrap_or_else(|| panic!("{preset:?} {w}x{h}: no period line"));
            for word in ["period", "today", "add", "Month"] {
                assert!(
                    !period.contains(word),
                    "{preset:?} {w}x{h}: period line has `{word}`: {period}"
                );
            }
            let bottom = &out[hint_rows(&out)[0]];
            assert!(bottom.contains("? help"), "{bottom}");
            assert!(bottom.contains("v Month"), "{preset:?} {w}x{h}: {bottom}");
            if w >= 120 {
                assert!(
                    bottom.contains("[ ] period"),
                    "{preset:?} {w}x{h}: {bottom}"
                );
                assert!(bottom.contains("T today"), "{preset:?} {w}x{h}: {bottom}");
            }
        }
    }
}

#[test]
fn b18_cockpit_home_has_one_hint_row_with_page_keys() {
    for (w, h) in SIZES {
        let m = model_with(UiPreset::Cockpit, None);
        let out = rows(&m, w, h);
        let found = hint_rows(&out);
        assert_eq!(found.len(), 1, "{w}x{h}:\n{}", out.join("\n"));
        let row = &out[found[0]];
        assert!(row.contains("[ ] pages"), "{w}x{h}: {row}");
        assert!(row.contains("? help"), "{w}x{h}: {row}");
        // The page strip keeps only the page tabs.
        assert!(!out[1].contains("pages"), "{w}x{h}: {}", out[1]);
    }
}

#[test]
fn b18_layout_editor_hides_footer_keys_while_its_own_toast_shows() {
    let now = Instant::now();
    let mut m = model_with(UiPreset::Rail, None);
    m.screen = Screen::Home;
    m.update(key('e'), now);
    let ed = m.home.editor.as_ref().expect("layout editor open");
    let toast_id = ed.hint_toast.expect("editor tracks its entry toast");
    assert!(m.toasts.iter().any(|t| t.id == toast_id));

    let joined = rows(&m, 120, 40).join("\n");
    assert_eq!(
        joined.matches("hjkl move").count(),
        1,
        "editor keys shown once (the toast) while the toast shows:\n{joined}"
    );

    // A different toast whose text starts the same way does not hide the footer keys: only
    // the editor's own toast (by id) does.
    m.toasts.clear();
    m.push_toast(ToastLevel::Info, "Layout editor: saved", now);
    let out = rows(&m, 120, 40);
    let found = hint_rows(&out);
    assert_eq!(found.len(), 1, "{}", out.join("\n"));
    assert!(out[found[0]].contains("hjkl move"), "{}", out[found[0]]);
    assert!(
        out[found[0]].contains("esc save & exit"),
        "{}",
        out[found[0]]
    );

    // Toast expired: the footer shows the keys again.
    m.toasts.clear();
    let out = rows(&m, 80, 24);
    let found = hint_rows(&out);
    assert_eq!(found.len(), 1, "{}", out.join("\n"));
    assert!(out[found[0]].contains("hjkl move"), "{}", out[found[0]]);
}

const REMAP: &str = r#"
[global]
command_palette = "ctrl-p"
help = "ctrl-h"
quit_prompt = "ctrl-q"
redo = "alt-r"

[calendar]
cycle_view = "V"
"#;

#[test]
fn b22_frame_footers_show_keys_toml_remaps() {
    for preset in PRESETS {
        for (w, h) in SIZES {
            // Tasks has no screen keys, so every global key fits next to the status.
            let mut m = model_with(preset, Some(REMAP));
            m.screen = Screen::Tasks;
            let out = rows(&m, w, h);
            let bottom = out
                .iter()
                .rev()
                .find(|r| r.contains("help"))
                .unwrap_or_else(|| panic!("{preset:?} {w}x{h}: no footer\n{}", out.join("\n")));
            assert!(
                bottom.contains("ctrl-h help"),
                "{preset:?} {w}x{h}: {bottom}"
            );
            let joined = out.join("\n");
            assert!(!joined.contains("? help"), "{preset:?} {w}x{h}:\n{joined}");
            assert!(!joined.contains("ctrl-k"), "{preset:?} {w}x{h}:\n{joined}");
            assert!(bottom.contains("ctrl-p"), "{preset:?} {w}x{h}: {bottom}");
            if w >= 120 || preset != UiPreset::Cockpit {
                assert!(bottom.contains("ctrl-q"), "{preset:?} {w}x{h}: {bottom}");
            }
        }
    }
}

#[test]
fn b22_calendar_hint_line_shows_remapped_calendar_key() {
    let mut m = model_with(UiPreset::Rail, Some(REMAP));
    m.screen = Screen::Calendar;
    m.calendar.view = CalendarView::Week;
    let out = rows(&m, 120, 40);
    let bottom = &out[hint_rows(&out)[0]];
    assert!(bottom.contains("V Month"), "{bottom}");
    assert!(!bottom.contains("v Month"), "{bottom}");
}

#[test]
fn b22_undo_toast_names_the_bound_redo_key() {
    let now = Instant::now();
    for (keys, want) in [
        (None, "Undid: Done - ctrl-r redo"),
        (Some(REMAP), "Undid: Done - alt-r redo"),
    ] {
        let mut m = model_with(UiPreset::Rail, keys);
        m.update(
            Message::Db(DbResponse::UndoApplied {
                snapshot: StoreSnapshot::default(),
                summary: "Undid: Done".to_owned(),
            }),
            now,
        );
        let toast = m.toasts.last().expect("undo toast");
        assert_eq!(toast.message, want);
    }
}
