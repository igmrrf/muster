//! `fixture` provider: a tiny JSON-over-HTTP protocol used by tests and runtime checks against a
//! local scripted server (non-default `dev-fixtures` feature; never in release builds).
//!
//! Protocol (`<base>` = the account's `base_url`, bearer token from the secret store):
//!
//! - `GET  <base>/<account>/pull[?since=<cursor>]` → `{"items": [Item...], "cursor": "c2"}`
//! - `POST <base>/<account>/push` with [`LocalChange`] JSON → `{"remote_id": .., "etag": ..,
//!   "remote_status"?: ..}` (`remote_status`: the status the push left, recorded on ack)
//!
//! `Item` = `{"id", "key"?, "title", "body"?, "url"?, "status", "priority"? (0-4), "due"?
//! (RFC 3339), "labels"?, "scope"?, "assigned"? (default true), "etag"?}` with `status` one of
//! `open|todo|in_progress|waiting|done|closed|cancelled|not_planned`. Error responses carry the
//! status code plus optional `Retry-After` / `X-RateLimit-Reset` headers.

use std::time::Duration;

use async_trait::async_trait;
use jiff::Timestamp;
use muster_core::{Priority, SecretString, TaskStatus};
use serde::Deserialize;

use crate::provider::{
    Capabilities, Cursor, LocalChange, Provider, ProviderError, ProviderId, PullResult,
    PushOutcome, RemoteAck, RemoteItem, parse_rate_limit_reset, parse_retry_after, scrub,
};

/// Provider id of the fixture provider.
pub const FIXTURE: &str = "fixture";

/// Fixture provider for one account.
pub struct FixtureProvider {
    account_id: String,
    base_url: String,
    token: Option<SecretString>,
    client: reqwest::Client,
}

impl std::fmt::Debug for FixtureProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FixtureProvider")
            .field("account_id", &self.account_id)
            .field("base_url", &self.base_url)
            .field("token", &self.token)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Deserialize)]
struct WireItem {
    id: String,
    key: Option<String>,
    title: String,
    #[serde(default)]
    body: String,
    url: Option<String>,
    status: String,
    priority: Option<u8>,
    due: Option<String>,
    #[serde(default)]
    labels: Vec<String>,
    #[serde(default)]
    scope: String,
    assigned: Option<bool>,
    etag: Option<String>,
}

#[derive(Debug, Deserialize)]
struct WirePull {
    #[serde(default)]
    items: Vec<WireItem>,
    cursor: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
struct WireAck {
    remote_id: Option<String>,
    etag: Option<String>,
    /// Remote status the push left (optional; recorded by the engine on ack).
    remote_status: Option<String>,
}

/// Map a fixture status name to a local status.
#[must_use]
pub fn map_status(status: &str) -> TaskStatus {
    match status {
        "in_progress" | "started" => TaskStatus::InProgress,
        "waiting" | "in_review" => TaskStatus::Waiting,
        "done" | "closed" | "completed" | "merged" => TaskStatus::Done,
        "cancelled" | "canceled" | "not_planned" | "duplicate" => TaskStatus::Cancelled,
        _ => TaskStatus::Todo,
    }
}

fn priority(level: Option<u8>) -> Option<Priority> {
    level.map(|l| match l {
        0 => Priority::None,
        1 => Priority::Low,
        2 => Priority::Medium,
        3 => Priority::High,
        _ => Priority::Urgent,
    })
}

impl FixtureProvider {
    /// Build the provider; `token` comes from the secret store (`None` = missing credential).
    #[must_use]
    pub fn new(account_id: &str, base_url: &str, token: Option<SecretString>) -> Self {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(20))
            .connect_timeout(Duration::from_secs(5))
            .build()
            .unwrap_or_default();
        Self {
            account_id: account_id.to_owned(),
            base_url: base_url.trim_end_matches('/').to_owned(),
            token,
            client,
        }
    }

    fn token(&self) -> Result<&SecretString, ProviderError> {
        self.token
            .as_ref()
            .filter(|t| !t.is_empty())
            .ok_or_else(|| ProviderError::MissingCredential {
                key: crate::secrets::token_key(FIXTURE, &self.account_id),
            })
    }

    fn url(&self, path: &str) -> String {
        format!("{}/{}/{path}", self.base_url, self.account_id)
    }

    async fn check(&self, resp: reqwest::Response) -> Result<reqwest::Response, ProviderError> {
        let status = resp.status();
        if status.is_success() {
            return Ok(resp);
        }
        let now = Timestamp::now();
        let header = |name: &str| {
            resp.headers()
                .get(name)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned)
        };
        let retry_after = header("retry-after").and_then(|v| parse_retry_after(&v, now));
        let rate_limit_reset = header("x-ratelimit-reset").and_then(|v| parse_rate_limit_reset(&v));
        let body = resp.text().await.unwrap_or_default();
        Err(ProviderError::Http {
            status: status.as_u16(),
            message: scrub(body.trim(), self.token.as_ref()),
            retry_after,
            rate_limit_reset,
        })
    }

    fn transport(&self, e: &reqwest::Error) -> ProviderError {
        ProviderError::Network(scrub(&e.to_string(), self.token.as_ref()))
    }
}

#[async_trait]
impl Provider for FixtureProvider {
    fn id(&self) -> ProviderId {
        ProviderId(FIXTURE.to_owned())
    }

    fn account_id(&self) -> &str {
        &self.account_id
    }

    async fn pull(&self, since: Option<Cursor>) -> Result<PullResult, ProviderError> {
        let token = self.token()?;
        let mut url = reqwest::Url::parse(&self.url("pull"))
            .map_err(|e| ProviderError::Unsupported(format!("invalid base_url: {e}")))?;
        if let Some(c) = &since {
            url.query_pairs_mut().append_pair("since", &c.0);
        }
        let resp = self
            .client
            .get(url)
            .bearer_auth(token.expose())
            .send()
            .await
            .map_err(|e| self.transport(&e))?;
        let resp = self.check(resp).await?;
        let wire: WirePull = resp
            .json()
            .await
            .map_err(|e| ProviderError::InvalidResponse(e.to_string()))?;
        let items = wire
            .items
            .into_iter()
            .map(|w| RemoteItem {
                mapped_status: map_status(&w.status),
                remote_id: w.id,
                key: w.key,
                title: w.title,
                body: w.body,
                url: w.url,
                remote_status: w.status,
                priority: priority(w.priority),
                due_at: w.due.and_then(|d| d.parse::<Timestamp>().ok()),
                labels: w.labels,
                scope: w.scope,
                assigned_to_me: w.assigned.unwrap_or(true),
                etag: w.etag,
            })
            .collect();
        Ok(PullResult {
            items,
            cursor: wire.cursor.map(Cursor),
        })
    }

    async fn push(&self, change: &LocalChange) -> Result<RemoteAck, ProviderError> {
        self.push_with_state(change).await.map(|o| o.ack)
    }

    async fn push_with_state(&self, change: &LocalChange) -> Result<PushOutcome, ProviderError> {
        let token = self.token()?;
        let resp = self
            .client
            .post(self.url("push"))
            .bearer_auth(token.expose())
            .json(change)
            .send()
            .await
            .map_err(|e| self.transport(&e))?;
        let resp = self.check(resp).await?;
        let text = resp.text().await.unwrap_or_default();
        let ack: WireAck = if text.trim().is_empty() {
            WireAck::default()
        } else {
            serde_json::from_str(&text)
                .map_err(|e| ProviderError::InvalidResponse(e.to_string()))?
        };
        Ok(PushOutcome {
            ack: RemoteAck {
                remote_id: ack.remote_id,
                etag: ack.etag,
            },
            remote_status: ack.remote_status,
        })
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            status: true,
            comments: true,
            worklogs: true,
            time_blocks: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::ChangeKind;
    use serde_json::json;
    use wiremock::matchers::{header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn change() -> LocalChange {
        LocalChange {
            outbox_id: "o1".into(),
            entity_id: "t1".into(),
            remote_id: Some("r1".into()),
            kind: ChangeKind::Status {
                from: TaskStatus::Todo,
                to: TaskStatus::Done,
            },
            force: false,
            payload: json!({}),
        }
    }

    #[tokio::test]
    async fn pull_maps_items_and_sends_bearer() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/a/pull"))
            .and(query_param("since", "c1"))
            .and(header("authorization", "Bearer tok-1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "items": [{"id": "r1", "key": "acme/web#1", "title": "Fix login", "status": "in_progress",
                           "priority": 3, "labels": ["bug"], "scope": "acme/web",
                           "due": "2027-01-02T00:00:00Z"}],
                "cursor": "c2"
            })))
            .mount(&server)
            .await;
        let p = FixtureProvider::new("a", &server.uri(), Some(SecretString::new("tok-1")));
        let r = p.pull(Some(Cursor("c1".into()))).await.unwrap();
        assert_eq!(r.cursor, Some(Cursor("c2".into())));
        let item = &r.items[0];
        assert_eq!(item.mapped_status, TaskStatus::InProgress);
        assert_eq!(item.priority, Some(Priority::High));
        assert!(item.assigned_to_me);
        assert!(item.due_at.is_some());
    }

    #[tokio::test]
    async fn error_statuses_carry_rate_limit_hints_and_scrub_token() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/a/push"))
            .respond_with(
                ResponseTemplate::new(429)
                    .insert_header("Retry-After", "7")
                    .insert_header("X-RateLimit-Reset", "1800000000")
                    .set_body_string("slow down, Bearer tok-1"),
            )
            .mount(&server)
            .await;
        let p = FixtureProvider::new("a", &server.uri(), Some(SecretString::new("tok-1")));
        let err = p.push(&change()).await.unwrap_err();
        let ProviderError::Http {
            status,
            retry_after,
            rate_limit_reset,
            message,
        } = &err
        else {
            panic!("{err:?}");
        };
        assert_eq!(*status, 429);
        assert_eq!(*retry_after, Some(Duration::from_secs(7)));
        assert!(rate_limit_reset.is_some());
        assert!(!message.contains("tok-1"), "{message}");
        assert!(!format!("{p:?}").contains("tok-1"));
    }

    #[tokio::test]
    async fn missing_token_never_hits_the_network() {
        let p = FixtureProvider::new("a", "http://127.0.0.1:9", None);
        assert!(matches!(
            p.push(&change()).await,
            Err(ProviderError::MissingCredential { .. })
        ));
    }

    #[tokio::test]
    async fn network_errors_are_typed() {
        // Port 9 (discard) on loopback: connection refused.
        let p = FixtureProvider::new("a", "http://127.0.0.1:9", Some(SecretString::new("t")));
        assert!(matches!(p.pull(None).await, Err(ProviderError::Network(_))));
    }
}
