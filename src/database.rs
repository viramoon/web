use serde::Serialize;
use sqlx::{
    Connection, PgConnection, PgPool, Postgres, Transaction, pool::PoolConnection,
    postgres::PgPoolOptions,
};
use std::{
    ops::{Deref, DerefMut},
    time::{Duration, Instant},
};
use tokio::{
    sync::watch,
    time::{sleep, timeout},
};
use utoipa::ToSchema;

const BACKGROUND_DB_TIMEOUT: Duration = Duration::from_secs(5);
const MIGRATION_TIMEOUT: Duration = Duration::from_secs(60 * 60);

/// A PostgreSQL backend waiting for a lock need not notice that its client
/// disconnected. Cap waits in the backend itself, including idle transactions
/// and disconnected owners of session locks. Keep stricter operator settings.
async fn set_limits(
    connection: &mut PgConnection,
    locks: &str,
    statements: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "SELECT set_config(name, cap, false)
         FROM (VALUES ('lock_timeout', $1::text), ('statement_timeout', $2::text),
                      ('idle_in_transaction_session_timeout', '30s'),
                      ('idle_session_timeout', '2min')) AS limits(name, cap)
         WHERE current_setting(name) = '0' OR current_setting(name)::interval > cap::interval",
    )
    .bind(locks)
    .bind(statements)
    .execute(connection)
    .await?;
    Ok(())
}

/// Bound the entire database phase of a background job even if a network
/// failure prevents PostgreSQL from returning its own timeout error.
pub(crate) async fn background_query<T>(
    operation: impl Future<Output = T>,
) -> Result<T, sqlx::Error> {
    timeout(BACKGROUND_DB_TIMEOUT, operation)
        .await
        .map_err(|_| sqlx::Error::Io(std::io::ErrorKind::TimedOut.into()))
}

pub(crate) fn is_timeout(code: &str) -> bool {
    matches!(code, "55P03" | "57014" | "25P03" | "57P05" | "25P04")
}

#[derive(Clone, Default, Serialize, ToSchema)]
pub struct DbStatus {
    pub ok: bool,
    pub latency_ms: Option<u64>,
    // Background consumers use this to reject samples from before a disconnect.
    #[serde(skip)]
    pub(crate) generation: u64,
}

#[derive(Clone)]
pub struct Database {
    pool: PgPool,
    connect_timeout: Duration,
    status: watch::Sender<DbStatus>,
    #[cfg(test)]
    stall_connections: bool,
}

pub(crate) struct ReusableConnection {
    pooled: PoolConnection<Postgres>,
    // No recycling while PostgreSQL has yet to acknowledge BEGIN.
    recycle_timeout: Option<Duration>,
}

impl Deref for ReusableConnection {
    type Target = PgConnection;

    fn deref(&self) -> &Self::Target {
        &self.pooled
    }
}

impl DerefMut for ReusableConnection {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.pooled
    }
}

impl Drop for ReusableConnection {
    fn drop(&mut self) {
        if let Some(limit) = self.recycle_timeout
            && !self.pooled.is_in_transaction()
        {
            // SQLx 0.8.6 runs an additional ping *after* after_release. Bound
            // the whole return, including queued rollback and that final ping.
            // Dropping the return future closes its socket and frees its permit.
            let release = self.pooled.return_to_pool();
            tokio::spawn(async move {
                let _ = timeout(limit, release).await;
            });
        } else {
            self.pooled.close_on_drop();
        }
    }
}

/// SQLx can roll back a dropped Transaction, but doesn't yet have a
/// Transaction to drop while awaiting PostgreSQL's acknowledgement of BEGIN.
pub(crate) struct TransactionConnection {
    connection: ReusableConnection,
}

impl TransactionConnection {
    pub(crate) async fn begin(&mut self) -> Result<Transaction<'_, Postgres>, sqlx::Error> {
        let limit = self
            .connection
            .recycle_timeout
            .take()
            .ok_or(sqlx::Error::BeginFailed)?;
        let transaction = self.connection.pooled.begin().await?;
        self.connection.recycle_timeout = Some(limit);
        Ok(transaction)
    }
}

impl Database {
    /// Parsing config starts no network I/O: liveness is independent of Postgres.
    pub fn new(
        url: &str,
        acquire_timeout: Duration,
        connect_timeout: Duration,
    ) -> Result<Self, sqlx::Error> {
        let pool = PgPoolOptions::new()
            .max_connections(5)
            .min_connections(0)
            .acquire_timeout(acquire_timeout)
            .after_connect(|connection, _| Box::pin(set_limits(connection, "2s", "5s")))
            .connect_lazy(url)?;
        Ok(Self {
            pool,
            connect_timeout,
            status: watch::channel(Default::default()).0,
            #[cfg(test)]
            stall_connections: false,
        })
    }

    #[cfg(test)]
    pub(crate) fn with_stalled_connections(mut self) -> Self {
        self.stall_connections = true;
        self
    }

    async fn acquire(&self) -> Result<PoolConnection<Postgres>, sqlx::Error> {
        #[cfg(test)]
        if self.stall_connections {
            return std::future::pending().await;
        }
        // A stale idle connection can be replaced during any acquire, so the
        // handshake deadline applies to warm pools as well as cold startups.
        timeout(self.connect_timeout, self.pool.acquire())
            .await
            .map_err(|_| sqlx::Error::PoolTimedOut)?
    }

    pub(crate) async fn connection(&self) -> Result<ReusableConnection, sqlx::Error> {
        Ok(ReusableConnection {
            pooled: self.acquire().await?,
            recycle_timeout: Some(self.connect_timeout),
        })
    }

    pub(crate) async fn transaction_connection(
        &self,
    ) -> Result<TransactionConnection, sqlx::Error> {
        Ok(TransactionConnection {
            connection: self.connection().await?,
        })
    }

    /// Session-level locks must never outlive their owner in the idle pool.
    pub(crate) async fn write_connection(&self) -> Result<PoolConnection<Postgres>, sqlx::Error> {
        let mut connection = self.acquire().await?;
        connection.close_on_drop();
        Ok(connection)
    }

    pub async fn migrate(&self) -> Result<(), sqlx::migrate::MigrateError> {
        let mut connection = self.write_connection().await?;
        timeout(MIGRATION_TIMEOUT, async {
            // Restore startup values before applying the more generous DDL
            // limits. This session is exclusive and will never re-enter the pool.
            sqlx::Executor::execute(
                &mut *connection,
                "RESET lock_timeout; RESET statement_timeout",
            )
            .await?;
            set_limits(&mut connection, "10s", "30min").await?;
            sqlx::migrate!().run_direct(&mut *connection).await
        })
        .await
        .map_err(|_| sqlx::Error::Io(std::io::ErrorKind::TimedOut.into()))?
    }

    async fn ready(&self) -> Result<bool, sqlx::Error> {
        let mut connection = self.connection().await?;
        timeout(self.connect_timeout, async {
            let initialized = sqlx::query_scalar!(
                r#"SELECT (version = 1 AND to_regnamespace('blog') IS NOT NULL) AS "ready!"
               FROM app.schema_info WHERE component = 'web'"#
            )
            .fetch_optional(&mut *connection)
            .await?;
            if initialized != Some(true) {
                return Ok(false);
            }
            sqlx::query_scalar(
                "SELECT to_regclass('app.integration_configs') IS NOT NULL
                    AND to_regclass('app.notification_health') IS NOT NULL
                    AND to_regclass('app.alert_change_clock') IS NOT NULL
                    AND EXISTS (
                        SELECT FROM pg_catalog.pg_trigger
                        WHERE tgrelid = to_regclass('app.alert_events')
                          AND tgname = 'stamp_alert_change' AND tgenabled IN ('A', 'O')
                    )
                    AND to_regclass('app.market_watchlists') IS NOT NULL
                    AND to_regclass('app.notification_silences') IS NOT NULL
                    AND to_regprocedure('app.notification_silenced_until(uuid,uuid)') IS NOT NULL
                    AND EXISTS (
                        SELECT FROM pg_catalog.pg_attribute
                        WHERE attrelid = to_regclass('app.notification_incidents')
                          AND attname = 'active_since' AND NOT attisdropped
                    )
                    AND to_regclass('blog.posts') IS NOT NULL
                    AND to_regclass('app.subaccount_execution_audit') IS NOT NULL
                    AND (
                        SELECT count(*) FROM pg_catalog.pg_attribute
                        WHERE attrelid = to_regclass('app.notification_outbox')
                          AND attname IN ('replaces_id', 'integration_test_id', 'smtp_snapshot_id')
                          AND NOT attisdropped
                    ) = 3",
            )
            .fetch_one(&mut *connection)
            .await
        })
        .await
        .map_err(|_| sqlx::Error::PoolTimedOut)?
    }

    pub fn status(&self) -> DbStatus {
        self.status.borrow().clone()
    }

    pub(crate) fn status_updates(&self) -> watch::Receiver<DbStatus> {
        self.status.subscribe()
    }

    pub async fn monitor(self, auto_migrate: bool, mut shutdown: watch::Receiver<bool>) {
        let mut delay = Duration::from_millis(250);
        let mut migrate = auto_migrate;
        let mut previous_probe = None;
        loop {
            if *shutdown.borrow() {
                break;
            }
            let start = Instant::now();
            let probe = async {
                if migrate {
                    self.migrate().await.map_err(|_| "migration failed")?;
                }
                match self.ready().await {
                    Ok(true) => Ok(()),
                    Ok(false) => Err("required schemas or migrations missing"),
                    Err(_) => Err("database or schema metadata unavailable"),
                }?;
                Ok::<_, &str>(DbStatus {
                    ok: true,
                    latency_ms: Some(start.elapsed().as_millis() as u64),
                    ..DbStatus::default()
                })
            };
            let result = tokio::select! {
                res = probe => res,
                _ = shutdown.wait_for(|v| *v) => break,
            };
            let (probe, mut status) = match result {
                Ok(status) => (Ok(()), status),
                Err(reason) => (Err(reason), Default::default()),
            };
            let ok = probe.is_ok();
            if Some(probe) != previous_probe {
                match probe {
                    Ok(()) => tracing::info!("database ready"),
                    Err(reason) => tracing::warn!(reason, "database unavailable"),
                }
                previous_probe = Some(probe);
            }
            let previous = self.status();
            status.generation = previous
                .generation
                .wrapping_add(u64::from(previous.ok != ok));
            self.status.send_replace(status);
            migrate = auto_migrate && !ok;
            let interval = if ok {
                delay = Duration::from_millis(250);
                Duration::from_secs(1)
            } else {
                let interval = delay;
                delay = (delay * 2).min(Duration::from_secs(4));
                interval
            };
            tokio::select! {
                _ = sleep(interval) => {},
                _ = shutdown.wait_for(|v| *v) => break,
            }
        }
    }

    pub async fn close(&self) {
        self.pool.close().await;
    }
}

#[cfg(test)]
mod tests;
