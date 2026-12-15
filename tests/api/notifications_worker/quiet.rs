//! Exercise the real PostgreSQL reservation and audit with a fixed UTC clock.
use super::*;

fn policy(zone: &str, start: &str, end: &str) -> NotificationPolicy {
    NotificationPolicy::from_environment(|key| {
        Some(
            match key {
                "WEB_NOTIFIER_QUIET_TIME_ZONE" => zone,
                "WEB_NOTIFIER_QUIET_START" => start,
                "WEB_NOTIFIER_QUIET_END" => end,
                "WEB_NOTIFIER_NORMAL_HOURLY_LIMIT" => "1000",
                _ => return None,
            }
            .to_owned(),
        )
    })
    .unwrap()
}

async fn check(
    fixture: &Fixture,
    zone: &str,
    start: &str,
    end: &str,
    observed: &str,
    release: Option<&str>,
) {
    let policy = policy(zone, start, end);
    let now = at(observed);
    let rule = fixture.rule(false).await;
    let job = fixture
        .queue_event(rule, Uuid::new_v4(), "alert", now)
        .await;
    let channel = FakeSmtp::default();
    let dispatch = |time| dispatch_one(&fixture.db, &policy, &channel, move || time);
    if let Some(release) = release {
        let until = at(release);
        assert!(!dispatch(now).await.unwrap(), "{zone} {observed}");
        assert_eq!(
            fixture.deferrals(job).await,
            [("quiet_hours".to_owned(), until)]
        );
        assert!(!dispatch(until - TimeDelta::microseconds(1)).await.unwrap());
        assert!(fixture.attempts(job).await.is_empty());
        assert!(channel.sent.lock().unwrap().is_empty());
        assert!(dispatch(until).await.unwrap());
    } else {
        assert!(dispatch(now).await.unwrap(), "{zone} {observed}");
        assert!(fixture.deferrals(job).await.is_empty());
    }
    assert_eq!(fixture.attempts(job).await, [AttemptOutcome::Accepted]);
    let started: DateTime<Utc> =
        sqlx::query_scalar("SELECT started_at FROM app.notification_attempts WHERE outbox_id=$1")
            .bind(job)
            .fetch_one(&fixture.pool)
            .await
            .unwrap();
    assert_eq!(started, release.map(at).unwrap_or(now));
    assert_eq!(channel.sent.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn ordinary_hours_follow_the_database_time_zone_rules() {
    let fixture = Fixture::create().await;
    // Use the deployed PostgreSQL rules as the reference. The offsets of
    // these dates can differ between time zone database releases.
    for (zone, day) in [
        ("America/Vancouver", "2026-11-05"),
        ("Africa/Casablanca", "2026-10-08"),
        ("CET", "2026-06-01"),
    ] {
        let (start, end): (DateTime<Utc>, DateTime<Utc>) = sqlx::query_as(
            "SELECT timezone($1, $2::date + time '12:00'),
                    timezone($1, $2::date + time '12:30')",
        )
        .bind(zone)
        .bind(day.parse::<chrono::NaiveDate>().unwrap())
        .fetch_one(&fixture.pool)
        .await
        .unwrap();
        check(
            &fixture,
            zone,
            "12:00",
            "12:30",
            &start.to_rfc3339(),
            Some(&end.to_rfc3339()),
        )
        .await;
    }
}

#[tokio::test]
async fn repeated_hours_use_the_first_start_and_the_last_end() {
    let fixture = Fixture::create().await;
    for (zone, start, end, now, until) in [
        (
            "America/New_York",
            "01:15",
            "01:45",
            "2026-11-01T05:15:00Z",
            "2026-11-01T06:45:00Z",
        ),
        // The two occurrences form one continuous interval.
        (
            "America/New_York",
            "01:15",
            "01:45",
            "2026-11-01T05:58:00Z",
            "2026-11-01T06:45:00Z",
        ),
        (
            "Europe/Berlin",
            "02:15",
            "03:00",
            "2026-10-25T00:45:00Z",
            "2026-10-25T02:00:00Z",
        ),
        (
            "Australia/Lord_Howe",
            "01:40",
            "01:55",
            "2026-04-04T14:45:00Z",
            "2026-04-04T15:25:00Z",
        ),
    ] {
        check(&fixture, zone, start, end, now, Some(until)).await;
    }
}

#[tokio::test]
async fn a_rollback_across_midnight_keeps_both_dates_in_view() {
    let fixture = Fixture::create().await;
    // Casey moved from 02:00 on March 5 back to 23:00 on March 4.
    // Check both sides of that transition while inside a repeated interval.
    for (start, end, now, until) in [
        (
            "23:15",
            "23:45",
            "2010-03-04T13:30:00Z",
            "2010-03-04T15:45:00Z",
        ),
        (
            "00:15",
            "00:45",
            "2010-03-04T15:30:00Z",
            "2010-03-04T16:45:00Z",
        ),
    ] {
        check(&fixture, "Antarctica/Casey", start, end, now, Some(until)).await;
    }
}

#[tokio::test]
async fn missing_boundaries_resume_at_the_first_valid_instant() {
    let fixture = Fixture::create().await;
    for (zone, start, end, now, until) in [
        (
            "America/New_York",
            "02:30",
            "03:30",
            "2026-03-08T07:05:00Z",
            "2026-03-08T07:30:00Z",
        ),
        (
            "America/New_York",
            "23:00",
            "02:30",
            "2026-03-08T06:45:00Z",
            "2026-03-08T07:00:00Z",
        ),
        (
            "Europe/Berlin",
            "02:15",
            "03:15",
            "2026-03-29T01:05:00Z",
            "2026-03-29T01:15:00Z",
        ),
        (
            "Australia/Lord_Howe",
            "02:15",
            "02:45",
            "2026-10-03T15:35:00Z",
            "2026-10-03T15:45:00Z",
        ),
        // The jump ended at a half-minute, not a whole wall-clock minute.
        (
            "Africa/Monrovia",
            "23:00",
            "00:10",
            "1972-01-07T00:20:00Z",
            "1972-01-07T00:44:30Z",
        ),
        (
            "Asia/Shanghai",
            "23:00",
            "08:00",
            "2026-05-04T18:00:00Z",
            "2026-05-05T00:00:00Z",
        ),
        (
            "Asia/Shanghai",
            "23:00",
            "08:00",
            "2026-05-04T15:00:00Z",
            "2026-05-05T00:00:00Z",
        ),
    ] {
        check(&fixture, zone, start, end, now, Some(until)).await;
    }
}

#[tokio::test]
async fn skipped_windows_and_finished_quiet_hours_do_not_delay_delivery() {
    let fixture = Fixture::create().await;
    for (start, end, now) in [
        ("02:00", "02:30", "2026-03-08T07:15:00Z"),
        ("01:30", "02:30", "2026-03-08T07:15:00Z"),
        ("01:15", "01:45", "2026-11-01T05:14:59Z"),
        ("01:15", "01:15", "2026-11-01T05:30:00Z"),
    ] {
        check(&fixture, "America/New_York", start, end, now, None).await;
    }
}
