use super::{ABANDONED_AFTER, NotificationHealth, NotificationPolicy, delivery_settlement};
use crate::{
    database::Database,
    integrations::store::finish_smtp_test,
    notifications::{
        channel::{
            DeliveryOutcome, NotificationChannel, PRIMARY_REQUIRED, PreparedSnapshot, SmtpProfile,
        },
        model::{AttemptOutcome, Condition, DeliveryKind},
        store::lock_rule_updates,
    },
};
use chrono::{DateTime, Utc};
use sqlx::{Acquire, PgConnection, Postgres, Transaction, pool::PoolConnection};
use tokio::sync::watch;
use uuid::Uuid;

// One transport, one database-wide sender. This session lock spans reservation,
// SMTP and completion, with no SQL transaction held over the network request.
const SENDER_LOCK: i64 = 6_758_026_211_706_146_534;

const SMTP_ROUTE: &str = "
    SELECT version.smtp_snapshot_id AS active_snapshot,
           CASE WHEN version.version IS NOT NULL THEN version.smtp_snapshot_id IS NOT NULL
                ELSE NOT EXISTS (
                    SELECT FROM app.integration_audit audit
                    WHERE audit.integration_id = config.id AND audit.action = 'disabled'
                ) END AS delivery_enabled
    FROM (VALUES (1)) fallback(row)
    LEFT JOIN app.integration_configs config ON config.connector = 'smtp'
    LEFT JOIN app.integration_versions version
      ON version.integration_id = config.id AND version.state = 'active'";

const RETIRABLE_SUMMARIES: &str = "
    summary.status = 'pending' AND summary.kind = 'alert' AND EXISTS (
        SELECT FROM app.notification_outbox member
        WHERE member.summary_id = summary.id AND (
            member.suppression_reason IS NOT NULL OR (
                summary.available_at <= $1 AND (
                    app.notification_silence_overlaps(summary.rule_id, summary.event_id, $1, $1)
                    OR app.notification_silence_overlaps(member.rule_id, member.event_id, $1, $1)
                )
            )
        )
    )";

// Status makes these two sets disjoint. Keep the joins separate so even a
// large set of retired jobs can use the membership index or a single hash join.
// A disabled leader may still have eligible members.
const REQUEUEABLE_ALERTS: &str = "
    FROM (
        SELECT job.id, job.event_id, job.rule_id, job.kind, job.priority, job.available_at, job.defer_reason
        FROM app.notification_outbox job
        WHERE job.status = 'suppressed' AND job.suppression_reason IS NULL
        UNION ALL
        SELECT item.id, item.event_id, item.rule_id, item.kind, item.priority,
               greatest(item.available_at, summary.available_at), item.defer_reason
        FROM app.notification_outbox item
        JOIN app.notification_outbox summary ON summary.id = item.summary_id
        WHERE summary.status = 'suppressed' AND item.status = 'summarized'
          AND item.suppression_reason IS NULL
    ) member
    JOIN app.alert_events event ON event.id = member.event_id
    JOIN app.notification_rules rule ON rule.id = member.rule_id
    WHERE rule.enabled AND rule.email_enabled
      AND rule.condition = event.condition
      AND NOT EXISTS (SELECT FROM app.notification_outbox retry WHERE retry.replaces_id = member.id)";

pub(super) struct Job {
    pub(super) id: Uuid,
    pub(super) kind: DeliveryKind,
    pub(super) condition: Option<Condition>,
    pub(super) count: u64,
    pub(super) candidate_profile: Option<SmtpProfile>,
    pub(super) snapshot: Option<PreparedSnapshot>,
    pub(super) integration_test_id: Option<Uuid>,
    attempt: i32,
}

#[derive(sqlx::FromRow)]
struct Pending {
    id: Uuid,
    kind: DeliveryKind,
    condition: Option<Condition>,
    attempts: i32,
    member_count: i64,
    candidate_profile: Option<SmtpProfile>,
    snapshot_id: Option<Uuid>,
    integration_test_id: Option<Uuid>,
}

#[derive(sqlx::FromRow)]
struct Sending {
    id: Uuid,
    kind: DeliveryKind,
    attempts: i32,
    send_started_at: DateTime<Utc>,
    integration_test_id: Option<Uuid>,
}

pub(super) async fn valid_time_zone(db: &Database, name: &str) -> Result<bool, sqlx::Error> {
    let mut db = db.connection().await?;
    sqlx::query_scalar("SELECT EXISTS (SELECT FROM pg_timezone_names WHERE name = $1)")
        .bind(name)
        .fetch_one(&mut *db)
        .await
}

pub(super) enum SmtpTransport {
    Available {
        delivery_enabled: bool,
        active_snapshot: Option<PreparedSnapshot>,
    },
    Unavailable(&'static str),
}

#[derive(PartialEq, sqlx::FromRow)]
struct SmtpRoute {
    active_snapshot: Option<Uuid>,
    delivery_enabled: bool,
}

impl SmtpRoute {
    async fn read(db: &mut PgConnection) -> Result<Self, sqlx::Error> {
        sqlx::query_as(SMTP_ROUTE).fetch_one(db).await
    }
}

pub(super) async fn smtp_transport(
    db: &mut PgConnection,
    channel: &impl NotificationChannel,
) -> Result<SmtpTransport, sqlx::Error> {
    let route = SmtpRoute::read(db).await?;
    Ok(resolve_smtp_transport(route.active_snapshot, route.delivery_enabled, channel).await)
}

// The schema permits one SMTP integration, one pending test and one outbox row per test.
pub(super) async fn pending_candidate_snapshot(
    db: &Database,
) -> Result<Option<(Uuid, Uuid)>, sqlx::Error> {
    let mut connection = db.connection().await?;
    sqlx::query_as(
        "SELECT job.id, job.smtp_snapshot_id
         FROM app.integration_configs config
         JOIN app.integration_tests test ON test.integration_id = config.id
         JOIN app.notification_outbox job ON job.integration_test_id = test.id
         WHERE config.connector = 'smtp' AND test.status = 'pending'
           AND job.status IN ('pending', 'sending') AND job.smtp_snapshot_id IS NOT NULL",
    )
    .fetch_optional(&mut *connection)
    .await
}

async fn resolve_smtp_transport(
    snapshot_id: Option<Uuid>,
    delivery_enabled: bool,
    channel: &impl NotificationChannel,
) -> SmtpTransport {
    let active_snapshot = if let Some(id) = snapshot_id {
        let Some(snapshot) = channel.prepare_snapshot(id).await else {
            return SmtpTransport::Unavailable("active SMTP snapshot is unavailable");
        };
        Some(snapshot)
    } else {
        if delivery_enabled && !channel.primary_available() {
            return SmtpTransport::Unavailable(PRIMARY_REQUIRED.reason());
        }
        None
    };
    SmtpTransport::Available {
        delivery_enabled,
        active_snapshot,
    }
}

async fn stopping(shutdown: &mut Option<&mut watch::Receiver<bool>>) {
    match shutdown {
        Some(stop) => {
            let _ = stop.wait_for(|stopping| *stopping).await;
        }
        None => std::future::pending().await,
    }
}

pub(super) async fn claim(
    db: &Database,
    policy: &NotificationPolicy,
    channel: &impl NotificationChannel,
    paused_candidate: Option<Uuid>,
    clock: impl Fn() -> DateTime<Utc>,
    mut shutdown: Option<&mut watch::Receiver<bool>>,
) -> Result<Option<(PoolConnection<Postgres>, Job)>, sqlx::Error> {
    let Some(mut lock) = tokio::select!(
        biased;
        () = stopping(&mut shutdown) => return Ok(None),
        result = acquire_sender(db, &clock) => result?,
    ) else {
        return Ok(None);
    };
    // Dropping preparation rolls back the uncommitted attempt and closes
    // the dedicated sender connection, including its session lock.
    let Some((tx, job)) = tokio::select!(
        biased;
        () = stopping(&mut shutdown) => return Ok(None),
        result = prepare(&mut lock, policy, channel, paused_candidate, clock) => result?,
    ) else {
        unlock_sender(&mut lock).await?;
        return Ok(None);
    };
    if shutdown.is_some_and(|stop| stop.has_changed().is_err() || *stop.borrow()) {
        return Ok(None);
    }
    // Once COMMIT starts, wait for its result under the normal DB deadline.
    // Only confirmed reservations proceed to snapshot capture, SMTP and settlement.
    tx.commit().await?;
    Ok(Some((lock, job)))
}

async fn acquire_sender(
    db: &Database,
    clock: impl Fn() -> DateTime<Utc>,
) -> Result<Option<PoolConnection<Postgres>>, sqlx::Error> {
    let has_work = {
        let mut read_conn = db.connection().await?;
        sqlx::query_scalar::<_, bool>(&format!(
            "SELECT EXISTS (SELECT FROM app.notification_outbox job
             WHERE (status = 'pending' AND available_at <= $1
                    AND NOT app.notification_silence_overlaps(job.rule_id, job.event_id, $1, $1))
                 OR status = 'sending')
             OR EXISTS (SELECT 1 FROM app.notification_outbox summary WHERE {RETIRABLE_SUMMARIES})
             OR EXISTS (SELECT 1 {REQUEUEABLE_ALERTS})",
        ))
        .bind(clock())
        .fetch_one(&mut *read_conn)
        .await?
    };
    if !has_work {
        return Ok(None);
    }
    let mut lock = db.write_connection().await?;
    let locked: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock($1)")
        .bind(SENDER_LOCK)
        .fetch_one(&mut *lock)
        .await?;
    Ok(locked.then_some(lock))
}

async fn prepare<'a>(
    lock: &'a mut PgConnection,
    policy: &NotificationPolicy,
    channel: &impl NotificationChannel,
    paused_candidate: Option<Uuid>,
    clock: impl Fn() -> DateTime<Utc>,
) -> Result<Option<(Transaction<'a, Postgres>, Job)>, sqlx::Error> {
    let mut tx = lock.begin().await?;
    lock_rule_updates(&mut tx).await?;
    let route = SmtpRoute::read(&mut tx).await?;
    let SmtpTransport::Available {
        delivery_enabled,
        active_snapshot,
    } = resolve_smtp_transport(route.active_snapshot, route.delivery_enabled, channel).await
    else {
        tx.rollback().await?;
        return Ok(None);
    };
    let now = clock();
    let snapshot_storage_available = channel.snapshot_storage_available();
    if let Some(active) = sqlx::query_as::<_, Sending>(
        "SELECT id, kind, attempts, send_started_at, integration_test_id FROM app.notification_outbox
         WHERE status = 'sending' FOR UPDATE",
    )
    .fetch_optional(&mut *tx)
    .await?
    {
        // A versioned test can spend one extra DB deadline capturing and pinning
        // the snapshot between reservation and transport start.
        let abandonment = if active.integration_test_id.is_some() {
            ABANDONED_AFTER + chrono::TimeDelta::seconds(5)
        } else {
            ABANDONED_AFTER
        };
        if active.send_started_at + abandonment > now {
            tx.rollback().await?;
            return Ok(None);
        }
        let job = Job {
            id: active.id,
            kind: active.kind,
            condition: None,
            attempt: active.attempts,
            count: 1,
            candidate_profile: None,
            snapshot: None,
            integration_test_id: active.integration_test_id,
        };
        let outcome = AttemptOutcome::Interrupted;
        let retry_at = outcome.next_attempt(job.attempt).map(|delay| now + delay);
        settle(&mut tx, &job, outcome, now, retry_at).await?;
    }
    if snapshot_storage_available {
        sqlx::query(
            "UPDATE app.notification_outbox job SET status = 'suppressed', updated_at = $1
             FROM app.integration_tests test
             WHERE job.integration_test_id = test.id AND job.status = 'pending' AND test.status <> 'pending'",
        )
        .bind(now)
        .execute(&mut *tx)
        .await?;
    }
    if delivery_enabled {
        replace_suppressed_summaries(&mut tx, now).await?;
    }
    let quiet = if delivery_enabled {
        quiet_until(&mut tx, policy, now).await?
    } else {
        None
    };
    // Keep the fresh route check, policy decisions and membership in a single
    // statement. The SMTP call itself still occurs after this transaction.
    let Some(pending) = sqlx::query_as::<_, Pending>(&format!(
        include_str!("reserve.sql"),
        smtp_route = SMTP_ROUTE
    ))
    .bind(now)
    .bind(route.active_snapshot)
    .bind(delivery_enabled)
    .bind(snapshot_storage_available)
    .bind(paused_candidate)
    .bind(quiet)
    .bind(policy.urgent_bypasses_quiet)
    .bind(policy.cooldown_seconds)
    .bind(policy.normal_hourly_limit)
    .bind(policy.urgent_hourly_limit)
    .fetch_optional(&mut *tx)
    .await?
    else {
        // An empty reservation may still have provisional recovery or policy
        // updates. Only publish those if the route they were computed for still applies.
        if SmtpRoute::read(&mut tx).await? == route {
            tx.commit().await?;
        } else {
            tx.rollback().await?;
        }
        return Ok(None);
    };
    let snapshot = if pending.integration_test_id.is_some() {
        pending.snapshot_id.map(PreparedSnapshot::ById)
    } else {
        active_snapshot
    };
    let attempt = pending.attempts + 1;
    sqlx::query(
        "UPDATE app.notification_outbox
         SET status = 'sending', attempts = $2, send_started_at = $3, updated_at = $3
         WHERE id = $1",
    )
    .bind(pending.id)
    .bind(attempt)
    .bind(now)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO app.notification_attempts (outbox_id, attempt, started_at, outcome)
         VALUES ($1, $2, $3, 'sending')",
    )
    .bind(pending.id)
    .bind(attempt)
    .bind(now)
    .execute(&mut *tx)
    .await?;
    if pending.integration_test_id.is_none() {
        sqlx::query("UPDATE app.notification_health SET last_attempt_at = $1 WHERE singleton")
            .bind(now)
            .execute(&mut *tx)
            .await?;
    }
    Ok(Some((
        tx,
        Job {
            id: pending.id,
            kind: pending.kind,
            condition: pending.condition,
            count: pending.member_count as u64,
            attempt,
            candidate_profile: pending.candidate_profile,
            snapshot,
            integration_test_id: pending.integration_test_id,
        },
    )))
}

async fn replace_suppressed_summaries(
    db: &mut PgConnection,
    now: DateTime<Utc>,
) -> Result<(), sqlx::Error> {
    // Retire the old summary if it can no longer send with its original membership.
    // Manually silenced alerts keep their replacements pending until eligible.
    sqlx::query(&format!(
        "UPDATE app.notification_outbox summary SET status = 'suppressed', updated_at = $1
         WHERE {RETIRABLE_SUMMARIES}"
    ))
    .bind(now)
    .execute(&mut *db)
    .await?;

    // Preserve the membership and attempts under the old Message-ID. Each
    // eligible alert can join a new summary using a fresh outbox entry.
    sqlx::query(&format!(
        "INSERT INTO app.notification_outbox (id, event_id, rule_id, kind, priority,
             created_at, available_at, updated_at, defer_reason, replaces_id)
         SELECT gen_random_uuid(), member.event_id, member.rule_id, member.kind, member.priority,
                $1, member.available_at, $1, member.defer_reason, member.id
         {REQUEUEABLE_ALERTS}
         FOR SHARE OF rule SKIP LOCKED
         ON CONFLICT (replaces_id) DO NOTHING"
    ))
    .bind(now)
    .execute(db)
    .await?;
    Ok(())
}

async fn quiet_until(
    db: &mut PgConnection,
    policy: &NotificationPolicy,
    now: DateTime<Utc>,
) -> Result<Option<DateTime<Utc>>, sqlx::Error> {
    if policy.quiet_start == policy.quiet_end {
        return Ok(None);
    }
    // Compare instants, not only the displayed wall-clock hour, so a repeated
    // time during a fall-back cannot open and close the quiet interval twice.
    sqlx::query_scalar(include_str!("quiet.sql"))
        .bind(&policy.time_zone)
        .bind(now)
        .bind(policy.quiet_start)
        .bind(policy.quiet_end)
        .fetch_one(db)
        .await
}

/// Persist the capture before sending. The caller holds the sender advisory lock.
pub(super) async fn pin_snapshot(
    db: &mut PgConnection,
    job_id: Uuid,
    snapshot_id: Uuid,
) -> Result<(), sqlx::Error> {
    let count = sqlx::query(
        "UPDATE app.notification_outbox SET smtp_snapshot_id = $2
         WHERE id = $1 AND status = 'sending' AND integration_test_id IS NOT NULL
           AND smtp_snapshot_id IS NULL",
    )
    .bind(job_id)
    .bind(snapshot_id)
    .execute(db)
    .await?
    .rows_affected();
    if count == 1 {
        Ok(())
    } else {
        Err(sqlx::Error::Protocol(
            "SMTP snapshot could not be pinned".into(),
        ))
    }
}

pub(super) async fn finish(
    db: &Database,
    mut sender: PoolConnection<Postgres>,
    job: &Job,
    delivery: DeliveryOutcome,
    now: DateTime<Utc>,
) -> Result<(), sqlx::Error> {
    let (outcome, retry_after) =
        delivery_settlement(delivery, job.attempt, job.integration_test_id.is_some());
    let retry_at = retry_after.map(|delay| now + delay);
    let result = async {
        let mut tx = sender.begin().await?;
        settle(&mut tx, job, outcome, now, retry_at).await?;
        tx.commit().await?;
        unlock_sender(&mut sender).await
    }
    .await;
    let Err(error) = result else { return Ok(()) };
    if !disconnected(&error) {
        return Err(error);
    }
    drop(sender);

    // SMTP can outlive an idle sender session. Reconcile once, inside the
    // original settlement deadline. The old COMMIT might already be durable.
    let mut connection = db.transaction_connection().await?;
    let mut tx = connection.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(SENDER_LOCK)
        .execute(&mut *tx)
        .await?;
    let current = sqlx::query_as::<_, (AttemptOutcome, bool)>(
        "SELECT attempt.outcome, job.status = 'sending'
         FROM app.notification_outbox job
         JOIN app.notification_attempts attempt
           ON attempt.outbox_id = job.id AND attempt.attempt = job.attempts
         WHERE job.id = $1 AND job.attempts = $2
         FOR UPDATE OF job, attempt",
    )
    .bind(job.id)
    .bind(job.attempt)
    .fetch_optional(&mut *tx)
    .await?;
    match current {
        Some((AttemptOutcome::Sending, true)) => {
            settle(&mut tx, job, outcome, now, retry_at).await?;
        }
        Some((saved, false)) if saved == outcome => {}
        _ => return Err(error),
    }
    tx.commit().await
}

fn disconnected(error: &sqlx::Error) -> bool {
    match error {
        sqlx::Error::Io(_) | sqlx::Error::Tls(_) => true,
        sqlx::Error::Database(error) => error.code().is_some_and(|code| {
            code.starts_with("08") || matches!(&*code, "57P01" | "57P02" | "57P05" | "25P03")
        }),
        _ => false,
    }
}

async fn unlock_sender(db: &mut PgConnection) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT pg_advisory_unlock($1)")
        .bind(SENDER_LOCK)
        .execute(db)
        .await?;
    Ok(())
}

async fn settle(
    db: &mut PgConnection,
    job: &Job,
    outcome: AttemptOutcome,
    now: DateTime<Utc>,
    retry_at: Option<DateTime<Utc>>,
) -> Result<(), sqlx::Error> {
    let status = match outcome {
        AttemptOutcome::Accepted => "accepted",
        _ if retry_at.is_some() => "pending",
        _ => "failed",
    };
    sqlx::query(
        "UPDATE app.notification_attempts SET outcome = $3, finished_at = greatest(started_at, $4)
         WHERE outbox_id = $1 AND attempt = $2 AND outcome = 'sending'",
    )
    .bind(job.id)
    .bind(job.attempt)
    .bind(outcome)
    .bind(now)
    .execute(&mut *db)
    .await?;
    sqlx::query(
        "UPDATE app.notification_outbox SET status = CASE
             WHEN $2 = 'pending' AND suppression_reason IS NOT NULL THEN 'suppressed' ELSE $2 END,
             last_outcome = $3,
             updated_at = $4, available_at = coalesce($5, available_at)
         WHERE id = $1 AND status = 'sending'",
    )
    .bind(job.id)
    .bind(status)
    .bind(outcome)
    .bind(now)
    .bind(retry_at)
    .execute(&mut *db)
    .await?;
    if let Some(test_id) = job.integration_test_id {
        if retry_at.is_none() {
            let id = sqlx::query_scalar(
                "SELECT integration_id FROM app.integration_tests WHERE id = $1",
            )
            .bind(test_id)
            .fetch_one(&mut *db)
            .await?;
            finish_smtp_test(db, id, test_id, outcome).await?;
        }
        Ok(())
    } else {
        track_health(db, outcome, now).await
    }
}

async fn track_health(
    db: &mut PgConnection,
    outcome: AttemptOutcome,
    now: DateTime<Utc>,
) -> Result<(), sqlx::Error> {
    let failure_count: i64 = sqlx::query_scalar(
        "SELECT failure_count FROM app.notification_health WHERE singleton FOR UPDATE",
    )
    .fetch_one(&mut *db)
    .await?;
    if outcome != AttemptOutcome::Accepted {
        sqlx::query(
            "UPDATE app.notification_health SET state = 'degraded', last_outcome = $1,
                 failure_since = coalesce(failure_since, $2), failure_count = failure_count + 1
             WHERE singleton",
        )
        .bind(outcome)
        .bind(now)
        .execute(&mut *db)
        .await?;
        if failure_count == 0 {
            health_event(db, "triggered", now).await?;
        }
        return Ok(());
    }
    sqlx::query(
        "UPDATE app.notification_health SET state = 'healthy', last_outcome = 'accepted',
             failure_since = NULL, failure_count = 0, last_accepted_at = $1 WHERE singleton",
    )
    .bind(now)
    .execute(&mut *db)
    .await?;
    if failure_count > 0 {
        // An older digest can confirm recovery from a new failure streak. Its
        // payload stays unchanged, so this streak always gets its own digest.
        let event_id = health_event(db, "recovered", now).await?;
        sqlx::query(
            "INSERT INTO app.notification_outbox
                 (id, event_id, kind, priority, created_at, available_at, updated_at, digest_count)
             VALUES ($1, $2, 'outage_digest', 'normal', $3, $3, $3, $4)",
        )
        .bind(Uuid::new_v4())
        .bind(event_id)
        .bind(now)
        .bind(failure_count)
        .execute(&mut *db)
        .await?;
    }
    Ok(())
}

async fn health_event(
    db: &mut PgConnection,
    phase: &str,
    now: DateTime<Utc>,
) -> Result<Uuid, sqlx::Error> {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO app.alert_events
             (id, condition, severity, phase, observed_at, created_at, disposition)
         VALUES ($1, 'smtp_unavailable', 'important', $2, $3, $3, 'in_app')",
    )
    .bind(id)
    .bind(phase)
    .bind(now)
    .execute(db)
    .await?;
    Ok(id)
}

pub(super) async fn health(db: &Database) -> Result<NotificationHealth, sqlx::Error> {
    let mut db = db.connection().await?;
    sqlx::query_as(
        "SELECT state, failure_since, last_attempt_at, last_accepted_at, last_outcome
         FROM app.notification_health WHERE singleton",
    )
    .fetch_one(&mut *db)
    .await
}

#[cfg(test)]
mod transport_tests {
    use super::*;
    use crate::notifications::channel::EmailChannels;
    use std::{fs, os::unix::fs::DirBuilderExt};

    #[tokio::test]
    async fn active_smtp_route_requires_and_loads_the_bound_snapshot() {
        let root = tempfile::tempdir_in("/tmp").unwrap();
        let public = root.path().join("static");
        fs::create_dir(&public).unwrap();
        let snapshots = root.path().join("snapshots");
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&snapshots)
            .unwrap();
        let primary = |key: &str| match key {
            "WEB_SMTP_HOST" => Some("127.0.0.1".into()),
            "WEB_SMTP_FROM" => Some("sender@example.invalid".into()),
            "WEB_SMTP_TO" => Some("receiver@example.invalid".into()),
            _ => None,
        };
        let storage = |key: &str| match key {
            "WEB_STATIC_ROOT" => Some(public.to_str().unwrap().into()),
            "WEB_SMTP_SNAPSHOT_DIR" => Some(snapshots.to_str().unwrap().into()),
            _ => None,
        };
        let original =
            EmailChannels::for_notifier(|key| primary(key).or_else(|| storage(key))).unwrap();
        let snapshot_id = original
            .capture_profile(SmtpProfile::Primary)
            .await
            .unwrap();

        let without_storage = EmailChannels::for_notifier(primary).unwrap();
        assert!(matches!(
            resolve_smtp_transport(Some(snapshot_id), true, &without_storage).await,
            SmtpTransport::Unavailable("active SMTP snapshot is unavailable")
        ));
        let restarted = EmailChannels::for_notifier(storage).unwrap();
        assert!(matches!(
            resolve_smtp_transport(None, true, &restarted).await,
            SmtpTransport::Unavailable("a usable SMTP primary profile is required")
        ));
        assert!(matches!(
            resolve_smtp_transport(Some(snapshot_id), true, &restarted).await,
            SmtpTransport::Available {
                active_snapshot: Some(PreparedSnapshot::Loaded(_)),
                delivery_enabled: true,
            }
        ));
        fs::write(
            snapshots.join(format!("{snapshot_id}.smtp")),
            b"synthetic invalid capture",
        )
        .unwrap();
        assert!(matches!(
            resolve_smtp_transport(Some(snapshot_id), true, &original).await,
            SmtpTransport::Unavailable("active SMTP snapshot is unavailable")
        ));
    }
}
