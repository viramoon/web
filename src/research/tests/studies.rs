use super::*;

fn canonical() -> Value {
    json!({
        "schema":"research.v2","research_id":"demo","version":1,"template":"daily-ridge-v1",
        "snapshot":"synthetic","seed":42,"train":60,"validation":30,"lookbacks":[2,5,10],
        "cost_bps":"5.0000000000000001","method":"bayes","trials":3,"batch_size":2,
        "retries":2,"priority":3,"compute":"cpu","cpu_fallback":false,"budget":"bounded",
        "expires_at":4102444800_u64
    })
}

fn document() -> Value {
    json!({"content":format!("\n{}  ",serde_json::to_string_pretty(&canonical()).unwrap())})
}

fn plan() -> Value {
    let raw = canonical().to_string();
    json!({"research_id":"demo","version":1,"canonical":raw,
    "digest":format!("{:x}",Sha256::digest(raw.as_bytes())),"max_attempts":6,"rounds":2})
}

fn entry() -> Value {
    json!({"plan":plan(),"revision":0,"state":"active","priority":3,"attempt_limit":6,"actions":[]})
}

fn completed() -> Value {
    let mut item = entry();
    item["progress"] = json!({
        "revision":0,"status":"complete","reason":"none","synced_at":1700000000,
        "permission":"generated","attempts":5,"failures":0,"conflicts":0,"duplicates":1,
        "accepted":[2,5,10],"pending":[],"report":"b".repeat(64),"verdict":"simulation",
        "coverage":"unknown","paper":"review","resource_trend":"rising",
        "sessions":[{"session":"5c05d3adade4","attempts":4,"accepted":3,
                      "capability":"cpu","availability":"ready"}],
        "finding":{"chosen_lag":5,"at_boundary":false,"tied":1,"rank_ic":null,
           "net_return":PRECISE,"benchmark":"-2.538E-27","turnover":"2","drawdown":"-0.002"}
    });
    item
}

fn pause() -> Value {
    json!({"digest":plan()["digest"],"action":"pause","expected_revision":0,"value":0})
}

pub(super) const STUDY_PREVIEW: &str = "/api/v1/research/plans/preview";
pub(super) const STUDY_CONTROL: &str = "/api/v1/research/plans/control";

fn removed_status(path: &str) -> StatusCode {
    if path == STUDIES {
        StatusCode::METHOD_NOT_ALLOWED
    } else {
        StatusCode::NOT_FOUND
    }
}

pub(super) async fn removed(web: &Gateway, path: &str, body: Value) {
    let resp = web
        .send(
            web.admin(Request::post(path))
                .header(header::CONTENT_TYPE, "application/json"),
            body.to_string(),
        )
        .await;
    assert_eq!(resp.status(), removed_status(path), "{path}");
    let bytes = to_bytes(resp.into_body(), 1024).await.unwrap();
    if path == STUDIES {
        assert!(bytes.is_empty());
    } else {
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap()["error"]["code"],
            "not_found"
        );
    }
}

pub(super) async fn check_index(items: Value, expected: StatusCode) {
    let body = json!({"items":items});
    let source = body.clone();
    let web = Gateway::new(Router::new().route(
        STUDIES,
        get(move |headers: HeaderMap| async move {
            assert_finance_headers(&headers);
            Json(source)
        }),
    ))
    .await;
    let response = web
        .json(web.admin(Request::get(STUDIES)), Value::Null, expected)
        .await;
    if expected.is_success() {
        assert_eq!(response, body);
    } else {
        assert_eq!(response["error"]["code"], "finance_invalid_response");
        assert!(!response.to_string().contains("private-"));
        assert!(!response.to_string().contains("canonical"));
    }
}

#[tokio::test]
async fn retired_routes_cannot_reach_finance_and_private_reads_retain_exact_evidence() {
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let stub = Router::new().fallback(move |method: Method, uri: Uri, h: HeaderMap| async move {
        seen.fetch_add(1, Ordering::SeqCst);
        assert_eq!(method, Method::GET);
        assert_eq!(uri, STUDIES);
        assert_finance_headers(&h);
        Json(json!({"items":[completed()]}))
    });
    let web = Gateway::new(stub).await;
    for (path, body) in [
        (STUDY_PREVIEW, document()),
        (STUDIES, document()),
        (STUDY_CONTROL, pause()),
        (STUDY_CONTROL, pause()),
    ] {
        removed(&web, path, body).await;
        assert_eq!(
            web.send(Request::post(path), Body::empty()).await.status(),
            removed_status(path)
        );
    }
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(web.get(STUDIES).await, json!({"items":[completed()]}));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn reject_envelope_ambiguity_and_unsafe_controls_before_upstream() {
    let web = Gateway::new(Router::new()).await;
    for (path, body) in [
        (STUDIES, r#"{"content":"{}","content":"{}"}"#),
        (STUDY_PREVIEW, r#"["{}"]"#),
        (STUDY_PREVIEW, r#"{"content":"{}","allow":true}"#),
        (STUDIES, r#"{"content":"[]"}"#),
        (
            STUDY_CONTROL,
            r#"{"digest":"bad","action":"pause","expected_revision":0,"value":0}"#,
        ),
    ] {
        let resp = web
            .send(
                web.admin(Request::post(path))
                    .header(header::CONTENT_TYPE, "application/json"),
                body,
            )
            .await;
        assert_eq!(resp.status(), removed_status(path));
    }
    for (key, v) in [
        ("action", json!("raise_budget")),
        ("value", json!(-1)),
        ("expected_revision", json!(128)),
        ("action", json!("execute")),
        ("value", json!(1)),
        ("extra", json!(true)),
    ] {
        let mut body = pause();
        body[key] = v;
        removed(&web, STUDY_CONTROL, body).await;
    }
    for path in [STUDIES, STUDY_PREVIEW, STUDY_CONTROL] {
        removed(&web, path, json!({"content":" ".repeat(16384)})).await;
    }
}

#[tokio::test]
async fn unsupported_finance_versions_and_read_errors_are_private() {
    for (status, expected, code) in [
        (
            StatusCode::NOT_FOUND,
            StatusCode::SERVICE_UNAVAILABLE,
            "study_unavailable",
        ),
        (
            StatusCode::METHOD_NOT_ALLOWED,
            StatusCode::SERVICE_UNAVAILABLE,
            "study_unavailable",
        ),
        (
            StatusCode::CONFLICT,
            StatusCode::BAD_GATEWAY,
            "finance_invalid_response",
        ),
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            StatusCode::BAD_GATEWAY,
            "finance_invalid_response",
        ),
    ] {
        let stub = Router::new().route(STUDIES, get(move || async move {
            (status, Json(json!({"error":{"code":"private-source","message":"private-detail","path":"private-path"}})))
        }));
        let web = Gateway::new(stub).await;
        let result = web
            .json(web.admin(Request::get(STUDIES)), Value::Null, expected)
            .await;
        assert_eq!(result["error"]["code"], code);
        assert!(!result.to_string().contains("private-"));
    }
}

#[tokio::test]
async fn read_timeout_does_not_suggest_retrying_writes() {
    let web = Gateway::new(Router::new().route(STUDIES, get(future::pending::<StatusCode>))).await;
    let timeout = web
        .json(
            web.admin(Request::get(STUDIES)),
            Value::Null,
            StatusCode::GATEWAY_TIMEOUT,
        )
        .await;
    assert_eq!(timeout["error"]["message"], "Research read timed out");
}

#[tokio::test]
async fn exact_unit_bounds_and_signed_zero_survive_the_gateway() {
    let mut item = completed();
    let finding = &mut item["progress"]["finding"];
    finding["rank_ic"] = json!("-0001.0000E+0");
    finding["drawdown"] = json!("0.00E-32");
    finding["net_return"] = json!("-1000E-3");
    finding["benchmark"] = json!("1.0000000000000000000000000000000001");
    finding["turnover"] = json!("-0E99999");
    let response = json!({"items":[item]});
    let expected = response.clone();
    let web =
        Gateway::new(Router::new().route(STUDIES, get(move || async move { Json(response) })))
            .await;
    let data = web
        .json(
            web.admin(Request::get(STUDIES)),
            Value::Null,
            StatusCode::OK,
        )
        .await;
    assert_eq!(data, expected);
}

#[tokio::test]
async fn self_consistent_digest_does_not_authorize_invalid_plan_fields() {
    for (name, value) in [
        ("train", json!(0)),
        ("train", json!(12)),
        ("validation", json!(0)),
        ("validation", json!(58)),
        ("expires_at", json!(0)),
        ("seed", json!(4_000_000_000_u64)),
        ("priority", json!(10)),
        ("cpu_fallback", json!(true)),
        ("cost_bps", json!("-25")),
        ("cost_bps", json!("1000.0000000000000001")),
        ("cost_bps", json!("01")),
        ("cost_bps", json!("0.")),
        ("cost_bps", json!("1E2")),
        ("cost_bps", json!("0.00000000000000001")),
    ] {
        let mut spec = canonical();
        spec[name] = value;
        let mut item = entry();
        item["plan"] = evidence::mapped_plan(&spec);
        check_index(json!([item]), StatusCode::BAD_GATEWAY).await;
    }
}

#[tokio::test]
async fn mismatched_receipts_and_untrusted_projection_fields_fail_closed() {
    for (pointer, value) in [
        ("/plan/digest", json!("a".repeat(64))),
        ("/progress/reason", json!("private-detail")),
        ("/progress/permission", json!("report_approved")),
        ("/progress/revision", json!(2)),
        ("/progress/finding/net_return", json!("private-detail")),
        (
            "/progress/finding/net_return",
            json!("-1.0000000000000000000000000000000001"),
        ),
        ("/progress/finding/benchmark", json!("-25E-1")),
        ("/progress/finding/turnover", json!("-2")),
        ("/progress/finding/drawdown", json!("1E-30")),
        ("/progress/finding/drawdown", json!("-1001E-3")),
        (
            "/progress/finding/rank_ic",
            json!("1.0000000000000000000000000000000001"),
        ),
        ("/progress/finding/rank_ic", json!("8")),
        ("/progress/finding/rank_ic", json!("0E123456")),
        ("/progress/finding/rank_ic", json!("0".repeat(41))),
        (
            "/progress/synced_at",
            json!(chrono::Utc::now().timestamp() + 600),
        ),
        ("/progress/accepted", json!([2, 5, 11])),
        ("/progress/sessions/0/session", json!("private-node")),
        ("/progress/report", json!("private-path")),
        ("/progress/verdict", json!("inconclusive")),
        ("/state", json!("cancelled")),
        ("/plan/max_attempts", json!(9)),
    ] {
        let mut invalid = completed();
        *invalid.pointer_mut(pointer).unwrap() = value;
        check_index(json!([invalid]), StatusCode::BAD_GATEWAY).await;
    }
    let mut other = canonical();
    other["version"] = json!(2);
    let mut item = entry();
    item["plan"] = evidence::mapped_plan(&other);
    item["plan"]["version"] = json!(1);
    check_index(json!([item]), StatusCode::BAD_GATEWAY).await;
    check_index(json!([entry(), completed()]), StatusCode::BAD_GATEWAY).await;
}

#[test]
fn exported_study_operations_document_only_authenticated_reads_and_exact_result_types() {
    let spec = crate::openapi();
    let methods = &spec["paths"][STUDIES];
    assert_eq!(methods.as_object().unwrap().len(), 1);
    let op = &methods["get"];
    assert_eq!(op["operationId"], "list_studies");
    assert_eq!(
        op["security"],
        json!([{"adminBearer":[]},{"adminSession":[]}])
    );
    for code in ["401", "403", "502", "503", "504"] {
        assert!(!op["responses"][code].is_null());
    }
    for path in [STUDY_PREVIEW, STUDY_CONTROL] {
        assert!(spec["paths"].get(path).is_none());
    }
    for name in ["StudyControl", "StudyDocument"] {
        assert!(spec["components"]["schemas"].get(name).is_none());
    }
    assert_eq!(
        spec["components"]["schemas"]["StudyFinding"]["properties"]["net_return"]["type"],
        "string"
    );
}

mod drive;
mod events;
mod evidence;
