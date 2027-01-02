use super::*;
use crate::{
    AppState, auth::WriteAccess, config::Settings, database::Database, finance::Finance, router,
};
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
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::Path as FsPath,
    sync::Arc,
    time::Duration,
};
use tokio::net::UnixListener;
use tower::ServiceExt;

const TEST_AS_OF_MS: i64 = 1_776_000_000_000;
const TEST_MAX_AGE_MS: i64 = 360_000;
const TEST_DIGEST: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn base_entity(account_id: &str, environment: &str, verified_capital: &str) -> Value {
    json!({
        "account_id": account_id,
        "environment": environment,
        "currency": "USD",
        "portfolio_mode": "netting",
        "connection": {
            "venue": "ibkr",
            "state": "connected_read_only",
            "read_only_market_gateway": true,
            "preflight_passed": verified_capital != "0",
            "preflight_digest": null
        },
        "verified_capital": verified_capital,
        "allocated_capital": "0",
        "unallocated_cash": verified_capital,
        "entity_cash": verified_capital,
        "reserved_cash": "0",
        "cost_basis": "0",
        "equity": verified_capital,
        "equity_peak": verified_capital,
        "realized_pnl": "0",
        "unrealized_pnl": "0",
        "fees_paid": "0",
        "execution_mode": "disabled",
        "execution_enabled": false,
        "live_authorized": false,
        "live_grant_expires_ns": null,
        "block_reasons": if verified_capital == "0" { json!(["initial_funding_unverified"]) } else { json!([]) },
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
            "clean": verified_capital != "0",
            "invariant_holds": true,
            "reason": if verified_capital == "0" { json!("initial_funding_unverified") } else { Value::Null },
            "external_quarantined": false,
            "quarantined_symbols": [],
            "external_unassigned_cash": "0",
            "external_unassigned_cost_basis": "0",
            "external_unassigned_positions": {}
        },
        "active_fences": [],
        "sub_accounts": []
    })
}

fn margin_unverified_entity(account_id: &str, environment: &str) -> Value {
    let mut entity = base_entity(account_id, environment, "0");
    entity["broker_valuation"] = json!({
        "freshness": "fresh",
        "complete": true,
        "missing_fields": [],
        "account_type": "margin",
        "base_currency": "USD",
        "as_of_ms": TEST_AS_OF_MS,
        "max_age_ms": TEST_MAX_AGE_MS,
        "net_liquidation": "148250.75123456",
        "cash_balance": "-32410.50",
        "settled_cash": "-32410.50",
        "available_funds": "41200.25",
        "excess_liquidity": "45800.10",
        "unrealized_pnl": "12650.125",
        "position_count": 4,
        "open_order_count": 1
    });
    entity["initial_funding"] = json!({
        "status": "unverified",
        "verified": false,
        "reason": "account_type_not_cash",
        "message": "Margin account is ineligible for automatic USD cash onboarding"
    });
    entity["reconciliation"]["internal_tree_status"] = json!("zero_capital_placeholder");
    entity["reconciliation"]["broker_reconciled"] = json!(false);
    entity["reconciliation"]["broker_status"] = json!("unverified_funding");
    entity
}

fn cash_verified_entity(account_id: &str, environment: &str) -> Value {
    let mut entity = base_entity(account_id, environment, "100000.00");
    entity["broker_valuation"] = json!({
        "freshness": "fresh",
        "complete": true,
        "missing_fields": [],
        "account_type": "cash",
        "base_currency": "USD",
        "as_of_ms": TEST_AS_OF_MS,
        "max_age_ms": TEST_MAX_AGE_MS,
        "net_liquidation": "100000.00",
        "cash_balance": "100000.00",
        "settled_cash": "100000.00",
        "available_funds": "100000.00",
        "excess_liquidity": "100000.00",
        "unrealized_pnl": "0",
        "position_count": 0,
        "open_order_count": 0
    });
    entity["initial_funding"] = json!({
        "status": "verified",
        "verified": true,
        "reason": null,
        "message": "Verified USD cash initial capital"
    });
    entity["reconciliation"]["internal_tree_status"] = json!("balanced");
    entity["reconciliation"]["broker_reconciled"] = json!(true);
    entity["reconciliation"]["broker_status"] = json!("reconciled");
    entity
}

fn negative_nlv_entity() -> Value {
    let mut entity = margin_unverified_entity("live_neg", "live");
    entity["broker_valuation"]["net_liquidation"] = json!("-15234.567890123456");
    entity["broker_valuation"]["cash_balance"] = json!("-40000.00");
    entity["broker_valuation"]["available_funds"] = json!("-15234.567890123456");
    entity["broker_valuation"]["excess_liquidity"] = json!("-5100.25");
    entity["broker_valuation"]["unrealized_pnl"] = json!("-12000.50");
    entity
}

fn true_zero_nlv_entity() -> Value {
    let mut entity = base_entity("paper_zero", "paper", "0");
    entity["broker_valuation"] = json!({
        "freshness": "fresh",
        "complete": true,
        "missing_fields": [],
        "account_type": "cash",
        "base_currency": "USD",
        "as_of_ms": TEST_AS_OF_MS,
        "max_age_ms": TEST_MAX_AGE_MS,
        "net_liquidation": "0",
        "cash_balance": "0",
        "settled_cash": "0",
        "available_funds": "0",
        "excess_liquidity": "0",
        "unrealized_pnl": "0",
        "position_count": 0,
        "open_order_count": 0
    });
    entity["initial_funding"] = json!({
        "status": "unverified",
        "verified": false,
        "reason": "zero_cash_balance",
        "message": "Broker reported zero cash balance so allocatable capital remains 0"
    });
    entity["reconciliation"]["internal_tree_status"] = json!("zero_capital_placeholder");
    entity["reconciliation"]["broker_reconciled"] = json!(false);
    entity["reconciliation"]["broker_status"] = json!("unverified_funding");
    entity
}

fn missing_snapshot_entity() -> Value {
    let mut entity = base_entity("paper_missing", "paper", "0");
    entity["broker_valuation"] = json!({
        "freshness": "missing",
        "complete": false,
        "missing_fields": [
            "account_type",
            "base_currency",
            "net_liquidation",
            "cash_balance",
            "available_funds",
            "excess_liquidity"
        ],
        "account_type": null,
        "base_currency": null,
        "as_of_ms": null,
        "max_age_ms": TEST_MAX_AGE_MS,
        "net_liquidation": null,
        "cash_balance": null,
        "settled_cash": null,
        "available_funds": null,
        "excess_liquidity": null,
        "unrealized_pnl": null,
        "position_count": null,
        "open_order_count": null
    });
    entity["initial_funding"] = json!({
        "status": "unverified",
        "verified": false,
        "reason": "snapshot_missing",
        "message": "Broker account valuation snapshot has not been recorded yet"
    });
    entity["reconciliation"]["internal_tree_status"] = json!("zero_capital_placeholder");
    entity["reconciliation"]["broker_reconciled"] = json!(false);
    entity["reconciliation"]["broker_status"] = json!("unverified_funding");
    entity
}

fn stale_incomplete_entity() -> Value {
    let mut entity = base_entity("paper_stale", "paper", "0");
    entity["broker_valuation"] = json!({
        "freshness": "stale",
        "complete": false,
        "missing_fields": ["excess_liquidity"],
        "account_type": "margin",
        "base_currency": "USD",
        "as_of_ms": TEST_AS_OF_MS - 900_000,
        "max_age_ms": TEST_MAX_AGE_MS,
        "net_liquidation": "51200.00",
        "cash_balance": "-1200.00",
        "settled_cash": null,
        "available_funds": "18000.00",
        "excess_liquidity": null,
        "unrealized_pnl": "3200.00",
        "position_count": 2,
        "open_order_count": 0
    });
    entity["initial_funding"] = json!({
        "status": "unverified",
        "verified": false,
        "reason": "snapshot_incomplete",
        "message": "Broker account snapshot is missing required type currency or balance tags"
    });
    entity["reconciliation"]["internal_tree_status"] = json!("zero_capital_placeholder");
    entity["reconciliation"]["broker_reconciled"] = json!(false);
    entity["reconciliation"]["broker_status"] = json!("unverified_funding");
    entity
}

fn detail_payload(entity: Value) -> Value {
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

fn round_trip_valid(val: &Value) -> bool {
    let Ok(wire) = serde_json::from_value::<WireEntityAccountView>(val.clone()) else {
        return false;
    };
    super::super::validate_wire_entity_view(&wire)
}

#[test]
fn valuation_validator_accepts_synthetic_margin_cash_zero_negative_missing_stale_and_legacy() {
    for (label, entity) in [
        (
            "margin_unverified",
            margin_unverified_entity("live_margin", "live"),
        ),
        ("cash_verified", cash_verified_entity("paper_cash", "paper")),
        ("negative_nlv", negative_nlv_entity()),
        ("true_zero_nlv", true_zero_nlv_entity()),
        ("missing_snapshot", missing_snapshot_entity()),
        ("stale_incomplete", stale_incomplete_entity()),
        (
            "legacy_no_valuation",
            base_entity("paper_legacy", "paper", "100000"),
        ),
    ] {
        let wire: WireEntityAccountView =
            serde_json::from_value(entity.clone()).unwrap_or_else(|e| panic!("{label}: {e}"));
        assert!(
            super::super::validate_wire_entity_view(&wire),
            "expected valid entity for {label}"
        );
        let serialized = serde_json::to_value(&wire).unwrap();
        if label == "legacy_no_valuation" {
            assert!(serialized.get("broker_valuation").is_none());
            assert!(serialized.get("initial_funding").is_none());
            assert!(
                serialized["reconciliation"]
                    .get("internal_tree_status")
                    .is_none()
            );
            assert!(
                serialized["reconciliation"]
                    .get("broker_reconciled")
                    .is_none()
            );
            assert!(serialized["reconciliation"].get("broker_status").is_none());
        } else {
            assert_eq!(
                serialized["broker_valuation"], entity["broker_valuation"],
                "{label}"
            );
            assert_eq!(
                serialized["initial_funding"], entity["initial_funding"],
                "{label}"
            );
            assert_eq!(
                serialized["reconciliation"]["internal_tree_status"],
                entity["reconciliation"]["internal_tree_status"],
                "{label}"
            );
            assert_eq!(
                serialized["reconciliation"]["broker_reconciled"],
                entity["reconciliation"]["broker_reconciled"],
                "{label}"
            );
            assert_eq!(
                serialized["reconciliation"]["broker_status"],
                entity["reconciliation"]["broker_status"],
                "{label}"
            );
        }
    }

    // Wiped-by-failure missing snapshot may keep account_type and base_currency while numeric balances are null.
    let mut wiped = missing_snapshot_entity();
    wiped["broker_valuation"]["account_type"] = json!("margin");
    wiped["broker_valuation"]["base_currency"] = json!("USD");
    wiped["broker_valuation"]["missing_fields"] = json!([
        "net_liquidation",
        "cash_balance",
        "available_funds",
        "excess_liquidity"
    ]);
    assert!(round_trip_valid(&wiped));
}

#[test]
fn valuation_validator_rejects_malformed_floats_and_contradictions() {
    let base_margin = margin_unverified_entity("live_margin", "live");
    let base_cash = cash_verified_entity("paper_cash", "paper");
    assert!(round_trip_valid(&base_margin));
    assert!(round_trip_valid(&base_cash));

    // 1. Illegal freshness enum
    let mut bad = base_margin.clone();
    bad["broker_valuation"]["freshness"] = json!("expired");
    assert!(!round_trip_valid(&bad));

    // 2. JSON float instead of exact decimal string
    let mut bad = base_margin.clone();
    bad["broker_valuation"]["net_liquidation"] = json!(148250.75);
    assert!(!round_trip_valid(&bad));

    // 3. Invalid decimal strings (NaN, Infinity, scientific notation, leading zero)
    for invalid_dec in ["NaN", "Infinity", "-Infinity", "1e5", "01.50", "+10", ""] {
        let mut bad = base_margin.clone();
        bad["broker_valuation"]["net_liquidation"] = json!(invalid_dec);
        assert!(!round_trip_valid(&bad), "should reject {invalid_dec}");
    }

    // 4. Contradictory initial_funding.status vs verified / reason
    let mut bad = base_cash.clone();
    bad["initial_funding"]["verified"] = json!(false);
    assert!(!round_trip_valid(&bad));

    let mut bad = base_cash.clone();
    bad["initial_funding"]["reason"] = json!("account_type_not_cash");
    assert!(!round_trip_valid(&bad));

    let mut bad = base_margin.clone();
    bad["initial_funding"]["reason"] = Value::Null;
    assert!(!round_trip_valid(&bad));

    // 5. Raw account identifier or credential leak in initial_funding.message
    let mut bad = base_margin.clone();
    bad["initial_funding"]["message"] = json!("Margin account DU123456 ineligible");
    assert!(!round_trip_valid(&bad));

    let mut bad = base_margin.clone();
    bad["initial_funding"]["message"] = json!("Missing ib_password for snapshot");
    assert!(!round_trip_valid(&bad));

    // 6. Contradictory freshness == "missing" with as_of_ms / complete / numeric balances
    let mut bad = missing_snapshot_entity();
    bad["broker_valuation"]["as_of_ms"] = json!(TEST_AS_OF_MS);
    assert!(!round_trip_valid(&bad));

    let mut bad = missing_snapshot_entity();
    bad["broker_valuation"]["net_liquidation"] = json!("0");
    assert!(!round_trip_valid(&bad));

    let mut bad = base_margin.clone();
    bad["broker_valuation"]["as_of_ms"] = Value::Null;
    assert!(!round_trip_valid(&bad));

    // 7. Contradictory complete / missing_fields
    let mut bad = stale_incomplete_entity();
    bad["broker_valuation"]["complete"] = json!(true);
    assert!(!round_trip_valid(&bad));

    let mut bad = base_margin.clone();
    bad["broker_valuation"]["missing_fields"] = json!(["net_liquidation"]);
    bad["broker_valuation"]["complete"] = json!(false);
    assert!(!round_trip_valid(&bad));

    let mut bad = base_margin.clone();
    bad["broker_valuation"]["max_age_ms"] = json!(0);
    assert!(!round_trip_valid(&bad));

    // 8. Contradictory dual reconciliation statuses
    let mut bad = base_margin.clone();
    bad["reconciliation"]["internal_tree_status"] = json!("balanced");
    assert!(!round_trip_valid(&bad));

    let mut bad = base_margin.clone();
    bad["reconciliation"]["broker_reconciled"] = json!(true);
    bad["reconciliation"]["broker_status"] = json!("reconciled");
    assert!(!round_trip_valid(&bad));

    let mut bad = base_cash.clone();
    bad["reconciliation"]["broker_reconciled"] = json!(true);
    bad["reconciliation"]["broker_status"] = json!("pending_broker_snapshot");
    assert!(!round_trip_valid(&bad));

    let mut bad = base_cash.clone();
    bad["broker_valuation"]["freshness"] = json!("stale");
    assert!(!round_trip_valid(&bad));

    // 9. Torn / partial new-schema payload (missing initial_funding)
    let mut bad = base_margin.clone();
    bad.as_object_mut().unwrap().remove("initial_funding");
    assert!(!round_trip_valid(&bad));

    // 10. Unknown extra field inside broker_valuation
    let mut bad = base_margin.clone();
    bad["broker_valuation"]["raw_ibkr_account"] = json!("DU999999");
    assert!(!round_trip_valid(&bad));
}

#[derive(Clone)]
struct MockFinanceState {
    entities: Arc<HashMap<String, Value>>,
}

async fn mock_overview(
    axum::extract::State(st): axum::extract::State<MockFinanceState>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let mut list: Vec<Value> = st
        .entities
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
    let state = if list.is_empty() {
        "unconfigured"
    } else {
        "available"
    };
    Json(json!({
        "state": state,
        "generated_ms": TEST_AS_OF_MS,
        "global_fence": null,
        "entities": list
    }))
    .into_response()
}

async fn mock_detail(
    axum::extract::State(st): axum::extract::State<MockFinanceState>,
    Path(account_id): Path<String>,
) -> Response {
    match st.entities.get(&account_id) {
        Some(entity) => Json(detail_payload(entity.clone())).into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({"error": {"code": "unknown_entity_account", "message": "not found"}})),
        )
            .into_response(),
    }
}

async fn mock_allocate(
    axum::extract::State(st): axum::extract::State<MockFinanceState>,
    Path(account_id): Path<String>,
) -> Response {
    let Some(mut entity) = st.entities.get(&account_id).cloned() else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"error": {"code": "unknown_entity_account", "message": "not found"}})),
        )
            .into_response();
    };
    if entity["verified_capital"] == "0" {
        return (
            StatusCode::CONFLICT,
            Json(json!({
                "error": {
                    "code": "over_allocation",
                    "message": "Sum of virtual sub-account allocations exceeds verified capital"
                }
            })),
        )
            .into_response();
    }
    entity["allocated_capital"] = json!("25000.00");
    entity["unallocated_cash"] = json!("75000.00");
    Json(entity).into_response()
}

async fn mock_mode(
    axum::extract::State(st): axum::extract::State<MockFinanceState>,
    Path(account_id): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    let Some(mut entity) = st.entities.get(&account_id).cloned() else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"error": {"code": "unknown_entity_account", "message": "not found"}})),
        )
            .into_response();
    };
    let mode = body["mode"].as_str().unwrap_or("disabled");
    if mode == "execution_enabled"
        && entity["reconciliation"]["reason"].as_str() == Some("initial_funding_unverified")
    {
        return (
            StatusCode::CONFLICT,
            Json(json!({
                "error": {
                    "code": "initial_funding_unverified",
                    "message": "Cannot issue Live grant or enable execution before initial USD Cash funding is verified"
                }
            })),
        )
            .into_response();
    }
    entity["execution_mode"] = json!(mode);
    entity["execution_enabled"] = json!(mode == "execution_enabled");
    Json(entity).into_response()
}

fn build_test_app(
    entities: HashMap<String, Value>,
    db_url: Option<String>,
    guest_board: bool,
) -> (
    Router,
    HeaderValue,
    tempfile::TempDir,
    tokio::task::JoinHandle<()>,
) {
    let directory = tempfile::tempdir_in("/tmp").unwrap();
    let socket = directory.path().join("finance-sub.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let mock_state = MockFinanceState {
        entities: Arc::new(entities),
    };
    let upstream = Router::new()
        .route("/api/v1/accounts/subaccounts", get(mock_overview))
        .route(
            "/api/v1/accounts/subaccounts/{account_id}",
            get(mock_detail),
        )
        .route(
            "/api/v1/accounts/subaccounts/{account_id}/allocations",
            post(mock_allocate),
        )
        .route(
            "/api/v1/execution/subaccounts/{account_id}/mode",
            post(mock_mode),
        )
        .with_state(mock_state);
    let server = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });

    let mut config = Settings::load(FsPath::new("config"), |key| match key {
        "FINANCE_BASE_URL" => Some("http://127.0.0.1:1".into()),
        "FERTILE_ENABLE_ACCOUNTS" => Some("1".into()),
        _ => None,
    })
    .unwrap();
    config.finance.circuit_failure_threshold = 20;
    if guest_board {
        let board_dir = directory.path().join("guest-board");
        std::fs::create_dir(&board_dir).unwrap();
        std::fs::set_permissions(&board_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        config.ops.guest_board_dir = Some(board_dir);
    }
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
    let effective_db_url = db_url.unwrap_or_else(|| {
        format!(
            "postgresql://web@localhost/private?host={}",
            directory.path().display()
        )
    });
    let app = router(AppState {
        finance: Finance::new_for_unix_socket(&config.finance, &socket).unwrap(),
        config: Arc::new(config),
        db: Database::new(&effective_db_url, timeout, timeout).unwrap(),
        write_access: WriteAccess::load(&token_file, 100, timeout)
            .unwrap()
            .with_sessions(Some("https://web.example.test"), Duration::from_secs(120))
            .unwrap(),
        started_at: Utc::now(),
        credential_store: None,
    });
    (app, auth, directory, server)
}

async fn send_json(
    app: &Router,
    method: &str,
    path: &str,
    auth: Option<&HeaderValue>,
    idempotency_key: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, HeaderValue, Value) {
    let mut builder = Request::builder().method(method).uri(path);
    if let Some(a) = auth {
        builder = builder.header(header::AUTHORIZATION, a);
    }
    if let Some(k) = idempotency_key {
        builder = builder.header("Idempotency-Key", k);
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
    let cache = resp.headers()[header::CACHE_CONTROL].clone();
    let bytes = to_bytes(resp.into_body(), 256 * 1024).await.unwrap();
    let json = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    };
    (status, cache, json)
}

#[tokio::test]
async fn http_reads_preserve_margin_cash_zero_negative_missing_stale_and_paper_live_isolation() {
    let mut entities = HashMap::new();
    entities.insert(
        "live_margin".into(),
        margin_unverified_entity("live_margin", "live"),
    );
    entities.insert(
        "paper_cash".into(),
        cash_verified_entity("paper_cash", "paper"),
    );
    entities.insert("live_neg".into(), negative_nlv_entity());
    entities.insert("paper_zero".into(), true_zero_nlv_entity());
    entities.insert("paper_missing".into(), missing_snapshot_entity());
    entities.insert("paper_stale".into(), stale_incomplete_entity());
    entities.insert(
        "paper_legacy".into(),
        base_entity("paper_legacy", "paper", "100000"),
    );

    let (app, auth, _dir, server) = build_test_app(entities, None, true);

    // 1. Anonymous / guest callers MUST be rejected with 401 and Cache-Control: no-store
    for (method, path) in [
        ("GET", "/api/v1/accounts/subaccounts"),
        ("GET", "/api/v1/accounts/subaccounts/live_margin"),
        (
            "POST",
            "/api/v1/accounts/subaccounts/live_margin/allocations",
        ),
        ("POST", "/api/v1/execution/subaccounts/live_margin/mode"),
    ] {
        let (st, cache, _) = send_json(&app, method, path, None, None, None).await;
        assert_eq!(st, StatusCode::UNAUTHORIZED, "{method} {path}");
        assert_eq!(cache, "no-store");
    }

    // 2. Public guest board NEVER leaks broker_valuation, initial_funding, or private balances
    let (st, cache, board) = send_json(&app, "GET", "/public/board", None, None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(cache, "no-store");
    let board_str = board.to_string();
    for forbidden in [
        "broker_valuation",
        "initial_funding",
        "account_type_not_cash",
        "excess_liquidity",
        "available_funds",
        "148250.75123456",
        "-32410.50",
    ] {
        assert!(
            !board_str.contains(forbidden),
            "guest board leaked {forbidden}: {board_str}"
        );
    }

    // 3. Paper vs Live environment isolation on overview
    let (st, cache, live_only) = send_json(
        &app,
        "GET",
        "/api/v1/accounts/subaccounts?environment=live",
        Some(&auth),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(cache, "no-store");
    let live_ids: Vec<&str> = live_only["entities"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["account_id"].as_str().unwrap())
        .collect();
    assert_eq!(live_ids, vec!["live_margin", "live_neg"]);

    let (st, _, paper_only) = send_json(
        &app,
        "GET",
        "/api/v1/accounts/subaccounts?environment=paper",
        Some(&auth),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let paper_ids: Vec<&str> = paper_only["entities"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["account_id"].as_str().unwrap())
        .collect();
    assert_eq!(
        paper_ids,
        vec![
            "paper_cash",
            "paper_legacy",
            "paper_missing",
            "paper_stale",
            "paper_zero"
        ]
    );

    // 4. Margin detail preserves exact positive NLV, negative cash, unverified reason, and dual reconciliation
    let (st, cache, detail) = send_json(
        &app,
        "GET",
        "/api/v1/accounts/subaccounts/live_margin",
        Some(&auth),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(cache, "no-store");
    let e = &detail["entity"];
    assert_eq!(e["verified_capital"], "0");
    assert_eq!(e["broker_valuation"]["freshness"], "fresh");
    assert_eq!(e["broker_valuation"]["complete"], true);
    assert_eq!(e["broker_valuation"]["account_type"], "margin");
    assert_eq!(e["broker_valuation"]["base_currency"], "USD");
    assert_eq!(e["broker_valuation"]["net_liquidation"], "148250.75123456");
    assert_eq!(e["broker_valuation"]["cash_balance"], "-32410.50");
    assert_eq!(e["broker_valuation"]["available_funds"], "41200.25");
    assert_eq!(e["broker_valuation"]["excess_liquidity"], "45800.10");
    assert_eq!(e["broker_valuation"]["position_count"], 4);
    assert_eq!(e["initial_funding"]["status"], "unverified");
    assert_eq!(e["initial_funding"]["verified"], false);
    assert_eq!(e["initial_funding"]["reason"], "account_type_not_cash");
    assert_eq!(
        e["reconciliation"]["internal_tree_status"],
        "zero_capital_placeholder"
    );
    assert_eq!(e["reconciliation"]["broker_reconciled"], false);
    assert_eq!(e["reconciliation"]["broker_status"], "unverified_funding");

    // 5. Negative NLV & true zero NLV & missing & stale & verified Cash & legacy backward compat
    let (st, _, neg_detail) = send_json(
        &app,
        "GET",
        "/api/v1/accounts/subaccounts/live_neg",
        Some(&auth),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        neg_detail["entity"]["broker_valuation"]["net_liquidation"],
        "-15234.567890123456"
    );

    let (st, _, zero_detail) = send_json(
        &app,
        "GET",
        "/api/v1/accounts/subaccounts/paper_zero",
        Some(&auth),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        zero_detail["entity"]["broker_valuation"]["net_liquidation"],
        "0"
    );
    assert_eq!(
        zero_detail["entity"]["initial_funding"]["reason"],
        "zero_cash_balance"
    );

    let (st, _, miss_detail) = send_json(
        &app,
        "GET",
        "/api/v1/accounts/subaccounts/paper_missing",
        Some(&auth),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        miss_detail["entity"]["broker_valuation"]["freshness"],
        "missing"
    );
    assert_eq!(
        miss_detail["entity"]["broker_valuation"]["net_liquidation"],
        Value::Null
    );

    let (st, _, stale_detail) = send_json(
        &app,
        "GET",
        "/api/v1/accounts/subaccounts/paper_stale",
        Some(&auth),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        stale_detail["entity"]["broker_valuation"]["freshness"],
        "stale"
    );
    assert_eq!(
        stale_detail["entity"]["broker_valuation"]["complete"],
        false
    );
    assert_eq!(
        stale_detail["entity"]["broker_valuation"]["missing_fields"],
        json!(["excess_liquidity"])
    );

    let (st, _, cash_detail) = send_json(
        &app,
        "GET",
        "/api/v1/accounts/subaccounts/paper_cash",
        Some(&auth),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(cash_detail["entity"]["initial_funding"]["verified"], true);
    assert_eq!(
        cash_detail["entity"]["reconciliation"]["internal_tree_status"],
        "balanced"
    );
    assert_eq!(
        cash_detail["entity"]["reconciliation"]["broker_reconciled"],
        true
    );
    assert_eq!(
        cash_detail["entity"]["reconciliation"]["broker_status"],
        "reconciled"
    );

    let (st, _, legacy_detail) = send_json(
        &app,
        "GET",
        "/api/v1/accounts/subaccounts/paper_legacy",
        Some(&auth),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(legacy_detail["entity"].get("broker_valuation").is_none());
    assert!(legacy_detail["entity"].get("initial_funding").is_none());

    server.abort();
}

#[tokio::test]
async fn http_reads_reject_invalid_upstream_valuation_with_502() {
    let mut bad_freshness = margin_unverified_entity("bad_fresh", "live");
    bad_freshness["broker_valuation"]["freshness"] = json!("bogus");

    let mut bad_decimal = margin_unverified_entity("bad_dec", "live");
    bad_decimal["broker_valuation"]["net_liquidation"] = json!("NaN");

    let mut bad_funding = cash_verified_entity("bad_fund", "paper");
    bad_funding["initial_funding"]["verified"] = json!(false);

    let mut entities = HashMap::new();
    entities.insert("bad_fresh".into(), bad_freshness);
    entities.insert("bad_dec".into(), bad_decimal);
    entities.insert("bad_fund".into(), bad_funding);

    let (app, auth, _dir, server) = build_test_app(entities, None, false);

    for account in ["bad_fresh", "bad_dec", "bad_fund"] {
        let (st, cache, body) = send_json(
            &app,
            "GET",
            &format!("/api/v1/accounts/subaccounts/{account}"),
            Some(&auth),
            None,
            None,
        )
        .await;
        assert_eq!(st, StatusCode::BAD_GATEWAY, "{account}");
        assert_eq!(cache, "no-store");
        assert_eq!(body["error"]["code"], "finance_invalid_response");
    }

    let (st, _, body) = send_json(
        &app,
        "GET",
        "/api/v1/accounts/subaccounts",
        Some(&auth),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_GATEWAY);
    assert_eq!(body["error"]["code"], "finance_invalid_response");

    server.abort();
}

#[tokio::test]
async fn http_writes_isolate_verified_capital_preserve_valuation_and_forward_initial_funding_unverified()
 {
    let pg = crate::test_postgres::Cluster::create();
    let db = Database::new(&pg.url(), Duration::from_secs(5), Duration::from_secs(5)).unwrap();
    db.migrate().await.unwrap();

    let mut entities = HashMap::new();
    entities.insert(
        "paper_margin".into(),
        margin_unverified_entity("paper_margin", "paper"),
    );
    entities.insert(
        "paper_cash".into(),
        cash_verified_entity("paper_cash", "paper"),
    );

    let (app, auth, _dir, server) = build_test_app(entities, Some(pg.url()), false);

    // 1. Attempting to arm Margin using broker_valuation.net_liquidation as confirmation.capital
    //    MUST fail with 409 confirmation_mismatch (net_liquidation is NEVER mixed into verified_capital).
    let margin_confirm_nlv = json!({
        "mode": "execution_enabled",
        "confirmation": {
            "environment": "paper",
            "masked_account_id": "paper_margin",
            "capital": "148250.75123456",
            "risk_limits_digest": TEST_DIGEST,
            "max_order_notional": "20000",
            "max_gross_exposure": "80000",
            "max_daily_loss": "5000",
            "max_drawdown_bps": "500"
        }
    });
    let (st, cache, body) = send_json(
        &app,
        "POST",
        "/api/v1/execution/subaccounts/paper_margin/mode",
        Some(&auth),
        Some("margin-nlv-attempt"),
        Some(margin_confirm_nlv),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(cache, "no-store");
    assert_eq!(body["error"]["code"], "confirmation_mismatch");

    // 2. Attempting to arm Margin with capital="0" matching verified_capital reaches Finance and
    //    preserves upstream 409 initial_funding_unverified cleanly.
    let margin_confirm_zero = json!({
        "mode": "execution_enabled",
        "confirmation": {
            "environment": "paper",
            "masked_account_id": "paper_margin",
            "capital": "0",
            "risk_limits_digest": TEST_DIGEST,
            "max_order_notional": "20000",
            "max_gross_exposure": "80000",
            "max_daily_loss": "5000",
            "max_drawdown_bps": "500"
        }
    });
    let (st, cache, body) = send_json(
        &app,
        "POST",
        "/api/v1/execution/subaccounts/paper_margin/mode",
        Some(&auth),
        Some("margin-zero-attempt"),
        Some(margin_confirm_zero),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(cache, "no-store");
    assert_eq!(body["error"]["code"], "initial_funding_unverified");

    // 3. Verified Cash allocation returns 200 with lossless broker_valuation, initial_funding, and dual reconciliation,
    //    and idempotent replay returns the exact same snapshot.
    let alloc_req = json!({
        "mode": "fixed",
        "allocations": {"alpha_sub": "25000.00"}
    });
    for attempt in 0..2 {
        let (st, cache, body) = send_json(
            &app,
            "POST",
            "/api/v1/accounts/subaccounts/paper_cash/allocations",
            Some(&auth),
            Some("cash-alloc-001"),
            Some(alloc_req.clone()),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "attempt {attempt}");
        assert_eq!(cache, "no-store");
        assert_eq!(body["allocated_capital"], "25000.00");
        assert_eq!(body["broker_valuation"]["net_liquidation"], "100000.00");
        assert_eq!(body["initial_funding"]["verified"], true);
        assert_eq!(body["reconciliation"]["internal_tree_status"], "balanced");
        assert_eq!(body["reconciliation"]["broker_reconciled"], true);
        assert_eq!(body["reconciliation"]["broker_status"], "reconciled");
    }

    // 4. Verified Cash execution mode toggle also preserves all 5 valuation/reconciliation fields.
    let mode_req = json!({
        "mode": "execution_enabled",
        "confirmation": {
            "environment": "paper",
            "masked_account_id": "paper_cash",
            "capital": "100000.00",
            "risk_limits_digest": TEST_DIGEST,
            "max_order_notional": "20000",
            "max_gross_exposure": "80000",
            "max_daily_loss": "5000",
            "max_drawdown_bps": "500"
        }
    });
    let (st, cache, body) = send_json(
        &app,
        "POST",
        "/api/v1/execution/subaccounts/paper_cash/mode",
        Some(&auth),
        Some("cash-mode-001"),
        Some(mode_req),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(cache, "no-store");
    assert_eq!(body["execution_enabled"], true);
    assert_eq!(body["broker_valuation"]["account_type"], "cash");
    assert_eq!(body["initial_funding"]["status"], "verified");
    assert_eq!(body["reconciliation"]["broker_status"], "reconciled");

    server.abort();
}
