use super::*;

fn reviewed() -> Value {
    json!({
        "factor_id":"synthetic.factor","version":"1.0.0","state":"out_of_sample_validation",
        "access":access(), "tradable":false, "selectable_for_backtest":false,
        "details":{"kind":"factor","definition":"signed change","parameters":{},
            "unit":"ratio","asset_scope":["SYN"],"data_version":"b".repeat(64),
            "availability_rule":"after close","missing_policy":"exclude","warmup_sessions":"2",
            "history":[{"previous":"research","current":"out_of_sample_validation",
                "reason":"reviewed daily report","evidence_ref":format!("study:{}", "d".repeat(64))}]}
    })
}

async fn with_page(item: Value, expected: StatusCode) -> Value {
    let response = json!({"schema_version":1,"as_of":END,"items":[item],"next_cursor":null});
    let web =
        Gateway::new(Router::new().route(FACTORS, get(move || async move { Json(response) })))
            .await;
    web.json(web.admin(Request::get(FACTORS)), Value::Null, expected)
        .await
}

#[tokio::test]
async fn study_reference_preserves_the_daily_report_digest_but_cannot_promote_a_factor() {
    assert_eq!(
        with_page(reviewed(), StatusCode::OK).await["items"][0],
        reviewed()
    );
    for (key, value) in [
        (
            "/details/history/0/evidence_ref",
            json!("study:private/path"),
        ),
        ("/details/history/0/evidence_ref", json!("study:aaaaaaaa")),
        ("/details/history/0/evidence_ref", Value::Null),
        ("/details/history/0/previous", json!("observe_only")),
        ("/details/history/0/current", json!("backtest_selectable")),
        ("/state", json!("observe_only")),
        ("/tradable", json!(true)),
        ("/selectable_for_backtest", json!(true)),
        ("/access/derive_non_display", json!(false)),
        ("/access/redistribute", json!(true)),
    ] {
        let mut item = reviewed();
        *item.pointer_mut(key).unwrap() = value;
        let denial = with_page(item, StatusCode::BAD_GATEWAY).await;
        assert!(!denial.to_string().contains("private/"));
    }
}

#[tokio::test]
async fn reject_a_report_with_missing_derivative_or_peer_permissions() {
    let mut item = factor_report();
    item["access"]["record_local"] = json!(false);
    let mut other = factor_report();
    other["peer_factors"] =
        json!([{"factor_id":"peer","version":"1.0.0","data_version":"sample","access":access()}]);
    other["peer_factors"][0]["access"]["derive_non_display"] = json!(false);
    let web = Gateway::new(Router::new()
        .route(EVALUATIONS,get(move || async move {
            Json(json!({"schema_version":1,"as_of":END,"items":[item],"next_cursor":null}))
        }))
        .route(EVALUATION,get(move || async move {
            Json(json!({"schema_version":1,"as_of":END,"item":other}))
        }))).await;
    for path in [
        "/api/v1/factors/synthetic.factor/evaluations",
        "/api/v1/factors/synthetic.factor/evaluations/fit?version=1.0.0",
    ] {
        web.json(
            web.admin(Request::get(path)),
            Value::Null,
            StatusCode::BAD_GATEWAY,
        )
        .await;
    }
}
