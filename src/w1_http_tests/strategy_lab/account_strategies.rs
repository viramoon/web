use super::*;
use crate::strategy_lab::ACCOUNT_STRATEGIES as PATH;

#[tokio::test]
async fn disabled_accounts_never_invoke_the_lab() {
    let (app, admin, dir) = fixture(None);
    let r = send(
        &app,
        Request::get(ACCOUNT_STRATEGIES).header(header::AUTHORIZATION, &admin),
        Body::empty(),
    )
    .await;
    assert_eq!(r.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_no_store(&r);
    assert!(!dir.path().join("invoked").exists());
}

#[tokio::test]
async fn account_strategy_receipts_are_private_exact_and_read_only() {
    let (app, admin, dir) = fixture_for(None, true);
    let get = |uri: &str| Request::get(uri).header(header::AUTHORIZATION, &admin);
    let r = send(
        &app,
        get(&format!("{ACCOUNT_STRATEGIES}?channel=live")),
        Body::empty(),
    )
    .await;
    assert_eq!(r.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert!(!dir.path().join("invoked").exists());

    let file = dir.path().join("account-strategies.json");
    let data = json!({
        "schema":"account-strategies.v1",
        "strategies":[{"strategy_id":"test.minute","strategy_version":"1.0","strategy_digest":"a".repeat(64),
            "title":"Minute","kind":"minute","instrument":"SYN.XNYS","frequency":"1m",
            "holding_bars":null,"inputs":["SYN.XNYS","ALT.XNAS"]}],
        "receipts":[{"channel":"live","account_id":"desk","sub_account_id":"alpha",
            "strategy_id":"test.minute","strategy_version":"1.0","strategy_digest":"a".repeat(64),
            "binding_revision":4,"instrument":"SYN.XNYS","inputs":["SYN.XNYS","ALT.XNAS"],
            "status":"partially_filled_cancelled","reason":"ioc_remainder_cancelled",
            "at_ns":"1771597800123456789","signal_ns":"1771597800000000000","held":7,"target":20,
            "stop_price":"90.000000000000000001","last_order":{"status":"partially_filled_cancelled",
                "side":"buy","requested":20,"filled":7,"at_ns":"1771597800123456789"}}]
    });
    fs::write(&file, data.to_string()).unwrap();
    let r = send(&app, get(ACCOUNT_STRATEGIES), Body::empty()).await;
    assert_eq!(r.status(), StatusCode::OK);
    assert_no_store(&r);
    assert_eq!(response_json(r).await, data);

    for (path, value) in [
        ("/receipts/0/last_order/filled", json!(20)),
        ("/receipts/0/last_order/status", json!("cancelled")),
        ("/receipts/0/held", json!(9007199254740992u64)),
        ("/receipts/0/stop_price", json!("-1")),
        ("/receipts/0/at_ns", json!(1234)),
        ("/receipts/0/reason", json!("PRIVATE/raw")),
        ("/receipts/0/account_id", json!("u123456")),
        ("/receipts/0/channel", json!("simulate")),
        ("/strategies/0/inputs", json!(["ALT.XNAS"])),
        ("/strategies/0/strategy_digest", json!("bad")),
        (
            "/receipts",
            json!([data["receipts"][0], data["receipts"][0]]),
        ),
        ("/receipts/0/last_order", json!({"raw":"PRIVATE"})),
    ] {
        let mut bad = data.clone();
        *bad.pointer_mut(path).unwrap() = value;
        fs::write(&file, bad.to_string()).unwrap();
        let r = send(&app, get(ACCOUNT_STRATEGIES), Body::empty()).await;
        assert_eq!(r.status(), StatusCode::BAD_GATEWAY, "{path}");
        assert_no_store(&r);
        assert!(!response_json(r).await.to_string().contains("PRIVATE"));
    }
    let mut old = data;
    old["receipts"][0]
        .as_object_mut()
        .unwrap()
        .remove("last_order");
    old["receipts"][0]["status"] = json!("submitted");
    old["receipts"][0]["channel"] = json!("paper");
    fs::write(&file, old.to_string()).unwrap();
    assert_eq!(
        send(&app, get(ACCOUNT_STRATEGIES), Body::empty())
            .await
            .status(),
        StatusCode::OK
    );
}

fn projection() -> Value {
    let strategy = json!({
        "strategy_id":"trend.rule", "strategy_version":"2.1", "strategy_digest":"a".repeat(64),
        "title":"跨源趋势", "kind":"declaration", "instrument":"SYN.XNYS", "frequency":"1d",
        "holding_bars":7, "inputs":["SYN.XNYS","REF.XNAS"]
    });
    let mut other = strategy.clone();
    other["strategy_digest"] = json!("b".repeat(64));
    other["holding_bars"] = json!(13);
    let receipt = json!({
        "channel":"paper", "account_id":"desk_one", "sub_account_id":"alpha",
        "strategy_id":"trend.rule", "strategy_version":"2.1", "strategy_digest":"a".repeat(64),
        "binding_revision":2, "instrument":"SYN.XNYS", "inputs":["SYN.XNYS","REF.XNAS"],
        "status":"holding", "reason":null, "last_order":null, "at_ns":"1799000000000000999",
        "signal_ns":"1799000000000000001", "held":17, "target":17,
        "stop_price":format!("1.{}1","0".repeat(127))
    });
    let mut live = receipt.clone();
    live["channel"] = json!("live");
    live["account_id"] = json!("desk_two");
    live["status"] = json!("blocked");
    live["reason"] = json!("authorization_required");
    live["held"] = json!(0);
    live["stop_price"] = Value::Null;
    json!({"schema":"account-strategies.v1","strategies":[strategy,other],"receipts":[receipt,live]})
}

#[tokio::test]
async fn account_strategy_access_precedes_input_and_does_not_require_a_legacy_window() {
    let (app, token, dir) = fixture_for(None, true);
    let get = |uri: &str| Request::get(uri).header(header::AUTHORIZATION, &token);
    for req in [Request::get(PATH), Request::head(PATH)] {
        let r = send(&app, req, "ignored").await;
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
        assert_no_store(&r);
    }
    for (req, body, expected) in [
        (
            get(PATH).header(header::ORIGIN, "https://other.example.test"),
            "",
            403,
        ),
        (get(&format!("{PATH}?channel=paper")), "", 422),
        (get(PATH), r#"{"order":true}"#, 422),
        (post(PATH, &token), "{}", 405),
    ] {
        let r = send(&app, req, body).await;
        assert_eq!(r.status(), expected);
        assert_no_store(&r);
    }
    assert!(!dir.path().join("invoked").exists());
    let page = json!({"schema":"account-strategies.v1","strategies":[],"receipts":[]});
    fs::write(dir.path().join("account-strategies.json"), page.to_string()).unwrap();
    let ok = send(&app, get(PATH), Body::empty()).await;
    assert_eq!(ok.status(), StatusCode::OK);
    assert_no_store(&ok);
    assert_eq!(response_json(ok).await, page);
    assert_eq!(
        fs::read_to_string(dir.path().join("invoked")).unwrap(),
        "account-strategies"
    );

    let (disabled, admin, disabled_dir) = fixture(None);
    let r = send(
        &disabled,
        Request::get(PATH).header(header::AUTHORIZATION, admin),
        Body::empty(),
    )
    .await;
    assert_eq!(r.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_no_store(&r);
    assert!(!disabled_dir.path().join("invoked").exists());

    let (mut missing, admin, _tmp) = test_state(None);
    Arc::make_mut(&mut missing.config).accounts_enabled = true;
    let r = send(
        &router(missing),
        Request::get(PATH).header(header::AUTHORIZATION, admin),
        Body::empty(),
    )
    .await;
    assert_eq!(r.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_no_store(&r);
}

#[tokio::test]
async fn managed_bindings_cannot_treat_a_missing_lab_as_a_standalone_ledger() {
    let (mut state, token, dir) = test_state(None);
    let config = Arc::make_mut(&mut state.config);
    config.accounts_enabled = true;
    config.ops.production_dir = Some(dir.path().into());
    let app = router(state);
    let binding =
        json!({"strategy_id":"pair","strategy_version":"1","strategy_digest":"a".repeat(64)});
    for (path, request) in [
        (
            "/api/v1/accounts/subaccounts/desk/bindings",
            json!({"target":"sub_account","sub_account_id":"alpha","strategy":binding,"dry_run":true}),
        ),
        (
            "/api/v1/accounts/subaccounts/desk/bindings",
            json!({"target":"sub_account","sub_account_id":"alpha","strategy":binding}),
        ),
        (
            "/api/v1/execution/subaccounts/desk/strategy-switch",
            json!({"sub_account_id":"alpha","action":"begin","new_strategy":binding,"binding_revision":1,"operator":"owner"}),
        ),
    ] {
        let r = send(&app, post(path, &token), request.to_string()).await;
        assert_eq!(r.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_no_store(&r);
        assert_eq!(
            response_json(r).await["error"]["code"],
            "strategy_lab_unavailable"
        );
    }
}

#[tokio::test]
async fn account_strategies_preserve_exact_runs_and_distinct_account_observations() {
    let (app, token, dir) = fixture_for(None, true);
    let auth = send(
        &app,
        Request::post(ADMIN_SESSION)
            .header(header::AUTHORIZATION, &token)
            .header(header::ORIGIN, ORIGIN),
        Body::empty(),
    )
    .await;
    let cookie = auth.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    let request = || Request::get(PATH).header(header::COOKIE, cookie);
    let other = send(
        &app,
        request().header("sec-fetch-site", "cross-site"),
        Body::empty(),
    )
    .await;
    assert_eq!(other.status(), StatusCode::FORBIDDEN);
    assert_no_store(&other);
    assert!(!dir.path().join("invoked").exists());

    let mut page = projection();
    page["strategies"][1]["kind"] = json!("minute");
    page["strategies"][1]["holding_bars"] = Value::Null;
    page["strategies"][1]["frequency"] = json!("1m");
    let file = dir.path().join("account-strategies.json");
    for (status, reason) in [
        ("holding", Value::Null),
        ("signal_only", json!("signal_only")),
        ("submitted", json!("ioc_remainder_cancelled")),
        ("filled", json!("stop_loss")),
        ("cancelled", json!("ioc_remainder_cancelled")),
        ("blocked", json!("stale_quote")),
        ("blocked", json!("invalid_fee_reserve")),
        ("blocked", json!("insufficient_cash")),
        ("blocked", json!("wrong_quote_source")),
        ("blocked", json!("quote_changed")),
        ("blocked", json!("quote_changed_before_send")),
        ("blocked", json!("position_changed")),
        ("blocked", json!("stale_signal_before_send")),
        ("reconcile_required", json!("commission_over_reserve")),
        ("waiting", json!("waiting_for_bar")),
        ("reconcile_required", json!("another_known_reason")),
        ("reconcile_required", json!("reconcile_required")),
        ("disabled", Value::Null),
    ] {
        page["receipts"][0]["status"] = json!(status);
        page["receipts"][0]["reason"] = reason;
        if status == "cancelled" {
            page["receipts"][0]["last_order"] = json!({"status":"cancelled","side":"sell","requested":17,"filled":0,"at_ns":"1799000000000000999"});
        }
        if page["receipts"][0]["reason"] == "reconcile_required" {
            // Restarted workers can report a reconciliation reason without
            // knowing the current holdings or the target in either account.
            page["receipts"][1]["status"] = json!("reconcile_required");
            page["receipts"][1]["reason"] = json!("commission_over_reserve");
            for row in page["receipts"].as_array_mut().unwrap() {
                for key in ["held", "target", "stop_price"] {
                    row[key] = Value::Null;
                }
            }
        }
        if status == "disabled" {
            // An old observation can outlive approval. Never replace it by
            // the remaining same-name strategy or the other account's result.
            page["strategies"].as_array_mut().unwrap().remove(0);
            let row = &mut page["receipts"][0];
            row["inputs"] = json!([]);
            for key in ["instrument", "held", "target", "stop_price", "signal_ns"] {
                row[key] = Value::Null;
            }
        }
        fs::write(&file, page.to_string()).unwrap();
        let ok = send(
            &app,
            request().header(header::ORIGIN, ORIGIN),
            Body::empty(),
        )
        .await;
        assert_eq!(ok.status(), StatusCode::OK, "{status}");
        assert_no_store(&ok);
        assert_eq!(response_json(ok).await, page);
    }
}

#[tokio::test]
async fn account_strategy_wire_rejects_unverifiable_or_private_data() {
    let (app, token, dir) = fixture_for(None, true);
    let file = dir.path().join("account-strategies.json");
    let page = projection();
    let duplicate =
        page.to_string()
            .replacen(r#""reason":null"#, r#""reason":"PRIVATE","reason":null"#, 1);
    assert!(duplicate.contains("PRIVATE"));
    fs::write(&file, duplicate).unwrap();
    let r = send(
        &app,
        Request::get(PATH).header(header::AUTHORIZATION, &token),
        Body::empty(),
    )
    .await;
    assert_eq!(r.status(), StatusCode::BAD_GATEWAY);
    assert_no_store(&r);
    assert!(!response_json(r).await.to_string().contains("PRIVATE"));
    let mut missing = page["receipts"][0].clone();
    missing.as_object_mut().unwrap().remove("reason");
    let mut extra = page["strategies"][0].clone();
    extra["key"] = json!("/PRIVATE_FILE");
    for (field, value) in [
        ("/schema", json!("account-strategies.v2")),
        ("/strategies/0", extra),
        (
            "/strategies/0",
            json!([
                "trend.rule",
                "2.1",
                "a".repeat(64),
                "Trend",
                "declaration",
                "SYN.XNYS",
                "1d",
                7,
                ["SYN.XNYS", "REF.XNAS"]
            ]),
        ),
        ("/strategies/1", page["strategies"][0].clone()),
        ("/strategies/1/kind", json!("program")),
        ("/strategies/0/title", json!("U123456")),
        ("/strategies/0/title", json!("data /PRIVATE_FILE")),
        (
            "/strategies/0/title",
            json!("https://example.org/PRIVATE_FILE"),
        ),
        ("/strategies/0/strategy_id", json!("bad/name")),
        ("/strategies/0/strategy_version", json!("v".repeat(33))),
        ("/strategies/0/strategy_digest", json!("F".repeat(64))),
        ("/strategies/0/holding_bars", json!(0)),
        ("/strategies/0/holding_bars", json!(100001)),
        ("/strategies/0/frequency", json!("1s")),
        ("/strategies/0/inputs", json!(["SYN.XNYS", "SYN.XNYS"])),
        ("/strategies/0/inputs", json!(["REF.XNAS"])),
        ("/strategies/0/inputs/1", json!("/PRIVATE_FILE")),
        ("/strategies/0/inputs/1", json!("DU123456")),
        ("/receipts/0", missing),
        ("/receipts/1", page["receipts"][0].clone()),
        ("/receipts/0/strategy_digest", json!("latest")),
        ("/receipts/0/channel", json!("simulate")),
        ("/receipts/0/account_id", json!("du1234")),
        ("/receipts/0/account_id", json!("desk_du123456")),
        ("/receipts/0/sub_account_id", json!("U123456")),
        ("/receipts/0/binding_revision", json!("a".repeat(64))),
        ("/receipts/0/binding_revision", json!(9007199254740992_u64)),
        ("/receipts/0/inputs/1", json!("OTHER.XNYS")),
        ("/receipts/0/instrument", Value::Null),
        ("/receipts/0/status", json!("simulated")),
        ("/receipts/0/reason", json!("PRIVATE_ERROR: path")),
        ("/receipts/0/reason", json!("commission_over_reserve")),
        ("/receipts/0/at_ns", json!("01")),
        ("/receipts/0/signal_ns", json!(1789000000000000000_u64)),
        ("/receipts/0/held", json!(-1)),
        ("/receipts/0/target", json!(9007199254740992_u64)),
        (
            "/receipts/0/last_order",
            json!(["filled", "buy", 1, 1, "1"]),
        ),
        (
            "/receipts/0/last_order",
            json!({"status":"cancelled","side":"buy","requested":0,"filled":0,"at_ns":"1"}),
        ),
        (
            "/receipts/0/last_order",
            json!({"status":"filled","side":"sell","requested":9007199254740992u64,"filled":9007199254740992u64,"at_ns":"1"}),
        ),
        ("/receipts/0/stop_price", json!("01.10")),
        ("/receipts/0/stop_price", json!(98)),
        ("/receipts/0/stop_price", json!("0.00")),
        ("/receipts/0/stop_price", json!("1e-12")),
        (
            "/receipts/0/stop_price",
            json!(format!("1.{}", "1".repeat(129))),
        ),
        ("/receipts", json!(vec![page["receipts"][0].clone(); 513])),
    ] {
        let mut invalid = page.clone();
        *invalid.pointer_mut(field).unwrap() = value;
        fs::write(&file, invalid.to_string()).unwrap();
        let r = send(
            &app,
            Request::get(PATH).header(header::AUTHORIZATION, &token),
            Body::empty(),
        )
        .await;
        assert_eq!(r.status(), StatusCode::BAD_GATEWAY, "{field}");
        assert_no_store(&r);
        assert!(!response_json(r).await.to_string().contains("PRIVATE"));
    }
}

#[tokio::test]
async fn account_strategy_capacity_includes_both_bounded_lists() {
    let (app, token, dir) = fixture_for(None, true);
    let sample = projection();
    let mut page = json!({"schema":"account-strategies.v1", "strategies":[], "receipts":[]});
    let names: Vec<_> = (0..32)
        .map(|i| format!("S{i:03}{}", "Z".repeat(124)))
        .collect();
    for n in 0..512 {
        for field in ["strategies", "receipts"] {
            let mut row = sample[field][0].clone();
            row["strategy_digest"] = json!(format!("{n:064x}"));
            row["instrument"] = json!(names[0]);
            row["inputs"] = json!(names);
            if field == "receipts" {
                row["sub_account_id"] = json!(format!("desk_{n}"));
            }
            page[field].as_array_mut().unwrap().push(row);
        }
    }
    let data = serde_json::to_vec(&page).unwrap();
    assert!(data.len() > 4 * 1024 * 1024);
    fs::write(dir.path().join("account-strategies.json"), data).unwrap();
    let r = send(
        &app,
        Request::get(PATH).header(header::AUTHORIZATION, &token),
        Body::empty(),
    )
    .await;
    assert_eq!(r.status(), StatusCode::OK);
    assert_no_store(&r);
    let bytes = to_bytes(r.into_body(), 6 * 1024 * 1024).await.unwrap();
    assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap(), page);
}

#[test]
fn account_strategy_contract_keeps_legacy_window_types_separate() {
    let spec = crate::openapi();
    let operation = &spec["paths"][PATH]["get"];
    assert_eq!(operation["operationId"], "strategyLabAccountStrategies");
    assert_eq!(
        operation["security"],
        json!([{"adminBearer":[]},{"adminSession":[]}])
    );
    assert!(spec["paths"][PATH]["post"].is_null());
    let schemas = &spec["components"]["schemas"];
    for (name, row) in [
        (
            "AccountStrategyChoice",
            projection()["strategies"][0].clone(),
        ),
        (
            "AccountStrategyReceipt",
            projection()["receipts"][0].clone(),
        ),
    ] {
        let required = schemas[name]["required"].as_array().unwrap();
        for key in row.as_object().unwrap().keys() {
            assert_eq!(
                required.contains(&json!(key)),
                key != "last_order",
                "{name}.{key}"
            );
        }
    }
    assert_eq!(
        schemas["AccountStrategyChannel"]["enum"],
        json!(["paper", "live"])
    );
    assert_eq!(schemas["LabChannel"]["enum"], json!(["simulate", "paper"]));
    assert_eq!(
        schemas["AccountStrategyReceipt"]["properties"]["binding_revision"]["type"],
        "integer"
    );
    assert_eq!(
        schemas["LabExecutionChange"]["properties"]["binding_revision"]["type"],
        "string"
    );
    let switch_required = schemas["GatewayStrategySwitchRequest"]["required"]
        .as_array()
        .unwrap();
    for field in ["binding_revision", "new_strategy"] {
        assert!(switch_required.contains(&json!(field)), "{field}");
    }
    assert!(schemas["ExecutionModeConfirmation"]["properties"]["strategy_digest"].is_object());
    assert!(schemas["ExecutionModeConfirmation"]["properties"]["binding_revision"].is_object());
}
