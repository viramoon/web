//! Administrator read of published strategy decision signals.
//!
//! Finance owns the published plan and cursor format. The gateway forwards one
//! validated page and keeps every decimal, nanosecond and cursor field as text.
use crate::{AppState, ErrorBody, api_error, finance::Fault};
use axum::{
    Json,
    extract::{Query, State, rejection::QueryRejection},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use finance_client::{apis::decision_read_api, models};
use serde::Deserialize;

pub(crate) const SIGNALS: &str = "/api/v1/decisions/signals";
const DEFAULT_LIMIT: u32 = 20;
const MAX_LIMIT: u32 = 100;
const MAX_AFTER_BYTES: usize = 256;
const MAX_DECIMAL_DIGITS: usize = 28;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SignalQuery {
    after: Option<String>,
    limit: Option<u32>,
}

impl SignalQuery {
    fn valid(&self) -> bool {
        self.limit
            .is_none_or(|limit| (1..=MAX_LIMIT).contains(&limit))
            && self
                .after
                .as_ref()
                .is_none_or(|after| (1..=MAX_AFTER_BYTES).contains(&after.len()))
    }
}

fn invalid_query() -> Response {
    api_error(
        StatusCode::BAD_REQUEST,
        "invalid_decision_query",
        "Invalid signal pagination",
    )
}

pub(crate) fn routes() -> axum::Router<AppState> {
    axum::Router::new().route(SIGNALS, axum::routing::get(signals))
}

#[utoipa::path(get, path = "/api/v1/decisions/signals",
    description = "Administrator-only page of approved decision signals from the plan finance currently publishes. `target_shares` is exact decimal text, timestamps and offsets are unsigned nanosecond or offset text, and `next_cursor` is opaque (`<plan_sha256>@...`). A cursor from a different plan returns 400. 404 `decision_not_published` means finance has no approved publication.",
    security(("adminBearer" = []), ("adminSession" = [])),
    params(("after" = Option<String>, Query, description = "Exclusive opaque cursor from the same published plan, 1..256 bytes"),
        ("limit" = Option<u32>, Query, description = "1..100, default 20")),
    responses((status=200,body=ref("#/components/schemas/DecisionSignalPage")),(status=400,body=ErrorBody),
    (status=401,body=ErrorBody),(status=403,body=ErrorBody),(status=404,body=ErrorBody),
    (status=502,body=ErrorBody),(status=503,body=ErrorBody),(status=504,body=ErrorBody)))]
pub(crate) async fn signals(
    State(s): State<AppState>,
    query: Result<Query<SignalQuery>, QueryRejection>,
) -> Response {
    let query = match query {
        Ok(Query(query)) if query.valid() => query,
        _ => return invalid_query(),
    };
    let limit = query.limit;
    s.finance
        .read(|cfg| {
            let after = query.after.clone();
            async move { decision_read_api::decision_signals(&cfg, after.as_deref(), limit).await }
        })
        .await
        .map_err(not_published_or_invalid)
        .and_then(|page| checked_page(page, limit.unwrap_or(DEFAULT_LIMIT)))
        .map(Json)
        .into_response()
}

/// Only the documented publication miss is a 404. Any other 404 means an
/// incompatible or misrouted finance and must not look like "no signals".
fn not_published_or_invalid(fault: Fault) -> Fault {
    if fault.status == StatusCode::NOT_FOUND && fault.code() != "decision_not_published" {
        Fault::invalid_response()
    } else {
        fault
    }
}

fn is_hex_sha256(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn is_token(text: &str) -> bool {
    let bytes = text.as_bytes();
    (1..=64).contains(&bytes.len())
        && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes.iter().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.' | b'-')
        })
}

pub(crate) fn is_u64_text(text: &str) -> bool {
    !text.is_empty()
        && text.bytes().all(|b| b.is_ascii_digit())
        && (text == "0" || !text.starts_with('0'))
        && text.parse::<u64>().is_ok()
}

/// Finance `DecimalText`: optional sign, no leading zeros, optional fraction, at most 28 digits.
pub(crate) fn is_decimal_text(text: &str) -> bool {
    let unsigned = text.strip_prefix('-').unwrap_or(text);
    let (whole, fraction) = match unsigned.split_once('.') {
        Some((whole, fraction)) => (whole, Some(fraction)),
        None => (unsigned, None),
    };
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    digits(whole)
        && (whole == "0" || !whole.starts_with('0'))
        && fraction.is_none_or(digits)
        && whole.len() + fraction.map_or(0, str::len) <= MAX_DECIMAL_DIGITS
}

fn valid_signal(signal: &models::DecisionSignal, license: &str) -> bool {
    match signal {
        models::DecisionSignal::DecisionSignalOneOf(sma) => {
            let s = &sma.signal;
            [
                &s.replay_offset,
                &s.epoch,
                &s.seq,
                &s.exchange_ts,
                &s.first_available_ts,
                &s.decision_ts,
            ]
            .into_iter()
            .all(|text| is_u64_text(text))
                && [&s.source, &s.product, &s.channel]
                    .into_iter()
                    .all(|text| is_token(text))
                && s.license == license
                && !s.cursor.is_empty()
                && !s.instrument_id.is_empty()
                && is_decimal_text(&s.target_shares)
        }
        models::DecisionSignal::DecisionSignalOneOf1(bundle) => {
            let s = &bundle.signal;
            is_u64_text(&s.replay_offset)
                && is_u64_text(&s.signal_ts)
                && chrono::NaiveDate::parse_from_str(&s.session, "%Y-%m-%d").is_ok()
                && !s.recipe.is_empty()
                && !s.instrument_id.is_empty()
                && is_decimal_text(&s.target_shares)
        }
    }
}

fn checked_page(
    page: models::DecisionSignalPage,
    limit: u32,
) -> Result<models::DecisionSignalPage, Fault> {
    let access = &page.access;
    let next_cursor = page.next_cursor.clone().flatten();
    let same_kind = page
        .items
        .windows(2)
        .all(|pair| std::mem::discriminant(&pair[0]) == std::mem::discriminant(&pair[1]));
    let cursor_ok = next_cursor.as_deref().is_none_or(|cursor| {
        !page.items.is_empty()
            && cursor.len() > page.plan_sha256.len() + 1
            && cursor
                .strip_prefix(page.plan_sha256.as_str())
                .is_some_and(|rest| rest.starts_with('@'))
    });
    let valid = page.schema_version == 1
        && is_hex_sha256(&page.plan_sha256)
        && is_token(&access.license)
        && access.record_local
        && access.derive_non_display
        && !access.redistribute
        && page.items.len() <= limit as usize
        && same_kind
        && cursor_ok
        && page
            .items
            .iter()
            .all(|item| valid_signal(item, &access.license));
    if !valid {
        return Err(Fault::invalid_response());
    }
    // The generated field is optional and nullable. Return an explicit null on the last page.
    Ok(models::DecisionSignalPage {
        next_cursor: Some(next_cursor),
        ..page
    })
}

#[cfg(test)]
mod tests;
