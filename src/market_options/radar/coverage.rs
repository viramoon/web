//! Local ledger display only. Bind every response to the exact requested
//! identity and day before allowing a detail bar through the admin gateway.
use super::{
    AppState, DateTime, Decimal, Json, NaiveDate, New_York, OptionReadError, Query, QueryRejection,
    RawValue, State, Timelike, Utc, decimal, grant, invalid, opt, parsed, root, unsigned,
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
    fn future(&self) -> Option<NaiveDate> {
        let s = self.symbol.strip_prefix("VX-")?;
        if s.len() != 8 || !unsigned(s) {
            return None;
        }
        NaiveDate::parse_from_str(s, "%Y%m%d").ok()
    }
    fn asset(&self) -> &'static str {
        if self.expiry.is_some() {
            return "option";
        }
        if self.future().is_some() {
            return "future";
        }
        match self.symbol.as_str() {
            "VIX" | "SPX" | "VVIX" | "NDX" | "XSP" | "RUT" => "index",
            _ => "equity",
        }
    }
    fn valid(&self) -> bool {
        let first = NaiveDate::from_ymd_opt(2007, 1, 1).unwrap();
        let valid_contract = match (self.expiry, self.strike.as_deref(), self.right.as_deref()) {
            (None, None, None) => !self.symbol.starts_with("VX-") || self.future().is_some(),
            (Some(day), Some(s), Some("C" | "P")) => {
                !self.symbol.starts_with("VX-")
                    && strike(s)
                    && (first..=NaiveDate::from_ymd_opt(9999, 12, 31).unwrap()).contains(&day)
            }
            _ => false,
        };
        root(&self.symbol)
            && valid_contract
            && self.start >= first
            && self.end <= Utc::now().with_timezone(&New_York).date_naive()
            && (0..93).contains(&(self.end - self.start).num_days())
            && self
                .detail
                .is_none_or(|d| (self.start..=self.end).contains(&d))
    }
    fn outside(&self, date: NaiveDate) -> bool {
        if let Some(exp) = self.expiry {
            return date > exp
                || (date == exp
                    && matches!(self.symbol.as_str(), "SPX" | "VIX" | "VIXW" | "NDX" | "RUT"));
        }
        self.future().is_some_and(|exp| date >= exp)
    }
    fn validate(&self, page: &MinuteCoverage) -> Result<(), OptionReadError> {
        grant(&page.access)?;
        let option = self.expiry.is_some();
        let source = if option { "thetadata" } else { "ibkr" };
        let now_utc = Utc::now();
        let now = DateTime::parse_from_rfc3339(&page.as_of)
            .map_err(|_| invalid())?
            .with_timezone(&New_York);
        if page.access.source != source
            || page.asset != self.asset()
            || page.symbol != self.symbol
            || opt(&page.expiry).cloned() != self.expiry.map(|d| d.to_string())
            || opt(&page.right) != self.right.as_ref()
            || opt(&page.strike) != self.strike.as_ref()
            || opt(&page.detail).cloned() != self.detail.map(|d| d.to_string())
            || page.days.len() as i64 != (self.end - self.start).num_days() + 1
            || now.date_naive() < self.end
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
        let closed = now.num_seconds_from_midnight().saturating_sub(2) / 60;
        let mut bars = page.bars.iter();
        for (d, row) in self.start.iter_days().zip(&page.days) {
            if row.session_date != d.to_string()
                || !valid_day(row, option, self.outside(d))
                || opt(&row.receipt).is_some_and(|r| !super::watermarks::valid_day_receipt(r))
            {
                return Err(invalid());
            }
            for (i, code) in row.minutes.bytes().enumerate() {
                let minute = row.start_minute + i as u32;
                if (code == b'f') != (d == now.date_naive() && minute >= closed) {
                    return Err(invalid());
                }
                if self.detail == Some(d)
                    && matches!(code, b'b' | b'p')
                    && !bars
                        .next()
                        .is_some_and(|b| b.minute == minute && valid_bar(b, &page.asset))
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
fn valid_day(day: &CoverageDay, option: bool, outside: bool) -> bool {
    if day.start_minute > 570
        || (!option && day.start_minute != 570)
        || opt(&day.reason).is_some_and(|s| {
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
            )
        })
    {
        return false;
    }
    if day.state == "closed" || (outside && day.state == "outside") {
        return day.minutes.is_empty() && opt(&day.reason).is_none();
    }
    let end = day.start_minute as usize + day.minutes.len();
    if outside || !(571..=if option { 1439 } else { 960 }).contains(&end) {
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
    day.minutes.bytes().all(|b| allowed.contains(&b))
}
fn valid_bar(b: &CoverageBar, asset: &str) -> bool {
    let [Some(o), Some(h), Some(l), Some(c)] =
        [&b.open, &b.high, &b.low, &b.close].map(|s| decimal(s))
    else {
        return false;
    };
    if l <= Decimal::ZERO || h > Decimal::from(100_000_000u32) || l > o.min(c) || h < o.max(c) {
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
    if !q.valid() {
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
