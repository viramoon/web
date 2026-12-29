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
async fn registration_binds_the_approval_horizon_to_the_definition_not_the_history() {
    fn definition_ref(item: &Value) -> Value {
        let mut details = item["details"].clone();
        details.as_object_mut().unwrap().remove("history");
        let material =
            json!({"factor_id":item["factor_id"],"version":item["version"],"details":details});
        json!({"kind":"factor_definition","id":item["factor_id"],"version":item["version"],
            "digest":format!("sha256:{:x}",Sha256::digest(material.to_string()))})
    }

    let mut original = reviewed();
    original["object_ref"] = definition_ref(&original);
    assert_eq!(
        with_page(original.clone(), StatusCode::OK).await["items"][0],
        original
    );
    for sessions in [1_u32, 2, 37, 1_u32 << 31, u32::MAX] {
        let mut item = reviewed();
        item["details"]["approval_horizon"] = json!(sessions);
        item["object_ref"] = definition_ref(&item);
        assert_eq!(
            with_page(item.clone(), StatusCode::OK).await["items"][0],
            item
        );
        item["details"]["history"][0]["reason"] = json!("Reviewed again");
        assert_eq!(
            with_page(item.clone(), StatusCode::OK).await["items"][0],
            item
        );
        item["object_ref"] = original["object_ref"].clone();
        with_page(item, StatusCode::BAD_GATEWAY).await;
    }
    for invalid in [
        json!(0),
        json!(-1),
        json!(u64::from(u32::MAX) + 1),
        json!("37"),
        json!(true),
        Value::Null,
    ] {
        let mut item = reviewed();
        item["details"]["approval_horizon"] = invalid;
        item["object_ref"] = definition_ref(&item);
        let error = with_page(item, StatusCode::BAD_GATEWAY).await;
        assert_eq!(error["error"]["code"], "finance_invalid_response");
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

#[tokio::test]
async fn reject_mismatched_factor_evidence_at_each_lookup() {
    let web = Gateway::new(
        Router::new()
            .route(FACTORS, get(|| async {
                Json(json!({"schema_version":1,"as_of":END,"items":[reviewed()],"next_cursor":null}))
            }))
            .route(EVALUATIONS, get(|| async {
                Json(json!({"schema_version":1,"as_of":END,"items":[factor_report()],"next_cursor":null}))
            }))
            .route(EVALUATION, get(|| async {
                Json(json!({"schema_version":1,"as_of":END,"item":factor_report()}))
            })),
    ).await;
    for path in [
        "/api/v1/factors/other/evaluations/fit?version=1.0.0",
        "/api/v1/factors/synthetic.factor/evaluations/fit?version=1.0.1",
        "/api/v1/factors/synthetic.factor/evaluations/other?version=1.0.0",
        "/api/v1/factors/other/evaluations",
        "/api/v1/factors/synthetic.factor/evaluations?version=1.0.1&limit=1",
        "/api/v1/factors?factor_id=other",
        "/api/v1/factors?version=1.0.1",
    ] {
        let error = web
            .json(
                web.admin(Request::get(path)),
                Value::Null,
                StatusCode::BAD_GATEWAY,
            )
            .await;
        assert_eq!(error["error"]["code"], "finance_invalid_response");
        assert!(!error.to_string().contains("synthetic.factor"));
    }
    let items = web
        .get("/api/v1/factors/synthetic.factor/evaluations?version=1.0.0&limit=1")
        .await;
    let detail = web.get(&format!("{FACTOR_REPORT_URL}?version=1.0.0")).await;
    assert_eq!(items["items"][0], detail["item"]);
    assert_eq!(
        detail["item"]["windows"][0]["ic"]["1"]["sample_std"],
        Value::Null
    );
}

#[tokio::test]
async fn missing_factor_snapshot_keeps_empty_pages_and_detail_not_found() {
    let empty =
        || async { Json(json!({"schema_version":1,"as_of":null,"items":[],"next_cursor":null})) };
    let web = Gateway::new(
        Router::new()
            .route(FACTORS, get(empty))
            .route(EVALUATIONS, get(empty))
            .route(EVALUATION, get(|| async { StatusCode::NOT_FOUND })),
    )
    .await;
    for path in [
        "/api/v1/factors",
        "/api/v1/factors/synthetic.factor/evaluations?version=1.0.0",
    ] {
        let page = web.get(path).await;
        assert_eq!(page["items"], json!([]));
        assert_eq!(page["as_of"], Value::Null);
    }
    web.json(
        web.admin(Request::get(format!("{FACTOR_REPORT_URL}?version=1.0.0"))),
        Value::Null,
        StatusCode::NOT_FOUND,
    )
    .await;
}
