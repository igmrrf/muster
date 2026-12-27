//! `weather` widget data source: Open-Meteo (no API key) fetched asynchronously off the render
//! thread, with a TTL cache (in memory + optional JSON file) and a stale-cache fallback when the
//! network is unavailable (SPEC §7.2). Tests drive it against `wiremock`; no live calls.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

/// Public Open-Meteo forecast API host (overridable for tests / self-hosting).
pub const OPEN_METEO_BASE: &str = "https://api.open-meteo.com";

/// Default cache lifetime before a refetch is attempted.
pub const DEFAULT_TTL: Duration = Duration::from_secs(30 * 60);

/// Network timeout for a single forecast request.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(8);

/// Location + unit choice for one forecast request.
#[derive(Debug, Clone, PartialEq)]
pub struct WeatherQuery {
    pub latitude: f64,
    pub longitude: f64,
    pub fahrenheit: bool,
}

impl WeatherQuery {
    /// Stable cache key (coordinates rounded to ~100 m).
    #[must_use]
    pub fn key(&self) -> String {
        format!(
            "{:.3},{:.3},{}",
            self.latitude,
            self.longitude,
            if self.fahrenheit { "f" } else { "c" }
        )
    }
}

/// Current conditions + today's range.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WeatherReport {
    pub temperature: f64,
    pub weather_code: i64,
    pub wind_speed: f64,
    pub high: Option<f64>,
    pub low: Option<f64>,
    pub precipitation_probability: Option<f64>,
    pub fahrenheit: bool,
    /// Unix seconds when the report was fetched.
    pub fetched_at: i64,
}

impl WeatherReport {
    /// Unit suffix (`°C` / `°F`).
    #[must_use]
    pub const fn unit(&self) -> &'static str {
        if self.fahrenheit { "°F" } else { "°C" }
    }
}

/// Where a returned report came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WeatherSource {
    /// Fetched from the network just now.
    Fresh,
    /// Served from a cache entry younger than the TTL (no request made).
    Cached,
    /// Network failed; served the last cached report.
    Stale,
}

/// A report plus its provenance.
#[derive(Debug, Clone, PartialEq)]
pub struct WeatherOutcome {
    pub report: WeatherReport,
    pub source: WeatherSource,
}

/// Forecast fetch failures (rendered inline in the tile).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WeatherError {
    /// Connection / DNS / timeout failure.
    Offline(String),
    /// Non-success HTTP status.
    Http(u16),
    /// Unexpected response body.
    Parse(String),
}

impl std::fmt::Display for WeatherError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Offline(_) => write!(f, "offline"),
            Self::Http(code) => write!(f, "weather service error (HTTP {code})"),
            Self::Parse(msg) => write!(f, "unexpected weather response: {msg}"),
        }
    }
}

#[derive(Debug, Deserialize)]
struct ApiResponse {
    current: ApiCurrent,
    #[serde(default)]
    daily: Option<ApiDaily>,
}

#[derive(Debug, Deserialize)]
struct ApiCurrent {
    temperature_2m: f64,
    #[serde(default)]
    weather_code: i64,
    #[serde(default)]
    wind_speed_10m: f64,
}

#[derive(Debug, Deserialize)]
struct ApiDaily {
    #[serde(default)]
    temperature_2m_max: Vec<Option<f64>>,
    #[serde(default)]
    temperature_2m_min: Vec<Option<f64>>,
    #[serde(default)]
    precipitation_probability_max: Vec<Option<f64>>,
}

/// Parse an Open-Meteo `/v1/forecast` JSON body.
pub fn parse_forecast(
    body: &str,
    fahrenheit: bool,
    now: Timestamp,
) -> Result<WeatherReport, WeatherError> {
    let api: ApiResponse =
        serde_json::from_str(body).map_err(|e| WeatherError::Parse(e.to_string()))?;
    let first = |v: Option<&Vec<Option<f64>>>| v.and_then(|v| v.first().copied().flatten());
    let daily = api.daily.as_ref();
    Ok(WeatherReport {
        temperature: api.current.temperature_2m,
        weather_code: api.current.weather_code,
        wind_speed: api.current.wind_speed_10m,
        high: first(daily.map(|d| &d.temperature_2m_max)),
        low: first(daily.map(|d| &d.temperature_2m_min)),
        precipitation_probability: first(daily.map(|d| &d.precipitation_probability_max)),
        fahrenheit,
        fetched_at: now.as_second(),
    })
}

/// Short description + glyph for a WMO weather code.
#[must_use]
pub const fn describe_code(code: i64) -> (&'static str, &'static str) {
    match code {
        0 => ("Clear", "☀"),
        1 | 2 => ("Partly cloudy", "⛅"),
        3 => ("Overcast", "☁"),
        45 | 48 => ("Fog", "≡"),
        51..=57 => ("Drizzle", "☂"),
        61..=67 | 80..=82 => ("Rain", "☂"),
        71..=77 | 85 | 86 => ("Snow", "❄"),
        95..=99 => ("Thunderstorm", "⚡"),
        _ => ("Unknown", "?"),
    }
}

/// ASCII stand-in for [`describe_code`]'s glyph (used when `icons = "ascii"`). Never `-`, `+` or
/// `~`: next to the temperature those would read as a sign or "about".
#[must_use]
pub const fn describe_code_ascii(code: i64) -> &'static str {
    match code {
        0 => "*",
        1 | 2 => "o",
        3 => "%",
        45 | 48 => "=",
        51..=57 => ",",
        61..=67 | 80..=82 => "/",
        71..=77 | 85 | 86 => "x",
        95..=99 => "!",
        _ => "?",
    }
}

/// Async Open-Meteo client with a TTL cache and stale fallback.
#[derive(Debug)]
pub struct WeatherClient {
    http: reqwest::Client,
    base_url: String,
    ttl: Duration,
    cache: Mutex<HashMap<String, WeatherReport>>,
    cache_file: Option<PathBuf>,
}

impl WeatherClient {
    /// Build a client against `base_url` (e.g. [`OPEN_METEO_BASE`] or a mock server).
    #[must_use]
    pub fn new(base_url: impl Into<String>, ttl: Duration, cache_file: Option<PathBuf>) -> Self {
        let http = reqwest::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .build()
            .unwrap_or_default();
        let cache = cache_file
            .as_ref()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|s| serde_json::from_str::<HashMap<String, WeatherReport>>(&s).ok())
            .unwrap_or_default();
        Self {
            http,
            base_url: base_url.into().trim_end_matches('/').to_owned(),
            ttl,
            cache: Mutex::new(cache),
            cache_file,
        }
    }

    fn cached(&self, key: &str) -> Option<WeatherReport> {
        self.cache.lock().ok()?.get(key).cloned()
    }

    fn store(&self, key: String, report: WeatherReport) {
        let snapshot = {
            let Ok(mut cache) = self.cache.lock() else {
                return;
            };
            cache.insert(key, report);
            serde_json::to_string(&*cache).ok()
        };
        if let (Some(path), Some(json)) = (&self.cache_file, snapshot) {
            if let Some(dir) = path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let _ = std::fs::write(path, json);
        }
    }

    /// Return a fresh-enough cached report or fetch one; on failure fall back to a stale cache.
    pub async fn get(&self, query: &WeatherQuery) -> Result<WeatherOutcome, WeatherError> {
        let key = query.key();
        let now = Timestamp::now();
        let cached = self.cached(&key);
        if let Some(report) = &cached {
            let age = now.as_second().saturating_sub(report.fetched_at);
            if age >= 0 && u64::try_from(age).unwrap_or(u64::MAX) < self.ttl.as_secs() {
                return Ok(WeatherOutcome {
                    report: report.clone(),
                    source: WeatherSource::Cached,
                });
            }
        }
        match self.fetch(query).await {
            Ok(report) => {
                self.store(key, report.clone());
                Ok(WeatherOutcome {
                    report,
                    source: WeatherSource::Fresh,
                })
            }
            Err(err) => cached
                .map(|report| WeatherOutcome {
                    report,
                    source: WeatherSource::Stale,
                })
                .ok_or(err),
        }
    }

    async fn fetch(&self, query: &WeatherQuery) -> Result<WeatherReport, WeatherError> {
        let unit = if query.fahrenheit {
            "fahrenheit"
        } else {
            "celsius"
        };
        // All parameters are numbers or fixed ASCII tokens: no percent-encoding needed.
        let url = format!(
            "{}/v1/forecast?latitude={:.4}&longitude={:.4}\
             &current=temperature_2m,weather_code,wind_speed_10m\
             &daily=temperature_2m_max,temperature_2m_min,precipitation_probability_max\
             &temperature_unit={unit}&timezone=auto&forecast_days=1",
            self.base_url, query.latitude, query.longitude
        );
        let resp = self
            .http
            .get(url)
            .send()
            .await
            .map_err(|e| WeatherError::Offline(e.to_string()))?;
        let status = resp.status();
        if !status.is_success() {
            return Err(WeatherError::Http(status.as_u16()));
        }
        let body = resp
            .text()
            .await
            .map_err(|e| WeatherError::Offline(e.to_string()))?;
        parse_forecast(&body, query.fahrenheit, Timestamp::now())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_current_and_daily_fields() {
        let body = r#"{"current":{"temperature_2m":3.5,"weather_code":61,"wind_speed_10m":11.2},
            "daily":{"temperature_2m_max":[6.0],"temperature_2m_min":[-1.0],
            "precipitation_probability_max":[70]}}"#;
        let r = parse_forecast(body, false, Timestamp::UNIX_EPOCH).unwrap();
        assert!((r.temperature - 3.5).abs() < f64::EPSILON);
        assert_eq!(r.weather_code, 61);
        assert_eq!(r.high, Some(6.0));
        assert_eq!(r.low, Some(-1.0));
        assert_eq!(r.precipitation_probability, Some(70.0));
        assert_eq!(describe_code(r.weather_code).0, "Rain");
        assert_eq!(r.unit(), "°C");
    }

    #[test]
    fn rejects_garbage_body() {
        assert!(matches!(
            parse_forecast("<html>", false, Timestamp::UNIX_EPOCH),
            Err(WeatherError::Parse(_))
        ));
    }

    #[test]
    fn query_key_is_rounded_and_unit_aware() {
        let q = WeatherQuery {
            latitude: 52.520_08,
            longitude: 13.404_95,
            fahrenheit: true,
        };
        assert_eq!(q.key(), "52.520,13.405,f");
    }
}
