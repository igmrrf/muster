//! Conflict-aware `mr` alias / completion setup and passive environment detection shared by the
//! onboarding wizard, `muster init`, `muster completions --install`, and `muster doctor`
//! (SPEC §12.5, §13.6).
//!
//! Every probe reads an explicit [`ShellEnv`] snapshot instead of the live process environment so
//! tests can point `HOME` / `ZDOTDIR` / `XDG_CONFIG_HOME` / `PATH` at a sandbox. Nothing in this
//! module edits a shell rc file except [`install_shell_block`], which callers invoke only after an
//! explicit confirmation, and which never adds an `mr` alias when `mr` is already taken.

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

/// First line of the managed rc block (used for idempotence checks).
pub const BLOCK_BEGIN: &str = "# >>> muster shell setup >>>";
/// Last line of the managed rc block.
pub const BLOCK_END: &str = "# <<< muster shell setup <<<";

/// AI provider key variables detected passively (presence only; values are never read out).
pub const AI_KEY_VARS: [&str; 5] = [
    "ANTHROPIC_API_KEY",
    "OPENAI_API_KEY",
    "GEMINI_API_KEY",
    "XAI_API_KEY",
    "DEEPSEEK_API_KEY",
];

/// Supported interactive shells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShellKind {
    Zsh,
    Bash,
    Fish,
}

impl ShellKind {
    /// Parse a shell from a `$SHELL` path or bare name (`/bin/zsh`, `fish`).
    #[must_use]
    pub fn from_shell_path(raw: &str) -> Option<Self> {
        let name = Path::new(raw.trim()).file_name()?.to_str()?;
        match name {
            "zsh" => Some(Self::Zsh),
            "bash" => Some(Self::Bash),
            "fish" => Some(Self::Fish),
            _ => None,
        }
    }

    /// Lowercase shell name (`zsh`, `bash`, `fish`).
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Zsh => "zsh",
            Self::Bash => "bash",
            Self::Fish => "fish",
        }
    }
}

/// Snapshot of the environment variables that drive shell setup decisions.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ShellEnv {
    pub shell: Option<String>,
    pub home: Option<PathBuf>,
    pub zdotdir: Option<PathBuf>,
    pub xdg_config_home: Option<PathBuf>,
    pub path: Option<String>,
}

impl ShellEnv {
    /// Capture the current process environment.
    #[must_use]
    pub fn from_process() -> Self {
        let var = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
        Self {
            shell: var("SHELL"),
            home: var("HOME").map(PathBuf::from),
            zdotdir: var("ZDOTDIR").map(PathBuf::from),
            xdg_config_home: var("XDG_CONFIG_HOME").map(PathBuf::from),
            path: var("PATH"),
        }
    }

    /// Detected interactive shell (`$SHELL`).
    #[must_use]
    pub fn shell_kind(&self) -> Option<ShellKind> {
        self.shell.as_deref().and_then(ShellKind::from_shell_path)
    }

    /// The rc file Muster would edit for `shell`.
    #[must_use]
    pub fn rc_path(&self, shell: ShellKind) -> Option<PathBuf> {
        match shell {
            ShellKind::Zsh => self
                .zdotdir
                .clone()
                .or_else(|| self.home.clone())
                .map(|d| d.join(".zshrc")),
            ShellKind::Bash => self.home.as_ref().map(|h| h.join(".bashrc")),
            ShellKind::Fish => self
                .xdg_config_home
                .clone()
                .or_else(|| self.home.as_ref().map(|h| h.join(".config")))
                .map(|d| d.join("fish").join("config.fish")),
        }
    }

    /// Locate an executable named `name` on `PATH` (like `command -v`, without spawning a shell).
    #[must_use]
    pub fn find_on_path(&self, name: &str) -> Option<PathBuf> {
        let path = self.path.as_deref()?;
        std::env::split_paths(path)
            .filter(|dir| !dir.as_os_str().is_empty())
            .map(|dir| dir.join(name))
            .find(|candidate| is_executable(candidate))
    }

    /// Render `path` with the home directory abbreviated to `~`.
    #[must_use]
    pub fn display_path(&self, path: &Path) -> String {
        if let Some(home) = &self.home
            && let Ok(rest) = path.strip_prefix(home)
        {
            return format!("~/{}", rest.display());
        }
        path.display().to_string()
    }
}

fn is_executable(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Who (if anyone) currently owns the `mr` command name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MrStatus {
    /// Nothing named `mr` on `PATH` or in the rc file: safe to add `alias mr=muster`.
    Free,
    /// `mr` already points at Muster (managed block or an existing `alias mr=muster`).
    Muster,
    /// An executable `mr` (e.g. `myrepos`) is on `PATH`.
    Binary(PathBuf),
    /// The rc file already defines an `mr` alias / function for something else.
    Alias { rc: PathBuf, line: String },
}

impl MrStatus {
    /// `true` when Muster may add its own `mr` alias.
    #[must_use]
    pub const fn is_free(&self) -> bool {
        matches!(self, Self::Free)
    }

    /// `true` when `mr` is owned by something other than Muster.
    #[must_use]
    pub const fn is_taken(&self) -> bool {
        matches!(self, Self::Binary(_) | Self::Alias { .. })
    }
}

/// Result of probing the user's shell configuration (read-only).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellProbe {
    pub shell: Option<ShellKind>,
    pub rc_path: Option<PathBuf>,
    pub mr: MrStatus,
    /// The managed Muster block is already present in the rc file.
    pub block_installed: bool,
    /// Rendered rc path for display (`~/.zshrc`).
    pub rc_display: String,
}

impl ShellProbe {
    /// Probe `env` without modifying anything.
    #[must_use]
    pub fn probe(env: &ShellEnv) -> Self {
        let shell = env.shell_kind();
        let rc_path = shell.and_then(|s| env.rc_path(s));
        let rc_text = rc_path
            .as_ref()
            .and_then(|p| fs::read_to_string(p).ok())
            .unwrap_or_default();
        let block_installed = rc_text.contains(BLOCK_BEGIN);
        let mr = detect_mr(env, rc_path.as_deref(), &rc_text);
        let rc_display = rc_path
            .as_ref()
            .map_or_else(|| "(unknown rc file)".to_owned(), |p| env.display_path(p));
        Self {
            shell,
            rc_path,
            mr,
            block_installed,
            rc_display,
        }
    }

    /// The exact lines Muster would append to the rc file (`include_alias` only when `mr` is free).
    #[must_use]
    pub fn planned_lines(&self, include_alias: bool) -> Vec<String> {
        let Some(shell) = self.shell else {
            return Vec::new();
        };
        let mut lines = vec![BLOCK_BEGIN.to_owned()];
        if include_alias && self.mr.is_free() {
            lines.push(alias_line(shell, "mr"));
        }
        lines.extend(completion_lines(shell, include_alias && self.mr.is_free()));
        lines.push(BLOCK_END.to_owned());
        lines
    }

    /// Copy-paste directives printed instead of editing rc files (headless init, `mr` taken,
    /// `--no-shell`, or declined confirmation).
    #[must_use]
    pub fn directives(&self) -> Vec<String> {
        let Some(shell) = self.shell else {
            return vec![
                "Unknown shell: add `alias mr=muster` (or `alias mst=muster`) to your shell rc."
                    .to_owned(),
            ];
        };
        let mut out = Vec::new();
        match &self.mr {
            MrStatus::Free => {
                out.push(format!("Add to {}:", self.rc_display));
                out.push(format!("  {}", alias_line(shell, "mr")));
            }
            MrStatus::Muster => {
                out.push("`mr` already runs Muster - nothing to add.".to_owned());
            }
            MrStatus::Binary(path) => {
                out.push(format!(
                    "`mr` is taken by {} (left untouched). Use another alias, e.g.:",
                    path.display()
                ));
                out.push(format!("  {}", alias_line(shell, "mst")));
            }
            MrStatus::Alias { rc, line } => {
                out.push(format!(
                    "`mr` is already defined in {} ({line}); left untouched. Use another alias, e.g.:",
                    rc.display()
                ));
                out.push(format!("  {}", alias_line(shell, "mst")));
            }
        }
        out.push("Completions:".to_owned());
        for l in completion_lines(shell, false) {
            out.push(format!("  {l}"));
        }
        out
    }
}

/// `alias <name>=muster` in the syntax of `shell`.
#[must_use]
pub fn alias_line(shell: ShellKind, name: &str) -> String {
    match shell {
        ShellKind::Zsh | ShellKind::Bash => format!("alias {name}=muster"),
        ShellKind::Fish => format!("alias {name} muster"),
    }
}

/// Completion wiring lines for `muster` (and `mr` when `with_mr`).
#[must_use]
pub fn completion_lines(shell: ShellKind, with_mr: bool) -> Vec<String> {
    let mut out = Vec::new();
    match shell {
        ShellKind::Zsh => {
            out.push("command -v muster >/dev/null && source <(muster completions zsh)".to_owned());
            if with_mr {
                out.push("(( $+functions[compdef] )) && compdef mr=muster".to_owned());
            }
        }
        ShellKind::Bash => {
            out.push(
                "command -v muster >/dev/null && source <(muster completions bash)".to_owned(),
            );
            if with_mr {
                out.push("complete -F _muster -o bashdefault -o default mr".to_owned());
            }
        }
        ShellKind::Fish => {
            out.push("command -q muster; and muster completions fish | source".to_owned());
            if with_mr {
                out.push("complete -c mr -w muster".to_owned());
            }
        }
    }
    out
}

fn detect_mr(env: &ShellEnv, rc_path: Option<&Path>, rc_text: &str) -> MrStatus {
    if let Some(status) = scan_mr_definitions(rc_path, rc_text) {
        return status;
    }
    // Well-known files the rc commonly sources (read without spawning a shell, which would run
    // the user's real configuration).
    for extra in extra_definition_files(env) {
        if !extra.is_file() {
            continue;
        }
        if extra.extension().is_some_and(|e| e == "fish")
            && extra.file_stem().is_some_and(|n| n == "mr")
            && extra.parent().is_some_and(|d| d.ends_with("functions"))
        {
            // fish autoloads `functions/mr.fish` as the `mr` function.
            return MrStatus::Alias {
                rc: extra.clone(),
                line: "function mr (autoloaded)".to_owned(),
            };
        }
        if let Ok(text) = fs::read_to_string(&extra)
            && let Some(status) = scan_mr_definitions(Some(&extra), &text)
        {
            return status;
        }
    }
    if let Some(bin) = env.find_on_path("mr") {
        let is_muster = fs::canonicalize(&bin)
            .ok()
            .and_then(|p| p.file_name().map(|n| n == "muster"))
            .unwrap_or(false);
        return if is_muster {
            MrStatus::Muster
        } else {
            MrStatus::Binary(bin)
        };
    }
    MrStatus::Free
}

/// Scan one shell file for an `mr` alias or function definition.
fn scan_mr_definitions(path: Option<&Path>, text: &str) -> Option<MrStatus> {
    let mut in_block = false;
    for raw in text.lines() {
        let line = raw.trim();
        if line == BLOCK_BEGIN {
            in_block = true;
            continue;
        }
        if line == BLOCK_END {
            in_block = false;
            continue;
        }
        if line.starts_with('#') || line.is_empty() {
            continue;
        }
        if let Some(target) = mr_definition_target(line) {
            if in_block || target == "muster" {
                return Some(MrStatus::Muster);
            }
            return Some(MrStatus::Alias {
                rc: path.map(Path::to_path_buf).unwrap_or_default(),
                line: line.to_owned(),
            });
        }
    }
    None
}

/// Files besides the target rc that commonly define aliases / functions for `env`'s shell.
fn extra_definition_files(env: &ShellEnv) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let home = env.home.clone();
    match env.shell_kind() {
        Some(ShellKind::Zsh) => {
            let zdot = env.zdotdir.clone().or_else(|| home.clone());
            if let Some(z) = &zdot {
                out.push(z.join(".zshenv"));
                out.push(z.join(".zsh_aliases"));
            }
            if let Some(h) = &home {
                out.push(h.join(".aliases"));
            }
        }
        Some(ShellKind::Bash) => {
            if let Some(h) = &home {
                out.push(h.join(".bash_aliases"));
                out.push(h.join(".bash_profile"));
                out.push(h.join(".aliases"));
            }
        }
        Some(ShellKind::Fish) => {
            let fish = env
                .xdg_config_home
                .clone()
                .or_else(|| home.as_ref().map(|h| h.join(".config")))
                .map(|d| d.join("fish"));
            if let Some(f) = fish {
                out.push(f.join("functions").join("mr.fish"));
                if let Ok(entries) = fs::read_dir(f.join("conf.d")) {
                    let mut conf: Vec<PathBuf> = entries
                        .filter_map(Result::ok)
                        .map(|e| e.path())
                        .filter(|p| p.extension().is_some_and(|e| e == "fish"))
                        .collect();
                    conf.sort();
                    out.extend(conf);
                }
            }
        }
        None => {}
    }
    out
}

/// If `line` defines `mr` (alias or function), return its target (`muster`, `myrepos`, `?`).
/// Functions (`mr() {`, `mr () {`, `function mr`, fish `function mr`) report `function`.
/// Each command of the line is checked (split on `;`, `&&`, `||` and `|` outside quotes), so a
/// definition after another command counts too (P-30).
fn mr_definition_target(line: &str) -> Option<String> {
    command_segments(line)
        .into_iter()
        .find_map(|segment| segment_mr_target(segment.trim()))
}

fn segment_mr_target(line: &str) -> Option<String> {
    if let Some(rest) = line.strip_prefix("alias ") {
        return alias_mr_target(rest);
    }
    if let Some(rest) = line.strip_prefix("function ") {
        let rest = rest.trim_start();
        let after = rest.strip_prefix("mr")?;
        return ends_name(after).then(|| "function".to_owned());
    }
    // POSIX / zsh / bash: `mr() {...}` or `mr () {...}`.
    let after = line.strip_prefix("mr")?;
    after
        .trim_start()
        .starts_with("()")
        .then(|| "function".to_owned())
}

/// The words after `alias`: options (`-g`, `-s`, `--`, fish `--save`) are skipped, then every
/// `name=value` word is checked (`alias ll='ls -l' mr=myrepos`), and the fish / csh form
/// `alias mr 'value'` is accepted when `mr` is the first name.
fn alias_mr_target(rest: &str) -> Option<String> {
    let words = shell_words(rest);
    let names: Vec<&String> = words.iter().skip_while(|w| w.starts_with('-')).collect();
    if let Some(value) = names.iter().find_map(|w| w.strip_prefix("mr=")) {
        return Some(clean_target(value));
    }
    match names.as_slice() {
        [first, value, ..] if first.as_str() == "mr" => Some(clean_target(value)),
        _ => None,
    }
}

/// Split a shell line into commands on `;`, `&&`, `||` and `|` outside quotes.
fn command_segments(line: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut quote: Option<char> = None;
    let mut start = 0;
    let mut chars = line.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '\'' | '"') => quote = Some(c),
            (None, ';' | '&' | '|') => {
                out.push(&line[start..i]);
                let mut end = i + c.len_utf8();
                if let Some(&(j, next)) = chars.peek()
                    && next == c
                {
                    chars.next();
                    end = j + next.len_utf8();
                }
                start = end;
            }
            _ => {}
        }
    }
    out.push(&line[start..]);
    out
}

/// Whitespace-separated words with simple `'…'` / `"…"` quoting removed.
fn shell_words(text: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut in_word = false;
    let mut quote: Option<char> = None;
    for c in text.chars() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), c) => cur.push(c),
            (None, '\'' | '"') => {
                quote = Some(c);
                in_word = true;
            }
            (None, c) if c.is_whitespace() => {
                if in_word {
                    words.push(std::mem::take(&mut cur));
                    in_word = false;
                }
            }
            (None, c) => {
                cur.push(c);
                in_word = true;
            }
        }
    }
    if in_word {
        words.push(cur);
    }
    words
}

/// `true` when `rest` (text after `mr`) ends the identifier: end, whitespace, `(`, `{` or `;`.
fn ends_name(rest: &str) -> bool {
    rest.chars()
        .next()
        .is_none_or(|c| c.is_whitespace() || matches!(c, '(' | '{' | ';'))
}

fn clean_target(value: &str) -> String {
    value
        .trim()
        .trim_matches(|c| c == '\'' || c == '"')
        .split_whitespace()
        .next()
        .unwrap_or("?")
        .to_owned()
}

/// Outcome of [`install_shell_block`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallOutcome {
    /// The block was appended to the rc file.
    Installed { rc: PathBuf, lines: Vec<String> },
    /// The managed block already exists: nothing written (idempotent).
    AlreadyInstalled { rc: PathBuf },
    /// No rc file could be determined (unknown shell / no `HOME`).
    Unsupported,
}

/// Append the managed block to the rc file after explicit user confirmation.
///
/// The `mr` alias is included only when `include_alias` is set **and** `mr` is free; an existing
/// `mr` binary or alias is never overwritten. Re-running is a no-op when the block exists.
pub fn install_shell_block(
    probe: &ShellProbe,
    include_alias: bool,
) -> std::io::Result<InstallOutcome> {
    let Some(rc) = probe.rc_path.clone() else {
        return Ok(InstallOutcome::Unsupported);
    };
    if probe.shell.is_none() {
        return Ok(InstallOutcome::Unsupported);
    }
    let existing = fs::read_to_string(&rc).unwrap_or_default();
    if existing.contains(BLOCK_BEGIN) {
        return Ok(InstallOutcome::AlreadyInstalled { rc });
    }
    let lines = probe.planned_lines(include_alias);
    if let Some(parent) = rc.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut file = fs::OpenOptions::new().create(true).append(true).open(&rc)?;
    let mut text = String::new();
    if !existing.is_empty() && !existing.ends_with('\n') {
        text.push('\n');
    }
    text.push('\n');
    for l in &lines {
        text.push_str(l);
        text.push('\n');
    }
    file.write_all(text.as_bytes())?;
    Ok(InstallOutcome::Installed { rc, lines })
}

/// Presence of one passively detected environment signal (value never captured).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvSignal {
    pub name: String,
    pub present: bool,
}

/// Detect AI provider keys by presence via `lookup` (e.g. `|k| std::env::var_os(k).is_some()`).
#[must_use]
pub fn ai_key_signals(lookup: impl Fn(&str) -> bool) -> Vec<EnvSignal> {
    AI_KEY_VARS
        .iter()
        .map(|name| EnvSignal {
            name: (*name).to_owned(),
            present: lookup(name),
        })
        .collect()
}

/// `gh` CLI readiness: binary on `PATH` and a local hosts file exists (never read, no network).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GhSignal {
    pub binary: Option<PathBuf>,
    pub hosts_file: bool,
}

impl GhSignal {
    /// Probe `gh` passively.
    #[must_use]
    pub fn probe(env: &ShellEnv) -> Self {
        let binary = env.find_on_path("gh");
        let cfg = env
            .xdg_config_home
            .clone()
            .or_else(|| env.home.as_ref().map(|h| h.join(".config")));
        let hosts_file = cfg.is_some_and(|c| c.join("gh").join("hosts.yml").is_file());
        Self { binary, hosts_file }
    }

    /// `true` when `gh` looks authenticated (binary + hosts file).
    #[must_use]
    pub const fn ready(&self) -> bool {
        self.binary.is_some() && self.hosts_file
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn sandbox(shell: &str) -> (TempDir, ShellEnv) {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path().join("home");
        let bin = tmp.path().join("bin");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&bin).unwrap();
        let env = ShellEnv {
            shell: Some(shell.to_owned()),
            home: Some(home.clone()),
            zdotdir: Some(home.join("zdot")),
            xdg_config_home: Some(home.join(".config")),
            path: Some(bin.display().to_string()),
        };
        (tmp, env)
    }

    #[cfg(unix)]
    fn make_exe(path: &Path) {
        use std::os::unix::fs::PermissionsExt as _;
        fs::write(path, "#!/bin/sh\n").unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn rc_paths_follow_zdotdir_and_xdg() {
        let (_t, env) = sandbox("/bin/zsh");
        assert!(
            env.rc_path(ShellKind::Zsh)
                .unwrap()
                .ends_with("zdot/.zshrc")
        );
        assert!(
            env.rc_path(ShellKind::Fish)
                .unwrap()
                .ends_with(".config/fish/config.fish")
        );
        assert!(env.rc_path(ShellKind::Bash).unwrap().ends_with(".bashrc"));
    }

    #[test]
    fn free_mr_installs_alias_once() {
        let (_t, env) = sandbox("/bin/zsh");
        let probe = ShellProbe::probe(&env);
        assert_eq!(probe.mr, MrStatus::Free);
        let out = install_shell_block(&probe, true).unwrap();
        let InstallOutcome::Installed { rc, lines } = out else {
            panic!("expected install");
        };
        assert!(lines.contains(&"alias mr=muster".to_owned()));
        let text = fs::read_to_string(&rc).unwrap();
        assert_eq!(text.matches(BLOCK_BEGIN).count(), 1);
        // Idempotent re-run.
        let again = ShellProbe::probe(&env);
        assert_eq!(again.mr, MrStatus::Muster);
        assert!(again.block_installed);
        assert!(matches!(
            install_shell_block(&again, true).unwrap(),
            InstallOutcome::AlreadyInstalled { .. }
        ));
        assert_eq!(
            fs::read_to_string(&rc)
                .unwrap()
                .matches(BLOCK_BEGIN)
                .count(),
            1
        );
    }

    #[cfg(unix)]
    #[test]
    fn existing_mr_binary_is_never_overridden() {
        let (tmp, env) = sandbox("/bin/bash");
        make_exe(&tmp.path().join("bin").join("mr"));
        let probe = ShellProbe::probe(&env);
        assert!(matches!(probe.mr, MrStatus::Binary(_)));
        let lines = probe.planned_lines(true);
        assert!(!lines.iter().any(|l| l.starts_with("alias mr")));
        assert!(
            probe
                .directives()
                .iter()
                .any(|l| l.contains("alias mst=muster"))
        );
        install_shell_block(&probe, true).unwrap();
        let text = fs::read_to_string(env.rc_path(ShellKind::Bash).unwrap()).unwrap();
        assert!(!text.contains("alias mr"));
    }

    #[test]
    fn existing_mr_alias_is_detected_and_preserved() {
        let (_t, env) = sandbox("fish");
        let rc = env.rc_path(ShellKind::Fish).unwrap();
        fs::create_dir_all(rc.parent().unwrap()).unwrap();
        fs::write(&rc, "alias mr 'myrepos --stats'\n").unwrap();
        let probe = ShellProbe::probe(&env);
        assert!(matches!(probe.mr, MrStatus::Alias { .. }));
        assert!(probe.mr.is_taken());
        install_shell_block(&probe, true).unwrap();
        let text = fs::read_to_string(&rc).unwrap();
        assert!(text.starts_with("alias mr 'myrepos --stats'\n"));
        assert_eq!(text.matches("alias mr").count(), 1);
    }

    fn assert_function_conflict(shell: &str, rc_text: &str) {
        let (_t, env) = sandbox(shell);
        let kind = env.shell_kind().unwrap();
        let rc = env.rc_path(kind).unwrap();
        fs::create_dir_all(rc.parent().unwrap()).unwrap();
        fs::write(&rc, rc_text).unwrap();
        let probe = ShellProbe::probe(&env);
        assert!(
            matches!(probe.mr, MrStatus::Alias { .. }),
            "{shell}: {rc_text:?} -> {:?}",
            probe.mr
        );
        assert!(
            !probe
                .planned_lines(true)
                .iter()
                .any(|l| l.starts_with("alias mr"))
        );
        install_shell_block(&probe, true).unwrap();
        let text = fs::read_to_string(&rc).unwrap();
        assert!(text.starts_with(rc_text));
        assert!(
            !text.contains("alias mr"),
            "{shell}: alias added over function"
        );
    }

    #[test]
    fn existing_mr_function_is_detected_and_preserved() {
        assert_function_conflict("/bin/zsh", "mr() { myrepos \"$@\"; }\n");
        assert_function_conflict("/bin/zsh", "mr () {\n  myrepos \"$@\"\n}\n");
        assert_function_conflict("/bin/zsh", "function mr {\n  myrepos\n}\n");
        assert_function_conflict("/bin/bash", "function mr() { myrepos \"$@\"; }\n");
        assert_function_conflict(
            "fish",
            "function mr --wraps myrepos\n  myrepos $argv\nend\n",
        );
    }

    /// P-30: alias options, several aliases on one line, and a definition after another
    /// command are detected, so `alias mr=muster` is never appended over them.
    #[test]
    fn p30_uncommon_mr_definition_forms_are_detected() {
        for (line, target) in [
            ("alias -g mr=myrepos", "myrepos"),
            ("alias -- mr=myrepos", "myrepos"),
            ("alias -s mr=myrepos", "myrepos"),
            ("alias ll='ls -l' mr=myrepos", "myrepos"),
            ("alias ll=\"ls -l\" mr='myrepos --stats'", "myrepos"),
            ("true; mr() { myrepos \"$@\"; }", "function"),
            ("true && alias mr=myrepos", "myrepos"),
            (
                "[ -x /usr/bin/myrepos ] || function mr { myrepos; }",
                "function",
            ),
            ("alias --save mr 'myrepos'", "myrepos"),
        ] {
            assert_eq!(
                mr_definition_target(line).as_deref(),
                Some(target),
                "{line}"
            );
        }
        for line in [
            "alias ll='ls -l' mrx=foo",
            "alias ll='mr=1; ls'",
            "echo mr=1",
            "export mr=1",
        ] {
            assert_eq!(mr_definition_target(line), None, "{line}");
        }
        assert_function_conflict("/bin/zsh", "alias -g mr=myrepos\n");
        assert_function_conflict("/bin/bash", "alias ll='ls -l' mr=myrepos\n");
        assert_function_conflict("/bin/zsh", "true; mr() { myrepos; }\n");
    }

    #[test]
    fn similar_names_are_not_mr_definitions() {
        for line in [
            "mrs() { :; }",
            "function mr-sync {",
            "alias mrx=foo",
            "mr_x() { :; }",
        ] {
            assert_eq!(mr_definition_target(line), None, "{line}");
        }
    }

    #[test]
    fn mr_defined_in_sourced_alias_files_is_detected() {
        let (_t, env) = sandbox("/bin/bash");
        let home = env.home.clone().unwrap();
        fs::write(home.join(".bash_aliases"), "alias mr=myrepos\n").unwrap();
        fs::write(home.join(".bashrc"), ". ~/.bash_aliases\n").unwrap();
        let probe = ShellProbe::probe(&env);
        assert!(
            matches!(probe.mr, MrStatus::Alias { ref rc, .. } if rc.ends_with(".bash_aliases"))
        );

        let (_t, env) = sandbox("fish");
        let funcs = env
            .xdg_config_home
            .clone()
            .unwrap()
            .join("fish")
            .join("functions");
        fs::create_dir_all(&funcs).unwrap();
        fs::write(funcs.join("mr.fish"), "function mr\n  myrepos $argv\nend\n").unwrap();
        assert!(ShellProbe::probe(&env).mr.is_taken());
    }

    #[test]
    fn signals_report_presence_only() {
        let sigs = ai_key_signals(|k| k == "OPENAI_API_KEY");
        assert_eq!(sigs.len(), 5);
        assert!(sigs.iter().any(|s| s.name == "OPENAI_API_KEY" && s.present));
        assert!(
            sigs.iter()
                .any(|s| s.name == "ANTHROPIC_API_KEY" && !s.present)
        );
    }
}
