//! Ticket 15 `insta` snapshots: the header sync indicator once the TUI is connected to
//! `muster daemon` (`daemon` instead of `local`) at `80x24`, `120x40`, `200x60` x Dark (`dusk`) /
//! Light on the default `rail` preset.

use std::time::Instant;

use jiff::Timestamp;
use muster_core::config::{IconSet, UiPreset};
use muster_core::{DisplayId, MusterConfig, Task, TaskStatus, Workspace, WorkspaceKind};
use muster_tui::daemon_link::LinkEvent;
use muster_tui::{ColorCapability, Message, Model, Screen, StoreSnapshot, view};
use ratatui::Terminal;
use ratatui::backend::TestBackend;

/// 2026-12-15T09:12:00Z.
const REF: i64 = 1_797_325_920;

fn fixture(theme: &str) -> Model {
    let ts = Timestamp::from_second(REF).unwrap();
    let mut cfg = MusterConfig::default();
    cfg.config.ui.preset = UiPreset::Rail;
    cfg.config.ui.theme = theme.to_owned();
    cfg.config.ui.icons = IconSet::Unicode;
    cfg.config.ui.animations = false;
    let now = Instant::now();
    let mut model = Model::new(cfg, None, ColorCapability::TrueColor, now);
    model.reference_now = Some(ts);
    model.clock_label = "Mon 15 Dec 09:12".to_owned();
    let ws = Workspace::new("Acme Corp", "acme", WorkspaceKind::Company, None, ts).unwrap();
    let mut t1 = Task::new(DisplayId::new(1).unwrap(), "Review daemon PR", ws.id, ts).unwrap();
    t1.status = TaskStatus::Next;
    let t2 = Task::new(DisplayId::new(2).unwrap(), "Added from the CLI", ws.id, ts).unwrap();
    model.apply_snapshot(StoreSnapshot {
        workspaces: vec![ws],
        tasks: vec![t1, t2],
        data_version: 1,
        ..StoreSnapshot::default()
    });
    model.screen = Screen::Tasks;
    let _ = model.update(
        Message::Daemon(LinkEvent::Status {
            connected: true,
            lease_held: false,
        }),
        now,
    );
    model.toasts.clear();
    model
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

macro_rules! daemon_snap {
    ($name:ident, $theme:literal, $w:literal, $h:literal) => {
        #[test]
        fn $name() {
            let m = fixture($theme);
            assert_eq!(m.sync_status, "daemon");
            assert!(!m.daemon.lease_held);
            let out = render_buf(&m, $w, $h);
            assert!(out.contains("daemon"), "header shows the daemon indicator");
            assert!(out.contains("Added from the CLI"));
            insta::assert_snapshot!(muster_tui::snapshot::styled(out));
        }
    };
}

daemon_snap!(daemon_connected_80x24_dusk, "dusk", 80, 24);
daemon_snap!(daemon_connected_80x24_light, "light", 80, 24);
daemon_snap!(daemon_connected_120x40_dusk, "dusk", 120, 40);
daemon_snap!(daemon_connected_120x40_light, "light", 120, 40);
daemon_snap!(daemon_connected_200x60_dusk, "dusk", 200, 60);
daemon_snap!(daemon_connected_200x60_light, "light", 200, 60);
