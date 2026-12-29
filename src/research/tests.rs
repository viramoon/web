use super::*;
use crate::{auth::WriteAccess, config::Settings, database::Database, finance::Finance, router};
use axum::{
    body::{Body, to_bytes},
    extract::{Path as RoutePath, Request},
    http::{HeaderMap, HeaderValue, Method, Uri, header, request::Builder},
};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs, future,
    io::Write,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tower::ServiceExt;
use uuid::Uuid;

mod backtest_review;
mod factor_evidence;
mod factor_pages;
mod library;
mod paper;
mod studies;
mod v4_and_lineage;

const JOBS: &str = "/api/v1/backtests";
const KEY_LOOKUP: &str = "/api/v1/backtests/by-key";
const ORIGIN: &str = "https://web.example.test";
const SYNTHETIC_ID: &str = "synthetic.momentum";
const VERSION_URL: &str = "/api/v1/strategies/synthetic.momentum/versions/1.0.0";
const FACTOR_REPORT_URL: &str = "/api/v1/factors/synthetic.factor/evaluations/fit";
const START: &str = "2026-01-02T00:00:00Z";
const END: &str = "2026-01-06T00:00:00Z";
const PRECISE: &str = "0.1234567890123456789012345678900000";
// Fixed synthetic A1+B2 bundle derived from the finance F2 entry-exit fixture.
// Both catalog references resolve through the compiler's synthetic example catalog.
const SOURCE: &str = r#"
apiVersion: fertile.finance/strategy/v1
kind: StrategyBundle
metadata:
  id: synthetic.momentum
  version: "1.0.0"
  title: Synthetic momentum
spec:
  engine: nautilus_cash_equity
  mode: backtest
  universe: {ref: "example.us-cash-equities@1.0.0", membership: point_in_time}
  data: {bars: "example.reviewed-us-daily@1.0.0", timeframe: 1d, price_basis: raw_split_free_reviewed, currency: USD}
  clock:
    calendar: XNYS
    decide_on: session_close
    earliest_fill: next_session_close
    warmup_sessions: 30
    missing_input: block_new_risk
  factors:
    mom20:
      use: "factor.close_return@1.0.0"
      params: {lookback_sessions: 20}
  modules:
    A1:
      kind: entry
      use: "entry.above_when_flat@1.0.0"
      params: {factor: mom20, threshold: "0.020000000000000001"}
    B2:
      kind: exit
      use: "exit.holding_sessions@1.0.0"
      params: {sessions: 10, start_at: first_fill}
    F1:
      kind: filter
      use: "filter.complete_session_bar@1.0.0"
      params: {require_positive_volume: true}
    S1:
      kind: sizing
      use: "sizing.equal_weight_capped@1.0.0"
      params: {max_weight_per_asset: "0.25"}
    R1:
      kind: risk
      use: "risk.long_only_cash@1.0.0"
      params: {max_gross_weight: "1.00", allow_borrow: false}
  recipes:
    A1_B2: {type: entry_exit, entry: A1, exit: B2, filters: [F1], sizing: S1, risk: [R1]}
  portfolio:
    initial_cash: {currency: USD, amount: "100000.00"}
    sleeves: [{recipe: A1_B2, budget_weight: "1.00", priority: 10}]
    allocation: fixed_budgets
    residual: cash
    netting: by_instrument
    max_gross_weight: "1.00"
    max_weight_per_asset: "0.25"
  policy:
    on_entry_exit_collision: exit_first
    same_session_reentry: false
    on_missing_execution_price: defer_and_report
    tie_break: stable_instrument_id
  execution:
    model: "execution.next_close_cash_equity@1.0.0"
    lot_size_policy: instrument_master
    commission_bps: "2.00"
    slippage_bps: "5.00"
"#;

struct Gateway {
    app: Router,
    bearer: HeaderValue,
    _directory: tempfile::TempDir,
    finance_task: Option<tokio::task::JoinHandle<()>>,
}

impl Drop for Gateway {
    fn drop(&mut self) {
        if let Some(task) = &self.finance_task {
            task.abort();
        }
    }
}

impl Gateway {
    async fn new(stub: Router) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move { axum::serve(listener, stub).await.unwrap() });
        let mut gateway = Self::with_finance_url(format!("http://{addr}"));
        gateway.finance_task = Some(task);
        gateway
    }

    fn with_finance_url(finance_url: String) -> Self {
        Self::with_library(finance_url, None)
    }

    fn with_library(finance_url: String, library: Option<&Path>) -> Self {
        let directory = tempfile::tempdir_in("/tmp").unwrap();
        let mut token_file = tempfile::NamedTempFile::new_in(directory.path()).unwrap();
        let token = Uuid::new_v4();
        writeln!(token_file, "WEB_ADMIN_TOKEN={token}").unwrap();
        let mut config = Settings::load(Path::new("config"), |_| None).unwrap();
        config.ops.research_library_file = library.map(Path::to_path_buf);
        config.paths.static_root = directory.path().into();
        fs::write(
            directory.path().join("index.html"),
            "<main>synthetic web</main>",
        )
        .unwrap();
        config.database.url = format!(
            "postgresql://localhost/web_research_test?host={}",
            directory.path().display()
        );
        config.finance.base_url = finance_url;
        config.finance.request_timeout_ms = 300;
        let timeout = Duration::from_secs(1);
        let state = AppState {
            db: Database::new(&config.database.url, timeout, timeout).unwrap(),
            finance: Finance::new(&config.finance).unwrap(),
            write_access: WriteAccess::load(token_file.path(), 64, timeout)
                .unwrap()
                .with_sessions(Some(ORIGIN), Duration::from_secs(120))
                .unwrap(),
            config: Arc::new(config),
            credential_store: None,
            started_at: chrono::Utc::now(),
        };
        let mut bearer = HeaderValue::from_str(&format!("Bearer {token}")).unwrap();
        bearer.set_sensitive(true);
        Self {
            app: router(state),
            bearer,
            _directory: directory,
            finance_task: None,
        }
    }

    fn admin(&self, builder: Builder) -> Builder {
        builder.header(header::AUTHORIZATION, self.bearer.clone())
    }

    async fn send(&self, builder: Builder, body: impl Into<Body>) -> Response {
        self.app
            .clone()
            .oneshot(builder.body(body.into()).unwrap())
            .await
            .unwrap()
    }

    async fn json(&self, builder: Builder, body: Value, status: StatusCode) -> Value {
        let response = self
            .send(
                builder.header(header::CONTENT_TYPE, "application/json"),
                body.to_string(),
            )
            .await;
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        let actual = response.status();
        let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
        assert_eq!(actual, status, "{}", String::from_utf8_lossy(&bytes));
        serde_json::from_slice(&bytes).unwrap()
    }

    async fn get(&self, path: &str) -> Value {
        self.json(self.admin(Request::get(path)), Value::Null, StatusCode::OK)
            .await
    }
}

fn document_body(content: &str) -> Value {
    json!({"format":"yaml", "content":content})
}

fn registered() -> Value {
    preview()["strategy"].clone()
}

fn selection() -> Value {
    json!({"kind":"registered", "id":SYNTHETIC_ID, "version":"1.0.0"})
}

fn inline(content: &str) -> Value {
    json!({"kind":"inline", "format":"yaml", "content":content})
}

fn submission(source: Value) -> Value {
    json!({"strategy":"StrategyBundle", "start":START, "end":END, "source":source})
}

fn assert_finance_headers(headers: &HeaderMap) {
    for name in [
        header::AUTHORIZATION.as_str(),
        header::COOKIE.as_str(),
        "origin",
        "x-csrf-token",
    ] {
        assert!(!headers.contains_key(name), "{name} reached finance");
    }
}

fn preview() -> Value {
    preview_document(SOURCE)
}

fn preview_document(source: &str) -> Value {
    let bundle: Value = serde_yaml::from_str(source).unwrap();
    let content_sha256 = format!("{:x}", Sha256::digest(serde_json::to_vec(&bundle).unwrap()));
    let source_sha256 = format!("{:x}", Sha256::digest(source.as_bytes()));
    json!({
        "strategy": {
            "id": bundle["metadata"]["id"],
            "version": bundle["metadata"]["version"],
            "content_sha256": content_sha256
        },
        "plan": {
            "plan_version":"1.0", "content_sha256":content_sha256, "source_sha256":source_sha256,
            "bundle": bundle,
            "inputs": {
                "bars": {"id":"example.bars@1.0.0", "asset":"cash_equity",
                    "available_at":"session_close", "calendar":"XNYS", "currency":"USD",
                    "timeframe":"1d", "price_basis":"raw_split_free_reviewed"},
                "universe": {"id":"example.universe@1.0.0", "asset":"cash_equity",
                    "available_at":"session_open", "calendar":"XNYS", "currency":"USD", "point_in_time":true}
            },
            "factors":[], "modules":[], "execution":"execution.next_close_cash_equity@1.0.0",
            "sleeves": bundle["spec"]["portfolio"]["sleeves"],
            "conflict_rules": {"decision_snapshot":"frozen", "phase_order":[],
                "on_entry_exit_collision":"exit_first", "same_session_reentry":false,
                "on_missing_execution_price":"defer_and_report", "missing_input":"block_new_risk",
                "target_constraints_order":[], "position_change_order":[], "priority":"ascending",
                "equal_priority":"pro_rata", "whole_lot_remainder_order":[],
                "duplicate_intents":"reject", "sleeve_accounting":"per_recipe"}
        }
    })
}

fn uploaded_preview(body: Value) -> Value {
    let source = body["content"].as_str().unwrap();
    assert_eq!(body, document_body(source));
    preview_document(source)
}

#[tokio::test]
async fn upload_and_registered_version_return_the_same_plan() {
    let plans = Arc::new(Mutex::new(HashMap::new()));
    let registered_plans = Arc::clone(&plans);
    let stub = Router::new()
        .route(
            VALIDATE,
            post(|headers: HeaderMap, Json(body): Json<Value>| async move {
                assert_finance_headers(&headers);
                Json(uploaded_preview(body))
            }),
        )
        .route(
            STRATEGIES,
            post(move |headers: HeaderMap, Json(body): Json<Value>| {
                let plans = Arc::clone(&registered_plans);
                async move {
                    assert_finance_headers(&headers);
                    let preview = uploaded_preview(body);
                    let registered = preview["strategy"].clone();
                    let id = registered["id"].as_str().unwrap().to_owned();
                    let version = registered["version"].as_str().unwrap().to_owned();
                    plans.lock().unwrap().insert((id, version), preview);
                    Json(registered)
                }
            })
            .get(|uri: Uri| async move {
                assert_eq!(
                    uri.query(),
                    Some("id=synthetic.momentum&after=synthetic.momentum%400.9.0&limit=1")
                );
                Json(json!({"items":[registered()], "next_cursor":"synthetic.momentum@1.0.0"}))
            }),
        )
        .route(
            VERSION,
            get(move |RoutePath(key): RoutePath<(String, String)>| {
                let plans = Arc::clone(&plans);
                async move {
                    if let Some(plan) = plans.lock().unwrap().get(&key).cloned() {
                        Json(plan).into_response()
                    } else {
                        api_error(
                            StatusCode::NOT_FOUND,
                            "strategy_version_not_found",
                            "No registered strategy version",
                        )
                    }
                }
            }),
        );
    let web = Gateway::new(stub).await;
    let upload = web
        .json(
            web.admin(Request::post(VALIDATE)),
            document_body(SOURCE),
            StatusCode::OK,
        )
        .await;
    web.json(
        web.admin(Request::get(VERSION_URL)),
        Value::Null,
        StatusCode::NOT_FOUND,
    )
    .await;
    for _ in 0..2 {
        let binding = web
            .json(
                web.admin(Request::post(STRATEGIES)),
                document_body(SOURCE),
                StatusCode::OK,
            )
            .await;
        assert_eq!(binding, upload["strategy"]);
    }
    let other_source = SOURCE
        .replacen(r#"version: "1.0.0""#, r#"version: "2.0.0""#, 1)
        .replace("0.020000000000000001", "0.030000000000000001");
    let other_preview = preview_document(&other_source);
    let other_binding = web
        .json(
            web.admin(Request::post(STRATEGIES)),
            document_body(&other_source),
            StatusCode::OK,
        )
        .await;
    assert_eq!(other_binding, other_preview["strategy"]);
    assert_ne!(
        other_binding["content_sha256"],
        upload["strategy"]["content_sha256"]
    );
    let listed = web
        .get("/api/v1/strategies?id=synthetic.momentum&after=synthetic.momentum%400.9.0&limit=1")
        .await;
    assert_eq!(listed["items"], json!([upload["strategy"]]));
    assert_eq!(listed["next_cursor"], "synthetic.momentum@1.0.0");
    let item = &listed["items"][0];
    let selected_url = format!(
        "{STRATEGIES}/{}/versions/{}",
        item["id"].as_str().unwrap(),
        item["version"].as_str().unwrap()
    );
    assert_eq!(selected_url, VERSION_URL);
    let selected = web.get(&selected_url).await;
    assert_eq!(upload, selected);
    assert_eq!(selected, preview());
    let other_url = "/api/v1/strategies/synthetic.momentum/versions/2.0.0";
    assert_eq!(web.get(other_url).await, other_preview);
    for url in [
        "/api/v1/strategies/synthetic.momentum/versions/9.0.0",
        "/api/v1/strategies/synthetic.unknown/versions/1.0.0",
    ] {
        let error = web
            .json(
                web.admin(Request::get(url)),
                Value::Null,
                StatusCode::NOT_FOUND,
            )
            .await;
        assert_eq!(error["error"]["code"], "strategy_version_not_found");
    }
}

#[tokio::test]
async fn strategy_diagnostic_and_document_limit_cover_every_upload_path() {
    let diagnostic = json!({"error":{"code":"UNKNOWN_FIELD", "message":"Unknown field",
        "path":"/spec/<key>", "location":{"line":3,"column":5}}});
    let upstream = diagnostic.clone();
    let compiler = Router::new()
        .route(
            VALIDATE,
            post({
                let upstream = upstream.clone();
                move |Json(doc): Json<Value>| {
                    let upstream = upstream.clone();
                    async move {
                        assert!(doc["content"].as_str().unwrap().len() <= MAX_DOCUMENT_BYTES);
                        (StatusCode::UNPROCESSABLE_ENTITY, Json(upstream))
                    }
                }
            }),
        )
        .route(
            STRATEGIES,
            post({
                let upstream = upstream.clone();
                move |Json(doc): Json<Value>| {
                    let upstream = upstream.clone();
                    async move {
                        assert_eq!(doc, document_body("invalid"));
                        (StatusCode::UNPROCESSABLE_ENTITY, Json(upstream))
                    }
                }
            }),
        )
        .route(
            JOBS,
            post(move |Json(doc): Json<Value>| {
                let upstream = upstream.clone();
                async move {
                    assert_eq!(doc, submission(inline("invalid")));
                    (StatusCode::UNPROCESSABLE_ENTITY, Json(upstream))
                }
            }),
        );
    let web = Gateway::new(compiler).await;
    for path in [VALIDATE, STRATEGIES, JOBS] {
        let request = || {
            web.admin(Request::post(path))
                .header("Idempotency-Key", "synthetic-check")
        };
        let body = |content: &str| {
            if path == JOBS {
                submission(inline(content))
            } else {
                document_body(content)
            }
        };
        assert_eq!(
            web.json(request(), body("invalid"), StatusCode::UNPROCESSABLE_ENTITY)
                .await,
            diagnostic
        );

        // U+754C is three UTF-8 bytes. Character count alone would miss this limit.
        let oversized = "界".repeat(MAX_DOCUMENT_BYTES / 3 + 1);
        let rejected = web
            .json(request(), body(&oversized), StatusCode::PAYLOAD_TOO_LARGE)
            .await;
        assert_eq!(rejected["error"]["code"], "body_too_large");
        assert!(!rejected.to_string().contains('界'));
    }
    let boundary = "x".repeat(MAX_DOCUMENT_BYTES);
    let at_limit = web
        .json(
            web.admin(Request::post(VALIDATE)),
            document_body(&boundary),
            StatusCode::UNPROCESSABLE_ENTITY,
        )
        .await;
    assert_eq!(at_limit, diagnostic);

    let too_big_envelope = " ".repeat(1 << 20);
    let response = web
        .send(
            web.admin(Request::post(VALIDATE))
                .header(header::CONTENT_TYPE, "application/json"),
            format!("{too_big_envelope}{{}}"),
        )
        .await;
    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");

    let mixed = submission(
        json!({"kind":"registered", "id":SYNTHETIC_ID, "version":"1.0.0", "content":"unexpected"}),
    );
    let rejected = web
        .json(
            web.admin(Request::post(JOBS))
                .header("Idempotency-Key", "synthetic-check"),
            mixed,
            StatusCode::UNPROCESSABLE_ENTITY,
        )
        .await;
    assert_eq!(rejected["error"]["code"], "invalid_request");
}

#[tokio::test]
async fn research_requires_administrator_and_session_csrf_before_proxying() {
    let stub = Router::new().route(
        VALIDATE,
        post(|headers: HeaderMap, Json(body): Json<Value>| async move {
            assert_finance_headers(&headers);
            assert_eq!(body, document_body(SOURCE));
            Json(preview())
        }),
    );
    let web = Gateway::new(stub).await;
    for path in [
        STUDIES,
        STRATEGIES,
        VERSION_URL,
        PAPER,
        paper::LOOKUP,
        FACTORS,
        "/api/v1/factors/synthetic.factor/evaluations",
        "/api/v1/factors/synthetic.factor/evaluations/fit?version=1.0.0",
    ] {
        for method in [Method::GET, Method::HEAD] {
            let response = web
                .send(Request::builder().method(method).uri(path), Body::empty())
                .await;
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{path}");
            assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        }
    }
    for path in [STRATEGIES, VALIDATE, PAPER, PAPER_VALIDATE] {
        web.json(Request::post(path), Value::Null, StatusCode::UNAUTHORIZED)
            .await;
    }
    let login = web
        .send(
            web.admin(Request::post("/api/v1/admin/session"))
                .header(header::ORIGIN, ORIGIN),
            Body::empty(),
        )
        .await;
    assert_eq!(login.status(), StatusCode::CREATED);
    let cookie = login.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let csrf =
        serde_json::from_slice::<Value>(&to_bytes(login.into_body(), 4096).await.unwrap()).unwrap();
    let csrf = csrf["csrf_token"].as_str().unwrap();
    for path in [PAPER, PAPER_VALIDATE] {
        let without_token = Request::post(path)
            .header(header::COOKIE, &cookie)
            .header(header::ORIGIN, ORIGIN);
        let rejected = web
            .json(without_token, document_body(SOURCE), StatusCode::FORBIDDEN)
            .await;
        assert_eq!(rejected["error"]["code"], "csrf_rejected");
    }
    for path in [PAPER, paper::LOOKUP, STUDIES] {
        web.json(
            Request::get(path)
                .header(header::COOKIE, &cookie)
                .header(header::ORIGIN, "https://cross.example.test"),
            Value::Null,
            StatusCode::FORBIDDEN,
        )
        .await;
    }
    let write = || {
        Request::post(VALIDATE)
            .header(header::COOKIE, &cookie)
            .header(header::ORIGIN, ORIGIN)
    };
    let denied = web.json(write(), Value::Null, StatusCode::FORBIDDEN).await;
    assert_eq!(denied["error"]["code"], "csrf_rejected");
    let validated = web
        .json(
            write().header("x-csrf-token", csrf),
            document_body(SOURCE),
            StatusCode::OK,
        )
        .await;
    assert_eq!(validated, preview());
    let features = web.get("/api/v1/me/capabilities").await;
    assert!(
        features["products"]
            .as_array()
            .unwrap()
            .contains(&json!("strategy_research"))
    );
    web.json(
        Request::get(FACTORS)
            .header(header::COOKIE, &cookie)
            .header(header::ORIGIN, "https://cross.example.test"),
        Value::Null,
        StatusCode::FORBIDDEN,
    )
    .await;
}

type Queue = Arc<Mutex<HashMap<String, (i64, Value)>>>;

async fn submit_stub(
    State(queue): State<Queue>,
    headers: HeaderMap,
    Json(mut job): Json<Value>,
) -> Response {
    assert_finance_headers(&headers);
    let key = headers["idempotency-key"].to_str().unwrap();
    if job["source"]["kind"] == "inline" {
        assert_eq!(job["source"], inline(SOURCE));
        job["source"] = selection();
    }
    let id = {
        let mut queue = queue.lock().unwrap();
        if let Some((id, existing)) = queue.get(key) {
            return if *existing == job {
                (StatusCode::ACCEPTED, Json(json!({"id":id}))).into_response()
            } else {
                api_error(
                    StatusCode::CONFLICT,
                    "idempotency_conflict",
                    "Key already bound",
                )
            };
        }
        let id = queue.values().map(|(id, _)| *id).max().unwrap_or(10) + 1;
        queue.insert(key.into(), (id, job));
        id
    };
    if key == "delayed" {
        future::pending::<()>().await;
    }
    (StatusCode::ACCEPTED, Json(json!({"id":id}))).into_response()
}

fn job(id: i64, request: Value) -> Value {
    json!({"id":id, "status":"queued", "request":request, "attempt":0,
        "created_at":START, "summary":null, "error":null})
}

#[tokio::test]
async fn w17_option_failures_leave_backtests_and_strategies_reachable() {
    const CHAIN: &str = "/api/v1/options/chain";
    const MARKET: &str = "/api/v1/market/status";
    let option_calls = Arc::new(AtomicUsize::new(0));
    let job_calls = Arc::new(AtomicUsize::new(0));
    let strategy_calls = Arc::new(AtomicUsize::new(0));
    let stub = Router::new()
        .route(
            CHAIN,
            get({
                let calls = Arc::clone(&option_calls);
                move |Query(query): Query<HashMap<String, u32>>| {
                    let calls = Arc::clone(&calls);
                    async move {
                        assert_eq!(query["underlying_con_id"], 42);
                        calls.fetch_add(1, Ordering::Relaxed);
                        StatusCode::SERVICE_UNAVAILABLE
                    }
                }
            }),
        )
        .route(
            MARKET,
            get(|| async { Json(json!({"state":"ready", "instruments":[]})) }),
        )
        .route(
            "/api/v1/backtests/{id}",
            get({
                let calls = Arc::clone(&job_calls);
                move |RoutePath(id): RoutePath<i64>| {
                    let calls = Arc::clone(&calls);
                    async move {
                        assert_eq!(id, 42);
                        calls.fetch_add(1, Ordering::Relaxed);
                        Json(job(
                            id,
                            json!({
                                "strategy": "DemoStrategy", "instrument": "SYN-A.XTEST",
                                "start": START, "end": END, "params": {},
                            }),
                        ))
                    }
                }
            }),
        )
        .route(
            VERSION_URL,
            get({
                let calls = Arc::clone(&strategy_calls);
                move || {
                    let calls = Arc::clone(&calls);
                    async move {
                        calls.fetch_add(1, Ordering::Relaxed);
                        Json(preview())
                    }
                }
            }),
        );
    let web = Gateway::new(stub).await;
    let market = || web.send(Request::get(MARKET), Body::empty());
    assert_eq!(market().await.status(), StatusCode::OK);

    let chain = || {
        web.json(
            web.admin(Request::get(format!("{CHAIN}?underlying_con_id=42"))),
            Value::Null,
            StatusCode::SERVICE_UNAVAILABLE,
        )
    };
    // Cloudbox defaults allow two retries per read and open after three failed reads.
    for expected_attempts in [3, 6, 9] {
        assert_eq!(chain().await["error"]["code"], "finance_unavailable");
        assert_eq!(option_calls.load(Ordering::Relaxed), expected_attempts);
    }
    assert_eq!(market().await.status(), StatusCode::SERVICE_UNAVAILABLE);

    assert_eq!(web.get("/api/v1/backtests/42").await["id"], 42);
    assert_eq!(web.get(VERSION_URL).await, preview());
    assert_eq!(job_calls.load(Ordering::Relaxed), 1);
    assert_eq!(strategy_calls.load(Ordering::Relaxed), 1);

    assert_eq!(chain().await["error"]["code"], "finance_unavailable");
    assert_eq!(option_calls.load(Ordering::Relaxed), 9);
}

async fn lookup_stub(State(queue): State<Queue>, headers: HeaderMap) -> Response {
    assert_finance_headers(&headers);
    let queue = queue.lock().unwrap();
    let key = headers["idempotency-key"].to_str().unwrap();
    queue.get(key).map_or_else(
        || api_error(StatusCode::NOT_FOUND, "job_not_found", "No such job"),
        |(id, _)| Json(json!({"id":id})).into_response(),
    )
}

#[tokio::test]
async fn backtest_proxy_reuses_keys_recovers_timeout_and_keeps_legacy_deep_link() {
    let legacy = job(
        7,
        json!({"strategy":"DemoStrategy", "instrument":"6EH4.XCME", "start":START, "end":END, "params":{}}),
    );
    let mut bundle_request = submission(selection());
    bundle_request["content_sha256"] = registered()["content_sha256"].clone();
    let configured = job(11, bundle_request.clone());
    let private_tail = job(12, bundle_request);
    let queue = Queue::default();
    let stub = Router::new()
        .route(
            JOBS,
            post(submit_stub).get({
                let legacy = legacy.clone();
                let configured = configured.clone();
                move |Query(params): Query<HashMap<String, String>>| {
                    let (legacy, configured, private_tail) =
                        (legacy.clone(), configured.clone(), private_tail.clone());
                    async move {
                        let cursor = params
                            .get("cursor")
                            .map(|value| value.parse::<i64>().unwrap());
                        let visibility = params.get("visibility").map(String::as_str);
                        let page = match (visibility, cursor) {
                            (Some("legacy"), None) => json!({"items":[legacy],"next_cursor":null}),
                            (Some("legacy"), Some(11)) => json!({"items":[],"next_cursor":null}),
                            (None, None) => json!({"items":[legacy,configured],"next_cursor":11}),
                            (None, Some(11)) => json!({"items":[private_tail],"next_cursor":null}),
                            _ => panic!("unexpected list query: {params:?}"),
                        };
                        Json(page)
                    }
                }
            }),
        )
        .route(
            "/api/v1/backtests/7",
            get({
                let legacy = legacy.clone();
                move || {
                    let legacy = legacy.clone();
                    async move { Json(legacy) }
                }
            }),
        )
        .route(
            "/api/v1/backtests/11",
            get({
                let configured = configured.clone();
                move || {
                    let configured = configured.clone();
                    async move { Json(configured) }
                }
            }),
        )
        .route(KEY_LOOKUP, get(lookup_stub))
        .with_state(Arc::clone(&queue));
    let web = Gateway::new(stub).await;
    let submit = |key| {
        web.admin(Request::post(JOBS))
            .header("Idempotency-Key", key)
    };
    let (uploaded, selected) = tokio::join!(
        web.json(
            submit("same"),
            submission(inline(SOURCE)),
            StatusCode::ACCEPTED
        ),
        web.json(
            submit("same"),
            submission(selection()),
            StatusCode::ACCEPTED
        )
    );
    assert_eq!(uploaded, json!({"id":11}));
    assert_eq!(selected, uploaded);
    let mut changed = submission(selection());
    changed["end"] = json!("2026-01-07T00:00:00Z");
    let conflict = web
        .json(submit("same"), changed, StatusCode::CONFLICT)
        .await;
    assert_eq!(conflict["error"]["code"], "idempotency_conflict");

    let deadline = web
        .json(
            submit("delayed"),
            submission(selection()),
            StatusCode::GATEWAY_TIMEOUT,
        )
        .await;
    assert_eq!(deadline["error"]["code"], "finance_timeout");
    assert!(
        deadline["error"]["message"]
            .as_str()
            .unwrap()
            .contains("Idempotency-Key")
    );
    let lookup = |key| {
        web.admin(Request::get(KEY_LOOKUP))
            .header("Idempotency-Key", key)
    };
    let recovered = web
        .json(lookup("delayed"), Value::Null, StatusCode::OK)
        .await;
    assert_eq!(recovered, json!({"id":12}));
    web.json(lookup("missing"), Value::Null, StatusCode::NOT_FOUND)
        .await;
    assert_eq!(queue.lock().unwrap().len(), 2);

    for path in ["/backtests?job=7", "/strategies/synthetic.momentum"] {
        let page = web.send(Request::get(path), Body::empty()).await;
        assert_eq!(page.status(), StatusCode::OK, "{path}");
        assert_eq!(
            to_bytes(page.into_body(), 256).await.unwrap(),
            "<main>synthetic web</main>"
        );
    }
    let old_job = web
        .json(
            Request::get("/api/v1/backtests/7"),
            Value::Null,
            StatusCode::OK,
        )
        .await;
    assert_eq!(old_job, legacy);
    web.json(
        Request::get("/api/v1/backtests/11"),
        Value::Null,
        StatusCode::NOT_FOUND,
    )
    .await;
    assert_eq!(web.get("/api/v1/backtests/11").await, configured);
    let public = web
        .json(Request::get(JOBS), Value::Null, StatusCode::OK)
        .await;
    assert_eq!(public, json!({"items":[legacy], "next_cursor":null}));
    let private_only = web
        .json(
            Request::get("/api/v1/backtests?cursor=11"),
            Value::Null,
            StatusCode::OK,
        )
        .await;
    assert_eq!(private_only, json!({"items":[], "next_cursor":null}));
    assert_eq!(
        web.get(JOBS).await,
        json!({"items":[legacy,configured], "next_cursor":11})
    );
}

#[tokio::test]
async fn f14_gateway_selects_visibility_and_reads_one_page_per_request() {
    // Public IDs 7 and 309 enclose 301 consecutive private IDs.
    let requests = Arc::new(Mutex::new(Vec::new()));
    let stub = Router::new().route(JOBS, get({
        let requests = Arc::clone(&requests);
        move |headers: HeaderMap, Query(params): Query<HashMap<String, String>>| {
            let requests = Arc::clone(&requests);
            async move {
                assert_finance_headers(&headers);
                assert_eq!(params["limit"], "1");
                let cursor = params.get("cursor").map(|value| value.parse::<i64>().unwrap()).unwrap_or(0);
                let public = match params.get("visibility").map(String::as_str) {
                    Some("legacy") => true,
                    None => false,
                    value => panic!("unexpected visibility: {value:?}"),
                };
                requests.lock().unwrap().push((cursor, public));
                let mut ids = (7..=309).filter(|id| *id > cursor && (!public || matches!(id, 7 | 309)));
                let items: Vec<_> = ids.next().map(|id| {
                    let request = if matches!(id, 7 | 309) {
                        json!({"strategy":"DemoStrategy","instrument":"TEST","params":{},"start":START,"end":END})
                    } else {
                        let mut request = submission(selection());
                        request["content_sha256"] = registered()["content_sha256"].clone();
                        request
                    };
                    job(id, request)
                }).into_iter().collect();
                let next = ids.next().map(|_| items[0]["id"].as_i64().unwrap());
                Json(json!({"items":items,"next_cursor":next}))
            }
        }
    }));
    let web = Gateway::new(stub).await;
    let first_path = format!("{JOBS}?limit=1");
    let first = web
        .json(Request::get(&first_path), Value::Null, StatusCode::OK)
        .await;
    assert_eq!(first["items"][0]["id"], 7);
    assert_eq!(first["next_cursor"].as_i64(), Some(7));
    let next_path = format!("{first_path}&cursor={}", first["next_cursor"]);
    let next = web
        .json(Request::get(&next_path), Value::Null, StatusCode::OK)
        .await;
    assert_eq!(next["items"][0]["id"], 309);
    assert_eq!(next["items"].as_array().unwrap().len(), 1);
    assert!(next["next_cursor"].is_null());
    let unauthorized =
        Request::get(&next_path).header(header::AUTHORIZATION, "Bearer invalid-fixture");
    assert_eq!(
        web.json(unauthorized, Value::Null, StatusCode::OK).await,
        next
    );
    let admin = web.get(&next_path).await;
    assert_eq!(admin["items"][0]["id"], 8);
    assert_eq!(admin["next_cursor"].as_i64(), Some(8));
    assert_eq!(
        *requests.lock().unwrap(),
        [(0, true), (7, true), (7, true), (7, false)]
    );
}

#[tokio::test]
async fn full_width_job_ids_survive_submit_timeout_key_recovery_detail_and_both_lists() {
    for (id, private) in [
        (1_i64 << 52, false),
        ((1_i64 << 53) + 1, false),
        (i64::MAX, true),
    ] {
        let legacy = json!({
            "strategy":"DemoStrategy", "instrument":"6EH4.XCME", "params":{},
            "start":"2024-01-01T23:01:00Z", "end":"2024-01-01T23:09:00Z"
        });
        let input = if private {
            submission(selection())
        } else {
            legacy.clone()
        };
        let mut view = input.clone();
        if private {
            view["content_sha256"] = registered()["content_sha256"].clone();
        }
        let expected = job(id, view);
        let queue = Queue::default();
        queue
            .lock()
            .unwrap()
            .insert("predecessor".into(), (id - 1, legacy));
        let stub = Router::new()
            .route(
                JOBS,
                post(submit_stub).get({
                    let expected = expected.clone();
                    move |Query(params): Query<HashMap<String, String>>| {
                        let expected = expected.clone();
                        async move {
                            assert_eq!(params["limit"], "1");
                            let cursor = params["cursor"].parse::<i64>().unwrap();
                            assert!(cursor == id - 1 || cursor == id);
                            let visible = match params.get("visibility").map(String::as_str) {
                                Some("legacy") => !private,
                                None => true,
                                other => panic!("unexpected filter: {other:?}"),
                            };
                            let items: Vec<_> = (cursor < id && visible)
                                .then_some(expected)
                                .into_iter()
                                .collect();
                            Json(json!({"items":items, "next_cursor":null}))
                        }
                    }
                }),
            )
            .route(
                "/api/v1/backtests/{id}",
                get({
                    let expected = expected.clone();
                    move |RoutePath(actual): RoutePath<i64>| {
                        let expected = expected.clone();
                        async move {
                            if actual == id {
                                Json(expected).into_response()
                            } else {
                                api_error(StatusCode::NOT_FOUND, "job_not_found", "No such job")
                            }
                        }
                    }
                }),
            )
            .route(KEY_LOOKUP, get(lookup_stub))
            .with_state(Arc::clone(&queue));
        let web = Gateway::new(stub).await;
        let submit = || {
            web.admin(Request::post(JOBS))
                .header("Idempotency-Key", "delayed")
        };
        let lookup = || {
            web.admin(Request::get(KEY_LOOKUP))
                .header("Idempotency-Key", "delayed")
        };
        web.json(lookup(), Value::Null, StatusCode::NOT_FOUND).await;
        web.json(submit(), input.clone(), StatusCode::GATEWAY_TIMEOUT)
            .await;
        assert_eq!(
            web.json(lookup(), Value::Null, StatusCode::OK).await,
            json!({"id":id})
        );
        assert_eq!(
            web.json(submit(), input, StatusCode::ACCEPTED).await,
            json!({"id":id})
        );
        assert_eq!(queue.lock().unwrap().len(), 2);
        let detail = format!("{JOBS}/{id}");
        assert_eq!(web.get(&detail).await, expected);
        if private {
            let hidden = web
                .json(Request::get(&detail), Value::Null, StatusCode::NOT_FOUND)
                .await;
            let absent = web
                .json(
                    Request::get(format!("{JOBS}/1")),
                    Value::Null,
                    StatusCode::NOT_FOUND,
                )
                .await;
            assert_eq!(hidden, absent);
        } else {
            assert_eq!(
                web.json(Request::get(&detail), Value::Null, StatusCode::OK)
                    .await,
                expected
            );
        }
        for cursor in [id - 1, id] {
            let path = format!("{JOBS}?limit=1&cursor={cursor}");
            let items: Vec<_> = (cursor < id).then_some(&expected).into_iter().collect();
            assert_eq!(
                web.get(&path).await,
                json!({"items":items, "next_cursor":null})
            );
            let public = if private { Vec::new() } else { items };
            assert_eq!(
                web.json(Request::get(&path), Value::Null, StatusCode::OK)
                    .await,
                json!({"items":public, "next_cursor":null})
            );
        }
    }
}

fn access() -> Value {
    json!({"license":"fixture.synthetic", "record_local":true, "derive_non_display":true, "redistribute":false})
}

fn research_only() -> Value {
    json!({"factor_id":"synthetic.historical-momentum", "version":"1.0.0", "state":"research_only",
        "access":access(), "tradable":false, "selectable_for_backtest":false,
        "details":{"kind":"historical_research", "source_commit":"a".repeat(40),
            "summary_ref":"strategies/synthetic/results/summary.json",
            "decision":{"verdict":"synthetic failed gate", "passed":false, "cost_bps":"25.0000",
                "rule":"positive spread", "comparisons":{"longest_sample":{
                     "main_sharpe":PRECISE, "static_sharpe":"1.00000", "difference":"-0.8",
                     "outperformance":false, "flip":null}}}}})
}

fn factor_report() -> Value {
    let distribution = json!({"count":1, "mean":PRECISE, "sample_std":null, "ratio":null});
    let portfolio = json!({"periods":1, "gross_observations":1, "net_observations":1,
        "turnover_observations":1, "cumulative_gross_return":"0.5", "cumulative_net_return":PRECISE,
        "total_turnover":"1.0", "total_fee_fraction":"0.0025"});
    json!({"factor_id":"synthetic.factor", "version":"1.0.0", "data_version":"synthetic-data-v1",
        "evaluation_id":"fit", "access":access(), "peer_factors":[], "cost_bps":PRECISE, "quantile_count":2,
        "windows":[{"window":{"name":"fit", "phase":"train", "start":"2026-01-02", "end":"2026-01-06"},
            "factor_coverage":"1.0", "scored_coverage":"0.5", "ic":{"1":distribution}, "redundancy":{},
            "quantiles":[portfolio,portfolio], "benchmark":portfolio,
            "gross_information":distribution, "net_information":distribution}]})
}

#[tokio::test]
async fn factor_catalog_and_reports_keep_permissions_cursors_and_exact_decimal_text() {
    let stub = Router::new()
        .route(FACTORS, get(|uri: Uri| async move {
            assert_eq!(uri.query(), Some("factor_id=synthetic.historical-momentum&version=1.0.0&limit=1"));
            Json(json!({"schema_version":1,"as_of":END,"items":[research_only()],"next_cursor":null}))
        }))
        .route(EVALUATIONS, get(|uri: Uri| async move {
            assert_eq!(uri.query(), Some("version=1.0.0&after=1.0.0%40earlier&limit=1"));
            Json(json!({"schema_version":1,"as_of":END,"items":[factor_report()],"next_cursor":"1.0.0@fit"}))
        }))
        .route(EVALUATION, get(|uri: Uri| async move {
            assert_eq!(uri.query(), Some("version=1.0.0"));
            Json(json!({"schema_version":1,"as_of":END,"item":factor_report()}))
        }));
    let web = Gateway::new(stub).await;
    let catalog = web
        .get("/api/v1/factors?factor_id=synthetic.historical-momentum&version=1.0.0&limit=1")
        .await;
    assert_eq!(catalog["items"][0], research_only());
    let evaluations = web.get("/api/v1/factors/synthetic.factor/evaluations?version=1.0.0&after=1.0.0%40earlier&limit=1").await;
    assert_eq!(evaluations["next_cursor"], "1.0.0@fit");
    assert_eq!(evaluations["items"][0], factor_report());
    let report = web.get(&format!("{FACTOR_REPORT_URL}?version=1.0.0")).await;
    assert_eq!(report["item"], factor_report());
    assert_eq!(report["item"]["windows"][0]["ic"]["1"]["mean"], PRECISE);
    web.json(
        web.admin(Request::get(FACTOR_REPORT_URL)),
        Value::Null,
        StatusCode::BAD_REQUEST,
    )
    .await;
    web.json(
        web.admin(Request::get("/api/v1/factors/%2e%2e/evaluations")),
        Value::Null,
        StatusCode::BAD_REQUEST,
    )
    .await;
}

#[test]
fn research_openapi_has_private_routes_and_no_dangling_schema_references() {
    let spec = crate::openapi();
    for path in [PAPER, PAPER_VERSION] {
        assert!(spec["paths"][path]["get"]["responses"]["409"].is_object());
    }
    for path in [
        STRATEGIES,
        VALIDATE,
        VERSION,
        PAPER,
        PAPER_VALIDATE,
        PAPER_VERSION,
        FACTORS,
        EVALUATIONS,
        EVALUATION,
    ] {
        for operation in spec["paths"][path].as_object().unwrap().values() {
            assert_eq!(
                operation["security"],
                json!([{"adminBearer":[]},{"adminSession":[]}])
            );
            assert!(operation["responses"].get("500").is_none());
        }
    }
    assert_eq!(
        spec["paths"][JOBS]["post"]["requestBody"]["content"]["application/json"]["schema"]["$ref"],
        "#/components/schemas/SubmitRequest"
    );
    for (path, method) in [(VALIDATE, "post"), (VERSION, "get")] {
        assert_eq!(
            spec["paths"][path][method]["responses"]["200"]["content"]["application/json"]["schema"]
                ["$ref"],
            "#/components/schemas/StrategyBundlePreview"
        );
    }
    let schemas = &spec["components"]["schemas"];
    assert_eq!(
        schemas["StrategyBundlePreview"]["properties"]["plan"]["$ref"],
        "#/components/schemas/CompiledPlan"
    );
    assert_eq!(
        schemas["LocalEvidence"]["properties"]["strategy"]["oneOf"][1]["$ref"],
        "#/components/schemas/StrategyPreview"
    );
    assert_eq!(
        schemas["StrategyPreview"]["properties"]["execution_model"]["$ref"],
        "#/components/schemas/ExecutionModel"
    );
    let paths = spec["paths"].as_object().unwrap();
    // Issue #180 deliberately exposes these upstream routes; they must stay admin-only.
    for (path, method) in [
        ("/api/v1/decisions/signals", "get"),
        ("/api/v1/backtests/{id}/cancel", "post"),
        ("/api/v1/backtests/worker-status", "get"),
    ] {
        let operations = paths[path].as_object().unwrap();
        assert_eq!(operations.len(), 1, "{path}");
        let operation = &operations[method];
        assert_eq!(
            operation["security"],
            json!([{"adminBearer":[]},{"adminSession":[]}]),
            "{path}"
        );
        assert!(operation["responses"].get("500").is_none(), "{path}");
    }
    fn check_refs(node: &Value, spec: &Value) {
        match node {
            Value::Object(entries) => {
                for (key, value) in entries {
                    if key == "$ref"
                        && let Some(reference) = value.as_str().and_then(|v| v.strip_prefix('#'))
                    {
                        assert!(
                            spec.pointer(reference).is_some_and(Value::is_object),
                            "{reference}"
                        );
                    }
                    check_refs(value, spec);
                }
            }
            Value::Array(items) => items.iter().for_each(|item| check_refs(item, spec)),
            _ => {}
        }
    }
    check_refs(&spec, &spec);
}

#[tokio::test]
async fn research_route_limits_auth_and_old_deep_links_work_without_transport() {
    let web = Gateway::with_finance_url("http://127.0.0.1:1".into());
    let oversized = "界".repeat(MAX_DOCUMENT_BYTES / 3 + 1);
    for path in [VALIDATE, STRATEGIES, JOBS] {
        let body = if path == JOBS {
            submission(inline(&oversized))
        } else {
            document_body(&oversized)
        };
        let request = || Request::post(path).header("Idempotency-Key", "synthetic-check");
        web.json(request(), body.clone(), StatusCode::UNAUTHORIZED)
            .await;
        let response = web
            .json(web.admin(request()), body, StatusCode::PAYLOAD_TOO_LARGE)
            .await;
        assert_eq!(response["error"]["code"], "body_too_large");
    }
    for path in [STRATEGIES, VERSION_URL, FACTORS, FACTOR_REPORT_URL] {
        for method in [Method::GET, Method::HEAD] {
            let response = web
                .send(Request::builder().method(method).uri(path), Body::empty())
                .await;
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
            assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        }
    }
    for path in ["/backtests?job=7", "/strategies/synthetic.momentum"] {
        let page = web.send(Request::get(path), Body::empty()).await;
        assert_eq!(page.status(), StatusCode::OK);
        assert_eq!(
            to_bytes(page.into_body(), 256).await.unwrap(),
            "<main>synthetic web</main>"
        );
    }
    for path in [
        "/assets/missing.js",
        "/strategies/synthetic..momentum",
        "/strategies/a/b.js",
    ] {
        assert_eq!(
            web.send(Request::get(path), Body::empty()).await.status(),
            StatusCode::NOT_FOUND
        );
    }
}

#[test]
fn generated_research_models_round_trip_precise_plans_and_evaluations() {
    let plan: models::StrategyPreview = serde_json::from_value(preview()).unwrap();
    assert_eq!(serde_json::to_value(plan).unwrap(), preview());
    let definition: models::FactorReadItem = serde_json::from_value(research_only()).unwrap();
    assert_eq!(serde_json::to_value(definition).unwrap(), research_only());
    let evaluation: models::FactorEvaluationItem = serde_json::from_value(factor_report()).unwrap();
    assert_eq!(serde_json::to_value(evaluation).unwrap(), factor_report());
}

#[tokio::test]
async fn anonymous_backtest_rejects_unverifiable_cursor_before_finance() {
    let web = Gateway::with_finance_url("http://127.0.0.1:1".into());
    for (raw, status) in [
        ("-1", StatusCode::UNPROCESSABLE_ENTITY),
        ("-4503599627370496", StatusCode::UNPROCESSABLE_ENTITY),
        ("-2251799813685249", StatusCode::UNPROCESSABLE_ENTITY),
        ("9223372036854775808", StatusCode::UNPROCESSABLE_ENTITY),
        ("-9223372036854775809", StatusCode::UNPROCESSABLE_ENTITY),
    ] {
        let rejected = web
            .json(
                Request::get(format!("{JOBS}?limit=1&cursor={raw}")),
                Value::Null,
                status,
            )
            .await;
        assert_eq!(rejected["error"]["code"], "invalid_request");
        assert!(!rejected.to_string().contains(raw));
    }
    for invalid_query in [
        "visibility=legacy",
        "visibility=all",
        "limit=0",
        "limit=101",
        "cursor=1&cursor=2",
    ] {
        let rejected = web
            .json(
                Request::get(format!("{JOBS}?{invalid_query}")),
                Value::Null,
                StatusCode::UNPROCESSABLE_ENTITY,
            )
            .await;
        assert_eq!(rejected["error"]["code"], "invalid_request");
    }
    let admin = web.admin(Request::get(format!("{JOBS}?cursor=-4503599627370496")));
    let rejected = web
        .json(admin, Value::Null, StatusCode::UNPROCESSABLE_ENTITY)
        .await;
    assert_eq!(rejected["error"]["code"], "invalid_request");
}
