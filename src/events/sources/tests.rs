use super::*;

fn synthetic_job(id: i64, status: JobStatus) -> JobUpdate {
    JobUpdate::from(Job {
        id,
        status,
        error: Some(Some("synthetic diagnostic".into())),
        ..Job::default()
    })
}

#[test]
fn job_poll_tracks_transitions_and_uses_only_operational_fields() {
    let mut jobs = Jobs::default();
    let queued = synthetic_job(9_007_199_254_740_993, JobStatus::Queued);
    let running = synthetic_job(queued.id, JobStatus::Running);
    let completed = synthetic_job(queued.id, JobStatus::Succeeded);

    let first = jobs.record(Vec::new(), [queued]);
    let projected = serde_json::to_value(&first[0]).unwrap();
    assert_eq!(
        projected,
        serde_json::json!({
            "kind": "job",
            "job": {"id": "9007199254740993", "status": "queued", "attempt": 0},
        }),
    );
    assert!(
        jobs.record(vec![JobObservation::Unavailable], [])
            .is_empty()
    );
    let next = jobs.record(vec![JobObservation::Found(running)], []);
    assert!(matches!(&next[..], [EventPayload::Job { job }] if *job == running));
    let done = jobs.record(vec![JobObservation::Found(completed)], [queued]);
    assert!(matches!(&done[..], [EventPayload::Job { job }] if *job == completed));
    assert!(jobs.active.is_empty());
    assert_eq!(jobs.cursor, Some(queued.id));
}

fn synthetic_alert(sequence: i64) -> AlertUpdate {
    AlertUpdate {
        id: uuid::Uuid::from_u128(sequence as u128).to_string(),
        sequence,
        condition: Condition::SourceUnavailable,
        phase: Phase::Triggered,
        severity: Severity::Important,
        disposition: Disposition::InApp,
        observed_at: DateTime::UNIX_EPOCH,
        acknowledged_at: None,
        duplicate_count: 0,
        last_duplicate_at: None,
    }
}

#[test]
fn alert_poll_emits_changes_and_resets_after_the_window_is_replaced() {
    let mut alerts = Alerts::default();
    let mut events = Vec::new();
    let first = synthetic_alert(1);
    alerts.record(vec![first.clone()], &mut events);
    assert_eq!(events.len(), 1);
    events.clear();
    alerts.record(vec![first.clone()], &mut events);
    assert!(events.is_empty());

    let mut acknowledged = first;
    acknowledged.acknowledged_at = Some(DateTime::UNIX_EPOCH);
    alerts.record(vec![acknowledged], &mut events);
    assert!(
        matches!(&events[..], [EventPayload::Alert { alert }] if alert.acknowledged_at.is_some())
    );
    events.clear();

    alerts.record(
        (1..=ALERT_WINDOW + 1).rev().map(synthetic_alert).collect(),
        &mut events,
    );
    assert_eq!(events.len(), ALERT_WINDOW as usize);
    assert!(
        events
            .iter()
            .all(|event| matches!(event, EventPayload::Alert { .. }))
    );
    events.clear();

    alerts.record(
        (ALERT_WINDOW + 2..=2 * ALERT_WINDOW + 2)
            .rev()
            .map(synthetic_alert)
            .collect(),
        &mut events,
    );
    assert!(matches!(
        events.first(),
        Some(EventPayload::Reset {
            reason: EventResetReason::AlertWindowOverrun
        })
    ));
    assert_eq!(events.len(), ALERT_WINDOW as usize + 1);
}

#[tokio::test]
async fn alert_poll_from_empty_sends_sse_reset_only_when_window_overruns() {
    use axum::{
        body::to_bytes,
        response::{IntoResponse, Sse},
    };
    use std::convert::Infallible;

    let window = |count| (1..=count).rev().map(synthetic_alert).collect();
    let mut events = Vec::new();
    let mut alerts = Alerts::default();
    alerts.record(window(ALERT_WINDOW + 1), &mut events);
    assert_eq!(events.len(), ALERT_WINDOW as usize);
    assert!(
        events
            .iter()
            .all(|item| matches!(item, EventPayload::Alert { .. }))
    );

    alerts = Alerts::default();
    events.clear();
    alerts.record(Vec::new(), &mut events);
    assert!(events.is_empty());
    alerts.record(window(ALERT_WINDOW), &mut events);
    assert_eq!(events.len(), ALERT_WINDOW as usize);
    assert!(
        events
            .iter()
            .all(|item| matches!(item, EventPayload::Alert { .. }))
    );

    alerts = Alerts::default();
    events.clear();
    alerts.record(Vec::new(), &mut events);
    assert!(events.is_empty());
    alerts.record(window(ALERT_WINDOW + 1), &mut events);
    assert_eq!(events.len(), ALERT_WINDOW as usize + 1);
    let response = Sse::new(futures_util::stream::iter([Ok::<_, Infallible>(
        super::super::frame(events.remove(0), None),
    )]))
    .into_response();
    let body = to_bytes(response.into_body(), 1024).await.unwrap();
    let text = std::str::from_utf8(&body).unwrap();
    let mut lines = text.lines();
    assert_eq!(lines.next(), Some("event: reset"));
    let data: serde_json::Value =
        serde_json::from_str(lines.next().unwrap().strip_prefix("data: ").unwrap()).unwrap();
    assert_eq!(
        data,
        serde_json::json!({
            "schema_version": "1.0",
            "kind": "reset",
            "reason": "alert_window_overrun"
        })
    );
    for (expected, event) in (2..=ALERT_WINDOW + 1).zip(&events) {
        assert!(matches!(event, EventPayload::Alert { alert } if alert.sequence == expected));
    }
    events.clear();
    alerts.record(window(ALERT_WINDOW + 1), &mut events);
    assert!(events.is_empty());
}

#[tokio::test]
async fn changes_to_an_old_alert_are_published_without_moving_its_rest_cursor() {
    let pg = crate::test_postgres::Cluster::create();
    let wait = Duration::from_secs(3);
    let db = Database::new(&pg.url(), wait, wait).unwrap();
    db.migrate().await.unwrap();
    let mut conn = db.connection().await.unwrap();
    sqlx::query(
        "INSERT INTO app.alert_events (id, condition, severity, phase, observed_at, disposition)
         SELECT gen_random_uuid(), 'smtp_unavailable', 'important', 'triggered', now(), 'in_app'
         FROM generate_series(1, $1)",
    )
    .bind(ALERT_WINDOW + 1)
    .execute(&mut *conn)
    .await
    .unwrap();
    let mut alerts = Alerts::default();
    let mut events = Vec::new();
    alerts.record(read_alerts(&db).await.unwrap(), &mut events);
    assert_eq!(events.len(), ALERT_WINDOW as usize);
    let id = sqlx::query_scalar::<_, String>(
        "UPDATE app.alert_events SET acknowledged_at = now() WHERE sequence = 1 RETURNING id::text",
    )
    .fetch_one(&mut *conn)
    .await
    .unwrap();
    events.clear();
    alerts.record(read_alerts(&db).await.unwrap(), &mut events);
    assert!(matches!(&events[..], [EventPayload::Alert { alert }]
        if alert.id == id && alert.acknowledged_at.is_some() && alert.duplicate_count == 0));
    sqlx::query(
        "UPDATE app.alert_events SET duplicate_count = duplicate_count + 1,
             last_duplicate_at = now() WHERE sequence = 1",
    )
    .execute(&mut *conn)
    .await
    .unwrap();
    events.clear();
    alerts.record(read_alerts(&db).await.unwrap(), &mut events);
    assert!(matches!(&events[..], [EventPayload::Alert { alert }]
        if alert.id == id && alert.duplicate_count == 1 && alert.last_duplicate_at.is_some()));
    sqlx::query("UPDATE app.alert_events SET acknowledged_at = acknowledged_at WHERE sequence = 1")
        .execute(&mut *conn)
        .await
        .unwrap();
    events.clear();
    alerts.record(read_alerts(&db).await.unwrap(), &mut events);
    assert!(events.is_empty());
    sqlx::query("UPDATE app.alert_events SET duplicate_count = duplicate_count + 1")
        .execute(&mut *conn)
        .await
        .unwrap();
    alerts.record(read_alerts(&db).await.unwrap(), &mut events);
    assert!(matches!(
        events.first(),
        Some(EventPayload::Reset {
            reason: EventResetReason::AlertWindowOverrun,
        })
    ));
}

#[tokio::test]
async fn running_jobs_do_not_hide_completions_at_the_discovery_limit() {
    use axum::{
        Json, Router,
        extract::{Path, Query},
        routing::get,
    };
    use std::collections::HashMap;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (state, _, _dir) = crate::events::tests::fixture(&url);
    let job = |id| Job {
        id,
        status: if matches!(id, 65 | 130) {
            JobStatus::Succeeded
        } else {
            JobStatus::Running
        },
        ..Default::default()
    };
    let router = Router::new()
        .route(
            "/api/v1/backtests",
            get(
                move |Query(params): Query<HashMap<String, String>>| async move {
                    let after: i64 = params.get("cursor").map_or(0, |s| s.parse().unwrap());
                    assert_eq!(params["limit"], "32");
                    let items = (after + 1..=131).take(32).map(job).collect();
                    Json(finance_client::models::Page::new(items))
                },
            ),
        )
        .route(
            "/api/v1/backtests/{id}",
            get(move |Path(id): Path<i64>| async move { Json(job(id)) }),
        );
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let mut jobs = Jobs::default();
    let mut completed = Vec::new();
    for (cursor, active) in [
        (32, 32),
        (64, 64),
        (96, 95),
        (128, 127),
        (130, 128),
        (130, 128),
    ] {
        for event in jobs.refresh(&state, Duration::from_secs(3)).await {
            if let EventPayload::Job { job } = event
                && !job.is_active()
            {
                completed.push(job.id);
            }
        }
        assert_eq!(jobs.cursor, Some(cursor));
        assert_eq!(jobs.active.len(), active);
        assert!(jobs.active.iter().any(|job| job.id == 1));
    }
    assert_eq!(completed, [65, 130]);
    // Once a detail frees a slot, the first untracked active job is retried.
    jobs.record(vec![JobObservation::Removed], []);
    jobs.refresh(&state, Duration::from_secs(3)).await;
    assert_eq!(jobs.cursor, Some(131));
    assert_eq!(jobs.active.len(), 128);
    server.abort();
}

#[tokio::test]
async fn alert_stamps_follow_commit_order_without_holding_the_clock_during_business_writes() {
    use sqlx::Connection;

    let pg = crate::test_postgres::Cluster::create();
    let wait = Duration::from_secs(3);
    let db = Database::new(&pg.url(), wait, wait).unwrap();
    db.migrate().await.unwrap();
    let mut first = db.write_connection().await.unwrap();
    let mut second = db.write_connection().await.unwrap();
    let mut transaction = first.begin().await.unwrap();
    let insert = "INSERT INTO app.alert_events
        (id, condition, severity, phase, observed_at, disposition)
        VALUES (gen_random_uuid(), 'smtp_unavailable', 'important', 'triggered', now(), 'in_app')
        RETURNING id::text";
    let early: String = sqlx::query_scalar(insert)
        .fetch_one(&mut *transaction)
        .await
        .unwrap();
    sqlx::query("SET lock_timeout = '1s'")
        .execute(&mut *second)
        .await
        .unwrap();
    let late: String = sqlx::query_scalar(insert)
        .fetch_one(&mut *second)
        .await
        .unwrap();
    let mut alerts = Alerts::default();
    let mut events = Vec::new();
    alerts.record(read_alerts(&db).await.unwrap(), &mut events);
    assert!(matches!(&events[..], [EventPayload::Alert {alert}] if alert.id == late));
    transaction.commit().await.unwrap();
    events.clear();
    alerts.record(read_alerts(&db).await.unwrap(), &mut events);
    assert!(matches!(&events[..], [EventPayload::Alert {alert}] if alert.id == early));
    let reads = read_alerts(&db).await.unwrap();
    assert!(reads[0].sequence > reads[1].sequence);
    assert_eq!(reads[0].id, early);
}
