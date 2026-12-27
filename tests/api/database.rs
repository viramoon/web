//! Starts a disposable PostgreSQL cluster. No existing instance is stopped.
use std::{
    fs,
    net::TcpListener,
    path::Path,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};
use tempfile::TempDir;

pub(super) use super::postgres::{Cluster, checked};

pub(super) struct Server(pub(super) Child);
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub(super) fn web(pg: &Cluster, static_root: &Path, port: u16) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_web"));
    command
        .env_clear()
        .env("DATABASE_URL", pg.url())
        .env("RUST_LOG", "warn")
        .env("WEB_STATIC_ROOT", static_root)
        .env(
            "WEB_ADMIN_TOKEN_FILE",
            static_root.join("unused-admin-token"),
        )
        .env("WEB_PORT", port.to_string())
        .env("WEB_BIND_HOST", "127.0.0.1")
        .env("WEB_AUTO_MIGRATE", "false")
        .env("WEB_REQUIRE_FINANCE", "false")
        .env("FERTILE_PROFILE", "cloudbox")
        .env(
            "WEB_CONFIG_DIR",
            Path::new(env!("CARGO_MANIFEST_DIR")).join("config"),
        )
        .env("FINANCE_BASE_URL", "http://127.0.0.1:1")
        .env("NO_PROXY", "*");
    command
}

pub(super) async fn expect_http(
    client: &reqwest::Client,
    url: &str,
    code: u16,
) -> serde_json::Value {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Ok(r) = client.get(url).send().await
            && r.status().as_u16() == code
        {
            let body = r.json().await.unwrap();
            eprintln!("GET {url} -> {code} {body}");
            return body;
        }
        assert!(Instant::now() < deadline, "{url} did not reach {code}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

pub(super) fn http_fixture() -> (TempDir, u16, String, reqwest::Client) {
    let public = tempfile::tempdir().unwrap();
    fs::write(public.path().join("index.html"), "<!doctype html>").unwrap();
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let base = format!("http://127.0.0.1:{port}");
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap();
    (public, port, base, client)
}

#[tokio::test]
async fn postgres_outage_and_recovery_same_web_process() {
    let pg = Cluster::create();
    let (public, port, base, client) = http_fixture();
    let mut server = Server(
        web(&pg, public.path(), port)
            // The running process must report its compiled identity, even with a runtime override.
            .env("FERTILE_BUILD_VERSION", "19.20.21")
            .arg("serve")
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let pid = server.0.id();
    // PostgreSQL is running, but the required application schema is absent.
    expect_http(&client, &format!("{base}/healthz/live"), 200).await;
    tokio::time::sleep(Duration::from_millis(900)).await;
    expect_http(&client, &format!("{base}/healthz/ready"), 503).await;
    checked(web(&pg, public.path(), port).arg("migrate"));
    checked(web(&pg, public.path(), port).arg("migrate"));
    let schemas = checked(pg.client("psql").args([
        "-XAt",
        "-d",
        "web_test_db",
        "-c",
        "SELECT string_agg(nspname, ',' ORDER BY nspname)
         FROM pg_namespace WHERE nspname IN ('app','blog')",
    ]));
    assert_eq!(schemas.trim(), "app,blog");
    eprintln!("web migrate -> schemas {schemas}");
    expect_http(&client, &format!("{base}/healthz/ready"), 200).await;
    let before = expect_http(&client, &format!("{base}/api/v1/system/status"), 200).await;
    assert_eq!(
        before["web"]["version"],
        option_env!("FERTILE_BUILD_VERSION").unwrap_or(env!("CARGO_PKG_VERSION"))
    );
    assert_eq!(before["web"]["commit"], env!("WEB_GIT_SHA"));
    let started = &before["web"]["started_at"];
    assert!(started.is_string());
    assert_eq!(before["notifications"]["state"], "idle");
    pg.stop();
    expect_http(&client, &format!("{base}/healthz/live"), 200).await;
    expect_http(&client, &format!("{base}/healthz/ready"), 503).await;
    let down = expect_http(&client, &format!("{base}/api/v1/system/status"), 200).await;
    assert_eq!(down["web"], before["web"]);
    assert_eq!(down["database"]["ok"], false);
    assert_eq!(down["notifications"]["state"], "unavailable");
    pg.start();
    expect_http(&client, &format!("{base}/healthz/ready"), 200).await;
    let up = expect_http(&client, &format!("{base}/api/v1/system/status"), 200).await;
    assert_eq!(up["web"], before["web"]);
    assert_eq!(&up["web"]["started_at"], started);
    assert_eq!(up["database"]["ok"], true);
    assert!(up["database"]["latency_ms"].is_number());
    assert_eq!(up["notifications"]["state"], "idle");

    // The schema is ready even when the notification health row cannot be read.
    checked(pg.client("psql").args([
        "-XAt",
        "-d",
        "web_test_db",
        "-c",
        "DELETE FROM app.notification_health",
    ]));
    let status_url = format!("{base}/api/v1/system/status");
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let status = expect_http(&client, &status_url, 200).await;
            assert_eq!(status["database"]["ok"], true);
            if status["notifications"]["state"] == "unavailable" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("notification health did not become unavailable");
    expect_http(&client, &format!("{base}/healthz/ready"), 200).await;
    assert!(server.0.try_wait().unwrap().is_none());
    eprintln!("same web pid {pid}, postgres outage and recovery verified");
}

#[tokio::test]
async fn postgres_unavailable_on_startup_is_migrated_on_reconnect() {
    let pg = Cluster::create();
    pg.stop();
    let (public, port, base, client) = http_fixture();
    let mut server = Server(
        web(&pg, public.path(), port)
            .env("WEB_AUTO_MIGRATE", "true")
            .arg("serve")
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
    );
    expect_http(&client, &format!("{base}/healthz/live"), 200).await;
    expect_http(&client, &format!("{base}/healthz/ready"), 503).await;
    pg.start();
    expect_http(&client, &format!("{base}/healthz/ready"), 200).await;
    let version = checked(pg.client("psql").args([
        "-XAt",
        "-d",
        "web_test_db",
        "-c",
        "SELECT version FROM app.schema_info WHERE component='web'",
    ]));
    assert_eq!(version.trim(), "1");
    assert!(server.0.try_wait().unwrap().is_none());
    eprintln!(
        "same web pid {}, startup outage recovered with automatic migration to schema version 1",
        server.0.id()
    );
}

#[tokio::test]
async fn postgres_integration_migration_upgrades_existing_schema() {
    let pg = Cluster::create();
    let baseline = tempfile::tempdir().unwrap();
    fs::write(
        baseline.path().join("20261122000000_initial_schemas.sql"),
        include_str!("../../migrations/20261122000000_initial_schemas.sql"),
    )
    .unwrap();
    let pool = sqlx::PgPool::connect(&pg.url()).await.unwrap();
    sqlx::migrate::Migrator::new(baseline.path())
        .await
        .unwrap()
        .run(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO app.schema_info (component, version) VALUES ('fixture', 9)")
        .execute(&pool)
        .await
        .unwrap();
    let baseline_versions: Vec<i64> =
        sqlx::query_scalar("SELECT version FROM _sqlx_migrations ORDER BY version")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(baseline_versions, vec![20261122000000]);

    let public = tempfile::tempdir().unwrap();
    checked(web(&pg, public.path(), 8090).arg("migrate"));
    checked(web(&pg, public.path(), 8090).arg("migrate"));

    let versions: Vec<i64> =
        sqlx::query_scalar("SELECT version FROM _sqlx_migrations ORDER BY version")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(
        versions,
        vec![
            20261122000000,
            20261126000000,
            20261127000000,
            20261127010000,
            20261127020000,
            20261127030000,
            20261127040000,
            20261127074531,
            20261210000000,
            20261210000500,
            20261210001000,
            20261212001000,
            20261212001100,
            20261213000000,
            20261226000000,
            20261226010000,
            20261228000000,
        ]
    );
    let valid: bool = sqlx::query_scalar(
        "SELECT indisvalid FROM pg_index
         WHERE indexrelid = 'app.notification_outbox_suppressed'::regclass
           AND indrelid = 'app.notification_outbox'::regclass AND indpred IS NOT NULL",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(valid);
    let blog_table_exists: bool =
        sqlx::query_scalar("SELECT to_regclass('blog.posts') IS NOT NULL")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(blog_table_exists);
    let components: Vec<(String, i32)> =
        sqlx::query_as("SELECT component, version FROM app.schema_info ORDER BY component")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(components, vec![("fixture".into(), 9), ("web".into(), 1)]);
    let calendar_tables_ready: bool = sqlx::query_scalar(
        "SELECT to_regclass('app.market_calendar_external') IS NOT NULL
           AND to_regclass('app.market_calendar_budget') IS NOT NULL
           AND to_regclass('app.macro_evidence') IS NOT NULL
           AND to_regclass('app.openai_daily_usage') IS NOT NULL
           AND to_regclass('app.openai_usage_30d') IS NOT NULL",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(calendar_tables_ready);
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT tablename FROM pg_tables
         WHERE schemaname = 'app' AND starts_with(tablename, 'integration_') ORDER BY tablename",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        tables,
        [
            "integration_audit",
            "integration_configs",
            "integration_credentials",
            "integration_tests",
            "integration_versions"
        ]
    );
    let notification_tables: Vec<String> = sqlx::query_scalar(
        "SELECT tablename FROM pg_tables WHERE schemaname = 'app'
         AND (tablename = 'alert_events' OR starts_with(tablename, 'notification_'))
         ORDER BY tablename",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        notification_tables,
        [
            "alert_events",
            "notification_attempts",
            "notification_deferrals",
            "notification_health",
            "notification_incidents",
            "notification_outbox",
            "notification_rules",
            "notification_silences",
        ]
    );
    let replaces_id_type: String = sqlx::query_scalar(
        "SELECT data_type FROM information_schema.columns
         WHERE table_schema = 'app' AND table_name = 'notification_outbox' AND column_name = 'replaces_id'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(replaces_id_type, "uuid");
    let watchlists_table: bool =
        sqlx::query_scalar("SELECT to_regclass('app.market_watchlists') IS NOT NULL")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(watchlists_table);
    let subaccount_audit_table: bool =
        sqlx::query_scalar("SELECT to_regclass('app.subaccount_execution_audit') IS NOT NULL")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(subaccount_audit_table);
    pool.close().await;
    pg.stop();
}

#[tokio::test]
async fn postgres_openai_usage_migration_preserves_budget_and_utc_gaps() {
    let pg = Cluster::create();
    let pool = sqlx::PgPool::connect(&pg.url()).await.unwrap();
    let baseline = tempfile::tempdir().unwrap();
    let migrations = Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
    for file in fs::read_dir(migrations).unwrap() {
        let file = file.unwrap();
        let name = file.file_name();
        let filename = name.to_str().unwrap();
        if filename.ends_with(".sql") && filename < "20261228000000" {
            fs::copy(file.path(), baseline.path().join(name)).unwrap();
        }
    }
    sqlx::migrate::Migrator::new(baseline.path())
        .await
        .unwrap()
        .run(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO app.market_calendar_budget VALUES ('2026-12-01', 99700000)")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO app.market_calendar_external (outcome, next_pull_at, fetched_at)
                 VALUES ('budget_exhausted', 'infinity', '2026-12-02T00:00:00Z')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::migrate!().run(&pool).await.unwrap();
    let resumed: bool = sqlx::query_scalar(
        "SELECT next_pull_at <= now() AND outcome = 'failed'
            AND fetched_at = '2026-12-02T00:00:00Z' FROM app.market_calendar_external",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(resumed);
    let reserved: i64 = sqlx::query_scalar(
        "SELECT reserved_microusd FROM app.market_calendar_budget WHERE month_start='2026-12-01'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(reserved, 99_700_000);

    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SET LOCAL TIME ZONE 'Pacific/Kiritimati'")
        .execute(&mut *tx)
        .await
        .unwrap();
    let empty: bool = sqlx::query_scalar(
        "SELECT count(*) = 30 AND count(DISTINCT day) = 30
           AND min(day) = (now() AT TIME ZONE 'UTC')::date - 30
           AND max(day) = (now() AT TIME ZONE 'UTC')::date - 1
           AND bool_and(ROW(attempts, measured, exhausted, unknown_attempts, input_tokens,
                            cached_input_tokens, output_tokens, search_calls,
                            estimated_microusd, estimated_usd) IS NULL)
         FROM app.openai_usage_30d",
    )
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    assert!(empty);
    sqlx::query(
        "INSERT INTO app.openai_daily_usage (day, attempts, measured, exhausted, estimated_microusd)
         SELECT (now() AT TIME ZONE 'UTC')::date - n, 4, 2, 1, 1234567
         FROM unnest(ARRAY[0, 1, 30, 31]) AS days(n)",
    )
    .execute(&mut *tx)
    .await
    .unwrap();
    let observed: bool = sqlx::query_scalar(
        "SELECT count(*) = 2 AND bool_and(unknown_attempts = 1 AND estimated_usd = 1.234567
            AND input_tokens = 0 AND cached_input_tokens = 0 AND output_tokens = 0 AND search_calls = 0)
         FROM app.openai_usage_30d WHERE attempts IS NOT NULL",
    )
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    assert!(observed);
    tx.rollback().await.unwrap();
    sqlx::query(
        "INSERT INTO app.openai_daily_usage(day, attempts, measured, estimated_microusd)
        VALUES ((now() AT TIME ZONE 'UTC')::date - 1, 1, 1, 123456789)",
    )
    .execute(&pool)
    .await
    .unwrap();
    let output = checked(
        Command::new(env!("CARGO_BIN_EXE_web"))
            .env_clear()
            .env("DATABASE_URL", pg.url())
            .arg("openai-usage"),
    );
    let values: Vec<serde_json::Value> = serde_json::from_str(&output).unwrap();
    assert_eq!(values.len(), 30);
    assert!(values[0]["estimated_usd"].is_null());
    assert_eq!(values[29]["estimated_usd"], "123.456789");
    for (exhausted, cached, cost) in [(2_i64, 0_i64, 0_i64), (0, 3, 0), (0, 0, -1)] {
        let error = sqlx::query(
            "INSERT INTO app.openai_daily_usage
                (day, attempts, measured, exhausted, input_tokens, cached_input_tokens, estimated_microusd)
             VALUES ((now() AT TIME ZONE 'UTC')::date, 2, 1, $1, 2, $2, $3)",
        )
        .bind(exhausted)
        .bind(cached)
        .bind(cost)
        .execute(&pool)
        .await
        .unwrap_err();
        assert_eq!(
            error.as_database_error().unwrap().code().as_deref(),
            Some("23514")
        );
    }
    pool.close().await;
}

#[test]
fn macro_evidence_private_config_ignores_shell_and_redacts_missing_credentials() {
    use std::os::unix::fs::PermissionsExt;
    let dir = TempDir::new().unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let config = dir.path().join("private.env");
    let job = dir.path().join("job");
    let out = dir.path().join("private-result");
    let marker = "synthetic-private-evidence";
    let card = serde_json::json!({"model":"synthetic","valid_until":"2099-01-01T00:00:00Z",
        "max_input_tokens":12000,"input_per_million_microusd":100,
        "output_per_million_microusd":1000,"search_microusd":500});
    let input = serde_json::json!({
        "event_id":marker,"window":"pre_release","task":"expectation","series":"SYN",
        "period":"2026-11","unit":"percent","scheduled_at":"2098-01-01T10:00:00Z",
        "allowed_domains":["publisher.invalid"]
    });
    fs::write(&job, input.to_string()).unwrap();
    fs::set_permissions(&job, fs::Permissions::from_mode(0o600)).unwrap();
    let settings = format!(
        "WEB_MACRO_EVIDENCE_ENABLED=1\nDATABASE_URL={marker}\nWEB_OPENAI_CALENDAR_MODEL=synthetic\n\
         WEB_OPENAI_CALENDAR_RESERVE_MICROUSD=1\nWEB_OPENAI_CALENDAR_KEY_FILE={}\n",
        dir.path().join(marker).display()
    );
    for (extra, expected) in [
        (String::new(), "unknown_cost"),
        (format!("WEB_OPENAI_RATE_CARD={card}\n"), "key_unavailable"),
    ] {
        fs::write(&config, format!("{settings}{extra}")).unwrap();
        fs::set_permissions(&config, fs::Permissions::from_mode(0o600)).unwrap();
        let response = Command::new(env!("CARGO_BIN_EXE_web"))
            .env_clear()
            .env("RUST_LOG", "trace")
            .env("WEB_OPENAI_RATE_CARD", card.to_string())
            .arg("macro-evidence")
            .arg(&job)
            .arg(&out)
            .arg(&config)
            .output()
            .unwrap();
        assert_eq!(response.status.code(), Some(1));
        assert!(response.stdout.is_empty());
        assert!(!out.exists());
        let message = String::from_utf8(response.stderr).unwrap();
        assert!(!message.contains(marker));
        let event: serde_json::Value = serde_json::from_str(&message).unwrap();
        assert_eq!(event["fields"]["stage"], "macro_evidence");
        assert_eq!(event["fields"]["reason"], expected);
    }
}
