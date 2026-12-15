//! Synthetic alert metadata with a process-local SMTP substitute and isolated PostgreSQL.

mod ordering;
mod quiet;
mod silence;

use super::postgres::Cluster;
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode, header::CACHE_CONTROL},
};
use chrono::{DateTime, TimeDelta, Utc};
use sqlx::PgPool;
use std::{
    collections::VecDeque,
    fs::OpenOptions,
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::Notify;
use tower::ServiceExt;
use uuid::Uuid;
use web::{
    AppState,
    auth::WriteAccess,
    config::Settings,
    database::Database,
    finance::Finance,
    notifications::{
        channel::{
            ChannelConfigError, DeliveryOutcome, MailKind, NotificationChannel, SmtpProfile,
        },
        model::{AttemptOutcome, Condition},
        worker::{NotificationPolicy, NotificationState, dispatch_one, health},
    },
    router,
};

fn at(value: &str) -> DateTime<Utc> {
    value.parse().unwrap()
}

fn later(time: DateTime<Utc>, seconds: i64) -> DateTime<Utc> {
    time + TimeDelta::seconds(seconds)
}

struct Fixture {
    db: Database,
    pool: PgPool,
    _cluster: Cluster,
}

impl Fixture {
    async fn create() -> Self {
        let cluster = Cluster::create();
        let db = Database::new(
            &cluster.url(),
            Duration::from_secs(2),
            Duration::from_secs(2),
        )
        .unwrap();
        db.migrate().await.unwrap();
        let pool = PgPool::connect(&cluster.url()).await.unwrap();
        Self {
            db,
            pool,
            _cluster: cluster,
        }
    }

    async fn rule(&self, urgent: bool) -> Uuid {
        let id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO app.notification_rules
             (id, condition, severity, enabled, email_enabled, min_occurrences)
             VALUES ($1, 'source_unavailable', $2, true, true, 1)",
        )
        .bind(id)
        .bind(if urgent { "urgent" } else { "important" })
        .execute(&self.pool)
        .await
        .unwrap();
        id
    }

    async fn queue_event(
        &self,
        rule: Uuid,
        incident: Uuid,
        kind: &str,
        now: DateTime<Utc>,
    ) -> Uuid {
        let phase = if kind == "recovery" {
            "recovered"
        } else {
            "triggered"
        };
        let event_id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO app.alert_events
                (id, rule_id, condition, severity, phase, incident_key, business_window, observed_at, disposition)
             SELECT $1, id, condition, severity, $3, $4, $5, $5, 'pending'
             FROM app.notification_rules WHERE id = $2",
        )
        .bind(event_id)
        .bind(rule)
        .bind(phase)
        .bind(incident)
        .bind(now)
        .execute(&self.pool)
        .await
        .unwrap();
        let id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO app.notification_outbox
                (id, event_id, rule_id, kind, priority, created_at, available_at, updated_at)
             SELECT $1, $2, id, $4, CASE WHEN severity = 'urgent' THEN 'urgent' ELSE 'normal' END, $5, $5, $5
             FROM app.notification_rules WHERE id = $3",
        )
        .bind(id)
        .bind(event_id)
        .bind(rule)
        .bind(kind)
        .bind(now)
        .execute(&self.pool)
        .await
        .unwrap();
        id
    }

    async fn next(&self, channel: &impl NotificationChannel, time: DateTime<Utc>) -> bool {
        dispatch_one(&self.db, &NotificationPolicy::default(), channel, || time)
            .await
            .unwrap()
    }

    async fn attempts(&self, id: Uuid) -> Vec<AttemptOutcome> {
        sqlx::query_scalar(
            "SELECT outcome FROM app.notification_attempts WHERE outbox_id = $1 ORDER BY attempt",
        )
        .bind(id)
        .fetch_all(&self.pool)
        .await
        .unwrap()
    }

    async fn deferrals(&self, id: Uuid) -> Vec<(String, DateTime<Utc>)> {
        sqlx::query_as(
            "SELECT reason, available_at FROM app.notification_deferrals WHERE outbox_id = $1 ORDER BY sequence",
        )
        .bind(id)
        .fetch_all(&self.pool)
        .await
        .unwrap()
    }
}

#[derive(Default)]
struct FakeSmtp {
    outcomes: Mutex<VecDeque<DeliveryOutcome>>,
    sent: Mutex<Vec<(Uuid, Option<MailKind>)>>,
}

struct RuleEditor {
    app: Router,
    token: String,
}

impl RuleEditor {
    fn new(db: &Database, started_at: DateTime<Utc>) -> Self {
        let local = tempfile::tempdir_in("/tmp").unwrap();
        let token = Uuid::new_v4().to_string();
        let token_path = local.path().join("admin-token");
        writeln!(
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&token_path)
                .unwrap(),
            "WEB_ADMIN_TOKEN={token}"
        )
        .unwrap();
        let settings = Settings::load(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("config"),
            |_| None,
        )
        .unwrap();
        let app = router(AppState {
            db: db.clone(),
            finance: Finance::new(&settings.finance).unwrap(),
            config: Arc::new(settings),
            write_access: WriteAccess::load(&token_path, 10, Duration::from_secs(60))
                .unwrap()
                .with_sessions(Some("https://web.test"), Duration::from_secs(60))
                .unwrap(),
            credential_store: None,
            started_at,
        });
        Self { app, token }
    }

    async fn set_enabled(&self, rule: Uuid, revision: i64, enabled: bool) {
        let update = Request::put(format!("/api/v1/notification-rules/{rule}"))
            .header("Authorization", format!("Bearer {}", self.token))
            .header("If-Match", format!("\"{revision}\""))
            .header("Content-Type", "application/json")
            .body(Body::from(
                serde_json::json!({
                    "condition": "source_unavailable",
                    "severity": "important",
                    "enabled": enabled,
                    "email_enabled": true
                })
                .to_string(),
            ))
            .unwrap();
        assert_eq!(
            self.app.clone().oneshot(update).await.unwrap().status(),
            StatusCode::OK
        );
    }

    async fn get_json(&self, path: &str) -> serde_json::Value {
        let request = Request::get(path)
            .header("Authorization", format!("Bearer {}", self.token))
            .body(Body::empty())
            .unwrap();
        let response = self.app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[CACHE_CONTROL], "no-store");
        let body = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
        serde_json::from_slice(&body).unwrap()
    }
}

impl FakeSmtp {
    fn with_outcomes(outcomes: impl IntoIterator<Item = DeliveryOutcome>) -> Self {
        Self {
            outcomes: Mutex::new(outcomes.into_iter().collect()),
            ..Self::default()
        }
    }

    fn record(&self, id: Uuid, mail: Option<MailKind>) -> DeliveryOutcome {
        self.sent.lock().unwrap().push((id, mail));
        self.outcomes
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(DeliveryOutcome::Accepted)
    }
}

impl NotificationChannel for FakeSmtp {
    fn validate(&self) -> Result<(), ChannelConfigError> {
        Ok(())
    }

    async fn test(&self, id: Uuid) -> DeliveryOutcome {
        self.record(id, None)
    }

    async fn send(&self, id: Uuid, mail: MailKind) -> DeliveryOutcome {
        self.record(id, Some(mail))
    }
}

#[tokio::test]
async fn cancelled_reservation_releases_both_locks_before_retrying_the_same_job() {
    let fixture = Fixture::create().await;
    let now = at("2026-11-27T02:00:00Z");
    let mail = FakeSmtp::default();
    let editor = RuleEditor::new(&fixture.db, now);
    let rule = fixture.rule(false).await;
    let other = fixture.rule(false).await;
    let id = fixture
        .queue_event(rule, Uuid::new_v4(), "alert", now)
        .await;
    let mut gate = fixture.pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE app.notification_attempts IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *gate)
        .await
        .unwrap();
    // Cancel only after the real claim owns both advisory locks and is
    // waiting for the attempts table. Keep that gate closed during recovery.
    let blocked = async {
        loop {
            if sqlx::query_scalar::<_, bool>(
                "SELECT count(*) = 2 FROM pg_locks
                 WHERE locktype = 'advisory' AND granted
                   AND pg_backend_pid() = ANY(pg_blocking_pids(pid))",
            )
            .fetch_one(&mut *gate)
            .await
            .unwrap()
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::select! {
        _ = fixture.next(&mail, now) => panic!("reservation ended before cancellation"),
        _ = blocked => {}
    }
    tokio::time::timeout(Duration::from_secs(6), async {
        while sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT FROM pg_locks WHERE locktype = 'advisory')",
        )
        .fetch_one(&fixture.pool)
        .await
        .unwrap()
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        editor.set_enabled(other, 1, false).await;
    })
    .await
    .expect("a cancelled reservation prevented a rule edit");
    gate.rollback().await.unwrap();
    assert!(mail.sent.lock().unwrap().is_empty());
    assert!(fixture.attempts(id).await.is_empty());
    assert!(fixture.next(&mail, now).await);
    assert!(!fixture.next(&mail, now).await);
    assert_eq!(fixture.attempts(id).await, [AttemptOutcome::Accepted]);
    assert_eq!(mail.sent.lock().unwrap()[0].0, id);
}

#[tokio::test]
async fn blocked_admin_reads_report_unavailable_and_recover_without_restart() {
    let fixture = Fixture::create().await;
    let editor = RuleEditor::new(&fixture.db, Utc::now());
    let mut gate = fixture.pool.begin().await.unwrap();
    sqlx::query(
        "LOCK TABLE app.notification_rules, app.integration_configs IN ACCESS EXCLUSIVE MODE",
    )
    .execute(&mut *gate)
    .await
    .unwrap();
    let read = |path: &'static str| {
        let request = Request::get(path)
            .header("Authorization", format!("Bearer {}", editor.token))
            .body(Body::empty())
            .unwrap();
        editor.app.clone().oneshot(request)
    };
    let blocked = async {
        tokio::join!(
            read("/api/v1/notification-rules"),
            read("/api/v1/integrations")
        )
    };
    let (rules, integrations) = tokio::time::timeout(Duration::from_secs(6), blocked)
        .await
        .expect("blocked reads should finish before the HTTP request deadline");
    for response in [rules.unwrap(), integrations.unwrap()] {
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body = to_bytes(response.into_body(), 4096).await.unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["error"]["code"], "database_unavailable");
    }
    gate.rollback().await.unwrap();
    for path in ["/api/v1/notification-rules", "/api/v1/integrations"] {
        assert_eq!(read(path).await.unwrap().status(), StatusCode::OK);
    }
}

#[tokio::test]
async fn versioned_smtp_test_uses_candidate_and_rollback_controls_delivery_profile() {
    use serde_json::{Value, json};

    struct ProfileMail {
        primary: FakeSmtp,
        secondary: FakeSmtp,
    }

    impl NotificationChannel for ProfileMail {
        fn validate(&self) -> Result<(), ChannelConfigError> {
            Ok(())
        }

        async fn test(&self, id: Uuid) -> DeliveryOutcome {
            self.primary.test(id).await
        }

        async fn send(&self, id: Uuid, mail: MailKind) -> DeliveryOutcome {
            self.primary.send(id, mail).await
        }

        async fn capture_profile(&self, profile: SmtpProfile) -> Option<Uuid> {
            Some(Uuid::from_u128(match profile {
                SmtpProfile::Primary => 1,
                SmtpProfile::Secondary => 2,
            }))
        }

        async fn test_snapshot(&self, snapshot: Uuid, id: Uuid) -> DeliveryOutcome {
            match snapshot.as_u128() {
                1 => self.primary.test(id).await,
                2 => self.secondary.test(id).await,
                _ => DeliveryOutcome::ConfigurationError,
            }
        }

        async fn send_snapshot(&self, snapshot: Uuid, id: Uuid, mail: MailKind) -> DeliveryOutcome {
            match snapshot.as_u128() {
                1 => self.primary.send(id, mail).await,
                2 => self.secondary.send(id, mail).await,
                _ => DeliveryOutcome::ConfigurationError,
            }
        }
    }

    let fixture = Fixture::create().await;
    let start = Utc::now() + TimeDelta::minutes(2);
    let admin = RuleEditor::new(&fixture.db, start);
    let mail = ProfileMail {
        primary: FakeSmtp::default(),
        secondary: FakeSmtp::with_outcomes([DeliveryOutcome::Rejected, DeliveryOutcome::Accepted]),
    };
    let request =
        |method: Method, path: String, revision: Option<i64>, body: Option<Value>, expected| {
            let admin = &admin;
            async move {
                let mut req = Request::builder()
                    .method(method)
                    .uri(path)
                    .header("Authorization", format!("Bearer {}", admin.token));
                if let Some(revision) = revision {
                    req = req.header("If-Match", format!("\"{revision}\""));
                }
                let body = match body {
                    Some(body) => {
                        req = req.header("Content-Type", "application/json");
                        Body::from(body.to_string())
                    }
                    None => Body::empty(),
                };
                let response = admin
                    .app
                    .clone()
                    .oneshot(req.body(body).unwrap())
                    .await
                    .unwrap();
                assert_eq!(response.status(), expected);
                assert_eq!(response.headers()[CACHE_CONTROL], "no-store");
                (
                    response.headers().clone(),
                    serde_json::from_slice::<Value>(
                        &to_bytes(response.into_body(), 65536).await.unwrap(),
                    )
                    .unwrap(),
                )
            }
        };
    let configs = "/api/v1/integrations";
    let (_, created) = request(
        Method::POST,
        configs.into(),
        None,
        Some(json!({"connector": "smtp", "settings": {"profile": "primary"}})),
        StatusCode::CREATED,
    )
    .await;
    let url = format!("{configs}/{}", created["id"].as_str().unwrap());
    let activate = format!("{url}/activate");
    let tests = format!("{url}/tests");
    let (headers, pending) = request(
        Method::POST,
        tests.clone(),
        Some(1),
        None,
        StatusCode::ACCEPTED,
    )
    .await;
    assert_eq!(pending["status"], "pending");
    assert!(pending.get("smtp_snapshot_id").is_none());
    let link = headers["location"].to_str().unwrap();
    assert!(link.starts_with(&tests));
    assert!(fixture.next(&mail, later(start, 1)).await);
    let passed = admin.get_json(link).await;
    assert_eq!(
        passed["evidence"],
        json!({"kind": "smtp", "details": "accepted"})
    );
    assert_eq!(passed["config_version"], 1);
    assert_eq!(health(&fixture.db).await.state, NotificationState::Idle);
    let candidate = admin.get_json(&url).await;
    assert!(candidate["active"].is_null());
    let (_, active) = request(
        Method::POST,
        activate.clone(),
        candidate["revision"].as_i64(),
        Some(json!({"test_id": passed["id"]})),
        StatusCode::OK,
    )
    .await;

    let (_, staged) = request(
        Method::PATCH,
        url.clone(),
        active["revision"].as_i64(),
        Some(json!({"action": "configure", "settings": {"profile": "secondary"}})),
        StatusCode::OK,
    )
    .await;
    let (headers, _) = request(
        Method::POST,
        tests.clone(),
        staged["revision"].as_i64(),
        None,
        StatusCode::ACCEPTED,
    )
    .await;
    assert!(fixture.next(&mail, later(start, 2)).await);
    let failed = admin.get_json(headers["location"].to_str().unwrap()).await;
    assert_eq!(failed["status"], "failed");
    assert_eq!(failed["config_version"], 2);
    assert_eq!(
        failed["evidence"],
        json!({"kind": "smtp", "details": "rejected"})
    );
    let retained = admin.get_json(&url).await;
    assert_eq!(retained["active"]["version"], 1);
    assert_eq!(health(&fixture.db).await.state, NotificationState::Idle);
    request(
        Method::POST,
        activate.clone(),
        retained["revision"].as_i64(),
        Some(json!({"test_id": passed["id"]})),
        StatusCode::CONFLICT,
    )
    .await;

    let (headers, _) = request(
        Method::POST,
        tests,
        retained["revision"].as_i64(),
        None,
        StatusCode::ACCEPTED,
    )
    .await;
    assert!(fixture.next(&mail, later(start, 3)).await);
    let candidate = admin.get_json(&url).await;
    let passed = admin.get_json(headers["location"].to_str().unwrap()).await;
    let (_, active) = request(
        Method::POST,
        activate,
        candidate["revision"].as_i64(),
        Some(json!({"test_id": passed["id"]})),
        StatusCode::OK,
    )
    .await;
    assert_eq!(active["active"]["settings"]["profile"], "secondary");
    assert!(active["active"].get("smtp_snapshot_id").is_none());
    assert_eq!(active["rollback_versions"], json!([1]));

    let rule = fixture.rule(true).await;
    fixture
        .queue_event(rule, Uuid::new_v4(), "alert", later(start, 4))
        .await;
    assert!(fixture.next(&mail, later(start, 4)).await);
    assert!(mail.secondary.sent.lock().unwrap()[2].1.is_some());

    let (_, restored) = request(
        Method::POST,
        format!("{url}/rollback"),
        active["revision"].as_i64(),
        Some(json!({"version": 1})),
        StatusCode::OK,
    )
    .await;
    assert_eq!(restored["active"]["version"], 3);
    assert_eq!(restored["active"]["settings"]["profile"], "primary");
    let second_rule = fixture.rule(true).await;
    fixture
        .queue_event(second_rule, Uuid::new_v4(), "alert", later(start, 5))
        .await;
    assert!(fixture.next(&mail, later(start, 5)).await);
    assert!(mail.primary.sent.lock().unwrap()[1].1.is_some());

    // Move beyond the previous attempts' quota window, then retry the same alert after a rollback.
    let sent_at = later(start, 3606);
    let retry_at = later(sent_at, 30);
    let outbox_id = fixture
        .queue_event(second_rule, Uuid::new_v4(), "alert", sent_at)
        .await;
    mail.primary
        .outcomes
        .lock()
        .unwrap()
        .push_back(DeliveryOutcome::Transient);
    assert!(fixture.next(&mail, sent_at).await);
    assert_eq!(
        mail.primary.sent.lock().unwrap().last(),
        Some(&(
            outbox_id,
            Some(MailKind::Alert {
                condition: Condition::SourceUnavailable
            })
        ))
    );
    assert_eq!(
        fixture.attempts(outbox_id).await,
        [AttemptOutcome::Transient]
    );

    let (_, switched) = request(
        Method::POST,
        format!("{url}/rollback"),
        restored["revision"].as_i64(),
        Some(json!({"version": 2})),
        StatusCode::OK,
    )
    .await;
    assert_eq!(switched["active"]["settings"]["profile"], "secondary");
    assert!(fixture.next(&mail, retry_at).await);
    assert_eq!(
        mail.secondary.sent.lock().unwrap().last(),
        Some(&(
            outbox_id,
            Some(MailKind::Alert {
                condition: Condition::SourceUnavailable
            })
        ))
    );
    assert_eq!(
        fixture.attempts(outbox_id).await,
        [AttemptOutcome::Transient, AttemptOutcome::Accepted]
    );
    let binding: Option<Uuid> =
        sqlx::query_scalar("SELECT smtp_snapshot_id FROM app.notification_outbox WHERE id = $1")
            .bind(outbox_id)
            .fetch_one(&fixture.pool)
            .await
            .unwrap();
    assert!(binding.is_none());
}

#[tokio::test]
async fn smtp_timeout_retries_with_same_id_and_outage_recovery_is_audited() {
    let fixture = Fixture::create().await;
    let mail = FakeSmtp::with_outcomes([
        DeliveryOutcome::Timeout,
        DeliveryOutcome::Rejected,
        DeliveryOutcome::Accepted,
    ]);
    let start = at("2026-11-27T01:00:00Z");
    let initial_rule = fixture.rule(false).await;
    let failing_rule = fixture.rule(false).await;
    let initial = fixture
        .queue_event(initial_rule, Uuid::new_v4(), "alert", start)
        .await;
    let failing = fixture
        .queue_event(failing_rule, Uuid::new_v4(), "alert", later(start, 1))
        .await;
    assert_eq!(health(&fixture.db).await.state, NotificationState::Idle);

    assert!(fixture.next(&mail, start).await);
    let smtp = health(&fixture.db).await;
    assert_eq!(smtp.state, NotificationState::Degraded);
    assert_eq!(smtp.last_outcome, Some(AttemptOutcome::Timeout));
    assert_eq!(smtp.failure_since, Some(start));
    let admin = RuleEditor::new(&fixture.db, start);
    let list = admin.get_json("/api/v1/alerts").await;
    let outage = &list["items"][0];
    assert_eq!(outage["condition"], "smtp_unavailable");
    assert_eq!(outage["incident_active"], true);
    assert!(fixture.next(&mail, later(start, 1)).await);
    assert!(!fixture.next(&mail, later(start, 29)).await);
    assert!(fixture.next(&mail, later(start, 30)).await);
    assert_eq!(health(&fixture.db).await.state, NotificationState::Healthy);
    let path = format!("/api/v1/alerts/{}", outage["id"].as_str().unwrap());
    assert_eq!(admin.get_json(&path).await["incident_active"], false);
    assert_eq!(
        fixture.attempts(initial).await,
        [AttemptOutcome::Timeout, AttemptOutcome::Accepted]
    );
    assert_eq!(fixture.attempts(failing).await, [AttemptOutcome::Rejected]);
    let status: String =
        sqlx::query_scalar("SELECT status FROM app.notification_outbox WHERE id = $1")
            .bind(failing)
            .fetch_one(&fixture.pool)
            .await
            .unwrap();
    assert_eq!(status, "failed");

    assert!(fixture.next(&mail, later(start, 31)).await);
    assert!(!fixture.next(&mail, later(start, 32)).await);
    {
        let calls = mail.sent.lock().unwrap();
        assert_eq!(calls.len(), 4);
        assert_eq!(calls[0], calls[2]);
        assert_eq!(calls[0].0, initial);
        assert_eq!(calls[3].1, Some(MailKind::TransportRecovered { count: 2 }));
    }
    let health_phases: Vec<String> = sqlx::query_scalar(
        "SELECT phase FROM app.alert_events WHERE condition = 'smtp_unavailable' ORDER BY sequence",
    )
    .fetch_all(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(health_phases, ["triggered", "recovered"]);
}

#[tokio::test]
async fn smtp_digest_retry_reports_a_new_outage_with_its_own_digest() {
    let fixture = Fixture::create().await;
    let mail = FakeSmtp::with_outcomes([
        DeliveryOutcome::Timeout,
        DeliveryOutcome::Accepted,
        DeliveryOutcome::Timeout,
        DeliveryOutcome::Rejected,
        DeliveryOutcome::Accepted,
        DeliveryOutcome::Accepted,
    ]);
    let start = at("2026-11-27T01:00:00Z");
    let initial_rule = fixture.rule(false).await;
    let failing_rule = fixture.rule(false).await;
    let initial = fixture
        .queue_event(initial_rule, Uuid::new_v4(), "alert", start)
        .await;
    let failing = fixture
        .queue_event(failing_rule, Uuid::new_v4(), "alert", later(start, 32))
        .await;

    assert!(fixture.next(&mail, start).await);
    assert!(fixture.next(&mail, later(start, 30)).await);
    assert!(fixture.next(&mail, later(start, 31)).await);
    assert!(fixture.next(&mail, later(start, 32)).await);
    assert!(!fixture.next(&mail, later(start, 60)).await);
    assert!(fixture.next(&mail, later(start, 61)).await);
    assert_eq!(health(&fixture.db).await.state, NotificationState::Healthy);

    let digests: Vec<(Uuid, i64, String)> = sqlx::query_as(
        "SELECT d.id, d.digest_count, d.status FROM app.notification_outbox d
         JOIN app.alert_events a ON a.id = d.event_id
         WHERE d.kind = 'outage_digest' AND a.condition = 'smtp_unavailable' AND a.phase = 'recovered'
         ORDER BY a.sequence",
    )
    .fetch_all(&fixture.pool)
    .await
    .unwrap();
    let [(first, 1, settled), (second, 2, pending)] = digests.as_slice() else {
        panic!("expected separate digest snapshots for both outages, got {digests:?}");
    };
    assert_eq!(settled, "accepted");
    assert_eq!(pending, "pending");
    assert_ne!(first, second);
    assert_eq!(
        fixture.attempts(*first).await,
        [AttemptOutcome::Timeout, AttemptOutcome::Accepted]
    );
    assert_eq!(fixture.attempts(failing).await, [AttemptOutcome::Rejected]);

    assert!(fixture.next(&mail, later(start, 62)).await);
    assert!(!fixture.next(&mail, later(start, 63)).await);
    let calls = mail.sent.lock().unwrap();
    assert_eq!(calls.len(), 6);
    assert_eq!(calls[0].0, initial);
    assert_eq!(calls[0], calls[1]);
    assert_eq!(
        calls[2],
        (*first, Some(MailKind::TransportRecovered { count: 1 }))
    );
    assert_eq!(calls[2], calls[4]);
    assert_eq!(calls[3].0, failing);
    assert_eq!(
        calls[5],
        (*second, Some(MailKind::TransportRecovered { count: 2 }))
    );
}

#[tokio::test]
async fn an_alert_committed_during_quiet_deferral_waits_for_its_own_policy_check() {
    let fixture = Fixture::create().await;
    let mail = FakeSmtp::default();
    let quiet = at("2026-11-27T15:00:00Z");
    let morning = at("2026-11-28T00:00:00Z");
    let rule = fixture.rule(false).await;
    let first = fixture
        .queue_event(rule, Uuid::new_v4(), "alert", quiet)
        .await;

    // Stop the policy statement at its first row lock. Another producer can
    // still commit an alert whose transaction started before the worker clock.
    let mut gate = fixture.pool.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM app.notification_outbox WHERE id = $1 FOR UPDATE")
        .bind(first)
        .execute(&mut *gate)
        .await
        .unwrap();
    let insert = async {
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if sqlx::query_scalar::<_, bool>(
                    "SELECT EXISTS (SELECT FROM pg_locks
                     WHERE NOT granted AND pg_backend_pid() = ANY(pg_blocking_pids(pid)))",
                )
                .fetch_one(&mut *gate)
                .await
                .unwrap()
                {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("sender never reached the policy update");
        let late = fixture
            .queue_event(rule, Uuid::new_v4(), "alert", later(quiet, 1))
            .await;
        gate.commit().await.unwrap();
        late
    };
    let (sent, late) = tokio::join!(fixture.next(&mail, later(quiet, 2)), insert);
    assert!(!sent);
    assert!(mail.sent.lock().unwrap().is_empty());
    assert_eq!(
        fixture.deferrals(first).await,
        [("quiet_hours".into(), morning)]
    );
    assert!(!fixture.next(&mail, later(quiet, 3)).await);
    assert_eq!(
        fixture.deferrals(late).await,
        [("quiet_hours".into(), morning)]
    );
    assert!(fixture.next(&mail, morning).await);
    assert_eq!(
        *mail.sent.lock().unwrap(),
        [(first, Some(MailKind::Digest { count: 2 }))]
    );
}

#[tokio::test]
async fn cooldown_uses_latest_digest_retry_for_each_members_own_rule() {
    let fixture = Fixture::create().await;
    let mail = FakeSmtp::with_outcomes([DeliveryOutcome::Transient]);
    let quiet = at("2026-11-27T15:00:00Z");
    let morning = at("2026-11-28T00:00:00Z");
    let first = fixture.rule(false).await;
    let second = fixture.rule(false).await;
    let free = fixture.rule(false).await;
    sqlx::query(
        "UPDATE app.notification_rules
         SET cooldown_seconds = CASE WHEN id = $1 THEN 3600 ELSE 0 END
         WHERE id = $1 OR id = $2",
    )
    .bind(second)
    .bind(free)
    .execute(&fixture.pool)
    .await
    .unwrap();
    for (offset, rule) in [first, second, free].into_iter().enumerate() {
        fixture
            .queue_event(rule, Uuid::new_v4(), "alert", later(quiet, offset as i64))
            .await;
    }
    assert!(!fixture.next(&mail, later(quiet, 3)).await);
    assert!(fixture.next(&mail, morning).await);
    let retry = later(morning, 30);
    assert!(fixture.next(&mail, retry).await);
    // The successful retry also queues the independent SMTP recovery message.
    assert!(fixture.next(&mail, retry).await);
    assert_eq!(
        mail.sent.lock().unwrap()[2].1,
        Some(MailKind::TransportRecovered { count: 1 })
    );
    let now = later(retry, 1);
    let leader = fixture
        .queue_event(first, Uuid::new_v4(), "alert", now)
        .await;
    let member = fixture
        .queue_event(second, Uuid::new_v4(), "alert", now)
        .await;
    let immediate = fixture
        .queue_event(free, Uuid::new_v4(), "alert", now)
        .await;
    assert!(fixture.next(&mail, now).await);
    assert_eq!(
        fixture.attempts(immediate).await,
        [AttemptOutcome::Accepted]
    );
    assert_eq!(
        fixture.deferrals(leader).await,
        [("cooldown".into(), later(retry, 900))]
    );
    assert_eq!(
        fixture.deferrals(member).await,
        [("cooldown".into(), later(retry, 3600))]
    );
    assert!(!fixture.next(&mail, later(retry, 899)).await);
    assert!(fixture.next(&mail, later(retry, 900)).await);
    assert!(!fixture.next(&mail, later(retry, 3599)).await);
    assert!(fixture.next(&mail, later(retry, 3600)).await);
    assert_eq!(fixture.attempts(member).await, [AttemptOutcome::Accepted]);
}

#[tokio::test]
async fn digest_caps_at_one_hundred_and_leaves_overflow_subject_to_cooldown() {
    let fixture = Fixture::create().await;
    let mail = FakeSmtp::default();
    let rule = fixture.rule(false).await;
    let quiet = at("2026-11-27T15:00:00Z");
    let morning = at("2026-11-28T00:00:00Z");
    let mut jobs = Vec::new();
    for offset in 0..101 {
        jobs.push(
            fixture
                .queue_event(rule, Uuid::new_v4(), "alert", later(quiet, offset))
                .await,
        );
    }
    assert!(!fixture.next(&mail, later(quiet, 100)).await);
    assert!(fixture.next(&mail, morning).await);
    assert_eq!(
        *mail.sent.lock().unwrap(),
        [(jobs[0], Some(MailKind::Digest { count: 100 }))]
    );
    let members: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM app.notification_outbox WHERE summary_id = $1 ORDER BY created_at",
    )
    .bind(jobs[0])
    .fetch_all(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(members, jobs[1..100]);
    assert!(!fixture.next(&mail, morning).await);
    assert_eq!(
        fixture.deferrals(jobs[100]).await,
        [
            ("quiet_hours".into(), morning),
            ("cooldown".into(), later(morning, 900))
        ]
    );
    assert!(fixture.next(&mail, later(morning, 900)).await);
    assert_eq!(mail.sent.lock().unwrap()[1].0, jobs[100]);
}

#[tokio::test]
async fn quiet_hours_audit_digest_and_urgent_bypass() {
    let fixture = Fixture::create().await;
    let mail = FakeSmtp::default();
    let quiet = at("2026-11-27T15:00:00Z"); // 23:00 Asia/Shanghai
    let morning = at("2026-11-28T00:00:00Z"); // 08:00 Asia/Shanghai
    let first_rule = fixture.rule(false).await;
    let urgent_rule = fixture.rule(true).await;
    let first = fixture
        .queue_event(first_rule, Uuid::new_v4(), "alert", quiet)
        .await;
    let second = fixture
        .queue_event(first_rule, Uuid::new_v4(), "alert", later(quiet, 1))
        .await;
    let urgent = fixture
        .queue_event(urgent_rule, Uuid::new_v4(), "alert", quiet)
        .await;
    let test = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO app.notification_outbox (id, kind, priority, test_key, created_at, available_at, updated_at)
         VALUES ($1, 'test', 'normal', $1, $2, $2, $2)",
    )
    .bind(test)
    .bind(quiet)
    .execute(&fixture.pool)
    .await
    .unwrap();

    assert!(fixture.next(&mail, later(quiet, 1)).await);
    assert!(fixture.next(&mail, later(quiet, 1)).await);
    assert!(!fixture.next(&mail, later(morning, -1)).await);
    for normal in [first, second] {
        assert_eq!(
            fixture.deferrals(normal).await,
            [("quiet_hours".into(), morning)]
        );
    }
    assert!(fixture.next(&mail, morning).await);
    assert!(!fixture.next(&mail, morning).await);
    assert_eq!(
        *mail.sent.lock().unwrap(),
        [
            (
                urgent,
                Some(MailKind::Alert {
                    condition: Condition::SourceUnavailable
                })
            ),
            (test, None),
            (first, Some(MailKind::Digest { count: 2 })),
        ]
    );
    let summary: (String, Option<Uuid>) =
        sqlx::query_as("SELECT status, summary_id FROM app.notification_outbox WHERE id = $1")
            .bind(second)
            .fetch_one(&fixture.pool)
            .await
            .unwrap();
    assert_eq!(summary, ("summarized".into(), Some(first)));
}

#[tokio::test]
async fn disabling_a_retrying_summary_requeues_only_enabled_members() {
    let fixture = Fixture::create().await;
    let quiet = at("2026-11-27T15:00:00Z");
    let morning = at("2026-11-28T00:00:00Z");
    let mail = FakeSmtp::with_outcomes([DeliveryOutcome::Transient]);
    let first_rule = fixture.rule(false).await;
    let active_rule = fixture.rule(false).await;
    let changed_rule = fixture.rule(false).await;
    let incident = Uuid::new_v4();
    let summary = fixture
        .queue_event(first_rule, Uuid::new_v4(), "alert", quiet)
        .await;
    let active = fixture
        .queue_event(active_rule, incident, "alert", later(quiet, 1))
        .await;
    let changed = fixture
        .queue_event(changed_rule, Uuid::new_v4(), "alert", later(quiet, 2))
        .await;
    assert!(!fixture.next(&mail, later(quiet, 2)).await);
    assert!(fixture.next(&mail, morning).await);
    assert_eq!(fixture.attempts(summary).await, [AttemptOutcome::Transient]);

    let editor = RuleEditor::new(&fixture.db, morning);
    let initial_revision = 1;
    editor
        .set_enabled(changed_rule, initial_revision, false)
        .await;
    editor
        .set_enabled(changed_rule, initial_revision + 1, true)
        .await;
    editor
        .set_enabled(first_rule, initial_revision, false)
        .await;

    // The only work is the still-enabled member of a now-suppressed summary.
    assert!(!fixture.next(&mail, later(morning, 29)).await);
    let (replacement, status, available_at): (Uuid, String, DateTime<Utc>) = sqlx::query_as(
        "SELECT id, status, available_at FROM app.notification_outbox WHERE replaces_id = $1",
    )
    .bind(active)
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(status, "pending");
    assert_eq!(available_at, later(morning, 30));
    let history: Vec<(Uuid, String, Option<String>)> = sqlx::query_as(
        "SELECT id, status, suppression_reason FROM app.notification_outbox
         WHERE summary_id = $1 ORDER BY created_at",
    )
    .bind(summary)
    .fetch_all(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(
        history,
        [
            (active, "summarized".into(), None),
            (changed, "summarized".into(), Some("rule_disabled".into())),
        ]
    );

    let recovery = fixture
        .queue_event(active_rule, incident, "recovery", later(morning, 29))
        .await;
    assert!(!fixture.next(&mail, later(morning, 30)).await);
    assert!(!fixture.next(&mail, later(morning, 899)).await);
    assert!(fixture.next(&mail, later(morning, 900)).await);
    assert!(fixture.next(&mail, later(morning, 900)).await);
    assert!(fixture.next(&mail, later(morning, 901)).await);
    assert!(!fixture.next(&mail, later(morning, 902)).await);
    let calls = mail.sent.lock().unwrap();
    assert_eq!(calls.len(), 4);
    assert_eq!(calls[0], (summary, Some(MailKind::Digest { count: 3 })));
    assert_eq!(
        calls[1],
        (
            replacement,
            Some(MailKind::Alert {
                condition: Condition::SourceUnavailable,
            })
        )
    );
    assert_eq!(
        calls[2],
        (
            recovery,
            Some(MailKind::Recovery {
                condition: Condition::SourceUnavailable,
            })
        )
    );
    assert_eq!(calls[3].1, Some(MailKind::TransportRecovered { count: 1 }));
}

#[tokio::test]
async fn member_alert_reads_summary_timeout_and_replacement_acceptance() {
    let fixture = Fixture::create().await;
    let quiet = at("2026-11-27T15:00:00Z");
    let morning = at("2026-11-28T00:00:00Z");
    let mail = FakeSmtp::with_outcomes([DeliveryOutcome::Timeout]);
    let main_rule = fixture.rule(false).await;
    let member_rule = fixture.rule(false).await;
    let summary = fixture
        .queue_event(main_rule, Uuid::new_v4(), "alert", quiet)
        .await;
    let member = fixture
        .queue_event(member_rule, Uuid::new_v4(), "alert", later(quiet, 1))
        .await;
    assert!(!fixture.next(&mail, later(quiet, 1)).await);
    assert!(fixture.next(&mail, morning).await);
    assert_eq!(
        *mail.sent.lock().unwrap(),
        [(summary, Some(MailKind::Digest { count: 2 }))]
    );

    let editor = RuleEditor::new(&fixture.db, morning);
    editor.set_enabled(main_rule, 1, false).await;
    assert!(!fixture.next(&mail, later(morning, 29)).await);
    let (member_alert, summary_alert, replacement): (Uuid, Uuid, Uuid) = sqlx::query_as(
        "SELECT member.event_id, summary.event_id, replacement.id
         FROM app.notification_outbox member
         JOIN app.notification_outbox summary ON summary.id = member.summary_id
         JOIN app.notification_outbox replacement ON replacement.replaces_id = member.id
         WHERE member.id = $1 AND summary.id = $2",
    )
    .bind(member)
    .bind(summary)
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert!(!fixture.next(&mail, later(morning, 30)).await);
    assert!(fixture.next(&mail, later(morning, 900)).await);
    assert_eq!(
        mail.sent.lock().unwrap()[1],
        (
            replacement,
            Some(MailKind::Alert {
                condition: Condition::SourceUnavailable
            })
        )
    );

    let detail = editor
        .get_json(&format!("/api/v1/alerts/{member_alert}"))
        .await;
    assert_eq!(detail["id"], member_alert.to_string());
    let [original, retry] = detail["deliveries"].as_array().unwrap().as_slice() else {
        panic!("expected the original member and its replacement");
    };
    assert_eq!(original["id"], member.to_string());
    assert_eq!(original["status"], "summarized");
    assert_eq!(original["attempts"], serde_json::json!([]));
    assert_eq!(original["summary_id"], summary.to_string());
    assert_eq!(original["summary_status"], "suppressed");
    assert_eq!(original["summary_alert_id"], summary_alert.to_string());
    assert_eq!(
        original["summary_attempts"],
        serde_json::json!([{
            "attempt": 1,
            "started_at": morning,
            "finished_at": morning,
            "outcome": "timeout"
        }])
    );
    assert_eq!(retry["id"], replacement.to_string());
    assert_eq!(retry["status"], "accepted");
    assert_eq!(retry["replaces_id"], member.to_string());
    assert_eq!(retry["summary_alert_id"], serde_json::Value::Null);
    assert_eq!(retry["summary_attempts"], serde_json::json!([]));
    assert_eq!(retry["summary_deferrals"], serde_json::json!([]));
    assert_eq!(
        retry["attempts"],
        serde_json::json!([{
            "attempt": 1,
            "started_at": later(morning, 900),
            "finished_at": later(morning, 900),
            "outcome": "accepted"
        }])
    );

    let main = editor
        .get_json(&format!(
            "/api/v1/alerts/{}",
            original["summary_alert_id"].as_str().unwrap()
        ))
        .await;
    assert_eq!(main["id"], summary_alert.to_string());
    assert_eq!(main["deliveries"][0]["id"], original["summary_id"]);
    assert_eq!(
        main["deliveries"][0]["attempts"],
        original["summary_attempts"]
    );
    assert_eq!(original["summary_deferrals"][0]["reason"], "quiet_hours");
    assert_eq!(
        main["deliveries"][0]["deferrals"],
        original["summary_deferrals"]
    );

    let list = editor.get_json("/api/v1/alerts").await;
    let listed = list["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == detail["id"])
        .expect("member alert appears in the list");
    assert_eq!(listed["deliveries"], detail["deliveries"]);
}

#[tokio::test]
async fn disabling_only_a_summary_member_removes_it_from_later_sends() {
    let fixture = Fixture::create().await;
    let quiet = at("2026-11-27T15:00:00Z");
    let morning = at("2026-11-28T00:00:00Z");
    let mail = FakeSmtp::with_outcomes([DeliveryOutcome::Transient]);
    let main_rule = fixture.rule(false).await;
    let other_rule = fixture.rule(false).await;
    let summary = fixture
        .queue_event(main_rule, Uuid::new_v4(), "alert", quiet)
        .await;
    let member = fixture
        .queue_event(other_rule, Uuid::new_v4(), "alert", later(quiet, 1))
        .await;
    assert!(!fixture.next(&mail, later(quiet, 1)).await);
    assert!(fixture.next(&mail, morning).await);
    assert_eq!(
        *mail.sent.lock().unwrap(),
        [(summary, Some(MailKind::Digest { count: 2 }))]
    );
    assert_eq!(fixture.attempts(summary).await, [AttemptOutcome::Transient]);

    // Leave the summary's main rule enabled for the entire test.
    RuleEditor::new(&fixture.db, morning)
        .set_enabled(other_rule, 1, false)
        .await;

    assert!(!fixture.next(&mail, later(morning, 29)).await);
    assert!(!fixture.next(&mail, later(morning, 30)).await);
    assert!(fixture.next(&mail, later(morning, 900)).await);
    assert!(fixture.next(&mail, later(morning, 901)).await);
    assert!(!fixture.next(&mail, later(morning, 902)).await);

    let replacement: Uuid = sqlx::query_scalar(
        "SELECT id FROM app.notification_outbox WHERE replaces_id = $1 AND rule_id = $2",
    )
    .bind(summary)
    .bind(main_rule)
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert_ne!(replacement, summary);
    assert_eq!(
        fixture.attempts(replacement).await,
        [AttemptOutcome::Accepted]
    );
    assert_eq!(fixture.attempts(summary).await, [AttemptOutcome::Transient]);
    let history: (String, Option<Uuid>, Option<String>, bool) = sqlx::query_as(
        "SELECT status, summary_id, suppression_reason,
                EXISTS (SELECT FROM app.notification_outbox WHERE replaces_id = $1)
         FROM app.notification_outbox WHERE id = $1",
    )
    .bind(member)
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(
        history,
        (
            "summarized".into(),
            Some(summary),
            Some("rule_disabled".into()),
            false
        )
    );

    let calls = mail.sent.lock().unwrap();
    assert_eq!(calls.len(), 3);
    assert_eq!(
        calls[1],
        (
            replacement,
            Some(MailKind::Alert {
                condition: Condition::SourceUnavailable,
            })
        )
    );
    assert_eq!(calls[2].1, Some(MailKind::TransportRecovered { count: 1 }));
}

#[derive(Default)]
struct HeldSummarySmtp {
    sent: Mutex<Option<(Uuid, MailKind)>>,
    started: Notify,
    accept: Notify,
}

impl NotificationChannel for HeldSummarySmtp {
    fn validate(&self) -> Result<(), ChannelConfigError> {
        Ok(())
    }

    async fn test(&self, _id: Uuid) -> DeliveryOutcome {
        unreachable!("fixture sends only an alert digest")
    }

    async fn send(&self, id: Uuid, mail: MailKind) -> DeliveryOutcome {
        *self.sent.lock().unwrap() = Some((id, mail));
        self.started.notify_one();
        self.accept.notified().await;
        DeliveryOutcome::Accepted
    }
}

#[tokio::test]
async fn disabling_a_summary_member_during_an_accepted_attempt_does_not_resend() {
    let fixture = Fixture::create().await;
    let quiet = at("2026-11-27T15:00:00Z");
    let morning = at("2026-11-28T00:00:00Z");
    let mail = HeldSummarySmtp::default();
    let subsequent_mail = FakeSmtp::default();
    let main_rule = fixture.rule(false).await;
    let other_rule = fixture.rule(false).await;
    let summary = fixture
        .queue_event(main_rule, Uuid::new_v4(), "alert", quiet)
        .await;
    let member = fixture
        .queue_event(other_rule, Uuid::new_v4(), "alert", later(quiet, 1))
        .await;
    assert!(!fixture.next(&subsequent_mail, later(quiet, 1)).await);

    let worker = fixture.next(&mail, morning);
    tokio::pin!(worker);
    tokio::select! {
        () = mail.started.notified() => {},
        _ = &mut worker => panic!("the fake SMTP attempt should be in flight"),
    }
    assert_eq!(
        *mail.sent.lock().unwrap(),
        Some((summary, MailKind::Digest { count: 2 }))
    );
    assert_eq!(fixture.attempts(summary).await, [AttemptOutcome::Sending]);
    RuleEditor::new(&fixture.db, morning)
        .set_enabled(other_rule, 1, false)
        .await;
    mail.accept.notify_one();
    assert!(worker.await);

    assert!(!fixture.next(&subsequent_mail, later(morning, 900)).await);
    assert_eq!(fixture.attempts(summary).await, [AttemptOutcome::Accepted]);
    let state: (String, i64) = sqlx::query_as(
        "SELECT status, (SELECT count(*) FROM app.notification_outbox
                          WHERE replaces_id IN ($1, $2))
         FROM app.notification_outbox WHERE id = $1",
    )
    .bind(summary)
    .bind(member)
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(state, ("accepted".into(), 0));
    assert!(subsequent_mail.sent.lock().unwrap().is_empty());
}

#[tokio::test]
async fn sliding_hour_caps_both_priorities_and_aggregates_overflow() {
    let fixture = Fixture::create().await;
    let mail = FakeSmtp::default();
    let start = at("2026-11-27T01:00:00Z");
    let hour = later(start, 3600);
    for offset in 0..6 {
        for urgent in [false, true]
            .into_iter()
            .filter(|urgent| !urgent || offset < 2)
        {
            let rule = fixture.rule(urgent).await;
            let instant = later(start, offset);
            fixture
                .queue_event(rule, Uuid::new_v4(), "alert", instant)
                .await;
            assert!(fixture.next(&mail, instant).await);
        }
    }
    let overflow: Vec<Uuid> = {
        let mut overflow = Vec::new();
        for urgent in [false, false, true] {
            let rule = fixture.rule(urgent).await;
            overflow.push(
                fixture
                    .queue_event(rule, Uuid::new_v4(), "alert", later(start, 6))
                    .await,
            );
        }
        overflow
    };
    assert!(!fixture.next(&mail, later(start, 6)).await);
    assert!(!fixture.next(&mail, later(hour, -1)).await);
    for id in overflow {
        assert_eq!(fixture.deferrals(id).await, [("rate_limit".into(), hour)]);
    }
    assert!(fixture.next(&mail, hour).await);
    assert!(fixture.next(&mail, hour).await);
    assert!(!fixture.next(&mail, hour).await);
    let calls = mail.sent.lock().unwrap();
    assert_eq!(calls.len(), 10);
    assert_eq!(calls[9].1, Some(MailKind::Digest { count: 2 }));
}

#[tokio::test]
async fn cooldown_preserves_alert_before_recovery_for_the_same_incident() {
    let fixture = Fixture::create().await;
    let mail = FakeSmtp::default();
    let start = at("2026-11-27T01:00:00Z");
    let rule = fixture.rule(false).await;
    let incident = Uuid::new_v4();
    fixture
        .queue_event(rule, Uuid::new_v4(), "alert", start)
        .await;
    let delayed = fixture
        .queue_event(rule, incident, "alert", later(start, 1))
        .await;
    let restored = fixture
        .queue_event(rule, incident, "recovery", later(start, 2))
        .await;
    assert!(fixture.next(&mail, start).await);
    assert!(!fixture.next(&mail, later(start, 2)).await);
    assert_eq!(
        fixture.deferrals(delayed).await,
        [("cooldown".into(), later(start, 900))]
    );
    assert!(fixture.next(&mail, later(start, 900)).await);
    assert!(fixture.next(&mail, later(start, 900)).await);
    assert!(!fixture.next(&mail, later(start, 900)).await);
    let calls = mail.sent.lock().unwrap();
    assert_eq!(calls[1].0, delayed);
    assert_eq!(
        calls[2],
        (
            restored,
            Some(MailKind::Recovery {
                condition: Condition::SourceUnavailable
            })
        )
    );
}

mod reconnect;

#[derive(Default)]
struct DisconnectedSmtp(Notify);

impl NotificationChannel for DisconnectedSmtp {
    fn validate(&self) -> Result<(), ChannelConfigError> {
        Ok(())
    }

    async fn test(&self, _id: Uuid) -> DeliveryOutcome {
        unreachable!("fixture sends an alert")
    }

    async fn send(&self, _id: Uuid, _mail: MailKind) -> DeliveryOutcome {
        self.0.notify_one();
        std::future::pending().await
    }
}

#[tokio::test]
async fn a_crashed_sender_leaves_one_unknown_attempt_before_retry() {
    let fixture = Fixture::create().await;
    let start = at("2026-11-27T01:00:00Z");
    let rule = fixture.rule(false).await;
    let id = fixture
        .queue_event(rule, Uuid::new_v4(), "alert", start)
        .await;
    let hanging = DisconnectedSmtp::default();
    let fake = FakeSmtp::default();
    let worker = fixture.next(&hanging, start);
    // Keep the future out of the final scope so cancellation closes its locked SQL session.
    {
        let mut worker = Box::pin(worker);
        tokio::select! {
            () = hanging.0.notified() => {},
            _ = &mut worker => panic!("the fake SMTP attempt should remain in flight"),
        }
        assert_eq!(fixture.attempts(id).await, [AttemptOutcome::Sending]);
        assert!(!fixture.next(&fake, start).await);
    }
    assert!(!fixture.next(&fake, later(start, 64)).await);
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            assert!(!fixture.next(&fake, later(start, 65)).await);
            if fixture.attempts(id).await == [AttemptOutcome::Interrupted] {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert!(!fixture.next(&fake, later(start, 94)).await);
    assert!(fixture.next(&fake, later(start, 95)).await);
    assert_eq!(
        fixture.attempts(id).await,
        [AttemptOutcome::Interrupted, AttemptOutcome::Accepted]
    );
    assert_eq!(fake.sent.lock().unwrap()[0].0, id);
}

#[tokio::test]
async fn discrete_rule_thresholds_are_rejected_before_creation() {
    let fixture = Fixture::create().await;
    let admin = RuleEditor::new(&fixture.db, Utc::now());
    for condition in [
        "backtest_completed",
        "option_premium_spike",
        "price_breakout",
        "price_breakdown",
    ] {
        let id = Uuid::new_v4();
        for (min_occurrences, expected) in [
            (2, StatusCode::UNPROCESSABLE_ENTITY),
            (1, StatusCode::CREATED),
        ] {
            let request = Request::put(format!("/api/v1/notification-rules/{id}"))
                .header("Authorization", format!("Bearer {}", admin.token))
                .header("If-Match", "\"0\"")
                .header("Content-Type", "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "condition": condition,
                        "severity": "important",
                        "enabled": true,
                        "email_enabled": true,
                        "min_occurrences": min_occurrences
                    })
                    .to_string(),
                ))
                .unwrap();
            let response = admin.app.clone().oneshot(request).await.unwrap();
            assert_eq!(response.status(), expected);
            if min_occurrences == 2 {
                let body = to_bytes(response.into_body(), 4096).await.unwrap();
                let error: serde_json::Value = serde_json::from_slice(&body).unwrap();
                assert!(
                    error["error"]["message"]
                        .as_str()
                        .unwrap()
                        .contains("min_occurrences")
                );
            }
        }
    }
}
