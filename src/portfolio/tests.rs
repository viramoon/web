use crate::{
    AppState, auth::WriteAccess, config::Settings, database::Database, finance::Finance, router,
};
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{HeaderValue, Request, StatusCode, header, request::Builder},
    response::Response,
};
use serde_json::{Value, json};
use std::{io::Write, path::Path, sync::Arc, time::Duration};
use tower::ServiceExt;
use uuid::Uuid;

use super::*;

const ORIGIN: &str = "https://portfolio.example.test";
const ADMIN_SESSION: &str = "/api/v1/admin/session";

fn test_app() -> (Router, HeaderValue, tempfile::TempDir) {
    let directory = tempfile::tempdir().unwrap();
    let token = Uuid::new_v4();
    let mut token_file = tempfile::NamedTempFile::new_in(directory.path()).unwrap();
    write!(token_file, "WEB_ADMIN_TOKEN={token}").unwrap();
    let mut config = Settings::load(Path::new("config"), |_| None).unwrap();
    config.finance.base_url = "http://127.0.0.1:1".into();
    let timeout = Duration::from_secs(1);
    let state = AppState {
        db: Database::new(
            &format!(
                "postgresql://localhost/web_portfolio_test?host={}",
                directory.path().display()
            ),
            timeout,
            timeout,
        )
        .unwrap(),
        finance: Finance::new(&config.finance).unwrap(),
        config: Arc::new(config),
        write_access: WriteAccess::load(token_file.path(), 10, timeout)
            .unwrap()
            .with_sessions(Some(ORIGIN), Duration::from_secs(120))
            .unwrap(),
        started_at: Utc::now(),
        credential_store: None,
    };
    let mut authorization = HeaderValue::from_str(&format!("Bearer {token}")).unwrap();
    authorization.set_sensitive(true);
    (router(state), authorization, directory)
}

async fn send(app: &Router, request: Builder, body: Body) -> Response {
    app.clone()
        .oneshot(request.body(body).unwrap())
        .await
        .unwrap()
}

fn assert_no_store(response: &Response) {
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
}

async fn response_json(response: Response) -> Value {
    let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[test]
fn serializes_exact_amounts_as_decimal_text() {
    let amount = "-90071992547409.00000000000001";
    let value = PortfolioDecimal(Decimal::from_str_exact(amount).unwrap());
    assert_eq!(serde_json::to_value(value).unwrap(), amount);
}

#[tokio::test]
async fn portfolio_is_private_no_store_and_read_only_without_an_account_source() {
    let (app, admin, _fixture) = test_app();
    let capability = "/api/v1/me/capabilities";
    for (authorization, expected) in [(None, false), (Some(admin.clone()), true)] {
        let mut request = Request::get(capability);
        if let Some(value) = authorization {
            request = request.header(header::AUTHORIZATION, value);
        }
        let response = send(&app, request, Body::empty()).await;
        assert_eq!(response.status(), StatusCode::OK);
        let capability = response_json(response).await;
        let products = capability["products"].as_array().unwrap();
        assert_eq!(products.contains(&json!("portfolio")), expected);
    }
    for request in [Request::get(PATH), Request::head(PATH)] {
        let response = send(&app, request, Body::empty()).await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_no_store(&response);
    }
    let response = send(
        &app,
        Request::get(PATH).header(header::AUTHORIZATION, admin.clone()),
        Body::empty(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_no_store(&response);
    assert_eq!(
        response_json(response).await,
        json!({"state": "disconnected", "reason": "account_source_unconfigured"})
    );
    let response = send(
        &app,
        Request::post(PATH).header(header::AUTHORIZATION, admin.clone()),
        Body::empty(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);

    let session = send(
        &app,
        Request::post(ADMIN_SESSION)
            .header(header::AUTHORIZATION, admin)
            .header(header::ORIGIN, ORIGIN),
        Body::empty(),
    )
    .await;
    assert_eq!(session.status(), StatusCode::CREATED);
    let cookie = session.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    for (origin, status) in [
        (ORIGIN, StatusCode::OK),
        ("https://cross-origin.example.test", StatusCode::FORBIDDEN),
    ] {
        let response = send(
            &app,
            Request::get(PATH)
                .header(header::COOKIE, cookie)
                .header(header::ORIGIN, origin),
            Body::empty(),
        )
        .await;
        assert_eq!(response.status(), status);
        assert_no_store(&response);
    }
}

#[test]
fn foreign_contract_does_not_cancel_covered_base_currency_risk() {
    let holding = || {
        serde_json::from_value::<AccountHolding>(json!({
            "symbol":"CONTRACT","currency":"EUR","asset":"option","sector":"other",
            "bucket":"net","quantity":"-1","expected":"-1","multiplier":"100",
            "mark":"1.01","value":"-101","vega":"-1"
        }))
        .unwrap()
    };
    assert!(position(holding(), "EUR").greeks.is_some());
    let foreign = position(holding(), "USD");
    assert!(foreign.greeks.is_none());
    assert!(foreign.market_value.is_none());
    assert!(foreign.mark_price.is_some());
}
