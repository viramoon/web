use super::*;
use crate::backtests::review::{BARS, BLOCKED, FILLS, SERIES};

const PUBLIC_JOB: i64 = (1 << 53) + 1;
const PRIVATE_JOB: i64 = 7;
const OLD_JOB: i64 = 9;

fn path(template: &str, id: i64) -> String {
    template.replace("{id}", &id.to_string())
}

fn unavailable(reason: &str) -> Value {
    json!({
        "state": "unavailable", "reason": reason, "account_kind": null,
        "price_basis": null, "equity": [], "benchmark_title": null, "benchmark_reason": null
    })
}

#[tokio::test]
async fn backtest_review_inherits_visibility_and_preserves_series_precision() {
    let stub = Router::new().route(
        SERIES,
        get(
            |RoutePath(id): RoutePath<i64>, uri: Uri, headers: HeaderMap| async move {
                assert_finance_headers(&headers);
                if id == OLD_JOB {
                    assert_eq!(uri.query(), Some("visibility=legacy"));
                    return Json(unavailable("legacy_job")).into_response();
                }
                if id == PRIVATE_JOB && uri.query() == Some("visibility=legacy") {
                    return (
                        StatusCode::NOT_FOUND,
                        Json(json!({"error":{"code":"job_not_found","message":"No such job"}})),
                    )
                        .into_response();
                }
                assert!(matches!(id, PUBLIC_JOB | PRIVATE_JOB));
                assert_eq!(
                    uri.query(),
                    (id == PUBLIC_JOB).then_some("visibility=legacy")
                );
                Json(json!({
                    "state": "available", "reason": null, "account_kind": "cash",
                    "price_basis": "synthetic_raw", "benchmark_title": null,
                    "benchmark_reason": "not_configured", "equity": [{
                        "session": "2026-01-02", "net_equity": PRECISE,
                        "drawdown_pct": "0.00", "benchmark_equity": null
                    }]
                }))
                .into_response()
            },
        ),
    );
    let web = Gateway::new(stub).await;
    let public = web
        .json(
            Request::get(path(SERIES, PUBLIC_JOB)),
            Value::Null,
            StatusCode::OK,
        )
        .await;
    assert_eq!(public["equity"][0]["net_equity"], PRECISE);
    assert_eq!(public["equity"][0]["drawdown_pct"], "0.00");
    assert!(public["equity"][0]["benchmark_equity"].is_null());
    assert_eq!(public["benchmark_reason"], "not_configured");

    let private = path(SERIES, PRIVATE_JOB);
    web.json(Request::get(&private), Value::Null, StatusCode::NOT_FOUND)
        .await;
    let forged = format!("{private}?visibility=all");
    web.json(
        Request::get(forged),
        Value::Null,
        StatusCode::UNPROCESSABLE_ENTITY,
    )
    .await;
    assert_eq!(web.get(&private).await["state"], "available");

    let old = web
        .json(
            Request::get(path(SERIES, OLD_JOB)),
            Value::Null,
            StatusCode::OK,
        )
        .await;
    assert_eq!(old["state"], "unavailable");
    assert_eq!(old["reason"], "legacy_job");
}

#[tokio::test]
async fn backtest_review_market_read_checks_permissions_before_forwarding_bar_window() {
    let stub = Router::new().route(
        BARS,
        get(
            |RoutePath(id): RoutePath<i64>, uri: Uri, headers: HeaderMap| async move {
                assert_finance_headers(&headers);
                assert_eq!(
                    uri.query(),
                    Some("instrument_id=TEST.XNYS&start=2026-01-02&end=2026-01-06&padding=20")
                );
                Json(json!({
                    "state": "unavailable", "instrument_id": "TEST.XNYS", "bars": [],
                    "reason": if id == PRIVATE_JOB { "source_not_allowed" } else { "no_bars" }
                }))
            },
        ),
    );
    let web = Gateway::new(stub).await;
    let url = |id| {
        format!(
            "{}?instrument_id=TEST.XNYS&start=2026-01-02&end=2026-01-06&padding=20",
            path(BARS, id)
        )
    };
    let private = url(PRIVATE_JOB);
    web.json(
        Request::get(&private),
        Value::Null,
        StatusCode::UNAUTHORIZED,
    )
    .await;
    let denied = web.get(&private).await;
    assert_eq!(denied["state"], "unavailable");
    assert_eq!(denied["reason"], "source_not_allowed");
    assert_eq!(web.get(&url(PUBLIC_JOB)).await["reason"], "no_bars");

    let login = web
        .send(
            web.admin(Request::post("/api/v1/admin/session"))
                .header(header::ORIGIN, ORIGIN),
            Body::empty(),
        )
        .await;
    assert_eq!(login.status(), StatusCode::CREATED);
    let cookie = login.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    web.json(
        Request::get(&private)
            .header(header::COOKIE, cookie)
            .header(header::ORIGIN, "https://cross.example.test"),
        Value::Null,
        StatusCode::FORBIDDEN,
    )
    .await;
    let session = web
        .json(
            Request::get(&private)
                .header(header::COOKIE, cookie)
                .header(header::ORIGIN, ORIGIN),
            Value::Null,
            StatusCode::OK,
        )
        .await;
    assert_eq!(session["reason"], "source_not_allowed");

    let invented_source = format!("{private}&source=display");
    web.json(
        web.admin(Request::get(invented_source)),
        Value::Null,
        StatusCode::UNPROCESSABLE_ENTITY,
    )
    .await;
}

#[tokio::test]
async fn backtest_review_proxies_filtered_pages_and_preserves_missing_decision_fields() {
    let stub = Router::new()
        .route(
            FILLS,
            get(|uri: Uri, headers: HeaderMap| async move {
                assert_finance_headers(&headers);
                let (sequence, next) = match uri.query() {
                    Some("limit=1&instrument_id=TEST.XNYS&start=2026-01-02&end=2026-01-06&visibility=legacy") => (18, Some(18)),
                    Some("cursor=18&limit=1&instrument_id=TEST.XNYS&start=2026-01-02&end=2026-01-06&visibility=legacy") => (21, None),
                    unexpected => panic!("unexpected fill query {unexpected:?}"),
                };
                Json(json!({
                    "state": "available", "reason": null, "next_cursor": next,
                    "items": [{
                        "sequence": sequence, "instrument_id": "TEST.XNYS", "order_id": "sma-synthetic",
                        "execution_session": "2026-01-06", "executed_at": null, "side": "buy",
                        "quantity": "1.00", "price": PRECISE, "commission": "0.10", "slippage_cost": null,
                        "decision": {
                            "signal_session": "2026-01-02", "signal_at": null, "signal_close_price": null,
                            "close_price": null, "execution_price": PRECISE, "commission": "0.10",
                            "slippage_cost": null, "target_quantity": "1.00", "target_weight": null,
                            "requested_quantity": "1.00", "filled_quantity": "1.00", "reason": null,
                            "indicators": {"fast_sma": PRECISE, "slow_sma": null}, "factor_rank": null,
                            "claims": []
                        }
                    }]
                }))
            }),
        )
        .route(
            BLOCKED,
            get(|uri: Uri, headers: HeaderMap| async move {
                assert_finance_headers(&headers);
                assert_eq!(
                    uri.query(),
                    Some("cursor=5&limit=500&reason=margin_mark_unavailable")
                );
                Json(json!({
                    "state": "available", "reason": null, "next_cursor": null,
                    "items": [{
                        "sequence": 11, "instrument_id": "TEST.XNYS", "status": "blocked",
                        "reason": "margin_mark_unavailable", "requested_quantity": "10.00",
                        "signal_session": "2026-01-02", "execution_session": "2026-01-06",
                        "filled_quantity": null, "available_volume": null, "cash_shortfall": null
                    }]
                }))
            }),
        );
    let web = Gateway::new(stub).await;
    let fills = path(FILLS, PUBLIC_JOB);
    let filters = "limit=1&instrument_id=TEST.XNYS&start=2026-01-02&end=2026-01-06";
    let first = web
        .json(
            Request::get(format!("{fills}?{filters}")),
            Value::Null,
            StatusCode::OK,
        )
        .await;
    let next = first["next_cursor"].as_i64().unwrap();
    assert_eq!(next, 18);
    assert_eq!(first["items"][0]["price"], PRECISE);
    let decision = &first["items"][0]["decision"];
    assert_eq!(decision["indicators"]["fast_sma"], PRECISE);
    assert!(decision["indicators"]["slow_sma"].is_null());
    assert!(decision["signal_at"].is_null());
    assert!(decision["slippage_cost"].is_null());
    let last = web
        .json(
            Request::get(format!("{fills}?cursor={next}&{filters}")),
            Value::Null,
            StatusCode::OK,
        )
        .await;
    assert_eq!(last["items"][0]["sequence"], 21);
    assert!(last["next_cursor"].is_null());

    let blocked = web
        .get(&format!(
            "{}?cursor=5&limit=500&reason=margin_mark_unavailable",
            path(BLOCKED, PRIVATE_JOB)
        ))
        .await;
    assert_eq!(blocked["items"][0]["reason"], "margin_mark_unavailable");
    assert_eq!(blocked["items"][0]["requested_quantity"], "10.00");
    assert!(blocked["items"][0]["cash_shortfall"].is_null());
}

#[test]
fn backtest_review_openapi_hides_internal_visibility_and_documents_market_access() {
    let spec = crate::openapi();
    for path in [SERIES, FILLS, BLOCKED, BARS] {
        let operation = &spec["paths"][path]["get"];
        assert!(operation["responses"].get("500").is_none());
        assert!(operation["responses"].get("502").is_some());
        assert!(
            operation["parameters"]
                .as_array()
                .unwrap()
                .iter()
                .all(|parameter| parameter["name"] != "visibility")
        );
        let security = operation["security"].as_array().unwrap();
        assert_eq!(security.contains(&json!({})), path != BARS);
        assert!(security.contains(&json!({ "adminBearer": [] })));
        assert!(security.contains(&json!({ "adminSession": [] })));
        assert_eq!(operation["responses"].get("429").is_some(), path == BARS);
    }
}
