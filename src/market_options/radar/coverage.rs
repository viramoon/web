//! Local ledger display only. Bind every response to the exact requested
//! identity and day before allowing a detail bar through the admin gateway.
use super::{
    AppState, DateTime, Decimal, Json, NaiveDate, New_York, OptionReadError, Query, QueryRejection,
    RawValue, State, Timelike, Utc, decimal, display_grant, future_expiry, grant, invalid, opt,
    parsed, radar_symbol, signed_reference, unsigned, valid_token,
};
use finance_client::{
    apis::radar_coverage_api,
    models::{CoverageBar, CoverageDay, MinuteCoverage},
};
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    symbol: String,
    start: NaiveDate,
    end: NaiveDate,
    expiry: Option<NaiveDate>,
    strike: Option<String>,
    right: Option<String>,
    detail: Option<NaiveDate>,
}
fn strike(s: &str) -> bool {
    s.len() <= 29
        && !s.starts_with('-')
        && s.bytes().filter(u8::is_ascii_digit).count() <= 28
        && (!s.starts_with('0') || s.starts_with("0."))
        && decimal(s).is_some_and(|v| {
            v > Decimal::ZERO && v <= Decimal::from(100_000_000u32) && v.normalize().scale() <= 3
        })
}
impl Request {
    fn mini_symbol(&self) -> Option<&str> {
        self.symbol.strip_prefix("EQUS.MINI:")
    }

    fn asset(&self) -> &'static str {
        if self.expiry.is_some() {
            return "option";
        }
        if future_expiry(&self.symbol).is_some() {
            return "future";
        }
        if crate::market_types::historical_index(&self.symbol) {
            "index"
        } else {
            "equity"
        }
    }
    fn last_day(&self, now: DateTime<chrono_tz::Tz>) -> NaiveDate {
        let day = now.date_naive();
        if self.asset() == "future" && now.hour() >= 18 {
            day.succ_opt().unwrap_or(day)
        } else {
            day
        }
    }
    fn valid(&self, now: DateTime<chrono_tz::Tz>) -> bool {
        let first = NaiveDate::from_ymd_opt(2007, 1, 1).unwrap();
        let root = self.mini_symbol().unwrap_or(&self.symbol);
        let valid_contract = match (self.expiry, self.strike.as_deref(), self.right.as_deref()) {
            (None, None, None) if self.mini_symbol().is_some() => {
                !crate::market_types::dated_candidate(root)
                    && !crate::market_types::historical_index(root)
            }
            (None, None, None) => {
                !crate::market_types::dated_candidate(&self.symbol)
                    || future_expiry(&self.symbol).is_some()
            }
            (Some(day), Some(s), Some("C" | "P")) => {
                self.mini_symbol().is_none()
                    && !crate::market_types::dated_candidate(&self.symbol)
                    && future_expiry(&self.symbol).is_none()
                    && strike(s)
                    && (first..=NaiveDate::from_ymd_opt(9999, 12, 31).unwrap()).contains(&day)
            }
            _ => false,
        };
        radar_symbol(root)
            && valid_contract
            && self.start >= first
            && self.end <= self.last_day(now)
            && (0..93).contains(&(self.end - self.start).num_days())
            && self
                .detail
                .is_none_or(|d| (self.start..=self.end).contains(&d))
    }
    fn outside(&self, date: NaiveDate) -> bool {
        if let Some(exp) = self.expiry {
            return date > exp || (date == exp && super::am_settlement(&self.symbol));
        }
        future_expiry(&self.symbol).is_some_and(|exp| date >= exp)
    }
    fn session_matches(
        &self,
        date: NaiveDate,
        day: &CoverageDay,
        option: bool,
        future: bool,
    ) -> bool {
        let Some(stamp) = opt(&day.last_trade_at) else {
            return valid_day(day, option, future, self.outside(date));
        };
        // The final trade date alone gives no intraday boundary. Only an
        // explicit instant can admit this row. Keep original receipt lengths.
        let Ok(cutoff) = DateTime::parse_from_rfc3339(stamp) else {
            return false;
        };
        let local = cutoff.with_timezone(&New_York);
        let end = 360 + local.num_seconds_from_midnight() as usize / 60;
        future
            && day.start_minute == 0
            && future_expiry(&self.symbol) == Some(date)
            && local.date_naive() == date
            && end <= 1380
            && !matches!(
                day.state.as_str(),
                "closed" | "outside" | "unlisted" | "unplanned" | "seed"
            )
            && day.minutes.trim_end_matches('o').len() == end.min(day.minutes.len())
            && valid_day(day, option, future, false)
    }
    fn validate(&self, page: &MinuteCoverage) -> Result<(), OptionReadError> {
        let option = self.expiry.is_some();
        let mini = self.mini_symbol();
        let source = if mini.is_some() {
            if page.access.product != "equs.mini"
                || !valid_token(&page.access.license)
                || opt(&page.watermarks).is_some()
            {
                return Err(invalid());
            }
            display_grant(&page.access)?;
            "databento"
        } else {
            grant(&page.access)?;
            if option { "thetadata" } else { "ibkr" }
        };
        let now_utc = Utc::now();
        let now = DateTime::parse_from_rfc3339(&page.as_of)
            .map_err(|_| invalid())?
            .with_timezone(&New_York);
        let from = if self.asset() == "future" {
            self.start.pred_opt().unwrap_or(self.start)
        } else {
            self.start
        };
        if !crate::research::evidence::gaps(
            page.gap_spans.as_deref(),
            page.days.len().saturating_mul(1440),
            |start, end| {
                start.with_timezone(&New_York).date_naive() >= from
                    && end <= now
                    && (end - chrono::Duration::nanoseconds(1))
                        .with_timezone(&New_York)
                        .date_naive()
                        <= self.end
            },
        ) || page.access.source != source
            || page.asset != self.asset()
            || page.symbol != mini.unwrap_or(&self.symbol)
            || opt(&page.expiry).cloned() != self.expiry.map(|d| d.to_string())
            || opt(&page.right) != self.right.as_ref()
            || opt(&page.strike) != self.strike.as_ref()
            || opt(&page.detail).cloned() != self.detail.map(|d| d.to_string())
            || page.days.len() as i64 != (self.end - self.start).num_days() + 1
            || self.last_day(now) < self.end
            || now > now_utc + chrono::Duration::seconds(5)
        {
            return Err(invalid());
        }
        if let Some(wm) = opt(&page.watermarks) {
            let expected_wm = if option {
                finance_client::models::WatermarkSource::Options
            } else {
                finance_client::models::WatermarkSource::Ib
            };
            super::watermarks::valid_source_watermark(wm, Some(expected_wm), now_utc)?;
        }
        let future = page.asset == "future";
        let mut bars = page.bars.iter();
        for (d, row) in self.start.iter_days().zip(&page.days) {
            let overnight = future && row.start_minute == 0;
            if row.session_date != d.to_string()
                || !self.session_matches(d, row, option, future)
                || opt(&row.reason).is_some_and(|reason| match reason.as_str() {
                    "pending" | "payment_required" | "unavailable" => mini.is_none(),
                    "settled_sparse" | "no_trade_confirmed" => mini.is_some(),
                    _ => false,
                })
                || (mini.is_some()
                    && (!matches!(row.minutes.len(), 0 | 210 | 390)
                        || matches!(row.state.as_str(), "seed" | "settled_sparse")
                        || opt(&row.receipt).is_some_and(|r| r.settled_sparse)))
                || opt(&row.receipt).is_some_and(|r| {
                    !super::watermarks::valid_day_receipt(r, overnight, row.minutes.len())
                })
            {
                return Err(invalid());
            }
            // A futures session is numbered from 18:00 New York on the
            // previous day. Old cash-session rows keep wall-clock minutes.
            let elapsed = if d == now.date_naive() {
                now.num_seconds_from_midnight() + if overnight { 6 * 3600 } else { 0 }
            } else if d > now.date_naive() {
                if !overnight && !row.minutes.is_empty() {
                    return Err(invalid());
                }
                now.num_seconds_from_midnight().saturating_sub(18 * 3600)
            } else {
                u32::MAX
            };
            let closed = elapsed.saturating_sub(2) / 60;
            for (i, code) in row.minutes.bytes().enumerate() {
                if code == b'o' {
                    // session_matches verified the entire suffix. It cannot
                    // carry bars, even if that clock minute has not elapsed.
                    continue;
                }
                let minute = row.start_minute + i as u32;
                if (code == b'f') != (minute >= closed) {
                    return Err(invalid());
                }
                if self.detail == Some(d)
                    && matches!(code, b'b' | b'p')
                    && !bars.next().is_some_and(|b| {
                        b.minute == minute
                            && valid_bar(b, &page.asset, &page.symbol)
                            && (mini.is_none() || opt(&b.volume).is_some_and(|v| unsigned(v)))
                    })
                {
                    return Err(invalid());
                }
            }
        }
        if bars.next().is_some() {
            return Err(invalid());
        }
        Ok(())
    }
}
fn valid_day(day: &CoverageDay, option: bool, future: bool, outside: bool) -> bool {
    if day.start_minute > 570
        || (!option && day.start_minute != 570 && !(future && day.start_minute == 0))
        || opt(&day.reason).is_some_and(|s| {
            if s == "outside_lifecycle" {
                return !future || day.state != "blocked";
            }
            !matches!(
                s.as_str(),
                "not_entitled"
                    | "contract"
                    | "invalid"
                    | "calendar"
                    | "damaged"
                    | "unselected"
                    | "timeout"
                    | "pacing"
                    | "disconnected"
                    | "transport"
                    | "foreground"
                    | "empty"
                    | "partial"
                    | "revision"
                    | "collecting"
                    | "in_flight"
                    | "missing_minutes"
                    | "settled_sparse"
                    | "no_trade_confirmed"
                    | "other"
                    | "parameters"
                    | "oversized"
                    | "terminal"
                    | "unreported"
                    | "pending"
                    | "payment_required"
                    | "unavailable"
            )
        })
    {
        return false;
    }
    if day.state == "closed" || (outside && day.state == "outside") {
        return day.minutes.is_empty() && opt(&day.reason).is_none();
    }
    let end = day.start_minute as usize + day.minutes.len();
    let valid_end = if future && day.start_minute == 0 {
        matches!(end, 1140 | 1380)
    } else {
        (571..=if option { 1439 } else { 960 }).contains(&end)
    };
    if outside || !valid_end {
        return false;
    }
    let allowed: &[u8] = match day.state.as_str() {
        "unlisted" if !option => b"uf",
        "unplanned" => b"uf",
        "seed" if !option => b"sf",
        "archived" => b"af",
        "settled_sparse" if !option => b"banf",
        "complete" => {
            if option {
                b"abzf"
            } else {
                b"abf"
            }
        }
        "partial" if !option => b"bnf",
        "pending" if !option => b"bnwf",
        "retry" if !option => b"bnrf",
        "blocked" if !option => b"bxf",
        "checked" if option => b"abpzqnf",
        "pending" if option => b"bpzqnlwf",
        "paused" if option => b"bpzqnlwxf",
        "retry" | "blocked" if option => b"bpzqnlwrxf",
        _ => return false,
    };
    let active = if future && opt(&day.last_trade_at).is_some() {
        day.minutes.trim_end_matches('o')
    } else {
        day.minutes.as_str()
    };
    active.bytes().all(|b| allowed.contains(&b))
}
fn valid_bar(b: &CoverageBar, asset: &str, symbol: &str) -> bool {
    let [Some(o), Some(h), Some(l), Some(c)] =
        [&b.open, &b.high, &b.low, &b.close].map(|s| decimal(s))
    else {
        return false;
    };
    let signed = asset == "index" && signed_reference(symbol);
    if (!signed && l <= Decimal::ZERO)
        || l < Decimal::from(-100_000_000i32)
        || h > Decimal::from(100_000_000u32)
        || l > o.min(c)
        || h < o.max(c)
    {
        return false;
    }
    match (asset, opt(&b.volume), opt(&b.trades)) {
        ("index", None, None) => true,
        ("option", Some(v), Some(n)) if unsigned(v) && unsigned(n) => {
            matches!((v.parse::<u64>(), n.parse::<u64>()),
                     (Ok(volume), Ok(count)) if count>0 && count<=volume && volume<=10_000_000_000_000)
        }
        ("equity" | "future", Some(v), None) => decimal(v)
            .is_some_and(|v| v >= Decimal::ZERO && v <= Decimal::from(10_000_000_000_000u64)),
        _ => false,
    }
}

pub(crate) async fn read(
    State(state): State<AppState>,
    query: Result<Query<Request>, QueryRejection>,
) -> Result<Json<MinuteCoverage>, OptionReadError> {
    let q = parsed(query)?;
    if !q.valid(Utc::now().with_timezone(&New_York)) {
        return Err(OptionReadError::InvalidQuery);
    }
    let req = &q;
    let raw: Box<RawValue> = state
        .finance
        .radar()
        .read_optional_market(|cfg| async move {
            radar_coverage_api::minute_coverage(
                &cfg,
                &req.symbol,
                req.start.to_string(),
                req.end.to_string(),
                req.expiry.map(|d| d.to_string()),
                req.strike.as_deref(),
                req.right.as_deref(),
                req.detail.map(|d| d.to_string()),
            )
            .await
        })
        .await?;
    let page: MinuteCoverage = serde_json::from_str(raw.get()).map_err(|_| invalid())?;
    q.validate(&page)?;
    Ok(Json(page))
}

#[test]
fn next_session_opens_only_for_dated_futures_at_new_york_six_pm() {
    let mut query = Request {
        symbol: "6E-20251215".into(),
        start: NaiveDate::from_ymd_opt(2025, 11, 24).unwrap(),
        end: NaiveDate::from_ymd_opt(2025, 11, 24).unwrap(),
        expiry: None,
        strike: None,
        right: None,
        detail: None,
    };
    let at = |s| {
        DateTime::parse_from_rfc3339(s)
            .unwrap()
            .with_timezone(&New_York)
    };
    assert!(!query.valid(at("2025-11-23T22:59:59Z")));
    assert!(query.valid(at("2025-11-23T23:00:00Z")));
    query.symbol = "SPX".into();
    assert!(!query.valid(at("2025-11-23T23:00:00Z")));
}

#[test]
fn expired_futures_keep_blocked_lifecycle_minutes() {
    let mut day = CoverageDay::new("x".repeat(1380), "2022-11-29".into(), 0, "blocked".into());
    day.reason = Some(Some("outside_lifecycle".into()));
    assert!(valid_day(&day, false, true, false));
    day.minutes.replace_range(..1, "?");
    assert!(!valid_day(&day, false, true, false));
    day.minutes.replace_range(..1, "x");
    day.reason = Some(Some("invalid_cause".into()));
    assert!(!valid_day(&day, false, true, false));
    day.reason = Some(Some("calendar".into()));
    assert!(valid_day(&day, false, true, false));
}
