//! Administrator-only market radar. Bind results to the requested symbol and
//! session, verify every contributing product, and serialize only public DTOs.
pub(super) mod alerts;
pub(super) mod coverage;
pub(super) mod options;
mod scanner;
pub(super) mod watermarks;
use super::{AppState, MarketReadError, OptionReadError, parsed, valid_token};
use axum::{
    Json,
    extract::{Query, State, rejection::QueryRejection},
};
use chrono::{DateTime, NaiveDate, Timelike, Utc};
use chrono_tz::America::New_York;
use finance_client::{
    apis::{radar_api, radar_interest_api},
    models::{
        FeedState, LineState, PrintKind, ProductPolicy, RadarAlert, RadarFocus, RadarOiWindow,
        RadarResponse, RadarRow, RadarScope, ScannerCode, TakerSide,
    },
};
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::value::RawValue;
use std::collections::HashSet;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RadarQuery {
    scope: Option<RadarScope>,
    focus: Option<RadarFocus>,
    board: Option<ScannerCode>,
    symbol: Option<String>,
    offset: Option<u64>,
    limit: Option<u64>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct InterestQuery {
    root: String,
    expiry: NaiveDate,
    session_date: Option<NaiveDate>,
    compare_date: Option<NaiveDate>,
}
fn invalid() -> OptionReadError {
    OptionReadError::Market(MarketReadError::InvalidResponse)
}
fn root(s: &str) -> bool {
    (1..=24).contains(&s.len())
        && s.as_bytes()[0].is_ascii_uppercase()
        && s.bytes()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || matches!(c, b'.' | b'-'))
        && !s.contains("..")
        && !s
            .strip_prefix("DU")
            .or_else(|| s.strip_prefix('U'))
            .is_some_and(|v| !v.is_empty() && v.bytes().all(|c| c.is_ascii_digit()))
}
fn decimal(s: &str) -> Option<Decimal> {
    let body = s.strip_prefix('-').unwrap_or(s);
    if !body.bytes().all(|v| v.is_ascii_digit() || v == b'.')
        || body.starts_with('.')
        || body.ends_with('.')
    {
        return None;
    }
    Decimal::from_str_exact(s).ok()
}
fn positive(s: &str) -> bool {
    decimal(s).is_some_and(|v| v > Decimal::ZERO)
}
fn unsigned(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()) && s.parse::<u128>().is_ok()
}
fn signed(s: &str) -> bool {
    unsigned(s.strip_prefix('-').unwrap_or(s)) && s.parse::<i128>().is_ok()
}
fn opt<T>(s: &Option<Option<T>>) -> Option<&T> {
    s.as_ref().and_then(Option::as_ref)
}
fn grant(access: &ProductPolicy) -> Result<(), OptionReadError> {
    if !valid_token(&access.license)
        || !matches!(
            (access.source.as_str(), access.product.as_str()),
            ("local", "ohlcv") | ("thetadata", "options") | ("ibkr", "underlying")
        )
    {
        return Err(invalid());
    }
    if !access.display_live
        || !access.record_local
        || !access.derive_non_display
        || access.backup_personal_drive
    {
        return Err(OptionReadError::Market(MarketReadError::DisplayDenied));
    }
    Ok(())
}
fn is_date(value: &str) -> bool {
    value.parse::<NaiveDate>().is_ok()
}
fn minute(m: u32) -> bool {
    (571..=960).contains(&m)
}
fn clock(ms: u32) -> bool {
    ms < 86_400_000
}
fn rsi(value: &str) -> bool {
    decimal(value).is_some_and(|v| (Decimal::ZERO..=Decimal::ONE_HUNDRED).contains(&v))
}
// Keep the contract-root aliases in sync with finance-collector's radar.
fn underlying(root: &str) -> &str {
    match root {
        "SPXW" | "SPXPM" | "SPXQ" => "SPX",
        "VIXW" => "VIX",
        "NDXP" => "NDX",
        "RUTW" => "RUT",
        _ => root,
    }
}
fn am_settlement(root: &str) -> bool {
    matches!(root, "VIX" | "VIXW" | "SPX" | "NDX" | "RUT")
}
fn valid_direction(a: &RadarAlert) -> bool {
    let change = opt(&a.inferred_dealer_change);
    if a.taker == TakerSide::Unknown {
        return change.is_none() && a.kind != PrintKind::Cluster;
    }
    let (Some(bid), Some(ask), Some(price), Some(value)) = (
        opt(&a.bid).and_then(|v| decimal(v)),
        opt(&a.ask).and_then(|v| decimal(v)),
        decimal(&a.price),
        change.and_then(|v| decimal(v)),
    ) else {
        return false;
    };
    if !matches!(
        a.kind,
        PrintKind::Block | PrintKind::Sweep | PrintKind::Cluster
    ) || price < bid
        || price > ask
        || bid <= Decimal::ZERO
        || ask <= bid
    {
        return false;
    }
    let Some(weight) = ((price - bid) - (ask - price)).checked_div(ask - bid) else {
        return false;
    };
    let limit = Decimal::new(5, 1);
    let side = match a.taker {
        TakerSide::Buy => weight >= limit && a.condition != 146,
        TakerSide::Sell => weight <= -limit && a.condition != 145,
        _ => false,
    };
    side && decimal(&a.contracts)
        .and_then(|size| (-weight).checked_mul(size))
        .is_some_and(|v| v.round_dp(6) == value)
}
fn valid_alert(a: &RadarAlert, day: &str) -> bool {
    root(&a.root)
        && root(&a.symbol)
        && underlying(&a.root) == a.symbol
        && a.session == day
        && is_date(&a.expiry)
        && a.expiry.as_str() >= day
        && matches!(a.right.as_str(), "C" | "P")
        && clock(a.ms)
        && unsigned(&a.contracts)
        && positive(&a.contracts)
        && signed(&a.sequence)
        && positive(&a.price)
        && positive(&a.strike)
        && positive(&a.premium_estimate)
        && opt(&a.cluster_premium).is_none_or(|p| positive(p))
        && valid_direction(a)
        && (a.kind == PrintKind::Cluster) == opt(&a.cluster_premium).is_some()
        && match (opt(&a.bid), opt(&a.ask), opt(&a.quote_age_ms)) {
            (None, None, None) => opt(&a.inferred_dealer_change).is_none(),
            (Some(bid), Some(ask), Some(age)) => {
                *age <= 1500 && positive(bid) && positive(ask) && decimal(bid) < decimal(ask)
            }
            _ => false,
        }
}
fn valid_quote(row: &RadarRow, now_ms: u32) -> bool {
    let price_ok = |value: &str| match row.symbol.as_str() {
        "TICK-NYSE" | "TICK-NASD" => decimal(value).is_some(),
        _ => positive(value),
    };
    let last_at = opt(&row.quote_ms).copied();
    let price = opt(&row.price);
    if price.is_some_and(|v| !price_ok(v))
        || price.is_some() != last_at.is_some()
        || last_at.is_some_and(|ms| !clock(ms))
    {
        return false;
    }
    let updated = if let Some(book) = opt(&row.l1) {
        let breadth = matches!(
            row.symbol.as_str(),
            "AD-NYSE" | "AD-NASD" | "VOL-NYSE" | "VOL-NASD"
        );
        let nonnegative = |v: &String| decimal(v).is_some_and(|n| n >= Decimal::ZERO);
        let components = [&book.advancing, &book.declining, &book.unchanged];
        if !clock(book.updated_ms)
            || opt(&book.last) != price
            || last_at.is_some_and(|ms| ms > book.updated_ms)
            || [&book.bid, &book.ask]
                .into_iter()
                .filter_map(opt)
                .any(|v| breadth || !positive(v))
            || (breadth && opt(&book.bid_size).is_some())
            || components
                .into_iter()
                .filter_map(opt)
                .any(|v| !breadth || !nonnegative(v))
            || ![
                &book.bid_size,
                &book.ask_size,
                &book.last_size,
                &book.cumulative_volume,
                &book.volume_delta,
            ]
            .into_iter()
            .filter_map(opt)
            .all(nonnegative)
            || (opt(&book.volume_delta).is_some() && opt(&book.cumulative_volume).is_none())
        {
            return false;
        }
        Some(book.updated_ms)
    } else {
        // Earlier Finance versions only provided the last trade timestamp.
        last_at
    };
    row.state != LineState::Live
        || updated
            .and_then(|ms| now_ms.checked_sub(ms))
            .is_some_and(|age| age <= 90_000)
}

fn valid_row(row: &RadarRow, page: &RadarResponse, scope: Option<RadarScope>, now_ms: u32) -> bool {
    let live = row.state == LineState::Live;
    let selected = opt(&row.selected_since).is_some();
    let end = page.minute.min(page.close_minute);
    if !root(&row.symbol)
        || !unsigned(&row.zero_volume)
        || !decimal(&row.gross_premium).is_some_and(|p| p >= Decimal::ZERO)
        || row.expiring == row.series.is_empty()
        || row.series.iter().any(|e| {
            !root(&e.root)
                || underlying(&e.root) != row.symbol
                || !is_date(&e.expiry)
                || if am_settlement(&e.root) {
                    e.expiry <= page.session
                } else {
                    e.expiry != page.session
                }
        })
        || opt(&row.flow_at).is_some_and(|v| !clock(*v))
        || opt(&row.selected_since).is_some_and(|v| !clock(*v))
        || !valid_quote(row, now_ms)
        || (live && (!selected || page.ib != FeedState::Connected))
        || (row.ready
            && (!live
                || !page.regular
                || opt(&row.latest).is_none_or(|v| opt(&v.rsi_1m).is_none())))
    {
        return false;
    }
    if let Some(p) = opt(&row.premarket)
        && (!is_date(&p.as_of)
            || p.as_of >= page.session
            || !positive(&p.close)
            || opt(&p.rsi).is_some_and(|s| !rsi(s))
            || [
                &p.atr,
                &p.high_20,
                &p.low_20,
                &p.distance_atr,
                &p.ma_20,
                &p.oversold_at,
            ]
            .into_iter()
            .filter_map(opt)
            .any(|s| decimal(s).is_none()))
    {
        return false;
    }
    if let Some(f) = opt(&row.latest)
        && (!minute(f.end_minute)
            || f.end_minute > end
            || !now_ms
                .checked_sub(f.end_minute * 60_000)
                .is_some_and(|age| age >= 2_000 && (!row.ready || age <= 90_000))
            || !positive(&f.close)
            || [&f.rsi_1m, &f.rsi_5m]
                .into_iter()
                .filter_map(opt)
                .any(|s| !rsi(s))
            || [&f.vwap_estimate, &f.volume_ratio]
                .into_iter()
                .filter_map(opt)
                .any(|s| decimal(s).is_none()))
    {
        return false;
    }
    match scope {
        None | Some(RadarScope::All) => true,
        Some(RadarScope::Expiring) => row.expiring,
        Some(RadarScope::Live) => live,
        Some(RadarScope::Waiting) => !selected,
        Some(RadarScope::Selected) => selected,
        Some(RadarScope::Flow) => row.alert_count > 0,
        Some(RadarScope::Premarket) => {
            row.watched || opt(&row.premarket).is_some_and(|v| v.priority > 0)
        }
    }
}

impl RadarQuery {
    fn validates(&self, p: &RadarResponse, received: DateTime<Utc>) -> bool {
        let Ok(at) = p.generated_at.parse::<DateTime<Utc>>() else {
            return false;
        };
        let local = at.with_timezone(&New_York);
        let now_ms = local.num_seconds_from_midnight() * 1000 + local.timestamp_subsec_millis();
        let symbol = |s: &str| root(s) && self.symbol.as_deref().is_none_or(|v| v == s);
        let mut names = HashSet::new();
        let t = &p.totals;
        let b = &p.budget;
        let (Some(lines), Some(reserve)) = (b.lines, b.reserve) else {
            return false;
        };
        if [
            b.core,
            b.locked,
            b.premarket,
            b.expiring,
            b.flow,
            b.hold_minutes,
            b.replacement_margin,
        ]
        .contains(&None)
        {
            return false;
        }
        let authorized = |source: &str| p.access.iter().any(|g| g.source == source);
        let underlying_access = authorized("ibkr") || authorized("local");
        if p.access.is_empty()
            || p.access.len() > 3
            || p.access
                .iter()
                .map(|v| &v.source)
                .collect::<HashSet<_>>()
                .len()
                != p.access.len()
            || (!authorized("thetadata")
                && (!p.alerts.is_empty()
                    || t.alerts > 0
                    || t.expiring > 0
                    || p.theta != FeedState::Disabled
                    || p.expirations != FeedState::Disabled
                    || t.trades != "0"))
            || (!authorized("ibkr")
                && (p.ib != FeedState::Disabled
                    || t.live > 0
                    || t.subscribed > 0
                    || t.backfilled > 0
                    || t.backfill_errors > 0
                    || !p.signals.is_empty()
                    || p.positions != FeedState::Disabled))
            || (!authorized("local") && p.history != FeedState::Disabled)
            || (!underlying_access && p.minutes != FeedState::Disabled)
        {
            return false;
        }
        if p.minute != local.hour() * 60 + local.minute()
            || p.session != local.date_naive().to_string()
            || p.regular != (570..p.close_minute).contains(&p.minute)
            || (p.close_minute != 0 && !minute(p.close_minute))
            || p.offset != self.offset.unwrap_or(0)
            || p.matched > t.candidates
            || p.rows.len() as u64
                > self
                    .limit
                    .unwrap_or(50)
                    .min(p.matched.saturating_sub(p.offset))
            || lines > 2000
            || lines <= reserve
            || t.effective_capacity > u64::from(lines - reserve)
            || t.selected > t.effective_capacity
            || t.subscribed > u64::from(lines - reserve)
            || t.candidates > t.universe
            || t.daily_ready > t.universe
            || (!underlying_access && t.daily_ready > 0)
            || t.selected > t.candidates
            || t.live > t.subscribed.min(t.selected)
            || t.ready > t.live
            || p.rows.iter().filter(|row| row.ready).count() as u64 > t.ready
            || p.rows
                .iter()
                .filter(|row| row.state == LineState::Live)
                .count() as u64
                > t.live
            || p.rows.iter().filter(|row| row.expiring).count() as u64 > t.expiring
            || p.rows
                .iter()
                .filter(|row| opt(&row.selected_since).is_some())
                .count() as u64
                > t.selected
            || (t.live > 0
                && (p.ib != FeedState::Connected
                    || (received - at).num_seconds().unsigned_abs() > 30))
            || !scanner::valid(
                self,
                p,
                authorized("ibkr"),
                now_ms,
                (received - at).num_seconds().unsigned_abs() <= 30,
            )
            || [&t.trades, &t.invalid, &t.corrections]
                .into_iter()
                .any(|v| !unsigned(v))
        {
            return false;
        }
        if !p.rows.iter().all(|r| {
            symbol(&r.symbol)
                && names.insert(&r.symbol)
                && valid_row(r, p, self.scope, now_ms)
                && (underlying_access
                    || (opt(&r.latest).is_none()
                        && opt(&r.premarket).is_none()
                        && r.consecutive == 0))
                && (authorized("thetadata")
                    || (!r.expiring
                        && opt(&r.flow_at).is_none()
                        && r.alert_count == 0
                        && r.zero_volume == "0"
                        && r.gross_premium == "0"))
                && (authorized("ibkr")
                    || (opt(&r.price).is_none()
                        && opt(&r.l1).is_none()
                        && !r.history_stopped
                        && !matches!(
                            r.state,
                            LineState::Subscribed | LineState::Stale | LineState::Delayed
                        )))
        }) || p.alerts.len() > 100
            || p.changes.len() > 100
            || p.signals.len() > 100
            || !p
                .alerts
                .iter()
                .all(|a| symbol(&a.symbol) && valid_alert(a, &p.session))
            || !p
                .changes
                .iter()
                .all(|m| symbol(&m.symbol) && m.minute <= p.minute)
            || !p.signals.iter().all(|s| {
                symbol(&s.symbol)
                    && minute(s.minute)
                    && s.minute <= p.minute.min(p.close_minute)
                    && clock(s.emitted_ms)
                    && (s.minute * 60_000..=s.minute * 60_000 + 90_000).contains(&s.emitted_ms)
            })
        {
            return false;
        }
        opt(&p.review).is_none_or(|r| {
            is_date(&r.session)
                && r.session <= p.session
                && (authorized("ibkr")
                    || (r.captured == 0
                        && r.revised == 0
                        && r.outcomes.iter().all(|o| !o.captured)))
                && (underlying_access
                    || (r.partial == 0
                        && r.complete == 0
                        && r.detected == 0
                        && r.outcomes.is_empty()))
                && r.complete
                    .checked_add(r.partial)
                    .and_then(|v| v.checked_add(r.unknown))
                    == Some(r.universe)
                && r.captured.checked_add(r.missed) == Some(r.detected)
                && r.via_flow
                    .checked_add(r.via_premarket)
                    .and_then(|n| n.checked_add(r.via_scanner.unwrap_or_default()))
                    .is_some_and(|n| n <= r.captured)
                && r.outcomes.len() <= 100
                && r.outcomes.iter().all(|o| {
                    symbol(&o.symbol)
                        && minute(o.minute)
                        && o.captured == opt(&o.group).is_some()
                        && opt(&o.return_15m_pct).is_none_or(|s| decimal(s).is_some())
                })
        })
    }
}
pub(super) async fn read(
    State(state): State<AppState>,
    query: Result<Query<RadarQuery>, QueryRejection>,
) -> Result<Json<RadarResponse>, OptionReadError> {
    let q = parsed(query)?;
    if q.symbol.as_deref().is_some_and(|s| !root(s))
        || q.offset.unwrap_or(0) > 100_000
        || !(1..=100).contains(&q.limit.unwrap_or(50))
    {
        return Err(OptionReadError::InvalidQuery);
    }
    let symbol = q.symbol.as_deref();
    let raw: Box<RawValue> = state
        .finance
        .radar()
        .read_optional_market(|cfg| async move {
            radar_api::market_radar(&cfg, q.scope, q.focus, q.board, symbol, q.offset, q.limit)
                .await
        })
        .await?;
    let page: RadarResponse = serde_json::from_str(raw.get()).map_err(|_| invalid())?;
    for g in &page.access {
        grant(g)?;
    }
    if !q.validates(&page, Utc::now()) {
        return Err(invalid());
    }
    Ok(Json(page))
}

/// A truncated response only contains the 500 largest differences. Its
/// totals apply to the union, never just the displayed subset.
fn consistent_oi(w: &RadarOiWindow) -> bool {
    let Some(union) = w
        .current
        .contracts
        .checked_add(w.previous.contracts)
        .and_then(|v| v.checked_sub(w.matched))
    else {
        return false;
    };
    if w.truncated != (union > 500) || w.rows.len() as u64 != union.min(500) {
        return false;
    }
    let matched = w.rows.iter().filter(|c| opt(&c.change).is_some()).count() as u64;
    if matched != w.matched.min(500) {
        return false;
    }
    for (day, today) in [(&w.current, true), (&w.previous, false)] {
        let mut counts = [None::<u128>; 2];
        let mut present = 0;
        for row in &w.rows {
            let field = if today { &row.current } else { &row.previous };
            if let Some(qty) = opt(field) {
                let Ok(qty) = qty.parse::<u64>() else {
                    return false;
                };
                present += 1;
                *counts[usize::from(row.right == "P")].get_or_insert(0) += u128::from(qty);
            }
        }
        if present > day.contracts || (!w.truncated && present != day.contracts) {
            return false;
        }
        for (sum, value) in counts.into_iter().zip([&day.calls, &day.puts]) {
            let total = opt(value).and_then(|s| s.parse::<u128>().ok());
            if sum > total || (present == day.contracts && sum != total) {
                return false;
            }
        }
    }
    if matched == w.matched {
        for (right, delta) in [("C", &w.call_change), ("P", &w.put_change)] {
            let mut sum = None::<i128>;
            for row in w.rows.iter().filter(|row| row.right == right) {
                if let Some(change) = opt(&row.change) {
                    let Ok(change) = change.parse::<i128>() else {
                        return false;
                    };
                    let Some(next) = sum.unwrap_or(0).checked_add(change) else {
                        return false;
                    };
                    sum = Some(next);
                }
            }
            if sum != opt(delta).and_then(|s| s.parse().ok()) {
                return false;
            }
        }
    }
    true
}

impl InterestQuery {
    fn valid(&self) -> bool {
        root(&self.root)
            && self.session_date.is_none_or(|d| d <= self.expiry)
            && self
                .compare_date
                .is_none_or(|d| d < self.session_date.unwrap_or(self.expiry))
    }
    fn matches(&self, w: &RadarOiWindow) -> bool {
        let (Ok(current), Ok(previous)) = (
            w.current.published.parse::<NaiveDate>(),
            w.previous.published.parse::<NaiveDate>(),
        ) else {
            return false;
        };
        let mut identities = HashSet::new();
        if w.access.source != "thetadata"
            || w.root != self.root
            || w.expiry != self.expiry.to_string()
            || current > self.expiry
            || (am_settlement(&w.root) && current == self.expiry)
            || previous >= current
            || self.session_date.is_some_and(|d| d != current)
            || self.compare_date.is_some_and(|d| d != previous)
            || !consistent_oi(w)
            || w.matched > w.current.contracts.min(w.previous.contracts)
            || (!w.truncated
                && w.rows.iter().filter(|r| opt(&r.change).is_some()).count() as u64 != w.matched)
            || [&w.call_change, &w.put_change]
                .into_iter()
                .filter_map(opt)
                .any(|s| !signed(s))
        {
            return false;
        }
        [&w.current, &w.previous].into_iter().all(|d| {
            opt(&d.business_date).is_none_or(|v| is_date(v) && v < &d.published)
                && [&d.calls, &d.puts]
                    .into_iter()
                    .filter_map(opt)
                    .all(|v| unsigned(v))
        }) && w.rows.iter().all(|r| {
            let (a, b, change) = (opt(&r.current), opt(&r.previous), opt(&r.change));
            positive(&r.strike)
                && matches!(r.right.as_str(), "C" | "P")
                && identities.insert((decimal(&r.strike), &r.right))
                && [a, b]
                    .into_iter()
                    .flatten()
                    .all(|x| unsigned(x) && x.parse::<u64>().is_ok())
                && match (a, b, change) {
                    (Some(a), Some(b), Some(delta)) => {
                        signed(delta)
                            && a.parse::<i128>()
                                .ok()
                                .zip(b.parse::<i128>().ok())
                                .and_then(|(x, y)| x.checked_sub(y))
                                == delta.parse::<i128>().ok()
                    }
                    (None, Some(_), None) | (Some(_), None, None) => true,
                    _ => false,
                }
        })
    }
}
pub(super) async fn interest(
    State(state): State<AppState>,
    query: Result<Query<InterestQuery>, QueryRejection>,
) -> Result<Json<RadarOiWindow>, OptionReadError> {
    let q = parsed(query)?;
    if !q.valid() {
        return Err(OptionReadError::InvalidQuery);
    }
    let root = q.root.as_str();
    let raw: Box<RawValue> = state
        .finance
        .radar()
        .read_radar_interest(|cfg| async move {
            radar_interest_api::radar_interest(
                &cfg,
                root,
                q.expiry.to_string(),
                q.session_date.map(|d| d.to_string()),
                q.compare_date.map(|d| d.to_string()),
            )
            .await
        })
        .await?;
    let window: RadarOiWindow = serde_json::from_str(raw.get()).map_err(|_| invalid())?;
    grant(&window.access)?;
    if !q.matches(&window) {
        return Err(invalid());
    }
    Ok(Json(window))
}

#[cfg(test)]
mod quote_tests {
    use super::*;
    use finance_client::models::RadarL1;

    #[test]
    fn breadth_uses_its_own_clock_and_signed_ticks_are_not_ordinary_prices() {
        let now = 120_000;
        let mut row = RadarRow {
            state: LineState::Live,
            symbol: "AD-NASD".into(),
            l1: Some(Some(Box::new(RadarL1 {
                updated_ms: now,
                advancing: Some(Some("0".into())),
                declining: Some(Some("25".into())),
                ..Default::default()
            }))),
            ..Default::default()
        };
        assert!(valid_quote(&row, now));
        assert!(!valid_quote(&row, now + 90_001));
        row.symbol = "SYNTH".into();
        assert!(!valid_quote(&row, now));
        row.quote_ms = Some(Some(now));
        row.price = Some(Some("-23".into()));
        row.l1 = Some(Some(Box::new(RadarL1 {
            updated_ms: now,
            last: row.price.clone(),
            ..Default::default()
        })));
        assert!(!valid_quote(&row, now));
        row.symbol = "TICK-NYSE".into();
        assert!(valid_quote(&row, now));
        row.price = Some(Some("0".into()));
        assert!(!valid_quote(&row, now));
    }
}
