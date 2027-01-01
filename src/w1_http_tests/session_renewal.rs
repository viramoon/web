use super::*;
use crate::config::DEFAULT_SESSION_TTL_SECONDS;
use std::{
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
    time::Instant,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

struct ClockRig {
    base: Instant,
    offset_ms: AtomicU64,
}

impl ClockRig {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            base: Instant::now(),
            offset_ms: AtomicU64::new(0),
        })
    }

    fn now(&self) -> Instant {
        self.base + Duration::from_millis(self.offset_ms.load(Ordering::SeqCst))
    }

    fn set_seconds(&self, seconds: u64) {
        self.offset_ms.store(seconds * 1_000, Ordering::SeqCst);
    }
}

struct SessionFixture {
    app: Router,
    admin: HeaderValue,
    token_path: PathBuf,
    clock: Arc<ClockRig>,
    listener: tokio::net::UnixListener,
    _dir: tempfile::TempDir,
}

fn default_session_fixture() -> SessionFixture {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let token_path = dir.path().join("web.env");
    let token = Uuid::new_v4().to_string();
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&token_path)
        .unwrap()
        .write_all(format!("WEB_ADMIN_TOKEN={token}").as_bytes())
        .unwrap();
    let mut config = Settings::load(Path::new("config"), |key| match key {
        "WEB_ADMIN_TOKEN_FILE" => Some(token_path.to_str().unwrap().into()),
        "WEB_PUBLIC_ORIGIN" => Some(ORIGIN.into()),
        _ => None,
    })
    .unwrap();
    assert_eq!(
        config.security.session_ttl_seconds,
        DEFAULT_SESSION_TTL_SECONDS
    );
    assert!(config.admin_session_ttl() >= Duration::from_secs(3600));
    config.server.max_body_bytes = 16 * 1024;
    config.paths.static_root = dir.path().join("static");
    std::fs::create_dir(&config.paths.static_root).unwrap();
    std::fs::write(
        config.paths.static_root.join("index.html"),
        "<main>web</main>",
    )
    .unwrap();
    let setup = dir.path().join("fertile/deploy/setup");
    std::fs::create_dir_all(&setup).unwrap();
    std::fs::write(setup.join("index.html"), "<p>setup</p>").unwrap();
    let host_dir = dir.path().join("production");
    std::fs::create_dir(&host_dir).unwrap();
    std::fs::set_permissions(&host_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    let socket = host_dir.join("holder.sock");
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600)).unwrap();
    config.ops.production_dir = Some(host_dir);
    config.holder_enabled = true;
    config.accounts_enabled = true;
    config.database.url = format!(
        "postgresql://localhost/web_session_test?host={}",
        dir.path().display()
    );
    let clock = ClockRig::new();
    let tick = Arc::clone(&clock);
    let write_access = auth::WriteAccess::load(
        &config.security.admin_token_file,
        config.security.max_requests,
        Duration::from_millis(config.security.window_ms),
    )
    .unwrap()
    .with_clock(move || tick.now())
    .with_sessions(
        config.security.public_origin.as_deref(),
        config.admin_session_ttl(),
    )
    .unwrap();
    let state = AppState {
        db: Database::new(
            &config.database.url,
            Duration::from_secs(1),
            Duration::from_secs(1),
        )
        .unwrap(),
        finance: Finance::new(&config.finance).unwrap(),
        config: Arc::new(config),
        write_access,
        credential_store: None,
        started_at: Utc::now(),
    };
    let mut admin = HeaderValue::from_str(&format!("Bearer {token}")).unwrap();
    admin.set_sensitive(true);
    SessionFixture {
        app: router(state),
        admin,
        token_path,
        clock,
        listener,
        _dir: dir,
    }
}

fn cookie_pair(response: &Response) -> String {
    response.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split("; ")
        .next()
        .unwrap()
        .to_owned()
}

fn assert_cookie_max_age(response: &Response, expected_seconds: u64) {
    let raw = response.headers()[header::SET_COOKIE].to_str().unwrap();
    let expected = format!("Max-Age={expected_seconds}");
    assert!(
        raw.split("; ").any(|part| part == expected),
        "expected {expected} in {raw}"
    );
}

fn assert_cookie_cleared(response: &Response) {
    let raw = response.headers()[header::SET_COOKIE].to_str().unwrap();
    assert!(
        raw.starts_with(&format!("{}=; ", auth::SESSION_COOKIE_NAME)),
        "{raw}"
    );
    assert_cookie_max_age(response, 0);
}

async fn login(app: &Router, admin: &HeaderValue) -> (String, String) {
    let response = send(
        app,
        Request::post(ADMIN_SESSION)
            .header(header::AUTHORIZATION, admin.clone())
            .header(header::ORIGIN, ORIGIN),
        Body::empty(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    assert_no_store(&response);
    assert_cookie_max_age(&response, DEFAULT_SESSION_TTL_SECONDS);
    assert_eq!(response.headers()[auth::SESSION_EXPIRES_IN_HEADER], "3600");
    let cookie = cookie_pair(&response);
    let body = response_json(response).await;
    assert_eq!(body["expires_in"], 3600);
    (cookie, body["csrf_token"].as_str().unwrap().to_owned())
}

async fn send_holder(
    app: &Router,
    listener: &tokio::net::UnixListener,
    request: Builder,
    body: String,
    host_reply: &'static [u8],
) -> (Response, Value) {
    let host = async {
        let (mut client, _) = listener.accept().await.unwrap();
        let mut raw = String::new();
        client.read_to_string(&mut raw).await.unwrap();
        client.write_all(host_reply).await.unwrap();
        serde_json::from_str::<Value>(&raw).unwrap()
    };
    tokio::time::timeout(Duration::from_secs(4), async {
        tokio::join!(send(app, request, body), host)
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn default_one_hour_session_slides_at_minute_55_and_stays_valid_past_original_deadline() {
    let fixture = default_session_fixture();
    let (cookie, csrf) = login(&fixture.app, &fixture.admin).await;

    // Background polling across the first 55 minutes never extends the session.
    for minute in [10_u64, 30, 55] {
        fixture.clock.set_seconds(minute * 60);
        let remaining = 3600 - minute * 60;

        let caps = send(
            &fixture.app,
            Request::get(CAPABILITIES).header(header::COOKIE, &cookie),
            Body::empty(),
        )
        .await;
        assert_eq!(caps.status(), StatusCode::OK);
        assert!(!caps.headers().contains_key(header::SET_COOKIE));
        assert_eq!(
            caps.headers()[auth::SESSION_EXPIRES_IN_HEADER],
            remaining.to_string()
        );
        let body = response_json(caps).await;
        assert_eq!(body["subject"], "admin");
        assert_eq!(body["csrf_token"], csrf);
        assert_eq!(body["expires_in"], remaining);

        let (poll, packet) = send_holder(
            &fixture.app,
            &fixture.listener,
            Request::post("/manage/production/action")
                .header(header::COOKIE, &cookie)
                .header(header::ORIGIN, ORIGIN)
                .header(CSRF_HEADER, &csrf)
                .header(header::CONTENT_TYPE, "application/json"),
            json!({"action":"status","args":{},"revision":"r1"}).to_string(),
            br#"{"status":{"theta":false}}"#,
        )
        .await;
        assert_eq!(packet["action"], "status");
        assert_eq!(poll.status(), StatusCode::OK);
        assert!(!poll.headers().contains_key(header::SET_COOKIE));

        // Explicit background-poll header also suppresses renewal on mutations.
        let bg_focus = send(
            &fixture.app,
            Request::put("/api/v1/market/depth-focus")
                .header(header::COOKIE, &cookie)
                .header(header::ORIGIN, ORIGIN)
                .header(CSRF_HEADER, &csrf)
                .header(auth::BACKGROUND_POLL_HEADER, "1")
                .header(header::CONTENT_TYPE, "application/json"),
            json!({"action":"clear"}).to_string(),
        )
        .await;
        assert_eq!(bg_focus.status(), StatusCode::OK);
        assert!(!bg_focus.headers().contains_key(header::SET_COOKIE));
    }

    // Background poll header cannot use the explicit session renewal endpoint.
    let rejected_bg_renew = send(
        &fixture.app,
        Request::put(ADMIN_SESSION)
            .header(header::COOKIE, &cookie)
            .header(header::ORIGIN, ORIGIN)
            .header(CSRF_HEADER, &csrf)
            .header(auth::BACKGROUND_POLL_HEADER, "1"),
        Body::empty(),
    )
    .await;
    assert_eq!(rejected_bg_renew.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        response_json(rejected_bg_renew).await["error"]["code"],
        "background_poll_cannot_renew"
    );

    // At minute 55 (300s remaining), an explicit user-interaction renewal slides TTL back to 3600s.
    let renewed = send(
        &fixture.app,
        Request::put(ADMIN_SESSION)
            .header(header::COOKIE, &cookie)
            .header(header::ORIGIN, ORIGIN)
            .header(CSRF_HEADER, &csrf),
        Body::empty(),
    )
    .await;
    assert_eq!(renewed.status(), StatusCode::OK);
    assert_no_store(&renewed);
    assert_cookie_max_age(&renewed, 3600);
    assert_eq!(cookie_pair(&renewed), cookie);
    assert_eq!(renewed.headers()[auth::SESSION_EXPIRES_IN_HEADER], "3600");
    let renewed_body = response_json(renewed).await;
    assert_eq!(renewed_body["csrf_token"], csrf);
    assert_eq!(renewed_body["expires_in"], 3600);

    // Past the original 60-minute deadline (minute 65), the session remains valid (3000s left).
    fixture.clock.set_seconds(65 * 60);
    let caps_65 = send(
        &fixture.app,
        Request::get(CAPABILITIES).header(header::COOKIE, &cookie),
        Body::empty(),
    )
    .await;
    assert_eq!(caps_65.status(), StatusCode::OK);
    let caps_65_body = response_json(caps_65).await;
    assert_eq!(caps_65_body["subject"], "admin");
    assert_eq!(caps_65_body["expires_in"], 3000);

    // At minute 110 (5 minutes before the renewed deadline), an active production action
    // succeeds AND slides the session for another full hour (until minute 170).
    fixture.clock.set_seconds(110 * 60);
    let (active_action, packet) = send_holder(
        &fixture.app,
        &fixture.listener,
        Request::post("/manage/production/action")
            .header(header::COOKIE, &cookie)
            .header(header::ORIGIN, ORIGIN)
            .header(CSRF_HEADER, &csrf)
            .header(header::CONTENT_TYPE, "application/json"),
        json!({"action":"market-availability","args":{"symbol":"SYN"},"revision":"r1"}).to_string(),
        br#"{"status":{"theta":false},"availability":[]}"#,
    )
    .await;
    assert_eq!(packet["action"], "market-availability");
    assert_eq!(active_action.status(), StatusCode::OK);
    assert_cookie_max_age(&active_action, 3600);
    assert_eq!(
        active_action.headers()[auth::SESSION_EXPIRES_IN_HEADER],
        "3600"
    );

    // At minute 125 (past minute 115), active API mutations still succeed and slide again.
    fixture.clock.set_seconds(125 * 60);
    let write_res = send(
        &fixture.app,
        Request::put("/api/v1/market/depth-focus")
            .header(header::COOKIE, &cookie)
            .header(header::ORIGIN, ORIGIN)
            .header(CSRF_HEADER, &csrf)
            .header(header::CONTENT_TYPE, "application/json"),
        json!({"action":"set","instrument_id":"SYN-A.XTEST"}).to_string(),
    )
    .await;
    assert_eq!(write_res.status(), StatusCode::OK);
    assert_cookie_max_age(&write_res, 3600);
    assert_eq!(write_res.headers()[auth::SESSION_EXPIRES_IN_HEADER], "3600");
}

#[tokio::test]
async fn six_second_background_polling_expires_on_schedule_and_late_requests_cannot_revive() {
    let fixture = default_session_fixture();
    let (cookie, csrf) = login(&fixture.app, &fixture.admin).await;

    // Simulate continuous 6-second visible status polling from t=6s through t=3594s.
    for step in 1..600_u64 {
        let elapsed = step * 6;
        fixture.clock.set_seconds(elapsed);
        let (poll, _) = send_holder(
            &fixture.app,
            &fixture.listener,
            Request::post("/manage/production/action")
                .header(header::COOKIE, &cookie)
                .header(header::ORIGIN, ORIGIN)
                .header(CSRF_HEADER, &csrf)
                .header(header::CONTENT_TYPE, "application/json"),
            json!({"action":"status","args":{},"revision":"r1"}).to_string(),
            br#"{"status":{"theta":false}}"#,
        )
        .await;
        assert_eq!(poll.status(), StatusCode::OK, "t={elapsed}s");
        assert!(
            !poll.headers().contains_key(header::SET_COOKIE),
            "background status poll must not refresh session cookie at t={elapsed}s"
        );
        if step % 50 == 0 || step == 599 {
            let caps = send(
                &fixture.app,
                Request::get(CAPABILITIES).header(header::COOKIE, &cookie),
                Body::empty(),
            )
            .await;
            let body = response_json(caps).await;
            assert_eq!(body["subject"], "admin");
            assert_eq!(body["expires_in"], 3600 - elapsed);
        }
    }

    // Reach the exact 60-minute deadline (t=3600s): session expires strictly on the server.
    fixture.clock.set_seconds(3600);
    let expired_poll = send(
        &fixture.app,
        Request::post("/manage/production/action")
            .header(header::COOKIE, &cookie)
            .header(header::ORIGIN, ORIGIN)
            .header(CSRF_HEADER, &csrf)
            .header(header::CONTENT_TYPE, "application/json"),
        json!({"action":"status","args":{},"revision":"r1"}).to_string(),
    )
    .await;
    assert_eq!(expired_poll.status(), StatusCode::UNAUTHORIZED);
    assert_cookie_cleared(&expired_poll);

    // Late active requests (explicit PUT renewal, user-action flag, or mutations) cannot revive it.
    for late in [3600_u64, 3605] {
        fixture.clock.set_seconds(late);
        let late_renew = send(
            &fixture.app,
            Request::put(ADMIN_SESSION)
                .header(header::COOKIE, &cookie)
                .header(header::ORIGIN, ORIGIN)
                .header(CSRF_HEADER, &csrf),
            Body::empty(),
        )
        .await;
        assert_eq!(late_renew.status(), StatusCode::UNAUTHORIZED);
        assert_cookie_cleared(&late_renew);

        let late_write = send(
            &fixture.app,
            Request::put("/api/v1/market/depth-focus")
                .header(header::COOKIE, &cookie)
                .header(header::ORIGIN, ORIGIN)
                .header(CSRF_HEADER, &csrf)
                .header(auth::USER_ACTION_HEADER, "1")
                .header(header::CONTENT_TYPE, "application/json"),
            json!({"action":"clear"}).to_string(),
        )
        .await;
        assert_eq!(late_write.status(), StatusCode::UNAUTHORIZED);
        assert_cookie_cleared(&late_write);

        let late_holder = send(
            &fixture.app,
            Request::post("/manage/production/action")
                .header(header::COOKIE, &cookie)
                .header(header::ORIGIN, ORIGIN)
                .header(CSRF_HEADER, &csrf)
                .header(auth::USER_ACTION_HEADER, "1")
                .header(header::CONTENT_TYPE, "application/json"),
            json!({"action":"market-availability","args":{"symbol":"SYN"},"revision":"r1"})
                .to_string(),
        )
        .await;
        assert_eq!(late_holder.status(), StatusCode::UNAUTHORIZED);
        assert_cookie_cleared(&late_holder);
    }

    let caps_after = send(
        &fixture.app,
        Request::get(CAPABILITIES).header(header::COOKIE, &cookie),
        Body::empty(),
    )
    .await;
    assert_eq!(caps_after.status(), StatusCode::OK);
    assert_cookie_cleared(&caps_after);
    let caps_body = response_json(caps_after).await;
    assert_eq!(caps_body["subject"], "anonymous");
    assert!(caps_body.get("csrf_token").is_none());
    assert!(caps_body.get("expires_in").is_none());
}

#[tokio::test]
async fn logout_and_admin_token_rotation_or_removal_immediately_revoke_sessions() {
    let fixture = default_session_fixture();

    // 1. Explicit logout immediately invalidates the session and cannot be revived by PUT.
    let (cookie1, csrf1) = login(&fixture.app, &fixture.admin).await;
    let logout_res = send(
        &fixture.app,
        Request::delete(ADMIN_SESSION)
            .header(header::COOKIE, &cookie1)
            .header(header::ORIGIN, ORIGIN)
            .header(CSRF_HEADER, &csrf1),
        Body::empty(),
    )
    .await;
    assert_eq!(logout_res.status(), StatusCode::NO_CONTENT);
    assert_cookie_cleared(&logout_res);

    let revive_after_logout = send(
        &fixture.app,
        Request::put(ADMIN_SESSION)
            .header(header::COOKIE, &cookie1)
            .header(header::ORIGIN, ORIGIN)
            .header(CSRF_HEADER, &csrf1),
        Body::empty(),
    )
    .await;
    assert_eq!(revive_after_logout.status(), StatusCode::UNAUTHORIZED);
    assert_cookie_cleared(&revive_after_logout);

    // 2. Rotating WEB_ADMIN_TOKEN_FILE on disk immediately invalidates existing sessions & old bearer.
    let (cookie2, csrf2) = login(&fixture.app, &fixture.admin).await;
    fixture.clock.set_seconds(60);
    let rotated = Uuid::new_v4().to_string();
    std::fs::write(&fixture.token_path, format!("WEB_ADMIN_TOKEN={rotated}\n")).unwrap();

    let old_session_read = send(
        &fixture.app,
        Request::get(CATALOG).header(header::COOKIE, &cookie2),
        Body::empty(),
    )
    .await;
    assert_eq!(old_session_read.status(), StatusCode::UNAUTHORIZED);
    assert_cookie_cleared(&old_session_read);

    let old_session_renew = send(
        &fixture.app,
        Request::put(ADMIN_SESSION)
            .header(header::COOKIE, &cookie2)
            .header(header::ORIGIN, ORIGIN)
            .header(CSRF_HEADER, &csrf2),
        Body::empty(),
    )
    .await;
    assert_eq!(old_session_renew.status(), StatusCode::UNAUTHORIZED);
    assert_cookie_cleared(&old_session_renew);

    let old_bearer = send(
        &fixture.app,
        Request::post(ADMIN_SESSION)
            .header(header::AUTHORIZATION, fixture.admin.clone())
            .header(header::ORIGIN, ORIGIN),
        Body::empty(),
    )
    .await;
    assert_eq!(old_bearer.status(), StatusCode::UNAUTHORIZED);

    // The newly rotated bearer immediately works to establish a fresh session.
    let new_admin = HeaderValue::from_str(&format!("Bearer {rotated}")).unwrap();
    let (cookie3, csrf3) = login(&fixture.app, &new_admin).await;

    // 3. Removing the secret file revokes active sessions and clears the cookie.
    std::fs::remove_file(&fixture.token_path).unwrap();
    let after_remove = send(
        &fixture.app,
        Request::put(ADMIN_SESSION)
            .header(header::COOKIE, &cookie3)
            .header(header::ORIGIN, ORIGIN)
            .header(CSRF_HEADER, &csrf3),
        Body::empty(),
    )
    .await;
    assert_eq!(after_remove.status(), StatusCode::UNAUTHORIZED);
    assert_cookie_cleared(&after_remove);
}

#[tokio::test]
async fn admin_session_renewal_never_extends_or_enables_live_execution_grants() {
    let fixture = default_session_fixture();
    let (cookie, csrf) = login(&fixture.app, &fixture.admin).await;

    // Renew the management session at minute 55 and advance to minute 65.
    fixture.clock.set_seconds(55 * 60);
    let renewed = send(
        &fixture.app,
        Request::put(ADMIN_SESSION)
            .header(header::COOKIE, &cookie)
            .header(header::ORIGIN, ORIGIN)
            .header(CSRF_HEADER, &csrf),
        Body::empty(),
    )
    .await;
    assert_eq!(renewed.status(), StatusCode::OK);
    fixture.clock.set_seconds(65 * 60);

    // 1. Even with a freshly renewed admin session, browser-supplied live_grant is rejected.
    let grant_ref = "grant-live-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let confirmation = json!({
        "environment": "live",
        "masked_account_id": "entity_live",
        "capital": "100000",
        "risk_limits_digest": "a".repeat(64),
        "max_order_notional": "10000",
        "max_gross_exposure": "50000",
        "max_daily_loss": "1000",
        "max_drawdown_bps": "200",
        "live_grant_ref": grant_ref
    });
    let self_issued = send(
        &fixture.app,
        Request::post("/api/v1/execution/subaccounts/entity_live/mode")
            .header(header::COOKIE, &cookie)
            .header(header::ORIGIN, ORIGIN)
            .header(CSRF_HEADER, &csrf)
            .header("Idempotency-Key", "idem-live-self-grant")
            .header(header::CONTENT_TYPE, "application/json"),
        json!({
            "mode": "execution_enabled",
            "confirmation": confirmation,
            "live_grant": {
                "operator": "admin",
                "issued_ns": 1_700_000_000_000_000_000_i64,
                "ttl_ns": 3_600_000_000_000_i64
            }
        })
        .to_string(),
    )
    .await;
    assert_eq!(self_issued.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        response_json(self_issued).await["error"]["code"],
        "host_grant_required"
    );

    // 2. When the host's temporary Live grant has expired (expiresNs in the past),
    // the renewed admin session still cannot enable Live execution.
    let expired_host_channels = br#"{"status":{"channels":{"live":{
        "targetAccountId":"entity_live",
        "configured":true,
        "armed":true,
        "simulated":false,
        "entities":[{"id":"entity_live"}],
        "liveGrant":{
            "accountId":"entity_live",
            "reference":"grant-live-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "issuedNs":"1700000000000000000",
            "expiresNs":"1700003600000000000"
        }
    }}}}"#;
    let (expired_grant_res, host_check) = send_holder(
        &fixture.app,
        &fixture.listener,
        Request::post("/api/v1/execution/subaccounts/entity_live/mode")
            .header(header::COOKIE, &cookie)
            .header(header::ORIGIN, ORIGIN)
            .header(CSRF_HEADER, &csrf)
            .header("Idempotency-Key", "idem-live-expired-host-grant")
            .header(header::CONTENT_TYPE, "application/json"),
        json!({
            "mode": "execution_enabled",
            "confirmation": confirmation
        })
        .to_string(),
        expired_host_channels,
    )
    .await;
    assert_eq!(host_check["action"], "status");
    assert_eq!(expired_grant_res.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        response_json(expired_grant_res).await["error"]["code"],
        "host_channel_mismatch"
    );
}

#[tokio::test]
async fn user_action_header_requires_csrf_and_host_auth_rejection_revokes_session() {
    let fixture = default_session_fixture();
    let (cookie, csrf) = login(&fixture.app, &fixture.admin).await;
    fixture.clock.set_seconds(50 * 60);

    // X-Fertile-User-Action on a GET without CSRF/Origin is rejected and does not slide expiry.
    let missing_csrf = send(
        &fixture.app,
        Request::get(CATALOG)
            .header(header::COOKIE, &cookie)
            .header(header::ORIGIN, ORIGIN)
            .header(auth::USER_ACTION_HEADER, "1"),
        Body::empty(),
    )
    .await;
    assert_eq!(missing_csrf.status(), StatusCode::FORBIDDEN);
    assert!(!missing_csrf.headers().contains_key(header::SET_COOKIE));

    // Manual user-triggered status refresh (with X-Fertile-User-Action + CSRF) DOES slide expiry.
    let (manual_refresh, _) = send_holder(
        &fixture.app,
        &fixture.listener,
        Request::post("/manage/production/action")
            .header(header::COOKIE, &cookie)
            .header(header::ORIGIN, ORIGIN)
            .header(CSRF_HEADER, &csrf)
            .header(auth::USER_ACTION_HEADER, "1")
            .header(header::CONTENT_TYPE, "application/json"),
        json!({"action":"status","args":{},"revision":"r1"}).to_string(),
        br#"{"status":{"theta":false}}"#,
    )
    .await;
    assert_eq!(manual_refresh.status(), StatusCode::OK);
    assert_cookie_max_age(&manual_refresh, 3600);
    assert_eq!(
        manual_refresh.headers()[auth::SESSION_EXPIRES_IN_HEADER],
        "3600"
    );

    // Host reporting {"error":"auth"} on unconfirmed status revokes the Web session and clears cookie.
    let (host_denied, _) = send_holder(
        &fixture.app,
        &fixture.listener,
        Request::post("/manage/production/action")
            .header(header::COOKIE, &cookie)
            .header(header::ORIGIN, ORIGIN)
            .header(CSRF_HEADER, &csrf)
            .header(header::CONTENT_TYPE, "application/json"),
        json!({"action":"status","args":{},"revision":"r1"}).to_string(),
        br#"{"error":"auth"}"#,
    )
    .await;
    assert_eq!(host_denied.status(), StatusCode::UNAUTHORIZED);
    assert_cookie_cleared(&host_denied);

    let after = send(
        &fixture.app,
        Request::get(CATALOG).header(header::COOKIE, &cookie),
        Body::empty(),
    )
    .await;
    assert_eq!(after.status(), StatusCode::UNAUTHORIZED);
}
