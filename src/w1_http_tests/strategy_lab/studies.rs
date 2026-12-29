use super::*;

fn ledger() -> Value {
    let groups = json!(
        (1..=5)
            .map(|i| json!({"bucket":i,"count":1,"mean_return":"-0.0411122222222222111"}))
            .collect::<Vec<_>>()
    );
    let metrics = json!({"total_return":"-0.0123456789012345678","annual_return":"-0.05","sharpe":"-0.2","max_drawdown":"0.1","p95_drawdown":"0.08","trades":1});
    let mut run = backtest();
    run["run_id"] = json!("c".repeat(64));
    run["metrics"] = metrics.clone();
    run["validation_metrics"] = metrics;
    run["validation_sharpe"] = json!("-0.2");
    run["training_periods"] = json!(12);
    run["validation_periods"] = json!(5);
    run["factors"] = json!([{"id":"vol","p95_drawdown":null,"quintiles":groups}]);
    let trial = json!({"label":"检验","primary_factor":{"id":"vol","version":"1"},"replayable":true,"result":run,"factors":[{"id":"vol","version":"1"}],"stops":1,"path_digest":"a".repeat(64),
        "curve":[{"date":"2026-01-23","total_return":"-0.0123456789012345678","drawdown":"0.08"}],
        "funnel":{"periods":5,"passed_gates":4,"passed_score":2,"funded":1},
        "segments":[{"start":"2026-01-19","end":"2026-01-23","trades":1,"total_return":"-0.0123456789012345678"}],
        "horizon_days":1,"horizon_groups":groups});
    let data = json!({"clock":"public","domain":"synthetic","instrument":"XYZ","frequency":"daily","version":"v1","digest":"a".repeat(64),
        "start":"2026-01-01","end":"2026-01-23","validation_start":"2026-01-19","annual_periods":252,"as_of":"2026-01-24T00:00:00Z","fields":["example"]});
    let clear = json!({"status":"clear","observation":"已核对时钟","impact":"","follow_up":""});
    let round = json!({"number":1,"failure_count":0,"feedback":{"framework":clear,"data":clear},"parent":null,"digest":"b".repeat(64),"scope":"d".repeat(64),"venue":"simulated_colab",
        "registered_at":"2026-01-24T03:00:00Z","method":"按期检验","hypothesis":"合成假设","expected":"方向为正",
        "change":"","finding":"未通过","counterexample":"回撤超限","next_step":"改变窗口","verdict":"reject","data":data,"models":[],"exhibits":[{"title":"观测","description":"","kind":"line","columns":[{"name":"日期","unit":"date"},{"name":"变动","unit":"percent"}],"rows":[["2026-01-19","-0.011234567890123456"]]}],"trials":[trial]});
    json!({"schema":"strategy-studies.v1","next_cursor":null,"scope":null,"models":[],"studies":[{"id":"s","title":"实验","question":"是否成立","documents":[],"rounds":[round]}]})
}

#[tokio::test]
async fn studies_are_private_read_only_and_reject_inconsistent_trials() {
    let (app, admin, dir) = fixture(None);
    let get = |uri: &str| Request::get(uri).header(header::AUTHORIZATION, &admin);
    let bad = send(&app, get(&format!("{STUDIES}?file=x")), Body::empty()).await;
    assert_eq!(bad.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert!(!dir.path().join("invoked").exists());
    let file = dir.path().join("studies.json");
    let record = ledger();
    fs::write(&file, record.to_string()).unwrap();
    let ok = send(&app, get(STUDIES), Body::empty()).await;
    assert_eq!(ok.status(), StatusCode::OK);
    assert_no_store(&ok);
    assert_eq!(response_json(ok).await, record);
    let mut dated = record.clone();
    dated["studies"][0]["rounds"][0]["data"]["first_settlement"] = json!("2026-01-19");
    for (signal, code) in [
        ("2026-01-16", StatusCode::OK),
        ("2026-01-20", StatusCode::BAD_GATEWAY),
    ] {
        dated["studies"][0]["rounds"][0]["data"]["first_signal"] = json!(signal);
        fs::write(&file, dated.to_string()).unwrap();
        let r = send(&app, get(STUDIES), Body::empty()).await;
        assert_eq!(r.status(), code);
    }
    for (key, value) in [
        ("path_digest", json!("x")),
        ("horizon_days", json!(0)),
        ("horizon_days", json!(2)),
        ("horizon_groups", json!([])),
        ("raw_records", json!("PRIVATE_RAW")),
        (
            "funnel",
            json!({"periods":5,"passed_gates":2,"passed_score":3,"funded":1}),
        ),
        (
            "curve",
            json!([{"date":"2025-01-01","total_return":"NaN","drawdown":"0"}]),
        ),
    ] {
        let mut bad = record.clone();
        bad["studies"][0]["rounds"][0]["trials"][0][key] = value;
        fs::write(&file, bad.to_string()).unwrap();
        let r = send(&app, get(STUDIES), Body::empty()).await;
        assert_eq!(r.status(), StatusCode::BAD_GATEWAY);
        assert_no_store(&r);
        assert!(!response_json(r).await.to_string().contains("PRIVATE"));
    }
    fs::write(dir.path().join("mode"), "forbidden").unwrap();
    let revoked = send(&app, get(STUDIES), Body::empty()).await;
    assert_eq!(revoked.status(), StatusCode::FORBIDDEN);
    assert_no_store(&revoked);
}

#[tokio::test]
async fn study_timeout_and_scope_mismatch_fail_closed() {
    let (app, admin, dir) = fixture(Some(150));
    fs::write(dir.path().join("mode"), "wait").unwrap();
    let r = send(
        &app,
        Request::get(STUDIES).header(header::AUTHORIZATION, &admin),
        Body::empty(),
    )
    .await;
    assert_eq!(r.status(), StatusCode::GATEWAY_TIMEOUT);
    assert_no_store(&r);
    let (app, admin, _dir) = fixture(None);
    for (scope, code) in [
        (Value::Null, 422),
        (json!("bad"), 422),
        (json!("f".repeat(64)), 409),
        (json!("d".repeat(64)), 200),
    ] {
        let mut req = backtest();
        req["scope"] = scope;
        let r = send(&app, post(BACKTEST, &admin), req.to_string()).await;
        assert_eq!(r.status(), code);
    }
}

#[tokio::test]
async fn standalone_exhibits_allow_gaps_but_no_private_extensions_or_mixed_axes() {
    let (app, admin, dir) = fixture(None);
    let mut record = ledger();
    let round = &mut record["studies"][0]["rounds"][0];
    round["trials"] = json!([]);
    round["exhibits"][0]["rows"][0][1] = json!("");
    let path = dir.path().join("studies.json");
    let get = || Request::get(STUDIES).header(header::AUTHORIZATION, &admin);
    fs::write(&path, record.to_string()).unwrap();
    let ok = send(&app, get(), Body::empty()).await;
    assert_eq!(ok.status(), StatusCode::OK);
    assert_eq!(response_json(ok).await, record);
    for (count, expected) in [(24, StatusCode::OK), (25, StatusCode::BAD_GATEWAY)] {
        let mut copy = record.clone();
        let blocks = &mut copy["studies"][0]["rounds"][0]["exhibits"];
        *blocks = Value::Array(vec![blocks[0].clone(); count]);
        fs::write(&path, copy.to_string()).unwrap();
        let result = send(&app, get(), Body::empty()).await;
        assert_eq!(result.status(), expected);
        if count == 24 {
            assert_eq!(response_json(result).await, copy);
        }
    }
    for (key, value) in [
        ("rows", json!([["2026-01-03", "1e-5"]])),
        ("rows", json!([["2026-01-03"]])),
        ("rows", json!([["2026-01-03", 0]])),
        (
            "columns",
            json!([{"name":"date","unit":"text"},{"name":"time","unit":"date"}]),
        ),
        ("model_path", json!("/PRIVATE_PATH")),
        ("kind", json!("html")),
    ] {
        let mut copy = record.clone();
        copy["studies"][0]["rounds"][0]["exhibits"][0][key] = value;
        fs::write(&path, copy.to_string()).unwrap();
        let bad = send(&app, get(), Body::empty()).await;
        assert_eq!(bad.status(), StatusCode::BAD_GATEWAY);
        assert_no_store(&bad);
    }
}

#[tokio::test]
async fn aborted_studies_require_both_reviews_and_cannot_report_results() {
    let (app, admin, dir) = fixture(None);
    let mut record = ledger();
    let round = &mut record["studies"][0]["rounds"][0];
    let trial = round["trials"].take();
    round["trials"] = json!([]);
    round["exhibits"] = json!([]);
    round["verdict"] = json!("aborted");
    round["failure_count"] = json!(2);
    round["feedback"]["data"] = json!({"status":"blocked","observation":"缺列","impact":"无法估计","follow_up":"补齐后复核"});
    let path = dir.path().join("studies.json");
    let get = || Request::get(STUDIES).header(header::AUTHORIZATION, &admin);
    fs::write(&path, record.to_string()).unwrap();
    let ok = send(&app, get(), Body::empty()).await;
    assert_eq!(ok.status(), StatusCode::OK);
    assert_eq!(response_json(ok).await, record);
    for (field, value) in [
        ("/trials", trial),
        ("/failure_count", json!(-1)),
        ("/finding", json!("")),
        ("/feedback/data/impact", json!("  ")),
        ("/feedback/framework/observation", json!("")),
        ("/feedback/framework", Value::Null),
        ("/feedback/data/status", json!("pending")),
        ("/verdict", json!("retain")),
    ] {
        let mut copy = record.clone();
        *copy["studies"][0]["rounds"][0].pointer_mut(field).unwrap() = value;
        fs::write(&path, copy.to_string()).unwrap();
        let bad = send(&app, get(), Body::empty()).await;
        assert_eq!(bad.status(), StatusCode::BAD_GATEWAY);
        assert_no_store(&bad);
    }
}

#[tokio::test]
async fn studies_only_accept_a_single_opaque_cursor_and_reject_stale_pages() {
    let (app, admin, dir) = fixture(None);
    let get =
        |q: &str| Request::get(format!("{STUDIES}?{q}")).header(header::AUTHORIZATION, &admin);
    let cursor = "e".repeat(64);
    let query = format!("cursor={cursor}");
    for q in [
        "cursor=bad",
        "cursor=",
        &format!("{query}&{query}"),
        &format!("{query}&extra=1"),
    ] {
        assert_eq!(
            send(&app, get(q), Body::empty()).await.status(),
            StatusCode::UNPROCESSABLE_ENTITY
        );
    }
    assert!(!dir.path().join("invoked").exists());
    let path = dir.path().join("studies.json");
    let mut data = ledger();
    fs::write(&path, data.to_string()).unwrap();
    let page = send(&app, get(&query), Body::empty()).await;
    assert_eq!(page.status(), StatusCode::OK);
    assert_no_store(&page);
    assert_eq!(fs::read_to_string(dir.path().join("page")).unwrap(), cursor);
    let expired = send(
        &app,
        get(&format!("cursor={}", "f".repeat(64))),
        Body::empty(),
    )
    .await;
    assert_eq!(expired.status(), StatusCode::CONFLICT);
    data["next_cursor"] = json!(cursor);
    fs::write(&path, data.to_string()).unwrap();
    assert_eq!(
        send(&app, get(&query), Body::empty()).await.status(),
        StatusCode::BAD_GATEWAY
    );
    data.as_object_mut().unwrap().remove("next_cursor");
    fs::write(&path, data.to_string()).unwrap();
    assert_eq!(
        send(&app, get(&query), Body::empty()).await.status(),
        StatusCode::BAD_GATEWAY
    );
}

#[tokio::test]
async fn model_threshold_checks_keep_sub_decimal_differences_and_training_venue() {
    let (app, admin, dir) = fixture(None);
    let mut record = ledger();
    record["models"] = json!([{"id":"synthetic","version":"1","digest":"a".repeat(64),"architecture":"合成线性模型",
        "strategy_id":"trend","strategy_version":"3","trained_through":"2026-01-03","inputs":["sample"],"outputs":[],
        "venue":"simulated_colab","validation_loss":"0.1000000000000000000001","loss_limit":"0.1","meets_threshold":false}]);
    let path = dir.path().join("studies.json");
    let get = || Request::get(STUDIES).header(header::AUTHORIZATION, &admin);
    fs::write(&path, record.to_string()).unwrap();
    let ok = send(&app, get(), Body::empty()).await;
    assert_eq!(ok.status(), StatusCode::OK);
    assert_eq!(response_json(ok).await, record);
    for (field, value) in [
        ("validation_loss", json!("0.100")),
        ("loss_limit", json!("10")),
        ("meets_threshold", json!(true)),
        ("venue", json!("cloud")),
        ("validation_loss", json!("-1")),
    ] {
        let mut copy = record.clone();
        copy["models"][0][field] = value;
        fs::write(&path, copy.to_string()).unwrap();
        assert_eq!(
            send(&app, get(), Body::empty()).await.status(),
            StatusCode::BAD_GATEWAY
        );
    }
    record["models"][0]["meets_threshold"] = json!(true);
    record["models"][0]["validation_loss"] = json!("0.100");
    fs::write(&path, record.to_string()).unwrap();
    assert_eq!(
        send(&app, get(), Body::empty()).await.status(),
        StatusCode::OK
    );
}

#[tokio::test]
async fn forecasts_without_strategy_links_are_only_research_evidence() {
    let (app, admin, dir) = fixture(None);
    let mut record = ledger();
    let forecast = json!({"id":"risk","version":"x1","digest":"a".repeat(64),"architecture":"mlp_tabular_v1",
        "strategy_id":null,"strategy_version":null,"trained_through":"2026-01-02","inputs":["return_1"],
        "outputs":[{"role":"forecast","horizon":1,"name":"drawdown","unit":"fraction","limit":null}],
        "effects":[{"role":"risk_filter","horizon":1,"name":"drawdown","unit":"fraction","limit":"0.02"}],
        "venue":"simulated_colab","validation_loss":"0.01","loss_limit":"0.1","meets_threshold":true});
    record["studies"][0]["rounds"][0]["models"] = json!([forecast]);
    record["studies"][0]["rounds"][0]["trials"] = json!([]);
    let path = dir.path().join("studies.json");
    let get = || Request::get(STUDIES).header(header::AUTHORIZATION, &admin);
    fs::write(&path, record.to_string()).unwrap();
    assert_eq!(
        send(&app, get(), Body::empty()).await.status(),
        StatusCode::OK
    );
    let mut active = record.clone();
    active["models"] = json!([forecast]);
    let mut half = record.clone();
    half["studies"][0]["rounds"][0]["models"][0]["strategy_id"] = json!("alpha");
    record["studies"][0]["rounds"][0]["models"][0]["outputs"][0]["role"] = json!("score");
    for invalid in [record, active, half] {
        fs::write(&path, invalid.to_string()).unwrap();
        assert_eq!(
            send(&app, get(), Body::empty()).await.status(),
            StatusCode::BAD_GATEWAY
        );
    }
}
mod extended;
