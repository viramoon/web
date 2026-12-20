use super::*;

pub(super) const LOOKUP: &str = "/api/v1/paper-strategies/test.minute/versions/1.0.0";

fn item() -> Value {
    json!({
        "id":"test.minute","version":"1.0.0","title":"合成场景",
        "instrument_id":"TEST.ARCA","asset":"etf","content_sha256":"b".repeat(64),
        "warmup_bars":12,"max_position_usd":"1234567890.01","max_shares":3,
        "factor_count":5,"sleeve_count":2,"verified_at_ms":null
    })
}

fn paper_preview() -> Value {
    json!({"strategy":item(),"canonical":"{\"kind\":\"PaperStrategy\"}"})
}

#[tokio::test]
async fn private_catalog_forwards_exact_text_and_no_credentials() {
    let stub = Router::new()
        .route(
            PAPER_VALIDATE,
            post(|headers: HeaderMap, Json(input): Json<Value>| async move {
                assert_finance_headers(&headers);
                assert_eq!(input, document_body("合成\n"));
                Json(paper_preview())
            }),
        )
        .route(
            PAPER,
            get(|headers: HeaderMap| async move {
                assert_finance_headers(&headers);
                let mut verified = item();
                verified["verified_at_ms"] = json!(1_800_000_000_003_i64);
                Json(json!({"items":[verified]}))
            })
            .post(|headers: HeaderMap, Json(input): Json<Value>| async move {
                assert_finance_headers(&headers);
                assert_eq!(input, document_body("合成\n"));
                Json(item())
            }),
        )
        .route(
            LOOKUP,
            get(|headers: HeaderMap| async move {
                assert_finance_headers(&headers);
                Json(paper_preview())
            }),
        );
    let web = Gateway::new(stub).await;
    for (path, value) in [(PAPER_VALIDATE, paper_preview()), (PAPER, item())] {
        let response = web
            .json(
                web.admin(Request::post(path)),
                document_body("合成\n"),
                StatusCode::OK,
            )
            .await;
        assert_eq!(response, value);
        web.json(
            web.admin(Request::post(path)),
            document_body(&"界".repeat(PAPER_MAX_BYTES / 3 + 1)),
            StatusCode::PAYLOAD_TOO_LARGE,
        )
        .await;
        web.json(
            web.admin(Request::post(path)),
            json!({"format":"json","content":"test","activate":true}),
            StatusCode::UNPROCESSABLE_ENTITY,
        )
        .await;
        web.json(
            web.admin(Request::post(path))
                .header(header::ORIGIN, "https://cross.example.test"),
            document_body("合成\n"),
            StatusCode::FORBIDDEN,
        )
        .await;
    }
    assert_eq!(web.get(LOOKUP).await, paper_preview());
    let registered = web.get(PAPER).await;
    assert_eq!(
        registered["items"][0]["verified_at_ms"],
        1_800_000_000_003_i64
    );
    assert_eq!(registered["items"][0]["max_position_usd"], "1234567890.01");
    for path in [
        "/api/v1/paper-strategies/x%2Fy/versions/1.0.0",
        "/api/v1/paper-strategies/test/versions/%2e%2e",
    ] {
        web.json(
            web.admin(Request::get(path)),
            Value::Null,
            StatusCode::UNPROCESSABLE_ENTITY,
        )
        .await;
    }
}

#[tokio::test]
async fn reject_non_object_and_ambiguous_envelopes_before_forwarding() {
    let calls = Arc::new(AtomicUsize::new(0));
    let upstream = calls.clone();
    let web = Gateway::new(Router::new().fallback(move || {
        upstream.fetch_add(1, Ordering::Relaxed);
        async { StatusCode::INTERNAL_SERVER_ERROR }
    }))
    .await;
    for path in [PAPER_VALIDATE, PAPER] {
        for body in [
            r#"["json","{}"]"#,
            r#"{"format":{"json":null},"content":"{}"}"#,
            r#"{"format":"json","format":"yaml","content":"{}"}"#,
            r#"{"format":"yaml","content":"a","cont\u0065nt":"b"}"#,
            r#"{"format":"JSON","content":"{}"}"#,
            r#"{"format":"json","content":{}}"#,
        ] {
            let response = web
                .send(
                    web.admin(Request::post(path))
                        .header(header::CONTENT_TYPE, "application/json"),
                    body,
                )
                .await;
            assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
            assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        }
    }
    assert_eq!(calls.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn conflicting_catalog_is_visible_on_both_private_reads() {
    let web = Gateway::new(Router::new().fallback(|| async {
        (
            StatusCode::CONFLICT,
            Json(json!({"error":{"code":"paper_version_conflict","message":"Conflict"}})),
        )
    }))
    .await;
    for path in [PAPER, LOOKUP] {
        let conflict = web
            .json(
                web.admin(Request::get(path)),
                Value::Null,
                StatusCode::CONFLICT,
            )
            .await;
        assert_eq!(conflict["error"]["code"], "paper_version_conflict");
    }
}

#[tokio::test]
async fn timeout_is_not_retried_and_conflict_remains_typed() {
    let count = Arc::new(AtomicUsize::new(0));
    let writes = count.clone();
    let stub = Router::new()
        .route(
            PAPER,
            post(move || {
                let n = writes.fetch_add(1, Ordering::Relaxed);
                async move {
                    if n == 0 {
                        future::pending::<()>().await;
                    }
                    (
                        StatusCode::CONFLICT,
                        Json(
                            json!({"error":{"code":"paper_version_conflict","message":"Conflict"}}),
                        ),
                    )
                }
            }),
        )
        .route(LOOKUP, get(|| async { Json(paper_preview()) }));
    let web = Gateway::new(stub).await;
    let register = || web.admin(Request::post(PAPER));
    let unknown = web
        .json(
            register(),
            document_body("demo"),
            StatusCode::GATEWAY_TIMEOUT,
        )
        .await;
    assert_eq!(unknown["error"]["message"], REGISTER_TIMEOUT_HINT);
    assert_eq!(web.get(LOOKUP).await, paper_preview());
    assert_eq!(count.load(Ordering::Relaxed), 1);
    let conflict = web
        .json(register(), document_body("new"), StatusCode::CONFLICT)
        .await;
    assert_eq!(conflict["error"]["code"], "paper_version_conflict");
    assert_eq!(count.load(Ordering::Relaxed), 2);
}

const TEMPLATE_LOOKUP: &str = "/api/v1/paper-strategies/test.minute/versions/2.0.0";

fn template_preview() -> Value {
    // Synthetic compile-paper fixture. The gateway must preserve canonical
    // bytes and decimal strings without treating research as an order target.
    let mut spec = json!({
        "inputs":{"target":"etf","context":"stock"},
        "factors":{"x":{"input":"context","use":"return_bps","bars":2}},
        "sleeves":[{
            "id":"unit","shares":2,
            "entry":{"at_least":1,"rules":[{"factor":"x","op":"gt","threshold":"1.25"}]},
            "exit":{"at_least":1,"rules":[{"factor":"x","op":"lt","threshold":"-1"}]},
            "stop_bps":200,"trail_bps":150,"take_bps":300,"max_hold_bars":4,"cooldown_bars":2
        }],
        "risk":{
            "max_shares":3,"max_position_usd":"450.00","min_volume":"1",
            "max_range_bps":500,"max_gap_bps":500,"max_drawdown_bps":1000,
            "max_entries_per_session":4,"open_delay_bars":0,"flatten_before_close":2
        }
    });
    spec.sort_all_objects();
    let logic = format!("{:x}", Sha256::digest(spec.to_string()));
    let mut sample = json!({
        "apiVersion":"fertile.finance/paper-strategy/v2","kind":"PaperStrategy",
        "metadata":{"id":"test.minute","version":"2.0.0","title":"合成场景"},
        "spec":spec,
        "evidence":{"development":["TEST.ARCA","PEER.NYSE"],"backtests":[{
            "id":"synthetic","kind":"synthetic","partition":"stress",
            "start":"2024-11-29","end":"2024-11-29","spec_sha256":logic,"data_sha256":"a".repeat(64),
            "instruments":{"target":"TEST.ARCA","context":"PEER.NYSE"},
            "metrics":{"bars":210,"fills":2,"initial_cash_usd":"1000.00","turnover_usd":"400.00",
                "net_return_bps":"-0.00000001","fees_usd":"99.00000001","max_drawdown_bps":"990.01"}
        }]}
    });
    sample.sort_all_objects();
    let content = sample.to_string();
    let digest = format!("{:x}", Sha256::digest(&content));
    // Expected content_sha256 from the pinned finance-strategy compiler.
    assert_eq!(
        digest,
        "530c24f0e64a070a478aca1a40a1e7ec1320a2d92465fb42e2f292e88040fc5f"
    );
    let strategy = json!({
        "id":"test.minute","version":"2.0.0","title":"合成场景","asset":"etf",
        "content_sha256":digest,"spec_sha256":logic,"reference_count":1,"backtest_count":1,
        "factor_count":1,"sleeve_count":1,"warmup_bars":3,"max_shares":3,
        "max_position_usd":"450.00","verified_at_ms":null
    });
    json!({"strategy":strategy,"canonical":content})
}

// A preview can carry compiler capabilities independently of the immutable
// content. A rolling upgrade may still return an older v2 document.
#[test]
fn preview_capabilities_remain_optional_outside_the_document() {
    for response in [paper_preview(), template_preview(), index_preview()] {
        let decoded: finance_client::models::PaperStrategyPreview =
            serde_json::from_value(response.clone()).unwrap();
        assert_eq!(serde_json::to_value(decoded).unwrap(), response);
    }
}

fn index_preview() -> Value {
    let mut preview = template_preview();
    preview["supported_index_roots"] = json!(["TESTIDX", "OTHERIDX"]);
    preview
}

#[tokio::test]
async fn template_and_fixed_plan_round_trip_without_new_admin_capabilities() {
    let stub = Router::new()
        .route(
            PAPER_VALIDATE,
            post(|headers: HeaderMap, Json(input): Json<Value>| async move {
                assert_finance_headers(&headers);
                assert_eq!(
                    input,
                    json!({"format":"json","content":template_preview()["canonical"]})
                );
                Json(index_preview())
            }),
        )
        .route(
            PAPER,
            get(|headers: HeaderMap| async move {
                assert_finance_headers(&headers);
                let mut template = template_preview()["strategy"].clone();
                template["verified_at_ms"] = json!(1_800_000_000_004_i64);
                Json(json!({"items":[item(),template]}))
            })
            .post(|headers: HeaderMap, Json(input): Json<Value>| async move {
                assert_finance_headers(&headers);
                assert_eq!(input["content"], template_preview()["canonical"]);
                Json(template_preview()["strategy"].clone())
            }),
        )
        .route(
            TEMPLATE_LOOKUP,
            get(|headers: HeaderMap| async move {
                assert_finance_headers(&headers);
                Json(index_preview())
            }),
        );
    let web = Gateway::new(stub).await;
    let preview = index_preview();
    let input = json!({"format":"json","content":preview["canonical"]});
    let validated = web
        .json(
            web.admin(Request::post(PAPER_VALIDATE)),
            input.clone(),
            StatusCode::OK,
        )
        .await;
    assert_eq!(validated, preview);
    let registered = web
        .json(
            web.admin(Request::post(PAPER)),
            input.clone(),
            StatusCode::OK,
        )
        .await;
    assert_eq!(registered, preview["strategy"]);
    assert_eq!(web.get(TEMPLATE_LOOKUP).await, preview);
    let list = web.get(PAPER).await;
    assert_eq!(list["items"][0], item());
    let summary = &list["items"][1];
    let mut verified = registered;
    verified["verified_at_ms"] = json!(1_800_000_000_004_i64);
    assert_eq!(summary, &verified);
    assert_eq!(summary["reference_count"], 1);
    assert_eq!(summary["backtest_count"], 1);
    assert!(summary.get("supported_index_roots").is_none());
    assert!(!list.to_string().contains("TESTIDX"));
    assert!(summary.get("instrument_id").is_none());
    assert!(!list.to_string().contains("PEER.NYSE"));
    for path in [PAPER, PAPER_VALIDATE] {
        let response = web
            .json(Request::post(path), input.clone(), StatusCode::UNAUTHORIZED)
            .await;
        assert!(!response.to_string().contains("PEER.NYSE"));
        let mut enlarged = input.clone();
        enlarged["binding"] = json!({"target":"TEST.ARCA"});
        let rejected = web
            .json(
                web.admin(Request::post(path)),
                enlarged,
                StatusCode::UNPROCESSABLE_ENTITY,
            )
            .await;
        assert!(!rejected.to_string().contains("PEER.NYSE"));
    }
}
