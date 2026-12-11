use super::*;

#[tokio::test]
async fn indexed_reads_check_display_policy_and_record_partition() {
    let list =
        format!("/api/v1/market/projection/market-partitions?source={SOURCE}&product={PRODUCT}");
    let query =
        format!("source={SOURCE}&product={PRODUCT}&instrument_id={INSTRUMENT}&channel=fixture");
    let records = format!("/api/v1/market/projection/market-partition-records?{query}");
    let directory = json!({
        "as_of": AS_OF, "access": access(true), "projected_through": POSITION,
        "items": [{
            "instrument_id": INSTRUMENT, "channel": "fixture", "asset_kind": "stock", "venue": "XNYS",
            "kinds": ["trade"], "first_available_ts": POSITION, "last_available_ts": POSITION,
            "latest_position": POSITION, "latest_snapshot_position": null
        }],
        "next_after": null
    });
    let mut denied = directory.clone();
    denied["access"] = access(false);
    let page = json!({
        "as_of": AS_OF, "access": access(true), "projected_through": POSITION,
        "through": POSITION, "next_before": null,
        "records": [{"position": POSITION, "generation": "1", "event": event("trade", trade())}]
    });
    let mut unrelated = page.clone();
    unrelated["records"][0]["event"]["channel"] = json!("other");
    let fixture = Fixture::start(vec![
        Exchange::ok(list.clone(), directory.clone()),
        Exchange::ok(list.clone(), denied),
        Exchange::ok(records.clone(), page.clone()),
        Exchange::ok(records.clone(), unrelated),
    ])
    .await;
    assert_eq!(fixture.get_json(&list, StatusCode::OK).await, directory);
    fixture.get_json(&list, StatusCode::FORBIDDEN).await;
    assert_eq!(fixture.get_json(&records, StatusCode::OK).await, page);
    fixture.get_json(&records, StatusCode::BAD_GATEWAY).await;
    fixture.upstream_expectations_met();
}
