//! `insta` snapshots: the 4-step first-run onboarding wizard at `80x24`, `120x40`, `200x60` x
//! Dark (`dusk`) / Light on the default `rail` preset, plus `mr`-taken, `--no-shell`, and
//! ASCII-icon variants.

use std::path::PathBuf;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use jiff::Timestamp;
use muster_core::MusterConfig;
use muster_core::config::{IconSet, UiPreset};
use muster_tui::onboarding::{ExistingData, OnboardingEnv, OnboardingState, OnboardingStep};
use muster_tui::shell_setup::{EnvSignal, GhSignal, MrStatus, ShellKind, ShellProbe};
use ratatui::Terminal;
use ratatui::backend::TestBackend;

fn env(mr: MrStatus) -> OnboardingEnv {
    OnboardingEnv {
        probe: ShellProbe {
            shell: Some(ShellKind::Zsh),
            rc_path: Some(PathBuf::from("/home/user/.zshrc")),
            mr,
            block_installed: false,
            rc_display: "~/.zshrc".to_owned(),
        },
        ai_keys: vec![
            EnvSignal {
                name: "ANTHROPIC_API_KEY".to_owned(),
                present: true,
            },
            EnvSignal {
                name: "OPENAI_API_KEY".to_owned(),
                present: false,
            },
        ],
        gh: GhSignal {
            binary: Some(PathBuf::from("/usr/local/bin/gh")),
            hosts_file: true,
        },
        no_shell: false,
        existing_config: false,
        force: false,
        // 2026-12-15T09:00:00Z (a Tuesday in UTC) keeps chips deterministic.
        now: Some(Timestamp::from_second(1_797_325_200).unwrap()),
        existing: ExistingData::default(),
        opens_home: true,
    }
}

fn state(theme: &str, step: OnboardingStep) -> OnboardingState {
    let mut cfg = MusterConfig::default();
    cfg.config.ui.preset = UiPreset::Rail;
    cfg.config.ui.theme = theme.to_owned();
    cfg.config.ui.icons = IconSet::Unicode;
    let mut s = OnboardingState::new(&cfg, env(MrStatus::Free));
    if step != OnboardingStep::Appearance {
        // Drive real keys so the snapshots show state reached through the state machine.
        s.handle_key(key(KeyCode::Enter));
        for c in "Acme Corp".chars() {
            s.handle_key(key(KeyCode::Char(c)));
        }
        s.handle_key(key(KeyCode::Enter));
    }
    if matches!(step, OnboardingStep::Shell | OnboardingStep::FirstTask) {
        s.handle_key(key(KeyCode::Enter));
        s.handle_key(key(KeyCode::Char(' ')));
    }
    if step == OnboardingStep::FirstTask {
        s.handle_key(key(KeyCode::Enter));
    }
    assert_eq!(s.step, step);
    s
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn render(s: &mut OnboardingState, w: u16, h: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
    terminal
        .draw(|f| muster_tui::view::onboarding::render(f, s))
        .unwrap();
    let buf = terminal.backend().buffer();
    muster_tui::snapshot::remember(buf);
    let mut out = String::new();
    for y in 0..h {
        for x in 0..w {
            out.push_str(buf[(x, y)].symbol());
        }
        if y + 1 < h {
            out.push('\n');
        }
    }
    out
}

macro_rules! step_snap {
    ($name:ident, $step:expr, $theme:literal, $w:literal, $h:literal, $needle:literal) => {
        #[test]
        fn $name() {
            let mut s = state($theme, $step);
            let out = render(&mut s, $w, $h);
            assert!(out.contains($needle), "missing {:?}:\n{out}", $needle);
            assert!(out.contains("esc"), "skip hint missing");
            insta::assert_snapshot!(muster_tui::snapshot::styled(out));
        }
    };
}

use OnboardingStep::{Appearance, FirstTask, Shell, Workspaces};

step_snap!(
    step1_appearance_80x24_dusk,
    Appearance,
    "dusk",
    80,
    24,
    "Live preview"
);
step_snap!(
    step1_appearance_80x24_light,
    Appearance,
    "light",
    80,
    24,
    "Live preview"
);
step_snap!(
    step1_appearance_120x40_dusk,
    Appearance,
    "dusk",
    120,
    40,
    "Live preview"
);
step_snap!(
    step1_appearance_120x40_light,
    Appearance,
    "light",
    120,
    40,
    "Live preview"
);
step_snap!(
    step1_appearance_200x60_dusk,
    Appearance,
    "dusk",
    200,
    60,
    "Live preview"
);
step_snap!(
    step1_appearance_200x60_light,
    Appearance,
    "light",
    200,
    60,
    "Live preview"
);

step_snap!(
    step2_workspaces_80x24_dusk,
    Workspaces,
    "dusk",
    80,
    24,
    "Acme Corp"
);
step_snap!(
    step2_workspaces_80x24_light,
    Workspaces,
    "light",
    80,
    24,
    "Acme Corp"
);
step_snap!(
    step2_workspaces_120x40_dusk,
    Workspaces,
    "dusk",
    120,
    40,
    "Acme Corp"
);
step_snap!(
    step2_workspaces_120x40_light,
    Workspaces,
    "light",
    120,
    40,
    "Acme Corp"
);
step_snap!(
    step2_workspaces_200x60_dusk,
    Workspaces,
    "dusk",
    200,
    60,
    "Acme Corp"
);
step_snap!(
    step2_workspaces_200x60_light,
    Workspaces,
    "light",
    200,
    60,
    "Acme Corp"
);

step_snap!(
    step3_shell_80x24_dusk,
    Shell,
    "dusk",
    80,
    24,
    "alias mr=muster"
);
step_snap!(
    step3_shell_80x24_light,
    Shell,
    "light",
    80,
    24,
    "alias mr=muster"
);
step_snap!(
    step3_shell_120x40_dusk,
    Shell,
    "dusk",
    120,
    40,
    "alias mr=muster"
);
step_snap!(
    step3_shell_120x40_light,
    Shell,
    "light",
    120,
    40,
    "alias mr=muster"
);
step_snap!(
    step3_shell_200x60_dusk,
    Shell,
    "dusk",
    200,
    60,
    "alias mr=muster"
);
step_snap!(
    step3_shell_200x60_light,
    Shell,
    "light",
    200,
    60,
    "alias mr=muster"
);

step_snap!(
    step4_first_task_80x24_dusk,
    FirstTask,
    "dusk",
    80,
    24,
    "Learn Muster shortcuts @personal #muster today"
);
step_snap!(
    step4_first_task_80x24_light,
    FirstTask,
    "light",
    80,
    24,
    "Learn Muster shortcuts @personal #muster today"
);
step_snap!(
    step4_first_task_120x40_dusk,
    FirstTask,
    "dusk",
    120,
    40,
    "[#muster]"
);
step_snap!(
    step4_first_task_120x40_light,
    FirstTask,
    "light",
    120,
    40,
    "[#muster]"
);
step_snap!(
    step4_first_task_200x60_dusk,
    FirstTask,
    "dusk",
    200,
    60,
    "[@personal]"
);
step_snap!(
    step4_first_task_200x60_light,
    FirstTask,
    "light",
    200,
    60,
    "[@personal]"
);

#[test]
fn step3_mr_taken_shows_copy_paste_only_120x40_dusk() {
    let mut cfg = MusterConfig::default();
    cfg.config.ui.icons = IconSet::Unicode;
    let mut s = OnboardingState::new(
        &cfg,
        env(MrStatus::Binary(PathBuf::from("/usr/local/bin/mr"))),
    );
    s.step = OnboardingStep::Shell;
    let out = render(&mut s, 120, 40);
    assert!(out.contains("taken by /usr/local/bin/mr"));
    assert!(out.contains("alias mst=muster"));
    assert!(!out.contains("[ ] Add to"));
    insta::assert_snapshot!(muster_tui::snapshot::styled(out));
}

#[test]
fn step3_no_shell_120x40_light() {
    let mut cfg = MusterConfig::default();
    cfg.config.ui.theme = "light".to_owned();
    cfg.config.ui.icons = IconSet::Unicode;
    let mut e = env(MrStatus::Free);
    e.no_shell = true;
    let mut s = OnboardingState::new(&cfg, e);
    s.step = OnboardingStep::Shell;
    let out = render(&mut s, 120, 40);
    assert!(out.contains("--no-shell"));
    insta::assert_snapshot!(muster_tui::snapshot::styled(out));
}

#[test]
fn step1_ascii_bento_live_preview_120x40_dusk() {
    let mut cfg = MusterConfig::default();
    cfg.config.ui.icons = IconSet::Ascii;
    cfg.config.ui.preset = UiPreset::Bento;
    let mut s = OnboardingState::new(&cfg, env(MrStatus::Free));
    let out = render(&mut s, 120, 40);
    assert!(out.contains("< bento >"));
    assert!(out.contains("< ascii >"));
    assert!(out.is_ascii() || !out.contains('\u{f0130}'));
    insta::assert_snapshot!(muster_tui::snapshot::styled(out));
}

/// AC-C5: with Icons = ascii the whole onboarding screen, Live preview border included,
/// is pure ASCII at both sizes and on every preset.
#[test]
fn step1_ascii_live_preview_is_pure_ascii() {
    for preset in [UiPreset::Rail, UiPreset::Bento, UiPreset::Cockpit] {
        for (w, h) in [(80, 24), (120, 40)] {
            let mut cfg = MusterConfig::default();
            cfg.config.ui.icons = IconSet::Ascii;
            cfg.config.ui.preset = preset;
            let mut s = OnboardingState::new(&cfg, env(MrStatus::Free));
            let out = render(&mut s, w, h);
            assert!(out.contains("Live preview"), "{preset:?} {w}x{h}:\n{out}");
            let bad: Vec<char> = out.chars().filter(|c| !c.is_ascii()).collect();
            assert!(
                bad.is_empty(),
                "{preset:?} {w}x{h}: non-ASCII {bad:?}\n{out}"
            );
        }
    }
}

#[test]
fn step3_all_ai_keys_wrap_indented_80x24_dusk() {
    let mut cfg = MusterConfig::default();
    cfg.config.ui.icons = IconSet::Unicode;
    let mut e = env(MrStatus::Free);
    e.ai_keys = muster_tui::shell_setup::AI_KEY_VARS
        .iter()
        .map(|k| EnvSignal {
            name: (*k).to_owned(),
            present: *k == "OPENAI_API_KEY",
        })
        .collect();
    let mut s = OnboardingState::new(&cfg, e);
    s.step = OnboardingStep::Shell;
    let out = render(&mut s, 80, 24);
    let line = out
        .lines()
        .find(|l| l.contains("DEEPSEEK_API_KEY"))
        .expect("all keys rendered");
    assert!(
        line.starts_with("   "),
        "continuation row is indented: {line:?}"
    );
    insta::assert_snapshot!(muster_tui::snapshot::styled(out));
}

/// Step 4 with an unknown `@workspace` and `^category` plus a new `+project` (SPEC §6.1): the
/// preview must say where the task is really filed, that nothing unknown is created, and which
/// project Enter creates.
fn step4_unknown_entities(theme: &str, w: u16, h: u16) -> String {
    let mut s = state(theme, FirstTask);
    s.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
    for c in "Invoice client @acme-crp +billing ^Admn today".chars() {
        s.handle_key(key(KeyCode::Char(c)));
    }
    let out = render(&mut s, w, h);
    for needle in [
        "[@personal]",
        "[+billing (new)]",
        "Unknown @acme-crp - not created; filed under @personal",
        "did you mean @acme-corp?",
        "Unknown ^Admn - not created; saved without a category",
        "did you mean ^Admin?",
        "New project +billing will be created in @personal",
    ] {
        assert!(out.contains(needle), "missing {needle:?}:\n{out}");
    }
    assert!(
        !out.contains("[^Admn]"),
        "unknown category must not show as a chip"
    );
    out
}

#[test]
fn step4_unknown_entities_80x24_dusk() {
    insta::assert_snapshot!(muster_tui::snapshot::styled(step4_unknown_entities(
        "dusk", 80, 24
    )));
}

#[test]
fn step4_unknown_entities_80x24_light() {
    insta::assert_snapshot!(muster_tui::snapshot::styled(step4_unknown_entities(
        "light", 80, 24
    )));
}

#[test]
fn step4_unknown_entities_120x40_dusk() {
    insta::assert_snapshot!(muster_tui::snapshot::styled(step4_unknown_entities(
        "dusk", 120, 40
    )));
}

/// Interactive `muster init` re-run on an existing DB: the starter is skipped (copy says so) and
/// Enter finishes setup instead of opening Home.
#[test]
fn step4_init_rerun_starter_skipped_80x24_dusk() {
    let mut cfg = MusterConfig::default();
    cfg.config.ui.icons = IconSet::Unicode;
    let mut e = env(MrStatus::Free);
    e.existing_config = true;
    e.existing.db_exists = true;
    e.opens_home = false;
    let mut s = OnboardingState::new(&cfg, e);
    s.step = FirstTask;
    let out = render(&mut s, 80, 24);
    assert!(out.contains("Existing database: Enter skips the starter task"));
    assert!(out.contains("enter create & finish"));
    assert!(!out.contains("open Home"));
    insta::assert_snapshot!(muster_tui::snapshot::styled(out));
}
