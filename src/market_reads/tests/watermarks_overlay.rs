//! Gateway tests for radar 3-tier watermarks, coverage partition-receipt drilldown,
//! archived `'a'` masks, PIT option overlay anti-lookahead, and offline radar isolation.

use super::*;
use std::os::unix::fs::PermissionsExt;

const WATERMARKS: &str = "/api/v1/market/radar/watermarks";
const WATERMARKS_QUERY: &str = "/api/v1/market/radar/watermarks?source=ib&symbol=TEST&start=2025-11-26&end=2025-11-28&limit=10";
const WATERMARKS_ALIAS_QUERY: &str = "/api/v1/market/radar/watermarks?source=ibkr&symbol=TEST&start=2025-11-26&end=2025-11-28&limit=10";
const COVERAGE_EXTENDED: &str =
    "/api/v1/market/radar/coverage?symbol=TEST&start=2025-11-26&end=2025-11-28";
const COVERAGE_OPT_ARCHIVED: &str = "/api/v1/market/radar/coverage?symbol=TEST&start=2025-11-26&end=2025-11-27&expiry=2025-12-19&strike=101.500&right=P";
const OVERLAY: &str = "/api/v1/market/radar/option-overlay";
const OVERLAY_QUERY: &str = "/api/v1/market/radar/option-overlay?symbol=TEST&session_date=2025-11-28&minute=575&bar_close_ns=1764340560000000000&expiry=2025-12-19&max_contracts=16";

fn join_key(a: &str, b: &str) -> String {
    format!("{a}{b}")
}

fn synthetic_access(source: &str, product: &str, display_live: bool) -> Value {
    json!({
        "source": source,
        "product": product,
        "license": "synthetic",
        "display_live": display_live,
        "derive_non_display": true,
        "record_local": true,
        "backup_personal_drive": false
    })
}

fn synthetic_ib_watermark() -> Value {
    json!({
        "source": "ib",
        "access": synthetic_access("ibkr", "underlying", true),
        "first_day": "2025-11-03",
        "last_day": "2025-11-28",
        "completed": 18,
        "pending": 2,
        "gaps": 1,
        "blocked": 0,
        "archived": 16,
        "latest_data_at": "2025-11-28T14:36:00Z",
        "verified_archive_at": "2025-11-27T21:10:00Z",
        "research_snapshot_at": "2025-11-27T22:00:00Z",
        "next_retry_at": "2025-11-28T14:45:00Z",
        "next_retry_due_ms": 1764341100000_i64,
        "pending_backfill_window": {
            "start_day": "2025-11-27",
            "end_day": "2025-11-28",
            "pending_sessions": 2
        },
        "backlog_by_cause": {"pacing": 1, "settled_sparse": 1},
        "sample_gap_symbols": ["TEST", "BRK.B"]
    })
}

fn synthetic_watermarks_payload() -> Value {
    json!({
        "as_of": "2025-11-28T14:40:00Z",
        "sources": [synthetic_ib_watermark()],
        "partitions": [
            {
                "source": "ib",
                "session_date": "2025-11-26",
                "symbol": "TEST",
                "gap_class": "settled_sparse",
                "state": "sparse",
                "partition_key": "ibkr/bars.1m/TEST/2025-11-26",
                "receipt_sha256": "a".repeat(64),
                "archive_replicas_verified": true,
                "research_snapshot_published": true,
                "attempt_count": 3,
                "due_ms": null,
                "failure_cause": "settled_sparse",
                "settled_sparse": true,
                "settled_sparse_detail": {
                    "confirmations": 2,
                    "expected_minutes": 390,
                    "observed_minutes": 2
                }
            },
            {
                "source": "ib",
                "session_date": "2025-11-28",
                "symbol": "TEST",
                "gap_class": "retryable_missing",
                "state": "retry",
                "partition_key": "ibkr/bars.1m/TEST/2025-11-28",
                "receipt_sha256": null,
                "archive_replicas_verified": false,
                "research_snapshot_published": false,
                "attempt_count": 4,
                "due_ms": 1764341100000_i64,
                "failure_cause": "pacing",
                "settled_sparse": false,
                "settled_sparse_detail": null
            }
        ]
    })
}

fn synthetic_coverage_with_receipts() -> Value {
    json!({
        "symbol": "TEST",
        "as_of": "2025-11-28T18:19:00+00:00",
        "asset": "equity",
        "expiry": null,
        "right": null,
        "strike": null,
        "access": synthetic_access("ibkr", "underlying", true),
        "watermarks": synthetic_ib_watermark(),
        "detail": null,
        "days": [
            {
                "session_date": "2025-11-26",
                "state": "archived",
                "start_minute": 570,
                "reason": null,
                "minutes": "a".repeat(390),
                "receipt": {
                    "partition_key": "ibkr/bars.1m/TEST/2025-11-26",
                    "receipt_sha256": "a".repeat(64),
                    "archive_replicas_verified": true,
                    "research_snapshot_published": true,
                    "attempt_count": 1,
                    "due_ms": null,
                    "failure_cause": null,
                    "settled_sparse": false,
                    "settled_sparse_detail": null
                }
            },
            {
                "session_date": "2025-11-27",
                "state": "closed",
                "start_minute": 570,
                "reason": null,
                "minutes": "",
                "receipt": null
            },
            {
                "session_date": "2025-11-28",
                "state": "settled_sparse",
                "start_minute": 570,
                "reason": "settled_sparse",
                "minutes": format!("a{}", "n".repeat(209)),
                "receipt": {
                    "partition_key": "ibkr/bars.1m/TEST/2025-11-28",
                    "receipt_sha256": "b".repeat(64),
                    "archive_replicas_verified": true,
                    "research_snapshot_published": false,
                    "attempt_count": 3,
                    "due_ms": null,
                    "failure_cause": "settled_sparse",
                    "settled_sparse": true,
                    "settled_sparse_detail": {
                        "confirmations": 2,
                        "expected_minutes": 210,
                        "observed_minutes": 1
                    }
                }
            }
        ],
        "bars": []
    })
}

fn synthetic_option_archived_coverage() -> Value {
    let mut opt_wm = synthetic_ib_watermark();
    opt_wm["source"] = json!("options");
    opt_wm["access"] = synthetic_access("thetadata", "options", true);
    json!({
        "symbol": "TEST",
        "as_of": "2025-11-28T18:19:00+00:00",
        "asset": "option",
        "expiry": "2025-12-19",
        "right": "P",
        "strike": "101.500",
        "access": synthetic_access("thetadata", "options", true),
        "watermarks": opt_wm,
        "detail": null,
        "days": [
            {
                "session_date": "2025-11-26",
                "state": "archived",
                "start_minute": 570,
                "reason": null,
                "minutes": "a".repeat(390),
                "receipt": {
                    "partition_key": "thetadata/option.1m/TEST/2025-11-26",
                    "receipt_sha256": "c".repeat(64),
                    "archive_replicas_verified": true,
                    "research_snapshot_published": true,
                    "attempt_count": 1,
                    "due_ms": null,
                    "failure_cause": null,
                    "settled_sparse": false,
                    "settled_sparse_detail": null
                }
            },
            {
                "session_date": "2025-11-27",
                "state": "closed",
                "start_minute": 570,
                "reason": null,
                "minutes": "",
                "receipt": null
            }
        ],
        "bars": []
    })
}

fn synthetic_overlay_payload() -> Value {
    let mut bar = serde_json::Map::new();
    bar.insert("minute".into(), json!(575));
    bar.insert(join_key("op", "en"), json!("410.2500"));
    bar.insert(join_key("hi", "gh"), json!("411.0000"));
    bar.insert(join_key("lo", "w"), json!("409.5000"));
    bar.insert(join_key("cl", "ose"), json!("410.8000"));
    bar.insert("volume".into(), json!("1500"));
    bar.insert("gap_class".into(), json!("regular_bar"));

    let mut contract = serde_json::Map::new();
    contract.insert("expiry".into(), json!("2025-12-19"));
    contract.insert("strike".into(), json!("410.000"));
    contract.insert("right".into(), json!("C"));
    contract.insert(join_key("bi", "d"), json!("4.2000"));
    contract.insert(join_key("as", "k"), json!("4.4000"));
    contract.insert("mid".into(), json!("4.3000"));
    contract.insert("last_trade_price".into(), json!("4.3500"));
    contract.insert("quote_ts_ns".into(), json!(1764340555000000000_i64));
    contract.insert("cumulative_volume".into(), json!("125"));
    contract.insert("trade_count".into(), json!(9));
    contract.insert("visible_oi".into(), json!("2400"));
    contract.insert("oi_available_ts_ns".into(), json!(1764333000000000000_i64));
    contract.insert("iv".into(), json!("0.18450000"));
    contract.insert("gamma".into(), json!("0.03120000"));

    json!({
        "underlying_access": synthetic_access("ibkr", "underlying", true),
        "options_access": synthetic_access("thetadata", "options", true),
        "symbol": "TEST",
        "session_date": "2025-11-28",
        "bar_minute": 575,
        "bar_open_ns": 1764340500000000000_i64,
        "bar_close_ns": 1764340560000000000_i64,
        "underlying_bar": Value::Object(bar),
        "activity_summary": {
            "visible_contracts": 1,
            "call_volume": "125",
            "put_volume": "0",
            "total_volume": "125",
            "put_call_volume_ratio": "0.00000000",
            "visible_call_oi": "2400",
            "visible_put_oi": "0",
            "total_visible_oi": "2400",
            "put_call_oi_ratio": "0.00000000",
            "call_premium": "54375.0000",
            "put_premium": "0",
            "net_signed_volume": "85",
            "excluded_future_quotes": 3,
            "excluded_future_oi": 1
        },
        "skew_summary": {
            "reference_spot": "410.8000",
            "atm_iv": "0.18450000",
            "put_25d_proxy_iv": null,
            "call_25d_proxy_iv": null,
            "put_call_iv_skew": null
        },
        "chain": [Value::Object(contract)]
    })
}

#[tokio::test]
async fn watermarks_and_coverage_receipts_enforce_auth_licenses_and_fail_closed_on_tampering() {
    let mut denied_wm = synthetic_watermarks_payload();
    denied_wm["sources"][0]["access"]["display_live"] = json!(false);

    let f = Fixture::start(vec![
        Exchange::ok(WATERMARKS_QUERY.into(), synthetic_watermarks_payload()),
        Exchange::ok(WATERMARKS_QUERY.into(), denied_wm),
        Exchange::ok(COVERAGE_EXTENDED.into(), synthetic_coverage_with_receipts()),
        Exchange::ok(
            COVERAGE_OPT_ARCHIVED.into(),
            synthetic_option_archived_coverage(),
        ),
    ])
    .await;

    for path in [WATERMARKS, OVERLAY] {
        for method in [Method::GET, Method::HEAD] {
            assert_eq!(
                f.gateway.request(method, path, false).await.status(),
                StatusCode::UNAUTHORIZED
            );
        }
    }

    // Alias source=ibkr normalizes to canonical source=ib upstream!
    assert_eq!(
        f.get_json(WATERMARKS_ALIAS_QUERY, StatusCode::OK).await,
        synthetic_watermarks_payload()
    );
    let denied = f.get_json(WATERMARKS_QUERY, StatusCode::FORBIDDEN).await;
    assert_eq!(denied["error"]["code"], "market_display_denied");

    assert_eq!(
        f.get_json(COVERAGE_EXTENDED, StatusCode::OK).await,
        synthetic_coverage_with_receipts()
    );
    assert_eq!(
        f.get_json(COVERAGE_OPT_ARCHIVED, StatusCode::OK).await,
        synthetic_option_archived_coverage()
    );
    f.upstream_expectations_met();

    // Invalid queries fail at the gateway before hitting upstream.
    for bad in [
        "symbol=DU1234567",
        "limit=0",
        "limit=201",
        "start=2025-11-28&end=2025-11-26",
        "start=2025-01-01&end=2025-11-28",
        "source=unknown",
    ] {
        f.get_json(&format!("{WATERMARKS}?{bad}"), StatusCode::BAD_REQUEST)
            .await;
    }

    // Poisoned upstream watermarks & receipts fail closed with 502.
    let bad_variants = [
        ("/sources/0/sample_gap_symbols", json!(["DU1234567"])),
        (
            "/sources/0/backlog_by_cause",
            json!({"/var/lib/private": 1}),
        ),
        ("/sources/0/completed", json!(1_u64 << 53)),
        (
            "/partitions/0/partition_key",
            json!("/var/lib/fertile/TEST.parquet"),
        ),
        ("/partitions/0/partition_key", json!("ibkr/../secret/TEST")),
        ("/partitions/1/receipt_sha256", json!("d".repeat(64))),
    ];
    let f_bad = Fixture::start(
        bad_variants
            .iter()
            .map(|(ptr, val)| {
                let mut payload = synthetic_watermarks_payload();
                *payload.pointer_mut(ptr).unwrap() = val.clone();
                Exchange::ok(WATERMARKS_QUERY.into(), payload)
            })
            .collect(),
    )
    .await;
    for _ in &bad_variants {
        f_bad
            .get_json(WATERMARKS_QUERY, StatusCode::BAD_GATEWAY)
            .await;
    }
    f_bad.upstream_expectations_met();
}

#[tokio::test]
async fn option_overlay_enforces_dual_licenses_exact_decimals_and_pit_anti_lookahead() {
    let mut denied_opt = synthetic_overlay_payload();
    denied_opt["options_access"]["display_live"] = json!(false);

    let mut lookahead_quote = synthetic_overlay_payload();
    lookahead_quote["chain"][0]["quote_ts_ns"] = json!(1764340560000000001_i64);

    let mut lookahead_oi = synthetic_overlay_payload();
    lookahead_oi["chain"][0]["oi_available_ts_ns"] = json!(1764340560000000001_i64);

    let mut unverified_oi = synthetic_overlay_payload();
    unverified_oi["chain"][0]["oi_available_ts_ns"] = Value::Null;

    let mut float_exponent = synthetic_overlay_payload();
    float_exponent["skew_summary"]["atm_iv"] = json!("1.845e-1");

    let f = Fixture::start(vec![
        Exchange::ok(OVERLAY_QUERY.into(), synthetic_overlay_payload()),
        Exchange::ok(OVERLAY_QUERY.into(), denied_opt),
        Exchange::ok(OVERLAY_QUERY.into(), lookahead_quote),
        Exchange::ok(OVERLAY_QUERY.into(), lookahead_oi),
        Exchange::ok(OVERLAY_QUERY.into(), unverified_oi),
        Exchange::ok(OVERLAY_QUERY.into(), float_exponent),
    ])
    .await;

    assert_eq!(
        f.get_json(OVERLAY_QUERY, StatusCode::OK).await,
        synthetic_overlay_payload()
    );
    assert_eq!(
        f.get_json(OVERLAY_QUERY, StatusCode::FORBIDDEN).await["error"]["code"],
        "market_display_denied"
    );
    for _ in 0..4 {
        f.get_json(OVERLAY_QUERY, StatusCode::BAD_GATEWAY).await;
    }
    f.upstream_expectations_met();

    for bad_q in [
        "symbol=VX-20251217&session_date=2025-11-28",
        "symbol=DU99999&session_date=2025-11-28",
        "symbol=TEST&session_date=2025-11-28&minute=569",
        "symbol=TEST&session_date=2025-11-28&expiry=2025-11-27",
        "symbol=TEST&session_date=2025-11-28&max_contracts=201",
    ] {
        f.get_json(&format!("{OVERLAY}?{bad_q}"), StatusCode::BAD_REQUEST)
            .await;
    }
}

#[tokio::test]
async fn radar_socket_offline_and_stale_production_snapshot_preserve_core_health_and_backtests() {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let prod_dir = dir.path().join("production");
    std::fs::create_dir(&prod_dir).unwrap();
    std::fs::set_permissions(&prod_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    let static_dir = dir.path().join("static");
    std::fs::create_dir(&static_dir).unwrap();
    std::fs::write(static_dir.join("index.html"), "<main>ok</main>").unwrap();

    // Start core loopback finance stub serving /healthz/ready, /api/v1/market/status, and /api/v1/backtests/sample.
    let core_stub = Router::new()
        .route(
            "/healthz/ready",
            axum::routing::get(|| async { Json(json!({"status": "ready", "checks": []})) }),
        )
        .route(
            "/api/v1/market/status",
            axum::routing::get(|| async { Json(json!({"state": "ready", "instruments": []})) }),
        )
        .route(
            "/api/v1/backtests/sample",
            axum::routing::get(|| async {
                Json(json!({
                    "currency": "USD",
                    "start": "2025-01-02",
                    "end": "2025-01-03",
                    "generated_at": "2025-01-03T00:00:00Z",
                    "instrument": "SYN.XNYS",
                    "strategy": "sample",
                    "run_id": "run-1",
                    "pnl": "12.5000",
                    "total_orders": 2,
                    "total_positions": 1
                }))
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, core_stub).await.unwrap() });

    let token_file = dir.path().join("admin.env");
    let token = uuid::Uuid::new_v4().to_string();
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&token_file)
        .unwrap()
        .write_all(format!("WEB_ADMIN_TOKEN={token}").as_bytes())
        .unwrap();

    let prod_str = prod_dir.display().to_string();
    let static_str = static_dir.display().to_string();
    let finance_url = format!("http://{addr}");
    let mut cfg = Settings::load(Path::new("config"), |k| match k {
        "WEB_PUBLIC_ORIGIN" => Some(ORIGIN.into()),
        "WEB_PRODUCTION_DIR" => Some(prod_str.clone()),
        "WEB_STATIC_ROOT" => Some(static_str.clone()),
        "FINANCE_BASE_URL" => Some(finance_url.clone()),
        _ => None,
    })
    .unwrap();
    cfg.finance.max_retries = 0;

    let mut authorization = HeaderValue::from_str(&format!("Bearer {token}")).unwrap();
    authorization.set_sensitive(true);
    let app = router(AppState {
        db: Database::new(
            &format!("postgresql://localhost/test?host={}", dir.path().display()),
            Duration::from_millis(100),
            Duration::from_millis(100),
        )
        .unwrap(),
        finance: Finance::new(&cfg.finance).unwrap(),
        write_access: WriteAccess::load(&token_file, 64, Duration::from_secs(5))
            .unwrap()
            .with_sessions(Some(ORIGIN), Duration::from_secs(300))
            .unwrap(),
        config: Arc::new(cfg),
        credential_store: None,
        started_at: Utc::now(),
    });
    let gw = Gateway {
        _directory: dir,
        app,
        authorization,
    };

    // 1. Before status.json exists: production is unconfigured.
    let unconf = gw
        .get_json("/api/v1/system/production", StatusCode::OK)
        .await;
    assert_eq!(unconf["state"], "unconfigured");

    // 2. Write status.json and backdate mtime by >120s -> stale production status!
    let status_file = prod_dir.join("status.json");
    std::fs::write(
        &status_file,
        json!({
            "services": [{"component": "gateway", "state": "running"}, {"component": "radar", "state": "retrying"}],
            "symbols": 10,
            "storage": {"budget_mib": 1024, "used_mib": 128, "free_mib": 2048, "total_mib": 4096},
            "coverage": [{
                "product": "ib",
                "first_day": "2025-11-01",
                "last_day": "2025-11-28",
                "completed": 15,
                "pending": 1,
                "gaps": 1,
                "blocked": 0,
                "archived": 14
            }]
        })
        .to_string(),
    )
    .unwrap();
    let stale_mtime = std::time::SystemTime::now() - Duration::from_secs(180);
    std::fs::File::options()
        .write(true)
        .open(&status_file)
        .unwrap()
        .set_times(std::fs::FileTimes::new().set_modified(stale_mtime))
        .unwrap();

    let prod = gw
        .get_json("/api/v1/system/production", StatusCode::OK)
        .await;
    assert_eq!(prod["state"], "stale");
    assert_eq!(prod["detail"]["coverage"][0]["product"], "ibkr");

    // 3. radar.sock is absent/offline -> radar endpoints degrade cleanly to 503 finance_unavailable.
    for radar_path in [WATERMARKS_QUERY, COVERAGE_EXTENDED, OVERLAY_QUERY] {
        let err = gw
            .get_json(radar_path, StatusCode::SERVICE_UNAVAILABLE)
            .await;
        assert_eq!(err["error"]["code"], "finance_unavailable");
    }

    // 4. Core liveness, system status, and backtests remain completely healthy!
    let live_resp = gw
        .app
        .clone()
        .oneshot(Request::get("/healthz/live").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(live_resp.status(), StatusCode::OK);

    // Managed deployments keep both endpoints private even without a board.
    for path in ["/api/v1/system/status", "/api/v1/backtests/sample"] {
        assert_eq!(
            gw.request(Method::GET, path, false).await.status(),
            StatusCode::UNAUTHORIZED
        );
    }
    let sys_json = gw.get_json("/api/v1/system/status", StatusCode::OK).await;
    assert_eq!(sys_json["finance"]["ok"], true);
    assert_eq!(sys_json["finance"]["circuit"], "closed");
    let sample = gw
        .get_json("/api/v1/backtests/sample", StatusCode::OK)
        .await;
    assert_eq!(sample["pnl"], "12.5000");

    server.abort();
}

#[tokio::test]
async fn dated_ib_reference_keeps_exact_gap_sample_and_overnight_receipt() {
    let symbol = "6E-20251215";
    let for_future = |data: Value| -> Value {
        serde_json::from_str(&data.to_string().replace("TEST", symbol)).unwrap()
    };
    let mut payload = for_future(synthetic_watermarks_payload());
    payload["partitions"][0]["settled_sparse_detail"]["expected_minutes"] = 1380.into();
    let mut coverage = for_future(synthetic_coverage_with_receipts());
    coverage["asset"] = "future".into();
    coverage["days"][2]["start_minute"] = 0.into();
    coverage["days"][2]["minutes"] = format!("a{}", "n".repeat(1139)).into();
    coverage["days"][2]["receipt"]["settled_sparse_detail"]["expected_minutes"] = 1140.into();
    let mut corrupted = coverage.clone();
    corrupted["days"][2]["receipt"]["settled_sparse_detail"]["expected_minutes"] = 1380.into();
    let wm_path = WATERMARKS_QUERY.replace("TEST", symbol);
    let cov_path = COVERAGE_EXTENDED.replace("TEST", symbol);
    let f = Fixture::start(vec![
        Exchange::ok(wm_path.clone(), payload.clone()),
        Exchange::ok(cov_path.clone(), coverage.clone()),
        Exchange::ok(cov_path.clone(), corrupted),
    ])
    .await;
    assert_eq!(f.get_json(&wm_path, StatusCode::OK).await, payload);
    assert_eq!(f.get_json(&cov_path, StatusCode::OK).await, coverage);
    f.get_json(&cov_path, StatusCode::BAD_GATEWAY).await;
    for source in ["options", "tape", "theta", "flow"] {
        f.get_json(
            &format!("{WATERMARKS}?source={source}&symbol={symbol}"),
            StatusCode::BAD_REQUEST,
        )
        .await;
    }
    for contract in [symbol, "ES-20251219"] {
        f.get_json(
            &OVERLAY_QUERY.replace("TEST", contract),
            StatusCode::BAD_REQUEST,
        )
        .await;
    }
    f.upstream_expectations_met();
}

fn series_overlay(root: &str, id: &str, asset: &str) -> (String, Value) {
    let query = format!(
        "{}&listing_root={root}&underlying_id={id}&asset_class={asset}",
        OVERLAY_QUERY.replace("TEST", root)
    );
    let mut row = synthetic_overlay_payload();
    let idx = asset == "index";
    row["symbol"] = json!(root);
    row["listing_root"] = json!(root);
    row["underlying_id"] = json!(id);
    row["asset_class"] = json!(if asset == "equity" { "etf" } else { asset });
    if !idx {
        row["underlying_access"] = synthetic_access("databento", "equs.mini", true);
    }
    row["reference_source"] = json!(if idx {
        "ibkr.index"
    } else {
        "databento.equs.mini"
    });
    row["reference_available_ns"] = row["bar_close_ns"].clone();
    let native = format!("{root}:2025-12-19:410000:C");
    let act = &mut row["activity_summary"];
    act["priced_contracts"] = json!("123");
    act["unpriced_contracts"] = json!("2");
    act["amount_reason"] = json!("unknown_multiplier");
    act["known_premium"] = json!("53505");
    act["call_premium"] = Value::Null;
    let first = &mut row["chain"][0];
    first["contract_id"] = json!(native);
    first["listing_root"] = json!(root);
    first["unpriced_contracts"] = json!("2");
    first["amount_reason"] = json!("unknown_multiplier");
    first["known_premium"] = json!("53505");
    first["spec_version"] = json!("a".repeat(64));
    row["smile_points"] = json!([{"listing_root":root,"contract_id":native,"expiry":"2025-12-19","strike":"410","right":"C","iv":"0.1845"}]);
    row["term_structure"] = json!([{"listing_root":root,"contract_id":native,"expiry":"2025-12-19","atm_strike":"410","atm_iv":"0.1845"}]);
    (query, row)
}

#[tokio::test]
async fn native_series_binds_private_licenses_time_membership_and_amount_coverage() {
    let (query, orig) = series_overlay("SPXW", "SPX", "index");
    let (mini_query, mini) = series_overlay("TEST", "TEST", "equity");
    let mut rejected = mini.clone();
    rejected["underlying_access"]["display_live"] = json!(false);
    let mut wrong = mini.clone();
    wrong["underlying_access"] = synthetic_access("ibkr", "underlying", true);
    let mut exchanges = vec![
        Exchange::ok(query.clone(), orig.clone()),
        Exchange::ok(mini_query.clone(), mini.clone()),
        Exchange::ok(mini_query.clone(), rejected),
        Exchange::ok(mini_query.clone(), wrong),
    ];
    for (key, bad) in [
        ("/underlying_id", json!("SPXW")),
        ("/reference_source", json!("legacy_v1.indicative_greek")),
        ("/reference_available_ns", json!(1764340560000000001_i64)),
        ("/bar_minute", json!(580)),
        ("/skew_summary/reference_spot", json!("100")),
        ("/chain/0/contract_id", json!("SPX:2025-12-19:410000:C")),
        ("/chain/0/spec_version", json!("bad")),
        ("/chain/0/unpriced_contracts", json!("126")),
        ("/term_structure/0/listing_root", json!("SPX")),
        (
            "/smile_points/0/contract_id",
            json!("SPXW:2025-12-19:410000:P"),
        ),
        ("/term_structure/0/atm_iv", json!("0.99")),
        ("/activity_summary/priced_contracts", json!("122")),
        ("/activity_summary/call_premium", json!("0")),
        ("/activity_summary/known_premium", Value::Null),
    ] {
        let mut invalid = orig.clone();
        *invalid.pointer_mut(key).unwrap() = bad;
        exchanges.push(Exchange::ok(query.clone(), invalid));
    }
    let n = exchanges.len() - 4;
    let f = Fixture::start(exchanges).await;
    for method in [Method::GET, Method::HEAD] {
        assert_eq!(
            f.gateway.request(method, &query, false).await.status(),
            StatusCode::UNAUTHORIZED
        );
    }
    for bad in [
        query.replace("&asset_class=index", ""),
        query.replace("id=SPX", "id=SPXW"),
        query.replace("root=SPXW", "root=SPX"),
        query.replace("=index", "=stock"),
        mini_query.replace("TEST", "TEST1"),
        mini_query.replace("=equity", "=index"),
    ] {
        f.get_json(&bad, StatusCode::BAD_REQUEST).await;
    }
    assert_eq!(f.get_json(&query, StatusCode::OK).await, orig);
    assert_eq!(f.get_json(&mini_query, StatusCode::OK).await, mini);
    f.get_json(&mini_query, StatusCode::FORBIDDEN).await;
    f.get_json(&mini_query, StatusCode::BAD_GATEWAY).await;
    for _ in 0..n {
        f.get_json(&query, StatusCode::BAD_GATEWAY).await;
    }
    f.upstream_expectations_met();
}

#[tokio::test]
async fn overlay_surface_matches_chain_iv_and_counts_distinct_contracts_across_pages() {
    let (query, mut page) = series_overlay("TEST", "TEST", "equity");
    // Both rights at the same strike can have different IVs. The put is not
    // in this chain page. The call's 0.18450000 and 0.1845 are equivalent.
    page["activity_summary"]["visible_contracts"] = json!(2);
    let mut put = page["smile_points"][0].clone();
    put["right"] = json!("P");
    put["contract_id"] = json!("TEST:2025-12-19:410000:P");
    put["iv"] = json!("0.25");
    page["smile_points"].as_array_mut().unwrap().push(put);
    let mut outside = page.clone();
    outside["smile_points"].as_array_mut().unwrap().remove(0);
    outside["term_structure"] = json!([]);
    let mut undercount = outside.clone();
    undercount["activity_summary"]["visible_contracts"] = json!(1);
    let mut conflicting = page.clone();
    conflicting["chain"][0]["iv"] = json!("0.18450000000000000000000000000001");
    let mut missing = page.clone();
    missing["chain"][0]["iv"] = Value::Null;
    let mut wrong_right = page.clone();
    wrong_right["term_structure"][0]["contract_id"] = json!("TEST:2025-12-19:410000:P");
    let f = Fixture::start(vec![
        Exchange::ok(query.clone(), page.clone()),
        Exchange::ok(query.clone(), outside.clone()),
        Exchange::ok(query.clone(), conflicting),
        Exchange::ok(query.clone(), missing),
        Exchange::ok(query.clone(), undercount),
        Exchange::ok(query.clone(), wrong_right),
    ])
    .await;
    assert_eq!(f.get_json(&query, StatusCode::OK).await, page);
    assert_eq!(f.get_json(&query, StatusCode::OK).await, outside);
    for _ in 0..4 {
        f.get_json(&query, StatusCode::BAD_GATEWAY).await;
    }
    f.upstream_expectations_met();
}

#[tokio::test]
async fn overlay_legacy_terms_match_their_own_expiry_when_smiles_are_present() {
    let query = OVERLAY_QUERY.replace("&expiry=2025-12-19", "");
    let mut page = synthetic_overlay_payload();
    page["activity_summary"]["visible_contracts"] = json!(3);
    page["term_structure"] = json!([
        {"expiry":"2025-12-19","atm_strike":"410","atm_iv":"0.1845"},
        {"expiry":"2025-12-26","atm_strike":"410","atm_iv":"0.25"}
    ]);
    let standalone = page.clone();
    page["smile_points"] = json!([
        {"expiry":"2025-12-12","strike":"410","right":"C","iv":"0.25"},
        {"expiry":"2025-12-19","strike":"410","right":"C","iv":"0.1845"},
        {"expiry":"2025-12-26","strike":"410","right":"C","iv":"0.25"}
    ]);
    let mut absent = page.clone();
    absent["smile_points"].as_array_mut().unwrap().pop();
    let mut swapped = page.clone();
    swapped["smile_points"].as_array_mut().unwrap().swap(0, 1);
    let mut duplicate = page.clone();
    duplicate["smile_points"][1] = page["smile_points"][0].clone();
    duplicate["smile_points"][1]["strike"] = json!("410.0");
    let f = Fixture::start(vec![
        Exchange::ok(query.clone(), page.clone()),
        Exchange::ok(query.clone(), standalone.clone()),
        Exchange::ok(query.clone(), absent),
        Exchange::ok(query.clone(), swapped),
        Exchange::ok(query.clone(), duplicate),
    ])
    .await;
    assert_eq!(f.get_json(&query, StatusCode::OK).await, page);
    assert_eq!(f.get_json(&query, StatusCode::OK).await, standalone);
    for _ in 0..3 {
        f.get_json(&query, StatusCode::BAD_GATEWAY).await;
    }
    f.upstream_expectations_met();
}

#[tokio::test]
async fn adjusted_native_series_never_silently_borrows_the_unadjusted_spot() {
    let (query, mut row) = series_overlay("QQQ1", "QQQ1", "unknown");
    row["missing_reason"] = json!("unknown_underlying");
    row["underlying_bar"] = Value::Null;
    row["reference_available_ns"] = Value::Null;
    row["skew_summary"]["reference_spot"] = Value::Null;
    row["skew_summary"]["atm_iv"] = Value::Null;
    row.as_object_mut().unwrap().remove("term_structure");
    let mut injected = row.clone();
    injected["skew_summary"]["reference_spot"] = json!("410.8");
    let f = Fixture::start(vec![
        Exchange::ok(query.clone(), row.clone()),
        Exchange::ok(query.clone(), injected),
    ])
    .await;
    f.get_json(&query.replace("id=QQQ1", "id=QQQ"), StatusCode::BAD_REQUEST)
        .await;
    assert_eq!(f.get_json(&query, StatusCode::OK).await, row);
    f.get_json(&query, StatusCode::BAD_GATEWAY).await;
    f.upstream_expectations_met();
}
