//! `cargo xtask perf`: the SPEC §13.4 performance budgets, measured against a deterministic
//! seeded database (10,000 tasks + 5,000 feed items by default).
//!
//! Three kinds of measurement:
//!
//! - **In process** (keypress -> frame, quick-add open -> typing, filter over 10k tasks): the real
//!   `muster_tui::Model` with its real `DbWorker` on the seeded database, drawing every frame
//!   through the same `AnchoredBackend<CrosstermBackend<_>>` stack as the TUI, into a sink instead
//!   of a terminal. A sample is `update(key)` plus the full frame render and escape-sequence
//!   encoding. These never touch the network or a secret store (the model's default store is the
//!   in-memory one; feed refresh, widget, daemon and AI effects are dropped).
//! - **Runtime** (cold start to first paint, idle CPU, memory): the built `muster` binary in a pty
//!   under `script(1)`, with sandbox `HOME` / XDG directories, a file secret store, notifications
//!   disabled and the proxy variables pointing at a closed port. The harness plays the terminal:
//!   it answers cursor-position and device-attribute queries and watches the output for the
//!   seeded marker task on Home. Memory is the larger of the lifetime peak physical footprint
//!   (`vmmap -summary`, read before quitting) and the peak of the `ps` RSS snapshots.
//! - **Binary size**: a copy of the release binary, fully stripped with `strip`.

use std::fmt::Write as _;
use std::fs;
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow, bail};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Span, Timestamp};
use muster_core::{
    AuditActor, DEFAULT_STEP, MusterConfig, MusterPaths, Priority, Project, ProjectId, Tag,
    TaskStatus, WorkspaceId,
};
use muster_store::{FeedsRepo, NewFeedItem, NewTask, ProjectsRepo, Store, TagsRepo, TasksRepo};
use muster_tui::feeds::worker::{FeedRequest, FeedWorker, FeedWorkerConfig};
use muster_tui::term_backend::AnchoredBackend;
use muster_tui::{ColorCapability, DbRequest, DbWorker, EffectCmd, Message, Model, Overlay, view};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::Rect;
use ratatui::{Terminal, TerminalOptions, Viewport};

/// Title of the seeded task the runtime harness waits for on Home ("Next up" widget).
pub const MARKER_TITLE: &str = "Perfmark cached home";

/// SPEC §13.4 budgets.
pub const COLD_START_BUDGET_MS: f64 = 150.0;
pub const KEYPRESS_P95_BUDGET_MS: f64 = 16.0;
pub const QUICK_ADD_BUDGET_MS: f64 = 50.0;
pub const FILTER_BUDGET_MS: f64 = 30.0;
pub const IDLE_CPU_BUDGET_PCT: f64 = 1.0;
pub const MEMORY_BUDGET_BYTES: u64 = 120_000_000;
pub const BINARY_BUDGET_BYTES: u64 = 25_000_000;

/// What to seed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SeedSpec {
    pub tasks: usize,
    pub feed_items: usize,
    pub seed: u64,
}

impl Default for SeedSpec {
    fn default() -> Self {
        Self {
            tasks: 10_000,
            feed_items: 5_000,
            seed: 26,
        }
    }
}

/// Deterministic pseudo-random numbers (PCG-style LCG), so every run seeds the same data.
#[derive(Debug, Clone)]
struct Lcg(u64);

impl Lcg {
    fn new(seed: u64) -> Self {
        Self(seed ^ 0x9E37_79B9_7F4A_7C15)
    }

    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0 >> 33
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len() as u64) as usize]
    }
}

const VERBS: &[&str] = &[
    "Review", "Draft", "Fix", "Plan", "Email", "Read", "Update", "Ship", "Call", "Refactor",
    "Test", "Write", "Book", "Clean up", "Prepare", "Outline", "Measure", "Archive",
];
const NOUNS: &[&str] = &[
    "quarterly report",
    "login flow",
    "invoice batch",
    "release notes",
    "garden beds",
    "onboarding guide",
    "API pagination",
    "team offsite",
    "tax documents",
    "search index",
    "conference talk",
    "backup restore drill",
    "dentist appointment",
    "design review",
    "flaky test",
    "budget sheet",
];
const PROJECTS: &[&str] = &[
    "launch", "website", "billing", "research", "garden", "reading", "infra", "hiring",
];
const TAGS: &[&str] = &[
    "review", "deep", "admin", "errand", "bug", "docs", "ops", "call", "email", "read", "plan",
    "perf",
];
const FEED_WORDS: &[&str] = &[
    "Rust",
    "SQLite",
    "terminal",
    "compiler",
    "kernel",
    "database",
    "browser",
    "protocol",
    "release",
    "benchmark",
    "allocator",
    "scheduler",
    "parser",
    "editor",
    "network",
    "cache",
];

/// A seeded sandbox: XDG roots under `root`, config files, and the database.
#[derive(Debug, Clone)]
pub struct Sandbox {
    pub root: PathBuf,
    pub paths: MusterPaths,
    pub config: MusterConfig,
}

impl Sandbox {
    /// Environment for a process that must only see this sandbox.
    #[must_use]
    pub fn env(&self) -> Vec<(String, String)> {
        let p = |s: &str| self.root.join(s).display().to_string();
        vec![
            ("HOME".into(), p("home")),
            ("XDG_CONFIG_HOME".into(), p("config")),
            ("XDG_DATA_HOME".into(), p("data")),
            ("XDG_STATE_HOME".into(), p("state")),
            ("TZ".into(), "UTC".into()),
            ("TERM".into(), "xterm-256color".into()),
            ("COLORTERM".into(), "truecolor".into()),
            ("LANG".into(), "en_US.UTF-8".into()),
            ("PATH".into(), "/usr/bin:/bin".into()),
            (
                "MUSTER_SECRET_STORE".into(),
                format!("file:{}", p("secrets.json")),
            ),
            ("MUSTER_EXIT_WITH_PARENT".into(), "1".into()),
            ("HTTP_PROXY".into(), "http://127.0.0.1:9".into()),
            ("HTTPS_PROXY".into(), "http://127.0.0.1:9".into()),
            ("ALL_PROXY".into(), "http://127.0.0.1:9".into()),
            ("NO_PROXY".into(), "127.0.0.1,localhost".into()),
        ]
    }
}

/// Counts of what [`seed_sandbox`] wrote.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SeedReport {
    pub tasks: usize,
    pub open_tasks: usize,
    pub feed_items: usize,
    pub feed_sources: usize,
}

/// Create the default config files and database under `root` (as `muster init --defaults` would),
/// disable notifications, and seed `spec.tasks` tasks and `spec.feed_items` cached feed items.
pub fn seed_sandbox(root: &Path, spec: SeedSpec) -> Result<(Sandbox, SeedReport)> {
    for dir in ["home", "config", "data", "state"] {
        fs::create_dir_all(root.join(dir))?;
    }
    let paths = MusterPaths::from_roots(
        root.join("config/muster"),
        root.join("data/muster"),
        root.join("state/muster"),
    );
    let (mut store, _) =
        muster_cli::bootstrap::bootstrap(&paths).map_err(|e| anyhow!("bootstrap: {e}"))?;
    let cfg_file = paths.config_file();
    let mut text = fs::read_to_string(&cfg_file)?;
    if !text.contains("[notifications]") {
        text.push_str("\n[notifications]\nenabled = false\n");
        fs::write(&cfg_file, text)?;
    }
    let config = muster_cli::bootstrap::load_config(&paths).map_err(|e| anyhow!("config: {e}"))?;

    let now = Timestamp::now();
    let mut rng = Lcg::new(spec.seed);
    let mut report = seed_tasks(&mut store, spec.tasks, &mut rng, now)?;
    let (items, sources) = seed_feeds(&mut store, &config, spec.feed_items, &mut rng, now)?;
    report.feed_items = items;
    report.feed_sources = sources;
    Ok((
        Sandbox {
            root: root.to_path_buf(),
            paths,
            config,
        },
        report,
    ))
}

fn personal_workspace(store: &Store) -> Result<WorkspaceId> {
    let id: String = store.connection().query_row(
        "SELECT id FROM workspaces WHERE slug = 'personal';",
        [],
        |r| r.get(0),
    )?;
    WorkspaceId::parse(&id).map_err(|e| anyhow!("workspace id: {e}"))
}

fn seed_tasks(
    store: &mut Store,
    count: usize,
    rng: &mut Lcg,
    now: Timestamp,
) -> Result<SeedReport> {
    let ws = personal_workspace(store)?;
    let today = now.to_zoned_datetime(TimeZone::UTC).date();
    let mut report = SeedReport::default();
    let rng_ref = rng;
    store
        .batch(AuditActor::User, now, |b| {
            let mut projects = Vec::new();
            for (i, name) in PROJECTS.iter().enumerate() {
                let project = Project {
                    id: ProjectId::new(),
                    workspace_id: ws,
                    name: (*name).to_owned(),
                    slug: (*name).to_owned(),
                    description: String::new(),
                    color: None,
                    icon: None,
                    archived: false,
                    position: (i as f64 + 1.0) * DEFAULT_STEP,
                    created_at: now,
                    updated_at: now,
                };
                projects.push(ProjectsRepo::create(b, &project)?.id);
            }
            let mut tags = Vec::new();
            for name in TAGS {
                let tag = Tag::new(name, None)?;
                tags.push(TagsRepo::create(b, &tag)?.id);
            }

            // The marker: next, urgent and overdue. No other seeded task is due within a week, so
            // it keeps the highest urgency after the TUI's daily urgency recompute and tops
            // "Next up" on Home.
            let mut marker = NewTask::new(MARKER_TITLE, ws);
            marker.status = TaskStatus::Next;
            marker.priority = Priority::Urgent;
            marker.due_at = now.checked_sub(SignedDuration::from_hours(72)).ok();
            marker.urgency = 1_000.0;
            marker.position = DEFAULT_STEP;
            TasksRepo::create(b, marker)?;
            report.tasks += 1;
            report.open_tasks += 1;

            for i in 1..count {
                let title = format!("{} {} {}", rng_ref.pick(VERBS), rng_ref.pick(NOUNS), i);
                let mut t = NewTask::new(title, ws);
                t.status = match rng_ref.below(100) {
                    0..=9 => TaskStatus::Inbox,
                    10..=44 => TaskStatus::Todo,
                    45..=56 => TaskStatus::Next,
                    57..=61 => TaskStatus::Waiting,
                    62..=69 => TaskStatus::Someday,
                    70..=97 => TaskStatus::Done,
                    _ => TaskStatus::Cancelled,
                };
                t.priority = match rng_ref.below(5) {
                    0 => Priority::None,
                    1 => Priority::Low,
                    2 => Priority::Medium,
                    3 => Priority::High,
                    _ => Priority::Urgent,
                };
                if rng_ref.below(10) < 8 {
                    t.project_id = Some(*rng_ref.pick(&projects));
                }
                let ntags = rng_ref.below(3) as usize;
                for _ in 0..ntags {
                    t.tags.push(*rng_ref.pick(&tags));
                }
                if rng_ref.below(10) < 4 {
                    let days = rng_ref.below(60) as i64 + 7;
                    t.due_at = now.checked_add(SignedDuration::from_hours(24 * days)).ok();
                }
                if rng_ref.below(20) == 0 {
                    let days = rng_ref.below(7) as i64;
                    t.scheduled_for = today.checked_add(Span::new().days(days)).ok();
                }
                if rng_ref.below(3) == 0 {
                    t.estimate_min = Some([15, 30, 45, 60, 90, 120][rng_ref.below(6) as usize]);
                }
                if t.status == TaskStatus::Waiting {
                    t.waiting_on = Some("vendor reply".to_owned());
                }
                if i % 7 == 0 {
                    t.description = "Notes: check the previous thread, then update the doc and \
                                     link the result here."
                        .to_owned();
                }
                t.urgency = f64::from(t.priority as u8) * 3.0 + rng_ref.below(100) as f64 / 10.0;
                t.position = (i as f64 + 1.0) * DEFAULT_STEP;
                if !matches!(t.status, TaskStatus::Done | TaskStatus::Cancelled) {
                    report.open_tasks += 1;
                }
                TasksRepo::create(b, t)?;
                report.tasks += 1;
            }
            Ok(())
        })
        .context("seeding tasks")?;
    Ok(report)
}

fn seed_feeds(
    store: &mut Store,
    config: &MusterConfig,
    count: usize,
    rng: &mut Lcg,
    now: Timestamp,
) -> Result<(usize, usize)> {
    muster_feeds::sync_config(store.connection_mut(), &config.feeds, now)
        .map_err(|e| anyhow!("feeds sync: {e}"))?;
    let sources: Vec<_> = FeedsRepo::list_sources(store.connection())?
        .into_iter()
        .filter(|s| s.enabled)
        .collect();
    if sources.is_empty() {
        bail!("the default feeds.toml has no enabled sources to seed");
    }
    let mut per_source: Vec<Vec<NewFeedItem>> = vec![Vec::new(); sources.len()];
    for i in 0..count {
        let published = now
            .checked_sub(SignedDuration::from_mins(2 * i as i64 + 1))
            .unwrap_or(now);
        let item = NewFeedItem {
            canonical_url: format!("https://news.example.com/item/{i}"),
            title: format!(
                "{} {} notes, part {i}",
                rng.pick(FEED_WORDS),
                rng.pick(FEED_WORDS).to_lowercase()
            ),
            author: Some(format!("author{}", rng.below(200))),
            published_at: Some(published),
            summary: Some("A short summary of the linked article.".to_owned()),
            tags: Vec::new(),
            external_id: Some(i.to_string()),
            score: Some(rng.below(500) as i64),
            comments_count: Some(rng.below(120) as i64),
            discussion_url: None,
            position: Some(i as i64),
        };
        per_source[i % sources.len()].push(item);
    }
    let conn = store.connection_mut();
    let mut written = 0;
    for (source, items) in sources.iter().zip(per_source) {
        let report = FeedsRepo::upsert_items(conn, &source.id, &items, now)?;
        written += report.inserted;
        FeedsRepo::record_fetch_success(conn, &source.id, None, None, now)?;
    }
    Ok((written, sources.len()))
}

// ---------------------------------------------------------------------------
// In-process measurements
// ---------------------------------------------------------------------------

type SinkTerminal = Terminal<AnchoredBackend<CrosstermBackend<io::Sink>>>;

/// The real model + DB worker on a seeded sandbox, drawing into a sink.
pub struct Harness {
    pub model: Model,
    db: DbWorker,
    feeds: FeedWorker,
    terminal: SinkTerminal,
    size: (u16, u16),
    pending_db: usize,
}

fn key(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
}

fn code(c: KeyCode) -> KeyEvent {
    KeyEvent::new(c, KeyModifiers::NONE)
}

impl Harness {
    /// Boot the model like `runtime::run_tui` does (minus terminal, daemon link and network
    /// workers) and wait for the task snapshot and the feed cache.
    pub fn boot(sb: &Sandbox, width: u16, height: u16) -> Result<Self> {
        let now = Instant::now();
        let mut model = Model::new(
            sb.config.clone(),
            Some(sb.paths.themes_dir()),
            ColorCapability::TrueColor,
            now,
        );
        model.init_home(sb.paths.home_file(), sb.paths.config_file(), now);
        model.init_feeds(Some(sb.paths.feeds_file()));
        let feeds = FeedWorker::spawn(FeedWorkerConfig::new(
            sb.paths.db_file(),
            sb.config.feeds.clone(),
            Some(sb.paths.feeds_file()),
        ));
        feeds.send(FeedRequest::LoadCache);
        let db = DbWorker::spawn_path(sb.paths.db_file())?;
        db.send(DbRequest::LoadSnapshot);
        let backend = AnchoredBackend::new(CrosstermBackend::new(io::sink()));
        let terminal = Terminal::with_options(
            backend,
            TerminalOptions {
                viewport: Viewport::Fixed(Rect::new(0, 0, width, height)),
            },
        )?;
        let mut h = Self {
            model,
            db,
            feeds,
            terminal,
            size: (width, height),
            pending_db: 1,
        };
        h.settle()?;
        let cache = h
            .feeds
            .recv_timeout(Duration::from_secs(60))
            .context("feed cache did not load")?;
        let cmds = h.model.update(Message::Feed(cache), Instant::now());
        h.apply(cmds);
        h.settle()?;
        if h.model.tasks.is_empty() {
            bail!("the task snapshot is empty");
        }
        h.draw()?;
        Ok(h)
    }

    /// Forward DB effects to the worker; drop everything that would reach the network, the
    /// daemon, an AI provider, the clipboard or another process.
    fn apply(&mut self, cmds: Vec<EffectCmd>) {
        for cmd in cmds {
            match cmd {
                EffectCmd::Db(req) => {
                    self.db.send(req);
                    self.pending_db += 1;
                }
                EffectCmd::Feed(FeedRequest::LoadCache) => self.feeds.send(FeedRequest::LoadCache),
                _ => {}
            }
        }
    }

    /// Wait for every outstanding DB response and feed it to the model.
    fn settle(&mut self) -> Result<()> {
        while self.pending_db > 0 {
            let resp = self
                .db
                .recv_timeout(Duration::from_secs(60))
                .context("DB worker did not answer")?;
            self.pending_db -= 1;
            let cmds = self.model.update(Message::Db(resp), Instant::now());
            self.apply(cmds);
        }
        for resp in self.feeds.drain() {
            let cmds = self.model.update(Message::Feed(resp), Instant::now());
            self.apply(cmds);
        }
        Ok(())
    }

    fn draw(&mut self) -> Result<()> {
        let model = &self.model;
        self.terminal.draw(|f| view::render(f, model))?;
        self.model.dirty = false;
        Ok(())
    }

    /// One keypress: `update` plus the frame it produces (timed), then the DB round trip and the
    /// follow-up frame (not timed: it is the response to the worker, not to the key).
    pub fn press(&mut self, ev: KeyEvent) -> Result<Duration> {
        let t0 = Instant::now();
        let cmds = self.model.update(Message::Key(ev), t0);
        self.draw()?;
        let dt = t0.elapsed();
        self.apply(cmds);
        if self.pending_db > 0 {
            self.settle()?;
            self.draw()?;
        }
        Ok(dt)
    }

    /// The current model rendered as plain text (for sanity checks).
    pub fn screen_text(&self) -> Result<String> {
        let (width, height) = self.size;
        let mut t = Terminal::new(ratatui::backend::TestBackend::new(width, height))?;
        t.draw(|f| view::render(f, &self.model))?;
        let buf = t.backend().buffer();
        let mut out = String::new();
        for y in 0..height {
            for x in 0..width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        Ok(out)
    }
}

/// Latency samples in milliseconds.
#[derive(Debug, Clone, Default)]
pub struct Samples(pub Vec<f64>);

impl Samples {
    pub fn push(&mut self, d: Duration) {
        self.0.push(d.as_secs_f64() * 1_000.0);
    }

    /// Nearest-rank percentile (`p` in 0..=100).
    #[must_use]
    pub fn percentile(&self, p: f64) -> f64 {
        if self.0.is_empty() {
            return f64::NAN;
        }
        let mut v = self.0.clone();
        v.sort_by(f64::total_cmp);
        let rank = ((p / 100.0) * v.len() as f64).ceil() as usize;
        v[rank.clamp(1, v.len()) - 1]
    }

    #[must_use]
    pub fn max(&self) -> f64 {
        self.0.iter().copied().fold(f64::NAN, f64::max)
    }

    #[must_use]
    pub fn median(&self) -> f64 {
        self.percentile(50.0)
    }
}

/// In-process results for one terminal size.
#[derive(Debug, Clone, Default)]
pub struct InProcessResult {
    pub size: (u16, u16),
    pub keypress: Samples,
    pub quick_add: Samples,
    pub filter: Samples,
    /// `visible_tasks()` alone (filter + sort, no render) per filter keystroke.
    pub filter_eval: Samples,
    pub marker_on_home: bool,
}

/// Queries typed into the `/` filter on the Tasks screen (one sample per keystroke).
pub const FILTER_QUERIES: &[&str] = &[
    "report",
    "#review due:<+7d",
    "priority:>=3 status:open",
    "+billing or +infra -#ops",
    "is:overdue",
];

/// Run the in-process measurements at `width` x `height`.
pub fn measure_in_process(sb: &Sandbox, width: u16, height: u16) -> Result<InProcessResult> {
    let mut h = Harness::boot(sb, width, height)?;
    let mut r = InProcessResult {
        size: (width, height),
        marker_on_home: h.screen_text()?.contains(MARKER_TITLE),
        ..InProcessResult::default()
    };

    // Keypress -> frame: list navigation, layouts and screen switches over the 10k tasks.
    let mut script: Vec<KeyEvent> = vec![key('4')];
    script.extend(std::iter::repeat_n(key('j'), 150));
    script.extend(std::iter::repeat_n(key('k'), 50));
    script.extend([key('G'), key('g'), key('g')]);
    for _ in 0..3 {
        script.push(key('w'));
        script.extend(std::iter::repeat_n(key('j'), 15));
    }
    for _ in 0..3 {
        for screen in ['1', '2', '3', '4', '5', '6', '7'] {
            script.push(key(screen));
            script.extend(std::iter::repeat_n(key('j'), 5));
        }
    }
    script.push(key('1'));
    script.extend(std::iter::repeat_n(code(KeyCode::Tab), 6));
    for ev in script {
        let dt = h.press(ev)?;
        r.keypress.push(dt);
    }
    close_overlays(&mut h)?;

    // Quick-add open -> typing: `a` on Tasks, then the first typed character.
    h.press(key('4'))?;
    for _ in 0..30 {
        let open = h.press(key('a'))?;
        if !matches!(h.model.overlay, Overlay::QuickAdd(_)) {
            bail!("`a` did not open Quick-add");
        }
        let typed = h.press(key('x'))?;
        r.quick_add.push(open + typed);
        close_overlays(&mut h)?;
    }

    // Filter over 10k tasks: every keystroke re-filters the whole list.
    for query in FILTER_QUERIES {
        h.press(key('/'))?;
        for c in query.chars() {
            let dt = h.press(key(c))?;
            r.filter.push(dt);
            let t0 = Instant::now();
            let n = h.model.visible_tasks().len();
            r.filter_eval.push(t0.elapsed());
            std::hint::black_box(n);
        }
        let dt = h.press(code(KeyCode::Enter))?;
        r.filter.push(dt);
        close_overlays(&mut h)?;
        h.press(code(KeyCode::Esc))?;
    }
    Ok(r)
}

fn close_overlays(h: &mut Harness) -> Result<()> {
    for _ in 0..4 {
        if matches!(h.model.overlay, Overlay::None) {
            return Ok(());
        }
        h.press(code(KeyCode::Esc))?;
        if matches!(h.model.overlay, Overlay::QuitPrompt) {
            continue;
        }
    }
    if matches!(h.model.overlay, Overlay::None) {
        Ok(())
    } else {
        // A discard confirmation: accept it.
        h.press(key('y'))?;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Runtime measurements (the built binary in a pty)
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
struct PtyEvents {
    pid: Option<u32>,
    pid_at: Option<Instant>,
    alt_screen_at: Option<Instant>,
    marker_at: Option<Instant>,
    bytes: usize,
    /// The first 4 MiB of output, for diagnosing a run that never painted.
    raw: Vec<u8>,
}

/// `muster` running in a pty under `script(1)`; the reader thread plays the terminal.
struct PtyRun {
    script: Child,
    input: Arc<Mutex<ChildStdin>>,
    events: Arc<Mutex<PtyEvents>>,
    reader: Option<std::thread::JoinHandle<()>>,
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

impl PtyRun {
    fn spawn(bin: &Path, sb: &Sandbox, cols: u16, rows: u16) -> Result<Self> {
        let inner = format!(
            "stty rows {rows} cols {cols}; echo MUSTER_PID=$$; exec '{}'",
            bin.display()
        );
        let mut cmd = Command::new("script");
        if cfg!(target_os = "macos") {
            cmd.args(["-q", "/dev/null", "sh", "-c", &inner]);
        } else {
            cmd.args(["-qec", &inner, "/dev/null"]);
        }
        cmd.env_clear();
        for (k, v) in sb.env() {
            cmd.env(k, v);
        }
        let mut script = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .context("spawning script(1)")?;
        let mut out = script.stdout.take().context("pty stdout")?;
        let input = Arc::new(Mutex::new(script.stdin.take().context("pty stdin")?));
        let events = Arc::new(Mutex::new(PtyEvents::default()));
        let (ev, inp) = (Arc::clone(&events), Arc::clone(&input));
        let reader = std::thread::spawn(move || {
            let mut seen: Vec<u8> = Vec::new();
            let mut buf = [0u8; 65_536];
            let mut answered_cpr = 0usize;
            let mut answered_da = 0usize;
            let mut answered_dsr = 0usize;
            loop {
                let n = match out.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => n,
                };
                let at = Instant::now();
                seen.extend_from_slice(&buf[..n]);
                let mut e = ev.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                e.bytes += n;
                if e.raw.len() < 4 << 20 {
                    e.raw.extend_from_slice(&buf[..n]);
                }
                if e.pid.is_none()
                    && let Some(pos) = find(&seen, b"MUSTER_PID=")
                    && let Some(end) = seen[pos..].iter().position(|b| *b == b'\n')
                {
                    let num = String::from_utf8_lossy(&seen[pos + 11..pos + end]);
                    e.pid = num.trim().parse().ok();
                    e.pid_at = Some(at);
                }
                if e.alt_screen_at.is_none() && find(&seen, b"\x1b[?1049h").is_some() {
                    e.alt_screen_at = Some(at);
                }
                if e.marker_at.is_none() && find(&seen, MARKER_TITLE.as_bytes()).is_some() {
                    e.marker_at = Some(at);
                }
                // Answer like a terminal: cursor position, primary device attributes and device
                // status (the graphics probe's sentinel). Graphics and cell-size queries go
                // unanswered, as in a terminal without image support.
                let text = String::from_utf8_lossy(&seen);
                let cpr = text.matches("\u{1b}[6n").count();
                let da = text.matches("\u{1b}[c").count() + text.matches("\u{1b}[0c").count();
                let dsr = text.matches("\u{1b}[5n").count();
                drop(e);
                let mut w = inp
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                while answered_cpr < cpr {
                    answered_cpr += 1;
                    let _ = w.write_all(b"\x1b[1;1R");
                }
                while answered_da < da {
                    answered_da += 1;
                    let _ = w.write_all(b"\x1b[?62;22c");
                }
                while answered_dsr < dsr {
                    answered_dsr += 1;
                    let _ = w.write_all(b"\x1b[0n");
                }
                let _ = w.flush();
                drop(w);
                // Keep memory bounded once startup is over: only a tail is needed for queries.
                if seen.len() > 4 << 20 {
                    let keep = seen.split_off(seen.len() - 4096);
                    seen = keep;
                    answered_cpr = String::from_utf8_lossy(&seen).matches("\u{1b}[6n").count();
                    answered_dsr = String::from_utf8_lossy(&seen).matches("\u{1b}[5n").count();
                    answered_da = String::from_utf8_lossy(&seen).matches("\u{1b}[c").count()
                        + String::from_utf8_lossy(&seen).matches("\u{1b}[0c").count();
                }
            }
        });
        Ok(Self {
            script,
            input,
            events,
            reader: Some(reader),
        })
    }

    fn wait_for<T>(&self, timeout: Duration, f: impl Fn(&PtyEvents) -> Option<T>) -> Option<T> {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if let Some(v) = f(&self
                .events
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner))
            {
                return Some(v);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        None
    }

    fn send(&self, bytes: &[u8]) {
        let mut w = self
            .input
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _ = w.write_all(bytes);
        let _ = w.flush();
    }

    fn pid(&self) -> Option<u32> {
        self.events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pid
    }

    /// `Q` (quit immediately), then make sure nothing is left running.
    fn quit(mut self) {
        let pid = self.pid();
        self.send(b"Q");
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if let Ok(Some(_)) = self.script.try_wait() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        if let Some(pid) = pid
            && process_alive(pid)
        {
            let _ = Command::new("kill")
                .args(["-KILL", &pid.to_string()])
                .status();
        }
        let _ = self.script.kill();
        let _ = self.script.wait();
        if let Some(r) = self.reader.take() {
            let _ = r.join();
        }
    }
}

fn process_alive(pid: u32) -> bool {
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// `ps -o <field>= -p <pid>` as text.
fn ps_field(pid: u32, field: &str) -> Result<String> {
    let out = Command::new("ps")
        .args(["-o", &format!("{field}="), "-p", &pid.to_string()])
        .output()?;
    let s = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if s.is_empty() {
        bail!("ps: no `{field}` for pid {pid} (exited?)");
    }
    Ok(s)
}

/// Parse `ps` cumulative CPU time (`[[dd-]hh:]mm:ss.cc`) into seconds.
pub fn parse_cpu_time(s: &str) -> Option<f64> {
    let (days, rest) = match s.split_once('-') {
        Some((d, r)) => (d.trim().parse::<f64>().ok()?, r),
        None => (0.0, s),
    };
    let mut secs = 0.0;
    for part in rest.trim().split(':') {
        secs = secs * 60.0 + part.parse::<f64>().ok()?;
    }
    Some(days * 86_400.0 + secs)
}

fn rss_bytes(pid: u32) -> Result<u64> {
    let kb: u64 = ps_field(pid, "rss")?.parse().context("rss")?;
    Ok(kb * 1024)
}

/// Parse the lifetime peak from `vmmap -summary` output (`Physical footprint (peak):  85.2M`).
pub fn parse_vmmap_peak(s: &str) -> Option<u64> {
    let v = s
        .lines()
        .find_map(|l| l.trim().strip_prefix("Physical footprint (peak):"))?
        .trim();
    let (num, unit) = v.split_at(v.find(|c: char| c.is_ascii_alphabetic())?);
    let mult = match unit.trim() {
        "B" => 1.0,
        "K" | "KB" => 1024.0,
        "M" | "MB" => 1024.0 * 1024.0,
        "G" | "GB" => 1024.0 * 1024.0 * 1024.0,
        _ => return None,
    };
    let n: f64 = num.trim().parse().ok()?;
    Some((n * mult).round() as u64)
}

/// Lifetime peak physical footprint of `pid` (macOS `vmmap -summary`), which catches transient
/// peaks between the RSS snapshots.
fn peak_footprint_bytes(pid: u32) -> Result<u64> {
    let out = Command::new("vmmap")
        .args(["-summary", &pid.to_string()])
        .stderr(Stdio::null())
        .output()
        .context("vmmap")?;
    let text = String::from_utf8_lossy(&out.stdout);
    parse_vmmap_peak(&text).context("vmmap: no `Physical footprint (peak)` line")
}

fn cpu_secs(pid: u32) -> Result<f64> {
    let s = ps_field(pid, "time")?;
    parse_cpu_time(&s).with_context(|| format!("cpu time `{s}`"))
}

/// Runtime results.
#[derive(Debug, Clone, Default)]
pub struct RuntimeResult {
    /// pid line -> marker task painted on Home (ms), one per run.
    pub cold_start: Samples,
    /// pid line -> alternate screen entered (ms).
    pub first_frame: Samples,
    pub idle_cpu_pct: f64,
    pub idle_secs: f64,
    /// Largest of the `ps` RSS snapshots in `rss_by_screen`.
    pub peak_rss: u64,
    pub rss_by_screen: Vec<(String, u64)>,
    /// Lifetime peak physical footprint (`vmmap -summary`), read once before quitting; `None`
    /// when `vmmap` is unavailable.
    pub peak_footprint: Option<u64>,
}

impl RuntimeResult {
    /// The value the memory budget is checked against: the larger of the sampled peak RSS and
    /// the lifetime peak physical footprint.
    pub fn memory_peak(&self) -> u64 {
        self.peak_rss.max(self.peak_footprint.unwrap_or(0))
    }
}

/// Cold starts (`runs` measured after one warm-up) plus one long session for memory and idle CPU.
pub fn measure_runtime(
    bin: &Path,
    sb: &Sandbox,
    runs: usize,
    idle: Duration,
) -> Result<RuntimeResult> {
    let mut r = RuntimeResult::default();
    for i in 0..=runs {
        let run = PtyRun::spawn(bin, sb, 120, 40)?;
        let got = run.wait_for(Duration::from_secs(20), |e| {
            Some((e.pid_at?, e.alt_screen_at?, e.marker_at?))
        });
        let Some((pid_at, alt_at, marker_at)) = got else {
            let (bytes, raw) = run
                .events
                .lock()
                .map(|e| (e.bytes, e.raw.clone()))
                .unwrap_or_default();
            let dump = sb.root.join(format!("pty-cold-start-{i}.log"));
            let _ = fs::write(&dump, raw);
            run.quit();
            bail!(
                "cold start {i}: the marker task never appeared on Home ({bytes} bytes of output, \
                 saved to {})",
                dump.display()
            );
        };
        if i > 0 {
            r.cold_start
                .push(marker_at.saturating_duration_since(pid_at));
            r.first_frame.push(alt_at.saturating_duration_since(pid_at));
        }
        run.quit();
    }

    let run = PtyRun::spawn(bin, sb, 120, 40)?;
    let pid = run
        .wait_for(Duration::from_secs(20), |e| e.marker_at.and(e.pid))
        .context("session: Home never painted")?;
    let sample = |label: &str, r: &mut RuntimeResult| -> Result<()> {
        let rss = rss_bytes(pid)?;
        r.peak_rss = r.peak_rss.max(rss);
        r.rss_by_screen.push((label.to_owned(), rss));
        Ok(())
    };
    std::thread::sleep(Duration::from_millis(1_500));
    sample("home", &mut r)?;
    for (k, label) in [
        (b"4", "tasks"),
        (b"6", "feeds"),
        (b"2", "today"),
        (b"5", "calendar"),
        (b"3", "inbox"),
        (b"7", "review"),
        (b"1", "home (again)"),
    ] {
        run.send(k);
        std::thread::sleep(Duration::from_millis(1_500));
        sample(label, &mut r)?;
    }
    // Idle on Home: no input, no animation.
    std::thread::sleep(Duration::from_secs(2));
    let c0 = cpu_secs(pid)?;
    let t0 = Instant::now();
    std::thread::sleep(idle);
    let c1 = cpu_secs(pid)?;
    let wall = t0.elapsed().as_secs_f64();
    r.idle_secs = wall;
    r.idle_cpu_pct = (c1 - c0) / wall * 100.0;
    sample("after idle", &mut r)?;
    r.peak_footprint = match peak_footprint_bytes(pid) {
        Ok(b) => Some(b),
        Err(e) => {
            eprintln!(
                "warning: lifetime peak footprint unavailable ({e:#}); memory uses RSS samples"
            );
            None
        }
    };
    run.quit();
    Ok(r)
}

/// Size of `bin` after a full `strip` of a copy (Cargo's `strip = true` keeps global symbols).
pub fn stripped_size(bin: &Path, scratch: &Path) -> Result<(u64, u64)> {
    let as_built = fs::metadata(bin)
        .with_context(|| format!("release binary `{}`", bin.display()))?
        .len();
    let copy = scratch.join("muster.stripped");
    fs::copy(bin, &copy)?;
    let status = Command::new("strip").arg(&copy).status().context("strip")?;
    if !status.success() {
        bail!("strip failed on {}", copy.display());
    }
    let stripped = fs::metadata(&copy)?.len();
    let _ = fs::remove_file(&copy);
    Ok((as_built, stripped))
}

// ---------------------------------------------------------------------------
// Report
// ---------------------------------------------------------------------------

/// One row of the budget table.
#[derive(Debug, Clone, PartialEq)]
pub struct BudgetRow {
    pub metric: &'static str,
    pub budget: String,
    pub measured: String,
    pub method: String,
    /// `None` when the metric was not measured (skipped).
    pub pass: Option<bool>,
}

impl BudgetRow {
    fn ms(metric: &'static str, budget: f64, le: bool, value: f64, method: String) -> Self {
        let pass = if value.is_nan() {
            None
        } else if le {
            Some(value <= budget)
        } else {
            Some(value < budget)
        };
        Self {
            metric,
            budget: format!("{} {budget:.0} ms", if le { "<=" } else { "<" }),
            measured: if value.is_nan() {
                "skipped".into()
            } else {
                format!("{value:.2} ms")
            },
            method,
            pass,
        }
    }

    fn skipped(metric: &'static str, budget: String, why: &str) -> Self {
        Self {
            metric,
            budget,
            measured: "skipped".into(),
            method: why.to_owned(),
            pass: None,
        }
    }
}

/// Everything one `perf` run measured.
#[derive(Debug, Clone, Default)]
pub struct PerfReport {
    pub seed: SeedReport,
    pub in_process: Vec<InProcessResult>,
    pub runtime: Option<RuntimeResult>,
    pub runtime_skip_reason: Option<String>,
    pub binary: Option<(u64, u64)>,
    pub binary_skip_reason: Option<String>,
    /// Host and load averages before / after the run (wall-clock numbers depend on both).
    pub host: String,
}

fn worst<F: Fn(&InProcessResult) -> f64>(
    rs: &[InProcessResult],
    f: F,
) -> (f64, Option<(u16, u16)>) {
    rs.iter()
        .map(|r| (f(r), Some(r.size)))
        .fold((f64::NAN, None), |acc, x| {
            if acc.0.is_nan() || x.0 > acc.0 {
                x
            } else {
                acc
            }
        })
}

impl PerfReport {
    /// The seven §13.4 rows.
    #[must_use]
    pub fn rows(&self) -> Vec<BudgetRow> {
        let mut rows = Vec::new();
        match &self.runtime {
            Some(rt) => rows.push(BudgetRow::ms(
                "Cold start to first paint (cached Home)",
                COLD_START_BUDGET_MS,
                true,
                rt.cold_start.median(),
                format!(
                    "pty, exec -> seeded task painted on Home; median of {} (max {:.1} ms, \
                     alt screen at {:.1} ms median)",
                    rt.cold_start.0.len(),
                    rt.cold_start.max(),
                    rt.first_frame.median()
                ),
            )),
            None => rows.push(BudgetRow::skipped(
                "Cold start to first paint (cached Home)",
                "<= 150 ms".into(),
                self.runtime_skip_reason
                    .as_deref()
                    .unwrap_or("runtime skipped"),
            )),
        }
        let sizes = |rs: &[InProcessResult]| {
            rs.iter()
                .map(|r| format!("{}x{}", r.size.0, r.size.1))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let (kp, kp_at) = worst(&self.in_process, |r| r.keypress.percentile(95.0));
        let n_kp: usize = self.in_process.iter().map(|r| r.keypress.0.len()).sum();
        rows.push(BudgetRow::ms(
            "Keypress -> frame (p95)",
            KEYPRESS_P95_BUDGET_MS,
            true,
            kp,
            format!(
                "in-process update + full frame encode; worst p95 of {} ({n_kp} keys{})",
                sizes(&self.in_process),
                kp_at
                    .map(|s| format!(", worst at {}x{}", s.0, s.1))
                    .unwrap_or_default()
            ),
        ));
        let (qa, _) = worst(&self.in_process, |r| r.quick_add.percentile(95.0));
        rows.push(BudgetRow::ms(
            "Quick-add open -> typing",
            QUICK_ADD_BUDGET_MS,
            true,
            qa,
            "in-process `a` frame + first typed char frame; p95 of 30 per size".into(),
        ));
        let (fl, _) = worst(&self.in_process, |r| r.filter.percentile(95.0));
        let (fl_max, _) = worst(&self.in_process, |r| r.filter.max());
        let (fe, _) = worst(&self.in_process, |r| r.filter_eval.max());
        rows.push(BudgetRow::ms(
            "Filter over 10k tasks",
            FILTER_BUDGET_MS,
            true,
            fl,
            format!(
                "in-process `/` keystroke re-filter + frame on Tasks; p95 (max {fl_max:.2} ms; \
                 filter+sort alone max {fe:.2} ms)"
            ),
        ));
        match &self.runtime {
            Some(rt) => {
                rows.push(BudgetRow {
                    metric: "Idle CPU (TUI open, no animation)",
                    budget: "< 1 %".into(),
                    measured: format!("{:.3} %", rt.idle_cpu_pct),
                    method: format!(
                        "pty, Home idle, ps cputime delta over {:.1} s",
                        rt.idle_secs
                    ),
                    pass: Some(rt.idle_cpu_pct < IDLE_CPU_BUDGET_PCT),
                });
                rows.push(BudgetRow {
                    metric: "Memory (10k tasks, 5k feed items)",
                    budget: format!("< {MEMORY_BUDGET_BYTES} B"),
                    measured: format!(
                        "{} B ({:.1} MB)",
                        rt.memory_peak(),
                        rt.memory_peak() as f64 / 1e6
                    ),
                    method: match rt.peak_footprint {
                        Some(f) => format!(
                            "pty, visiting Home, Tasks, Feeds, Today, Calendar, Inbox, Review: max \
                             of lifetime peak phys footprint (vmmap, {f} B) and sampled peak RSS \
                             (ps, {} B)",
                            rt.peak_rss
                        ),
                        None => "pty, visiting Home, Tasks, Feeds, Today, Calendar, Inbox, \
                                 Review: sampled peak RSS only (9 ps snapshots; vmmap unavailable)"
                            .into(),
                    },
                    pass: Some(rt.memory_peak() < MEMORY_BUDGET_BYTES),
                });
            }
            None => {
                let why = self
                    .runtime_skip_reason
                    .as_deref()
                    .unwrap_or("runtime skipped");
                rows.push(BudgetRow::skipped(
                    "Idle CPU (TUI open, no animation)",
                    "< 1 %".into(),
                    why,
                ));
                rows.push(BudgetRow::skipped(
                    "Memory (10k tasks, 5k feed items)",
                    format!("< {MEMORY_BUDGET_BYTES} B"),
                    why,
                ));
            }
        }
        match self.binary {
            Some((built, stripped)) => rows.push(BudgetRow {
                metric: "Binary size (release, stripped)",
                budget: format!("< {BINARY_BUDGET_BYTES} B"),
                measured: format!("{stripped} B"),
                method: format!("`strip` of a copy of the release binary ({built} B as built)"),
                pass: Some(stripped < BINARY_BUDGET_BYTES),
            }),
            None => rows.push(BudgetRow::skipped(
                "Binary size (release, stripped)",
                format!("< {BINARY_BUDGET_BYTES} B"),
                self.binary_skip_reason.as_deref().unwrap_or("skipped"),
            )),
        }
        rows
    }

    /// The budget table as plain text.
    #[must_use]
    pub fn table(&self) -> String {
        let rows = self.rows();
        let w0 = rows.iter().map(|r| r.metric.len()).max().unwrap_or(0);
        let w1 = rows.iter().map(|r| r.budget.len()).max().unwrap_or(0);
        let w2 = rows.iter().map(|r| r.measured.len()).max().unwrap_or(0);
        let mut out = String::new();
        if !self.host.is_empty() {
            let _ = writeln!(out, "host: {}", self.host);
        }
        let _ = writeln!(
            out,
            "seeded: {} tasks ({} open), {} feed items in {} sources",
            self.seed.tasks, self.seed.open_tasks, self.seed.feed_items, self.seed.feed_sources
        );
        let _ = writeln!(
            out,
            "{:<w0$}  {:<w1$}  {:<w2$}  {:<6}  method",
            "metric", "budget", "measured", "result"
        );
        for r in &rows {
            let verdict = match r.pass {
                Some(true) => "PASS",
                Some(false) => "FAIL",
                None => "SKIP",
            };
            let _ = writeln!(
                out,
                "{:<w0$}  {:<w1$}  {:<w2$}  {verdict:<6}  {}",
                r.metric, r.budget, r.measured, r.method
            );
        }
        if let Some(rt) = &self.runtime {
            let per: Vec<String> = rt
                .rss_by_screen
                .iter()
                .map(|(s, b)| format!("{s} {:.1} MB", *b as f64 / 1e6))
                .collect();
            let _ = writeln!(out, "rss by screen: {}", per.join(", "));
            let runs: Vec<String> = rt.cold_start.0.iter().map(|v| format!("{v:.1}")).collect();
            let _ = writeln!(out, "cold start runs (ms): {}", runs.join(", "));
        }
        for r in &self.in_process {
            let _ = writeln!(
                out,
                "{}x{}: keypress p50 {:.2} p95 {:.2} max {:.2} ms; quick-add p50 {:.2} p95 {:.2} \
                 ms; filter p50 {:.2} p95 {:.2} max {:.2} ms; marker on Home: {}",
                r.size.0,
                r.size.1,
                r.keypress.median(),
                r.keypress.percentile(95.0),
                r.keypress.max(),
                r.quick_add.median(),
                r.quick_add.percentile(95.0),
                r.filter.median(),
                r.filter.percentile(95.0),
                r.filter.max(),
                r.marker_on_home
            );
        }
        out
    }

    /// `true` when no measured budget failed.
    #[must_use]
    pub fn all_pass(&self) -> bool {
        self.rows().iter().all(|r| r.pass != Some(false))
    }
}

/// Options for [`run`].
#[derive(Debug, Clone)]
pub struct PerfOptions {
    pub seed: SeedSpec,
    /// Binary for the runtime metrics; `None` skips them.
    pub runtime_bin: Option<PathBuf>,
    /// Release binary for the size check; `None` skips it.
    pub release_bin: Option<PathBuf>,
    pub runs: usize,
    pub idle: Duration,
    pub sizes: Vec<(u16, u16)>,
    /// Keep the seeded sandbox here instead of a deleted temp dir.
    pub keep_dir: Option<PathBuf>,
}

/// Seed, measure and report. The sandbox is a short temp dir (the daemon socket path limit)
/// unless `keep_dir` is set.
pub fn run(opts: &PerfOptions) -> Result<PerfReport> {
    let tmp;
    let root = match &opts.keep_dir {
        Some(dir) => {
            if dir.exists() {
                bail!("--keep-dir `{}` already exists", dir.display());
            }
            fs::create_dir_all(dir)?;
            dir.clone()
        }
        None => {
            tmp = tempfile::Builder::new().prefix("mperf").tempdir_in(
                if Path::new("/tmp").is_dir() {
                    Path::new("/tmp")
                } else {
                    Path::new(".")
                },
            )?;
            tmp.path().to_path_buf()
        }
    };
    let load_before = host_load();
    let t0 = Instant::now();
    let (sb, seed) = seed_sandbox(&root, opts.seed)?;
    eprintln!(
        "perf: seeded in {:.1} s under {}",
        t0.elapsed().as_secs_f64(),
        root.display()
    );
    let mut report = PerfReport {
        seed,
        ..PerfReport::default()
    };
    for &(w, h) in &opts.sizes {
        eprintln!("perf: in-process at {w}x{h}");
        report.in_process.push(measure_in_process(&sb, w, h)?);
    }
    match &opts.runtime_bin {
        Some(bin) => {
            eprintln!(
                "perf: runtime ({} cold starts + session) with {}",
                opts.runs,
                bin.display()
            );
            report.runtime = Some(measure_runtime(bin, &sb, opts.runs, opts.idle)?);
        }
        None => report.runtime_skip_reason = Some("--skip-runtime".into()),
    }
    match &opts.release_bin {
        Some(bin) => report.binary = Some(stripped_size(bin, &root)?),
        None => report.binary_skip_reason = Some("--skip-size".into()),
    }
    report.host = format!(
        "{}; load average before {load_before}, after {}",
        sysctl("machdep.cpu.brand_string"),
        host_load()
    );
    Ok(report)
}

fn sysctl(key: &str) -> String {
    Command::new("sysctl")
        .args(["-n", key])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .unwrap_or_default()
}

/// `{ 1m 5m 15m }` load averages.
fn host_load() -> String {
    sysctl("vm.loadavg")
}

/// Build `muster` with the release profile: plain (the shipped binary, for the size check) or
/// with `dev-fixtures` into `target/perf` (for runtime runs: its secret store honours
/// `MUSTER_SECRET_STORE`, so the harness never reads the real Keychain).
pub fn build_muster(workspace: &Path, dev_fixtures: bool) -> Result<PathBuf> {
    let mut cmd = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()));
    cmd.current_dir(workspace)
        .args(["build", "--release", "-p", "muster-cli"]);
    let target = if dev_fixtures {
        cmd.args(["--features", "dev-fixtures", "--target-dir", "target/perf"]);
        workspace.join("target/perf/release/muster")
    } else {
        workspace.join("target/release/muster")
    };
    let status = cmd.status().context("cargo build")?;
    if !status.success() {
        bail!("cargo build --release failed");
    }
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentile_uses_nearest_rank() {
        let s = Samples((1..=100).map(f64::from).collect());
        assert!((s.percentile(95.0) - 95.0).abs() < f64::EPSILON);
        assert!((s.median() - 50.0).abs() < f64::EPSILON);
        assert!((s.max() - 100.0).abs() < f64::EPSILON);
        let one = Samples(vec![7.0]);
        assert!((one.percentile(95.0) - 7.0).abs() < f64::EPSILON);
        assert!(Samples::default().percentile(95.0).is_nan());
    }

    #[test]
    fn cpu_time_parses_every_ps_shape() {
        assert_eq!(parse_cpu_time("0:00.24"), Some(0.24));
        assert_eq!(parse_cpu_time("1:02.50"), Some(62.5));
        assert_eq!(parse_cpu_time("1:00:00.00"), Some(3_600.0));
        assert_eq!(parse_cpu_time("2-00:00:01.00"), Some(172_801.0));
        assert_eq!(parse_cpu_time("junk"), None);
    }

    #[test]
    fn lcg_is_deterministic() {
        let a: Vec<u64> = {
            let mut r = Lcg::new(26);
            (0..5).map(|_| r.next()).collect()
        };
        let b: Vec<u64> = {
            let mut r = Lcg::new(26);
            (0..5).map(|_| r.next()).collect()
        };
        assert_eq!(a, b);
        assert_ne!(a, {
            let mut r = Lcg::new(27);
            (0..5).map(|_| r.next()).collect::<Vec<_>>()
        });
    }

    fn report_with(kp: f64, idle: f64, rss: u64, size: u64) -> PerfReport {
        let ip = InProcessResult {
            size: (120, 40),
            keypress: Samples(vec![kp; 20]),
            quick_add: Samples(vec![1.0; 20]),
            filter: Samples(vec![2.0; 20]),
            filter_eval: Samples(vec![1.0; 20]),
            marker_on_home: true,
        };
        PerfReport {
            seed: SeedReport::default(),
            in_process: vec![ip],
            runtime: Some(RuntimeResult {
                cold_start: Samples(vec![80.0; 3]),
                first_frame: Samples(vec![40.0; 3]),
                idle_cpu_pct: idle,
                idle_secs: 10.0,
                peak_rss: rss,
                rss_by_screen: vec![],
                peak_footprint: None,
            }),
            runtime_skip_reason: None,
            binary: Some((size, size)),
            binary_skip_reason: None,
            host: String::new(),
        }
    }

    #[test]
    fn table_has_seven_rows_and_flags_misses() {
        let ok = report_with(3.0, 0.2, 60_000_000, 22_000_000);
        assert_eq!(ok.rows().len(), 7);
        assert!(ok.all_pass(), "{}", ok.table());
        assert!(ok.table().contains("PASS"));

        let slow_keys = report_with(17.0, 0.2, 60_000_000, 22_000_000);
        assert!(!slow_keys.all_pass());
        assert!(slow_keys.table().contains("FAIL"));
        assert!(
            !report_with(3.0, 1.0, 60_000_000, 22_000_000).all_pass(),
            "idle is strict <"
        );
        assert!(!report_with(3.0, 0.2, 120_000_000, 22_000_000).all_pass());
        assert!(!report_with(3.0, 0.2, 60_000_000, 25_000_000).all_pass());
    }

    #[test]
    fn memory_budget_uses_the_lifetime_peak_footprint() {
        assert_eq!(
            parse_vmmap_peak("Physical footprint:  1088K\nPhysical footprint (peak):  1088K\n"),
            Some(1088 * 1024)
        );
        assert_eq!(
            parse_vmmap_peak("Physical footprint (peak):  85.5M"),
            Some((85.5 * 1024.0 * 1024.0) as u64)
        );
        assert_eq!(
            parse_vmmap_peak("Physical footprint (peak):  1.5G"),
            Some(1_610_612_736)
        );
        assert_eq!(parse_vmmap_peak("Physical footprint:  1088K"), None);

        // Sampled RSS under budget, but a transient peak above it fails the row.
        let mut r = report_with(3.0, 0.2, 60_000_000, 22_000_000);
        r.runtime.as_mut().unwrap().peak_footprint = Some(130_000_000);
        assert!(!r.all_pass(), "{}", r.table());
        assert!(r.table().contains("130000000 B"));
        r.runtime.as_mut().unwrap().peak_footprint = Some(70_000_000);
        assert!(r.all_pass(), "{}", r.table());
        assert!(r.table().contains("70000000 B"));
    }

    #[test]
    fn skipped_rows_do_not_fail() {
        let mut r = report_with(3.0, 0.2, 60_000_000, 22_000_000);
        r.runtime = None;
        r.runtime_skip_reason = Some("--skip-runtime".into());
        r.binary = None;
        assert_eq!(r.rows().len(), 7);
        assert!(r.all_pass());
        assert_eq!(r.rows().iter().filter(|r| r.pass.is_none()).count(), 4);
    }

    #[test]
    fn seeding_is_deterministic_and_complete() {
        let a = tempfile::tempdir().unwrap();
        let spec = SeedSpec {
            tasks: 300,
            feed_items: 120,
            seed: 7,
        };
        let (sb, report) = seed_sandbox(a.path(), spec).unwrap();
        assert_eq!(report.tasks, 300);
        assert_eq!(report.feed_items, 120);
        assert!(report.feed_sources > 0);
        let store = Store::open(sb.paths.db_file()).unwrap();
        let titles = |s: &Store| -> Vec<String> {
            let mut st = s
                .connection()
                .prepare("SELECT title FROM tasks ORDER BY short_id")
                .unwrap();
            st.query_map([], |r| r.get(0))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap()
        };
        let first = titles(&store);
        assert_eq!(first[0], MARKER_TITLE);
        let b = tempfile::tempdir().unwrap();
        let (sb2, _) = seed_sandbox(b.path(), spec).unwrap();
        assert_eq!(first, titles(&Store::open(sb2.paths.db_file()).unwrap()));
        let cfg = fs::read_to_string(sb.paths.config_file()).unwrap();
        assert!(cfg.contains("[notifications]\nenabled = false"));
    }

    #[test]
    fn in_process_harness_shows_the_marker_and_measures_every_metric() {
        let dir = tempfile::tempdir().unwrap();
        let spec = SeedSpec {
            tasks: 400,
            feed_items: 100,
            seed: 26,
        };
        let (sb, _) = seed_sandbox(dir.path(), spec).unwrap();
        let r = measure_in_process(&sb, 120, 40).unwrap();
        assert!(r.marker_on_home, "the seeded marker task is on Home");
        assert!(r.keypress.0.len() > 300);
        assert_eq!(r.quick_add.0.len(), 30);
        let typed: usize = FILTER_QUERIES.iter().map(|q| q.chars().count() + 1).sum();
        assert_eq!(r.filter.0.len(), typed);
    }
}
