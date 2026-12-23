//! Exercise the generated client all the way through the private HTTP gateway.
use super::*;

fn report() -> Value {
    let mut doc = canonical();
    doc.as_object_mut().unwrap().extend(
        json!({
            "schema":"research.v3", "template":"event-surprise-v1","category":"macro",
            "research_id":"simulation","priority":1,"method":"grid","lookbacks":[2,3,5],
            "train":12,"validation":10,"cost_bps":"5","as_of_ns":"1704067200000000000",
            "baseline":"matched-direction-v1","source_id":"example","instrument":"SYN",
            "timezone":"UTC","verification":"verified","visibility":"public",
            "window_ns":"1800000000000","latency_ns":"1",
            "card_digest":"c758fe7bc3901712ad5f1381f1674f4880ec749767c254b6069587fdbf35c619"
        })
        .as_object()
        .unwrap()
        .clone(),
    );
    let mut result = completed();
    result["plan"] = evidence::mapped_plan(&doc);
    assert_eq!(
        result["plan"]["digest"],
        "6be7a11f06a10a6b68b02c491955e67132c989d2d5d78a77f6ba2e3e1cca4f28"
    );
    result["priority"] = json!(1);
    let p = &mut result["progress"];
    p["accepted"] = json!([2, 3, 5]);
    p.as_object_mut().unwrap().remove("finding");
    p["event_finding"] = json!({
        "chosen_lag":2,"at_boundary":true,"tied":1,
        "evaluated":1,"excluded":7,"overlapping":0,"exclusions":{"missing_partition":7},
        "hit_rate":"1","baseline_rate":"0","joint_misses":0,
        "score":null,"mean_net_return":PRECISE,"brier":null,"baseline_brier":null,
        "source_sha256":"b".repeat(64),"development_sha256":"c".repeat(64),
        "holdout_sha256":"d".repeat(64),"code_sha256":"e".repeat(64),"checkpoint":"f".repeat(64)
    });
    result
}

fn blocked() -> Value {
    let mut result = report();
    let p = &mut result["progress"];
    p.as_object_mut().unwrap().remove("event_finding");
    p["status"] = json!("blocked");
    p["reason"] = json!("no_score");
    p["report"] = json!("");
    p["verdict"] = json!("unknown");
    p["event_gaps"] = json!({"phase":"holdout","evaluated":0,"excluded":8,
        "exclusions":{"missing_partition":7,"unsettled":1}});
    result
}

async fn check(item: &Value, expected: StatusCode) {
    let body = json!({"items":[item]});
    let source = body.clone();
    let web =
        Gateway::new(Router::new().route(STUDIES, get(move || async move { Json(source) }))).await;
    let response = web
        .json(web.admin(Request::get(STUDIES)), Value::Null, expected)
        .await;
    if expected.is_success() {
        assert_eq!(response, body);
    } else {
        assert!(!response.to_string().contains("private-"));
        assert!(!response.to_string().contains("canonical"));
    }
}

#[tokio::test]
async fn cli_report_without_local_card_keeps_one_valid_observation_and_no_rolling_score() {
    let sample = report();
    check(&sample, StatusCode::OK).await;
    for (k, v) in [
        ("evaluated", json!(0)),
        ("evaluated", json!(1_000_000)),
        ("hit_rate", json!("0.5")),
        ("baseline_rate", json!("0.5")),
        ("hit_rate", json!("1E-99999")),
        ("baseline_rate", Value::Null),
        ("joint_misses", json!(1)),
        ("score", json!("0.5")),
        ("mean_net_return", Value::Null),
        ("overlapping", json!(1)),
        ("exclusions", json!({"private-path":7})),
        ("exclusions", json!({"overlap":7})),
        ("excluded", json!(8)),
        ("brier", json!("0")),
        ("baseline_brier", json!("0")),
        ("checkpoint", Value::Null),
        ("code_sha256", json!("private-detail")),
        ("holdout_sha256", json!("c".repeat(64))),
        ("chosen_lag", json!(4)),
        ("tied", json!(4)),
        ("at_boundary", json!(false)),
    ] {
        let mut changed = sample.clone();
        changed["progress"]["event_finding"][k] = v;
        check(&changed, StatusCode::BAD_GATEWAY).await;
    }
    let mut wrong_day = completed();
    wrong_day["progress"]["event_finding"] = sample["progress"]["event_finding"].clone();
    check(&wrong_day, StatusCode::BAD_GATEWAY).await;
    for (key, value) in [
        ("event_finding", Value::Null),
        ("finding", completed()["progress"]["finding"].clone()),
        ("revision", json!(1)),
        ("permission", json!("unknown")),
        ("status", json!("running")),
        ("event_gaps", blocked()["progress"]["event_gaps"].clone()),
    ] {
        let mut changed = sample.clone();
        changed["progress"][key] = value;
        check(&changed, StatusCode::BAD_GATEWAY).await;
    }
}

#[tokio::test]
async fn exactly_reconstruct_both_hit_counts_and_bound_joint_misses() {
    let mut result = report();
    let f = &mut result["progress"]["event_finding"];
    f["evaluated"] = json!(3);
    f["score"] = json!("-0.5");
    f["hit_rate"] = json!("0.3333333333333333333333333333333333");
    f["baseline_rate"] = json!("0.6666666666666666666666666666666667");
    for (key, v, ok) in [
        ("joint_misses", json!(0), true),
        ("joint_misses", json!(2), false),
        ("joint_misses", json!(1), true),
        ("baseline_rate", json!("0"), false),
        ("joint_misses", json!(2), true),
        (
            "hit_rate",
            json!("0.3333333333333333333333333333333334"),
            false,
        ),
    ] {
        result["progress"]["event_finding"][key] = v;
        check(
            &result,
            if ok {
                StatusCode::OK
            } else {
                StatusCode::BAD_GATEWAY
            },
        )
        .await;
    }
}

#[tokio::test]
async fn only_nonpositive_score_or_net_can_refute_a_real_event() {
    let mut result = report();
    let mut doc: Value =
        serde_json::from_str(result["plan"]["canonical"].as_str().unwrap()).unwrap();
    doc["snapshot"] = json!("6".repeat(64));
    result["plan"] = evidence::mapped_plan(&doc);
    result["progress"]["permission"] = json!("report_approved");
    for (net, score, rejected) in [
        ("1E-33", Value::Null, false),
        ("-0.001", Value::Null, true),
        ("-0E-20", Value::Null, true),
        ("0.01", json!("0"), true),
        ("0.01", json!("-0.5"), true),
        ("0.01", json!("1"), false),
    ] {
        let f = &mut result["progress"]["event_finding"];
        f["evaluated"] = json!(if score.is_null() { 1 } else { 2 });
        f["score"] = score;
        f["mean_net_return"] = json!(net);
        for verdict in ["rejected", "inconclusive"] {
            result["progress"]["verdict"] = json!(verdict);
            let ok = (verdict == "rejected") == rejected;
            check(
                &result,
                if ok {
                    StatusCode::OK
                } else {
                    StatusCode::BAD_GATEWAY
                },
            )
            .await;
        }
    }
}

fn intraday_projection(fee: &str) -> Value {
    let mut result = report();
    let mut doc: Value =
        serde_json::from_str(result["plan"]["canonical"].as_str().unwrap()).unwrap();
    doc["research_id"] = json!("fee-boundary");
    doc["template"] = json!("intraday-direction-v1");
    doc["category"] = json!("intraday");
    doc["cost_bps"] = json!(fee);
    doc["snapshot"] = json!("6".repeat(64));
    result["plan"] = evidence::mapped_plan(&doc);
    let p = &mut result["progress"];
    p["permission"] = json!("report_approved");
    let f = &mut p["event_finding"];
    f["checkpoint"] = Value::Null;
    f["excluded"] = json!(0);
    f["exclusions"] = json!({});
    result
}

#[tokio::test]
async fn intraday_fee_boundary_preserves_paired_results_and_checks_the_net_sign_without_a_score() {
    // Repeat each pair once to fill lag 2. With just the first observation,
    // only the net sign can distinguish the verdicts. See docs/studies.md.
    let mut result = intraday_projection("100.0000000000000001");
    let positive = "1.000000000000000001000000000000000E-38";
    let reversed = "-0.02000000000000000002000000000000000";
    let negative = "-1.010101010101010100999897969594939E-40";
    let tiny_gain = "1.010101010101009998979695949392929E-54";
    let tiny_loss = "-1.010101010101010203040506070809111E-54";
    for (net, hit, baseline, score, rejected) in [
        (positive, "1", "0", "1", false),
        (reversed, "0", "1", "-1", true),
        (negative, "0", "0", "0", true),
        ("0", "0", "0", "0", true),
        ("0E-20", "0", "0", "0", true),
        (tiny_gain, "1", "0", "1", false),
        (tiny_loss, "0", "0", "0", true),
    ] {
        for n in [1, 2] {
            let f = &mut result["progress"]["event_finding"];
            f["evaluated"] = json!(n);
            f["mean_net_return"] = json!(net);
            f["hit_rate"] = json!(hit);
            f["baseline_rate"] = json!(baseline);
            f["joint_misses"] = json!(if hit == "0" && baseline == "0" { n } else { 0 });
            f["score"] = json!((n == 2).then_some(score));
            let verdicts = if rejected {
                ["rejected", "inconclusive"]
            } else {
                ["inconclusive", "rejected"]
            };
            result["progress"]["verdict"] = json!(verdicts[0]);
            check(&result, StatusCode::OK).await;
            result["progress"]["verdict"] = json!(verdicts[1]);
            check(&result, StatusCode::BAD_GATEWAY).await;
        }
    }
}

#[tokio::test]
async fn positive_rolling_score_cannot_override_a_nonpositive_aggregate_return() {
    // The rounded individual returns cancel in all three Finance samples.
    // With losses on the outside and gains in the middle, each lag-3
    // window has a paired advantage of one hit for three observations.
    let mut result = intraday_projection("7.0000000000000001");
    let f = &mut result["progress"]["event_finding"];
    f["chosen_lag"] = json!(3);
    f["at_boundary"] = json!(false);
    f["evaluated"] = json!(4);
    f["hit_rate"] = json!("0.5");
    f["baseline_rate"] = json!("0.5");
    f["score"] = json!("0.3333333333333333333333333333333333");
    for (net, verdict) in [
        ("1.101915831071513440342514760699997E-37", "inconclusive"),
        ("-3.656150094626820968512753056799472E-37", "rejected"),
        ("0", "rejected"),
    ] {
        result["progress"]["event_finding"]["mean_net_return"] = json!(net);
        result["progress"]["verdict"] = json!(verdict);
        check(&result, StatusCode::OK).await;
        result["progress"]["verdict"] = json!(if verdict == "rejected" {
            "inconclusive"
        } else {
            "rejected"
        });
        check(&result, StatusCode::BAD_GATEWAY).await;
    }
}

#[tokio::test]
async fn tiny_event_returns_still_require_bounded_decimal_text() {
    let mut item = report();
    for (value, status) in [
        (json!(format!("0.{}1", "0".repeat(39))), StatusCode::OK),
        (
            json!(format!("0.{}1", "0".repeat(40))),
            StatusCode::BAD_GATEWAY,
        ),
        (json!("1e-54"), StatusCode::BAD_GATEWAY),
        (json!(0), StatusCode::BAD_GATEWAY),
    ] {
        item["progress"]["event_finding"]["mean_net_return"] = value;
        check(&item, status).await;
    }
}

#[tokio::test]
async fn all_excluded_is_a_diagnostic_with_no_report_or_performance() {
    let sample = blocked();
    check(&sample, StatusCode::OK).await;
    let mut validation = sample.clone();
    validation["progress"]["attempts"] = json!(4);
    validation["progress"]["event_gaps"]["phase"] = json!("validation");
    validation["progress"]["event_gaps"]["evaluated"] = json!(1);
    check(&validation, StatusCode::OK).await;
    validation["progress"]["event_gaps"]["evaluated"] = json!(2);
    check(&validation, StatusCode::BAD_GATEWAY).await;
    for (k, v) in [
        ("phase", json!("private-location")),
        ("evaluated", json!(1)),
        ("excluded", json!(7)),
        ("exclusions", json!({"private-detail":8})),
        ("exclusions", json!({"overlap":8,"withdrawn":0})),
    ] {
        let mut changed = sample.clone();
        changed["progress"]["event_gaps"][k] = v;
        check(&changed, StatusCode::BAD_GATEWAY).await;
    }
    for (k, v) in [
        ("reason", json!("permission")),
        ("event_gaps", Value::Null),
        ("permission", json!("unknown")),
        ("status", json!("complete")),
        ("report", json!("a".repeat(64))),
        ("verdict", json!("simulation")),
        ("attempts", json!(4)),
        ("conflicts", json!(1)),
        ("accepted", json!([2, 3])),
        (
            "event_finding",
            report()["progress"]["event_finding"].clone(),
        ),
    ] {
        let mut changed = sample.clone();
        changed["progress"][k] = v;
        check(&changed, StatusCode::BAD_GATEWAY).await;
    }
}

#[test]
fn event_schemas_match_the_pinned_upstream() {
    let upstream: Value =
        serde_json::from_str(include_str!("../../../../openapi/finance.openapi.json")).unwrap();
    let browser = crate::openapi();
    for name in ["EventFinding", "EventGaps", "StudyProgress"] {
        let schema = &browser["components"]["schemas"][name];
        assert!(schema.is_object());
        assert_eq!(*schema, upstream["components"]["schemas"][name]);
    }
}

fn after_controls(mut item: Value, actions: &[&str]) -> Value {
    let history: Vec<_> = actions
        .iter()
        .enumerate()
        .map(|(index, action)| {
            item["state"] = match *action {
                "pause" => json!("paused"),
                "resume" => json!("active"),
                "cancel" => json!("cancelled"),
                "lower_budget" => {
                    item["attempt_limit"] = json!(0);
                    item["state"].clone()
                }
                _ => unreachable!(),
            };
            json!({"revision":index+1,"created":1_700_000_000,"action":action,"value":0})
        })
        .collect();
    item["actions"] = json!(history);
    item["revision"] = json!(actions.len());
    item["progress"]["revision"] = item["revision"].clone();
    item
}

fn diagnostic(mut item: Value, status: &str, reason: &str) -> Value {
    let p = &mut item["progress"];
    for key in ["finding", "event_finding", "event_gaps"] {
        p.as_object_mut().unwrap().remove(key);
    }
    p["status"] = json!(status);
    p["reason"] = json!(reason);
    p["report"] = json!("");
    p["verdict"] = json!("unknown");
    p["accepted"] = json!([]);
    p["duplicates"] = json!(0);
    p["conflicts"] = json!(u32::from(reason == "conflict"));
    if reason == "permission" {
        p["permission"] = json!("unknown");
    }
    item
}

async fn omitted(item: Value) {
    let mut without = item.clone();
    without.as_object_mut().unwrap().remove("progress");
    let peer = if item["plan"]["research_id"] == "demo" {
        report()
    } else {
        completed()
    };
    let upstream = json!({"items":[item,peer]});
    let web =
        Gateway::new(Router::new().route(STUDIES, get(move || async move { Json(upstream) })))
            .await;
    assert_eq!(web.get(STUDIES).await, json!({"items":[without,peer]}));
}

#[tokio::test]
async fn cancelled_journal_suppresses_relabelled_evidence_but_pause_keeps_verified_results() {
    for original in [report(), completed(), blocked()] {
        let paused = after_controls(original.clone(), &["pause"]);
        check(&paused, StatusCode::OK).await;
        let terminal = after_controls(original, &["pause", "cancel"]);
        omitted(terminal).await;
    }
    let cancelled = after_controls(report(), &["cancel"]);
    for (status, reason) in [
        ("cancelled", "cancelled"),
        ("review", "conflict"),
        ("blocked", "permission"),
    ] {
        check(
            &diagnostic(cancelled.clone(), status, reason),
            StatusCode::OK,
        )
        .await;
    }
    let stopped = diagnostic(cancelled.clone(), "cancelled", "cancelled");
    for (key, value) in [
        ("accepted", json!([2])),
        ("pending", json!([3])),
        ("duplicates", json!(1)),
        ("report", json!("a".repeat(64))),
        (
            "event_finding",
            report()["progress"]["event_finding"].clone(),
        ),
    ] {
        let mut invalid = stopped.clone();
        invalid["progress"][key] = value;
        omitted(invalid).await;
    }
    let paused = after_controls(report(), &["pause"]);
    for (status, reason) in [
        ("paused", "paused"),
        ("expired", "expired"),
        ("review", "conflict"),
        ("review", "divergence"),
        ("review", "unverified"),
        ("blocked", "permission"),
    ] {
        check(&diagnostic(paused.clone(), status, reason), StatusCode::OK).await;
    }
    omitted(diagnostic(paused, "running", "lease")).await;
    omitted(diagnostic(
        after_controls(report(), &["pause", "resume"]),
        "paused",
        "paused",
    ))
    .await;
    omitted(diagnostic(report(), "cancelled", "cancelled")).await;
}

#[tokio::test]
async fn a_bad_projection_cannot_hide_the_cancel_acknowledgement_or_replace_the_journal() {
    let bad = after_controls(report(), &["pause", "cancel"]);
    let mut expected = bad.clone();
    expected.as_object_mut().unwrap().remove("progress");
    let send =
        json!({"digest":bad["plan"]["digest"],"action":"cancel","expected_revision":1,"value":0});
    let web =
        Gateway::new(Router::new().route(STUDY_CONTROL, post(move || async move { Json(bad) })))
            .await;
    assert_eq!(
        web.json(
            web.admin(Request::post(STUDY_CONTROL)),
            send.clone(),
            StatusCode::OK
        )
        .await,
        expected
    );

    let mut invalid = expected;
    invalid["actions"][1]["action"] = json!("resume");
    let web = Gateway::new(
        Router::new().route(STUDY_CONTROL, post(move || async move { Json(invalid) })),
    )
    .await;
    web.json(
        web.admin(Request::post(STUDY_CONTROL)),
        send,
        StatusCode::BAD_GATEWAY,
    )
    .await;
}

#[tokio::test]
async fn zero_budget_hides_retagged_work_but_keeps_results_and_stop_acknowledgements() {
    for (status, reason) in [
        ("queued", "none"),
        ("running", "none"),
        ("running", "lease"),
    ] {
        let item = diagnostic(report(), status, reason);
        check(&item, StatusCode::OK).await;
        let limited = after_controls(item, &["lower_budget"]);
        omitted(limited.clone()).await;
        let mut expected = limited.clone();
        expected.as_object_mut().unwrap().remove("progress");
        let body = json!({"digest":limited["plan"]["digest"],"action":"lower_budget","expected_revision":0,"value":0});
        let web = Gateway::new(
            Router::new().route(STUDY_CONTROL, post(move || async move { Json(limited) })),
        )
        .await;
        assert_eq!(
            web.json(
                web.admin(Request::post(STUDY_CONTROL)),
                body,
                StatusCode::OK
            )
            .await,
            expected
        );
    }
    let controls = ["lower_budget", "pause", "resume"];
    for original in [report(), completed(), blocked()] {
        check(&after_controls(original, &controls), StatusCode::OK).await;
    }
    for (status, reason) in [
        ("blocked", "budget"),
        ("blocked", "ownership"),
        ("blocked", "permission"),
        ("review", "unverified"),
        ("review", "conflict"),
        ("expired", "expired"),
    ] {
        check(
            &after_controls(diagnostic(report(), status, reason), &controls),
            StatusCode::OK,
        )
        .await;
    }
}
