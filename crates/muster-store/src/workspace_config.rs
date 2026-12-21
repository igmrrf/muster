//! Apply hand-written `config.toml` `[workspaces.<slug>]` privacy keys (`kind`, `ai`,
//! `ai_provider`) to existing workspace rows (SPEC §5.3, §10.2).
//!
//! The rules live in [`muster_core::plan_workspace_config`]. Each changed row is written through
//! [`WorkspacesRepo::update`] as a user change, so it gets audit rows, revokes AI consent when AI
//! turns off, and drops cached AI summaries whose effective `ai` / `ai_provider` changed. When
//! the file and the database already agree nothing is written: no transaction, no audit rows.

use std::collections::BTreeMap;

use jiff::Timestamp;
use muster_core::config::WorkspaceConfig;
use muster_core::{AuditActor, plan_workspace_config};

use crate::Store;
use crate::error::StoreError;
use crate::repo::workspaces::WorkspacesRepo;

/// What [`apply_workspace_config`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkspaceConfigReport {
    /// Slugs of the rows that were written.
    pub updated: Vec<String>,
    /// Table values that were not applied (invalid values, rows that could not be written).
    pub warnings: Vec<String>,
}

/// Bring every workspace row that has a `[workspaces.<slug>]` table in line with the table's
/// privacy keys. Each row is written in its own audited batch (actor `user`); a row that fails
/// to write is reported as a warning and the rest still apply.
///
/// # Errors
/// Only when the workspace list cannot be read.
pub fn apply_workspace_config(
    store: &mut Store,
    tables: &BTreeMap<String, WorkspaceConfig>,
    now: Timestamp,
) -> Result<WorkspaceConfigReport, StoreError> {
    if tables.is_empty() {
        return Ok(WorkspaceConfigReport::default());
    }
    let current = WorkspacesRepo::list(store.connection())?;
    let plan = plan_workspace_config(tables, &current);
    let mut report = WorkspaceConfigReport {
        updated: Vec::new(),
        warnings: plan.warnings,
    };
    for planned in plan.updates {
        let written = store.batch(AuditActor::User, now, |batch| {
            // Re-read the row inside the write transaction and take only the privacy keys from
            // the plan, so a rename made by another process in the meantime is kept.
            let Some(mut row) = WorkspacesRepo::get(batch.tx(), planned.id)? else {
                return Ok(false);
            };
            let before = row.clone();
            row.kind = planned.kind;
            row.ai_enabled = planned.ai_enabled;
            row.ai_provider.clone_from(&planned.ai_provider);
            if row == before {
                return Ok(false);
            }
            WorkspacesRepo::update(batch, &row)?;
            Ok(true)
        });
        match written {
            Ok((true, _)) => report.updated.push(planned.slug),
            Ok((false, _)) => {}
            Err(e) => report.warnings.push(format!(
                "config.toml [workspaces.{}] could not be applied: {e}",
                planned.slug
            )),
        }
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repo::ai_summaries::{AiSummariesRepo, AiSummaryRow};
    use muster_core::{Config, Workspace, WorkspaceKind};

    fn now() -> Timestamp {
        "2026-12-20T09:00:00Z".parse().unwrap()
    }

    fn tables(text: &str) -> BTreeMap<String, WorkspaceConfig> {
        Config::parse_toml(text, "config.toml").unwrap().workspaces
    }

    fn audit_rows(store: &Store, field: &str) -> i64 {
        store
            .connection()
            .query_row(
                "SELECT COUNT(*) FROM audit_log WHERE entity_type = 'workspace' AND field = ?1",
                [field],
                |r| r.get(0),
            )
            .unwrap()
    }

    fn setup() -> (Store, Workspace, Workspace) {
        let mut store = Store::open_in_memory().unwrap();
        let acme = Workspace::new("Acme", "acme", WorkspaceKind::Personal, None, now()).unwrap();
        let mut web = Workspace::new("Web", "web", WorkspaceKind::Product, None, now()).unwrap();
        web.parent_id = Some(acme.id);
        store
            .batch(AuditActor::User, now(), |b| {
                WorkspacesRepo::create(b, &acme)?;
                WorkspacesRepo::create(b, &web)?;
                Ok(())
            })
            .unwrap();
        (store, acme, web)
    }

    #[test]
    fn edits_apply_with_audit_and_equal_values_write_nothing() {
        let (mut store, acme, web) = setup();
        let t =
            tables("[workspaces.acme]\nkind = \"company\"\nai = false\nai_provider = \"ollama\"\n");
        let report = apply_workspace_config(&mut store, &t, now()).unwrap();
        assert_eq!(report.updated, vec!["acme"]);
        assert!(report.warnings.is_empty());
        let row = WorkspacesRepo::get(store.connection(), acme.id)
            .unwrap()
            .unwrap();
        assert_eq!(row.kind, WorkspaceKind::Company);
        // `ai = false` is stored explicitly even though `company` resolves to off already, so a
        // later kind change cannot turn AI on.
        assert_eq!(row.ai_enabled, Some(false));
        assert!(!row.resolve_settings(None).ai_enabled);
        assert_eq!(row.ai_provider.as_deref(), Some("ollama"));
        for field in ["kind", "ai_provider", "ai_enabled"] {
            assert_eq!(audit_rows(&store, field), 1, "{field}");
        }
        let actor: String = store
            .connection()
            .query_row(
                "SELECT actor FROM audit_log WHERE field = 'ai_provider'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(actor, "user");

        // The child inherits the parent's new values.
        let all = WorkspacesRepo::list(store.connection()).unwrap();
        let child = all.iter().find(|w| w.id == web.id).unwrap();
        let s = child.resolve_settings_in(&all).unwrap();
        assert!(!s.ai_enabled);
        assert_eq!(s.ai_provider.as_deref(), Some("ollama"));

        // Second run: nothing to do, no new audit rows.
        let audit_before: i64 = store
            .connection()
            .query_row("SELECT COUNT(*) FROM audit_log", [], |r| r.get(0))
            .unwrap();
        let report = apply_workspace_config(&mut store, &t, now()).unwrap();
        assert!(report.updated.is_empty());
        let audit_after: i64 = store
            .connection()
            .query_row("SELECT COUNT(*) FROM audit_log", [], |r| r.get(0))
            .unwrap();
        assert_eq!(audit_before, audit_after);

        // Removing the ai_provider key clears the pin.
        let t = tables("[workspaces.acme]\nkind = \"company\"\nai = false\n");
        let report = apply_workspace_config(&mut store, &t, now()).unwrap();
        assert_eq!(report.updated, vec!["acme"]);
        let row = WorkspacesRepo::get(store.connection(), acme.id)
            .unwrap()
            .unwrap();
        assert_eq!(row.ai_provider, None);
    }

    #[test]
    fn invalid_kind_warns_and_leaves_the_row() {
        let (mut store, acme, _) = setup();
        let t = tables("[workspaces.acme]\nkind = \"agency\"\n");
        let report = apply_workspace_config(&mut store, &t, now()).unwrap();
        assert!(report.updated.is_empty());
        assert_eq!(report.warnings.len(), 1);
        let row = WorkspacesRepo::get(store.connection(), acme.id)
            .unwrap()
            .unwrap();
        assert_eq!(row.kind, WorkspaceKind::Personal);
        assert_eq!(audit_rows(&store, "kind"), 0);
    }

    #[test]
    fn ai_flip_drops_cached_summaries_that_included_the_workspace() {
        let (mut store, acme, web) = setup();
        AiSummariesRepo::put(
            store.connection(),
            &AiSummaryRow {
                kind: "brief".into(),
                period: "2026-12-20".into(),
                workspace_ids: vec![acme.id, web.id],
                body: "cached".into(),
                provider: "fixture".into(),
                model: "m".into(),
                created_at: now(),
            },
        )
        .unwrap();
        let count = |s: &Store| AiSummariesRepo::count(s.connection()).unwrap();
        assert_eq!(count(&store), 1);
        // Same effective value (personal defaults to on): cache kept, nothing written.
        let t = tables("[workspaces.acme]\nai = true\n");
        assert!(
            apply_workspace_config(&mut store, &t, now())
                .unwrap()
                .updated
                .is_empty()
        );
        assert_eq!(count(&store), 1);
        let t = tables("[workspaces.acme]\nai = false\n");
        apply_workspace_config(&mut store, &t, now()).unwrap();
        assert_eq!(count(&store), 0, "ai flip drops the cached summary");
    }

    /// R2-1: tables for one workspace that differ only in case never widen AI: the row is
    /// stored with `ai = false` and the duplicate is reported.
    #[test]
    fn case_variant_duplicate_tables_store_ai_off_with_a_warning() {
        let (mut store, acme, _) = setup();
        let t = tables("[workspaces.Acme]\nai = false\n\n[workspaces.ACME]\nai = true\n");
        let report = apply_workspace_config(&mut store, &t, now()).unwrap();
        assert_eq!(report.updated, vec!["acme"]);
        assert_eq!(report.warnings.len(), 1, "{report:?}");
        assert!(report.warnings[0].contains("AI kept off"), "{report:?}");
        let row = WorkspacesRepo::get(store.connection(), acme.id)
            .unwrap()
            .unwrap();
        assert_eq!(row.ai_enabled, Some(false));
        assert_eq!(audit_rows(&store, "ai_enabled"), 1);
        // Stable: a second pass writes nothing and warns again.
        let report = apply_workspace_config(&mut store, &t, now()).unwrap();
        assert!(report.updated.is_empty());
        assert_eq!(report.warnings.len(), 1);
        assert_eq!(audit_rows(&store, "ai_enabled"), 1);
    }
}
