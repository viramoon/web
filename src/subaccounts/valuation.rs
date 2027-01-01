//! Lossless decoding, strict validation, and OpenAPI registration for the
//! optional read-only IBKR broker valuation, initial funding verification,
//! and dual reconciliation status fields on `EntityAccountView`.
//!
//! Older Finance binaries omit these 5 fields and remain fully compatible.
//! Newer Finance binaries emit all 5 fields together; Web validates every
//! enum, exact decimal string (`MoneyText`), timestamp, and cross-field
//! invariant before forwarding to administrator clients without mutating
//! `crates/finance-client`.

use super::{decimal, valid_currency};
use crate::accounts::contains_account_identifier;
use finance_client::{
    apis::{Error as ApiError, ResponseContent, configuration::Configuration, urlencode},
    models,
};
use serde::{
    Deserialize, Deserializer, Serialize, Serializer,
    de::{self, DeserializeOwned},
    ser,
};
use serde_json::{Value, json};
use std::collections::BTreeSet;

const MAX_AT_MS: i64 = 4_102_444_800_000;
const MAX_MISSING_FIELDS: usize = 16;
const MAX_FUNDING_MESSAGE_BYTES: usize = 240;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct EntityBrokerValuationView {
    pub freshness: String,
    pub complete: bool,
    pub missing_fields: Vec<String>,
    #[serde(default)]
    pub account_type: Option<String>,
    #[serde(default)]
    pub base_currency: Option<String>,
    #[serde(default)]
    pub as_of_ms: Option<i64>,
    pub max_age_ms: i64,
    #[serde(default)]
    pub net_liquidation: Option<String>,
    #[serde(default)]
    pub cash_balance: Option<String>,
    #[serde(default)]
    pub settled_cash: Option<String>,
    #[serde(default)]
    pub available_funds: Option<String>,
    #[serde(default)]
    pub excess_liquidity: Option<String>,
    #[serde(default)]
    pub unrealized_pnl: Option<String>,
    #[serde(default)]
    pub position_count: Option<u64>,
    #[serde(default)]
    pub open_order_count: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct EntityFundingVerificationView {
    pub status: String,
    pub verified: bool,
    #[serde(default)]
    pub reason: Option<String>,
    pub message: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct ReconciliationExtension {
    pub internal_tree_status: Option<String>,
    pub broker_reconciled: Option<bool>,
    pub broker_status: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct EntityValuationExtension {
    pub broker_valuation: Option<EntityBrokerValuationView>,
    pub initial_funding: Option<EntityFundingVerificationView>,
    pub reconciliation: ReconciliationExtension,
    pub live_grant_persistent: Option<bool>,
    pub live_grant_mode: Option<String>,
}

impl EntityValuationExtension {
    pub(super) fn is_persistent_live_grant(&self, entity: &models::EntityAccountView) -> bool {
        entity.environment == "live"
            && entity.live_authorized
            && self.live_grant_persistent == Some(true)
            && self.live_grant_mode.as_deref() == Some("persistent")
            && entity.live_grant_expires_ns.flatten().is_none()
    }
}

#[derive(Clone, Debug)]
pub(super) struct WireEntityAccountView {
    pub inner: models::EntityAccountView,
    pub extension: EntityValuationExtension,
}

#[derive(Clone, Debug)]
pub(super) struct WireSubAccountOverview {
    pub inner: models::SubAccountOverview,
    pub extensions: Vec<EntityValuationExtension>,
}

#[derive(Clone, Debug)]
pub(super) struct WireEntityAccountDetail {
    pub inner: models::EntityAccountDetail,
    pub entity_extension: EntityValuationExtension,
}

impl WireEntityAccountDetail {
    pub(super) fn into_entity_view(self) -> WireEntityAccountView {
        WireEntityAccountView {
            inner: *self.inner.entity,
            extension: self.entity_extension,
        }
    }
}

fn extract_entity_extension(raw: &mut Value) -> Result<EntityValuationExtension, String> {
    let Some(obj) = raw.as_object_mut() else {
        return Err("expected EntityAccountView JSON object".to_owned());
    };
    let broker_valuation = match obj.remove("broker_valuation") {
        Some(v) => Some(
            serde_json::from_value::<EntityBrokerValuationView>(v)
                .map_err(|e| format!("invalid broker_valuation: {e}"))?,
        ),
        None => None,
    };
    let initial_funding = match obj.remove("initial_funding") {
        Some(v) => Some(
            serde_json::from_value::<EntityFundingVerificationView>(v)
                .map_err(|e| format!("invalid initial_funding: {e}"))?,
        ),
        None => None,
    };
    let live_grant_persistent = match obj.remove("live_grant_persistent") {
        Some(v) => Some(
            serde_json::from_value::<bool>(v)
                .map_err(|e| format!("invalid live_grant_persistent: {e}"))?,
        ),
        None => None,
    };
    let live_grant_mode = match obj.remove("live_grant_mode") {
        Some(v) => Some(
            serde_json::from_value::<String>(v)
                .map_err(|e| format!("invalid live_grant_mode: {e}"))?,
        ),
        None => None,
    };
    let mut reconciliation = ReconciliationExtension::default();
    if let Some(rec_obj) = obj.get_mut("reconciliation").and_then(Value::as_object_mut) {
        if let Some(v) = rec_obj.remove("internal_tree_status") {
            reconciliation.internal_tree_status = Some(
                serde_json::from_value::<String>(v)
                    .map_err(|e| format!("invalid reconciliation.internal_tree_status: {e}"))?,
            );
        }
        if let Some(v) = rec_obj.remove("broker_reconciled") {
            reconciliation.broker_reconciled = Some(
                serde_json::from_value::<bool>(v)
                    .map_err(|e| format!("invalid reconciliation.broker_reconciled: {e}"))?,
            );
        }
        if let Some(v) = rec_obj.remove("broker_status") {
            reconciliation.broker_status = Some(
                serde_json::from_value::<String>(v)
                    .map_err(|e| format!("invalid reconciliation.broker_status: {e}"))?,
            );
        }
    }
    Ok(EntityValuationExtension {
        broker_valuation,
        initial_funding,
        reconciliation,
        live_grant_persistent,
        live_grant_mode,
    })
}

fn apply_entity_extension(val: &mut Value, ext: &EntityValuationExtension) -> Result<(), String> {
    let Some(obj) = val.as_object_mut() else {
        return Err("serialized EntityAccountView must be a JSON object".to_owned());
    };
    if let Some(bv) = &ext.broker_valuation {
        let bv_val = serde_json::to_value(bv).map_err(|e| e.to_string())?;
        obj.insert("broker_valuation".to_owned(), bv_val);
    }
    if let Some(ifv) = &ext.initial_funding {
        let ifv_val = serde_json::to_value(ifv).map_err(|e| e.to_string())?;
        obj.insert("initial_funding".to_owned(), ifv_val);
    }
    if let Some(persistent) = ext.live_grant_persistent {
        obj.insert("live_grant_persistent".to_owned(), json!(persistent));
    }
    if let Some(mode) = &ext.live_grant_mode {
        obj.insert("live_grant_mode".to_owned(), json!(mode));
    }
    if ext.reconciliation.internal_tree_status.is_some()
        || ext.reconciliation.broker_reconciled.is_some()
        || ext.reconciliation.broker_status.is_some()
    {
        let Some(rec_obj) = obj.get_mut("reconciliation").and_then(Value::as_object_mut) else {
            return Err("serialized reconciliation must be a JSON object".to_owned());
        };
        if let Some(status) = &ext.reconciliation.internal_tree_status {
            rec_obj.insert("internal_tree_status".to_owned(), json!(status));
        }
        if let Some(reconciled) = ext.reconciliation.broker_reconciled {
            rec_obj.insert("broker_reconciled".to_owned(), json!(reconciled));
        }
        if let Some(status) = &ext.reconciliation.broker_status {
            rec_obj.insert("broker_status".to_owned(), json!(status));
        }
    }
    Ok(())
}

impl<'de> Deserialize<'de> for WireEntityAccountView {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut raw = Value::deserialize(deserializer)?;
        let extension = extract_entity_extension(&mut raw).map_err(de::Error::custom)?;
        let inner: models::EntityAccountView =
            serde_json::from_value(raw).map_err(de::Error::custom)?;
        Ok(Self { inner, extension })
    }
}

impl Serialize for WireEntityAccountView {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut val = serde_json::to_value(&self.inner).map_err(ser::Error::custom)?;
        apply_entity_extension(&mut val, &self.extension).map_err(ser::Error::custom)?;
        val.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for WireSubAccountOverview {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut raw = Value::deserialize(deserializer)?;
        let mut extensions = Vec::new();
        if let Some(entities) = raw.get_mut("entities").and_then(Value::as_array_mut) {
            extensions.reserve(entities.len());
            for elem in entities.iter_mut() {
                extensions.push(extract_entity_extension(elem).map_err(de::Error::custom)?);
            }
        }
        let inner: models::SubAccountOverview =
            serde_json::from_value(raw).map_err(de::Error::custom)?;
        if extensions.len() != inner.entities.len() {
            return Err(de::Error::custom("mismatched subaccount entity extensions"));
        }
        Ok(Self { inner, extensions })
    }
}

impl Serialize for WireSubAccountOverview {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut val = serde_json::to_value(&self.inner).map_err(ser::Error::custom)?;
        if let Some(entities) = val.get_mut("entities").and_then(Value::as_array_mut) {
            if entities.len() != self.extensions.len() {
                return Err(ser::Error::custom(
                    "mismatched subaccount entity extensions",
                ));
            }
            for (elem, ext) in entities.iter_mut().zip(&self.extensions) {
                apply_entity_extension(elem, ext).map_err(ser::Error::custom)?;
            }
        }
        val.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for WireEntityAccountDetail {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut raw = Value::deserialize(deserializer)?;
        let entity_extension = match raw.get_mut("entity") {
            Some(entity_val) => extract_entity_extension(entity_val).map_err(de::Error::custom)?,
            None => return Err(de::Error::custom("missing entity field")),
        };
        let inner: models::EntityAccountDetail =
            serde_json::from_value(raw).map_err(de::Error::custom)?;
        Ok(Self {
            inner,
            entity_extension,
        })
    }
}

impl Serialize for WireEntityAccountDetail {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut val = serde_json::to_value(&self.inner).map_err(ser::Error::custom)?;
        let Some(entity_val) = val.get_mut("entity") else {
            return Err(ser::Error::custom("missing serialized entity field"));
        };
        apply_entity_extension(entity_val, &self.entity_extension).map_err(ser::Error::custom)?;
        val.serialize(serializer)
    }
}

// --- Upstream HTTP Helpers (matching generated accounts_subaccounts_api wire behavior) ---

async fn execute_json<T: DeserializeOwned>(
    cfg: &Configuration,
    mut req_builder: reqwest::RequestBuilder,
) -> Result<T, ApiError<()>> {
    if let Some(ref user_agent) = cfg.user_agent {
        req_builder = req_builder.header(reqwest::header::USER_AGENT, user_agent.clone());
    }
    let req = req_builder.build()?;
    let resp = cfg.client.execute(req).await?;
    let status = resp.status();
    let content_type = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/octet-stream")
        .to_owned();
    let is_json = content_type.starts_with("application") && content_type.contains("json");
    if !status.is_client_error() && !status.is_server_error() {
        let content = resp.text().await?;
        if is_json {
            serde_json::from_str(&content).map_err(ApiError::from)
        } else {
            Err(ApiError::from(<serde_json::Error as de::Error>::custom(
                format!(
                    "Received `{content_type}` content type response that cannot be decoded as JSON"
                ),
            )))
        }
    } else {
        let content = resp.text().await?;
        Err(ApiError::ResponseError(ResponseContent {
            status,
            content,
            entity: None,
        }))
    }
}

pub(super) async fn fetch_overview_raw(
    cfg: &Configuration,
    account: Option<&str>,
    environment: Option<&str>,
) -> Result<WireSubAccountOverview, ApiError<()>> {
    let uri_str = format!("{}/api/v1/accounts/subaccounts", cfg.base_path);
    let mut req_builder = cfg.client.request(reqwest::Method::GET, &uri_str);
    if let Some(acc) = account {
        req_builder = req_builder.query(&[("account", acc)]);
    }
    if let Some(env) = environment {
        req_builder = req_builder.query(&[("environment", env)]);
    }
    execute_json(cfg, req_builder).await
}

pub(super) async fn fetch_detail_raw(
    cfg: &Configuration,
    account_id: &str,
    daily_sub_account_id: Option<&str>,
    daily_after: Option<&str>,
    daily_limit: Option<u32>,
) -> Result<WireEntityAccountDetail, ApiError<()>> {
    let uri_str = format!(
        "{}/api/v1/accounts/subaccounts/{account_id}",
        cfg.base_path,
        account_id = urlencode(account_id)
    );
    let mut req_builder = cfg.client.request(reqwest::Method::GET, &uri_str);
    if let Some(sub) = daily_sub_account_id {
        req_builder = req_builder.query(&[("daily_sub_account_id", sub)]);
    }
    if let Some(after) = daily_after {
        req_builder = req_builder.query(&[("daily_after", after)]);
    }
    if let Some(limit) = daily_limit {
        let limit_str = limit.to_string();
        req_builder = req_builder.query(&[("daily_limit", limit_str.as_str())]);
    }
    execute_json(cfg, req_builder).await
}

pub(super) async fn post_allocate_raw(
    cfg: &Configuration,
    account_id: &str,
    body: models::SubAccountAllocationRequest,
) -> Result<WireEntityAccountView, ApiError<()>> {
    let uri_str = format!(
        "{}/api/v1/accounts/subaccounts/{account_id}/allocations",
        cfg.base_path,
        account_id = urlencode(account_id)
    );
    let req_builder = cfg
        .client
        .request(reqwest::Method::POST, &uri_str)
        .json(&body);
    execute_json(cfg, req_builder).await
}

fn is_false(v: &bool) -> bool {
    !*v
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct UpstreamLiveGrantSpec {
    pub operator: String,
    pub issued_ns: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ttl_ns: Option<i64>,
    // Omit when false so older Finance binaries with deny_unknown_fields remain compatible.
    #[serde(skip_serializing_if = "is_false")]
    pub persistent: bool,
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct UpstreamSetExecutionModeRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sub_account_id: Option<String>,
    pub mode: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub live_grant: Option<UpstreamLiveGrantSpec>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub strategy_version_ref: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub strategy_digest: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub binding_revision: Option<u32>,
}

pub(super) async fn post_execution_mode_raw(
    cfg: &Configuration,
    account_id: &str,
    body: UpstreamSetExecutionModeRequest,
) -> Result<WireEntityAccountView, ApiError<()>> {
    let uri_str = format!(
        "{}/api/v1/execution/subaccounts/{account_id}/mode",
        cfg.base_path,
        account_id = urlencode(account_id)
    );
    let req_builder = cfg
        .client
        .request(reqwest::Method::POST, &uri_str)
        .json(&body);
    execute_json(cfg, req_builder).await
}

// --- Deep Validation for Optional Broker Valuation, Initial Funding & Dual Reconciliation ---

fn valid_missing_field_name(s: &str) -> bool {
    (1..=48).contains(&s.len())
        && s.as_bytes()[0].is_ascii_lowercase()
        && s.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
        && !contains_account_identifier(s)
}

fn valid_funding_reason(s: &str) -> bool {
    (1..=64).contains(&s.len())
        && s.as_bytes()[0].is_ascii_lowercase()
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        && !contains_account_identifier(s)
}

fn valid_funding_message(s: &str) -> bool {
    if !(1..=MAX_FUNDING_MESSAGE_BYTES).contains(&s.len())
        || s.trim() != s
        || s.chars().any(char::is_control)
        || contains_account_identifier(s)
    {
        return false;
    }
    let lower = s.to_ascii_lowercase();
    ![
        "password",
        "passwd",
        "secret",
        "private_key",
        "bearer",
        "cookie",
        "ib_password",
    ]
    .iter()
    .any(|forbidden| lower.contains(forbidden))
}

fn validate_broker_valuation(bv: &EntityBrokerValuationView) -> bool {
    if !matches!(bv.freshness.as_str(), "fresh" | "stale" | "missing") || bv.max_age_ms <= 0 {
        return false;
    }
    let as_of_ok = match bv.freshness.as_str() {
        "missing" => bv.as_of_ms.is_none(),
        "fresh" | "stale" => bv.as_of_ms.is_some_and(|ms| (0..=MAX_AT_MS).contains(&ms)),
        _ => false,
    };
    if !as_of_ok {
        return false;
    }
    if !bv
        .account_type
        .as_deref()
        .is_none_or(|t| matches!(t, "cash" | "margin"))
        || !bv.base_currency.as_deref().is_none_or(valid_currency)
        || !bv.net_liquidation.as_deref().is_none_or(decimal)
        || !bv.cash_balance.as_deref().is_none_or(decimal)
        || !bv.settled_cash.as_deref().is_none_or(decimal)
        || !bv.available_funds.as_deref().is_none_or(decimal)
        || !bv.excess_liquidity.as_deref().is_none_or(decimal)
        || !bv.unrealized_pnl.as_deref().is_none_or(decimal)
    {
        return false;
    }
    if bv.missing_fields.len() > MAX_MISSING_FIELDS {
        return false;
    }
    let mut seen = BTreeSet::new();
    for field in &bv.missing_fields {
        if !valid_missing_field_name(field) || !seen.insert(field.as_str()) {
            return false;
        }
        let field_present = match field.as_str() {
            "account_type" => bv.account_type.is_some(),
            "base_currency" => bv.base_currency.is_some(),
            "as_of_ms" => bv.as_of_ms.is_some(),
            "net_liquidation" => bv.net_liquidation.is_some(),
            "cash_balance" => bv.cash_balance.is_some(),
            "settled_cash" => bv.settled_cash.is_some(),
            "available_funds" => bv.available_funds.is_some(),
            "excess_liquidity" => bv.excess_liquidity.is_some(),
            "unrealized_pnl" => bv.unrealized_pnl.is_some(),
            "position_count" => bv.position_count.is_some(),
            "open_order_count" => bv.open_order_count.is_some(),
            _ => false,
        };
        if field_present {
            return false;
        }
    }
    if bv.freshness == "missing"
        && (bv.complete
            || bv.as_of_ms.is_some()
            || bv.net_liquidation.is_some()
            || bv.cash_balance.is_some()
            || bv.settled_cash.is_some()
            || bv.available_funds.is_some()
            || bv.excess_liquidity.is_some()
            || bv.unrealized_pnl.is_some()
            || bv.position_count.is_some()
            || bv.open_order_count.is_some())
    {
        return false;
    }
    let core_present = bv.account_type.is_some()
        && bv.base_currency.is_some()
        && bv.net_liquidation.is_some()
        && bv.cash_balance.is_some()
        && bv.available_funds.is_some()
        && bv.excess_liquidity.is_some();
    bv.complete == (bv.as_of_ms.is_some() && core_present && bv.missing_fields.is_empty())
}

fn validate_initial_funding(ifv: &EntityFundingVerificationView) -> bool {
    let status_matches = match ifv.status.as_str() {
        "verified" => ifv.verified && ifv.reason.is_none(),
        "unverified" => !ifv.verified && ifv.reason.as_deref().is_some_and(valid_funding_reason),
        _ => false,
    };
    status_matches && valid_funding_message(&ifv.message)
}

fn validate_live_grant_extension(
    entity: &models::EntityAccountView,
    ext: &EntityValuationExtension,
) -> bool {
    let (has_persistent, has_mode) = (
        ext.live_grant_persistent.is_some(),
        ext.live_grant_mode.is_some(),
    );
    if !has_persistent && !has_mode {
        return true;
    }
    let (Some(persistent), Some(mode)) =
        (ext.live_grant_persistent, ext.live_grant_mode.as_deref())
    else {
        return false;
    };
    let expires = entity.live_grant_expires_ns.flatten();
    match mode {
        "persistent" => {
            entity.environment == "live"
                && persistent
                && entity.live_authorized
                && expires.is_none()
        }
        "temporary" => {
            entity.environment == "live"
                && !persistent
                && entity.live_authorized
                && expires.is_some_and(|ns| ns > 0)
        }
        "none" => !persistent && !entity.live_authorized && expires.is_none(),
        _ => false,
    }
}

pub(super) fn validate_entity_extension(
    entity: &models::EntityAccountView,
    ext: &EntityValuationExtension,
) -> bool {
    if !validate_live_grant_extension(entity, ext) {
        return false;
    }

    let has_bv = ext.broker_valuation.is_some();
    let has_if = ext.initial_funding.is_some();
    let has_its = ext.reconciliation.internal_tree_status.is_some();
    let has_br = ext.reconciliation.broker_reconciled.is_some();
    let has_bs = ext.reconciliation.broker_status.is_some();

    // Backward-compatible with baseline Finance binaries that predate broker valuation.
    if !has_bv && !has_if && !has_its && !has_br && !has_bs {
        return true;
    }
    let (
        Some(bv),
        Some(ifv),
        Some(internal_tree_status),
        Some(broker_reconciled),
        Some(broker_status),
    ) = (
        ext.broker_valuation.as_ref(),
        ext.initial_funding.as_ref(),
        ext.reconciliation.internal_tree_status.as_deref(),
        ext.reconciliation.broker_reconciled,
        ext.reconciliation.broker_status.as_deref(),
    )
    else {
        return false;
    };

    if !validate_broker_valuation(bv) || !validate_initial_funding(ifv) {
        return false;
    }

    let expected_tree_status = if !entity.reconciliation.invariant_holds {
        "imbalanced"
    } else if !ifv.verified {
        "zero_capital_placeholder"
    } else {
        "balanced"
    };
    if internal_tree_status != expected_tree_status {
        return false;
    }

    if !matches!(
        broker_status,
        "reconciled"
            | "unverified_funding"
            | "pending_broker_snapshot"
            | "stale_broker_snapshot"
            | "discrepancy"
            | "quarantined"
    ) {
        return false;
    }
    if broker_reconciled != (broker_status == "reconciled") {
        return false;
    }

    if entity.reconciliation.external_quarantined
        || !entity.reconciliation.quarantined_symbols.is_empty()
    {
        return !broker_reconciled && broker_status == "quarantined";
    }
    if !ifv.verified {
        return !broker_reconciled && broker_status == "unverified_funding";
    }
    if !entity.reconciliation.clean || !entity.reconciliation.invariant_holds {
        return !broker_reconciled && broker_status == "discrepancy";
    }
    if bv.freshness == "stale" {
        return !broker_reconciled && broker_status == "stale_broker_snapshot";
    }
    true
}

// --- OpenAPI Registration ---

pub(super) fn register_openapi_schemas(spec: &mut Value) {
    let schemas = spec["components"]["schemas"]
        .as_object_mut()
        .expect("OpenAPI schemas");

    let maybe_money = || {
        json!({
            "oneOf": [
                {"type": "null"},
                {"$ref": "#/components/schemas/MoneyText"}
            ]
        })
    };

    schemas
        .entry("EntityBrokerValuationView".to_owned())
        .or_insert_with(|| {
            json!({
                "additionalProperties": false,
                "properties": {
                    "account_type": {"type": ["string", "null"]},
                    "as_of_ms": {"format": "int64", "type": ["integer", "null"]},
                    "available_funds": maybe_money(),
                    "base_currency": {"type": ["string", "null"]},
                    "cash_balance": maybe_money(),
                    "complete": {"type": "boolean"},
                    "excess_liquidity": maybe_money(),
                    "freshness": {
                        "enum": ["fresh", "stale", "missing"],
                        "type": "string"
                    },
                    "max_age_ms": {"format": "int64", "type": "integer"},
                    "missing_fields": {
                        "items": {"type": "string"},
                        "type": "array"
                    },
                    "net_liquidation": maybe_money(),
                    "open_order_count": {
                        "format": "int64",
                        "minimum": 0,
                        "type": ["integer", "null"]
                    },
                    "position_count": {
                        "format": "int64",
                        "minimum": 0,
                        "type": ["integer", "null"]
                    },
                    "settled_cash": maybe_money(),
                    "unrealized_pnl": maybe_money()
                },
                "required": ["freshness", "complete", "missing_fields", "max_age_ms"],
                "type": "object"
            })
        });

    schemas
        .entry("EntityFundingVerificationView".to_owned())
        .or_insert_with(|| {
            json!({
                "additionalProperties": false,
                "properties": {
                    "message": {"type": "string"},
                    "reason": {"type": ["string", "null"]},
                    "status": {
                        "enum": ["verified", "unverified"],
                        "type": "string"
                    },
                    "verified": {"type": "boolean"}
                },
                "required": ["status", "verified", "message"],
                "type": "object"
            })
        });

    if let Some(props) = schemas
        .get_mut("EntityAccountView")
        .and_then(|s| s.get_mut("properties"))
        .and_then(Value::as_object_mut)
    {
        props
            .entry("broker_valuation".to_owned())
            .or_insert_with(|| json!({"$ref": "#/components/schemas/EntityBrokerValuationView"}));
        props.entry("initial_funding".to_owned()).or_insert_with(
            || json!({"$ref": "#/components/schemas/EntityFundingVerificationView"}),
        );
        props
            .entry("live_grant_persistent".to_owned())
            .or_insert_with(|| json!({"type": "boolean"}));
        props
            .entry("live_grant_mode".to_owned())
            .or_insert_with(|| {
                json!({
                    "enum": ["none", "temporary", "persistent"],
                    "type": "string"
                })
            });
    }

    if let Some(props) = schemas
        .get_mut("EntityReconciliationView")
        .and_then(|s| s.get_mut("properties"))
        .and_then(Value::as_object_mut)
    {
        props
            .entry("internal_tree_status".to_owned())
            .or_insert_with(|| {
                json!({
                    "enum": ["balanced", "zero_capital_placeholder", "imbalanced"],
                    "type": "string"
                })
            });
        props
            .entry("broker_reconciled".to_owned())
            .or_insert_with(|| json!({"type": "boolean"}));
        props.entry("broker_status".to_owned()).or_insert_with(|| {
            json!({
                "enum": [
                    "reconciled",
                    "unverified_funding",
                    "pending_broker_snapshot",
                    "stale_broker_snapshot",
                    "discrepancy",
                    "quarantined"
                ],
                "type": "string"
            })
        });
    }
}

#[cfg(test)]
#[path = "valuation_tests.rs"]
mod tests;
