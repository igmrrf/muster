use super::*;

#[test]
fn default_config_validates_and_parses_bands() {
    let cfg = PlannerConfig::default();
    cfg.validate("config.toml").unwrap();
    assert_eq!(
        cfg.band(Energy::High),
        (Time::constant(8, 0, 0, 0), Time::constant(12, 0, 0, 0))
    );
    assert_eq!(
        cfg.band(Energy::Medium),
        (Time::constant(12, 0, 0, 0), Time::constant(15, 30, 0, 0))
    );
    assert_eq!(
        cfg.band(Energy::Low),
        (Time::constant(15, 30, 0, 0), Time::constant(22, 0, 0, 0))
    );
}

#[test]
fn invalid_config_is_rejected_with_field_path() {
    let bad_band = PlannerConfig {
        energy_low: "22:00-15:30".to_owned(),
        ..PlannerConfig::default()
    };
    let err = bad_band.validate("config.toml").unwrap_err();
    assert!(matches!(err, ConfigError::Validation { field, .. } if field == "planner.energy_low"));
    let bad_grid = PlannerConfig {
        grid_min: 0,
        ..PlannerConfig::default()
    };
    assert!(bad_grid.validate("config.toml").is_err());
    let bad_quick = PlannerConfig {
        quick_win_min: 40,
        ..PlannerConfig::default()
    };
    assert!(bad_quick.validate("config.toml").is_err());
}

#[test]
fn planner_section_round_trips_through_config_toml() {
    let cfg = crate::config::Config::parse_toml(
        "[planner]\ndefault_estimate_min = 45\nevent_buffer_min = 5\nenergy_high = \"07:30-11:00\"\n",
        "config.toml",
    )
    .unwrap();
    assert_eq!(cfg.planner.default_estimate_min, 45);
    assert_eq!(cfg.planner.event_buffer_min, 5);
    assert_eq!(cfg.planner.min_block_min, 25);
    assert_eq!(
        cfg.planner.band(Energy::High),
        (Time::constant(7, 30, 0, 0), Time::constant(11, 0, 0, 0))
    );
    assert!(crate::config::Config::parse_toml("[planner]\ngrid_min = 0\n", "config.toml").is_err());
}

#[test]
fn block_minutes_floors_quick_wins_and_never_splits() {
    let cfg = PlannerConfig::default();
    assert_eq!(cfg.block_minutes(5), 15);
    assert_eq!(cfg.block_minutes(15), 15);
    assert_eq!(cfg.block_minutes(20), 20);
    assert_eq!(cfg.block_minutes(25), 25);
    assert_eq!(cfg.block_minutes(180), 180);
    assert_eq!(cfg.block_minutes(0), 15);
}

#[test]
fn unplaced_reasons_render_one_line() {
    assert_eq!(UnplacedReason::NoFreeSlot.to_string(), "no free slot");
    assert_eq!(
        UnplacedReason::CapReached {
            workspace: "@personal".to_owned(),
            cap_min: 120
        }
        .to_string(),
        "cap reached: @personal 2h limit"
    );
    assert_eq!(
        UnplacedReason::TooLarge {
            needs_min: 120,
            max_slot_min: 70
        }
        .to_string(),
        "needs 2h; max slot 1h10m \u{2014} press B to break down"
    );
    assert_eq!(
        UnplacedReason::BlockedBy {
            title: "Add test".to_owned()
        }
        .to_string(),
        "blocked by Add test"
    );
}

#[test]
fn span_dates_cover_days() {
    let span = PlanSpan {
        start: jiff::civil::date(2026, 12, 28),
        days: 7,
    };
    let dates: Vec<Date> = span.dates().collect();
    assert_eq!(dates.len(), 7);
    assert_eq!(span.end(), jiff::civil::date(2027, 1, 3));
    assert_eq!(PlanSpan::day(span.start).end(), span.start);
}
