//! Hand-written `[workspaces.<slug>]` privacy keys applied to existing workspaces (SPEC §5.3,
//! §10.2).
//!
//! SQLite holds the workspace rows, and Settings mirrors every change into `config.toml`. A
//! user can also edit the table by hand. This module works out, without any I/O, which rows
//! must change so that the file's privacy keys win:
//!
//! - `kind`: applied when it names a valid kind and differs from the row. An unknown kind is
//!   reported and ignored, so the row keeps its kind.
//! - `ai = false` is always stored on the row as an explicit `false`, even when the row already
//!   resolves to off (a top-level company, a child of an AI-off parent). A later parent or kind
//!   change then cannot turn AI on for it, and the Settings mirror writes it back unchanged.
//! - `ai = true` is applied only when the row does not already resolve to on. A row that
//!   inherits (`NULL`) and already resolves to on is left inheriting, so the default
//!   `[workspaces.personal] ai = true` writes nothing. A missing `ai` key leaves the row unchanged.
//! - `ai_provider`: the file is the only source of provider pins. A present, non-empty value is
//!   stored on the row itself, even when the parent has the same pin. A missing key clears the
//!   row's own pin. An empty value is reported and ignored.
//!
//! Values the row already holds explicitly write nothing, so a pass over an unchanged file adds
//! no audit rows.
//!
//! A workspace with no table is never touched. `parent`, `work_hours` and `color` are not
//! applied here; Settings and the create paths own them.
//!
//! A table key matches the slug ignoring ASCII case. TOML allows two keys that differ only in
//! case (`[workspaces.Twin]` and `[workspaces.TWIN]`), so one workspace can have several tables.
//! Then no single table wins: the row gets `ai = false` (fail closed, whatever the tables say),
//! `kind` and `ai_provider` apply only when every table agrees, and a warning asks the user to
//! merge the tables. [`workspace_table_keys`] puts the tables in one fixed order (exact key
//! first, then byte order), and the Settings mirror writes into the first one, so the reconcile
//! and the mirror always pick the same table.

use std::collections::BTreeMap;

use crate::config::WorkspaceConfig;
use crate::workspace::{Workspace, WorkspaceKind};

/// Lowercase config spelling of every workspace kind, in display order.
pub const WORKSPACE_KIND_NAMES: [&str; 4] = ["personal", "company", "product", "client"];

/// Config spelling of `kind` (`"personal"`, `"company"`, `"product"`, `"client"`).
#[must_use]
pub const fn workspace_kind_name(kind: WorkspaceKind) -> &'static str {
    match kind {
        WorkspaceKind::Personal => "personal",
        WorkspaceKind::Company => "company",
        WorkspaceKind::Product => "product",
        WorkspaceKind::Client => "client",
    }
}

/// Parse a config `kind` value (exact lowercase spelling).
#[must_use]
pub fn parse_workspace_kind(name: &str) -> Option<WorkspaceKind> {
    match name {
        "personal" => Some(WorkspaceKind::Personal),
        "company" => Some(WorkspaceKind::Company),
        "product" => Some(WorkspaceKind::Product),
        "client" => Some(WorkspaceKind::Client),
        _ => None,
    }
}

/// What applying the hand-written workspace tables would change.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkspaceConfigPlan {
    /// Rows to write, each with its new `kind` / `ai_enabled` / `ai_provider`. Parents come
    /// before their children.
    pub updates: Vec<Workspace>,
    /// Table values that were not applied, as user-facing messages.
    pub warnings: Vec<String>,
}

/// The `[workspaces.*]` table keys among `keys` that belong to `slug` (equal ignoring ASCII
/// case), canonical first: the exact key when present, then the rest in byte order. More than one
/// key means the workspace has duplicate tables (see the module docs). The Settings mirror writes
/// into the first key, the one the reconcile reads first.
#[must_use]
pub fn workspace_table_keys<'a>(
    keys: impl IntoIterator<Item = &'a str>,
    slug: &str,
) -> Vec<&'a str> {
    let mut found: Vec<&str> = keys
        .into_iter()
        .filter(|k| k.eq_ignore_ascii_case(slug))
        .collect();
    found.sort_unstable_by(|a, b| (*a != slug).cmp(&(*b != slug)).then_with(|| a.cmp(b)));
    found.dedup();
    found
}

/// The table that applies to `slug`, the warning when it has duplicate tables, and whether its
/// `ai_provider` is known. Duplicate tables (keys differing only in case) are merged fail closed:
/// `ai = false`, `kind` only when all tables agree, and `ai_provider` known only when all tables
/// agree (otherwise the row keeps its pin).
fn table_for(
    tables: &BTreeMap<String, WorkspaceConfig>,
    slug: &str,
) -> Option<(WorkspaceConfig, Option<String>, bool)> {
    let keys = workspace_table_keys(tables.keys().map(String::as_str), slug);
    let found: Vec<&WorkspaceConfig> = keys.iter().filter_map(|k| tables.get(*k)).collect();
    match found.as_slice() {
        [] => None,
        [one] => Some(((*one).clone(), None, true)),
        [first, rest @ ..] => {
            let same =
                |f: fn(&WorkspaceConfig) -> &Option<String>| rest.iter().all(|t| f(t) == f(first));
            let provider_agrees = same(|t| &t.ai_provider);
            let merged = WorkspaceConfig {
                kind: if same(|t| &t.kind) {
                    first.kind.clone()
                } else {
                    None
                },
                ai: Some(false),
                ai_provider: first.ai_provider.clone(),
                ..WorkspaceConfig::default()
            };
            // Short enough for a TUI toast: the effect comes before the list of tables.
            let warning = format!(
                "config.toml has {} tables for workspace {slug}, AI kept off: merge [workspaces.{}]",
                keys.len(),
                keys.join("], [workspaces."),
            );
            Some((merged, Some(warning), provider_agrees))
        }
    }
}

/// Work out which workspace rows must change so that the privacy keys of their hand-written
/// `[workspaces.<slug>]` tables apply (see the module docs for the rules).
#[must_use]
pub fn plan_workspace_config(
    tables: &BTreeMap<String, WorkspaceConfig>,
    current: &[Workspace],
) -> WorkspaceConfigPlan {
    let mut plan = WorkspaceConfigPlan::default();
    // The list as it will be after the updates so far: a child's effective values are judged
    // against its parent's new values.
    let mut after: Vec<Workspace> = current.to_vec();
    let order = current
        .iter()
        .filter(|w| w.parent_id.is_none())
        .chain(current.iter().filter(|w| w.parent_id.is_some()));
    for ws in order {
        let Some((table, duplicates, provider_known)) = table_for(tables, &ws.slug) else {
            continue;
        };
        if let Some(warning) = duplicates {
            plan.warnings.push(warning);
        }
        let mut next = ws.clone();
        if let Some(raw) = table.kind.as_deref() {
            match parse_workspace_kind(raw.trim()) {
                Some(kind) => next.kind = kind,
                // Short enough for a TUI toast: the kept value comes before the valid kinds.
                None => plan.warnings.push(format!(
                    "config.toml [workspaces.{}]: unknown kind \"{raw}\", kept {} (use {})",
                    ws.slug,
                    workspace_kind_name(ws.kind),
                    WORKSPACE_KIND_NAMES.join(", "),
                )),
            }
        }
        let parent = next
            .parent_id
            .and_then(|p| after.iter().find(|w| w.id == p))
            .cloned();
        match table.ai_provider.as_deref().map(str::trim) {
            // Duplicate tables that disagree on the pin: keep the row's pin.
            _ if !provider_known => {}
            None => next.ai_provider = None,
            Some("") => plan.warnings.push(format!(
                "config.toml [workspaces.{}]: empty ai_provider, kept the current pin (remove \
                 the key or name a provider)",
                ws.slug
            )),
            // Always stored on the row itself, even when the parent has the same pin, so a
            // later change to the parent cannot unpin this workspace.
            Some(pin) => next.ai_provider = Some(pin.to_owned()),
        }
        match table.ai {
            None => {}
            // Restrictive: always explicit on the row, even when it already resolves to off, so
            // a later parent or kind change (or a Settings mirror of the row) keeps it off.
            Some(false) => next.ai_enabled = Some(false),
            // Permissive: only written when the row does not already resolve to on, so the
            // default `[workspaces.personal] ai = true` keeps inheriting and writes nothing.
            Some(true) if !next.resolve_settings(parent.as_ref()).ai_enabled => {
                next.ai_enabled = Some(true);
            }
            Some(true) => {}
        }
        if next != *ws {
            if let Some(slot) = after.iter_mut().find(|w| w.id == next.id) {
                *slot = next.clone();
            }
            plan.updates.push(next);
        }
    }
    plan
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::Timestamp;

    fn ws(slug: &str, kind: WorkspaceKind) -> Workspace {
        Workspace::new(slug, slug, kind, None, Timestamp::UNIX_EPOCH).unwrap()
    }

    fn tables(text: &str) -> BTreeMap<String, WorkspaceConfig> {
        crate::Config::parse_toml(text, "config.toml")
            .unwrap()
            .workspaces
    }

    #[test]
    fn kind_names_round_trip() {
        for name in WORKSPACE_KIND_NAMES {
            let kind = parse_workspace_kind(name).unwrap();
            assert_eq!(workspace_kind_name(kind), name);
        }
        assert_eq!(parse_workspace_kind("agency"), None);
        assert_eq!(parse_workspace_kind("Company"), None);
    }

    #[test]
    fn matching_values_and_missing_tables_plan_nothing() {
        let personal = ws("personal", WorkspaceKind::Personal);
        let mut acme = ws("acme", WorkspaceKind::Company);
        acme.ai_enabled = Some(false);
        let other = ws("other", WorkspaceKind::Client);
        let t = tables(
            "[workspaces.personal]\nkind = \"personal\"\nai = true\n\n\
             [workspaces.acme]\nkind = \"company\"\nai = false\n",
        );
        let plan = plan_workspace_config(&t, &[personal, acme, other]);
        assert_eq!(plan, WorkspaceConfigPlan::default());
    }

    #[test]
    fn ai_and_kind_edits_apply_and_inherit_stays_when_equal() {
        let personal = ws("personal", WorkspaceKind::Personal);
        let acme = ws("acme", WorkspaceKind::Company);
        let t =
            tables("[workspaces.personal]\nai = false\n\n[workspaces.acme]\nkind = \"product\"\n");
        let plan = plan_workspace_config(&t, &[personal.clone(), acme.clone()]);
        assert_eq!(plan.updates.len(), 2);
        assert_eq!(plan.updates[0].id, personal.id);
        assert_eq!(plan.updates[0].ai_enabled, Some(false));
        assert_eq!(plan.updates[1].kind, WorkspaceKind::Product);
        assert_eq!(
            plan.updates[1].ai_enabled, None,
            "no ai key: still inherits"
        );

        // `ai = true` with a kind that turns AI off by default is written explicitly.
        let t = tables("[workspaces.acme]\nkind = \"client\"\nai = true\n");
        let plan = plan_workspace_config(&t, std::slice::from_ref(&acme));
        assert_eq!(plan.updates[0].kind, WorkspaceKind::Client);
        assert_eq!(plan.updates[0].ai_enabled, Some(true));
    }

    #[test]
    fn provider_pin_is_set_changed_and_cleared_by_the_file() {
        let acme = ws("acme", WorkspaceKind::Company);
        let t = tables("[workspaces.acme]\nai_provider = \"ollama\"\n");
        let plan = plan_workspace_config(&t, std::slice::from_ref(&acme));
        assert_eq!(plan.updates[0].ai_provider.as_deref(), Some("ollama"));

        let mut pinned = acme.clone();
        pinned.ai_provider = Some("ollama".into());
        assert!(
            plan_workspace_config(&t, std::slice::from_ref(&pinned))
                .updates
                .is_empty()
        );

        let t = tables("[workspaces.acme]\nkind = \"company\"\n");
        let plan = plan_workspace_config(&t, std::slice::from_ref(&pinned));
        assert_eq!(
            plan.updates[0].ai_provider, None,
            "key removed: pin cleared"
        );

        // No table at all: the row is left alone.
        assert!(
            plan_workspace_config(&BTreeMap::new(), std::slice::from_ref(&pinned))
                .updates
                .is_empty()
        );
    }

    #[test]
    fn invalid_values_warn_and_change_nothing() {
        let mut acme = ws("acme", WorkspaceKind::Company);
        acme.ai_provider = Some("ollama".into());
        let t = tables("[workspaces.acme]\nkind = \"agency\"\nai_provider = \"  \"\n");
        let plan = plan_workspace_config(&t, &[acme]);
        assert!(plan.updates.is_empty(), "{plan:?}");
        assert_eq!(plan.warnings.len(), 2);
        assert_eq!(
            plan.warnings[0],
            "config.toml [workspaces.acme]: unknown kind \"agency\", kept company (use personal, \
             company, product, client)"
        );
        assert!(plan.warnings[1].contains("empty ai_provider, kept the current pin"));
        // The kept value comes early, so a toast cut at 120 columns (inner width 114) still
        // shows it; the list of valid kinds goes last.
        assert!(plan.warnings[0].find("kept company").unwrap() < 70);
    }

    #[test]
    fn children_inherit_and_are_judged_against_the_updated_parent() {
        let mut acme = ws("acme", WorkspaceKind::Company);
        acme.ai_enabled = Some(true);
        let mut child = ws("acme-web", WorkspaceKind::Product);
        child.parent_id = Some(acme.id);
        // Parent turned off and pinned; child table repeats the pin and says nothing about ai.
        let t = tables(
            "[workspaces.acme-web]\nparent = \"acme\"\nai_provider = \"ollama\"\n\n\
             [workspaces.acme]\nai = false\nai_provider = \"ollama\"\n",
        );
        let plan = plan_workspace_config(&t, &[child.clone(), acme.clone()]);
        assert_eq!(plan.updates.len(), 2, "{plan:?}");
        assert_eq!(plan.updates[0].id, acme.id, "parents first");
        assert_eq!(plan.updates[0].ai_enabled, Some(false));
        assert_eq!(plan.updates[1].id, child.id);
        assert_eq!(
            (
                plan.updates[1].ai_enabled,
                plan.updates[1].ai_provider.as_deref()
            ),
            (None, Some("ollama")),
            "no ai key: still inherits; the child's own pin is stored"
        );
        let after = [plan.updates[0].clone(), plan.updates[1].clone()];
        let resolved = after[1].resolve_settings(Some(&after[0]));
        assert!(!resolved.ai_enabled);
        assert_eq!(resolved.ai_provider.as_deref(), Some("ollama"));

        // A child table that turns AI back on for itself is written explicitly.
        let t = tables("[workspaces.acme]\nai = false\n\n[workspaces.acme-web]\nai = true\n");
        let plan = plan_workspace_config(&t, &[acme.clone(), child.clone()]);
        assert_eq!(plan.updates.len(), 2);
        assert_eq!(plan.updates[1].id, child.id);
        assert_eq!(plan.updates[1].ai_enabled, Some(true));
    }

    /// A hand-written `ai = false` is stored on the row even when the row already resolves to
    /// off (a top-level company, a child of an AI-off parent), so a later parent or kind change
    /// cannot turn AI on for it. A second pass writes nothing.
    #[test]
    fn explicit_ai_false_is_stored_even_when_it_already_resolves_off() {
        let beta = ws("beta", WorkspaceKind::Company);
        let mut app = ws("beta-app", WorkspaceKind::Product);
        app.parent_id = Some(beta.id);
        let solo = ws("solo", WorkspaceKind::Company);
        let t = tables(
            "[workspaces.beta]\nkind = \"company\"\n\n\
             [workspaces.beta-app]\nparent = \"beta\"\nai = false\n\n\
             [workspaces.solo]\nai = false\n",
        );
        let current = [beta.clone(), app.clone(), solo.clone()];
        let plan = plan_workspace_config(&t, &current);
        let by_slug = |slug: &str| plan.updates.iter().find(|w| w.slug == slug).cloned();
        assert_eq!(by_slug("beta-app").unwrap().ai_enabled, Some(false));
        assert_eq!(by_slug("solo").unwrap().ai_enabled, Some(false));
        assert!(by_slug("beta").is_none(), "no ai key on beta: untouched");

        // Applied rows: the next pass is a no-op (no audit spam).
        let applied: Vec<Workspace> = current
            .iter()
            .map(|w| by_slug(&w.slug).unwrap_or_else(|| w.clone()))
            .collect();
        assert!(plan_workspace_config(&t, &applied).updates.is_empty());

        // The parent turned on (file or Settings): the child stays off.
        let mut beta_on = beta.clone();
        beta_on.ai_enabled = Some(true);
        let child = by_slug("beta-app").unwrap();
        assert!(!child.resolve_settings(Some(&beta_on)).ai_enabled);
        // A kind change on the top-level row keeps it off too.
        let mut solo_personal = by_slug("solo").unwrap();
        solo_personal.kind = WorkspaceKind::Personal;
        assert!(!solo_personal.resolve_settings(None).ai_enabled);
    }

    /// A hand-written `ai_provider` is stored on the child even when its parent has the same pin,
    /// so removing the parent's pin later does not unpin the child.
    #[test]
    fn explicit_child_pin_is_stored_even_when_the_parent_has_the_same() {
        let mut acme = ws("acme", WorkspaceKind::Company);
        acme.ai_provider = Some("ollama".into());
        let mut web = ws("web", WorkspaceKind::Product);
        web.parent_id = Some(acme.id);
        let t = tables(
            "[workspaces.acme]\nai_provider = \"ollama\"\n\n\
             [workspaces.web]\nparent = \"acme\"\nai_provider = \"ollama\"\n",
        );
        let plan = plan_workspace_config(&t, &[acme.clone(), web.clone()]);
        assert_eq!(plan.updates.len(), 1, "{plan:?}");
        assert_eq!(plan.updates[0].id, web.id);
        assert_eq!(plan.updates[0].ai_provider.as_deref(), Some("ollama"));
        let applied = [acme.clone(), plan.updates[0].clone()];
        assert!(plan_workspace_config(&t, &applied).updates.is_empty());
    }

    /// `ai = true` keeps the effective comparison: the default `[workspaces.personal] ai = true`
    /// on a fresh install writes nothing, and a child under an AI-on parent keeps inheriting.
    #[test]
    fn ai_true_that_already_resolves_on_keeps_inheriting() {
        let personal = ws("personal", WorkspaceKind::Personal);
        let mut side = ws("side", WorkspaceKind::Product);
        side.parent_id = Some(personal.id);
        let t = tables(
            "[workspaces.personal]\nkind = \"personal\"\nai = true\n\n\
             [workspaces.side]\nparent = \"personal\"\nai = true\n",
        );
        assert!(
            plan_workspace_config(&t, &[personal, side])
                .updates
                .is_empty()
        );
    }

    #[test]
    fn table_keys_match_slugs_case_insensitively() {
        let acme = ws("acme", WorkspaceKind::Company);
        let t = tables("[workspaces.ACME]\nai_provider = \"ollama\"\n");
        let plan = plan_workspace_config(&t, &[acme]);
        assert_eq!(plan.updates[0].ai_provider.as_deref(), Some("ollama"));
    }

    #[test]
    fn table_keys_put_the_exact_key_first_then_byte_order() {
        let keys = ["Twin", "other", "TWIN", "twin", "tWin"];
        assert_eq!(
            workspace_table_keys(keys, "twin"),
            vec!["twin", "TWIN", "Twin", "tWin"]
        );
        assert_eq!(workspace_table_keys(keys, "TWIN")[0], "TWIN");
        assert_eq!(
            workspace_table_keys(["Twin", "TWIN"], "twin"),
            vec!["TWIN", "Twin"]
        );
        assert!(workspace_table_keys(keys, "solo").is_empty());
    }

    /// R2-1: tables that differ only in case never widen AI, whatever their order.
    #[test]
    fn duplicate_tables_keep_ai_off_and_warn() {
        let twin = ws("twin", WorkspaceKind::Personal);
        for text in [
            "[workspaces.Twin]\nai = false\n\n[workspaces.TWIN]\nai = true\n",
            "[workspaces.TWIN]\nai = true\n\n[workspaces.Twin]\nai = false\n",
            "[workspaces.twin]\nai = true\n\n[workspaces.TWIN]\nai = true\n",
        ] {
            let plan = plan_workspace_config(&tables(text), std::slice::from_ref(&twin));
            assert_eq!(plan.updates.len(), 1, "{text}");
            assert_eq!(plan.updates[0].ai_enabled, Some(false), "{text}");
            assert_eq!(plan.warnings.len(), 1, "{text}");
            let w = &plan.warnings[0];
            assert!(
                w.starts_with("config.toml has 2 tables for workspace twin, AI kept off"),
                "{w}"
            );
            assert!(w.contains("[workspaces.TWIN]"), "{w}");
        }
        // Already off: nothing to write, still warned.
        let mut off = twin.clone();
        off.ai_enabled = Some(false);
        let t = tables("[workspaces.Twin]\nai = false\n\n[workspaces.TWIN]\nai = true\n");
        let plan = plan_workspace_config(&t, std::slice::from_ref(&off));
        assert!(plan.updates.is_empty());
        assert_eq!(plan.warnings.len(), 1);
    }

    #[test]
    fn duplicate_tables_apply_kind_and_pin_only_when_they_agree() {
        let mut twin = ws("twin", WorkspaceKind::Personal);
        twin.ai_provider = Some("ollama".into());
        let t = tables(
            "[workspaces.Twin]\nkind = \"client\"\nai_provider = \"openai\"\n\n\
             [workspaces.TWIN]\nkind = \"product\"\n",
        );
        let plan = plan_workspace_config(&t, std::slice::from_ref(&twin));
        let row = &plan.updates[0];
        assert_eq!(row.kind, WorkspaceKind::Personal, "kinds disagree: kept");
        assert_eq!(
            row.ai_provider.as_deref(),
            Some("ollama"),
            "pins disagree: kept"
        );
        assert_eq!(row.ai_enabled, Some(false));

        let t = tables(
            "[workspaces.Twin]\nkind = \"client\"\nai_provider = \"openai\"\n\n\
             [workspaces.TWIN]\nkind = \"client\"\nai_provider = \"openai\"\n",
        );
        let row = &plan_workspace_config(&t, std::slice::from_ref(&twin)).updates[0];
        assert_eq!(row.kind, WorkspaceKind::Client);
        assert_eq!(row.ai_provider.as_deref(), Some("openai"));
        assert_eq!(row.ai_enabled, Some(false));
    }
}
