use super::*;

fn summary() -> Value {
    json!({
        "allow_partial_symbols":false, "end_date":"2025-11-28", "expires_at":1900000000,
        "frequency":"1m", "hardware":"CPU", "manifest_sha256":"a".repeat(64),
        "option_count":2, "schema":"colab-task.v1", "start_date":"2025-11-26",
        "symbol_count":3, "task_id":"demo", "timeout_seconds":600
    })
}

fn task(doc: &Value, state: &str) -> Value {
    let canonical = doc.to_string();
    json!({
        "actions":[], "attempt_limit":1, "priority":1000, "revision":0, "state":state,
        "plan":{
            "research_id":doc["task_id"],"version":1,"canonical":canonical,
            "digest":format!("{:x}", Sha256::digest(canonical.as_bytes())),
            "rounds":1,"max_attempts":1
        },
        "progress":{
            "status":state, "reason":"none", "revision":0, "synced_at":1700000000,
            "coverage":"2/5/0","accepted":[],"pending":[],"sessions":[],
            "attempts":0,"failures":0,"conflicts":0,"duplicates":0,
            "permission":"unknown","paper":"unknown","verdict":"unknown",
            "resource_trend":"unknown","report":""
        }
    })
}

#[tokio::test]
async fn both_providers_and_cloud_phases_round_trip_without_inventing_results() {
    for state in [
        "DISCOVERED",
        "CHECKING_DATA",
        "PULLING_IBKR",
        "PULLING_THETADATA",
        "PULLING_BOTH",
        "SYNCING_CLOUD",
        "READY_FOR_COLAB",
        "RUNNING_COLAB",
        "COMPLETED",
        "BLOCKED",
        "FAILED",
        "CONFLICT",
        "CANCELLED",
        "FUTURE_PHASE",
    ] {
        let mut doc = summary();
        doc["task_id"] = json!("2_Test-a");
        let mut item = task(&doc, state);
        match state {
            "DISCOVERED" => item["progress"]["coverage"] = json!("0/0/0"),
            "COMPLETED" | "READY_FOR_COLAB" | "RUNNING_COLAB" => {
                item["progress"]["coverage"] = json!("5/5/0");
                if state == "COMPLETED" {
                    item["progress"]["attempts"] = json!(1);
                    item["progress"]["report"] = json!("b".repeat(64));
                }
            }
            "BLOCKED" => item["progress"]["reason"] = json!("not_entitled"),
            _ => {}
        }
        check_index(json!([item]), StatusCode::OK).await;
    }
    for (symbols, options) in [(0, 500), (500, 0)] {
        let mut doc = summary();
        doc["symbol_count"] = json!(symbols);
        doc["option_count"] = json!(options);
        doc["hardware"] = json!("T4");
        doc["frequency"] = json!("1d");
        doc["allow_partial_symbols"] = json!(true);
        let mut item = task(&doc, "SYNCING_CLOUD");
        item["progress"]["reason"] = json!("partial_symbols");
        item["progress"]["coverage"] = json!("1/100000/3");
        check_index(json!([item]), StatusCode::OK).await;
    }
}

#[tokio::test]
async fn manifest_identity_survives_same_name_conflicts_and_historical_versions() {
    let active = task(&summary(), "PULLING_BOTH");
    let mut other = summary();
    other["manifest_sha256"] = json!("f".repeat(64));
    let mut conflict = task(&other, "CONFLICT");
    conflict["progress"]["reason"] = json!("conflict");
    conflict["progress"]["conflicts"] = json!(1);
    check_index(json!([active, conflict, completed()]), StatusCode::OK).await;
    let mut replay = summary();
    replay["task_id"] = json!("different");
    check_index(
        json!([active, task(&replay, "FAILED")]),
        StatusCode::BAD_GATEWAY,
    )
    .await;

    let mut items = vec![];
    for index in 0..65 {
        let mut doc = summary();
        doc["manifest_sha256"] = json!(format!("{index:064x}"));
        items.push(task(&doc, "SYNCING_CLOUD"));
    }
    check_index(json!(items[..64]), StatusCode::OK).await;
    check_index(json!(items), StatusCode::BAD_GATEWAY).await;
}

#[tokio::test]
async fn matching_digest_cannot_smuggle_payloads_or_invalid_demands() {
    for (field, value) in [
        ("payload", json!("private-script")),
        ("schema", json!("research.v3")),
        ("task_id", json!("_invalid")),
        ("task_id", json!("private/path")),
        ("task_id", json!("u1")),
        ("task_id", json!("dU2")),
        ("task_id", json!("a".repeat(65))),
        ("manifest_sha256", json!("A".repeat(64))),
        ("start_date", json!("2006-12-31")),
        ("start_date", json!("2025-11-29")),
        ("start_date", json!("2025-02-29")),
        ("start_date", json!("2025-1-2")),
        ("end_date", json!("2101-01-01")),
        ("expires_at", json!(0)),
        ("expires_at", json!((1_u64 << 40) + 1)),
        ("frequency", json!("tick")),
        ("hardware", json!("private-node")),
        ("allow_partial_symbols", json!(1)),
        ("timeout_seconds", json!(59)),
        ("timeout_seconds", json!(86401)),
        ("symbol_count", json!(501)),
        ("option_count", json!(-1)),
        ("option_count", json!("1")),
        ("option_count", json!(501)),
    ] {
        let mut doc = summary();
        doc[field] = value;
        check_index(
            json!([task(&doc, "CHECKING_DATA")]),
            StatusCode::BAD_GATEWAY,
        )
        .await;
    }
    let mut doc = summary();
    doc["symbol_count"] = json!(0);
    doc["option_count"] = json!(0);
    check_index(json!([task(&doc, "DISCOVERED")]), StatusCode::BAD_GATEWAY).await;
    let text = summary().to_string();
    for raw in [
        format!(" {text}"),
        text.replacen('{', r#"{"task_id":"private-path","#, 1),
    ] {
        let mut item = task(&summary(), "CHECKING_DATA");
        item["plan"]["digest"] = json!(format!("{:x}", Sha256::digest(raw.as_bytes())));
        item["plan"]["canonical"] = json!(raw);
        check_index(json!([item]), StatusCode::BAD_GATEWAY).await;
    }
}

#[tokio::test]
async fn inconsistent_progress_or_untrusted_messages_are_never_forwarded() {
    let item = task(&summary(), "PULLING_THETADATA");
    for (path, value) in [
        ("/plan/digest", json!("f".repeat(64))),
        ("/plan/research_id", json!("other")),
        ("/plan/version", json!(2)),
        ("/plan/rounds", json!(2)),
        ("/plan/max_attempts", json!(2)),
        ("/revision", json!(1)),
        ("/attempt_limit", json!(0)),
        ("/priority", json!(1001)),
        (
            "/actions",
            json!([{"revision":1,"created":1700000000,"action":"pause","value":0}]),
        ),
        ("/state", json!("READY_FOR_COLAB")),
        ("/progress", Value::Null),
        ("/progress/reason", json!("private-path")),
        ("/progress/report", json!("private-path")),
        ("/progress/permission", json!("generated")),
        ("/progress/verdict", json!("simulation")),
        ("/progress/resource_trend", json!("rising")),
        ("/progress/paper", json!("review")),
        ("/progress/revision", json!(1)),
        ("/progress/synced_at", json!(0)),
        ("/progress/attempts", json!(2)),
        ("/progress/failures", json!(2)),
        ("/progress/conflicts", json!(2)),
        ("/progress/duplicates", json!(1)),
        ("/progress/accepted", json!([1])),
        ("/progress/pending", json!([1])),
        (
            "/progress/sessions",
            completed()["progress"]["sessions"].clone(),
        ),
    ] {
        let mut invalid = item.clone();
        *invalid.pointer_mut(path).unwrap() = value;
        check_index(json!([invalid]), StatusCode::BAD_GATEWAY).await;
    }
    let mut invalid = item.clone();
    invalid["progress"]["finding"] = completed()["progress"]["finding"].clone();
    check_index(json!([invalid]), StatusCode::BAD_GATEWAY).await;
    for state in [
        "",
        "private-message",
        "_START",
        "A B",
        "RETRY_2",
        &"X".repeat(33),
    ] {
        check_index(json!([task(&summary(), state)]), StatusCode::BAD_GATEWAY).await;
    }
    for coverage in [
        "",
        "1/2",
        "0/1/0/0",
        "2/1/0",
        "1/100001/0",
        "1/2/6",
        "00/1/0",
        "+0/1/0",
        "0/1/-1",
        "0/1/ 0",
    ] {
        let mut invalid = item.clone();
        invalid["progress"]["coverage"] = json!(coverage);
        check_index(json!([invalid]), StatusCode::BAD_GATEWAY).await;
    }
    for state in ["READY_FOR_COLAB", "RUNNING_COLAB", "COMPLETED"] {
        for coverage in ["0/0/0", "2/5/0"] {
            let mut invalid = task(&summary(), state);
            invalid["progress"]["coverage"] = json!(coverage);
            check_index(json!([invalid]), StatusCode::BAD_GATEWAY).await;
        }
    }
}

#[tokio::test]
async fn v4_history_coexists_with_drive_without_crossing_projection_boundaries() {
    use super::super::v4_and_lineage::{build_v4_completed_entry, sample_v4_spec};
    let matrix = build_v4_completed_entry(&sample_v4_spec("factor_mining"));
    let drive = task(&summary(), "CHECKING_DATA");
    check_index(json!([drive, matrix, completed()]), StatusCode::OK).await;
    for item in [drive, completed()] {
        for field in [
            "schema_version",
            "task_type",
            "request_id",
            "lifecycle_stage",
        ] {
            let mut altered = item.clone();
            altered["plan"][field] = matrix["plan"][field].clone();
            check_index(json!([altered]), StatusCode::BAD_GATEWAY).await;
        }
        let mut altered = item.clone();
        altered["lifecycle_stage"] = matrix["lifecycle_stage"].clone();
        check_index(json!([altered]), StatusCode::BAD_GATEWAY).await;
        let mut altered = item.clone();
        altered["progress"]["matrix_finding"] = matrix["progress"]["matrix_finding"].clone();
        check_index(json!([altered]), StatusCode::BAD_GATEWAY).await;
    }
}
