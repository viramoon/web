use super::*;
use crate::market_preferences::SUBSCRIPTIONS;
use futures_util::{SinkExt as _, StreamExt as _};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use tokio::{net::TcpListener, sync::Notify, task::JoinHandle, time::timeout};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async,
    tungstenite::{Error as SocketError, Message as SocketMessage, client::IntoClientRequest},
};

type Client = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;
const IO_TIMEOUT: Duration = Duration::from_secs(5);

struct Browser {
    cookie: HeaderValue,
    csrf: String,
}

#[derive(Default)]
struct InitialPage {
    requests: AtomicUsize,
    total_requests: AtomicUsize,
    cursor_bytes: AtomicUsize,
    pause: AtomicBool,
    started: Notify,
    release: Notify,
}

struct Fixture {
    gateway: String,
    client: reqwest::Client,
    bearer: HeaderValue,
    lagging: Arc<AtomicBool>,
    upstream_available: Arc<AtomicBool>,
    initial: Arc<InitialPage>,
    upstream_task: JoinHandle<()>,
    gateway_task: JoinHandle<()>,
    _directory: tempfile::TempDir,
}

impl Fixture {
    async fn start(allow_second_snapshot: bool) -> Self {
        Self::start_with_origin(allow_second_snapshot, Some(ORIGIN)).await
    }

    async fn start_with_origin(allow_second_snapshot: bool, public_origin: Option<&str>) -> Self {
        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let gateway = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let gateway_url = format!("http://{}", gateway.local_addr().unwrap());
        let lagging = Arc::new(AtomicBool::new(false));
        let upstream_available = Arc::new(AtomicBool::new(true));
        let initial = Arc::new(InitialPage::default());
        let upstream_app = Router::new()
            .route(
                "/healthz/ready",
                get({
                    let upstream_available = upstream_available.clone();
                    move |headers: HeaderMap| {
                        let upstream_available = upstream_available.clone();
                        async move {
                            assert_private_proxy(&headers);
                            let status = if upstream_available.load(Ordering::SeqCst) {
                                StatusCode::OK
                            } else {
                                StatusCode::BAD_GATEWAY
                            };
                            (
                                status,
                                Json(finance_client::models::Health::new(Vec::new(), "ok".into())),
                            )
                        }
                    }
                }),
            )
            .route(
                "/api/v1/market/wal",
                get({
                    let lagging = lagging.clone();
                    let initial = initial.clone();
                    move |Query(params): Query<BTreeMap<String, String>>, headers: HeaderMap| {
                        let lagging = lagging.clone();
                        let initial = initial.clone();
                        async move {
                            assert_private_proxy(&headers);
                            assert_eq!(params["source"], "synthetic");
                            assert_eq!(params["limit"], "64");
                            initial.total_requests.fetch_add(1, Ordering::SeqCst);
                            let mut reply = match params["after"].as_str() {
                                "0" => {
                                    if initial.requests.fetch_add(1, Ordering::SeqCst) == 0
                                        && initial.pause.load(Ordering::SeqCst)
                                    {
                                        initial.started.notify_one();
                                        initial.release.notified().await;
                                    }
                                    let bytes = initial.cursor_bytes.load(Ordering::SeqCst);
                                    if bytes == 0 {
                                        page(1, 1, None, vec![snapshot(1, 1, SEQ)])
                                    } else {
                                        let mut rows =
                                            vec![snapshot(1, 1, SEQ), delta(2, 1, SEQ + 1)];
                                        for row in &mut rows {
                                            row.event.cursor = "x".repeat(bytes);
                                        }
                                        page(2, 2, None, rows)
                                    }
                                }
                                "1" if allow_second_snapshot => {
                                    page(2, 2, None, vec![snapshot(2, 1, SEQ + 1)])
                                }
                                "1" => page(1, 1, None, Vec::new()),
                                "2" if lagging.load(Ordering::SeqCst) => {
                                    page(516, 516, Some(3), vec![delta(3, 1, SEQ + 2)])
                                }
                                "2" => page(2, 2, None, Vec::new()),
                                _ => panic!("unexpected WAL resume position"),
                            };
                            if params["product"] == "record_only" {
                                reply.access.display_live = false;
                                reply.access.product = "record_only".into();
                                for record in &mut reply.records {
                                    record.event.product = "record_only".into();
                                }
                            } else {
                                assert_eq!(params["product"], "book");
                            }
                            Json(reply)
                        }
                    }
                }),
            );
        let mut fixture = StreamTestApp::with_origin(public_origin);
        let mut config = fixture.state.config.finance.clone();
        config.base_url = format!("http://{}", upstream.local_addr().unwrap());
        config.max_retries = 0;
        fixture.state.finance = Finance::new(&config).unwrap();
        let app = router(fixture.state);
        let upstream_task =
            tokio::spawn(async move { axum::serve(upstream, upstream_app).await.unwrap() });
        let gateway_task = tokio::spawn(async move {
            axum::serve(crate::http_listener(gateway), app)
                .await
                .unwrap()
        });
        Self {
            gateway: gateway_url,
            client: reqwest::Client::builder()
                .no_proxy()
                .timeout(IO_TIMEOUT)
                .build()
                .unwrap(),
            bearer: fixture.bearer,
            lagging,
            upstream_available,
            initial,
            upstream_task,
            gateway_task,
            _directory: fixture._directory,
        }
    }

    async fn delayed_subscription(&self, browser: &Browser) -> Client {
        self.initial.pause.store(true, Ordering::SeqCst);
        let mut client = self.connect(browser).await;
        command(&mut client, SUBSCRIBE).await;
        timeout(IO_TIMEOUT, self.initial.started.notified())
            .await
            .unwrap();
        client
    }

    async fn login(&self) -> Browser {
        self.login_with_authority(self.gateway.strip_prefix("http://").unwrap(), ORIGIN)
            .await
    }

    async fn login_with_authority(&self, host: &str, origin: &str) -> Browser {
        let response = self
            .client
            .post(format!("{}{SESSION_PATH}", self.gateway))
            .header(header::AUTHORIZATION, self.bearer.clone())
            .header(header::HOST, host)
            .header(header::ORIGIN, origin)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
        let mut cookie = HeaderValue::from_str(
            response.headers()[header::SET_COOKIE]
                .to_str()
                .unwrap()
                .split(';')
                .next()
                .unwrap(),
        )
        .unwrap();
        cookie.set_sensitive(true);
        Browser {
            cookie,
            csrf: response.json::<Value>().await.unwrap()["csrf_token"]
                .as_str()
                .unwrap()
                .into(),
        }
    }

    async fn logout(&self, browser: &Browser) {
        let response = self
            .client
            .delete(format!("{}{SESSION_PATH}", self.gateway))
            .header(header::COOKIE, browser.cookie.clone())
            .header(header::ORIGIN, ORIGIN)
            .header("x-csrf-token", &browser.csrf)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
    }

    fn upgrade_request(&self, browser: Option<&Browser>) -> Request<()> {
        let mut request = format!(
            "ws://{}{MARKET_STREAM}",
            self.gateway.strip_prefix("http://").unwrap()
        )
        .into_client_request()
        .unwrap();
        if let Some(browser) = browser {
            request
                .headers_mut()
                .insert(header::COOKIE, browser.cookie.clone());
            request
                .headers_mut()
                .insert(header::ORIGIN, HeaderValue::from_static(ORIGIN));
        }
        request
    }

    async fn connect(&self, browser: &Browser) -> Client {
        let (client, response) = timeout(
            IO_TIMEOUT,
            connect_async(self.upgrade_request(Some(browser))),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(response.status(), StatusCode::SWITCHING_PROTOCOLS);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        client
    }

    async fn quota_active(&self, browser: &Browser) -> usize {
        let response = self
            .client
            .get(format!("{}{SUBSCRIPTIONS}", self.gateway))
            .header(header::COOKIE, browser.cookie.clone())
            .header(header::ORIGIN, ORIGIN)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = response.json::<Value>().await.unwrap();
        assert_eq!(body["web"]["limit"], 8);
        let active = body["web"]["active"].as_u64().unwrap();
        assert_eq!(body["web"]["available"], 8 - active);
        active.try_into().unwrap()
    }

    async fn wait_for_quota(&self, browser: &Browser, active: usize) {
        timeout(IO_TIMEOUT, async {
            loop {
                if self.quota_active(browser).await == active {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .unwrap();
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.upstream_task.abort();
        self.gateway_task.abort();
    }
}

fn assert_private_proxy(headers: &HeaderMap) {
    assert!(!headers.contains_key(header::AUTHORIZATION));
    assert!(!headers.contains_key(header::COOKIE));
}

async fn expect_rejected(request: Request<()>, status: StatusCode) {
    let response = timeout(IO_TIMEOUT, connect_async(request)).await.unwrap();
    match response {
        Err(SocketError::Http(response)) => {
            assert_eq!(response.status(), status);
            assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        }
        _ => panic!("expected WebSocket upgrade rejection"),
    }
}

async fn command(client: &mut Client, text: &str) {
    timeout(IO_TIMEOUT, client.send(SocketMessage::Text(text.into())))
        .await
        .unwrap()
        .unwrap();
}

async fn frame(client: &mut Client) -> Value {
    let message = timeout(IO_TIMEOUT, client.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    serde_json::from_str(message.to_text().unwrap()).unwrap()
}

async fn expect_snapshot_and_checkpoint(client: &mut Client, sequence: u64, after: &str) {
    let snapshot = frame(client).await;
    assert_eq!(snapshot["kind"], "snapshot");
    assert_eq!(snapshot["seq"], sequence.to_string());
    let checkpoint = frame(client).await;
    assert_eq!(checkpoint["type"], "checkpoint");
    assert_eq!(checkpoint["after"], after);
}

#[tokio::test]
async fn websocket_gateway_disables_nagle_on_each_accepted_socket() {
    use axum::serve::Listener;
    let mut gateway = crate::http_listener(TcpListener::bind("127.0.0.1:0").await.unwrap());
    for _ in 0..2 {
        let _client = tokio::net::TcpStream::connect(gateway.local_addr().unwrap())
            .await
            .unwrap();
        let (stream, _) = gateway.accept().await;
        assert!(stream.nodelay().unwrap());
    }
}

#[tokio::test]
async fn websocket_heartbeats_preserve_the_pending_wal_read() {
    let fixture = Fixture::start(false).await;
    let browser = fixture.login().await;
    let mut client = fixture.delayed_subscription(&browser).await;
    let payload = b"ready".as_slice();
    client
        .send(SocketMessage::Pong(payload.into()))
        .await
        .unwrap();
    client
        .send(SocketMessage::Ping(payload.into()))
        .await
        .unwrap();
    let pong = timeout(IO_TIMEOUT, client.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(pong, SocketMessage::Pong(payload.into()));
    fixture.initial.release.notify_one();
    expect_snapshot_and_checkpoint(&mut client, SEQ, "1").await;
    assert_eq!(fixture.initial.requests.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn websocket_large_page_flushes_in_order_before_its_checkpoint() {
    let fixture = Fixture::start(false).await;
    fixture
        .initial
        .cursor_bytes
        .store(150 * 1024, Ordering::SeqCst);
    let browser = fixture.login().await;
    let mut client = fixture.connect(&browser).await;
    command(&mut client, SUBSCRIBE).await;
    for (kind, sequence) in [("snapshot", SEQ), ("delta", SEQ + 1)] {
        let event = frame(&mut client).await;
        assert_eq!(event["kind"], kind);
        assert_eq!(event["seq"], sequence.to_string());
        assert_eq!(event["cursor"].as_str().unwrap().len(), 150 * 1024);
    }
    let checkpoint = frame(&mut client).await;
    assert_eq!(checkpoint["type"], "checkpoint");
    assert_eq!(checkpoint["after"], "2");
}

#[tokio::test]
async fn websocket_oversized_frame_resets_before_writing_and_releases_slot() {
    let fixture = Fixture::start(false).await;
    fixture
        .initial
        .cursor_bytes
        .store(256 * 1024, Ordering::SeqCst);
    let browser = fixture.login().await;
    let mut client = fixture.connect(&browser).await;
    command(&mut client, SUBSCRIBE).await;
    let reset = frame(&mut client).await;
    assert_eq!(reset["type"], "reset");
    assert_eq!(reset["reason"], "consumer_lagged");
    fixture.wait_for_quota(&browser, 0).await;
}

#[tokio::test]
async fn websocket_unsubscribe_interrupts_pending_read_and_releases_quota() {
    let fixture = Fixture::start(true).await;
    let browser = fixture.login().await;
    let mut client = fixture.delayed_subscription(&browser).await;
    command(&mut client, r#"{"type":"unsubscribe"}"#).await;
    assert_eq!(frame(&mut client).await["type"], "unsubscribed");
    assert_eq!(fixture.quota_active(&browser).await, 0);
    fixture.initial.release.notify_one();
    command(&mut client, &SUBSCRIBE.replace('}', ",\"after\":\"1\"}")).await;
    expect_snapshot_and_checkpoint(&mut client, SEQ + 1, "2").await;
}

#[tokio::test]
async fn websocket_revocation_during_pending_read_discards_page() {
    let fixture = Fixture::start(false).await;
    let browser = fixture.login().await;
    let mut client = fixture.delayed_subscription(&browser).await;
    fixture.logout(&browser).await;
    fixture.initial.release.notify_one();
    assert_eq!(frame(&mut client).await["code"], "authorization_revoked");
    let active_browser = fixture.login().await;
    fixture.wait_for_quota(&active_browser, 0).await;
}

#[tokio::test]
async fn websocket_logout_releases_slot_without_waiting_for_a_stalled_page() {
    let fixture = Fixture::start(false).await;
    let browser = fixture.login().await;
    let mut client = fixture.delayed_subscription(&browser).await;
    fixture.logout(&browser).await;
    // Before the finance request deadline, with the reply still withheld.
    let denied = timeout(Duration::from_secs(2), frame(&mut client))
        .await
        .unwrap();
    assert_eq!(denied["code"], "authorization_revoked");
    let active_browser = fixture.login().await;
    fixture.wait_for_quota(&active_browser, 0).await;
    fixture.initial.release.notify_one();
}

#[tokio::test]
async fn websocket_upgrades_reauthenticates_reconnect_and_releases_on_lag_reset() {
    let fixture = Fixture::start(true).await;
    expect_rejected(fixture.upgrade_request(None), StatusCode::UNAUTHORIZED).await;
    let browser = fixture.login().await;
    let mut cross_origin = fixture.upgrade_request(Some(&browser));
    cross_origin.headers_mut().insert(
        header::ORIGIN,
        HeaderValue::from_static("https://other.example.test"),
    );
    expect_rejected(cross_origin, StatusCode::FORBIDDEN).await;

    let mut first = fixture.connect(&browser).await;
    command(&mut first, SUBSCRIBE).await;
    expect_snapshot_and_checkpoint(&mut first, SEQ, "1").await;
    drop(first);
    fixture.wait_for_quota(&browser, 0).await;

    let mut resumed = fixture.connect(&browser).await;
    let subscribe = SUBSCRIBE.replace('}', ",\"after\":\"1\"}");
    command(&mut resumed, &subscribe).await;
    expect_snapshot_and_checkpoint(&mut resumed, SEQ + 1, "2").await;
    fixture.lagging.store(true, Ordering::SeqCst);
    let reset = frame(&mut resumed).await;
    assert_eq!(reset["type"], "reset");
    assert_eq!(reset["reason"], "consumer_lagged");
    assert_eq!(fixture.quota_active(&browser).await, 0);

    fixture.logout(&browser).await;
    assert_eq!(frame(&mut resumed).await["code"], "authorization_revoked");
    expect_rejected(
        fixture.upgrade_request(Some(&browser)),
        StatusCode::UNAUTHORIZED,
    )
    .await;
}

#[tokio::test]
async fn loopback_cookie_websocket_upgrades_and_replays_for_both_authorities() {
    let fixture = Fixture::start_with_origin(false, None).await;
    let address = fixture.gateway.strip_prefix("http://").unwrap();
    let (_, port) = address.split_once(':').unwrap();
    for host in [address.to_owned(), format!("localhost:{port}")] {
        let origin = format!("http://{host}");
        let browser = fixture.login_with_authority(&host, &origin).await;
        let mut request = fixture.upgrade_request(Some(&browser));
        request
            .headers_mut()
            .insert(header::HOST, HeaderValue::from_str(&host).unwrap());
        request
            .headers_mut()
            .insert(header::ORIGIN, HeaderValue::from_str(&origin).unwrap());
        request
            .headers_mut()
            .insert("sec-fetch-site", HeaderValue::from_static("same-origin"));
        let (mut client, response) = timeout(IO_TIMEOUT, connect_async(request))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(response.status(), StatusCode::SWITCHING_PROTOCOLS);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        command(&mut client, SUBSCRIBE).await;
        expect_snapshot_and_checkpoint(&mut client, SEQ, "1").await;
    }
}

#[tokio::test]
async fn websocket_browser_subscriptions_exhaust_and_release_shared_quota() {
    let fixture = Fixture::start(false).await;
    let browser = fixture.login().await;
    let another_session = fixture.login().await;
    let mut clients = Vec::new();
    for _ in 0..8 {
        let mut client = fixture.connect(&browser).await;
        command(&mut client, SUBSCRIBE).await;
        expect_snapshot_and_checkpoint(&mut client, SEQ, "1").await;
        clients.push(client);
    }
    assert_eq!(fixture.quota_active(&another_session).await, 8);

    let mut waiting = fixture.connect(&another_session).await;
    command(&mut waiting, SUBSCRIBE).await;
    assert_eq!(
        frame(&mut waiting).await["code"],
        "subscription_quota_exceeded"
    );
    assert_eq!(fixture.quota_active(&browser).await, 8);

    command(&mut clients[0], r#"{"type":"unsubscribe"}"#).await;
    assert_eq!(frame(&mut clients[0]).await["type"], "unsubscribed");
    assert_eq!(fixture.quota_active(&another_session).await, 7);
    command(&mut waiting, SUBSCRIBE).await;
    expect_snapshot_and_checkpoint(&mut waiting, SEQ, "1").await;
    assert_eq!(fixture.quota_active(&browser).await, 8);

    let denied = SUBSCRIBE.replace("\"book\"", "\"record_only\"");
    command(&mut waiting, &denied).await;
    let error = frame(&mut waiting).await;
    assert_eq!(error["type"], "error");
    assert_eq!(error["code"], "product_unavailable");
    assert_eq!(fixture.quota_active(&another_session).await, 7);
}

#[tokio::test]
async fn websocket_upgrade_reports_503_only_after_finance_failure() {
    let fixture = Fixture::start(false).await;
    let browser = fixture.login().await;
    fixture.upstream_available.store(false, Ordering::SeqCst);
    expect_rejected(
        fixture.upgrade_request(Some(&browser)),
        StatusCode::SERVICE_UNAVAILABLE,
    )
    .await;
}

#[tokio::test]
async fn websocket_server_ping_keeps_the_same_pending_read() {
    let fixture = Fixture::start(false).await;
    let browser = fixture.login().await;
    let mut client = fixture.connect(&browser).await;
    // Establish the connection's heartbeat clock before moving near the first Ping.
    command(&mut client, r#"{"type":"unsubscribe"}"#).await;
    assert_eq!(frame(&mut client).await["type"], "unsubscribed");
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(14)).await;
    tokio::time::resume();

    fixture.initial.pause.store(true, Ordering::SeqCst);
    command(&mut client, SUBSCRIBE).await;
    timeout(IO_TIMEOUT, fixture.initial.started.notified())
        .await
        .unwrap();
    let ping = timeout(IO_TIMEOUT, client.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(matches!(ping, SocketMessage::Ping(_)));
    // As in a browser, Tungstenite replies without an application command.
    client.flush().await.unwrap();
    fixture.initial.release.notify_one();
    expect_snapshot_and_checkpoint(&mut client, SEQ, "1").await;
    assert_eq!(fixture.initial.requests.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn websocket_unresponsive_peer_releases_its_subscription_and_stops_wal_reads() {
    let fixture = Fixture::start(false).await;
    let browser = fixture.login().await;
    let mut client = fixture.connect(&browser).await;
    command(&mut client, SUBSCRIBE).await;
    expect_snapshot_and_checkpoint(&mut client, SEQ, "1").await;
    assert_eq!(fixture.quota_active(&browser).await, 1);
    // Observe the Ping at the TCP boundary, without polling Tungstenite.
    // Its next WebSocket read would automatically reply.
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(16)).await;
    tokio::time::resume();
    let MaybeTlsStream::Plain(tcp) = client.get_ref() else {
        panic!("expected a loopback stream");
    };
    let mut header = [0u8; 1];
    assert_eq!(
        timeout(IO_TIMEOUT, tcp.peek(&mut header))
            .await
            .unwrap()
            .unwrap(),
        1
    );
    assert_eq!(header[0], 0x89); // FIN and the RFC 6455 Ping opcode
    assert_eq!(fixture.quota_active(&browser).await, 1);
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(31)).await;
    tokio::time::resume();
    fixture.wait_for_quota(&browser, 0).await;
    let reads = fixture.initial.total_requests.load(Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(350)).await;
    assert_eq!(fixture.initial.total_requests.load(Ordering::SeqCst), reads);
    let mut replacement = fixture.connect(&browser).await;
    command(&mut replacement, SUBSCRIBE).await;
    expect_snapshot_and_checkpoint(&mut replacement, SEQ, "1").await;
    assert_eq!(fixture.quota_active(&browser).await, 1);
}
