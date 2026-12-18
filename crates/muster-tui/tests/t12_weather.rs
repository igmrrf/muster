//! Ticket 12: `weather` widget Open-Meteo client and the background widget worker, exercised
//! against `wiremock` only (success, HTTP 5xx, offline, cache hit, stale fallback) plus the
//! `command` widget timeout. Zero live network calls.

use std::time::Duration;

use muster_tui::home::weather::{WeatherClient, WeatherError, WeatherQuery, WeatherSource};
use muster_tui::home::worker::{CommandStatus, WidgetRequest, WidgetResponse, WidgetWorker};
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const FORECAST: &str = r#"{
  "latitude": 52.52, "longitude": 13.41,
  "current": {"time": "2025-12-15T09:00", "temperature_2m": 3.4, "weather_code": 3, "wind_speed_10m": 12.0},
  "daily": {"time": ["2025-12-15"], "temperature_2m_max": [5.0], "temperature_2m_min": [-1.0],
            "precipitation_probability_max": [40]}
}"#;

fn berlin() -> WeatherQuery {
    WeatherQuery {
        latitude: 52.52,
        longitude: 13.41,
        fahrenheit: false,
    }
}

/// A local port with nothing listening (connection refused => "offline").
fn dead_url() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    format!("http://127.0.0.1:{port}")
}

#[tokio::test]
async fn weather_success_sends_expected_query_and_parses() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/forecast"))
        .and(query_param("latitude", "52.5200"))
        .and(query_param("longitude", "13.4100"))
        .and(query_param("temperature_unit", "celsius"))
        .and(query_param("forecast_days", "1"))
        .respond_with(ResponseTemplate::new(200).set_body_string(FORECAST))
        .expect(1)
        .mount(&server)
        .await;
    let client = WeatherClient::new(server.uri(), Duration::from_secs(1800), None);
    let out = client.get(&berlin()).await.unwrap();
    assert_eq!(out.source, WeatherSource::Fresh);
    assert!((out.report.temperature - 3.4).abs() < 1e-9);
    assert_eq!(out.report.high, Some(5.0));
    assert_eq!(out.report.precipitation_probability, Some(40.0));
}

#[tokio::test]
async fn weather_cache_hit_makes_no_second_request() {
    let server = MockServer::start().await;
    Mock::given(path("/v1/forecast"))
        .respond_with(ResponseTemplate::new(200).set_body_string(FORECAST))
        .expect(1)
        .mount(&server)
        .await;
    let client = WeatherClient::new(server.uri(), Duration::from_secs(1800), None);
    assert_eq!(
        client.get(&berlin()).await.unwrap().source,
        WeatherSource::Fresh
    );
    assert_eq!(
        client.get(&berlin()).await.unwrap().source,
        WeatherSource::Cached
    );
    // MockServer verifies `.expect(1)` on drop.
}

#[tokio::test]
async fn weather_server_error_is_reported() {
    let server = MockServer::start().await;
    Mock::given(path("/v1/forecast"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&server)
        .await;
    let client = WeatherClient::new(server.uri(), Duration::from_secs(1800), None);
    assert_eq!(
        client.get(&berlin()).await.unwrap_err(),
        WeatherError::Http(503)
    );
}

#[tokio::test]
async fn weather_offline_without_cache_errors_and_with_cache_serves_stale() {
    let client = WeatherClient::new(dead_url(), Duration::from_secs(1800), None);
    let err = client.get(&berlin()).await.unwrap_err();
    assert!(matches!(err, WeatherError::Offline(_)));
    assert_eq!(err.to_string(), "offline");

    // A persisted (expired) cache file is served when the network is down.
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("weather-cache.json");
    let server = MockServer::start().await;
    Mock::given(path("/v1/forecast"))
        .respond_with(ResponseTemplate::new(200).set_body_string(FORECAST))
        .mount(&server)
        .await;
    WeatherClient::new(server.uri(), Duration::ZERO, Some(cache.clone()))
        .get(&berlin())
        .await
        .unwrap();
    assert!(cache.exists());
    let offline = WeatherClient::new(dead_url(), Duration::ZERO, Some(cache));
    let out = offline.get(&berlin()).await.unwrap();
    assert_eq!(out.source, WeatherSource::Stale);
    assert!((out.report.temperature - 3.4).abs() < 1e-9);
}

#[test]
fn worker_fetches_weather_off_thread_and_runs_commands_with_timeout() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let server = rt.block_on(async {
        let server = MockServer::start().await;
        Mock::given(path("/v1/forecast"))
            .respond_with(ResponseTemplate::new(200).set_body_string(FORECAST))
            .mount(&server)
            .await;
        server
    });
    let worker = WidgetWorker::spawn_with(server.uri(), None);
    worker.send(WidgetRequest::Weather {
        key: "w".to_owned(),
        query: berlin(),
    });
    match worker.recv_timeout(Duration::from_secs(10)) {
        Some(WidgetResponse::Weather { key, result }) => {
            assert_eq!(key, "w");
            assert!((result.unwrap().report.temperature - 3.4).abs() < 1e-9);
        }
        other => panic!("expected weather response, got {other:?}"),
    }

    worker.send(WidgetRequest::SampleSystem);
    match worker.recv_timeout(Duration::from_secs(10)) {
        Some(WidgetResponse::System(s)) => assert!(s.mem_total > 0),
        other => panic!("expected system sample, got {other:?}"),
    }

    #[cfg(unix)]
    {
        worker.send(WidgetRequest::Command {
            key: "slow".to_owned(),
            command: "sleep 5".to_owned(),
            timeout: Duration::from_millis(200),
        });
        match worker.recv_timeout(Duration::from_secs(5)) {
            Some(WidgetResponse::Command { key, output }) => {
                assert_eq!(key, "slow");
                assert_eq!(output.status, CommandStatus::TimedOut);
            }
            other => panic!("expected command response, got {other:?}"),
        }
    }

    let dir = tempfile::tempdir().unwrap();
    worker.send(WidgetRequest::ReadFile {
        key: "f".to_owned(),
        path: dir.path().join("missing.md"),
    });
    match worker.recv_timeout(Duration::from_secs(5)) {
        Some(WidgetResponse::File { result, .. }) => {
            assert!(result.unwrap_err().contains("file not found"));
        }
        other => panic!("expected file response, got {other:?}"),
    }
    drop(rt);
}
