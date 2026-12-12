//! Generate authorized and denied policies and closed bars for a fictitious instrument.
use chrono::{DateTime, Utc};
use serde_json::{Value, json};

pub(super) fn policy(derive: bool) -> Value {
    json!({"source":"synthetic", "product":"test", "license":"synthetic-license", "display_live":true,
        "record_local":true, "derive_non_display":derive, "backup_personal_drive":false})
}

pub(super) fn wal_row(position: usize, opened: DateTime<Utc>, close: &str, volume: &str) -> Value {
    let time = opened.timestamp_nanos_opt().unwrap().to_string();
    let closed = (opened + chrono::TimeDelta::minutes(1))
        .timestamp_nanos_opt()
        .unwrap()
        .to_string();
    json!({"position":position.to_string(),"generation":"1","event":{
        "asset_kind":"stock","channel":"bars-1m","cursor":position.to_string(),"epoch":"1",
        "exchange_ts":closed,"first_available_ts":closed,"instrument_id":"TEST.SYNTH","license":"synthetic-license",
        "product":"test","receive_ts":closed,"revision":"0","schema_version":"1.0","seq":position.to_string(),
        "source":"synthetic","venue":"SYNTH","kind":"bar_closed",
        "payload":{"close":close,"high":close,"low":close,"open":close,"open_ts":time,"volume":volume}
    }})
}
