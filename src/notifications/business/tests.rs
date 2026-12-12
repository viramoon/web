mod bars;
mod synthetic;

use super::*;
use crate::{
    auth::WriteAccess,
    config::Settings,
    database::Database,
    finance::Finance,
    notifications::{
        model::{DeliveryKind, Disposition, RuleConfig, Severity},
        store,
    },
    test_postgres::Cluster,
};
use axum::{
    Json, Router,
    extract::{Path, Query},
    routing::get,
};
use chrono::TimeDelta;
use serde_json::json;
use std::{
    fs::OpenOptions,
    io::Write,
    os::unix::fs::OpenOptionsExt,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};
use synthetic::{policy, wal_row};

#[tokio::test]
async fn finance_observations_reuse_alert_outbox_and_remain_idempotent_across_pollers() {
    let cluster = Cluster::create();
    let wait = Duration::from_secs(2);
    let db = Database::new(&cluster.url(), wait, wait).unwrap();
    db.migrate().await.unwrap();
    let now = timestamp("2026-05-01T12:02:05Z").unwrap();
    let watches: BusinessAlertConfig = serde_yaml::from_str(
        "backtests_created_after: '2026-05-01T00:00:00Z'\nmarket:\n  - source: synthetic\n    product: test\n    instrument: TEST.SYNTH\n    channel: bars-1m\n    bar_seconds: 60\n    above: '101.000000000000000001'\n    move_basis_points: 100\n    volume_multiple: 2\n",
    ).unwrap();
    watches.validate().unwrap();
    let round = Arc::new(AtomicUsize::new(0));
    let rows = [
        wal_row(1, now - TimeDelta::seconds(125), "100", "10"),
        wal_row(
            2,
            now - TimeDelta::seconds(65),
            "101.000000000000000002",
            "20",
        ),
        wal_row(3, now - TimeDelta::seconds(5), "99", "10"),
    ];
    let jobs_created = (now - TimeDelta::minutes(10)).to_rfc3339();
    let original = Job {
        id: 3,
        status: JobStatus::Running,
        created_at: jobs_created,
        ..Default::default()
    };
    // The response can include jobs created after the monitor took its poll timestamp.
    let racing = Job {
        id: 1,
        created_at: (now + TimeDelta::milliseconds(1)).to_rfc3339(),
        ..original.clone()
    };
    let initial_jobs = [
        racing.clone(),
        Job {
            id: 2,
            status: JobStatus::Succeeded,
            ..racing
        },
        original,
    ];
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new()
        .route(
            "/api/v1/market/watermarks",
            get({
                let round = round.clone();
                move || {
                    let round = round.load(Ordering::SeqCst);
                    async move {
                        Json(json!({"access":policy(round != 0), "as_of":now,
                "watermarks":{"local_durable":if round > 1 {"3"} else {"2"},"projected":"0",
                    "remote_verified":null,"source_latest":null}}))
                    }
                }
            }),
        )
        .route(
            "/api/v1/market/wal",
            get(move |Query(query): Query<HashMap<String, String>>| {
                let after: usize = query["after"].parse().unwrap();
                let through: usize = query["through"].parse().unwrap();
                let end = (after + 1).min(through);
                let page = rows[after..end].to_vec();
                let next_after = (end < through).then(|| end.to_string());
                async move {
                    Json(
                        json!({"access":policy(true),"as_of":now,"through":through.to_string(),
                "durable_through":through.to_string(),"next_after":next_after,"records":page}),
                    )
                }
            }),
        )
        .route(
            "/api/v1/backtests",
            get({
                let jobs = initial_jobs.clone();
                move |Query(query): Query<HashMap<String, String>>| {
                    let after = query
                        .get("cursor")
                        .map_or(0, |cursor| cursor.parse().unwrap());
                    let mut remaining = jobs.iter().filter(|job| job.id > after);
                    let items: Vec<_> = remaining.by_ref().take(2).cloned().collect();
                    let next = remaining.next().map(|_| items.last().unwrap().id);
                    async move { Json(json!({"items":items,"next_cursor":next})) }
                }
            }),
        )
        .route(
            "/api/v1/backtests/{id}",
            get(move |Path(id): Path<i64>| {
                let job = Job {
                    status: JobStatus::Succeeded,
                    ..initial_jobs
                        .iter()
                        .find(|job| job.id == id)
                        .unwrap()
                        .clone()
                };
                async move { Json(job) }
            }),
        );
    let upstream = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let directory = tempfile::tempdir().unwrap();
    let token_file = directory.path().join("fixture.env");
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&token_file)
        .unwrap()
        .write_all(format!("WEB_ADMIN_TOKEN={}", Uuid::new_v4()).as_bytes())
        .unwrap();
    let config = Settings::load(std::path::Path::new("config"), |key| {
        (key == "FINANCE_BASE_URL").then(|| url.clone())
    })
    .unwrap();
    let state = AppState {
        config: Arc::new(config.clone()),
        db,
        finance: Finance::new(&config.finance).unwrap(),
        write_access: WriteAccess::load(&token_file, 32, wait).unwrap(),
        credential_store: None,
        started_at: now,
    };
    let mut rules = Rules::new();
    for condition in [
        Condition::PriceBreakout,
        Condition::RapidPriceMove,
        Condition::VolumeSpike,
        Condition::MarketAnomaly,
        Condition::BacktestCompleted,
    ] {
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
                cooldown_seconds: Some(600),
                reminder_seconds: None,
                min_occurrences: 1,
            },
        )
        .await
        .unwrap();
        rules.insert(condition, vec![id]);
    }

    let mut bars = market::Bars::default();
    let mut jobs = Jobs::default();
    bars.poll(&state, &rules, &watches.market, now).await;
    jobs.poll(&state, &rules, watches.backtests_created_after, now)
        .await;
    jobs.poll(&state, &rules, watches.backtests_created_after, now)
        .await;
    assert!(
        store::list_alerts(&state.db, 100, None, false)
            .await
            .unwrap()
            .is_empty()
    );

    round.store(1, Ordering::SeqCst);
    bars.poll(&state, &rules, &watches.market, now).await;
    bars.poll(&state, &rules, &watches.market, now).await;
    jobs.poll(&state, &rules, watches.backtests_created_after, now)
        .await;
    let mut repeated = market::Bars::default();
    repeated.poll(&state, &rules, &watches.market, now).await;
    repeated.poll(&state, &rules, &watches.market, now).await;
    let alerts = store::list_alerts(&state.db, 100, None, false)
        .await
        .unwrap();
    assert_eq!(alerts.len(), 5);
    assert!(
        alerts
            .iter()
            .all(|alert| alert.disposition == Disposition::Pending
                && alert.duplicate_count == 0
                && alert.deliveries.len() == 1
                && alert.deliveries[0].kind == DeliveryKind::Alert)
    );
    let encoded = serde_json::to_string(&alerts).unwrap();
    assert!(!encoded.contains("101.000000000000000002"));
    assert!(!encoded.contains("TEST.SYNTH"));

    round.store(2, Ordering::SeqCst);
    bars.poll(&state, &rules, &watches.market, now + TimeDelta::minutes(1))
        .await;
    let alerts = store::list_alerts(&state.db, 100, None, false)
        .await
        .unwrap();
    let recovery = alerts
        .iter()
        .find(|alert| {
            alert.phase == Phase::Recovered && alert.condition == Condition::PriceBreakout
        })
        .unwrap();
    assert_eq!(recovery.deliveries[0].kind, DeliveryKind::Recovery);

    let later = now + TimeDelta::minutes(1);
    // One live poll confirms the two retained jobs. A restarted poller reads both
    // pages and their active details again without creating duplicate alerts.
    let mut restarted = Jobs::default();
    for (poller, rounds) in [(&mut jobs, 1), (&mut restarted, 3)] {
        for _ in 0..rounds {
            poller
                .poll(&state, &rules, watches.backtests_created_after, later)
                .await;
        }
        let completions: Vec<_> = store::list_alerts(&state.db, 100, None, false)
            .await
            .unwrap()
            .into_iter()
            .filter(|alert| alert.condition == Condition::BacktestCompleted)
            .collect();
        assert_eq!(completions.len(), 3);
        assert_eq!(
            completions
                .iter()
                .filter(|alert| alert.observed_at == later)
                .count(),
            2
        );
        assert!(completions.iter().all(|alert| alert.duplicate_count == 0));
    }
    upstream.abort();
}

#[tokio::test]
async fn verification_resumes_after_eight_pages_retries_errors_and_restarts_on_revision() {
    use crate::config::business_alerts::{PremiumSource, PremiumWatch};
    use finance_client::models::{OptionFlowVerificationPage, VerifiedTrade};
    use std::sync::Mutex;

    let start = timestamp("2026-05-01T12:00:00Z").unwrap();
    let end = start + TimeDelta::minutes(1);
    let now = end + TimeDelta::minutes(5);
    let round = Arc::new(AtomicUsize::new(0));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new().route(
        "/api/v1/options/flow/verification",
        get({
            let round = round.clone();
            let seen = seen.clone();
            move |Query(params): Query<HashMap<String, String>>| {
                let round = round.load(Ordering::SeqCst);
                let offset: u32 = params.get("offset").map_or(0, |s| s.parse().unwrap());
                seen.lock().unwrap().push(offset);
                assert_eq!(params["limit"], "100");
                async move {
                    let count = match round {
                        0 => 800,
                        4 => 1,
                        _ => 801,
                    };
                    let mut page = OptionFlowVerificationPage {
                        con_id: 42,
                        start: start.to_rfc3339(),
                        end: end.to_rfc3339(),
                        verified_at: (end + TimeDelta::seconds(if round == 4 { 2 } else { 1 }))
                            .to_rfc3339(),
                        next_offset: (offset + 100 < count).then_some(u64::from(offset + 100)),
                        ..Default::default()
                    };
                    page.access.source = "ibkr".into();
                    page.access.product = "opra-history".into();
                    page.access.display_live = true;
                    page.access.derive_non_display = !(round == 2 && offset == 800);
                    page.access.license = "synthetic".into();
                    for occurrence in (offset + 1..=count).take(100) {
                        let mut trade = VerifiedTrade::default();
                        trade.trade.occurrence = occurrence;
                        trade.trade.row.occurred_at = start.to_rfc3339();
                        let amount = if occurrence == 801 || round == 4 {
                            "10"
                        } else {
                            "1"
                        };
                        trade.premium = Some(Some(amount.into()));
                        page.trades.push(trade);
                    }
                    Json(page)
                }
            }
        }),
    );
    let upstream = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let cluster = Cluster::create();
    let wait = Duration::from_secs(3);
    let db = Database::new(&cluster.url(), wait, wait).unwrap();
    db.migrate().await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let config = Settings::load(std::path::Path::new("config"), |key| {
        (key == "FINANCE_BASE_URL").then(|| url.clone())
    })
    .unwrap();
    let state = AppState {
        db,
        finance: Finance::new(&config.finance).unwrap(),
        config: Arc::new(config),
        write_access: WriteAccess::load(&dir.path().join("absent"), 1, wait).unwrap(),
        credential_store: None,
        started_at: now,
    };
    let id = Uuid::new_v4();
    let condition = Condition::OptionPremiumSpike;
    store::put_rule(
        &state.db,
        id,
        0,
        RuleConfig {
            condition,
            severity: Severity::Important,
            enabled: true,
            email_enabled: false,
            cooldown_seconds: None,
            reminder_seconds: None,
            min_occurrences: 1,
        },
    )
    .await
    .unwrap();
    let rules = Rules::from([(condition, vec![id])]);
    let watches = [PremiumWatch {
        con_id: 42,
        minimum: "10".into(),
        source: PremiumSource::Verification { start, end },
    }];
    let mut premiums = options::Premiums::default();
    let first_eight = &[0, 100, 200, 300, 400, 500, 600, 700][..];
    for (tick, offsets, expected) in [
        (0, first_eight, 0), // exactly 800, no continuation
        (1, first_eight, 0), // 801, requires another tick
        (2, &[800], 0),      // access denied at the continuation
        (3, &[800], 1),      // retry and emit the final trade
        (3, first_eight, 1),
        (4, &[800, 0], 2), // replacement report contains a single trade
        (4, &[0], 2),      // replay has no effect
    ] {
        round.store(tick, Ordering::SeqCst);
        premiums.poll(&state, &rules, &watches, now).await;
        assert_eq!(*seen.lock().unwrap(), offsets, "tick {tick}");
        seen.lock().unwrap().clear();
        let alerts = store::list_alerts(&state.db, 10, None, false)
            .await
            .unwrap();
        assert_eq!(alerts.len(), expected);
        assert!(alerts.iter().all(|alert| alert.duplicate_count == 0));
    }
    upstream.abort();
}
