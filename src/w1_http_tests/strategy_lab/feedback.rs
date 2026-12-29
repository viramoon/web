use super::*;

#[tokio::test]
async fn reads_only_verified_bounded_feedback_and_progress() {
    let (app, admin, dir) = fixture(None);
    let get = |uri: &str| Request::get(uri).header(header::AUTHORIZATION, &admin);
    let invalid = send(&app, get(&format!("{FEEDBACK}?task=raw")), Body::empty()).await;
    assert_eq!(invalid.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert!(!dir.path().join("invoked").exists());
    let file = dir.path().join("feedback.json");
    let data = json!({"schema":"lab-feedback.v1","rounds":1,"records":1,"resumed":0,"failures":0,
        "clear":1,"blocked":1,"issue":0,"pending":0,"group_count":1,"transfer_count":1,
        "groups":[{"category":"data","id":"a".repeat(64),"code":"market.mirror_missing",
            "priority":1,"status":"blocked","occurrences":1,"studies":1,
            "observation":"Missing data","impact":"Simulation paused",
            "reproduce":"Check the catalog","workaround":"Continue another study",
            "follow_up":"Verify the receipt","refs":[{"kind":"interruption","study":"study-a","round":1,"linked":false}]}],
        "transfers":[{"code":"verified","state":"ready","request":"d".repeat(64),
            "expires_at":1798580919,"required":1,"verified":1}]});
    fs::write(&file, data.to_string()).unwrap();
    let ok = send(&app, get(FEEDBACK), Body::empty()).await;
    assert_eq!(ok.status(), StatusCode::OK);
    assert_no_store(&ok);
    assert_eq!(response_json(ok).await, data);
    for (path, invalid) in [
        ("/transfers/0/state", json!("pending")),
        ("/transfers/0/verified", json!(0)),
        ("/groups/0/refs/0/linked", json!(true)),
        ("/groups/0/code", json!("../../PRIVATE")),
        ("/groups/0/priority", json!(4)),
        ("/groups/0/follow_up", json!("")),
        ("/groups/0/reproduce", json!("https://PRIVATE")),
        (
            "/groups/0/refs/0",
            json!({"study":"a","kind":"sdk","round":1,"linked":true,"note":"PRIVATE"}),
        ),
        ("/blocked", json!(2)),
    ] {
        let mut bad = data.clone();
        *bad.pointer_mut(path).unwrap() = invalid;
        fs::write(&file, bad.to_string()).unwrap();
        let r = send(&app, get(FEEDBACK), Body::empty()).await;
        assert_eq!(r.status(), StatusCode::BAD_GATEWAY, "{path}");
        assert_no_store(&r);
        assert!(!response_json(r).await.to_string().contains("PRIVATE"));
    }
}

#[test]
fn summary_does_not_replace_existing_round_feedback_schemas() {
    let spec = serde_json::to_value(crate::openapi()).unwrap();
    let schemas = &spec["components"]["schemas"];
    assert!(schemas["LabFeedback"]["properties"]["observation"].is_object());
    assert!(schemas["LabFeedbackReport"]["properties"]["transfers"].is_object());
    assert_eq!(
        schemas["LabFeedbackStatus"]["enum"],
        json!(["pending", "clear", "issue", "blocked"])
    );
    assert_eq!(
        schemas["LabFeedbackGroupStatus"]["enum"],
        json!(["resumed", "blocked", "issue", "pending"])
    );
    assert_eq!(
        spec["paths"][FEEDBACK]["get"]["responses"]["200"]["content"]["application/json"]["schema"]
            ["$ref"],
        "#/components/schemas/LabFeedbackReport"
    );
}

#[tokio::test]
async fn progress_only_reports_complete_verified_ticket_fields() {
    let (app, admin, dir) = fixture(None);
    let get = || Request::get(FEEDBACK).header(header::AUTHORIZATION, &admin);
    let file = dir.path().join("feedback.json");
    let data = json!({"schema":"lab-feedback.v1","rounds":0,"records":0,"resumed":0,
        "failures":0,"clear":0,"blocked":0,"issue":0,"pending":0,"group_count":0,
        "groups":[],"transfer_count":1,"transfers":[{"request":"b".repeat(64),
        "state":"pending","code":"missing","required":3,"verified":1,"expires_at":1900000000,
        "frequency":"1d","start_date":"2024-01-02","end_date":"2024-01-04",
        "instrument_count":1,"source_coverage":[{"source":"databento","state":"partial",
        "code":"missing","required":3,"verified":1}]}]});
    fs::write(&file, data.to_string()).unwrap();
    let r = send(&app, get(), Body::empty()).await;
    assert_eq!(r.status(), 200);
    assert_no_store(&r);
    assert_eq!(response_json(r).await, data);
    for (field, value) in [
        ("/frequency", json!("1s")),
        ("/instrument_count", json!(2)),
        ("/start_date", json!("2024-01-05")),
        ("/end_date", json!(null)),
        ("/source_coverage", json!([])),
        ("/source_coverage/0/state", json!("ready")),
        ("/source_coverage/0/source", json!("/PRIVATE/path")),
        ("/source_coverage/0/code", json!("deferred")),
        ("/source_coverage/0/required", json!(4)),
        ("/source_coverage/0/verified", json!(2)),
    ] {
        let mut bad = data.clone();
        *bad["transfers"][0].pointer_mut(field).unwrap() = value;
        fs::write(&file, bad.to_string()).unwrap();
        let r = send(&app, get(), Body::empty()).await;
        assert_eq!(r.status(), 502, "{field}");
        assert_no_store(&r);
        assert!(!response_json(r).await.to_string().contains("PRIVATE"));
    }
}
