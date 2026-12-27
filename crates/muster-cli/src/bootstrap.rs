//! Non-blocking first-run bootstrap, `muster init` (headless and wizard), and persistence of the
//! onboarding wizard's choices (SPEC §12.5).
//!
//! Invariants:
//! - Never drops or overwrites `muster.db`; opening it only runs pending migrations and the
//!   idempotent `Personal` seed.
//! - Only missing TOML files are created, except with `--force`, which first copies each existing
//!   file to `<name>.toml.bak`.
//! - Shell rc files are edited only by [`apply_onboarding`] after an explicit wizard confirmation
//!   (or by `muster completions --install`); `launchd` is never touched here.

use std::fs;
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use muster_core::config::{IconSet, UiPreset};
use muster_core::{FeedsConfig, HomeConfig, MusterConfig, MusterPaths, Workspace, WorkspaceKind};
use muster_store::{CategoriesRepo, ProjectsRepo, Store, WorkspacesRepo};
use muster_tui::onboarding::{OnboardingChoices, OnboardingOutcome, WorkspaceDraft};
use muster_tui::shell_setup::{InstallOutcome, ShellProbe, install_shell_block};

use crate::error::CliError;

/// Appearance + workspace choices that shape a freshly written `config.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigSeed {
    pub preset: UiPreset,
    pub theme: String,
    pub icons: IconSet,
    pub workspaces: Vec<WorkspaceDraft>,
}

impl Default for ConfigSeed {
    fn default() -> Self {
        Self {
            preset: UiPreset::Rail,
            theme: "dusk".to_owned(),
            icons: IconSet::Nerd,
            workspaces: Vec::new(),
        }
    }
}

impl From<&OnboardingChoices> for ConfigSeed {
    fn from(c: &OnboardingChoices) -> Self {
        Self {
            preset: c.preset,
            theme: c.theme.clone(),
            icons: c.icons,
            workspaces: c.workspaces.clone(),
        }
    }
}

/// What a bootstrap / init run changed on disk.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileReport {
    pub created: Vec<PathBuf>,
    /// Existing files rewritten by `--force` (each one backed up first).
    pub rewritten: Vec<PathBuf>,
    pub kept: Vec<PathBuf>,
    pub backed_up: Vec<(PathBuf, PathBuf)>,
    pub db_created: bool,
}

fn preset_name(p: UiPreset) -> &'static str {
    match p {
        UiPreset::Rail => "rail",
        UiPreset::Bento => "bento",
        UiPreset::Cockpit => "cockpit",
    }
}

fn icons_name(i: IconSet) -> &'static str {
    match i {
        IconSet::Nerd => "nerd",
        IconSet::Unicode => "unicode",
        IconSet::Ascii => "ascii",
    }
}

fn kind_name(k: WorkspaceKind) -> &'static str {
    match k {
        WorkspaceKind::Personal => "personal",
        WorkspaceKind::Company => "company",
        WorkspaceKind::Product => "product",
        WorkspaceKind::Client => "client",
    }
}

fn toml_str(s: &str) -> String {
    toml::Value::String(s.to_owned()).to_string()
}

/// Render a minimal, commented `config.toml` (missing keys fall back to built-in defaults).
#[must_use]
pub fn render_config_toml(seed: &ConfigSeed) -> String {
    let mut out = String::new();
    out.push_str("# Muster configuration. Keys left out use built-in defaults (see muster(1)).\n");
    out.push_str("# Written by `muster init`; re-run with --force to regenerate (old file kept as config.toml.bak).\n\n");
    out.push_str("[ui]\n");
    out.push_str(&format!(
        "preset = {}\n",
        toml_str(preset_name(seed.preset))
    ));
    out.push_str(&format!("theme = {}\n", toml_str(&seed.theme)));
    out.push_str(&format!("icons = {}\n", toml_str(icons_name(seed.icons))));
    out.push_str("animations = true\n");
    out.push_str("images = true   # inline article images in the Feeds reader (Kitty / Sixel / iTerm2 terminals)\n\n");
    out.push_str("[launch]\n");
    out.push_str("autostart_tui = false\n");
    out.push_str(
        "# terminal_app = \"Ghostty\"   # Ghostty | WezTerm | Alacritty | iTerm | Terminal\n",
    );
    out.push_str("# terminal_args = []\n\n");
    out.push_str("[workspaces.personal]\n");
    out.push_str("kind = \"personal\"\n");
    out.push_str("ai = true\n");
    for w in &seed.workspaces {
        out.push_str(&format!("\n[workspaces.{}]\n", toml_str(&w.slug)));
        out.push_str(&format!("kind = {}\n", toml_str(kind_name(w.kind))));
        out.push_str(&format!("ai = {}\n", w.ai));
        if !w.color.is_empty() {
            out.push_str(&format!("color = {}\n", toml_str(&w.color)));
        }
    }
    out
}

/// Render the default `feeds.toml` (public, unauthenticated sources only).
pub fn render_feeds_toml() -> Result<String, CliError> {
    let body = toml::to_string(&FeedsConfig::default())
        .map_err(|e| CliError::internal(format!("failed to render feeds.toml: {e}")))?;
    Ok(format!(
        "# Muster news & discovery feeds (public sources only). Edit freely, then run\n\
         # `muster feed sync-config`. See docs/feeds.md.\n\n{}",
        annotate_feeds_toml(&body)
    ))
}

/// Insert commented examples next to the rendered default keys (comments only: the parsed value
/// stays exactly `FeedsConfig::default()`).
fn annotate_feeds_toml(body: &str) -> String {
    let mut out = String::with_capacity(body.len() + 1024);
    for line in body.lines() {
        let note: &[&str] = match line {
            l if l.starts_with("aggregators = ") => &[
                "# Aggregators: hn:top|show|ask|new, lobsters:hottest|newest|tag/<tag>, devto:top|latest|tag/<tag>",
            ],
            "custom = []" => &[
                "# Custom RSS / Atom / JSON Feed sources (or `muster feed import <file.opml>`), e.g.:",
                "# [[custom]]",
                "# name = \"Example Blog\"",
                "# url = \"https://blog.example.com/feed.xml\"",
            ],
            "releases = []" => &[
                "# Watched GitHub releases (owner/repo, via releases.atom), e.g.:",
                "# releases = [\"ratatui/ratatui\", \"tokio-rs/tokio\"]",
            ],
            "arxiv_enabled = false" => &["# Opt-in arXiv RSS preset (categories below)."],
            "mute = []" => &[
                "# Mute rules (source | domain | keyword); saved items are never hidden, e.g.:",
                "# [[mute]]",
                "# kind = \"domain\"",
                "# value = \"example.com\"",
            ],
            _ => &[],
        };
        for n in note {
            out.push_str(n);
            out.push('\n');
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// Render the default 2-page `Home` + `News` `home.toml`.
pub fn render_home_toml() -> Result<String, CliError> {
    let body = toml::to_string(&HomeConfig::default())
        .map_err(|e| CliError::internal(format!("failed to render home.toml: {e}")))?;
    Ok(format!(
        // The file outlives any `keys.toml` remap, so the header names the editor, not a key.
        "# Muster Home dashboard pages and widget grid (edit in the TUI with the layout editor on Home).\n\n{body}"
    ))
}

fn write_file(
    path: &Path,
    content: &str,
    force: bool,
    report: &mut FileReport,
) -> Result<(), CliError> {
    let existed = path.exists();
    if existed {
        if !force {
            report.kept.push(path.to_path_buf());
            return Ok(());
        }
        let mut bak = path.as_os_str().to_owned();
        bak.push(".bak");
        let bak = PathBuf::from(bak);
        fs::copy(path, &bak)?;
        report.backed_up.push((path.to_path_buf(), bak));
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, content)?;
    if existed {
        report.rewritten.push(path.to_path_buf());
    } else {
        report.created.push(path.to_path_buf());
    }
    Ok(())
}

/// Which side wins when a `[workspaces.<slug>]` key is in both the rendered and the old file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SeedKeys {
    /// The wizard: the user just chose these values, so the render wins.
    Win,
    /// Headless `--force`: the render holds defaults nobody chose, so the old value (and its
    /// comment) wins; the render only fills keys and tables the old file lacks.
    FillMissing,
}

/// Carry the `[workspaces.<slug>]` tables of the `config.toml` that `--force` replaces into the
/// freshly rendered one. With [`SeedKeys::Win`], keys the render sets (the seed's `kind`, `ai`,
/// `color`) win; with [`SeedKeys::FillMissing`], the old values win. Every other key (`parent`,
/// `work_hours`, `ai_provider`, …) and every table the render lacks (child workspaces) is kept
/// with its comments. An unparsable old file is left out.
fn merge_old_workspaces(rendered: &str, old: &str, seed_keys: SeedKeys) -> String {
    let (Ok(mut new_doc), Ok(old_doc)) = (
        rendered.parse::<toml_edit::DocumentMut>(),
        old.parse::<toml_edit::DocumentMut>(),
    ) else {
        return rendered.to_owned();
    };
    let Some(old_ws) = old_doc
        .get("workspaces")
        .and_then(toml_edit::Item::as_table)
    else {
        return rendered.to_owned();
    };
    let Some(new_ws) = new_doc
        .get_mut("workspaces")
        .and_then(toml_edit::Item::as_table_mut)
    else {
        return rendered.to_owned();
    };
    for (slug, old_item) in old_ws {
        let Some(old_table) = old_item.as_table() else {
            continue;
        };
        match new_ws.get_mut(slug).and_then(toml_edit::Item::as_table_mut) {
            Some(new_table) => {
                for (key, value) in old_table {
                    if !new_table.contains_key(key) || seed_keys == SeedKeys::FillMissing {
                        new_table.insert(key, value.clone());
                        if let (Some(mut k), Some(old_k)) =
                            (new_table.key_mut(key), old_table.key(key))
                        {
                            *k.leaf_decor_mut() = old_k.leaf_decor().clone();
                        }
                    }
                }
            }
            None => {
                let mut table = old_table.clone();
                // Ordered after the rendered tables, in the old file's order.
                table.set_position(None);
                new_ws.insert(slug, toml_edit::Item::Table(table));
            }
        }
    }
    new_doc.to_string()
}

/// Write `config.toml`, `feeds.toml`, and `home.toml` (missing only, or all with `force`).
/// `seed` holds the user's choices: under `force` its workspace keys replace the old ones.
pub fn write_config_files(
    paths: &MusterPaths,
    seed: &ConfigSeed,
    force: bool,
    report: &mut FileReport,
) -> Result<(), CliError> {
    write_config_files_merged(paths, seed, force, SeedKeys::Win, report)
}

/// Headless `muster init [--force]`: like [`write_config_files`] with the default seed, but a
/// forced rewrite keeps every workspace key already in the old `config.toml` (for example a
/// hand-set `ai = false` and its comment); defaults fill only what is missing.
pub fn write_default_config_files(
    paths: &MusterPaths,
    force: bool,
    report: &mut FileReport,
) -> Result<(), CliError> {
    write_config_files_merged(
        paths,
        &ConfigSeed::default(),
        force,
        SeedKeys::FillMissing,
        report,
    )
}

fn write_config_files_merged(
    paths: &MusterPaths,
    seed: &ConfigSeed,
    force: bool,
    seed_keys: SeedKeys,
    report: &mut FileReport,
) -> Result<(), CliError> {
    let mut config = render_config_toml(seed);
    if force && let Ok(old) = fs::read_to_string(paths.config_file()) {
        config = merge_old_workspaces(&config, &old, seed_keys);
    }
    write_file(&paths.config_file(), &config, force, report)?;
    write_file(&paths.feeds_file(), &render_feeds_toml()?, force, report)?;
    write_file(&paths.home_file(), &render_home_toml()?, force, report)?;
    Ok(())
}

/// Open (creating if needed) `muster.db`: WAL pragmas, migrations, `Personal` seed.
pub fn open_store(paths: &MusterPaths, report: &mut FileReport) -> Result<Store, CliError> {
    let db = paths.db_file();
    if let Some(parent) = db.parent() {
        fs::create_dir_all(parent)?;
    }
    report.db_created |= !db.exists();
    Ok(Store::open(&db)?)
}

/// Entities already in `muster.db` for the wizard's step-4 preview (re-run of `muster init`).
/// Never creates the database: a missing (or unreadable) DB yields an empty set.
#[must_use]
pub fn existing_data(paths: &MusterPaths) -> muster_tui::onboarding::ExistingData {
    let db = paths.db_file();
    let mut out = muster_tui::onboarding::ExistingData {
        db_exists: db.exists(),
        ..Default::default()
    };
    if !out.db_exists {
        return out;
    }
    let Ok(store) = Store::open(&db) else {
        return out;
    };
    let conn = store.connection();
    out.workspaces = WorkspacesRepo::list(conn).unwrap_or_default();
    for ws in &out.workspaces {
        out.projects
            .extend(ProjectsRepo::list_by_workspace(conn, ws.id, false).unwrap_or_default());
    }
    out.categories = CategoriesRepo::list(conn).unwrap_or_default();
    out
}

/// `true` when neither `config.toml` nor `muster.db` exists (wizard trigger, §12.5).
#[must_use]
pub fn is_first_run(paths: &MusterPaths) -> bool {
    !paths.config_file().exists() && !paths.db_file().exists()
}

/// Silent first-run bootstrap used by every local CLI subcommand: creates missing default TOML
/// files and `muster.db` without prompting, editing shell rc files, or installing `launchd`.
///
/// Then applies hand-edited `[workspaces.<slug>]` privacy keys (`kind`, `ai`, `ai_provider`)
/// from `config.toml` to the existing workspaces, so every command (and any AI request it
/// builds) sees them. Values that cannot be applied are printed to stderr as warnings.
pub fn bootstrap(paths: &MusterPaths) -> Result<(Store, FileReport), CliError> {
    let (mut store, report) = bootstrap_without_reconcile(paths)?;
    for w in muster_daemon::reconcile_workspace_config(paths, &mut store) {
        eprintln!("warning: {w}");
    }
    Ok((store, report))
}

/// [`bootstrap`] without applying the workspace privacy keys (the TUI applies them itself at
/// start and shows the warnings in its own status line).
pub fn bootstrap_without_reconcile(paths: &MusterPaths) -> Result<(Store, FileReport), CliError> {
    let mut report = FileReport::default();
    write_config_files(paths, &ConfigSeed::default(), false, &mut report)?;
    let store = open_store(paths, &mut report)?;
    Ok((store, report))
}

/// Load configuration from disk (after bootstrap).
pub fn load_config(paths: &MusterPaths) -> Result<MusterConfig, CliError> {
    Ok(muster_daemon::load_all(paths)?)
}

/// What applying a wizard outcome did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ApplyReport {
    pub files: FileReport,
    pub workspaces_created: Vec<String>,
    pub first_task: Option<(u64, String)>,
    pub shell: Option<InstallOutcome>,
    pub skipped: bool,
    pub daemon_opt_in: bool,
    /// Non-fatal problems (first task or shell block failed, or an unknown @workspace /
    /// ^category in the first task was left out); onboarding still completes.
    pub warnings: Vec<String>,
    /// Re-run on an existing database: the untouched starter task was not re-created.
    pub starter_skipped: bool,
}

/// Persist an onboarding outcome: config files (seeded with the choices), DB + workspaces, the
/// first task, and — only for a finished wizard with explicit confirmation — the shell block.
pub fn apply_onboarding(
    paths: &MusterPaths,
    outcome: &OnboardingOutcome,
    probe: &ShellProbe,
    force: bool,
    no_shell: bool,
) -> Result<ApplyReport, CliError> {
    let choices = outcome.choices();
    let mut report = ApplyReport {
        skipped: matches!(outcome, OnboardingOutcome::Skipped(_)),
        daemon_opt_in: choices.daemon_opt_in,
        ..ApplyReport::default()
    };
    let mut store = open_store(paths, &mut report.files)?;
    let now = Timestamp::now();

    // A rewritten config.toml (first run or --force) also lists workspaces already in the DB so a
    // re-run never drops their [workspaces.<slug>] privacy settings.
    let mut seed = ConfigSeed::from(choices);
    for ws in WorkspacesRepo::list(store.connection())? {
        if ws.parent_id.is_none()
            && ws.kind != WorkspaceKind::Personal
            && !seed.workspaces.iter().any(|d| d.slug == ws.slug)
        {
            seed.workspaces.push(WorkspaceDraft {
                ai: ws
                    .ai_enabled
                    .unwrap_or_else(|| ws.kind.default_ai_enabled()),
                color: ws.color.clone().unwrap_or_default(),
                name: ws.name,
                slug: ws.slug,
                kind: ws.kind,
            });
        }
    }
    write_config_files(paths, &seed, force, &mut report.files)?;

    let mut to_create = Vec::new();
    for d in &choices.workspaces {
        if WorkspacesRepo::get_by_slug(store.connection(), &d.slug)?.is_none() {
            let mut ws = Workspace::new(d.name.clone(), d.slug.clone(), d.kind, None, now)
                .map_err(|e| CliError::user(format!("invalid workspace `{}`: {e}", d.name)))?;
            ws.ai_enabled = Some(d.ai);
            ws.color = Some(d.color.clone());
            to_create.push(ws);
        }
    }
    if !to_create.is_empty() {
        store.batch(muster_core::AuditActor::User, now, |batch| {
            for ws in &to_create {
                WorkspacesRepo::create(batch, ws)?;
            }
            Ok(())
        })?;
        report.workspaces_created = to_create.iter().map(|w| w.slug.clone()).collect();
    }

    if let OnboardingOutcome::Finished(c) = outcome {
        // Every confirmed step persists independently of the first task: the shell block is
        // written first, and a first-task failure is reported as a warning, never an abort
        // (config.toml already exists at this point, so the wizard would not come back).
        if c.add_shell_alias && !no_shell && probe.mr.is_free() {
            match install_shell_block(probe, true) {
                Ok(outcome) => report.shell = Some(outcome),
                Err(e) => report.warnings.push(format!("shell setup failed: {e}")),
            }
        }
        if let Some(text) = &c.first_task {
            // A re-run on an existing database never re-seeds the untouched starter task.
            let reseeded_starter =
                !report.files.db_created && text == muster_tui::onboarding::STARTER_TASK;
            if reseeded_starter {
                report.starter_skipped = true;
            } else {
                let config = load_config(paths).unwrap_or_default();
                // SPEC §6.1: a new +project is created (step 4 shows it as "(new)"), but an
                // unknown @workspace / ^category is never created from the wizard — the task is
                // filed under @personal / without a category, exactly as step 4 previews.
                match crate::tasks::create_onboarding_task(&mut store, text, &config.config.urgency)
                {
                    Ok((task, notes)) => {
                        report.first_task = Some((task.display_id.get(), task.title));
                        report.warnings.extend(notes);
                    }
                    Err(e) => report
                        .warnings
                        .push(format!("first task not created: {}", e.message)),
                }
            }
        }
    }
    Ok(report)
}

/// Human summary lines for an init / wizard run.
#[must_use]
pub fn summary_lines(
    report: &ApplyReport,
    probe: &ShellProbe,
    no_shell: bool,
    paths: &MusterPaths,
) -> Vec<String> {
    let mut out = Vec::new();
    if report.skipped {
        out.push("Setup skipped: safe defaults saved (no shell rc or launchd changes).".to_owned());
    }
    for p in &report.files.created {
        out.push(format!("created  {}", p.display()));
    }
    for p in &report.files.rewritten {
        out.push(format!("rewrote  {}", p.display()));
    }
    for (p, bak) in &report.files.backed_up {
        out.push(format!("backup   {} -> {}", p.display(), bak.display()));
    }
    for p in &report.files.kept {
        out.push(format!(
            "kept     {} (exists; --force to rewrite)",
            p.display()
        ));
    }
    out.push(format!(
        "database {} ({})",
        paths.db_file().display(),
        if report.files.db_created {
            "created with Personal workspace"
        } else {
            "kept"
        }
    ));
    for ws in &report.workspaces_created {
        out.push(format!("workspace @{ws} added"));
    }
    if let Some((id, title)) = &report.first_task {
        out.push(format!("task     #{id} {title}"));
    } else if report.starter_skipped {
        out.push("task     starter skipped (existing database)".to_owned());
    }
    for w in &report.warnings {
        out.push(format!("warning  {w}"));
    }
    if report.daemon_opt_in {
        out.push(
            "daemon   opt-in noted: run `muster daemon install` to start the background daemon at login."
                .to_owned(),
        );
    }
    match &report.shell {
        Some(InstallOutcome::Installed { rc, .. }) => {
            out.push(format!(
                "shell    added alias + completions to {}",
                rc.display()
            ));
        }
        Some(InstallOutcome::AlreadyInstalled { rc }) => {
            out.push(format!("shell    already set up in {}", rc.display()));
        }
        Some(InstallOutcome::Unsupported) => {
            out.push("shell    unknown shell: nothing written".to_owned());
        }
        None if !no_shell && probe.block_installed => {
            out.push(format!("shell    already set up in {}", probe.rc_display));
        }
        None if !no_shell => {
            out.push("shell    not modified. To set up the alias yourself:".to_owned());
            out.extend(probe.directives().into_iter().map(|l| format!("  {l}")));
        }
        None => out.push("shell    skipped (--no-shell)".to_owned()),
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use muster_core::Config;

    #[test]
    fn rendered_defaults_round_trip_through_loaders() {
        let seed = ConfigSeed {
            preset: UiPreset::Bento,
            theme: "light".to_owned(),
            icons: IconSet::Ascii,
            workspaces: vec![WorkspaceDraft {
                name: "Acme".to_owned(),
                slug: "acme".to_owned(),
                kind: WorkspaceKind::Company,
                ai: false,
                color: "#7aa2f7".to_owned(),
            }],
        };
        let cfg = Config::parse_toml(&render_config_toml(&seed), "config.toml").unwrap();
        assert_eq!(cfg.ui.preset, UiPreset::Bento);
        assert_eq!(cfg.ui.theme, "light");
        assert_eq!(cfg.ui.icons, IconSet::Ascii);
        let rendered = render_config_toml(&seed);
        assert!(
            rendered.contains("\nimages = true"),
            "init template lists [ui] images"
        );
        assert_eq!(
            cfg.ui.images,
            muster_core::config::UiConfig::default().images
        );
        assert_eq!(cfg.workspaces["acme"].ai, Some(false));
        assert_eq!(cfg.workspaces["personal"].ai, Some(true));
        let feeds_text = render_feeds_toml().unwrap();
        let feeds = FeedsConfig::parse_toml(&feeds_text, "feeds.toml").unwrap();
        assert_eq!(feeds, FeedsConfig::default());
        // Watched-releases examples are commented out, never active entries.
        assert!(feeds_text.contains("# releases = [\"ratatui/ratatui\""));
        assert!(feeds.releases.is_empty() && feeds.custom.is_empty() && feeds.mute.is_empty());
        assert!(!feeds.arxiv_enabled);
        let text = render_home_toml().unwrap();
        let header = text.lines().next().unwrap();
        assert!(
            header.starts_with('#') && header.contains("layout editor on Home"),
            "{header}"
        );
        assert!(!header.contains('`'), "the header names no key: {header}");
        let home = HomeConfig::parse_toml(&text, "home.toml").unwrap();
        assert_eq!(home, HomeConfig::default());
        assert_eq!(home.page.len(), 2);
    }

    #[test]
    fn force_backs_up_and_plain_rerun_keeps() {
        let tmp = tempfile::TempDir::new().unwrap();
        let paths = MusterPaths::from_roots(
            tmp.path().join("c"),
            tmp.path().join("d"),
            tmp.path().join("s"),
        );
        let mut r = FileReport::default();
        write_config_files(&paths, &ConfigSeed::default(), false, &mut r).unwrap();
        assert_eq!(r.created.len(), 3);
        fs::write(paths.config_file(), "[ui]\ntheme = \"nord\"\n").unwrap();

        let mut r2 = FileReport::default();
        write_config_files(&paths, &ConfigSeed::default(), false, &mut r2).unwrap();
        assert!(r2.created.is_empty());
        assert_eq!(r2.kept.len(), 3);
        assert!(
            fs::read_to_string(paths.config_file())
                .unwrap()
                .contains("nord")
        );
        assert!(!paths.config_dir.join("config.toml.bak").exists());

        let mut r3 = FileReport::default();
        write_config_files(&paths, &ConfigSeed::default(), true, &mut r3).unwrap();
        assert_eq!(r3.backed_up.len(), 3);
        let bak = fs::read_to_string(paths.config_dir.join("config.toml.bak")).unwrap();
        assert!(bak.contains("nord"));
        assert!(
            fs::read_to_string(paths.config_file())
                .unwrap()
                .contains("dusk")
        );
    }

    /// `--force` reports rewritten files as `rewrote`, not `created`.
    #[test]
    fn p28_force_reports_rewritten_files_separately() {
        let tmp = tempfile::TempDir::new().unwrap();
        let paths = MusterPaths::from_roots(
            tmp.path().join("c"),
            tmp.path().join("d"),
            tmp.path().join("s"),
        );
        let mut r = FileReport::default();
        write_config_files(&paths, &ConfigSeed::default(), false, &mut r).unwrap();
        assert_eq!((r.created.len(), r.rewritten.len()), (3, 0));
        let mut forced = FileReport::default();
        write_config_files(&paths, &ConfigSeed::default(), true, &mut forced).unwrap();
        assert!(forced.created.is_empty(), "{:?}", forced.created);
        assert_eq!(forced.rewritten.len(), 3);
        assert_eq!(forced.backed_up.len(), 3);
        let report = ApplyReport {
            files: forced,
            ..ApplyReport::default()
        };
        let (probe, _) = sandbox_probe(tmp.path());
        let lines = summary_lines(&report, &probe, true, &paths);
        assert_eq!(
            lines.iter().filter(|l| l.starts_with("rewrote  ")).count(),
            3,
            "{lines:?}"
        );
        assert!(
            !lines.iter().any(|l| l.starts_with("created  ")),
            "{lines:?}"
        );
    }

    /// `--force` keeps every `[workspaces.<slug>]` key the seed does not set (`parent`,
    /// `work_hours`, `ai_provider`, and child workspaces), while the seed's own keys win.
    #[test]
    fn p29_force_keeps_workspace_parent_and_work_hours() {
        let tmp = tempfile::TempDir::new().unwrap();
        let paths = MusterPaths::from_roots(
            tmp.path().join("c"),
            tmp.path().join("d"),
            tmp.path().join("s"),
        );
        fs::create_dir_all(&paths.config_dir).unwrap();
        fs::write(
            paths.config_file(),
            "[ui]\ntheme = \"nord\"\n\n[workspaces.acme]\nkind = \"company\"\nai = false\n\
             work_hours = \"08:00-16:00\"\nai_provider = \"ollama\"\n\n\
             [workspaces.acme-web]\nkind = \"product\"\nparent = \"acme\"   # Settings\n\
             work_hours = \"09:00-17:30\"\n",
        )
        .unwrap();
        let seed = ConfigSeed {
            workspaces: vec![WorkspaceDraft {
                name: "Acme".to_owned(),
                slug: "acme".to_owned(),
                kind: WorkspaceKind::Company,
                ai: true,
                color: "#7aa2f7".to_owned(),
            }],
            ..ConfigSeed::default()
        };
        let mut r = FileReport::default();
        write_config_files(&paths, &seed, true, &mut r).unwrap();
        let text = fs::read_to_string(paths.config_file()).unwrap();
        let cfg = Config::parse_toml(&text, "config.toml").unwrap();
        let acme = &cfg.workspaces["acme"];
        assert_eq!(acme.ai, Some(true), "the seed's own keys win");
        assert_eq!(acme.color.as_deref(), Some("#7aa2f7"));
        assert_eq!(acme.work_hours.as_deref(), Some("08:00-16:00"));
        assert_eq!(acme.ai_provider.as_deref(), Some("ollama"));
        let web = &cfg.workspaces["acme-web"];
        assert_eq!(web.parent.as_deref(), Some("acme"));
        assert_eq!(web.work_hours.as_deref(), Some("09:00-17:30"));
        assert_eq!(web.kind.as_deref(), Some("product"));
        assert_eq!(
            cfg.ui.theme, "dusk",
            "non-workspace sections are regenerated"
        );
        assert!(text.contains("parent = \"acme\"   # Settings"), "{text}");
        // A plain re-run keeps the file as is.
        let mut again = FileReport::default();
        write_config_files(&paths, &seed, true, &mut again).unwrap();
        assert_eq!(fs::read_to_string(paths.config_file()).unwrap(), text);
    }

    /// Headless `--force` (default seed, nobody chose its values) keeps a hand-set
    /// `ai = false` and its comment on a seed workspace; the wizard's chosen values still win.
    #[test]
    fn r1_2_headless_force_keeps_hand_set_seed_workspace_keys() {
        let tmp = tempfile::TempDir::new().unwrap();
        let paths = MusterPaths::from_roots(
            tmp.path().join("c"),
            tmp.path().join("d"),
            tmp.path().join("s"),
        );
        let mut r = FileReport::default();
        write_default_config_files(&paths, false, &mut r).unwrap();
        let seeded = fs::read_to_string(paths.config_file()).unwrap();
        assert!(seeded.contains("[workspaces.personal]"), "{seeded}");
        let hand_set = seeded.replacen(
            "[workspaces.personal]\nkind = \"personal\"\nai = true\n",
            "[workspaces.personal]\nkind = \"personal\"\n# privacy: hand-set\n\
             ai = false   # never send personal tasks\n",
            1,
        );
        assert_ne!(hand_set, seeded, "seed layout changed");
        fs::write(paths.config_file(), &hand_set).unwrap();

        let mut forced = FileReport::default();
        write_default_config_files(&paths, true, &mut forced).unwrap();
        let text = fs::read_to_string(paths.config_file()).unwrap();
        let cfg = Config::parse_toml(&text, "config.toml").unwrap();
        assert_eq!(cfg.workspaces["personal"].ai, Some(false), "{text}");
        assert!(
            text.contains("# privacy: hand-set\nai = false   # never send personal tasks"),
            "{text}"
        );
        assert_eq!(forced.rewritten.len(), 3);
        // Idempotent.
        let mut again = FileReport::default();
        write_default_config_files(&paths, true, &mut again).unwrap();
        assert_eq!(fs::read_to_string(paths.config_file()).unwrap(), text);

        // The wizard path (the user's choices, rendered as `ai = true` for Personal) still
        // wins over the file.
        let mut wiz = FileReport::default();
        write_config_files(&paths, &ConfigSeed::default(), true, &mut wiz).unwrap();
        let wizard = fs::read_to_string(paths.config_file()).unwrap();
        let wizard_cfg = Config::parse_toml(&wizard, "config.toml").unwrap();
        assert_eq!(wizard_cfg.workspaces["personal"].ai, Some(true), "{wizard}");
    }

    fn sandbox_probe(tmp: &Path) -> (ShellProbe, PathBuf) {
        let home = tmp.join("home");
        fs::create_dir_all(&home).unwrap();
        let env = muster_tui::shell_setup::ShellEnv {
            shell: Some("/bin/zsh".to_owned()),
            home: Some(home.clone()),
            zdotdir: Some(home.clone()),
            xdg_config_home: Some(home.join(".config")),
            path: Some(tmp.join("emptybin").display().to_string()),
        };
        (ShellProbe::probe(&env), home.join(".zshrc"))
    }

    fn choices(add_alias: bool, task: Option<&str>) -> OnboardingChoices {
        OnboardingChoices {
            preset: UiPreset::Cockpit,
            theme: "nord".to_owned(),
            icons: IconSet::Unicode,
            workspaces: vec![WorkspaceDraft {
                name: "Client A".to_owned(),
                slug: "client-a".to_owned(),
                kind: WorkspaceKind::Client,
                ai: false,
                color: "#9ece6a".to_owned(),
            }],
            add_shell_alias: add_alias,
            daemon_opt_in: true,
            first_task: task.map(str::to_owned),
        }
    }

    #[test]
    fn finished_wizard_persists_choices_task_and_confirmed_alias() {
        let tmp = tempfile::TempDir::new().unwrap();
        let paths = MusterPaths::from_roots(
            tmp.path().join("c"),
            tmp.path().join("d"),
            tmp.path().join("s"),
        );
        let (probe, rc) = sandbox_probe(tmp.path());
        let outcome =
            OnboardingOutcome::Finished(choices(true, Some(muster_tui::onboarding::STARTER_TASK)));
        let report = apply_onboarding(&paths, &outcome, &probe, false, false).unwrap();
        let cfg =
            Config::parse_toml(&fs::read_to_string(paths.config_file()).unwrap(), "c").unwrap();
        assert_eq!(cfg.ui.preset, UiPreset::Cockpit);
        assert_eq!(cfg.ui.theme, "nord");
        assert_eq!(cfg.workspaces["client-a"].ai, Some(false));
        assert_eq!(report.workspaces_created, vec!["client-a".to_owned()]);
        let (id, title) = report.first_task.clone().unwrap();
        assert_eq!((id, title.as_str()), (1, "Learn Muster shortcuts"));
        let store = Store::open(paths.db_file()).unwrap();
        let ws = WorkspacesRepo::get_by_slug(store.connection(), "client-a")
            .unwrap()
            .unwrap();
        assert_eq!(ws.ai_enabled, Some(false));
        assert!(matches!(
            report.shell,
            Some(InstallOutcome::Installed { .. })
        ));
        assert!(fs::read_to_string(&rc).unwrap().contains("alias mr=muster"));
        assert!(report.daemon_opt_in);
        // Idempotent re-run: nothing duplicated, rc block once.
        let again = apply_onboarding(
            &paths,
            &outcome,
            &ShellProbe::probe(&muster_tui::shell_setup::ShellEnv {
                shell: Some("/bin/zsh".to_owned()),
                home: Some(tmp.path().join("home")),
                zdotdir: Some(tmp.path().join("home")),
                xdg_config_home: None,
                path: None,
            }),
            false,
            false,
        )
        .unwrap();
        assert!(again.workspaces_created.is_empty());
        assert_eq!(again.files.kept.len(), 3);
        assert_eq!(
            fs::read_to_string(&rc)
                .unwrap()
                .matches(muster_tui::shell_setup::BLOCK_BEGIN)
                .count(),
            1
        );
        // --force rewrite keeps DB workspaces' privacy settings in config.toml.
        let mut bare = choices(false, None);
        bare.workspaces.clear();
        let forced = apply_onboarding(
            &paths,
            &OnboardingOutcome::Skipped(bare),
            &probe,
            true,
            false,
        )
        .unwrap();
        assert_eq!(forced.files.backed_up.len(), 3);
        let cfg =
            Config::parse_toml(&fs::read_to_string(paths.config_file()).unwrap(), "c").unwrap();
        assert_eq!(cfg.workspaces["client-a"].ai, Some(false));
    }

    fn count(store: &Store, sql: &str) -> i64 {
        store.connection().query_row(sql, [], |r| r.get(0)).unwrap()
    }

    #[test]
    fn first_task_with_new_project_creates_it_and_links_known_category_and_keeps_alias() {
        let tmp = tempfile::TempDir::new().unwrap();
        let paths = MusterPaths::from_roots(
            tmp.path().join("c"),
            tmp.path().join("d"),
            tmp.path().join("s"),
        );
        let (probe, rc) = sandbox_probe(tmp.path());
        let outcome = OnboardingOutcome::Finished(choices(
            true,
            Some("Plan roadmap @client-a +q1 ^admin #work tomorrow !2"),
        ));
        let report = apply_onboarding(&paths, &outcome, &probe, false, false).unwrap();
        assert!(report.warnings.is_empty(), "{:?}", report.warnings);
        let (id, title) = report.first_task.clone().unwrap();
        assert_eq!((id, title.as_str()), (1, "Plan roadmap"));
        let store = Store::open(paths.db_file()).unwrap();
        // +project is created under the resolved (step-2) workspace (SPEC §6.1 inline create,
        // previewed as "(new)" on step 4); the seeded ^Admin category is linked, not duplicated.
        assert_eq!(
            count(
                &store,
                "SELECT count(*) FROM tasks t JOIN projects p ON p.id = t.project_id \
                 JOIN workspaces w ON w.id = t.workspace_id \
                 JOIN categories c ON c.id = t.category_id \
                 WHERE p.slug = 'q1' AND w.slug = 'client-a' AND c.name = 'Admin'"
            ),
            1
        );
        assert_eq!(count(&store, "SELECT count(*) FROM categories"), 8);
        assert!(matches!(
            report.shell,
            Some(InstallOutcome::Installed { .. })
        ));
        assert!(fs::read_to_string(&rc).unwrap().contains("alias mr=muster"));
    }

    #[test]
    fn first_task_unknown_workspace_is_never_created_and_files_under_personal() {
        let tmp = tempfile::TempDir::new().unwrap();
        let paths = MusterPaths::from_roots(
            tmp.path().join("c"),
            tmp.path().join("d"),
            tmp.path().join("s"),
        );
        let (probe, rc) = sandbox_probe(tmp.path());
        let outcome = OnboardingOutcome::Finished(choices(
            true,
            Some("Invoice client @globex +billing today"),
        ));
        let report = apply_onboarding(&paths, &outcome, &probe, false, false).unwrap();
        // Onboarding still completes: task created, alias kept, config written.
        let (id, title) = report.first_task.clone().unwrap();
        assert_eq!((id, title.as_str()), (1, "Invoice client"));
        assert!(fs::read_to_string(&rc).unwrap().contains("alias mr=muster"));
        let store = Store::open(paths.db_file()).unwrap();
        assert!(
            WorkspacesRepo::get_by_slug(store.connection(), "globex")
                .unwrap()
                .is_none(),
            "@globex must not be silently created (SPEC §6.1)"
        );
        assert_eq!(
            count(
                &store,
                "SELECT count(*) FROM tasks t JOIN workspaces w ON w.id = t.workspace_id \
                 JOIN projects p ON p.id = t.project_id \
                 WHERE w.slug = 'personal' AND p.slug = 'billing' \
                 AND p.workspace_id = w.id"
            ),
            1,
            "task (and its new +project) filed under @personal as step 4 previews"
        );
        let config = fs::read_to_string(paths.config_file()).unwrap();
        assert!(!config.contains("globex"));
        assert_eq!(report.warnings.len(), 1, "{:?}", report.warnings);
        assert!(report.warnings[0].contains("@globex is not a workspace"));
        let lines = summary_lines(&report, &probe, false, &paths);
        assert!(
            lines
                .iter()
                .any(|l| l.starts_with("warning  @globex is not a workspace"))
        );
    }

    #[test]
    fn first_task_unknown_category_is_never_created() {
        let tmp = tempfile::TempDir::new().unwrap();
        let paths = MusterPaths::from_roots(
            tmp.path().join("c"),
            tmp.path().join("d"),
            tmp.path().join("s"),
        );
        let (probe, rc) = sandbox_probe(tmp.path());
        let outcome = OnboardingOutcome::Finished(choices(
            true,
            Some("File expenses @client-a ^Admn tomorrow"),
        ));
        let report = apply_onboarding(&paths, &outcome, &probe, false, false).unwrap();
        let (id, title) = report.first_task.clone().unwrap();
        assert_eq!((id, title.as_str()), (1, "File expenses"));
        assert!(fs::read_to_string(&rc).unwrap().contains("alias mr=muster"));
        let store = Store::open(paths.db_file()).unwrap();
        assert_eq!(
            count(
                &store,
                "SELECT count(*) FROM categories WHERE name = 'Admn' COLLATE NOCASE"
            ),
            0,
            "^Admn must not be silently created (SPEC §6.1)"
        );
        assert_eq!(count(&store, "SELECT count(*) FROM categories"), 8);
        assert_eq!(
            count(
                &store,
                "SELECT count(*) FROM tasks t JOIN workspaces w ON w.id = t.workspace_id \
                 WHERE t.category_id IS NULL AND w.slug = 'client-a'"
            ),
            1
        );
        assert_eq!(report.warnings.len(), 1, "{:?}", report.warnings);
        assert!(report.warnings[0].contains("^Admn is not a category"));
    }

    #[test]
    fn failing_first_task_never_aborts_onboarding_or_drops_alias() {
        let tmp = tempfile::TempDir::new().unwrap();
        let paths = MusterPaths::from_roots(
            tmp.path().join("c"),
            tmp.path().join("d"),
            tmp.path().join("s"),
        );
        let (probe, rc) = sandbox_probe(tmp.path());
        // Only metadata, no title: quick-add rejects it.
        let outcome = OnboardingOutcome::Finished(choices(true, Some("#work !2")));
        let report = apply_onboarding(&paths, &outcome, &probe, false, false).unwrap();
        assert!(report.first_task.is_none());
        assert_eq!(report.warnings.len(), 1, "{:?}", report.warnings);
        assert!(fs::read_to_string(&rc).unwrap().contains("alias mr=muster"));
        assert!(paths.config_file().is_file());
        let lines = summary_lines(&report, &probe, false, &paths);
        assert!(lines.iter().any(|l| l.starts_with("warning  first task")));
    }

    #[test]
    fn rerun_on_existing_db_does_not_duplicate_starter_task() {
        let tmp = tempfile::TempDir::new().unwrap();
        let paths = MusterPaths::from_roots(
            tmp.path().join("c"),
            tmp.path().join("d"),
            tmp.path().join("s"),
        );
        let (probe, _rc) = sandbox_probe(tmp.path());
        let starter =
            OnboardingOutcome::Finished(choices(false, Some(muster_tui::onboarding::STARTER_TASK)));
        let first = apply_onboarding(&paths, &starter, &probe, false, false).unwrap();
        assert!(first.first_task.is_some());
        let again = apply_onboarding(&paths, &starter, &probe, false, false).unwrap();
        assert!(again.first_task.is_none());
        assert!(again.starter_skipped);
        let lines = summary_lines(&again, &probe, false, &paths);
        assert!(
            lines
                .iter()
                .any(|l| l.starts_with("task     starter skipped"))
        );
        let store = Store::open(paths.db_file()).unwrap();
        let n: i64 = store
            .connection()
            .query_row("SELECT count(*) FROM tasks", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 1);
    }

    #[test]
    fn skipped_wizard_saves_defaults_but_never_edits_shell_rc() {
        let tmp = tempfile::TempDir::new().unwrap();
        let paths = MusterPaths::from_roots(
            tmp.path().join("c"),
            tmp.path().join("d"),
            tmp.path().join("s"),
        );
        let (probe, rc) = sandbox_probe(tmp.path());
        let outcome = OnboardingOutcome::Skipped(choices(true, Some("ignored")));
        let report = apply_onboarding(&paths, &outcome, &probe, false, false).unwrap();
        assert!(report.skipped);
        assert!(report.shell.is_none());
        assert!(report.first_task.is_none());
        assert!(!rc.exists(), "Esc must not touch the shell rc");
        assert!(
            paths.config_file().is_file()
                && paths.feeds_file().is_file()
                && paths.home_file().is_file()
        );
        assert!(paths.db_file().is_file());
        let store = Store::open(paths.db_file()).unwrap();
        assert!(
            WorkspacesRepo::get_by_slug(store.connection(), "personal")
                .unwrap()
                .is_some()
        );
        assert!(
            !tmp.path().join("home").join("Library").exists(),
            "no launchd plist"
        );
    }

    #[test]
    fn no_shell_blocks_alias_even_when_confirmed() {
        let tmp = tempfile::TempDir::new().unwrap();
        let paths = MusterPaths::from_roots(
            tmp.path().join("c"),
            tmp.path().join("d"),
            tmp.path().join("s"),
        );
        let (probe, rc) = sandbox_probe(tmp.path());
        let outcome = OnboardingOutcome::Finished(choices(true, None));
        let report = apply_onboarding(&paths, &outcome, &probe, false, true).unwrap();
        assert!(report.shell.is_none());
        assert!(!rc.exists());
    }
}
