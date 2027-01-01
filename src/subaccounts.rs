//! Administrator-only multi-account and virtual sub-account capital allocation,
//! parent-child two-tier risk binding, 5-bucket attribution, Paper + Live
//! reconciliation, explicit confirmation-gated execution mode control, safe
//! strategy-switch handoff, and 3-tier `stop_new_orders` fences.
//!
//! Every monetary amount, allocation ratio, share quantity, price, fee, PnL,
//! and risk bound uses exact decimal text (`PortfolioDecimal` / `MoneyText`) or
//! exact integers — zero `f32`/`f64`. All write intents and outcomes are
//! recorded in the append-only `app.subaccount_execution_audit` PostgreSQL
//! table using runtime `sqlx::query` calls. The administrator read of that
//! ledger (`audit.rs`) uses one compile-time checked query kept in `.sqlx/`.

use crate::{
    AppState, ErrorBody,
    accounts::{alias, decimal, name},
    api_error,
    database::is_timeout,
    finance::Fault,
    portfolio::PortfolioDecimal,
};
use axum::{
    Json, Router,
    body::Bytes,
    extract::{
        Path, Query, RawQuery, State,
        rejection::{BytesRejection, PathRejection, QueryRejection},
    },
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use chrono::Utc;
use finance_client::{apis::accounts_subaccounts_api as sub_api, models};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{Connection, Postgres, pool::PoolConnection};
use std::collections::{BTreeMap, HashMap};
use utoipa::{IntoParams, OpenApi, ToSchema};
use uuid::Uuid;

mod audit;
mod daily;
#[cfg(test)]
mod persistent_auth_tests;
mod valuation;
pub(crate) use audit::AUDIT;
use valuation::{
    EntityValuationExtension, UpstreamLiveGrantSpec, UpstreamSetExecutionModeRequest,
    WireEntityAccountDetail, WireEntityAccountView, WireSubAccountOverview,
};

pub(crate) const OVERVIEW: &str = "/api/v1/accounts/subaccounts";
pub(crate) const DETAIL: &str = "/api/v1/accounts/subaccounts/{account_id}";
pub(crate) const ALLOCATIONS: &str = "/api/v1/accounts/subaccounts/{account_id}/allocations";
pub(crate) const BINDINGS: &str = "/api/v1/accounts/subaccounts/{account_id}/bindings";
pub(crate) const EXECUTION_MODE: &str = "/api/v1/execution/subaccounts/{account_id}/mode";
pub(crate) const STRATEGY_SWITCH: &str =
    "/api/v1/execution/subaccounts/{account_id}/strategy-switch";
pub(crate) const STOP_NEW_ORDERS: &str = "/api/v1/execution/stop-new-orders";

pub(crate) const WRITE_TIMEOUT_HINT: &str = "Sub-account write outcome unknown; read /api/v1/accounts/subaccounts/{account_id} (or /api/v1/accounts/subaccounts) to verify current state before retrying with the same Idempotency-Key";

const MAX_CONTROL_BODY: usize = 65_536;
const MAX_SUBACCOUNTS_PER_REQUEST: usize = 64;
const MAX_LIVE_TTL_NS: i64 = 8 * 3600 * 1_000_000_000;

pub(crate) fn is_read_route(path: &str) -> bool {
    matches!(path, OVERVIEW | DETAIL | AUDIT)
}

pub(crate) fn is_write_route(path: &str) -> bool {
    matches!(
        path,
        ALLOCATIONS | BINDINGS | EXECUTION_MODE | STRATEGY_SWITCH | STOP_NEW_ORDERS
    )
}

pub(crate) fn is_private(path: &str) -> bool {
    is_read_route(path) || is_write_route(path)
}

pub(crate) fn account_routes() -> Router<AppState> {
    Router::new()
        .route(OVERVIEW, get(overview))
        .route(AUDIT, get(audit::audit))
        .route(DETAIL, get(detail))
        .route(ALLOCATIONS, post(allocate))
        .route(BINDINGS, post(bind))
}

pub(crate) fn execution_routes() -> Router<AppState> {
    Router::new()
        .route(EXECUTION_MODE, post(set_execution_mode))
        .route(STRATEGY_SWITCH, post(strategy_switch))
        .route(STOP_NEW_ORDERS, post(stop_new_orders))
}

// --- Exact Decimal & Identifier Helpers (Zero Float) ---

fn canonical_decimal(raw: &str) -> Option<String> {
    if !decimal(raw) {
        return None;
    }
    let (neg, body) = match raw.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, raw),
    };
    let (int_part, frac_part) = body.split_once('.').unwrap_or((body, ""));
    let trimmed_frac = frac_part.trim_end_matches('0');
    if int_part == "0" && trimmed_frac.is_empty() {
        return Some("0".to_owned());
    }
    let sign = if neg { "-" } else { "" };
    if trimmed_frac.is_empty() {
        Some(format!("{sign}{int_part}"))
    } else {
        Some(format!("{sign}{int_part}.{trimmed_frac}"))
    }
}

fn same_decimal(a: &str, b: &str) -> bool {
    match (canonical_decimal(a), canonical_decimal(b)) {
        (Some(ca), Some(cb)) => ca == cb,
        _ => false,
    }
}

fn is_non_negative_decimal(raw: &str) -> bool {
    canonical_decimal(raw).is_some_and(|c| !c.starts_with('-'))
}

fn is_positive_decimal(raw: &str) -> bool {
    canonical_decimal(raw).is_some_and(|c| c != "0" && !c.starts_with('-'))
}

fn valid_hex64(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn valid_ref_token(s: &str) -> bool {
    (1..=79).contains(&s.len())
        && s.as_bytes()[0].is_ascii_alphanumeric()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_./:@-".contains(&b))
        && name(s)
}

fn valid_profile_id(s: &str) -> bool {
    (1..=64).contains(&s.len())
        && s.as_bytes()[0].is_ascii_lowercase()
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_.-".contains(&b))
        && valid_ref_token(s)
}

pub(crate) fn valid_strategy_id(s: &str) -> bool {
    (1..=79).contains(&s.len())
        && s.as_bytes()[0].is_ascii_lowercase()
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_.-".contains(&b))
        && valid_ref_token(s)
}

pub(crate) fn valid_strategy_version(s: &str) -> bool {
    (1..=32).contains(&s.len())
        && s.as_bytes()[0].is_ascii_alphanumeric()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
        && valid_ref_token(s)
}

// A reference contains two separately validated fields plus the literal "@v".
// Historical opaque labels remain subject to the original 79-byte guard.
fn valid_strategy_ref(s: &str) -> bool {
    match s.split_once("@v") {
        Some((id, version)) => valid_strategy_id(id) && valid_strategy_version(version),
        None => valid_ref_token(s),
    }
}

fn valid_grant_ref(s: &str) -> bool {
    if !valid_ref_token(s) {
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

fn valid_currency(s: &str) -> bool {
    (2..=15).contains(&s.len())
        && s.as_bytes()[0].is_ascii_uppercase()
        && s.bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
}

fn valid_symbol(s: &str) -> bool {
    (1..=48).contains(&s.len())
        && s.as_bytes()[0].is_ascii_alphanumeric()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_./:- ".contains(&b))
        && name(s)
}

fn valid_slug_reason(s: &str) -> bool {
    (1..=120).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_./:@,- ".contains(&b))
        && name(s.trim())
}

fn opt_double_str(v: &Option<Option<String>>) -> Option<&str> {
    v.as_ref().and_then(|inner| inner.as_deref())
}

fn opt_double_decimal_ok(v: &Option<Option<String>>) -> bool {
    opt_double_str(v).is_none_or(decimal)
}

// --- Deep Upstream Response Validation ---

fn validate_stop_fence(f: &models::StopFenceView) -> bool {
    let scope_ok = match f.scope.as_str() {
        "global" => f.account_id.is_empty() && f.sub_account_id.is_empty(),
        "entity" => alias(&f.account_id) && f.sub_account_id.is_empty(),
        "sub_account" => alias(&f.account_id) && alias(&f.sub_account_id),
        _ => false,
    };
    scope_ok && valid_ref_token(&f.operator) && valid_ref_token(&f.reason) && f.triggered_at_ns >= 0
}

fn validate_bound_risk_profile(p: &models::BoundRiskProfileView) -> bool {
    valid_profile_id(&p.risk_profile_id)
        && p.version >= 1
        && valid_hex64(&p.digest)
        && is_positive_decimal(&p.max_order_notional)
        && is_positive_decimal(&p.max_gross_exposure)
        && is_non_negative_decimal(&p.max_daily_buy_notional)
        && is_non_negative_decimal(&p.max_daily_loss)
        && is_positive_decimal(&p.max_drawdown_bps)
        && p.max_quote_age_ns > 0
        && p.max_signal_age_ns > 0
        && opt_double_str(&p.max_symbol_notional).is_none_or(is_positive_decimal)
        && opt_double_str(&p.max_symbol_weight).is_none_or(is_positive_decimal)
}

fn validate_risk_utilization(u: &models::RiskUtilizationView) -> bool {
    is_non_negative_decimal(&u.daily_buy_notional_used)
        && is_non_negative_decimal(&u.gross_exposure)
        && opt_double_decimal_ok(&u.max_daily_buy_notional)
        && opt_double_decimal_ok(&u.max_gross_exposure)
        && opt_double_decimal_ok(&u.current_drawdown_bps)
        && opt_double_decimal_ok(&u.max_drawdown_bps)
}

// Mirror Finance ScaledDec::quote_amount. All three operands retain their
// full precision until the signed division at the 32-place reporting boundary.
fn matches_mark(qty: &str, price: &str, multiple: &str, amount: &str) -> bool {
    use crate::market_types::scaled_amount;
    use num_bigint_dig::BigInt;
    let [Some(q), Some(p), Some(m), Some(a)] = [qty, price, multiple, amount].map(scaled_amount)
    else {
        return false;
    };
    let one = BigInt::from(10_u128.pow(32));
    let scale = &one * &one;
    (q * p * m) / scale == a
}

fn validate_holding(h: &models::SubAccountHoldingView) -> bool {
    let unit = opt_double_str(&h.quantity_unit);
    let multiple = opt_double_str(&h.multiplier);
    let marked = opt_double_str(&h.mark_amount);
    if unit.is_some() || multiple.is_some() || marked.is_some() {
        let expected = match h.asset.as_str() {
            "stock" | "etf" => Some("share"),
            "option" | "future" | "fop" => Some("contract"),
            _ => None,
        };
        if unit != expected
            || !multiple.is_some_and(is_positive_decimal)
            || unit == Some("share") && multiple.is_none_or(|m| !same_decimal(m, "1"))
            || unit == Some("contract")
                && canonical_decimal(&h.quantity).is_none_or(|s| s.contains('.'))
            || marked.is_some() != opt_double_str(&h.mark_price).is_some()
            || marked
                .zip(opt_double_str(&h.mark_price))
                .is_some_and(|(a, p)| !multiple.is_some_and(|m| matches_mark(&h.quantity, p, m, a)))
            || !opt_double_decimal_ok(&h.mark_amount)
            || matches!(h.asset.as_str(), "future" | "fop")
                && opt_double_str(&h.market_value).is_some()
            || opt_double_str(&h.market_value)
                .is_some_and(|mv| !marked.is_some_and(|v| same_decimal(v, mv)))
        {
            return false;
        }
    }
    valid_symbol(&h.symbol)
        && valid_ref_token(&h.asset)
        && valid_currency(&h.currency)
        && decimal(&h.quantity)
        && decimal(&h.cost_basis)
        && opt_double_decimal_ok(&h.mark_price)
        && opt_double_decimal_ok(&h.market_value)
        && opt_double_decimal_ok(&h.unrealized_pnl)
}

fn validate_virtual_subaccount(sub: &models::VirtualSubAccountView) -> bool {
    alias(&sub.sub_account_id)
        && is_non_negative_decimal(&sub.allocated_capital)
        && decimal(&sub.available_cash)
        && is_non_negative_decimal(&sub.reserved_cash)
        && decimal(&sub.cost_basis)
        && opt_double_decimal_ok(&sub.equity)
        && is_non_negative_decimal(&sub.equity_peak)
        && decimal(&sub.realized_pnl)
        && opt_double_decimal_ok(&sub.unrealized_pnl)
        && is_non_negative_decimal(&sub.fees_paid)
        && matches!(
            sub.execution_mode.as_str(),
            "disabled" | "signal_only" | "execution_enabled" | "pausing_old_binding"
        )
        && matches!(
            sub.switch_state.as_str(),
            "steady" | "pausing_old_binding" | "awaiting_handoff"
        )
        && sub.binding_revision >= 1
        && opt_double_str(&sub.strategy_version_ref).is_none_or(valid_strategy_ref)
        && opt_double_str(&sub.strategy_digest).is_none_or(valid_hex64)
        && opt_double_str(&sub.pending_strategy_ref).is_none_or(valid_strategy_ref)
        && opt_double_str(&sub.pending_strategy_digest)
            .is_none_or(|d| valid_hex64(d) && opt_double_str(&sub.pending_strategy_ref).is_some())
        && opt_double_str(&sub.legacy_strategy_ref).is_none_or(valid_strategy_ref)
        && sub
            .legacy_positions
            .iter()
            .all(|(sym, qty)| valid_symbol(sym) && decimal(qty))
        && sub
            .risk_profile
            .as_ref()
            .and_then(|inner| inner.as_deref())
            .is_none_or(validate_bound_risk_profile)
        && validate_risk_utilization(&sub.risk_utilization)
        && sub
            .latest_signal
            .as_ref()
            .and_then(|inner| inner.as_deref())
            .is_none_or(|sig| {
                valid_ref_token(&sig.cycle_id)
                    && valid_symbol(&sig.symbol)
                    && opt_double_decimal_ok(&sig.reference_price)
            })
        && sub.block_reasons.iter().all(|r| valid_slug_reason(r))
        && sub.positions.iter().all(validate_holding)
}

fn validate_reconciliation(rec: &models::EntityReconciliationView) -> bool {
    opt_double_str(&rec.reason).is_none_or(valid_slug_reason)
        && rec.quarantined_symbols.iter().all(|s| valid_symbol(s))
        && decimal(&rec.external_unassigned_cash)
        && decimal(&rec.external_unassigned_cost_basis)
        && rec
            .external_unassigned_positions
            .iter()
            .all(|(sym, qty)| valid_symbol(sym) && decimal(qty))
}

fn validate_entity_view(entity: &models::EntityAccountView) -> bool {
    let mut seen = std::collections::BTreeSet::new();
    alias(&entity.account_id)
        && matches!(entity.environment.as_str(), "simulate" | "paper" | "live")
        && valid_currency(&entity.currency)
        && valid_ref_token(&entity.portfolio_mode)
        && valid_ref_token(&entity.connection.venue)
        && valid_ref_token(&entity.connection.state)
        && opt_double_str(&entity.connection.preflight_digest).is_none_or(valid_hex64)
        && is_non_negative_decimal(&entity.verified_capital)
        && is_non_negative_decimal(&entity.allocated_capital)
        && decimal(&entity.unallocated_cash)
        && decimal(&entity.entity_cash)
        && is_non_negative_decimal(&entity.reserved_cash)
        && decimal(&entity.cost_basis)
        && opt_double_decimal_ok(&entity.equity)
        && is_non_negative_decimal(&entity.equity_peak)
        && decimal(&entity.realized_pnl)
        && opt_double_decimal_ok(&entity.unrealized_pnl)
        && is_non_negative_decimal(&entity.fees_paid)
        && matches!(
            entity.execution_mode.as_str(),
            "disabled" | "signal_only" | "execution_enabled"
        )
        && entity.block_reasons.iter().all(|r| valid_slug_reason(r))
        && entity
            .risk_profile
            .as_ref()
            .and_then(|inner| inner.as_deref())
            .is_none_or(validate_bound_risk_profile)
        && validate_risk_utilization(&entity.risk_utilization)
        && validate_reconciliation(&entity.reconciliation)
        && entity.active_fences.iter().all(validate_stop_fence)
        && entity
            .sub_accounts
            .iter()
            .all(|sub| seen.insert(&sub.sub_account_id) && validate_virtual_subaccount(sub))
}

fn validate_open_reservation(r: &models::OpenReservationView) -> bool {
    valid_ref_token(&r.tracking_id)
        && alias(&r.account_id)
        && alias(&r.sub_account_id)
        && valid_symbol(&r.symbol)
        && matches!(r.side.as_str(), "buy" | "sell")
        && r.quantity >= 0
        && r.filled_quantity >= 0
        && decimal(&r.limit_price)
        && is_non_negative_decimal(&r.reserved_cash)
        && valid_ref_token(&r.status)
}

fn validate_coordinated_order(o: &models::CoordinatedOrderView) -> bool {
    valid_ref_token(&o.parent_tracking_id)
        && valid_ref_token(&o.cycle_id)
        && valid_symbol(&o.symbol)
        && matches!(o.side.as_str(), "buy" | "sell")
        && o.total_quantity >= 0
        && o.filled_quantity >= 0
        && decimal(&o.limit_price)
        && valid_ref_token(&o.status)
        && opt_double_str(&o.broker_order_id).is_none_or(valid_ref_token)
        && is_non_negative_decimal(&o.total_broker_fee)
        && o.children.iter().all(|c| {
            alias(&c.sub_account_id)
                && valid_ref_token(&c.child_tracking_id)
                && c.requested_quantity >= 0
                && c.filled_quantity >= 0
                && is_non_negative_decimal(&c.apportioned_fee)
                && opt_double_str(&c.strategy_version_ref).is_none_or(valid_strategy_ref)
        })
}

fn validate_apportioned_fill(f: &models::ApportionedFillView) -> bool {
    valid_ref_token(&f.broker_fill_id)
        && opt_double_str(&f.parent_tracking_id).is_none_or(valid_ref_token)
        && valid_symbol(&f.symbol)
        && matches!(f.side.as_str(), "buy" | "sell")
        && f.filled_quantity >= 0
        && decimal(&f.fill_price)
        && opt_double_decimal_ok(&f.broker_fee)
        && valid_ref_token(&f.fee_status)
        && opt_double_decimal_ok(&f.fee_quantum)
        && valid_ref_token(&f.attribution_source)
        && f.allocations.iter().all(|a| {
            alias(&a.sub_account_id)
                && valid_ref_token(&a.child_tracking_id)
                && a.filled_shares >= 0
                && is_non_negative_decimal(&a.apportioned_fee)
        })
}

fn validate_attribution_bucket(
    b: &models::AttributionBucketView,
    expected_name: &str,
    must_be_hypothetical: bool,
) -> bool {
    if b.venue_bucket != expected_name {
        return false;
    }
    match b.completeness_status.as_str() {
        // "hypothetical" is the older wire spelling. Neither spelling is
        // meaningful for an actual or simulated fill.
        "hypothetical_unfilled" | "hypothetical" if must_be_hypothetical => {}
        "complete" | "empty" if !must_be_hypothetical && b.unknown_reasons.is_empty() => {}
        "unknown"
            if !b.unknown_reasons.is_empty() && opt_double_str(&b.net_realized_pnl).is_none() => {}
        _ => return false,
    }
    if must_be_hypothetical
        && (b.counts_toward_realized_pnl
            || opt_double_str(&b.net_realized_pnl).is_some()
            || b.filled_event_count != 0
            || b.total_filled_shares_abs != 0)
    {
        // Unfilled / hypothetical signals MUST NEVER be counted as realized return.
        return false;
    }
    b.unknown_reasons.iter().all(|r| valid_slug_reason(r))
        && opt_double_decimal_ok(&b.known_fees)
        && opt_double_decimal_ok(&b.net_realized_pnl)
        && opt_double_decimal_ok(&b.unrealized_pnl)
}

fn validate_overview(
    overview: &models::SubAccountOverview,
    account_filter: Option<&str>,
    env_filter: Option<&str>,
) -> bool {
    let fence = overview
        .global_fence
        .as_ref()
        .and_then(|inner| inner.as_deref());
    if fence.is_some_and(|f| f.scope != "global" || !validate_stop_fence(f)) {
        return false;
    }
    match overview.state.as_str() {
        // A filter can leave an empty page with an active global fence.
        "unconfigured" => return overview.entities.is_empty(),
        "disabled" | "disconnected" => return overview.entities.is_empty() && fence.is_none(),
        "available" if !overview.entities.is_empty() => {}
        _ => return false,
    }
    let mut seen = std::collections::BTreeSet::new();
    overview.entities.iter().all(|e| {
        seen.insert(&e.account_id)
            && account_filter.is_none_or(|a| e.account_id == a)
            && env_filter.is_none_or(|env| e.environment == env)
            && validate_entity_view(e)
    })
}

fn validate_entity_detail(detail: &models::EntityAccountDetail, expected_account_id: &str) -> bool {
    detail.entity.account_id == expected_account_id
        && validate_entity_view(&detail.entity)
        && detail.open_orders.iter().all(validate_coordinated_order)
        && detail
            .active_reservations
            .iter()
            .all(|r| r.account_id == expected_account_id && validate_open_reservation(r))
        && detail.recent_fills.iter().all(validate_apportioned_fill)
        && detail.risk_block_history.iter().all(|h| {
            valid_ref_token(&h.source)
                && opt_double_str(&h.tracking_id).is_none_or(valid_ref_token)
                && (h.sub_account_id.is_empty() || alias(&h.sub_account_id))
                && valid_symbol(&h.symbol)
                && matches!(h.side.as_str(), "buy" | "sell")
                && h.quantity >= 0
                && valid_ref_token(&h.decision)
                && valid_slug_reason(&h.reason)
        })
        && daily::valid_breakdown(&detail.attribution, false)
}

fn validate_wire_entity_view(entity: &WireEntityAccountView) -> bool {
    validate_entity_view(&entity.inner)
        && valuation::validate_entity_extension(&entity.inner, &entity.extension)
}

fn validate_wire_overview(
    overview: &WireSubAccountOverview,
    account_filter: Option<&str>,
    env_filter: Option<&str>,
) -> bool {
    validate_overview(&overview.inner, account_filter, env_filter)
        && overview.inner.entities.len() == overview.extensions.len()
        && overview
            .inner
            .entities
            .iter()
            .zip(&overview.extensions)
            .all(|(entity, ext)| valuation::validate_entity_extension(entity, ext))
}

fn validate_wire_entity_detail(
    detail: &WireEntityAccountDetail,
    expected_account_id: &str,
) -> bool {
    validate_entity_detail(&detail.inner, expected_account_id)
        && valuation::validate_entity_extension(&detail.inner.entity, &detail.entity_extension)
}

fn validate_binding_response(
    resp: &models::SubAccountBindingResponse,
    expected_account_id: &str,
) -> bool {
    resp.account_id == expected_account_id
        && matches!(resp.target.as_str(), "entity" | "sub_account")
        && opt_double_str(&resp.sub_account_id).is_none_or(alias)
        && opt_double_str(&resp.risk_profile_digest).is_none_or(valid_hex64)
        && opt_double_str(&resp.strategy_version_ref).is_none_or(valid_strategy_ref)
        && resp
            .dominance_violations
            .iter()
            .all(|v| valid_slug_reason(v))
        && resp.state_breaches.iter().all(|v| valid_slug_reason(v))
}

fn validate_switch_view(
    view: &models::StrategySwitchView,
    expected_account_id: &str,
    expected_sub_account_id: &str,
) -> bool {
    view.account_id == expected_account_id
        && view.sub_account_id == expected_sub_account_id
        && matches!(
            view.switch_state.as_str(),
            "steady" | "pausing_old_binding" | "awaiting_handoff"
        )
        && matches!(
            view.execution_mode.as_str(),
            "disabled" | "signal_only" | "execution_enabled" | "pausing_old_binding"
        )
        && view.binding_revision >= 1
        && opt_double_str(&view.active_strategy_ref).is_none_or(valid_strategy_ref)
        && opt_double_str(&view.pending_strategy_ref).is_none_or(valid_strategy_ref)
        && opt_double_str(&view.pending_strategy_digest).is_none_or(valid_hex64)
        && (opt_double_str(&view.pending_strategy_ref).is_some() == (view.switch_state != "steady"))
        && (opt_double_str(&view.pending_strategy_digest).is_some()
            == (view.switch_state != "steady"))
        && opt_double_str(&view.legacy_strategy_ref).is_none_or(valid_strategy_ref)
        && view
            .legacy_positions
            .iter()
            .all(|(s, q)| valid_symbol(s) && decimal(q))
        && view
            .residual_positions
            .iter()
            .all(|(s, q)| valid_symbol(s) && decimal(q))
        && view.in_flight_orders.iter().all(validate_open_reservation)
        && is_non_negative_decimal(&view.daily_buy_notional_used)
        && is_non_negative_decimal(&view.day_start_equity)
        && is_non_negative_decimal(&view.equity_peak)
        && view.handoff_options.iter().all(|o| valid_ref_token(o))
}

fn validate_stop_fence_response(resp: &models::StopNewOrdersResponse) -> bool {
    validate_stop_fence(&resp.fence)
        && resp
            .in_flight_open_orders
            .iter()
            .all(validate_open_reservation)
        && resp.remaining_positions.iter().all(|(bucket_key, map)| {
            bucket_key
                .split_once('/')
                .is_some_and(|(a, s)| alias(a) && alias(s))
                && map
                    .iter()
                    .all(|(sym, qty)| valid_symbol(sym) && decimal(qty))
        })
}

// --- Gateway Request DTOs (Exact PortfolioDecimal, Zero Float) ---

#[derive(Default, Deserialize, IntoParams)]
#[serde(deny_unknown_fields)]
#[into_params(parameter_in = Query)]
pub(crate) struct SubAccountOverviewQuery {
    /// Optional neutral entity account alias (never a raw brokerage account number).
    pub(crate) account: Option<String>,
    /// Optional environment filter: simulate, paper, or live.
    pub(crate) environment: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct GatewayAllocationRequest {
    /// Allocation mode: "fixed" or "ratios".
    pub mode: String,
    /// Virtual sub-account alias to exact decimal amount or ratio mapping.
    pub allocations: BTreeMap<String, PortfolioDecimal>,
    /// Optional rounding quantum for ratio mode (exact positive decimal string).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quantum: Option<PortfolioDecimal>,
    /// Whether to merge into existing sub-account allocations instead of zeroing omitted ones.
    #[serde(default)]
    pub merge: bool,
    /// Optional operator identifier recorded in the append-only audit log.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operator: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct GatewayRiskProfileSpec {
    pub risk_profile_id: String,
    pub version: u32,
    pub max_order_notional: PortfolioDecimal,
    pub max_gross_exposure: PortfolioDecimal,
    pub max_daily_buy_notional: PortfolioDecimal,
    pub max_daily_orders: u32,
    pub max_daily_loss: PortfolioDecimal,
    pub max_drawdown_bps: PortfolioDecimal,
    pub max_quote_age_ns: i64,
    pub max_signal_age_ns: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_symbol_notional: Option<PortfolioDecimal>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_symbol_weight: Option<PortfolioDecimal>,
    #[serde(default)]
    pub emergency_disabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
}

impl GatewayRiskProfileSpec {
    fn matches(&self, current: &models::BoundRiskProfileView) -> bool {
        fn optional_equal(a: &Option<PortfolioDecimal>, b: &Option<Option<String>>) -> bool {
            match (a, opt_double_str(b)) {
                (Some(a), Some(b)) => same_decimal(&a.0, b),
                (None, None) => true,
                _ => false,
            }
        }
        self.risk_profile_id == current.risk_profile_id
            && self.version == current.version
            && self.digest.as_deref().is_none_or(|d| d == current.digest)
            && self.emergency_disabled == current.emergency_disabled
            && self.max_daily_orders == current.max_daily_orders
            && self.max_quote_age_ns == current.max_quote_age_ns
            && self.max_signal_age_ns == current.max_signal_age_ns
            && same_decimal(&self.max_order_notional.0, &current.max_order_notional)
            && same_decimal(&self.max_gross_exposure.0, &current.max_gross_exposure)
            && same_decimal(
                &self.max_daily_buy_notional.0,
                &current.max_daily_buy_notional,
            )
            && same_decimal(&self.max_daily_loss.0, &current.max_daily_loss)
            && same_decimal(&self.max_drawdown_bps.0, &current.max_drawdown_bps)
            && optional_equal(&self.max_symbol_notional, &current.max_symbol_notional)
            && optional_equal(&self.max_symbol_weight, &current.max_symbol_weight)
    }

    fn to_finance_model(&self) -> models::RiskProfileSpec {
        models::RiskProfileSpec {
            risk_profile_id: self.risk_profile_id.clone(),
            version: self.version,
            max_order_notional: self.max_order_notional.0.clone(),
            max_gross_exposure: self.max_gross_exposure.0.clone(),
            max_daily_buy_notional: self.max_daily_buy_notional.0.clone(),
            max_daily_orders: self.max_daily_orders,
            max_daily_loss: self.max_daily_loss.0.clone(),
            max_drawdown_bps: self.max_drawdown_bps.0.clone(),
            max_quote_age_ns: self.max_quote_age_ns,
            max_signal_age_ns: self.max_signal_age_ns,
            max_symbol_notional: self.max_symbol_notional.as_ref().map(|d| Some(d.0.clone())),
            max_symbol_weight: self.max_symbol_weight.as_ref().map(|d| Some(d.0.clone())),
            emergency_disabled: Some(self.emergency_disabled),
            digest: self.digest.as_ref().map(|d| Some(d.clone())),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct GatewayStrategyBindingSpec {
    #[schema(pattern = r"^[a-z][a-z0-9_.-]{0,78}$")]
    pub strategy_id: String,
    #[schema(pattern = r"^[A-Za-z0-9][A-Za-z0-9_.-]{0,31}$")]
    pub strategy_version: String,
    #[schema(pattern = r"^[a-f0-9]{64}$")]
    pub strategy_digest: String,
}

impl GatewayStrategyBindingSpec {
    fn valid(&self) -> bool {
        valid_strategy_id(&self.strategy_id)
            && valid_strategy_version(&self.strategy_version)
            && valid_hex64(&self.strategy_digest)
            && valid_strategy_ref(&self.version_ref())
    }

    fn to_finance_model(&self) -> models::StrategyBindingSpec {
        models::StrategyBindingSpec {
            strategy_id: self.strategy_id.clone(),
            strategy_version: self.strategy_version.clone(),
            strategy_digest: self.strategy_digest.clone(),
        }
    }

    fn version_ref(&self) -> String {
        format!("{}@v{}", self.strategy_id, self.strategy_version)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct GatewayBindingRequest {
    /// Binding target: "entity" or "sub_account".
    pub target: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub_account_id: Option<String>,
    #[serde(default)]
    pub dry_run: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub risk_profile: Option<GatewayRiskProfileSpec>,
    #[serde(
        default,
        deserialize_with = "named_payload",
        skip_serializing_if = "Option::is_none"
    )]
    pub strategy: Option<GatewayStrategyBindingSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operator: Option<String>,
}

/// Explicit precheck confirmation required before arming `execution_enabled`.
/// Web never accepts or stores raw IBKR credentials and never auto-enables Live.
#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ExecutionModeConfirmation {
    /// Confirmed account environment: "simulate", "paper", or "live".
    pub environment: String,
    /// Confirmed neutral / masked entity account alias.
    pub masked_account_id: String,
    /// Confirmed sub-account alias when arming a virtual sub-account; omit for entity arming.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub_account_id: Option<String>,
    /// Confirmed bound strategy version reference (required when arming a sub-account).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strategy_version_ref: Option<String>,
    /// Exact reviewed run or declaration, required for child arming only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(pattern = r"^[a-f0-9]{64}$")]
    pub strategy_digest: Option<String>,
    /// Integer revision of the observed account binding, required for child arming only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(minimum = 1, maximum = 4294967295_u32)]
    pub binding_revision: Option<u32>,
    /// Confirmed verified capital (entity) or allocated capital (sub-account) as exact decimal text.
    pub capital: PortfolioDecimal,
    /// Confirmed SHA-256 digest of the active risk profile on the target.
    pub risk_limits_digest: String,
    /// Confirmed max_order_notional limit from the bound risk profile.
    pub max_order_notional: PortfolioDecimal,
    /// Confirmed max_gross_exposure limit from the bound risk profile.
    pub max_gross_exposure: PortfolioDecimal,
    /// Confirmed max_daily_loss limit from the bound risk profile.
    pub max_daily_loss: PortfolioDecimal,
    /// Confirmed max_drawdown_bps limit from the bound risk profile.
    pub max_drawdown_bps: PortfolioDecimal,
    /// Pre-authorized Live grant reference identifier (required for "live"; never a password).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_grant_ref: Option<String>,
    /// Exact UTC expiry in nanoseconds for temporary Live grants.
    /// Omit (or null) when confirming a persistent Live authorization or letting a managed host supply a temporary expiry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_ns: Option<i64>,
    /// Explicit persistent Live authorization flag (`true` for persistent, `false` for temporary).
    /// Omit for legacy temporary grant confirmations.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub persistent: Option<bool>,
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct GatewayLiveGrantSpec {
    pub operator: String,
    pub issued_ns: i64,
    /// Required (1..=8h) when `persistent` is false; omitted or null when `persistent` is true.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl_ns: Option<i64>,
    /// When true, persists Live trade authorization without a fixed expiry until explicitly revoked.
    #[serde(default)]
    pub persistent: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct GatewaySetExecutionModeRequest {
    /// Optional sub_account_id; omit to switch entity-level execution mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub_account_id: Option<String>,
    /// Target mode: "disabled", "signal_only", or "execution_enabled".
    pub mode: String,
    /// Mandatory for execution_enabled. For a child include its strategy_version_ref,
    /// strategy_digest and binding_revision from the same current detail.
    #[serde(
        default,
        deserialize_with = "named_payload",
        skip_serializing_if = "Option::is_none"
    )]
    pub confirmation: Option<ExecutionModeConfirmation>,
    /// Unmanaged Live deployments only. Managed sessions must use the host grant reference.
    #[serde(
        default,
        deserialize_with = "named_payload",
        skip_serializing_if = "Option::is_none"
    )]
    pub live_grant: Option<GatewayLiveGrantSpec>,
    /// Optional operator identifier recorded in the append-only audit log.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operator: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct GatewayStrategySwitchRequest {
    pub sub_account_id: String,
    /// FSM action: "begin", "complete", or "abort".
    pub action: String,
    pub operator: String,
    /// Current binding revision at the time of confirmation, including abort.
    #[serde(default)]
    #[schema(required = true, minimum = 1, maximum = 4294967295_u32)]
    pub binding_revision: u32,
    /// Echo the entire pending identity when completing or aborting.
    #[serde(deserialize_with = "named_payload")]
    pub new_strategy: GatewayStrategyBindingSpec,
    /// Required for "complete": "retain_legacy" or "transfer_to_new_binding".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff_mode: Option<String>,
}

fn default_trigger() -> String {
    "trigger".to_owned()
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct GatewayStopNewOrdersRequest {
    /// Fence tier: "sub_account", "entity", or "global".
    pub scope: String,
    /// Fence action: "trigger" (default) or "clear".
    #[serde(default = "default_trigger")]
    pub action: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub_account_id: Option<String>,
    pub operator: String,
    pub reason: String,
    #[serde(default)]
    pub allow_close_only: bool,
}

// --- Common Request Parsing & Header Extraction ---

struct SubError(StatusCode, &'static str, &'static str);

impl IntoResponse for SubError {
    fn into_response(self) -> Response {
        api_error(self.0, self.1, self.2)
    }
}

// Struct derives also accept positional arrays. A confirmation or strategy
// must name its fields, even when two consecutive values have the same type.
fn named_payload<'de, D: serde::Deserializer<'de>, T: DeserializeOwned>(
    d: D,
) -> Result<T, D::Error> {
    let raw = Box::<serde_json::value::RawValue>::deserialize(d)?;
    if raw.get().starts_with('[') {
        return Err(serde::de::Error::custom("expected named fields"));
    }
    serde_json::from_str(raw.get()).map_err(serde::de::Error::custom)
}

fn parse_strict_json<T: DeserializeOwned>(
    body: Result<Bytes, BytesRejection>,
) -> Result<T, SubError> {
    let bytes = body.map_err(|err| {
        if err.status() == StatusCode::PAYLOAD_TOO_LARGE {
            SubError(
                StatusCode::PAYLOAD_TOO_LARGE,
                "body_too_large",
                "Request body is too large",
            )
        } else {
            SubError(
                StatusCode::BAD_REQUEST,
                "invalid_subaccount_request",
                "Malformed request body",
            )
        }
    })?;
    if bytes.len() > MAX_CONTROL_BODY {
        return Err(SubError(
            StatusCode::PAYLOAD_TOO_LARGE,
            "body_too_large",
            "Request body exceeds 64 KiB control payload limit",
        ));
    }
    let trimmed = bytes.trim_ascii_start();
    if !trimmed.starts_with(b"{") {
        return Err(SubError(
            StatusCode::BAD_REQUEST,
            "invalid_subaccount_request",
            "JSON object payload is required",
        ));
    }
    serde_json::from_slice(trimmed).map_err(|_| {
        SubError(
            StatusCode::BAD_REQUEST,
            "invalid_subaccount_request",
            "Invalid JSON payload or exact decimal text expected",
        )
    })
}

fn extract_request_id(headers: &HeaderMap) -> Uuid {
    headers
        .get("x-request-id")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| Uuid::parse_str(s).ok())
        .unwrap_or_else(Uuid::new_v4)
}

fn extract_auth_via(headers: &HeaderMap) -> &'static str {
    if headers.contains_key(header::AUTHORIZATION) {
        "bearer"
    } else {
        "session"
    }
}

fn extract_idempotency_key(
    headers: &HeaderMap,
    required: bool,
) -> Result<Option<String>, SubError> {
    let mut values = headers.get_all("Idempotency-Key").iter();
    let Some(first) = values.next() else {
        return if required {
            Err(SubError(
                StatusCode::BAD_REQUEST,
                "missing_idempotency_key",
                "One Idempotency-Key header (1..128 visible ASCII characters) is required",
            ))
        } else {
            Ok(None)
        };
    };
    if values.next().is_some() {
        return Err(SubError(
            StatusCode::BAD_REQUEST,
            "invalid_idempotency_key",
            "At most one Idempotency-Key header may be supplied",
        ));
    };
    let Ok(raw) = first.to_str() else {
        return Err(SubError(
            StatusCode::BAD_REQUEST,
            "invalid_idempotency_key",
            "Idempotency-Key must contain visible ASCII characters",
        ));
    };
    if !(1..=128).contains(&raw.len()) || !raw.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(SubError(
            StatusCode::BAD_REQUEST,
            "invalid_idempotency_key",
            "Idempotency-Key must be 1..128 visible ASCII characters",
        ));
    }
    Ok(Some(raw.to_owned()))
}

fn ensure_no_query(RawQuery(raw): RawQuery) -> Result<(), SubError> {
    if raw.is_some() {
        return Err(SubError(
            StatusCode::BAD_REQUEST,
            "invalid_subaccount_request",
            "Query parameters are not accepted on this endpoint",
        ));
    }
    Ok(())
}

fn ensure_accounts_enabled(state: &AppState) -> Result<(), SubError> {
    if !state.config.accounts_enabled {
        return Err(SubError(
            StatusCode::FORBIDDEN,
            "subaccounts_disabled",
            "Private accounts API is disabled",
        ));
    }
    Ok(())
}

fn read_before_retry_hint_for(target_account_id: &str) -> String {
    if target_account_id.is_empty() {
        "Write outcome unknown; read GET /api/v1/accounts/subaccounts to inspect active fences and open orders before retrying with the same Idempotency-Key".to_owned()
    } else {
        format!(
            "Write outcome unknown; read GET /api/v1/accounts/subaccounts/{target_account_id} to inspect current revision, bindings, and orders before retrying with the same Idempotency-Key"
        )
    }
}

// --- Append-Only PostgreSQL Audit & Idempotency Persistence (Runtime SQLx) ---

struct AuditContext {
    idempotency_key: String,
    request_id: Uuid,
    operator: String,
    auth_via: &'static str,
    target_account_id: String,
    target_sub_account_id: String,
    action_kind: &'static str,
    request_sha256: String,
    binding_version: Option<String>,
    risk_profile_version: Option<String>,
    fence_version: Option<String>,
    confirmation_metadata: Value,
}

// write_connection is closed on drop, so losing the handler also relinquishes
// its session lock. Keep that connection until the outcome is durable, without
// holding a database transaction open across a Finance request.
type Writer = PoolConnection<Postgres>;

enum IntentDecision {
    ProceedFresh(Writer),
    Replayed(Value),
    NeedsReadBeforeRetry(Retry),
}

struct Retry {
    // An orphaned intent may still have reached Finance. Only allow a
    // verified reconciliation, never a second submission on incomplete proof.
    reconcile_only: bool,
    audit_id: i64,
    binding: Option<String>,
}

fn db_unavailable_response(err: sqlx::Error) -> Response {
    let _ = err
        .as_database_error()
        .is_some_and(|db| is_timeout(db.code().as_deref().unwrap_or_default()));
    api_error(
        StatusCode::SERVICE_UNAVAILABLE,
        "database_unavailable",
        "Audit database is unavailable",
    )
}

async fn append_audit_row(
    writer: &mut Option<Writer>,
    ctx: &AuditContext,
    phase: &str,
    http_status: Option<i32>,
    outcome_code: &str,
    response_snapshot: Option<&Value>,
) -> Result<(), sqlx::Error> {
    let Some(conn) = writer else {
        // The emergency stop path can reach Finance during a database outage.
        return Err(sqlx::Error::PoolClosed);
    };
    insert_audit(
        conn,
        ctx,
        phase,
        http_status,
        outcome_code,
        response_snapshot,
    )
    .await
}

// Confirmation is checked even on a replay. An unsuccessful check on a
// subsequent call must never become the original operation's final outcome.
async fn record_failed_confirmation(
    state: &AppState,
    ctx: &AuditContext,
    status: StatusCode,
    code: &str,
) -> Result<bool, sqlx::Error> {
    let mut connection = state.db.transaction_connection().await?;
    let mut tx = connection.begin().await?;
    lock_key(&mut tx, &ctx.idempotency_key).await?;
    let original: Option<String> = sqlx::query_scalar(
        "SELECT request_sha256 FROM app.subaccount_execution_audit
         WHERE idempotency_key = $1 ORDER BY audit_id LIMIT 1",
    )
    .bind(&ctx.idempotency_key)
    .fetch_optional(&mut *tx)
    .await?;
    let conflict = original
        .as_ref()
        .is_some_and(|digest| digest != &ctx.request_sha256);
    if original.is_none() {
        insert_audit(
            &mut tx,
            ctx,
            "rejected",
            Some(i32::from(status.as_u16())),
            code,
            None,
        )
        .await?;
    } else if conflict {
        insert_audit(
            &mut tx,
            ctx,
            "rejected",
            Some(409),
            "idempotency_key_conflict",
            None,
        )
        .await?;
    }
    tx.commit().await?;
    Ok(conflict)
}

async fn insert_audit(
    conn: &mut sqlx::PgConnection,
    ctx: &AuditContext,
    phase: &str,
    http_status: Option<i32>,
    outcome_code: &str,
    response_snapshot: Option<&Value>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO app.subaccount_execution_audit (
            idempotency_key, request_id, operator, auth_via,
            target_account_id, target_sub_account_id, action_kind, phase,
            request_sha256, binding_version, risk_profile_version, fence_version,
            confirmation_metadata, http_status, outcome_code, response_snapshot
         ) VALUES (
            $1, $2, $3, $4,
            $5, $6, $7, $8,
            $9, $10, $11, $12,
            $13, $14, $15, $16
         )",
    )
    .bind(&ctx.idempotency_key)
    .bind(ctx.request_id)
    .bind(&ctx.operator)
    .bind(ctx.auth_via)
    .bind(&ctx.target_account_id)
    .bind(&ctx.target_sub_account_id)
    .bind(ctx.action_kind)
    .bind(phase)
    .bind(&ctx.request_sha256)
    .bind(&ctx.binding_version)
    .bind(&ctx.risk_profile_version)
    .bind(&ctx.fence_version)
    .bind(&ctx.confirmation_metadata)
    .bind(http_status)
    .bind(outcome_code)
    .bind(response_snapshot)
    .execute(conn)
    .await?;
    Ok(())
}

async fn lock_key(conn: &mut sqlx::PgConnection, key: &str) -> Result<(), sqlx::Error> {
    sqlx::query(
        "SELECT pg_advisory_xact_lock(hashtext('subaccount_execution_audit'), hashtext($1))",
    )
    .bind(key)
    .execute(conn)
    .await?;
    Ok(())
}

fn busy(ctx: &AuditContext) -> Response {
    api_error(
        StatusCode::CONFLICT,
        "write_in_progress_read_first",
        &read_before_retry_hint_for(&ctx.target_account_id),
    )
}

// lock_key serializes short audit transactions. This independent lock proves
// whether the owner is still alive after it commits its intent.
async fn claim_writer(conn: &mut sqlx::PgConnection, key: &str) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT pg_try_advisory_lock(hashtext('subaccount_upstream_writer'), hashtext($1))",
    )
    .bind(key)
    .fetch_one(conn)
    .await
}

impl Retry {
    // The network read happens outside the transaction. Only one caller may
    // consume the observed timeout, even when several reads finish together.
    async fn record(
        &self,
        state: &AppState,
        ctx: &AuditContext,
        snapshot: Option<&Value>,
    ) -> Result<Writer, Response> {
        if self.reconcile_only && snapshot.is_none() {
            return Err(api_error(
                StatusCode::CONFLICT,
                "write_outcome_unknown_read_first",
                &read_before_retry_hint_for(&ctx.target_account_id),
            ));
        }
        let mut connection = state
            .db
            .write_connection()
            .await
            .map_err(db_unavailable_response)?;
        let mut tx = connection.begin().await.map_err(db_unavailable_response)?;
        lock_key(&mut tx, &ctx.idempotency_key)
            .await
            .map_err(db_unavailable_response)?;
        let current: Option<i64> = sqlx::query_scalar(
            "SELECT audit_id FROM app.subaccount_execution_audit
             WHERE idempotency_key = $1 AND request_sha256 = $2 ORDER BY audit_id DESC LIMIT 1",
        )
        .bind(&ctx.idempotency_key)
        .bind(&ctx.request_sha256)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db_unavailable_response)?;
        if current != Some(self.audit_id)
            || !claim_writer(&mut tx, &ctx.idempotency_key)
                .await
                .map_err(db_unavailable_response)?
        {
            return Err(busy(ctx));
        }
        let (phase, status, code) = if snapshot.is_some() {
            ("reconciled", Some(200), "reconciled_after_timeout")
        } else {
            ("intent", None, "retry_after_read_verification")
        };
        insert_audit(&mut tx, ctx, phase, status, code, snapshot)
            .await
            .map_err(db_unavailable_response)?;
        tx.commit().await.map_err(db_unavailable_response)?;
        Ok(connection)
    }

    async fn reconciled<T: Serialize>(
        &self,
        state: &AppState,
        ctx: &AuditContext,
        result: T,
    ) -> Response {
        let Ok(snapshot) = serde_json::to_value(&result) else {
            return Fault::invalid_response().into_response();
        };
        match self.record(state, ctx, Some(&snapshot)).await {
            Ok(_) => Json(result).into_response(),
            Err(response) => response,
        }
    }
}

async fn begin_audit_intent(
    state: &AppState,
    ctx: &AuditContext,
) -> Result<IntentDecision, Result<Response, sqlx::Error>> {
    let mut tx_conn = state.db.write_connection().await.map_err(Err)?;
    let mut tx = tx_conn.begin().await.map_err(Err)?;

    lock_key(&mut tx, &ctx.idempotency_key).await.map_err(Err)?;

    #[derive(sqlx::FromRow)]
    struct PriorRow {
        action_kind: String,
        target_account_id: String,
        target_sub_account_id: String,
        request_sha256: String,
        phase: String,
        http_status: Option<i32>,
        outcome_code: String,
        response_snapshot: Option<Value>,
        audit_id: i64,
        binding_version: Option<String>,
    }
    // Keep conflicting requests in the audit trail, but only the original
    // payload's state can determine whether to replay, block, or reconcile.
    let latest: Option<PriorRow> = sqlx::query_as(
        "SELECT action_kind, target_account_id, target_sub_account_id, request_sha256,
                phase, http_status, outcome_code, response_snapshot, audit_id, binding_version
           FROM app.subaccount_execution_audit
          WHERE idempotency_key = $1
            AND request_sha256 = (SELECT request_sha256 FROM app.subaccount_execution_audit
                                  WHERE idempotency_key = $1 ORDER BY audit_id LIMIT 1)
          ORDER BY audit_id DESC LIMIT 1",
    )
    .bind(&ctx.idempotency_key)
    .fetch_optional(&mut *tx)
    .await
    .map_err(Err)?;

    if let Some(latest) = latest {
        if latest.action_kind != ctx.action_kind
            || latest.target_account_id != ctx.target_account_id
            || latest.target_sub_account_id != ctx.target_sub_account_id
            || latest.request_sha256 != ctx.request_sha256
        {
            insert_audit(
                &mut tx,
                ctx,
                "rejected",
                Some(409),
                "idempotency_key_conflict",
                None,
            )
            .await
            .map_err(Err)?;
            tx.commit().await.map_err(Err)?;
            return Err(Ok(api_error(
                StatusCode::CONFLICT,
                "idempotency_key_conflict",
                "Idempotency-Key was already used with a different target, action, or payload",
            )));
        }

        match latest.phase.as_str() {
            "succeeded" | "reconciled" | "replayed" => {
                let Some(snapshot) = latest.response_snapshot else {
                    return Err(Ok(Fault::invalid_response().into_response()));
                };
                insert_audit(
                    &mut tx,
                    ctx,
                    "replayed",
                    Some(200),
                    "idempotent_replay",
                    Some(&snapshot),
                )
                .await
                .map_err(Err)?;
                tx.commit().await.map_err(Err)?;
                return Ok(IntentDecision::Replayed(snapshot));
            }
            "intent" | "timeout_unknown" | "rejected"
                if latest.phase != "rejected" || latest.http_status == Some(503) =>
            {
                let orphan = latest.phase == "intent";
                if orphan
                    && !claim_writer(&mut tx, &ctx.idempotency_key)
                        .await
                        .map_err(Err)?
                {
                    return Err(Ok(busy(ctx)));
                }
                tx.commit().await.map_err(Err)?;
                if orphan {
                    // Release before the network read. record() uses the
                    // original audit id to admit just one recovery.
                    tx_conn.close().await.map_err(Err)?;
                }
                return Ok(IntentDecision::NeedsReadBeforeRetry(Retry {
                    reconcile_only: orphan,
                    audit_id: latest.audit_id,
                    binding: latest.binding_version,
                }));
            }
            "rejected" => {
                let code = latest.outcome_code;
                let status = latest
                    .http_status
                    .and_then(|s| StatusCode::from_u16(s as u16).ok())
                    .unwrap_or(StatusCode::CONFLICT);
                tx.commit().await.map_err(Err)?;
                return Err(Ok(api_error(
                    status,
                    &code,
                    "Previous attempt with this Idempotency-Key was rejected; use a new Idempotency-Key after correcting the request",
                )));
            }
            _ => return Err(Ok(Fault::invalid_response().into_response())),
        }
    }

    if !claim_writer(&mut tx, &ctx.idempotency_key)
        .await
        .map_err(Err)?
    {
        return Err(Ok(busy(ctx)));
    }
    insert_audit(&mut tx, ctx, "intent", None, "pending", None)
        .await
        .map_err(Err)?;
    tx.commit().await.map_err(Err)?;
    Ok(IntentDecision::ProceedFresh(tx_conn))
}

async fn settle_upstream_result<T: Serialize>(
    mut writer: Option<Writer>,
    ctx: &AuditContext,
    result: Result<T, Fault>,
    validate: impl FnOnce(&T) -> bool,
    extract_versions: impl FnOnce(&T, &mut AuditContext),
) -> Response {
    let mut settled_ctx = AuditContext {
        idempotency_key: ctx.idempotency_key.clone(),
        request_id: ctx.request_id,
        operator: ctx.operator.clone(),
        auth_via: ctx.auth_via,
        target_account_id: ctx.target_account_id.clone(),
        target_sub_account_id: ctx.target_sub_account_id.clone(),
        action_kind: ctx.action_kind,
        request_sha256: ctx.request_sha256.clone(),
        binding_version: ctx.binding_version.clone(),
        risk_profile_version: ctx.risk_profile_version.clone(),
        fence_version: ctx.fence_version.clone(),
        confirmation_metadata: ctx.confirmation_metadata.clone(),
    };
    match result {
        Ok(payload) => {
            if !validate(&payload) {
                let _ = append_audit_row(
                    &mut writer,
                    &settled_ctx,
                    "rejected",
                    Some(502),
                    "finance_invalid_response",
                    None,
                )
                .await;
                return Fault::invalid_response().into_response();
            }
            extract_versions(&payload, &mut settled_ctx);
            let Ok(snapshot) = serde_json::to_value(&payload) else {
                return Fault::invalid_response().into_response();
            };
            if let Err(_err) = append_audit_row(
                &mut writer,
                &settled_ctx,
                "succeeded",
                Some(200),
                "applied",
                Some(&snapshot),
            )
            .await
            {
                tracing::error!(
                    action = settled_ctx.action_kind,
                    "failed to record settled subaccount audit row"
                );
                return api_error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "audit_outcome_unknown",
                    &read_before_retry_hint_for(&ctx.target_account_id),
                );
            }
            Json(payload).into_response()
        }
        Err(fault) if fault.status == StatusCode::GATEWAY_TIMEOUT => {
            let _ = append_audit_row(
                &mut writer,
                &settled_ctx,
                "timeout_unknown",
                Some(504),
                "finance_timeout_read_before_retry",
                None,
            )
            .await;
            let hint = read_before_retry_hint_for(&settled_ctx.target_account_id);
            fault.with_timeout_hint(&hint).into_response()
        }
        Err(fault) => {
            let status_code = i32::from(fault.status.as_u16());
            let code = fault.code().to_owned();
            let _ = append_audit_row(
                &mut writer,
                &settled_ctx,
                "rejected",
                Some(status_code),
                &code,
                None,
            )
            .await;
            fault.into_response()
        }
    }
}

fn sha256_json<T: Serialize>(
    action: &str,
    target_account: &str,
    payload: &T,
) -> Result<String, SubError> {
    let bytes = serde_json::to_vec(&json!({
        "action": action,
        "account_id": target_account,
        "payload": payload,
    }))
    .map_err(|_| {
        SubError(
            StatusCode::BAD_REQUEST,
            "invalid_subaccount_request",
            "Unable to canonicalize request payload",
        )
    })?;
    Ok(format!("{:x}", Sha256::digest(&bytes)))
}

async fn fetch_validated_detail(
    state: &AppState,
    account_id: &str,
) -> Result<WireEntityAccountDetail, Fault> {
    // Control checks always read the unfiltered entity.
    fetch_detail_page(state, account_id, &daily::Page::default()).await
}

async fn fetch_detail_page(
    state: &AppState,
    account_id: &str,
    query: &daily::Page,
) -> Result<WireEntityAccountDetail, Fault> {
    let detail = state
        .finance
        .call_subaccounts(|cfg| async move {
            valuation::fetch_detail_raw(
                &cfg,
                account_id,
                query.daily_sub_account_id.as_deref(),
                query.daily_after.as_deref(),
                query.daily_limit.map(u32::from),
            )
            .await
        })
        .await?;
    if !validate_wire_entity_detail(&detail, account_id) || !query.matches(&detail.inner) {
        return Err(Fault::invalid_response());
    }
    Ok(detail)
}

// --- Read Handlers ---

async fn overview(
    State(state): State<AppState>,
    query: Result<Query<SubAccountOverviewQuery>, QueryRejection>,
) -> Response {
    let Ok(Query(q)) = query else {
        return api_error(
            StatusCode::BAD_REQUEST,
            "invalid_subaccount_query",
            "Invalid sub-account overview query parameters",
        );
    };
    if q.account.as_deref().is_some_and(|a| !alias(a))
        || q.environment
            .as_deref()
            .is_some_and(|e| !matches!(e, "simulate" | "paper" | "live"))
    {
        return api_error(
            StatusCode::BAD_REQUEST,
            "invalid_subaccount_query",
            "Invalid account alias or environment filter",
        );
    }
    if !state.config.accounts_enabled {
        return Json(models::SubAccountOverview {
            state: "disconnected".into(),
            generated_ms: Utc::now().timestamp_millis(),
            global_fence: Some(None),
            entities: Vec::new(),
        })
        .into_response();
    }
    let account = q.account.clone();
    let environment = q.environment.clone();
    match state
        .finance
        .call_subaccounts(|cfg| {
            let (acc, env) = (account.clone(), environment.clone());
            async move { valuation::fetch_overview_raw(&cfg, acc.as_deref(), env.as_deref()).await }
        })
        .await
    {
        Ok(mut result)
            if validate_wire_overview(&result, q.account.as_deref(), q.environment.as_deref()) =>
        {
            if result.inner.state == "disabled" {
                result.inner.state = "disconnected".into();
            }
            Json(result).into_response()
        }
        Ok(_) => Fault::invalid_response().into_response(),
        Err(fault) => fault.into_response(),
    }
}

async fn detail(
    State(state): State<AppState>,
    query: Result<Query<daily::Page>, QueryRejection>,
    path: Result<Path<String>, PathRejection>,
) -> Response {
    let Ok(Query(q)) = query else {
        return daily::invalid();
    };
    if !q.valid() {
        return daily::invalid();
    }
    let Ok(Path(account_id)) = path else {
        return api_error(
            StatusCode::BAD_REQUEST,
            "invalid_subaccount_query",
            "Invalid entity account identifier",
        );
    };
    if !alias(&account_id) {
        return api_error(
            StatusCode::BAD_REQUEST,
            "invalid_subaccount_query",
            "Invalid neutral entity account alias",
        );
    }
    if !state.config.accounts_enabled {
        return api_error(
            StatusCode::NOT_FOUND,
            "account_unavailable",
            "Account unavailable",
        );
    }
    match fetch_detail_page(&state, &account_id, &q).await {
        Ok(detail) => Json(detail).into_response(),
        Err(fault) => fault.into_response(),
    }
}

// --- Controlled Write Handlers (Idempotent + Read-Before-Retry + Append-Only Audit) ---

#[utoipa::path(
    post,
    path = "/api/v1/accounts/subaccounts/{account_id}/allocations",
    operation_id = "subaccount_allocate",
    security(("adminBearer" = []), ("adminSession" = [])),
    params(
        ("account_id" = String, Path, description = "Neutral entity account alias"),
        ("Idempotency-Key" = String, Header, description = "Stable idempotency key (1..128 visible ASCII characters)"),
        ("Origin" = Option<String>, Header, description = "Required with the session cookie"),
        ("X-CSRF-Token" = Option<String>, Header, description = "Required with the session cookie")
    ),
    request_body = GatewayAllocationRequest,
    responses(
        (status = 200, body = ref("#/components/schemas/EntityAccountView")),
        (status = 400, body = ErrorBody),
        (status = 401, body = ErrorBody),
        (status = 403, body = ErrorBody),
        (status = 404, body = ErrorBody),
        (status = 409, body = ErrorBody),
        (status = 413, body = ErrorBody),
        (status = 429, body = ErrorBody),
        (status = 502, body = ErrorBody),
        (status = 503, body = ErrorBody),
        (status = 504, body = ErrorBody)
    )
)]
pub(crate) async fn allocate(
    State(state): State<AppState>,
    headers: HeaderMap,
    raw_query: RawQuery,
    path: Result<Path<String>, PathRejection>,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    if let Err(resp) = ensure_accounts_enabled(&state) {
        return resp.into_response();
    }
    if let Err(resp) = ensure_no_query(raw_query) {
        return resp.into_response();
    }
    let Ok(Path(account_id)) = path else {
        return api_error(
            StatusCode::BAD_REQUEST,
            "invalid_subaccount_request",
            "Invalid entity account alias",
        );
    };
    if !alias(&account_id) {
        return api_error(
            StatusCode::BAD_REQUEST,
            "invalid_account_id",
            "Invalid neutral entity account alias",
        );
    }
    let idempotency_key = match extract_idempotency_key(&headers, true) {
        Ok(Some(k)) => k,
        Ok(None) => unreachable!(),
        Err(resp) => return resp.into_response(),
    };
    let req: GatewayAllocationRequest = match parse_strict_json(body) {
        Ok(v) => v,
        Err(resp) => return resp.into_response(),
    };
    if !matches!(req.mode.as_str(), "fixed" | "ratios")
        || req.allocations.is_empty()
        || req.allocations.len() > MAX_SUBACCOUNTS_PER_REQUEST
        || !req
            .allocations
            .iter()
            .all(|(sid, amt)| alias(sid) && is_non_negative_decimal(&amt.0))
        || req
            .quantum
            .as_ref()
            .is_some_and(|q| !is_positive_decimal(&q.0))
    {
        return api_error(
            StatusCode::BAD_REQUEST,
            "invalid_subaccount_request",
            "Invalid allocation mode, sub-account alias, quantum, or exact decimal amount",
        );
    }
    let operator = req.operator.clone().unwrap_or_else(|| "admin".to_owned());
    if !valid_ref_token(&operator) {
        return api_error(
            StatusCode::BAD_REQUEST,
            "invalid_operator",
            "Invalid operator identifier",
        );
    }
    let request_sha256 = match sha256_json("allocate", &account_id, &req) {
        Ok(h) => h,
        Err(resp) => return resp.into_response(),
    };
    let ctx = AuditContext {
        idempotency_key,
        request_id: extract_request_id(&headers),
        operator,
        auth_via: extract_auth_via(&headers),
        target_account_id: account_id.clone(),
        target_sub_account_id: String::new(),
        action_kind: "allocate",
        request_sha256,
        binding_version: None,
        risk_profile_version: None,
        fence_version: None,
        confirmation_metadata: json!({
            "mode": req.mode,
            "merge": req.merge,
            "sub_account_count": req.allocations.len(),
        }),
    };

    let writer = match begin_audit_intent(&state, &ctx).await {
        Ok(IntentDecision::Replayed(snapshot)) => return Json(snapshot).into_response(),
        Ok(IntentDecision::NeedsReadBeforeRetry(retry)) => {
            // Read-before-retry: check actual upstream entity allocations before re-submitting!
            let detail = match fetch_validated_detail(&state, &account_id).await {
                Ok(detail) => detail,
                Err(fault) => return fault.into_response(),
            };
            let by_sub: BTreeMap<&str, &str> = detail
                .inner
                .entity
                .sub_accounts
                .iter()
                .map(|s| (s.sub_account_id.as_str(), s.allocated_capital.as_str()))
                .collect();
            let requested_match = if req.mode == "fixed" {
                req.allocations.iter().all(|(sid, amt)| {
                    by_sub
                        .get(sid.as_str())
                        .is_some_and(|cur| same_decimal(cur, &amt.0))
                })
            } else {
                // Match Finance's ratio_alloc_floor without narrowing MoneyText.
                // div(numeric, numeric) truncates the positive quotient exactly.
                let mut conn = match state.db.connection().await {
                    Ok(conn) => conn,
                    Err(err) => return db_unavailable_response(err),
                };
                let quantum = req.quantum.as_ref().map_or("0.01", |q| q.0.as_str());
                match sqlx::query_scalar::<_, bool>(
                    "SELECT sum(ratio::numeric) <= 1 AND bool_and(coalesce(
                        ($1::jsonb ->> sid)::numeric =
                        div($2::text::numeric * ratio::numeric, $3::text::numeric) * $3::text::numeric, false))
                     FROM jsonb_each_text($4::jsonb) AS requested(sid, ratio)",
                )
                .bind(sqlx::types::Json(&by_sub))
                .bind(&detail.inner.entity.verified_capital)
                .bind(quantum)
                .bind(sqlx::types::Json(&req.allocations))
                .fetch_one(&mut *conn)
                .await {
                    Ok(matched) => matched,
                    Err(err) => return db_unavailable_response(err),
                }
            };
            let omitted_match = req.merge
                || detail.inner.entity.sub_accounts.iter().all(|s| {
                    req.allocations.contains_key(&s.sub_account_id)
                        || same_decimal(&s.allocated_capital, "0")
                });
            if requested_match && omitted_match {
                return retry
                    .reconciled(&state, &ctx, detail.into_entity_view())
                    .await;
            }
            match retry.record(&state, &ctx, None).await {
                Ok(writer) => Some(writer),
                Err(resp) => return resp,
            }
        }
        Ok(IntentDecision::ProceedFresh(writer)) => Some(writer),
        Err(Ok(resp)) => return resp,
        Err(Err(err)) => return db_unavailable_response(err),
    };

    let upstream_req = models::SubAccountAllocationRequest {
        mode: req.mode,
        allocations: req
            .allocations
            .into_iter()
            .map(|(k, v)| (k, v.0))
            .collect::<HashMap<_, _>>(),
        quantum: req.quantum.map(|q| Some(q.0)),
        merge: Some(req.merge),
    };
    let res = state
        .finance
        .call_subaccounts(|cfg| {
            let (id, payload) = (account_id.clone(), upstream_req.clone());
            async move { valuation::post_allocate_raw(&cfg, &id, payload).await }
        })
        .await;

    settle_upstream_result(
        writer,
        &ctx,
        res,
        |view| view.inner.account_id == account_id && validate_wire_entity_view(view),
        |view, settled| {
            settled.risk_profile_version = view
                .inner
                .risk_profile
                .as_ref()
                .and_then(|p| p.as_deref())
                .map(|p| format!("{}@v{}:{}", p.risk_profile_id, p.version, p.digest));
        },
    )
    .await
}

#[utoipa::path(
    post,
    path = "/api/v1/accounts/subaccounts/{account_id}/bindings",
    operation_id = "subaccount_bind_profile_or_strategy",
    security(("adminBearer" = []), ("adminSession" = [])),
    params(
        ("account_id" = String, Path, description = "Neutral entity account alias"),
        ("Idempotency-Key" = String, Header, description = "Stable idempotency key (1..128 visible ASCII characters)"),
        ("Origin" = Option<String>, Header, description = "Required with the session cookie"),
        ("X-CSRF-Token" = Option<String>, Header, description = "Required with the session cookie")
    ),
    request_body = GatewayBindingRequest,
    responses(
        (status = 200, body = ref("#/components/schemas/SubAccountBindingResponse")),
        (status = 400, body = ErrorBody),
        (status = 401, body = ErrorBody),
        (status = 403, body = ErrorBody),
        (status = 404, body = ErrorBody),
        (status = 409, body = ErrorBody),
        (status = 413, body = ErrorBody),
        (status = 429, body = ErrorBody),
        (status = 502, body = ErrorBody),
        (status = 503, body = ErrorBody),
        (status = 504, body = ErrorBody)
    )
)]
pub(crate) async fn bind(
    State(state): State<AppState>,
    headers: HeaderMap,
    raw_query: RawQuery,
    path: Result<Path<String>, PathRejection>,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    if let Err(resp) = ensure_accounts_enabled(&state) {
        return resp.into_response();
    }
    if let Err(resp) = ensure_no_query(raw_query) {
        return resp.into_response();
    }
    let Ok(Path(account_id)) = path else {
        return api_error(
            StatusCode::BAD_REQUEST,
            "invalid_subaccount_request",
            "Invalid entity account alias",
        );
    };
    if !alias(&account_id) {
        return api_error(
            StatusCode::BAD_REQUEST,
            "invalid_account_id",
            "Invalid neutral entity account alias",
        );
    }
    let idempotency_key = match extract_idempotency_key(&headers, true) {
        Ok(Some(k)) => k,
        Ok(None) => unreachable!(),
        Err(resp) => return resp.into_response(),
    };
    let req: GatewayBindingRequest = match parse_strict_json(body) {
        Ok(v) => v,
        Err(resp) => return resp.into_response(),
    };
    if !matches!(req.target.as_str(), "entity" | "sub_account")
        || (req.risk_profile.is_none() && req.strategy.is_none())
    {
        return api_error(
            StatusCode::BAD_REQUEST,
            "invalid_subaccount_request",
            "Binding requires target ('entity' or 'sub_account') and risk_profile and/or strategy",
        );
    }
    if req.target == "entity" && (req.sub_account_id.is_some() || req.strategy.is_some()) {
        return api_error(
            StatusCode::BAD_REQUEST,
            "invalid_entity_binding",
            "Entity target only accepts parent risk_profile without sub_account_id or strategy",
        );
    }
    let sub_id = if req.target == "sub_account" {
        let Some(sid) = req.sub_account_id.as_deref() else {
            return api_error(
                StatusCode::BAD_REQUEST,
                "missing_sub_account_id",
                "sub_account_id is required when target is 'sub_account'",
            );
        };
        if !alias(sid) {
            return api_error(
                StatusCode::BAD_REQUEST,
                "invalid_sub_account_id",
                "Invalid virtual sub-account alias",
            );
        }
        sid.to_owned()
    } else {
        String::new()
    };
    if let Some(rp) = &req.risk_profile
        && (!valid_profile_id(&rp.risk_profile_id)
            || rp.version == 0
            || !is_positive_decimal(&rp.max_order_notional.0)
            || !is_positive_decimal(&rp.max_gross_exposure.0)
            || !is_non_negative_decimal(&rp.max_daily_buy_notional.0)
            || !is_non_negative_decimal(&rp.max_daily_loss.0)
            || !is_positive_decimal(&rp.max_drawdown_bps.0)
            || rp.max_quote_age_ns <= 0
            || rp.max_signal_age_ns <= 0
            || rp
                .max_symbol_notional
                .as_ref()
                .is_some_and(|v| !is_positive_decimal(&v.0))
            || rp
                .max_symbol_weight
                .as_ref()
                .is_some_and(|v| !is_positive_decimal(&v.0))
            || (rp.max_symbol_notional.is_none() && rp.max_symbol_weight.is_none())
            || rp.digest.as_deref().is_some_and(|d| !valid_hex64(d)))
    {
        return api_error(
            StatusCode::BAD_REQUEST,
            "invalid_subaccount_request",
            "Invalid risk_profile bounds, symbol limit, or digest",
        );
    }
    if let Some(st) = &req.strategy
        && !st.valid()
    {
        return api_error(
            StatusCode::BAD_REQUEST,
            "invalid_strategy_binding",
            "Invalid strategy_id, strategy_version, or strategy_digest",
        );
    }
    let operator = req.operator.clone().unwrap_or_else(|| "admin".to_owned());
    if !valid_ref_token(&operator) {
        return api_error(
            StatusCode::BAD_REQUEST,
            "invalid_operator",
            "Invalid operator identifier",
        );
    }
    let action_kind = if req.dry_run { "bind_dry_run" } else { "bind" };
    let request_sha256 = match sha256_json(action_kind, &account_id, &req) {
        Ok(h) => h,
        Err(resp) => return resp.into_response(),
    };
    let proposed_binding_ver = req
        .strategy
        .as_ref()
        .map(GatewayStrategyBindingSpec::version_ref);
    let proposed_risk_ver = req
        .risk_profile
        .as_ref()
        .map(|p| format!("{}@v{}", p.risk_profile_id, p.version));
    let ctx = AuditContext {
        idempotency_key,
        request_id: extract_request_id(&headers),
        operator,
        auth_via: extract_auth_via(&headers),
        target_account_id: account_id.clone(),
        target_sub_account_id: sub_id.clone(),
        action_kind,
        request_sha256,
        binding_version: proposed_binding_ver.clone(),
        risk_profile_version: proposed_risk_ver,
        fence_version: None,
        confirmation_metadata: json!({
            "target": req.target,
            "dry_run": req.dry_run,
            "strategy_digest": req.strategy.as_ref().map(|s| &s.strategy_digest),
        }),
    };
    if let Some(strategy) = &req.strategy
        && let Err(response) = require_approval(&state, &ctx, &strategy.strategy_digest).await
    {
        return response;
    }

    let writer = match begin_audit_intent(&state, &ctx).await {
        Ok(IntentDecision::Replayed(snapshot)) => return Json(snapshot).into_response(),
        Ok(IntentDecision::NeedsReadBeforeRetry(retry)) => {
            let detail = match fetch_validated_detail(&state, &account_id).await {
                Ok(detail) => detail,
                Err(fault) => return fault.into_response(),
            };
            if !req.dry_run {
                let reconciled = if req.target == "entity" {
                    let rp_spec = req.risk_profile.as_ref().unwrap();
                    detail
                        .inner
                        .entity
                        .risk_profile
                        .as_ref()
                        .and_then(|p| p.as_deref())
                        .filter(|cur| rp_spec.matches(cur))
                        .map(|cur| models::SubAccountBindingResponse {
                            valid: true,
                            applied: true,
                            target: "entity".into(),
                            account_id: account_id.clone(),
                            sub_account_id: Some(None),
                            risk_profile_digest: Some(Some(cur.digest.clone())),
                            strategy_version_ref: Some(None),
                            dominance_violations: Vec::new(),
                            state_breaches: Vec::new(),
                        })
                } else {
                    detail
                        .inner
                        .entity
                        .sub_accounts
                        .iter()
                        .find(|s| s.sub_account_id == sub_id)
                        .and_then(|sub| {
                            let prof_ok = req.risk_profile.as_ref().is_none_or(|rp_spec| {
                                sub.risk_profile
                                    .as_ref()
                                    .and_then(|p| p.as_deref())
                                    .is_some_and(|cur| rp_spec.matches(cur))
                            });
                            let strat_ok = req.strategy.as_ref().is_none_or(|strategy| {
                                opt_double_str(&sub.strategy_version_ref)
                                    == proposed_binding_ver.as_deref()
                                    && opt_double_str(&sub.strategy_digest)
                                        == Some(strategy.strategy_digest.as_str())
                            });
                            if prof_ok && strat_ok {
                                Some(models::SubAccountBindingResponse {
                                    valid: true,
                                    applied: true,
                                    target: "sub_account".into(),
                                    account_id: account_id.clone(),
                                    sub_account_id: Some(Some(sub_id.clone())),
                                    risk_profile_digest: Some(req.risk_profile.as_ref().and_then(
                                        |_| {
                                            sub.risk_profile
                                                .as_ref()
                                                .and_then(|p| p.as_deref())
                                                .map(|p| p.digest.clone())
                                        },
                                    )),
                                    strategy_version_ref: Some(proposed_binding_ver.clone()),
                                    dominance_violations: Vec::new(),
                                    state_breaches: Vec::new(),
                                })
                            } else {
                                None
                            }
                        })
                };
                if let Some(resp_body) = reconciled {
                    return retry.reconciled(&state, &ctx, resp_body).await;
                }
            }
            match retry.record(&state, &ctx, None).await {
                Ok(writer) => Some(writer),
                Err(resp) => return resp,
            }
        }
        Ok(IntentDecision::ProceedFresh(writer)) => Some(writer),
        Err(Ok(resp)) => return resp,
        Err(Err(err)) => return db_unavailable_response(err),
    };

    let upstream_req = models::SubAccountBindingRequest {
        target: req.target.clone(),
        sub_account_id: req.sub_account_id.map(Some),
        dry_run: Some(req.dry_run),
        risk_profile: req
            .risk_profile
            .as_ref()
            .map(|p| Some(Box::new(p.to_finance_model()))),
        strategy: req
            .strategy
            .as_ref()
            .map(|s| Some(Box::new(s.to_finance_model()))),
    };
    let res = state
        .finance
        .call_subaccounts(|cfg| {
            let (id, payload) = (account_id.clone(), upstream_req.clone());
            async move { sub_api::subaccount_bind_profile_or_strategy(&cfg, &id, payload).await }
        })
        .await;

    settle_upstream_result(
        writer,
        &ctx,
        res,
        |resp| {
            validate_binding_response(resp, &account_id)
                && resp.target == req.target
                && opt_double_str(&resp.sub_account_id).unwrap_or_default() == sub_id
                && opt_double_str(&resp.strategy_version_ref) == proposed_binding_ver.as_deref()
                && resp.applied != req.dry_run
        },
        |resp, settled| {
            if let Some(dig) = opt_double_str(&resp.risk_profile_digest) {
                settled.risk_profile_version = match &settled.risk_profile_version {
                    Some(prefix) => Some(format!("{prefix}:{dig}")),
                    None => Some(dig.to_owned()),
                };
            }
            if let Some(sref) = opt_double_str(&resp.strategy_version_ref) {
                settled.binding_version = Some(sref.to_owned());
            }
        },
    )
    .await
}

async fn reject_confirmation(
    state: &AppState,
    ctx: &AuditContext,
    status: StatusCode,
    code: &'static str,
    message: &'static str,
) -> Response {
    match record_failed_confirmation(state, ctx, status, code).await {
        Ok(true) => api_error(
            StatusCode::CONFLICT,
            "idempotency_key_conflict",
            "Idempotency-Key was already used for a different request",
        ),
        Ok(false) => api_error(status, code, message),
        Err(err) => db_unavailable_response(err),
    }
}

// Only the legacy standalone ledger can run without a lab. Losing the
// managed bridge must not turn a production deployment into that mode.
async fn require_approval(
    state: &AppState,
    ctx: &AuditContext,
    digest: &str,
) -> Result<(), Response> {
    if (state.config.ops.managed() || state.config.strategy_lab.is_some())
        && !crate::strategy_lab::approved_strategy(
            state,
            ctx.binding_version.as_deref().unwrap_or_default(),
            digest,
        )
        .await?
    {
        return Err(reject_confirmation(
            state,
            ctx,
            StatusCode::CONFLICT,
            "strategy_approval_required",
            "Refresh account strategies and select an approved version and digest",
        )
        .await);
    }
    Ok(())
}

// Compare the host's actual child identity, not just its channel. An older
// host without the digest and revision cannot attest to a child binding.
fn confirmed_host_target(
    entities: &Value,
    account_id: &str,
    conf: &ExecutionModeConfirmation,
) -> bool {
    fn unique<'a>(rows: &'a Value, id: &str) -> Option<&'a Value> {
        let mut found = rows.as_array()?.iter().filter(|row| row["id"] == id);
        let row = found.next()?;
        found.next().is_none().then_some(row)
    }
    let Some(entity) = unique(entities, account_id) else {
        return false;
    };
    let Some(sid) = conf.sub_account_id.as_deref() else {
        return true;
    };
    let Some(child) = unique(&entity["children"], sid) else {
        return false;
    };
    let (Some(plan), Some(version)) = (child["plan"].as_str(), child["version"].as_str()) else {
        return false;
    };
    child["switch"] == "steady"
        && valid_strategy_id(plan)
        && valid_strategy_version(version)
        && conf
            .strategy_version_ref
            .as_deref()
            .and_then(|v| v.split_once("@v"))
            == Some((plan, version))
        && conf
            .strategy_digest
            .as_deref()
            .is_some_and(|d| valid_hex64(d) && child["digest"] == d)
        && conf
            .binding_revision
            .is_some_and(|rev| rev > 0 && child["bindingRevision"] == rev)
}

// The host has already issued the permit and committed the Live grant to the
// Finance ledger. A browser is not an issuer. Its reference only names the
// permit it saw, so a replacement permit cannot arm an old confirmation.
fn confirmed_host_channel(
    channels: &Value,
    account_id: &str,
    confirmation: &mut ExecutionModeConfirmation,
    now: i64,
) -> bool {
    let environment = confirmation.environment.as_str();
    let Some(slot) = channels.get(environment) else {
        return false;
    };
    if !matches!(environment, "paper" | "live")
        || confirmation.masked_account_id != account_id
        || slot["targetAccountId"] != account_id
        || slot["configured"] != true
        || slot["armed"] != true
        || slot["simulated"] != false
        || !confirmed_host_target(&slot["entities"], account_id, confirmation)
    {
        return false;
    }
    if environment == "paper" {
        return confirmation.live_grant_ref.is_none()
            && confirmation.expires_ns.is_none()
            && confirmation.persistent.is_none();
    }
    let grant = &slot["liveGrant"];
    let Some(reference) = confirmation.live_grant_ref.as_deref() else {
        return false;
    };
    if !valid_grant_ref(reference)
        || !reference.strip_prefix("grant-live-").is_some_and(|suffix| {
            suffix.len() == 32
                && suffix
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        })
        || grant["reference"] != reference
        || grant["accountId"] != account_id
    {
        return false;
    }
    let ns = |field: &str| {
        grant[field]
            .as_str()
            .filter(|value| value.len() == 19 && value.bytes().all(|c| c.is_ascii_digit()))
            .and_then(|v| v.parse::<i64>().ok())
    };
    let Some(issued) = ns("issuedNs") else {
        return false;
    };
    if issued <= 0 || issued > now {
        return false;
    }
    let host_persistent = grant.get("persistent").and_then(Value::as_bool) == Some(true);
    if host_persistent {
        if grant.get("expiresNs").is_some_and(|v| !v.is_null())
            || confirmation.persistent == Some(false)
            || confirmation.expires_ns.is_some()
        {
            return false;
        }
        confirmation.persistent = Some(true);
        return true;
    }
    // Temporary host grants must never be silently upgraded to persistent.
    if confirmation.persistent == Some(true) {
        return false;
    }
    let Some(expiry) = ns("expiresNs") else {
        return false;
    };
    if expiry <= now
        || expiry - issued > MAX_LIVE_TTL_NS
        || confirmation.expires_ns.is_some_and(|v| v != expiry)
    {
        return false;
    }
    // Retain exact i64 precision for the subsequent Finance ledger comparison.
    confirmation.expires_ns = Some(expiry);
    true
}

fn verify_execution_confirmation(
    account_id: &str,
    req: &GatewaySetExecutionModeRequest,
    conf: &ExecutionModeConfirmation,
    entity: &models::EntityAccountView,
    ext: &EntityValuationExtension,
) -> Result<Value, (StatusCode, &'static str, &'static str)> {
    if !alias(&conf.masked_account_id)
        || conf.masked_account_id != account_id
        || entity.account_id != account_id
    {
        return Err((
            StatusCode::CONFLICT,
            "confirmation_mismatch",
            "Confirmation masked_account_id does not match target entity account",
        ));
    }
    if conf.environment != entity.environment {
        return Err((
            StatusCode::CONFLICT,
            "confirmation_mismatch",
            "Confirmation environment does not match entity account environment",
        ));
    }
    if conf.sub_account_id != req.sub_account_id {
        return Err((
            StatusCode::CONFLICT,
            "confirmation_mismatch",
            "Confirmation sub_account_id does not match target execution scope",
        ));
    }
    if !valid_hex64(&conf.risk_limits_digest) {
        return Err((
            StatusCode::BAD_REQUEST,
            "invalid_confirmation",
            "Confirmation risk_limits_digest must be a 64-character lowercase hex SHA-256",
        ));
    }

    let bound_profile = if let Some(sid) = req.sub_account_id.as_deref() {
        let Some(sub) = entity.sub_accounts.iter().find(|s| s.sub_account_id == sid) else {
            return Err((
                StatusCode::NOT_FOUND,
                "unknown_sub_account",
                "Virtual sub-account not found",
            ));
        };
        let Some(actual_strategy) = opt_double_str(&sub.strategy_version_ref) else {
            return Err((
                StatusCode::CONFLICT,
                "missing_strategy_binding",
                "A strategy version must be bound before arming execution_enabled",
            ));
        };
        if sub.switch_state != "steady"
            || opt_double_str(&sub.pending_strategy_ref).is_some()
            || opt_double_str(&sub.pending_strategy_digest).is_some()
            || conf.strategy_version_ref.as_deref() != Some(actual_strategy)
            || !conf.strategy_digest.as_deref().is_some_and(|digest| {
                valid_hex64(digest) && opt_double_str(&sub.strategy_digest) == Some(digest)
            })
            || sub.binding_revision == 0
            || conf.binding_revision != Some(sub.binding_revision)
        {
            return Err((
                StatusCode::CONFLICT,
                "confirmation_mismatch",
                "Read the current strategy version, digest and binding revision before confirming",
            ));
        }
        if !same_decimal(&conf.capital.0, &sub.allocated_capital) {
            return Err((
                StatusCode::CONFLICT,
                "confirmation_mismatch",
                "Confirmation capital does not match sub-account allocated_capital",
            ));
        }
        let Some(prof) = sub.risk_profile.as_ref().and_then(|p| p.as_deref()) else {
            return Err((
                StatusCode::CONFLICT,
                "missing_child_risk_profile",
                "Sub-account child risk profile must be bound before arming execution_enabled",
            ));
        };
        prof
    } else {
        if conf.strategy_version_ref.is_some()
            || conf.strategy_digest.is_some()
            || conf.binding_revision.is_some()
        {
            return Err((
                StatusCode::CONFLICT,
                "confirmation_mismatch",
                "Entity-level confirmation must not specify a sub-account strategy binding",
            ));
        }
        if !same_decimal(&conf.capital.0, &entity.verified_capital) {
            return Err((
                StatusCode::CONFLICT,
                "confirmation_mismatch",
                "Confirmation capital does not match entity verified_capital",
            ));
        }
        let Some(prof) = entity.risk_profile.as_ref().and_then(|p| p.as_deref()) else {
            return Err((
                StatusCode::CONFLICT,
                "missing_parent_risk_profile",
                "Entity parent risk profile must be bound before arming execution_enabled",
            ));
        };
        prof
    };

    if conf.risk_limits_digest != bound_profile.digest
        || !same_decimal(
            &conf.max_order_notional.0,
            &bound_profile.max_order_notional,
        )
        || !same_decimal(
            &conf.max_gross_exposure.0,
            &bound_profile.max_gross_exposure,
        )
        || !same_decimal(&conf.max_daily_loss.0, &bound_profile.max_daily_loss)
        || !same_decimal(&conf.max_drawdown_bps.0, &bound_profile.max_drawdown_bps)
    {
        return Err((
            StatusCode::CONFLICT,
            "confirmation_mismatch",
            "Confirmation risk limits or digest do not match current bound risk profile",
        ));
    }

    let mut confirmed_persistent = false;
    if entity.environment == "live" {
        let Some(grant_ref) = conf.live_grant_ref.as_deref() else {
            return Err((
                StatusCode::FORBIDDEN,
                "live_grant_reference_required",
                "Live execution requires a pre-authorized live_grant_ref",
            ));
        };
        if !valid_grant_ref(grant_ref) {
            return Err((
                StatusCode::BAD_REQUEST,
                "invalid_live_grant_reference",
                "Invalid live_grant_ref format (raw credentials and passwords are never accepted)",
            ));
        }
        let now = Utc::now().timestamp_nanos_opt().unwrap_or(i64::MAX);
        if let Some(grant) = &req.live_grant {
            if !valid_ref_token(&grant.operator) {
                return Err((
                    StatusCode::BAD_REQUEST,
                    "invalid_ttl_ns",
                    "Live grant requires a valid operator identifier",
                ));
            }
            if grant.issued_ns <= 0 {
                return Err((
                    StatusCode::BAD_REQUEST,
                    "invalid_issued_ns",
                    "Live grant issued_ns must be positive",
                ));
            }
            if grant.issued_ns > now {
                return Err((
                    StatusCode::FORBIDDEN,
                    "live_authorization_stale_issuance",
                    "Live authorization was issued in the future",
                ));
            }
            if grant.persistent {
                if conf.persistent == Some(false) {
                    return Err((
                        StatusCode::CONFLICT,
                        "confirmation_mismatch",
                        "Confirmation persistent flag does not match persistent Live authorization",
                    ));
                }
                if conf.expires_ns.is_some() {
                    return Err((
                        StatusCode::CONFLICT,
                        "confirmation_mismatch",
                        "Persistent Live authorization must not specify expires_ns",
                    ));
                }
                confirmed_persistent = true;
            } else {
                let Some(ttl_ns) = grant.ttl_ns.filter(|t| (1..=MAX_LIVE_TTL_NS).contains(t))
                else {
                    return Err((
                        StatusCode::BAD_REQUEST,
                        "invalid_ttl_ns",
                        "Live grant ttl_ns must be within 1..=8h with a valid operator identifier",
                    ));
                };
                if conf.persistent == Some(true) {
                    return Err((
                        StatusCode::CONFLICT,
                        "confirmation_mismatch",
                        "Temporary Live grant cannot be confirmed as persistent",
                    ));
                }
                let Some(confirmed_exp) = conf.expires_ns else {
                    return Err((
                        StatusCode::FORBIDDEN,
                        "live_grant_expiry_required",
                        "Live execution confirmation requires explicit temporary grant expires_ns",
                    ));
                };
                let Some(actual_exp) = grant
                    .issued_ns
                    .checked_add(ttl_ns)
                    .filter(|expiry| *expiry > now)
                else {
                    return Err((
                        StatusCode::FORBIDDEN,
                        "live_authorization_missing",
                        "Explicit non-expired temporary Live authorization grant is required",
                    ));
                };
                if confirmed_exp != actual_exp {
                    return Err((
                        StatusCode::CONFLICT,
                        "confirmation_mismatch",
                        "Confirmation expires_ns does not match temporary Live grant expiry",
                    ));
                }
            }
        } else if ext.is_persistent_live_grant(entity) {
            if conf.persistent == Some(false) {
                return Err((
                    StatusCode::CONFLICT,
                    "confirmation_mismatch",
                    "Confirmation persistent flag does not match active persistent Live authorization",
                ));
            }
            if conf.expires_ns.is_some() {
                return Err((
                    StatusCode::CONFLICT,
                    "confirmation_mismatch",
                    "Active persistent Live authorization has no expires_ns",
                ));
            }
            confirmed_persistent = true;
        } else if entity.live_authorized {
            // Existing temporary Live grant: never silently upgrade to persistent.
            if conf.persistent == Some(true) {
                return Err((
                    StatusCode::CONFLICT,
                    "confirmation_mismatch",
                    "Temporary Live grant cannot be confirmed as persistent",
                ));
            }
            let Some(confirmed_exp) = conf.expires_ns else {
                return Err((
                    StatusCode::FORBIDDEN,
                    "live_grant_expiry_required",
                    "Live execution confirmation requires explicit temporary grant expires_ns",
                ));
            };
            let Some(actual_exp) = entity
                .live_grant_expires_ns
                .flatten()
                .filter(|expiry| *expiry > now)
            else {
                return Err((
                    StatusCode::FORBIDDEN,
                    "live_authorization_missing",
                    "Explicit non-expired temporary Live authorization grant is required",
                ));
            };
            if confirmed_exp != actual_exp {
                return Err((
                    StatusCode::CONFLICT,
                    "confirmation_mismatch",
                    "Confirmation expires_ns does not match temporary Live grant expiry",
                ));
            }
        } else {
            if entity
                .block_reasons
                .iter()
                .any(|r| r == "live_authorization_account_changed")
            {
                return Err((
                    StatusCode::FORBIDDEN,
                    "live_authorization_account_changed",
                    "Bound Live broker account changed; re-authorize Live execution",
                ));
            }
            if entity
                .block_reasons
                .iter()
                .any(|r| r == "live_authorization_profile_changed")
            {
                return Err((
                    StatusCode::FORBIDDEN,
                    "live_authorization_profile_changed",
                    "Entity parent risk profile changed; re-authorize Live execution",
                ));
            }
            if entity
                .block_reasons
                .iter()
                .any(|r| r == "live_authorization_expired")
            {
                return Err((
                    StatusCode::FORBIDDEN,
                    "live_authorization_expired",
                    "Temporary Live authorization grant has expired",
                ));
            }
            if conf.expires_ns.is_none() && conf.persistent != Some(true) {
                return Err((
                    StatusCode::FORBIDDEN,
                    "live_grant_expiry_required",
                    "Live execution confirmation requires explicit temporary grant expires_ns",
                ));
            }
            return Err((
                StatusCode::FORBIDDEN,
                "live_authorization_missing",
                "Explicit active Live authorization grant (persistent or non-expired temporary) is required",
            ));
        }
    } else if conf.live_grant_ref.is_some()
        || conf.expires_ns.is_some()
        || conf.persistent.is_some()
        || req.live_grant.is_some()
    {
        return Err((
            StatusCode::BAD_REQUEST,
            "live_environment_required",
            "live_grant and live_grant_ref are only valid for live environment accounts",
        ));
    }

    Ok(json!({
        "environment": conf.environment,
        "masked_account_id": conf.masked_account_id,
        "sub_account_id": conf.sub_account_id,
        "strategy_version_ref": conf.strategy_version_ref,
        "strategy_digest": conf.strategy_digest,
        "binding_revision": conf.binding_revision,
        "capital": canonical_decimal(&conf.capital.0).unwrap_or_default(),
        "risk_limits_digest": conf.risk_limits_digest,
        "max_order_notional": canonical_decimal(&conf.max_order_notional.0).unwrap_or_default(),
        "max_gross_exposure": canonical_decimal(&conf.max_gross_exposure.0).unwrap_or_default(),
        "max_daily_loss": canonical_decimal(&conf.max_daily_loss.0).unwrap_or_default(),
        "max_drawdown_bps": canonical_decimal(&conf.max_drawdown_bps.0).unwrap_or_default(),
        "live_grant_ref": conf.live_grant_ref,
        "expires_ns": conf.expires_ns,
        "persistent": confirmed_persistent,
    }))
}

#[utoipa::path(
    post,
    path = "/api/v1/execution/subaccounts/{account_id}/mode",
    operation_id = "subaccount_set_execution_mode",
    security(("adminBearer" = []), ("adminSession" = [])),
    params(
        ("account_id" = String, Path, description = "Neutral entity account alias"),
        ("Idempotency-Key" = String, Header, description = "Stable idempotency key (1..128 visible ASCII characters)"),
        ("Origin" = Option<String>, Header, description = "Required with the session cookie"),
        ("X-CSRF-Token" = Option<String>, Header, description = "Required with the session cookie")
    ),
    request_body = GatewaySetExecutionModeRequest,
    responses(
        (status = 200, body = ref("#/components/schemas/EntityAccountView")),
        (status = 400, body = ErrorBody),
        (status = 401, body = ErrorBody),
        (status = 403, body = ErrorBody),
        (status = 404, body = ErrorBody),
        (status = 409, body = ErrorBody),
        (status = 413, body = ErrorBody),
        (status = 429, body = ErrorBody),
        (status = 502, body = ErrorBody),
        (status = 503, body = ErrorBody),
        (status = 504, body = ErrorBody)
    )
)]
pub(crate) async fn set_execution_mode(
    State(state): State<AppState>,
    headers: HeaderMap,
    raw_query: RawQuery,
    path: Result<Path<String>, PathRejection>,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    if let Err(resp) = ensure_accounts_enabled(&state) {
        return resp.into_response();
    }
    if let Err(resp) = ensure_no_query(raw_query) {
        return resp.into_response();
    }
    let Ok(Path(account_id)) = path else {
        return api_error(
            StatusCode::BAD_REQUEST,
            "invalid_subaccount_request",
            "Invalid entity account alias",
        );
    };
    if !alias(&account_id) {
        return api_error(
            StatusCode::BAD_REQUEST,
            "invalid_account_id",
            "Invalid neutral entity account alias",
        );
    }
    let idempotency_key = match extract_idempotency_key(&headers, true) {
        Ok(Some(k)) => k,
        Ok(None) => unreachable!(),
        Err(resp) => return resp.into_response(),
    };
    let mut req: GatewaySetExecutionModeRequest = match parse_strict_json(body) {
        Ok(v) => v,
        Err(resp) => return resp.into_response(),
    };
    if !matches!(
        req.mode.as_str(),
        "disabled" | "signal_only" | "execution_enabled"
    ) {
        return api_error(
            StatusCode::BAD_REQUEST,
            "invalid_execution_mode",
            "mode must be disabled, signal_only, or execution_enabled",
        );
    }
    if let Some(sid) = req.sub_account_id.as_deref()
        && !alias(sid)
    {
        return api_error(
            StatusCode::BAD_REQUEST,
            "invalid_sub_account_id",
            "Invalid virtual sub-account alias",
        );
    }
    let operator = req
        .operator
        .clone()
        .or_else(|| req.live_grant.as_ref().map(|g| g.operator.clone()))
        .unwrap_or_else(|| "admin".to_owned());
    if !valid_ref_token(&operator) {
        return api_error(
            StatusCode::BAD_REQUEST,
            "invalid_operator",
            "Invalid operator identifier",
        );
    }
    if req.mode == "execution_enabled" && req.confirmation.is_none() {
        return api_error(
            StatusCode::BAD_REQUEST,
            "confirmation_required",
            "Enabling execution_enabled requires an explicit confirmation payload matching current precheck state",
        );
    }

    if req.mode != "execution_enabled" && req.live_grant.is_some() {
        return api_error(
            StatusCode::BAD_REQUEST,
            "live_grant_requires_enable",
            "A temporary grant is only permitted when enabling execution",
        );
    }
    let managed = state.config.ops.managed();
    if managed && req.live_grant.is_some() {
        return api_error(
            StatusCode::FORBIDDEN,
            "host_grant_required",
            "Only the production host can issue a temporary grant",
        );
    }
    if managed
        && req.mode == "execution_enabled"
        && let Some(conf) = req.confirmation.as_mut()
        && conf.environment != "simulate"
    {
        let Some(channels) = crate::holder::current_channels(&state, &headers).await else {
            return api_error(
                StatusCode::FORBIDDEN,
                "host_channel_unknown",
                "Check the production host channel before enabling execution",
            );
        };
        if !confirmed_host_channel(
            &channels,
            &account_id,
            conf,
            Utc::now().timestamp_nanos_opt().unwrap_or(i64::MAX),
        ) {
            return api_error(
                StatusCode::FORBIDDEN,
                "host_channel_mismatch",
                "Confirm the current permit for this channel and account",
            );
        }
    }
    let request_sha256 = match sha256_json("set_execution_mode", &account_id, &req) {
        Ok(h) => h,
        Err(resp) => return resp.into_response(),
    };
    let sub_id = req.sub_account_id.clone().unwrap_or_default();
    let initial_meta = json!({
        "mode": req.mode,
        "has_confirmation": req.confirmation.is_some(),
        "strategy_digest": req.confirmation.as_ref().and_then(|c| c.strategy_digest.as_deref()).filter(|d| valid_hex64(d)),
        "binding_revision": req.confirmation.as_ref().and_then(|c| c.binding_revision),
        "has_live_grant": req.live_grant.is_some(),
    });
    let mut ctx = AuditContext {
        idempotency_key,
        request_id: extract_request_id(&headers),
        operator,
        auth_via: extract_auth_via(&headers),
        target_account_id: account_id.clone(),
        target_sub_account_id: sub_id.clone(),
        action_kind: "set_execution_mode",
        request_sha256,
        binding_version: req
            .confirmation
            .as_ref()
            .and_then(|c| c.strategy_version_ref.clone())
            .filter(|reference| valid_strategy_ref(reference)),
        risk_profile_version: req
            .confirmation
            .as_ref()
            .map(|c| c.risk_limits_digest.clone())
            .filter(|digest| valid_hex64(digest)),
        fence_version: None,
        confirmation_metadata: initial_meta,
    };

    // Check every enable request against the current Finance state, including
    // already enabled accounts. A stale confirmation cannot authorize a write.
    if let Some(conf) = &req.confirmation
        && req.mode == "execution_enabled"
    {
        let detail = match fetch_validated_detail(&state, &account_id).await {
            Ok(detail) => detail,
            Err(fault) => return fault.into_response(),
        };
        ctx.confirmation_metadata = match verify_execution_confirmation(
            &account_id,
            &req,
            conf,
            &detail.inner.entity,
            &detail.entity_extension,
        ) {
            Ok(verified) => verified,
            Err((status, code, message)) => {
                return reject_confirmation(&state, &ctx, status, code, message).await;
            }
        };
        if let Some(digest) = &conf.strategy_digest
            && let Err(response) = require_approval(&state, &ctx, digest).await
        {
            return response;
        }
    }

    let writer = match begin_audit_intent(&state, &ctx).await {
        Ok(IntentDecision::Replayed(snapshot)) => return Json(snapshot).into_response(),
        Ok(IntentDecision::NeedsReadBeforeRetry(retry)) => {
            let detail = match fetch_validated_detail(&state, &account_id).await {
                Ok(detail) => detail,
                Err(fault) => return fault.into_response(),
            };
            if let Some(conf) = &req.confirmation
                && req.mode == "execution_enabled"
                && let Err((status, code, message)) = verify_execution_confirmation(
                    &account_id,
                    &req,
                    conf,
                    &detail.inner.entity,
                    &detail.entity_extension,
                )
            {
                return api_error(status, code, message);
            }
            {
                let mode_matches = if let Some(sid) = req.sub_account_id.as_deref() {
                    detail
                        .inner
                        .entity
                        .sub_accounts
                        .iter()
                        .find(|s| s.sub_account_id == sid)
                        .is_some_and(|s| s.execution_mode == req.mode)
                } else {
                    detail.inner.entity.execution_mode == req.mode
                };
                let live_ok = detail.inner.entity.environment != "live"
                    || req.mode != "execution_enabled"
                    || (detail.inner.entity.live_authorized
                        && req.live_grant.as_ref().is_none_or(|g| {
                            if g.persistent {
                                detail.entity_extension.live_grant_persistent == Some(true)
                            } else {
                                detail.entity_extension.live_grant_persistent != Some(true)
                            }
                        }));
                if mode_matches && live_ok {
                    return retry
                        .reconciled(&state, &ctx, detail.into_entity_view())
                        .await;
                }
            }
            match retry.record(&state, &ctx, None).await {
                Ok(writer) => Some(writer),
                Err(resp) => return resp,
            }
        }
        Ok(IntentDecision::ProceedFresh(writer)) => Some(writer),
        Err(Ok(resp)) => return resp,
        Err(Err(err)) => return db_unavailable_response(err),
    };

    // Forward only the holder's verified child identity. Finance compares it
    // again in the transaction that arms the child, even across Web sessions.
    let binding = req
        .confirmation
        .as_ref()
        .filter(|_| req.mode == "execution_enabled" && req.sub_account_id.is_some());
    let upstream_req = UpstreamSetExecutionModeRequest {
        binding_revision: binding.and_then(|c| c.binding_revision),
        strategy_version_ref: binding.and_then(|c| c.strategy_version_ref.clone()),
        strategy_digest: binding.and_then(|c| c.strategy_digest.clone()),
        sub_account_id: req.sub_account_id.clone(),
        mode: req.mode.clone(),
        live_grant: req.live_grant.as_ref().map(|g| UpstreamLiveGrantSpec {
            operator: g.operator.clone(),
            issued_ns: g.issued_ns,
            ttl_ns: if g.persistent { None } else { g.ttl_ns },
            persistent: g.persistent,
        }),
    };
    let res = state
        .finance
        .call_subaccounts(|cfg| {
            let (id, payload) = (account_id.clone(), upstream_req.clone());
            async move { valuation::post_execution_mode_raw(&cfg, &id, payload).await }
        })
        .await;

    settle_upstream_result(
        writer,
        &ctx,
        res,
        |view| {
            let grant_mode_matches = req.live_grant.as_ref().is_none_or(|g| {
                if g.persistent {
                    view.inner.live_authorized
                        && view.extension.live_grant_persistent != Some(false)
                        && view.extension.live_grant_mode.as_deref() != Some("temporary")
                        && view.inner.live_grant_expires_ns.flatten().is_none()
                } else {
                    view.extension.live_grant_persistent != Some(true)
                        && view.extension.live_grant_mode.as_deref() != Some("persistent")
                }
            });
            view.inner.account_id == account_id
                && validate_wire_entity_view(view)
                && grant_mode_matches
                && (req.mode != "execution_enabled"
                    || req.confirmation.as_ref().is_some_and(|conf| {
                        verify_execution_confirmation(
                            &account_id,
                            &req,
                            conf,
                            &view.inner,
                            &view.extension,
                        )
                        .is_ok()
                            && req.sub_account_id.as_deref().map_or(
                                view.inner.execution_enabled,
                                |sid| {
                                    view.inner.sub_accounts.iter().any(|sub| {
                                        sub.sub_account_id == sid
                                            && sub.execution_enabled
                                            && sub.execution_mode == "execution_enabled"
                                    })
                                },
                            )
                    }))
        },
        |view, settled| {
            if let Some(sid) = req.sub_account_id.as_deref() {
                if let Some(sub) = view
                    .inner
                    .sub_accounts
                    .iter()
                    .find(|s| s.sub_account_id == sid)
                {
                    settled.binding_version = opt_double_str(&sub.strategy_version_ref)
                        .map(|s| format!("{s}#rev{}", sub.binding_revision));
                    settled.risk_profile_version = sub
                        .risk_profile
                        .as_ref()
                        .and_then(|p| p.as_deref())
                        .map(|p| format!("{}@v{}:{}", p.risk_profile_id, p.version, p.digest));
                }
            } else {
                settled.risk_profile_version = view
                    .inner
                    .risk_profile
                    .as_ref()
                    .and_then(|p| p.as_deref())
                    .map(|p| format!("{}@v{}:{}", p.risk_profile_id, p.version, p.digest));
            }
        },
    )
    .await
}

#[utoipa::path(
    post,
    path = "/api/v1/execution/subaccounts/{account_id}/strategy-switch",
    operation_id = "subaccount_strategy_switch",
    security(("adminBearer" = []), ("adminSession" = [])),
    params(
        ("account_id" = String, Path, description = "Neutral entity account alias"),
        ("Idempotency-Key" = String, Header, description = "Stable idempotency key (1..128 visible ASCII characters)"),
        ("Origin" = Option<String>, Header, description = "Required with the session cookie"),
        ("X-CSRF-Token" = Option<String>, Header, description = "Required with the session cookie")
    ),
    request_body = GatewayStrategySwitchRequest,
    responses(
        (status = 200, body = ref("#/components/schemas/StrategySwitchView")),
        (status = 400, body = ErrorBody),
        (status = 401, body = ErrorBody),
        (status = 403, body = ErrorBody),
        (status = 404, body = ErrorBody),
        (status = 409, body = ErrorBody),
        (status = 413, body = ErrorBody),
        (status = 429, body = ErrorBody),
        (status = 502, body = ErrorBody),
        (status = 503, body = ErrorBody),
        (status = 504, body = ErrorBody)
    )
)]
pub(crate) async fn strategy_switch(
    State(state): State<AppState>,
    headers: HeaderMap,
    raw_query: RawQuery,
    path: Result<Path<String>, PathRejection>,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    if let Err(resp) = ensure_accounts_enabled(&state) {
        return resp.into_response();
    }
    if let Err(resp) = ensure_no_query(raw_query) {
        return resp.into_response();
    }
    let Ok(Path(account_id)) = path else {
        return api_error(
            StatusCode::BAD_REQUEST,
            "invalid_subaccount_request",
            "Invalid entity account alias",
        );
    };
    if !alias(&account_id) {
        return api_error(
            StatusCode::BAD_REQUEST,
            "invalid_account_id",
            "Invalid neutral entity account alias",
        );
    }
    let idempotency_key = match extract_idempotency_key(&headers, true) {
        Ok(Some(k)) => k,
        Ok(None) => unreachable!(),
        Err(resp) => return resp.into_response(),
    };
    let req: GatewayStrategySwitchRequest = match parse_strict_json(body) {
        Ok(v) => v,
        Err(resp) => return resp.into_response(),
    };
    if !alias(&req.sub_account_id)
        || !valid_ref_token(&req.operator)
        || !matches!(req.action.as_str(), "begin" | "complete" | "abort")
    {
        return api_error(
            StatusCode::BAD_REQUEST,
            "invalid_subaccount_request",
            "Invalid sub_account_id, operator, or switch action",
        );
    }
    if req.binding_revision == 0 {
        return api_error(
            StatusCode::CONFLICT,
            "switch_state_changed_read_first",
            "Confirm the current binding revision before handoff",
        );
    }
    if !req.new_strategy.valid() {
        return api_error(
            StatusCode::BAD_REQUEST,
            "invalid_strategy_binding",
            "Specify the current binding revision and new strategy identifier, version and digest",
        );
    }
    if req.action == "complete"
        && !matches!(
            req.handoff_mode.as_deref(),
            Some("retain_legacy" | "transfer_to_new_binding")
        )
    {
        return api_error(
            StatusCode::BAD_REQUEST,
            "missing_handoff_mode",
            "handoff_mode ('retain_legacy' or 'transfer_to_new_binding') is required for complete",
        );
    }

    let expected_ref = req.new_strategy.version_ref();
    let request_sha256 = match sha256_json("strategy_switch", &account_id, &req) {
        Ok(h) => h,
        Err(resp) => return resp.into_response(),
    };
    let ctx = AuditContext {
        idempotency_key,
        request_id: extract_request_id(&headers),
        operator: req.operator.clone(),
        auth_via: extract_auth_via(&headers),
        target_account_id: account_id.clone(),
        target_sub_account_id: req.sub_account_id.clone(),
        action_kind: "strategy_switch",
        request_sha256,
        binding_version: Some(expected_ref.clone()),
        risk_profile_version: None,
        fence_version: None,
        confirmation_metadata: json!({
            "switch_action": req.action,
            "handoff_mode": req.handoff_mode,
            "strategy_digest": req.new_strategy.strategy_digest,
            "binding_revision": req.binding_revision,
        }),
    };

    if req.action != "abort"
        && let Err(response) =
            require_approval(&state, &ctx, &req.new_strategy.strategy_digest).await
    {
        return response;
    }
    let (mut writer, retry) = match begin_audit_intent(&state, &ctx).await {
        Ok(IntentDecision::Replayed(snapshot)) => return Json(snapshot).into_response(),
        Ok(IntentDecision::NeedsReadBeforeRetry(retry)) => (None, Some(retry)),
        Ok(IntentDecision::ProceedFresh(writer)) => (Some(writer), None),
        Err(Ok(resp)) => return resp,
        Err(Err(err)) => return db_unavailable_response(err),
    };

    // A switch may have begun in a different session. The pending identity
    // belongs to the Finance ledger. A past Web audit is not proof of it.
    let detail = match fetch_validated_detail(&state, &account_id).await {
        Ok(detail) => detail,
        Err(fault) => {
            if writer.is_some() {
                let _ = append_audit_row(
                    &mut writer,
                    &ctx,
                    "rejected",
                    Some(i32::from(fault.status.as_u16())),
                    fault.code(),
                    None,
                )
                .await;
            }
            return fault.into_response();
        }
    };
    let current = detail.inner.entity.sub_accounts.iter().find(|sub| {
        sub.sub_account_id == req.sub_account_id
            && sub.binding_revision == req.binding_revision
            && if req.action == "begin" {
                sub.switch_state == "steady"
                    && opt_double_str(&sub.strategy_version_ref).is_some()
                    && opt_double_str(&sub.strategy_digest).is_some()
                    && opt_double_str(&sub.pending_strategy_ref).is_none()
                    && opt_double_str(&sub.pending_strategy_digest).is_none()
            } else {
                matches!(
                    sub.switch_state.as_str(),
                    "pausing_old_binding" | "awaiting_handoff"
                ) && opt_double_str(&sub.pending_strategy_ref) == Some(expected_ref.as_str())
                    && opt_double_str(&sub.pending_strategy_digest)
                        == Some(req.new_strategy.strategy_digest.as_str())
            }
    });
    let Some(current) = current.filter(|_| {
        retry
            .as_ref()
            .is_none_or(|r| r.binding.as_deref() == Some(expected_ref.as_str()))
    }) else {
        let code = "switch_state_changed_read_first";
        if writer.is_some() {
            let _ = append_audit_row(&mut writer, &ctx, "rejected", Some(409), code, None).await;
        }
        return api_error(
            StatusCode::CONFLICT,
            code,
            "Read the current binding revision and verify the exact pending strategy before handoff",
        );
    };
    let previous_ref = opt_double_str(&current.strategy_version_ref);
    if let Some(retry) = retry {
        writer = match retry.record(&state, &ctx, None).await {
            Ok(writer) => Some(writer),
            Err(resp) => return resp,
        };
    }
    let sub_id_expected = req.sub_account_id.clone();
    let upstream_req = models::StrategySwitchRequest {
        binding_revision: Some(Some(req.binding_revision)),
        sub_account_id: req.sub_account_id,
        action: req.action.clone(),
        operator: req.operator,
        new_strategy: Some(Some(Box::new(req.new_strategy.to_finance_model()))),
        handoff_mode: req.handoff_mode.map(Some),
    };
    let res = state
        .finance
        .call_subaccounts(|cfg| {
            let (id, payload) = (account_id.clone(), upstream_req.clone());
            async move { sub_api::subaccount_strategy_switch(&cfg, &id, payload).await }
        })
        .await;

    settle_upstream_result(
        writer,
        &ctx,
        res,
        |view| {
            validate_switch_view(view, &account_id, &sub_id_expected)
                && !view.execution_enabled
                && match req.action.as_str() {
                    "begin" => {
                        view.switch_state != "steady"
                            && view.execution_mode == "pausing_old_binding"
                            && opt_double_str(&view.active_strategy_ref) == previous_ref
                            && view.binding_revision == req.binding_revision
                            && opt_double_str(&view.pending_strategy_ref) == Some(&expected_ref)
                            && opt_double_str(&view.pending_strategy_digest)
                                == Some(&req.new_strategy.strategy_digest)
                    }
                    "complete" => {
                        view.switch_state == "steady"
                            && view.execution_mode == "signal_only"
                            && opt_double_str(&view.active_strategy_ref) == Some(&expected_ref)
                            && req.binding_revision.checked_add(1) == Some(view.binding_revision)
                    }
                    "abort" => {
                        view.switch_state == "steady"
                            && opt_double_str(&view.active_strategy_ref) == previous_ref
                            && view.execution_mode
                                == if previous_ref.is_some() {
                                    "signal_only"
                                } else {
                                    "disabled"
                                }
                            && req.binding_revision.checked_add(1) == Some(view.binding_revision)
                    }
                    _ => false,
                }
        },
        |view, settled| {
            let strat = opt_double_str(&view.active_strategy_ref)
                .or_else(|| opt_double_str(&view.pending_strategy_ref))
                .unwrap_or("unassigned");
            settled.binding_version = Some(format!("{strat}#rev{}", view.binding_revision));
        },
    )
    .await
}

#[utoipa::path(
    post,
    path = "/api/v1/execution/stop-new-orders",
    operation_id = "execution_stop_new_orders",
    security(("adminBearer" = []), ("adminSession" = [])),
    params(
        ("Idempotency-Key" = Option<String>, Header, description = "Optional idempotency key (1..128 visible ASCII characters); auto-generated if omitted during emergency trigger"),
        ("Origin" = Option<String>, Header, description = "Required with the session cookie"),
        ("X-CSRF-Token" = Option<String>, Header, description = "Required with the session cookie")
    ),
    request_body = GatewayStopNewOrdersRequest,
    responses(
        (status = 200, body = ref("#/components/schemas/StopNewOrdersResponse")),
        (status = 400, body = ErrorBody),
        (status = 401, body = ErrorBody),
        (status = 403, body = ErrorBody),
        (status = 404, body = ErrorBody),
        (status = 409, body = ErrorBody),
        (status = 413, body = ErrorBody),
        (status = 429, body = ErrorBody),
        (status = 502, body = ErrorBody),
        (status = 503, body = ErrorBody),
        (status = 504, body = ErrorBody)
    )
)]
pub(crate) async fn stop_new_orders(
    State(state): State<AppState>,
    headers: HeaderMap,
    raw_query: RawQuery,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    if let Err(resp) = ensure_accounts_enabled(&state) {
        return resp.into_response();
    }
    if let Err(resp) = ensure_no_query(raw_query) {
        return resp.into_response();
    }
    let request_id = extract_request_id(&headers);
    let idempotency_key = match extract_idempotency_key(&headers, false) {
        Ok(Some(k)) => k,
        Ok(None) => format!("emergency-{request_id}"),
        Err(resp) => return resp.into_response(),
    };
    let req: GatewayStopNewOrdersRequest = match parse_strict_json(body) {
        Ok(v) => v,
        Err(resp) => return resp.into_response(),
    };
    if !matches!(req.scope.as_str(), "sub_account" | "entity" | "global")
        || !matches!(req.action.as_str(), "trigger" | "clear")
        || !valid_ref_token(&req.operator)
        || !valid_ref_token(&req.reason)
    {
        return api_error(
            StatusCode::BAD_REQUEST,
            "invalid_subaccount_request",
            "Invalid stop_new_orders scope, action, operator, or reason",
        );
    }
    let (aid, sid) = match req.scope.as_str() {
        "global" => {
            if req.account_id.is_some() || req.sub_account_id.is_some() {
                return api_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_fence_target",
                    "global scope must not specify account_id or sub_account_id",
                );
            }
            (String::new(), String::new())
        }
        "entity" => {
            let Some(a) = req.account_id.as_deref() else {
                return api_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_fence_target",
                    "entity scope requires account_id",
                );
            };
            if !alias(a) || req.sub_account_id.is_some() {
                return api_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_fence_target",
                    "entity scope requires a valid neutral account_id and no sub_account_id",
                );
            }
            (a.to_owned(), String::new())
        }
        "sub_account" => {
            let (Some(a), Some(s)) = (req.account_id.as_deref(), req.sub_account_id.as_deref())
            else {
                return api_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_fence_target",
                    "sub_account scope requires account_id and sub_account_id",
                );
            };
            if !alias(a) || !alias(s) {
                return api_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_fence_target",
                    "Invalid neutral account_id or sub_account_id",
                );
            }
            (a.to_owned(), s.to_owned())
        }
        _ => unreachable!(),
    };

    let request_sha256 = match sha256_json("stop_new_orders", &aid, &req) {
        Ok(h) => h,
        Err(resp) => return resp.into_response(),
    };
    let ctx = AuditContext {
        idempotency_key,
        request_id,
        operator: req.operator.clone(),
        auth_via: extract_auth_via(&headers),
        target_account_id: aid.clone(),
        target_sub_account_id: sid.clone(),
        action_kind: "stop_new_orders",
        request_sha256,
        binding_version: None,
        risk_profile_version: None,
        fence_version: Some(format!("{}:{}:{}:{}", req.action, req.scope, aid, sid)),
        confirmation_metadata: json!({
            "scope": req.scope,
            "action": req.action,
            "allow_close_only": req.allow_close_only,
            "reason": req.reason,
        }),
    };

    let writer = match begin_audit_intent(&state, &ctx).await {
        Ok(IntentDecision::Replayed(snapshot)) => return Json(snapshot).into_response(),
        Ok(IntentDecision::NeedsReadBeforeRetry(retry)) => {
            let overview = state
                .finance
                .call_subaccounts(|cfg| {
                    let filter = (!aid.is_empty()).then_some(aid.clone());
                    async move { valuation::fetch_overview_raw(&cfg, filter.as_deref(), None).await }
                })
                .await;
            match overview {
                Ok(view)
                    if validate_wire_overview(&view, req.account_id.as_deref(), None)
                        && (aid.is_empty() || view.inner.entities.len() == 1) =>
                {
                    let active = view
                        .inner
                        .global_fence
                        .as_ref()
                        .and_then(|f| f.as_deref())
                        .into_iter()
                        .chain(view.inner.entities.iter().flat_map(|e| &e.active_fences))
                        .any(|f| {
                            f.active
                                && f.scope == req.scope
                                && f.account_id == aid
                                && f.sub_account_id == sid
                        });
                    if active == (req.action == "trigger") {
                        return api_error(
                            StatusCode::CONFLICT,
                            "fence_state_observed_read_first",
                            "Requested fence state already observed. Inspect the overview and open orders before issuing another change",
                        );
                    }
                }
                Ok(_) => return Fault::invalid_response().into_response(),
                Err(fault) => return fault.into_response(),
            }
            match retry.record(&state, &ctx, None).await {
                Ok(writer) => Some(writer),
                Err(resp) => return resp,
            }
        }
        Ok(IntentDecision::ProceedFresh(writer)) => Some(writer),
        Err(Ok(resp)) => return resp,
        Err(Err(err)) if req.action == "trigger" => {
            // Emergency stop_new_orders trigger MUST remain available even if PostgreSQL is down!
            tracing::error!(
                %err,
                scope = %req.scope,
                account_id = %aid,
                sub_account_id = %sid,
                "audit database unavailable during emergency stop_new_orders trigger; forwarding fence"
            );
            None
        }
        Err(Err(err)) => return db_unavailable_response(err),
    };

    let upstream_req = models::StopNewOrdersRequest {
        scope: req.scope,
        action: Some(req.action),
        account_id: req.account_id.map(Some),
        sub_account_id: req.sub_account_id.map(Some),
        operator: req.operator,
        reason: req.reason,
        allow_close_only: Some(req.allow_close_only),
    };
    let res = state
        .finance
        .call_subaccounts(|cfg| {
            let payload = upstream_req.clone();
            async move { sub_api::execution_stop_new_orders(&cfg, payload).await }
        })
        .await;

    settle_upstream_result(
        writer,
        &ctx,
        res,
        validate_stop_fence_response,
        |resp, settled| {
            settled.fence_version = Some(format!(
                "{}:{}:{}:{}@{}",
                if resp.fence.active {
                    "active"
                } else {
                    "cleared"
                },
                resp.fence.scope,
                resp.fence.account_id,
                resp.fence.sub_account_id,
                resp.fence.triggered_at_ns
            ));
        },
    )
    .await
}

// --- OpenAPI Registration ---

#[derive(OpenApi)]
#[openapi(
    paths(
        allocate,
        bind,
        set_execution_mode,
        strategy_switch,
        stop_new_orders,
        audit::audit
    ),
    components(schemas(
        audit::SubaccountAuditPage,
        audit::SubaccountAuditEntry,
        GatewayAllocationRequest,
        GatewayRiskProfileSpec,
        GatewayStrategyBindingSpec,
        GatewayBindingRequest,
        ExecutionModeConfirmation,
        GatewayLiveGrantSpec,
        GatewaySetExecutionModeRequest,
        GatewayStrategySwitchRequest,
        GatewayStopNewOrdersRequest
    ))
)]
pub(crate) struct SubaccountsApi;

pub(crate) fn register_openapi(spec: &mut Value, upstream: &Value) {
    for (path, op_id) in [
        (OVERVIEW, "subaccount_overview"),
        (DETAIL, "subaccount_entity_detail"),
    ] {
        let mut item = upstream["paths"][path].clone();
        let operation = &mut item["get"];
        operation["operationId"] = json!(op_id);
        operation["security"] = json!([{"adminBearer": []}, {"adminSession": []}]);
        let responses = operation["responses"]
            .as_object_mut()
            .expect("subaccount GET responses");
        responses.remove("500");
        for (status, description) in [
            ("401", "Authentication required"),
            ("403", "Product access denied"),
            ("502", "Finance response error"),
            ("503", "Finance unavailable"),
            ("504", "Finance read timed out"),
        ] {
            responses.insert(
                status.into(),
                json!({
                    "description": description,
                    "content": {
                        "application/json": {
                            "schema": {"$ref": "#/components/schemas/ErrorBody"}
                        }
                    }
                }),
            );
        }
        crate::market_options::register_referenced_schemas(
            &item["get"]["responses"]["200"],
            &mut spec["components"]["schemas"],
            &upstream["components"]["schemas"],
        );
        spec["paths"][path] = item;
    }

    for upstream_write_path in [
        ALLOCATIONS,
        BINDINGS,
        EXECUTION_MODE,
        STRATEGY_SWITCH,
        STOP_NEW_ORDERS,
    ] {
        crate::market_options::register_referenced_schemas(
            &upstream["paths"][upstream_write_path]["post"]["responses"]["200"],
            &mut spec["components"]["schemas"],
            &upstream["components"]["schemas"],
        );
    }

    valuation::register_openapi_schemas(spec);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_contract_amount_is_not_future_equity_or_an_option_underlying() {
        assert!(matches_mark("-2", "1.25", "50", "-125.000"));
        assert!(!matches_mark("-2", "1.25", "50", "250"));
        assert!(matches_mark(
            "9007199254740993",
            "0.00000000000000000000000000000001",
            "1",
            "0.00000000000000009007199254740993"
        ));
        assert!(matches_mark(
            "0.25",
            "0.00000000000000000000000000000006",
            "1",
            "0.00000000000000000000000000000001"
        ));
        let mut row = serde_json::json!({
            "symbol":"ES-20270319","asset":"future","quantity_unit":"contract","quantity":"1","currency":"USD",
            "multiplier":"50","mark_price":"6000.25","cost_basis":"300000","mark_amount":"300012.5","market_value":null,
            "unrealized_pnl":"12.5"
        });
        let check = |v: serde_json::Value| validate_holding(&serde_json::from_value(v).unwrap());
        assert!(check(row.clone()));
        for (key, value) in [
            ("quantity_unit", "share"),
            ("multiplier", "1"),
            ("mark_amount", "6000.25"),
            ("market_value", "300012.5"),
            ("quantity", "0.5"),
        ] {
            let mut bad = row.clone();
            bad[key] = value.into();
            assert!(!check(bad), "{key}");
        }
        row["asset"] = "option".into();
        row["market_value"] = "300012.50".into();
        assert!(check(row));
    }

    #[test]
    fn canonical_decimal_normalizes_exact_strings_without_float() {
        assert_eq!(canonical_decimal("0"), Some("0".to_owned()));
        assert_eq!(canonical_decimal("-0.0000"), Some("0".to_owned()));
        assert_eq!(canonical_decimal("50000.00"), Some("50000".to_owned()));
        assert_eq!(
            canonical_decimal("9007199254740993.123456789000"),
            Some("9007199254740993.123456789".to_owned())
        );
        assert!(same_decimal("100000", "100000.0000"));
        assert!(!same_decimal("100000.0001", "100000"));
        assert_eq!(canonical_decimal("NaN"), None);
        assert_eq!(canonical_decimal("1e5"), None);
        assert_eq!(canonical_decimal("01.5"), None);
    }

    #[test]
    fn strategy_ref_limits_apply_to_each_part_for_writes_and_readback() {
        let valid = |id_len, ver_len| {
            let strategy = GatewayStrategyBindingSpec {
                strategy_id: "z".repeat(id_len),
                strategy_version: "1".repeat(ver_len),
                strategy_digest: "a".repeat(64),
            };
            assert_eq!(
                valid_strategy_ref(&strategy.version_ref()),
                strategy.valid()
            );
            strategy.valid()
        };
        assert!(valid(76, 1)); // 79 in total
        assert!(valid(77, 1)); // previously rejected at 80
        assert!(valid(79, 32));
        assert!(!valid(80, 1));
        assert!(!valid(1, 33));
        for invalid in [
            "u1234567@v1",
            "name@v",
            "name@v1@v2",
            "name@vdu123456",
            &"x".repeat(80),
        ] {
            assert!(!valid_strategy_ref(invalid), "{invalid}");
        }
        assert!(valid_strategy_ref("legacy_label"));
    }

    #[test]
    fn account_strategy_selection_and_permit_require_named_fields() {
        let strategy = json!(["trend", "1", "a".repeat(64)]);
        let binding = json!({"target":"sub_account","sub_account_id":"alpha","strategy":strategy});
        let switch = json!({"action":"complete","operator":"admin","sub_account_id":"alpha",
            "binding_revision":1,"new_strategy":strategy,"handoff_mode":"retain_legacy"});
        let permit = json!({"mode":"execution_enabled","live_grant":["admin",10,100]});
        assert!(serde_json::from_str::<GatewayBindingRequest>(&binding.to_string()).is_err());
        assert!(serde_json::from_str::<GatewayStrategySwitchRequest>(&switch.to_string()).is_err());
        assert!(
            serde_json::from_str::<GatewaySetExecutionModeRequest>(&permit.to_string()).is_err()
        );
    }

    #[test]
    fn portfolio_decimal_rejects_json_numbers_and_floats() {
        let ok: Result<GatewayAllocationRequest, _> =
            serde_json::from_str(r#"{"mode":"fixed","allocations":{"alpha_sub":"25000.50"}}"#);
        assert!(ok.is_ok());

        let float_rejected: Result<GatewayAllocationRequest, _> =
            serde_json::from_str(r#"{"mode":"fixed","allocations":{"alpha_sub":25000.5}}"#);
        assert!(float_rejected.is_err());

        let int_rejected: Result<GatewayAllocationRequest, _> =
            serde_json::from_str(r#"{"mode":"fixed","allocations":{"alpha_sub":25000}}"#);
        assert!(int_rejected.is_err());
    }

    #[test]
    fn validators_reject_raw_ibkr_account_numbers_and_credential_strings() {
        assert!(alias("paper_main"));
        assert!(alias("live_primary_01"));
        assert!(!alias("du1234567"));
        assert!(!alias("u9876543"));
        assert!(valid_grant_ref("grant-live-20261226-slot1"));
        assert!(!valid_grant_ref("grant-du1234567"));
        let bad_pw = format!("ib_{}_ref", "pass".to_owned() + "word");
        assert!(!valid_grant_ref(&bad_pw));
    }

    #[test]
    fn overview_accepts_empty_upstream_states_without_accepting_bogus_entities() {
        let mut page = models::SubAccountOverview::default();
        for state in ["unconfigured", "disabled", "disconnected"] {
            page.state = state.into();
            assert!(validate_overview(&page, Some("other"), Some("paper")));
            page.entities.push(Default::default());
            assert!(!validate_overview(&page, None, None));
            page.entities.clear();
        }
        for state in ["available", "unknown"] {
            page.state = state.into();
            assert!(!validate_overview(&page, None, None));
        }
        page.state = "unconfigured".into();
        page.global_fence = Some(Some(Default::default()));
        assert!(!validate_overview(&page, None, None));
    }

    #[test]
    fn finance_attribution_statuses_require_matching_venue_and_missing_evidence() {
        let mut b = models::AttributionBucketView {
            venue_bucket: "signal_hypothetical".into(),
            completeness_status: "hypothetical_unfilled".into(),
            net_realized_pnl: Some(None),
            ..Default::default()
        };
        assert!(validate_attribution_bucket(&b, "signal_hypothetical", true));
        b.total_filled_shares_abs = 1;
        assert!(!validate_attribution_bucket(
            &b,
            "signal_hypothetical",
            true
        ));
        b.total_filled_shares_abs = 0;
        b.venue_bucket = "simulation".into();
        assert!(!validate_attribution_bucket(&b, "simulation", false));
        b.completeness_status = "unknown".into();
        assert!(!validate_attribution_bucket(&b, "simulation", false));
        for reason in ["missing_quote", "missing_realized_pnl", "missing_fee"] {
            b.unknown_reasons = vec![reason.into()];
            assert!(validate_attribution_bucket(&b, "simulation", false));
        }
        b.completeness_status = "complete".into();
        assert!(!validate_attribution_bucket(&b, "simulation", false));
    }

    #[test]
    fn attribution_validator_forbids_hypothetical_or_unknown_realized_pnl() {
        let mut valid_hyp = models::AttributionBucketView {
            venue_bucket: "signal_hypothetical".into(),
            completeness_status: "hypothetical".into(),
            counts_toward_realized_pnl: false,
            event_count: 3,
            filled_event_count: 0,
            total_filled_shares_abs: 0,
            unknown_reasons: vec!["unfilled_signal_only".into()],
            ..Default::default()
        };
        assert!(validate_attribution_bucket(
            &valid_hyp,
            "signal_hypothetical",
            true
        ));

        // Counting signal_hypothetical toward realized PnL MUST be rejected!
        valid_hyp.counts_toward_realized_pnl = true;
        assert!(!validate_attribution_bucket(
            &valid_hyp,
            "signal_hypothetical",
            true
        ));
        valid_hyp.counts_toward_realized_pnl = false;
        valid_hyp.net_realized_pnl = Some(Some("12.50".into()));
        assert!(!validate_attribution_bucket(
            &valid_hyp,
            "signal_hypothetical",
            true
        ));

        // An "unknown" paper/live bucket (missing fee/quote/reconciliation) cannot report realized PnL!
        let mut unknown_live = models::AttributionBucketView {
            venue_bucket: "live".into(),
            completeness_status: "unknown".into(),
            counts_toward_realized_pnl: false,
            event_count: 1,
            filled_event_count: 1,
            total_filled_shares_abs: 10,
            unknown_reasons: vec!["fee_pending".into()],
            ..Default::default()
        };
        assert!(validate_attribution_bucket(&unknown_live, "live", false));
        unknown_live.net_realized_pnl = Some(Some("5.00".into()));
        assert!(!validate_attribution_bucket(&unknown_live, "live", false));
    }

    #[test]
    fn verify_execution_confirmation_enforces_exact_match_and_live_grant() {
        let digest = "d".repeat(64);
        let mut prof = models::BoundRiskProfileView::new(
            digest.clone(),
            false,
            "30000".into(),
            "2000".into(),
            20,
            "300".into(),
            "30000".into(),
            "10000".into(),
            3_000_000_000,
            30_000_000_000,
            "child_strict".into(),
            1,
        );
        prof.max_symbol_notional = Some(Some("10000".into()));
        let util = models::RiskUtilizationView::new("0".into(), 0, "0".into());
        let mut sub = models::VirtualSubAccountView::new(
            "40000".into(),
            "40000".into(),
            1,
            vec![],
            "0".into(),
            "40000".into(),
            false,
            "signal_only".into(),
            "0".into(),
            HashMap::new(),
            vec![],
            "0".into(),
            "0".into(),
            util.clone(),
            "alpha_sub".into(),
            "steady".into(),
        );
        sub.strategy_version_ref = Some(Some("alpha_trend@v1.0.0".into()));
        sub.strategy_digest = Some(Some("a".repeat(64)));
        sub.risk_profile = Some(Some(Box::new(prof.clone())));
        let conn = models::EntityConnectionView::new(true, true, "connected".into(), "ibkr".into());
        let rec = models::EntityReconciliationView::new(
            true,
            false,
            "0".into(),
            "0".into(),
            HashMap::new(),
            true,
            vec![],
        );
        let mut entity = models::EntityAccountView::new(
            "live_main".into(),
            vec![],
            "40000".into(),
            vec![],
            conn,
            "0".into(),
            "USD".into(),
            "100000".into(),
            "live".into(),
            "100000".into(),
            false,
            "disabled".into(),
            "0".into(),
            false,
            "netting".into(),
            "0".into(),
            rec,
            "0".into(),
            util,
            vec![sub],
            "60000".into(),
            "100000".into(),
        );
        entity.risk_profile = Some(Some(Box::new(prof)));

        let ext = EntityValuationExtension::default();
        let base_conf = ExecutionModeConfirmation {
            environment: "live".into(),
            masked_account_id: "live_main".into(),
            sub_account_id: Some("alpha_sub".into()),
            strategy_version_ref: Some("alpha_trend@v1.0.0".into()),
            strategy_digest: Some("a".repeat(64)),
            binding_revision: Some(1),
            capital: PortfolioDecimal("40000.00".into()),
            risk_limits_digest: digest,
            max_order_notional: PortfolioDecimal("10000.00".into()),
            max_gross_exposure: PortfolioDecimal("30000".into()),
            max_daily_loss: PortfolioDecimal("2000".into()),
            max_drawdown_bps: PortfolioDecimal("300".into()),
            live_grant_ref: None,
            expires_ns: None,
            persistent: None,
        };
        let mut req = GatewaySetExecutionModeRequest {
            sub_account_id: Some("alpha_sub".into()),
            mode: "execution_enabled".into(),
            confirmation: Some(base_conf.clone()),
            live_grant: None,
            operator: Some("ops_admin".into()),
        };

        // Missing live_grant_ref on live account MUST fail with 403
        let err = verify_execution_confirmation("live_main", &req, &base_conf, &entity, &ext)
            .unwrap_err();
        assert_eq!(err.0, StatusCode::FORBIDDEN);
        assert_eq!(err.1, "live_grant_reference_required");

        // Providing pre-authorized temporary grant reference + matching expiry succeeds
        let issued = Utc::now().timestamp_nanos_opt().unwrap();
        let ttl = 3600 * 1_000_000_000_i64;
        let mut live_conf = base_conf;
        live_conf.live_grant_ref = Some("grant-live-slot-01".into());
        live_conf.expires_ns = Some(issued + ttl);
        req.live_grant = Some(GatewayLiveGrantSpec {
            operator: "ops_admin".into(),
            issued_ns: issued,
            ttl_ns: Some(ttl),
            persistent: false,
        });
        let metadata =
            verify_execution_confirmation("live_main", &req, &live_conf, &entity, &ext).unwrap();
        assert_eq!(metadata["binding_revision"], 1);
        assert_eq!(metadata["strategy_digest"], "a".repeat(64));
        for (digest, revision) in [
            (Some("b".repeat(64)), Some(1)),
            (Some("a".repeat(64)), Some(2)),
            (None, Some(1)),
            (Some("a".repeat(64)), None),
        ] {
            let mut stale = live_conf.clone();
            stale.strategy_digest = digest;
            stale.binding_revision = revision;
            assert_eq!(
                verify_execution_confirmation("live_main", &req, &stale, &entity, &ext)
                    .unwrap_err()
                    .1,
                "confirmation_mismatch"
            );
        }

        let mut expired = req.clone();
        expired.live_grant.as_mut().unwrap().issued_ns -= 2 * ttl;
        let mut expired_conf = live_conf.clone();
        expired_conf.expires_ns = Some(issued - ttl);
        assert_eq!(
            verify_execution_confirmation("live_main", &expired, &expired_conf, &entity, &ext)
                .unwrap_err()
                .1,
            "live_authorization_missing"
        );

        // Mismatched capital fails with 409 confirmation_mismatch
        live_conf.capital = PortfolioDecimal("39999.99".into());
        let mismatch = verify_execution_confirmation("live_main", &req, &live_conf, &entity, &ext)
            .unwrap_err();
        assert_eq!(mismatch.0, StatusCode::CONFLICT);
        assert_eq!(mismatch.1, "confirmation_mismatch");
    }

    #[test]
    fn holder_permit_is_scoped_and_expiry_is_not_rounded() {
        let mut confirmation: ExecutionModeConfirmation = serde_json::from_value(json!({
            "environment":"live", "masked_account_id":"live-a", "capital":"100",
            "risk_limits_digest":"a".repeat(64), "max_order_notional":"1",
            "max_gross_exposure":"10","max_daily_loss":"1","max_drawdown_bps":"25",
            "live_grant_ref":"grant-live-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
        }))
        .unwrap();
        let mut channels = json!({"live":{"targetAccountId":"live-a","configured":true,"armed":true,
        "simulated":false,"entities":[{"id":"live-a"}],"liveGrant":{"accountId":"live-a","reference":"grant-live-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "issuedNs":"1799000000000000001","expiresNs":"1799000000000000999"}}});
        let now = 1799000000000000100;
        assert!(confirmed_host_channel(
            &channels,
            "live-a",
            &mut confirmation,
            now
        ));
        assert_eq!(confirmation.expires_ns, Some(1799000000000000999));
        assert!(!confirmed_host_channel(
            &channels,
            "live-b",
            &mut confirmation,
            now
        ));
        assert!(!confirmed_host_channel(
            &channels,
            "live-a",
            &mut confirmation,
            now + 899
        ));
        channels["live"]["simulated"] = json!(true);
        assert!(!confirmed_host_channel(
            &channels,
            "live-a",
            &mut confirmation,
            now
        ));
        channels["live"]["simulated"] = json!(false);
        channels["live"]["entities"] = json!([]);
        assert!(!confirmed_host_channel(
            &channels,
            "live-a",
            &mut confirmation,
            now
        ));
        channels["live"]["entities"] = json!([{"id":"live-a"}]);
        channels["live"]["liveGrant"]["reference"] = json!("grant-live-replaced");
        assert!(!confirmed_host_channel(
            &channels,
            "live-a",
            &mut confirmation,
            now
        ));
        confirmation.environment = "paper".to_owned();
        confirmation.masked_account_id = "paper-a".to_owned();
        confirmation.live_grant_ref = None;
        confirmation.expires_ns = None;
        channels["paper"] = json!({"configured":true,"armed":true,"simulated":false,"entities":[{"id":"paper-a"}],"targetAccountId":"paper-a"});
        assert!(confirmed_host_channel(
            &channels,
            "paper-a",
            &mut confirmation,
            now
        ));
        confirmation.sub_account_id = Some("alpha".into());
        confirmation.strategy_version_ref = Some("trend@v2".into());
        confirmation.strategy_digest = Some("a".repeat(64));
        confirmation.binding_revision = Some(1);
        let child = json!({"id":"alpha","plan":"trend","version":"2","digest":"a".repeat(64),
                           "bindingRevision":1,"switch":"steady"});
        channels["paper"]["entities"][0]["children"] = json!([child]);
        assert!(confirmed_host_channel(
            &channels,
            "paper-a",
            &mut confirmation,
            now
        ));
        for (field, value) in [
            ("id", json!("other")),
            ("plan", json!("different")),
            ("version", json!("3")),
            ("digest", json!("b".repeat(64))),
            ("bindingRevision", json!(2)),
            ("switch", json!("awaiting_handoff")),
        ] {
            let mut invalid = channels.clone();
            invalid["paper"]["entities"][0]["children"][0][field] = value;
            assert!(
                !confirmed_host_channel(&invalid, "paper-a", &mut confirmation, now),
                "{field}"
            );
        }
        for children in [json!([]), json!([child, child])] {
            let mut invalid = channels.clone();
            invalid["paper"]["entities"][0]["children"] = children;
            assert!(!confirmed_host_channel(
                &invalid,
                "paper-a",
                &mut confirmation,
                now
            ));
        }
        channels["paper"]["armed"] = json!(false);
        assert!(!confirmed_host_channel(
            &channels,
            "paper-a",
            &mut confirmation,
            now
        ));
    }

    #[test]
    fn openapi_exports_all_subaccount_routes_with_exact_decimal_schemas() {
        let spec = crate::openapi();
        let paths = spec["paths"].as_object().unwrap();
        for expected in [
            OVERVIEW,
            DETAIL,
            ALLOCATIONS,
            BINDINGS,
            EXECUTION_MODE,
            STRATEGY_SWITCH,
            STOP_NEW_ORDERS,
        ] {
            assert!(
                paths.contains_key(expected),
                "missing OpenAPI path {expected}"
            );
        }
        let schemas = spec["components"]["schemas"].as_object().unwrap();
        for name in [
            "SubAccountOverview",
            "EntityAccountDetail",
            "EntityAccountView",
            "EntityBrokerValuationView",
            "EntityFundingVerificationView",
            "EntityReconciliationView",
            "VirtualSubAccountView",
            "AttributionBreakdownView",
            "GatewayAllocationRequest",
            "GatewayBindingRequest",
            "GatewaySetExecutionModeRequest",
            "ExecutionModeConfirmation",
            "GatewayStrategySwitchRequest",
            "GatewayStopNewOrdersRequest",
            "StopNewOrdersResponse",
        ] {
            let schema_str = schemas
                .get(name)
                .unwrap_or_else(|| panic!("missing schema {name}"))
                .to_string();
            assert!(
                !schema_str.contains("\"double\"") && !schema_str.contains("\"float\""),
                "float format leaked into {name}: {schema_str}"
            );
        }
        let entity_schema = &schemas["EntityAccountView"];
        assert_eq!(
            entity_schema["properties"]["broker_valuation"],
            json!({"$ref": "#/components/schemas/EntityBrokerValuationView"})
        );
        assert_eq!(
            entity_schema["properties"]["initial_funding"],
            json!({"$ref": "#/components/schemas/EntityFundingVerificationView"})
        );
        let entity_required = entity_schema["required"].as_array().unwrap();
        assert!(!entity_required.contains(&json!("broker_valuation")));
        assert!(!entity_required.contains(&json!("initial_funding")));
        assert_eq!(
            entity_schema["properties"]["live_grant_persistent"],
            json!({"type": "boolean"})
        );
        assert_eq!(
            entity_schema["properties"]["live_grant_mode"],
            json!({"enum": ["none", "temporary", "persistent"], "type": "string"})
        );
        assert!(!entity_required.contains(&json!("live_grant_persistent")));
        assert!(!entity_required.contains(&json!("live_grant_mode")));

        let grant_schema = &schemas["GatewayLiveGrantSpec"];
        assert!(grant_schema["properties"].get("persistent").is_some());
        assert!(grant_schema["properties"].get("ttl_ns").is_some());
        let grant_required = grant_schema["required"].as_array().unwrap();
        assert!(!grant_required.contains(&json!("ttl_ns")));
        assert!(!grant_required.contains(&json!("persistent")));
        assert!(
            schemas["ExecutionModeConfirmation"]["properties"]
                .get("persistent")
                .is_some()
        );

        let rec_schema = &schemas["EntityReconciliationView"];
        for field in ["internal_tree_status", "broker_reconciled", "broker_status"] {
            assert!(
                rec_schema["properties"].get(field).is_some(),
                "missing optional reconciliation property {field}"
            );
            assert!(
                !rec_schema["required"]
                    .as_array()
                    .unwrap()
                    .contains(&json!(field)),
                "{field} must remain optional for legacy Finance compatibility"
            );
        }
    }
}
