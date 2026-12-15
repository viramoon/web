//! Exercise notification ordering against real outbox and attempt records.
use super::*;

#[tokio::test]
async fn only_earlier_open_alerts_of_the_same_rule_condition_and_subject_block() {
    let fixture = Fixture::create().await;
    let mail = FakeSmtp::default();
    let rule = fixture.rule(false).await;
    let other_rule = fixture.rule(false).await;
    let subject = Uuid::new_v4();
    let start = at("2026-11-27T01:00:00Z");
    let release = later(start, 60);
    let queue =
        |rule, subject, kind, delta| fixture.queue_event(rule, subject, kind, later(start, delta));
    // The first recovery has no surviving alert. A later cycle must not block it.
    let earlier = queue(rule, subject, "recovery", -1).await;
    let alert = queue(rule, subject, "alert", 0).await;
    let reminder = queue(rule, subject, "reminder", 1).await;
    let recovery = queue(rule, subject, "recovery", 2).await;
    let newer = queue(rule, subject, "alert", 3).await;
    let separate_rule = queue(other_rule, subject, "recovery", 4).await;
    let separate_subject = queue(rule, Uuid::new_v4(), "recovery", 5).await;
    let separate_condition = queue(rule, subject, "recovery", 6).await;

    // The event and outbox rule references are separate foreign keys. Keep
    // the outbox's ordering scope even for inconsistent historical metadata.
    sqlx::query(
        "UPDATE app.alert_events event SET rule_id = $2
         FROM app.notification_outbox job WHERE job.id = $1 AND job.event_id = event.id",
    )
    .bind(alert)
    .bind(other_rule)
    .execute(&fixture.pool)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE app.alert_events event SET condition = 'disk_critical'
         FROM app.notification_outbox job WHERE job.id = $1 AND job.event_id = event.id",
    )
    .bind(separate_condition)
    .execute(&fixture.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO app.notification_silences(alert_id, reason, started_by, started_at, until_at)
         SELECT event_id, 'synthetic pause', 'admin', $2, $3 FROM app.notification_outbox WHERE id = $1",
    )
    .bind(alert)
    .bind(start)
    .bind(release)
    .execute(&fixture.pool)
    .await
    .unwrap();
    sqlx::query("UPDATE app.notification_outbox SET available_at = $2 WHERE id = $1")
        .bind(newer)
        .bind(later(release, 60))
        .execute(&fixture.pool)
        .await
        .unwrap();

    let policy = NotificationPolicy::from_environment(|key| match key {
        "WEB_NOTIFIER_COOLDOWN_SECONDS" => Some("0".to_owned()),
        "WEB_NOTIFIER_NORMAL_HOURLY_LIMIT" => Some("1000".to_owned()),
        _ => None,
    })
    .unwrap();
    let dispatch = |time| dispatch_one(&fixture.db, &policy, &mail, move || time);
    let sent = || {
        mail.sent
            .lock()
            .unwrap()
            .iter()
            .map(|(id, _)| *id)
            .collect::<Vec<_>>()
    };
    let mut expected = vec![earlier, separate_rule, separate_subject, separate_condition];
    for _ in &expected {
        assert!(dispatch(later(start, 10)).await.unwrap());
    }
    assert!(!dispatch(later(start, 10)).await.unwrap());
    assert_eq!(sent(), expected);
    assert!(fixture.attempts(reminder).await.is_empty());
    assert!(fixture.attempts(recovery).await.is_empty());
    for id in [alert, reminder, recovery] {
        assert!(dispatch(release).await.unwrap());
        expected.push(id);
        assert_eq!(sent(), expected);
    }
    assert!(fixture.attempts(newer).await.is_empty());
}

#[tokio::test]
async fn a_retired_summary_member_blocks_until_replacement_and_retry_complete() {
    let fixture = Fixture::create().await;
    let mail = FakeSmtp::with_outcomes([DeliveryOutcome::Transient, DeliveryOutcome::Accepted]);
    let main_rule = fixture.rule(false).await;
    let rule = fixture.rule(false).await;
    let subject = Uuid::new_v4();
    let start = at("2026-11-27T01:00:00Z");
    let summary = fixture
        .queue_event(main_rule, Uuid::new_v4(), "alert", start)
        .await;
    let member = fixture
        .queue_event(rule, subject, "alert", later(start, 1))
        .await;
    let recovery = fixture
        .queue_event(rule, subject, "recovery", later(start, 2))
        .await;
    sqlx::query(
        "UPDATE app.notification_outbox SET status = 'suppressed', suppression_reason = 'rule_disabled'
         WHERE id = $1",
    )
    .bind(summary)
    .execute(&fixture.pool)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE app.notification_outbox SET status = 'summarized', summary_id = $2 WHERE id = $1",
    )
    .bind(member)
    .bind(summary)
    .execute(&fixture.pool)
    .await
    .unwrap();

    // The worker's SKIP LOCKED leaves the retired member without a replacement.
    let mut guard = fixture.pool.begin().await.unwrap();
    sqlx::query("SELECT FROM app.notification_rules WHERE id = $1 FOR UPDATE")
        .bind(rule)
        .execute(&mut *guard)
        .await
        .unwrap();
    let now = later(start, 10);
    assert!(!fixture.next(&mail, now).await);
    guard.rollback().await.unwrap();
    assert!(fixture.next(&mail, now).await);
    let replacement: Uuid =
        sqlx::query_scalar("SELECT id FROM app.notification_outbox WHERE replaces_id = $1")
            .bind(member)
            .fetch_one(&fixture.pool)
            .await
            .unwrap();
    assert!(!fixture.next(&mail, later(now, 29)).await);
    assert!(fixture.attempts(recovery).await.is_empty());
    assert!(fixture.next(&mail, later(now, 30)).await);
    assert!(fixture.next(&mail, later(now, 30)).await);
    assert_eq!(
        fixture.attempts(replacement).await,
        [AttemptOutcome::Transient, AttemptOutcome::Accepted]
    );
    assert_eq!(fixture.attempts(recovery).await, [AttemptOutcome::Accepted]);
    assert!(fixture.attempts(member).await.is_empty());
    assert_eq!(
        mail.sent
            .lock()
            .unwrap()
            .iter()
            .map(|(id, _)| *id)
            .collect::<Vec<_>>(),
        [replacement, replacement, recovery]
    );
}

#[tokio::test]
async fn accumulated_recoveries_do_not_rescan_the_history_for_each_candidate() {
    const CYCLES: i32 = 1_000;
    let fixture = Fixture::create().await;
    let mail = FakeSmtp::default();
    let rule = fixture.rule(false).await;
    let subject = Uuid::new_v4();
    let start = at("2026-11-24T01:00:00Z");
    let now = at("2026-11-27T01:00:00Z");
    // Each past alert has been accepted. Recoveries left in the queue must
    // not each scan all accepted alerts of this same rule and subject.
    sqlx::query(
        "WITH events AS (
             INSERT INTO app.alert_events
                 (id, rule_id, condition, severity, phase, incident_key, business_window, observed_at, disposition)
             SELECT gen_random_uuid(), $1, 'source_unavailable', 'important', phase, $2, stamp, stamp, 'pending'
             FROM generate_series(1, $3::integer) cycle
             CROSS JOIN (VALUES (0, 'triggered'), (1, 'recovered')) phases(n, phase)
             CROSS JOIN LATERAL (SELECT $4::timestamptz + (2 * cycle + n) * interval '1 minute' AS stamp) t
             ORDER BY stamp RETURNING *
         ), jobs AS (
             INSERT INTO app.notification_outbox
                 (id, event_id, rule_id, kind, priority, status, attempts, last_outcome, send_started_at,
                  created_at, available_at, updated_at)
             SELECT gen_random_uuid(), id, rule_id, CASE WHEN phase = 'triggered' THEN 'alert' ELSE 'recovery' END,
                    'normal', CASE WHEN phase = 'triggered' THEN 'accepted' ELSE 'pending' END,
                    (phase = 'triggered')::integer, CASE WHEN phase = 'triggered' THEN 'accepted' END,
                    CASE WHEN phase = 'triggered' THEN observed_at END, observed_at, observed_at, observed_at
             FROM events ORDER BY sequence RETURNING *
         )
         INSERT INTO app.notification_attempts (outbox_id, attempt, started_at, finished_at, outcome)
         SELECT id, 1, created_at, created_at, 'accepted' FROM jobs WHERE status = 'accepted'",
    )
    .bind(rule)
    .bind(subject)
    .bind(CYCLES)
    .bind(start)
    .execute(&fixture.pool)
    .await
    .unwrap();

    // Sample this reservation's table accesses before settlement. No timing
    // limits, query plan shape or statistics from other workers are needed.
    sqlx::raw_sql(
        "ANALYZE app.alert_events; ANALYZE app.notification_outbox; ANALYZE app.notification_attempts;
         CREATE TABLE app.reservation_reads (tuples bigint NOT NULL);
         CREATE FUNCTION app.count_reservation_reads() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
             INSERT INTO app.reservation_reads
             SELECT sum(seq_tup_read + idx_tup_fetch) FROM pg_stat_xact_user_tables
             WHERE schemaname = 'app' AND relname IN ('alert_events', 'notification_outbox');
             RETURN NEW;
         END $$;
         CREATE TRIGGER count_reservation_reads BEFORE INSERT ON app.notification_attempts
             FOR EACH ROW EXECUTE FUNCTION app.count_reservation_reads()",
    )
    .execute(&fixture.pool)
    .await
    .unwrap();

    assert!(fixture.next(&mail, now).await);
    let reads: i64 = sqlx::query_scalar("SELECT tuples FROM app.reservation_reads")
        .fetch_one(&fixture.pool)
        .await
        .unwrap();
    // Allow ample headroom for different index and sequential scan plans.
    assert!(
        reads > 0 && reads < i64::from(CYCLES) * 100,
        "{reads} tuples"
    );
    let (oldest, available, status): (Uuid, DateTime<Utc>, String) = sqlx::query_as(
        "SELECT id, available_at, status FROM app.notification_outbox
         WHERE kind = 'recovery' ORDER BY created_at LIMIT 1",
    )
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(available, later(start, 180));
    assert_eq!(status, "accepted");
    assert_eq!(fixture.attempts(oldest).await, [AttemptOutcome::Accepted]);
    assert_eq!(mail.sent.lock().unwrap()[0].0, oldest);
}

#[tokio::test]
async fn locked_alerts_keep_their_place_without_starving_an_unrelated_subject() {
    let fixture = Fixture::create().await;
    let mail = FakeSmtp::default();
    let rule = fixture.rule(false).await;
    let subject = Uuid::new_v4();
    let start = at("2026-11-27T01:00:00Z");
    let alert = fixture.queue_event(rule, subject, "alert", start).await;
    let recovery = fixture
        .queue_event(rule, subject, "recovery", later(start, 1))
        .await;
    let independent = fixture
        .queue_event(rule, Uuid::new_v4(), "recovery", later(start, 2))
        .await;
    let now = later(start, 3);
    // A blocked statement is an error, unlike an empty SKIP LOCKED result.
    let limited = Database::new(
        &format!("{}&options[lock_timeout]=200ms", fixture._cluster.url()),
        Duration::from_secs(2),
        Duration::from_secs(2),
    )
    .unwrap();
    let mut gate = fixture.pool.begin().await.unwrap();
    sqlx::query("LOCK app.notification_attempts IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *gate)
        .await
        .unwrap();
    let error = dispatch_one(&limited, &NotificationPolicy::default(), &mail, || now)
        .await
        .unwrap_err();
    assert_eq!(
        error
            .as_database_error()
            .and_then(|db| db.code())
            .as_deref(),
        Some("55P03")
    );
    gate.rollback().await.unwrap();
    limited.close().await;

    let mut head = fixture.pool.begin().await.unwrap();
    let mut tail = fixture.pool.begin().await.unwrap();
    for (txn, id) in [(&mut head, alert), (&mut tail, independent)] {
        sqlx::query("SELECT id FROM app.notification_outbox WHERE id = $1 FOR UPDATE")
            .bind(id)
            .fetch_one(&mut **txn)
            .await
            .unwrap();
    }
    // All eligible rows are locked. The unlocked recovery still waits for
    // its own earlier alert and the worker must not fabricate any attempt.
    assert!(!fixture.next(&mail, now).await);
    assert!(mail.sent.lock().unwrap().is_empty());
    assert!(fixture.attempts(recovery).await.is_empty());
    tail.rollback().await.unwrap();
    assert!(fixture.next(&mail, now).await);
    assert_eq!(
        fixture.attempts(independent).await,
        [AttemptOutcome::Accepted]
    );
    assert!(fixture.attempts(alert).await.is_empty());
    assert!(fixture.attempts(recovery).await.is_empty());
    head.rollback().await.unwrap();
    // The other subject just used this rule's cooldown. The newly unlocked
    // head is deferred and its recovery must keep waiting during that delay.
    let ready = later(now, 900);
    assert!(!fixture.next(&mail, now).await);
    assert_eq!(fixture.deferrals(alert).await, [("cooldown".into(), ready)]);
    assert!(!fixture.next(&mail, later(ready, -1)).await);
    assert!(fixture.attempts(recovery).await.is_empty());
    assert!(fixture.next(&mail, ready).await);
    assert_eq!(fixture.attempts(alert).await, [AttemptOutcome::Accepted]);
    assert!(fixture.next(&mail, ready).await);
    assert_eq!(fixture.attempts(recovery).await, [AttemptOutcome::Accepted]);
    assert_eq!(mail.sent.lock().unwrap().len(), 3);
}
