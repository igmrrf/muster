//! Motion effects under `icons = "ascii"` (AC-C5): no frame of any effect writes a non-ASCII
//! cell, also when the icon set changes while an effect runs. The other icon sets keep their
//! block-glyph slides.

use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use muster_core::MusterConfig;
use muster_core::config::{IconSet, UiPreset};
use muster_tui::{ColorCapability, Message, Model, MotionEngine, MotionEvent, view};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use tachyonfx::{EffectManager, Interpolation, Motion, fx};

const PRESETS: [UiPreset; 3] = [UiPreset::Rail, UiPreset::Bento, UiPreset::Cockpit];
const EVENTS: [MotionEvent; 4] = [
    MotionEvent::ScreenSwitch,
    MotionEvent::TaskComplete,
    MotionEvent::ToastAppear,
    MotionEvent::NewsRefresh,
];
const SIZES: [(u16, u16); 2] = [(120, 40), (80, 24)];
const STEP: Duration = Duration::from_millis(7);

fn model_with(preset: UiPreset, icons: IconSet) -> Model {
    let mut cfg = MusterConfig::default();
    cfg.config.ui.preset = preset;
    cfg.config.ui.icons = icons;
    Model::new(cfg, None, ColorCapability::TrueColor, Instant::now())
}

/// The view alone.
fn still(model: &Model, (w, h): (u16, u16)) -> Buffer {
    let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
    t.draw(|f| view::render(f, model)).unwrap();
    t.backend().buffer().clone()
}

/// One frame as the event loop draws it, `STEP` after the last one.
fn frame(engine: &mut MotionEngine, model: &Model, (w, h): (u16, u16)) -> Buffer {
    let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
    t.draw(|f| engine.render(f, model, STEP)).unwrap();
    t.backend().buffer().clone()
}

fn non_ascii(buf: &Buffer) -> Option<(u16, u16, String)> {
    buf.content.iter().enumerate().find_map(|(i, c)| {
        (!c.symbol().is_ascii()).then(|| {
            let (x, y) = buf.pos_of(i);
            (x, y, c.symbol().to_owned())
        })
    })
}

fn has_blocks(buf: &Buffer) -> bool {
    // Partial blocks only a slide's edge draws.
    buf.content
        .iter()
        .any(|c| ["▉", "▊", "▋", "▌", "▍", "▎", "▏"].contains(&c.symbol()))
}

/// Queue `event` the way the runtime does. `news_areas` picks the per-tile news fade.
fn trigger(engine: &mut MotionEngine, model: &Model, event: MotionEvent, news_areas: &[Rect]) {
    let t = &model.theme.tokens;
    if event == MotionEvent::NewsRefresh {
        engine.trigger_news_fade(model.preset, t.bg, news_areas);
    } else {
        engine.trigger(model.preset, event, t.bg, t.accent);
    }
}

#[test]
fn every_ascii_frame_of_every_effect_is_pure_ascii() {
    let tile = [Rect::new(5, 5, 30, 6)];
    let mut failures = Vec::new();
    for preset in PRESETS {
        let model = model_with(preset, IconSet::Ascii);
        for size in SIZES {
            let base = still(&model, size);
            assert_eq!(non_ascii(&base), None, "{preset:?}: the view itself");
            for event in EVENTS {
                for areas in [&tile[..], &[]] {
                    let mut engine = MotionEngine::from_flags(true, false);
                    trigger(&mut engine, &model, event, areas);
                    let ms = MotionEngine::duration_ms(preset, event);
                    assert_eq!(engine.is_active(), ms > 0, "{preset:?} {event:?}");
                    let (mut frames, mut altered) = (0u32, 0u32);
                    while engine.is_active() {
                        let buf = frame(&mut engine, &model, size);
                        frames += 1;
                        altered += u32::from(buf != base);
                        if let Some(cell) = non_ascii(&buf) {
                            failures
                                .push(format!("{preset:?} {event:?} {size:?} #{frames}: {cell:?}"));
                        }
                        assert!(frames < 100, "{preset:?} {event:?} never ends");
                    }
                    // Guards against a pass because nothing was animated.
                    assert!(
                        ms == 0 || (frames >= ms / 7 && altered >= frames / 2),
                        "{preset:?} {event:?} {size:?}: {altered} of {frames} frames animated"
                    );
                    assert_eq!(
                        frame(&mut engine, &model, size),
                        base,
                        "settles on the view"
                    );
                }
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Effects also overlap (a toast during a screen switch).
#[test]
fn overlapping_ascii_effects_stay_ascii() {
    for preset in PRESETS {
        let model = model_with(preset, IconSet::Ascii);
        let mut engine = MotionEngine::from_flags(true, false);
        for event in EVENTS {
            trigger(&mut engine, &model, event, &[]);
            for _ in 0..3 {
                let buf = frame(&mut engine, &model, (120, 40));
                assert_eq!(non_ascii(&buf), None, "{preset:?} {event:?}");
            }
        }
        while engine.is_active() {
            let buf = frame(&mut engine, &model, (120, 40));
            assert_eq!(non_ascii(&buf), None, "{preset:?}");
        }
    }
}

#[test]
fn switching_to_ascii_during_a_slide_stops_the_block_glyphs() {
    for event in [MotionEvent::ScreenSwitch, MotionEvent::ToastAppear] {
        let mut model = model_with(UiPreset::Bento, IconSet::Unicode);
        let mut engine = MotionEngine::from_flags(true, false);
        trigger(&mut engine, &model, event, &[]);
        assert!(
            (0..5).any(|_| has_blocks(&frame(&mut engine, &model, (120, 40)))),
            "{event:?}: the unicode slide draws blocks"
        );
        assert!(engine.is_active(), "{event:?}: switched mid-slide");

        // The palette's `Icons: Ascii` row, as a user would.
        let press = |m: &mut Model, code, mods| {
            m.update(Message::Key(KeyEvent::new(code, mods)), Instant::now());
        };
        press(&mut model, KeyCode::Char('k'), KeyModifiers::CONTROL);
        for c in "Icons: Ascii".chars() {
            press(&mut model, KeyCode::Char(c), KeyModifiers::NONE);
        }
        press(&mut model, KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(model.glyphs.icon_set, IconSet::Ascii);

        let mut frames = 0;
        while engine.is_active() {
            let buf = frame(&mut engine, &model, (120, 40));
            assert_eq!(non_ascii(&buf), None, "{event:?} frame {frames}");
            frames += 1;
        }
        assert!(
            frames > 2,
            "{event:?}: only {frames} frames after the switch"
        );
    }
}

#[test]
fn unicode_and_nerd_slides_are_unchanged() {
    for icons in [IconSet::Unicode, IconSet::Nerd] {
        let model = model_with(UiPreset::Bento, icons);
        let size = (120, 40);
        let base = still(&model, size);
        let bg = model.theme.tokens.bg;
        for (event, ms, effect) in [
            (
                MotionEvent::ScreenSwitch,
                120,
                fx::slide_in(Motion::LeftToRight, 3, 0, bg, (120, Interpolation::QuadOut)),
            ),
            (
                MotionEvent::ToastAppear,
                120,
                fx::slide_in(Motion::RightToLeft, 4, 0, bg, (120, Interpolation::QuadOut)),
            ),
        ] {
            let mut engine = MotionEngine::from_flags(true, false);
            trigger(&mut engine, &model, event, &[]);
            let mut raw: EffectManager<()> = EffectManager::default();
            raw.add_effect(effect);
            let mut blocks = 0;
            for _ in 0..=(ms / 7) {
                let got = frame(&mut engine, &model, size);
                let mut want = base.clone();
                let area = want.area;
                raw.process_effects(tachyonfx::Duration::from_millis(7), &mut want, area);
                assert_eq!(got, want, "{icons:?} {event:?}");
                blocks += u32::from(has_blocks(&got));
            }
            assert!(
                blocks > 3,
                "{icons:?} {event:?}: {blocks} frames with blocks"
            );
        }
    }
}

/// ASCII mode blanks only what an effect wrote: an accented title stays readable.
#[test]
fn ascii_effects_keep_accented_content() {
    let mut model = model_with(UiPreset::Bento, IconSet::Ascii);
    model.push_toast(
        muster_tui::model::ToastLevel::Info,
        "Café opened",
        Instant::now(),
    );
    let mut engine = MotionEngine::from_flags(true, false);
    trigger(&mut engine, &model, MotionEvent::ScreenSwitch, &[]);
    let mut seen = false;
    while engine.is_active() {
        let buf = frame(&mut engine, &model, (120, 40));
        for c in &buf.content {
            assert!(
                c.symbol().is_ascii() || c.symbol() == "é",
                "{:?}",
                c.symbol()
            );
            seen |= c.symbol() == "é";
        }
    }
    assert!(seen, "the title shows while the slide still runs");
}
