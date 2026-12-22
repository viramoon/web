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

fn paused() -> Value {
    let mut item = entry();
    item["state"] = json!("paused");
    item["revision"] = json!(1);
    item["actions"] = json!([{"revision":1,"action":"pause","value":0,"created":1700000000}]);
    item
}

#[tokio::test]
async fn same_text_reaches_compiler_and_private_responses_retain_exact_evidence() {
    let stub = Router::new()
        .route(
            STUDY_PREVIEW,
            post(|h: HeaderMap, Json(v): Json<Value>| async move {
                assert_finance_headers(&h);
                assert_eq!(v, document());
                Json(plan())
            }),
        )
        .route(
            STUDIES,
            get(|h: HeaderMap| async move {
                assert_finance_headers(&h);
                Json(json!({"items":[completed()]}))
            })
            .post(|h: HeaderMap, Json(v): Json<Value>| async move {
                assert_finance_headers(&h);
                assert_eq!(v, document());
                Json(entry())
            }),
        )
        .route(
            STUDY_CONTROL,
            post(|h: HeaderMap, Json(v): Json<Value>| async move {
                assert_finance_headers(&h);
                assert_eq!(v, pause());
                Json(paused())
            }),
        );
    let web = Gateway::new(stub).await;
    for (path, body, expected) in [
        (STUDY_PREVIEW, document(), plan()),
        (STUDIES, document(), entry()),
        (STUDY_CONTROL, pause(), paused()),
        (STUDY_CONTROL, pause(), paused()),
    ] {
        let actual = web
            .json(web.admin(Request::post(path)), body, StatusCode::OK)
            .await;
        assert_eq!(actual, expected);
    }
    assert_eq!(web.get(STUDIES).await, json!({"items":[completed()]}));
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
        assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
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
        web.json(
            web.admin(Request::post(STUDY_CONTROL)),
            body,
            StatusCode::UNPROCESSABLE_ENTITY,
        )
        .await;
    }
    for path in [STUDIES, STUDY_PREVIEW, STUDY_CONTROL] {
        web.json(
            web.admin(Request::post(path)),
            json!({"content":" ".repeat(16384)}),
            StatusCode::PAYLOAD_TOO_LARGE,
        )
        .await;
    }
}

#[tokio::test]
async fn duplicate_plan_keys_are_not_normalized_by_gateway_and_errors_are_private() {
    let stub=Router::new()
        .route(STUDY_PREVIEW,post(|Json(body):Json<Value>|async move {
            assert_eq!(body["content"],r#"{"seed":1,"seed":2}"#);
            (StatusCode::UNPROCESSABLE_ENTITY,Json(json!({"error":{"code":"private-source","message":"private-detail"}})))
        }))
        .route(STUDY_CONTROL,post(||async{
            (StatusCode::CONFLICT,Json(json!({"error":{"code":"private-source","message":"private-detail","path":"private-path"}})))
        }));
    let web = Gateway::new(stub).await;
    for (path, body, status, code) in [
        (
            STUDY_PREVIEW,
            json!({"content":r#"{"seed":1,"seed":2}"#}),
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_study",
        ),
        (
            STUDY_CONTROL,
            pause(),
            StatusCode::CONFLICT,
            "study_conflict",
        ),
        (
            STUDIES,
            document(),
            StatusCode::SERVICE_UNAVAILABLE,
            "study_unavailable",
        ),
    ] {
        let result = web.json(web.admin(Request::post(path)), body, status).await;
        assert_eq!(result["error"]["code"], code);
        assert!(!result.to_string().contains("private-"));
    }
    let old = web
        .json(
            web.admin(Request::get(STUDIES)),
            Value::Null,
            StatusCode::SERVICE_UNAVAILABLE,
        )
        .await;
    assert_eq!(old["error"]["code"], "study_unavailable");
}

#[tokio::test]
async fn uncertain_registration_and_control_are_never_retried() {
    for (path, body) in [(STUDIES, document()), (STUDY_CONTROL, pause())] {
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = calls.clone();
        let web = Gateway::new(Router::new().route(
            path,
            post(move || async move {
                seen.fetch_add(1, Ordering::SeqCst);
                future::pending::<StatusCode>().await
            }),
        ))
        .await;
        let timeout = web
            .json(
                web.admin(Request::post(path)),
                body,
                StatusCode::GATEWAY_TIMEOUT,
            )
            .await;
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(timeout["error"]["message"], STUDY_TIMEOUT);
    }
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
async fn self_consistent_digest_does_not_authorize_invalid_preview_fields() {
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
        let content = spec.to_string();
        let mut preview = plan();
        preview["digest"] = json!(format!("{:x}", Sha256::digest(content.as_bytes())));
        preview["canonical"] = json!(content);
        let web = Gateway::new(
            Router::new().route(STUDY_PREVIEW, post(move || async move { Json(preview) })),
        )
        .await;
        web.json(
            web.admin(Request::post(STUDY_PREVIEW)),
            json!({"content":content}),
            StatusCode::BAD_GATEWAY,
        )
        .await;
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
        let web = Gateway::new(Router::new().route(
            STUDIES,
            get(move || async move { Json(json!({"items":[invalid]})) }),
        ))
        .await;
        let failed = web
            .json(
                web.admin(Request::get(STUDIES)),
                Value::Null,
                StatusCode::BAD_GATEWAY,
            )
            .await;
        assert!(!failed.to_string().contains("private-"));
    }
    let stub = Router::new()
        .route(STUDY_CONTROL, post(|| async { Json(entry()) }))
        .route(STUDY_PREVIEW, post(|| async { Json(plan()) }))
        .route(STUDIES, post(|| async { Json(entry()) }));
    let web = Gateway::new(stub).await;
    let mut other = canonical();
    other["version"] = json!(2);
    for (path, body) in [
        (STUDY_CONTROL, pause()),
        (STUDIES, json!({"content":other.to_string()})),
        (STUDY_PREVIEW, json!({"content":other.to_string()})),
    ] {
        web.json(
            web.admin(Request::post(path)),
            body,
            StatusCode::BAD_GATEWAY,
        )
        .await;
    }
}

#[test]
fn exported_study_operations_document_auth_errors_and_exact_result_types() {
    let spec = crate::openapi();
    for (path, method, id) in [
        (STUDIES, "get", "list_studies"),
        (STUDIES, "post", "register_study"),
        (STUDY_PREVIEW, "post", "preview_study"),
        (STUDY_CONTROL, "post", "control_study"),
    ] {
        let op = &spec["paths"][path][method];
        assert_eq!(op["operationId"], id);
        assert_eq!(
            op["security"],
            json!([{"adminBearer":[]},{"adminSession":[]}])
        );
        for code in ["401", "403", "502", "503", "504"] {
            assert!(!op["responses"][code].is_null());
        }
        if method == "post" {
            assert_eq!(op["parameters"][1]["name"], "X-CSRF-Token");
            for code in ["413", "422", "429"] {
                assert!(!op["responses"][code].is_null());
            }
        }
    }
    assert_eq!(
        spec["components"]["schemas"]["StudyFinding"]["properties"]["net_return"]["type"],
        "string"
    );
}

mod evidence;

mod events;
