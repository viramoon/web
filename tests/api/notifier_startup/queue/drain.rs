//! Stop the real notifier on either side of the reservation commit.
use super::*;

#[derive(Clone, Copy, Eq, PartialEq)]
enum Block {
    WorkCheck,
    Attempt,
    Commit,
}

async fn gate(pool: &PgPool, point: Block) -> sqlx::Transaction<'static, sqlx::Postgres> {
    if point != Block::WorkCheck {
        let trigger = if point == Block::Commit {
            "CREATE CONSTRAINT TRIGGER hold_claim AFTER INSERT ON app.notification_attempts
             DEFERRABLE INITIALLY DEFERRED"
        } else {
            "CREATE TRIGGER hold_claim BEFORE INSERT ON app.notification_attempts"
        };
        sqlx::raw_sql(&format!(
            "CREATE FUNCTION hold_claim() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN
                 PERFORM pg_advisory_xact_lock(98);
                 RETURN NEW;
             END $$;
             {trigger} FOR EACH ROW EXECUTE FUNCTION hold_claim()"
        ))
        .execute(pool)
        .await
        .unwrap();
    }
    let mut gate = pool.begin().await.unwrap();
    let sql = if point == Block::WorkCheck {
        "LOCK TABLE app.notification_outbox IN ACCESS EXCLUSIVE MODE"
    } else {
        "SELECT pg_advisory_xact_lock(98)"
    };
    sqlx::query(sql).execute(&mut *gate).await.unwrap();
    gate
}

async fn interrupt(point: Block, signal: Signal) {
    let pg = Cluster::create();
    let pool = outbox_fixture(&pg).await;
    let before = delivery_state(&pool).await;
    let mut gate = gate(&pool, point).await;
    let primary = relay();
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let mut command = notifier();
    smtp_fixture(&mut command, &primary, dir.path());
    command.env("WEB_SMTP_TO", "receiver@example.invalid").env(
        "DATABASE_URL",
        format!("{}&application_name=drain_test", pg.url()),
    );
    let stderr = tempfile::NamedTempFile::new_in("/tmp").unwrap();
    let mut child = start(&mut command, &stderr);

    // Observe the actual SQL boundary, including whether the sender has
    // acquired both advisory locks. No attempt is committed at this point.
    let (committing, locks) = timeout(Duration::from_secs(8), async {
        loop {
            if let Some(row) = sqlx::query_as::<_, (bool, i64)>(
                "SELECT query LIKE 'COMMIT%',
                        (SELECT count(*) FROM pg_locks l
                         WHERE l.pid = a.pid AND l.locktype = 'advisory' AND l.granted)
                 FROM pg_stat_activity a
                 WHERE application_name = 'drain_test'
                   AND pg_backend_pid() = ANY(pg_blocking_pids(a.pid))",
            )
            .fetch_optional(&mut *gate)
            .await
            .unwrap()
            {
                break row;
            }
            // pg_stat_activity is cached within a transaction.
            sqlx::query("SELECT pg_stat_clear_snapshot()")
                .execute(&mut *gate)
                .await
                .unwrap();
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(committing, point == Block::Commit);
    assert_eq!(locks, if point == Block::WorkCheck { 0 } else { 2 });
    kill_process(Pid::from_child(&child.0), signal).unwrap();
    timeout(Duration::from_secs(3), async {
        while !fs::read_to_string(stderr.path())
            .unwrap()
            .contains("draining notifier")
        {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    gate.rollback().await.unwrap();
    if committing {
        observe_connection(&primary).await;
    }
    let status = timeout(Duration::from_secs(6), async {
        loop {
            if let Some(status) = child.0.try_wait().unwrap() {
                break status;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(status.code(), Some(0));
    assert_eq!(primary.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
    timeout(Duration::from_secs(4), async {
        while sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT FROM pg_locks WHERE locktype = 'advisory')",
        )
        .fetch_one(&pool)
        .await
        .unwrap()
        {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();

    if !committing {
        assert_eq!(delivery_state(&pool).await, before);
        // A fresh worker can recover the abandoned send and reserve the
        // original due message once the cancelled transaction has gone away.
        let mut restarted = start(&mut command, &stderr);
        observe_connection(&primary).await;
        stop(&mut restarted).await;
    }
    let rows = sqlx::query_as::<_, (Uuid, i32, String, bool)>(
        "SELECT outbox_id, attempt, outcome, finished_at IS NOT NULL
         FROM app.notification_attempts ORDER BY outbox_id, attempt",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].0, Uuid::from_u128(1));
    assert_eq!(rows[0].1, 1);
    assert!(matches!(rows[0].2.as_str(), "transient" | "timeout"));
    assert!(rows[0].3);
    assert_eq!(rows[1], (CANDIDATE, 1, "interrupted".to_owned(), true));
    assert_eq!(primary.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
}

#[tokio::test]
async fn termination_cancels_a_blocked_work_check_before_any_reservation() {
    interrupt(Block::WorkCheck, Signal::TERM).await;
}

#[tokio::test]
async fn interrupt_rolls_back_an_uncommitted_reservation() {
    interrupt(Block::Attempt, Signal::INT).await;
}

#[tokio::test]
async fn termination_during_commit_drains_the_confirmed_reservation() {
    interrupt(Block::Commit, Signal::TERM).await;
}
