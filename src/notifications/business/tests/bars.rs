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
        Self::start_for(now, rows, Condition::PriceBreakout).await
    }

    async fn start_for(now: DateTime<Utc>, rows: Vec<Value>, condition: Condition) -> Self {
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

#[tokio::test]
async fn heartbeats_preserve_baseline_evidence_until_the_next_page_is_checked() {
    let now = timestamp("2026-05-01T12:02:05Z").unwrap();
    let start = now - TimeDelta::seconds(125);
    let watches = ["BEFORE", "AFTER", "CLASH", "REVISED"].map(watch);
    let mut rows = Vec::new();
    let mut next = Vec::new();
    for (i, w) in watches.iter().enumerate() {
        let mut first = sample(w, 1, start, "100");
        let mut beat = sample(w, 2, start, "100");
        beat["event"]["kind"] = json!("heartbeat");
        beat["event"]["payload"] = json!({});
        rows.extend([first.clone(), beat]);
        let crossing = sample(w, 3, start + TimeDelta::minutes(1), "102");
        first["event"]["receive_ts"] = json!(now.timestamp_nanos_opt().unwrap().to_string());
        match i {
            0 => next.extend([first, crossing]),
            1 => next.extend([crossing, first]),
            2 => next.extend([crossing, sample(w, 1, start, "103")]),
            _ => {
                let mut correction = sample(w, 4, start, "103");
                correction["event"]["kind"] = json!("correction");
                correction["event"]["revision"] = json!("1");
                correction["event"]["payload"] = json!({
                    "target_epoch":"1","target_seq":"1",
                    "replacement":{"kind":"bar_closed","payload":correction["event"]["payload"]}
                });
                next.extend([crossing, correction]);
            }
        }
    }
    let cut = rows.len();
    rows.extend(next);
    number(&mut rows);
    let run = Run::start(now, rows).await;
    run.feed.lock().unwrap().limit = cut;
    let mut bars = market::Bars::default();
    bars.poll(&run.state, &run.rules, &watches, now).await;
    run.assert_triggers(&[]).await;
    bars.poll(&run.state, &run.rules, &watches, now).await;
    run.assert_triggers(&[&watches[0], &watches[1]]).await;
    let db = &run.state.db;
    let committed = store::list_alerts(db, 10, None, false).await.unwrap();
    assert_eq!(committed.len(), 2);
    // A conflict on a later page must not rewrite either committed delivery.
    {
        let mut feed = run.feed.lock().unwrap();
        feed.rows
            .push(sample(&watches[0], 3, start + TimeDelta::minutes(1), "99"));
        number(&mut feed.rows);
    }
    bars.poll(&run.state, &run.rules, &watches, now).await;
    let current = store::list_alerts(db, 10, None, false).await.unwrap();
    assert_eq!(current.len(), 2);
    for (old, new) in committed.iter().zip(&current) {
        assert_eq!(new.id, old.id);
        assert_eq!(new.deliveries.len(), 1);
        assert_eq!(new.deliveries[0].id, old.deliveries[0].id);
        assert_eq!(new.duplicate_count, 0);
    }
}

#[tokio::test]
async fn a_confirmed_return_after_a_gap_rearms_the_alert_and_retries_the_same_page() {
    use crate::notifications::{model::DeliveryStatus, store::silence};
    let now = timestamp("2026-05-01T12:02:05Z").unwrap();
    let start = now - TimeDelta::seconds(125);
    let watches = [watch("UP")];
    let mut rows = vec![
        sample(&watches[0], 1, start, "100"),
        sample(&watches[0], 2, start + TimeDelta::minutes(1), "102"),
        sample(&watches[0], 4, start + TimeDelta::minutes(2), "103"),
        sample(&watches[0], 6, start + TimeDelta::minutes(3), "101"),
        sample(&watches[0], 7, start + TimeDelta::minutes(4), "102"),
    ];
    number(&mut rows);
    let run = Run::start(now, rows).await;
    let db = &run.state.db;
    let mut bars = market::Bars::default();
    run.feed.lock().unwrap().limit = 2;
    bars.poll(&run.state, &run.rules, &watches, now).await;
    let first = store::list_alerts(db, 10, None, false)
        .await
        .unwrap()
        .pop()
        .unwrap();
    let request = serde_json::from_value(json!({
        "until": Utc::now() + TimeDelta::hours(1), "reason": "synthetic first crossing"
    }))
    .unwrap();
    silence::change(
        db,
        silence::Target::Alert(first.id.parse().unwrap()),
        Some(request),
    )
    .await
    .unwrap()
    .unwrap();
    run.feed.lock().unwrap().limit = 1;
    bars.poll(
        &run.state,
        &run.rules,
        &watches,
        now + TimeDelta::minutes(1),
    )
    .await;
    let unchanged = store::list_alerts(db, 10, None, false).await.unwrap();
    assert_eq!(unchanged.len(), 1);
    assert_eq!(unchanged[0].incident_active, Some(true));

    // Let the recovery commit, then fail the new alert's outbox insert.
    let mut conn = db.connection().await.unwrap();
    sqlx::query("ALTER TABLE app.notification_outbox ADD CONSTRAINT stop_alert CHECK (kind <> 'alert') NOT VALID")
        .execute(&mut *conn).await.unwrap();
    run.feed.lock().unwrap().limit = 2;
    let later = now + TimeDelta::minutes(3);
    bars.poll(&run.state, &run.rules, &watches, later).await;
    let partial = store::list_alerts(db, 10, None, false).await.unwrap();
    assert_eq!(partial.len(), 2);
    assert_eq!(partial[0].phase, Phase::Recovered);
    assert_eq!(partial[0].incident_active, Some(false));
    sqlx::query("ALTER TABLE app.notification_outbox DROP CONSTRAINT stop_alert")
        .execute(&mut *conn)
        .await
        .unwrap();
    drop(conn);
    bars.poll(&run.state, &run.rules, &watches, later).await;
    assert_eq!(
        run.feed.lock().unwrap().calls,
        [None, Some(0), None, Some(2), None, Some(3), None, Some(3)]
    );
    run.feed.lock().unwrap().limit = usize::MAX;
    market::Bars::default()
        .poll(&run.state, &run.rules, &watches, later)
        .await;
    let alerts = store::list_alerts(db, 10, None, false).await.unwrap();
    assert_eq!(alerts.len(), 3);
    assert_eq!(alerts[2].id, first.id);
    assert_eq!(alerts[1].id, partial[0].id);
    assert!(alerts[2].silenced_until.is_some());
    assert!(alerts[0].silenced_until.is_none() && alerts[1].silenced_until.is_none());
    for (alert, (minute, kind, active)) in alerts.iter().zip([
        (5, DeliveryKind::Alert, true),
        (4, DeliveryKind::Recovery, false),
        (2, DeliveryKind::Alert, false),
    ]) {
        assert_eq!(alert.observed_at, start + TimeDelta::minutes(minute));
        assert_eq!(alert.incident_active, Some(active));
        assert_eq!(alert.duplicate_count, 0);
        assert_eq!(alert.deliveries.len(), 1);
        assert_eq!(alert.deliveries[0].kind, kind);
        assert_eq!(alert.deliveries[0].status, DeliveryStatus::Pending);
    }
}

#[tokio::test]
async fn a_breakdown_recovers_only_on_a_trustworthy_new_baseline() {
    let now = timestamp("2026-05-01T12:02:05Z").unwrap();
    let start = now - TimeDelta::seconds(125);
    let mut w = watch("DOWN");
    w.above = None;
    w.below = Some("99".into());
    let mut rows = vec![
        sample(&w, 1, start, "100"),
        sample(&w, 2, start + TimeDelta::minutes(1), "98"),
        sample(&w, 4, start + TimeDelta::minutes(2), "99"),
        sample(&w, 4, start + TimeDelta::minutes(2), "98"),
        sample(&w, 6, start + TimeDelta::minutes(3), "99"),
        sample(&w, 7, start + TimeDelta::minutes(4), "98"),
    ];
    number(&mut rows);
    let run = Run::start_for(now, rows, Condition::PriceBreakdown).await;
    let watches = [w];
    let mut bars = market::Bars::default();
    run.feed.lock().unwrap().limit = 2;
    for offset in 0..=1 {
        bars.poll(
            &run.state,
            &run.rules,
            &watches,
            now + TimeDelta::minutes(offset),
        )
        .await;
    }
    let db = &run.state.db;
    let active = store::list_alerts(db, 10, None, false).await.unwrap();
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].incident_active, Some(true));
    run.feed.lock().unwrap().limit = 1;
    bars.poll(
        &run.state,
        &run.rules,
        &watches,
        now + TimeDelta::minutes(2),
    )
    .await;
    let recovered = store::list_alerts(db, 10, None, false).await.unwrap();
    assert_eq!(recovered.len(), 2);
    assert_eq!(recovered[0].deliveries[0].kind, DeliveryKind::Recovery);
    assert_eq!(recovered[0].observed_at, start + TimeDelta::minutes(4));
    bars.poll(
        &run.state,
        &run.rules,
        &watches,
        now + TimeDelta::minutes(3),
    )
    .await;
    let latest = store::list_alerts(db, 10, None, false).await.unwrap();
    assert_eq!(latest.len(), 3);
    assert_eq!(latest[0].deliveries[0].kind, DeliveryKind::Alert);
    assert_eq!(latest[0].incident_active, Some(true));
    assert_eq!(latest[2].incident_active, Some(false));
}

#[tokio::test]
async fn a_conflicting_heartbeat_invalidates_only_comparisons_spanning_its_position() {
    let now = timestamp("2026-05-01T12:02:05Z").unwrap();
    let start = now - TimeDelta::seconds(125);
    let watches = ["SAMEPAGE", "ACROSS", "REPLAY", "AFTER", "BEFORE"].map(watch);
    let mut rows = Vec::new();
    let mut beats = Vec::new();
    let mut final_page = Vec::new();
    for (i, w) in watches.iter().enumerate() {
        let heartbeat = |seq| {
            let mut beat = sample(w, seq, start, "100");
            beat["event"]["kind"] = json!("heartbeat");
            beat["event"]["payload"] = json!({});
            beat
        };
        let prefix = [sample(w, 1, start, "100"), heartbeat(2)];
        if i == 0 {
            final_page.extend(prefix);
            final_page.push(heartbeat(3));
        } else {
            rows.extend(prefix);
            beats.push(heartbeat(3));
        }
        let crossing = sample(w, 4, start + TimeDelta::minutes(1), "102");
        let mut repeat = heartbeat(if i == 3 { 5 } else { 2 });
        repeat["event"]["receive_ts"] = json!(now.timestamp_nanos_opt().unwrap().to_string());
        if matches!(i, 0 | 1 | 3) {
            repeat["event"]["kind"] = json!("status");
            repeat["event"]["payload"] = json!({"state":"disconnected"});
        }
        if i == 4 {
            final_page.extend([repeat, crossing]);
        } else {
            final_page.extend([crossing, repeat]);
        }
    }
    let limits = [rows.len(), beats.len(), final_page.len()];
    rows.extend(beats);
    rows.extend(final_page);
    number(&mut rows);
    let run = Run::start(now, rows).await;
    let mut bars = market::Bars::default();
    for limit in limits {
        run.feed.lock().unwrap().limit = limit;
        bars.poll(&run.state, &run.rules, &watches, now).await;
    }
    run.assert_triggers(&[&watches[2], &watches[3], &watches[4]])
        .await;
    let alerts = store::list_alerts(&run.state.db, 10, None, false)
        .await
        .unwrap();
    assert_eq!(alerts.len(), 3);
    assert!(alerts.iter().all(|alert| alert.deliveries.len() == 1));
}

fn correction(w: &MarketWatch, seq: u64, target: u64, opened: DateTime<Utc>) -> Value {
    let mut row = sample(w, seq, opened, "103");
    row["event"]["kind"] = json!("correction");
    row["event"]["revision"] = json!("1");
    row["event"]["payload"] = json!({
        "target_epoch": "1", "target_seq": target.to_string(),
        "replacement": {"kind": "bar_closed", "payload": row["event"]["payload"]}
    });
    row
}

#[tokio::test]
async fn a_return_survives_a_revision_of_the_previous_bar_or_a_conflicting_heartbeat() {
    let now = timestamp("2026-05-01T12:02:05Z").unwrap();
    let at = |minute| now - TimeDelta::seconds(125) + TimeDelta::minutes(minute);
    let watches = ["EARLY", "LATE", "HEARTBEAT", "BOTH", "TARGET"].map(watch);
    let mut rows = Vec::new();
    let mut next = Vec::new();
    for (i, w) in watches.iter().enumerate() {
        rows.extend([sample(w, 1, at(0), "100"), sample(w, 2, at(1), "102")]);
        match i {
            0 => next.extend([correction(w, 3, 2, at(1)), sample(w, 4, at(2), "100")]),
            1 => next.extend([sample(w, 3, at(2), "100"), correction(w, 4, 2, at(1))]),
            2 | 3 => {
                let mut beat = sample(w, 3, at(1), "100");
                beat["event"]["kind"] = json!("heartbeat");
                beat["event"]["payload"] = json!({});
                next.extend([beat.clone(), sample(w, 4, at(2), "100")]);
                if i == 3 {
                    next.push(correction(w, 5, 2, at(1)));
                }
                next.push(sample(w, if i == 3 { 6 } else { 5 }, at(3), "102"));
                beat["event"]["kind"] = json!("status");
                beat["event"]["payload"] = json!({"state": "disconnected"});
                next.push(beat);
                continue;
            }
            _ => next.extend([sample(w, 3, at(2), "100"), correction(w, 4, 3, at(2))]),
        }
        next.push(sample(w, 5, at(3), "102"));
    }
    let cut = rows.len();
    rows.extend(next);
    number(&mut rows);
    let run = Run::start(now, rows).await;
    let db = &run.state.db;
    let mut bars = market::Bars::default();
    run.feed.lock().unwrap().limit = cut;
    bars.poll(&run.state, &run.rules, &watches, now).await;
    let original = store::list_alerts(db, 20, None, false).await.unwrap();
    assert_eq!(original.len(), watches.len());

    // Fail the recovery itself, then retry from the same committed prefix.
    run.feed.lock().unwrap().limit = usize::MAX;
    let mut conn = db.connection().await.unwrap();
    sqlx::query("ALTER TABLE app.notification_outbox ADD CONSTRAINT stop_recovery CHECK (kind <> 'recovery') NOT VALID")
        .execute(&mut *conn).await.unwrap();
    let later = now + TimeDelta::minutes(2);
    bars.poll(&run.state, &run.rules, &watches, later).await;
    assert_eq!(
        store::list_alerts(db, 20, None, false).await.unwrap().len(),
        original.len()
    );
    sqlx::query("ALTER TABLE app.notification_outbox DROP CONSTRAINT stop_recovery")
        .execute(&mut *conn)
        .await
        .unwrap();
    drop(conn);
    bars.poll(&run.state, &run.rules, &watches, later).await;
    assert_eq!(
        run.feed.lock().unwrap().calls,
        [None, Some(0), None, Some(cut), None, Some(cut)]
    );
    let expected = watches.iter().chain(&watches[..4]).collect::<Vec<_>>();
    run.assert_triggers(&expected).await;
    let latest = store::list_alerts(db, 20, None, false).await.unwrap();
    assert_eq!(latest.len(), original.len() + 8);
    for (old, new) in original.iter().zip(&latest[8..]) {
        assert_eq!(old.id, new.id);
        assert_eq!(old.deliveries[0].id, new.deliveries[0].id);
    }
    for event in &latest {
        assert_eq!(event.deliveries.len(), 1);
        assert_eq!(event.duplicate_count, 0);
        assert_eq!(event.disposition, Disposition::Pending);
    }
    for pair in latest[..8].chunks_exact(2) {
        assert_eq!(pair[0].observed_at, at(4));
        assert_eq!(pair[0].deliveries[0].kind, DeliveryKind::Alert);
        assert_eq!(pair[1].observed_at, at(3));
        assert_eq!(pair[1].deliveries[0].kind, DeliveryKind::Recovery);
    }
}

#[tokio::test]
async fn invalid_corrections_do_not_advance_the_cursor_or_seed_the_next_page() {
    let now = timestamp("2026-05-01T12:02:05Z").unwrap();
    let start = now - TimeDelta::seconds(125);
    let w = watch("BOUNDARY");
    let mut rows = vec![
        sample(&w, 10, start - TimeDelta::minutes(1), "100"),
        correction(&w, 1, 10, start - TimeDelta::minutes(1)),
        sample(&w, 2, start, "100"),
        sample(&w, 3, start + TimeDelta::minutes(1), "102"),
    ];
    for row in &mut rows[1..] {
        row["event"]["epoch"] = json!("2");
    }
    number(&mut rows);
    let run = Run::start(now, rows).await;
    let watches = [w];
    let mut bars = market::Bars::default();
    run.feed.lock().unwrap().limit = 1;
    bars.poll(&run.state, &run.rules, &watches, now).await;
    run.feed.lock().unwrap().limit = 2;
    for (epoch, seq, revision) in [
        ("2", "2", "1"),
        ("2", "1", "1"),
        ("3", "0", "1"),
        ("0", "10", "1"),
        ("1", "10", "0"),
        ("1", "10", "-1"),
        ("1", "10", "1"),
    ] {
        {
            let mut feed = run.feed.lock().unwrap();
            let event = &mut feed.rows[1]["event"];
            event["payload"]["target_epoch"] = json!(epoch);
            event["payload"]["target_seq"] = json!(seq);
            event["revision"] = json!(revision);
        }
        bars.poll(&run.state, &run.rules, &watches, now).await;
        assert_eq!(run.feed.lock().unwrap().calls.last(), Some(&Some(1)));
        run.assert_triggers(&[]).await;
    }
    // The last correction targets epoch 1, position 10 from epoch 2, position 1.
    bars.poll(&run.state, &run.rules, &watches, now).await;
    assert_eq!(run.feed.lock().unwrap().calls.last(), Some(&Some(3)));
    run.assert_triggers(&[&watches[0]]).await;
}

#[tokio::test]
async fn a_standalone_close_cannot_trigger_a_price_or_volume_anomaly() {
    let now = timestamp("2026-05-01T12:02:05Z").unwrap();
    let start = now - TimeDelta::seconds(125);
    let mut watches = ["BOTH", "PREVIOUS", "CURRENT"].map(watch);
    let mut rows = Vec::new();
    for (i, w) in watches.iter_mut().enumerate() {
        w.move_basis_points = Some(100);
        w.volume_multiple = Some(2);
        let mut last = sample(w, 2, start + TimeDelta::minutes(1), "102");
        last["event"]["payload"]["volume"] = json!("20");
        rows.extend([sample(w, 1, start, "100"), last]);
        if i > 0 {
            rows.push(correction(
                w,
                3,
                i as u64,
                start + TimeDelta::minutes(i as i64 - 1),
            ));
        }
    }
    number(&mut rows);
    let run = Run::start_for(now, rows, Condition::MarketAnomaly).await;
    market::Bars::default()
        .poll(&run.state, &run.rules, &watches, now)
        .await;
    run.assert_triggers(&[&watches[0]]).await;
}
