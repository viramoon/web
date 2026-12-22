use super::*;
use crate::research::library::PATH as LIBRARY;
use std::path::PathBuf;
use std::process::Command;

#[test]
fn browser_schema_exposes_curated_scope_and_server_computed_readiness() {
    let spec = crate::openapi();
    let schemas = &spec["components"]["schemas"];
    let card = &schemas["LibraryCard"];
    for name in ["study_ready", "study_scope"] {
        assert!(card["properties"][name].is_object(), "{name}");
        assert!(
            !card["required"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v == name)
        );
    }
    let scope = &schemas["StudyScope"];
    assert_eq!(scope["required"].as_array().unwrap().len(), 11);
    assert_eq!(scope["additionalProperties"], false);
    for name in ["latency_ns", "window_ns", "baseline", "source_id"] {
        assert_eq!(scope["properties"][name]["type"], "string");
    }
}

fn publication(root: &Path) -> PathBuf {
    let result = Command::new("python3")
        .args([
            "-I",
            "-B",
            "tests/test_research_library_studies.py",
            "--sample",
        ])
        .arg(root)
        .output()
        .unwrap();
    assert!(result.status.success(), "synthetic study publication");
    root.join("published/library.json")
}

fn card<'a>(data: &'a Value, id: &str) -> &'a Value {
    data["cards"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["research_id"] == id)
        .unwrap()
}

fn declaration(card: &Value, synthetic: bool) -> Value {
    let mut doc = canonical();
    doc["schema"] = json!("research.v3");
    if !synthetic {
        doc["snapshot"] = json!("e".repeat(64));
        doc["expires_at"] = json!(4_000_000_000_u64);
    }
    for key in [
        "research_id",
        "version",
        "template",
        "card_digest",
        "as_of_ns",
        "cost_bps",
    ] {
        doc[key] = card[key].clone();
    }
    if let Some(mapping) = card["study_scope"].as_object() {
        doc.as_object_mut().unwrap().extend(mapping.clone());
    } else {
        doc.as_object_mut().unwrap().extend(
            json!({
                "category":"prediction","verification":"verified","visibility":"public",
                "source_id":"example","instrument":"SYN","window_ns":"1800000000000",
                "latency_ns":"1","timezone":"UTC","baseline":"equal-width-v1"
            })
            .as_object()
            .unwrap()
            .clone(),
        );
    }
    assert_eq!(doc.as_object().unwrap().len(), 30);
    doc
}

pub(super) fn mapped_plan(spec: &Value) -> Value {
    let mut result = plan();
    let raw = spec.to_string();
    result["research_id"] = spec["research_id"].clone();
    result["version"] = spec["version"].clone();
    result["digest"] = json!(format!("{:x}", Sha256::digest(raw.as_bytes())));
    result["canonical"] = json!(raw);
    result
}

fn mapped_entry(spec: &Value) -> Value {
    let mut result = entry();
    result["plan"] = mapped_plan(spec);
    result
}

fn raw(doc: &Value) -> Value {
    json!({"content":format!("\n{}  ", serde_json::to_string_pretty(doc).unwrap())})
}

async fn gateway(stub: Router, path: &Path) -> Gateway {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(async move { axum::serve(listener, stub).await.unwrap() });
    let mut web = Gateway::with_library(format!("http://{addr}"), Some(path));
    web.finance_task = Some(task);
    web
}

fn compiler(body: &Value) -> Value {
    let doc: Value = serde_json::from_str(body["content"].as_str().unwrap()).unwrap();
    assert_eq!(*body, raw(&doc), "must forward original text");
    doc
}

#[tokio::test]
async fn publisher_and_gateway_bind_seven_templates_and_keep_read_only_inputs_separate() {
    let tmp = tempfile::tempdir().unwrap();
    let path = publication(tmp.path());
    let directory = path.parent().unwrap().to_owned();
    let stub = Router::new()
        .route(
            STUDY_PREVIEW,
            post(|h: HeaderMap, Json(body): Json<Value>| async move {
                assert_finance_headers(&h);
                Json(mapped_plan(&compiler(&body)))
            }),
        )
        .route(
            STUDIES,
            post(move |h: HeaderMap, Json(body): Json<Value>| async move {
                assert_finance_headers(&h);
                assert!(fs::File::open(directory).unwrap().try_lock().is_err());
                Json(mapped_entry(&compiler(&body)))
            }),
        );
    let web = gateway(stub, &path).await;
    let data = web.get(LIBRARY).await;
    assert_eq!(data["cards"].as_array().unwrap().len(), 13);
    for id in [
        "prediction-audit-v1",
        "drawdown-audit-v1",
        "expiry-pricing-v1",
        "intraday-direction-v1",
        "event-surprise-v1",
        "news-window-v1",
        "decision-window-v1",
        "earnings",
    ] {
        let c = card(&data, id);
        assert_eq!(c["study_ready"], true, "{id}");
        assert_eq!(c["baseline"], "基准口径由研究者核对");
        for synthetic in [true, false] {
            let doc = declaration(c, synthetic);
            let actual = web
                .json(
                    web.admin(Request::post(STUDY_PREVIEW)),
                    raw(&doc),
                    StatusCode::OK,
                )
                .await;
            assert_eq!(actual, mapped_plan(&doc));
            let registered = web
                .json(web.admin(Request::post(STUDIES)), raw(&doc), StatusCode::OK)
                .await;
            assert_eq!(registered, mapped_entry(&doc));
        }
    }
    for id in ["legacy", "gaps", "partial", "guide", "refuted"] {
        let c = card(&data, id);
        if id == "legacy" {
            assert!(c.get("study_ready").is_none());
            assert_eq!(
                web.json(
                    web.admin(Request::post(STUDIES)),
                    raw(&declaration(c, true)),
                    StatusCode::OK
                )
                .await,
                mapped_entry(&declaration(c, true))
            );
        } else {
            assert_eq!(c["study_ready"], false);
        }
        for path in [STUDY_PREVIEW, STUDIES] {
            let denied = web
                .json(
                    web.admin(Request::post(path)),
                    raw(&declaration(c, false)),
                    StatusCode::FORBIDDEN,
                )
                .await;
            assert_eq!(denied["error"]["code"], "study_not_permitted");
        }
    }
    fs::File::open(path.parent().unwrap())
        .unwrap()
        .try_lock()
        .unwrap();
}

#[tokio::test]
async fn reject_drift_unsafe_declarations_and_disguised_real_writes_before_forwarding() {
    let tmp = tempfile::tempdir().unwrap();
    let path = publication(tmp.path());
    let writes = Arc::new(AtomicUsize::new(0));
    let seen = writes.clone();
    let web = gateway(
        Router::new().route(
            STUDIES,
            post(move || async move {
                seen.fetch_add(1, Ordering::SeqCst);
                Json(entry())
            }),
        ),
        &path,
    )
    .await;
    let data = web.get(LIBRARY).await;
    let doc = declaration(card(&data, "prediction-audit-v1"), false);
    for (key, value) in [
        ("version", json!(2)),
        ("research_id", json!("other")),
        ("card_digest", json!("a".repeat(64))),
        ("cost_bps", json!("5.0000000000000000")),
        ("as_of_ns", json!("1704067200000000000")),
        ("latency_ns", json!("0")),
        ("source_id", json!("alias")),
        ("instrument", json!("ALT")),
        ("train", json!(59)),
        ("validation", json!(31)),
        ("visibility", json!("public")),
        ("verification", json!("historical")),
        ("window_ns", json!("1800000000001")),
        ("baseline", json!("matched-direction-v1")),
        ("snapshot", json!("0".repeat(64))),
        ("expires_at", json!(4_200_000_000_u64)),
    ] {
        let mut changed = doc.clone();
        changed[key] = value;
        web.json(
            web.admin(Request::post(STUDIES)),
            raw(&changed),
            StatusCode::FORBIDDEN,
        )
        .await;
    }
    for (key, value) in [
        ("card_digest", json!("A".repeat(64))),
        ("as_of_ns", json!("9223372036854775808")),
        ("as_of_ns", json!(1_704_067_200_000_000_001_u64)),
        ("as_of_ns", json!("00")),
        ("expires_at", json!(1)),
        ("timezone", json!("America/New_York")),
        ("template", json!("daily-ridge-v1")),
        ("template", json!("new-unapproved")),
        ("category", json!("macro")),
        ("latency_ns", json!("86400000000001")),
        ("window_ns", json!("31622400000000001")),
        ("window_ns", json!("0")),
        ("baseline", json!("matched-probability-v1")),
        ("command", json!("opaque")),
        ("grant", Value::Null),
        ("train", json!("60")),
        ("trials", json!(4)),
        ("source_id", json!("../file")),
        ("compute", json!("prefer_gpu")),
        ("instrument", json!("unknown")),
        ("seed", json!(u64::MAX)),
    ] {
        let mut changed = doc.clone();
        changed[key] = value;
        web.json(
            web.admin(Request::post(STUDIES)),
            raw(&changed),
            StatusCode::UNPROCESSABLE_ENTITY,
        )
        .await;
    }
    let content = doc.to_string();
    for duplicate in [
        r#""snapshot":"synthetic""#,
        r#""s\u0063hema":"research.v2""#,
        r#""seed":1"#,
    ] {
        let altered = format!("{},{}{}", &content[..content.len() - 1], duplicate, "}");
        web.json(
            web.admin(Request::post(STUDIES)),
            json!({"content":altered}),
            StatusCode::UNPROCESSABLE_ENTITY,
        )
        .await;
    }
    assert_eq!(writes.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn losing_the_card_after_preview_closes_submission_but_never_blocks_stops() {
    use std::os::unix::fs::OpenOptionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let path = publication(tmp.path());
    let contents: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let spec = declaration(card(&contents, "news-window-v1"), false);
    let old = mapped_entry(&spec);
    let index = json!({"items":[old]});
    let response = index.clone();
    let sent = Arc::new(AtomicUsize::new(0));
    let seen = sent.clone();
    let controlled = old.clone();
    let stub = Router::new()
        .route(
            STUDIES,
            get(move || async move { Json(response) }).post(move || async move {
                seen.fetch_add(1, Ordering::SeqCst);
                Json(entry())
            }),
        )
        .route(
            STUDY_PREVIEW,
            post(|Json(body): Json<Value>| async move { Json(mapped_plan(&compiler(&body))) }),
        )
        .route(
            STUDY_CONTROL,
            post(move |Json(c): Json<Value>| async move {
                let mut next = controlled;
                next["revision"] = json!(1);
                next["actions"] = json!([{"revision":1,"created":1704067201,
                "action":c["action"], "value":c["value"]}]);
                match c["action"].as_str().unwrap() {
                    "pause" => next["state"] = json!("paused"),
                    "cancel" => next["state"] = json!("cancelled"),
                    "lower_budget" => next["attempt_limit"] = c["value"].clone(),
                    "priority" => next["priority"] = c["value"].clone(),
                    _ => panic!("unexpected control"),
                }
                Json(next)
            }),
        );
    let web = gateway(stub, &path).await;
    let update = |action: &str| {
        json!({"digest":old["plan"]["digest"],"action":action,
        "expected_revision":0, "value": if action=="priority" {8} else {0}})
    };
    assert_eq!(
        web.json(
            web.admin(Request::post(STUDY_PREVIEW)),
            raw(&spec),
            StatusCode::OK
        )
        .await,
        old["plan"]
    );
    assert_eq!(
        web.json(
            web.admin(Request::post(STUDY_CONTROL)),
            update("priority"),
            StatusCode::OK
        )
        .await["priority"],
        8
    );
    let marker = path.with_added_extension("status");
    fs::File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&marker)
        .unwrap()
        .write_all(br#"{"reason":"source_changed"}"#)
        .unwrap();
    let stale = web.get(LIBRARY).await;
    assert_eq!(stale["stale_reason"], "source_changed");
    assert_eq!(card(&stale, "news-window-v1")["study_ready"], false);
    web.json(
        web.admin(Request::post(STUDIES)),
        raw(&spec),
        StatusCode::FORBIDDEN,
    )
    .await;
    let result = Command::new("python3")
        .args(["-I", "-B", "scripts/research_library.py", "--revoke"])
        .arg(&path)
        .output()
        .unwrap();
    assert!(result.status.success());
    assert!(!path.exists());
    for input in [
        spec.clone(),
        declaration(card(&contents, "news-window-v1"), true),
    ] {
        for path in [STUDIES, STUDY_PREVIEW] {
            let error = web
                .json(
                    web.admin(Request::post(path)),
                    raw(&input),
                    StatusCode::SERVICE_UNAVAILABLE,
                )
                .await;
            assert_eq!(error["error"]["code"], "library_unavailable");
            assert!(
                !error
                    .to_string()
                    .contains(spec["card_digest"].as_str().unwrap())
            );
        }
    }
    assert_eq!(sent.load(Ordering::SeqCst), 0);
    for action in ["priority", "resume"] {
        web.json(
            web.admin(Request::post(STUDY_CONTROL)),
            update(action),
            StatusCode::SERVICE_UNAVAILABLE,
        )
        .await;
    }
    assert_eq!(web.get(STUDIES).await, index);
    for action in ["pause", "lower_budget", "cancel"] {
        let ack = web
            .json(
                web.admin(Request::post(STUDY_CONTROL)),
                update(action),
                StatusCode::OK,
            )
            .await;
        assert_eq!(ack["actions"][0]["action"], action);
        assert_eq!(ack["plan"], old["plan"]);
    }
}
