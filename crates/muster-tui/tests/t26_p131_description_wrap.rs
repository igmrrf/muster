//! Ticket 26 P-131 (user report): the Task Detail description editor soft-wraps long lines by
//! word instead of scrolling one long line sideways.
//!
//! - The editor wraps at every pane width (render-only: the saved value has no soft breaks).
//! - Cursor movement (left/right/up/down, home/end) works across wrapped rows.
//! - Text taller than the pane scrolls vertically and keeps the cursor row in view.
//! - Wide characters (CJK, emoji) wrap without overflowing the pane.
//!
//! Snapshots of the editor at `80x24`, `120x40`, `200x60` x Dark (`dusk`) / Light on the
//! default `rail` preset.

use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use jiff::Timestamp;
use muster_core::config::{IconSet, UiPreset};
use muster_core::{
    AuditActor, DisplayId, MusterConfig, Task, TaskStatus, Workspace, WorkspaceKind,
};
use muster_store::{DEFAULT_WORKSPACE_SLUG, NewTask, Store, TasksRepo, WorkspacesRepo};
use muster_tui::{
    ColorCapability, DbRequest, DbWorker, DetailField, DetailState, EffectCmd, FocusPane, Message,
    Model, Screen, StoreSnapshot, view,
};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::layout::Rect;
use unicode_width::UnicodeWidthStr;

const SENTENCE: &str = "Call the landlord about the boiler service, then collect the spare keys \
from the agency and drop the signed lease at the post office before noon on Friday";

fn key(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
}

fn code(c: KeyCode) -> KeyEvent {
    KeyEvent::new(c, KeyModifiers::NONE)
}

fn ctrl(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
}

fn ref_ts() -> Timestamp {
    // 2026-12-15T09:12:00Z
    Timestamp::from_second(1_797_325_920).unwrap()
}

/// In-memory model on the Tasks screen with one task whose detail pane is open on the
/// Description field (not yet editing).
fn fixture(theme: &str, description: &str) -> Model {
    let mut cfg = MusterConfig::default();
    cfg.config.ui.preset = UiPreset::Rail;
    cfg.config.ui.theme = theme.to_owned();
    cfg.config.ui.icons = IconSet::Unicode;
    cfg.config.ui.animations = false;
    let mut model = Model::new(cfg, None, ColorCapability::TrueColor, Instant::now());
    model.reference_now = Some(ref_ts());
    model.clock_label = "Tue 15 Dec 09:12".to_owned();
    model.sync_status = "local".to_owned();
    model.last_rollover_date = Some(model.today_date());
    let ws = Workspace::new(
        "Personal",
        "personal",
        WorkspaceKind::Personal,
        None,
        ref_ts(),
    )
    .unwrap();
    let mut task = Task::new(
        DisplayId::new(1).unwrap(),
        "Sort out the flat move",
        ws.id,
        ref_ts(),
    )
    .unwrap();
    task.status = TaskStatus::Next;
    task.description = description.to_owned();
    model.apply_snapshot(StoreSnapshot {
        workspaces: vec![ws],
        tasks: vec![task.clone()],
        data_version: 1,
        ..StoreSnapshot::default()
    });
    model.toasts.clear();
    model.screen = Screen::Tasks;
    let mut detail = DetailState::for_task(&task);
    detail.field_idx = DetailField::ALL
        .iter()
        .position(|f| *f == DetailField::Description)
        .unwrap();
    model.detail = Some(detail);
    model.focus = FocusPane::Secondary;
    model
}

fn press(m: &mut Model, ev: KeyEvent) -> Vec<EffectCmd> {
    m.update(Message::Key(ev), Instant::now())
}

/// Type `text` one key at a time, rendering at `w`x`h` after each key as the runtime does (the
/// editor learns its width from the last render).
fn type_rendered(m: &mut Model, text: &str, w: u16, h: u16) {
    for ch in text.chars() {
        press(m, key(ch));
        render_buf(m, w, h);
    }
}

fn render_buf(model: &Model, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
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

/// Render only the editor widget into a `width`x`height` area and return its rows (wide-char
/// continuation cells skipped, trailing blanks trimmed).
fn editor_rows(detail: &DetailState, width: u16, height: u16) -> Vec<String> {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| frame.render_widget(&detail.textarea, Rect::new(0, 0, width, height)))
        .unwrap();
    let buf = terminal.backend().buffer();
    (0..height)
        .map(|y| {
            let mut row = String::new();
            let mut x = 0;
            while x < width {
                let sym = buf[(x, y)].symbol();
                row.push_str(sym);
                x += u16::try_from(UnicodeWidthStr::width(sym).max(1)).unwrap();
            }
            row.trim_end().to_owned()
        })
        .collect()
}

fn detail(m: &Model) -> &DetailState {
    m.detail.as_ref().expect("detail open")
}

#[test]
fn p131_description_editor_soft_wraps_by_word() {
    let m = fixture("dusk", SENTENCE);
    assert_eq!(
        detail(&m).textarea.wrap_mode(),
        tui_textarea::WrapMode::Word
    );
    // Every row fits the pane and the rows rebuild the text (word wrap drops only the break
    // spaces), at narrow and wide widths.
    for width in [20u16, 37, 76, 118] {
        let rows = editor_rows(detail(&m), width, 30);
        let used: Vec<&String> = rows.iter().filter(|r| !r.is_empty()).collect();
        assert!(used.len() > 1 || width > 118, "{width}: wraps: {rows:?}");
        for r in &used {
            assert!(
                UnicodeWidthStr::width(r.as_str()) <= usize::from(width),
                "{width}: {r:?}"
            );
            assert!(!r.starts_with(' '), "{width}: breaks at a word: {r:?}");
        }
        let joined = used
            .iter()
            .map(|r| r.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        assert_eq!(joined, SENTENCE, "{width}");
    }
}

#[test]
fn p131_typing_past_the_pane_width_wraps_and_keeps_the_first_words_visible() {
    for (w, h) in [(80u16, 24u16), (120, 40), (200, 60)] {
        let mut m = fixture("dusk", "");
        press(&mut m, code(KeyCode::Enter));
        assert!(detail(&m).editing_description);
        type_rendered(&mut m, SENTENCE, w, h);
        let out = render_buf(&m, w, h);
        assert!(out.contains("Call the landlord"), "{w}x{h}:\n{out}");
        assert!(out.contains("Friday"), "{w}x{h}:\n{out}");
        // Still one logical line: the wrap is visual only.
        assert_eq!(detail(&m).textarea.lines().len(), 1);
    }
}

#[test]
fn p131_cursor_moves_across_wrapped_rows() {
    let mut m = fixture("dusk", "");
    press(&mut m, code(KeyCode::Enter));
    type_rendered(&mut m, SENTENCE, 80, 24);
    let len = SENTENCE.chars().count();
    assert_eq!(detail(&m).textarea.cursor(), (0, len));

    // Up moves one wrapped row up inside the same logical line.
    press(&mut m, code(KeyCode::Up));
    render_buf(&m, 80, 24);
    let (row, up_col) = detail(&m).textarea.cursor();
    assert_eq!(row, 0);
    assert!(up_col < len, "up moved to an earlier wrapped row: {up_col}");
    // Down returns to the last wrapped row.
    press(&mut m, code(KeyCode::Down));
    render_buf(&m, 80, 24);
    assert!(detail(&m).textarea.cursor().1 > up_col);

    // Home / End go to the start / end of the logical line.
    press(&mut m, code(KeyCode::Home));
    render_buf(&m, 80, 24);
    assert_eq!(detail(&m).textarea.cursor(), (0, 0));
    press(&mut m, code(KeyCode::End));
    render_buf(&m, 80, 24);
    assert_eq!(detail(&m).textarea.cursor(), (0, len));

    // Down from the first row lands on the start of the second wrapped row; Left crosses
    // back over the soft break, Right crosses forward again.
    press(&mut m, code(KeyCode::Home));
    render_buf(&m, 80, 24);
    press(&mut m, code(KeyCode::Down));
    render_buf(&m, 80, 24);
    let (_, second) = detail(&m).textarea.cursor();
    assert!(second > 0 && second < len, "{second}");
    press(&mut m, code(KeyCode::Left));
    render_buf(&m, 80, 24);
    assert_eq!(detail(&m).textarea.cursor(), (0, second - 1));
    press(&mut m, code(KeyCode::Right));
    render_buf(&m, 80, 24);
    assert_eq!(detail(&m).textarea.cursor(), (0, second));
    // Typing in the middle keeps one logical line.
    press(&mut m, key('X'));
    render_buf(&m, 80, 24);
    assert_eq!(detail(&m).textarea.lines().len(), 1);
    assert_eq!(
        detail(&m).textarea.lines()[0].chars().nth(second),
        Some('X')
    );
}

#[test]
fn p131_long_text_scrolls_vertically_to_the_cursor() {
    // 300 numbered words: far more wrapped rows than the 80x24 editor shows.
    let words: Vec<String> = (1..=300).map(|n| format!("w{n:03}")).collect();
    let long = words.join(" ");
    let mut m = fixture("dusk", "");
    press(&mut m, code(KeyCode::Enter));
    type_rendered(&mut m, &long, 80, 24);
    let out = render_buf(&m, 80, 24);
    let visible = |out: &str| words.iter().filter(|w| out.contains(w.as_str())).count();
    // The cursor row (the last word) is in view, the first rows scrolled off the top, and the
    // pane shows many wrapped rows at once (not one sideways-scrolled row).
    assert!(out.contains("w300"), "cursor row in view:\n{out}");
    assert!(!out.contains("w001"), "scrolled vertically:\n{out}");
    assert!(
        visible(&out) >= 60,
        "{} words visible:\n{out}",
        visible(&out)
    );
    // Home goes back to the start of the line and scrolls up again.
    press(&mut m, code(KeyCode::Home));
    render_buf(&m, 80, 24);
    let out = render_buf(&m, 80, 24);
    assert!(out.contains("w001"), "{out}");
    assert!(!out.contains("w300"), "{out}");
    assert!(visible(&out) >= 60, "{out}");
}

#[test]
fn p131_wide_characters_wrap_without_overflow() {
    let text = "東京タワーの点検予約を来週の火曜日に入れて、鍵を受け取ってから管理会社に連絡する 🚚📦🔑 then confirm the 引っ越し date";
    let m = fixture("dusk", text);
    for width in [11u16, 20, 37] {
        let rows = editor_rows(detail(&m), width, 30);
        let used: Vec<&String> = rows.iter().filter(|r| !r.is_empty()).collect();
        for r in &used {
            assert!(
                UnicodeWidthStr::width(r.as_str()) <= usize::from(width),
                "{width}: row overflows: {r:?}"
            );
        }
        // Nothing is lost: the rows hold every non-space character in order.
        let squash = |s: &str| s.chars().filter(|c| !c.is_whitespace()).collect::<String>();
        let got: String = used.iter().map(|r| squash(r)).collect();
        assert_eq!(got, squash(text), "{width}: {used:?}");
    }
}

#[test]
fn p131_saved_description_has_no_soft_breaks() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("muster.db");
    {
        let mut store = Store::open(&path).unwrap();
        let ws = WorkspacesRepo::get_by_slug(store.connection(), DEFAULT_WORKSPACE_SLUG)
            .unwrap()
            .unwrap()
            .id;
        let mut input = NewTask::new("Sort out the flat move", ws);
        input.status = TaskStatus::Next;
        store
            .batch(AuditActor::User, Timestamp::now(), |b| {
                TasksRepo::create(b, input)
            })
            .unwrap();
    }
    let db = DbWorker::spawn_path(path.clone()).unwrap();
    let mut m = Model::new(
        MusterConfig::default(),
        None,
        ColorCapability::TrueColor,
        Instant::now(),
    );
    db.send(DbRequest::LoadSnapshot);
    let resp = db.recv_timeout(Duration::from_secs(5)).unwrap();
    m.update(Message::Db(resp), Instant::now());
    m.screen = Screen::Tasks;
    let task = m.tasks[0].clone();
    let mut d = DetailState::for_task(&task);
    d.field_idx = DetailField::ALL
        .iter()
        .position(|f| *f == DetailField::Description)
        .unwrap();
    m.detail = Some(d);
    m.focus = FocusPane::Secondary;

    let typed = format!("{SENTENCE} 東京タワー 🚚");
    press(&mut m, code(KeyCode::Enter));
    type_rendered(&mut m, &typed, 80, 24);
    let cmds = press(&mut m, ctrl('s'));
    assert!(!detail(&m).editing_description);
    for cmd in cmds {
        if let EffectCmd::Db(req) = cmd {
            db.send(req);
            let resp = db.recv_timeout(Duration::from_secs(5)).unwrap();
            m.update(Message::Db(resp), Instant::now());
        }
    }
    db.send(DbRequest::Shutdown);
    let store = Store::open(&path).unwrap();
    let saved: String = store
        .connection()
        .query_row("SELECT description FROM tasks", [], |r| r.get(0))
        .unwrap();
    assert_eq!(saved, typed, "DB value equals the typed text");
    assert!(!saved.contains('\n'));

    // Reopening shows the saved text wrapped again.
    let task = m.tasks[0].clone();
    let reopened = DetailState::for_task(&task);
    assert_eq!(reopened.description_text(), typed);
    assert_eq!(reopened.textarea.wrap_mode(), tui_textarea::WrapMode::Word);
}

macro_rules! wrap_snap {
    ($name:ident, $theme:literal, $w:literal, $h:literal) => {
        #[test]
        fn $name() {
            let mut m = fixture($theme, "");
            press(&mut m, code(KeyCode::Enter));
            type_rendered(&mut m, SENTENCE, $w, $h);
            let out = render_buf(&m, $w, $h);
            insta::assert_snapshot!(muster_tui::snapshot::styled(out));
        }
    };
}

wrap_snap!(p131_description_wrap_80x24_dusk, "dusk", 80, 24);
wrap_snap!(p131_description_wrap_80x24_light, "light", 80, 24);
wrap_snap!(p131_description_wrap_120x40_dusk, "dusk", 120, 40);
wrap_snap!(p131_description_wrap_120x40_light, "light", 120, 40);
wrap_snap!(p131_description_wrap_200x60_dusk, "dusk", 200, 60);
wrap_snap!(p131_description_wrap_200x60_light, "light", 200, 60);
