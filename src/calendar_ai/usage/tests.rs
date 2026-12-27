use super::*;
use crate::test_postgres::Cluster;
use serde_json::json;

fn settings(cached_rate: Option<i64>) -> CalendarProviderSettings {
    let card = json!({"model":"synthetic","valid_until":"2099-01-01T00:00:00Z",
        "max_input_tokens":4096,"input_per_million_microusd":1_000_000,
        "cached_input_per_million_microusd":cached_rate,
        "output_per_million_microusd":2_000_000,"search_microusd":10000});
    CalendarProviderSettings::load(&|k| match k {
        "WEB_OPENAI_CALENDAR_MODEL" => Some("synthetic".into()),
        "WEB_OPENAI_CALENDAR_KEY_FILE" => Some("/unread".into()),
        "WEB_OPENAI_RATE_CARD" => Some(card.to_string()),
        _ => None,
    })
}

fn response() -> Value {
    json!({"usage":{"input_tokens":10,"output_tokens":3,"input_tokens_details":{"cached_tokens":5}},
        "output":[{"type":"web_search_call"},{"type":"message"},{"type":"web_search_call"}]})
}

#[test]
fn computes_cost_from_receipt_including_cached_tokens_and_tool_calls() {
    let config = settings(Some(100_000));
    assert_eq!(receipt(&config, &response()).unwrap().cost, 20012);
    assert_eq!(receipt(&settings(None), &response()).unwrap().cost, 20016);
    assert!(!settings(Some(-1)).enabled());
    assert!(!settings(Some(1_000_001)).enabled());
    let mut invalid = response();
    invalid["usage"]["input_tokens"] = json!(4);
    assert!(receipt(&config, &invalid).is_none());
    invalid["usage"]["input_tokens"] = json!(i64::MAX);
    assert!(receipt(&config, &invalid).is_none());
    assert!(receipt(&config, &json!({})).is_none());
}

#[tokio::test]
async fn concurrent_receipts_gaps_rejections_and_window_are_accounted_separately() {
    let pg = Cluster::create();
    let wait = Duration::from_secs(3);
    let db = Database::new(&pg.url(), wait, wait).unwrap();
    let config = settings(Some(100_000));
    assert_eq!(
        track(&db, &config, None, || async { panic!("no ledger") }).await,
        Err("ledger_unavailable")
    );
    db.migrate().await.unwrap();
    let mut conn = db.connection().await.unwrap();
    sqlx::query(
        "INSERT INTO app.openai_daily_usage (day, attempts)
        SELECT (now() AT TIME ZONE 'UTC')::date - n, 1 FROM unnest(ARRAY[30,31]) AS d(n)",
    )
    .execute(&mut *conn)
    .await
    .unwrap();
    let send = || async { Ok(response()) };
    assert_eq!(
        track(&db, &config, Some(Utc::now()), || async { panic!("late") }).await,
        Err("late")
    );
    assert_eq!(
        track(&db, &settings(Some(-1)), None, || async {
            panic!("invalid price")
        })
        .await,
        Err("unknown_cost")
    );
    let (a, b) = tokio::join!(
        track(&db, &config, None, send),
        track(&db, &config, None, send)
    );
    assert_eq!(a.unwrap(), response());
    assert_eq!(b.unwrap(), response());
    for reason in ["timeout", "rate_limited", "credit_balance_exhausted"] {
        assert_eq!(
            track(&db, &config, None, || async { Err(reason) }).await,
            Err(reason)
        );
    }
    track(&db, &config, None, || async { Ok(json!({})) })
        .await
        .unwrap();
    let rows: Vec<Value> =
        sqlx::query_scalar("SELECT to_jsonb(u) FROM app.openai_daily_usage u ORDER BY day")
            .fetch_all(&mut *conn)
            .await
            .unwrap();
    assert_eq!(rows.len(), 2);
    let day = rows[1]["day"].as_str().unwrap();
    assert_eq!(
        rows[1],
        json!({"day":day,"attempts":6,"measured":2,"exhausted":1,
        "input_tokens":20,"cached_input_tokens":10,"output_tokens":6,"search_calls":4,"estimated_microusd":40024})
    );
    // Advance the fixture through the reporting boundary without changing the clock.
    sqlx::query("UPDATE app.openai_daily_usage SET day=day-1 WHERE day=$1::text::date")
        .bind(day)
        .execute(&mut *conn)
        .await
        .unwrap();
    let report = daily_usage(&pg.url()).await.unwrap();
    assert_eq!(report.as_array().unwrap().len(), 30);
    assert_eq!(report[0]["unknown_attempts"], 1);
    assert!(report[0]["estimated_usd"].is_null());
    assert!(report[1]["attempts"].is_null());
    assert_eq!(report[29]["unknown_attempts"], 3);
    assert_eq!(report[29]["estimated_usd"], "0.040024");
    drop(conn);
    db.close().await;
}
