use super::*;
use crate::research::library::PATH;

fn sample() -> Value {
    json!({
        "version": 1, "as_of": "2025-01-03", "published_at": "2025-01-04T01:02:03Z",
        "documents": [{
            "id": "sample", "kind": "strategy", "title": "Synthetic report",
            "source_url": "https://docs.google.com/document/d/example/edit",
            "sections": [{"heading":"Timing", "body":"First\nSecond","table":[["x","y"],["1","2"]]}]
        }],
        "tables": [{
            "id": "observations", "kind": "kol", "title":"Synthetic records",
            "description":"Scheduled assessments", "date_column":"day", "category_column":"label",
            "source_url":"https://docs.google.com/spreadsheets/d/example/edit#gid=22",
            "columns":["day","label","value"],"rows":[["2025-01-03","simulated",PRECISE]]
        }]
    })
}

fn gateway(path: Option<&Path>) -> Gateway {
    Gateway::with_library("http://127.0.0.1:1".into(), path)
}

#[tokio::test]
async fn protected_snapshot_reads_latest_and_preserves_exact_text() {
    let scratch = tempfile::tempdir().unwrap();
    let path = scratch.path().join("private.json");
    let web = gateway(Some(&path));
    fs::write(&path, sample().to_string()).unwrap();
    for verb in [Method::GET, Method::HEAD] {
        let response = web
            .send(Request::builder().method(verb).uri(PATH), Body::empty())
            .await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    }
    web.json(
        web.admin(Request::get(PATH))
            .header(header::ORIGIN, "https://other.example.test"),
        Value::Null,
        StatusCode::FORBIDDEN,
    )
    .await;
    assert_eq!(web.get(PATH).await, sample());
    let mut updated = sample();
    updated["documents"] = json!([]);
    fs::write(&path, updated.to_string()).unwrap();
    assert_eq!(web.get(PATH).await, updated);
    web.json(
        web.admin(Request::get(format!("{PATH}?path=other"))),
        Value::Null,
        StatusCode::UNPROCESSABLE_ENTITY,
    )
    .await;
    let spec = crate::openapi();
    let operation = &spec["paths"][PATH]["get"];
    assert_eq!(
        operation["security"],
        json!([{"adminBearer":[]},{"adminSession":[]}])
    );
    assert!(spec["components"]["schemas"]["ResearchLibrary"].is_object());
}

#[tokio::test]
async fn missing_unreadable_and_invalid_snapshots_fail_closed() {
    let unconfigured = gateway(None);
    let body = unconfigured
        .json(
            unconfigured.admin(Request::get(PATH)),
            Value::Null,
            StatusCode::SERVICE_UNAVAILABLE,
        )
        .await;
    assert_eq!(body["error"]["code"], "library_unconfigured");
    let scratch = tempfile::tempdir().unwrap();
    let file = scratch.path().join("sensitive.json");
    let web = gateway(Some(&file));
    let unavailable = || async {
        let response = web
            .json(
                web.admin(Request::get(PATH)),
                Value::Null,
                StatusCode::SERVICE_UNAVAILABLE,
            )
            .await;
        assert_eq!(response["error"]["code"], "library_unavailable");
        assert!(!response.to_string().contains("sensitive"));
    };
    unavailable().await;
    for (pointer, value) in [
        ("/version", json!(2)),
        ("/as_of", json!("tomorrow")),
        (
            "/tables/0/source_url",
            json!("https://docs.google.com@sensitive.invalid/"),
        ),
        (
            "/documents/0/source_url",
            json!("https://docs.google.com/document/d/a/edit?url=sensitive"),
        ),
        (
            "/documents/0/sections/0/table",
            json!([["one"], ["two", "extra"]]),
        ),
        ("/tables/0/columns", json!(["day", "day", "label"])),
        ("/tables/0/date_column", json!("missing")),
        ("/tables/0/rows", json!([["incomplete"]])),
        ("/tables/0/rows/0/2", json!(1234)),
        ("/tables/0/id", json!("sample")),
        ("/tables/0/id", json!("../sensitive")),
        ("/tables/0/kind", json!("unsupported")),
    ] {
        let mut invalid = sample();
        *invalid.pointer_mut(pointer).unwrap() = value;
        fs::write(&file, invalid.to_string()).unwrap();
        unavailable().await;
    }
    let mut data = sample();
    data["unknown"] = json!("sensitive");
    fs::write(&file, data.to_string()).unwrap();
    unavailable().await;
    fs::File::create(&file)
        .unwrap()
        .set_len(6 * 1024 * 1024 + 1)
        .unwrap();
    unavailable().await;
    let target = scratch.path().join("valid.json");
    fs::write(&target, sample().to_string()).unwrap();
    fs::remove_file(&file).unwrap();
    std::os::unix::fs::symlink(&target, &file).unwrap();
    unavailable().await;
}

#[test]
fn config_disallows_relative_paths_and_public_content() {
    let mut ops = crate::config::OpsConfig::default();
    let root = tempfile::tempdir().unwrap();
    for path in [
        "relative.json".into(),
        root.path().join("sample.json"),
        root.path().join("../other.json"),
    ] {
        ops.overlay(&|name| {
            (name == "WEB_RESEARCH_LIBRARY_FILE").then(|| path.display().to_string())
        })
        .unwrap();
        assert!(ops.validate(root.path()).is_err());
    }
    let dir = tempfile::tempdir().unwrap();
    ops.overlay(&|name| {
        (name == "WEB_RESEARCH_LIBRARY_FILE")
            .then(|| dir.path().join("data.json").display().to_string())
    })
    .unwrap();
    assert!(ops.validate(root.path()).is_ok());
}
