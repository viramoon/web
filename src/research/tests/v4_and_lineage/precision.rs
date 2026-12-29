use super::*;

async fn screener_response(data: Value, query: &str, status: StatusCode) {
    let expected = data.clone();
    let target = format!("{FACTOR_SCREENER}{query}");
    let web = Gateway::new(Router::new().route(
        FACTOR_SCREENER,
        get(move |headers: HeaderMap, uri: Uri| async move {
            assert_finance_headers(&headers);
            assert_eq!(uri.to_string(), target);
            Json(data)
        }),
    ))
    .await;
    let path = format!("{FACTOR_SCREENER}{query}");
    let response = web
        .json(web.admin(Request::get(path)), Value::Null, status)
        .await;
    if status == StatusCode::OK {
        assert_eq!(response, expected);
    } else {
        assert_eq!(response["error"]["code"], "finance_invalid_response");
        assert!(!response.to_string().contains("PRIVATE"));
    }
}

#[tokio::test]
async fn ranked_sections_keep_full_research_precision_and_reject_false_ranges() {
    let mut page = sample_screener_response();
    let item = &mut page["items"][0];
    item["rank_ic"] = json!("-0.99999999999999999999999999999999");
    item["max_pairwise_corr"] = json!("1.00000000000000000000000000000000");
    item["coverage_ratio"] = json!("0.00000000000000000000000000000001");
    item["turnover"] = json!("-0.0000");
    item["title"] = json!("多时钟有效性");
    item["universes"][0]["rows"][0]["value"] =
        json!(format!("-{}.{}", "9".repeat(48), "9".repeat(32)));
    item["universes"][0]["rows"][0]["percentile"] = json!("99.99999999999999999999999999999999");
    screener_response(page.clone(), "", StatusCode::OK).await;
    for (pointer, mutant) in [
        ("/turnover", json!("-0.00000000000000000000000000000001")),
        ("/rank_ic", json!("-1.00000000000000000000000000000001")),
        (
            "/max_pairwise_corr",
            json!("1.00000000000000000000000000000001"),
        ),
        (
            "/coverage_ratio",
            json!("1.00000000000000000000000000000001"),
        ),
        (
            "/coverage_ratio",
            json!("0.000000000000000000000000000000001"),
        ),
        ("/icir", json!("9".repeat(49))),
        ("/title", json!("DU1 PRIVATE")),
        ("/title", json!("torch.load(PRIVATE)")),
        ("/title", json!("标题\u{202e}PRIVATE")),
        ("/universes/0/label", json!("file/PRIVATE")),
        (
            "/universes/0/rows/0/percentile",
            json!("100.00000000000000000000000000000001"),
        ),
        ("/access/expires_at_ns", json!(1)),
        ("/access/display_allowed", json!(false)),
        ("/access/revoked", json!(true)),
    ] {
        let mut bad = page.clone();
        *bad["items"][0].pointer_mut(pointer).unwrap() = mutant;
        screener_response(bad, "", StatusCode::BAD_GATEWAY).await;
    }
}

#[tokio::test]
async fn screener_continuation_uses_the_last_item_and_disambiguates_tied_kinds() {
    let mut page = sample_screener_response();
    page["items"][0]["object_ref"]["kind"] = json!("factor_panel");
    let base = "1@alpha/mom_20d@1.0.0";
    let after = "?after=1%40alpha%2Fmom_20d%401.0.0%40factor_definition";
    screener_response(page.clone(), after, StatusCode::OK).await;
    // Legacy three-part cursors already consumed both kinds.
    screener_response(
        page.clone(),
        "?after=1%40alpha%2Fmom_20d%401.0.0",
        StatusCode::BAD_GATEWAY,
    )
    .await;
    for (cursor, status) in [
        (base.to_owned(), StatusCode::OK),
        (format!("{base}@factor_panel"), StatusCode::OK),
        (format!("{base}@factor_definition"), StatusCode::BAD_GATEWAY),
        ("1@other@1.0.0".to_owned(), StatusCode::BAD_GATEWAY),
    ] {
        page["next_cursor"] = json!(cursor);
        screener_response(page.clone(), "?limit=1", status).await;
    }
    let mut unsorted = sample_screener_response();
    unsorted["items"] = json!([page["items"][0], unsorted["items"][0]]);
    screener_response(unsorted, "", StatusCode::BAD_GATEWAY).await;
}

#[tokio::test]
async fn exact_v4_headline_values_have_a_distinct_18_plus_16_budget() {
    let mut spec = sample_v4_spec("factor_mining");
    spec["objective"]["min_accept_threshold"] = json!("-999999999999999999.9999999999999999");
    let mut entry = build_v4_completed_entry(&spec);
    let finding = &mut entry["progress"]["matrix_finding"];
    finding["net_return"] = json!("999999999999999999.9999999999999999");
    finding["turnover"] = json!("333333333333333333.1234567890123456");
    check_index(json!([entry]), StatusCode::OK).await;
    for bad in [
        "-0.00".to_owned(),
        format!("1.{}1", "0".repeat(16)),
        format!("1{}", "0".repeat(18)),
        "1E-20".to_owned(),
    ] {
        let mut broken = entry.clone();
        broken["progress"]["matrix_finding"]["net_return"] = json!(bad);
        check_index(json!([broken]), StatusCode::BAD_GATEWAY).await;
    }
}
