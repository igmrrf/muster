# Rust crate due diligence for Muster

Due diligence on the crates that SPEC §13 names. Checked 2026-12-15 against SPEC §13.

## Method and sources

- **crates.io API** (`/api/v1/crates/{name}`, `/{version}/dependencies`): latest versions, release dates, download counts, declared dependency ranges, features, MSRV.
- **GitHub API** (`gh api repos/...`): last push and commit, archived flag, open issues, READMEs, `Cargo.toml`, `build.rs`, and `src/lib.rs` where noted.
- **Local compile and run test.** A scratch crate pinned every crate below to its exact latest version, alongside `ratatui =0.30.2`, `crossterm =0.29.0`, `tokio 1.54`, `jiff =1.1.1`, `reqwest =0.13.5` and `rusqlite =0.44.0` (`bundled`, `jiff`).
  - Environment: macOS (Apple Silicon), rustc/cargo 1.90.0.
  - `cargo generate-lockfile` resolved 545 packages. The graph holds one copy each of ratatui, crossterm, tokio, jiff, chrono and reqwest. The only duplicate is `thiserror` 1.x/2.x.
  - `cargo check` passed and `cargo run` ran smoke tests:
    - Rendered `tui-big-text`, `tui-tree-widget`, `tui-textarea-2`, `ansi-to-tui` output and a `tachyonfx` effect into one ratatui 0.30 `TestBackend` frame.
    - Parsed dates with `interim` (jiff 1).
    - Created an FTS5 table, ran a MATCH query and round-tripped a `jiff::Timestamp` through bundled SQLite 3.55.0.
    - Matched with `nucleo`, expanded an `rrule` set, edited TOML with `toml_edit`, and selected HTML with `scraper`.
  - Not exercised at runtime: real terminal I/O, Kitty graphics in Ghostty, Keychain writes, and notification delivery.

## Summary table

| Crate | Latest (date) | ratatui 0.30 / crossterm 0.29 / tokio 1 | macOS | Health | Verdict |
|---|---|---|---|---|---|
| `tachyonfx` | 0.25.3 (2026-12-05) | `ratatui-core ^0.1.2` (= ratatui 0.30 core). Compiles and renders. | Pure Rust | Active (ratatui org, 3 open issues) | **Adopt** |
| `ratatui-image` | 12.0.0 (2026-12-04); 13.0.0-rc.1 (2026-12-12) | `ratatui ^0.30.1`, optional `tokio ^1.45.1` | Works, but default features need system `libchafa` via pkg-config. Build fails without it. | Very active, breaking API churn | **Adopt with caveat** |
| `tui-big-text` | 0.8.10 (2026-09-24) | `ratatui-core ^0.1`, `ratatui-widgets ^0.3` | Pure Rust | Active (ratatui/tui-widgets) | **Adopt** |
| `tui-tree-widget` | 0.24.1 (2026-08-09) | `ratatui-core ^0.1`, `ratatui-widgets ^0.3` | Pure Rust | Active (last commit 2026-11-22) | **Adopt** |
| `tui-textarea-2` | 0.14.1 (2026-12-10) | `crossterm ^0.29` (feature `crossterm`; `crossterm_0_28` also offered), `ratatui-core ^0.1` | Pure Rust | Active fork, but small (11 stars, one maintainer) | **Adopt with caveat** |
| `nucleo` / `nucleo-matcher` | 0.5.0 (2024-04-02) / 0.3.1 (2024-02-20) | No ratatui/tokio dependency; uses rayon and parking_lot | Pure Rust | Stale releases. Repo has commits to 2026-06 and an open issue asking for a release. Downstream forks exist (`atuin-nucleo-matcher`, `television-nucleo`). | **Adopt with caveat** |
| `rrule` | 0.14.0 (2025-04-20) | No conflict. chrono + chrono-tz only, no jiff. | Pure Rust | Slow: last commit 2025-04-20, 36 open issues | **Adopt with caveat** (behind a trait) |
| `keyring` | 4.2.0 (2026-08-29) | n/a | Keychain via `apple-native-keyring-store` 1.0.3 (`security-framework ^3.7`) | Active | **Replace with `keyring-core` 1.1.0 + `apple-native-keyring-store`** (see below) |
| `notify-rust` | 4.19.0 (2026-11-08) | n/a | Default backend uses deprecated `NSUserNotificationCenter` via `mac-notification-sys` 0.6.16 | Active | **Adopt with caveat** |
| `oauth2` | 5.0.0 (2025-01-21) | Built-in `reqwest` feature pins `reqwest ^0.12`. Muster uses 0.13. | Pure Rust | Maintained. Separate `oauth2-reqwest` crate (reqwest 0.13) is still `0.1.0-alpha.3` (2026-02-22). | **Adopt with caveat** (`default-features = false`, own HTTP client) |
| `rmcp` | 3.14.0 (2026-12-14) | `tokio ^1`, `jiff ^1`, optional `reqwest ^0.13.2` | Pure Rust; stdio transport (`transport-io`) | Official MCP SDK, very active. Majors 1.0 (2026-03-03), 2.0 (2026-06-29), 3.0 (2026-07-28); 32 releases since mid-June. | **Adopt with caveat** (pin exact version) |
| `toml_edit` | 0.25.21+spec-1.1.0 (2026-11-25) | n/a | Pure Rust | Very active (toml-rs) | **Adopt** |
| `scraper` | 0.29.0 (2026-10-21) | n/a | Pure Rust | Active (last commit 2026-12-14) | **Adopt** (`default-features = false`) |
| `ansi-to-tui` | 9.0.0 (2026-11-26) | `ratatui-core ^0.1.2` | Pure Rust | Active (ratatui org) | **Adopt** |
| `rusqlite` | 0.44.0 (2026-12-10) | n/a (sync). Optional `jiff ^1.0` and `chrono` features. | `bundled` compiles SQLite with `-DSQLITE_ENABLE_FTS5` | Very active | **Adopt**. Fix the migration-crate pin (below). |
| `sqlx` | 0.9.1 (2026-11-18) | tokio-native | MSRV 1.94 | Active | **Reject** for this workload |
| NL dates: `interim` | 0.2.3 (2026-11-24) | Feature `jiff_1` (also `jiff_0_1`, `jiff_0_2`, `chrono_0_4`, `time_0_3`) | Pure Rust | Small but active | **Adopt** as the date-phrase core, plus an in-house token grammar |

## Per-crate notes

### tachyonfx 0.25.3

- Depends only on `ratatui-core ^0.1.2`. ratatui 0.30.2 itself depends on `ratatui-core ^0.1.2` and `ratatui-widgets ^0.3.2`, so the types line up.
- `fade_from_fg` rendered via `Frame::render_effect`. That method needs `use tachyonfx::EffectRenderer;`.
- MIT licence. Releases: 0.25.0 (2026-02), 0.25.1 (2026-07), 0.25.2 (2026-09), 0.25.3 (2026-12).

### ratatui-image 12.0.0

- Depends on `ratatui ^0.30.1`, `image ^0.25.6` and optional `tokio ^1.45.1`. MSRV 1.86.
- The README says it supports Sixel, Kitty and iTerm2 protocols with a halfblocks fallback. Use `Picker::from_query_stdio()` to detect the protocol and font size.
- The project's screenshot test suite includes Ghostty.
- **Build caveat:** `default = ["image-defaults", "crossterm", "chafa-dyn"]`. `chafa-dyn` runs pkg-config for `libchafa >= 1.8.0`. On a stock Mac this panics at build time ("Failed to find chafa via pkg-config").
  - Use `default-features = false, features = ["crossterm", "image-defaults"]`, plus `"tokio"` if needed.
  - Chafa only improves the halfblock fallback. Kitty in Ghostty does not need it.
- **API churn:** 13.0.0-rc.1 (2026-12-12) removes `Picker::set_protocol_type`, and `set_background_color` now takes an RGB tuple (PR #256, #261).
  - Pin `=12.0.0` or wait for 13.0.0 final.
  - Keep image code in one module.
- Recent fixes cover Kitty under Zellij (#263, #264). Muster runs in Ghostty without a multiplexer, so this does not affect the primary path. It matters if the user runs tmux or Zellij.
- Call `from_query_stdio()` once at startup, before the crossterm event stream starts. It writes control queries to stdio and reads the replies.

### tui-big-text 0.8.10 / tui-tree-widget 0.24.1

- Both depend on `ratatui-core ^0.1` and `ratatui-widgets ^0.3`, and both rendered in the smoke test.
- tui-big-text: ratatui `tui-widgets` monorepo, MIT OR Apache-2.0, MSRV 1.88.
- tui-tree-widget: EdJoPaTo, MIT, MSRV 1.86, 1.1M recent downloads.

### tui-textarea-2 0.14.1

- **SPEC §13.3 lists 0.11.0. That is stale. Current is 0.14.1** (0.13.0 2026-08-20, 0.14.0 2026-11-10, 0.14.1 2026-12-10).
- The library is still imported as `tui_textarea`.
- Feature `crossterm` (default) maps to `crossterm ^0.29`. A separate `crossterm_0_28` feature exists.
- The README states it is a "maintained fork ... to keep compatibility updates moving (including ratatui 0.30+ support)". The original `tui-textarea` 0.7.0 has not been released since 2024-10-22.
- Caveat: one maintainer and 11 stars, though it has 183k recent downloads.
  - Keep the editor behind a thin wrapper.
  - Fallback options: vendor the fork, or use the `no-backend` feature with our own key mapping.

### nucleo 0.5.0 / nucleo-matcher 0.3.1

- No releases since 2024. The repo (helix-editor) had its last commit on 2026-06-22.
- Open items include "nucleo-matcher: Can you please make a new release on crates.io" (updated 2026-11-15) and a correctness bug in `remove_in_flight_matches` (2026-12-08).
- Licence **MPL-2.0**. This is file-level copyleft. Linking into a binary is fine, but modified nucleo files must be published.
- Fit: a palette over 10k tasks fits `nucleo-matcher` alone. Synchronous `Pattern::match_list` is well inside the 30 ms budget for this size (not benchmarked here).
  - Use the high-level `nucleo` (rayon worker pool, `Injector`) only if the item count grows a lot.
- Verdict: adopt `nucleo-matcher` (or `nucleo`) pinned. Use the atuin or television fork if a needed fix never ships upstream.

### rrule 0.14.0

- Depends on `chrono ^0.4.39` and `chrono-tz ^0.10.1`. No jiff support.
- Last release 2025-04-20, the same day as the last commit. 36 open issues.
- The smoke test expanded `FREQ=WEEKLY;BYDAY=MO..FR;COUNT=5` correctly.
- Options considered:
  - `rrule2` 0.15.0: a fork "with additional fixes" (2026-09). Still chrono, about 1k downloads.
  - `occur` 0.2.1: jiff-native RFC 5545 expansion. Created 2026-12-02, 411 downloads. Too new to adopt, but worth watching.
- Recommendation: use `rrule` behind a `Recurrence` trait in `muster-core`.
  - Store RRULE text plus an IANA tz name.
  - Convert at the boundary: jiff tz name to `chrono_tz::Tz`, then back to `jiff::ZonedDateTime`.
  - Muster's grammar (`every:weekday`, `every:2w`, `every:month on 1`) is small. An in-house jiff expander for daily/weekly/monthly/yearly + INTERVAL + BYDAY + BYMONTHDAY + COUNT/UNTIL is a realistic fallback.
  - Google Calendar can return expanded instances (`singleEvents=true`), so we never need to expand external RRULEs ourselves. Confirm this when building the Google Calendar integration.

### keyring 4.2.0, and keyring-core + apple-native-keyring-store instead

- In v4, `keyring` is a facade. You must enable feature `v1` (default) or `cli`, or the build fails with `compile_error!`.
- `src/lib.rs` says applications that want to control their stores "should not be linking to this library at all; they should instead be linking to the keyring-core library and any specific credential stores they want to use".
- `v1` pulls in Windows and zbus Secret Service stores as well as the Apple one.
- Recommendation:
  - Depend on `keyring-core` 1.1.0 (2026-11-20) and `apple-native-keyring-store` 1.0.3 (2026-11-22, feature `keychain`, `security-framework ^3.7`).
  - Add `zbus-secret-service-keyring-store` 1.0.1 for Linux later.
  - This compiled in the test crate.
- Not verified: Keychain access prompts for an unsigned binary. Expect a one-time "allow" prompt per item.

### notify-rust 4.19.0

- On macOS it depends on `mac-notification-sys ^0.6.15` (0.6.16, 2026-12-07). MSRV 1.89.
- The README describes two macOS backends:
  - Default: `NSUserNotificationCenter`. "Deprecated by Apple, but it works from plain CLI binaries without an app bundle."
  - `preview-macos-un`: `UNUserNotificationCenter`. Requires an app bundle.
- Caveats:
  - The deprecated API may stop working in a future macOS.
  - Click actions are limited.
  - Notifications are attributed to a host app unless you set an identifier.
- For the daemon (launchd), consider shipping a minimal `.app` bundle later so the UN backend works. Not needed for v1.

### oauth2 5.0.0

- Last release 2025-01-21. The repo is active (pushed 2026-12-06).
- The built-in `reqwest` feature targets `reqwest ^0.12`. Muster pins `reqwest 0.13.5`, so enabling it adds a second reqwest and hyper stack.
- The upstream `oauth2-reqwest` crate targets reqwest 0.13 but is alpha (`0.1.0-alpha.3`).
- Recommendation: `oauth2 = { version = "5", default-features = false }`. Implement its async HTTP client trait over our reqwest 0.13 client (about 20 lines), or use `oauth2-reqwest` once it is stable. PKCE and the loopback redirect are in the core crate.
- oauth2 depends on `chrono ^0.4.31`. Token expiry is a chrono type at the boundary.

### rmcp 3.14.0

- Official `modelcontextprotocol/rust-sdk`. Depends on `tokio ^1` and `jiff ^1`.
- Features used: `server`, `transport-io` (stdio), `macros`. All compiled.
- High churn: three majors in 2026 and frequent minors. Pin with `=` and isolate it in `muster-cli`'s `mcp` module.
- MSRV 1.88.

### toml_edit 0.25.21

- Comments and formatting survive edits. In the test, a top-of-file comment and the table were kept.
- **Gotcha:** assigning a new value (`doc["home"]["rows"] = value(3)`) dropped that value's trailing inline comment, because the value's decor is replaced. The layout editor must copy decor from the old value (`Value::decor()`) when updating values in place.

### scraper 0.29.0

- `html5ever ^0.40`, `selectors ^0.41`. ISC licence.
- Default features include `main` (a CLI, via `getopts`). Use `default-features = false`.
- A GitHub Trending-style `article.Box-row h2` selector worked in the test.

### ansi-to-tui 9.0.0

- `ratatui-core ^0.1.2`, `nom ^8`. ratatui org.
- `IntoText` is implemented for owned and borrowed byte buffers and strings, not for unsized `[u8]`. Call `bytes.into_text()` on a `Vec<u8>` or `&Vec<u8>`.

## Natural-language date parsing (jiff vs chrono)

| Crate | Latest | Time library | Status |
|---|---|---|---|
| `interim` | 0.2.3 (2026-11-24) | **jiff 1 (`jiff_1`)**, jiff 0.1/0.2, chrono, time | A rewrite of chrono-english. Active. 546k recent downloads. |
| `chrono-english` | 0.2.1 (2026-08-26) | chrono only | Revived in 2026 after a gap from 2021 to 2025. interim's README cites it as "not actively maintained". |
| `human-date-parser` | 0.3.1 (2025-03-27) | chrono only | Quiet |
| `two_timer` | 3.0.0 (2026-11-21) | chrono only | Low use (2.8k recent) |
| `fuzzydate` | 0.4.1 (2026-04-05) | chrono only | Low use |
| `date_time_parser` | 0.2.0 (2022-08-29) | chrono | Abandoned |
| `whenabouts` | 0.4.0 | jiff ^0.2 (not 1.x) | Tiny. Parses periods for search, not points in time. |

**Answer: chrono is not needed for parsing.** `interim` with `features = ["jiff_1"], default-features = false` returns `jiff::ZonedDateTime`.

Note: jiff 1.x renamed 0.2's `Zoned` to `ZonedDateTime`. Some older docs and examples still say `Zoned`.

Smoke test, `Dialect::Uk`, run on 2026-12-15:

| Input | Result |
|---|---|
| `tomorrow 3pm` | 12-16 15:00 |
| `fri 5pm` | 12-18 17:00 |
| `next friday 5pm` | **12-25** (UK "next" means the following week; `Dialect::Us` gives the same as `friday`) |
| `monday` | 12-21 00:00 |
| `last friday` | 12-11 |
| `dec 20 9am` | 12-20 09:00 |
| `today 17:30` | 12-15 17:30 |
| `2026-12-20` | 12-20 00:00 |
| `3 days`, `2 weeks`, `next week` | Relative to now, keeping the current time of day |
| `in 3 days` | **Error** |
| `eow` | **Error** |
| `noon` | **Error** |

In-house work still needed (`muster-core` quick-add parser):

- The token grammar: `due:`, `sched:`, `~45m`, `!3`, `@ws`, `+proj`, `#tag`, `every:`, `remind:`.
- Aliases interim lacks: `eow`, `eom`, `eod`, `noon`, `in N <unit>`, `+1w`, `-3d`.
- Date-only vs date-time semantics. Bare `monday` returns midnight, so treat it as an all-day due date.
- `every:` to RRULE mapping.
- The `Dialect` choice as a config setting.

chrono still ends up in the dependency graph through `oauth2`, `rrule`/`chrono-tz` and `rmcp`/`schemars`. Keep it at those boundaries; the domain model stays on jiff.

## rusqlite vs sqlx

Workload: single user, one local file, WAL, FTS5, an audit row in the same transaction as every write, and 10k-row filters within 30 ms.

**rusqlite (adopt).**

- Synchronous and zero-overhead, with direct access to SQLite features:
  - pragmas, `data_version`, `update_hook`/`preupdate_hook`, backup, sessions, user functions (custom ranking), blob I/O.
- `bundled` builds SQLite 3.55.0 with FTS5 enabled (`libsqlite3-sys/build.rs` passes `-DSQLITE_ENABLE_FTS5`). Verified by an FTS5 MATCH query in the test.
- Native `jiff` ToSql/FromSql feature. A `jiff::Timestamp` round-trip was verified.
- Use with tokio: run one writer connection on a dedicated thread (or `spawn_blocking`) that receives commands over a channel. Reads can use a small pool of read-only connections.
  - `Connection` is `Send` but not `Sync`.
  - This fits the Elm loop: results come back as `Message`s.

**sqlx (reject).**

- Async does not help: SQLite I/O is local and sqlx's SQLite driver runs it on a worker thread anyway.
- Compile-time-checked macros need a live database or offline `.sqlx` data in the build.
- It exposes fewer SQLite-specific APIs than rusqlite. It has `preupdate-hook` and `unlock-notify` features, but no session or backup API.
- MSRV 1.94. The local 1.90 toolchain could not build it.
- **Conflict:** `sqlx-sqlite 0.9.1` requires `libsqlite3-sys >=0.30.1, <0.41.0`, and `rusqlite 0.44` requires `^0.41`. Both link `sqlite3`, so they cannot share a dependency graph.

**Migration-crate conflict (action needed).** SPEC §13.2 names `refinery` or `rusqlite_migration`. Neither works with rusqlite 0.44 today:

- `rusqlite_migration` 2.9.0 (2026-11-23) requires `rusqlite ^0.43.0`.
- `refinery-core` 0.10.0 requires `rusqlite >=0.23, <=0.40`.
- Pulling either alongside 0.44 links two `libsqlite3-sys` versions, which Cargo rejects.

Choose one of:

- **(a) In-house runner (recommended).** An ordered `&[&str]` of SQL steps applied in a transaction, keyed on `PRAGMA user_version`. About 50 lines, no dependency lag, and it matches the fixture-DB migration tests in §13.5.
- **(b) Pin `rusqlite = "0.43"`** with `rusqlite_migration = "2.9"` until it bumps. rusqlite_migration bumps quickly: 0.43 support shipped 8 days after rusqlite 0.43 was released.

## In-house implementation gaps

1. Quick-add token grammar, date aliases (`eow`/`eom`/`noon`/`in N …`) and `every:` to RRULE mapping, wrapping `interim`.
2. A `Recurrence` trait. Back it with `rrule` (chrono boundary) now. Fall back to an in-house jiff expander, or move to `occur` once it matures.
3. A SQLite migration runner (`user_version`), unless rusqlite is pinned to 0.43.
4. An oauth2 HTTP-client adapter over reqwest 0.13.
5. Decor-preserving value updates for `toml_edit` in the layout editor.
6. Readability extraction. The spec's "`readability`-style extraction" is not one of the crates reviewed here and was not evaluated. Scope it with the feeds work.

## SPEC corrections suggested (not applied)

- §13.3: `tui-textarea-2` 0.11.0 should be 0.14.1.
- §13.2: the migration crate choice conflicts with `rusqlite` 0.44 (see above).
- §13.3: replace `keyring` with `keyring-core` + `apple-native-keyring-store`.
- Add a dependency note: `ratatui-image` needs `default-features = false` (no chafa) and `oauth2` needs `default-features = false`.

## Not verified

- Runtime behaviour in Ghostty: Kitty graphics placement, protocol detection and the font-size query. The test ran headless against `TestBackend` only.
- Keychain prompts for an unsigned or ad-hoc-signed binary, and notification delivery and attribution on the current macOS. Neither was exercised, to avoid modifying the user's Keychain or posting notifications.
- sqlx was not compiled (needs rustc 1.94; the local toolchain is 1.90). The claims about it come from crates.io metadata.
- Performance of nucleo or SQLite against the §13.4 budgets was not benchmarked.
