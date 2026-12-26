use super::*;
use crate::{calendar_ai::reserve, test_postgres::Cluster};
use chrono::{TimeDelta, TimeZone};
use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::{AtomicUsize, Ordering};

const LIMIT: i64 = 100_000_000;
const CHARGE: i64 = 200_000;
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

async fn reserved(db: &Database, t: DateTime<Utc>) -> i64 {
    report(db, t, LIMIT, &Outcome::skip("test")).await.unwrap()["reserved_microusd"]
        .as_i64()
        .unwrap()
}

#[tokio::test]
async fn calendar_and_macro_share_the_last_thirty_cents() {
    let pg = Cluster::create();
    let db = connection(&pg);
    db.migrate().await.unwrap();
    let mut conn = db.connection().await.unwrap();
    sqlx::query("INSERT INTO app.market_calendar_budget VALUES ($1,99700000)")
        .bind(month_window(now()).0)
        .execute(&mut *conn)
        .await
        .unwrap();
    let calls = AtomicUsize::new(0);
    let task = job();
    let (a, b) = tokio::join!(
        reserve(&db, now(), CHARGE, LIMIT),
        collect(&db, &task, now, CHARGE, LIMIT, || async {
            calls.fetch_add(1, Ordering::Relaxed);
            Ok(mock(json!([])))
        })
    );
    let calendar = a.unwrap().is_some();
    let outcome = b.unwrap();
    assert_eq!(calendar as usize + calls.load(Ordering::Relaxed), 1);
    assert_eq!(
        outcome.status,
        if calendar {
            "budget_exhausted"
        } else {
            "missing"
        }
    );
    assert_eq!(reserved(&db, now()).await, 99_900_000);
    let next = now() + TimeDelta::minutes(11);
    assert_eq!(reserved(&db, next).await, 0);
    let mut changed = job();
    changed.scheduled_at += TimeDelta::minutes(5);
    assert_eq!(
        collect(
            &db,
            &changed,
            || next,
            CHARGE,
            LIMIT,
            || async { Ok(mock(json!([]))) }
        )
        .await
        .unwrap()
        .status,
        "missing"
    );
    assert_eq!(reserved(&db, next).await, CHARGE);
    assert_eq!(reserved(&db, now()).await, 99_900_000);
    drop(conn);
    db.close().await;
}

#[tokio::test]
async fn timeouts_and_rate_limits_remain_charged_and_cached_success_survives_restart() {
    let pg = Cluster::create();
    let db = connection(&pg);
    db.migrate().await.unwrap();
    for (offset, reason) in [(0, "timeout"), (1, "rate_limited")] {
        let instant = now() + TimeDelta::minutes(offset);
        let result = collect(
            &db,
            &job(),
            || instant,
            CHARGE,
            LIMIT,
            || async { Err(reason) },
        )
        .await
        .unwrap();
        assert_eq!(result.reason, Some(reason));
        assert_eq!(
            collect(
                &db,
                &job(),
                || instant,
                CHARGE,
                LIMIT,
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
        collect(&db, &task, clock, CHARGE, LIMIT, send),
        collect(&db, &task, clock, CHARGE, LIMIT, send)
    );
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    let package = a.unwrap().package.or(b.unwrap().package).unwrap();
    assert_eq!(package["review"], "pending");
    assert_eq!(package["candidates"][0]["value"], "1.2300");
    assert_eq!(package["candidates"][1]["value"], "1.2400");
    db.close().await;
    let db = connection(&pg);
    db.migrate().await.unwrap();
    let restored = collect(&db, &task, clock, CHARGE, LIMIT, || async {
        panic!("cache miss")
    })
    .await
    .unwrap();
    assert_eq!(restored.package, Some(package));
    assert_eq!(reserved(&db, now()).await, 3 * CHARGE);
    let mut restricted = job();
    restricted.allowed_domains = vec!["other.invalid".into()];
    assert_eq!(
        collect(&db, &restricted, clock, CHARGE, LIMIT, || async {
            panic!()
        })
        .await
        .unwrap()
        .status,
        "binding_conflict"
    );
    db.close().await;
}

#[tokio::test]
async fn pause_optional_work_at_eighty_percent_and_recover_abandoned_attempts() {
    let pg = Cluster::create();
    let db = connection(&pg);
    db.migrate().await.unwrap();
    assert!(
        reserve(&db, now(), 80_000_000, LIMIT)
            .await
            .unwrap()
            .is_some()
    );
    let mut low = job();
    low.task = "summary".into();
    assert_eq!(
        collect(&db, &low, now, CHARGE, LIMIT, || async { panic!() })
            .await
            .unwrap()
            .status,
        "deferred"
    );
    let reduced_limit = LIMIT - 20_000_000;
    assert_eq!(
        collect(&db, &low, now, CHARGE, reduced_limit, || async { panic!() })
            .await
            .unwrap()
            .status,
        "budget_exhausted"
    );
    assert_eq!(
        report(&db, now(), reduced_limit, &Outcome::skip("test"))
            .await
            .unwrap()["warning"],
        true
    );
    let task = job();
    let key = task.key(now());
    let Claim::Dispatch(first) = claim(&db, &task, &key, now(), CHARGE, LIMIT).await.unwrap()
    else {
        panic!()
    };
    let later = now() + TimeDelta::minutes(3);
    let retry = collect(
        &db,
        &task,
        || later,
        CHARGE,
        LIMIT,
        || async { Ok(mock(json!([]))) },
    )
    .await
    .unwrap();
    assert_eq!(retry.status, "missing");
    assert!(
        !finish(&db, &key, first, later, Some(&json!({"overwritten":true})))
            .await
            .unwrap()
    );
    assert_eq!(reserved(&db, now()).await, 80_400_000);
    let late = Job {
        event_id: "missed".into(),
        ..job()
    };
    assert_eq!(
        collect(
            &db,
            &late,
            || late.scheduled_at,
            CHARGE,
            LIMIT,
            || async { panic!() }
        )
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
    let load = |card: Value| {
        CalendarProviderSettings::load(&|k| match k {
            "WEB_OPENAI_CALENDAR_MODEL" => Some("synthetic".into()),
            "WEB_OPENAI_CALENDAR_KEY_FILE" => Some("/unread".into()),
            "WEB_OPENAI_CALENDAR_RESERVE_MICROUSD" => Some("1".into()),
            "WEB_OPENAI_RATE_CARD" => Some(card.to_string()),
            _ => None,
        })
    };
    let card = json!({"model":"synthetic","valid_until":"2027-01-01T00:00:00Z","max_input_tokens":10001,
        "input_per_million_microusd":100,"output_per_million_microusd":1000,"search_microusd":500});
    assert_eq!(load(card.clone()).ceiling(now()), Some(1511));
    for (field, val) in [
        ("model", json!("unlisted")),
        ("valid_until", json!(now())),
        ("search_microusd", json!(0)),
        ("max_input_tokens", json!(i64::MAX)),
    ] {
        let mut invalid = card.clone();
        invalid[field] = val;
        assert_eq!(load(invalid).ceiling(now()), None);
    }
    assert_eq!(load(Value::Null).ceiling(now()), None);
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
    let provider = openai::OpenAi::new(dir.path().join("missing"), "synthetic".into()).unwrap();
    assert!(provider.key().await.is_err());
}

#[tokio::test(start_paused = true)]
async fn stalled_ledger_never_dispatches_macro_retrieval() {
    let wait = Duration::from_secs(2);
    let db = Database::new("postgresql://localhost/test", wait, wait)
        .unwrap()
        .with_stalled_connections();
    assert!(matches!(
        collect(&db, &job(), now, CHARGE, LIMIT, || async { panic!() }).await,
        Err("ledger_unavailable")
    ));
}

#[test]
fn legacy_calendar_settings_without_approved_prices_disable_both_callers() {
    let get = |name: &str| match name {
        "WEB_OPENAI_CALENDAR_MODEL" => Some("synthetic".into()),
        "WEB_OPENAI_CALENDAR_KEY_FILE" => Some("/unread".into()),
        "WEB_OPENAI_CALENDAR_RESERVE_MICROUSD" => Some(CHARGE.to_string()),
        "WEB_MACRO_EVIDENCE_ENABLED" => Some("1".into()),
        _ => None,
    };
    let settings = CalendarProviderSettings::load(&get);
    assert!(!settings.enabled());
    assert!(settings.evidence_enabled);
    assert!(settings.ceiling(now()).is_none());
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
async fn crossing_utc_month_or_publication_cutoff_cannot_leak_an_expectation() {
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
        CHARGE,
        LIMIT,
        || async { panic!("dispatch crossed month") },
    )
    .await
    .unwrap();
    assert_eq!(response.reason, Some("month_changed"));
    assert_eq!(reserved(&db, now()).await, CHARGE);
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
        CHARGE,
        LIMIT,
        || async { Ok(mock(json!([record("1.2")]))) },
    )
    .await
    .unwrap();
    assert_eq!(late.status, "late");
    assert!(late.package.is_none());
    assert_eq!(reserved(&db, now()).await, 2 * CHARGE);
    db.close().await;
}
