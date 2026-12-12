//! Synthetic F1 partitions served over loopback, with isolated alert storage.
use super::*;
use crate::config::business_alerts::MarketWatch;
use serde_json::Value;
use std::sync::Mutex;

struct Feed {
    rows: Vec<Value>,
    calls: Vec<Option<usize>>,
    limit: usize,
    allowed: bool,
}

struct Run {
    state: AppState,
    rules: Rules,
    feed: Arc<Mutex<Feed>>,
    upstream: tokio::task::JoinHandle<()>,
    _cluster: Cluster,
}

impl Drop for Run {
    fn drop(&mut self) {
        self.upstream.abort();
    }
}

impl Run {
    async fn start(now: DateTime<Utc>, rows: Vec<Value>) -> Self {
        let cluster = Cluster::create();
        let wait = Duration::from_secs(3);
        let db = Database::new(&cluster.url(), wait, wait).unwrap();
        db.migrate().await.unwrap();
        let feed = Arc::new(Mutex::new(Feed {
            rows,
            calls: Vec::new(),
            limit: usize::MAX,
            allowed: true,
        }));
        let marks = feed.clone();
        let pages = feed.clone();
        let app = Router::new()
            .route(
                "/api/v1/market/watermarks",
                get(move || {
                    let feed = marks.clone();
                    async move {
                        let mut feed = feed.lock().unwrap();
                        feed.calls.push(None);
                        Json(json!({
                            "access": policy(true),
                            "as_of": now,
                            "watermarks": {
                                "local_durable": feed.rows.len().to_string(),
                                "projected": "0",
                                "remote_verified": null,
                                "source_latest": null
                            }
                        }))
                    }
                }),
            )
            .route(
                "/api/v1/market/wal",
                get(move |Query(query): Query<HashMap<String, String>>| {
                    let feed = pages.clone();
                    async move {
                        let mut feed = feed.lock().unwrap();
                        let after: usize = query["after"].parse().unwrap();
                        let through: usize = query["through"].parse().unwrap();
                        feed.calls.push(Some(after));
                        let end = after.saturating_add(feed.limit).min(through);
                        Json(json!({
                            "access": policy(feed.allowed),
                            "as_of": now,
                            "through": through.to_string(),
                            "durable_through": feed.rows.len().to_string(),
                            "next_after": (end < through).then(|| end.to_string()),
                            "records": &feed.rows[after..end]
                        }))
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let upstream = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let config = Settings::load(std::path::Path::new("config"), |key| {
            (key == "FINANCE_BASE_URL").then(|| url.clone())
        })
        .unwrap();
        let directory = tempfile::tempdir().unwrap();
        let token = directory.path().join("fixture.env");
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&token)
            .unwrap()
            .write_all(format!("WEB_ADMIN_TOKEN={}", Uuid::new_v4()).as_bytes())
            .unwrap();
        let state = AppState {
            finance: Finance::new(&config.finance).unwrap(),
            config: Arc::new(config),
            db,
            write_access: WriteAccess::load(&token, 32, wait).unwrap(),
            credential_store: None,
            started_at: now,
        };
        let id = Uuid::new_v4();
        let condition = Condition::PriceBreakout;
        store::put_rule(
            &state.db,
            id,
            0,
            RuleConfig {
                condition,
                severity: Severity::Important,
                enabled: true,
                email_enabled: true,
                cooldown_seconds: None,
                reminder_seconds: None,
                min_occurrences: 1,
            },
        )
        .await
        .unwrap();
        Self {
            state,
            rules: Rules::from([(condition, vec![id])]),
            feed,
            upstream,
            _cluster: cluster,
        }
    }

    async fn assert_triggers(&self, expected: &[&MarketWatch]) {
        let mut db = self.state.db.connection().await.unwrap();
        let keys = sqlx::query_scalar::<_, Uuid>(
            "SELECT incident_key FROM app.alert_events WHERE phase = 'triggered' ORDER BY incident_key",
        )
        .fetch_all(&mut *db)
        .await
        .unwrap();
        let mut expected = expected.iter().map(|w| w.key()).collect::<Vec<_>>();
        expected.sort_unstable();
        assert_eq!(keys, expected);
    }
}

fn watch(name: &str) -> MarketWatch {
    MarketWatch {
        source: "synthetic".into(),
        product: "test".into(),
        instrument: format!("{name}.SYNTH"),
        channel: "bars-1m".into(),
        bar_seconds: 60,
        above: Some("101".into()),
        below: None,
        move_basis_points: None,
        volume_multiple: None,
    }
}

fn sample(watch: &MarketWatch, seq: u64, opened: DateTime<Utc>, close: &str) -> Value {
    let mut row = wal_row(seq as usize, opened, close, "10");
    row["event"]["instrument_id"] = json!(watch.instrument);
    row
}

fn number(rows: &mut [Value]) {
    for (i, row) in rows.iter_mut().enumerate() {
        row["position"] = json!((i + 1).to_string());
    }
}

#[tokio::test]
async fn only_consecutive_unambiguous_bars_trigger_across_wal_partitions() {
    let now = timestamp("2026-05-01T12:02:05Z").unwrap();
    let start = now - TimeDelta::seconds(125);
    let names = [
        "GOOD",
        "REPLAY",
        "BEAT",
        "HOLE",
        "GAP",
        "RESET",
        "DOWN",
        "CLASH",
        "CORRECTED",
        "EPOCH",
        "STALE",
        "LATE",
        "BADFRAME",
    ];
    let watches = names.map(watch);
    let mut rows = Vec::new();
    for (name, w) in names.into_iter().zip(&watches) {
        let first = sample(w, 10, start, "100");
        let mut last = sample(w, 11, start + TimeDelta::minutes(1), "102");
        let mut middle = last.clone();
        middle["event"]["kind"] = json!("heartbeat");
        middle["event"]["payload"] = json!({});
        rows.push(first.clone());
        match name {
            "GOOD" => {}
            "REPLAY" => {
                let mut again = first.clone();
                again["event"]["receive_ts"] =
                    json!(now.timestamp_nanos_opt().unwrap().to_string());
                rows.push(again);
            }
            "HOLE" => last["event"]["seq"] = json!("12"),
            "CLASH" => rows.push(sample(w, 10, start, "99")),
            "EPOCH" => last["event"]["epoch"] = json!("2"),
            "STALE" => last["event"]["seq"] = json!("8"),
            "LATE" => {
                last["event"]["first_available_ts"] = json!(
                    (now + TimeDelta::minutes(1))
                        .timestamp_nanos_opt()
                        .unwrap()
                        .to_string()
                )
            }
            "BADFRAME" => last["event"]["exchange_ts"] = first["event"]["exchange_ts"].clone(),
            _ => {
                last["event"]["seq"] = json!("12");
                match name {
                    "GAP" => {
                        middle["event"]["kind"] = json!("gap");
                        middle["event"]["payload"] =
                            json!({"reason":"missing","from_ts":"1","to_ts":"2"});
                    }
                    "DOWN" => {
                        middle["event"]["kind"] = json!("status");
                        middle["event"]["payload"] = json!({"state":"disconnected"});
                    }
                    "RESET" => {
                        middle["event"]["epoch"] = json!("2");
                        middle["event"]["seq"] = json!("0");
                        middle["event"]["kind"] = json!("reset");
                        middle["event"]["payload"] = json!({"reason":"restart"});
                        last["event"]["epoch"] = json!("2");
                        last["event"]["seq"] = json!("1");
                    }
                    "CORRECTED" => {
                        middle["event"]["kind"] = json!("correction");
                        middle["event"]["revision"] = json!("1");
                        middle["event"]["payload"] = json!({"target_epoch":"1","target_seq":"10","replacement":{"kind":"bar_closed","payload":sample(w,10,start,"103")["event"]["payload"]}});
                    }
                    "BEAT" => {}
                    _ => unreachable!(),
                }
                rows.push(middle);
            }
        }
        rows.push(last);
    }
    number(&mut rows);
    let run = Run::start(now, rows).await;
    let mut bars = market::Bars::default();
    bars.poll(&run.state, &run.rules, &watches, now).await;
    run.assert_triggers(&[&watches[0], &watches[1], &watches[2]])
        .await;
    assert_eq!(run.feed.lock().unwrap().calls, [None, Some(0)]);
}

#[tokio::test]
async fn one_watermark_and_one_read_per_distinct_cursor_with_independent_retry() {
    let now = timestamp("2026-05-01T12:02:05Z").unwrap();
    let [a, b] = [watch("LEFT"), watch("RIGHT")];
    let watches = [a.clone(), b.clone()];
    let mut rows = vec![
        sample(&a, 1, now - TimeDelta::seconds(125), "100"),
        sample(&b, 1, now - TimeDelta::seconds(115), "100"),
        sample(&a, 2, now - TimeDelta::seconds(65), "102"),
        sample(&b, 2, now - TimeDelta::seconds(55), "102"),
    ];
    number(&mut rows);
    let run = Run::start(now, rows).await;
    run.feed.lock().unwrap().limit = 2;
    let mut bars = market::Bars::default();
    for _ in 0..2 {
        bars.poll(&run.state, &run.rules, &watches, now).await;
    }
    run.assert_triggers(&[&a]).await;
    {
        let mut feed = run.feed.lock().unwrap();
        feed.rows
            .push(sample(&a, 3, now - TimeDelta::seconds(5), "103"));
        number(&mut feed.rows);
    }
    bars.poll(
        &run.state,
        &run.rules,
        &watches,
        now + TimeDelta::seconds(60),
    )
    .await;
    run.assert_triggers(&[&a, &b]).await;
    let feed = run.feed.lock().unwrap();
    assert_eq!(
        feed.calls,
        [None, Some(0), None, Some(2), None, Some(2), Some(4)]
    );
}

#[tokio::test]
async fn permission_loss_between_pages_discards_the_unlicensed_baseline() {
    let now = timestamp("2026-05-01T12:02:05Z").unwrap();
    let watches = [watch("EDGE")];
    let start = now - TimeDelta::seconds(125);
    let rows = vec![
        sample(&watches[0], 1, start, "100"),
        sample(&watches[0], 2, start + TimeDelta::minutes(1), "102"),
        sample(&watches[0], 3, start + TimeDelta::minutes(2), "100"),
        sample(&watches[0], 4, start + TimeDelta::minutes(3), "102"),
    ];
    let run = Run::start(now, rows).await;
    let mut bars = market::Bars::default();
    run.feed.lock().unwrap().limit = 1;
    bars.poll(&run.state, &run.rules, &watches, now).await;
    run.feed.lock().unwrap().allowed = false;
    bars.poll(&run.state, &run.rules, &watches, now).await;
    run.feed.lock().unwrap().allowed = true;
    bars.poll(&run.state, &run.rules, &watches, now).await;
    run.assert_triggers(&[]).await;
    for i in 1..=2 {
        bars.poll(
            &run.state,
            &run.rules,
            &watches,
            now + TimeDelta::minutes(i),
        )
        .await;
    }
    run.assert_triggers(&[&watches[0]]).await;
    assert_eq!(
        run.feed.lock().unwrap().calls,
        [
            None,
            Some(0),
            None,
            Some(1),
            None,
            Some(1),
            None,
            Some(2),
            None,
            Some(3)
        ]
    );
}

#[tokio::test]
async fn conflicts_and_corrections_late_in_the_page_cancel_only_affected_crossings() {
    let now = timestamp("2026-05-01T12:02:05Z").unwrap();
    let start = now - TimeDelta::seconds(125);
    let watches = ["SAME", "CHANGED", "REVISED", "OTHER"].map(watch);
    let mut rows = Vec::new();
    for (i, w) in watches.iter().enumerate() {
        let first = sample(w, 10, start, "100");
        rows.push(first.clone());
        rows.push(sample(w, 11, start + TimeDelta::minutes(1), "102"));
        match i {
            0 => rows.push(first),
            1 => rows.push(sample(w, 10, start, "103")),
            _ => {
                let mut correction = sample(w, 12, start, "103");
                correction["event"]["kind"] = json!("correction");
                correction["event"]["revision"] = json!("1");
                correction["event"]["payload"] = json!({"target_epoch":"1","target_seq":if i==2 {"10"}else{"9"},"replacement":{"kind":"bar_closed","payload":correction["event"]["payload"]}});
                rows.push(correction);
            }
        }
    }
    number(&mut rows);
    let run = Run::start(now, rows).await;
    market::Bars::default()
        .poll(&run.state, &run.rules, &watches, now)
        .await;
    run.assert_triggers(&[&watches[0], &watches[3]]).await;
}
