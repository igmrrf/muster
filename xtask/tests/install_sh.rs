//! `install.sh` end to end against tarballs built by `xtask::dist::package`, served from
//! `file://` in a sandbox `HOME` / `PREFIX` (no network, never the real rc files or `/usr/local`).
//!
//! The packaged "binary" is a stub script that answers `--version` and records the
//! `completions <shell> --install` call, so these tests cover the installer itself: checksum
//! verification, layout, modes, idempotency, `--no-shell`, target selection and error paths. The
//! real binary's conflict-aware `mr` handling is covered by the muster-cli shell setup tests and
//! the sandboxed release-tarball run recorded for ticket 26.

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use anyhow::Result;
use xtask::dist::{DistOptions, LAYOUT, TARGETS, archive_stem, package};

const VERSION: &str = "0.0.0";

const STUB: &str = r#"#!/bin/sh
case "$1" in
    --version) echo "muster 0.0.0" ;;
    completions) echo "$*" >>"$HOME/muster-calls.log"; echo "stub: completions $2" ;;
    *) exit 3 ;;
esac
"#;

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_path_buf()
}

fn fake_docs(man: &Path, comp: &Path) -> Result<()> {
    fs::create_dir_all(man)?;
    fs::create_dir_all(comp)?;
    for f in ["muster.1", "muster-keys.5"] {
        fs::write(man.join(f), format!("man {f}\n"))?;
    }
    for f in ["_muster", "muster.bash", "muster.fish"] {
        fs::write(comp.join(f), format!("completion {f}\n"))?;
    }
    Ok(())
}

struct Sandbox {
    _dir: tempfile::TempDir,
    root: PathBuf,
    dist: PathBuf,
}

impl Sandbox {
    fn new() -> Self {
        Self::with_stub(STUB)
    }

    fn with_stub(script: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let stub = root.join("muster-stub");
        fs::write(&stub, script).unwrap();
        fs::set_permissions(&stub, fs::Permissions::from_mode(0o755)).unwrap();
        let dist = root.join("dist");
        for target in TARGETS {
            package(
                &DistOptions {
                    workspace: workspace(),
                    version: VERSION.into(),
                    target: target.into(),
                    out_dir: dist.clone(),
                    bin: stub.clone(),
                    strip_and_sign: false,
                    size_budget: None,
                },
                &fake_docs,
            )
            .unwrap();
        }
        for d in ["home", "tmp"] {
            fs::create_dir_all(root.join(d)).unwrap();
        }
        Self {
            _dir: dir,
            root,
            dist,
        }
    }

    fn prefix(&self) -> PathBuf {
        self.root.join("prefix")
    }

    fn run(&self, args: &[&str], env: &[(&str, String)]) -> Output {
        let mut cmd = Command::new("/bin/sh");
        cmd.arg(workspace().join("install.sh"))
            .args(args)
            .env_clear()
            .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
            .env("HOME", self.root.join("home"))
            .env("TMPDIR", self.root.join("tmp"))
            .env("SHELL", "/bin/zsh")
            .env(
                "MUSTER_DOWNLOAD_URL",
                format!("file://{}", self.dist.display()),
            )
            .env("MUSTER_TARGET", TARGETS[0])
            .env("HTTP_PROXY", "http://127.0.0.1:9")
            .env("HTTPS_PROXY", "http://127.0.0.1:9")
            .env("ALL_PROXY", "http://127.0.0.1:9")
            .env("NO_PROXY", "127.0.0.1,localhost");
        for (k, v) in env {
            cmd.env(k, v);
        }
        cmd.output().unwrap()
    }

    fn install(&self, extra: &[&str]) -> Output {
        let prefix = self.prefix().display().to_string();
        let mut args = vec!["--version", VERSION, "--prefix", prefix.as_str()];
        args.extend_from_slice(extra);
        self.run(&args, &[])
    }

    fn calls(&self) -> String {
        fs::read_to_string(self.root.join("home/muster-calls.log")).unwrap_or_default()
    }

    fn tmp_is_clean(&self) -> bool {
        fs::read_dir(self.root.join("tmp"))
            .unwrap()
            .next()
            .is_none()
    }
}

fn text(o: &Output) -> String {
    format!(
        "status {:?}\nstdout:\n{}\nstderr:\n{}",
        o.status.code(),
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

fn installed_paths(prefix: &Path) -> Vec<PathBuf> {
    LAYOUT
        .iter()
        .filter(|p| p.starts_with("bin/") || p.starts_with("share/"))
        .map(|p| prefix.join(p))
        .collect()
}

#[test]
fn installs_binary_man_pages_and_completions_then_runs_shell_setup() {
    let sb = Sandbox::new();
    let out = sb.install(&[]);
    assert!(out.status.success(), "{}", text(&out));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("checksum verified"), "{stdout}");
    assert!(stdout.contains("installed muster 0.0.0"), "{stdout}");
    for p in installed_paths(&sb.prefix()) {
        assert!(p.is_file(), "missing {}", p.display());
    }
    let mode = |p: &str| {
        fs::metadata(sb.prefix().join(p))
            .unwrap()
            .permissions()
            .mode()
            & 0o777
    };
    assert_eq!(mode("bin/muster"), 0o755);
    assert_eq!(mode("share/man/man1/muster.1"), 0o644);
    // Only `muster`: no `mr` binary or link anywhere under the prefix.
    assert!(!sb.prefix().join("bin/mr").exists());
    assert_eq!(fs::read_dir(sb.prefix().join("bin")).unwrap().count(), 1);
    // Shell setup is delegated to the conflict-aware `muster completions <shell> --install`.
    assert_eq!(sb.calls(), "completions zsh --install\n");
    assert!(sb.tmp_is_clean(), "the temp dir is removed");
    // PATH hint: the sandbox prefix is not on PATH.
    assert!(stdout.contains("is not on your PATH"), "{stdout}");
}

#[test]
fn reinstall_is_idempotent() {
    let sb = Sandbox::new();
    assert!(sb.install(&[]).status.success());
    let before: Vec<Vec<u8>> = installed_paths(&sb.prefix())
        .iter()
        .map(|p| fs::read(p).unwrap())
        .collect();
    let again = sb.install(&[]);
    assert!(again.status.success(), "{}", text(&again));
    let after: Vec<Vec<u8>> = installed_paths(&sb.prefix())
        .iter()
        .map(|p| fs::read(p).unwrap())
        .collect();
    assert_eq!(before, after);
    // No stray temp files next to the installed ones.
    let names: Vec<String> = fs::read_dir(sb.prefix().join("bin"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, vec!["muster".to_owned()]);
    assert_eq!(
        sb.calls().lines().count(),
        2,
        "setup re-runs; the CLI keeps it idempotent"
    );
}

#[test]
fn no_shell_never_touches_shell_setup() {
    let sb = Sandbox::new();
    let out = sb.install(&["--no-shell"]);
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(sb.calls(), "");
    assert!(String::from_utf8_lossy(&out.stdout).contains("shell setup skipped"));
    let env = sb.run(
        &[
            "--version",
            VERSION,
            "--prefix",
            &sb.prefix().display().to_string(),
        ],
        &[("MUSTER_NO_SHELL", "1".into())],
    );
    assert!(env.status.success());
    assert_eq!(sb.calls(), "");
}

#[test]
fn unknown_shell_prints_directions_instead_of_guessing() {
    let sb = Sandbox::new();
    let prefix = sb.prefix().display().to_string();
    let out = sb.run(
        &["--version", VERSION, "--prefix", &prefix],
        &[("SHELL", "/bin/tcsh".into())],
    );
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(sb.calls(), "");
    assert!(String::from_utf8_lossy(&out.stdout).contains("unknown shell"));
}

#[test]
fn checksum_mismatch_installs_nothing() {
    let sb = Sandbox::new();
    let name = format!("{}.tar.gz.sha256", archive_stem(VERSION, TARGETS[0]));
    let bad = format!("{}  {}\n", "0".repeat(64), name.trim_end_matches(".sha256"));
    fs::write(sb.dist.join(&name), bad).unwrap();
    let out = sb.install(&[]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("checksum mismatch"),
        "{}",
        text(&out)
    );
    assert!(!sb.prefix().exists(), "nothing installed");
    assert!(sb.tmp_is_clean());

    fs::write(sb.dist.join(&name), "not a checksum\n").unwrap();
    let out = sb.install(&[]);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("does not contain a SHA-256"));
}

#[test]
fn tampered_tarball_fails_the_checksum() {
    let sb = Sandbox::new();
    let tarball = sb
        .dist
        .join(format!("{}.tar.gz", archive_stem(VERSION, TARGETS[0])));
    let mut bytes = fs::read(&tarball).unwrap();
    let last = bytes.len() - 1;
    bytes[last] ^= 0xff;
    fs::write(&tarball, bytes).unwrap();
    let out = sb.install(&[]);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("checksum mismatch"));
    assert!(!sb.prefix().exists());
}

#[test]
fn intel_target_downloads_the_x86_64_tarball() {
    let sb = Sandbox::new();
    fs::remove_file(
        sb.dist
            .join(format!("{}.tar.gz", archive_stem(VERSION, TARGETS[0]))),
    )
    .unwrap();
    let prefix = sb.prefix().display().to_string();
    let out = sb.run(
        &["--version", VERSION, "--prefix", &prefix, "--no-shell"],
        &[("MUSTER_TARGET", TARGETS[1].into())],
    );
    assert!(out.status.success(), "{}", text(&out));
    assert!(String::from_utf8_lossy(&out.stdout).contains("x86_64-apple-darwin"));
}

#[test]
fn missing_release_and_bad_arguments_fail_clearly() {
    let sb = Sandbox::new();
    let prefix = sb.prefix().display().to_string();
    let missing = sb.run(&["--version", "9.9.9", "--prefix", &prefix], &[]);
    assert_eq!(missing.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&missing.stderr).contains("download failed"));

    let unknown = sb.run(&["--frobnicate"], &[]);
    assert_eq!(unknown.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&unknown.stderr).contains("unknown option: --frobnicate"));

    let relative = sb.run(&["--version", VERSION, "--prefix", "rel/dir"], &[]);
    assert_eq!(relative.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&relative.stderr).contains("absolute path"));

    let no_version = sb.run(&["--prefix", &prefix], &[]);
    assert_eq!(no_version.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&no_version.stderr).contains("needs an explicit --version"));

    let bad_version = sb.run(&["--version", "1.0;rm", "--prefix", &prefix], &[]);
    assert_eq!(bad_version.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&bad_version.stderr).contains("invalid version"));

    let bad_target = sb.run(
        &["--version", VERSION, "--prefix", &prefix],
        &[("MUSTER_TARGET", "riscv64-unknown-linux".into())],
    );
    assert_eq!(bad_target.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&bad_target.stderr).contains("unsupported target"));
    assert!(!sb.prefix().exists());

    let help = sb.run(&["--help"], &[]);
    assert!(help.status.success());
    assert!(String::from_utf8_lossy(&help.stdout).contains("--no-shell"));
}

#[test]
fn entries_outside_the_top_level_directory_are_refused() {
    let sb = Sandbox::new();
    let stem = archive_stem(VERSION, TARGETS[0]);
    let work = sb.root.join("evil");
    fs::create_dir_all(work.join(&stem)).unwrap();
    fs::write(work.join("outside.txt"), "x").unwrap();
    let tarball = sb.dist.join(format!("{stem}.tar.gz"));
    let ok = Command::new("tar")
        .env("COPYFILE_DISABLE", "1")
        .arg("-czf")
        .arg(&tarball)
        .arg("-C")
        .arg(&work)
        .args([stem.as_str(), "outside.txt"])
        .status()
        .unwrap();
    assert!(ok.success());
    let sha = xtask::dist::sha256_file(&tarball).unwrap();
    fs::write(
        sb.dist.join(format!("{stem}.tar.gz.sha256")),
        format!("{sha}  {stem}.tar.gz\n"),
    )
    .unwrap();
    let out = sb.install(&[]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    assert!(String::from_utf8_lossy(&out.stderr).contains("unexpected entry"));
    assert!(!sb.prefix().exists());
}

#[test]
fn a_binary_that_does_not_run_installs_nothing() {
    // Stands in for a wrong-architecture binary (an Intel build without Rosetta).
    let sb = Sandbox::with_stub("#!/bin/sh\nexit 126\n");
    let out = sb.install(&[]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("does not run on this Mac"),
        "{}",
        text(&out)
    );
    assert!(!sb.prefix().exists(), "nothing installed");
    assert_eq!(sb.calls(), "");
}
