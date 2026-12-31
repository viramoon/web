//! Synthetic partial days and exact decimal prices, through the real admin gateway.
use super::*;

const ROOT: &str = "/api/v1/market/radar/coverage";
const STOCK: &str =
    "/api/v1/market/radar/coverage?symbol=TEST&start=2025-11-27&end=2025-11-28&detail=2025-11-28";
const OPTION: &str = "/api/v1/market/radar/coverage?symbol=TEST&start=2025-11-27&end=2025-11-28&expiry=2025-12-19&strike=101.500&right=P&detail=2025-11-28";
fn page(option: bool) -> Value {
    let mut v = json!({"symbol":"TEST","as_of":"2025-11-28T18:19:00+00:00","asset":"equity","expiry":null,"right":null,"strike":null,
        "access":{"source":"ibkr","product":"underlying","license":"synthetic","display_live":true,
            "derive_non_display":true,"record_local":true,"backup_personal_drive":false},
        "detail":"2025-11-28","days":[
        {"session_date":"2025-11-27","state":"closed","start_minute":570,"reason":null,"minutes":""},
        {"session_date":"2025-11-28","state":"retry","start_minute":570,"reason":"partial","minutes":format!("b{}","n".repeat(209))}],
        "bars":[{"minute":570,"open":"1.000000123","high":"2","low":"1","close":"1.1","volume":"3.5","trades":null}]});
    if option {
        v["access"]["source"] = "thetadata".into();
        v["access"]["product"] = "options".into();
        v["asset"] = "option".into();
        v["strike"] = "101.500".into();
        v["right"] = "P".into();
        v["expiry"] = "2025-12-19".into();
        v["days"][1]["minutes"] = format!("pzq{}", "n".repeat(207)).into();
        v["days"][1]["state"] = "checked".into();
        v["days"][1]["reason"] = Value::Null;
        v["bars"][0]["volume"] = "8".into();
        v["bars"][0]["trades"] = "2".into();
    }
    v
}

#[tokio::test]
async fn authorized_exact_minute_detail_and_downgraded_licenses() {
    let mut denied = page(true);
    denied["access"]["display_live"] = false.into();
    let mut stock = page(false);
    stock["private_data"] = json!("filtered");
    let f = Fixture::start(vec![
        Exchange::ok(STOCK.into(), stock),
        Exchange::ok(OPTION.into(), page(true)),
        Exchange::ok(OPTION.into(), denied),
    ])
    .await;
    for method in [Method::GET, Method::HEAD] {
        assert_eq!(
            f.gateway.request(method, ROOT, false).await.status(),
            StatusCode::UNAUTHORIZED
        );
    }
    assert_eq!(f.get_json(STOCK, StatusCode::OK).await, page(false));
    assert_eq!(f.get_json(OPTION, StatusCode::OK).await, page(true));
    f.get_json(OPTION, StatusCode::FORBIDDEN).await;
    f.upstream_expectations_met();
    let doc = serde_json::to_value(crate::openapi()).unwrap();
    assert_eq!(
        doc["paths"][ROOT]["get"]["security"],
        json!([{"adminBearer":[]},{"adminSession":[]}])
    );
    assert_eq!(
        doc["paths"][ROOT]["get"]["responses"]["200"]["content"]["application/json"]["schema"]["$ref"],
        "#/components/schemas/MinuteCoverage"
    );
}

#[tokio::test]
async fn invalid_stop_in_a_retry_or_checked_window_cannot_be_displayed() {
    let mut equity = page(false);
    equity["days"][1]["minutes"] = format!("b{}", "x".repeat(209)).into();
    let mut option = page(true);
    option["days"][1]["minutes"] = format!("p{}", "w".repeat(209)).into();
    let f = Fixture::start(vec![
        Exchange::ok(STOCK.into(), equity),
        Exchange::ok(OPTION.into(), option),
    ])
    .await;
    for path in [STOCK, OPTION] {
        f.get_json(path, StatusCode::BAD_GATEWAY).await;
    }
    f.upstream_expectations_met();
}

#[tokio::test]
async fn reject_wrong_minutes_contracts_clocks_and_invalid_bars() {
    let variants = [
        ("/asset", json!("index")),
        ("/symbol", json!("OTHER")),
        ("/expiry", json!("2025-12-20")),
        ("/strike", json!("101")),
        ("/days/1/session_date", json!("2025-11-27")),
        ("/days/1/minutes", json!("b!".repeat(105))),
        ("/days/1/minutes", json!("f".repeat(210))),
        ("/days/1/minutes", json!("n".repeat(210))),
        ("/days/1/reason", json!("private")),
        ("/days/1/start_minute", json!(900)),
        ("/as_of", json!("2025-11-27T10:00:00Z")),
        ("/bars/0/minute", json!(571)),
        ("/bars/0/low", json!("1.2")),
        ("/bars/0/volume", json!("0")),
        ("/bars/0/trades", json!("9")),
        ("/bars", json!([])),
    ];
    let f = Fixture::start(
        variants
            .iter()
            .map(|(pointer, value)| {
                let mut v = page(true);
                *v.pointer_mut(pointer).unwrap() = value.clone();
                Exchange::ok(OPTION.into(), v)
            })
            .collect(),
    )
    .await;
    for _ in variants {
        f.get_json(OPTION, StatusCode::BAD_GATEWAY).await;
    }
    f.upstream_expectations_met();
}

#[tokio::test]
async fn coverage_needs_a_complete_identity_and_bounded_window_before_reading() {
    let gateway = Gateway::new("http://127.0.0.1:1".into());
    for s in [
        "symbol=DU001&start=2025-10-01&end=2025-10-31",
        "symbol=TEST&start=2025-10-01&end=2025-10-31&right=P",
        "symbol=VX-20250230&start=2025-01-01&end=2025-02-20",
        "symbol=TEST&start=2025-10-01&end=2025-10-31&detail=2025-11-28",
        "symbol=TEST&start=2025-02-01&end=2025-10-31",
        "symbol=TEST&start=2025-10-01&end=2025-10-31&expiry=2025-12-19&strike=1.1234&right=C",
    ] {
        gateway
            .get_json(&format!("{ROOT}?{s}"), StatusCode::BAD_REQUEST)
            .await;
    }
}

#[tokio::test]
async fn reference_indexes_use_their_actual_asset_and_only_tick_is_signed() {
    for symbol in [
        "INDU",
        "NDX",
        "SPX",
        "VIX",
        "VVIX",
        "XSP",
        "RUT",
        "TICK-NYSE",
        "TICK-NASD",
        "TRIN-NYSE",
        "TRIN-NASD",
        "AD-NYSE",
        "AD-NASD",
        "VOL-NYSE",
        "VOL-NASD",
    ] {
        let path = STOCK.replace("TEST", symbol);
        let mut data = page(false);
        data["symbol"] = symbol.into();
        data["asset"] = "index".into();
        data["bars"][0]["volume"] = Value::Null;
        if symbol.starts_with("TICK-") {
            data["bars"][0]["open"] = "0".into();
            data["bars"][0]["low"] = "-125".into();
            data["bars"][0]["close"] = "-100".into();
        }
        let mut bad = data.clone();
        bad["bars"][0]["low"] = if symbol.starts_with("TICK-") {
            "-100000001"
        } else {
            "0"
        }
        .into();
        let f = Fixture::start(vec![
            Exchange::ok(path.clone(), data.clone()),
            Exchange::ok(path.clone(), bad),
        ])
        .await;
        assert_eq!(f.get_json(&path, StatusCode::OK).await, data);
        f.get_json(&path, StatusCode::BAD_GATEWAY).await;
        f.upstream_expectations_met();
    }
}

fn future_page(symbol: &str, length: usize) -> Value {
    let mut data = page(false);
    data["symbol"] = symbol.into();
    data["asset"] = "future".into();
    data["as_of"] = "2025-11-28T17:05:00-05:00".into();
    data["days"][0]["start_minute"] = 0.into();
    data["days"][1]["start_minute"] = 0.into();
    data["days"][1]["minutes"] = format!("b{}", "n".repeat(length - 1)).into();
    data["bars"][0]["minute"] = 0.into();
    data["bars"][0]["volume"] = "3".into();
    data
}

#[tokio::test]
async fn dated_futures_accept_full_and_short_sessions_and_legacy_cash_history() {
    for family in [
        "VX", "VXM", "ES", "NQ", "RTY", "SOFR", "6E", "YM", "ZN", "ZB", "GC", "CL",
    ] {
        let symbol = format!("{family}-20251219");
        let path = STOCK.replace("TEST", &symbol);
        let data = future_page(&symbol, 1140);
        let f = Fixture::start(vec![Exchange::ok(path.clone(), data.clone())]).await;
        assert_eq!(f.get_json(&path, StatusCode::OK).await, data);
        f.upstream_expectations_met();
    }
    let mut old = page(false);
    old["symbol"] = "VX-20251219".into();
    old["asset"] = "future".into();
    let path = STOCK.replace("TEST", "VX-20251219");
    let f = Fixture::start(vec![Exchange::ok(path.clone(), old.clone())]).await;
    assert_eq!(f.get_json(&path, StatusCode::OK).await, old);
    f.upstream_expectations_met();
}

#[tokio::test]
async fn overnight_mask_tracks_the_previous_evening_and_two_second_close_delay() {
    let symbol = "6E-20251215";
    let path = STOCK
        .replace("TEST", symbol)
        .replace("2025-11-27", "2025-11-23")
        .replace("2025-11-28", "2025-11-24");
    for (as_of, closed, expected) in [
        ("2025-11-23T17:59:59-05:00", 0, StatusCode::BAD_GATEWAY),
        ("2025-11-23T18:00:00-05:00", 0, StatusCode::OK),
        ("2025-11-23T18:01:01-05:00", 0, StatusCode::OK),
        ("2025-11-23T18:01:01-05:00", 1, StatusCode::BAD_GATEWAY),
        ("2025-11-23T18:01:02-05:00", 1, StatusCode::OK),
        ("2025-11-24T00:00:01-05:00", 359, StatusCode::OK),
        ("2025-11-24T00:00:02-05:00", 360, StatusCode::OK),
        ("2025-11-24T00:00:02-05:00", 359, StatusCode::BAD_GATEWAY),
        ("2025-11-24T17:00:02-05:00", 1380, StatusCode::OK),
    ] {
        let mut data = future_page(symbol, 1380);
        data["as_of"] = as_of.into();
        data["days"][0]["session_date"] = "2025-11-23".into();
        data["days"][1]["session_date"] = "2025-11-24".into();
        data["detail"] = "2025-11-24".into();
        data["days"][1]["minutes"] = if closed == 0 {
            data["bars"] = json!([]);
            "f".repeat(1380)
        } else {
            format!("b{}{}", "n".repeat(closed - 1), "f".repeat(1380 - closed))
        }
        .into();
        let f = Fixture::start(vec![Exchange::ok(path.clone(), data.clone())]).await;
        let result = f.get_json(&path, expected).await;
        if expected == StatusCode::OK {
            assert_eq!(result, data);
        }
        f.upstream_expectations_met();
    }
}

#[tokio::test]
async fn reject_shortened_overnight_masks_wrong_asset_and_expired_futures() {
    for (symbol, length) in [("6E-20251215", 1379), ("TEST", 1380), ("VX-20251128", 1140)] {
        let path = STOCK.replace("TEST", symbol);
        let mut data = future_page(symbol, length);
        if symbol == "TEST" {
            data["asset"] = "equity".into();
        }
        let f = Fixture::start(vec![Exchange::ok(path.clone(), data)]).await;
        f.get_json(&path, StatusCode::BAD_GATEWAY).await;
        f.upstream_expectations_met();
    }
    let gateway = Gateway::new("http://127.0.0.1:1".into());
    for symbol in [
        "6E",
        "6E-20250229",
        "6E-202512",
        "7E-20251215",
        "6E-20251215X",
    ] {
        gateway
            .get_json(&STOCK.replace("TEST", symbol), StatusCode::BAD_REQUEST)
            .await;
    }
    for symbol in ["6E-20251215", "ES-20251219"] {
        gateway
            .get_json(&OPTION.replace("TEST", symbol), StatusCode::BAD_REQUEST)
            .await;
    }
}

#[tokio::test]
async fn final_future_session_requires_a_matching_instant_and_closed_suffix() {
    // 18:00 on the preceding evening to 09:30 Eastern. Keep all 1,140
    // positions from the short-day ledger so a sparse receipt stays verifiable.
    let symbol = "ES-20251128";
    let path = STOCK.replace("TEST", symbol);
    let mut data = future_page(symbol, 1140);
    let mask = format!("b{}{}", "n".repeat(929), "o".repeat(210));
    data["days"][1]["minutes"] = mask.clone().into();
    data["days"][1]["last_trade_at"] = "2025-11-28T14:30:00Z".into();
    let mut intraday = data.clone();
    intraday["as_of"] = "2025-11-28T14:29:00Z".into();
    intraday["days"][1]["minutes"] = format!("b{}ff{}", "n".repeat(927), "o".repeat(210)).into();
    let mut full = data.clone();
    full["days"][1]["last_trade_at"] = "2025-11-28T18:00:00Z".into();
    full["days"][1]["minutes"] = format!("b{}", "n".repeat(1139)).into();
    for ok in [data.clone(), intraday, full] {
        let f = Fixture::start(vec![Exchange::ok(path.clone(), ok.clone())]).await;
        assert_eq!(f.get_json(&path, StatusCode::OK).await, ok);
        f.upstream_expectations_met();
    }
    for (field, value) in [
        ("last_trade_at", Value::Null),
        ("last_trade_at", json!("2025-11-28T14:31:00Z")),
        ("last_trade_at", json!("2025-11-27T14:30:00Z")),
        ("last_trade_at", json!("bad-clock")),
        (
            "minutes",
            json!(format!("b{}{}", "n".repeat(928), "o".repeat(210))),
        ),
        ("minutes", json!(mask.replacen("o", "n", 1))),
        ("minutes", json!(mask.replacen("n", "o", 1))),
        ("minutes", json!(mask.replacen("o", "b", 1))),
    ] {
        let mut bad = data.clone();
        bad["days"][1][field] = value;
        let f = Fixture::start(vec![Exchange::ok(path.clone(), bad)]).await;
        f.get_json(&path, StatusCode::BAD_GATEWAY).await;
        f.upstream_expectations_met();
    }
    for wrong in ["ES-20251127", "ES-20251219"] {
        let mut bad = data.clone();
        bad["symbol"] = wrong.into();
        let other = STOCK.replace("TEST", wrong);
        let f = Fixture::start(vec![Exchange::ok(other.clone(), bad)]).await;
        f.get_json(&other, StatusCode::BAD_GATEWAY).await;
        f.upstream_expectations_met();
    }
    let mut stock = page(false);
    stock["days"][1]["last_trade_at"] = data["days"][1]["last_trade_at"].clone();
    let f = Fixture::start(vec![Exchange::ok(STOCK.into(), stock)]).await;
    f.get_json(STOCK, StatusCode::BAD_GATEWAY).await;
    f.upstream_expectations_met();
}

#[tokio::test]
async fn mini_is_separate_from_ib_legacy_and_requires_its_own_display_grant() {
    let path = STOCK.replace("TEST", "EQUS.MINI%3ATEST");
    let mut mini = page(false);
    mini["access"]["source"] = json!("databento");
    mini["access"]["product"] = json!("equs.mini");
    mini["bars"][0]["volume"] = json!("3");
    mini["days"][1]["receipt"] = json!({
        "partition_key": "a".repeat(64),
        "archive_replicas_verified": false,
        "research_snapshot_published": false,
        "attempt_count": 0,
        "due_ms": 1764355000000i64,
        "failure_cause": "partial",
        "settled_sparse": false
    });
    let mut denied = mini.clone();
    denied["access"]["display_live"] = json!(false);
    let mut summary = mini.clone();
    summary["access"]["product"] = json!("equs.summary");
    let mut fractional = mini.clone();
    fractional["bars"][0]["volume"] = json!("3.5");
    let mut sparse = mini.clone();
    sparse["days"][1]["reason"] = json!("no_trade_confirmed");
    let f = Fixture::start(vec![
        Exchange::ok(path.clone(), mini.clone()),
        Exchange::ok(path.clone(), denied),
        Exchange::ok(path.clone(), summary),
        Exchange::ok(path.clone(), fractional),
        Exchange::ok(path.clone(), sparse),
        Exchange::ok(path.clone(), page(false)),
        Exchange::ok(STOCK.into(), mini.clone()),
    ])
    .await;
    for invalid in [
        OPTION.replace("TEST", "EQUS.MINI%3ATEST"),
        STOCK.replace("TEST", "EQUS.SUMMARY%3ATEST"),
        STOCK.replace("TEST", "EQUS.MINI%3AINDU"),
        STOCK.replace("TEST", "EQUS.MINI%3AVX-20251219"),
        STOCK.replace("TEST", "EQUS.MINI%3ADU001"),
    ] {
        f.get_json(&invalid, StatusCode::BAD_REQUEST).await;
    }
    assert_eq!(
        f.gateway.request(Method::GET, &path, false).await.status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(f.get_json(&path, StatusCode::OK).await, mini);
    f.get_json(&path, StatusCode::FORBIDDEN).await;
    for _ in 0..4 {
        f.get_json(&path, StatusCode::BAD_GATEWAY).await;
    }
    f.get_json(STOCK, StatusCode::BAD_GATEWAY).await;
    f.upstream_expectations_met();
}
