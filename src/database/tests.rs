//! Local PostgreSQL sessions only. Observe actual lock waits before cancelling.
use super::*;
use crate::test_postgres::Cluster;
use sqlx::{Connection, PgConnection};
use tokio::task::JoinSet;

async fn wait_for_blocked(blocker: &mut PgConnection, expected: i64) {
    timeout(Duration::from_secs(10), async {
        loop {
            let blocked: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM pg_stat_activity
                 WHERE pg_backend_pid() = ANY(pg_blocking_pids(pid))",
            )
            .fetch_one(&mut *blocker)
            .await
            .unwrap();
            if blocked == expected {
                break;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("queries must reach the server before cancellation");
}

#[tokio::test]
async fn cancelled_reads_do_not_exhaust_the_pool_while_the_table_is_locked() {
    let pg = Cluster::create();
    let mut gate = PgConnection::connect(&pg.url()).await.unwrap();
    sqlx::query("CREATE TABLE gate (value int)")
        .execute(&mut gate)
        .await
        .unwrap();
    sqlx::raw_sql("BEGIN; LOCK TABLE gate IN ACCESS EXCLUSIVE MODE")
        .execute(&mut gate)
        .await
        .unwrap();
    let wait = Duration::from_millis(750);
    let db = Database::new(&pg.url(), wait, wait).unwrap();
    let mut readers = JoinSet::new();
    for _ in 0..5 {
        let mut conn = db.connection().await.unwrap();
        readers.spawn(async move {
            sqlx::query("SELECT * FROM gate")
                .fetch_all(&mut *conn)
                .await
                .unwrap();
        });
    }
    wait_for_blocked(&mut gate, 5).await;
    readers.shutdown().await;
    // A different request must succeed before the gate opens.
    timeout(Duration::from_secs(5), async {
        loop {
            if let Ok(mut conn) = db.connection().await {
                sqlx::query("SELECT 1").execute(&mut *conn).await.unwrap();
                break;
            }
        }
    })
    .await
    .expect("cancelled queries kept all permits");
    sqlx::query("ROLLBACK").execute(&mut gate).await.unwrap();
    db.close().await;
}

#[tokio::test]
async fn dropped_write_rolls_back_before_the_same_backend_is_reused() {
    let pg = Cluster::create();
    let wait = Duration::from_secs(3);
    let db = Database::new(&pg.url(), wait, wait).unwrap();
    let mut observer = PgConnection::connect(&pg.url()).await.unwrap();
    sqlx::query("CREATE TABLE entries (value int)")
        .execute(&mut observer)
        .await
        .unwrap();
    let first = {
        let mut conn = db.transaction_connection().await.unwrap();
        let mut tx = conn.begin().await.unwrap();
        sqlx::query_scalar::<_, i32>("INSERT INTO entries VALUES (1) RETURNING pg_backend_pid()")
            .fetch_one(&mut *tx)
            .await
            .unwrap()
        // Drop the transaction without committing, as on a cancelled request.
    };
    timeout(wait, async {
        while db.pool.num_idle() == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    {
        let mut conn = db.transaction_connection().await.unwrap();
        let mut tx = conn.begin().await.unwrap();
        let (pid, visible): (i32, i64) =
            sqlx::query_as("SELECT pg_backend_pid(), count(*) FROM entries")
                .fetch_one(&mut *tx)
                .await
                .unwrap();
        assert_eq!((pid, visible), (first, 0));
        sqlx::query("INSERT INTO entries VALUES (2)")
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }
    assert_eq!(
        sqlx::query_scalar::<_, i32>("SELECT value FROM entries")
            .fetch_all(&mut observer)
            .await
            .unwrap(),
        [2]
    );
    db.close().await;
}

#[tokio::test]
async fn cancelled_begin_is_never_reused_even_if_the_server_finishes_later() {
    let pg = Cluster::create();
    let wait = Duration::from_secs(3);
    let db = Database::new(&pg.url(), wait, wait).unwrap();
    let mut gate = PgConnection::connect(&pg.url()).await.unwrap();
    sqlx::query("SELECT pg_advisory_lock(42)")
        .execute(&mut gate)
        .await
        .unwrap();
    let mut lease = db.transaction_connection().await.unwrap();
    // Leave a known response outstanding so BEGIN cannot be acknowledged yet.
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *lease.connection)
        .await
        .unwrap();
    tokio::select! {
        result = sqlx::query("SELECT pg_advisory_xact_lock(42)").execute(&mut *lease.connection) =>
            panic!("expected a blocked statement, got {result:?}"),
        () = wait_for_blocked(&mut gate, 1) => {}
    }
    assert!(
        timeout(Duration::from_millis(50), lease.begin())
            .await
            .is_err()
    );
    assert!(matches!(lease.begin().await, Err(sqlx::Error::BeginFailed)));
    drop(lease);
    sqlx::query("SELECT pg_advisory_unlock(42)")
        .execute(&mut gate)
        .await
        .unwrap();
    timeout(wait, async {
        while db.pool.size() != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("unacknowledged transaction was pooled");
    let mut fresh = db.connection().await.unwrap();
    let next: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *fresh)
        .await
        .unwrap();
    assert_ne!(pid, next);
    drop(fresh);
    db.close().await;
}

#[tokio::test]
async fn cancelled_writers_release_server_locks_while_the_gate_is_still_closed() {
    let pg = Cluster::create();
    let mut gate = PgConnection::connect(&pg.url()).await.unwrap();
    sqlx::raw_sql("CREATE TABLE entries (value int); CREATE TABLE gate (value int)")
        .execute(&mut gate)
        .await
        .unwrap();
    sqlx::raw_sql("BEGIN; LOCK TABLE gate IN ACCESS EXCLUSIVE MODE")
        .execute(&mut gate)
        .await
        .unwrap();
    let wait = Duration::from_millis(750);
    let db = Database::new(&pg.url(), wait, wait).unwrap();
    let mut writers = JoinSet::new();
    for id in 1..=5 {
        let mut conn = db.transaction_connection().await.unwrap();
        writers.spawn(async move {
            let mut tx = conn.begin().await.unwrap();
            sqlx::query("INSERT INTO entries VALUES ($1)")
                .bind(id)
                .execute(&mut *tx)
                .await
                .unwrap();
            sqlx::query("SELECT pg_advisory_xact_lock($1)")
                .bind(i64::from(id))
                .execute(&mut *tx)
                .await
                .unwrap();
            sqlx::query("INSERT INTO gate VALUES ($1)")
                .bind(id)
                .execute(&mut *tx)
                .await
        });
    }
    wait_for_blocked(&mut gate, 5).await;
    writers.shutdown().await;
    // A new pool permit alone does not prove that the old backend is gone.
    let mut observer = PgConnection::connect(&pg.url()).await.unwrap();
    wait_for_no_locks(&mut observer).await;
    let mut fresh = db.connection().await.unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM entries")
            .fetch_one(&mut *fresh)
            .await
            .unwrap(),
        0
    );
    drop(fresh);
    sqlx::query("ROLLBACK").execute(&mut gate).await.unwrap();
    db.close().await;
}

async fn wait_for_no_locks(observer: &mut PgConnection) {
    timeout(Duration::from_secs(6), async {
        while sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT FROM pg_locks WHERE locktype = 'advisory' OR NOT granted)",
        )
        .fetch_one(&mut *observer)
        .await
        .unwrap()
        {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("disconnected PostgreSQL backends still hold locks or wait for the gate");
}

#[tokio::test]
async fn slow_statements_time_out_on_the_server_without_client_cancellation() {
    let pg = Cluster::create();
    let wait = Duration::from_secs(2);
    let db = Database::new(&pg.url(), wait, wait).unwrap();
    let mut conn = db.connection().await.unwrap();
    let error = timeout(
        Duration::from_secs(8),
        sqlx::query("SELECT pg_sleep(30)").execute(&mut *conn),
    )
    .await
    .expect("the statement ran past the database deadline")
    .unwrap_err();
    assert_eq!(
        error.as_database_error().unwrap().code().as_deref(),
        Some("57014")
    );
    sqlx::query("SELECT 1").execute(&mut *conn).await.unwrap();
}

#[tokio::test]
async fn a_stalled_recycle_ping_cannot_keep_the_pool_permit() {
    use tokio::net::{UnixListener, UnixStream};
    use tokio::sync::oneshot;

    let pg = Cluster::create();
    let url = url::Url::parse(&pg.url()).unwrap();
    let host = url
        .query_pairs()
        .find(|(name, _)| name == "host")
        .unwrap()
        .1;
    let relay = tempfile::tempdir_in("/tmp").unwrap();
    let socket = ".s.PGSQL.55453";
    let listener = UnixListener::bind(relay.path().join(socket)).unwrap();
    let upstream = std::path::Path::new(host.as_ref()).join(socket);
    let (pause, paused) = oneshot::channel();
    let (ready, stalled) = oneshot::channel();
    let proxy = tokio::spawn(async move {
        let (mut client, _) = listener.accept().await.unwrap();
        let mut server = UnixStream::connect(upstream).await.unwrap();
        tokio::select! {
            _ = paused => {}
            result = tokio::io::copy_bidirectional(&mut client, &mut server) =>
                panic!("unexpected end of PostgreSQL connection: {result:?}"),
        }
        ready.send(()).unwrap();
        // Keep both sockets open, but stop forwarding the final Ping response.
        std::future::pending::<()>().await;
    });
    let wait = Duration::from_millis(750);
    let url = pg
        .url()
        .replace(host.as_ref(), relay.path().to_str().unwrap());
    let db = Database::new(&url, wait, wait).unwrap();
    let mut conn = db.connection().await.unwrap();
    sqlx::query("SELECT 1").execute(&mut *conn).await.unwrap();
    pause.send(()).unwrap();
    stalled.await.unwrap();
    drop(conn);
    timeout(Duration::from_secs(4), async {
        while db.pool.size() != 0 {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the release ping kept a connection checked out");
    proxy.abort();
    db.close().await;
}

#[tokio::test]
async fn migrations_have_their_own_limits_and_keep_stricter_operator_settings() {
    let pg = Cluster::create();
    let mut observer = PgConnection::connect(&pg.url()).await.unwrap();
    sqlx::raw_sql(
        "CREATE TABLE migration_limits (locks text, statements text);
         CREATE FUNCTION observe_migration() RETURNS event_trigger LANGUAGE plpgsql AS $$
         BEGIN
             INSERT INTO migration_limits
             VALUES (current_setting('lock_timeout'), current_setting('statement_timeout'));
         END $$;
         CREATE EVENT TRIGGER observe_migration ON ddl_command_start
             WHEN TAG IN ('CREATE SCHEMA', 'CREATE TABLE') EXECUTE FUNCTION observe_migration()",
    )
    .execute(&mut observer)
    .await
    .unwrap();
    let wait = Duration::from_secs(2);
    let db = Database::new(&pg.url(), wait, wait).unwrap();
    db.migrate().await.unwrap();
    let limits: (String, String) = sqlx::query_as("SELECT * FROM migration_limits LIMIT 1")
        .fetch_one(&mut observer)
        .await
        .unwrap();
    assert_eq!(limits, ("10s".to_owned(), "30min".to_owned()));
    let mut conn = db.connection().await.unwrap();
    let defaults: (String, String) = sqlx::query_as(
        "SELECT current_setting('lock_timeout'), current_setting('statement_timeout')",
    )
    .fetch_one(&mut *conn)
    .await
    .unwrap();
    assert_eq!(defaults, ("2s".to_owned(), "5s".to_owned()));
    drop(conn);
    db.close().await;

    sqlx::query("ALTER DATABASE web_test_db SET lock_timeout = '250ms'")
        .execute(&mut observer)
        .await
        .unwrap();
    sqlx::query("ALTER ROLE web_test IN DATABASE web_test_db SET statement_timeout = '3s'")
        .execute(&mut observer)
        .await
        .unwrap();
    let db = Database::new(&pg.url(), wait, wait).unwrap();
    let mut conn = db.connection().await.unwrap();
    let operator: (String, String) = sqlx::query_as(
        "SELECT current_setting('lock_timeout'), current_setting('statement_timeout')",
    )
    .fetch_one(&mut *conn)
    .await
    .unwrap();
    assert_eq!(operator, ("250ms".to_owned(), "3s".to_owned()));
    drop(conn);
    sqlx::raw_sql("BEGIN; LOCK TABLE _sqlx_migrations IN ACCESS EXCLUSIVE MODE")
        .execute(&mut observer)
        .await
        .unwrap();
    let result = timeout(Duration::from_secs(2), db.migrate()).await.unwrap();
    let Err(sqlx::migrate::MigrateError::Execute(error)) = result else {
        panic!("migration should have failed on the operator lock deadline");
    };
    assert_eq!(
        error.as_database_error().unwrap().code().as_deref(),
        Some("55P03")
    );
    wait_for_no_locks(&mut observer).await;
    sqlx::query("ROLLBACK")
        .execute(&mut observer)
        .await
        .unwrap();
    sqlx::query("TRUNCATE migration_limits")
        .execute(&mut observer)
        .await
        .unwrap();
    db.migrate().await.unwrap();
    let limits: (String, String) = sqlx::query_as("SELECT * FROM migration_limits LIMIT 1")
        .fetch_one(&mut observer)
        .await
        .unwrap();
    assert_eq!(limits, operator);
    db.close().await;
}

#[tokio::test]
async fn restricted_role_keeps_limits_on_fresh_recycled_and_exclusive_sessions() {
    let pg = Cluster::create();
    let mut observer = PgConnection::connect(&pg.url()).await.unwrap();
    sqlx::raw_sql(
        "CREATE ROLE runtime LOGIN;
         ALTER DATABASE web_test_db SET lock_timeout = '400ms';
         ALTER ROLE runtime SET statement_timeout = '1500ms';
         ALTER ROLE runtime SET idle_in_transaction_session_timeout = '7s';
         ALTER ROLE runtime IN DATABASE web_test_db SET idle_session_timeout = '90s'",
    )
    .execute(&mut observer)
    .await
    .unwrap();
    let wait = Duration::from_secs(3);
    let db = Database::new(&pg.url().replace("web_test@", "runtime@"), wait, wait).unwrap();
    let check = "SELECT pg_backend_pid() WHERE current_user = 'runtime'
        AND current_setting('lock_timeout') = '400ms'
        AND current_setting('statement_timeout') = '1500ms'
        AND current_setting('idle_in_transaction_session_timeout') = '7s'
        AND current_setting('idle_session_timeout') = '90s'";
    let mut first = db.connection().await.unwrap();
    let pid: i32 = sqlx::query_scalar(check)
        .fetch_one(&mut *first)
        .await
        .unwrap();
    drop(first);
    timeout(wait, async {
        while db.pool.num_idle() == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let mut session = db.write_connection().await.unwrap();
    sqlx::query("SELECT pg_advisory_lock(11)")
        .execute(&mut *session)
        .await
        .unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, i32>(check)
            .fetch_one(&mut *session)
            .await
            .unwrap(),
        pid
    );
    let mut second = db.connection().await.unwrap();
    assert_ne!(
        sqlx::query_scalar::<_, i32>(check)
            .fetch_one(&mut *second)
            .await
            .unwrap(),
        pid
    );
    drop(session);
    drop(second);
    wait_for_no_locks(&mut observer).await;
    db.close().await;
}
