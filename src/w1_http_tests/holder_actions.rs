use super::*;
use crate::holder;
use std::{
    os::unix::fs::PermissionsExt,
    sync::atomic::{AtomicU64, Ordering},
    time::Instant,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const HOLDER_ACTION: &str = "/manage/production/action";

struct TestClock {
    base: Instant,
    offset_seconds: AtomicU64,
}

impl TestClock {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            base: Instant::now(),
            offset_seconds: AtomicU64::new(0),
        })
    }

    fn now(&self) -> Instant {
        self.base + Duration::from_secs(self.offset_seconds.load(Ordering::SeqCst))
    }

    fn set_seconds(&self, seconds: u64) {
        self.offset_seconds.store(seconds, Ordering::SeqCst);
    }
}

struct HolderRig {
    app: Router,
    admin: HeaderValue,
    clock: Arc<TestClock>,
    listener: tokio::net::UnixListener,
    _dir: tempfile::TempDir,
}

fn holder_rig() -> HolderRig {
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
    config.security.max_requests = 128;
    config.server.max_body_bytes = 256 * 1024;
    config.paths.static_root = dir.path().join("static");
    std::fs::create_dir(&config.paths.static_root).unwrap();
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
    config.database.url = format!(
        "postgresql://localhost/web_holder_actions?host={}",
        dir.path().display()
    );
    let clock = TestClock::new();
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
    HolderRig {
        app: router(state),
        admin,
        clock,
        listener,
        _dir: dir,
    }
}

async fn login(rig: &HolderRig) -> (String, String) {
    let response = send(
        &rig.app,
        Request::post(ADMIN_SESSION)
            .header(header::AUTHORIZATION, rig.admin.clone())
            .header(header::ORIGIN, ORIGIN),
        Body::empty(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let cookie = response.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let body = response_json(response).await;
    let csrf = body["csrf_token"].as_str().unwrap().to_owned();
    (cookie, csrf)
}

async fn forward_to_mock_host(
    rig: &HolderRig,
    builder: Builder,
    body: String,
    host_reply: Value,
) -> (Response, Value, String) {
    let reply_bytes = serde_json::to_vec(&host_reply).unwrap();
    let host = async {
        let (mut stream, _) = rig.listener.accept().await.unwrap();
        let mut raw = String::new();
        stream.read_to_string(&mut raw).await.unwrap();
        let packet: Value = serde_json::from_str(&raw).unwrap();
        stream.write_all(&reply_bytes).await.unwrap();
        (packet, raw)
    };
    let (response, (packet, raw)) = tokio::time::timeout(Duration::from_secs(4), async {
        tokio::join!(send(&rig.app, builder, body), host)
    })
    .await
    .unwrap();
    (response, packet, raw)
}

#[tokio::test]
async fn all_new_production_holder_actions_forward_over_unix_socket_and_read_back_status() {
    let rig = holder_rig();
    let (cookie, csrf) = login(&rig).await;

    let cases: &[(&str, Value, Option<&str>, Value)] = &[
        (
            "enable-channel-authorization",
            json!({
                "channel": "live",
                "account": "syn-entity-live",
                "confirm": "LIVE",
                "key": "syn-secondary-key"
            }),
            None,
            json!({
                "status": {"channels": {"live": {"authorized": true, "persistent": true}}},
                "channelAuthorization": {"channel": "live", "authorized": true, "persistent": true}
            }),
        ),
        (
            "disable-channel-authorization",
            json!({"channel": "live"}),
            None,
            json!({
                "status": {"channels": {"live": {"authorized": false, "persistent": false}}},
                "channelAuthorization": {"channel": "live", "authorized": false}
            }),
        ),
        (
            "drive-export",
            json!({}),
            Some("syn-secondary-key"),
            json!({
                "status": {"drive": true},
                "export": {"kind": "synthetic_rclone_export", "remote": "syn_drive"}
            }),
        ),
        (
            "drive-discover",
            json!({}),
            None,
            json!({"status": {"drive": true}, "layout": {"root": "syn-root"}}),
        ),
        (
            "drive-confirm-root",
            json!({"confirmed": true}),
            None,
            json!({"status": {"migration": {"rootConfirmationRequired": false}}, "confirmed": true}),
        ),
        (
            "migration-probe",
            json!({}),
            None,
            json!({"status": {"migration": {"remoteProbed": true}}, "migrationProbe": {"probed": true}}),
        ),
        (
            "takeover-verify",
            json!({}),
            None,
            json!({"status": {"drive": true}, "takeover": {"restored": ["plain"], "blocked_reasons": []}}),
        ),
        (
            "drive-migration-preflight",
            json!({}),
            None,
            json!({"status": {"drive": true}, "driveFormatPreflight": {"state": "ready", "remote_writes_performed": 0}}),
        ),
        (
            "drive-migration-status",
            json!({}),
            None,
            json!({"status": {"drive": true}, "driveFormatState": {"state": "pending_unlock"}}),
        ),
        (
            "age-bind",
            json!({"recipient": "syn-age-public-recipient"}),
            Some("syn-secondary-key"),
            json!({"status": {"migration": {"pageMode": "bound_auto_backup"}}, "migrationBind": {"bound": true}}),
        ),
        (
            "age-rotate",
            json!({"recipient": "syn-age-public-recipient-next", "confirm": true}),
            Some("syn-secondary-key"),
            json!({"status": {"migration": {"generation": 2}}, "migrationBind": {"rotated": true}}),
        ),
        (
            "age-unlock-preview",
            json!({"identity": "syn-age-identity-placeholder"}),
            None,
            json!({"status": {"migration": {"pageMode": "unlock_restore"}}, "preview": {"ticket": "syn-ticket-001", "existing_config_present": false}}),
        ),
        (
            "age-unlock-apply",
            json!({"ticket": "syn-ticket-001", "confirm_overwrite": false}),
            Some("syn-secondary-key"),
            json!({"status": {"migration": {"verificationState": "decrypt_restore_verified"}}, "unlock": {"restored": true}}),
        ),
        (
            "age-retry-sync",
            json!({}),
            None,
            json!({"status": {"migration": {"syncState": "active"}}, "sync": {"synced": true}}),
        ),
        (
            "plain-config-save",
            json!({"value": {"storage_budget": {"budget_gib": 32}}}),
            Some("syn-secondary-key"),
            json!({"status": {"migration": {"syncState": "active"}}, "plainConfig": {"saved": true}}),
        ),
        (
            "catalog-restore",
            json!({}),
            Some("syn-secondary-key"),
            json!({"status": {"catalog": {"restored": true}}, "restore": {"status": "restored", "restored": 4}}),
        ),
        (
            "catalog-sync",
            json!({}),
            Some("syn-secondary-key"),
            json!({"status": {"catalog": {"synced": true}}, "sync": {"status": "synced"}}),
        ),
        (
            "external-source-toggle",
            json!({"source": "syn-source", "paused": true}),
            Some("syn-secondary-key"),
            json!({"status": {"external_source_paused": ["syn-source"]}}),
        ),
        (
            "migrate-history-plaintext",
            json!({"target_primary": "databento", "limit": 2}),
            Some("syn-secondary-key"),
            json!({"status": {"migration": {"legacyPlaintextMigrated": true}}, "migration": {"migrated": 2, "failed": 0}}),
        ),
        (
            "source-switch-preview",
            json!({"asset": "equity", "source": "databento"}),
            None,
            json!({"status": {"drive": true}, "preview": {"changed": false}}),
        ),
    ];

    for (action_name, args, confirmation, host_reply) in cases {
        assert!(holder::supported(action_name), "{action_name}");
        let mut req_body = json!({
            "action": action_name,
            "args": args,
            "revision": "rev-syn-1",
        });
        if let Some(conf) = confirmation {
            req_body["confirmation"] = json!(conf);
        }
        let builder = Request::post(HOLDER_ACTION)
            .header(header::COOKIE, &cookie)
            .header(header::ORIGIN, ORIGIN)
            .header(CSRF_HEADER, &csrf)
            .header(header::CONTENT_TYPE, "application/json");
        let (response, packet, raw_sent) =
            forward_to_mock_host(&rig, builder, req_body.to_string(), host_reply.clone()).await;
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "action {action_name} should succeed"
        );
        assert_no_store(&response);
        assert_eq!(packet["action"], *action_name);
        assert_eq!(packet["args"], *args);
        assert_eq!(packet["revision"], "rev-syn-1");
        assert_eq!(packet["binding"].as_str().unwrap().len(), 64);
        assert!(
            !raw_sent.contains(&cookie) && !raw_sent.contains(&csrf),
            "raw host payload for {action_name} must not leak cookie or csrf"
        );
        match confirmation {
            Some(conf) => assert_eq!(packet["confirmation"], *conf),
            None => assert!(packet["confirmation"].is_null(), "{action_name}"),
        }
        let body = response_json(response).await;
        assert_eq!(
            body, *host_reply,
            "status readback mismatch for {action_name}"
        );
    }
}

#[tokio::test]
async fn holder_actions_reject_guests_csrf_unknown_and_missing_secondary_confirmation() {
    let rig = holder_rig();
    let (cookie, csrf) = login(&rig).await;

    let base_post =
        || Request::post(HOLDER_ACTION).header(header::CONTENT_TYPE, "application/json");

    // 1. Unknown and retired actions return HTTP 400 with Cache-Control: no-store.
    for unknown in [
        "unknown-action",
        "ibkr",
        "orders",
        "login",
        "logout",
        "renew",
    ] {
        assert!(!holder::supported(unknown));
        let res = send(
            &rig.app,
            base_post()
                .header(header::COOKIE, &cookie)
                .header(header::ORIGIN, ORIGIN)
                .header(CSRF_HEADER, &csrf),
            json!({"action": unknown, "args": {}, "revision": "r1"}).to_string(),
        )
        .await;
        assert_eq!(res.status(), StatusCode::BAD_REQUEST, "{unknown}");
        assert_no_store(&res);
        assert_eq!(response_json(res).await["error"], "invalid");
    }

    // 2. Guest, Bearer-only, missing CSRF, wrong CSRF, missing Origin, and cross-site Origin are rejected.
    let disable_body =
        json!({"action": "disable-channel-authorization", "args": {"channel": "live"}, "revision": "r1"})
            .to_string();
    let rejected_requests = [
        (
            "guest",
            base_post().header(header::ORIGIN, ORIGIN),
            StatusCode::UNAUTHORIZED,
        ),
        (
            "bearer-only",
            base_post()
                .header(header::ORIGIN, ORIGIN)
                .header(header::AUTHORIZATION, rig.admin.clone()),
            StatusCode::FORBIDDEN,
        ),
        (
            "missing-csrf",
            base_post()
                .header(header::COOKIE, &cookie)
                .header(header::ORIGIN, ORIGIN),
            StatusCode::FORBIDDEN,
        ),
        (
            "wrong-csrf",
            base_post()
                .header(header::COOKIE, &cookie)
                .header(header::ORIGIN, ORIGIN)
                .header(CSRF_HEADER, "wrong-csrf-token"),
            StatusCode::FORBIDDEN,
        ),
        (
            "missing-origin",
            base_post()
                .header(header::COOKIE, &cookie)
                .header(CSRF_HEADER, &csrf),
            StatusCode::FORBIDDEN,
        ),
        (
            "cross-origin",
            base_post()
                .header(header::COOKIE, &cookie)
                .header(header::ORIGIN, "https://untrusted.example.test")
                .header(CSRF_HEADER, &csrf),
            StatusCode::FORBIDDEN,
        ),
    ];
    for (label, builder, expected_status) in rejected_requests {
        let res = send(&rig.app, builder, disable_body.clone()).await;
        assert_eq!(res.status(), expected_status, "{label}");
        assert_no_store(&res);
    }

    // 3. Sensitive actions without valid secondary confirmation are rejected with 401 before touching holder.sock.
    rig.clock.set_seconds(120);
    for sensitive_action in [
        "drive-export",
        "age-bind",
        "age-rotate",
        "age-unlock-apply",
        "catalog-restore",
        "catalog-sync",
        "external-source-toggle",
        "migrate-history-plaintext",
        "plain-config-save",
    ] {
        for bad_payload in [
            json!({"action": sensitive_action, "args": {}, "revision": "r1"}),
            json!({"action": sensitive_action, "args": {}, "revision": "r1", "confirmation": ""}),
            json!({"action": sensitive_action, "args": {}, "revision": "r1", "confirmation": "x".repeat(1025)}),
        ] {
            let res = send(
                &rig.app,
                base_post()
                    .header(header::COOKIE, &cookie)
                    .header(header::ORIGIN, ORIGIN)
                    .header(CSRF_HEADER, &csrf),
                bad_payload.to_string(),
            )
            .await;
            assert_eq!(res.status(), StatusCode::UNAUTHORIZED, "{sensitive_action}");
            assert_no_store(&res);
            assert!(
                !res.headers().contains_key(header::SET_COOKIE),
                "rejected sensitive action {sensitive_action} must not renew or clear active cookie"
            );
            assert_eq!(response_json(res).await["error"], "auth");
        }
    }

    // 4. enable-channel-authorization & arm-channel-orders require non-empty args.key.
    for keyed_action in ["enable-channel-authorization", "arm-channel-orders"] {
        for bad_args in [
            json!({"channel": "live", "account": "syn", "confirm": "LIVE"}),
            json!({"channel": "live", "account": "syn", "confirm": "LIVE", "key": ""}),
        ] {
            let res = send(
                &rig.app,
                base_post()
                    .header(header::COOKIE, &cookie)
                    .header(header::ORIGIN, ORIGIN)
                    .header(CSRF_HEADER, &csrf),
                json!({"action": keyed_action, "args": bad_args, "revision": "r1"}).to_string(),
            )
            .await;
            assert_eq!(res.status(), StatusCode::UNAUTHORIZED, "{keyed_action}");
            assert_no_store(&res);
            assert_eq!(response_json(res).await["error"], "auth");
        }
    }

    // 5. Non-sensitive actions reject an unexpected confirmation field (matches host_holder.py).
    for non_sensitive in [
        "disable-channel-authorization",
        "drive-confirm-root",
        "age-unlock-preview",
        "drive-migration-preflight",
        "drive-migration-status",
    ] {
        let res = send(
            &rig.app,
            base_post()
                .header(header::COOKIE, &cookie)
                .header(header::ORIGIN, ORIGIN)
                .header(CSRF_HEADER, &csrf),
            json!({
                "action": non_sensitive,
                "args": {},
                "revision": "r1",
                "confirmation": "unexpected"
            })
            .to_string(),
        )
        .await;
        assert_eq!(res.status(), StatusCode::BAD_REQUEST, "{non_sensitive}");
        assert_no_store(&res);
        assert_eq!(response_json(res).await["error"], "invalid");
    }

    // 6. Oversized payload (> 128 KiB) is rejected with Cache-Control: no-store.
    let huge = json!({
        "action": "plain-config-save",
        "args": {"value": "a".repeat(132 * 1024)},
        "revision": "r1",
        "confirmation": "syn-key"
    })
    .to_string();
    let res = send(
        &rig.app,
        base_post()
            .header(header::COOKIE, &cookie)
            .header(header::ORIGIN, ORIGIN)
            .header(CSRF_HEADER, &csrf),
        huge,
    )
    .await;
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    assert_no_store(&res);

    // 7. Session is still alive after rejected secondary-auth checks (not prematurely revoked).
    let caps = send(
        &rig.app,
        Request::get(CAPABILITIES).header(header::COOKIE, &cookie),
        Body::empty(),
    )
    .await;
    assert_eq!(caps.status(), StatusCode::OK);
    let caps_body = response_json(caps).await;
    assert_eq!(caps_body["subject"], "admin");
    assert_eq!(caps_body["expires_in"], 3600 - 120);
}

#[tokio::test]
async fn passive_migration_reads_do_not_renew_while_active_writes_slide_session() {
    let rig = holder_rig();
    let (cookie, csrf) = login(&rig).await;

    // Advance 600s (remaining 3000s): passive reads must NOT slide expiry by default or with background poll header.
    rig.clock.set_seconds(600);
    for (action_name, extra_bg_header) in [
        ("status", false),
        ("research-status", false),
        ("drive-migration-preflight", false),
        ("drive-migration-status", false),
        ("drive-migration-preflight", true),
        ("drive-migration-status", true),
    ] {
        let mut builder = Request::post(HOLDER_ACTION)
            .header(header::COOKIE, &cookie)
            .header(header::ORIGIN, ORIGIN)
            .header(CSRF_HEADER, &csrf)
            .header(header::CONTENT_TYPE, "application/json");
        if extra_bg_header {
            builder = builder.header(auth::BACKGROUND_POLL_HEADER, "1");
        }
        let (res, _, _) = forward_to_mock_host(
            &rig,
            builder,
            json!({"action": action_name, "args": {}, "revision": "r1"}).to_string(),
            json!({"status": {"drive": true}}),
        )
        .await;
        assert_eq!(res.status(), StatusCode::OK, "{action_name}");
        assert_no_store(&res);
        assert!(
            !res.headers().contains_key(header::SET_COOKIE),
            "passive read {action_name} (bg={extra_bg_header}) must not renew session"
        );
        assert!(
            !res.headers().contains_key(auth::SESSION_EXPIRES_IN_HEADER),
            "passive read {action_name} must not emit renewed expiry header"
        );
    }

    let caps = response_json(
        send(
            &rig.app,
            Request::get(CAPABILITIES).header(header::COOKIE, &cookie),
            Body::empty(),
        )
        .await,
    )
    .await;
    assert_eq!(caps["expires_in"], 3000);

    // Explicit user-triggered passive read DOES renew session when not flagged as background poll.
    let (manual_status, _, _) = forward_to_mock_host(
        &rig,
        Request::post(HOLDER_ACTION)
            .header(header::COOKIE, &cookie)
            .header(header::ORIGIN, ORIGIN)
            .header(CSRF_HEADER, &csrf)
            .header(auth::USER_ACTION_HEADER, "1")
            .header(header::CONTENT_TYPE, "application/json"),
        json!({"action": "drive-migration-status", "args": {}, "revision": "r1"}).to_string(),
        json!({"status": {"drive": true}, "driveFormatState": {"state": "ready"}}),
    )
    .await;
    assert_eq!(manual_status.status(), StatusCode::OK);
    assert_no_store(&manual_status);
    assert_eq!(
        manual_status.headers()[auth::SESSION_EXPIRES_IN_HEADER],
        "3600"
    );

    // Advance to t=1200s (remaining 3000s): active write disable-channel-authorization slides expiry back to 3600s.
    rig.clock.set_seconds(1200);
    let (disable_res, packet, _) = forward_to_mock_host(
        &rig,
        Request::post(HOLDER_ACTION)
            .header(header::COOKIE, &cookie)
            .header(header::ORIGIN, ORIGIN)
            .header(CSRF_HEADER, &csrf)
            .header(header::CONTENT_TYPE, "application/json"),
        json!({"action": "disable-channel-authorization", "args": {"channel": "live"}, "revision": "r1"})
            .to_string(),
        json!({"status": {"channels": {"live": {"authorized": false}}}}),
    )
    .await;
    assert_eq!(disable_res.status(), StatusCode::OK);
    assert_no_store(&disable_res);
    assert_eq!(packet["action"], "disable-channel-authorization");
    assert!(disable_res.headers().contains_key(header::SET_COOKIE));
    assert_eq!(
        disable_res.headers()[auth::SESSION_EXPIRES_IN_HEADER],
        "3600"
    );

    // Advance to t=1800s: host returning {"error":"auth"} on sensitive drive-export returns 401
    // with Cache-Control: no-store WITHOUT revoking the holder cookie session.
    rig.clock.set_seconds(1800);
    let (bad_key_res, _, _) = forward_to_mock_host(
        &rig,
        Request::post(HOLDER_ACTION)
            .header(header::COOKIE, &cookie)
            .header(header::ORIGIN, ORIGIN)
            .header(CSRF_HEADER, &csrf)
            .header(header::CONTENT_TYPE, "application/json"),
        json!({
            "action": "drive-export",
            "args": {},
            "revision": "r1",
            "confirmation": "wrong-admin-key"
        })
        .to_string(),
        json!({"error": "auth"}),
    )
    .await;
    assert_eq!(bad_key_res.status(), StatusCode::UNAUTHORIZED);
    assert_no_store(&bad_key_res);
    assert!(
        !bad_key_res.headers().contains_key(header::SET_COOKIE),
        "failed secondary confirmation should not revoke an active holder session"
    );
    let still_valid = send(
        &rig.app,
        Request::get(CAPABILITIES).header(header::COOKIE, &cookie),
        Body::empty(),
    )
    .await;
    assert_eq!(still_valid.status(), StatusCode::OK);
}
