use super::*;
use serde_json::json;
use std::{hint::black_box, time::Instant};

/// Time only validation, excluding construction and JSON decoding.
#[test]
fn full_interest_window() {
    let query: InterestQuery = serde_json::from_value(json!({"underlying_con_id": 101})).unwrap();
    let mark = json!({"observed_at":"2025-03-10T13:31:00Z", "value":"9007199254740993"});
    let old = json!({"observed_at":"2025-03-07T14:32:00Z", "value":"9007199254740994"});
    let size = 2048;
    let contracts: Vec<_> = (1..=size)
        .map(|id| {
            json!({
                "con_id":id, "strike":"100.00", "multiplier":"100",
                "right":if id % 2 == 0 { "call" } else { "put" },
                "current":mark, "previous":old
            })
        })
        .collect();
    let change = json!({"matched_contracts":size, "calls":"-1024", "puts":"-1024"});
    let day = |date: &str, receipt: &serde_json::Value, change: serde_json::Value| {
        let total =
            (receipt["value"].as_str().unwrap().parse::<u128>().unwrap() * 1024).to_string();
        json!({
            "session_date":date, "candidate_contracts":size, "discovery_complete":true,
            "truncated":false, "points":[{"minute":570, "observed_at":receipt["observed_at"],
            "observed_contracts":size, "calls":total, "puts":total, "change":change}]
        })
    };
    let window: InterestWindow = serde_json::from_value(json!({
        "as_of":"2025-03-10T13:32:00Z", "started_at":"2025-03-07T12:00:00Z",
        "market_date":"2025-03-10", "retained_from":"2025-03-04", "bucket_minutes":5,
        "phase":"online", "underlyings":[], "underlying_con_id":101, "expiry":"2025-03-10",
        "available_expiries":["2025-03-10"], "available_dates":["2025-03-07","2025-03-10"],
        "current":day("2025-03-10",&mark,change.clone()),
        "previous":day("2025-03-07",&old,serde_json::Value::Null),
        "latest_change":change, "contracts":contracts
    }))
    .unwrap();

    assert!(query.matches(&window));
    let mut samples = [std::time::Duration::ZERO; 5];
    for sample in &mut samples {
        let start = Instant::now();
        assert!(query.matches(black_box(&window)));
        *sample = start.elapsed();
    }
    samples.sort_unstable();
    println!("{size} contracts, median wall time {:?}", samples[2]);
}
