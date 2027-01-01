use super::*;
use crate::{auth::WriteAccess, config::Settings, database::Database, finance::Finance, router};
use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::{Path, Query},
    http::{HeaderValue, Request, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use chrono::Utc;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs::OpenOptions,
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::Path as FsPath,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::net::UnixListener;
use tower::ServiceExt;

const TEST_DIGEST: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const TEST_AS_OF_MS: i64 = 1_776_000_000_000;
const TEST_ORIGIN: &str = "https://web.example.test";

fn entity_template(
    account_id: &str,
    environment: &str,
    live_authorized: bool,
    live_grant_persistent: Option<bool>,
    live_grant_mode: Option<&str>,
    live_grant_expires_ns: Option<i64>,
    block_reasons: Vec<&str>,
) -> Value {
    let mut entity = json!({
        "account_id": account_id,
        "environment": environment,
        "currency": "USD",
        "portfolio_mode": "netting",
        "connection": {
            "venue": "ibkr",
            "state": "connected",
            "read_only_market_gateway": true,
            "preflight_passed": true,
            "preflight_digest": TEST_DIGEST
        },
        "verified_capital": "100000.00",
        "allocated_capital": "0",
        "unallocated_cash": "100000.00",
        "entity_cash": "100000.00",
        "reserved_cash": "0",
        "cost_basis": "0",
        "equity": "100000.00",
        "equity_peak": "100000.00",
        "realized_pnl": "0",
        "unrealized_pnl": "0",
        "fees_paid": "0",
        "execution_mode": "disabled",
        "execution_enabled": false,
        "live_authorized": live_authorized,
        "live_grant_expires_ns": live_grant_expires_ns,
        "block_reasons": block_reasons,
        "risk_profile": {
            "risk_profile_id": "parent_strict",
            "version": 1,
            "digest": TEST_DIGEST,
            "max_order_notional": "20000",
            "max_gross_exposure": "80000",
            "max_daily_buy_notional": "80000",
            "max_daily_orders": 50,
            "max_daily_loss": "5000",
            "max_drawdown_bps": "500",
            "max_quote_age_ns": 3_000_000_000_i64,
            "max_signal_age_ns": 30_000_000_000_i64,
            "max_symbol_notional": "20000",
            "max_symbol_weight": null,
            "emergency_disabled": false
        },
        "risk_utilization": {
            "daily_buy_notional_used": "0",
            "daily_orders_used": 0,
            "gross_exposure": "0",
            "max_daily_buy_notional": "80000",
            "max_gross_exposure": "80000",
            "current_drawdown_bps": "0",
            "max_drawdown_bps": "500"
        },
        "reconciliation": {
            "clean": true,
            "invariant_holds": true,
            "reason": null,
            "external_quarantined": false,
            "quarantined_symbols": [],
            "external_unassigned_cash": "0",
            "external_unassigned_cost_basis": "0",
            "external_unassigned_positions": {}
        },
        "active_fences": [],
        "sub_accounts": []
    });
    if let Some(p) = live_grant_persistent {
        entity["live_grant_persistent"] = json!(p);
    }
    if let Some(m) = live_grant_mode {
        entity["live_grant_mode"] = json!(m);
    }
    entity
}

fn detail_wrap(entity: Value) -> Value {
    let empty_bucket = |name: &str, status: &str, reasons: Value| {
        json!({
            "venue_bucket": name,
            "completeness_status": status,
            "counts_toward_realized_pnl": false,
            "event_count": 0,
            "filled_event_count": 0,
            "total_filled_shares_abs": 0,
            "known_fees": null,
            "net_realized_pnl": null,
            "unrealized_pnl": null,
            "unknown_reasons": reasons
        })
    };
    json!({
        "entity": entity,
        "open_orders": [],
        "active_reservations": [],
        "recent_fills": [],
        "risk_block_history": [],
        "attribution": {
            "signal_hypothetical": empty_bucket("signal_hypothetical", "hypothetical_unfilled", json!(["unfilled_signal_only"])),
            "backtest": empty_bucket("backtest", "empty", json!([])),
            "simulation": empty_bucket("simulation", "empty", json!([])),
            "paper": empty_bucket("paper", "empty", json!([])),
            "live": empty_bucket("live", "empty", json!([]))
        }
    })
}

fn valid_wire(val: &Value) -> bool {
    serde_json::from_value::<WireEntityAccountView>(val.clone())
        .is_ok_and(|wire| validate_wire_entity_view(&wire))
}

#[test]
fn live_grant_extension_validation_accepts_valid_states_and_rejects_contradictions() {
    let future_ns = Utc::now().timestamp_nanos_opt().unwrap() + 3600 * 1_000_000_000_i64;

    // Valid states
    let persistent = entity_template(
        "live_main",
        "live",
        true,
        Some(true),
        Some("persistent"),
        None,
        vec![],
    );
    let temporary = entity_template(
        "live_temp",
        "live",
        true,
        Some(false),
        Some("temporary"),
        Some(future_ns),
        vec![],
    );
    let none_live = entity_template(
        "live_off",
        "live",
        false,
        Some(false),
        Some("none"),
        None,
        vec![
            "live_authorization_expired",
            "live_authorization_account_changed",
            "live_authorization_profile_changed",
            "reconcile_open_orders_required",
        ],
    );
    let none_paper = entity_template(
        "paper_main",
        "paper",
        false,
        Some(false),
        Some("none"),
        None,
        vec![],
    );
    let legacy = entity_template(
        "live_legacy",
        "live",
        true,
        None,
        None,
        Some(future_ns),
        vec![],
    );

    for (label, entity) in [
        ("persistent", &persistent),
        ("temporary", &temporary),
        ("none_live", &none_live),
        ("none_paper", &none_paper),
        ("legacy", &legacy),
    ] {
        let wire: WireEntityAccountView = serde_json::from_value(entity.clone()).unwrap();
        assert!(validate_wire_entity_view(&wire), "{label}");
        let round = serde_json::to_value(&wire).unwrap();
        if label == "legacy" {
            assert!(round.get("live_grant_persistent").is_none());
            assert!(round.get("live_grant_mode").is_none());
        } else {
            assert_eq!(
                round["live_grant_persistent"],
                entity["live_grant_persistent"]
            );
            assert_eq!(round["live_grant_mode"], entity["live_grant_mode"]);
        }
    }

    // Contradictions MUST fail validation -> 502
    let cases = [
        // persistent mode with persistent=false
        entity_template(
            "live_bad",
            "live",
            true,
            Some(false),
            Some("persistent"),
            None,
            vec![],
        ),
        // persistent mode with non-null expires_ns
        entity_template(
            "live_bad",
            "live",
            true,
            Some(true),
            Some("persistent"),
            Some(future_ns),
            vec![],
        ),
        // persistent mode with live_authorized=false
        entity_template(
            "live_bad",
            "live",
            false,
            Some(true),
            Some("persistent"),
            None,
            vec![],
        ),
        // persistent mode on Paper environment
        entity_template(
            "paper_bad",
            "paper",
            true,
            Some(true),
            Some("persistent"),
            None,
            vec![],
        ),
        // temporary mode with persistent=true
        entity_template(
            "live_bad",
            "live",
            true,
            Some(true),
            Some("temporary"),
            Some(future_ns),
            vec![],
        ),
        // temporary mode without expires_ns
        entity_template(
            "live_bad",
            "live",
            true,
            Some(false),
            Some("temporary"),
            None,
            vec![],
        ),
        // none mode with live_authorized=true
        entity_template(
            "live_bad",
            "live",
            true,
            Some(false),
            Some("none"),
            None,
            vec![],
        ),
        // none mode with persistent=true
        entity_template(
            "live_bad",
            "live",
            false,
            Some(true),
            Some("none"),
            None,
            vec![],
        ),
        // unknown mode value
        entity_template(
            "live_bad",
            "live",
            true,
            Some(true),
            Some("forever"),
            None,
            vec![],
        ),
        // torn payload: persistent present without mode
        entity_template("live_bad", "live", true, Some(true), None, None, vec![]),
        // torn payload: mode present without persistent
        entity_template(
            "live_bad",
            "live",
            true,
            None,
            Some("persistent"),
            None,
            vec![],
        ),
    ];
    for (idx, bad) in cases.iter().enumerate() {
        assert!(!valid_wire(bad), "case {idx} should be rejected");
    }
}

#[test]
fn confirmed_host_channel_supports_persistent_over_8h_without_upgrading_temporary() {
    let issued_ns = 1_799_000_000_000_000_000_i64;
    let now_after_24h = issued_ns + 24 * 3600 * 1_000_000_000_i64;
    let grant_ref = "grant-live-bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    let mut persistent_channels = json!({
        "live": {
            "targetAccountId": "live-a",
            "configured": true,
            "armed": true,
            "simulated": false,
            "entities": [{"id": "live-a"}],
            "liveGrant": {
                "accountId": "live-a",
                "reference": grant_ref,
                "issuedNs": issued_ns.to_string(),
                "persistent": true,
                "expiresNs": null
            }
        },
        "paper": {
            "targetAccountId": "paper-a",
            "configured": true,
            "armed": true,
            "simulated": false,
            "entities": [{"id": "paper-a"}]
        }
    });

    let mut conf: ExecutionModeConfirmation = serde_json::from_value(json!({
        "environment": "live",
        "masked_account_id": "live-a",
        "capital": "100",
        "risk_limits_digest": TEST_DIGEST,
        "max_order_notional": "1",
        "max_gross_exposure": "10",
        "max_daily_loss": "1",
        "max_drawdown_bps": "25",
        "live_grant_ref": grant_ref
    }))
    .unwrap();

    // Persistent host grant remains valid > 8 hours later without expires_ns.
    assert!(confirmed_host_channel(
        &persistent_channels,
        "live-a",
        &mut conf,
        now_after_24h
    ));
    assert_eq!(conf.persistent, Some(true));
    assert_eq!(conf.expires_ns, None);

    // Reject if caller passes expires_ns or persistent: false against a persistent host grant.
    let mut bad_exp = conf.clone();
    bad_exp.expires_ns = Some(now_after_24h + 1_000_000_000);
    assert!(!confirmed_host_channel(
        &persistent_channels,
        "live-a",
        &mut bad_exp,
        now_after_24h
    ));
    let mut bad_flag = conf.clone();
    bad_flag.persistent = Some(false);
    assert!(!confirmed_host_channel(
        &persistent_channels,
        "live-a",
        &mut bad_flag,
        now_after_24h
    ));

    // Temporary host grant MUST NOT be silently upgraded to persistent.
    let temp_expiry = issued_ns + 3600 * 1_000_000_000_i64;
    persistent_channels["live"]["liveGrant"] = json!({
        "accountId": "live-a",
        "reference": grant_ref,
        "issuedNs": issued_ns.to_string(),
        "persistent": false,
        "expiresNs": temp_expiry.to_string()
    });
    let mut upgrade_attempt = conf.clone();
    upgrade_attempt.persistent = Some(true);
    assert!(!confirmed_host_channel(
        &persistent_channels,
        "live-a",
        &mut upgrade_attempt,
        issued_ns + 60_000_000_000
    ));

    // Paper confirmation cannot carry persistent flag.
    let mut paper_conf = conf;
    paper_conf.environment = "paper".into();
    paper_conf.masked_account_id = "paper-a".into();
    paper_conf.live_grant_ref = None;
    paper_conf.persistent = Some(true);
    assert!(!confirmed_host_channel(
        &persistent_channels,
        "paper-a",
        &mut paper_conf,
        now_after_24h
    ));
}

#[derive(Clone)]
struct MockAuthFinance {
    entities: Arc<Mutex<HashMap<String, Value>>>,
    captured_mode_bodies: Arc<Mutex<Vec<Value>>>,
    force_silent_upgrade: Arc<Mutex<bool>>,
    force_reconcile_conflict: Arc<Mutex<bool>>,
}

async fn mock_overview(
    axum::extract::State(st): axum::extract::State<MockAuthFinance>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let guard = st.entities.lock().unwrap();
    let mut list: Vec<Value> = guard
        .values()
        .filter(|e| {
            q.get("account")
                .is_none_or(|a| e["account_id"].as_str() == Some(a.as_str()))
                && q.get("environment")
                    .is_none_or(|env| e["environment"].as_str() == Some(env.as_str()))
        })
        .cloned()
        .collect();
    list.sort_by(|a, b| {
        a["account_id"]
            .as_str()
            .unwrap_or_default()
            .cmp(b["account_id"].as_str().unwrap_or_default())
    });
    Json(json!({
        "state": if list.is_empty() { "unconfigured" } else { "available" },
        "generated_ms": TEST_AS_OF_MS,
        "global_fence": null,
        "entities": list
    }))
    .into_response()
}

async fn mock_detail(
    axum::extract::State(st): axum::extract::State<MockAuthFinance>,
    Path(account_id): Path<String>,
) -> Response {
    let guard = st.entities.lock().unwrap();
    match guard.get(&account_id) {
        Some(entity) => Json(detail_wrap(entity.clone())).into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({"error": {"code": "unknown_entity_account", "message": "not found"}})),
        )
            .into_response(),
    }
}

async fn mock_mode(
    axum::extract::State(st): axum::extract::State<MockAuthFinance>,
    Path(account_id): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    st.captured_mode_bodies.lock().unwrap().push(body.clone());
    if *st.force_reconcile_conflict.lock().unwrap() {
        return (
            StatusCode::CONFLICT,
            Json(json!({
                "error": {
                    "code": "reconcile_open_orders_required",
                    "message": "Uncertain open orders must be reconciled before enabling execution"
                }
            })),
        )
            .into_response();
    }
    let mut guard = st.entities.lock().unwrap();
    let Some(entity) = guard.get_mut(&account_id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"error": {"code": "unknown_entity_account", "message": "not found"}})),
        )
            .into_response();
    };
    let mode = body["mode"].as_str().unwrap_or("disabled");
    let env = entity["environment"].as_str().unwrap_or("paper").to_owned();
    if mode == "disabled" && env == "live" {
        entity["execution_mode"] = json!("disabled");
        entity["execution_enabled"] = json!(false);
        entity["live_authorized"] = json!(false);
        entity["live_grant_persistent"] = json!(false);
        entity["live_grant_mode"] = json!("none");
        entity["live_grant_expires_ns"] = Value::Null;
        return Json(entity.clone()).into_response();
    }
    if let Some(grant) = body.get("live_grant").filter(|v| v.is_object()) {
        let persistent = grant
            .get("persistent")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if persistent || *st.force_silent_upgrade.lock().unwrap() {
            entity["live_authorized"] = json!(true);
            entity["live_grant_persistent"] = json!(true);
            entity["live_grant_mode"] = json!("persistent");
            entity["live_grant_expires_ns"] = Value::Null;
        } else {
            let issued = grant["issued_ns"].as_i64().unwrap();
            let ttl = grant["ttl_ns"].as_i64().unwrap();
            entity["live_authorized"] = json!(true);
            entity["live_grant_persistent"] = json!(false);
            entity["live_grant_mode"] = json!("temporary");
            entity["live_grant_expires_ns"] = json!(issued + ttl);
        }
    }
    entity["execution_mode"] = json!(mode);
    entity["execution_enabled"] = json!(mode == "execution_enabled");
    Json(entity.clone()).into_response()
}

fn build_auth_test_app(
    state: MockAuthFinance,
    db_url: String,
) -> (
    Router,
    HeaderValue,
    tempfile::TempDir,
    tokio::task::JoinHandle<()>,
) {
    let directory = tempfile::tempdir_in("/tmp").unwrap();
    let socket = directory.path().join("finance-auth.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let upstream = Router::new()
        .route("/api/v1/accounts/subaccounts", get(mock_overview))
        .route(
            "/api/v1/accounts/subaccounts/{account_id}",
            get(mock_detail),
        )
        .route(
            "/api/v1/execution/subaccounts/{account_id}/mode",
            post(mock_mode),
        )
        .with_state(state);
    let server = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });

    let mut config = Settings::load(FsPath::new("config"), |key| match key {
        "FINANCE_BASE_URL" => Some("http://127.0.0.1:1".into()),
        "FERTILE_ENABLE_ACCOUNTS" => Some("1".into()),
        "WEB_PUBLIC_ORIGIN" => Some(TEST_ORIGIN.into()),
        _ => None,
    })
    .unwrap();
    config.finance.circuit_failure_threshold = 20;

    let token_file = directory.path().join("admin.env");
    let token = uuid::Uuid::new_v4();
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&token_file)
        .unwrap()
        .write_all(format!("WEB_ADMIN_TOKEN={token}").as_bytes())
        .unwrap();
    let mut auth = HeaderValue::from_str(&format!("Bearer {token}")).unwrap();
    auth.set_sensitive(true);
    let timeout = Duration::from_secs(2);
    let app = router(AppState {
        finance: Finance::new_for_unix_socket(&config.finance, &socket).unwrap(),
        config: Arc::new(config),
        db: Database::new(&db_url, timeout, timeout).unwrap(),
        write_access: WriteAccess::load(&token_file, 200, timeout)
            .unwrap()
            .with_sessions(Some(TEST_ORIGIN), Duration::from_secs(120))
            .unwrap(),
        started_at: Utc::now(),
        credential_store: None,
    });
    (app, auth, directory, server)
}

async fn send_req(
    app: &Router,
    method: &str,
    path: &str,
    headers: Vec<(&str, String)>,
    body: Option<Value>,
) -> (StatusCode, axum::http::HeaderMap, Value) {
    let mut builder = Request::builder().method(method).uri(path);
    for (k, v) in headers {
        builder = builder.header(k, v);
    }
    let req_body = match body {
        Some(v) => {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            Body::from(v.to_string())
        }
        None => Body::empty(),
    };
    let resp = app
        .clone()
        .oneshot(builder.body(req_body).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let resp_headers = resp.headers().clone();
    let bytes = to_bytes(resp.into_body(), 256 * 1024).await.unwrap();
    let json = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    };
    (status, resp_headers, json)
}

#[tokio::test]
async fn http_persistent_live_auth_lifecycle_revocation_isolation_and_legacy_compat() {
    let pg = crate::test_postgres::Cluster::create();
    let db = Database::new(&pg.url(), Duration::from_secs(5), Duration::from_secs(5)).unwrap();
    db.migrate().await.unwrap();

    let mut initial = HashMap::new();
    // Persistent Live entity already authorized (no expiry, simulates > 8h persistence)
    initial.insert(
        "live_persist".into(),
        entity_template(
            "live_persist",
            "live",
            true,
            Some(true),
            Some("persistent"),
            None,
            vec![],
        ),
    );
    // Live entity with no active grant yet (for issuing new persistent / temporary grants)
    initial.insert(
        "live_fresh".into(),
        entity_template(
            "live_fresh",
            "live",
            false,
            Some(false),
            Some("none"),
            None,
            vec!["live_authorization_missing"],
        ),
    );
    // Live entities blocked by account change / profile change / temporary expiry
    initial.insert(
        "live_acct_changed".into(),
        entity_template(
            "live_acct_changed",
            "live",
            false,
            Some(false),
            Some("none"),
            None,
            vec!["live_authorization_account_changed"],
        ),
    );
    initial.insert(
        "live_prof_changed".into(),
        entity_template(
            "live_prof_changed",
            "live",
            false,
            Some(false),
            Some("none"),
            None,
            vec!["live_authorization_profile_changed"],
        ),
    );
    initial.insert(
        "live_expired".into(),
        entity_template(
            "live_expired",
            "live",
            false,
            Some(false),
            Some("none"),
            None,
            vec!["live_authorization_expired"],
        ),
    );
    // Paper entity stays isolated from Live grants
    initial.insert(
        "paper_main".into(),
        entity_template(
            "paper_main",
            "paper",
            false,
            Some(false),
            Some("none"),
            None,
            vec![],
        ),
    );

    let mock_state = MockAuthFinance {
        entities: Arc::new(Mutex::new(initial)),
        captured_mode_bodies: Arc::new(Mutex::new(Vec::new())),
        force_silent_upgrade: Arc::new(Mutex::new(false)),
        force_reconcile_conflict: Arc::new(Mutex::new(false)),
    };
    let (app, bearer_hdr, _dir, server) = build_auth_test_app(mock_state.clone(), pg.url());
    let bearer = bearer_hdr.to_str().unwrap().to_owned();

    // 1. Anonymous caller rejected with 401 + Cache-Control: no-store
    let (st, hdrs, _) = send_req(&app, "GET", "/api/v1/accounts/subaccounts", vec![], None).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    assert_eq!(hdrs[header::CACHE_CONTROL], "no-store");

    // 2. Create browser admin session, arm persistent Live entity WITHOUT expires_ns (survives > 8h!)
    let (st, sess_hdrs, sess_body) = send_req(
        &app,
        "POST",
        "/api/v1/admin/session",
        vec![
            ("Authorization", bearer.clone()),
            ("Origin", TEST_ORIGIN.into()),
        ],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let cookie = sess_hdrs[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let csrf = sess_body["csrf_token"].as_str().unwrap().to_owned();

    // Providing mismatched expires_ns on persistent Live entity MUST be rejected with 409
    let bad_persist_conf = json!({
        "mode": "execution_enabled",
        "confirmation": {
            "environment": "live",
            "masked_account_id": "live_persist",
            "capital": "100000.00",
            "risk_limits_digest": TEST_DIGEST,
            "max_order_notional": "20000",
            "max_gross_exposure": "80000",
            "max_daily_loss": "5000",
            "max_drawdown_bps": "500",
            "live_grant_ref": "grant-live-persist-01",
            "expires_ns": Utc::now().timestamp_nanos_opt().unwrap() + 3600 * 1_000_000_000_i64
        }
    });
    let (st, _, err) = send_req(
        &app,
        "POST",
        "/api/v1/execution/subaccounts/live_persist/mode",
        vec![
            ("Authorization", bearer.clone()),
            ("Idempotency-Key", "persist-bad-exp".into()),
        ],
        Some(bad_persist_conf),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(err["error"]["code"], "confirmation_mismatch");

    // Arming persistent Live entity without expires_ns via browser session succeeds!
    let persist_arm = json!({
        "mode": "execution_enabled",
        "confirmation": {
            "environment": "live",
            "masked_account_id": "live_persist",
            "capital": "100000.00",
            "risk_limits_digest": TEST_DIGEST,
            "max_order_notional": "20000",
            "max_gross_exposure": "80000",
            "max_daily_loss": "5000",
            "max_drawdown_bps": "500",
            "live_grant_ref": "grant-live-persist-01",
            "persistent": true
        }
    });
    let (st, hdrs, armed) = send_req(
        &app,
        "POST",
        "/api/v1/execution/subaccounts/live_persist/mode",
        vec![
            ("Cookie", cookie.clone()),
            ("Origin", TEST_ORIGIN.into()),
            ("X-CSRF-Token", csrf.clone()),
            ("Idempotency-Key", "persist-arm-01".into()),
        ],
        Some(persist_arm),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(hdrs[header::CACHE_CONTROL], "no-store");
    assert_eq!(armed["execution_enabled"], true);
    assert_eq!(armed["live_authorized"], true);
    assert_eq!(armed["live_grant_persistent"], true);
    assert_eq!(armed["live_grant_mode"], "persistent");
    assert_eq!(armed["live_grant_expires_ns"], Value::Null);

    // 3. Logging out / ending the login session MUST NOT alter the persistent Live grant!
    let (st, _, _) = send_req(
        &app,
        "DELETE",
        "/api/v1/admin/session",
        vec![
            ("Cookie", cookie.clone()),
            ("Origin", TEST_ORIGIN.into()),
            ("X-CSRF-Token", csrf.clone()),
        ],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    // Ended session is rejected with 401
    let (st, _, _) = send_req(
        &app,
        "GET",
        "/api/v1/accounts/subaccounts/live_persist",
        vec![("Cookie", cookie), ("Origin", TEST_ORIGIN.into())],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    // Re-reading with Bearer proves persistent Live authorization survived session expiration!
    let (st, _, after_logout) = send_req(
        &app,
        "GET",
        "/api/v1/accounts/subaccounts/live_persist",
        vec![("Authorization", bearer.clone())],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(after_logout["entity"]["live_authorized"], true);
    assert_eq!(after_logout["entity"]["live_grant_persistent"], true);
    assert_eq!(after_logout["entity"]["live_grant_mode"], "persistent");
    assert_eq!(after_logout["entity"]["execution_enabled"], true);

    // 4. Active revocation (mode: "disabled") revokes persistent grant immediately and is idempotent!
    for key in ["persist-disable-1", "persist-disable-2"] {
        let (st, hdrs, disabled) = send_req(
            &app,
            "POST",
            "/api/v1/execution/subaccounts/live_persist/mode",
            vec![
                ("Authorization", bearer.clone()),
                ("Idempotency-Key", key.into()),
            ],
            Some(json!({"mode": "disabled"})),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{key}");
        assert_eq!(hdrs[header::CACHE_CONTROL], "no-store");
        assert_eq!(disabled["execution_enabled"], false);
        assert_eq!(disabled["live_authorized"], false);
        assert_eq!(disabled["live_grant_persistent"], false);
        assert_eq!(disabled["live_grant_mode"], "none");
        assert_eq!(disabled["live_grant_expires_ns"], Value::Null);
    }

    // 5. Explicitly issuing a new persistent grant forwards `persistent: true` (and omits `ttl_ns`),
    //    and idempotent replay preserves `live_grant_mode: "persistent"`.
    let now_ns = Utc::now().timestamp_nanos_opt().unwrap();
    let issue_persistent = json!({
        "mode": "execution_enabled",
        "confirmation": {
            "environment": "live",
            "masked_account_id": "live_fresh",
            "capital": "100000.00",
            "risk_limits_digest": TEST_DIGEST,
            "max_order_notional": "20000",
            "max_gross_exposure": "80000",
            "max_daily_loss": "5000",
            "max_drawdown_bps": "500",
            "live_grant_ref": "grant-live-fresh-persist",
            "persistent": true
        },
        "live_grant": {
            "operator": "ops_admin",
            "issued_ns": now_ns,
            "persistent": true
        }
    });
    for attempt in 0..2 {
        let (st, _, resp) = send_req(
            &app,
            "POST",
            "/api/v1/execution/subaccounts/live_fresh/mode",
            vec![
                ("Authorization", bearer.clone()),
                ("Idempotency-Key", "issue-persist-01".into()),
            ],
            Some(issue_persistent.clone()),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "attempt {attempt}");
        assert_eq!(resp["live_grant_persistent"], true);
        assert_eq!(resp["live_grant_mode"], "persistent");
        assert_eq!(resp["live_grant_expires_ns"], Value::Null);
    }
    {
        let bodies = mock_state.captured_mode_bodies.lock().unwrap();
        let last_grant = &bodies.last().unwrap()["live_grant"];
        assert_eq!(last_grant["persistent"], true);
        assert!(last_grant.get("ttl_ns").is_none());
    }

    // 6. Legacy temporary grant keeps strict <= 8h & expires_ns check, omits `persistent` on wire,
    //    and MUST NEVER silently upgrade to persistent.
    let ttl_1h = 3600 * 1_000_000_000_i64;
    let over_8h = json!({
        "mode": "execution_enabled",
        "confirmation": {
            "environment": "live",
            "masked_account_id": "live_fresh",
            "capital": "100000.00",
            "risk_limits_digest": TEST_DIGEST,
            "max_order_notional": "20000",
            "max_gross_exposure": "80000",
            "max_daily_loss": "5000",
            "max_drawdown_bps": "500",
            "live_grant_ref": "grant-live-temp-over",
            "expires_ns": now_ns + 9 * ttl_1h
        },
        "live_grant": {
            "operator": "ops_admin",
            "issued_ns": now_ns,
            "ttl_ns": 9 * ttl_1h
        }
    });
    let (st, _, err) = send_req(
        &app,
        "POST",
        "/api/v1/execution/subaccounts/live_fresh/mode",
        vec![
            ("Authorization", bearer.clone()),
            ("Idempotency-Key", "temp-over-8h".into()),
        ],
        Some(over_8h),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(err["error"]["code"], "invalid_ttl_ns");

    let valid_temp = json!({
        "mode": "execution_enabled",
        "confirmation": {
            "environment": "live",
            "masked_account_id": "live_fresh",
            "capital": "100000.00",
            "risk_limits_digest": TEST_DIGEST,
            "max_order_notional": "20000",
            "max_gross_exposure": "80000",
            "max_daily_loss": "5000",
            "max_drawdown_bps": "500",
            "live_grant_ref": "grant-live-temp-01",
            "expires_ns": now_ns + ttl_1h
        },
        "live_grant": {
            "operator": "ops_admin",
            "issued_ns": now_ns,
            "ttl_ns": ttl_1h
        }
    });
    let (st, _, temp_resp) = send_req(
        &app,
        "POST",
        "/api/v1/execution/subaccounts/live_fresh/mode",
        vec![
            ("Authorization", bearer.clone()),
            ("Idempotency-Key", "temp-valid-01".into()),
        ],
        Some(valid_temp.clone()),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(temp_resp["live_grant_persistent"], false);
    assert_eq!(temp_resp["live_grant_mode"], "temporary");
    assert_eq!(temp_resp["live_grant_expires_ns"], now_ns + ttl_1h);
    {
        let bodies = mock_state.captured_mode_bodies.lock().unwrap();
        let last_grant = &bodies.last().unwrap()["live_grant"];
        // Omitted when false so older Finance binaries with deny_unknown_fields remain compatible.
        assert!(last_grant.get("persistent").is_none());
        assert_eq!(last_grant["ttl_ns"], ttl_1h);
    }

    // If a buggy upstream tries to silently upgrade a temporary grant into persistent -> 502!
    *mock_state.force_silent_upgrade.lock().unwrap() = true;
    let (st, _, err) = send_req(
        &app,
        "POST",
        "/api/v1/execution/subaccounts/live_fresh/mode",
        vec![
            ("Authorization", bearer.clone()),
            ("Idempotency-Key", "temp-silent-upgrade-trap".into()),
        ],
        Some(valid_temp),
    )
    .await;
    *mock_state.force_silent_upgrade.lock().unwrap() = false;
    assert_eq!(st, StatusCode::BAD_GATEWAY);
    assert_eq!(err["error"]["code"], "finance_invalid_response");

    // 7. Account change, profile change, expired grant, and reconcile_open_orders_required reasons
    for (acct, expected_code) in [
        ("live_acct_changed", "live_authorization_account_changed"),
        ("live_prof_changed", "live_authorization_profile_changed"),
        ("live_expired", "live_authorization_expired"),
    ] {
        let (st, _, detail) = send_req(
            &app,
            "GET",
            &format!("/api/v1/accounts/subaccounts/{acct}"),
            vec![("Authorization", bearer.clone())],
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(detail["entity"]["block_reasons"], json!([expected_code]));

        let attempt = json!({
            "mode": "execution_enabled",
            "confirmation": {
                "environment": "live",
                "masked_account_id": acct,
                "capital": "100000.00",
                "risk_limits_digest": TEST_DIGEST,
                "max_order_notional": "20000",
                "max_gross_exposure": "80000",
                "max_daily_loss": "5000",
                "max_drawdown_bps": "500",
                "live_grant_ref": "grant-live-blocked",
                "persistent": true
            }
        });
        let (st, _, err) = send_req(
            &app,
            "POST",
            &format!("/api/v1/execution/subaccounts/{acct}/mode"),
            vec![
                ("Authorization", bearer.clone()),
                ("Idempotency-Key", format!("blocked-{acct}")),
            ],
            Some(attempt),
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{acct}");
        assert_eq!(err["error"]["code"], expected_code);
    }

    // Upstream 409 reconcile_open_orders_required is preserved cleanly
    *mock_state.force_reconcile_conflict.lock().unwrap() = true;
    let paper_arm = json!({
        "mode": "execution_enabled",
        "confirmation": {
            "environment": "paper",
            "masked_account_id": "paper_main",
            "capital": "100000.00",
            "risk_limits_digest": TEST_DIGEST,
            "max_order_notional": "20000",
            "max_gross_exposure": "80000",
            "max_daily_loss": "5000",
            "max_drawdown_bps": "500"
        }
    });
    let (st, _, err) = send_req(
        &app,
        "POST",
        "/api/v1/execution/subaccounts/paper_main/mode",
        vec![
            ("Authorization", bearer.clone()),
            ("Idempotency-Key", "paper-reconcile-block".into()),
        ],
        Some(paper_arm),
    )
    .await;
    *mock_state.force_reconcile_conflict.lock().unwrap() = false;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(err["error"]["code"], "reconcile_open_orders_required");

    // 8. Paper/Live isolation: Paper rejects confirmation.persistent and live_grant
    let paper_with_live_flag = json!({
        "mode": "execution_enabled",
        "confirmation": {
            "environment": "paper",
            "masked_account_id": "paper_main",
            "capital": "100000.00",
            "risk_limits_digest": TEST_DIGEST,
            "max_order_notional": "20000",
            "max_gross_exposure": "80000",
            "max_daily_loss": "5000",
            "max_drawdown_bps": "500",
            "persistent": true
        }
    });
    let (st, _, err) = send_req(
        &app,
        "POST",
        "/api/v1/execution/subaccounts/paper_main/mode",
        vec![
            ("Authorization", bearer),
            ("Idempotency-Key", "paper-persistent-reject".into()),
        ],
        Some(paper_with_live_flag),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(err["error"]["code"], "live_environment_required");

    server.abort();
}
