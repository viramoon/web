//! Same-site production settings. The browser never chooses a socket or HTTP destination.
use crate::AppState;
use axum::{
    Json, Router,
    body::Bytes,
    extract::{MatchedPath, RawQuery, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json, value::RawValue};
use std::{
    os::unix::fs::{FileTypeExt, MetadataExt},
    path::Path,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
};

pub(crate) const ACTION: &str = "/manage/production/action";
const PAGE: &str = "/manage/production/";
const CSS: &str = "/manage/production/setup.css";
const JS: &str = "/manage/production/setup.js";
const RESEARCH: &str = "/manage/production/research.js";

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route(PAGE, get(asset))
        .route(JS, get(asset))
        .route(CSS, get(asset))
        .route(RESEARCH, get(asset))
        .route(ACTION, post(action))
}

fn error(status: StatusCode, code: &str) -> Response {
    (
        status,
        [(
            header::CACHE_CONTROL,
            header::HeaderValue::from_static("no-store"),
        )],
        Json(json!({"error":code})),
    )
        .into_response()
}

fn offline() -> Response {
    error(StatusCode::SERVICE_UNAVAILABLE, "production")
}

async fn asset(
    State(s): State<AppState>,
    route: MatchedPath,
    RawQuery(query): RawQuery,
) -> Response {
    if query.is_some() || !s.config.holder_enabled || s.config.ops.production_dir.is_none() {
        return offline();
    }
    let (file, mime) = match route.as_str() {
        PAGE => ("index.html", "text/html; charset=utf-8"),
        CSS => ("setup.css", "text/css"),
        JS => ("setup.js", "text/javascript"),
        RESEARCH => ("research.js", "text/javascript"),
        _ => return offline(),
    };
    let Some(bundle) = s.config.paths.static_root.parent() else {
        return offline();
    };
    let path = bundle.join("fertile/deploy/setup").join(file);
    let Ok(Some((bytes, _))) =
        tokio::task::spawn_blocking(move || crate::ops::read_snapshot_bytes(&path, 512 * 1024))
            .await
    else {
        return offline();
    };
    ([(header::CONTENT_TYPE,mime),
      (header::X_CONTENT_TYPE_OPTIONS,"nosniff"),
      (header::REFERRER_POLICY,"no-referrer"),
      (header::CONTENT_SECURITY_POLICY,"default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'")],
     bytes).into_response()
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Command<'a> {
    action: String,
    #[serde(borrow)]
    args: &'a RawValue,
    revision: String,
    confirmation: Option<String>,
}

#[derive(Serialize)]
struct Envelope<'a> {
    binding: &'a str,
    #[serde(flatten)]
    command: Command<'a>,
}

pub(crate) fn supported(action: &str) -> bool {
    matches!(
        action,
        "status"
            | "ibkr-channel"
            | "probe-channel"
            | "enable-channel-authorization"
            | "disable-channel-authorization"
            | "arm-channel-orders"
            | "stop-channel-orders"
            | "login-channel-gateway"
            | "stop-channel-gateway"
            | "stop-new-orders"
            | "production"
            | "theta"
            | "databento"
            | "market-availability"
            | "market-intent"
            | "market-permission"
            | "catalog-restore"
            | "catalog-sync"
            | "external-source-toggle"
            | "migrate-history-plaintext"
            | "source-switch-preview"
            | "drive"
            | "drive-export"
            | "drive-discover"
            | "drive-confirm-root"
            | "migration-probe"
            | "takeover-verify"
            | "drive-migration-preflight"
            | "drive-migration-status"
            | "age-bind"
            | "age-rotate"
            | "age-unlock-preview"
            | "age-unlock-apply"
            | "age-retry-sync"
            | "plain-config-save"
            | "library"
            | "remove-credential"
            | "list"
            | "backup"
            | "preview"
            | "restore"
            | "strategy-source"
            | "login-gateway"
            | "retry-gateway"
            | "stop-gateway"
            | "pull"
            | "sdk"
            | "stop"
            | "stop-orders"
            | "reconcile"
            | "research-status"
            | "research-save"
            | "research-preflight"
            | "research-enable"
            | "research-disable"
    )
}

/// Actions matching `host_holder.py`'s `SENSITIVE` set, requiring a non-empty
/// top-level `confirmation` admin key (1..=1024 chars).
pub(crate) fn requires_confirmation(action: &str) -> bool {
    matches!(
        action,
        "ibkr-channel"
            | "theta"
            | "databento"
            | "production"
            | "market-intent"
            | "market-permission"
            | "catalog-restore"
            | "catalog-sync"
            | "external-source-toggle"
            | "migrate-history-plaintext"
            | "drive"
            | "drive-export"
            | "age-bind"
            | "age-rotate"
            | "age-unlock-apply"
            | "plain-config-save"
            | "library"
            | "restore"
            | "remove-credential"
    )
}

/// Actions that verify the admin key inside `args.key` rather than top-level `confirmation`.
pub(crate) fn requires_args_key(action: &str) -> bool {
    matches!(
        action,
        "enable-channel-authorization" | "arm-channel-orders"
    )
}

/// Passive read-only polling actions that do not renew the holder session unless
/// explicitly triggered by a user action (and never under `X-Fertile-Background-Poll`).
pub(crate) fn is_passive_read(action: &str) -> bool {
    matches!(
        action,
        "status" | "research-status" | "drive-migration-preflight" | "drive-migration-status"
    )
}

fn is_read_command(action: &str) -> bool {
    is_passive_read(action) || matches!(action, "market-availability")
}

fn is_valid_key_text(value: &str) -> bool {
    !value.is_empty() && value.chars().count() <= 1024
}

fn validate_secondary_auth(command: &Command<'_>) -> Result<(), (StatusCode, &'static str)> {
    if requires_confirmation(&command.action) {
        let Some(confirmation) = command.confirmation.as_deref() else {
            return Err((StatusCode::UNAUTHORIZED, "auth"));
        };
        if !is_valid_key_text(confirmation) {
            return Err((StatusCode::UNAUTHORIZED, "auth"));
        }
    } else if command.confirmation.is_some() {
        return Err((StatusCode::BAD_REQUEST, "invalid"));
    }
    if requires_args_key(&command.action) {
        let Ok(Value::Object(map)) = serde_json::from_str::<Value>(command.args.get()) else {
            return Err((StatusCode::BAD_REQUEST, "invalid"));
        };
        let Some(key) = map.get("key").and_then(Value::as_str) else {
            return Err((StatusCode::UNAUTHORIZED, "auth"));
        };
        if !is_valid_key_text(key) {
            return Err((StatusCode::UNAUTHORIZED, "auth"));
        }
    }
    Ok(())
}

#[test]
fn dual_channels_replace_single_account_setup_and_keep_legacy_shutdown() {
    for action in [
        "ibkr", "select", "start", "probe", "orders", "login", "logout", "renew", "ready",
    ] {
        assert!(!supported(action), "{action}");
    }
    for action in [
        "ibkr-channel",
        "login-channel-gateway",
        "probe-channel",
        "enable-channel-authorization",
        "disable-channel-authorization",
        "stop-channel-orders",
        "stop-orders",
        "stop",
        "reconcile",
        "drive-export",
        "drive-discover",
        "drive-confirm-root",
        "migration-probe",
        "takeover-verify",
        "drive-migration-preflight",
        "drive-migration-status",
        "age-bind",
        "age-rotate",
        "age-unlock-preview",
        "age-unlock-apply",
        "age-retry-sync",
        "plain-config-save",
        "catalog-restore",
        "catalog-sync",
        "external-source-toggle",
        "migrate-history-plaintext",
        "source-switch-preview",
    ] {
        assert!(supported(action), "{action}");
    }
}

#[test]
fn sensitive_passive_and_args_key_classifications_are_disjoint_and_supported() {
    let sensitive = [
        "ibkr-channel",
        "theta",
        "databento",
        "production",
        "market-intent",
        "market-permission",
        "catalog-restore",
        "catalog-sync",
        "external-source-toggle",
        "migrate-history-plaintext",
        "drive",
        "drive-export",
        "age-bind",
        "age-rotate",
        "age-unlock-apply",
        "plain-config-save",
        "library",
        "restore",
        "remove-credential",
    ];
    for action in sensitive {
        assert!(supported(action), "{action}");
        assert!(requires_confirmation(action), "{action}");
        assert!(!requires_args_key(action), "{action}");
        assert!(!is_passive_read(action), "{action}");
    }
    for action in ["enable-channel-authorization", "arm-channel-orders"] {
        assert!(supported(action), "{action}");
        assert!(!requires_confirmation(action), "{action}");
        assert!(requires_args_key(action), "{action}");
        assert!(!is_passive_read(action), "{action}");
    }
    for action in [
        "status",
        "research-status",
        "drive-migration-preflight",
        "drive-migration-status",
    ] {
        assert!(supported(action), "{action}");
        assert!(!requires_confirmation(action), "{action}");
        assert!(!requires_args_key(action), "{action}");
        assert!(is_passive_read(action), "{action}");
        assert!(is_read_command(action), "{action}");
    }
    for action in [
        "disable-channel-authorization",
        "drive-discover",
        "drive-confirm-root",
        "migration-probe",
        "takeover-verify",
        "age-unlock-preview",
        "age-retry-sync",
        "source-switch-preview",
    ] {
        assert!(supported(action), "{action}");
        assert!(!requires_confirmation(action), "{action}");
        assert!(!requires_args_key(action), "{action}");
        assert!(!is_passive_read(action), "{action}");
    }
}

async fn exchange(dir: &Path, input: &[u8]) -> Option<Value> {
    let uid = rustix::process::geteuid().as_raw();
    let meta = tokio::fs::symlink_metadata(dir).await.ok()?;
    if !meta.is_dir()
        || meta.uid() != uid
        || meta.mode() & 0o777 != 0o700
        || tokio::fs::canonicalize(dir).await.ok()? != dir
    {
        return None;
    }
    let path = dir.join("holder.sock");
    let meta = tokio::fs::symlink_metadata(&path).await.ok()?;
    if !meta.file_type().is_socket() || meta.uid() != uid || meta.mode() & 0o777 != 0o600 {
        return None;
    }
    let mut connection = UnixStream::connect(&path).await.ok()?;
    if connection.peer_cred().ok()?.uid() != uid {
        return None;
    }
    connection.write_all(input).await.ok()?;
    connection.shutdown().await.ok()?;
    let mut raw = Vec::new();
    connection
        .take(1024 * 1024 + 1)
        .read_to_end(&mut raw)
        .await
        .ok()?;
    if raw.len() > 1024 * 1024 {
        return None;
    }
    serde_json::from_slice(&raw).ok()
}

async fn action(
    State(s): State<AppState>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
    raw: Bytes,
) -> Response {
    if query.is_some()
        || raw.len() > 131072
        || headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            != Some("application/json")
    {
        return error(StatusCode::BAD_REQUEST, "invalid");
    }
    let Ok(command) = serde_json::from_slice::<Command<'_>>(&raw) else {
        return error(StatusCode::BAD_REQUEST, "invalid");
    };
    if !supported(&command.action) || !command.args.get().starts_with('{') {
        return error(StatusCode::BAD_REQUEST, "invalid");
    }
    if !s.config.holder_enabled {
        return offline();
    }
    let binding = match s.write_access.holder_session(&headers, true) {
        Ok(binding) => binding,
        Err(denied) => {
            let mut response = denied.into_response();
            s.write_access
                .clear_dead_session_cookie(&headers, &mut response);
            return response;
        }
    };
    if let Err((status, code)) = validate_secondary_auth(&command) {
        return error(status, code);
    }
    let is_read = is_read_command(&command.action);
    let is_passive = is_passive_read(&command.action);
    let should_renew = !crate::auth::is_background_poll(&headers)
        && (!is_passive || crate::auth::has_explicit_user_action(&headers));
    let refresh = if !is_read {
        match s.write_access.authorize_same_origin_with_refresh(&headers) {
            Ok(refresh) => refresh,
            Err(denied) => {
                let mut response = denied.into_response();
                s.write_access
                    .clear_dead_session_cookie(&headers, &mut response);
                return response;
            }
        }
    } else if should_renew {
        match s.write_access.renew_holder_session(&headers) {
            Ok(refresh) => Some(refresh),
            Err(denied) => {
                let mut response = denied.into_response();
                s.write_access
                    .clear_dead_session_cookie(&headers, &mut response);
                return response;
            }
        }
    } else {
        None
    };
    let has_secondary_auth = command.confirmation.is_some() || requires_args_key(&command.action);
    let Some(dir) = s.config.ops.production_dir.as_deref() else {
        return offline();
    };
    let Ok(payload) = serde_json::to_vec(&Envelope {
        binding: &binding,
        command,
    }) else {
        return offline();
    };
    if payload.len() > 131072 {
        return error(StatusCode::PAYLOAD_TOO_LARGE, "invalid");
    }
    let Some(result) = exchange(dir, &payload).await else {
        return offline();
    };
    if let Err(denied) = s.write_access.holder_session(&headers, true) {
        let mut response = denied.into_response();
        s.write_access
            .clear_dead_session_cookie(&headers, &mut response);
        return response;
    }
    if result.get("error").and_then(Value::as_str) == Some("auth") {
        if !has_secondary_auth {
            s.write_access.revoke_cookie_session(&headers);
        }
        let mut response = error(StatusCode::UNAUTHORIZED, "auth");
        s.write_access
            .clear_dead_session_cookie(&headers, &mut response);
        return response;
    }
    let mut response = match result.get("error").and_then(Value::as_str) {
        Some("rate") => error(StatusCode::TOO_MANY_REQUESTS, "rate"),
        Some("busy" | "changed") => (StatusCode::CONFLICT, Json(result)).into_response(),
        Some(_) => (StatusCode::BAD_REQUEST, Json(result)).into_response(),
        None if result.get("status").is_some_and(Value::is_object) => Json(result).into_response(),
        None => offline(),
    };
    if let Some(refresh) = refresh
        && !response.headers().contains_key(header::SET_COOKIE)
    {
        refresh.apply(response.headers_mut());
    }
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    response
}

/// Re-read the host under this holder's session. No grant is created here.
pub(crate) async fn current_channels(s: &AppState, headers: &HeaderMap) -> Option<Value> {
    if !s.config.holder_enabled {
        return None;
    }
    let binding = s.write_access.holder_session(headers, true).ok()?;
    let dir = s.config.ops.production_dir.as_deref()?;
    let payload = serde_json::to_vec(&json!({
        "binding": binding, "action": "status", "args": {}, "revision": "", "confirmation": null
    }))
    .ok()?;
    let mut result = exchange(dir, &payload).await?;
    s.write_access.holder_session(headers, true).ok()?;
    Some(result.get_mut("status")?.get_mut("channels")?.take())
}
