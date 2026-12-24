//! Local, private research views. Validate request/response identity and
//! deserialize only the public schema before returning a single trade.
mod chain;
mod evidence;
mod session;
use super::{
    AppState, Decimal, HashSet, Json, NaiveDate, New_York, OptionReadError, ProductPolicy, Query,
    QueryRejection, RawValue, State, Utc, clock, decimal, grant, invalid, is_date, opt, parsed,
    positive, root, signed, unsigned,
};
use finance_client::{
    apis::radar_options_api as api,
    models::{OptionHeatmap, OptionPrintPage, OptionReconciliation},
};
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Heatmap {
    root: String,
    session_date: NaiveDate,
    zero_dte: Option<bool>,
    expiry_offset: Option<u32>,
    strike_offset: Option<u32>,
    center: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Prints {
    root: String,
    session_date: NaiveDate,
    expiry: Option<NaiveDate>,
    strike: Option<String>,
    right: Option<String>,
    unusual: Option<bool>,
    before: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Reconciliation {
    root: String,
    start: NaiveDate,
    end: NaiveDate,
}
fn validate_access(policy: &ProductPolicy) -> Result<(), OptionReadError> {
    grant(policy)?;
    if policy.source != "thetadata" || policy.product != "options" {
        return Err(invalid());
    }
    Ok(())
}
fn valid_day(day: NaiveDate) -> bool {
    day >= NaiveDate::from_ymd_opt(2012, 1, 1).unwrap()
        && day <= Utc::now().with_timezone(&New_York).date_naive()
}
fn strike(v: &str) -> bool {
    v.len() <= 32
        && decimal(v).is_some_and(|x| {
            x > Decimal::ZERO && x <= Decimal::from(100_000_000u32) && x.normalize().scale() <= 3
        })
}
fn count(v: &str) -> bool {
    unsigned(v) && v.parse::<u64>().is_ok()
}
fn nonnegative(v: &str) -> bool {
    decimal(v).is_some_and(|x| x >= Decimal::ZERO)
}
fn nanos(v: &str) -> bool {
    unsigned(v) && v.parse::<i64>().is_ok_and(|x| x > 0)
}
fn day_of(value: &str) -> Option<NaiveDate> {
    let day = value.parse::<NaiveDate>().ok()?;
    (day.to_string() == value).then_some(day)
}

pub(crate) async fn heatmap(
    State(state): State<AppState>,
    query: Result<Query<Heatmap>, QueryRejection>,
) -> Result<Json<OptionHeatmap>, OptionReadError> {
    let q = parsed(query)?;
    if !root(&q.root)
        || !valid_day(q.session_date)
        || q.expiry_offset.unwrap_or_default() > 10_000
        || q.strike_offset.unwrap_or_default() > 100_000
        || q.center
            .as_deref()
            .is_some_and(|p| !strike(p) || q.strike_offset.is_some())
    {
        return Err(OptionReadError::InvalidQuery);
    }
    let req = &q;
    let raw: Box<RawValue> = state
        .finance
        .radar()
        .read_optional_market(|cfg| async move {
            api::option_heatmap(
                &cfg,
                &req.root,
                req.session_date.to_string(),
                req.zero_dte,
                req.expiry_offset,
                req.strike_offset,
                req.center.as_deref(),
            )
            .await
        })
        .await?;
    let page: OptionHeatmap = serde_json::from_str(raw.get()).map_err(|_| invalid())?;
    validate_access(&page.access)?;
    if !q.matches(&page) {
        return Err(invalid());
    }
    Ok(Json(page))
}

pub(crate) async fn prints(
    State(state): State<AppState>,
    query: Result<Query<Prints>, QueryRejection>,
) -> Result<Json<OptionPrintPage>, OptionReadError> {
    let q = parsed(query)?;
    if !q.valid() {
        return Err(OptionReadError::InvalidQuery);
    }
    let req = &q;
    let raw: Box<RawValue> = state
        .finance
        .radar()
        .read_optional_market(|cfg| async move {
            api::option_prints(
                &cfg,
                &req.root,
                req.session_date.to_string(),
                req.expiry.map(|d| d.to_string()),
                req.strike.as_deref(),
                req.right.as_deref(),
                req.unusual,
                req.before.as_deref(),
            )
            .await
        })
        .await?;
    let page: OptionPrintPage = serde_json::from_str(raw.get()).map_err(|_| invalid())?;
    validate_access(&page.access)?;
    if !q.matches(&page) {
        return Err(invalid());
    }
    Ok(Json(page))
}

pub(crate) async fn reconciliation(
    State(state): State<AppState>,
    query: Result<Query<Reconciliation>, QueryRejection>,
) -> Result<Json<OptionReconciliation>, OptionReadError> {
    let q = parsed(query)?;
    if !root(&q.root)
        || !valid_day(q.start)
        || !valid_day(q.end)
        || !(0..62).contains(&(q.end - q.start).num_days())
    {
        return Err(OptionReadError::InvalidQuery);
    }
    let req = &q;
    let raw: Box<RawValue> = state
        .finance
        .radar()
        .read_optional_market(|cfg| async move {
            api::option_reconciliation(&cfg, &req.root, req.start.to_string(), req.end.to_string())
                .await
        })
        .await?;
    let page: OptionReconciliation = serde_json::from_str(raw.get()).map_err(|_| invalid())?;
    validate_access(&page.access)?;
    if page.root != q.root
        || page.start != q.start.to_string()
        || page.end != q.end.to_string()
        || page.sessions.len() > 62
        || !page
            .sessions
            .windows(2)
            .all(|p| p[0].session_date > p[1].session_date)
        || !page.sessions.iter().all(|s| {
            s.session_date >= page.start
                && s.session_date <= page.end
                && s.curve.is_empty()
                && s.crossings.is_empty()
                && session::valid(s, true)
        })
    {
        return Err(invalid());
    }
    Ok(Json(page))
}
