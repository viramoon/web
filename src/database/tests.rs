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
