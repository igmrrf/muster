//! Preset-tuned `tachyonfx` motion engine (all <= 200 ms, disabled by `animations = false` or `NO_MOTION`)
//! (SPEC §12.2).

use std::time::Duration;

use muster_core::config::{IconSet, UiPreset};
use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;
use tachyonfx::{EffectManager, Interpolation, Motion, fx};

use crate::model::Model;

/// Logical UI transition triggers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MotionEvent {
    ScreenSwitch,
    TaskComplete,
    ToastAppear,
    /// New feed items arrived: news widgets fade in (`fade_from`).
    NewsRefresh,
}

/// Manages preset-tuned `tachyonfx` effects while respecting `animations = false` and `NO_MOTION`.
pub struct MotionEngine {
    enabled: bool,
    effects: EffectManager<()>,
}

impl std::fmt::Debug for MotionEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MotionEngine")
            .field("enabled", &self.enabled)
            .field("active", &self.is_active())
            .finish()
    }
}

impl MotionEngine {
    /// Create a motion engine respecting both config (`animations`) and `NO_MOTION` env var.
    #[must_use]
    pub fn new(config_animations: bool) -> Self {
        let no_motion_env = std::env::var_os("NO_MOTION").is_some_and(|v| !v.is_empty());
        Self::from_flags(config_animations, no_motion_env)
    }

    /// Pure constructor for deterministic testing of `NO_MOTION` / `animations = false`.
    #[must_use]
    pub fn from_flags(config_animations: bool, no_motion_env: bool) -> Self {
        Self {
            enabled: config_animations && !no_motion_env,
            effects: EffectManager::default(),
        }
    }

    /// Whether motion effects are enabled.
    #[must_use]
    pub const fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Whether at least one effect is currently running.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.enabled && self.effects.is_running()
    }

    /// Preset-tuned transition duration in milliseconds (always <= 200 ms per SPEC §12.2).
    #[must_use]
    pub const fn duration_ms(preset: UiPreset, event: MotionEvent) -> u32 {
        match (preset, event) {
            (UiPreset::Rail, MotionEvent::ScreenSwitch) => 180,
            (UiPreset::Rail, MotionEvent::TaskComplete) => 180,
            (UiPreset::Rail, MotionEvent::ToastAppear) => 140,
            (UiPreset::Bento, MotionEvent::ScreenSwitch) => 120,
            (UiPreset::Bento, MotionEvent::TaskComplete) => 140,
            (UiPreset::Bento, MotionEvent::ToastAppear) => 120,
            (UiPreset::Cockpit, MotionEvent::ScreenSwitch) => 80,
            (UiPreset::Cockpit, MotionEvent::TaskComplete) => 90,
            (UiPreset::Cockpit, MotionEvent::ToastAppear) => 0,
            (UiPreset::Rail | UiPreset::Bento, MotionEvent::NewsRefresh) => 200,
            (UiPreset::Cockpit, MotionEvent::NewsRefresh) => 120,
        }
    }

    /// Queue a preset-tuned effect (no-op when motion is disabled or duration is 0 ms).
    pub fn trigger(&mut self, preset: UiPreset, event: MotionEvent, bg: Color, accent: Color) {
        if !self.enabled {
            return;
        }
        let ms = Self::duration_ms(preset, event);
        if ms == 0 {
            return;
        }
        let timer = (ms, Interpolation::QuadOut);
        let effect = match (preset, event) {
            (UiPreset::Rail, MotionEvent::ScreenSwitch) => fx::fade_from_fg(bg, timer),
            (UiPreset::Rail, MotionEvent::TaskComplete) => {
                fx::sweep_in(Motion::LeftToRight, 6, 0, accent, timer)
            }
            (UiPreset::Rail, MotionEvent::ToastAppear) => fx::fade_from_fg(bg, timer),
            (UiPreset::Bento, MotionEvent::ScreenSwitch) => {
                fx::slide_in(Motion::LeftToRight, 3, 0, bg, timer)
            }
            (UiPreset::Bento, MotionEvent::TaskComplete) => {
                fx::sweep_in(Motion::LeftToRight, 4, 0, accent, timer)
            }
            (UiPreset::Bento, MotionEvent::ToastAppear) => {
                fx::slide_in(Motion::RightToLeft, 4, 0, bg, timer)
            }
            (UiPreset::Cockpit, MotionEvent::ScreenSwitch) => fx::fade_from_fg(accent, timer),
            (UiPreset::Cockpit, MotionEvent::TaskComplete) => fx::fade_from_fg(accent, timer),
            (UiPreset::Cockpit, MotionEvent::ToastAppear) => return,
            (_, MotionEvent::NewsRefresh) => fx::fade_from(bg, bg, timer),
        };
        self.effects.add_effect(effect);
    }

    /// Queue the news fade-in restricted to `areas` (the news widget tiles); the whole frame when
    /// `areas` is empty. No-op when motion is disabled.
    pub fn trigger_news_fade(&mut self, preset: UiPreset, bg: Color, areas: &[Rect]) {
        if !self.enabled {
            return;
        }
        let ms = Self::duration_ms(preset, MotionEvent::NewsRefresh);
        let timer = (ms, Interpolation::QuadOut);
        if areas.is_empty() {
            self.effects.add_effect(fx::fade_from(bg, bg, timer));
            return;
        }
        for area in areas {
            self.effects
                .add_effect(fx::fade_from(bg, bg, timer).with_area(*area));
        }
    }

    /// Advance active effects on the rendered frame buffer.
    ///
    /// `icons` is the icon set of this frame, not of the trigger, so a switch to ASCII takes
    /// effect in the middle of a running effect.
    pub fn process(&mut self, elapsed: Duration, buf: &mut Buffer, area: Rect, icons: IconSet) {
        if !self.enabled || !self.effects.is_running() {
            return;
        }
        let fx_dur =
            tachyonfx::Duration::from_millis(elapsed.as_millis().min(u128::from(u32::MAX)) as u32);
        if icons != IconSet::Ascii {
            self.effects.process_effects(fx_dur, buf, area);
            return;
        }
        // Slides draw their leading edge with partial blocks, which have no ASCII form: blank
        // those cells, which leaves a hard edge. Content (accented titles) is kept.
        let before: Vec<String> = buf.content.iter().map(|c| c.symbol().to_owned()).collect();
        self.effects.process_effects(fx_dur, buf, area);
        for (cell, old) in buf.content.iter_mut().zip(&before) {
            if !cell.symbol().is_ascii() && cell.symbol() != old {
                cell.set_symbol(" ");
            }
        }
    }

    /// Draw one frame: the view, then the running effects on top of it.
    pub fn render(&mut self, frame: &mut Frame<'_>, model: &Model, elapsed: Duration) {
        crate::view::render(frame, model);
        let area = frame.area();
        self.process(elapsed, frame.buffer_mut(), area, model.glyphs.icon_set);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ac3_no_motion_and_config_false_disable_all_effects() {
        let mut disabled_env = MotionEngine::from_flags(true, true);
        assert!(!disabled_env.is_enabled());
        disabled_env.trigger(
            UiPreset::Rail,
            MotionEvent::ScreenSwitch,
            Color::Black,
            Color::Blue,
        );
        assert!(!disabled_env.is_active());

        let mut disabled_cfg = MotionEngine::from_flags(false, false);
        assert!(!disabled_cfg.is_enabled());
        disabled_cfg.trigger(
            UiPreset::Bento,
            MotionEvent::ScreenSwitch,
            Color::Black,
            Color::Blue,
        );
        assert!(!disabled_cfg.is_active());
    }

    #[test]
    fn all_preset_durations_are_at_most_200ms() {
        for preset in [UiPreset::Rail, UiPreset::Bento, UiPreset::Cockpit] {
            for event in [
                MotionEvent::ScreenSwitch,
                MotionEvent::TaskComplete,
                MotionEvent::ToastAppear,
                MotionEvent::NewsRefresh,
            ] {
                assert!(MotionEngine::duration_ms(preset, event) <= 200);
            }
        }
    }

    #[test]
    fn news_fade_respects_animations_setting_and_targets_tiles() {
        let tile = Rect::new(2, 2, 10, 3);
        let mut off = MotionEngine::from_flags(false, false);
        off.trigger_news_fade(UiPreset::Rail, Color::Black, &[tile]);
        assert!(!off.is_active(), "animations = false disables the fade");

        let mut on = MotionEngine::from_flags(true, false);
        on.trigger_news_fade(UiPreset::Rail, Color::Rgb(0, 0, 0), &[tile]);
        assert!(on.is_active());
        let area = Rect::new(0, 0, 20, 8);
        let mut buf = Buffer::empty(area);
        buf[(0, 0)].set_fg(Color::Rgb(200, 200, 200));
        buf[(3, 3)].set_fg(Color::Rgb(200, 200, 200));
        on.process(Duration::from_millis(20), &mut buf, area, IconSet::Unicode);
        assert_eq!(
            buf[(0, 0)].fg,
            Color::Rgb(200, 200, 200),
            "outside tile untouched"
        );
        assert_ne!(
            buf[(3, 3)].fg,
            Color::Rgb(200, 200, 200),
            "tile starts faded"
        );
        on.process(Duration::from_millis(220), &mut buf, area, IconSet::Unicode);
        assert!(!on.is_active());
    }

    #[test]
    fn enabled_motion_activates_and_completes_within_200ms() {
        let mut engine = MotionEngine::from_flags(true, false);
        engine.trigger(
            UiPreset::Rail,
            MotionEvent::ScreenSwitch,
            Color::Rgb(17, 19, 24),
            Color::Rgb(122, 162, 247),
        );
        assert!(engine.is_active());

        let area = Rect::new(0, 0, 20, 5);
        let mut buf = Buffer::empty(area);
        engine.process(Duration::from_millis(220), &mut buf, area, IconSet::Unicode);
        assert!(!engine.is_active());
    }
}
