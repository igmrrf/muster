//! Atlassian multi-account registry (SPEC §9.3; ticket 20): `atlassian_accounts` (one row per
//! `[integrations.atlassian.accounts.<id>]`) and their discovered `atlassian_sites` (`cloud_id`,
//! `site_url`, products / scopes), plus the Home `jira` widget cache.
//!
//! The registry lets several Jira Cloud orgs with different auth modes coexist, and a later
//! Confluence integration reuse the same accounts, sites and credentials. Nothing here ever
//! holds a credential: tokens live in the secret store (`atlassian_<id>_token`).

use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde_json::Value;

use crate::error::StoreError;
use crate::repo::{opt_ts_from_sql, ts_from_sql, ts_to_sql};

/// One `atlassian_accounts` row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AtlassianAccountRow {
    pub id: String,
    pub label: String,
    pub email: Option<String>,
    /// Atlassian accountId of the signed-in user (from `/rest/api/3/myself`).
    pub cloud_account_id: Option<String>,
    /// `scoped_api_token`, `oauth_3lo` or `classic_api_token`.
    pub auth_mode: String,
    pub site_url: Option<String>,
    pub verified_at: Option<Timestamp>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

/// Input of [`AtlassianRepo::upsert_account`] (`None` fields keep the stored value).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AtlassianAccountUpsert {
    pub id: String,
    pub label: String,
    pub auth_mode: String,
    pub email: Option<String>,
    pub site_url: Option<String>,
    pub cloud_account_id: Option<String>,
    pub verified_at: Option<Timestamp>,
}

/// One `atlassian_sites` row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AtlassianSiteRow {
    pub id: String,
    pub account_id: String,
    pub cloud_id: String,
    pub site_url: String,
    /// Short site name (`acme` for `acme.atlassian.net`), used in routing scopes.
    pub site_name: String,
    pub enabled: bool,
    pub products: Vec<String>,
    pub scopes: Vec<String>,
    /// accountId of the signed-in user on this site.
    pub self_account_id: Option<String>,
    /// The user's Jira profile time zone (IANA), used to format the JQL `updated` cursor.
    pub time_zone: Option<String>,
    /// Site-specific Sprint custom field id (`customfield_10020`), `""` = none found.
    pub sprint_field: Option<String>,
    pub updated_at: Timestamp,
}

/// Input of [`AtlassianRepo::upsert_site`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AtlassianSiteUpsert {
    pub account_id: String,
    pub cloud_id: String,
    pub site_url: String,
    pub site_name: String,
    pub products: Vec<String>,
    pub scopes: Vec<String>,
}

/// Registry and widget-cache queries.
#[derive(Debug, Clone, Copy)]
pub struct AtlassianRepo;

const ACCOUNT_COLS: &str = "id, label, account_email, cloud_account_id, auth_mode, site_url,
    verified_at, created_at, updated_at";
const SITE_COLS: &str = "id, account_id, cloud_id, site_url, site_name, enabled, products_json,
    scopes_json, self_account_id, time_zone, sprint_field, updated_at";

fn json_list(raw: &str) -> Vec<String> {
    serde_json::from_str(raw).unwrap_or_default()
}

fn map_account(
    r: &Row<'_>,
) -> rusqlite::Result<(AtlassianAccountRow, [String; 2], Option<String>)> {
    Ok((
        AtlassianAccountRow {
            id: r.get(0)?,
            label: r.get(1)?,
            email: r.get(2)?,
            cloud_account_id: r.get(3)?,
            auth_mode: r.get(4)?,
            site_url: r.get(5)?,
            verified_at: None,
            created_at: Timestamp::UNIX_EPOCH,
            updated_at: Timestamp::UNIX_EPOCH,
        },
        [r.get(7)?, r.get(8)?],
        r.get(6)?,
    ))
}

fn finish_account(
    (mut row, [created, updated], verified): (AtlassianAccountRow, [String; 2], Option<String>),
) -> Result<AtlassianAccountRow, StoreError> {
    row.created_at = ts_from_sql(&created, "atlassian_accounts.created_at")?;
    row.updated_at = ts_from_sql(&updated, "atlassian_accounts.updated_at")?;
    row.verified_at = opt_ts_from_sql(verified, "atlassian_accounts.verified_at")?;
    Ok(row)
}

fn map_site(r: &Row<'_>) -> rusqlite::Result<(AtlassianSiteRow, String)> {
    Ok((
        AtlassianSiteRow {
            id: r.get(0)?,
            account_id: r.get(1)?,
            cloud_id: r.get(2)?,
            site_url: r.get(3)?,
            site_name: r.get(4)?,
            enabled: r.get::<_, i64>(5)? == 1,
            products: json_list(&r.get::<_, String>(6)?),
            scopes: json_list(&r.get::<_, String>(7)?),
            self_account_id: r.get(8)?,
            time_zone: r.get(9)?,
            sprint_field: r.get(10)?,
            updated_at: Timestamp::UNIX_EPOCH,
        },
        r.get(11)?,
    ))
}

impl AtlassianRepo {
    /// Insert or update an account row; `None` optional fields keep their stored values.
    pub fn upsert_account(
        conn: &Connection,
        a: &AtlassianAccountUpsert,
        now: Timestamp,
    ) -> Result<(), StoreError> {
        conn.execute(
            "INSERT INTO atlassian_accounts (id, label, account_email, cloud_account_id,
                                             auth_mode, site_url, verified_at, created_at,
                                             updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)
             ON CONFLICT (id) DO UPDATE SET
                label = excluded.label,
                auth_mode = excluded.auth_mode,
                account_email = IFNULL(excluded.account_email, account_email),
                cloud_account_id = IFNULL(excluded.cloud_account_id, cloud_account_id),
                site_url = IFNULL(excluded.site_url, site_url),
                verified_at = IFNULL(excluded.verified_at, verified_at),
                updated_at = excluded.updated_at;",
            params![
                a.id,
                a.label,
                a.email,
                a.cloud_account_id,
                a.auth_mode,
                a.site_url,
                a.verified_at.map(ts_to_sql),
                ts_to_sql(now),
            ],
        )?;
        Ok(())
    }

    /// One account.
    pub fn get_account(
        conn: &Connection,
        id: &str,
    ) -> Result<Option<AtlassianAccountRow>, StoreError> {
        conn.query_row(
            &format!("SELECT {ACCOUNT_COLS} FROM atlassian_accounts WHERE id = ?1;"),
            params![id],
            map_account,
        )
        .optional()?
        .map(finish_account)
        .transpose()
    }

    /// Every account, by id.
    pub fn list_accounts(conn: &Connection) -> Result<Vec<AtlassianAccountRow>, StoreError> {
        let mut stmt = conn.prepare(&format!(
            "SELECT {ACCOUNT_COLS} FROM atlassian_accounts ORDER BY id ASC;"
        ))?;
        let rows = stmt.query_map([], map_account)?;
        rows.map(|r| finish_account(r?)).collect()
    }

    /// Insert or update a discovered site of an account (the account row must exist). Profile
    /// fields (`self_account_id`, `time_zone`, `sprint_field`) are kept.
    pub fn upsert_site(
        conn: &Connection,
        s: &AtlassianSiteUpsert,
        now: Timestamp,
    ) -> Result<(), StoreError> {
        conn.execute(
            "INSERT INTO atlassian_sites (id, account_id, cloud_id, site_url, site_name,
                                          products_json, scopes_json, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT (account_id, cloud_id) DO UPDATE SET
                site_url = excluded.site_url, site_name = excluded.site_name,
                products_json = excluded.products_json, scopes_json = excluded.scopes_json,
                updated_at = excluded.updated_at;",
            params![
                format!("{}:{}", s.account_id, s.cloud_id),
                s.account_id,
                s.cloud_id,
                s.site_url,
                s.site_name,
                serde_json::to_string(&s.products)?,
                serde_json::to_string(&s.scopes)?,
                ts_to_sql(now),
            ],
        )?;
        Ok(())
    }

    /// Record the signed-in user's accountId and Jira time zone on a site.
    pub fn set_site_profile(
        conn: &Connection,
        account_id: &str,
        cloud_id: &str,
        self_account_id: Option<&str>,
        time_zone: Option<&str>,
    ) -> Result<(), StoreError> {
        conn.execute(
            "UPDATE atlassian_sites SET self_account_id = IFNULL(?3, self_account_id),
                    time_zone = IFNULL(?4, time_zone)
             WHERE account_id = ?1 AND cloud_id = ?2;",
            params![account_id, cloud_id, self_account_id, time_zone],
        )?;
        Ok(())
    }

    /// Record the site's Sprint custom field id (`""` = the site has none).
    pub fn set_sprint_field(
        conn: &Connection,
        account_id: &str,
        cloud_id: &str,
        field: &str,
    ) -> Result<(), StoreError> {
        conn.execute(
            "UPDATE atlassian_sites SET sprint_field = ?3 WHERE account_id = ?1 AND cloud_id = ?2;",
            params![account_id, cloud_id, field],
        )?;
        Ok(())
    }

    /// Sites of one account (enabled first, then by URL).
    pub fn sites(conn: &Connection, account_id: &str) -> Result<Vec<AtlassianSiteRow>, StoreError> {
        let mut stmt = conn.prepare(&format!(
            "SELECT {SITE_COLS} FROM atlassian_sites WHERE account_id = ?1
             ORDER BY enabled DESC, site_url ASC;"
        ))?;
        let rows = stmt.query_map(params![account_id], map_site)?;
        let mut out = Vec::new();
        for row in rows {
            let (mut site, updated) = row?;
            site.updated_at = ts_from_sql(&updated, "atlassian_sites.updated_at")?;
            out.push(site);
        }
        Ok(out)
    }

    /// Every registered site across accounts.
    pub fn all_sites(conn: &Connection) -> Result<Vec<AtlassianSiteRow>, StoreError> {
        let mut out = Vec::new();
        for a in Self::list_accounts(conn)? {
            out.extend(Self::sites(conn, &a.id)?);
        }
        Ok(out)
    }

    /// Replace the Home `jira` widget cache of an account.
    pub fn put_widget_cache(
        conn: &Connection,
        account_id: &str,
        payload: &Value,
        now: Timestamp,
    ) -> Result<(), StoreError> {
        conn.execute(
            "INSERT INTO atlassian_widget_cache (account_id, payload_json, updated_at)
             VALUES (?1, ?2, ?3)
             ON CONFLICT (account_id) DO UPDATE SET payload_json = excluded.payload_json,
                updated_at = excluded.updated_at;",
            params![account_id, payload.to_string(), ts_to_sql(now)],
        )?;
        Ok(())
    }

    /// Every widget cache as `(account_id, payload, updated_at)`, by account id.
    pub fn widget_caches(conn: &Connection) -> Result<Vec<(String, Value, Timestamp)>, StoreError> {
        let mut stmt = conn.prepare(
            "SELECT account_id, payload_json, updated_at FROM atlassian_widget_cache
             ORDER BY account_id ASC;",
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
            let (id, payload, updated) = row?;
            out.push((
                id,
                serde_json::from_str(&payload).unwrap_or(Value::Null),
                ts_from_sql(&updated, "atlassian_widget_cache.updated_at")?,
            ));
        }
        Ok(out)
    }

    /// Remote ids of items this account pushed to since `since` (newest first, at most
    /// `limit`): the next search lists them in `reconcileIssues` for read-after-write
    /// consistency.
    pub fn recently_pushed_remote_ids(
        conn: &Connection,
        provider: &str,
        account_id: &str,
        since: Timestamp,
        limit: usize,
    ) -> Result<Vec<String>, StoreError> {
        let mut stmt = conn.prepare(
            "SELECT json_extract(payload_json, '$.remote_id') AS rid, MAX(updated_at) AS at
             FROM sync_outbox
             WHERE provider = ?1 AND account_id = ?2 AND status = 'completed'
               AND updated_at >= ?3 AND rid IS NOT NULL
             GROUP BY rid ORDER BY at DESC LIMIT ?4;",
        )?;
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let rows = stmt.query_map(
            params![provider, account_id, ts_to_sql(since), limit],
            |r| r.get::<_, String>(0),
        )?;
        Ok(rows.collect::<Result<_, _>>()?)
    }
}
