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

fn private_example(root: &Path) -> std::path::PathBuf {
    let result = std::process::Command::new("python3")
        .args([
            "-I",
            "-B",
            "tests/test_research_library_sources.py",
            "--sample",
        ])
        .arg(root)
        .output()
        .unwrap();
    assert!(result.status.success(), "synthetic library compilation");
    root.join("published/library.json")
}

#[tokio::test]
async fn managed_copy_requires_a_private_location_and_single_link() {
    use std::os::unix::fs::PermissionsExt;
    let scratch = tempfile::tempdir().unwrap();
    let file = private_example(scratch.path());
    let web = gateway(Some(&file));
    let denied = || async {
        web.json(
            web.admin(Request::get(PATH)),
            Value::Null,
            StatusCode::SERVICE_UNAVAILABLE,
        )
        .await;
    };
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
    denied().await;
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    let parent = file.parent().unwrap();
    fs::set_permissions(parent, fs::Permissions::from_mode(0o755)).unwrap();
    denied().await;
    fs::set_permissions(parent, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(web.get(PATH).await["version"], 2);
    fs::hard_link(&file, scratch.path().join("second")).unwrap();
    denied().await;
}

#[tokio::test]
async fn signed_in_reader_sees_only_bound_evidence_and_safe_stale_codes() {
    let scratch = tempfile::tempdir().unwrap();
    let file = private_example(scratch.path());
    let web = gateway(Some(&file));
    let clean: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    assert_eq!(web.get(PATH).await, clean);
    assert_eq!(clean["cards"][0]["version"], 1);
    assert_eq!(clean["cards"][0]["as_of_ns"], "1111111111111111111");
    assert_eq!(clean["tables"][1]["rows"][0][3], "9007199254740993");
    let status = file.with_file_name("library.json.status");
    // The publisher always creates private markers, irrespective of the runner's umask.
    use std::os::unix::fs::OpenOptionsExt;
    fs::File::options()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&status)
        .unwrap();
    fs::write(&status, r#"{"reason":"source_changed"}"#).unwrap();
    let mut stale = web.get(PATH).await;
    assert_eq!(
        stale.as_object_mut().unwrap().remove("stale_reason"),
        Some(json!("source_changed"))
    );
    assert_eq!(stale, clean);
    for reason in ["revoked", "access_expired", "secret details"] {
        fs::write(&status, json!({"reason":reason}).to_string()).unwrap();
        let error = web
            .json(
                web.admin(Request::get(PATH)),
                Value::Null,
                StatusCode::SERVICE_UNAVAILABLE,
            )
            .await;
        assert_eq!(error["error"]["code"], "library_unavailable");
        assert!(!error.to_string().contains(reason));
    }
    fs::remove_file(&status).unwrap();
    std::os::unix::fs::symlink(&file, &status).unwrap();
    web.json(
        web.admin(Request::get(PATH)),
        Value::Null,
        StatusCode::SERVICE_UNAVAILABLE,
    )
    .await;
    fs::remove_file(&status).unwrap();
    for (pointer, value) in [
        ("/valid_until", json!("2000-01-01T00:00:00Z")),
        ("/version", json!(1)),
        ("/sources/0/cutoff_ns", json!(1111111111111111110u64)),
        ("/sources/0/revision", json!("another")),
        ("/cards/0/cost_bps", json!("0.0004")),
        ("/cards/0/tables", json!(["article"])),
        ("/cards/0/status", json!("approved")),
        (
            "/documents/0/source_url",
            json!("https://docs.google.com/document/d/doc/edit?tab=t.0&extra=1"),
        ),
        ("/tables/0/rows/0/0", json!("altered")),
        ("/tables/1/rows/0/1", json!("7.5%")),
        ("/documents/0/sections/0/body", json!("replacement")),
    ] {
        let mut candidate = clean.clone();
        *candidate.pointer_mut(pointer).unwrap() = value;
        fs::write(&file, candidate.to_string()).unwrap();
        web.json(
            web.admin(Request::get(PATH)),
            Value::Null,
            StatusCode::SERVICE_UNAVAILABLE,
        )
        .await;
    }
}

#[tokio::test]
async fn library_does_not_accept_an_invalidated_browser_session() {
    let scratch = tempfile::tempdir().unwrap();
    let file = scratch.path().join("library.json");
    fs::write(&file, sample().to_string()).unwrap();
    let web = gateway(Some(&file));
    let session = "/api/v1/admin/session";
    let response = web
        .send(
            web.admin(Request::post(session))
                .header(header::ORIGIN, ORIGIN),
            Body::empty(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let cookie = response.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let receipt: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
    let with_cookie = |request: Builder, origin: &str| {
        request
            .header(header::ORIGIN, origin)
            .header(header::COOKIE, &cookie)
    };
    assert_eq!(
        web.json(
            with_cookie(Request::get(PATH), ORIGIN),
            Value::Null,
            StatusCode::OK
        )
        .await,
        sample()
    );
    for verb in [Method::GET, Method::HEAD] {
        let denied = web
            .send(
                with_cookie(
                    Request::builder().method(verb).uri(PATH),
                    "https://other.example.test",
                ),
                Body::empty(),
            )
            .await;
        assert_eq!(denied.status(), StatusCode::FORBIDDEN);
        assert_eq!(denied.headers()[header::CACHE_CONTROL], "no-store");
    }
    let logout = web
        .send(
            with_cookie(Request::delete(session), ORIGIN)
                .header("x-csrf-token", receipt["csrf_token"].as_str().unwrap()),
            Body::empty(),
        )
        .await;
    assert_eq!(logout.status(), StatusCode::NO_CONTENT);
    for verb in [Method::GET, Method::HEAD] {
        let old = web
            .send(
                with_cookie(Request::builder().method(verb).uri(PATH), ORIGIN),
                Body::empty(),
            )
            .await;
        assert_eq!(old.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(old.headers()[header::CACHE_CONTROL], "no-store");
    }
}

#[tokio::test]
async fn managed_reader_excludes_writers_and_fails_closed_on_unverifiable_refresh() {
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path();
    let file = private_example(root);
    let web = gateway(Some(&file));
    let denied = || async {
        let response = web.send(web.admin(Request::get(PATH)), Body::empty()).await;
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    };
    let directory = fs::File::open(file.parent().unwrap()).unwrap();
    directory.lock().unwrap();
    denied().await;
    drop(directory);
    assert_eq!(web.get(PATH).await["version"], 2);

    let grant = root.join("authorized/access.json");
    let publish = || {
        std::process::Command::new("python3")
            .args(["-I", "-B", "scripts/research_library.py", "--publish"])
            .arg(root.join("exports/manifest.json"))
            .arg(&file)
            .arg("--policy")
            .arg(&grant)
            .output()
            .unwrap()
    };
    let original = fs::read(&grant).unwrap();
    let mut reduced: Value = serde_json::from_slice(&original).unwrap();
    reduced["valid_until"] = json!("2098-01-01T00:00:00Z");
    fs::write(&grant, reduced.to_string()).unwrap();
    let sheet = root.join("exports/原表.json");
    let bytes = fs::read(&sheet).unwrap();
    fs::write(&sheet, b"incomplete").unwrap();
    assert!(!publish().status.success());
    let old = web.get(PATH).await;
    assert_eq!(old["valid_until"], "2098-01-01T00:00:00Z");
    assert_eq!(old["stale_reason"], "source_changed");
    fs::write(&sheet, bytes).unwrap();

    fs::write(&grant, b"{}").unwrap();
    assert!(!publish().status.success());
    denied().await;
    fs::write(&grant, original).unwrap();
    assert!(publish().status.success());
    assert_eq!(web.get(PATH).await["version"], 2);

    let mut data = web.get(PATH).await;
    data["published_at"] = json!("2098-01-01T00:00:00Z");
    let saved = fs::read(&file).unwrap();
    fs::write(&file, data.to_string()).unwrap();
    denied().await;
    fs::write(&file, saved).unwrap();
    fs::remove_file(
        file.with_file_name("library.json.versions")
            .join("index.json"),
    )
    .unwrap();
    reduced["sources"][1]["display"] = json!(false);
    fs::write(&grant, reduced.to_string()).unwrap();
    assert!(!publish().status.success());
    denied().await;
}

#[tokio::test]
async fn managed_http_requires_private_status_and_a_complete_current_publication() {
    use std::os::unix::fs::PermissionsExt;
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path();
    let file = private_example(root);
    let web = gateway(Some(&file));
    let denied = || async {
        for method in [Method::GET, Method::HEAD] {
            let request = Request::builder().method(method).uri(PATH);
            let response = web.send(web.admin(request), Body::empty()).await;
            assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
            assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        }
    };

    let original = fs::read(&file).unwrap();
    let status = file.with_added_extension("status");
    fs::write(&status, r#"{"reason":"source_changed"}"#).unwrap();
    fs::set_permissions(&status, fs::Permissions::from_mode(0o644)).unwrap();
    denied().await;
    fs::set_permissions(&status, fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(web.get(PATH).await["stale_reason"], "source_changed");
    let extra = root.join("extra");
    fs::hard_link(&status, &extra).unwrap();
    denied().await;
    fs::remove_file(&extra).unwrap();
    fs::remove_file(&status).unwrap();

    let versions = file.with_added_extension("versions");
    let index = versions.join("index.json");
    let permit = file.with_added_extension("readable");
    let original_permit = fs::read(&permit).unwrap();
    let record: Value = serde_json::from_slice(&fs::read(&permit).unwrap()).unwrap();
    let archive = versions.join(format!("{}.json", record["current"].as_str().unwrap()));
    for path in [&index, &permit, &archive] {
        fs::rename(path, &extra).unwrap();
        denied().await;
        fs::rename(&extra, path).unwrap();
        let saved = fs::read(path).unwrap();
        for damaged in [&saved[..saved.len() / 2], b"{}"] {
            fs::write(path, damaged).unwrap();
            denied().await;
        }
        fs::write(path, &saved).unwrap();
        assert_eq!(web.get(PATH).await["version"], 2);
    }

    // Recovering an old file alone must never restore its longer display grant.
    let grant = root.join("authorized/access.json");
    let mut limited: Value = serde_json::from_slice(&fs::read(&grant).unwrap()).unwrap();
    for until in ["2097-01-01T00:00:00Z", "2098-01-01T00:00:00Z"] {
        limited["valid_until"] = json!(until);
        fs::write(&grant, limited.to_string()).unwrap();
        let published = std::process::Command::new("python3")
            .args(["-I", "-B", "scripts/research_library.py", "--publish"])
            .arg(root.join("exports/manifest.json"))
            .arg(&file)
            .arg("--policy")
            .arg(&grant)
            .output()
            .unwrap();
        assert!(published.status.success());
        assert_eq!(web.get(PATH).await["valid_until"], until);
        let current = fs::read(&file).unwrap();
        fs::write(&file, &original).unwrap();
        denied().await;
        let current_permit = fs::read(&permit).unwrap();
        fs::write(&permit, &original_permit).unwrap();
        denied().await;
        fs::write(&permit, &current_permit).unwrap();
        fs::write(&file, sample().to_string()).unwrap();
        denied().await;
        fs::write(&file, current).unwrap();
    }
    fs::write(versions.join("withdrawal.json"), b"{}").unwrap();
    denied().await;
}
