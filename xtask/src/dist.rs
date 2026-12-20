//! Release packaging (`cargo xtask dist`, `cargo xtask formula`): the exact steps
//! `.github/workflows/release.yml` runs, so a local run produces the same tarball layout.
//!
//! `muster-<version>-<target>.tar.gz` holds one top-level directory:
//!
//! ```text
//! muster-<version>-<target>/
//!   bin/muster                                  stripped, ad-hoc signed
//!   share/man/man1/muster.1
//!   share/man/man5/muster-keys.5
//!   share/zsh/site-functions/_muster
//!   share/bash-completion/completions/muster
//!   share/fish/vendor_completions.d/muster.fish
//!   README.md  LICENSE-MIT  LICENSE-APACHE
//! ```
//!
//! next to `muster-<version>-<target>.tar.gz.sha256` (`shasum -a 256` format). Only `muster` is
//! packaged: `mr` is an optional shell alias, never a binary (SPEC §13.6).

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context as _, Result, bail};
use sha2::{Digest as _, Sha256};

use crate::perf::BINARY_BUDGET_BYTES;

/// The two v1.0 release targets (SPEC §13.6).
pub const TARGETS: [&str; 2] = ["aarch64-apple-darwin", "x86_64-apple-darwin"];

/// Template for the Homebrew formula, relative to the workspace root.
pub const FORMULA_TEMPLATE: &str = "packaging/homebrew/muster.rb";

/// `muster-<version>-<target>`: the archive stem and its top-level directory.
#[must_use]
pub fn archive_stem(version: &str, target: &str) -> String {
    format!("muster-{version}-{target}")
}

/// Every file in a release tarball, relative to the top-level directory.
pub const LAYOUT: [&str; 9] = [
    "bin/muster",
    "share/man/man1/muster.1",
    "share/man/man5/muster-keys.5",
    "share/zsh/site-functions/_muster",
    "share/bash-completion/completions/muster",
    "share/fish/vendor_completions.d/muster.fish",
    "README.md",
    "LICENSE-MIT",
    "LICENSE-APACHE",
];

/// What [`package`] produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DistArtifacts {
    pub tarball: PathBuf,
    pub sha_file: PathBuf,
    pub sha256: String,
    pub binary_bytes: u64,
}

/// Inputs for [`package`].
#[derive(Debug, Clone)]
pub struct DistOptions {
    pub workspace: PathBuf,
    pub version: String,
    pub target: String,
    pub out_dir: PathBuf,
    /// The built release binary for `target`.
    pub bin: PathBuf,
    /// Run `strip` and `codesign --sign -` on the packaged binary (always on in releases).
    pub strip_and_sign: bool,
    /// Fail when the packaged binary is not smaller than this. SPEC §13.4 budgets the
    /// Apple Silicon binary; see [`size_budget_for`].
    pub size_budget: Option<u64>,
}

/// The binary-size budget enforced for `target`: SPEC §13.4 measures on Apple Silicon, so only
/// `aarch64-apple-darwin` is gated. The Intel build is larger (about 26.0 MB stripped at 0.1.0)
/// and is reported, not gated.
#[must_use]
pub fn size_budget_for(target: &str) -> Option<u64> {
    (target == TARGETS[0]).then_some(BINARY_BUDGET_BYTES)
}

/// Hex SHA-256 of a file.
pub fn sha256_file(path: &Path) -> Result<String> {
    let bytes = fs::read(path).with_context(|| format!("reading `{}`", path.display()))?;
    let digest = Sha256::digest(&bytes);
    let mut hex = String::with_capacity(64);
    for b in digest {
        let _ = write!(hex, "{b:02x}");
    }
    Ok(hex)
}

/// The `.sha256` file body: `<hex>  <file name>` (what `shasum -a 256 -c` reads).
#[must_use]
pub fn sha_line(hex: &str, file_name: &str) -> String {
    format!("{hex}  {file_name}\n")
}

/// Read the hash from a `.sha256` file.
pub fn read_sha_file(path: &Path) -> Result<String> {
    let text = fs::read_to_string(path).with_context(|| format!("reading `{}`", path.display()))?;
    let hex = text
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_owned();
    if !is_sha256(&hex) {
        bail!(
            "`{}` does not start with a SHA-256 hex digest",
            path.display()
        );
    }
    Ok(hex)
}

fn is_sha256(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn run(cmd: &mut Command) -> Result<()> {
    let shown = format!("{cmd:?}");
    let status = cmd.status().with_context(|| format!("running {shown}"))?;
    if !status.success() {
        bail!("{shown} failed with {status}");
    }
    Ok(())
}

/// `cargo build --release --locked -p muster-cli --target <target>`; returns the binary path.
pub fn build_release(workspace: &Path, target: &str) -> Result<PathBuf> {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    run(Command::new(cargo).current_dir(workspace).args([
        "build",
        "--release",
        "--locked",
        "-p",
        "muster-cli",
        "--target",
        target,
    ]))?;
    Ok(workspace.join("target").join(target).join("release/muster"))
}

/// Stage, archive and checksum one target. `gen_docs(man_dir, completions_dir)` writes the man
/// pages and completions (the `cargo xtask man` / `completions` generators).
pub fn package(
    opts: &DistOptions,
    gen_docs: &dyn Fn(&Path, &Path) -> Result<()>,
) -> Result<DistArtifacts> {
    let stem = archive_stem(&opts.version, &opts.target);
    fs::create_dir_all(&opts.out_dir)?;
    let stage = opts.out_dir.join(&stem);
    if stage.exists() {
        fs::remove_dir_all(&stage)?;
    }
    for rel in LAYOUT {
        if let Some(parent) = Path::new(rel).parent() {
            fs::create_dir_all(stage.join(parent))?;
        }
    }

    let bin = stage.join("bin/muster");
    fs::copy(&opts.bin, &bin)
        .with_context(|| format!("copying the binary `{}`", opts.bin.display()))?;
    if opts.strip_and_sign {
        run(Command::new("strip").arg(&bin))?;
        run(Command::new("codesign")
            .args(["--force", "--sign", "-"])
            .arg(&bin))?;
        run(Command::new("codesign")
            .args(["--verify", "--strict"])
            .arg(&bin))?;
    }
    let binary_bytes = fs::metadata(&bin)?.len();
    if let Some(budget) = opts.size_budget
        && binary_bytes >= budget
    {
        bail!("bin/muster is {binary_bytes} B; the budget is < {budget} B (SPEC §13.4)");
    }

    let docs = tempfile::tempdir()?;
    let (man, comp) = (docs.path().join("man"), docs.path().join("completions"));
    gen_docs(&man, &comp)?;
    let copies = [
        (man.join("muster.1"), "share/man/man1/muster.1"),
        (man.join("muster-keys.5"), "share/man/man5/muster-keys.5"),
        (comp.join("_muster"), "share/zsh/site-functions/_muster"),
        (
            comp.join("muster.bash"),
            "share/bash-completion/completions/muster",
        ),
        (
            comp.join("muster.fish"),
            "share/fish/vendor_completions.d/muster.fish",
        ),
        (opts.workspace.join("README.md"), "README.md"),
        (opts.workspace.join("LICENSE-MIT"), "LICENSE-MIT"),
        (opts.workspace.join("LICENSE-APACHE"), "LICENSE-APACHE"),
    ];
    for (from, to) in copies {
        fs::copy(&from, stage.join(to)).with_context(|| format!("copying `{}`", from.display()))?;
    }

    let file_name = format!("{stem}.tar.gz");
    let tarball = opts.out_dir.join(&file_name);
    let _ = fs::remove_file(&tarball);
    let mut tar = Command::new(tar_program());
    // No AppleDouble `._*` entries or extended attributes from macOS; root-owned entries.
    tar.env("COPYFILE_DISABLE", "1");
    if is_bsdtar() {
        tar.args([
            "--no-mac-metadata",
            "--no-xattrs",
            "--uid",
            "0",
            "--gid",
            "0",
        ]);
    } else {
        tar.args(["--owner=0", "--group=0", "--numeric-owner"]);
    }
    tar.arg("-czf")
        .arg(&tarball)
        .arg("-C")
        .arg(&opts.out_dir)
        .arg(&stem);
    run(&mut tar)?;
    verify_layout(&tarball, &stem)?;

    let sha256 = sha256_file(&tarball)?;
    let sha_file = opts.out_dir.join(format!("{file_name}.sha256"));
    fs::write(&sha_file, sha_line(&sha256, &file_name))?;
    fs::remove_dir_all(&stage)?;
    Ok(DistArtifacts {
        tarball,
        sha_file,
        sha256,
        binary_bytes,
    })
}

/// The system `tar` (`/usr/bin/tar`, bsdtar on macOS) when present, so a GNU tar earlier in
/// `PATH` does not change the archive.
fn tar_program() -> &'static str {
    if Path::new("/usr/bin/tar").exists() {
        "/usr/bin/tar"
    } else {
        "tar"
    }
}

fn is_bsdtar() -> bool {
    Command::new(tar_program())
        .arg("--version")
        .output()
        .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("bsdtar"))
}

/// The regular files a tarball contains, relative to `stem/`.
pub fn tar_files(tarball: &Path, stem: &str) -> Result<Vec<String>> {
    let out = Command::new(tar_program())
        .arg("-tzf")
        .arg(tarball)
        .output()?;
    if !out.status.success() {
        bail!("tar -tzf {} failed", tarball.display());
    }
    let prefix = format!("{stem}/");
    let mut files = Vec::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let line = line.trim_start_matches("./");
        if line == stem {
            continue;
        }
        let Some(rel) = line.strip_prefix(&prefix) else {
            bail!("`{line}` is outside the top-level `{stem}/` directory");
        };
        if !rel.is_empty() && !rel.ends_with('/') {
            files.push(rel.to_owned());
        }
    }
    files.sort();
    Ok(files)
}

/// The tarball holds exactly [`LAYOUT`] under `stem/`.
pub fn verify_layout(tarball: &Path, stem: &str) -> Result<()> {
    let files = tar_files(tarball, stem)?;
    let mut want: Vec<String> = LAYOUT.iter().map(|s| (*s).to_owned()).collect();
    want.sort();
    if files != want {
        bail!("tarball layout mismatch:\n got {files:?}\nwant {want:?}");
    }
    Ok(())
}

/// Fill the formula template: `{{VERSION}}`, `{{SHA256_AARCH64}}`, `{{SHA256_X86_64}}`.
pub fn render_formula(
    template: &str,
    version: &str,
    sha_aarch64: &str,
    sha_x86_64: &str,
) -> Result<String> {
    let version_ok = !version.is_empty()
        && version
            .split('.')
            .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'));
    if !version_ok || version.starts_with('v') {
        bail!("version `{version}` must look like 1.2.3 (no leading v)");
    }
    for (name, sha) in [("aarch64", sha_aarch64), ("x86_64", sha_x86_64)] {
        if !is_sha256(sha) {
            bail!("the {name} SHA-256 `{sha}` is not 64 lowercase hex digits");
        }
    }
    let out = template
        .replace("{{VERSION}}", version)
        .replace("{{SHA256_AARCH64}}", sha_aarch64)
        .replace("{{SHA256_X86_64}}", sha_x86_64);
    if out.contains("{{") {
        bail!("the formula template has an unknown placeholder");
    }
    Ok(out)
}

/// Render the formula from the `.sha256` files `dist` wrote into `dist_dir`.
pub fn render_formula_from_dist(template: &str, version: &str, dist_dir: &Path) -> Result<String> {
    let sha = |target: &str| {
        read_sha_file(&dist_dir.join(format!("{}.tar.gz.sha256", archive_stem(version, target))))
    };
    render_formula(template, version, &sha(TARGETS[0])?, &sha(TARGETS[1])?)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHA_A: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    const SHA_B: &str = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";

    fn workspace() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .to_path_buf()
    }

    #[test]
    fn archive_names_follow_the_target_triple() {
        assert_eq!(
            archive_stem("1.0.0", "aarch64-apple-darwin"),
            "muster-1.0.0-aarch64-apple-darwin"
        );
        assert_eq!(sha_line(SHA_A, "x.tar.gz"), format!("{SHA_A}  x.tar.gz\n"));
    }

    #[test]
    fn formula_template_renders_and_rejects_bad_input() {
        let template = fs::read_to_string(workspace().join(FORMULA_TEMPLATE)).unwrap();
        let out = render_formula(&template, "1.2.3", SHA_A, SHA_B).unwrap();
        assert!(!out.contains("{{"));
        assert!(out.contains("version \"1.2.3\""));
        assert!(out.contains(&format!("sha256 \"{SHA_A}\"")));
        assert!(out.contains(&format!("sha256 \"{SHA_B}\"")));
        assert!(out.contains("muster-1.2.3-aarch64-apple-darwin.tar.gz"));
        assert!(out.contains("muster-1.2.3-x86_64-apple-darwin.tar.gz"));
        // muster only: the formula never installs an `mr` binary or link.
        assert!(out.contains("bin.install \"bin/muster\""));
        assert!(!out.contains("\"mr\""));

        assert!(render_formula(&template, "v1.2.3", SHA_A, SHA_B).is_err());
        assert!(render_formula(&template, "", SHA_A, SHA_B).is_err());
        assert!(render_formula(&template, "1.2.3", "abc", SHA_B).is_err());
        assert!(render_formula(&template, "1.2.3", SHA_A, &SHA_B.to_uppercase()).is_err());
        assert!(render_formula("{{OTHER}}", "1.2.3", SHA_A, SHA_B).is_err());
    }

    #[test]
    fn formula_reads_the_dist_checksums() {
        let dir = tempfile::tempdir().unwrap();
        for (t, sha) in [(TARGETS[0], SHA_A), (TARGETS[1], SHA_B)] {
            let name = format!("{}.tar.gz", archive_stem("0.9.0", t));
            fs::write(
                dir.path().join(format!("{name}.sha256")),
                sha_line(sha, &name),
            )
            .unwrap();
        }
        let out = render_formula_from_dist(
            "v {{VERSION}} a {{SHA256_AARCH64}} b {{SHA256_X86_64}}",
            "0.9.0",
            dir.path(),
        )
        .unwrap();
        assert_eq!(out, format!("v 0.9.0 a {SHA_A} b {SHA_B}"));
        fs::write(
            dir.path().join(format!(
                "{}.tar.gz.sha256",
                archive_stem("0.9.0", TARGETS[1])
            )),
            "not-a-hash  x\n",
        )
        .unwrap();
        assert!(render_formula_from_dist("{{VERSION}}", "0.9.0", dir.path()).is_err());
    }

    fn fake_docs(man: &Path, comp: &Path) -> Result<()> {
        fs::create_dir_all(man)?;
        fs::create_dir_all(comp)?;
        for f in ["muster.1", "muster-keys.5"] {
            fs::write(man.join(f), f)?;
        }
        for f in ["_muster", "muster.bash", "muster.fish"] {
            fs::write(comp.join(f), f)?;
        }
        Ok(())
    }

    #[test]
    fn package_writes_the_documented_layout_and_a_matching_checksum() {
        let dir = tempfile::tempdir().unwrap();
        let fake_bin = dir.path().join("muster-built");
        fs::write(&fake_bin, b"#!/bin/sh\necho muster 0.0.0\n").unwrap();
        let opts = DistOptions {
            workspace: workspace(),
            version: "0.0.0".into(),
            target: TARGETS[0].into(),
            out_dir: dir.path().join("dist"),
            bin: fake_bin,
            strip_and_sign: false,
            size_budget: size_budget_for(TARGETS[0]),
        };
        let art = package(&opts, &fake_docs).unwrap();
        let stem = archive_stem("0.0.0", TARGETS[0]);
        assert_eq!(
            art.tarball.file_name().unwrap().to_str().unwrap(),
            format!("{stem}.tar.gz")
        );
        let mut want: Vec<String> = LAYOUT.iter().map(|s| (*s).to_owned()).collect();
        want.sort();
        assert_eq!(tar_files(&art.tarball, &stem).unwrap(), want);
        assert_eq!(read_sha_file(&art.sha_file).unwrap(), art.sha256);
        assert_eq!(sha256_file(&art.tarball).unwrap(), art.sha256);
        assert!(
            !opts.out_dir.join(&stem).exists(),
            "the staging directory is removed"
        );
        // `shasum -a 256 -c` accepts the checksum file as written.
        let ok = Command::new("shasum")
            .args(["-a", "256", "-c"])
            .arg(art.sha_file.file_name().unwrap())
            .current_dir(&opts.out_dir)
            .output()
            .unwrap();
        assert!(
            ok.status.success(),
            "{}",
            String::from_utf8_lossy(&ok.stderr)
        );
    }

    #[test]
    fn package_refuses_an_oversized_binary() {
        let dir = tempfile::tempdir().unwrap();
        let big = dir.path().join("big");
        let f = fs::File::create(&big).unwrap();
        f.set_len(BINARY_BUDGET_BYTES).unwrap();
        let opts = DistOptions {
            workspace: workspace(),
            version: "0.0.0".into(),
            target: TARGETS[0].into(),
            out_dir: dir.path().join("dist"),
            bin: big,
            strip_and_sign: false,
            size_budget: size_budget_for(TARGETS[0]),
        };
        let err = package(&opts, &fake_docs).unwrap_err();
        assert!(err.to_string().contains("budget"), "{err}");
        // The Intel build is reported, not gated (SPEC §13.4 measures on Apple Silicon).
        assert_eq!(size_budget_for(TARGETS[1]), None);
        let intel = DistOptions {
            target: TARGETS[1].into(),
            size_budget: size_budget_for(TARGETS[1]),
            ..opts
        };
        let art = package(&intel, &fake_docs).unwrap();
        assert_eq!(art.binary_bytes, BINARY_BUDGET_BYTES);
    }
}
