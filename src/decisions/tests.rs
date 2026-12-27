use super::*;
use serde_json::{Value, json};

const PLAN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

fn sma(offset: u64, target: &str) -> Value {
    json!({"kind": "sma_crossover", "signal": {
        "replay_offset": offset.to_string(), "source": "databento", "product": "xnas.itch",
        "channel": "trades", "instrument_id": "AAPL.XNAS", "epoch": "1", "seq": "18446744073709551615",
        "cursor": "1:42", "license": "local-research", "exchange_ts": "1767225600000000001",
        "first_available_ts": "1767225600000000002", "decision_ts": "1767225600000000003",
        "target_shares": target}})
}

fn bundle(offset: u64, target: &str) -> Value {
    json!({"kind": "strategy_bundle", "signal": {
        "replay_offset": offset.to_string(), "session": "2026-01-02", "signal_ts": "1767312000000000000",
        "recipe": "synthetic.momentum", "instrument_id": "AAPL.XNAS", "target_shares": target,
        "reason": null}})
}

fn page(items: Vec<Value>, next_cursor: Option<&str>) -> Value {
    json!({"schema_version": 1, "plan_sha256": PLAN,
        "access": {"license": "local-research", "record_local": true, "derive_non_display": true,
            "redistribute": false},
        "items": items, "next_cursor": next_cursor})
}

fn decoded(value: Value) -> models::DecisionSignalPage {
    serde_json::from_value(value).expect("generated finance model")
}

fn checked(value: Value, limit: u32) -> Result<Value, StatusCode> {
    checked_page(decoded(value), limit)
        .map(|page| serde_json::to_value(page).unwrap())
        .map_err(|fault| fault.status)
}

#[test]
fn exact_decimal_nanosecond_and_cursor_text_round_trip_unchanged() {
    let cursor = format!("{PLAN}@1");
    let body = page(
        vec![
            sma(0, "12.500000000000000001"),
            sma(1, "-0.000000000000000000000000001"),
        ],
        Some(&cursor),
    );
    let out = checked(body.clone(), 2).unwrap();
    assert_eq!(out, body);
    assert_eq!(
        out["items"][0]["signal"]["target_shares"],
        "12.500000000000000001"
    );
    assert_eq!(out["items"][0]["signal"]["seq"], "18446744073709551615");
    assert_eq!(
        out["items"][1]["signal"]["decision_ts"],
        "1767225600000000003"
    );

    let bundles = page(vec![bundle(7, "100")], None);
    assert_eq!(checked(bundles.clone(), 20).unwrap(), bundles);
}

#[test]
fn terminal_page_serializes_explicit_null_cursor_when_upstream_omits_it() {
    let mut body = page(vec![], None);
    body.as_object_mut().unwrap().remove("next_cursor");
    let out = checked(body, 20).unwrap();
    assert!(out.as_object().unwrap().contains_key("next_cursor"));
    assert_eq!(out["next_cursor"], Value::Null);
}

#[test]
fn inconsistent_upstream_pages_are_bad_gateway() {
    let foreign = format!("{}@1", "f".repeat(64));
    let valid_cursor = format!("{PLAN}@0");
    let mut cases = vec![
        // More items than requested.
        (page(vec![sma(0, "1"), sma(1, "1")], None), 1),
        // A cursor from a different plan, a bare plan and a cursor without items.
        (page(vec![sma(0, "1")], Some(&foreign)), 20),
        (page(vec![sma(0, "1")], Some(PLAN)), 20),
        (page(vec![], Some(&valid_cursor)), 20),
        // Mixed signal kinds in one publication.
        (page(vec![sma(0, "1"), bundle(1, "1")], None), 20),
        // Non-canonical or float-like quantities.
        (page(vec![sma(0, "1e3")], None), 20),
        (page(vec![sma(0, "01")], None), 20),
        (page(vec![sma(0, "1.")], None), 20),
        (page(vec![sma(0, &"1".repeat(29))], None), 20),
        (page(vec![bundle(0, "NaN")], None), 20),
    ];
    let mut overflow = sma(0, "1");
    overflow["signal"]["seq"] = json!("18446744073709551616");
    cases.push((page(vec![overflow], None), 20));
    let mut license = sma(0, "1");
    license["signal"]["license"] = json!("other");
    cases.push((page(vec![license], None), 20));
    let mut session = bundle(0, "1");
    session["signal"]["session"] = json!("2026-13-01");
    cases.push((page(vec![session], None), 20));
    for (field, value) in [
        ("schema_version", json!(2)),
        ("plan_sha256", json!(PLAN.to_uppercase())),
    ] {
        let mut body = page(vec![], None);
        body[field] = value;
        cases.push((body, 20));
    }
    for (field, value) in [
        ("redistribute", true),
        ("record_local", false),
        ("derive_non_display", false),
    ] {
        let mut body = page(vec![], None);
        body["access"][field] = json!(value);
        cases.push((body, 20));
    }
    for (index, (body, limit)) in cases.into_iter().enumerate() {
        assert_eq!(
            checked(body, limit),
            Err(StatusCode::BAD_GATEWAY),
            "case {index}"
        );
    }
}

#[test]
fn signal_query_bounds_match_finance() {
    let parse = |uri: &str| {
        let uri = uri.parse().unwrap();
        Query::<SignalQuery>::try_from_uri(&uri)
            .ok()
            .map(|Query(q)| q)
            .filter(SignalQuery::valid)
    };
    assert!(parse("/s").is_some());
    assert!(parse("/s?limit=1").is_some());
    assert!(parse("/s?limit=100").is_some());
    let max_after = format!("/s?after={}", "a".repeat(256));
    assert!(parse(&max_after).is_some());
    let long_after = format!("/s?after={}", "a".repeat(257));
    for bad in [
        "/s?limit=0",
        "/s?limit=101",
        "/s?limit=-1",
        "/s?after=",
        "/s?cursor=x",
        long_after.as_str(),
    ] {
        assert!(parse(bad).is_none(), "{bad}");
    }
}

#[test]
fn only_the_documented_publication_miss_stays_404() {
    let body = |code: &str| {
        serde_json::to_string(&json!({"error": {"code": code, "message": "fixture"}})).unwrap()
    };
    let fault = |status: StatusCode, content: String| {
        Fault::upstream(finance_client::apis::Error::<()>::ResponseError(
            finance_client::apis::ResponseContent {
                status,
                content,
                entity: None,
            },
        ))
    };
    let missing =
        not_published_or_invalid(fault(StatusCode::NOT_FOUND, body("decision_not_published")));
    assert_eq!(
        (missing.status, missing.code()),
        (StatusCode::NOT_FOUND, "decision_not_published")
    );
    let unknown = not_published_or_invalid(fault(StatusCode::NOT_FOUND, "not json".into()));
    assert_eq!(unknown.status, StatusCode::BAD_GATEWAY);
    let rejected = not_published_or_invalid(fault(
        StatusCode::BAD_REQUEST,
        body("invalid_decision_query"),
    ));
    assert_eq!(
        (rejected.status, rejected.code()),
        (StatusCode::BAD_REQUEST, "invalid_decision_query")
    );
}

#[test]
fn decimal_and_u64_text_helpers_follow_finance_patterns() {
    // Grouped by intent; each group stays on one line so the data guard does not read a column.
    let ok = ["0", "-0", "1", "-12.5"];
    let smallest = "0.000000000000000000000000001";
    let largest = "9999999999999999999999999999";
    for text in ok.into_iter().chain([smallest, largest]) {
        assert!(is_decimal_text(text), "{text}");
    }
    let signs = ["", "-", "+1"];
    let shapes = [".5", "1.", "00", "01.5", "1e3", " 1", "1_0"];
    let overflow = ["99999999999999999999999999999"];
    for text in signs.into_iter().chain(shapes).chain(overflow) {
        assert!(!is_decimal_text(text), "{text}");
    }
    for ok in ["0", "1", "18446744073709551615"] {
        assert!(is_u64_text(ok), "{ok}");
    }
    for bad in ["", "-1", "01", "18446744073709551616", "1.0", "+1"] {
        assert!(!is_u64_text(bad), "{bad}");
    }
}
