use super::*;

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
