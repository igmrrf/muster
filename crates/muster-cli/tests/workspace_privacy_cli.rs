//! Hand-written `[workspaces.<slug>]` privacy keys in `config.toml` (SPEC §5.3, §10.2) run as
//! real processes against sandboxed XDG dirs: an `ai_provider` pin, `ai` and `kind` edited by
//! hand apply to an existing workspace on the next command (scope shown by
//! `summary --preview`, which sends nothing), unchanged values write no audit rows, an invalid
//! kind is a warning, and `add --create` builds a new workspace from the table (or as a
//! `company` workspace with AI off) and mirrors it into `config.toml`.
//!
//! Two `openai_compat` providers with `auth = "none"` point at the discard port: `--preview`
//! never connects, so no request leaves the machine.

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use jiff::Timestamp;
use muster_core::{AuditActor, Workspace, WorkspaceKind};
use muster_store::{NewTask, Store, TasksRepo, WorkspacesRepo};
use serde_json::Value;
use tempfile::TempDir;

const BASE: &str = "[notifications]\nenabled = false\n\n[ai]\nprovider = \"fixture\"\n\n\
[ai.providers.fixture]\nkind = \"openai_compat\"\nbase_url = \"http://127.0.0.1:9/v1\"\n\
auth = \"none\"\ndefault_model = \"fx-model\"\n\n\
[ai.providers.local]\nkind = \"openai_compat\"\nbase_url = \"http://127.0.0.1:9/v1\"\n\
auth = \"none\"\ndefault_model = \"local-model\"\n";

struct Sandbox {
    _dir: TempDir,
    root: PathBuf,
}

impl Sandbox {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let root = dir.path().to_path_buf();
        for d in ["home", "config/muster", "data", "state"] {
            fs::create_dir_all(root.join(d)).unwrap();
        }
        let sb = Self { _dir: dir, root };
        sb.write_config("");
        sb
    }

    fn config_file(&self) -> PathBuf {
        self.root.join("config/muster/config.toml")
    }

    fn write_config(&self, workspaces: &str) {
        fs::write(self.config_file(), format!("{BASE}\n{workspaces}")).unwrap();
    }

    fn db(&self) -> PathBuf {
        self.root.join("data/muster/muster.db")
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_muster"))
            .args(args)
            .env_clear()
            .env("HOME", self.root.join("home"))
            .env("XDG_CONFIG_HOME", self.root.join("config"))
            .env("XDG_DATA_HOME", self.root.join("data"))
            .env("XDG_STATE_HOME", self.root.join("state"))
            .env("TZ", "UTC")
            .env("PATH", "/usr/bin:/bin")
            .env("MUSTER_SECRET_STORE", "memory")
            .env("HTTP_PROXY", "http://127.0.0.1:9")
            .env("HTTPS_PROXY", "http://127.0.0.1:9")
            .env("ALL_PROXY", "http://127.0.0.1:9")
            .env("NO_PROXY", "127.0.0.1,localhost")
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }

    fn json(&self, args: &[&str]) -> (i32, Value, String) {
        let mut all = args.to_vec();
        all.push("--json");
        let out = self.run(&all);
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        let v: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
            panic!(
                "invalid JSON from {all:?}: {e}\nstdout: {}\nstderr: {stderr}",
                String::from_utf8_lossy(&out.stdout)
            )
        });
        (out.status.code().unwrap(), v, stderr)
    }

    /// Bootstrap, then add Acme (personal kind: AI on by default) with a child and a task each.
    fn seed(&self) {
        assert_eq!(self.run(&["ls"]).status.code(), Some(0));
        let mut store = Store::open(self.db()).unwrap();
        let now: Timestamp = "2026-12-20T08:00:00Z".parse().unwrap();
        let acme = Workspace::new("Acme", "acme", WorkspaceKind::Personal, None, now).unwrap();
        let web = Workspace::new(
            "Acme Web",
            "acme-web",
            WorkspaceKind::Product,
            Some(acme.id),
            now,
        )
        .unwrap();
        store
            .batch(AuditActor::User, now, |b| {
                WorkspacesRepo::create(b, &acme)?;
                WorkspacesRepo::create(b, &web)?;
                for (title, ws) in [("ACME-PROBE", acme.id), ("WEB-PROBE", web.id)] {
                    TasksRepo::create(b, NewTask::new(title, ws))?;
                }
                Ok(())
            })
            .unwrap();
    }

    fn sql(&self, sql: &str) -> Vec<String> {
        let store = Store::open_unmigrated(self.db()).unwrap();
        let mut stmt = store.connection().prepare(sql).unwrap();
        stmt.query_map([], |r| r.get::<_, Option<String>>(0))
            .unwrap()
            .map(|r| r.unwrap().unwrap_or_else(|| "NULL".to_owned()))
            .collect()
    }

    fn row(&self, slug: &str) -> Vec<String> {
        self.sql(&format!(
            "SELECT kind || '|' || IFNULL(ai_enabled, 'NULL') || '|' || IFNULL(ai_provider, 'NULL') \
             FROM workspaces WHERE slug = '{slug}'"
        ))
    }

    fn audit(&self, field: &str) -> usize {
        self.sql(&format!(
            "SELECT field FROM audit_log WHERE entity_type = 'workspace' AND field = '{field}'"
        ))
        .len()
    }

    /// `(workspace name, reason)` pairs excluded from a `summary --preview` for `provider`.
    fn excluded(&self, provider: Option<&str>) -> Vec<(String, String)> {
        let mut args = vec!["summary", "--daily", "--ai", "--preview"];
        if let Some(p) = provider {
            args.extend(["--provider", p]);
        }
        let (code, v, stderr) = self.json(&args);
        assert_eq!(code, 0, "{v} {stderr}");
        assert_eq!(v["sent"], false);
        v["excluded"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| {
                (
                    e["workspace"].as_str().unwrap().to_owned(),
                    e["reason"].as_str().unwrap().to_owned(),
                )
            })
            .collect()
    }
}

fn pair(name: &str, reason: &str) -> (String, String) {
    (name.to_owned(), reason.to_owned())
}

/// AC1: an `ai_provider` pin written by hand applies to an existing workspace and its child:
/// excluded under another provider, included under the pinned one; removing the key clears it.
#[test]
fn handwritten_ai_provider_pin_applies_and_clears() {
    let sb = Sandbox::new();
    sb.seed();
    assert!(sb.excluded(None).is_empty(), "nothing pinned yet");

    sb.write_config("[workspaces.acme]\nkind = \"personal\"\nai_provider = \"local\"\n");
    let excluded = sb.excluded(None);
    assert!(
        excluded.contains(&pair("Acme", "pinned to local")),
        "{excluded:?}"
    );
    assert!(
        excluded.contains(&pair("Acme Web", "pinned to local")),
        "the child inherits the pin: {excluded:?}"
    );
    assert_eq!(sb.row("acme"), vec!["personal|NULL|local"]);
    assert_eq!(sb.audit("ai_provider"), 1);
    assert!(
        sb.excluded(Some("local")).is_empty(),
        "pinned provider sees it"
    );

    // Unchanged file: no new audit rows on later commands.
    sb.excluded(None);
    assert_eq!(sb.audit("ai_provider"), 1);

    // Key removed: pin cleared.
    sb.write_config("[workspaces.acme]\nkind = \"personal\"\n");
    assert!(sb.excluded(None).is_empty());
    assert_eq!(sb.row("acme"), vec!["personal|NULL|NULL"]);
    assert_eq!(sb.audit("ai_provider"), 2);
}

/// AC2: `ai` and `kind` edited by hand apply on the next command; unchanged values write no
/// audit rows; an invalid kind is a stderr warning and leaves the row as it was.
#[test]
fn handwritten_ai_and_kind_apply_and_invalid_kind_warns() {
    let sb = Sandbox::new();
    sb.seed();

    sb.write_config("[workspaces.acme]\nkind = \"personal\"\nai = false\n");
    let excluded = sb.excluded(None);
    assert!(excluded.contains(&pair("Acme", "AI off")), "{excluded:?}");
    assert!(
        excluded.contains(&pair("Acme Web", "AI off")),
        "{excluded:?}"
    );
    assert_eq!(sb.row("acme"), vec!["personal|0|NULL"]);
    assert_eq!((sb.audit("ai_enabled"), sb.audit("kind")), (1, 0));
    sb.excluded(None);
    assert_eq!(sb.audit("ai_enabled"), 1, "no-op when equal");

    sb.write_config("[workspaces.acme]\nkind = \"personal\"\nai = true\n");
    assert!(sb.excluded(None).is_empty(), "ai = true re-enables");
    assert_eq!(sb.row("acme"), vec!["personal|1|NULL"]);

    // kind = client with no ai key: the explicit `ai = 1` on the row stays.
    sb.write_config("[workspaces.acme]\nkind = \"client\"\n");
    sb.excluded(None);
    assert_eq!(sb.row("acme"), vec!["client|1|NULL"]);
    assert_eq!(sb.audit("kind"), 1);

    sb.write_config("[workspaces.acme]\nkind = \"agency\"\nai = false\n");
    let out = sb.run(&["ls"]);
    assert_eq!(out.status.code(), Some(0));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains(
            "warning: config.toml [workspaces.acme]: unknown kind \"agency\", kept client"
        ),
        "{stderr}"
    );
    assert_eq!(
        sb.row("acme"),
        vec!["client|0|NULL"],
        "valid ai still applies"
    );
    assert_eq!(sb.audit("kind"), 1, "invalid kind not applied");

    // A file that does not parse changes nothing (the command reports the error).
    sb.write_config("[workspaces.acme]\nai = \"yes\"\n");
    assert_ne!(sb.run(&["ls"]).status.code(), Some(0));
    assert_eq!(sb.row("acme"), vec!["client|0|NULL"]);
}

/// AC3: `add --create` builds a new workspace from its hand-written table, or as a top-level
/// `company` workspace with AI off when there is none, and writes the config table.
#[test]
fn add_create_uses_the_table_or_company_with_ai_off() {
    let sb = Sandbox::new();
    assert_eq!(sb.run(&["ls"]).status.code(), Some(0));

    let (code, v, stderr) = sb.json(&["add", "Kickoff @newco", "--create"]);
    assert_eq!(code, 0, "{v} {stderr}");
    assert_eq!(sb.row("newco"), vec!["company|NULL|NULL"]);
    let cfg = muster_core::Config::parse_toml(
        &fs::read_to_string(sb.config_file()).unwrap(),
        "config.toml",
    )
    .unwrap();
    assert_eq!(cfg.workspaces["newco"].kind.as_deref(), Some("company"));
    assert_eq!(cfg.workspaces["newco"].ai, None, "inherits company: AI off");
    assert!(
        sb.excluded(None).contains(&pair("Newco", "AI off")),
        "new workspace is AI off"
    );

    sb.write_config(
        "# Client Q: keep local\n[workspaces.clientq]\nkind = \"client\" # by hand\nai = false\n\
         ai_provider = \"ollama\"\n",
    );
    let (code, v, stderr) = sb.json(&["add", "Brief @clientq", "--create"]);
    assert_eq!(code, 0, "{v} {stderr}");
    assert_eq!(sb.row("clientq"), vec!["client|0|ollama"]);
    let text = fs::read_to_string(sb.config_file()).unwrap();
    assert!(
        text.contains(
            "# Client Q: keep local\n[workspaces.clientq]\nkind = \"client\" # by hand\nai = false\n\
             ai_provider = \"ollama\"\n"
        ),
        "hand-written table kept as written: {text}"
    );

    // A table Muster cannot apply: nothing is created, the file is left alone.
    sb.write_config("[workspaces.odd]\nkind = \"agency\"\n");
    let (code, v, _) = sb.json(&["add", "Thing @odd", "--create"]);
    assert_eq!(code, 1, "{v}");
    assert!(
        v["error"]["message"]
            .as_str()
            .unwrap()
            .contains("[workspaces.odd]"),
        "{v}"
    );
    assert!(sb.row("odd").is_empty());
    assert_eq!(
        fs::read_to_string(sb.config_file()).unwrap(),
        format!("{BASE}\n[workspaces.odd]\nkind = \"agency\"\n")
    );
}

/// A hand-written `ai = false` on workspaces that already resolve to off (a child of an AI-off
/// parent, a top-level company) is stored as an explicit `false`, so turning the parent on or
/// changing the kind later keeps their data out of AI requests.
#[test]
fn explicit_ai_false_that_already_resolves_off_stays_off() {
    let sb = Sandbox::new();
    assert_eq!(sb.run(&["ls"]).status.code(), Some(0));
    {
        let mut store = Store::open(sb.db()).unwrap();
        let now: Timestamp = "2026-12-20T08:00:00Z".parse().unwrap();
        let beta = Workspace::new("Beta", "beta", WorkspaceKind::Company, None, now).unwrap();
        let app = Workspace::new(
            "Beta App",
            "beta-app",
            WorkspaceKind::Product,
            Some(beta.id),
            now,
        )
        .unwrap();
        let solo = Workspace::new("Solo", "solo", WorkspaceKind::Company, None, now).unwrap();
        store
            .batch(AuditActor::User, now, |b| {
                for ws in [&beta, &app, &solo] {
                    WorkspacesRepo::create(b, ws)?;
                    TasksRepo::create(b, NewTask::new(format!("{}-PROBE", ws.slug), ws.id))?;
                }
                Ok(())
            })
            .unwrap();
    }
    let tables = |beta_ai: &str, solo_kind: &str| {
        format!(
            "[workspaces.beta]\nkind = \"company\"\n{beta_ai}\n\
             [workspaces.beta-app]\nkind = \"product\"\nparent = \"beta\"\nai = false\n\n\
             [workspaces.solo]\nkind = \"{solo_kind}\"\nai = false\n"
        )
    };
    sb.write_config(&tables("", "company"));
    sb.excluded(None);
    assert_eq!(sb.row("beta-app"), vec!["product|0|NULL"]);
    assert_eq!(sb.row("solo"), vec!["company|0|NULL"]);
    assert_eq!(sb.row("beta"), vec!["company|NULL|NULL"]);
    assert_eq!(sb.audit("ai_enabled"), 2);
    sb.excluded(None);
    assert_eq!(sb.audit("ai_enabled"), 2, "no-op when equal");

    // Parent turned on and Solo's kind changed to personal (AI on by default), by hand.
    sb.write_config(&tables("ai = true\n", "personal"));
    let excluded = sb.excluded(None);
    assert!(
        !excluded.iter().any(|(w, _)| w == "Beta"),
        "Beta is on now: {excluded:?}"
    );
    assert!(
        excluded.contains(&pair("Beta App", "AI off")),
        "{excluded:?}"
    );
    assert!(excluded.contains(&pair("Solo", "AI off")), "{excluded:?}");
}

/// A hand-written table whose key differs from the slug only in case seeds `add --create`, the
/// same way the privacy keys are matched for existing workspaces, and no second table is added.
#[test]
fn add_create_matches_a_mixed_case_table() {
    let sb = Sandbox::new();
    sb.write_config("[workspaces.MixCase]\nkind = \"personal\"\nai = false\n");
    let (code, v, stderr) = sb.json(&["add", "Note @mixcase", "--create"]);
    assert_eq!(code, 0, "{v} {stderr}");
    assert_eq!(sb.row("mixcase"), vec!["personal|0|NULL"]);
    let text = fs::read_to_string(sb.config_file()).unwrap();
    assert_eq!(text.matches("[workspaces.").count(), 1, "{text}");
}
