//! Remapped keys and hint lines outside the main screens: the time-entry list reads the bound
//! undo key, toasts keep titles as stored, navigation bars and empty-state hints never cut a
//! key name, and the merged hint line always shows help and quit.

use std::path::Path;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use jiff::{SignedDuration, Timestamp};
use muster_core::config::{IconSet, UiPreset};
use muster_core::{AuditActor, KeysConfig, MusterConfig, TimeEntrySource, UrgencyConfig};
use muster_store::{
    AuthState, DEFAULT_WORKSPACE_SLUG, NewTask, NotificationLogEntry, Store, SyncAccount,
    TasksRepo, TimeEntriesRepo, WorkspacesRepo,
};
use muster_tui::home::settings::SettingsTab;
use muster_tui::model::NotificationsState;
use muster_tui::{
    ColorCapability, DbRequest, DbResponse, DbWorker, EffectCmd, Message, Model, Overlay, Screen,
    StoreSnapshot, ToastLevel, UNDO_HINT, view,
};
use ratatui::Terminal;
use ratatui::backend::TestBackend;

/// Screen keys with long names; the other keys keep their defaults.
const LONG_SCREEN_KEYS: &str = r#"
[global]
screen_home = "alt-a"
screen_today = "alt-b"
screen_inbox = "alt-c"
screen_tasks = "alt-d"
screen_calendar = "alt-e"
screen_feeds = "alt-f"
screen_review = "alt-g"
settings = "alt-s"
command_palette = "alt-p"
quick_add = "alt-n"
cycle_pane_next = "alt-t"

[today]
schedule_slot = "alt-x"

[calendar]
new_item = "alt-n"
"#;

fn key(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
}

fn alt(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::ALT)
}

fn code(c: KeyCode) -> KeyEvent {
    KeyEvent::new(c, KeyModifiers::NONE)
}

fn config(preset: UiPreset, keys: &str) -> MusterConfig {
    let mut cfg = MusterConfig::default();
    cfg.config.ui.preset = preset;
    cfg.config.ui.icons = IconSet::Unicode;
    cfg.config.ui.animations = false;
    cfg.keys = KeysConfig::parse_toml(keys, "keys.toml").unwrap();
    cfg
}

fn model(preset: UiPreset, keys: &str) -> Model {
    let mut m = Model::new(
        config(preset, keys),
        None,
        ColorCapability::TrueColor,
        Instant::now(),
    );
    assert!(
        m.keymap.warnings().is_empty(),
        "bad test keymap: {:?}",
        m.keymap.warnings()
    );
    m.toasts.clear();
    m
}

fn rows(m: &Model, w: u16, h: u16) -> Vec<String> {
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
        .collect()
}

fn sized(mut m: Model, w: u16, h: u16) -> Model {
    m.update(Message::Resize(w, h), Instant::now());
    m
}

fn last_toast(m: &Model) -> &str {
    &m.toasts.last().expect("a toast").message
}

// ---- Time-entry list: the bound undo key ----------------------------------------------------

fn drain(model: &mut Model, db: &DbWorker, cmds: &[EffectCmd], now: Instant) {
    for cmd in cmds {
        if let EffectCmd::Db(req) = cmd {
            db.send(req.clone());
            if let Some(resp) = db.recv_timeout(Duration::from_secs(3)) {
                let follow = model.update(Message::Db(resp), now);
                drain(model, db, &follow, now);
            }
        }
    }
}

fn send(model: &mut Model, db: &DbWorker, ev: KeyEvent, now: Instant) {
    let cmds = model.update(Message::Key(ev), now);
    drain(model, db, &cmds, now);
}

/// One task with three finished manual time entries.
fn seed_entries(path: &Path) {
    let mut store = Store::open(path).unwrap();
    let ws = WorkspacesRepo::get_by_slug(store.connection(), DEFAULT_WORKSPACE_SLUG)
        .unwrap()
        .unwrap()
        .id;
    let now = Timestamp::now();
    let mut input = NewTask::new("Tracked task", ws);
    input.status = muster_core::TaskStatus::Todo;
    let task = store
        .batch(AuditActor::User, now, |b| TasksRepo::create(b, input))
        .unwrap()
        .0;
    for i in 1..=3 {
        let entry = muster_core::TimeEntry {
            id: muster_core::TimeEntryId::new(),
            task_id: task.id,
            start: now.checked_sub(SignedDuration::from_hours(i * 2)).unwrap(),
            end: Some(
                now.checked_sub(SignedDuration::from_hours(i * 2 - 1))
                    .unwrap(),
            ),
            source: TimeEntrySource::Manual,
            note: Some(format!("entry {i}")),
        };
        store
            .batch(AuditActor::User, now, |b| {
                TimeEntriesRepo::create(b, &entry)
            })
            .unwrap();
    }
}

/// Notes of the entries stored in SQLite, sorted.
fn stored_notes(path: &Path) -> Vec<String> {
    let store = Store::open(path).unwrap();
    let task = TasksRepo::list(store.connection(), &Default::default()).unwrap()[0].id;
    let mut notes: Vec<String> = TimeEntriesRepo::list_by_task(store.connection(), task)
        .unwrap()
        .into_iter()
        .filter_map(|e| e.note)
        .collect();
    notes.sort();
    notes
}

fn open_entries(keys: &str, path: &Path) -> (Model, DbWorker, Instant) {
    let now = Instant::now();
    let mut model = Model::new(
        config(UiPreset::Rail, keys),
        None,
        ColorCapability::TrueColor,
        now,
    );
    assert!(model.keymap.warnings().is_empty());
    let db = DbWorker::spawn_path(path.to_path_buf()).unwrap();
    db.send(DbRequest::LoadSnapshot);
    let resp = db.recv_timeout(Duration::from_secs(3)).unwrap();
    model.update(Message::Db(resp), now);
    let id = model.tasks[0].id;
    let cmds = model.update(Message::Key(key('4')), now);
    drain(&mut model, &db, &cmds, now);
    model.overlay = Overlay::TimeEntries(muster_tui::focus::TimeEntriesState::new(id));
    drain(
        &mut model,
        &db,
        &[EffectCmd::Db(DbRequest::Time(
            muster_tui::time_db::TimeRequest::LoadTaskEntries(id),
        ))],
        now,
    );
    assert_eq!(listed(&model), 3, "list loaded");
    (model, db, now)
}

fn listed(m: &Model) -> usize {
    match &m.overlay {
        Overlay::TimeEntries(s) => s.entries.len(),
        other => panic!("time-entry list closed: {other:?}"),
    }
}

/// Delete the selected entry with `d`, then press the keys of the bound undo binding: the
/// entry comes back and nothing else changes.
fn delete_then_undo(keys: &str, undo: &[KeyEvent], label: &str) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("muster.db");
    seed_entries(&path);
    let before = stored_notes(&path);
    let (mut model, db, now) = open_entries(keys, &path);

    send(&mut model, &db, key('d'), now);
    assert_eq!(listed(&model), 2, "`d` deletes the selected entry");
    assert_eq!(stored_notes(&path).len(), 2);
    assert_eq!(
        last_toast(&model),
        format!("Deleted time entry - {label} undo"),
        "the toast names the bound undo key"
    );

    for ev in undo {
        send(&mut model, &db, *ev, now);
    }
    assert_eq!(listed(&model), 3, "`{label}` undoes in the list");
    assert_eq!(
        stored_notes(&path),
        before,
        "the deleted entry is back and no other entry changed"
    );
    let footer = rows(&sized(model, 120, 40), 120, 40).join("\n");
    assert!(
        footer.contains(&format!("{label} undo  j/k move")),
        "the list footer names the bound undo key\n{footer}"
    );
}

#[test]
fn time_entry_list_undoes_with_a_key_that_shares_a_list_letter() {
    delete_then_undo("[global]\nundo = \"alt-d\"\n", &[alt('d')], "alt-d");
}

#[test]
fn time_entry_list_undoes_with_a_two_key_binding() {
    delete_then_undo("[global]\nundo = \"gz\"\n", &[key('g'), key('z')], "gz");
}

#[test]
fn time_entry_list_default_keys_still_delete_and_undo() {
    delete_then_undo("", &[key('u')], "u");
}

#[test]
fn time_entry_list_ignores_modified_letters_and_unfinished_sequences() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("muster.db");
    seed_entries(&path);
    let before = stored_notes(&path);
    let (mut model, db, now) = open_entries("[global]\nundo = \"gz\"\n", &path);
    // `alt-d` is not the list's `d`; `g` followed by another key is not `gz`.
    for ev in [alt('d'), alt('e'), alt('a'), key('g'), key('d')] {
        send(&mut model, &db, ev, now);
    }
    assert!(
        matches!(model.overlay, Overlay::TimeEntries(_)),
        "{:?}",
        model.overlay
    );
    assert_eq!(stored_notes(&path), before, "nothing was deleted or edited");
    // The list letters still work after the abandoned sequence.
    send(&mut model, &db, key('d'), now);
    assert_eq!(stored_notes(&path).len(), 2);
}

// ---- Toasts: titles as stored ---------------------------------------------------------------

#[test]
fn toast_keeps_a_title_that_reads_like_the_undo_hint() {
    let unbound = "[global]\nundo = \"\"\n";
    let remap = "[global]\nundo = \"alt-z\"\n";
    for keys in ["", remap, unbound] {
        let mut m = model(UiPreset::Rail, keys);
        for text in [
            "Added subtask #2 Ship it - u undo",
            "Work started: Ship it - u undo",
            "Renamed to `Ship it - u undo - draft`",
        ] {
            m.push_toast(ToastLevel::Success, text, Instant::now());
            assert_eq!(last_toast(&m), text, "keys: {keys:?}");
        }
    }
    // The hint itself still follows the bound key, next to such a title.
    for (keys, want) in [
        ("", "Deleted view `Ship it - u undo` - u undo"),
        (remap, "Deleted view `Ship it - u undo` - alt-z undo"),
        (unbound, "Deleted view `Ship it - u undo`"),
    ] {
        let mut m = model(UiPreset::Rail, keys);
        m.push_toast(
            ToastLevel::Success,
            format!("Deleted view `Ship it - u undo`{UNDO_HINT}"),
            Instant::now(),
        );
        assert_eq!(last_toast(&m), want);
    }
}

#[test]
fn subtask_title_survives_create_and_undo_toasts() {
    for (keys, undo) in [("", key('u')), ("[global]\nundo = \"alt-z\"\n", alt('z'))] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("muster.db");
        seed_entries(&path);
        let now = Instant::now();
        let mut m = model(UiPreset::Rail, keys);
        let db = DbWorker::spawn_path(path.clone()).unwrap();
        drain(&mut m, &db, &[EffectCmd::Db(DbRequest::LoadSnapshot)], now);
        let parent = m.tasks[0].clone();
        drain(
            &mut m,
            &db,
            &[EffectCmd::Db(DbRequest::CreateSubtask {
                parent_id: parent.id,
                title: "Ship it - u undo".to_owned(),
                workspace_id: parent.workspace_id,
                project_id: None,
                urgency_config: UrgencyConfig::default(),
            })],
            now,
        );
        assert_eq!(last_toast(&m), "Added subtask #2 Ship it - u undo");
        send(&mut m, &db, undo, now);
        assert!(
            last_toast(&m).starts_with("Undid: Added subtask #2 Ship it - u undo"),
            "{}",
            last_toast(&m)
        );
    }
}

// ---- Navigation bars and empty-state hints with long key names ------------------------------

/// Every `alt-…` key name on `row` is whole: followed by a letter and then a separator.
fn assert_no_cut_key(row: &str, what: &str) {
    for (at, _) in row.match_indices("alt") {
        let rest: Vec<char> = row[at..].chars().take(6).collect();
        let whole = rest.len() == 6
            && rest[3] == '-'
            && rest[4].is_ascii_alphabetic()
            && matches!(rest[5], ' ' | ':' | '.');
        assert!(whole, "{what}: key name cut in `{row}`");
    }
}

#[test]
fn narrow_navigation_bars_drop_long_key_names_instead_of_cutting_them() {
    for preset in [UiPreset::Bento, UiPreset::Cockpit] {
        let m = sized(model(preset, LONG_SCREEN_KEYS), 80, 24);
        let out = rows(&m, 80, 24);
        let bar = if preset == UiPreset::Bento {
            &out[1]
        } else {
            &out[0]
        };
        assert_no_cut_key(bar, &format!("{preset:?} 80 cols"));
        for title in [
            "Home", "Today", "Inbox", "Tasks", "Calendar", "Feeds", "Review",
        ] {
            assert!(
                bar.to_lowercase().contains(&title.to_lowercase()),
                "{preset:?}: `{title}` missing in `{bar}`"
            );
        }
        assert!(
            out.iter().all(|r| r.chars().count() <= 80),
            "{preset:?}: a row overflows"
        );

        // With room for them the keys are shown.
        let m = sized(model(preset, LONG_SCREEN_KEYS), 160, 40);
        let wide = rows(&m, 160, 40);
        let bar = if preset == UiPreset::Bento {
            &wide[1]
        } else {
            &wide[0]
        };
        assert!(bar.contains("alt-a") && bar.contains("alt-g"), "{bar}");
    }
}

/// A model whose store holds `inbox` inbox tasks.
fn with_inbox(mut m: Model, inbox: u64) -> Model {
    let tasks = (1..=inbox).map(|i| task(i, "Buy milk")).collect();
    m.apply_snapshot(StoreSnapshot {
        tasks,
        data_version: 1,
        ..StoreSnapshot::default()
    });
    m.toasts.clear();
    m
}

fn task(id: u64, title: &str) -> muster_core::Task {
    muster_core::Task::new(
        muster_core::DisplayId::new(id).unwrap(),
        title,
        muster_core::WorkspaceId::default(),
        Timestamp::now(),
    )
    .unwrap()
}

#[test]
fn navigation_bars_never_cut_an_entry() {
    const SOME_LONG: &str = "[global]\nscreen_home = \"alt-q\"\nscreen_inbox = \"alt-z\"\nscreen_calendar = \"alt-w\"\n";
    for preset in [UiPreset::Bento, UiPreset::Cockpit] {
        for keys in ["", SOME_LONG, LONG_SCREEN_KEYS] {
            for inbox in [0, 2, 1234] {
                for w in [60, 80, 100, 120, 160] {
                    let m = with_inbox(sized(model(preset, keys), w, 24), inbox);
                    let out = rows(&m, w, 24);
                    let what = format!("{preset:?} {w} inbox={inbox} keys={keys:?}");
                    // The entries without keys, badges and the text right of them.
                    let bar = if preset == UiPreset::Bento {
                        out[1].trim_matches(['\u{2502}', ' '])
                    } else {
                        let bar = out[0].trim().strip_prefix("MUSTER").unwrap();
                        // Context, sync state and clock are whole as well.
                        let mut parts = bar.split(" | ");
                        let bar = parts.next().unwrap();
                        let clock = m.clock_label.trim();
                        for (part, want) in parts.zip(["All", "local", clock]) {
                            assert!(part.trim().ends_with(want), "{what}: `{}`", out[0]);
                        }
                        bar
                    };
                    let titles: Vec<String> = bar
                        .split([' ', ':'])
                        .filter(|t| t.chars().filter(char::is_ascii_alphabetic).count() > 2)
                        .filter(|t| !t.starts_with("alt-"))
                        .map(|t| t.split('(').next().unwrap().to_lowercase())
                        .collect();
                    let last = titles.last().map_or("", String::as_str);
                    assert!(matches!(last, "set" | "settings"), "{what}: `{bar}`");
                    assert_eq!(
                        titles[..titles.len() - 1],
                        [
                            "home", "today", "inbox", "tasks", "calendar", "feeds", "review"
                        ],
                        "{what}: `{bar}`"
                    );
                    if preset == UiPreset::Bento && inbox > 0 && w >= 80 {
                        assert!(bar.contains(&format!("({inbox})")), "{what}: `{bar}`");
                    }
                    // Default keys stay on the bar at 80 columns.
                    if keys.is_empty() && w >= 80 && inbox < 100 {
                        for key in ["1", "2", "3", "4", "5", "6", "7", ","] {
                            assert!(bar.contains(key), "{what}: no `{key}` in `{bar}`");
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn default_navigation_bars_are_unchanged() {
    let bento = rows(&sized(model(UiPreset::Bento, ""), 120, 40), 120, 40);
    assert!(
        bento[1].contains(
            " 1 Home   2 Today   3 Inbox   4 Tasks   5 Calendar   6 Feeds   7 Review   , Settings"
        ),
        "{}",
        bento[1]
    );
    let cockpit = rows(&sized(model(UiPreset::Cockpit, ""), 120, 40), 120, 40);
    assert!(
        cockpit[0].contains(
            " MUSTER   1:HOME  2:TODAY  3:INBOX  4:TASKS  5:CALENDAR  6:FEEDS  7:REVIEW  ,:SET"
        ),
        "{}",
        cockpit[0]
    );
}

#[test]
fn today_empty_hints_wrap_or_shorten_by_whole_keys() {
    for preset in [UiPreset::Rail, UiPreset::Bento, UiPreset::Cockpit] {
        for keys in ["", LONG_SCREEN_KEYS] {
            for (w, h) in [(80, 24), (120, 40)] {
                let mut m = sized(model(preset, keys), w, h);
                m.screen = Screen::Today;
                let out = rows(&m, w, h);
                let text = out.join("\n");
                let what = format!("{preset:?} {w}x{h} keys={}", !keys.is_empty());
                // The timeline's own hint ends with a whole `key label` pair.
                let events = out
                    .iter()
                    .find(|r| r.contains("No events"))
                    .unwrap_or_else(|| panic!("{what}: no empty-timeline hint\n{text}"));
                let hint = events[events.find("No events").unwrap()..]
                    .split('\u{2502}')
                    .next()
                    .unwrap()
                    .trim_end();
                assert!(
                    hint == "No events"
                        || hint.ends_with("add block")
                        || hint.ends_with("timeline"),
                    "{what}: timeline hint cut: `{hint}`"
                );
                // The task pane's keys are all shown, each label whole.
                for label in [" add", " timeline", " schedule"] {
                    assert!(text.contains(label), "{what}: `{label}` missing\n{text}");
                }
                for row in &out {
                    assert_no_cut_key(row, &what);
                }
            }
        }
    }
}

// ---- Cockpit screens hint -------------------------------------------------------------------

fn cockpit_hint_row(keys: &str) -> String {
    let mut m = sized(model(UiPreset::Cockpit, keys), 120, 40);
    m.screen = Screen::Today;
    rows(&m, 120, 40)[38].clone()
}

#[test]
fn cockpit_screens_hint_lists_only_bound_keys() {
    assert!(cockpit_hint_row("").contains(" 1-7 screens"));

    let one_unbound = cockpit_hint_row("[global]\nscreen_feeds = \"\"\n");
    assert!(one_unbound.contains(" 1-5 7 screens"), "{one_unbound}");
    assert!(!one_unbound.contains("1-7"), "{one_unbound}");

    let remapped = cockpit_hint_row(LONG_SCREEN_KEYS);
    assert!(remapped.contains(" alt-a..alt-g screens"), "{remapped}");
    assert!(!remapped.contains("alt-a-alt-g"), "{remapped}");

    // Whichever key is unbound, the rest is listed as at most two runs.
    for (unbound, want) in [
        ("home", "2-7"),
        ("today", "1 3-7"),
        ("inbox", "1 2 4-7"),
        ("tasks", "1-3 5-7"),
        ("calendar", "1-4 6 7"),
        ("feeds", "1-5 7"),
        ("review", "1-6"),
    ] {
        let row = cockpit_hint_row(&format!("[global]\nscreen_{unbound} = \"\"\n"));
        assert!(
            row.contains(&format!(" {want} screens")),
            "{unbound} unbound: `{row}`"
        );
    }

    // Keys with no pattern are left to the help overlay.
    let scattered = cockpit_hint_row(
        "[global]\nscreen_home = \"alt-h\"\nscreen_inbox = \"alt-i\"\nscreen_feeds = \"alt-f\"\n",
    );
    assert!(!scattered.contains("screens"), "{scattered}");
    assert!(scattered.contains("? help"), "{scattered}");
}

// ---- Merged hint line: essential keys -------------------------------------------------------

#[test]
fn busy_screens_always_show_help_quit_and_the_palette_key() {
    for preset in [UiPreset::Rail, UiPreset::Bento, UiPreset::Cockpit] {
        for screen in [Screen::Home, Screen::Calendar, Screen::Feeds] {
            for (w, h) in [(80, 24), (120, 40)] {
                let mut m = sized(model(preset, ""), w, h);
                m.screen = screen;
                let out = rows(&m, w, h);
                let hint_row = usize::from(h) - if preset == UiPreset::Cockpit { 2 } else { 1 };
                let line = &out[hint_row];
                let what = format!("{preset:?} {screen:?} {w}x{h}: `{line}`");
                assert!(line.contains("? help"), "{what}");
                assert!(line.contains(" quit"), "{what}");
                assert!(line.contains("ctrl-k "), "{what}");
                // The screen's own keys still lead the line.
                assert!(line.find("? help") > Some(10), "{what}");
            }
        }
    }
    // Below 80 columns the palette key is optional; help and quit stay.
    let mut m = sized(model(UiPreset::Rail, ""), 64, 24);
    m.screen = Screen::Calendar;
    let line = rows(&m, 64, 24)[23].clone();
    assert!(line.contains("? help") && line.contains("q quit"), "{line}");
}

/// A model with a running timer on a task called `title` and `others` more inbox tasks.
fn with_timer(m: Model, title: &str, others: u64) -> Model {
    let mut m = with_inbox(m, 0);
    let mut tasks = vec![task(1, title)];
    tasks.extend((2..2 + others).map(|i| task(i, "Buy milk")));
    let running = muster_core::TimeEntry {
        id: muster_core::TimeEntryId::new(),
        task_id: tasks[0].id,
        start: m.now_timestamp(),
        end: None,
        source: TimeEntrySource::Timer,
        note: None,
    };
    m.apply_snapshot(StoreSnapshot {
        tasks,
        running_timer: Some(running),
        data_version: 2,
        ..StoreSnapshot::default()
    });
    m.toasts.clear();
    m
}

/// Every primary screen (Review shows its picker) and every Settings tab.
fn screen_states() -> Vec<(Screen, SettingsTab)> {
    let mut states: Vec<_> = Screen::PRIMARY
        .into_iter()
        .map(|s| (s, SettingsTab::Appearance))
        .collect();
    states.extend(
        [
            SettingsTab::Appearance,
            SettingsTab::Workspaces,
            SettingsTab::HomeLayout,
            SettingsTab::Sync,
            SettingsTab::Ai,
        ]
        .map(|tab| (Screen::Settings, tab)),
    );
    states
}

/// The row that holds the hints.
fn hint_row(m: &Model, preset: UiPreset, w: u16, h: u16) -> String {
    let up = if preset == UiPreset::Cockpit { 2 } else { 1 };
    rows(m, w, h)[usize::from(h) - up].clone()
}

/// Help and quit on every screen; from 80 columns the palette key as well.
fn assert_global_keys(m: &mut Model, preset: UiPreset, w: u16, h: u16, what: &str) {
    for (screen, tab) in screen_states() {
        m.screen = screen;
        m.home.settings.tab = tab;
        let line = hint_row(m, preset, w, h);
        let what = format!("{preset:?} {screen:?} {tab:?} {w}x{h} {what}: `{line}`");
        assert!(line.contains("? help"), "{what}");
        assert!(line.contains(" quit"), "{what}");
        if w >= 80 {
            assert!(line.contains("ctrl-k "), "{what}");
        }
    }
}

const TITLE_44: &str = "Fix webhook retry backoff in payouts service";
const TITLE_100: &str = "Review the quarterly budget draft and send all of the comments back to finance before board meetings";
const TITLE_WIDE: &str = "\u{65e5}\u{672c}\u{8a9e}\u{306e}\u{3068}\u{3066}\u{3082}\u{9577}\u{3044}\u{540d}\u{524d}\u{306e}\u{4ed5}\u{4e8b}\u{3092}\u{4eca}\u{65e5}\u{4e2d}\u{306b}\u{7d42}\u{3048}\u{308b}\u{305f}\u{3081}\u{306e}\u{8a08}\u{753b}";

#[test]
fn a_running_timer_never_pushes_out_help_quit_or_the_palette_key() {
    assert_eq!((TITLE_44.len(), TITLE_100.len()), (44, 100));
    for preset in [UiPreset::Rail, UiPreset::Bento, UiPreset::Cockpit] {
        for title in ["Pay rent", TITLE_44, TITLE_100, TITLE_WIDE] {
            for (w, h) in [(60, 24), (80, 24), (120, 40)] {
                let mut m = with_timer(sized(model(preset, ""), w, h), title, 2);
                assert_global_keys(&mut m, preset, w, h, title);
            }
        }
    }
}

#[test]
fn counts_and_sync_errors_never_push_out_the_global_keys() {
    for preset in [UiPreset::Rail, UiPreset::Bento, UiPreset::Cockpit] {
        for (w, h) in [(60, 24), (80, 24), (120, 40)] {
            let mut m = with_timer(sized(model(preset, ""), w, h), TITLE_100, 1200);
            m.sync.health.failed = 128;
            m.scramble = true;
            assert_global_keys(&mut m, preset, w, h, "busy status");
            // The clock and the sync errors outlast the title and the counts.
            if w >= 80 && preset != UiPreset::Cockpit {
                let status = rows(&m, w, h)[usize::from(h) - 1].clone();
                assert!(status.contains("0:0"), "{status}");
                assert!(status.contains("128 sync errors"), "{status}");
            }
        }
    }
}

#[test]
fn the_timer_title_is_shortened_before_the_rest_of_the_status() {
    for preset in [UiPreset::Rail, UiPreset::Bento] {
        // With room for everything nothing is shortened.
        let mut m = with_timer(sized(model(preset, ""), 160, 40), TITLE_44, 2);
        m.screen = Screen::Tasks;
        let line = hint_row(&m, preset, 160, 40);
        assert!(
            line.contains(&format!("{TITLE_44} \u{b7} 3 open \u{b7} 3 inbox  ")),
            "{line}"
        );

        for (icons, ellipsis) in [(IconSet::Unicode, '\u{2026}'), (IconSet::Ascii, '~')] {
            for title in [TITLE_44, TITLE_WIDE] {
                let mut m = with_timer(sized(model(preset, ""), 80, 24), title, 2);
                m.glyphs = muster_tui::Glyphs::new(icons);
                m.screen = Screen::Tasks;
                let line = hint_row(&m, preset, 80, 24);
                let (status, hints) = line.split_once("ctrl-k").expect("palette key");
                assert!(status.contains(ellipsis), "{line}");
                assert!(status.contains("3 open"), "{line}");
                // A wide character that does not fit leaves one more blank cell.
                assert!(
                    status.ends_with("3 inbox  ") || status.ends_with("3 inbox   "),
                    "{line}"
                );
                assert_eq!(hints, " cmd  ? help  q quit", "{line}");
            }
        }
    }
}

#[test]
fn screen_mode_keys_stay_next_to_the_global_keys() {
    for preset in [UiPreset::Rail, UiPreset::Bento] {
        let mut m = with_timer(sized(model(preset, ""), 80, 24), TITLE_100, 2);
        for (screen, keys) in [
            (Screen::Review, "s shutdown  w weekly"),
            (Screen::Feeds, "tab/h/l pane"),
            (Screen::Settings, "h/l [ ] tab"),
        ] {
            m.screen = screen;
            let line = hint_row(&m, preset, 80, 24);
            assert!(line.contains(keys), "{preset:?} {screen:?}: `{line}`");
            assert!(line.contains("0:0"), "{preset:?} {screen:?}: `{line}`");
        }
    }
}

#[test]
fn help_and_quit_outrank_the_mode_keys_when_not_all_fit() {
    let mut m = sized(model(UiPreset::Rail, ""), 30, 24);
    m.screen = Screen::Review;
    let line = hint_row(&m, UiPreset::Rail, 30, 24);
    assert_eq!(line.trim(), "s shutdown  ? help  q quit");
}

// ---- ASCII icons, live ----------------------------------------------------------------------

/// Settings > Appearance > Icons: unicode -> ascii.
fn pick_ascii_icons(m: &mut Model, now: Instant) {
    m.screen = Screen::Settings;
    m.home.settings.tab = SettingsTab::Appearance;
    m.home.settings.appearance_row = 2;
    m.update(Message::Key(code(KeyCode::Enter)), now);
    assert_eq!(m.glyphs.icon_set, IconSet::Ascii);
}

#[test]
fn toast_on_screen_turns_ascii_when_ascii_icons_are_picked() {
    let mut m = sized(model(UiPreset::Rail, ""), 100, 30);
    let now = Instant::now();
    m.update(
        Message::Db(DbResponse::RolloverApplied {
            snapshot: StoreSnapshot::default(),
            rolled: 2,
        }),
        now,
    );
    assert!(rows(&m, 100, 30).join("\n").contains('\u{21bb}'));
    pick_ascii_icons(&mut m, now);
    let text = rows(&m, 100, 30).join("\n");
    assert!(
        text.contains(">> Rolled 2 task(s) forward to today"),
        "{text}"
    );
    assert!(text.is_ascii(), "non-ASCII left on screen\n{text}");
}

#[test]
fn ascii_icons_leave_the_text_of_a_title_in_a_toast_alone() {
    // Characters that Muster also uses as glyphs.
    let title = "Q1 \u{b7} plan \u{2014} v2 \u{2192} v3 \u{d7}2 \u{21bb} caf\u{e9}\u{2026}";
    let now = Instant::now();
    let mut m = sized(model(UiPreset::Rail, ""), 120, 40);
    m.push_toast(
        ToastLevel::Success,
        format!("Added subtask #3 {title}{UNDO_HINT}"),
        now,
    );
    pick_ascii_icons(&mut m, now);
    let want = format!("Added subtask #3 {title} - u undo");
    assert_eq!(m.toasts[0].message, want);
    let text = rows(&m, 120, 40).join("\n");
    assert!(text.contains(&want), "{text}");
}

/// Muster's glyphs and the user's own characters in one message: only the glyphs change.
#[test]
fn ascii_icons_change_only_the_glyphs_around_a_title() {
    let title = "Plan \u{b7} \u{2192} \u{2022} caf\u{e9}";
    let now = Instant::now();
    let mut ws = muster_core::Workspace::new(
        title,
        "side-gig",
        muster_core::WorkspaceKind::Personal,
        None,
        Timestamp::now(),
    )
    .unwrap();
    ws.id = muster_core::WorkspaceId::default();
    for (scramble, before, after) in [
        (false, title.to_owned(), title.to_owned()),
        (
            true,
            "\u{2022}\u{2022}\u{2022}\u{2022} \u{b7} \u{2192} \u{2022} \u{2022}\u{2022}\u{2022}\u{2022}".to_owned(),
            "**** \u{b7} \u{2192} \u{2022} ****".to_owned(),
        ),
    ] {
        let mut m = sized(model(UiPreset::Rail, ""), 120, 40);
        m.workspaces = vec![ws.clone()];
        m.scramble = scramble;
        m.update(Message::Key(key('@')), now);
        m.update(Message::Key(code(KeyCode::Down)), now);
        m.update(Message::Key(code(KeyCode::Enter)), now);
        assert_eq!(last_toast(&m), format!("Context: {before}"));
        pick_ascii_icons(&mut m, now);
        assert_eq!(m.toasts[0].message, format!("Context: {after}"));
    }
}

// ---- Settings prompt and its error toast ----------------------------------------------------

#[test]
fn invalid_work_hours_toast_leaves_the_prompt_visible_at_80x24() {
    for preset in [UiPreset::Rail, UiPreset::Bento, UiPreset::Cockpit] {
        let now = Instant::now();
        let mut m = sized(model(preset, ""), 80, 24);
        let ws = muster_core::Workspace::new(
            "Side Gig",
            "side-gig",
            muster_core::WorkspaceKind::Personal,
            None,
            m.now_timestamp(),
        )
        .unwrap();
        m.home.settings.ws_selected = Some(ws.id);
        m.workspaces = vec![ws];
        m.screen = Screen::Settings;
        m.home.settings.tab = SettingsTab::Workspaces;
        m.home.settings.ws_field = Some(3);
        m.update(Message::Key(code(KeyCode::Enter)), now);
        assert!(m.home.settings.input.is_some(), "{preset:?}: prompt opened");
        m.update(
            Message::Key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL)),
            now,
        );
        for c in "25:00-26:00".chars() {
            m.update(Message::Key(key(c)), now);
        }
        m.update(Message::Key(code(KeyCode::Enter)), now);

        assert!(m.home.settings.input.is_some(), "{preset:?}: prompt stays");
        let out = rows(&m, 80, 24);
        let text = out.join("\n");
        let prompt = out
            .iter()
            .find(|r| r.contains("Work hours Mon-Fri"))
            .unwrap_or_else(|| panic!("{preset:?}: prompt row hidden\n{text}"));
        assert!(
            prompt.contains("(empty = inherit): 25:00-26:00_"),
            "{preset:?}: input covered: `{prompt}`\n{text}"
        );
        assert!(
            text.contains("Work hours: invalid time `25:00`"),
            "{preset:?}: toast missing\n{text}"
        );
    }
}

// ---- Settings, AI tab -----------------------------------------------------------------------

#[test]
fn slash_does_nothing_on_the_ai_tab() {
    for (keys, filter) in [("", key('/')), ("[global]\nfilter = \"alt-/\"\n", alt('/'))] {
        let now = Instant::now();
        let mut m = sized(model(UiPreset::Rail, keys), 120, 40);
        m.screen = Screen::Settings;
        m.home.settings.tab = SettingsTab::Ai;
        for ev in [filter, key('/')] {
            let fx = m.update(Message::Key(ev), now);
            assert!(fx.is_empty(), "{fx:?}");
            assert!(
                matches!(m.overlay, Overlay::None),
                "an overlay opened: {:?}",
                m.overlay
            );
            assert!(!m.home.settings.search.is_visible());
        }
        assert_eq!(m.home.settings.tab, SettingsTab::Ai);
        // The filter key still opens the search on the list tabs.
        m.home.settings.tab = SettingsTab::Appearance;
        m.update(Message::Key(key('/')), now);
        assert!(m.home.settings.search.is_visible());
    }
}

// ---- Notifications --------------------------------------------------------------------------

fn github_account() -> SyncAccount {
    SyncAccount {
        provider: "github".to_owned(),
        account_id: "gh".to_owned(),
        label: None,
        enabled: true,
        push_status: false,
        push_worklogs: false,
        auth_state: AuthState::Unknown,
        last_pull_at: None,
        last_full_at: None,
        last_push_at: None,
        last_success_at: None,
        rate_limited_until: None,
        last_error: None,
        updated_at: Timestamp::now(),
    }
}

fn notifications_footer(m: &Model) -> String {
    rows(m, 100, 30)
        .into_iter()
        .rev()
        .find(|r| r.contains("Esc close") && r.contains("j/k scroll"))
        .expect("notifications footer")
}

#[test]
fn notifications_footer_names_sync_only_with_a_github_account() {
    let mut m = sized(model(UiPreset::Rail, ""), 100, 30);
    m.overlay = Overlay::Notifications(NotificationsState::default());
    let footer = notifications_footer(&m);
    assert!(!footer.contains("sync"), "{footer}");
    assert!(footer.contains("R refresh"), "{footer}");

    m.sync.health.accounts.push(github_account());
    assert!(m.github_configured());
    let footer = notifications_footer(&m);
    assert!(footer.contains("R sync & refresh"), "{footer}");

    // A remapped refresh key is the only one shown, and it works in the modal.
    let mut m = sized(
        model(UiPreset::Rail, "[global]\nrefresh = \"alt-r\"\n"),
        100,
        30,
    );
    m.overlay = Overlay::Notifications(NotificationsState::default());
    m.sync.health.accounts.push(github_account());
    let footer = notifications_footer(&m);
    assert!(footer.contains("alt-r sync & refresh"), "{footer}");
    let text = rows(&m, 100, 30).join("\n");
    assert_eq!(text.matches("refresh").count(), 1, "{text}");
    let fx = m.update(Message::Key(alt('r')), Instant::now());
    assert!(
        fx.iter()
            .any(|c| matches!(c, EffectCmd::Db(DbRequest::LoadSnapshot))),
        "{fx:?}"
    );
}

#[test]
fn notifications_scroll_follows_a_window_that_grows() {
    let now = Instant::now();
    let mut m = sized(model(UiPreset::Rail, ""), 100, 20);
    m.fired_reminders = (0..40)
        .map(|i| NotificationLogEntry {
            key: format!("brief:{i}"),
            kind: "daily_brief".to_owned(),
            fired_at: Timestamp::from_second(1_797_408_000 + i).unwrap(),
            title: None,
        })
        .collect();
    m.overlay = Overlay::Notifications(NotificationsState::default());
    let scroll = |m: &Model| match &m.overlay {
        Overlay::Notifications(s) => s.scroll,
        other => panic!("modal closed: {other:?}"),
    };
    for _ in 0..200 {
        m.update(Message::Key(key('j')), now);
    }
    let small_max = view::notifications::max_scroll(&m);
    assert_eq!(scroll(&m), small_max);

    m.update(Message::Resize(100, 40), now);
    let big_max = view::notifications::max_scroll(&m);
    assert!(big_max < small_max);
    assert_eq!(scroll(&m), big_max, "scroll re-clamped on resize");
    // The last page is full, and `k` moves on the first press.
    let out = rows(&m, 100, 40);
    let footer_row = out.iter().rposition(|r| r.contains("Esc close")).unwrap();
    assert!(
        out[footer_row - 1].contains("[brief]"),
        "blank row above the footer:\n{}",
        out.join("\n")
    );
    m.update(Message::Key(key('k')), now);
    assert_eq!(scroll(&m), big_max - 1);
}
