use super::*;

async fn check_reports(page: Value, query: &str, status: StatusCode) {
    let entry = page.clone();
    let web = Gateway::new(Router::new().route(
        EVALUATIONS,
        get(move |headers: HeaderMap| async move {
            assert_finance_headers(&headers);
            Json(entry)
        }),
    ))
    .await;
    let uri = format!("/api/v1/factors/synthetic.factor/evaluations{query}");
    let data = web
        .json(web.admin(Request::get(uri)), Value::Null, status)
        .await;
    if status == StatusCode::OK {
        assert_eq!(data, page);
    } else {
        assert_eq!(data["error"]["code"], "finance_invalid_response");
    }
}

#[tokio::test]
async fn f8_accepts_arbitrary_positive_horizons_and_rejects_invalid_or_unpermitted_units() {
    let mut report = factor_report();
    let dist = report["windows"][0]["ic"]["1"].clone();
    report["windows"][0]["ic"] = json!({"2":dist,"7":dist,"13":dist,"37":dist});
    report["windows"][0]["redundancy"] = json!({"peer@1.0.0":dist});
    report["peer_factors"] =
        json!([{"factor_id":"peer","version":"1.0.0","data_version":"sample","access":access()}]);
    let page = json!({"schema_version":1,"as_of":END,"items":[report],"next_cursor":"1.0.0@fit"});
    check_reports(page.clone(), "?limit=100", StatusCode::OK).await;
    for (pointer, value) in [
        ("/next_cursor", json!("1.0.0@missing")),
        ("/items/0/peer_factors", json!([])),
        ("/items/0/windows/0/ic", json!({"0":dist})),
        ("/items/0/windows/0/ic", json!({"01":dist})),
        ("/items/0/windows/0/ic", json!({"4294967296":dist})),
        ("/items/0/windows/0/ic/37/mean", json!("1e-10")),
        ("/items/0/windows/0/window/end", json!("2025-12-31")),
        ("/items/0/windows/0/window/end", json!("2026-02-29")),
        (
            "/items/0/windows/0/quantiles/0/cumulative_net_return",
            json!("NaN"),
        ),
        (
            "/items/0/windows/0/benchmark/cumulative_gross_return",
            json!(3),
        ),
    ] {
        let mut bad = page.clone();
        *bad.pointer_mut(pointer).unwrap() = value;
        check_reports(bad, "", StatusCode::BAD_GATEWAY).await;
    }
    let two = json!({"schema_version":1,"as_of":END,"items":[report,report],"next_cursor":null});
    check_reports(two, "", StatusCode::BAD_GATEWAY).await;
    check_reports(page, "?after=1.0.0%40fit", StatusCode::BAD_GATEWAY).await;
}

#[tokio::test]
async fn f8_bad_versions_and_invalid_cursors_are_rejected_before_calling_finance() {
    let web = Gateway::new(Router::new()).await;
    for path in [
        "/api/v1/factors?version=latest",
        "/api/v1/factors?limit=101",
        "/api/v1/factors?after=1.0.0%40wrong",
        "/api/v1/factors/valid/evaluations?limit=0",
        "/api/v1/factors/valid/evaluations?after=wrong%401.0.0",
        "/api/v1/factors/valid/evaluations/fit?version=1.02.3",
    ] {
        let err = web
            .json(
                web.admin(Request::get(path)),
                Value::Null,
                StatusCode::BAD_REQUEST,
            )
            .await;
        assert_eq!(err["error"]["code"], "invalid_factor_query");
    }
}
