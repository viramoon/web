use super::*;
use crate::{auth::WriteAccess, config::Settings, database::Database, finance::Finance};
use axum::{
    body::{Body, to_bytes},
    http::{HeaderValue, Request, header},
};
use serde_json::json;
use std::{
    fs::OpenOptions, io::Write, os::unix::fs::OpenOptionsExt, path::Path, sync::Arc, time::Duration,
};
use tokio::net::UnixListener;
use tower::ServiceExt;

fn summary(id: &str) -> Value {
    json!({"id":id,"view_id":if id=="first" { "a".repeat(32) } else { "b".repeat(32) },"source":"statement","mode":"paper","account_type":"margin","currency":"USDT",
           "state":"ready","as_of_ms":1700000000000_i64,"equity":"23.00000000000000000000000000001234","cash":"3.1",
           "positions":[{"symbol":"DEMO","currency":"USDT","asset":"perpetual","sector":"other","bucket":"short",
                         "quantity":"-1","expected":"-1","multiplier":"1","value":"-20"}],
           "exposures":[{"axis":"asset","name":"crypto","value":"-20"}],
           "issues":[],"differences":[],"history":[{"day":"2023-11-14","at_ms":1700000000000_i64,"equity":"23","gap":false}],
           "statistics":[],"fills":1,"flows":0,"secret":"DO_NOT_FORWARD"})
}

async fn summaries(Query(q): Query<Selection>) -> Response {
    let accounts = match q.account.as_deref() {
        None => vec![summary("first"), summary("second")],
        Some("paper-new") => {
            let mut s = summary("paper-new");
            s["source"] = json!("ibkr");
            s["account_type"] = json!("unknown");
            vec![s]
        }
        Some("broken") => {
            let mut s = summary("broken");
            s["cash"] = json!("NaN");
            vec![s]
        }
        Some("stale") => {
            let mut s = summary("stale");
            s["state"] = json!("stale");
            vec![s]
        }
        Some("changed") => vec![summary("other")],
        Some("absent") => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({"error":{"code":"private","message":"DO_NOT_FORWARD"}})),
            )
                .into_response();
        }
        Some(id) => vec![summary(id)],
    };
    Json(json!({"accounts":accounts,"generated_ms":1700000000000_i64,"state":"available"}))
        .into_response()
}
async fn events(Query(q): Query<Activity>) -> Json<Value> {
    assert_eq!(q.limit, Some(10));
    assert_eq!(q.group_id.as_deref(), Some("legs"));
    assert_eq!(q.strategy.as_deref(), Some("short test"));
    Json(
        json!({"account":q.account,"view_id":"a".repeat(32),"as_of_ms":1700000000000_i64,"state":"ready","items":[{
            "currency":"USDT","kind":q.kind,"action":"short","event_id":"a".repeat(32),"at_ms":1699999999999_i64,
            "net":"-1.5","strategy":q.strategy,"group_id":q.group_id,"symbol":q.symbol,"raw":"DO_NOT_FORWARD"
        }]}),
    )
}

fn fixture(
    enabled: bool,
) -> (
    Router,
    HeaderValue,
    tempfile::TempDir,
    tokio::task::JoinHandle<()>,
) {
    let directory = tempfile::tempdir_in("/tmp").unwrap();
    let socket = directory.path().join("finance.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let upstream = Router::new()
        .route(OVERVIEW, get(summaries))
        .route(ACTIVITY, get(events));
    let task = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
    let config = Settings::load(Path::new("config"), |key| match key {
        "FINANCE_BASE_URL" => Some("http://127.0.0.1:1".into()),
        "FERTILE_ENABLE_ACCOUNTS" if enabled => Some("1".into()),
        _ => None,
    })
    .unwrap();
    let file = directory.path().join("admin");
    let token = uuid::Uuid::new_v4();
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&file)
        .unwrap()
        .write_all(format!("WEB_ADMIN_TOKEN={token}").as_bytes())
        .unwrap();
    let mut auth = HeaderValue::from_str(&format!("Bearer {token}")).unwrap();
    auth.set_sensitive(true);
    let timeout = Duration::from_secs(1);
    let app = crate::router(AppState {
        finance: Finance::new_for_unix_socket(&config.finance, &socket).unwrap(),
        config: Arc::new(config),
        db: Database::new(
            &format!(
                "postgresql://web@localhost/private?host={}",
                directory.path().display()
            ),
            timeout,
            timeout,
        )
        .unwrap(),
        write_access: WriteAccess::load(&file, 50, timeout)
            .unwrap()
            .with_sessions(Some("https://local.example.test"), Duration::from_secs(120))
            .unwrap(),
        started_at: Utc::now(),
        credential_store: None,
    });
    (app, auth, directory, task)
}

async fn request(
    app: &Router,
    method: &str,
    path: &str,
    auth: Option<&HeaderValue>,
    status: StatusCode,
) -> Value {
    let mut builder = Request::builder().method(method).uri(path);
    if let Some(v) = auth {
        builder = builder.header(header::AUTHORIZATION, v)
    }
    let response = app
        .clone()
        .oneshot(builder.body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), status, "{method} {path}");
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let bytes = to_bytes(response.into_body(), 65536).await.unwrap();
    assert!(!String::from_utf8_lossy(&bytes).contains("DO_NOT_FORWARD"));
    if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    }
}

#[tokio::test]
async fn ibkr_with_unverified_margin_status_remains_readable() {
    let (app, auth, _dir, server) = fixture(true);
    for (path, pointer) in [
        (OVERVIEW, "/accounts/0/account_type"),
        (crate::portfolio::PATH, "/snapshot/account_type"),
    ] {
        let reply = request(
            &app,
            "GET",
            &format!("{path}?account=paper-new"),
            Some(&auth),
            StatusCode::OK,
        )
        .await;
        assert_eq!(reply.pointer(pointer), Some(&json!("unknown")));
    }
    assert!(!safe("account_type", &json!("not_an_account_type")));
    server.abort();
}

#[tokio::test]
async fn private_reads_are_off_by_default_and_forbid_writes() {
    let (app, auth, _dir, server) = fixture(false);
    for path in [OVERVIEW, ACTIVITY] {
        for method in ["GET", "HEAD"] {
            request(&app, method, path, None, StatusCode::UNAUTHORIZED).await;
        }
        for method in ["PUT", "DELETE", "POST", "PATCH"] {
            request(
                &app,
                method,
                path,
                Some(&auth),
                StatusCode::METHOD_NOT_ALLOWED,
            )
            .await;
        }
    }
    let data = request(&app, "GET", OVERVIEW, Some(&auth), StatusCode::OK).await;
    assert_eq!(data["state"], "disconnected");
    request(
        &app,
        "GET",
        &format!("{ACTIVITY}?account=test&kind=trade"),
        Some(&auth),
        StatusCode::NOT_FOUND,
    )
    .await;
    server.abort();
}

#[tokio::test]
async fn generated_reads_are_precise_filtered_and_authorized() {
    let (app, auth, _dir, server) = fixture(true);
    let data = request(&app, "GET", OVERVIEW, Some(&auth), StatusCode::OK).await;
    assert_eq!(data["accounts"].as_array().unwrap().len(), 2);
    assert_eq!(data["accounts"][0]["equity"], summary("first")["equity"]);
    let page=request(&app,"GET",&format!("{ACTIVITY}?account=first&kind=trade&limit=10&strategy=short%20test&group_id=legs&symbol=DEMO"),
                     Some(&auth),StatusCode::OK).await;
    assert_eq!(page["items"][0]["net"], "-1.5");
    assert_eq!(page["view_id"], "a".repeat(32));
    assert_eq!(data["accounts"][0]["view_id"], page["view_id"]);
    assert!(!safe("view_id", &json!("DO_NOT_FORWARD")));
    let portfolio = crate::portfolio::PATH;
    let multi = request(&app, "GET", portfolio, Some(&auth), StatusCode::OK).await;
    assert_eq!(multi["reason"], "account_selection_required");
    let one = request(
        &app,
        "GET",
        &format!("{portfolio}?account=second"),
        Some(&auth),
        StatusCode::OK,
    )
    .await;
    assert_eq!(one["snapshot"]["equity"], summary("second")["equity"]);
    assert_eq!(
        one["snapshot"]["positions"][0]["instrument_id"],
        "DEMO [short]"
    );
    assert_eq!(
        one["snapshot"]["exposure"]["asset_classes"][0]["market_value"],
        "-20"
    );
    let old = request(
        &app,
        "GET",
        &format!("{portfolio}?account=stale"),
        Some(&auth),
        StatusCode::OK,
    )
    .await;
    assert_eq!(old["reason"], "account_unavailable");
    for id in ["changed", "broken"] {
        request(
            &app,
            "GET",
            &format!("{OVERVIEW}?account={id}"),
            Some(&auth),
            StatusCode::BAD_GATEWAY,
        )
        .await;
    }
    request(
        &app,
        "GET",
        &format!("{OVERVIEW}?account=absent"),
        Some(&auth),
        StatusCode::NOT_FOUND,
    )
    .await;
    for bad in [
        "kind=invalid",
        "kind=trade&limit=101",
        "kind=order&cursor=x",
        "kind=order&raw=1",
    ] {
        request(
            &app,
            "GET",
            &format!("{ACTIVITY}?account=first&{bad}"),
            Some(&auth),
            StatusCode::BAD_REQUEST,
        )
        .await;
    }
    server.abort();
}

#[test]
fn local_only_and_pinned_contract() {
    for host in [
        "https://finance.example.test",
        "http://localhost",
        "http://127.0.0.1@nonlocal.test",
    ] {
        assert!(
            Settings::load(Path::new("config"), |key| match key {
                "FINANCE_BASE_URL" => Some(host.into()),
                "FERTILE_ENABLE_ACCOUNTS" => Some("1".into()),
                _ => None,
            })
            .is_err()
        );
    }
    let spec = crate::openapi();
    for path in [OVERVIEW, ACTIVITY] {
        assert_eq!(spec["paths"][path].as_object().unwrap().len(), 1);
        assert_eq!(
            spec["paths"][path]["get"]["security"],
            json!([{"adminBearer":[]},{"adminSession":[]}])
        );
    }
    assert_eq!(spec["components"]["schemas"]["MoneyText"]["type"], "string");
}

#[test]
fn venue_token_units_are_allowed_only_in_fee_or_movement_fields() {
    for token in ["A", "1INCH", "kPEPE"] {
        assert!(safe("", &json!({"fee_currency":token})));
        assert!(safe("", &json!({"kind":"flow","currency":token})));
        assert!(!safe("", &json!({"kind":"trade","currency":token})));
    }
    for unsafe_value in [
        "",
        "person@local",
        "du123456",
        "A/B",
        "a".repeat(17).as_str(),
    ] {
        assert!(!safe("", &json!({"fee_currency":unsafe_value})));
    }
}

#[test]
fn utc_valuations_preserve_intraday_history_and_require_verified_flow() {
    let initial: AccountDay =
        serde_json::from_value(summary("first")["history"][0].clone()).unwrap();
    let mut later = initial.clone();
    later.at_ms += 1;
    later.external = Some(Some("0.1000".into()));
    later.net_cash_flow = Some(Some("0.1".into()));
    later.twr_return_pct = Some(Some("-0.43478260869565217391304347826087".into()));
    assert!(valid_history(&[initial.clone(), later.clone()]));
    assert!(!valid_history(&[later.clone(), initial.clone()]));
    assert!(!valid_history(&[initial.clone(), initial.clone()]));
    for (key, value) in [
        ("day", json!("2023-11-15")),
        ("equity", Value::Null),
        ("external", Value::Null),
        ("external", json!("0.10000000000000000000000000000001")),
    ] {
        let mut changed = json!(later);
        changed[key] = value;
        assert!(!valid_history(&[
            initial.clone(),
            serde_json::from_value(changed).unwrap()
        ]));
    }
    let points = (0..=1500)
        .map(|i| AccountDay {
            at_ms: initial.at_ms + i,
            ..initial.clone()
        })
        .collect::<Vec<_>>();
    assert!(valid_history(&points[..1500]));
    assert!(!valid_history(&points));
}
