//! AI usage accounting (`ai_usage`) and one-time consent records (`ai_consent`; migration 0013,
//! ticket 22, SPEC §10.2). Rows hold token counts and provider / model / feature names only —
//! never prompts, payloads or keys.

use jiff::Timestamp;
use muster_core::WorkspaceId;
use rusqlite::{Connection, params};
use ulid::Ulid;

use crate::error::StoreError;
use crate::repo::{ts_from_sql, ts_to_sql};

/// One request to record.
#[derive(Debug, Clone, PartialEq)]
pub struct NewAiUsage {
    pub provider: String,
    pub model: String,
    pub feature: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    /// `false` for local providers (`count_toward_budget = false`).
    pub counts_toward_budget: bool,
    /// Informational USD estimate: `Some(0.0)` for local providers, `None` (SQL NULL) when the
    /// model has no price.
    pub cost_usd: Option<f64>,
}

/// Per provider / model totals over a period.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AiUsageTotals {
    pub provider: String,
    pub model: String,
    pub requests: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    /// Whether these rows count toward the cloud budget.
    pub counts_toward_budget: bool,
}

/// A stored consent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiConsent {
    pub provider: String,
    pub workspace_ids: Vec<WorkspaceId>,
    pub granted_at: Timestamp,
}

/// Repository for `ai_usage` and `ai_consent`.
pub struct AiRepo;

fn to_i64(v: u64) -> i64 {
    i64::try_from(v).unwrap_or(i64::MAX)
}

fn to_u64(v: i64) -> u64 {
    u64::try_from(v).unwrap_or(0)
}

impl AiRepo {
    /// Append one usage row.
    pub fn record_usage(
        conn: &Connection,
        row: &NewAiUsage,
        now: Timestamp,
    ) -> Result<(), StoreError> {
        conn.execute(
            "INSERT INTO ai_usage (id, provider, model, feature, input_tokens, output_tokens,
                 cache_read_tokens, counts_toward_budget, cost_usd, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10);",
            params![
                Ulid::generate().to_string(),
                row.provider,
                row.model,
                row.feature,
                to_i64(row.input_tokens),
                to_i64(row.output_tokens),
                to_i64(row.cache_read_tokens),
                i64::from(row.counts_toward_budget),
                row.cost_usd.filter(|v| v.is_finite()).map(|v| v.max(0.0)),
                ts_to_sql(now),
            ],
        )?;
        Ok(())
    }

    /// Totals per (provider, model, counted) since `since` (inclusive).
    pub fn totals_since(
        conn: &Connection,
        since: Timestamp,
    ) -> Result<Vec<AiUsageTotals>, StoreError> {
        let mut stmt = conn.prepare(
            "SELECT provider, model, COUNT(*), SUM(input_tokens), SUM(output_tokens),
                    SUM(cache_read_tokens), counts_toward_budget
             FROM ai_usage WHERE created_at >= ?1
             GROUP BY provider, model, counts_toward_budget
             ORDER BY provider, model;",
        )?;
        let rows = stmt.query_map(params![ts_to_sql(since)], |r| {
            Ok(AiUsageTotals {
                provider: r.get(0)?,
                model: r.get(1)?,
                requests: to_u64(r.get(2)?),
                input_tokens: to_u64(r.get(3)?),
                output_tokens: to_u64(r.get(4)?),
                cache_read_tokens: to_u64(r.get(5)?),
                counts_toward_budget: r.get::<_, i64>(6)? != 0,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// All consent records.
    pub fn consents(conn: &Connection) -> Result<Vec<AiConsent>, StoreError> {
        let mut stmt = conn.prepare(
            "SELECT provider, workspace_ids_json, granted_at FROM ai_consent ORDER BY provider;",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (provider, ids, at) = row?;
            let workspace_ids: Vec<WorkspaceId> =
                serde_json::from_str(&ids).map_err(|e| StoreError::InvalidData {
                    context: "ai_consent.workspace_ids_json",
                    reason: e.to_string(),
                })?;
            out.push(AiConsent {
                provider,
                workspace_ids,
                granted_at: ts_from_sql(&at, "ai_consent.granted_at")?,
            });
        }
        Ok(out)
    }

    /// Remove `workspace_ids` from every provider's grant (P-90: a workspace whose effective
    /// `ai` turned off must be consented again when it is turned back on, SPEC §10.2).
    /// Returns the number of grants changed.
    pub fn revoke_consent_workspaces(
        conn: &Connection,
        workspace_ids: &[WorkspaceId],
    ) -> Result<usize, StoreError> {
        let mut changed = 0;
        for mut grant in Self::consents(conn)? {
            let before = grant.workspace_ids.len();
            grant.workspace_ids.retain(|id| !workspace_ids.contains(id));
            if grant.workspace_ids.len() == before {
                continue;
            }
            let json = serde_json::to_string(&grant.workspace_ids).map_err(|e| {
                StoreError::InvalidData {
                    context: "ai_consent.workspace_ids_json",
                    reason: e.to_string(),
                }
            })?;
            conn.execute(
                "UPDATE ai_consent SET workspace_ids_json = ?1 WHERE provider = ?2;",
                params![json, grant.provider],
            )?;
            changed += 1;
        }
        Ok(changed)
    }

    /// Record consent for `provider`, merging `workspace_ids` into earlier grants.
    pub fn grant_consent(
        conn: &Connection,
        provider: &str,
        workspace_ids: &[WorkspaceId],
        now: Timestamp,
    ) -> Result<(), StoreError> {
        let mut ids: Vec<WorkspaceId> = Self::consents(conn)?
            .into_iter()
            .find(|c| c.provider == provider)
            .map(|c| c.workspace_ids)
            .unwrap_or_default();
        for id in workspace_ids {
            if !ids.contains(id) {
                ids.push(*id);
            }
        }
        let json = serde_json::to_string(&ids).map_err(|e| StoreError::InvalidData {
            context: "ai_consent.workspace_ids_json",
            reason: e.to_string(),
        })?;
        conn.execute(
            "INSERT INTO ai_consent (provider, workspace_ids_json, granted_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(provider) DO UPDATE SET workspace_ids_json = ?2, granted_at = ?3;",
            params![provider, json, ts_to_sql(now)],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Store;

    #[test]
    fn usage_totals_and_consent_roundtrip() {
        let store = Store::open_in_memory().unwrap();
        let conn = store.connection();
        let t0 = Timestamp::from_second(1_800_000_000).unwrap();
        let row = |p: &str, counted: bool| NewAiUsage {
            provider: p.into(),
            model: "m".into(),
            feature: "brief".into(),
            input_tokens: 100,
            output_tokens: 20,
            cache_read_tokens: 1000,
            counts_toward_budget: counted,
            cost_usd: Some(0.0),
        };
        AiRepo::record_usage(conn, &row("anthropic", true), t0).unwrap();
        AiRepo::record_usage(conn, &row("anthropic", true), t0).unwrap();
        AiRepo::record_usage(conn, &row("ollama", false), t0).unwrap();
        let old = Timestamp::from_second(1_700_000_000).unwrap();
        AiRepo::record_usage(conn, &row("anthropic", true), old).unwrap();
        let totals = AiRepo::totals_since(conn, t0).unwrap();
        assert_eq!(totals.len(), 2);
        let a = &totals[0];
        assert_eq!(
            (
                a.provider.as_str(),
                a.requests,
                a.input_tokens,
                a.cache_read_tokens
            ),
            ("anthropic", 2, 200, 2000)
        );
        assert!(a.counts_toward_budget);
        assert!(!totals[1].counts_toward_budget);

        assert!(AiRepo::consents(conn).unwrap().is_empty());
        let (w1, w2) = (WorkspaceId::new(), WorkspaceId::new());
        AiRepo::grant_consent(conn, "anthropic", &[w1], t0).unwrap();
        AiRepo::grant_consent(conn, "anthropic", &[w2, w1], t0).unwrap();
        let c = AiRepo::consents(conn).unwrap();
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].workspace_ids, vec![w1, w2]);
    }

    #[test]
    fn unknown_cost_is_stored_as_null() {
        let store = Store::open_in_memory().unwrap();
        let conn = store.connection();
        let t0 = Timestamp::from_second(1_800_000_000).unwrap();
        let row = |model: &str, cost: Option<f64>| NewAiUsage {
            provider: "p".into(),
            model: model.into(),
            feature: "ask".into(),
            input_tokens: 1,
            output_tokens: 1,
            cache_read_tokens: 0,
            counts_toward_budget: true,
            cost_usd: cost,
        };
        AiRepo::record_usage(conn, &row("priced", Some(0.074)), t0).unwrap();
        AiRepo::record_usage(conn, &row("unknown", None), t0).unwrap();
        AiRepo::record_usage(conn, &row("local", Some(0.0)), t0).unwrap();
        AiRepo::record_usage(conn, &row("nan", Some(f64::NAN)), t0).unwrap();
        let cost = |model: &str| -> Option<f64> {
            conn.query_row(
                "SELECT cost_usd FROM ai_usage WHERE model = ?1;",
                params![model],
                |r| r.get(0),
            )
            .unwrap()
        };
        assert_eq!(cost("priced"), Some(0.074));
        assert_eq!(cost("unknown"), None);
        assert_eq!(cost("local"), Some(0.0));
        assert_eq!(cost("nan"), None);
        // The CHECK still rejects negative costs.
        assert!(
            conn.execute(
                "UPDATE ai_usage SET cost_usd = -1.0 WHERE model = 'priced';",
                []
            )
            .is_err()
        );
    }
}
