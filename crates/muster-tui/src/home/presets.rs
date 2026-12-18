//! Built-in Home layout presets for Settings → Home layout (live preview before applying,
//! SPEC §11 #17). Every preset is a valid, overlap-free [`HomeConfig`].

use muster_core::HomeConfig;
use muster_core::config::{HomePageConfig, WidgetConfig};

/// A named Home layout preset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayoutPreset {
    pub name: &'static str,
    pub description: &'static str,
    pub home: HomeConfig,
}

fn page(name: &str, widget: Vec<WidgetConfig>) -> HomePageConfig {
    HomePageConfig {
        name: name.to_owned(),
        context: None,
        widget,
    }
}

fn tasks(col: u16, row: u16, w: u16, h: u16, view: &str) -> WidgetConfig {
    WidgetConfig {
        view: Some(view.to_owned()),
        ..WidgetConfig::new("tasks", col, row, w, h)
    }
}

/// All built-in presets (the first is the shipped default layout).
#[must_use]
pub fn presets() -> Vec<LayoutPreset> {
    vec![
        LayoutPreset {
            name: "Default",
            description: "Home + News pages",
            home: HomeConfig::default(),
        },
        LayoutPreset {
            name: "Daily driver",
            description: "Brief, agenda, tasks, focus",
            home: HomeConfig {
                page: vec![page(
                    "Today",
                    vec![
                        WidgetConfig::new("brief", 0, 0, 8, 4),
                        WidgetConfig::new("agenda", 8, 0, 4, 8),
                        tasks(0, 4, 8, 6, "Next up"),
                        WidgetConfig::new("inbox", 8, 8, 4, 4),
                        WidgetConfig::new("focus", 0, 10, 4, 4),
                        WidgetConfig::new("capacity", 4, 10, 4, 4),
                        WidgetConfig::new("stats", 8, 12, 4, 4),
                    ],
                )],
            },
        },
        LayoutPreset {
            name: "Ambient",
            description: "Clock, weather, system, notes",
            home: HomeConfig {
                page: vec![page(
                    "Ambient",
                    vec![
                        WidgetConfig::new("clock", 0, 0, 6, 4),
                        WidgetConfig::new("weather", 6, 0, 3, 4),
                        WidgetConfig::new("system", 9, 0, 3, 4),
                        WidgetConfig::new("agenda", 0, 4, 4, 6),
                        WidgetConfig::new("markdown", 4, 4, 8, 6),
                        WidgetConfig::new("tip", 0, 10, 12, 2),
                    ],
                )],
            },
        },
        LayoutPreset {
            name: "Minimal",
            description: "Brief and Next up",
            home: HomeConfig {
                page: vec![page(
                    "Home",
                    vec![
                        WidgetConfig::new("brief", 0, 0, 12, 4),
                        tasks(0, 4, 12, 8, "Next up"),
                    ],
                )],
            },
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::home::grid::Cell;

    #[test]
    fn presets_are_valid_and_overlap_free() {
        for p in presets() {
            p.home.validate("preset").unwrap();
            for pg in &p.home.page {
                let cells: Vec<Cell> = pg
                    .widget
                    .iter()
                    .map(|w| Cell::new(w.col, w.row, w.w, w.h))
                    .collect();
                for (i, a) in cells.iter().enumerate() {
                    for b in cells.iter().skip(i + 1) {
                        assert!(!a.overlaps(*b), "{}: {a:?} vs {b:?}", p.name);
                    }
                }
            }
        }
    }
}
