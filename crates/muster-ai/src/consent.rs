//! One-time consent triggers (SPEC §10.2): the dialog appears on the first AI invocation,
//! whenever a workspace is newly eligible (flipped `ai = false → true`, or a new `ai = true`
//! workspace), and whenever a call goes to an external provider not used before.

use muster_core::WorkspaceId;
use muster_store::AiConsent;

use crate::preset::ProviderSpec;
use crate::privacy::Scope;

/// Why the consent dialog is shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConsentReason {
    /// No AI call was ever made.
    FirstUse,
    /// An external provider not used before.
    NewProvider(String),
    /// Workspaces that became eligible since the last consent (names).
    WorkspacesEnabled(Vec<String>),
}

impl ConsentReason {
    /// Headline for the dialog.
    #[must_use]
    pub fn headline(&self) -> String {
        match self {
            Self::FirstUse => "First AI request".to_owned(),
            Self::NewProvider(p) => format!("First request to {p}"),
            Self::WorkspacesEnabled(names) => {
                format!("AI newly enabled for {}", names.join(", "))
            }
        }
    }
}

/// Whether `scope` on `provider` needs consent, given stored grants.
#[must_use]
pub fn needs_consent(
    grants: &[AiConsent],
    provider: &ProviderSpec,
    scope: &Scope,
) -> Option<ConsentReason> {
    if grants.is_empty() {
        return Some(ConsentReason::FirstUse);
    }
    let Some(grant) = grants.iter().find(|g| g.provider == provider.id) else {
        return if provider.is_external() {
            Some(ConsentReason::NewProvider(provider.display_name.clone()))
        } else {
            // A new loopback provider keeps data on this machine.
            newly_enabled(&all_ids(grants), scope)
        };
    };
    newly_enabled(&grant.workspace_ids, scope)
}

fn all_ids(grants: &[AiConsent]) -> Vec<WorkspaceId> {
    grants
        .iter()
        .flat_map(|g| g.workspace_ids.iter().copied())
        .collect()
}

fn newly_enabled(known: &[WorkspaceId], scope: &Scope) -> Option<ConsentReason> {
    let names: Vec<String> = scope
        .included
        .iter()
        .filter(|e| !known.contains(&e.id))
        .map(|e| e.name.clone())
        .collect();
    (!names.is_empty()).then_some(ConsentReason::WorkspacesEnabled(names))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::preset::builtin;
    use crate::privacy::ScopeEntry;
    use jiff::Timestamp;

    fn scope(ids: &[(WorkspaceId, &str)]) -> Scope {
        Scope {
            provider_id: "anthropic".into(),
            provider_name: "Anthropic".into(),
            context_label: "All".into(),
            included: ids
                .iter()
                .map(|(id, n)| ScopeEntry {
                    id: *id,
                    name: (*n).into(),
                })
                .collect(),
            excluded: Vec::new(),
        }
    }

    #[test]
    fn triggers() {
        let (p, w) = (WorkspaceId::new(), WorkspaceId::new());
        let anthropic = builtin("anthropic").unwrap();
        let openai = builtin("openai").unwrap();
        let ollama = builtin("ollama").unwrap();
        let s = scope(&[(p, "Personal")]);
        assert_eq!(
            needs_consent(&[], &anthropic, &s),
            Some(ConsentReason::FirstUse)
        );
        let grants = [AiConsent {
            provider: "anthropic".into(),
            workspace_ids: vec![p],
            granted_at: Timestamp::UNIX_EPOCH,
        }];
        assert_eq!(needs_consent(&grants, &anthropic, &s), None);
        assert_eq!(
            needs_consent(&grants, &openai, &s),
            Some(ConsentReason::NewProvider("OpenAI".into()))
        );
        // Local providers do not re-prompt for the provider itself.
        assert_eq!(needs_consent(&grants, &ollama, &s), None);
        let s2 = scope(&[(p, "Personal"), (w, "Side")]);
        assert_eq!(
            needs_consent(&grants, &anthropic, &s2),
            Some(ConsentReason::WorkspacesEnabled(vec!["Side".into()]))
        );
        assert_eq!(
            needs_consent(&grants, &ollama, &s2),
            Some(ConsentReason::WorkspacesEnabled(vec!["Side".into()]))
        );
    }
}
