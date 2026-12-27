//! Every label that names a remappable key follows `keys.toml` (AC-H2): palette rows, Home
//! tips, undo toasts, navigation bars, prompt titles, empty states and status toasts. An
//! unbound action shows no key instead of its default one.

use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use jiff::Timestamp;
use muster_core::config::{HomePageConfig, IconSet, UiPreset, WidgetConfig};
use muster_core::{DisplayId, HomeConfig, KeysConfig, MusterConfig, Task, Workspace};
use muster_core::{TaskStatus, WorkspaceKind};
use muster_tui::calendar_state::CalendarView;
use muster_tui::db::DbResponse;
use muster_tui::model::ToastLevel;
use muster_tui::{
    ColorCapability, DbRequest, DbWorker, EffectCmd, Message, Model, Overlay, Screen,
    StoreSnapshot, view,
};
use ratatui::Terminal;
use ratatui::backend::TestBackend;

/// No default key survives here: every remapped label is `alt-…` or `ctrl-…`.
const REMAP: &str = r#"
[global]
screen_home = "alt-1"
screen_today = "alt-2"
screen_inbox = "alt-3"
screen_tasks = "alt-4"
screen_calendar = "alt-5"
screen_feeds = "alt-6"
screen_review = "alt-7"
settings = "alt-8"
go_project = "alt-9"
go_review = "ctrl-e"
go_views = "alt-v"
go_date = "alt-d"
toggle_rail = "ctrl-n"
command_palette = "ctrl-l"
quick_add = "alt-a"
filter = "alt-/"
help = "alt-h"
switch_context = "alt-w"
daily_brief = "alt-b"
refresh = "alt-f"
undo = "alt-z"
redo = "alt-y"
focus_timer = "alt-p"
scramble = "ctrl-o"
history_back = "alt-k"
quit_prompt = "ctrl-x"
quit_immediate = "alt-q"
cycle_pane_next = "alt-t"

[lists]
toggle_trash = "alt-x"
cycle_layout = "alt-l"
board_left = "alt-,"
board_right = "alt-."
fold_toggle = "alt-c"
fold_open = "alt-o"
fold_close = "alt-u"
reorder_down = "alt-j"
reorder_up = "alt-i"
set_due = "alt-e"

[today]
schedule_slot = "alt-s"

[calendar]
cycle_overlap = "alt-c"
new_item = "alt-n"

[home]
prev_page = "alt-["
next_page = "alt-]"
edit_layout = "alt-e"
expand = "alt-o"

[triage]
enter = "alt-r"
triage_todo = "alt-c"
triage_next = "alt-n"
triage_someday = "alt-s"
exit = "alt-x"
"#;

fn ref_ts() -> Timestamp {
    // 2026-12-15T09:12:00Z
    Timestamp::from_second(1_797_325_920).unwrap()
}

fn model_with(preset: UiPreset, keys: &str) -> Model {
    let mut cfg = MusterConfig::default();
    cfg.config.ui.preset = preset;
    cfg.config.ui.icons = IconSet::Unicode;
    cfg.config.ui.animations = false;
    cfg.keys = KeysConfig::parse_toml(keys, "keys.toml").unwrap();
    let mut m = Model::new(cfg, None, ColorCapability::TrueColor, Instant::now());
    assert!(
        m.keymap.warnings().is_empty(),
        "bad test keymap: {:?}",
        m.keymap.warnings()
    );
    m.toasts.clear();
    m.reference_now = Some(ref_ts());
    m
}

fn rail(keys: &str) -> Model {
    model_with(UiPreset::Rail, keys)
}

fn press(m: &mut Model, code: KeyCode, mods: KeyModifiers) -> Vec<EffectCmd> {
    m.update(Message::Key(KeyEvent::new(code, mods)), Instant::now())
}

fn alt(m: &mut Model, c: char) -> Vec<EffectCmd> {
    press(m, KeyCode::Char(c), KeyModifiers::ALT)
}

fn ctrl(m: &mut Model, c: char) -> Vec<EffectCmd> {
    press(m, KeyCode::Char(c), KeyModifiers::CONTROL)
}

fn plain(m: &mut Model, c: char) -> Vec<EffectCmd> {
    press(m, KeyCode::Char(c), KeyModifiers::NONE)
}

fn screen_text(m: &Model, w: u16, h: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
    terminal.draw(|f| view::render(f, m)).unwrap();
    let buf = terminal.backend().buffer();
    (0..h)
        .map(|y| {
            (0..w)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn last_toast(m: &Model) -> &str {
    &m.toasts.last().expect("a toast").message
}

fn with_tasks(mut m: Model, status: TaskStatus) -> Model {
    let ws = Workspace::new("Work", "work", WorkspaceKind::Personal, None, ref_ts()).unwrap();
    let tasks = (1..=2)
        .map(|i| {
            let mut t = Task::new(
                DisplayId::new(i).unwrap(),
                format!("Task {i}"),
                ws.id,
                ref_ts(),
            )
            .unwrap();
            t.status = status;
            t
        })
        .collect();
    m.apply_snapshot(StoreSnapshot {
        workspaces: vec![ws],
        tasks,
        data_version: 1,
        ..StoreSnapshot::default()
    });
    m
}

/// `(label, hint)` of every row in the open palette.
fn palette_rows(m: &Model) -> Vec<(String, String)> {
    let Overlay::CommandPalette(state) = &m.overlay else {
        panic!("palette is not open");
    };
    state
        .items
        .iter()
        .map(|i| (i.label.clone(), i.hint.clone()))
        .collect()
}

/// The palette rows that run an action with a key: `(label, default, remapped)`.
const PALETTE_KEYS: [(&str, &str, &str); 22] = [
    ("Go to Home", "1", "alt-1"),
    ("Go to Today", "2", "alt-2"),
    ("Go to Inbox", "3", "alt-3"),
    ("Go to Tasks", "4", "alt-4"),
    ("Go to Projects", "gp", "alt-9"),
    ("Go to Calendar", "5", "alt-5"),
    ("Go to Feeds", "6", "alt-6"),
    ("Go to Review", "7", "alt-7"),
    ("Go to Settings", ",", "alt-8"),
    ("Toggle Trash View", "X", "alt-x"),
    ("Toggle Scramble (Privacy) Mode", "ctrl-s", "ctrl-o"),
    ("Toggle Left Rail", "ctrl-b", "ctrl-n"),
    ("Sync / refresh now", "R", "alt-f"),
    ("Open Help", "?", "alt-h"),
    ("Quit Muster", "q", "ctrl-x"),
    ("Shutdown review", "grs", "ctrl-e s"),
    ("Weekly review", "grw", "ctrl-e w"),
    ("Layout: List", "w cycles", "alt-l cycles"),
    ("Layout: Board", "w cycles", "alt-l cycles"),
    ("Layout: Tree", "w cycles", "alt-l cycles"),
    ("View: Delete active view", "u undo", "alt-z undo"),
    // The typed `/` prefix of the palette itself: not remappable.
    ("Search everything (type / then words)", "/ FTS5", "/ FTS5"),
];

#[test]
fn palette_rows_show_the_bound_keys() {
    let mut default = rail("");
    ctrl(&mut default, 'k');
    let mut remapped = rail(REMAP);
    ctrl(&mut remapped, 'l');
    let (default, remapped) = (palette_rows(&default), palette_rows(&remapped));
    let hint = |rows: &[(String, String)], label: &str| {
        rows.iter()
            .find(|(l, _)| l == label)
            .unwrap_or_else(|| panic!("no palette row {label:?}: {rows:?}"))
            .1
            .clone()
    };
    for (label, was, now) in PALETTE_KEYS {
        assert_eq!(hint(&default, label), was, "default keys: {label}");
        assert_eq!(hint(&remapped, label), now, "remapped keys: {label}");
    }
}

#[test]
fn palette_quit_and_help_rows_render_keys_that_work() {
    for (word, row, remapped_key) in [
        ("Quit", "Quit Muster  ctrl-x", 'x'),
        ("Open Help", "Open Help  alt-h", 'h'),
    ] {
        let mut m = rail(REMAP);
        ctrl(&mut m, 'l');
        for c in word.chars() {
            plain(&mut m, c);
        }
        let out = screen_text(&m, 120, 40);
        assert!(out.contains(row), "{row:?} missing:\n{out}");
        press(&mut m, KeyCode::Esc, KeyModifiers::NONE);

        // The old key does nothing and the shown key works.
        plain(&mut m, if word == "Quit" { 'q' } else { '?' });
        assert!(matches!(m.overlay, Overlay::None));
        if word == "Quit" {
            ctrl(&mut m, remapped_key);
            assert!(matches!(m.overlay, Overlay::QuitPrompt));
            let out = screen_text(&m, 120, 40);
            assert!(out.contains("(Tip: `alt-q` quits immediately)"), "{out}");
        } else {
            alt(&mut m, remapped_key);
            assert!(matches!(m.overlay, Overlay::Help(_)));
        }
    }
}

#[test]
fn palette_rows_of_unbound_actions_show_no_key() {
    let mut m = rail(
        "[global]\nquit_prompt = \"\"\nhelp = \"\"\nscramble = \"\"\nundo = \"\"\n\
         go_review = \"\"\nscreen_today = \"\"\n[lists]\ntoggle_trash = \"\"\ncycle_layout = \"\"\n",
    );
    ctrl(&mut m, 'k');
    let rows = palette_rows(&m);
    for label in [
        "Quit Muster",
        "Open Help",
        "Toggle Scramble (Privacy) Mode",
        "Toggle Trash View",
        "Shutdown review",
        "Go to Today",
        "Layout: Tree",
        "View: Delete active view",
    ] {
        let hint = &rows.iter().find(|(l, _)| l == label).unwrap().1;
        assert_eq!(hint, "", "{label}");
    }
}

/// Tips drawn by the Home `tip` widget on `days` consecutive days, unwrapped.
fn drawn_tips(keys: &str, days: i64) -> Vec<String> {
    let mut m = rail(keys);
    m.config.home = HomeConfig {
        page: vec![HomePageConfig {
            name: "Tip".to_owned(),
            context: None,
            widget: vec![WidgetConfig::new("tip", 0, 0, 12, 4)],
        }],
    };
    (0..days)
        .map(|d| {
            m.reference_now =
                Some(Timestamp::from_second(ref_ts().as_second() - 86_400 * d).unwrap());
            let out = screen_text(&m, 200, 40);
            // The tip is the one text line that ends a sentence.
            out.lines()
                .map(|l| {
                    l.trim_matches(|c: char| c.is_whitespace() || "│┃|".contains(c))
                        .rsplit(['│', '┃'])
                        .next()
                        .unwrap_or_default()
                        .trim()
                        .to_owned()
                })
                .find(|l| l.ends_with('.') && l.contains('`'))
                .unwrap_or_else(|| panic!("day -{d}: no tip:\n{out}"))
        })
        .collect()
}

#[test]
fn home_tips_name_the_bound_keys() {
    let mut default = drawn_tips("", 12);
    default.sort();
    let mut want = [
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
    want.sort_unstable();
    assert_eq!(default, want, "default keys keep the original tips");

    let mut remapped = drawn_tips(REMAP, 12);
    remapped.sort();
    let mut want = [
        "Press `alt-a` anywhere to quick-add: `Ship docs @work +v1 tomorrow !3`.",
        "`alt-v` opens saved views and smart lists such as Next up and Overdue.",
        "`alt-r` on the Inbox starts one-at-a-time triage: alt-c todo, alt-n next, alt-s someday.",
        "`alt-p` starts a Pomodoro focus session on the selected task.",
        "`alt-[` / `alt-]` switch Home pages; `alt-e` edits the layout.",
        "`ctrl-l` opens the command palette; type /words to search everything.",
        "`alt-l` cycles the Tasks layout: List, Board, Tree.",
        "`alt-w` switches context to one workspace (and its children).",
        "`alt-z` undoes any change; `alt-y` redoes it.",
        "`ctrl-o` scrambles titles for screen sharing.",
        "`alt-s` on Today schedules the selected task at the next free slot.",
        "`alt-8` opens Settings: presets, themes, workspaces, layout presets.",
    ];
    want.sort_unstable();
    assert_eq!(remapped, want);
}

#[test]
fn tips_about_unbound_actions_are_skipped() {
    let keys = "[global]\ncommand_palette = \"\"\nredo = \"\"\n[home]\nedit_layout = \"\"\n";
    let tips = drawn_tips(keys, 24);
    assert!(
        tips.iter().all(|t| !t.contains("command palette")),
        "{tips:?}"
    );
    assert!(
        tips.iter().any(|t| t == "`u` undoes any change."),
        "{tips:?}"
    );
    assert!(
        tips.iter()
            .any(|t| t == "`[` / `]` (or H / L) switch Home pages."),
        "{tips:?}"
    );
}

#[test]
fn undo_toasts_name_the_bound_undo_key() {
    let unbound = "[global]\nundo = \"\"\n";
    for (summary, default, remapped, none) in [
        (
            "Task deleted{hint}",
            "Task deleted - u undo",
            "Task deleted - alt-z undo",
            "Task deleted",
        ),
        // The worker appends to the summary of a completed recurring task.
        (
            "Completed 1 task(s){hint} - next 2026-12-20",
            "Completed 1 task(s) - u undo - next 2026-12-20",
            "Completed 1 task(s) - alt-z undo - next 2026-12-20",
            "Completed 1 task(s) - next 2026-12-20",
        ),
        // A title with the same words is content, not a hint.
        (
            "Created event `a - u undo b`{hint}",
            "Created event `a - u undo b` - u undo",
            "Created event `a - u undo b` - alt-z undo",
            "Created event `a - u undo b`",
        ),
        (
            "Kept `x - u undo`",
            "Kept `x - u undo`",
            "Kept `x - u undo`",
            "Kept `x - u undo`",
        ),
    ] {
        for (keys, want) in [("", default), (REMAP, remapped), (unbound, none)] {
            let mut m = rail(keys);
            // `{hint}` stands for the undo hint a mutation summary carries.
            let summary = summary.replace("{hint}", muster_tui::UNDO_HINT);
            m.push_toast(ToastLevel::Success, summary, Instant::now());
            assert_eq!(last_toast(&m), want);
        }
    }
}

/// Real worker: complete a task, read the toast, undo with the key it names, redo likewise.
#[test]
fn undo_and_redo_toasts_name_keys_that_work() {
    fn run(m: &mut Model, db: &DbWorker, cmds: Vec<EffectCmd>) {
        for cmd in cmds {
            if let EffectCmd::Db(req) = cmd {
                db.send(req);
                let resp = db.recv_timeout(Duration::from_secs(3)).expect("response");
                let next = m.update(Message::Db(resp), Instant::now());
                run(m, db, next);
            }
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let db = DbWorker::spawn_path(dir.path().join("muster.db")).unwrap();
    let mut m = rail(REMAP);
    m.reference_now = None;
    run(&mut m, &db, vec![EffectCmd::Db(DbRequest::LoadSnapshot)]);
    alt(&mut m, '4');
    alt(&mut m, 'a');
    for c in "Ship it".chars() {
        plain(&mut m, c);
    }
    let cmds = press(&mut m, KeyCode::Enter, KeyModifiers::NONE);
    run(&mut m, &db, cmds);
    assert_eq!(m.open_count(), 1);

    let cmds = plain(&mut m, 'x');
    run(&mut m, &db, cmds);
    assert_eq!(m.open_count(), 0);
    assert_eq!(last_toast(&m), "Completed 1 task(s) - alt-z undo");

    // The default key is unbound now; the key in the toast undoes.
    let cmds = plain(&mut m, 'u');
    run(&mut m, &db, cmds);
    assert_eq!(m.open_count(), 0);
    let cmds = alt(&mut m, 'z');
    run(&mut m, &db, cmds);
    assert_eq!(m.open_count(), 1);
    assert_eq!(last_toast(&m), "Undid: Completed 1 task(s) - alt-y redo");
    let cmds = alt(&mut m, 'y');
    run(&mut m, &db, cmds);
    assert_eq!(m.open_count(), 0);
}

#[test]
fn navigation_bars_show_the_bound_screen_keys() {
    for (preset, sep) in [
        (UiPreset::Rail, " "),
        (UiPreset::Bento, " "),
        (UiPreset::Cockpit, ":"),
    ] {
        let title = |s: &str| {
            if preset == UiPreset::Cockpit {
                s.to_uppercase()
            } else {
                s.to_owned()
            }
        };
        let default = screen_text(&model_with(preset, ""), 200, 40);
        let remapped = screen_text(&model_with(preset, REMAP), 200, 40);
        let unbound = "[global]\nscreen_today = \"\"\nsettings = \"\"\n";
        let unbound = screen_text(&model_with(preset, unbound), 200, 40);
        for (name, was, now) in [
            ("Today", "2", "alt-2"),
            ("Review", "7", "alt-7"),
            ("Settings", ",", "alt-8"),
        ] {
            let old = format!(" {was}{sep}{}", title(name));
            let new = format!(" {now}{sep}{}", title(name));
            assert!(default.contains(&old), "{preset:?} {old:?}:\n{default}");
            assert!(remapped.contains(&new), "{preset:?} {new:?}:\n{remapped}");
            assert!(!remapped.contains(&old), "{preset:?} {old:?}:\n{remapped}");
        }
        for name in ["Today", "Settings"] {
            assert!(unbound.contains(&title(name)), "{preset:?}:\n{unbound}");
        }
        assert!(
            !unbound.contains(&format!("2{sep}{}", title("Today"))),
            "{preset:?}:\n{unbound}"
        );
        assert!(
            !unbound.contains(&format!(",{sep}{}", title("Settings"))),
            "{preset:?}:\n{unbound}"
        );
    }
}

#[test]
fn collapsed_rail_shows_only_keys_that_fit() {
    let mut m = rail("[global]\nscreen_today = \"alt-2\"\n");
    m.rail_collapsed = true;
    let icons: Vec<String> = screen_text(&m, 120, 40)
        .lines()
        .skip(2)
        .take(2)
        .map(|l| l.chars().take(5).collect())
        .collect();
    assert!(icons[0].starts_with(" 1 "), "{icons:?}");
    assert!(icons[1].starts_with("   "), "{icons:?}");
    assert!(!icons[1].trim().is_empty(), "icon kept: {icons:?}");
}

#[test]
fn status_toasts_name_the_bound_keys() {
    type Act = fn(&mut Model);
    let cases: [(&str, Act, &str, &str); 6] = [
        (
            "trash",
            |m| run_palette(m, "Toggle Trash"),
            "Trash view ON - press r to restore, X to exit",
            "Trash view ON - press r to restore, alt-x to exit",
        ),
        (
            "board move outside Board",
            |m| {
                plain(m, 'L');
                alt(m, '.');
            },
            "H / L move tasks between Board columns - press w to switch layout",
            "alt-, / alt-. move tasks between Board columns - press alt-l to switch layout",
        ),
        (
            "fold outside Tree",
            |m| {
                plain(m, 'z');
                plain(m, 'a');
                press(m, KeyCode::Esc, KeyModifiers::NONE);
                alt(m, 'c');
            },
            "Folds (za / zo / zc) apply to the Tree layout - press w to switch",
            "Folds (alt-c / alt-o / alt-u) apply to the Tree layout - press alt-l to switch",
        ),
        (
            "save view without a query",
            |m| run_palette(m, "Save current filter"),
            "Nothing to save - set a / filter or apply a view first",
            "Nothing to save - set a alt-/ filter or apply a view first",
        ),
        (
            "reorder in Board",
            |m| {
                run_palette(m, "Layout: Board");
                plain(m, 'J');
                alt(m, 'j');
            },
            "J / K reorder works in List layout (H / L move Board columns)",
            "alt-j / alt-i reorder works in List layout (alt-, / alt-. move Board columns)",
        ),
        (
            "cycle overlap in Month",
            |m| {
                m.screen = Screen::Calendar;
                m.calendar.view = CalendarView::Month;
                plain(m, 'c');
                alt(m, 'c');
            },
            "c cycles overlapping blocks in the 3-day and Week views",
            "alt-c cycles overlapping blocks in the 3-day and Week views",
        ),
    ];
    for (name, act, default, remapped) in cases {
        for (keys, want) in [("", default), (REMAP, remapped)] {
            let mut m = with_tasks(rail(keys), TaskStatus::Todo);
            m.screen = Screen::Tasks;
            act(&mut m);
            assert_eq!(last_toast(&m), want, "{name}");
        }
    }
}

/// Open the palette with whichever key is bound and run the first match for `query`.
fn run_palette(m: &mut Model, query: &str) {
    ctrl(m, 'k');
    if matches!(m.overlay, Overlay::None) {
        ctrl(m, 'l');
    }
    for c in query.chars() {
        plain(m, c);
    }
    press(m, KeyCode::Enter, KeyModifiers::NONE);
}

#[test]
fn triage_names_the_bound_keys() {
    let mut m = with_tasks(rail(REMAP), TaskStatus::Inbox);
    m.screen = Screen::Inbox;
    alt(&mut m, 'r');
    assert!(m.triage_active(), "the remapped key enters triage");
    assert_eq!(
        last_toast(&m),
        "Triage: 2 item(s) - alt-c todo  alt-n next  alt-s someday  alt-x exit"
    );
    m.toasts.clear();
    let out = screen_text(&m, 120, 40);
    for want in ["alt-c todo", "alt-s someday", "alt-z undo", "alt-x exit"] {
        assert!(out.contains(want), "{want}:\n{out}");
    }
    for old in ["t todo", "s someday", "u undo", "esc exit"] {
        assert!(!out.contains(&format!(" {old}")), "{old}:\n{out}");
    }
}

#[test]
fn prompts_and_empty_states_name_the_bound_keys() {
    // Prompt title.
    let mut m = with_tasks(rail(REMAP), TaskStatus::Todo);
    m.screen = Screen::Tasks;
    alt(&mut m, 'e');
    let out = screen_text(&m, 120, 40);
    assert!(out.contains("Set Due Date (alt-e) - YYYY"), "{out}");

    // Context switcher title.
    let mut m = rail(REMAP);
    alt(&mut m, 'w');
    let out = screen_text(&m, 120, 40);
    assert!(out.contains("Switch Context (alt-w)"), "{out}");

    // Empty lists.
    for (screen, want, old) in [
        (
            Screen::Tasks,
            "alt-a add task  alt-w switch context",
            "a add task  @",
        ),
        (
            Screen::Today,
            "alt-a add  /  alt-t timeline  /  alt-s schedule",
            " tab timeline",
        ),
        (Screen::Inbox, "alt-a capture  alt-4 tasks", " 4 tasks"),
        (Screen::Projects, "Press `alt-a` and include", "`a`"),
    ] {
        let mut m = rail(REMAP);
        m.screen = screen;
        let out = screen_text(&m, 200, 40);
        assert!(out.contains(want), "{screen:?} {want:?}:\n{out}");
        assert!(!out.contains(old), "{screen:?} {old:?}:\n{out}");
    }

    // An unbound key leaves the empty state without a wrong hint.
    let mut m = rail("[global]\nquick_add = \"\"\n");
    m.screen = Screen::Tasks;
    let out = screen_text(&m, 120, 40);
    assert!(out.contains("@ switch context"), "{out}");
    assert!(!out.contains("add task"), "{out}");
}

#[test]
fn hint_line_leaves_out_unbound_screen_keys() {
    let mut m = rail("[calendar]\njump_today = \"\"\nprev_period = \"\"\n");
    m.screen = Screen::Calendar;
    m.calendar.view = CalendarView::Week;
    let out = screen_text(&m, 200, 40);
    let bottom = out.lines().rev().find(|l| l.contains("help")).unwrap();
    assert!(!bottom.contains("today"), "{bottom}");
    assert!(bottom.contains("] period"), "{bottom}");
    assert!(!bottom.contains("[ ] period"), "{bottom}");

    // `b` works from the review picker only while it is bound to the daily brief.
    let mut m = rail(REMAP);
    m.screen = Screen::Review;
    let out = screen_text(&m, 200, 40);
    assert!(out.contains("alt-b daily brief"), "{out}");
}

#[test]
fn undo_applied_toast_drops_the_redo_key_when_unbound() {
    let mut m = rail("[global]\nredo = \"\"\n");
    m.update(
        Message::Db(DbResponse::UndoApplied {
            snapshot: StoreSnapshot::default(),
            summary: "Undid: Done".to_owned(),
        }),
        Instant::now(),
    );
    assert_eq!(last_toast(&m), "Undid: Done");
}

fn home_page(m: &mut Model, kinds: &[&str]) {
    m.config.home = HomeConfig {
        page: vec![HomePageConfig {
            name: "Main".to_owned(),
            context: None,
            widget: kinds
                .iter()
                .zip([(0, 0), (6, 0), (0, 6), (6, 6)])
                .map(|(k, (col, row))| WidgetConfig::new(*k, col, row, 6, 6))
                .collect(),
        }],
    };
}

#[test]
fn home_widgets_name_the_bound_keys() {
    let kinds = ["agenda", "tasks", "inbox", "focus"];
    for (keys, wants) in [
        (
            "",
            ["`2` Today  `5` Calendar", "`a` quick-add  `4` Tasks"].as_slice(),
        ),
        (
            REMAP,
            &[
                "`alt-2` Today  `alt-5` Calendar",
                "`alt-a` quick-add  `alt-4` Tasks",
            ],
        ),
    ] {
        let mut m = rail(keys);
        home_page(&mut m, &kinds);
        let out = screen_text(&m, 200, 40);
        for want in wants {
            assert!(out.contains(want), "{want}:\n{out}");
        }
    }
    let mut m = with_tasks(rail(REMAP), TaskStatus::Inbox);
    home_page(&mut m, &kinds);
    let out = screen_text(&m, 200, 40);
    assert!(out.contains("alt-o: triage"), "{out}");
    assert!(!out.contains("enter: "), "{out}");

    // No widgets: the hint names the editor key, and so does the editor itself.
    let mut m = rail(REMAP);
    home_page(&mut m, &[]);
    let out = screen_text(&m, 200, 40);
    assert!(out.contains("press `alt-e` then `a` to add one."), "{out}");
    let mut m = rail(&format!(
        "{REMAP}\n[layout_editor]\nadd_widget = \"alt-a\"\n"
    ));
    home_page(&mut m, &[]);
    alt(&mut m, 'e');
    plain(&mut m, 'j');
    let out = screen_text(&m, 200, 40);
    assert!(
        out.contains("No widget selected - press alt-a to add one"),
        "{out}"
    );
}

#[test]
fn calendar_and_feeds_messages_name_the_bound_keys() {
    let mut m = rail(REMAP);
    m.screen = Screen::Calendar;
    m.calendar.view = CalendarView::Week;
    press(&mut m, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(last_toast(&m), "No block at cursor - alt-n to add one");

    let mut m = rail(REMAP);
    m.screen = Screen::Calendar;
    m.calendar.view = CalendarView::Month;
    press(&mut m, KeyCode::Enter, KeyModifiers::NONE);
    assert!(
        last_toast(&m).ends_with(" - alt-k back"),
        "{}",
        last_toast(&m)
    );
    alt(&mut m, 'k');
    assert_eq!(m.screen, Screen::Calendar, "the shown key goes back");

    for (keys, want) in [
        ("", "Offline - press R to refresh when connected"),
        (REMAP, "Offline - press alt-f to refresh when connected"),
        (
            "[global]\nrefresh = \"\"\n",
            "Offline - showing cached items",
        ),
    ] {
        let mut m = rail(keys);
        m.screen = Screen::Feeds;
        m.feeds.offline = true;
        let out = screen_text(&m, 200, 40);
        assert!(out.contains(want), "{want}:\n{out}");
    }
}

/// The time-entries list shows `… - alt-z undo` toasts, so that key undoes there too.
#[test]
fn bound_undo_key_works_in_the_time_entries_list() {
    let mut m = with_tasks(rail(REMAP), TaskStatus::Todo);
    m.screen = Screen::Tasks;
    press(&mut m, KeyCode::Enter, KeyModifiers::NONE);
    plain(&mut m, 'T');
    assert!(matches!(m.overlay, Overlay::TimeEntries(_)));
    m.toasts.clear();
    alt(&mut m, 'z');
    assert_eq!(last_toast(&m), "Nothing to undo");
    assert!(matches!(m.overlay, Overlay::TimeEntries(_)));
}
