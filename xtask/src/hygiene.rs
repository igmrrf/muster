//! `cargo xtask hygiene`: public-repo hygiene scan (SPEC §13.6). Scans every tracked and
//! untracked-but-not-ignored file for e-mail addresses, credentials, OAuth client IDs, the local
//! user's home path and personal identity terms.
//!
//! Identity terms are never written into the repository: they come from the local
//! `git config user.name` / `user.email`, `$USER`, `$HOME`, `--deny` and `MUSTER_HYGIENE_DENY`
//! (comma-separated) at scan time. The public repository and tap names (owner/repo) are allowed.

use std::collections::BTreeSet;
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context as _, Result, bail};
use regex::{Regex, RegexBuilder};

/// Public names that may contain an identity term (the release repo and tap; SPEC §13.6).
pub const ALLOWED_PUBLIC: [&str; 4] = [
    "igmrrf/muster",
    "igmrrf/homebrew-taps",
    "igmrrf/taps/muster",
    "igmrrf/taps",
];

/// Paths skipped by default. `.scratch/` holds internal planning notes and run records, not
/// product code; it must be untracked before the repository is published.
pub const DEFAULT_EXCLUDES: [&str; 1] = [".scratch/"];

/// E-mail domains that are documentation placeholders.
const ALLOWED_EMAIL_DOMAINS: [&str; 6] = [
    "example.com",
    "example.org",
    "example.net",
    "users.noreply.github.com",
    "localhost",
    "invalid",
];

/// Documentation placeholders that look like addresses (a shared Google calendar ID shape).
const ALLOWED_EMAILS: [&str; 1] = ["team@group.calendar.google.com"];

/// A credential-shaped match containing one of these words is an obvious test fake
/// (`sk-ant-fixture-key-000…`).
const FAKE_MARKERS: [&str; 5] = ["fixture", "fake", "dummy", "example", "placeholder"];

/// Common mail providers: their domain label is not an identity term.
const MAIL_PROVIDERS: [&str; 10] = [
    "gmail",
    "googlemail",
    "outlook",
    "hotmail",
    "icloud",
    "me",
    "yahoo",
    "proton",
    "protonmail",
    "users",
];

/// Files whose copyright lines may name people.
const LICENSE_FILES: [&str; 2] = ["LICENSE-MIT", "LICENSE-APACHE"];

/// One problem found by the scan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub path: String,
    pub line: usize,
    pub rule: &'static str,
    /// The match with its middle masked, so the report does not repeat a secret.
    pub masked: String,
}

impl fmt::Display for Finding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}:{}: {}: {}",
            self.path, self.line, self.rule, self.masked
        )
    }
}

/// Mask all but the first and last two characters.
#[must_use]
pub fn mask(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= 4 {
        return "*".repeat(chars.len());
    }
    let mut out: String = chars[..2].iter().collect();
    out.push_str(&"*".repeat(chars.len() - 4));
    out.extend(&chars[chars.len() - 2..]);
    out
}

/// Compiled rules.
#[derive(Debug)]
pub struct Rules {
    patterns: Vec<(&'static str, Regex)>,
    email: Regex,
    identity: Option<Regex>,
    home_paths: Vec<String>,
}

fn re(p: &str) -> Regex {
    Regex::new(p).expect("valid built-in pattern")
}

impl Rules {
    /// Built-in credential / client-ID patterns plus the given identity terms and home paths.
    pub fn new(identity_terms: &[String], home_paths: &[String]) -> Result<Self> {
        let patterns = vec![
            ("github-token", re(r"\bgh[pousr]_[A-Za-z0-9]{36,}\b")),
            ("github-token", re(r"\bgithub_pat_[A-Za-z0-9_]{22,}")),
            ("anthropic-key", re(r"\bsk-ant-[A-Za-z0-9_-]{20,}")),
            ("openai-key", re(r"\bsk-(?:proj-)?[A-Za-z0-9]{32,}")),
            ("aws-access-key", re(r"\bAKIA[0-9A-Z]{16}\b")),
            ("slack-token", re(r"\bxox[abposr]-[A-Za-z0-9-]{10,}")),
            ("google-api-key", re(r"\bAIza[0-9A-Za-z_-]{35}")),
            ("google-oauth-token", re(r"\bya29\.[0-9A-Za-z_-]{20,}")),
            ("linear-key", re(r"\blin_api_[A-Za-z0-9]{32,}")),
            ("private-key", re(r"-----BEGIN [A-Z ]*PRIVATE KEY-----")),
            (
                "oauth-client-id",
                re(r"\b[0-9]{6,}-[0-9a-z]{32}\.apps\.googleusercontent\.com"),
            ),
            ("oauth-client-secret", re(r"\bGOCSPX-[A-Za-z0-9_-]{20,}")),
        ];
        let email = re(r"[A-Za-z0-9._%+-]+@[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)*\.[A-Za-z]{2,}\b");
        let terms: BTreeSet<String> = identity_terms
            .iter()
            .map(|t| t.trim().to_lowercase())
            .filter(|t| t.chars().count() >= 3)
            .collect();
        let identity = if terms.is_empty() {
            None
        } else {
            let alt: Vec<String> = terms.iter().map(|t| regex::escape(t)).collect();
            Some(
                RegexBuilder::new(&format!(
                    r"(?:^|[^A-Za-z0-9])({})(?:$|[^A-Za-z0-9])",
                    alt.join("|")
                ))
                .case_insensitive(true)
                .build()
                .context("identity terms")?,
            )
        };
        let home_paths = home_paths
            .iter()
            .filter(|p| p.len() > 1 && p.as_str() != "/")
            .cloned()
            .collect();
        Ok(Self {
            patterns,
            email,
            identity,
            home_paths,
        })
    }

    /// Scan one file's text.
    #[must_use]
    pub fn scan_text(&self, path: &str, text: &str) -> Vec<Finding> {
        let is_license = LICENSE_FILES.contains(&path);
        let mut out = Vec::new();
        for (i, line) in text.lines().enumerate() {
            let line_no = i + 1;
            let mut push = |rule: &'static str, m: &str| {
                out.push(Finding {
                    path: path.to_owned(),
                    line: line_no,
                    rule,
                    masked: mask(m),
                });
            };
            for (rule, pattern) in &self.patterns {
                for m in pattern.find_iter(line) {
                    let lower = m.as_str().to_lowercase();
                    if !FAKE_MARKERS.iter().any(|w| lower.contains(w)) {
                        push(rule, m.as_str());
                    }
                }
            }
            for m in self.email.find_iter(line) {
                let domain = m
                    .as_str()
                    .rsplit('@')
                    .next()
                    .unwrap_or_default()
                    .to_lowercase();
                let allowed = ALLOWED_EMAIL_DOMAINS
                    .iter()
                    .any(|d| domain == *d || domain.ends_with(&format!(".{d}")))
                    || domain.starts_with("example.")
                    || domain.ends_with(".example")
                    || domain.ends_with(".test")
                    || m.as_str() == "git@github.com"
                    || ALLOWED_EMAILS.contains(&m.as_str());
                if !allowed {
                    push("email", m.as_str());
                }
            }
            for home in &self.home_paths {
                if line.contains(home.as_str()) {
                    push("real-user-path", home);
                }
            }
            if let Some(identity) = &self.identity
                && !is_license
            {
                let mut cleaned = line.to_owned();
                for allowed in ALLOWED_PUBLIC {
                    cleaned = cleaned.replace(allowed, "");
                }
                for c in identity.captures_iter(&cleaned) {
                    push("identity-term", &c[1]);
                }
            }
        }
        out
    }
}

/// Identity terms and home paths for this machine: git author name / e-mail (local part and a
/// non-provider domain label), `$USER`, `$HOME`, plus `extra`.
#[must_use]
pub fn local_identity(root: &Path, extra: &[String]) -> (Vec<String>, Vec<String>) {
    let git = |key: &str| {
        Command::new("git")
            .current_dir(root)
            .args(["config", "--get", key])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
            .filter(|s| !s.is_empty())
    };
    let mut terms: Vec<String> = extra.to_vec();
    if let Ok(env) = std::env::var("MUSTER_HYGIENE_DENY") {
        terms.extend(
            env.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from),
        );
    }
    if let Some(name) = git("user.name") {
        terms.push(name.clone());
        terms.extend(
            name.split_whitespace()
                .filter(|w| w.len() >= 4)
                .map(String::from),
        );
    }
    if let Some(email) = git("user.email") {
        terms.push(email.clone());
        if let Some((local, domain)) = email.split_once('@') {
            if local.len() >= 4 && !local.contains('+') {
                terms.push(local.to_owned());
            }
            if let Some(label) = domain.split('.').next()
                && label.len() >= 4
                && !MAIL_PROVIDERS.contains(&label.to_lowercase().as_str())
            {
                terms.push(label.to_owned());
            }
        }
    }
    let mut homes = Vec::new();
    if let Ok(user) = std::env::var("USER")
        && user.len() >= 3
        && !["runner", "root", "user"].contains(&user.as_str())
    {
        terms.push(user.clone());
        homes.push(format!("/Users/{user}"));
        homes.push(format!("/home/{user}"));
    }
    if let Ok(home) = std::env::var("HOME")
        && home.len() > 1
    {
        homes.push(home);
    }
    homes.sort();
    homes.dedup();
    (terms, homes)
}

/// Tracked plus untracked-but-not-ignored files under `root`, minus `excludes` (path prefixes).
pub fn repo_files(root: &Path, excludes: &[String]) -> Result<Vec<PathBuf>> {
    let out = Command::new("git")
        .current_dir(root)
        .args([
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ])
        .output()
        .context("git ls-files")?;
    if !out.status.success() {
        bail!(
            "git ls-files failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let mut files: Vec<PathBuf> = out
        .stdout
        .split(|b| *b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .filter(|p| !excludes.iter().any(|e| p.starts_with(e.as_str())))
        .map(PathBuf::from)
        .collect();
    files.sort();
    files.dedup();
    Ok(files)
}

/// Scan result.
#[derive(Debug, Clone, Default)]
pub struct ScanReport {
    pub files_scanned: usize,
    pub skipped_binary: usize,
    pub findings: Vec<Finding>,
    pub identity_terms: usize,
}

/// Scan the repository at `root`.
pub fn scan_repo(root: &Path, excludes: &[String], extra_deny: &[String]) -> Result<ScanReport> {
    let (terms, homes) = local_identity(root, extra_deny);
    let rules = Rules::new(&terms, &homes)?;
    let mut report = ScanReport {
        identity_terms: terms.len(),
        ..ScanReport::default()
    };
    for rel in repo_files(root, excludes)? {
        let path = root.join(&rel);
        let Ok(bytes) = std::fs::read(&path) else {
            continue; // deleted in the work tree
        };
        if bytes.contains(&0) {
            report.skipped_binary += 1;
            continue;
        }
        report.files_scanned += 1;
        let text = String::from_utf8_lossy(&bytes);
        report
            .findings
            .extend(rules.scan_text(&rel.to_string_lossy(), &text));
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A non-placeholder mail domain, joined at run time so the repo scan never sees an address.
    const CORP: &str = "acmecorp.io";

    fn corp_mail() -> String {
        format!("ops@{CORP}")
    }

    fn rules() -> Rules {
        Rules::new(
            &["Zorblax".to_owned(), "quuxcorp".to_owned()],
            &["/Users/zorblax".to_owned()],
        )
        .unwrap()
    }

    fn rules_hit(text: &str) -> Vec<&'static str> {
        rules()
            .scan_text("f.txt", text)
            .into_iter()
            .map(|f| f.rule)
            .collect()
    }

    #[test]
    fn credentials_and_client_ids_are_found_and_masked() {
        // Built at run time so this source file never holds a token-shaped literal.
        let gh = format!("ghp_{}", "a1".repeat(18));
        let f = rules().scan_text("f.txt", &format!("token = \"{gh}\""));
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].rule, "github-token");
        assert!(!f[0].masked.contains(&gh[4..]), "masked: {}", f[0].masked);

        let client = format!(
            "{}-{}.apps.googleusercontent.com",
            "1234567",
            "a".repeat(32)
        );
        assert_eq!(rules_hit(&client), vec!["oauth-client-id"]);
        assert_eq!(
            rules_hit(&format!("GOCSPX-{}", "x".repeat(24))),
            vec!["oauth-client-secret"]
        );
        assert_eq!(
            rules_hit(&format!("AKIA{}", "A".repeat(16))),
            vec!["aws-access-key"]
        );
        assert_eq!(
            rules_hit(&format!("-----BEGIN {}PRIVATE KEY-----", "RSA ")),
            vec!["private-key"]
        );
        assert_eq!(
            rules_hit(&format!("sk-ant-{}", "k".repeat(30))),
            vec!["anthropic-key"]
        );
        // Short or self-declared fakes are not credentials.
        assert!(rules_hit("key sk-live-0123456789abcdef").is_empty());
        assert!(rules_hit(&format!("sk-ant-fixture-key-{}", "0".repeat(12))).is_empty());
    }

    #[test]
    fn emails_are_found_except_placeholders() {
        assert_eq!(
            rules_hit(&format!("mail {} now", corp_mail())),
            vec!["email"]
        );
        for ok in [
            "ana@example.com",
            "x@mail.example.org",
            "dev@team.example",
            "1+bot@users.noreply.github.com",
            "git@github.com:owner/repo.git",
            "crate@1.2.3",
        ] {
            assert!(rules_hit(ok).is_empty(), "{ok}");
        }
    }

    #[test]
    fn identity_terms_match_whole_words_case_insensitively() {
        assert_eq!(rules_hit("Owner: ZORBLAX"), vec!["identity-term"]);
        assert_eq!(rules_hit("@quuxcorp/api"), vec!["identity-term"]);
        assert!(rules_hit("zorblaxian words").is_empty(), "word boundary");
        assert_eq!(
            rules_hit("see /Users/zorblax/x"),
            vec!["real-user-path", "identity-term"]
        );
        // License files may name copyright holders.
        assert!(
            rules()
                .scan_text("LICENSE-MIT", "Copyright Zorblax")
                .is_empty()
        );
    }

    #[test]
    fn public_repo_and_tap_names_are_allowed() {
        let owner = ALLOWED_PUBLIC[0].split('/').next().unwrap();
        let r = Rules::new(&[owner.to_owned()], &[]).unwrap();
        for ok in [
            format!("https://github.com/{owner}/muster"),
            format!("brew install {owner}/taps/muster"),
            format!("https://github.com/{owner}/homebrew-taps"),
            format!("https://raw.githubusercontent.com/{owner}/muster/main/install.sh"),
        ] {
            assert!(r.scan_text("README.md", &ok).is_empty(), "{ok}");
        }
        assert_eq!(r.scan_text("a", &format!("by {owner}")).len(), 1);
    }

    #[test]
    fn mask_hides_the_middle() {
        assert_eq!(mask("abcdefgh"), "ab****gh");
        assert_eq!(mask("abc"), "***");
    }

    #[test]
    fn scan_repo_honours_excludes_and_skips_binaries() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let git = |args: &[&str]| {
            assert!(
                Command::new("git")
                    .current_dir(root)
                    .args(args)
                    .output()
                    .unwrap()
                    .status
                    .success()
            );
        };
        git(&["init", "-q"]);
        std::fs::create_dir_all(root.join(".scratch")).unwrap();
        std::fs::write(root.join("a.md"), format!("contact {}\n", corp_mail())).unwrap();
        std::fs::write(
            root.join(".scratch/n.md"),
            format!("contact {}\n", corp_mail()),
        )
        .unwrap();
        std::fs::write(root.join("b.bin"), [0u8, 1, 2]).unwrap();
        std::fs::write(root.join(".gitignore"), "ignored.txt\n").unwrap();
        std::fs::write(root.join("ignored.txt"), corp_mail()).unwrap();
        let ex: Vec<String> = DEFAULT_EXCLUDES.iter().map(|s| (*s).to_owned()).collect();
        let r = scan_repo(root, &ex, &[]).unwrap();
        let emails: Vec<_> = r.findings.iter().filter(|f| f.rule == "email").collect();
        assert_eq!(emails.len(), 1, "{:?}", r.findings);
        assert_eq!(emails[0].path, "a.md");
        assert_eq!(r.skipped_binary, 1);
        let all = scan_repo(root, &[], &[]).unwrap();
        assert_eq!(all.findings.iter().filter(|f| f.rule == "email").count(), 2);
    }
}
