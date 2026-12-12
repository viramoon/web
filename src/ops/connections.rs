//! Bounded network observations for administrators. No trading or storage credentials.
use crate::{AppState, ErrorBody, api_error, config::Settings};
use axum::{
    Extension, Json,
    extract::{RawQuery, State},
    http::StatusCode,
    response::Response,
};
use chrono::{DateTime, Utc};
use futures_util::future::join_all;
use serde::Serialize;
use std::{
    sync::{Arc, OnceLock},
    time::Duration,
};
use tokio::{
    net::TcpStream,
    sync::Mutex,
    time::{Instant, timeout},
};
use utoipa::ToSchema;

const DRIVE: &str = "https://www.googleapis.com/discovery/v1/apis/drive/v3/rest";
const CACHE_FOR: Duration = Duration::from_secs(10);
const DEADLINE: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum Dependency {
    MarketApi,
    BrokerApi,
    GoogleDrive,
    Ibkr,
    Thetadata,
}

#[derive(Clone, Copy, Debug, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum ProbeMethod {
    Http,
    Tcp,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum DependencyProbeState {
    Unconfigured,
    Reachable,
    Slow,
    HttpError,
    Unreachable,
    Timeout,
}

#[derive(Clone, Serialize, ToSchema)]
struct ConnectionCheck {
    dependency: Dependency,
    method: Option<ProbeMethod>,
    state: DependencyProbeState,
    /// Milliseconds to a TCP handshake or HTTP response headers. Not throughput.
    latency_ms: Option<u64>,
    http_status: Option<u16>,
}

#[derive(Clone, Serialize, ToSchema)]
pub(crate) struct DependencyHealth {
    checked_at: DateTime<Utc>,
    checks: Vec<ConnectionCheck>,
}

#[derive(Clone, Default)]
pub(crate) struct Cache(Arc<Mutex<Option<(Instant, DependencyHealth)>>>);

fn http_client() -> Option<&'static reqwest::Client> {
    static CLIENT: OnceLock<Option<reqwest::Client>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .no_proxy()
                .pool_max_idle_per_host(0)
                .redirect(reqwest::redirect::Policy::none())
                .retry(reqwest::retry::never())
                .build()
                .ok()
        })
        .as_ref()
}

async fn measure(
    dependency: Dependency,
    endpoint: Option<&str>,
    deadline: Duration,
) -> ConnectionCheck {
    let mut result = ConnectionCheck {
        dependency,
        method: None,
        state: DependencyProbeState::Unconfigured,
        latency_ms: None,
        http_status: None,
    };
    let Some(endpoint) = endpoint else {
        return result;
    };
    let socket = endpoint.strip_prefix("tcp://");
    result.method = Some(if socket.is_some() {
        ProbeMethod::Tcp
    } else {
        ProbeMethod::Http
    });
    let client = if socket.is_none() {
        http_client()
    } else {
        None
    };
    let request = async {
        if let Some(address) = socket {
            TcpStream::connect(address).await.map_err(|_| ())?;
            return Ok::<_, ()>(None);
        }
        // Use a fresh connection, no redirects, ambient proxies, cookies, or retries.
        let response = client
            .ok_or(())?
            .get(endpoint)
            .send()
            .await
            .map_err(|_| ())?;
        Ok(Some(response.status()))
    };
    let start = Instant::now();
    result.state = match timeout(deadline, request).await {
        Err(_) => DependencyProbeState::Timeout,
        Ok(Err(())) => DependencyProbeState::Unreachable,
        Ok(Ok(status)) => {
            let elapsed = start.elapsed();
            result.latency_ms = Some(elapsed.as_millis() as u64);
            result.http_status = status.map(|s| s.as_u16());
            if status.is_some_and(|s| !s.is_success()) {
                DependencyProbeState::HttpError
            } else if elapsed >= Duration::from_millis(500) {
                DependencyProbeState::Slow
            } else {
                DependencyProbeState::Reachable
            }
        }
    };
    result
}

impl Cache {
    async fn observe(&self, cfg: &Settings) -> DependencyHealth {
        // Serialize refreshes across sessions, but sample the five slots concurrently.
        let mut cache = self.0.lock().await;
        if let Some((at, snapshot)) = &*cache
            && at.elapsed() < CACHE_FOR
        {
            return snapshot.clone();
        }
        let slots = &cfg.ops.connections;
        let market = format!(
            "{}/api/v1/market/status",
            cfg.finance.base_url.trim_end_matches('/')
        );
        let endpoints = [
            (
                Dependency::MarketApi,
                Some(slots.market_api.as_deref().unwrap_or(&market)),
            ),
            (Dependency::BrokerApi, slots.broker_api.as_deref()),
            (Dependency::GoogleDrive, slots.google_drive.then_some(DRIVE)),
            (Dependency::Ibkr, slots.ibkr.as_deref()),
            (Dependency::Thetadata, slots.thetadata.as_deref()),
        ];
        let deadline = DEADLINE.min(Duration::from_millis(
            (cfg.server.request_timeout_ms / 2).max(1),
        ));
        let checks = join_all(
            endpoints
                .into_iter()
                .map(|(name, target)| measure(name, target, deadline)),
        )
        .await;
        let snapshot = DependencyHealth {
            checked_at: Utc::now(),
            checks,
        };
        *cache = Some((Instant::now(), snapshot.clone()));
        snapshot
    }
}

#[utoipa::path(get, path = "/api/v1/system/dependencies",
    security(("adminBearer" = []), ("adminSession" = [])),
    responses((status = 200, body = DependencyHealth), (status = 400, body = ErrorBody),
        (status = 401, body = ErrorBody), (status = 403, body = ErrorBody),
        (status = 504, body = ErrorBody)))]
pub(crate) async fn dependency_health(
    State(state): State<AppState>,
    Extension(cache): Extension<Cache>,
    RawQuery(query): RawQuery,
) -> Result<Json<DependencyHealth>, Response> {
    if query.is_some() {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "invalid_query",
            "This endpoint accepts no parameters",
        ));
    }
    Ok(Json(cache.observe(&state.config).await))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    fn settings(values: &[(&str, &str)]) -> Result<Settings, crate::config::ConfigError> {
        Settings::load(Path::new("config"), |key| {
            values
                .iter()
                .find(|(name, _)| key == *name)
                .map(|(_, value)| value.to_string())
        })
    }

    #[test]
    fn operators_cannot_embed_credentials_or_choose_an_insecure_remote_endpoint() {
        for invalid in [
            "https://user:secret@example.invalid/status",
            "https://example.invalid/?key=value",
            "https://example.invalid/#secret",
            "tcp://192.0.2.1:80",
            "tcp://127.0.0.1:0",
            "http://example.invalid/",
            "file:///tmp/test",
            "tcp://127.0.0.1:4002/path",
        ] {
            assert!(settings(&[("WEB_PROBE_BROKER_API", invalid)]).is_err());
        }
        assert!(settings(&[("WEB_PROBE_GOOGLE_DRIVE", "yes")]).is_err());
        let cfg = settings(&[
            ("WEB_PROBE_THETADATA", "tcp://[::1]:25503"),
            ("WEB_PROBE_MARKET_API", "https://example.invalid/health"),
            ("WEB_PROBE_GOOGLE_DRIVE", "true"),
        ])
        .unwrap();
        assert!(cfg.ops.connections.google_drive);
    }

    async fn response(status: &'static str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut bytes = [0; 2048];
            let len = stream.read(&mut bytes).await.unwrap();
            let request = String::from_utf8_lossy(&bytes[..len]).to_ascii_lowercase();
            assert!(!request.contains("authorization:") && !request.contains("cookie:"));
            let message = format!(
                "HTTP/1.1 {status}\r\nConnection: close\r\nLocation: http://127.0.0.1:1/\r\nContent-Length: 6\r\n\r\nsecret"
            );
            stream.write_all(message.as_bytes()).await.unwrap();
        });
        format!("http://{address}")
    }

    #[tokio::test]
    async fn independent_checks_redact_endpoints_reject_redirects_and_coalesce() {
        let market = response("200 OK").await;
        let broker = response("302 Found").await;
        let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let tcp = format!("tcp://{}", socket.local_addr().unwrap());
        let cfg = settings(&[
            ("FINANCE_BASE_URL", &market),
            ("WEB_PROBE_BROKER_API", &broker),
            ("WEB_PROBE_IBKR", &tcp),
        ])
        .unwrap();
        let cache = Cache::default();
        let (a, b) = tokio::join!(cache.observe(&cfg), cache.observe(&cfg));
        assert_eq!(a.checked_at, b.checked_at);
        assert_eq!(a.checks.len(), 5);
        assert_eq!(a.checks[0].http_status, Some(200));
        assert!(a.checks[0].latency_ms.is_some());
        assert_eq!(a.checks[1].state, DependencyProbeState::HttpError);
        assert_eq!(a.checks[1].http_status, Some(302));
        assert_eq!(a.checks[2].state, DependencyProbeState::Unconfigured);
        assert!(a.checks[2].latency_ms.is_none());
        assert!(matches!(
            a.checks[3].state,
            DependencyProbeState::Reachable | DependencyProbeState::Slow
        ));
        assert_eq!(a.checks[4].state, DependencyProbeState::Unconfigured);
        let output = serde_json::to_string(&a).unwrap();
        assert!(!output.contains("secret") && !output.contains("127.0.0.1"));
        drop(socket);
        tokio::time::pause();
        tokio::time::advance(CACHE_FOR).await;
        tokio::time::resume();
        let next = cache.observe(&cfg).await;
        assert_eq!(next.checks[3].state, DependencyProbeState::Unreachable);
    }

    #[tokio::test]
    async fn silent_http_service_times_out_without_a_fake_latency() {
        let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", socket.local_addr().unwrap());
        let check = measure(
            Dependency::Thetadata,
            Some(&url),
            Duration::from_millis(100),
        )
        .await;
        assert_eq!(check.state, DependencyProbeState::Timeout);
        assert!(check.latency_ms.is_none());
    }
}
