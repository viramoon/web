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
