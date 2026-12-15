//! Disconnect the isolated PostgreSQL sender while the relay owns the message.
use super::*;

struct Relay {
    entered: Arc<Notify>,
    release: Arc<Notify>,
    outcome: DeliveryOutcome,
}

impl NotificationChannel for Relay {
    fn validate(&self) -> Result<(), ChannelConfigError> {
        Ok(())
    }

    async fn test(&self, _: Uuid) -> DeliveryOutcome {
        unreachable!("the fixture queues an alert")
    }

    async fn send(&self, _: Uuid, _: MailKind) -> DeliveryOutcome {
        self.entered.notify_one();
        self.release.notified().await;
        self.outcome
    }
}

struct Pending {
    release: Arc<Notify>,
    task: tokio::task::JoinHandle<Result<bool, sqlx::Error>>,
}

impl Pending {
    async fn disconnect(fixture: &Fixture, now: DateTime<Utc>, outcome: DeliveryOutcome) -> Self {
        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let relay = Relay {
            entered: entered.clone(),
            release: release.clone(),
            outcome,
        };
        let db = fixture.db.clone();
        let task = tokio::spawn(async move {
            dispatch_one(&db, &NotificationPolicy::default(), &relay, || now).await
        });
        tokio::time::timeout(Duration::from_secs(8), entered.notified())
            .await
            .unwrap();
        // This test's private cluster has one database-wide sender lock.
        let owners: Vec<i32> = sqlx::query_scalar(
            "SELECT pid FROM pg_locks WHERE locktype = 'advisory' AND granted
             AND database = (SELECT oid FROM pg_database WHERE datname = current_database())",
        )
        .fetch_all(&fixture.pool)
        .await
        .unwrap();
        assert_eq!(owners.len(), 1);
        let closed: bool = sqlx::query_scalar("SELECT pg_terminate_backend($1, 3000)")
            .bind(owners[0])
            .fetch_one(&fixture.pool)
            .await
            .unwrap();
        assert!(closed);
        Self { release, task }
    }

    async fn finish(self) -> Result<bool, sqlx::Error> {
        self.release.notify_one();
        tokio::time::timeout(Duration::from_secs(7), self.task)
            .await
            .unwrap()
            .unwrap()
    }
}

async fn queue(fixture: &Fixture, now: DateTime<Utc>) -> Uuid {
    let rule = fixture.rule(false).await;
    fixture
        .queue_event(rule, Uuid::new_v4(), "alert", now)
        .await
}

#[tokio::test]
async fn a_confirmed_receipt_survives_a_lost_sender_session() {
    let fixture = Fixture::create().await;
    let now = at("2026-11-27T02:00:00Z");
    let id = queue(&fixture, now).await;
    let sender = Pending::disconnect(&fixture, now, DeliveryOutcome::Accepted).await;
    assert!(sender.finish().await.unwrap());
    assert_eq!(fixture.attempts(id).await, [AttemptOutcome::Accepted]);
    assert_eq!(health(&fixture.db).await.state, NotificationState::Healthy);
    let extra = FakeSmtp::default();
    for offset in [65, 95] {
        assert!(!fixture.next(&extra, later(now, offset)).await);
    }
    assert!(extra.sent.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_late_receipt_cannot_settle_a_newer_sending_attempt() {
    let fixture = Fixture::create().await;
    let now = at("2026-11-27T02:00:00Z");
    let id = queue(&fixture, now).await;
    let first = Pending::disconnect(&fixture, now, DeliveryOutcome::Accepted).await;
    assert!(!fixture.next(&FakeSmtp::default(), later(now, 65)).await);
    let second = Pending::disconnect(&fixture, later(now, 95), DeliveryOutcome::Accepted).await;
    assert!(first.finish().await.is_err());
    assert_eq!(
        fixture.attempts(id).await,
        [AttemptOutcome::Interrupted, AttemptOutcome::Sending]
    );
    assert_eq!(health(&fixture.db).await.state, NotificationState::Degraded);
    assert!(second.finish().await.unwrap());
    assert_eq!(
        fixture.attempts(id).await,
        [AttemptOutcome::Interrupted, AttemptOutcome::Accepted]
    );
}

#[tokio::test]
async fn a_committed_result_is_recognized_without_repeating_health_or_retry_updates() {
    let fixture = Fixture::create().await;
    let now = at("2026-11-27T02:00:00Z");
    let id = queue(&fixture, now).await;
    let sender = Pending::disconnect(&fixture, now, DeliveryOutcome::Transient).await;
    // Model a lost COMMIT response by publishing the completed attempt before
    // the sender can reconnect. The persisted retry date must win.
    let mut tx = fixture.pool.begin().await.unwrap();
    sqlx::query("UPDATE app.notification_attempts SET outcome='transient', finished_at=$2 WHERE outbox_id=$1")
        .bind(id).bind(later(now, 1)).execute(&mut *tx).await.unwrap();
    sqlx::query("UPDATE app.notification_outbox SET status='pending', last_outcome='transient', available_at=$2 WHERE id=$1")
        .bind(id).bind(later(now, 31)).execute(&mut *tx).await.unwrap();
    sqlx::query("UPDATE app.notification_health SET state='degraded', failure_count=1, failure_since=$1, last_outcome='transient'")
        .bind(later(now, 1)).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    assert!(sender.finish().await.unwrap());
    let count: i64 =
        sqlx::query_scalar("SELECT failure_count FROM app.notification_health WHERE singleton")
            .fetch_one(&fixture.pool)
            .await
            .unwrap();
    assert_eq!(count, 1);
    let mail = FakeSmtp::default();
    assert!(!fixture.next(&mail, later(now, 30)).await);
    assert!(fixture.next(&mail, later(now, 31)).await);
    assert_eq!(
        fixture.attempts(id).await,
        [AttemptOutcome::Transient, AttemptOutcome::Accepted]
    );
}

#[tokio::test]
async fn an_unavailable_database_preserves_the_original_unknown_attempt() {
    let fixture = Fixture::create().await;
    let now = at("2026-11-27T02:00:00Z");
    let id = queue(&fixture, now).await;
    let sender = Pending::disconnect(&fixture, now, DeliveryOutcome::Accepted).await;
    fixture._cluster.stop();
    assert!(sender.finish().await.is_err());
    fixture._cluster.start();
    assert_eq!(fixture.attempts(id).await, [AttemptOutcome::Sending]);
    assert!(!fixture.next(&FakeSmtp::default(), later(now, 64)).await);
    assert_eq!(fixture.attempts(id).await, [AttemptOutcome::Sending]);
}
