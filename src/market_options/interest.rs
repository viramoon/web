//! Private, read-only OPRA receipt window. This path never requests a broker line.
use super::{
    AppState, MarketReadError, OptionReadError, lines, parsed, positive_id, require_display,
};
use axum::{
    Json,
    extract::{Query, State, rejection::QueryRejection},
};
use chrono::{DateTime, NaiveDate, Timelike, Utc};
use chrono_tz::America::New_York;
use finance_client::models::{
    InterestChange, InterestDay, InterestMark, InterestRight, InterestWindow,
    OptionInterestResponse,
};
use serde::Deserialize;
use serde_json::value::RawValue;
use std::collections::HashSet;

#[cfg(test)]
mod tests;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct InterestQuery {
    underlying_con_id: Option<i32>,
    symbol: Option<String>,
    expiry: Option<NaiveDate>,
    session_date: Option<NaiveDate>,
    compare_date: Option<NaiveDate>,
}

impl InterestQuery {
    fn valid(&self) -> bool {
        !(self.underlying_con_id.is_some() && self.symbol.is_some())
            && self.symbol.as_ref().is_none_or(|symbol| {
                !symbol.is_empty()
                    && symbol.len() <= 32
                    && symbol
                        .bytes()
                        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'.' | b'-'))
            })
            && self
                .session_date
                .zip(self.expiry)
                .is_none_or(|(day, expiry)| day <= expiry)
            && self
                .compare_date
                .zip(self.session_date.or(self.expiry))
                .is_none_or(|(earlier, later)| earlier < later)
    }

    fn matches(&self, window: &InterestWindow) -> bool {
        let id = window.underlying_con_id.flatten();
        let previous = window.previous.as_ref().and_then(|day| day.as_deref());
        let Ok(market_date) = window.market_date.parse::<NaiveDate>() else {
            return false;
        };
        let Ok(as_of) = window.as_of.parse::<DateTime<Utc>>() else {
            return false;
        };
        let day = self
            .session_date
            .unwrap_or_else(|| self.expiry.unwrap_or(market_date).min(market_date));
        self.underlying_con_id
            .is_none_or(|selected| id == Some(selected))
            && self.symbol.as_ref().is_none_or(|symbol| {
                id.is_none_or(|selected| {
                    window.underlyings.iter().any(|row| {
                        row.con_id == selected && row.symbol.eq_ignore_ascii_case(symbol)
                    })
                })
            })
            && window.expiry == self.expiry.unwrap_or(day).to_string()
            && window.current.session_date == day.to_string()
            && day <= market_date
            && market_date == as_of.with_timezone(&New_York).date_naive()
            && self.compare_date.is_none_or(|prior| {
                previous.is_some_and(|row| row.session_date == prior.to_string())
            })
            && window.bucket_minutes == 5
            && previous.is_none_or(|prior| prior.session_date < window.current.session_date)
            && (id.is_some()
                || (window.contracts.is_empty()
                    && window.current.points.is_empty()
                    && previous.is_none_or(|prior| prior.points.is_empty())))
            && valid_receipts(window, previous, as_of)
    }
}

#[derive(Default)]
struct Totals {
    sides: [Option<i128>; 2],
    count: u64,
}

impl Totals {
    fn add(&mut self, side: usize, value: i128) -> bool {
        let Some(sum) = self.sides[side].unwrap_or(0).checked_add(value) else {
            return false;
        };
        self.sides[side] = Some(sum);
        self.count += 1;
        true
    }

    fn matches(
        &self,
        count: u64,
        calls: &Option<Option<String>>,
        puts: &Option<Option<String>>,
    ) -> bool {
        self.count == count
            && self
                .sides
                .into_iter()
                .zip([calls, puts])
                .all(|(sum, expected)| {
                    sum.map(|value| value.to_string()).as_ref()
                        == expected.as_ref().and_then(Option::as_ref)
                })
    }

    fn matches_change(&self, change: &Option<Option<Box<InterestChange>>>) -> bool {
        match change {
            Some(Some(delta)) => {
                self.count != 0 && self.matches(delta.matched_contracts, &delta.calls, &delta.puts)
            }
            _ => self.count == 0,
        }
    }
}

/// Only today's final levels are reconstructible. Finance can hide an older
/// receipt when a contract id changes meaning between the two sessions.
fn valid_receipts(
    window: &InterestWindow,
    previous: Option<&InterestDay>,
    as_of: DateTime<Utc>,
) -> bool {
    let Some(current) = checked_day(&window.current, previous, as_of) else {
        return false;
    };
    let prior = match previous {
        Some(day) => {
            let Some(checked) = checked_day(day, None, as_of) else {
                return false;
            };
            Some(checked)
        }
        None => None,
    };
    let last = window.current.points.last();
    let earlier = previous.and_then(|day| day.points.last());
    if !valid_change(
        &window.latest_change,
        last.map(|point| point.observed_contracts),
        earlier.map(|point| point.observed_contracts),
    ) {
        return false;
    }

    let mut ids = HashSet::with_capacity(window.contracts.len());
    let mut levels = Totals::default();
    let mut changes = Totals::default();
    let mut latest = None;
    for contract in &window.contracts {
        if contract.con_id <= 0
            || !ids.insert(contract.con_id)
            || !positive_decimal(&contract.strike)
            || !positive_decimal(&contract.multiplier)
        {
            return false;
        }
        let Ok(now) = read_mark(&contract.current, Some(&current)) else {
            return false;
        };
        let Ok(old) = read_mark(&contract.previous, prior.as_ref()) else {
            return false;
        };
        let Some((at, value)) = now else {
            continue;
        };
        let side = usize::from(contract.right == InterestRight::Put);
        latest = latest.max(Some(at));
        if !levels.add(side, value) {
            return false;
        }
        if let Some((_, before)) = old
            && !changes.add(side, value - before)
        {
            return false;
        }
    }
    if !changes.matches_change(&window.latest_change) || latest != current.end {
        return false;
    }
    let Some(point) = last else {
        return levels.count == 0;
    };
    levels.matches(point.observed_contracts, &point.calls, &point.puts)
        // Different final buckets need not have the same common contract set.
        && (earlier.is_none_or(|prior| prior.minute != point.minute)
            || changes.matches_change(&point.change))
}

fn positive_decimal(value: &str) -> bool {
    value.bytes().all(|ch| ch.is_ascii_digit() || ch == b'.')
        && rust_decimal::Decimal::from_str_exact(value)
            .is_ok_and(|n| n > rust_decimal::Decimal::ZERO)
}

fn count(value: &str) -> Option<u128> {
    if value.starts_with('+') || (value.len() > 1 && value.starts_with('0')) {
        return None;
    }
    value.parse().ok()
}

struct ReceiptDay {
    date: NaiveDate,
    end: Option<DateTime<Utc>>,
}

fn read_mark(
    mark: &Option<Option<Box<InterestMark>>>,
    day: Option<&ReceiptDay>,
) -> Result<Option<(DateTime<Utc>, i128)>, ()> {
    let Some(Some(mark)) = mark else {
        return Ok(None);
    };
    let day = day.ok_or(())?;
    let at = mark.observed_at.parse::<DateTime<Utc>>().map_err(|_| ())?;
    if mark.value.len() > 28
        || at > day.end.ok_or(())?
        || at.with_timezone(&New_York).date_naive() != day.date
    {
        return Err(());
    }
    // Nonnegative, at most 28 digits. Both the cast and a pairwise difference fit i128.
    Ok(Some((at, count(&mark.value).ok_or(())? as i128)))
}

fn valid_change(
    change: &Option<Option<Box<InterestChange>>>,
    later: Option<u64>,
    earlier: Option<u64>,
) -> bool {
    change
        .as_ref()
        .and_then(|value| value.as_deref())
        .is_none_or(|row| {
            row.matched_contracts > 0
                && later
                    .zip(earlier)
                    .is_some_and(|(a, b)| row.matched_contracts <= a.min(b))
                && (row.calls.as_ref().is_some_and(Option::is_some)
                    || row.puts.as_ref().is_some_and(Option::is_some))
                && [&row.calls, &row.puts]
                    .into_iter()
                    .flatten()
                    .flatten()
                    .all(|value| value.parse::<i128>().is_ok_and(|n| n.to_string() == *value))
        })
}

fn checked_day(
    day: &InterestDay,
    earlier: Option<&InterestDay>,
    as_of: DateTime<Utc>,
) -> Option<ReceiptDay> {
    let date = day.session_date.parse::<NaiveDate>().ok()?;
    if date.to_string() != day.session_date {
        return None;
    }
    let mut minute = None;
    let mut end = None;
    for point in &day.points {
        let at = point.observed_at.parse::<DateTime<Utc>>().ok()?;
        let local = at.with_timezone(&New_York);
        let mut sides = [&point.calls, &point.puts]
            .into_iter()
            .flatten()
            .flatten()
            .peekable();
        if at > as_of
            || local.date_naive() != date
            || minute.is_some_and(|prior| prior >= point.minute)
            || point.minute != (local.hour() * 60 + local.minute()) / 5 * 5
            || !(1..=day.candidate_contracts).contains(&point.observed_contracts)
            || sides.peek().is_none()
            || !sides.all(|value| count(value).is_some())
            || !valid_change(
                &point.change,
                Some(point.observed_contracts),
                earlier.and_then(|prior| {
                    let index = prior
                        .points
                        .binary_search_by_key(&point.minute, |row| row.minute)
                        .ok()?;
                    Some(prior.points[index].observed_contracts)
                }),
            )
        {
            return None;
        }
        minute = Some(point.minute);
        end = Some(at);
    }
    Some(ReceiptDay { date, end })
}

pub(super) async fn read(
    State(state): State<AppState>,
    query: Result<Query<InterestQuery>, QueryRejection>,
) -> Result<Json<Box<RawValue>>, OptionReadError> {
    let query = parsed(query)?;
    if !query.valid() {
        return Err(OptionReadError::InvalidQuery);
    }
    let id = query.underlying_con_id.map(positive_id).transpose()?;
    let symbol = query.symbol.as_deref();
    let raw: Box<RawValue> = state
        .finance
        .read_optional_market(|cfg| async move {
            lines::open_interest(
                &cfg,
                id,
                symbol,
                query.expiry.map(|day| day.to_string()),
                query.session_date.map(|day| day.to_string()),
                query.compare_date.map(|day| day.to_string()),
            )
            .await
        })
        .await?;
    let invalid = || OptionReadError::Market(MarketReadError::InvalidResponse);
    let response: OptionInterestResponse =
        serde_json::from_str(raw.get()).map_err(|_| invalid())?;
    require_display(&response.access, "opra")?;
    if !query.matches(&response.window) {
        return Err(invalid());
    }
    Ok(Json(raw))
}
