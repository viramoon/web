use super::*;
use crate::{auth::WriteAccess, config::Settings, database::Database, finance::Finance, router};
use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use serde_json::{Value, json};
use std::{
    fs::{self, FileTimes},
    io::Write,
    os::unix::fs::symlink,
    path::PathBuf,
    sync::Arc,
    time::{Duration, SystemTime},
};
use tower::ServiceExt;

const FULL: &str = "20261127T030000.000002Z";
const HOURLY: &str = "20261127T040000.123456Z";

fn utc(value: &str) -> DateTime<Utc> {
    value.parse().unwrap()
}

fn write(path: &Path, data: Value) {
    fs::write(path, serde_json::to_vec(&data).unwrap()).unwrap();
}

fn backup_fixture(degraded: bool) -> Value {
    // Synthetic producer IDs use repeated hexadecimal digits. Times represent invented UTC points.
    json!({
        "remote_id": "a".repeat(64), "full": FULL, "hourly": HOURLY, "last_point": HOURLY,
        "degraded": degraded, "unrecognized": "synthetic-extra-value"
    })
}

#[test]
fn t2b_cache_retains_verified_head_and_separates_observation_and_restore_times() {
    let directory = tempfile::tempdir_in("/tmp").unwrap();
    let state = directory.path().join("backup-remote-status.json");
    let restore = directory.path().join("backup-remote-restore.json");
    let config = OpsConfig {
        backup_status_file: Some(state.clone()),
        backup_restore_file: Some(restore.clone()),
        ..Default::default()
    };
    let now = utc("2026-11-27T04:35:00Z");
    write(&state, backup_fixture(false));
    write(
        &restore,
        json!({
            "remote_id": "a".repeat(64), "point": {"id": FULL, "sha256": "b".repeat(64)},
            "restored_at": "20261127T041500.000000Z"
        }),
    );

    let read = |observed: &str| {
        let mtime = SystemTime::from(utc(observed));
        fs::File::open(&state)
            .unwrap()
            .set_times(FileTimes::new().set_modified(mtime))
            .unwrap();
        serde_json::to_value(backup::BackupStatus::read(&config, now)).unwrap()
    };
    let healthy = read("2026-11-27T04:01:00Z");
    assert_eq!(healthy["state"], "healthy");
    assert_eq!(healthy["alert"], false);
    assert_eq!(healthy["age_seconds"], 2099);
    assert_eq!(healthy["last_recoverable_point"], HOURLY);
    assert_eq!(
        healthy["last_recoverable_at"],
        "2026-11-27T04:00:00.123456Z"
    );
    assert_eq!(healthy["last_full_at"], "2026-11-27T03:00:00.000002Z");
    assert_eq!(healthy["last_hourly_at"], "2026-11-27T04:00:00.123456Z");
    assert_eq!(healthy["observed_at"], "2026-11-27T04:01:00Z");
    assert_eq!(
        healthy["last_isolated_restore"],
        json!({
            "point": FULL, "recoverable_at": "2026-11-27T03:00:00.000002Z",
            "restored_at": "2026-11-27T04:15:00Z"
        })
    );
    let serialized = healthy.to_string();
    assert!(!serialized.contains("synthetic-extra-value"));
    assert!(!serialized.contains(&"a".repeat(64)));
    assert!(!serialized.contains(&"b".repeat(64)));

    write(&state, backup_fixture(true));
    let degraded = read("2026-11-27T04:30:00Z");
    assert_eq!(degraded["state"], "degraded");
    assert_eq!(degraded["alert"], true);
    assert_eq!(degraded["degraded"], true);
    assert_eq!(degraded["last_recoverable_point"], HOURLY);
    assert_eq!(degraded["observed_at"], "2026-11-27T04:30:00Z");

    write(
        &restore,
        json!({
            "remote_id": "c".repeat(64), "point": {"id": FULL, "sha256": "b".repeat(64)},
            "restored_at": "20261127T041500.000000Z"
        }),
    );
    assert!(read("2026-11-27T04:30:00Z")["last_isolated_restore"].is_null());
}

#[test]
fn backup_disabled_missing_overdue_and_invalid_are_distinguishable() {
    let directory = tempfile::tempdir_in("/tmp").unwrap();
    let state = directory.path().join("backup-remote-status.json");
    let config = OpsConfig {
        backup_status_file: Some(state.clone()),
        ..Default::default()
    };
    let now = utc("2026-11-27T05:00:00.123457Z");
    let value =
        |config: &OpsConfig| serde_json::to_value(backup::BackupStatus::read(config, now)).unwrap();
    let disabled = value(&OpsConfig::default());
    assert_eq!(disabled["state"], "disabled");
    assert_eq!(disabled["alert"], false);
    let missing = value(&config);
    assert_eq!(missing["state"], "unavailable");
    assert_eq!(missing["alert"], true);
    assert!(missing["observed_at"].is_null());

    write(&state, json!({ "remote_id": "a".repeat(64) }));
    assert_eq!(value(&config)["state"], "no_verified_point");
    assert_eq!(value(&config)["alert"], true);

    write(&state, backup_fixture(false));
    let overdue = value(&config);
    assert_eq!(overdue["state"], "degraded");
    assert_eq!(overdue["alert"], true);
    assert_eq!(overdue["degraded"], false);
    assert_eq!(overdue["age_seconds"], 3600);
    let exactly_at_threshold = serde_json::to_value(backup::BackupStatus::read(
        &config,
        utc("2026-11-27T05:00:00.123456Z"),
    ))
    .unwrap();
    assert_eq!(exactly_at_threshold["alert"], false);

    let mut invalid = backup_fixture(false);
    invalid["last_point"] = json!(FULL);
    write(&state, invalid);
    assert_eq!(value(&config)["state"], "unavailable");
    fs::rename(&state, state.with_extension("moved")).unwrap();
    symlink(state.with_extension("moved"), &state).unwrap();
    assert_eq!(value(&config)["state"], "unavailable");
}

const PARENT: &str = "20261127T033000.000001Z";

fn sha_key(point: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(b"fertile-age-point-v1\0");
    hasher.update(point.as_bytes());
    format!("{:x}", hasher.finalize())
}

fn covered_fixture() -> Value {
    // Synthetic profile, target and copy identities use repeated hexadecimal digits.
    let mut state = backup_fixture(false);
    state["profile"] = json!("d".repeat(64));
    state["coverage"] = json!({
        "instance_id": "e".repeat(64), "full": FULL, "hourly": HOURLY,
        "hourly_parents": [PARENT]
    });
    state["disaster"] = json!({
        "point": HOURLY, "copy_id": "f".repeat(64), "instance_id": "e".repeat(64),
        "scope": "d".repeat(64), "verified_at": "20261127T041000.000000Z",
        "records": {
            sha_key(FULL): "1".repeat(64), sha_key(PARENT): "2".repeat(64),
            sha_key(HOURLY): "3".repeat(64)
        }
    });
    state
}

#[test]
fn backup_status_reports_coverage_and_disaster_point_without_identities() {
    let directory = tempfile::tempdir_in("/tmp").unwrap();
    let state = directory.path().join("backup-remote-status.json");
    let config = OpsConfig {
        backup_status_file: Some(state.clone()),
        ..Default::default()
    };
    let now = utc("2026-11-27T04:35:00Z");
    let read = || serde_json::to_value(backup::BackupStatus::read(&config, now)).unwrap();

    write(&state, covered_fixture());
    let status = read();
    assert_eq!(status["state"], "healthy");
    assert_eq!(
        status["coverage"],
        json!({
            "status": "observed", "current_recoverable_point": HOURLY,
            "current_recoverable_at": "2026-11-27T04:00:00.123456Z",
            "current_full_at": "2026-11-27T03:00:00.000002Z",
            "current_hourly_at": "2026-11-27T04:00:00.123456Z",
            "hourly_chain_length": 2, "age_seconds": 2099, "alert": false
        })
    );
    assert_eq!(
        status["disaster_recovery"],
        json!({
            "point": HOURLY, "recoverable_at": "2026-11-27T04:00:00.123456Z",
            "verified_at": "2026-11-27T04:10:00Z", "age_seconds": 2099,
            "chain_records": 3, "alert": false
        })
    );
    let serialized = status.to_string();
    for identity in ["a", "d", "e", "f", "1", "2", "3"] {
        assert!(!serialized.contains(&identity.repeat(64)), "{identity}");
    }
    assert!(!serialized.contains(&sha_key(HOURLY)));

    // Overdue and degraded producer observations raise both alerts.
    let late = serde_json::to_value(backup::BackupStatus::read(
        &config,
        utc("2026-11-27T05:30:00Z"),
    ))
    .unwrap();
    assert_eq!(late["coverage"]["alert"], true);
    assert_eq!(late["disaster_recovery"]["alert"], true);
    let mut degraded = covered_fixture();
    degraded["degraded"] = json!(true);
    write(&state, degraded);
    assert_eq!(read()["disaster_recovery"]["alert"], true);
    assert_eq!(read()["coverage"]["alert"], true);

    // An older producer without a target binding reports legacy coverage and no disaster point.
    write(&state, backup_fixture(false));
    let legacy = read();
    assert_eq!(legacy["state"], "healthy");
    assert_eq!(legacy["coverage"]["status"], "legacy");
    assert!(legacy["coverage"]["current_recoverable_point"].is_null());
    assert_eq!(legacy["coverage"]["alert"], true);
    assert!(legacy["disaster_recovery"].is_null());
    let mut unbound = covered_fixture();
    unbound["coverage"]
        .as_object_mut()
        .unwrap()
        .remove("hourly_parents");
    write(&state, unbound);
    assert_eq!(read()["coverage"]["status"], "legacy");
    write(
        &state,
        json!({ "remote_id": "a".repeat(64), "profile": "d".repeat(64) }),
    );
    assert_eq!(read()["coverage"]["status"], "missing");

    // Inconsistent disaster observations are hidden without hiding the recovery status.
    let mut cases = Vec::new();
    for (field, value) in [
        ("instance_id", json!("9".repeat(64))),
        ("scope", json!("9".repeat(64))),
        ("copy_id", json!("not-a-digest")),
        ("verified_at", json!("20261127T035959.000000Z")),
        ("verified_at", json!("20261127T050000.000000Z")),
        ("point", json!("2026-11-27T04:00:00Z")),
        ("records", json!({ sha_key(FULL): "1".repeat(64) })),
        ("records", json!({ sha_key(HOURLY): "NOT-HEX" })),
    ] {
        let mut state = covered_fixture();
        state["disaster"][field] = value;
        cases.push(state);
    }
    let mut parents = covered_fixture();
    parents["coverage"]["hourly_parents"] = json!([HOURLY]);
    cases.push(parents);
    for (index, case) in cases.into_iter().enumerate() {
        write(&state, case);
        let status = read();
        assert_eq!(status["state"], "healthy", "case {index}");
        assert!(status["disaster_recovery"].is_null(), "case {index}");
    }

    // A long hourly chain beyond the former 16 KiB limit stays readable.
    let mut long = covered_fixture();
    let parents = (0..400)
        .map(|minute| format!("20261126T{:02}{:02}00.000000Z", minute / 60, minute % 60))
        .collect::<Vec<_>>();
    let records = parents
        .iter()
        .map(String::as_str)
        .chain([FULL, HOURLY])
        .map(|point| (sha_key(point), json!("4".repeat(64))))
        .collect::<serde_json::Map<_, _>>();
    long["coverage"]["hourly_parents"] = json!(parents);
    long["disaster"]["records"] = Value::Object(records);
    let bytes = serde_json::to_vec(&long).unwrap();
    assert!(bytes.len() > 16 * 1024);
    write(&state, long);
    let status = read();
    assert_eq!(status["coverage"]["hourly_chain_length"], 401);
    assert_eq!(status["disaster_recovery"]["chain_records"], 402);
}

fn quality_fixture() -> Value {
    // Take a fixed UTC-nanosecond boundary and offset it by one tick. Every source, symbol,
    // recovery category and position below is generated for this test, without market payloads.
    let tick = 1_790_000_000_000_000_000_u64;
    json!({
        "version": 1,
        "observed_at": "2026-11-27T04:30:00Z",
        "streams": [
            {
                "source": "fixture", "product": "trades", "license": "synthetic",
                "watermarks": {
                    "source_latest": {
                        "channel": "trades", "instrument_id": "SYNTH.OTHER", "epoch": "1",
                        "seq": "9007199254740995", "exchange_ts": null, "receive_ts": tick.to_string()
                    },
                    "local_durable": "9007199254740995", "projected": "9007199254740993", "remote_verified": null
                },
                "reports": [
                    {
                        "channel": "trades", "instrument_id": "SYNTH.OTHER",
                        "from_ts": tick.to_string(), "to_ts": tick.to_string(),
                        "cause": "disconnected", "outcome": "tick_backfilled", "count": "9007199254740997"
                    },
                    {
                        "channel": "trades", "instrument_id": "SYNTH.OTHER",
                        "from_ts": (tick + 1).to_string(), "to_ts": (tick + 1).to_string(),
                        "cause": "rotation", "outcome": null, "count": null
                    }
                ]
            },
            {
                "source": "fixture", "product": "book", "license": "synthetic",
                "watermarks": null,
                "reports": [{
                    "channel": "depth", "instrument_id": "SYNTH.OTHER",
                    "from_ts": u64::MAX.to_string(), "to_ts": u64::MAX.to_string(),
                    "cause": "source_gap", "outcome": "history_unrecoverable", "count": null
                }]
            }
        ]
    })
}

#[test]
fn quality_adapts_f3_categories_watermarks_paging_and_exact_boundaries() {
    let directory = tempfile::tempdir_in("/tmp").unwrap();
    let quality = directory.path().join("quality.json");
    let config = OpsConfig {
        quality_status_file: Some(quality.clone()),
        ..Default::default()
    };
    write(&quality, quality_fixture());
    let page = |query| {
        serde_json::to_value(quality::QualityGapsPage::read(
            &config,
            serde_json::from_value(query).unwrap(),
        ))
        .unwrap()
    };
    let latest = page(json!({"source": "fixture", "product": "trades", "limit": 1}));
    assert_eq!(latest["state"], "available");
    assert_eq!(latest["as_of"], "2026-11-27T04:30:00Z");
    assert_eq!(latest["next_offset"], 1);
    assert_eq!(latest["coverage"].as_array().unwrap().len(), 1);
    assert_eq!(
        latest["coverage"][0]["watermarks"]["projected"],
        "9007199254740993"
    );
    assert!(latest["coverage"][0]["watermarks"]["remote_verified"].is_null());
    let newer = &latest["items"][0];
    assert_eq!(newer["cause"], "rotation");
    assert!(newer["outcome"].is_null());

    let earlier = page(json!({"product": "trades", "limit": 1, "offset": 1}));
    let earlier_gap = &earlier["items"][0];
    assert_eq!(earlier_gap["outcome"], "tick_backfilled");
    assert_eq!(earlier_gap["count"], "9007199254740997");
    assert!(earlier["next_offset"].is_null());
    assert_eq!(earlier_gap["to"], newer["from"]);
    let from = earlier_gap["from"].as_str().unwrap();
    let to = earlier_gap["to"].as_str().unwrap();
    assert_eq!(utc(to) - utc(from), chrono::TimeDelta::nanoseconds(1));
    let filtered = page(json!({"from": from, "to": to}));
    assert_eq!(filtered["items"], json!([earlier_gap]));

    let extreme = &page(json!({"product": "book"}))["items"][0];
    assert_eq!(extreme["outcome"], "history_unrecoverable");
    assert_eq!(
        utc(extreme["to"].as_str().unwrap()) - utc(extreme["from"].as_str().unwrap()),
        chrono::TimeDelta::nanoseconds(1)
    );
}

#[test]
fn quality_rejects_unknown_fields_excess_size_and_impossible_counts() {
    let directory = tempfile::tempdir_in("/tmp").unwrap();
    let quality = directory.path().join("quality.json");
    let config = OpsConfig {
        quality_status_file: Some(quality.clone()),
        ..Default::default()
    };
    let read = |config: &OpsConfig| {
        serde_json::to_value(quality::QualityGapsPage::read(
            config,
            serde_json::from_value(json!({})).unwrap(),
        ))
        .unwrap()
    };
    let unavailable = json!({"state": "unavailable", "as_of":null, "coverage":[], "items":[], "next_offset":null});
    assert_eq!(read(&OpsConfig::default()), unavailable);
    assert_eq!(read(&config), unavailable);

    let mut invalid = quality_fixture();
    invalid["streams"][0]["reports"][0]["count"] = json!("18446744073709551616");
    write(&quality, invalid);
    assert_eq!(read(&config), unavailable);
    let mut invalid = quality_fixture();
    invalid["streams"][0]["reports"][0]["detail"] = json!("synthetic-redaction-marker");
    write(&quality, invalid);
    assert_eq!(read(&config), unavailable);
    fs::write(&quality, vec![b' '; 1024 * 1024 + 1]).unwrap();
    assert_eq!(read(&config), unavailable);
}

fn read_quality_page(config: &OpsConfig, query: Value) -> Value {
    serde_json::to_value(quality::QualityGapsPage::read(
        config,
        serde_json::from_value(query).unwrap(),
    ))
    .unwrap()
}

#[test]
fn quality_pages_keep_file_order_for_ties_across_streams() {
    let directory = tempfile::tempdir_in("/tmp").unwrap();
    let path = directory.path().join("quality.json");
    let config = OpsConfig {
        quality_status_file: Some(path.clone()),
        ..Default::default()
    };
    let mut snapshot = quality_fixture();
    // Count identifies the original position. Each timestamp spans both streams.
    for (index, stream) in snapshot["streams"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .enumerate()
    {
        let sample = stream["reports"][0].clone();
        stream["reports"] = Value::Array(
            (0..64)
                .map(|row| {
                    let position = index * 64 + row;
                    let mut report = sample.clone();
                    report["count"] = json!(position.to_string());
                    report["from_ts"] = json!((position % 3).to_string());
                    report["to_ts"] = report["from_ts"].clone();
                    report
                })
                .collect(),
        );
    }
    write(&path, snapshot);
    let expected: Vec<_> = (0..3)
        .rev()
        .flat_map(|tick| (tick..128).step_by(3))
        .map(|position| position.to_string())
        .collect();
    for (offset, limit) in [
        (0, 20),
        (20, 20),
        (39, 20),
        (0, 100),
        (100, 100),
        (127, 1),
        (128, 20),
        (usize::MAX, 20),
    ] {
        let page = read_quality_page(&config, json!({"offset":offset, "limit":limit}));
        let start = offset.min(expected.len());
        let end = (start + limit).min(expected.len());
        let positions: Vec<_> = page["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["count"].as_str().unwrap())
            .collect();
        assert_eq!(positions, &expected[start..end]);
        assert_eq!(
            page["next_offset"],
            json!((end < expected.len()).then_some(end))
        );
        assert_eq!(page["coverage"][0]["product"], "trades");
        assert_eq!(page["coverage"][1]["product"], "book");
    }
}

#[test]
fn quality_accepts_escaped_counts_and_validates_excluded_reports() {
    let directory = tempfile::tempdir_in("/tmp").unwrap();
    let path = directory.path().join("quality.json");
    let config = OpsConfig {
        quality_status_file: Some(path.clone()),
        ..Default::default()
    };
    let mut snapshot = quality_fixture();
    let page = || read_quality_page(&config, json!({"product":"trades", "offset":1}));
    let escaped = snapshot
        .to_string()
        .replace("9007199254740997", r"900719925474099\u0037");
    fs::write(&path, escaped).unwrap();
    assert_eq!(page()["items"][0]["count"], "9007199254740997");

    for invalid in [
        json!(1),
        json!("01"),
        json!("+1"),
        json!("1 "),
        json!("18446744073709551616"),
    ] {
        snapshot["streams"][1]["reports"][0]["count"] = invalid;
        write(&path, snapshot.clone());
        assert_eq!(page()["state"], "unavailable");
    }
    let mut snapshot = quality_fixture();
    snapshot["streams"][0]["reports"][1]["to_ts"] = json!("0");
    write(&path, snapshot);
    assert_eq!(page()["state"], "unavailable");
}

#[test]
fn ops_paths_are_absolute_private_and_require_a_status_for_restore() {
    let directory = tempfile::tempdir_in("/tmp").unwrap();
    let public = directory.path().join("public");
    fs::create_dir(&public).unwrap();
    let config = OpsConfig {
        backup_restore_file: Some(directory.path().join("restore.json")),
        ..Default::default()
    };
    assert!(config.validate(&public).is_err());
    for path in [
        PathBuf::from("relative.json"),
        public.join("status.json"),
        directory.path().join("../leak.json"),
    ] {
        let config = OpsConfig {
            quality_status_file: Some(path),
            ..Default::default()
        };
        assert!(config.validate(&public).is_err());
    }
    let alias = directory.path().join("alias");
    symlink(&public, &alias).unwrap();
    let config = OpsConfig {
        quality_status_file: Some(alias.join("status.json")),
        ..Default::default()
    };
    assert!(config.validate(&public).is_err());
}

fn quality_test_router() -> (tempfile::TempDir, axum::Router, String) {
    let directory = tempfile::tempdir_in("/tmp").unwrap();
    let bearer = uuid::Uuid::new_v4().to_string();
    let token_file = directory.path().join("admin.env");
    writeln!(
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&token_file)
            .unwrap(),
        "WEB_ADMIN_TOKEN={bearer}"
    )
    .unwrap();
    let quality = directory.path().join("quality.json");
    write(&quality, quality_fixture());
    let config = Settings::load(Path::new("config"), |name| match name {
        "WEB_QUALITY_STATUS_FILE" => Some(quality.to_str().unwrap().into()),
        "WEB_PROBE_MARKET_API" => Some("http://127.0.0.1:1/health".into()),
        _ => None,
    })
    .unwrap();
    let timeout = Duration::from_secs(1);
    let app = router(AppState {
        finance: Finance::new(&config.finance).unwrap(),
        db: Database::new(&config.database.url, timeout, timeout).unwrap(),
        write_access: WriteAccess::load(&token_file, 10, timeout).unwrap(),
        credential_store: None,
        config: Arc::new(config),
        started_at: Utc::now(),
    });
    (directory, app, bearer)
}

#[tokio::test]
async fn ops_routes_require_admin_and_forbid_caching_and_invalid_queries() {
    let (_directory, app, bearer) = quality_test_router();
    for route in [BACKUP_STATUS, QUALITY_GAPS, DEPENDENCIES, PRODUCTION] {
        let response = app
            .clone()
            .oneshot(Request::get(route).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    }
    for (route, expected, value) in [
        (BACKUP_STATUS.to_string(), StatusCode::OK, "disabled"),
        (PRODUCTION.to_string(), StatusCode::OK, "unmanaged"),
        (
            format!("{PRODUCTION}?path=synthetic-redaction-marker"),
            StatusCode::BAD_REQUEST,
            "invalid_query",
        ),
        (
            format!("{QUALITY_GAPS}?product=trades&limit=1"),
            StatusCode::OK,
            "available",
        ),
        (
            format!("{QUALITY_GAPS}?limit=0"),
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_request",
        ),
        (
            format!("{QUALITY_GAPS}?status_path=synthetic-redaction-marker"),
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_request",
        ),
    ] {
        let response = app
            .clone()
            .oneshot(
                Request::get(route)
                    .header(header::AUTHORIZATION, format!("Bearer {bearer}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), expected);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        let bytes = to_bytes(response.into_body(), 16 * 1024).await.unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert!(!body.to_string().contains("synthetic-redaction-marker"));
        assert_eq!(
            if expected == StatusCode::OK {
                &body["state"]
            } else {
                &body["error"]["code"]
            },
            value
        );
    }
}

fn referenced_schema<'a>(document: &'a Value, schema: &Value) -> &'a Value {
    let reference = schema["$ref"].as_str().expect("local schema reference");
    document
        .pointer(reference.strip_prefix('#').unwrap())
        .unwrap_or_else(|| panic!("missing component {reference}"))
}

fn assert_schema_object(schema: &Value, response: &Value) {
    assert_eq!(schema["type"], "object");
    let fields = response.as_object().expect("response object");
    let properties = schema["properties"].as_object().expect("schema properties");
    for field in schema["required"].as_array().expect("required fields") {
        let field = field.as_str().unwrap();
        assert!(
            fields.contains_key(field),
            "response lacks required field {field}"
        );
    }
    for field in fields.keys() {
        assert!(
            properties.contains_key(field),
            "response field {field} is undocumented"
        );
    }
}

fn non_null_branch(schema: &Value) -> &Value {
    let branches = schema["oneOf"]
        .as_array()
        .expect("nullable schema branches");
    assert_eq!(branches.len(), 2);
    assert_eq!(
        branches
            .iter()
            .filter(|branch| branch["type"] == "null")
            .count(),
        1
    );
    branches
        .iter()
        .find(|branch| branch["type"] != "null")
        .unwrap()
}

fn assert_exact_count(document: &Value, schema: &Value, response: &Value) {
    assert_eq!(schema["$ref"], "#/components/schemas/ExactCount");
    assert_eq!(referenced_schema(document, schema)["type"], "string");
    let text = response.as_str().expect("decimal count as text");
    assert_eq!(text.parse::<u64>().unwrap().to_string(), text);
}

#[tokio::test]
async fn quality_gaps_response_matches_exported_watermarks_schema() {
    let (_directory, app, bearer) = quality_test_router();
    let response = app
        .oneshot(
            Request::get(QUALITY_GAPS)
                .header(header::AUTHORIZATION, format!("Bearer {bearer}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = to_bytes(response.into_body(), 16 * 1024).await.unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["state"], "available");

    let document = crate::openapi();
    let response_schema = &document["paths"][QUALITY_GAPS]["get"]["responses"]["200"]["content"]["application/json"]
        ["schema"];
    let page = referenced_schema(&document, response_schema);
    assert_schema_object(page, &body);
    let coverage = &page["properties"]["coverage"];
    assert_eq!(coverage["type"], "array");
    let [trades, book] = body["coverage"].as_array().unwrap().as_slice() else {
        panic!("expected coverage for both synthetic products");
    };
    let coverage_item = referenced_schema(&document, &coverage["items"]);
    for item in [trades, book] {
        assert_schema_object(coverage_item, item);
    }
    let watermarks_branch = non_null_branch(&coverage_item["properties"]["watermarks"]);
    assert!(book["watermarks"].is_null());
    let marks_schema = referenced_schema(&document, watermarks_branch);
    let marks = &trades["watermarks"];
    assert_schema_object(marks_schema, marks);
    let properties = &marks_schema["properties"];
    for field in ["local_durable", "projected"] {
        assert_exact_count(&document, &properties[field], &marks[field]);
    }
    assert!(marks["remote_verified"].is_null());
    assert_eq!(
        non_null_branch(&properties["remote_verified"])["$ref"],
        "#/components/schemas/ExactCount"
    );

    let observation_schema =
        referenced_schema(&document, non_null_branch(&properties["source_latest"]));
    let observation = &marks["source_latest"];
    assert_schema_object(observation_schema, observation);
    let properties = &observation_schema["properties"];
    for field in ["channel", "instrument_id"] {
        assert_eq!(properties[field]["type"], "string");
        assert!(observation[field].is_string());
    }
    for field in ["epoch", "seq", "receive_ts"] {
        assert_exact_count(&document, &properties[field], &observation[field]);
    }
    assert!(observation["exchange_ts"].is_null());
    assert_eq!(
        non_null_branch(&properties["exchange_ts"])["$ref"],
        "#/components/schemas/ExactCount"
    );
}

#[tokio::test]
async fn dependency_route_rejects_user_supplied_targets_even_with_admin_access() {
    let (_directory, app, bearer) = quality_test_router();
    let response = app
        .oneshot(
            Request::get(format!("{DEPENDENCIES}?url=synthetic-target"))
                .header(header::AUTHORIZATION, format!("Bearer {bearer}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
    assert!(!String::from_utf8_lossy(&bytes).contains("synthetic-target"));
}

#[tokio::test]
async fn authenticated_dependency_results_follow_the_private_contract() {
    let (_directory, app, bearer) = quality_test_router();
    let response = app
        .oneshot(
            Request::get(DEPENDENCIES)
                .header(header::AUTHORIZATION, format!("Bearer {bearer}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["checks"].as_array().unwrap().len(), 5);
    let contract = crate::openapi();
    let schemas = &contract["components"]["schemas"];
    let states = referenced_schema(
        &contract,
        &schemas["ConnectionCheck"]["properties"]["state"],
    );
    for check in body["checks"].as_array().unwrap() {
        assert_schema_object(&schemas["ConnectionCheck"], check);
        assert!(states["enum"].as_array().unwrap().contains(&check["state"]));
    }
    assert_eq!(body["checks"][0]["dependency"], "market_api");
    assert_eq!(body["checks"][1]["state"], "unconfigured");
    assert!(body["checks"][1]["latency_ms"].is_null());
    assert!(!body.to_string().contains("127.0.0.1"));
    assert!(
        body["checked_at"]
            .as_str()
            .unwrap()
            .parse::<DateTime<Utc>>()
            .is_ok()
    );
}
