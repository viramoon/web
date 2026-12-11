use super::*;

const START: &str = "2025-12-31T23:58:00Z";
const END: &str = "2025-12-31T23:59:00Z";
const INDICATORS: &str = r#"[{"use":"indicator.sma@1.0.0","params":{"period":1}}]"#;

fn query() -> String {
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    query.extend_pairs([
        ("instrument_id", INSTRUMENT),
        ("source", SOURCE),
        ("product", PRODUCT),
        ("timeframe", "1m"),
        ("adjustment", "raw"),
        ("start", START),
        ("end", AS_OF),
        ("include_provisional", "true"),
        ("limit", "1"),
        ("indicators", INDICATORS),
    ]);
    query.finish()
}

fn policy(display: bool) -> Exchange {
    Exchange::ok(
        format!("{WATERMARKS}?source={SOURCE}&product={PRODUCT}"),
        json!({
            "as_of": AS_OF, "access": access(display),
            "watermarks": {"source_latest": null, "local_durable": POSITION,
                "projected": "7", "remote_verified": null}
        }),
    )
}

fn projection() -> Value {
    json!({
        "as_of": AS_OF,
        "series": {
            "instrument_id": INSTRUMENT, "source": SOURCE, "product": PRODUCT,
            "timeframe": "1m", "adjustment": "raw"
        },
        "provenance": {
            "license": LICENSE, "delay_tier": "realtime", "calendar_id": "24X7",
            "market_timezone": "UTC", "display": "authorized_display"
        },
        "coverage": {
            "closed_bars": 1, "first_closed_open_ts": START, "last_closed_end_ts": END,
            "history_complete": true, "returned_closed_bars": 1, "returned_provisional": false
        },
        "indicators": serde_json::from_str::<Value>(INDICATORS).unwrap(),
        "next_start": END,
        "rows": [{
            "bar": {
                "open_ts": START, "end_ts": END, "first_available_ts": END,
                "trading_day": "2025-12-31",
                "open": PRICE, "high": PRICE, "low": PRICE, "close": PRICE, "volume": SIZE
            },
            "provisional": false,
            "indicator_values": [{"status": "ready", "values": {"value": PRICE}}]
        }]
    })
}

#[tokio::test]
async fn chart_proxies_projection_and_exact_indicator_values() {
    let query = query();
    let expected = projection();
    let fixture = Fixture::start(vec![
        policy(true),
        Exchange::ok(format!("{UPSTREAM_CHART}?{query}"), expected.clone()),
    ])
    .await;
    let actual = fixture
        .get_json(&format!("{CHART}?{query}"), StatusCode::OK)
        .await;
    assert_eq!(actual, expected);
    fixture.upstream_expectations_met();
}

#[tokio::test]
async fn chart_catalog_proxies_versioned_indicator_metadata() {
    let expected = json!({
        "definitions": [{
            "id": "indicator.sma@1.0.0",
            "label": "SMA",
            "description": "Simple moving average",
            "parameters": [{"name": "period", "rule": {"type": "period", "min": 1, "max": 2520}}],
            "defaults": {"period": 20},
            "pane": "price",
            "inputs": ["close"],
            "outputs": ["value"],
            "unit": "quote_currency_per_base_unit",
            "warmup": "period - 1",
            "seed": null,
            "ddof": null,
            "reset": null,
            "missing_bar": "Skip absent bars",
            "price_basis": "Use one price basis",
            "rounding": "Round once",
            "decimal_places": 12
        }]
    });
    let fixture = Fixture::start(vec![Exchange::ok(
        UPSTREAM_CHART_INDICATORS.to_owned(),
        expected.clone(),
    )])
    .await;
    let actual = fixture.get_json(CHART_INDICATORS, StatusCode::OK).await;
    assert_eq!(actual, expected);
    fixture.upstream_expectations_met();
}

#[tokio::test]
async fn chart_requires_display_and_matching_projection_scope() {
    let query = query();
    let client = format!("{CHART}?{query}");
    let denied = Fixture::start(vec![policy(false)]).await;
    let body = denied.get_json(&client, StatusCode::FORBIDDEN).await;
    assert_eq!(body["error"]["code"], "market_display_denied");
    denied.upstream_expectations_met();

    for (field, mismatched) in [
        ("/series/timeframe", "5m"),
        ("/provenance/license", "different-license"),
    ] {
        let mut projected = projection();
        *projected.pointer_mut(field).unwrap() = json!(mismatched);
        let fixture = Fixture::start(vec![
            policy(true),
            Exchange::ok(format!("{UPSTREAM_CHART}?{query}"), projected),
        ])
        .await;
        let body = fixture.get_json(&client, StatusCode::BAD_GATEWAY).await;
        assert_eq!(body["error"]["code"], "finance_invalid_response");
        fixture.upstream_expectations_met();
    }
}

#[tokio::test]
async fn chart_keeps_upstream_missing_projection_and_indicator_history_statuses() {
    let query = query();
    for (status, code, web_code) in [
        (
            StatusCode::NOT_FOUND,
            "bars_not_found",
            "market_data_not_found",
        ),
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            "indicator_history_unavailable",
            "finance_request_rejected",
        ),
    ] {
        let fixture = Fixture::start(vec![
            policy(true),
            Exchange {
                request: format!("{UPSTREAM_CHART}?{query}"),
                status,
                value: json!({"error": {"code": code, "message": "synthetic"}}),
            },
        ])
        .await;
        let body = fixture.get_json(&format!("{CHART}?{query}"), status).await;
        assert_eq!(body["error"]["code"], web_code);
        fixture.upstream_expectations_met();
    }
}

#[test]
fn chart_openapi_reuses_exact_finance_response_schema() {
    let spec = crate::openapi();
    let operation = &spec["paths"][CHART]["get"];
    assert_eq!(operation["operationId"], "marketChart");
    assert_eq!(
        operation["responses"]["200"]["content"]["application/json"]["schema"]["$ref"],
        "#/components/schemas/ChartBars"
    );
    assert_eq!(
        operation["security"],
        json!([{"adminBearer": []}, {"adminSession": []}])
    );
    let finance: Value =
        serde_json::from_str(include_str!("../../../openapi/finance.openapi.json")).unwrap();
    for name in ["ChartBars", "BarProvenance", "ChartValue", "ProjectedBar"] {
        assert_eq!(
            spec["components"]["schemas"][name],
            finance["components"]["schemas"][name]
        );
    }

    let catalog = &spec["paths"][CHART_INDICATORS]["get"];
    assert_eq!(catalog["operationId"], "marketChartIndicators");
    assert_eq!(
        catalog["responses"]["200"]["content"]["application/json"]["schema"]["$ref"],
        "#/components/schemas/IndicatorCatalog"
    );
    assert_eq!(catalog["security"], operation["security"]);
    for name in [
        "IndicatorCatalog",
        "IndicatorDefault",
        "IndicatorDefinition",
        "IndicatorPane",
        "IndicatorParameter",
        "ParameterRule",
    ] {
        assert!(finance["components"]["schemas"][name].is_object());
        assert_eq!(
            spec["components"]["schemas"][name],
            finance["components"]["schemas"][name]
        );
    }
}
