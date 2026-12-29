use super::*;

async fn response(path: &str, data: Value, upstream: StatusCode, expected: StatusCode) {
    let target = path.to_owned();
    let copy = data.clone();
    let web = Gateway::new(Router::new().route(
        path.split_once('?').unwrap().0,
        get(move |headers: HeaderMap, uri: Uri| async move {
            assert_finance_headers(&headers);
            assert_eq!(uri.to_string(), target);
            (upstream, Json(copy))
        }),
    ))
    .await;
    let result = web
        .json(web.admin(Request::get(path)), Value::Null, expected)
        .await;
    if expected == StatusCode::OK {
        assert_eq!(result, data);
    } else {
        assert!(!result.to_string().contains("PRIVATE"));
        assert!(result["error"]["code"].is_string());
    }
}

#[tokio::test]
async fn sparse_correlations_are_bound_to_both_axes_and_the_requested_digest() {
    let path = format!(
        "{CORRELATIONS}?corr_matrix_ref=fertile%3A%2F%2Ffactor_corr_matrix%2Fdemo%401%23sha256%3A{}&limit=2",
        "c".repeat(64)
    );
    let rows = json!([
        obj_ref("factor_panel", "panel/a", "1", 'a'),
        obj_ref("factor_definition", "panel/b", "1", 'b')
    ]);
    let page = json!({
        "corr_matrix_ref":obj_ref("factor_corr_matrix","demo","1",'c'),
        "column_start":0,"row_start":0,"columns": rows, "rows": rows,"factor_count":3,
        "cells":[{"row":0,"column":0,"correlation":"1.00"},{"row":0,"column":1,"correlation":"-0.99999999999999999999999999999999"}]
    });
    response(&path, page.clone(), StatusCode::OK, StatusCode::OK).await;
    for (pointer, mutant) in [
        (
            "/corr_matrix_ref/digest",
            json!(format!("sha256:{}", "d".repeat(64))),
        ),
        ("/columns/1", rows[0].clone()),
        ("/rows/0/id", json!("other")),
        ("/column_start", json!(1)),
        ("/cells/0/correlation", json!("0.99")),
        (
            "/cells/1/correlation",
            json!("-1.00000000000000000000000000000001"),
        ),
        ("/cells/1", page["cells"][0].clone()),
        ("/cells/1/column", json!(2)),
    ] {
        let mut changed = page.clone();
        *changed.pointer_mut(pointer).unwrap() = mutant;
        response(&path, changed, StatusCode::OK, StatusCode::BAD_GATEWAY).await;
    }
    let error = json!({"error":{"code":"PRIVATE","message":"PRIVATE","path":"PRIVATE"}});
    response(&path, error, StatusCode::FORBIDDEN, StatusCode::FORBIDDEN).await;
}

#[tokio::test]
async fn plan_pages_reject_filter_cursor_and_lineage_mismatch() {
    let cursor = "e".repeat(64);
    let path =
        format!("{STUDIES}?schema=research.v4&state=active&study_id=demo&limit=1&after={cursor}");
    let mut entry = build_v4_completed_entry(&sample_v4_spec("factor_mining"));
    let plan = &entry["plan"];
    let label = format!(
        "plans/{}/{}",
        plan["research_id"].as_str().unwrap(),
        plan["request_id"].as_str().unwrap()
    );
    entry["object_ref"] = json!({"kind":"study_plan","id":label,"version":plan["version"].to_string(),"digest":format!("sha256:{}",plan["digest"].as_str().unwrap())});
    entry["study_id"] = json!("demo");
    entry["round_number"] = json!(2);
    entry["parent_plan_digest"] = json!("c".repeat(64));
    entry["title"] = json!("试验");
    entry["hypothesis_summary"] = json!("独立验证");
    entry["stage_timestamps"] = json!([{"stage":"published","at":1764374000},{"stage":"verified_complete","at":1764374400}]);
    let page = json!({"items":[entry],"next_cursor":"f".repeat(64)});
    response(&path, page.clone(), StatusCode::OK, StatusCode::OK).await;
    for (pointer, mutant) in [
        ("/next_cursor", json!(cursor)),
        ("/items/0/study_id", json!("elsewhere")),
        (
            "/items/0/object_ref/digest",
            json!(format!("sha256:{}", "d".repeat(64))),
        ),
        (
            "/items/0/object_ref/id",
            entry["plan"]["research_id"].clone(),
        ),
        ("/items/0/title", json!("PRIVATE/host")),
        (
            "/items/0/parent_plan_digest",
            entry["plan"]["digest"].clone(),
        ),
        ("/items/0/stage_timestamps/1/at", json!(1764373000)),
        ("/items/0/stage_timestamps/1/stage", json!("published")),
    ] {
        let mut changed = page.clone();
        *changed.pointer_mut(pointer).unwrap() = mutant;
        response(&path, changed, StatusCode::OK, StatusCode::BAD_GATEWAY).await;
    }
}

#[tokio::test]
async fn trial_count_order_and_disposition_must_match_observed_evidence() {
    let mut entry = build_v4_completed_entry(&sample_v4_spec("factor_mining"));
    entry["progress"]["observed_trials"] = json!(4);
    let m = &mut entry["progress"]["matrix_finding"];
    let score = "0.0482500000000001";
    m["trial_score_histogram"] = json!([{"lower":score,"upper":score,"count":4}]);
    m["top_trials"] = json!(
        (1..=4)
            .map(|i| json!({"trial_index":i,"score":score,"parameters":{}}))
            .collect::<Vec<_>>()
    );
    entry["dispositions"] = json!([{"object_ref":m["emitted_refs"][0],"reviewed_at":1764374500,"status":"adopted_to_validation"}]);
    check_index(json!([entry]), StatusCode::OK).await;
    for (pointer, mutant) in [
        ("/progress/observed_trials", json!(3)),
        (
            "/progress/matrix_finding/trial_score_histogram/0/count",
            json!(5),
        ),
        (
            "/progress/matrix_finding/top_trials/1/trial_index",
            json!(1),
        ),
        (
            "/progress/matrix_finding/top_trials/0/score",
            json!(format!("0.{}", "5".repeat(81))),
        ),
        (
            "/progress/matrix_finding/top_trials/0/parameters",
            json!({"weights":"PRIVATE/host"}),
        ),
        ("/dispositions/0/status", json!("accepted")),
        (
            "/dispositions/0/object_ref/digest",
            json!(format!("sha256:{}", "7".repeat(64))),
        ),
    ] {
        let mut changed = entry.clone();
        *changed.pointer_mut(pointer).unwrap() = mutant;
        check_index(json!([changed]), StatusCode::BAD_GATEWAY).await;
    }
}

#[tokio::test]
async fn histogram_counts_bound_visible_rows_even_when_the_original_section_was_larger() {
    let mut page = sample_screener_response();
    let section = &mut page["items"][0]["universes"][0];
    section["histogram_bins"] = json!(
        (0..32)
            .map(|i| json!({"lower":i.to_string(),"upper":(i+1).to_string(),"count":1}))
            .collect::<Vec<_>>()
    );
    let path = format!("{FACTOR_SCREENER}?limit=1");
    response(&path, page.clone(), StatusCode::OK, StatusCode::OK).await;
    for (pointer, mutant) in [
        ("/histogram_bins/1/count", json!(0)),
        (
            "/histogram_bins/3/lower",
            json!("2.99999999999999999999999999999999"),
        ),
        ("/histogram_bins/3/upper", json!("3.9")),
        ("/histogram_bins/3/upper", json!("3")),
        (
            "/rows/0/value",
            json!("32.00000000000000000000000000000001"),
        ),
    ] {
        let mut changed = page.clone();
        *changed["items"][0]["universes"][0]
            .pointer_mut(pointer)
            .unwrap() = mutant;
        response(&path, changed, StatusCode::OK, StatusCode::BAD_GATEWAY).await;
    }
}

#[tokio::test]
async fn restricted_reads_keep_permission_errors_private() {
    let failure = json!({"error":{"code":"PRIVATE","message":"PRIVATE","path":"PRIVATE"}});
    for path in [
        "/api/v1/factors?limit=1",
        "/api/v1/factors/abc/evaluations?limit=1",
        "/api/v1/factors/abc/evaluations/report?version=1.0.0",
        "/api/v1/factors/screener?limit=1",
        "/api/v1/research/catalog?limit=1",
        "/api/v1/research/lineage?kind=factor_panel&id=abc&version=1",
    ] {
        response(
            path,
            failure.clone(),
            StatusCode::FORBIDDEN,
            StatusCode::FORBIDDEN,
        )
        .await;
    }
}
