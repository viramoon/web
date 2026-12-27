use super::*;
use crate::market_event::MarketEventStatus;
use chrono::TimeZone;
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};

fn mock_response(now: DateTime<Utc>) -> Value {
    json!({"status":"completed","output":[
        {"type":"web_search_call","status":"completed"},
        {"type":"message","content":[{"type":"output_text","text":json!({"events":[{
            "title":"合成发行人事件", "category":"earnings_after_hours", "scope":"issuer", "impact":"high",
            "symbols":["SYNTH.TEST"], "starts_at":now.checked_add_days(Days::new(1)).unwrap(), "ends_at":null,
            "timezone":"America/New_York", "source_name":"合成公告", "source_url":"https://calendar.invalid/event"
        }]}).to_string()}]}
    ]})
}

struct Synthetic {
    calls: AtomicUsize,
}

impl EventProvider for Synthetic {
    async fn pull(&self, now: DateTime<Utc>) -> Result<Vec<MarketEvent>, PullError> {
        match self.calls.fetch_add(1, Ordering::Relaxed) {
            0 | 3 => openai::parse_response(&mock_response(now), now),
            2 => Err(PullError::Exhausted),
            _ => Err(PullError::Other),
        }
    }
}

#[test]
fn only_structured_search_results_are_marked_unverified_with_provenance() {
    let now = Utc.with_ymd_and_hms(2026, 12, 3, 9, 0, 0).unwrap();
    assert!(openai::parse_response(&json!({"status":"completed","output":[]}), now).is_err());
    let events = openai::parse_response(&mock_response(now), now).unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].status, MarketEventStatus::Unverified);
    assert_eq!(events[0].retrieved_at, Some(now));
    assert_eq!(
        events[0].source.url.as_deref(),
        Some("https://calendar.invalid/event")
    );
}

#[tokio::test]
async fn provider_exhaustion_keeps_last_result_and_retries_after_four_hours() {
    let pg = crate::test_postgres::Cluster::create();
    let db = Database::new(&pg.url(), Duration::from_secs(3), Duration::from_secs(3)).unwrap();
    db.migrate().await.unwrap();
    let provider = Synthetic {
        calls: AtomicUsize::new(0),
    };
    let start = Utc.with_ymd_and_hms(2026, 12, 3, 9, 0, 0).unwrap();
    sqlx::query("INSERT INTO app.market_calendar_budget VALUES ('2026-12-01', 100000000)")
        .execute(&mut *db.connection().await.unwrap())
        .await
        .unwrap();
    refresh(&db, &provider, start).await.unwrap();
    let original = db_feed(&db).await.unwrap().page(true, start);
    assert_eq!(original.status, CalendarFeedStatus::Ready);
    assert_eq!(original.events.len(), 1);
    let again = start + chrono::TimeDelta::hours(4);
    refresh(&db, &provider, again).await.unwrap();
    let failed = db_feed(&db).await.unwrap().page(true, again);
    assert_eq!(failed.status, CalendarFeedStatus::Stale);
    assert_eq!(failed.events[0].id, original.events[0].id);
    assert_eq!(failed.fetched_at, Some(start));
    let third = again + chrono::TimeDelta::hours(4);
    refresh(&db, &provider, third).await.unwrap();
    let capped = db_feed(&db).await.unwrap().page(true, third);
    assert_eq!(capped.status, CalendarFeedStatus::Stale);
    assert_eq!(capped.events[0].id, original.events[0].id);
    assert!(capped.budget_exhausted);
    assert_eq!(provider.calls.load(Ordering::Relaxed), 3);
    refresh(&db, &provider, third + chrono::TimeDelta::minutes(239))
        .await
        .unwrap();
    assert_eq!(provider.calls.load(Ordering::Relaxed), 3);
    let fourth = third + chrono::TimeDelta::hours(4);
    refresh(&db, &provider, fourth).await.unwrap();
    let recovered = db_feed(&db).await.unwrap().page(true, fourth);
    assert_eq!(recovered.status, CalendarFeedStatus::Ready);
    assert!(!recovered.budget_exhausted);
    assert_eq!(provider.calls.load(Ordering::Relaxed), 4);
    db.close().await;
}

#[tokio::test(start_paused = true)]
async fn stalled_calendar_claim_has_a_deadline_and_never_calls_the_provider() {
    let wait = Duration::from_secs(2);
    let db = Database::new("postgresql://localhost/test", wait, wait)
        .unwrap()
        .with_stalled_connections();
    let provider = Synthetic {
        calls: AtomicUsize::new(0),
    };
    let result = tokio::time::timeout(Duration::from_secs(6), refresh(&db, &provider, Utc::now()))
        .await
        .expect("stalled reservation blocked subsequent calendar polls");
    assert!(
        matches!(result, Err(sqlx::Error::Io(error)) if error.kind() == std::io::ErrorKind::TimedOut)
    );
    assert_eq!(provider.calls.load(Ordering::Relaxed), 0);
}

#[test]
fn validates_iana_zones_and_preserves_berlin_winter_and_summer_time() {
    for (month, hour) in [(1, 10), (7, 11)] {
        use chrono::Timelike;
        let now = Utc.with_ymd_and_hms(2026, month, 2, 9, 0, 0).unwrap();
        let mut response = mock_response(now);
        let text = &mut response["output"][1]["content"][0]["text"];
        *text = json!(
            text.as_str()
                .unwrap()
                .replace("America/New_York", "Europe/Berlin")
        );
        let events = openai::parse_response(&response, now).unwrap();
        let zone = events[0].timezone.parse::<chrono_tz::Tz>().unwrap();
        assert_eq!(events[0].starts_at.with_timezone(&zone).hour(), hour);
        let text = &mut response["output"][1]["content"][0]["text"];
        *text = json!(
            text.as_str()
                .unwrap()
                .replace("Europe/Berlin", "Europe/Frankfurt")
        );
        assert!(openai::parse_response(&response, now).is_err());
    }
}
