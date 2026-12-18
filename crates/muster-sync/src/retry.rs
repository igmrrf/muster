//! Outbox retry & backoff policy (SPEC §9.4):
//!
//! - `429` honours `Retry-After` / `X-RateLimit-Reset` (default 60 s without hints) and does not
//!   consume the retry budget;
//! - `5xx` / network errors back off with jitter `5s → 30s → 2m → 10m → 30m`, at most
//!   [`MAX_RETRIES`] automatic retries, then the op is `failed`;
//! - `400` / `401` / `403` / `404` / `422` (and any other 4xx) fail immediately; `401`/`403` also
//!   mark the account's auth as expired; `409`/`412` record a conflict.
//!
//! Jitter comes from an injectable [`Jitter`] so tests are deterministic.

use std::time::Duration;

use jiff::{SignedDuration, Timestamp};

use crate::provider::ProviderError;

/// Backoff schedule for transient failures.
pub const BACKOFF: [Duration; 5] = [
    Duration::from_secs(5),
    Duration::from_secs(30),
    Duration::from_secs(120),
    Duration::from_secs(600),
    Duration::from_secs(1800),
];

/// Automatic retries before a transient failure becomes terminal.
pub const MAX_RETRIES: u32 = 5;

/// Wait applied to a `429` without `Retry-After` / `X-RateLimit-Reset`.
pub const DEFAULT_RATE_LIMIT_WAIT: Duration = Duration::from_secs(60);

/// Source of jitter: returns a factor in `[0.0, 1.0)`.
pub trait Jitter: Send {
    fn sample(&mut self) -> f64;
}

/// Jitter seeded from the process' hash randomness and the clock (no extra dependency).
#[derive(Debug, Default)]
pub struct SystemJitter {
    state: u64,
}

impl Jitter for SystemJitter {
    fn sample(&mut self) -> f64 {
        use std::hash::{BuildHasher, Hasher};
        if self.state == 0 {
            let mut h = std::collections::hash_map::RandomState::new().build_hasher();
            h.write_u128(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(1),
            );
            self.state = h.finish() | 1;
        }
        // xorshift64*
        self.state ^= self.state >> 12;
        self.state ^= self.state << 25;
        self.state ^= self.state >> 27;
        let v = self.state.wrapping_mul(0x2545_F491_4F6C_DD1D);
        #[allow(clippy::cast_precision_loss)]
        let f = (v >> 11) as f64 / (1u64 << 53) as f64;
        f
    }
}

/// Fixed jitter for tests.
#[derive(Debug, Clone, Copy)]
pub struct FixedJitter(pub f64);

impl Jitter for FixedJitter {
    fn sample(&mut self) -> f64 {
        self.0
    }
}

/// What to do with an outbox op after a failed push.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// Rate-limited: retry the account at `until` (not counted against the budget).
    RateLimited { until: Timestamp },
    /// Transient: retry at `at` (counted); `retry` is the 1-based retry number.
    Retry { at: Timestamp, retry: u32 },
    /// Transient budget exhausted: terminal failure.
    Exhausted,
    /// Terminal failure; `auth_expired` for 401/403.
    Fail { auth_expired: bool },
    /// Two-sided conflict (409/412): pause and ask Keep Local / Keep Remote.
    Conflict,
    /// No credential stored: terminal, account auth `missing`.
    MissingCredential,
}

/// Delay for the `retry`-th retry (1-based) with ±20% jitter.
#[must_use]
pub fn backoff_delay(retry: u32, jitter: &mut dyn Jitter) -> Duration {
    let idx = usize::try_from(retry.saturating_sub(1))
        .unwrap_or(0)
        .min(BACKOFF.len() - 1);
    let base = BACKOFF[idx].as_secs_f64();
    let factor = 0.8 + 0.4 * jitter.sample().clamp(0.0, 1.0);
    Duration::from_secs_f64(base * factor)
}

fn add(now: Timestamp, d: Duration) -> Timestamp {
    SignedDuration::try_from(d)
        .ok()
        .and_then(|sd| now.checked_add(sd).ok())
        .unwrap_or(now)
}

/// Classify a push/pull failure. `retries_so_far` = transient failures already counted.
pub fn classify(
    err: &ProviderError,
    retries_so_far: u32,
    now: Timestamp,
    jitter: &mut dyn Jitter,
) -> Decision {
    let transient = |jitter: &mut dyn Jitter| {
        let retry = retries_so_far + 1;
        if retry > MAX_RETRIES {
            Decision::Exhausted
        } else {
            Decision::Retry {
                at: add(now, backoff_delay(retry, jitter)),
                retry,
            }
        }
    };
    match err {
        ProviderError::Http {
            status: 429,
            retry_after,
            rate_limit_reset,
            ..
        } => {
            let until = match (retry_after, rate_limit_reset) {
                (Some(d), _) => add(now, *d),
                (None, Some(reset)) if *reset > now => *reset,
                _ => add(now, DEFAULT_RATE_LIMIT_WAIT),
            };
            Decision::RateLimited { until }
        }
        ProviderError::Http { status, .. } if *status >= 500 => transient(jitter),
        ProviderError::Http {
            status: 401 | 403, ..
        } => Decision::Fail { auth_expired: true },
        ProviderError::Http {
            status: 409 | 412, ..
        } => Decision::Conflict,
        ProviderError::Http { status: 408, .. } | ProviderError::Network(_) => transient(jitter),
        ProviderError::Http { .. }
        | ProviderError::Unsupported(_)
        | ProviderError::InvalidResponse(_) => Decision::Fail {
            auth_expired: false,
        },
        ProviderError::MissingCredential { .. } => Decision::MissingCredential,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn http(status: u16) -> ProviderError {
        ProviderError::Http {
            status,
            message: String::new(),
            retry_after: None,
            rate_limit_reset: None,
        }
    }

    fn t0() -> Timestamp {
        Timestamp::from_second(1_800_000_000).unwrap()
    }

    #[test]
    fn per_status_code_table() {
        let mut j = FixedJitter(0.5);
        for status in [400, 404, 422] {
            assert_eq!(
                classify(&http(status), 0, t0(), &mut j),
                Decision::Fail {
                    auth_expired: false
                },
                "{status}"
            );
        }
        for status in [401, 403] {
            assert_eq!(
                classify(&http(status), 0, t0(), &mut j),
                Decision::Fail { auth_expired: true },
                "{status}"
            );
        }
        assert_eq!(classify(&http(412), 0, t0(), &mut j), Decision::Conflict);
        for status in [500, 502, 503] {
            assert!(matches!(
                classify(&http(status), 0, t0(), &mut j),
                Decision::Retry { retry: 1, .. }
            ));
        }
        assert!(matches!(
            classify(&ProviderError::Network("reset".into()), 0, t0(), &mut j),
            Decision::Retry { retry: 1, .. }
        ));
    }

    #[test]
    fn backoff_schedule_with_centered_jitter_is_exact() {
        let mut j = FixedJitter(0.5);
        let expect = [5, 30, 120, 600, 1800];
        for (i, secs) in expect.iter().enumerate() {
            let retries_so_far = u32::try_from(i).unwrap();
            let Decision::Retry { at, retry } = classify(&http(503), retries_so_far, t0(), &mut j)
            else {
                panic!("expected retry");
            };
            assert_eq!(retry, retries_so_far + 1);
            assert_eq!(at.as_second() - t0().as_second(), *secs);
        }
        assert_eq!(classify(&http(503), 5, t0(), &mut j), Decision::Exhausted);
    }

    #[test]
    fn jitter_bounds_are_plus_minus_twenty_percent() {
        assert_eq!(
            backoff_delay(1, &mut FixedJitter(0.0)),
            Duration::from_secs(4)
        );
        assert_eq!(
            backoff_delay(1, &mut FixedJitter(1.0)),
            Duration::from_secs(6)
        );
        let mut sys = SystemJitter::default();
        for _ in 0..100 {
            let d = backoff_delay(2, &mut sys).as_secs_f64();
            assert!((24.0..=36.0).contains(&d), "{d}");
        }
    }

    #[test]
    fn rate_limit_hints() {
        let mut j = FixedJitter(0.5);
        let e = ProviderError::Http {
            status: 429,
            message: String::new(),
            retry_after: Some(Duration::from_secs(90)),
            rate_limit_reset: None,
        };
        assert_eq!(
            classify(&e, 3, t0(), &mut j),
            Decision::RateLimited {
                until: Timestamp::from_second(1_800_000_090).unwrap()
            }
        );
        let reset = Timestamp::from_second(1_800_000_240).unwrap();
        let e = ProviderError::Http {
            status: 429,
            message: String::new(),
            retry_after: None,
            rate_limit_reset: Some(reset),
        };
        assert_eq!(
            classify(&e, 0, t0(), &mut j),
            Decision::RateLimited { until: reset }
        );
        assert_eq!(
            classify(&http(429), 0, t0(), &mut j),
            Decision::RateLimited {
                until: Timestamp::from_second(1_800_000_060).unwrap()
            }
        );
    }
}
