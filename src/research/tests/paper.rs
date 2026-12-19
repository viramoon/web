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
