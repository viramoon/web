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
        let mut ids = HashSet::new();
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
            && valid_day(&window.current, previous, as_of)
            && previous.is_none_or(|prior| {
                prior.session_date < window.current.session_date && valid_day(prior, None, as_of)
            })
            && valid_change(
                &window.latest_change,
                window
                    .current
                    .points
                    .last()
                    .map(|point| point.observed_contracts),
                previous
                    .and_then(|prior| prior.points.last())
                    .map(|point| point.observed_contracts),
            )
            && latest_matches_contracts(window)
            && (id.is_some()
                || (window.contracts.is_empty()
                    && window.current.points.is_empty()
                    && previous.is_none_or(|prior| prior.points.is_empty())))
            && window.contracts.iter().all(|contract| {
                contract.con_id > 0
                    && positive_decimal(&contract.strike)
                    && positive_decimal(&contract.multiplier)
                    && ids.insert(contract.con_id)
                    && valid_mark(&contract.current, Some(&window.current), as_of)
                    && valid_mark(&contract.previous, previous, as_of)
            })
    }
}

/// Only the final pair of marks is reconstructible from this response. A
/// missing earlier mark can also indicate a changed contract identity.
fn latest_matches_contracts(window: &InterestWindow) -> bool {
    let mut sums = [None::<i128>; 2];
    let mut count = 0;
    for contract in &window.contracts {
        let (Some(Some(a)), Some(Some(b))) = (&contract.current, &contract.previous) else {
            continue;
        };
        let (Ok(a), Ok(b)) = (a.value.parse::<i128>(), b.value.parse::<i128>()) else {
            return false;
        };
        let side = usize::from(contract.right == InterestRight::Put);
        let Some(next) = a
            .checked_sub(b)
            .and_then(|delta| sums[side].unwrap_or(0).checked_add(delta))
        else {
            return false;
        };
        sums[side] = Some(next);
        count += 1;
    }
    match &window.latest_change {
        Some(Some(delta)) => {
            delta.matched_contracts == count
                && sums
                    .into_iter()
                    .zip([&delta.calls, &delta.puts])
                    .all(|(sum, expected)| {
                        sum.map(|value| value.to_string()).as_ref()
                            == expected.as_ref().and_then(Option::as_ref)
                    })
        }
        _ => count == 0,
    }
}

fn positive_decimal(value: &str) -> bool {
    value.bytes().all(|ch| ch.is_ascii_digit() || ch == b'.')
        && rust_decimal::Decimal::from_str_exact(value)
            .is_ok_and(|n| n > rust_decimal::Decimal::ZERO)
}

fn valid_count(value: &str) -> bool {
    value.parse::<u128>().is_ok_and(|n| n.to_string() == value)
}

fn valid_mark(
    mark: &Option<Option<Box<InterestMark>>>,
    day: Option<&InterestDay>,
    as_of: DateTime<Utc>,
) -> bool {
    mark.as_ref()
        .and_then(|row| row.as_deref())
        .is_none_or(|mark| {
            let Some(day) = day else { return false };
            valid_count(&mark.value)
                && mark.value.len() <= 28
                && mark.observed_at.parse::<DateTime<Utc>>().is_ok_and(|at| {
                    at <= as_of
                        && at.with_timezone(&New_York).date_naive().to_string() == day.session_date
                        && day.points.last().is_some_and(|last| {
                            last.observed_at
                                .parse::<DateTime<Utc>>()
                                .is_ok_and(|end| at <= end)
                        })
                })
        })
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

fn valid_day(day: &InterestDay, earlier: Option<&InterestDay>, as_of: DateTime<Utc>) -> bool {
    day.session_date.parse::<NaiveDate>().is_ok()
        && day
            .points
            .windows(2)
            .all(|pair| pair[0].minute < pair[1].minute)
        && day.points.iter().all(|point| {
            let Ok(at) = point.observed_at.parse::<DateTime<Utc>>() else {
                return false;
            };
            let local = at.with_timezone(&New_York);
            let mut sides = [&point.calls, &point.puts]
                .into_iter()
                .flatten()
                .flatten()
                .peekable();
            at <= as_of
                && local.date_naive().to_string() == day.session_date
                && point.minute == (local.hour() * 60 + local.minute()) / 5 * 5
                && (1..=day.candidate_contracts).contains(&point.observed_contracts)
                && sides.peek().is_some()
                && sides.all(|value| valid_count(value))
                && valid_change(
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
        })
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
