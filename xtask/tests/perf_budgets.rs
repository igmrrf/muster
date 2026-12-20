//! SPEC §13.4 benchmark (opt-in, `#[ignore]`): seeds the deterministic 10,000-task +
//! 5,000-feed-item database and checks the in-process budgets (keypress -> frame p95, quick-add
//! open -> typing, filter over 10k tasks) at 120x40 and 200x60.
//!
//! ```sh
//! cargo test --release -p xtask --test perf_budgets -- --ignored --nocapture
//! ```
//!
//! Set `MUSTER_PERF_BIN` to a `dev-fixtures` release-profile `muster` to add the runtime budgets
//! (cold start, idle CPU, memory). `cargo xtask perf` runs everything, including the binary size.
//! Wall-clock budgets are never gated on shared CI runners (SPEC §13.5); a debug build checks
//! ten times the budgets only, so the harness itself stays exercised.

use std::path::PathBuf;
use std::time::Duration;

use xtask::perf::{
    COLD_START_BUDGET_MS, FILTER_BUDGET_MS, IDLE_CPU_BUDGET_PCT, KEYPRESS_P95_BUDGET_MS,
    MEMORY_BUDGET_BYTES, PerfReport, QUICK_ADD_BUDGET_MS, SeedSpec, measure_in_process,
    measure_runtime, seed_sandbox,
};

#[test]
#[ignore = "benchmark: run with --release and --ignored"]
fn spec_13_4_budgets_on_the_seeded_database() {
    let scale = if cfg!(debug_assertions) { 10.0 } else { 1.0 };
    let dir = tempfile::Builder::new()
        .prefix("mperf")
        .tempdir_in("/tmp")
        .unwrap();
    let (sb, seed) = seed_sandbox(dir.path(), SeedSpec::default()).unwrap();
    assert_eq!(seed.tasks, 10_000);
    assert_eq!(seed.feed_items, 5_000);

    let mut report = PerfReport {
        seed,
        ..PerfReport::default()
    };
    for (w, h) in [(120, 40), (200, 60)] {
        let r = measure_in_process(&sb, w, h).unwrap();
        assert!(
            r.marker_on_home,
            "{w}x{h}: Home shows the cached marker task"
        );
        assert!(
            r.keypress.percentile(95.0) <= KEYPRESS_P95_BUDGET_MS * scale,
            "{w}x{h} keypress p95 {:.2} ms",
            r.keypress.percentile(95.0)
        );
        assert!(
            r.quick_add.percentile(95.0) <= QUICK_ADD_BUDGET_MS * scale,
            "{w}x{h} quick-add p95 {:.2} ms",
            r.quick_add.percentile(95.0)
        );
        assert!(
            r.filter.percentile(95.0) <= FILTER_BUDGET_MS * scale,
            "{w}x{h} filter p95 {:.2} ms",
            r.filter.percentile(95.0)
        );
        report.in_process.push(r);
    }

    if let Some(bin) = std::env::var_os("MUSTER_PERF_BIN").map(PathBuf::from) {
        let rt = measure_runtime(&bin, &sb, 3, Duration::from_secs(5)).unwrap();
        assert!(rt.cold_start.median() <= COLD_START_BUDGET_MS * scale);
        assert!(rt.idle_cpu_pct < IDLE_CPU_BUDGET_PCT * scale);
        assert!(rt.memory_peak() < MEMORY_BUDGET_BYTES);
        report.runtime = Some(rt);
    } else {
        report.runtime_skip_reason = Some("MUSTER_PERF_BIN not set".into());
    }
    report.binary_skip_reason = Some("use cargo xtask perf".into());
    println!("{}", report.table());
}
