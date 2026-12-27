use super::*;
use crate::{calendar_ai::reserve, test_postgres::Cluster};
use chrono::{TimeDelta, TimeZone};
use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::{AtomicUsize, Ordering};

const SOURCE: &str = "https://publisher.invalid/release";

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 31, 23, 50, 0).unwrap()
}

fn job() -> Job {
    Job {
        event_id: "synthetic-01".into(),
        task: "expectation".into(),
        window: "pre_release".into(),
        series: "SYN".into(),
        period: "2026-11".into(),
        unit: "percent".into(),
        scheduled_at: now() + TimeDelta::minutes(20),
        allowed_domains: vec!["publisher.invalid".into()],
    }
}

fn mock(rows: Value) -> Value {
    json!({"status":"completed","usage":{"input_tokens":126,"output_tokens":22},"output":[
      {"type":"web_search_call","status":"completed","action":{"sources":[{"url":SOURCE}]}},
      {"type":"message","content":[{"type":"output_text","text":json!({"candidates":rows}).to_string()}]}
    ]})
}

fn record(value: &str) -> Value {
    json!({"publisher":"Synthetic publisher","url":SOURCE,"value":value,
        "unit":"percent","period":"2026-11","basis":"consensus","published_at":null,"evidence":"Synthetic review only"})
}

fn connection(pg: &Cluster) -> Database {
    Database::new(&pg.url(), Duration::from_secs(3), Duration::from_secs(3)).unwrap()
}

async fn fill_legacy_budget(db: &Database) {
    sqlx::query("INSERT INTO app.market_calendar_budget VALUES ('2026-12-01',100000000)")
        .execute(&mut *db.connection().await.unwrap())
        .await
        .unwrap();
}

async fn assert_legacy_budget_unchanged(db: &Database) {
    let rows: Vec<(chrono::NaiveDate, i64)> =
        sqlx::query_as("SELECT month_start, reserved_microusd FROM app.market_calendar_budget")
            .fetch_all(&mut *db.connection().await.unwrap())
            .await
            .unwrap();
    assert_eq!(
        rows,
        [(
            chrono::NaiveDate::from_ymd_opt(2026, 12, 1).unwrap(),
            100_000_000
        )]
    );
}

async fn attempts(db: &Database, key: &str) -> i64 {
    sqlx::query_scalar("SELECT attempts FROM app.macro_evidence WHERE snapshot_id = $1")
        .bind(key)
        .fetch_one(&mut *db.connection().await.unwrap())
        .await
        .unwrap()
}

#[tokio::test]
async fn full_legacy_budget_does_not_block_concurrent_calendar_and_macro_requests() {
    let pg = Cluster::create();
    let db = connection(&pg);
    db.migrate().await.unwrap();
    fill_legacy_budget(&db).await;
    let calls = AtomicUsize::new(0);
    let task = job();
    let (calendar, evidence) = tokio::join!(
        reserve(&db, now()),
        collect(&db, &task, now, || async {
            calls.fetch_add(1, Ordering::Relaxed);
            Ok(mock(json!([])))
        })
    );
    assert!(calendar.unwrap().is_some());
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    assert_eq!(evidence.unwrap().status, "missing");
    assert_legacy_budget_unchanged(&db).await;

    let next = now() + TimeDelta::minutes(11);
    assert!(reserve(&db, next).await.unwrap().is_none());
    let mut changed = job();
    changed.scheduled_at += TimeDelta::minutes(5);
    assert_eq!(
        collect(&db, &changed, || next, || async { Ok(mock(json!([]))) })
            .await
            .unwrap()
            .status,
        "missing"
    );
    assert!(
        reserve(&db, now() + TimeDelta::hours(4))
            .await
            .unwrap()
            .is_some()
    );
    assert_legacy_budget_unchanged(&db).await;
    db.close().await;
}

#[tokio::test]
async fn timeouts_and_rate_limits_keep_retry_delay_and_cached_success_survives_restart() {
    let pg = Cluster::create();
    let db = connection(&pg);
    db.migrate().await.unwrap();
    for (offset, reason) in [(0, "timeout"), (1, "rate_limited")] {
        let instant = now() + TimeDelta::minutes(offset);
        let result = collect(&db, &job(), || instant, || async { Err(reason) })
            .await
            .unwrap();
        assert_eq!(result.reason, Some(reason));
        assert_eq!(
            collect(
                &db,
                &job(),
                || instant,
                || async { panic!("premature retry") }
            )
            .await
            .unwrap()
            .status,
            "busy"
        );
    }
    let clock = || now() + TimeDelta::minutes(2);
    let task = job();
    let calls = AtomicUsize::new(0);
    let send = || async {
        calls.fetch_add(1, Ordering::Relaxed);
        Ok(mock(json!([record("1.2300"), record("1.2400")])))
    };
    let (a, b) = tokio::join!(
        collect(&db, &task, clock, send),
        collect(&db, &task, clock, send)
    );
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    let package = a.unwrap().package.or(b.unwrap().package).unwrap();
    assert_eq!(package["review"], "pending");
    assert_eq!(package["candidates"][0]["value"], "1.2300");
    assert_eq!(package["candidates"][1]["value"], "1.2400");
    db.close().await;
    let db = connection(&pg);
    db.migrate().await.unwrap();
    let restored = collect(&db, &task, clock, || async { panic!("cache miss") })
        .await
        .unwrap();
    assert_eq!(restored.package, Some(package));
    assert_eq!(attempts(&db, &task.key(clock())).await, 3);
    let mut restricted = job();
    restricted.allowed_domains = vec!["other.invalid".into()];
    assert_eq!(
        collect(&db, &restricted, clock, || async { panic!() })
            .await
            .unwrap()
            .status,
        "binding_conflict"
    );
    db.close().await;
}

#[tokio::test]
async fn weekly_summaries_run_with_full_legacy_budget_and_abandoned_attempts_recover() {
    let pg = Cluster::create();
    let db = connection(&pg);
    db.migrate().await.unwrap();
    fill_legacy_budget(&db).await;
    let weekly = Job {
        task: "summary".into(),
        window: "weekly".into(),
        ..job()
    };
    let summary = collect(&db, &weekly, now, || async {
        Ok(mock(json!([record("1.2")])))
    })
    .await
    .unwrap();
    assert_eq!(summary.status, "ready");
    let cached = collect(
        &db,
        &weekly,
        || now() + TimeDelta::days(1),
        || async { panic!("same New York week after UTC month change must use the cache") },
    )
    .await
    .unwrap();
    assert_eq!(cached.package, summary.package);
    assert_eq!(attempts(&db, &weekly.key(now())).await, 1);
    let task = job();
    let key = task.key(now());
    let Claim::Dispatch(first) = claim(&db, &task, &key, now()).await.unwrap() else {
        panic!()
    };
    assert!(matches!(
        claim(&db, &task, &key, now() + TimeDelta::seconds(119))
            .await
            .unwrap(),
        Claim::Skip("busy")
    ));
    let later = now() + TimeDelta::minutes(3);
    let retry = collect(&db, &task, || later, || async { Ok(mock(json!([]))) })
        .await
        .unwrap();
    assert_eq!(retry.status, "missing");
    assert!(
        !finish(&db, &key, first, later, Some(&json!({"overwritten":true})))
            .await
            .unwrap()
    );
    assert_eq!(attempts(&db, &key).await, 2);
    assert_legacy_budget_unchanged(&db).await;
    let late = Job {
        event_id: "missed".into(),
        ..job()
    };
    assert_eq!(
        collect(&db, &late, || late.scheduled_at, || async { panic!() })
            .await
            .unwrap()
            .status,
        "late"
    );
    db.close().await;
}

#[test]
fn does_not_promote_inferred_unauthorized_or_late_material() {
    let task = job();
    let key = task.key(now());
    let mut changed = job();
    changed.scheduled_at += TimeDelta::minutes(10);
    assert_ne!(key, changed.key(now()));
    let response = mock(json!([record("0")]));
    assert_eq!(
        candidates::package(&task, &key, task.scheduled_at, &response),
        Err("late")
    );
    for (field, val) in [
        ("value", json!(0)),
        ("period", json!("2025-01")),
        ("published_at", json!(task.scheduled_at)),
        ("url", json!("https://unlisted.invalid/page")),
        ("url", json!("https://publisher.invalid/uncited")),
        ("basis", json!("retrospective")),
        ("value", Value::Null),
    ] {
        let mut row = record("0");
        row[field] = val;
        assert!(candidates::package(&task, &key, now(), &mock(json!([row]))).is_err());
    }
    let request = candidates::query(&task, "synthetic");
    assert_eq!(
        request["tools"][0]["filters"]["allowed_domains"],
        json!(task.allowed_domains)
    );
    assert_eq!(request["max_tool_calls"], TOOL_LIMIT);
    assert_eq!(request["max_output_tokens"], OUTPUT_LIMIT);
    assert_eq!(request["store"], false);
}

#[test]
fn checked_rates_require_matching_approval_expiry_and_integer_microdollars() {
    let load = |card: Value, legacy: Option<&str>| {
        CalendarProviderSettings::load(&|k| match k {
            "WEB_OPENAI_CALENDAR_MODEL" => Some("synthetic".into()),
            "WEB_OPENAI_CALENDAR_KEY_FILE" => Some("/unread".into()),
            "WEB_OPENAI_CALENDAR_RESERVE_MICROUSD" | "WEB_OPENAI_OTHER_RESERVED_MICROUSD" => {
                legacy.map(str::to_owned)
            }
            "WEB_OPENAI_RATE_CARD" => Some(card.to_string()),
            _ => None,
        })
    };
    let card = json!({"model":"synthetic","valid_until":"2027-01-01T00:00:00Z","max_input_tokens":10001,
        "input_per_million_microusd":100,"output_per_million_microusd":1000,"search_microusd":500});
    for legacy in [None, Some("100000000"), Some("invalid")] {
        let settings = load(card.clone(), legacy);
        assert!(settings.valid_at(now()));
        assert_eq!(settings.estimate(40004, 0, 6000, 3), Some(1511));
    }
    for (field, val) in [
        ("model", json!("unlisted")),
        ("valid_until", json!(now())),
        ("search_microusd", json!(0)),
        ("max_input_tokens", json!(i64::MAX)),
    ] {
        let mut invalid = card.clone();
        invalid[field] = val;
        assert!(!load(invalid, None).valid_at(now()));
    }
    assert!(!load(Value::Null, None).valid_at(now()));
}

#[tokio::test]
async fn local_files_are_private_and_no_key_or_disabled_means_no_provider() {
    let dir = tempfile::tempdir().unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let out = dir.path().join("out");
    let pkg = json!({"schema":"macro-candidates.v1","review":"pending"});
    publish(&out, &pkg).unwrap();
    assert_eq!(fs::metadata(&out).unwrap().mode() & 0o777, 0o600);
    publish(&out, &pkg).unwrap();
    assert!(publish(&out, &json!({"review":"changed"})).is_err());
    let env = dir.path().join("web.env");
    fs::write(&env, "WEB_MACRO_EVIDENCE_ENABLED=0\n").unwrap();
    fs::set_permissions(&env, fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(run_evidence(&out, &out, Some(&env)).await, Err("disabled"));
    let settings = CalendarProviderSettings::load(&|name| match name {
        "WEB_OPENAI_CALENDAR_MODEL" => Some("synthetic".into()),
        "WEB_OPENAI_CALENDAR_KEY_FILE" => Some(dir.path().join("missing").display().to_string()),
        _ => None,
    });
    let wait = Duration::from_secs(2);
    let db = Database::new("postgresql://localhost/test", wait, wait).unwrap();
    let provider = openai::OpenAi::new(&settings, &db).unwrap();
    assert!(provider.key().await.is_err());
    db.close().await;
}

#[tokio::test(start_paused = true)]
async fn stalled_ledger_never_dispatches_macro_retrieval() {
    let wait = Duration::from_secs(2);
    let db = Database::new("postgresql://localhost/test", wait, wait)
        .unwrap()
        .with_stalled_connections();
    assert!(matches!(
        collect(&db, &job(), now, || async { panic!() }).await,
        Err("ledger_unavailable")
    ));
}

#[test]
fn legacy_calendar_settings_without_approved_prices_disable_both_callers() {
    let get = |name: &str| match name {
        "WEB_OPENAI_CALENDAR_MODEL" => Some("synthetic".into()),
        "WEB_OPENAI_CALENDAR_KEY_FILE" => Some("/unread".into()),
        "WEB_OPENAI_CALENDAR_RESERVE_MICROUSD" => Some("200000".into()),
        "WEB_MACRO_EVIDENCE_ENABLED" => Some("1".into()),
        _ => None,
    };
    let settings = CalendarProviderSettings::load(&get);
    assert!(!settings.enabled());
    assert!(settings.evidence_enabled);
    assert!(!settings.valid_at(now()));
}

#[test]
fn schedule_change_is_unconfirmed_and_weekly_retry_reuses_its_window() {
    let task = job();
    let mut row = record("0");
    row["value"] = Value::Null;
    row["basis"] = json!("schedule_moved");
    let payload = candidates::package(
        &task,
        &task.key(now()),
        now(),
        &mock(json!([row.clone(), row])),
    )
    .unwrap();
    assert_eq!(payload["review"], "pending");
    assert_eq!(payload["candidates"].as_array().unwrap().len(), 1);
    assert_eq!(payload["candidates"][0]["basis"], "schedule_moved");
    assert_eq!(Outcome::saved(payload).status, "missing");
    let weekly = Job {
        task: "summary".into(),
        window: "weekly".into(),
        ..job()
    };
    assert_eq!(weekly.key(now()), weekly.key(now() + TimeDelta::days(1)));
    assert_ne!(weekly.key(now()), weekly.key(now() + TimeDelta::days(7)));
}

#[tokio::test]
async fn crossing_utc_month_allows_dispatch_but_publication_cutoff_still_applies() {
    let pg = Cluster::create();
    let db = connection(&pg);
    db.migrate().await.unwrap();
    let calls = AtomicUsize::new(0);
    let response = collect(
        &db,
        &job(),
        || {
            if calls.fetch_add(1, Ordering::Relaxed) == 0 {
                now()
            } else {
                now() + TimeDelta::minutes(11)
            }
        },
        || async { Ok(mock(json!([record("1.2")]))) },
    )
    .await
    .unwrap();
    assert_eq!(response.status, "ready");
    assert_eq!(
        response.package.unwrap()["captured_at"],
        json!(now() + TimeDelta::minutes(11))
    );
    let missed = Job {
        event_id: "late-dispatch".into(),
        ..job()
    };
    let calls = AtomicUsize::new(0);
    let blocked = collect(
        &db,
        &missed,
        || {
            if calls.fetch_add(1, Ordering::Relaxed) == 0 {
                now()
            } else {
                missed.scheduled_at
            }
        },
        || async { panic!("dispatch at publication must be blocked") },
    )
    .await
    .unwrap();
    assert_eq!(blocked.status, "late");
    assert!(blocked.package.is_none());
    let task = Job {
        event_id: "late-response".into(),
        ..job()
    };
    let calls = AtomicUsize::new(0);
    let late = collect(
        &db,
        &task,
        || {
            if calls.fetch_add(1, Ordering::Relaxed) < 2 {
                now()
            } else {
                task.scheduled_at
            }
        },
        || async { Ok(mock(json!([record("1.2")]))) },
    )
    .await
    .unwrap();
    assert_eq!(late.status, "late");
    assert!(late.package.is_none());
    let stored: i64 =
        sqlx::query_scalar("SELECT count(*) FROM app.macro_evidence WHERE candidates IS NOT NULL")
            .fetch_one(&mut *db.connection().await.unwrap())
            .await
            .unwrap();
    assert_eq!(stored, 1);
    db.close().await;
}
