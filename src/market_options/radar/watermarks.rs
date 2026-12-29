//! Administrator-only radar 3-tier watermarks, gap-to-partition receipt drilldown,
//! and point-in-time (PIT) underlying + option overlay gateway reads.
mod series;
use super::{
    AppState, DateTime, HashSet, Json, MarketReadError, NaiveDate, New_York, OptionReadError,
    ProductPolicy, Query, QueryRejection, State, Utc, future_expiry, grant, invalid, opt, parsed,
};
use crate::{market_types::valid_gap_symbol, research::evidence::Exact};
use chrono::{Datelike, Duration, Timelike, Weekday};
use finance_client::{
    apis::radar_watermarks_api,
    models::{
        DayPartitionReceipt, OptionOverlayResponse, PartitionReceiptDrilldown,
        RadarSourceWatermark, RadarWatermarksResponse, SettledSparseDrilldown, WatermarkSource,
    },
};
use serde::Deserialize;

const MAX_SAFE_INT: u64 = (1 << 53) - 1;
const MIN_EPOCH_SECS: i64 = 946_684_800; // 2000-01-01T00:00:00Z
const DEFAULT_DRILLDOWN_LIMIT: u16 = 50;
const MAX_DRILLDOWN_LIMIT: u16 = 200;
const DEFAULT_OVERLAY_CONTRACTS: u16 = 64;
const MAX_OVERLAY_CONTRACTS: u16 = 200;

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum QueryWatermarkSource {
    #[serde(alias = "ibkr")]
    Ib,
    #[serde(alias = "theta")]
    Options,
    #[serde(alias = "flow")]
    Tape,
    #[serde(alias = "macro")]
    Events,
}

impl From<QueryWatermarkSource> for WatermarkSource {
    fn from(value: QueryWatermarkSource) -> Self {
        match value {
            QueryWatermarkSource::Ib => Self::Ib,
            QueryWatermarkSource::Options => Self::Options,
            QueryWatermarkSource::Tape => Self::Tape,
            QueryWatermarkSource::Events => Self::Events,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct WatermarksQuery {
    source: Option<QueryWatermarkSource>,
    symbol: Option<String>,
    start: Option<NaiveDate>,
    end: Option<NaiveDate>,
    limit: Option<u16>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OptionOverlayQuery {
    symbol: String,
    session_date: NaiveDate,
    minute: Option<u16>,
    bar_close_ns: Option<i64>,
    expiry: Option<NaiveDate>,
    max_contracts: Option<u16>,
    listing_root: Option<String>,
    underlying_id: Option<String>,
    asset_class: Option<String>,
}

pub(super) fn hex64(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

pub(super) fn valid_cause_slug(key: &str) -> bool {
    (1..=48).contains(&key.len())
        && key.as_bytes()[0].is_ascii_lowercase()
        && !key.ends_with(['_', '-'])
        && !key.contains("__")
        && !key.contains("--")
        && key
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
        && !matches!(
            key,
            "password"
                | "api_key"
                | "api_token"
                | "access_token"
                | "client_secret"
                | "catalog_key"
                | "bearer"
                | "secret"
        )
}

fn is_ib_account_token(seg: &str) -> bool {
    seg.strip_prefix("DU")
        .or_else(|| seg.strip_prefix('U'))
        .is_some_and(|v| !v.is_empty() && v.bytes().all(|c| c.is_ascii_digit()))
}

pub(super) fn valid_partition_key(raw: &str) -> bool {
    if raw.is_empty()
        || raw.len() > 256
        || raw.starts_with('/')
        || raw.ends_with('/')
        || raw.contains('\\')
        || raw.contains("..")
    {
        return false;
    }
    let mut segments = 0usize;
    for seg in raw.split('/') {
        segments += 1;
        if segments > 16
            || seg.is_empty()
            || seg == "."
            || seg == ".."
            || is_ib_account_token(seg)
            || !seg
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-'))
        {
            return false;
        }
    }
    true
}

fn exact_decimal(s: &str) -> Option<Exact<'_>> {
    Exact::research(s)
}

fn exact_nonnegative(s: &str) -> bool {
    exact_decimal(s).is_some_and(|v| v >= Exact::ZERO)
}

fn exact_positive(s: &str) -> bool {
    exact_decimal(s).is_some_and(|v| v > Exact::ZERO)
}

fn parse_strict_date(s: &str) -> Option<NaiveDate> {
    let d = s.parse::<NaiveDate>().ok()?;
    (d.to_string() == s).then_some(d)
}

fn valid_observed_ts(ts: &str, now: DateTime<Utc>) -> bool {
    let Ok(parsed) = DateTime::parse_from_rfc3339(ts) else {
        return false;
    };
    let utc = parsed.with_timezone(&Utc);
    let Some(min_dt) = DateTime::<Utc>::from_timestamp(MIN_EPOCH_SECS, 0) else {
        return false;
    };
    utc >= min_dt && utc <= now + Duration::seconds(5)
}

fn valid_retry_ts(ts: &str, now: DateTime<Utc>) -> bool {
    let Ok(parsed) = DateTime::parse_from_rfc3339(ts) else {
        return false;
    };
    let utc = parsed.with_timezone(&Utc);
    let Some(min_dt) = DateTime::<Utc>::from_timestamp(MIN_EPOCH_SECS, 0) else {
        return false;
    };
    utc >= min_dt && utc <= now + Duration::days(366)
}

fn valid_sparse_detail(
    settled_sparse: bool,
    detail: Option<&SettledSparseDrilldown>,
    future: bool,
) -> bool {
    match detail {
        Some(d) => {
            settled_sparse
                && d.confirmations >= 2
                && ((1..=390).contains(&d.expected_minutes)
                    || (future && matches!(d.expected_minutes, 1140 | 1380)))
                && d.observed_minutes < d.expected_minutes
        }
        None => true,
    }
}

pub(super) fn valid_day_receipt(r: &DayPartitionReceipt, overnight: bool, minutes: usize) -> bool {
    opt(&r.partition_key).is_none_or(|k| valid_partition_key(k))
        && opt(&r.receipt_sha256).is_none_or(|h| r.archive_replicas_verified && hex64(h))
        && opt(&r.due_ms).is_none_or(|&ms| ms >= 0)
        && opt(&r.failure_cause).is_none_or(|c| valid_cause_slug(c))
        && valid_sparse_detail(
            r.settled_sparse,
            opt(&r.settled_sparse_detail).map(Box::as_ref),
            overnight,
        )
        && opt(&r.settled_sparse_detail)
            .is_none_or(|detail| detail.expected_minutes as usize == minutes)
}

fn valid_source_access(
    source: WatermarkSource,
    access: Option<&ProductPolicy>,
) -> Result<(), OptionReadError> {
    let Some(policy) = access else {
        return Ok(());
    };
    grant(policy)?;
    let matches_source = match source {
        WatermarkSource::Ib => policy.source == "ibkr" && policy.product == "underlying",
        WatermarkSource::Options | WatermarkSource::Tape => {
            policy.source == "thetadata" && policy.product == "options"
        }
        WatermarkSource::Events => false,
    };
    if !matches_source {
        return Err(invalid());
    }
    Ok(())
}

pub(super) fn valid_source_watermark(
    wm: &RadarSourceWatermark,
    expected_source: Option<WatermarkSource>,
    now: DateTime<Utc>,
) -> Result<(), OptionReadError> {
    if expected_source.is_some_and(|src| wm.source != src) {
        return Err(invalid());
    }
    valid_source_access(wm.source, opt(&wm.access).map(Box::as_ref))?;

    let dates_ok = match (opt(&wm.first_day), opt(&wm.last_day)) {
        (None, None) => true,
        (Some(f), Some(l)) => parse_strict_date(f)
            .zip(parse_strict_date(l))
            .is_some_and(|(fd, ld)| fd <= ld),
        _ => false,
    };
    let max_retry_ms = (now + Duration::days(366)).timestamp_millis();
    let mut seen_symbols = HashSet::new();
    if !dates_ok
        || [wm.completed, wm.pending, wm.gaps, wm.blocked, wm.archived]
            .into_iter()
            .any(|v| v > MAX_SAFE_INT)
        || [
            &wm.latest_data_at,
            &wm.verified_archive_at,
            &wm.research_snapshot_at,
        ]
        .into_iter()
        .filter_map(opt)
        .any(|ts| !valid_observed_ts(ts, now))
        || opt(&wm.next_retry_at).is_some_and(|ts| !valid_retry_ts(ts, now))
        || opt(&wm.next_retry_due_ms)
            .is_some_and(|&ms| ms < MIN_EPOCH_SECS * 1000 || ms > max_retry_ms)
        || opt(&wm.pending_backfill_window).is_some_and(|win| {
            win.pending_sessions == 0
                || win.pending_sessions > MAX_SAFE_INT
                || parse_strict_date(&win.start_day)
                    .zip(parse_strict_date(&win.end_day))
                    .is_none_or(|(s, e)| s > e)
        })
        || wm.backlog_by_cause.len() > 32
        || wm
            .backlog_by_cause
            .iter()
            .any(|(slug, &count)| !valid_cause_slug(slug) || count == 0 || count > MAX_SAFE_INT)
        || wm.sample_gap_symbols.len() > 32
        || wm.sample_gap_symbols.iter().any(|s| {
            !valid_gap_symbol(s, wm.source == WatermarkSource::Ib)
                || !seen_symbols.insert(s.as_str())
        })
    {
        return Err(invalid());
    }
    Ok(())
}

fn last_watermark_day(
    now: DateTime<Utc>,
    source: Option<WatermarkSource>,
    symbol: Option<&str>,
) -> NaiveDate {
    let local = now.with_timezone(&New_York);
    let day = local.date_naive();
    // An unfiltered page can include both today's stocks and tomorrow's
    // overnight futures. Validate each returned row against its own source.
    if matches!(source, None | Some(WatermarkSource::Ib))
        && symbol.is_none_or(|s| future_expiry(s).is_some())
        && local.hour() >= 18
        && !matches!(local.weekday(), Weekday::Fri | Weekday::Sat)
    {
        day.succ_opt().unwrap_or(day)
    } else {
        day
    }
}

impl WatermarksQuery {
    fn target_source(&self) -> Option<WatermarkSource> {
        self.source.map(Into::into)
    }

    fn valid(&self, now: DateTime<Utc>) -> bool {
        let today = last_watermark_day(now, self.target_source(), self.symbol.as_deref());
        let first = NaiveDate::from_ymd_opt(2007, 1, 1).unwrap();
        let limit = self.limit.unwrap_or(DEFAULT_DRILLDOWN_LIMIT);
        (1..=MAX_DRILLDOWN_LIMIT).contains(&limit)
            && self.symbol.as_deref().is_none_or(|s| {
                valid_gap_symbol(
                    s,
                    matches!(self.target_source(), None | Some(WatermarkSource::Ib)),
                )
            })
            && self.start.is_none_or(|s| s >= first && s <= today)
            && self.end.is_none_or(|e| e >= first && e <= today)
            && match (self.start, self.end) {
                (Some(s), Some(e)) => e >= s && (e - s).num_days() < 93,
                _ => true,
            }
    }

    fn validate_drilldown(&self, p: &PartitionReceiptDrilldown, now: DateTime<Utc>) -> bool {
        let first = NaiveDate::from_ymd_opt(2007, 1, 1).unwrap();
        let Some(day) = parse_strict_date(&p.session_date) else {
            return false;
        };
        self.target_source().is_none_or(|src| p.source == src)
            && day >= first
            && day <= last_watermark_day(now, Some(p.source), Some(&p.symbol))
            && self.start.is_none_or(|s| day >= s)
            && self.end.is_none_or(|e| day <= e)
            && valid_gap_symbol(&p.symbol, p.source == WatermarkSource::Ib)
            && self.symbol.as_ref().is_none_or(|s| &p.symbol == s)
            && valid_cause_slug(&p.gap_class)
            && valid_cause_slug(&p.state)
            && opt(&p.partition_key).is_none_or(|k| valid_partition_key(k))
            && opt(&p.receipt_sha256).is_none_or(|h| p.archive_replicas_verified && hex64(h))
            && opt(&p.due_ms).is_none_or(|&ms| ms >= 0)
            && opt(&p.failure_cause).is_none_or(|c| valid_cause_slug(c))
            && valid_sparse_detail(
                p.settled_sparse,
                opt(&p.settled_sparse_detail).map(Box::as_ref),
                future_expiry(&p.symbol).is_some(),
            )
    }

    fn validate(
        &self,
        resp: &RadarWatermarksResponse,
        now: DateTime<Utc>,
    ) -> Result<(), OptionReadError> {
        if !valid_observed_ts(&resp.as_of, now) || resp.sources.len() > 4 {
            return Err(invalid());
        }
        let expected_source = self.target_source();
        let mut seen_sources = HashSet::new();
        for wm in &resp.sources {
            if !seen_sources.insert(wm.source) {
                return Err(invalid());
            }
            valid_source_watermark(wm, expected_source, now)?;
        }
        let limit = usize::from(self.limit.unwrap_or(DEFAULT_DRILLDOWN_LIMIT));
        if resp.partitions.len() > limit
            || !resp
                .partitions
                .iter()
                .all(|p| self.validate_drilldown(p, now))
        {
            return Err(invalid());
        }
        Ok(())
    }
}

pub(crate) async fn read(
    State(state): State<AppState>,
    query: Result<Query<WatermarksQuery>, QueryRejection>,
) -> Result<Json<RadarWatermarksResponse>, OptionReadError> {
    let q = parsed(query)?;
    let now = Utc::now();
    if !q.valid(now) {
        return Err(OptionReadError::InvalidQuery);
    }
    let source = q.target_source();
    let symbol = q.symbol.as_deref();
    let start = q.start.map(|d| d.to_string());
    let end = q.end.map(|d| d.to_string());
    let limit = q.limit.map(u32::from);
    let resp = state
        .finance
        .radar()
        .read_optional_market(|cfg| {
            let (start, end) = (start.clone(), end.clone());
            async move {
                radar_watermarks_api::radar_watermarks(&cfg, source, symbol, start, end, limit)
                    .await
            }
        })
        .await
        .map_err(map_upstream_fault)?;
    q.validate(&resp, Utc::now())?;
    Ok(Json(resp))
}

fn map_upstream_fault(fault: crate::finance::Fault) -> OptionReadError {
    match fault.status {
        axum::http::StatusCode::BAD_REQUEST => OptionReadError::InvalidQuery,
        axum::http::StatusCode::FORBIDDEN => {
            OptionReadError::Market(MarketReadError::DisplayDenied)
        }
        _ => OptionReadError::Upstream(fault),
    }
}

impl OptionOverlayQuery {
    fn valid(&self, today: NaiveDate) -> bool {
        let first = NaiveDate::from_ymd_opt(2012, 1, 1).unwrap();
        let max_contracts = self.max_contracts.unwrap_or(DEFAULT_OVERLAY_CONTRACTS);
        valid_gap_symbol(&self.symbol, false)
            && self.valid_identity()
            && (first..=today).contains(&self.session_date)
            && self.expiry.is_none_or(|exp| exp >= self.session_date)
            && self.minute.is_none_or(|m| (570..960).contains(&m))
            && self.bar_close_ns.is_none_or(|ns| ns > 0)
            && (1..=MAX_OVERLAY_CONTRACTS).contains(&max_contracts)
    }

    fn surface(&self, resp: &OptionOverlayResponse) -> bool {
        // The visible surface is produced before truncating the displayed
        // chain. Do not discard strikes outside the chain page.
        let terms = resp.term_structure.as_deref().unwrap_or_default();
        let smile = resp.smile_points.as_deref().unwrap_or_default();
        let expiry = |s: &str| {
            parse_strict_date(s)
                .is_some_and(|e| e >= self.session_date && self.expiry.is_none_or(|d| d == e))
        };
        let mut prior = None;
        let mut counts = std::collections::BTreeMap::new();
        let mut observed = HashSet::new();
        if terms.len() > 128
            || smile.len() > 128 * 64
            || !smile.iter().all(|p| {
                let Some(strike) = exact_decimal(&p.strike).filter(|s| *s > Exact::ZERO) else {
                    return false;
                };
                let Some(iv) = exact_decimal(&p.iv).filter(|s| *s > Exact::ZERO) else {
                    return false;
                };
                let key = (&p.expiry, strike, &p.right);
                let count = counts.entry(&p.expiry).or_insert(0);
                *count += 1;
                observed.insert((&p.expiry, strike, iv));
                *count <= 64
                    && expiry(&p.expiry)
                    && matches!(p.right.as_str(), "C" | "P")
                    && prior.replace(key).is_none_or(|v| v < key)
            })
            || counts.len() > 128
        {
            return false;
        }
        terms.windows(2).all(|p| p[0].expiry < p[1].expiry)
            && terms.iter().all(|p| {
                let Some((strike, iv)) = exact_decimal(&p.atm_strike).zip(exact_decimal(&p.atm_iv))
                else {
                    return false;
                };
                expiry(&p.expiry)
                    && strike > Exact::ZERO
                    && iv > Exact::ZERO
                    && (smile.is_empty() || observed.contains(&(&p.expiry, strike, iv)))
            })
    }

    fn validate(&self, resp: &OptionOverlayResponse) -> Result<(), OptionReadError> {
        self.check_reference(resp)?;
        grant(&resp.options_access)?;
        if resp.options_access.source != "thetadata" || resp.options_access.product != "options" {
            return Err(invalid());
        }
        let max_contracts = usize::from(self.max_contracts.unwrap_or(DEFAULT_OVERLAY_CONTRACTS));
        if resp.symbol != self.symbol
            || resp.session_date != self.session_date.to_string()
            || !(570..960).contains(&resp.bar_minute)
            || self.minute.is_some_and(|m| u32::from(m) != resp.bar_minute)
            || resp.bar_open_ns <= 0
            || resp.bar_close_ns < resp.bar_open_ns
            || resp.bar_close_ns - resp.bar_open_ns > 60_000_000_000
            || self
                .bar_close_ns
                .is_some_and(|explicit| resp.bar_close_ns != explicit)
            || resp.chain.len() > max_contracts
            || resp.chain.len() > resp.activity_summary.visible_contracts as usize
        {
            return Err(invalid());
        }

        if let Some(bar) = opt(&resp.underlying_bar) {
            if resp.bar_close_ns - resp.bar_open_ns != 60_000_000_000 {
                return Err(invalid());
            }
            let [Some(o), Some(h), Some(l), Some(c)] =
                [&bar.open, &bar.high, &bar.low, &bar.close].map(|s| exact_decimal(s))
            else {
                return Err(invalid());
            };
            if bar.minute != resp.bar_minute
                || !valid_cause_slug(&bar.gap_class)
                || l <= Exact::ZERO
                || h > Exact::research("100000000").unwrap()
                || l > o.min(c)
                || h < o.max(c)
                || opt(&bar.volume).is_some_and(|v| !exact_nonnegative(v))
            {
                return Err(invalid());
            }
        }

        let act = &resp.activity_summary;
        if [
            &act.call_volume,
            &act.put_volume,
            &act.total_volume,
            &act.visible_call_oi,
            &act.visible_put_oi,
            &act.total_visible_oi,
        ]
        .into_iter()
        .any(|v| !exact_nonnegative(v))
            || !self.valid_amounts(act)
            || exact_decimal(&act.net_signed_volume).is_none()
            || [&act.put_call_volume_ratio, &act.put_call_oi_ratio]
                .into_iter()
                .filter_map(opt)
                .any(|v| !exact_nonnegative(v))
            || act.excluded_future_quotes > MAX_SAFE_INT
            || act.excluded_future_oi > MAX_SAFE_INT
        {
            return Err(invalid());
        }

        let skew = &resp.skew_summary;
        if opt(&skew.reference_spot).is_some_and(|v| !exact_positive(v))
            || [
                &skew.atm_iv,
                &skew.put_25d_proxy_iv,
                &skew.call_25d_proxy_iv,
            ]
            .into_iter()
            .filter_map(opt)
            .any(|v| !exact_nonnegative(v))
            || opt(&skew.put_call_iv_skew).is_some_and(|v| exact_decimal(v).is_none())
        {
            return Err(invalid());
        }

        if !self.surface(resp) {
            return Err(invalid());
        }
        let mut seen_contracts = HashSet::new();
        for row in &resp.chain {
            let Some(exp) = parse_strict_date(&row.expiry) else {
                return Err(invalid());
            };
            let Some(strike_dec) = exact_decimal(&row.strike).filter(|d| *d > Exact::ZERO) else {
                return Err(invalid());
            };
            if exp < self.session_date
                || self.expiry.is_some_and(|expected| exp != expected)
                || !matches!(row.right.as_str(), "C" | "P")
                || !seen_contracts.insert((exp, strike_dec, row.right.as_str()))
                || !self.valid_contract(row)
                || !exact_nonnegative(&row.cumulative_volume)
                || row.trade_count > MAX_SAFE_INT
                || [
                    &row.bid,
                    &row.ask,
                    &row.mid,
                    &row.last_trade_price,
                    &row.visible_oi,
                    &row.iv,
                ]
                .into_iter()
                .filter_map(opt)
                .any(|v| !exact_nonnegative(v))
                || opt(&row.gamma).is_some_and(|v| exact_decimal(v).is_none())
                || opt(&row.bid)
                    .zip(opt(&row.ask))
                    .is_some_and(|(b, a)| exact_decimal(b) > exact_decimal(a))
                // Strictly enforce PIT anti-lookahead bounds at the gateway boundary:
                || opt(&row.quote_ts_ns)
                    .is_some_and(|&ts| ts <= 0 || ts > resp.bar_close_ns)
                || opt(&row.oi_available_ts_ns)
                    .is_some_and(|&ts| ts <= 0 || ts > resp.bar_close_ns)
                || (opt(&row.visible_oi).is_some() && opt(&row.oi_available_ts_ns).is_none())
            {
                return Err(invalid());
            }
        }
        self.check_surface(resp)
    }
}

pub(crate) async fn option_overlay(
    State(state): State<AppState>,
    query: Result<Query<OptionOverlayQuery>, QueryRejection>,
) -> Result<Json<OptionOverlayResponse>, OptionReadError> {
    let q = parsed(query)?;
    let today = Utc::now().with_timezone(&New_York).date_naive();
    if !q.valid(today) {
        return Err(OptionReadError::InvalidQuery);
    }
    let symbol = q.symbol.as_str();
    let session_date = q.session_date.to_string();
    let minute = q.minute.map(u32::from);
    let bar_close_ns = q.bar_close_ns;
    let expiry = q.expiry.map(|d| d.to_string());
    let max_contracts = q.max_contracts.map(u32::from);
    let listing_root = q.listing_root.as_deref();
    let underlying_id = q.underlying_id.as_deref();
    let asset_class = q.asset_class.as_deref();
    let resp = state
        .finance
        .radar()
        .read_optional_market(|cfg| {
            let (session_date, expiry) = (session_date.clone(), expiry.clone());
            async move {
                radar_watermarks_api::radar_option_overlay(
                    &cfg,
                    symbol,
                    session_date,
                    minute,
                    bar_close_ns,
                    expiry,
                    max_contracts,
                    listing_root,
                    underlying_id,
                    asset_class,
                )
                .await
            }
        })
        .await
        .map_err(map_upstream_fault)?;
    q.validate(&resp)?;
    Ok(Json(resp))
}

#[test]
fn ib_partitions_follow_new_york_overnight_sessions() {
    for (before, open, next) in [
        ("2026-12-28T22:59:59Z", "2026-12-28T23:00:00Z", "2026-12-29"),
        ("2026-07-12T21:59:59Z", "2026-07-12T22:00:00Z", "2026-07-13"),
    ] {
        let before = before.parse().unwrap();
        let open = open.parse().unwrap();
        let mut query = WatermarksQuery {
            source: Some(QueryWatermarkSource::Ib),
            symbol: Some("ES-20270319".into()),
            start: None,
            end: Some(next.parse().unwrap()),
            limit: None,
        };
        let mut row = PartitionReceiptDrilldown::new(
            false,
            0,
            "waiting".into(),
            false,
            next.into(),
            false,
            WatermarkSource::Ib,
            "waiting".into(),
            "ES-20270319".into(),
        );
        assert!(!query.valid(before));
        assert!(query.valid(open));
        assert!(!query.validate_drilldown(&row, before));
        assert!(query.validate_drilldown(&row, open));
        query.symbol = None;
        query.end = None;
        assert!(query.validate_drilldown(&row, open));
        row.symbol = "ALPHA".into();
        assert!(!query.validate_drilldown(&row, open));
        query.source = None;
        row.source = WatermarkSource::Options;
        assert!(!query.validate_drilldown(&row, open));
        row.session_date = open.with_timezone(&New_York).date_naive().to_string();
        assert!(query.validate_drilldown(&row, open));
        query.end = next.parse::<NaiveDate>().unwrap().succ_opt();
        assert!(!query.valid(open));
    }
}
