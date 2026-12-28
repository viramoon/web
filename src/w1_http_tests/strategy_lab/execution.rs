use super::*;

fn change(channel: &str) -> Value {
    let mut req = activate();
    req["channel"] = json!(channel);
    req["binding_revision"] = json!("d".repeat(64));
    req
}

async fn read(app: &Router, admin: &HeaderValue, path: &str, expected: StatusCode) -> Value {
    let r = send(
        app,
        Request::get(path).header(header::AUTHORIZATION, admin),
        Body::empty(),
    )
    .await;
    assert_no_store(&r);
    assert_eq!(r.status(), expected);
    response_json(r).await
}

#[tokio::test]
async fn execution_is_distinct_from_signals_and_has_no_order_or_live_controls() {
    for path in [START, STOP] {
        let (app, admin, dir) = fixture(None);
        for (field, value) in [
            ("channel", json!("live")),
            ("channel", json!("")),
            ("confirm", json!(false)),
            ("run_id", json!("latest")),
            ("binding_revision", json!("stale")),
            ("account", json!("other")),
            ("path", json!("/private")),
            ("amount", json!("1")),
            ("symbol", json!("ABC")),
        ] {
            let mut invalid = change("simulate");
            invalid[field] = value;
            let r = send(&app, post(path, &admin), invalid.to_string()).await;
            assert_eq!(r.status(), StatusCode::UNPROCESSABLE_ENTITY);
            assert_no_store(&r);
        }
        read(
            &app,
            &admin,
            &format!("{EXECUTION}?channel=paper"),
            StatusCode::UNPROCESSABLE_ENTITY,
        )
        .await;
        let r = send(&app, post(path, &admin), activate().to_string()).await;
        assert_eq!(r.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert!(!dir.path().join("invoked").exists());
    }
}

#[tokio::test]
async fn simulation_needs_no_account_and_paper_start_needs_host_access_even_with_a_session() {
    let (app, admin, dir) = fixture(None);
    let r = send(&app, post(START, &admin), change("paper").to_string()).await;
    assert_eq!(r.status(), StatusCode::FORBIDDEN);
    assert_no_store(&r);
    assert!(!dir.path().join("invoked").exists());
    fs::write(dir.path().join("mode"), "paper").unwrap();
    let s = read(&app, &admin, EXECUTION, StatusCode::OK).await;
    assert_eq!(s["ready"], false);
    assert_eq!(s["channel"], "paper");
    let r = send(&app, post(STOP, &admin), change("paper").to_string()).await;
    assert_eq!(r.status(), StatusCode::OK);
    let stop = response_json(r).await;
    assert_eq!(stop["status"], "stopped");
    assert_eq!(stop["ready"], false);
    let r = send(&app, post(START, &admin), change("simulate").to_string()).await;
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(response_json(r).await["enabled"], true);

    // The shim checks that only a Paper start receives the host capability.
    let (app, admin, dir) = fixture_for(None, true);
    for channel in ["paper", "simulate"] {
        for (path, status) in [(START, "armed"), (STOP, "stopped")] {
            let r = send(&app, post(path, &admin), change(channel).to_string()).await;
            assert_eq!(r.status(), StatusCode::OK);
            assert_no_store(&r);
            let state = response_json(r).await;
            assert_eq!(state["status"], status);
            assert_eq!(state["channel"], channel);
            assert_eq!(state["binding_revision"], "e".repeat(64));
        }
    }
    fs::write(dir.path().join("mode"), "forbidden").unwrap();
    let r = send(&app, post(START, &admin), change("paper").to_string()).await;
    assert_eq!(r.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn execution_conflicts_on_changed_or_stale_bindings_and_checks_the_returned_run() {
    let (app, admin, dir) = fixture(None);
    let payload = change("simulate");
    let keyed = |path: &str| {
        Request::post(path)
            .header(header::AUTHORIZATION, &admin)
            .header(header::CONTENT_TYPE, "application/json")
            .header("Idempotency-Key", "exact-binding")
    };
    let r = send(&app, keyed(START), payload.to_string()).await;
    assert_eq!(r.status(), StatusCode::OK);
    let r = send(&app, keyed(STOP), payload.to_string()).await;
    assert_eq!(r.status(), StatusCode::CONFLICT);
    let mut stale = payload.clone();
    stale["binding_revision"] = json!("f".repeat(64));
    for req in [keyed(START), post(START, &admin)] {
        let r = send(&app, req, stale.to_string()).await;
        assert_eq!(r.status(), StatusCode::CONFLICT);
    }
    for mode in ["mismatch", "channel", "revision", "bad_state", "blocked"] {
        fs::write(dir.path().join("mode"), mode).unwrap();
        let r = send(&app, post(START, &admin), payload.to_string()).await;
        assert_eq!(r.status(), StatusCode::BAD_GATEWAY);
    }
    fs::write(dir.path().join("mode"), "reconcile").unwrap();
    let r = send(&app, post(STOP, &admin), payload.to_string()).await;
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(response_json(r).await["status"], "reconcile_required");
}

#[tokio::test]
async fn private_execution_receipts_are_typed_and_do_not_expose_private_data() {
    let (app, admin, dir) = fixture(None);
    fs::write(dir.path().join("mode"), "gates").unwrap();
    let catalog = read(&app, &admin, LAB, StatusCode::OK).await;
    assert_eq!(catalog["factors"][0]["gate_only"], true);
    for mode in ["unbound", "blocked", "entry", "close"] {
        fs::write(dir.path().join("mode"), mode).unwrap();
        let s = read(&app, &admin, EXECUTION, StatusCode::OK).await;
        assert_eq!(s["enabled"], mode == "entry");
        if matches!(mode, "unbound" | "blocked") {
            assert_eq!(s["status"], mode);
            assert!(s["last_receipt"].is_null());
        } else {
            assert_eq!(s["status"], "executed");
            assert_eq!(s["last_receipt"]["phase"], mode);
            assert_eq!(s["last_receipt"]["at_ns"], "1771597800123456789");
        }
    }
    for mode in [
        "private",
        "private_receipt",
        "bad_time",
        "wrong_receipt",
        "live",
        "revision",
        "bad_state",
    ] {
        fs::write(dir.path().join("mode"), mode).unwrap();
        let s = read(&app, &admin, EXECUTION, StatusCode::BAD_GATEWAY).await;
        assert!(!s.to_string().contains("PRIVATE_"));
    }
}

#[tokio::test]
async fn execution_timeout_advises_reading_state_and_receipt() {
    let (app, admin, dir) = fixture(Some(150));
    fs::write(dir.path().join("mode"), "wait").unwrap();
    let r = send(&app, post(START, &admin), change("simulate").to_string()).await;
    assert_eq!(r.status(), StatusCode::GATEWAY_TIMEOUT);
    assert_no_store(&r);
    assert!(
        response_json(r).await["error"]["message"]
            .as_str()
            .unwrap()
            .contains("receipt")
    );
}
