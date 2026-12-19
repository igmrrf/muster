//! Ticket 18: GitHub Home widgets (`github_inbox`, `github_notifications`, `repo_pulse`).
//!
//! The widgets render only from the SQLite GitHub cache: a DB-worker test loads a seeded cache
//! through the real snapshot path, and `insta` snapshots cover the populated page at
//! 80×24 / 120×40 / 200×60 in `dusk` and `light` (rail preset), plus the not-connected empty
//! state, a narrow pulse layout and ASCII glyphs. No network.

use std::time::{Duration, Instant};

use jiff::Timestamp;
use jiff::civil::{Date, date};
use muster_core::config::{HomePageConfig, IconSet, UiPreset, WidgetConfig};
use muster_core::{AccountConfig, HomeConfig, MusterConfig, ProviderIntegration};
use muster_store::{
    CiState, GithubCache, GithubCacheUpdate, GithubItem, GithubItemKind, GithubNotification,
    GithubRepo, PulseSample, Store,
};
use muster_tui::{ColorCapability, DbRequest, DbWorker, Message, Model, view};
use ratatui::Terminal;
use ratatui::backend::TestBackend;

const SIZES: [(u16, u16); 3] = [(80, 24), (120, 40), (200, 60)];

fn render(model: &Model, w: u16, h: u16) -> String {
    let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
    term.draw(|f| view::render(f, model)).unwrap();
    let buf = term.backend().buffer();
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

fn ts(s: &str) -> Option<Timestamp> {
    Some(s.parse().unwrap())
}

#[allow(clippy::fn_params_excessive_bools, clippy::too_many_arguments)]
fn item(
    node: &str,
    repo: &str,
    number: u64,
    kind: GithubItemKind,
    title: &str,
    why: (bool, bool, bool, bool),
    ci: Option<CiState>,
    updated: &str,
) -> GithubItem {
    GithubItem {
        account_id: "work".into(),
        node_id: node.into(),
        repo: repo.into(),
        number,
        kind,
        title: title.into(),
        url: None,
        state: "open".into(),
        assigned: why.0,
        authored: why.1,
        review_requested: why.2,
        mentioned: why.3,
        ci,
        updated_at: ts(updated),
    }
}

fn note(id: &str, repo: &str, title: &str, reason: &str, kind: &str) -> GithubNotification {
    GithubNotification {
        account_id: "work".into(),
        thread_id: id.into(),
        repo: repo.into(),
        subject_type: kind.into(),
        title: title.into(),
        reason: reason.into(),
        unread: true,
        api_url: None,
        updated_at: ts("2025-12-15T08:00:00Z"),
    }
}

fn pulse(repo: &str, day: Date, stars: u64, issues: u64, prs: u64) -> PulseSample {
    PulseSample {
        account_id: "work".into(),
        repo: repo.into(),
        day,
        stars,
        open_issues: issues,
        open_prs: prs,
    }
}

fn cache() -> GithubCache {
    use GithubItemKind::{Issue, PullRequest};
    GithubCache {
        items: vec![
            item(
                "PR_8",
                "example/lib",
                8,
                PullRequest,
                "Add streaming parser",
                (false, false, true, false),
                Some(CiState::Pending),
                "2025-12-15T08:00:00Z",
            ),
            item(
                "PR_3",
                "acme/api",
                3,
                PullRequest,
                "Bump TLS backend",
                (false, false, true, false),
                Some(CiState::Success),
                "2025-12-14T08:00:00Z",
            ),
            item(
                "I_1",
                "acme/web",
                1,
                Issue,
                "Login redirect loops on Safari",
                (true, false, false, false),
                None,
                "2025-12-15T07:00:00Z",
            ),
            item(
                "PR_7",
                "acme/web",
                7,
                PullRequest,
                "Cache invalidation for feeds",
                (false, true, false, false),
                Some(CiState::Failure),
                "2025-12-13T08:00:00Z",
            ),
            item(
                "PR_9",
                "acme/web",
                9,
                PullRequest,
                "Green PR (hidden: CI passing)",
                (false, true, false, false),
                Some(CiState::Success),
                "2025-12-13T08:00:00Z",
            ),
            item(
                "I_4",
                "acme/docs",
                4,
                Issue,
                "Document the sync outbox",
                (false, false, false, true),
                None,
                "2025-12-12T08:00:00Z",
            ),
        ],
        notifications: vec![
            note(
                "1",
                "acme/web",
                "Login redirect loops on Safari",
                "mention",
                "Issue",
            ),
            note(
                "2",
                "acme/web",
                "Cache invalidation for feeds",
                "ci_activity",
                "PullRequest",
            ),
            note(
                "3",
                "example/lib",
                "Add streaming parser",
                "review_requested",
                "PullRequest",
            ),
        ],
        pulse: vec![
            pulse("acme/web", date(2025, 12, 13), 40, 6, 3),
            pulse("acme/web", date(2025, 12, 14), 41, 5, 4),
            pulse("acme/web", date(2025, 12, 15), 44, 5, 4),
            pulse("acme/api", date(2025, 12, 14), 120, 12, 2),
            pulse("acme/api", date(2025, 12, 15), 119, 13, 2),
        ],
    }
}

fn page() -> HomePageConfig {
    HomePageConfig {
        name: "Work".to_owned(),
        context: None,
        widget: vec![
            WidgetConfig::new("github_inbox", 0, 0, 7, 8),
            WidgetConfig::new("github_notifications", 7, 0, 5, 8),
            WidgetConfig::new("repo_pulse", 0, 8, 12, 4),
        ],
    }
}

fn model(theme: &str, connected: bool, data: GithubCache) -> Model {
    let mut cfg = MusterConfig::default();
    cfg.config.ui.preset = UiPreset::Rail;
    cfg.config.ui.theme = theme.to_owned();
    cfg.config.ui.icons = IconSet::Unicode;
    cfg.config.ui.animations = false;
    if connected {
        let mut gh = ProviderIntegration::default();
        gh.accounts.insert("work".into(), AccountConfig::default());
        cfg.config.integrations.insert("github".into(), gh);
    }
    let mut m = Model::new(cfg, None, ColorCapability::TrueColor, Instant::now());
    m.clock_label = "Mon 15 Dec 09:12".to_owned();
    m.sync_status = "2m ago".to_owned();
    m.reference_now = ts("2025-12-15T09:12:00Z");
    m.config.home = HomeConfig { page: vec![page()] };
    m.home_page_idx = 0;
    m.home.focused = 0;
    m.home.runtime.github = data;
    m
}

#[test]
fn widgets_load_from_the_sqlite_cache() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("muster.db");
    {
        let mut store = Store::open(&path).unwrap();
        store.seed_defaults(Timestamp::now()).unwrap();
        let c = cache();
        let today = Timestamp::now()
            .to_zoned_datetime(jiff::tz::TimeZone::UTC)
            .date();
        let update = GithubCacheUpdate {
            account_id: "work".into(),
            items: c.items.clone(),
            prune_items: true,
            ci: Vec::new(),
            notifications: Some(c.notifications.clone()),
            pulse: vec![
                pulse("acme/web", today, 44, 5, 4),
                pulse("acme/web", date(2000, 1, 1), 1, 1, 1),
            ],
            side: Vec::new(),
            gone: Vec::new(),
        };
        GithubRepo::persist(store.connection(), &update, Timestamp::now()).unwrap();
    }
    let mut m = model("dusk", true, GithubCache::default());
    let db = DbWorker::spawn_path(path).unwrap();
    db.send(DbRequest::LoadSnapshot);
    let resp = db.recv_timeout(Duration::from_secs(5)).unwrap();
    m.update(Message::Db(resp), Instant::now());
    db.send(DbRequest::Shutdown);
    let g = &m.home.runtime.github;
    assert_eq!(g.items.len(), 6);
    assert_eq!(g.notifications.len(), 3);
    assert_eq!(
        g.pulse.len(),
        1,
        "only the recent sparkline window is loaded"
    );
    let text = render(&m, 200, 60);
    assert!(text.contains("acme/web#7 PR ✗"), "{text}");
    assert!(text.contains("2 reviews · 1 assigned · 1 failing CI · 1 mention"));
    assert!(
        !text.contains("Green PR"),
        "passing authored PRs stay out of the inbox"
    );
}

#[test]
fn snapshot_github_widgets_rail() {
    for theme in ["dusk", "light"] {
        for (w, h) in SIZES {
            let m = model(theme, true, cache());
            insta::assert_snapshot!(
                format!("github_widgets_{w}x{h}_{theme}"),
                muster_tui::snapshot::styled(render(&m, w, h))
            );
        }
    }
}

#[test]
fn snapshot_github_widget_states() {
    let m = model("dusk", false, GithubCache::default());
    insta::assert_snapshot!(
        "github_widgets_not_connected_120x40_dusk",
        muster_tui::snapshot::styled(render(&m, 120, 40))
    );
    let m = model("dusk", true, GithubCache::default());
    insta::assert_snapshot!(
        "github_widgets_empty_120x40_dusk",
        muster_tui::snapshot::styled(render(&m, 120, 40))
    );
    let mut m = model("light", true, cache());
    m.glyphs.icon_set = IconSet::Ascii;
    insta::assert_snapshot!(
        "github_widgets_ascii_120x40_light",
        muster_tui::snapshot::styled(render(&m, 120, 40))
    );
}

/// Ticket 28 P-82: Repo Pulse metric columns line up across repos whose counts have different
/// widths (`★ 119 (-1)  issues 13` against `★ 44 (+4)  issues 5`).
#[test]
fn p82_repo_pulse_metric_columns_are_aligned() {
    for (w, h) in [(120, 40), (200, 60)] {
        let m = model("dusk", true, cache());
        let out = render(&m, w, h);
        let rows: Vec<&str> = out
            .lines()
            .filter(|l| l.contains("acme/web ") || l.contains("acme/api "))
            .filter(|l| l.contains("issues"))
            .collect();
        assert_eq!(rows.len(), 2, "{out}");
        for col in ["issues", "PRs"] {
            let at: Vec<usize> = rows
                .iter()
                .map(|r| r.chars().count() - r[r.find(col).unwrap()..].chars().count())
                .collect();
            assert_eq!(
                at[0],
                at[1],
                "`{col}` column at {w}x{h}:\n{}",
                rows.join("\n")
            );
        }
    }
}
