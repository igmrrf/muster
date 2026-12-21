//! Static checks on `.github/workflows/*.yml` for mistakes actionlint does not catch.
//!
//! - A step's `if:` is evaluated before that step's own `env:`, so `env.X` in a step condition is
//!   always empty when `X` is defined only in the same step. (The tap
//!   update was gated on a step-level `TAP_TOKEN` and could never run.)
//! - Steps that publish (`gh release create`, `git push`) must require a real tag push
//!   (`github.event_name == 'push'`), so a manual run on a tag ref never publishes.
//!
//! The parser is line based and understands only the block-style YAML these workflows use.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use regex::Regex;

#[derive(Debug, Default)]
struct Step {
    line: usize,
    name: String,
    cond: Option<String>,
    env: BTreeSet<String>,
    body: String,
}

fn indent(line: &str) -> usize {
    line.len() - line.trim_start().len()
}

/// Splits every `steps:` list in a workflow into steps.
fn parse_steps(src: &str) -> Vec<Step> {
    let lines: Vec<&str> = src.lines().collect();
    let mut steps = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        if lines[i].trim() != "steps:" {
            i += 1;
            continue;
        }
        let steps_indent = indent(lines[i]);
        i += 1;
        let mut item_indent = None;
        while i < lines.len() {
            let line = lines[i];
            if line.trim().is_empty() || line.trim_start().starts_with('#') {
                i += 1;
                continue;
            }
            let ind = indent(line);
            if ind <= steps_indent {
                break;
            }
            let item = *item_indent.get_or_insert(ind);
            if ind == item && line.trim_start().starts_with("- ") {
                let mut step = Step {
                    line: i + 1,
                    ..Step::default()
                };
                let key_indent = item + 2;
                // The `- key: value` line itself is a key at `key_indent`.
                let mut block = vec![format!(
                    "{}{}",
                    " ".repeat(key_indent),
                    &line.trim_start()[2..]
                )];
                i += 1;
                while i < lines.len() {
                    let l = lines[i];
                    if !l.trim().is_empty() && indent(l) <= item {
                        break;
                    }
                    block.push(l.to_string());
                    i += 1;
                }
                fill_step(&mut step, &block, key_indent);
                steps.push(step);
            } else {
                i += 1;
            }
        }
    }
    steps
}

fn fill_step(step: &mut Step, block: &[String], key_indent: usize) {
    let mut j = 0;
    while j < block.len() {
        let l = &block[j];
        let t = l.trim_start();
        if l.trim().is_empty() || indent(l) != key_indent {
            j += 1;
            continue;
        }
        if let Some(v) = t.strip_prefix("name:") {
            step.name = v.trim().to_string();
        } else if let Some(v) = t.strip_prefix("if:") {
            step.cond = Some(v.trim().to_string());
        } else if t == "env:" {
            j += 1;
            while j < block.len() && (block[j].trim().is_empty() || indent(&block[j]) > key_indent)
            {
                if let Some((k, _)) = block[j].trim().split_once(':')
                    && !k.is_empty()
                    && !k.starts_with('#')
                {
                    step.env.insert(k.to_string());
                }
                j += 1;
            }
            continue;
        } else if t.starts_with("run:") {
            step.body = block[j..].join("\n");
        }
        j += 1;
    }
}

/// Problems in one workflow source, as human-readable lines.
fn lint(src: &str) -> Vec<String> {
    let env_ref = Regex::new(r"\benv\.([A-Za-z_][A-Za-z0-9_]*)").unwrap();
    let mut problems = Vec::new();
    for step in parse_steps(src) {
        let cond = step.cond.as_deref().unwrap_or("");
        for cap in env_ref.captures_iter(cond) {
            let var = &cap[1];
            if step.env.contains(var) {
                problems.push(format!(
                    "line {} step {:?}: `if` reads env.{var}, which is defined only in the same \
                     step's env (always empty when `if` is evaluated); define it at job level",
                    step.line, step.name
                ));
            }
        }
        let publishes = step.body.contains("gh release create") || step.body.contains("git push");
        if publishes && !cond.contains("github.event_name == 'push'") {
            problems.push(format!(
                "line {} step {:?}: publishes but its `if` does not require \
                 github.event_name == 'push'",
                step.line, step.name
            ));
        }
    }
    problems
}

fn workflows() -> Vec<PathBuf> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join(".github/workflows");
    let mut files: Vec<PathBuf> = fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "yml" || e == "yaml"))
        .collect();
    files.sort();
    files
}

#[test]
fn workflows_have_no_step_env_conditions_or_unguarded_publishing() {
    let files = workflows();
    assert!(files.iter().any(|p| p.ends_with("release.yml")));
    let mut problems = Vec::new();
    for path in &files {
        let src = fs::read_to_string(path).unwrap();
        for p in lint(&src) {
            problems.push(format!("{}: {p}", path.display()));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn release_workflow_parses_into_the_publish_steps() {
    let src = fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../.github/workflows/release.yml"),
    )
    .unwrap();
    let steps = parse_steps(&src);
    let tap = steps
        .iter()
        .find(|s| s.name == "Update the Homebrew tap")
        .expect("tap step");
    assert!(tap.env.contains("TAP_TOKEN"));
    assert!(tap.cond.as_deref().unwrap().contains("env.HAS_TAP_TOKEN"));
    assert!(tap.body.contains("git push"));
    // The tap repository keeps its formulae at the root; Homebrew ignores root formulae once a
    // Formula/ directory exists, so the step must never create or write into one.
    assert!(src.contains("TAP_REPO: igmrrf/homebrew-taps\n"), "tap repo");
    assert!(tap.body.contains("cp dist/muster.rb tap/muster.rb"));
    assert!(tap.body.contains("git add muster.rb"));
    assert!(!tap.body.contains("Formula/"), "{}", tap.body);
    let publish = steps
        .iter()
        .find(|s| s.name == "Publish the GitHub release")
        .expect("publish step");
    assert!(publish.body.contains("gh release create"));
}

#[test]
fn lint_flags_a_condition_on_a_step_level_env_var() {
    let src = r#"
jobs:
  release:
    runs-on: macos-latest
    steps:
      - name: Checkout
        uses: actions/checkout@v4

      - name: Update the tap
        if: github.event_name == 'push' && env.TAP_TOKEN != ''
        env:
          TAP_TOKEN: ${{ secrets.HOMEBREW_TAP_TOKEN }}
        run: |
          git push origin HEAD
"#;
    let problems = lint(src);
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(problems[0].contains("env.TAP_TOKEN"));
}

#[test]
fn lint_flags_publishing_without_a_push_event_guard() {
    let src = r#"
jobs:
  release:
    steps:
      - name: Publish
        if: startsWith(github.ref, 'refs/tags/v')
        run: gh release create "$GITHUB_REF_NAME"
"#;
    let problems = lint(src);
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(problems[0].contains("github.event_name == 'push'"));
}

#[test]
fn lint_accepts_a_job_level_env_condition() {
    let src = r#"
jobs:
  release:
    env:
      HAS_TAP_TOKEN: ${{ secrets.HOMEBREW_TAP_TOKEN != '' }}
    steps:
      - name: Update the tap
        if: github.event_name == 'push' && env.HAS_TAP_TOKEN == 'true'
        env:
          TAP_TOKEN: ${{ secrets.HOMEBREW_TAP_TOKEN }}
        run: git push origin HEAD
"#;
    assert!(lint(src).is_empty());
}
