//! Synthetic two-sided prints, constructed locally. No imported trade records.
use super::*;

const MATRIX: &str =
    "/api/v1/market/radar/heatmap?root=TEST&session_date=2025-12-15&zero_dte=true&center=12.125";
const DETAIL: &str = "/api/v1/market/radar/prints?root=TEST&session_date=2025-12-15&expiry=2025-12-15&strike=12.125&right=P";
const SUMMARY: &str =
    "/api/v1/market/radar/reconciliation?root=TEST&start=2025-12-01&end=2025-12-15";

fn granted() -> Value {
    json!({"source":"thetadata","product":"options","license":"synthetic","display_live":true,
        "record_local":true,"derive_non_display":true,"backup_personal_drive":false})
}
fn session() -> Value {
    let pairs:Vec<_>=["live_ordered","live_strict","live_inclusive","ordered_strict","ordered_inclusive","strict_inclusive"].iter().map(|p|
        json!({"pair":p,"base":1,"other":1,"matched":1,"conflicts":0,"quoted":1,"same_quote":1,"signed":1,"agreed":1,
            "premium":"9007199254740993.123","agreed_premium":"9007199254740993.123","agreement":"1","coverage":"1",
            "signed_rate":"1","quote_rate":"1","weighted":"1","max_weight":"1","effective":"1"})).collect();
    json!({"session_date":"2025-12-15","prior_date":"2025-12-12","business_date":"2025-12-12",
        "generated_ns":"1800000000000000000","pending":false,"multiplier":100,"sources":[],
        "released":false,"rejected":0,"contracts":4,"eligible":3,"positive_oi":3,"modelled":3,
        "spot":"12.1561","valuation_ms":36000000,"curve":[],"crossings":[],
        "trades":1,"live":1,"recovered":0,"missing":0,"corrections":0,"conflicts":0,"same_ms":0,
        "unstable":0,"signed":1,"unusual":1,"comparisons":pairs})
}
fn cell() -> Value {
    json!({"expiry":"2025-12-15","strike":"12.125","right":"P","last_trade":"2025-12-15","oi":"0",
        "previous":"11","change":"-11","oi_ns":"1800000000000000000","publication_ms":21600000,
        "volume":"100","tape_volume":"100","unknown":"0","dealer":"-50","buy":"10000.07","sell":"0","premium":"10000.07"})
}
fn matrix() -> Value {
    let mut s = session();
    s["curve"] =
        json!([{"spot":"12","net":"-7"},{"spot":"12.125","net":"0"},{"spot":"13","net":"9"}]);
    s["crossings"] = json!([{"lower_spot":"12.125","upper_spot":"12.125"}]);
    json!({"root":"TEST","session_date":"2025-12-15","access":granted(),"report":s,
        "pending":false,"strike_count":1,"strike_offset":0,"expiry_count":1,"expiry_offset":0,
        "strikes":["12.125"],"expiries":["2025-12-15"],"cells":[cell()]})
}
fn prints() -> Value {
    let live = json!({"price":"1.000007","size":"100","available_ns":"1800000000000000022",
        "side":"buy","bid":"1.000001","ask":"1.000009","quote_ms":34200022,"bid_size":"1","ask_size":"4",
        "trade_order":"11","quote_order":"10","stream_start_ns":"1800000000000000000","dealer":"-50"});
    json!({"root":"TEST","session_date":"2025-12-15","access":granted(),
        "pending":false,"expiry":"2025-12-15","strike":"12.125","right":"P","unusual":false,
        "rows":[{"ms":34200022,"expiry":"2025-12-15","strike":"12.125","right":"P","sequence":"-9007199254740993",
            "exchange":1,"condition":18,"live":live,"unusual":false,"quality":"ordered"}],
        "minutes":[{"minute":570,"flow":{"volume":"100","unknown":"0","dealer":"-50"}}],
        "history":[{"session_date":"2025-12-15","pending":false,"cell":cell()}],
        "observed":{"first":"2025-09-11","last":"2025-12-15","days":20,"flow_days":3,"pending_days":0,
            "volume":"121","unknown":"10","dealer":"-44.5"}})
}
fn summary() -> Value {
    json!({"root":"TEST","start":"2025-12-01","end":"2025-12-15","access":granted(),"sessions":[session()]})
}

#[tokio::test]
async fn exact_options_private_pages_and_denominators() {
    let mut denied = summary();
    denied["access"]["backup_personal_drive"] = true.into();
    let fixture = Fixture::start(vec![
        Exchange::ok(MATRIX.into(), matrix()),
        Exchange::ok(DETAIL.into(), prints()),
        Exchange::ok(SUMMARY.into(), summary()),
        Exchange::ok(SUMMARY.into(), denied),
    ])
    .await;
    assert_eq!(fixture.get_json(MATRIX, StatusCode::OK).await, matrix());
    assert_eq!(fixture.get_json(DETAIL, StatusCode::OK).await, prints());
    assert_eq!(fixture.get_json(SUMMARY, StatusCode::OK).await, summary());
    fixture.get_json(SUMMARY, StatusCode::FORBIDDEN).await;
    fixture.upstream_expectations_met();
}

#[tokio::test]
async fn heatmap_keeps_eod_separate_from_tape_and_rejects_a_switched_volume() {
    let mut both = matrix();
    both["cells"][0]["eod_volume"] = json!("117");
    let mut eod = matrix();
    eod["cells"][0] = json!({"expiry":"2025-12-15","strike":"12.125",
        "right":"P","last_trade":"2025-12-15","eod_volume":"117"});
    let mut mixed = both.clone();
    mixed["cells"][0]["volume"] = json!("117");
    let f = Fixture::start(vec![
        Exchange::ok(MATRIX.into(), both.clone()),
        Exchange::ok(MATRIX.into(), eod.clone()),
        Exchange::ok(MATRIX.into(), mixed),
    ])
    .await;
    assert_eq!(f.get_json(MATRIX, StatusCode::OK).await, both);
    assert_eq!(f.get_json(MATRIX, StatusCode::OK).await, eod);
    f.get_json(MATRIX, StatusCode::BAD_GATEWAY).await;
    f.upstream_expectations_met();
}

#[tokio::test]
async fn previous_only_gaps_do_not_count_as_observed_sessions() {
    let mut page = prints();
    let contract =
        json!({"expiry":"2025-12-15","strike":"12.125","right":"P","last_trade":"2025-12-15"});
    let mut prior = contract.clone();
    prior["oi"] = json!("0");
    prior["oi_ns"] = json!("1800000000000000000");
    prior["publication_ms"] = json!(21600000);
    let mut gap = contract;
    gap["previous"] = json!("0");
    page["rows"] = json!([]);
    page["minutes"] = json!([]);
    page["history"] = json!([
        {"session_date":"2025-12-12","pending":false,"cell":prior},
        {"session_date":"2025-12-15","pending":true,"cell":gap}
    ]);
    page["observed"] = json!({"first":"2025-12-12","last":"2025-12-12","days":1,
        "flow_days":0,"pending_days":0});
    let mut only_gap = page.clone();
    only_gap["history"] = json!([page["history"][1]]);
    only_gap.as_object_mut().unwrap().remove("observed");
    let mut undercount = page.clone();
    undercount["history"][1]["cell"] = prior;
    undercount["observed"]["last"] = json!("2025-12-15");
    let mut missing = page.clone();
    missing.as_object_mut().unwrap().remove("observed");
    let f = Fixture::start(vec![
        Exchange::ok(DETAIL.into(), page.clone()),
        Exchange::ok(DETAIL.into(), only_gap.clone()),
        Exchange::ok(DETAIL.into(), undercount),
        Exchange::ok(DETAIL.into(), missing),
    ])
    .await;
    assert_eq!(f.get_json(DETAIL, StatusCode::OK).await, page);
    assert_eq!(f.get_json(DETAIL, StatusCode::OK).await, only_gap);
    f.get_json(DETAIL, StatusCode::BAD_GATEWAY).await;
    f.get_json(DETAIL, StatusCode::BAD_GATEWAY).await;
    f.upstream_expectations_met();
}

#[tokio::test]
async fn wrong_book_clock_contract_and_flip_are_blocked() {
    let variants = [
        (MATRIX, matrix(), "/root", json!("OTHER")),
        (MATRIX, matrix(), "/cells/0/change", json!("0")),
        (
            MATRIX,
            matrix(),
            "/report/crossings/0/lower_spot",
            json!("12"),
        ),
        (MATRIX, matrix(), "/cells/0/oi", json!("0.0")),
        (MATRIX, matrix(), "/cells/0/last_trade", json!("2025-12-14")),
        (DETAIL, prints(), "/rows/0/strike", json!("12.126")),
        (DETAIL, prints(), "/rows/0/live/quote_ms", json!(34200023)),
        (DETAIL, prints(), "/rows/0/live/quote_order", json!("12")),
        (DETAIL, prints(), "/rows/0/live/price", json!("1e5")),
        (DETAIL, prints(), "/rows/0/live/price", json!("1.000006")),
        (DETAIL, prints(), "/rows/0/live/dealer", json!("-99")),
        (DETAIL, prints(), "/right", json!("C")),
        (DETAIL, prints(), "/rows/0/live/side", json!("sell")),
        (DETAIL, prints(), "/observed/last", json!("2025-12-16")),
        (
            SUMMARY,
            summary(),
            "/sessions/0/comparisons/0/matched",
            json!(0),
        ),
        (
            SUMMARY,
            summary(),
            "/sessions/0/comparisons/1/weighted",
            json!("0"),
        ),
        (SUMMARY, summary(), "/sessions/0/live", json!(0)),
    ];
    let paths: Vec<_> = variants.iter().map(|(path, ..)| *path).collect();
    let f = Fixture::start(
        variants
            .into_iter()
            .map(|(path, mut body, pointer, value)| {
                *body.pointer_mut(pointer).unwrap() = value;
                Exchange::ok(path.into(), body)
            })
            .collect(),
    )
    .await;
    for path in paths {
        f.get_json(path, StatusCode::BAD_GATEWAY).await;
    }
    f.upstream_expectations_met();
}

#[tokio::test]
async fn invalid_history_queries_do_not_reach_a_source() {
    let gateway = Gateway::new("http://127.0.0.1:1".into());
    for tail in [
        "heatmap?root=TEST&session_date=2025-01-10&strike_offset=1&center=5",
        "heatmap?root=DU012&session_date=2025-01-10",
        "heatmap?root=TEST&session_date=2025-01-10&option=secret",
        "prints?root=TEST&session_date=2025-01-10&right=P",
        "prints?root=TEST&session_date=2025-01-10",
        "prints?root=TEST&session_date=2025-01-10&unusual=true&before=20250109.0.11",
        "reconciliation?root=TEST&start=2025-01-01&end=2025-04-01",
    ] {
        gateway
            .get_json(
                &format!("/api/v1/market/radar/{tail}"),
                StatusCode::BAD_REQUEST,
            )
            .await;
    }
}

#[test]
fn research_routes_are_admin_only() {
    let spec = crate::openapi();
    let doc = serde_json::to_value(spec).unwrap();
    for (url, schema) in [
        (MATRIX, "OptionHeatmap"),
        (DETAIL, "OptionPrintPage"),
        (SUMMARY, "OptionReconciliation"),
    ] {
        let op = &doc["paths"][url.split('?').next().unwrap()]["get"];
        assert_eq!(
            op["security"],
            json!([{"adminBearer":[]},{"adminSession":[]}])
        );
        assert_eq!(
            op["responses"]["200"]["content"]["application/json"]["schema"]["$ref"],
            format!("#/components/schemas/{schema}")
        );
    }
}
