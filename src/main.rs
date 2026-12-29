use axum::Extension;
use chrono::Utc;
use serde_json::{Value, json};
use std::{
    io::{self, Write},
    path::{Path, PathBuf},
    process::ExitCode,
    sync::Arc,
    time::Duration,
};
use tokio::{
    net::TcpListener,
    signal::unix::{SignalKind, signal},
    sync::watch,
};
use web::{
    AppState, config::Settings, credentials::CredentialStore, database::Database, finance::Finance,
    managed_openapi as openapi, publish_quality, router_with_market_reconciliation, telemetry,
};

type Failure = (&'static str, Option<&'static str>);

enum Command<'a> {
    Serve,
    Migrate,
    OpenAiUsage,
    ListingCandidate(&'a Path),
    PublishQuality(&'a Path),
    MacroEvidence(&'a Path, &'a Path, Option<&'a Path>),
}

fn main() -> ExitCode {
    telemetry::init();
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err((stage, reason)) => {
            if let Some(reason) = reason {
                tracing::error!(stage, reason, "web command failed");
            } else {
                tracing::error!(stage, "web command failed");
            }
            ExitCode::FAILURE
        }
    }
}

fn share_generic_openapi_errors(spec: &mut Value) {
    let common = [
        ("Error", ""),
        ("E502", "Finance response error"),
        ("E503", "Finance unavailable"),
        ("E401", "Authentication required"),
        ("Read504", "Finance read timed out"),
        ("E403", "Product access denied"),
        ("E429", "Read rate limit exceeded"),
        ("E504", "Finance request timed out"),
        ("Denied","Access denied"),
        ("DocumentLimit", "Request or strategy document too large"),
        ("WriteLimit", "Write rate limit exceeded"),
        ("Timeout","request_timeout"),
        ("RevisionTimeout","request_timeout. Read the integration revision before retrying"),
    ].map(|(name, description)| (name, json!({
        "description": description,
        "content": {"application/json": {"schema": {"$ref": "#/components/schemas/ErrorBody"}}}
    })));
    let mut used = std::collections::BTreeSet::new();
    for path in spec["paths"]
        .as_object_mut()
        .expect("OpenAPI paths")
        .values_mut()
    {
        for operation in path
            .as_object_mut()
            .expect("OpenAPI path item")
            .values_mut()
        {
            let Some(responses) = operation
                .get_mut("responses")
                .and_then(Value::as_object_mut)
            else {
                continue;
            };
            for value in responses.values_mut() {
                // Compare the entire response so additional headers and content stay intact.
                if let Some((name, _)) = common.iter().find(|(_, response)| response == value) {
                    used.insert(*name);
                    *value = json!({"$ref": format!("#/components/responses/{name}")});
                }
            }
        }
    }
    for (name, response) in common {
        if used.contains(name) {
            let component = &mut spec["components"]["responses"][name];
            assert!(component.is_null(), "OpenAPI response name already used");
            *component = response;
        }
    }
}

// Reuse frequent full Parameter Objects on export. Keep different ranges,
// authentication requirements and descriptions independent even when a
// parameter has the same location and name in two operations.
fn share_openapi_parameters(spec: &mut Value) {
    use std::collections::BTreeMap;
    let mut uses = BTreeMap::new();
    let paths = spec["paths"].as_object().expect("OpenAPI paths");
    for item in paths.values() {
        for op in item.as_object().expect("OpenAPI path item").values() {
            for parameter in op
                .get("parameters")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                if parameter.get("$ref").is_none() {
                    let key = parameter.to_string();
                    *uses.entry(key).or_insert(0usize) += 1;
                }
            }
        }
    }
    let mut components = BTreeMap::new();
    for item in spec["paths"].as_object_mut().unwrap().values_mut() {
        for op in item.as_object_mut().unwrap().values_mut() {
            let Some(params) = op.get_mut("parameters").and_then(Value::as_array_mut) else {
                continue;
            };
            for p in params {
                let key = p.to_string();
                let count = uses.get(&key).copied().unwrap_or(0);
                if count < 2 {
                    continue;
                }
                let (Some(location), Some(name)) = (p["in"].as_str(), p["name"].as_str()) else {
                    continue;
                };
                let prefix = match location {
                    "query" => "q",
                    "header" => "h",
                    "path" => "p",
                    _ => location,
                };
                let stem = format!("{prefix}_{name}");
                let mut id = stem.clone();
                if !id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
                {
                    continue;
                }
                let mut sequence = 1;
                while components.get(&id).is_some_and(|original| original != p) {
                    sequence += 1;
                    id = format!("{stem}_{sequence}");
                }
                let reference = json!({"$ref":format!("#/components/parameters/{id}")});
                if count * key.len()
                    > count * reference.to_string().len() + key.len() + id.len() + 4
                {
                    components.entry(id).or_insert_with(|| p.clone());
                    *p = reference;
                }
            }
        }
    }
    for (name, value) in components {
        let entry = &mut spec["components"]["parameters"][&name];
        assert!(entry.is_null(), "OpenAPI parameter name already used");
        *entry = value;
    }
}

// The browser contract now contains many optional exact amounts. Factor only
// identical JSON Schemas, retaining the referenced decimal regex and null arm.
fn share_nullable_amounts(spec: &mut Value) {
    let mut common = vec![(
        "MaybeU64",
        json!({"oneOf":[{"type":"null"},spec["components"]["schemas"]["U64Text"]]}),
    )];
    for (name, base) in [
        ("MaybeMoney", "MoneyText"),
        ("MaybeReview", "ReviewDecimal"),
        ("MaybePortfolio", "PortfolioDecimal"),
        ("MaybeFactor", "FactorDecimal"),
        ("MaybeDecimal", "DecimalText"),
    ] {
        common.push((
            name,
            json!({"oneOf":[{"type":"null"},{"$ref":format!("#/components/schemas/{base}")}]}),
        ));
    }
    let mut used = std::collections::BTreeSet::new();
    fn replace(
        value: &mut Value,
        common: &[(&str, Value)],
        used: &mut std::collections::BTreeSet<String>,
    ) {
        match value {
            Value::Object(map) if map.len() == 1 && map.contains_key("oneOf") => {
                if let Some((alias, _)) = common.iter().find(|(_, v)| v == value) {
                    used.insert((*alias).into());
                    *value = json!({"$ref":format!("#/components/schemas/{alias}")})
                }
            }
            Value::Object(map) => {
                for v in map.values_mut() {
                    replace(v, common, used);
                }
            }
            Value::Array(list) => {
                for v in list {
                    replace(v, common, used);
                }
            }
            _ => (),
        }
    }
    let schemas = spec["components"]["schemas"].as_object_mut().unwrap();
    for definition in schemas.values_mut() {
        replace(definition, &common, &mut used);
    }
    for (alias, value) in common {
        if used.contains(alias) {
            assert!(schemas.insert(alias.into(), value).is_none());
        }
    }
}

// Long exact uint64 patterns also occur inside described nullable schema
// arms and query parameters. Only touch these Schema Object positions.
// Leave examples, descriptions, other constraints and U64Text itself intact.
fn share_exact_counts(spec: &mut Value) {
    let target = spec["components"]["schemas"]["U64Text"].clone();
    assert!(target["pattern"].is_string());
    let replace = |v: &mut Value| {
        if *v == target {
            *v = json!({"$ref":"#/components/schemas/U64Text"});
        }
    };
    for schema in spec["components"]["schemas"]
        .as_object_mut()
        .unwrap()
        .values_mut()
    {
        if let Some(arms) = schema.get_mut("oneOf").and_then(Value::as_array_mut) {
            arms.iter_mut().for_each(replace);
        }
        if let Some(properties) = schema.get_mut("properties").and_then(Value::as_object_mut) {
            for property in properties.values_mut() {
                if let Some(arms) = property.get_mut("oneOf").and_then(Value::as_array_mut) {
                    arms.iter_mut().for_each(replace);
                }
            }
        }
    }
    for item in spec["paths"].as_object_mut().unwrap().values_mut() {
        for op in item.as_object_mut().unwrap().values_mut() {
            if let Some(parameters) = op.get_mut("parameters").and_then(Value::as_array_mut) {
                for param in parameters {
                    if let Some(schema) = param.get_mut("schema") {
                        replace(schema);
                    }
                }
            }
        }
    }
}

// OpenAPI defaults a query Parameter Object to optional. This is not
// true for path parameters. Do not change required inputs, schema flags,
// component references, headers, or authentication declarations.
fn omit_query_defaults(spec: &mut Value) {
    fn clean(parameter: &mut Value) {
        if parameter.get("in").and_then(Value::as_str) == Some("query")
            && parameter.get("required") == Some(&Value::Bool(false))
        {
            parameter.as_object_mut().unwrap().remove("required");
        }
    }
    if let Some(parameters) = spec["components"]
        .get_mut("parameters")
        .and_then(Value::as_object_mut)
    {
        parameters.values_mut().for_each(clean);
    }
    for item in spec["paths"].as_object_mut().unwrap().values_mut() {
        for op in item.as_object_mut().unwrap().values_mut() {
            if let Some(parameters) = op.get_mut("parameters").and_then(Value::as_array_mut) {
                parameters.iter_mut().for_each(clean);
            }
        }
    }
}

// In OpenAPI 3.1, an operation without "security" inherits the root
// requirement, while an explicit [] opts out. Preserve public and mixed
// operations as well as the order of every existing security alternative.
fn share_admin_security(spec: &mut Value) {
    if spec.get("security").is_some() {
        return;
    }
    let admin = json!([{"adminBearer":[]},{"adminSession":[]}]);
    for path in spec["paths"]
        .as_object_mut()
        .expect("OpenAPI paths")
        .values_mut()
    {
        for method in [
            "get", "put", "post", "delete", "options", "head", "patch", "trace",
        ] {
            let Some(op) = path.get_mut(method).and_then(Value::as_object_mut) else {
                continue;
            };
            match op.get("security") {
                Some(value) if value == &admin => {
                    op.remove("security");
                }
                None => {
                    op.insert("security".into(), json!([]));
                }
                _ => {}
            }
        }
    }
    spec["security"] = admin;
}

// These component keys are internal links, independent of wire names or
// operation IDs. Only rewrite the complete references that we emitted.
fn compact_read_references(spec: &mut Value) {
    for group in ["parameters", "responses"] {
        let Some(map) = spec["components"]
            .get_mut(group)
            .and_then(Value::as_object_mut)
        else {
            continue;
        };
        let mut links = std::collections::BTreeMap::new();
        let prefix = format!("#/components/{group}/");
        for (i, (key, component)) in std::mem::take(map).into_iter().enumerate() {
            let alias = match i {
                0..26 => char::from(b'a' + i as u8).to_string(),
                26..52 => char::from(b'A' + (i - 26) as u8).to_string(),
                _ => format!("x{i}"),
            };
            links.insert(format!("{prefix}{key}"), format!("{prefix}{alias}"));
            map.insert(alias, component);
        }
        for item in spec["paths"].as_object_mut().unwrap().values_mut() {
            for op in item.as_object_mut().unwrap().values_mut() {
                let Some(values) = op.get_mut(group) else {
                    continue;
                };
                let rewrite = |value: &mut Value| {
                    if let Some(Value::String(path)) = value.get_mut("$ref")
                        && let Some(link) = links.get(path)
                    {
                        path.clone_from(link);
                    }
                };
                match values {
                    Value::Array(list) => list.iter_mut().for_each(rewrite),
                    Value::Object(object) => object.values_mut().for_each(rewrite),
                    _ => panic!("unexpected OpenAPI component"),
                }
            }
        }
    }
}

// Factor only complete, equal response objects. A different description,
// header, media type or schema remains a distinct wire contract. The names
// are shortened alongside the existing links after collecting all responses.
fn share_repeated_responses(spec: &mut Value) {
    use std::collections::BTreeMap;
    let mut counts = BTreeMap::new();
    for item in spec["paths"].as_object().unwrap().values() {
        for op in item.as_object().unwrap().values() {
            if let Some(values) = op.get("responses").and_then(Value::as_object) {
                for value in values.values().filter(|v| v.get("$ref").is_none()) {
                    *counts.entry(value.to_string()).or_insert(0usize) += 1;
                }
            }
        }
    }
    let mut names = BTreeMap::new();
    let mut components = BTreeMap::new();
    for item in spec["paths"].as_object_mut().unwrap().values_mut() {
        for op in item.as_object_mut().unwrap().values_mut() {
            let Some(values) = op.get_mut("responses").and_then(Value::as_object_mut) else {
                continue;
            };
            for value in values.values_mut() {
                let key = value.to_string();
                let n = counts.get(&key).copied().unwrap_or(0);
                if n < 2 || (n - 1) * key.len() <= n * 38 + 8 {
                    continue;
                }
                let name = names.entry(key).or_insert_with(|| {
                    // Sort after the existing uppercase error component names.
                    // Their compact aliases are already used by older clients.
                    let name = format!("shared{}", components.len());
                    components.insert(name.clone(), value.clone());
                    name
                });
                *value = json!({"$ref":format!("#/components/responses/{name}")});
            }
        }
    }
    for (name, response) in components {
        let dest = &mut spec["components"]["responses"][&name];
        assert!(dest.is_null(), "response name already used");
        *dest = response;
    }
}

// Keep exact scalar constraints. Match only property Schema Objects and
// Parameter.schema, never values in examples or arbitrary JSON documents.
fn share_scalar_schemas(spec: &mut Value) {
    let common = [
        (
            "U32",
            json!({"format":"int32","minimum":0,"type":"integer"}),
        ),
        (
            "U64",
            json!({"format":"int64","minimum":0,"type":"integer"}),
        ),
        (
            "OptU32",
            json!({"format":"int32","minimum":0,"type":["integer","null"]}),
        ),
        (
            "OptTime",
            json!({"format":"date-time","type":["string","null"]}),
        ),
        ("Time", json!({"format":"date-time","type":"string"})),
        (
            "ObservedAt",
            json!({"description":"UTC time at which finance observed this query result.","format":"date-time","type":"string"}),
        ),
    ];
    let mut used = std::collections::BTreeSet::new();
    let instrument = spec["components"]["schemas"]["InstrumentId"].clone();
    let mut replace = |v: &mut Value| {
        if instrument.is_object() && *v == instrument {
            *v = json!({"$ref":"#/components/schemas/InstrumentId"});
        } else if let Some((name, _)) = common.iter().find(|(_, schema)| v == schema) {
            used.insert(*name);
            *v = json!({"$ref":format!("#/components/schemas/{name}")});
        }
    };
    for schema in spec["components"]["schemas"]
        .as_object_mut()
        .unwrap()
        .values_mut()
    {
        if let Some(properties) = schema.get_mut("properties").and_then(Value::as_object_mut) {
            properties.values_mut().for_each(&mut replace);
        }
    }
    for item in spec["paths"].as_object_mut().unwrap().values_mut() {
        for op in item.as_object_mut().unwrap().values_mut() {
            if let Some(list) = op.get_mut("parameters").and_then(Value::as_array_mut) {
                list.iter_mut()
                    .filter_map(|v| v.get_mut("schema"))
                    .for_each(&mut replace);
            }
        }
    }
    let schemas = spec["components"]["schemas"].as_object_mut().unwrap();
    for (name, value) in common {
        if used.contains(name) {
            assert!(schemas.insert(name.into(), value).is_none());
        }
    }
}

// OpenAPI 3.1 uses JSON Schema. A nonempty enum containing only strings
// already excludes every other type. Only touch actual Schema Objects and
// leave annotations, examples, mixed and nullable enums intact.
fn omit_implied_string_types(spec: &mut Value) {
    fn omit(schema: &mut Value) {
        if schema.get("type").and_then(Value::as_str) == Some("string")
            && schema
                .get("enum")
                .and_then(Value::as_array)
                .is_some_and(|values| !values.is_empty() && values.iter().all(Value::is_string))
        {
            schema.as_object_mut().unwrap().remove("type");
        }
        if let Some(fields) = schema.get_mut("properties").and_then(Value::as_object_mut) {
            fields.values_mut().for_each(omit);
        }
        if let Some(arms) = schema.get_mut("oneOf").and_then(Value::as_array_mut) {
            arms.iter_mut().for_each(omit);
        }
    }
    for schema in spec["components"]["schemas"]
        .as_object_mut()
        .unwrap()
        .values_mut()
    {
        omit(schema);
    }
}

// The same generic error occurs hundreds of times. Use a local JSON Pointer
// to a complete Response Object in a root extension. Keep the public response
// components (and therefore generated type names) unchanged. A response with
// even one extra annotation, header or schema must retain its own definition.
fn share_browser_error(spec: &mut Value) {
    share_error_response(spec, "x-error", "");
}

const FREQUENT_ERRORS: [(&str, &str); 5] = [
    ("x-401", "Authentication required"),
    ("x-403", "Product access denied"),
    ("x-429", "Read rate limit exceeded"),
    ("x-502", "Finance response error"),
    ("x-503", "Finance unavailable"),
];

fn share_error_response(spec: &mut Value, extension: &str, description: &str) {
    let error = json!({
        "description": description,
        "content": {"application/json": {"schema": {"$ref":"#/components/schemas/ErrorBody"}}}
    });
    let Some(name) = spec["components"]["responses"]
        .as_object()
        .and_then(|responses| responses.iter().find(|(_, v)| **v == error).map(|(k, _)| k))
    else {
        return;
    };
    let original = json!({"$ref": format!("#/components/responses/{name}")});
    let mut used = false;
    for item in spec["paths"].as_object_mut().unwrap().values_mut() {
        for op in item.as_object_mut().unwrap().values_mut() {
            if let Some(values) = op.get_mut("responses").and_then(Value::as_object_mut) {
                for value in values.values_mut() {
                    if *value == original {
                        *value = json!({"$ref": format!("#/{extension}")});
                        used = true;
                    }
                }
            }
        }
    }
    if used {
        assert!(
            spec.as_object_mut()
                .unwrap()
                .insert(extension.into(), error)
                .is_none()
        );
    }
}

fn browser_contract() -> Value {
    let mut spec = openapi();
    share_generic_openapi_errors(&mut spec);
    share_repeated_responses(&mut spec);
    share_nullable_amounts(&mut spec);
    share_exact_counts(&mut spec);
    // Parameter extraction is size-dependent. Do it before shrinking inline
    // schemas so the old client keeps the same public parameter aliases.
    share_openapi_parameters(&mut spec);
    share_scalar_schemas(&mut spec);
    omit_implied_string_types(&mut spec);
    omit_query_defaults(&mut spec);
    share_admin_security(&mut spec);
    compact_read_references(&mut spec);
    share_browser_error(&mut spec);
    for (alias, description) in FREQUENT_ERRORS {
        share_error_response(&mut spec, alias, description);
    }
    spec
}

fn run() -> Result<(), Failure> {
    let args = std::env::args_os().skip(1).collect::<Vec<_>>();
    if args == ["export-openapi"] {
        let mut output = io::stdout().lock();
        // Keep the combined browser contract within the repository's data guard size limit.
        let spec = browser_contract();
        serde_json::to_writer(&mut output, &spec).map_err(|_| ("openapi_export", None))?;
        writeln!(output).map_err(|_| ("openapi_export", None))?;
        return Ok(());
    }
    let command = match args.as_slice() {
        [] => Command::Serve,
        [command] if command == "serve" => Command::Serve,
        [command] if command == "migrate" => Command::Migrate,
        [command, config] if command == "listing-candidate" => {
            Command::ListingCandidate(Path::new(config))
        }
        [command] if command == "openai-usage" => Command::OpenAiUsage,
        [command, job, output, rest @ ..] if command == "macro-evidence" && rest.len() <= 1 => {
            Command::MacroEvidence(
                Path::new(job),
                Path::new(output),
                rest.first().map(Path::new),
            )
        }
        [command, inputs] if command == "publish-quality" => {
            Command::PublishQuality(Path::new(inputs))
        }
        _ => {
            eprintln!(
                "usage: web [serve|migrate|export-openapi|openai-usage|listing-candidate WEB_ENV|publish-quality INPUTS|macro-evidence JOB OUT [WEB_ENV]]"
            );
            return Err(("command_line", None));
        }
    };
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|_| ("async_runtime", None))?
        .block_on(execute(command))
}

async fn execute(command: Command<'_>) -> Result<(), Failure> {
    if let Command::ListingCandidate(env) = command {
        use std::io::Read;
        let mut raw = Vec::new();
        io::stdin()
            .lock()
            .take(1025)
            .read_to_end(&mut raw)
            .map_err(|_| ("listing_candidate", Some("invalid_input")))?;
        let candidate = web::calendar_ai::listing_candidate(&raw, env)
            .await
            .map_err(|reason| ("listing_candidate", Some(reason)))?;
        println!("{candidate}");
        return Ok(());
    }
    if let Command::OpenAiUsage = command {
        let url = zeroize::Zeroizing::new(
            std::env::var("DATABASE_URL")
                .map_err(|_| ("openai_usage", Some("missing_database")))?,
        );
        let report = web::calendar_ai::daily_usage(&url)
            .await
            .map_err(|_| ("openai_usage", Some("ledger_unavailable")))?;
        println!("{report}");
        return Ok(());
    }
    if let Command::MacroEvidence(job, output, env_file) = command {
        return web::calendar_ai::run_evidence(job, output, env_file)
            .await
            .map_err(|reason| ("macro_evidence", Some(reason)));
    }
    let dir = std::env::var_os("WEB_CONFIG_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("config"));
    let s = Settings::load(&dir, |name| std::env::var(name).ok())
        .map_err(|_| ("configuration", None))?;
    if let Command::PublishQuality(inputs) = command {
        return publish_quality(&s.ops, inputs, &s.paths.static_root)
            .await
            .map_err(|reason| ("quality_publish", Some(reason)));
    }
    serve_or_migrate(s, matches!(command, Command::Migrate))
        .await
        .map_err(|stage| (stage, None))
}

async fn serve_or_migrate(s: Settings, migrate: bool) -> Result<(), &'static str> {
    let db = Database::new(
        &s.database.url,
        Duration::from_millis(s.database.acquire_timeout_ms),
        Duration::from_millis(s.database.connect_timeout_ms),
    )
    .map_err(|_| "database_configuration")?;
    if migrate {
        db.migrate().await.map_err(|_| "database_migration")?;
        db.close().await;
        return Ok(());
    }
    let finance = Finance::new(&s.finance).map_err(|_| "finance_client")?;
    let write_access = web::auth::WriteAccess::load(
        &s.security.admin_token_file,
        s.security.max_requests,
        Duration::from_millis(s.security.window_ms),
    )
    .map_err(|_| "admin_token_file")?
    .with_sessions(s.security.public_origin.as_deref(), s.admin_session_ttl())
    .map_err(|_| "admin_session")?;
    let credential_store = s
        .credentials
        .directory
        .as_deref()
        .zip(s.credentials.recipient_public_key_file.as_deref())
        .map(|(dir, key)| {
            let static_root = &s.paths.static_root;
            let resolved_static = static_root.canonicalize();
            let resolved_dir = dir.canonicalize();
            if dir.starts_with(static_root)
                || resolved_static
                    .ok()
                    .zip(resolved_dir.ok())
                    .is_some_and(|(root, credentials)| credentials.starts_with(root))
            {
                return Err("credential_directory");
            }
            CredentialStore::open(dir, key).map_err(|_| "credential_store")
        })
        .transpose()?;
    let drain_timeout = s.drain_timeout();
    let listener = TcpListener::bind((s.server.bind_host, s.server.port))
        .await
        .map_err(|_| "http_listen")?;
    let address = listener.local_addr().map_err(|_| "http_listen")?;
    let mut term = signal(SignalKind::terminate()).map_err(|_| "shutdown_signals")?;
    let mut int = signal(SignalKind::interrupt()).map_err(|_| "shutdown_signals")?;
    let (shutdown, mut rx) = watch::channel(false);
    let monitor = tokio::spawn(db.clone().monitor(s.database.auto_migrate, rx.clone()));
    let (notification_health, notification_monitor) =
        web::notifications::worker::spawn_health_monitor(db.clone(), rx.clone());
    let calendar = tokio::spawn(web::calendar_ai::run(
        db.clone(),
        s.calendar_provider.clone(),
        rx.clone(),
    ));
    let state = AppState {
        config: Arc::new(s),
        db: db.clone(),
        finance,
        write_access,
        credential_store,
        started_at: Utc::now(),
    };
    let business_alerts = state.config.business_alerts.enabled().then(|| {
        tokio::spawn(web::notifications::business::monitor(
            state.clone(),
            rx.clone(),
        ))
    });
    tracing::info!(%address, "listening");
    let app =
        router_with_market_reconciliation(state, rx.clone()).layer(Extension(notification_health));
    let serving = axum::serve(web::http_listener(listener), app)
        .with_graceful_shutdown(async move {
            let _ = rx.wait_for(|v| *v).await;
        })
        .into_future();
    tokio::pin!(serving);
    let deadline = tokio::select! {
        result = &mut serving => {
            result.map_err(|_| "http_serve")?;
            tokio::time::Instant::now() + drain_timeout
        },
        _ = async { tokio::select! { _ = term.recv() => {}, _ = int.recv() => {} } } => {
            shutdown.send_replace(true);
            tracing::info!("draining HTTP connections");
            let deadline = tokio::time::Instant::now() + drain_timeout;
            match tokio::time::timeout_at(deadline, &mut serving).await {
                Ok(result) => result.map_err(|_| "http_serve")?,
                Err(_) => tracing::warn!("HTTP drain deadline reached"),
            }
            deadline
        }
    };
    shutdown.send_replace(true);
    if let Some(task) = business_alerts {
        task.abort();
        let _ = task.await;
    }
    monitor.abort();
    let _ = monitor.await;
    let _ = notification_monitor.await;
    calendar.abort();
    let _ = calendar.await;
    let _ = tokio::time::timeout_at(deadline, db.close()).await;
    tracing::info!("stopped");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_contract_matches_the_checked_in_snapshot() {
        let mut bytes = serde_json::to_vec(&browser_contract()).unwrap();
        bytes.push(b'\n');
        assert!(bytes == include_bytes!("../openapi/web.openapi.json").as_slice());
    }

    #[test]
    fn frequent_error_references_preserve_the_complete_response_and_its_description() {
        let mut prior = openapi();
        share_generic_openapi_errors(&mut prior);
        share_repeated_responses(&mut prior);
        compact_read_references(&mut prior);
        let mut exported = prior.clone();
        for (alias, description) in FREQUENT_ERRORS {
            share_error_response(&mut exported, alias, description);
            let definition = exported.as_object_mut().unwrap().remove(alias).unwrap();
            assert_eq!(definition["description"], description);
            let mut changed = 0;
            for (name, path) in exported["paths"].as_object_mut().unwrap() {
                for (verb, op) in path.as_object_mut().unwrap() {
                    for (code, value) in op["responses"].as_object_mut().unwrap() {
                        if *value == json!({"$ref":format!("#/{alias}")}) {
                            let old = &prior["paths"][name][verb]["responses"][code];
                            let pointer = old["$ref"].as_str().unwrap().strip_prefix('#').unwrap();
                            assert_eq!(prior.pointer(pointer), Some(&definition));
                            *value = old.clone();
                            changed += 1;
                        }
                    }
                }
            }
            assert!(changed > 1);
        }
        assert_eq!(exported, prior);
    }

    #[test]
    fn short_error_pointers_resolve_to_the_same_response_without_changing_components() {
        let mut prior = openapi();
        share_generic_openapi_errors(&mut prior);
        share_repeated_responses(&mut prior);
        compact_read_references(&mut prior);
        let mut exported = prior.clone();
        share_browser_error(&mut exported);
        let definition = exported.as_object_mut().unwrap().remove("x-error").unwrap();
        assert_eq!(
            definition["content"]["application/json"]["schema"]["$ref"],
            "#/components/schemas/ErrorBody"
        );
        for (name, path) in exported["paths"].as_object_mut().unwrap() {
            for (verb, op) in path.as_object_mut().unwrap() {
                for (code, value) in op["responses"].as_object_mut().unwrap() {
                    if *value == json!({"$ref":"#/x-error"}) {
                        let old = &prior["paths"][name][verb]["responses"][code];
                        let pointer = old["$ref"].as_str().unwrap().strip_prefix('#').unwrap();
                        assert_eq!(prior.pointer(pointer), Some(&definition));
                        *value = old.clone();
                    }
                }
            }
        }
        assert_eq!(exported, prior);
    }

    #[test]
    fn finite_string_choices_preserve_every_value_and_exclude_all_other_types() {
        let mut source = openapi();
        source["components"]["schemas"]["TestCases"] = json!({
            "type":"object",
            "properties":{
                "nullable":{"type":["string","null"],"enum":["x",null]},
                "mixed":{"type":"string","enum":[12,"x"]},
                "empty":{"type":"string","enum":[]},
                "untyped":{"enum":["y"]},
                "text":{"type":"string","examples":[{"type":"string","enum":["x"]}]}
            }
        });
        let mut compact = source.clone();
        omit_implied_string_types(&mut compact);
        assert_ne!(compact, source);
        fn restore(v: &mut Value, previous: &Value) {
            if v.get("type") != previous.get("type") {
                assert!(v.get("type").is_none());
                assert_eq!(previous["type"], "string");
                let values = v["enum"].as_array().unwrap();
                assert!(!values.is_empty() && values.iter().all(Value::is_string));
                v["type"] = json!("string");
            }
            if let Some(fields) = v.get_mut("properties").and_then(Value::as_object_mut) {
                for (key, value) in fields {
                    restore(value, &previous["properties"][key]);
                }
            }
            if let Some(arms) = v.get_mut("oneOf").and_then(Value::as_array_mut) {
                for (index, arm) in arms.iter_mut().enumerate() {
                    restore(arm, &previous["oneOf"][index]);
                }
            }
        }
        for (name, schema) in compact["components"]["schemas"].as_object_mut().unwrap() {
            restore(schema, &source["components"]["schemas"][name]);
        }
        assert_eq!(source, compact);
    }

    #[test]
    fn shared_fields_and_responses_expand_to_the_original_contract() {
        let original = openapi();
        let mut exported = original.clone();
        share_repeated_responses(&mut exported);
        share_scalar_schemas(&mut exported);
        let responses = exported["components"]
            .as_object_mut()
            .unwrap()
            .remove("responses")
            .unwrap();
        assert!(responses.as_object().unwrap().len() > 1);
        let schemas = exported["components"]["schemas"].as_object_mut().unwrap();
        let mut aliases = serde_json::Map::new();
        schemas.retain(|k, v| {
            if original["components"]["schemas"].get(k).is_none() {
                aliases.insert(k.clone(), v.clone());
                false
            } else {
                true
            }
        });
        assert!(aliases.contains_key("U32"));
        let restore = |v: &mut Value, old: &Value| {
            if *v == *old {
                return;
            }
            let key = v["$ref"]
                .as_str()
                .unwrap()
                .strip_prefix("#/components/schemas/")
                .unwrap();
            *v = if key == "InstrumentId" {
                original["components"]["schemas"][key].clone()
            } else {
                aliases[key].clone()
            };
        };
        for (key, schema) in schemas {
            if let Some(map) = schema.get_mut("properties").and_then(Value::as_object_mut) {
                for (p, v) in map {
                    restore(v, &original["components"]["schemas"][key]["properties"][p]);
                }
            }
        }
        for (path, item) in exported["paths"].as_object_mut().unwrap() {
            for (method, op) in item.as_object_mut().unwrap() {
                let old = &original["paths"][path][method];
                if let Some(params) = op.get_mut("parameters").and_then(Value::as_array_mut) {
                    for (i, p) in params.iter_mut().enumerate() {
                        if let Some(v) = p.get_mut("schema") {
                            restore(v, &old["parameters"][i]["schema"]);
                        }
                    }
                }
                for v in op["responses"].as_object_mut().unwrap().values_mut() {
                    if let Some(name) = v
                        .get("$ref")
                        .and_then(Value::as_str)
                        .and_then(|r| r.strip_prefix("#/components/responses/"))
                    {
                        *v = responses[name].clone();
                    }
                }
            }
        }
        assert_eq!(exported, original);
        let rules: Value = serde_json::from_str(include_str!("../.data-guard/rules.json")).unwrap();
        assert_eq!(rules["max_blob_bytes"].as_u64(), Some(256 * 1024));
        let max_contract_bytes = rules["max_contract_blob_bytes"]
            .as_u64()
            .and_then(|limit| usize::try_from(limit).ok())
            .unwrap();
        assert_eq!(max_contract_bytes, 1024 * 1024);
        let bytes = serde_json::to_vec(&browser_contract()).unwrap().len() + 1;
        assert!(
            bytes <= max_contract_bytes,
            "browser contract occupies {bytes} bytes"
        );
    }

    #[test]
    fn managed_read_contract_distinguishes_admin_data_from_the_public_blog() {
        let spec = browser_contract();
        for route in [
            "/api/v1/system/status",
            "/api/v1/market/status",
            "/api/v1/backtests",
            "/api/v1/backtests/{id}",
            "/api/v1/backtests/datasets",
            "/api/v1/backtests/sample",
            "/api/v1/backtests/{id}/review",
            "/api/v1/backtests/{id}/review/blocked",
            "/api/v1/backtests/{id}/review/fills",
            "/api/v1/backtests/{id}/review/bars",
        ] {
            let op = &spec["paths"][route]["get"];
            assert_eq!(
                op.get("security").unwrap_or(&spec["security"]),
                &json!([{"adminBearer":[]},{"adminSession":[]}]),
                "{route}"
            );
            for status in ["401", "403"] {
                assert!(op["responses"].get(status).is_some(), "{route} {status}");
            }
        }
        for route in ["/api/v1/blog/posts", "/api/v1/blog/posts/{slug}"] {
            assert_eq!(
                spec["paths"][route]["get"]["security"],
                json!([]),
                "{route}"
            );
        }
        assert_eq!(
            spec["paths"]["/api/v1/me/capabilities"]["get"]["security"],
            json!([{}, {"adminBearer":[]}, {"adminSession":[]}])
        );
    }

    #[test]
    fn export_preserves_effective_auth_for_every_operation() {
        let original = openapi();
        let mut compact = original.clone();
        share_admin_security(&mut compact);
        assert_eq!(
            compact["security"],
            json!([{"adminBearer":[]},{"adminSession":[]}])
        );
        for (path, item) in original["paths"].as_object().unwrap() {
            for (method, op) in item.as_object().unwrap() {
                if op.get("responses").is_none() {
                    continue;
                }
                let expected = op.get("security").cloned().unwrap_or_else(|| json!([]));
                let exported = &compact["paths"][path][method];
                let effective = exported.get("security").unwrap_or(&compact["security"]);
                assert_eq!(effective, &expected, "{method} {path}");
            }
        }
        assert_eq!(
            compact["paths"]["/api/v1/paper-strategies"]["post"].get("security"),
            None
        );
        let copy = compact.clone();
        share_admin_security(&mut compact);
        assert_eq!(copy, compact);
    }

    #[test]
    fn compact_contract_preserves_existing_parameter_and_response_aliases() {
        let mut prior = openapi();
        share_generic_openapi_errors(&mut prior);
        share_nullable_amounts(&mut prior);
        share_exact_counts(&mut prior);
        share_openapi_parameters(&mut prior);
        omit_query_defaults(&mut prior);
        compact_read_references(&mut prior);
        let current = browser_contract();
        assert_eq!(
            current["components"]["parameters"],
            prior["components"]["parameters"]
        );
        let errors = prior["components"]["responses"].as_object().unwrap();
        assert!(!errors.is_empty());
        for (alias, response) in errors {
            assert_eq!(&current["components"]["responses"][alias], response);
        }
    }

    #[test]
    fn exported_parameters_preserve_every_operation_including_header_variants() {
        let original = openapi();
        let mut compact = original.clone();
        share_openapi_parameters(&mut compact);
        let parameters = compact["components"]
            .as_object_mut()
            .unwrap()
            .remove("parameters")
            .unwrap();
        assert!(parameters.as_object().unwrap().len() >= 2);
        for item in compact["paths"].as_object_mut().unwrap().values_mut() {
            for op in item.as_object_mut().unwrap().values_mut() {
                let Some(params) = op.get_mut("parameters").and_then(Value::as_array_mut) else {
                    continue;
                };
                for param in params {
                    if let Some(name) = param
                        .get("$ref")
                        .and_then(Value::as_str)
                        .and_then(|s| s.strip_prefix("#/components/parameters/"))
                    {
                        *param = parameters[name].clone();
                    }
                }
            }
        }
        assert_eq!(original, compact);
    }

    #[test]
    fn omitted_query_defaults_preserve_all_required_fields_and_permissions() {
        let mut original = openapi();
        share_openapi_parameters(&mut original);
        let mut compact = original.clone();
        omit_query_defaults(&mut compact);
        assert_ne!(compact, original);
        fn restore(value: &mut Value) {
            if value.get("in").and_then(Value::as_str) == Some("query")
                && value.get("required").is_none()
            {
                value["required"] = json!(false);
            }
        }
        for parameter in compact["components"]["parameters"]
            .as_object_mut()
            .unwrap()
            .values_mut()
        {
            restore(parameter);
        }
        for item in compact["paths"].as_object_mut().unwrap().values_mut() {
            for op in item.as_object_mut().unwrap().values_mut() {
                if let Some(params) = op.get_mut("parameters").and_then(Value::as_array_mut) {
                    params.iter_mut().for_each(restore);
                }
            }
        }
        assert_eq!(compact, original);
    }

    #[test]
    fn exact_count_references_expand_to_the_same_contract() {
        let mut original = openapi();
        share_nullable_amounts(&mut original);
        let mut compact = original.clone();
        share_exact_counts(&mut compact);
        assert_ne!(original, compact);
        let count = &original["components"]["schemas"]["U64Text"];
        fn restore(v: &mut Value, original: &Value, count: &Value) {
            if v == original {
                return;
            }
            if v == &json!({"$ref":"#/components/schemas/U64Text"}) {
                assert_eq!(original, count);
                *v = count.clone();
            } else if let Some(map) = v.as_object_mut() {
                for (k, child) in map {
                    restore(child, &original[k], count);
                }
            } else if let Some(items) = v.as_array_mut() {
                for (i, child) in items.iter_mut().enumerate() {
                    restore(child, &original[i], count);
                }
            }
        }
        restore(&mut compact, &original, count);
        assert_eq!(compact, original);
    }

    #[test]
    fn shared_amounts_preserve_all_decimal_schemas() {
        let original = openapi();
        let mut compact = original.clone();
        share_nullable_amounts(&mut compact);
        let before = original["components"]["schemas"].as_object().unwrap();
        let fields = compact["components"]["schemas"].as_object_mut().unwrap();
        let aliases: std::collections::BTreeMap<_, _> = fields
            .iter()
            .filter(|(k, _)| !before.contains_key(*k))
            .map(|(k, v)| (format!("#/components/schemas/{k}"), v.clone()))
            .collect();
        assert!(aliases.len() >= 2);
        fields.retain(|k, _| before.contains_key(k));
        fn expand(v: &mut Value, aliases: &std::collections::BTreeMap<String, Value>) {
            if let Some(replacement) = v
                .get("$ref")
                .and_then(Value::as_str)
                .and_then(|s| aliases.get(s))
            {
                *v = replacement.clone();
            } else if let Some(map) = v.as_object_mut() {
                for child in map.values_mut() {
                    expand(child, aliases)
                }
            } else if let Some(list) = v.as_array_mut() {
                for child in list {
                    expand(child, aliases)
                }
            }
        }
        expand(&mut compact, &aliases);
        assert_eq!(original, compact);
    }

    #[test]
    fn compact_parameter_and_error_links_expand_to_the_original_operations() {
        let original = openapi();
        let mut spec = original.clone();
        share_generic_openapi_errors(&mut spec);
        share_openapi_parameters(&mut spec);
        compact_read_references(&mut spec);
        for group in ["parameters", "responses"] {
            let components = spec["components"]
                .as_object_mut()
                .unwrap()
                .remove(group)
                .unwrap();
            let prefix = format!("#/components/{group}/");
            for item in spec["paths"].as_object_mut().unwrap().values_mut() {
                for op in item.as_object_mut().unwrap().values_mut() {
                    let Some(values) = op.get_mut(group) else {
                        continue;
                    };
                    let expand = |v: &mut Value| {
                        if let Some(key) = v
                            .get("$ref")
                            .and_then(Value::as_str)
                            .and_then(|k| k.strip_prefix(&prefix))
                        {
                            *v = components.get(key).unwrap().clone();
                        }
                    };
                    if group == "parameters" {
                        values.as_array_mut().unwrap().iter_mut().for_each(expand);
                    } else {
                        values
                            .as_object_mut()
                            .unwrap()
                            .values_mut()
                            .for_each(expand);
                    }
                }
            }
        }
        assert_eq!(spec, original);
    }

    #[test]
    fn exported_response_references_are_lossless() {
        let original = openapi();
        let mut compact = original.clone();
        share_generic_openapi_errors(&mut compact);
        let components = compact["components"]
            .as_object_mut()
            .unwrap()
            .remove("responses")
            .unwrap();
        for path in compact["paths"].as_object_mut().unwrap().values_mut() {
            for op in path.as_object_mut().unwrap().values_mut() {
                for value in op["responses"].as_object_mut().unwrap().values_mut() {
                    if let Some(name) = value
                        .get("$ref")
                        .and_then(Value::as_str)
                        .and_then(|s| s.strip_prefix("#/components/responses/"))
                    {
                        *value = components[name].clone();
                    }
                }
            }
        }
        assert_eq!(original, compact);
    }

    #[test]
    fn openapi_shares_only_generic_errors() {
        let generic = json!({
            "description": "",
            "content": {"application/json": {"schema": {"$ref": "#/components/schemas/ErrorBody"}}}
        });
        let mut too_large = generic.clone();
        too_large["description"] = json!("Request exceeds the body limit");
        let mut limited = generic.clone();
        limited["headers"] = json!({"Retry-After": {"schema": {"type": "integer"}}});
        let mut spec = json!({"paths": {"/test": {"get": {"responses": {
            "400": generic,
            "401": generic,
            "413": too_large,
            "429": limited,
        }}}}});

        share_generic_openapi_errors(&mut spec);

        assert_eq!(spec["components"]["responses"]["Error"], generic);
        let responses = &spec["paths"]["/test"]["get"]["responses"];
        let reference = json!({"$ref": "#/components/responses/Error"});
        assert_eq!(responses["400"], reference);
        assert_eq!(responses["401"], reference);
        assert_eq!(responses["413"], too_large);
        assert_eq!(responses["429"], limited);
    }
}
