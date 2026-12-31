mod schedule;
#[cfg(test)]
mod tests;

use crate::{
    ErrorBody,
    market_event::{
        MarketEvent, MarketEventImpact as Impact, MarketEventKind as Kind,
        MarketEventScope as Scope, MarketEventSource, MarketEventStatus as Status,
    },
    market_reads::MarketReadError,
};
use axum::{
    Json,
    extract::{Query, rejection::QueryRejection},
};
use chrono::{DateTime, Datelike, Days, NaiveDate, TimeZone, Utc, Weekday};
use chrono_tz::{
    America::{Chicago, New_York},
    Europe::London,
    Tz,
};
use schedule::*;
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, OpenApi, ToSchema};

pub(crate) const CALENDAR: &str = "/api/v1/market/calendar";

#[derive(Deserialize, IntoParams)]
#[serde(deny_unknown_fields)]
#[into_params(parameter_in = Query)]
pub(crate) struct CalendarQuery {
    /// Inclusive UTC date in YYYY-MM-DD format.
    #[param(format = Date)]
    from: String,
    /// Exclusive UTC date in YYYY-MM-DD format, at most 93 days after `from`.
    #[param(format = Date)]
    until: String,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct MarketCalendarCoverage {
    scope: Scope,
    /// Inclusive source coverage date.
    from: NaiveDate,
    /// Exclusive source coverage date.
    until: NaiveDate,
    source: MarketEventSource,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct MarketCalendar {
    events: Vec<MarketEvent>,
    coverage: Vec<MarketCalendarCoverage>,
}

#[derive(OpenApi)]
#[openapi(
    paths(calendar),
    components(schemas(
        MarketCalendar,
        MarketCalendarCoverage,
        MarketEvent,
        Kind,
        Scope,
        Status,
        Impact,
        MarketEventSource
    ))
)]
pub(crate) struct MarketCalendarApi;

#[utoipa::path(get, path = "/api/v1/market/calendar", operation_id = "marketCalendar", params(CalendarQuery),
    security(("adminSession" = []), ("adminBearer" = [])),
    responses((status = 200, body = MarketCalendar), (status = 400, body = ErrorBody),
        (status = 401, body = ErrorBody), (status = 403, body = ErrorBody),
        (status = 429, body = ErrorBody)))]
pub(crate) async fn calendar(
    query: Result<Query<CalendarQuery>, QueryRejection>,
) -> Result<Json<MarketCalendar>, MarketReadError> {
    let Query(CalendarQuery { from, until }) = query.map_err(|_| MarketReadError::InvalidQuery)?;
    let from = query_day(&from)?;
    let until = query_day(&until)?;
    let duration = (until - from).num_days();
    if !(1..=93).contains(&duration)
        || from < first_of_year(RULE_YEARS.start)
        || until > first_of_year(RULE_YEARS.end)
    {
        return Err(MarketReadError::InvalidQuery);
    }
    Ok(Json(build(from, until)))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CalendarView {
    Full,
    Public,
}

/// Only general calendar facts, independent of all personal watchlists.
pub(crate) fn public_events(now: DateTime<Utc>) -> Vec<(DateTime<Utc>, String)> {
    let from = now.date_naive();
    sorted_events(from, from + Days::new(31), CalendarView::Public)
        .into_iter()
        .filter(|e| {
            e.starts_at > now
                && e.symbols.is_empty()
                && !matches!(e.kind, Kind::Funding | Kind::External)
                && !matches!(e.status, Status::Unverified)
        })
        .take(16)
        .map(|e| (e.starts_at, e.title))
        .collect()
}

fn query_day(value: &str) -> Result<NaiveDate, MarketReadError> {
    NaiveDate::parse_from_str(value, "%Y-%m-%d")
        .ok()
        .filter(|date| date.format("%Y-%m-%d").to_string() == value)
        .ok_or(MarketReadError::InvalidQuery)
}

fn candidates(from: NaiveDate, until: NaiveDate, view: CalendarView) -> Vec<MarketEvent> {
    let mut events = Vec::new();
    // A previous New York date can extend past UTC midnight.
    let previous = from.pred_opt().expect("prior calendar date");
    for date in previous.iter_days().take_while(|date| *date < until) {
        if view == CalendarView::Full && FUNDING_YEARS.contains(&date.year()) {
            crypto_events(date, &mut events);
        }
        equity_events(date, &mut events);
    }
    for year in previous.year().max(RULE_YEARS.start)..=until.year().min(RULE_YEARS.end - 1) {
        dst_events(year, &mut events);
        if OPTIONS_YEARS.contains(&year) {
            options_events(year, view, &mut events);
        }
        if EQUITY_YEARS.contains(&year) {
            quarter_events(year, &mut events);
        }
    }
    events
}

fn sorted_events(from: NaiveDate, until: NaiveDate, view: CalendarView) -> Vec<MarketEvent> {
    let mut events = candidates(from, until, view);
    let start = utc(from, 0);
    let end = utc(until, 0);
    events.retain(|event| {
        event.starts_at < end
            && event
                .ends_at
                .map_or(event.starts_at >= start, |until| until > start)
    });
    events.sort_unstable_by(|left, right| {
        (left.starts_at, left.id.as_str()).cmp(&(right.starts_at, right.id.as_str()))
    });
    events
}

fn build(from: NaiveDate, until: NaiveDate) -> MarketCalendar {
    MarketCalendar {
        events: sorted_events(from, until, CalendarView::Full),
        coverage: vec![
            coverage(Scope::UsEquities, EQUITY_YEARS, NYSE),
            coverage(Scope::UsBonds, BOND_YEARS, SIFMA),
            coverage(Scope::UsOptions, OPTIONS_YEARS, CBOE),
            MarketCalendarCoverage {
                scope: Scope::Vix,
                from: day(OPTIONS_YEARS.start, 1, 1),
                // December requires the following January's Cboe calendar.
                until: day(OPTIONS_YEARS.end - 1, 12, 1),
                source: market_source(VIX),
            },
            coverage(Scope::UsMarkets, RULE_YEARS, DST),
            coverage(Scope::HyperliquidPerp, FUNDING_YEARS, HYPERLIQUID),
            coverage(Scope::BinanceStylePerp, FUNDING_YEARS, BINANCE),
        ],
    }
}

fn coverage(scope: Scope, years: std::ops::Range<i32>, source: Source) -> MarketCalendarCoverage {
    MarketCalendarCoverage {
        scope,
        from: first_of_year(years.start),
        until: first_of_year(years.end),
        source: market_source(source),
    }
}

fn market_source((name, url): Source) -> MarketEventSource {
    MarketEventSource {
        name: name.into(),
        url: (!url.is_empty()).then(|| url.into()),
    }
}

fn event(
    kind: Kind,
    scope: Scope,
    start: DateTime<Utc>,
    title: impl Into<String>,
    source: Source,
) -> MarketEvent {
    let impact = match kind {
        Kind::EquityClosed | Kind::EquityEarlyClose | Kind::QuarterlyWitching | Kind::YearEnd => {
            Impact::High
        }
        Kind::Funding | Kind::EuropeCloseOverlap | Kind::ExtendedClose => Impact::Low,
        _ => Impact::Medium,
    };
    let status = match kind {
        Kind::EquityClosed
        | Kind::EquityEarlyClose
        | Kind::BondClosedEquitiesOpen
        | Kind::SessionOpen
        | Kind::SessionClose
        | Kind::MarketOnClose => Status::Official,
        _ => Status::RuleDerived,
    };
    MarketEvent {
        id: format!("{scope:?}/{kind:?}/{}", start.timestamp()),
        kind,
        scope,
        title: title.into(),
        starts_at: start,
        ends_at: None,
        timezone: match kind {
            Kind::Funding => "UTC",
            Kind::EuropeCloseOverlap => "Europe/London",
            Kind::VixExpiry => "America/Chicago",
            _ => "America/New_York",
        }
        .into(),
        status,
        impact,
        symbols: if scope == Scope::Vix {
            vec!["VIX.CBOE".into()]
        } else {
            Vec::new()
        },
        source: market_source(source),
        detail: None,
        retrieved_at: None,
    }
}

fn day(year: i32, month: u32, date: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(year, month, date).expect("valid calendar date")
}

fn first_of_year(year: i32) -> NaiveDate {
    day(year, 1, 1)
}

fn utc(date: NaiveDate, hour: u32) -> DateTime<Utc> {
    date.and_hms_opt(hour, 0, 0)
        .expect("valid UTC clock time")
        .and_utc()
}

fn local(tz: Tz, date: NaiveDate, hour: u32, minute: u32) -> DateTime<Utc> {
    tz.from_local_datetime(&date.and_hms_opt(hour, minute, 0).expect("valid clock time"))
        .latest()
        .expect("event rules use existing local clock times")
        .with_timezone(&Utc)
}

fn eastern(date: NaiveDate, hour: u32, minute: u32) -> DateTime<Utc> {
    local(New_York, date, hour, minute)
}

fn all_day(
    kind: Kind,
    scope: Scope,
    date: NaiveDate,
    title: impl Into<String>,
    source: Source,
) -> MarketEvent {
    let mut result = event(kind, scope, eastern(date, 0, 0), title, source);
    let tomorrow = date.succ_opt().expect("following calendar date");
    result.ends_at = Some(eastern(tomorrow, 0, 0));
    result
}

fn crypto_events(date: NaiveDate, events: &mut Vec<MarketEvent>) {
    for hour in 0..24 {
        events.push(event(
            Kind::Funding,
            Scope::HyperliquidPerp,
            utc(date, hour),
            "Hyperliquid 每小时资金时点",
            HYPERLIQUID,
        ));
    }
    for hour in [0, 8, 16] {
        let mut item = event(
            Kind::Funding,
            Scope::BinanceStylePerp,
            utc(date, hour),
            "Binance 式默认资金时点",
            BINANCE,
        );
        item.detail = Some("默认八小时间隔。单一合约可能调整，实际结算时间以平台为准。".into());
        events.push(item);
    }
}

fn equity_events(date: NaiveDate, events: &mut Vec<MarketEvent>) {
    if let Some(holiday) = equity_holiday(date) {
        events.push(all_day(
            Kind::EquityClosed,
            Scope::UsEquities,
            date,
            format!("{holiday} · 美股休市"),
            NYSE,
        ));
        return;
    }
    if !equity_session(date) {
        return;
    }
    if let Some(holiday) = bond_only_holiday(date) {
        let mut item = all_day(
            Kind::BondClosedEquitiesOpen,
            Scope::UsBonds,
            date,
            format!("{holiday} · 债市休市建议，美股开市"),
            SIFMA,
        );
        item.detail = Some("SIFMA 建议适用于指定美元固定收益市场。美股按 NYSE 日历开市。".into());
        events.push(item);
    }
    events.push(event(
        Kind::SessionOpen,
        Scope::UsEquities,
        eastern(date, 9, 30),
        "美股核心交易开盘",
        NYSE,
    ));
    let mut europe = event(
        Kind::EuropeCloseOverlap,
        Scope::UsEquities,
        local(London, date, 16, 30),
        "欧洲收盘重叠参考",
        LONDON,
    );
    europe.detail = Some("按伦敦 16:30 常规时点换算。欧洲节假日和临时变更未核验。".into());
    events.push(europe);
    if let Some(holiday) = equity_early_close(date) {
        events.push(event(
            Kind::EquityEarlyClose,
            Scope::UsEquities,
            eastern(date, 13, 0),
            format!("{holiday} · 美股提早收盘"),
            NYSE,
        ));
        return;
    }
    events.push(event(
        Kind::MarketOnClose,
        Scope::UsEquities,
        eastern(date, 15, 50),
        "NYSE MOC 收盘竞价失衡时段开始",
        NYSE,
    ));
    events.push(event(
        Kind::SessionClose,
        Scope::UsEquities,
        eastern(date, 16, 0),
        "美股核心交易收盘",
        NYSE,
    ));
    if options_session(date) {
        let mut item = event(
            Kind::ExtendedClose,
            Scope::UsOptions,
            eastern(date, 16, 15),
            "适用期权 16:15 收盘参考",
            NYSE,
        );
        item.detail = Some("仅适用于交易所公布的部分期权产品。具体时段以合约规格为准。".into());
        events.push(item);
    }
}

fn nth_weekday(year: i32, month: u32, weekday: Weekday, number: u32) -> NaiveDate {
    let first = day(year, month, 1);
    first
        + Days::new(u64::from(
            (weekday.num_days_from_monday() + 7 - first.weekday().num_days_from_monday()) % 7
                + 7 * (number - 1),
        ))
}

fn dst_events(year: i32, events: &mut Vec<MarketEvent>) {
    let start = nth_weekday(
        year,
        chrono::Month::March.number_from_month(),
        Weekday::Sun,
        2,
    );
    let end = nth_weekday(
        year,
        chrono::Month::November.number_from_month(),
        Weekday::Sun,
        1,
    );
    for (kind, date, transition, title) in [
        (
            Kind::DstStart,
            start,
            eastern(start, 3, 0),
            "美东夏令时开始",
        ),
        // The second local 01:00 is the instant after clocks go back.
        (Kind::DstEnd, end, eastern(end, 1, 0), "美东夏令时结束"),
    ] {
        events.push(event(kind, Scope::UsMarkets, transition, title, DST));
        let reminder = date - Days::new(3);
        events.push(event(
            Kind::DstReminder,
            Scope::UsMarkets,
            eastern(reminder, 9, 0),
            format!("三天后 · {title}"),
            DST,
        ));
    }
}

fn previous_options_session(date: NaiveDate) -> Option<NaiveDate> {
    let mut date = date.pred_opt()?;
    while OPTIONS_YEARS.contains(&date.year()) {
        if options_session(date) {
            return Some(date);
        }
        date = date.pred_opt()?;
    }
    None
}

fn next_month(year: i32, month: u32) -> (i32, u32) {
    if month == 12 {
        (year + 1, 1)
    } else {
        (year, month + 1)
    }
}

fn options_events(year: i32, view: CalendarView, events: &mut Vec<MarketEvent>) {
    for month in 1..=12 {
        let third_friday = nth_weekday(year, month, Weekday::Fri, 3);
        let expiry = if options_session(third_friday) {
            Some(third_friday)
        } else {
            previous_options_session(third_friday)
        };
        if let Some(expiry) = expiry {
            let mut item = all_day(
                Kind::OptionsExpiry,
                Scope::UsOptions,
                expiry,
                "标准月度期权到期",
                CBOE,
            );
            item.detail = Some(
                if expiry == third_friday {
                    "按第三个周五推导。个别合约以交易所规格为准。"
                } else {
                    "第三个周五适逢 Cboe 常规交易休市，按前一交易日推导。"
                }
                .into(),
            );
            events.push(item);
            if month % 3 == 0 {
                let mut item = all_day(
                    Kind::QuarterlyWitching,
                    Scope::UsOptions,
                    expiry,
                    "季度多合约集中到期",
                    CBOE,
                );
                item.detail = Some("三巫日／四巫日为市场俗称。此日期为月度期权与季度合约同日到期的日历提示，个别合约以交易所规格为准。".into());
                events.push(item);
            }
        }
        // VX expiry always carries a symbol, so the public board excludes it.
        if view == CalendarView::Public {
            continue;
        }
        let (following_year, following_month) = next_month(year, month);
        if !OPTIONS_YEARS.contains(&following_year) {
            continue;
        }
        let following_friday = nth_weekday(following_year, following_month, Weekday::Fri, 3);
        let wednesday = following_friday - Days::new(30);
        let adjusted = !options_session(wednesday) || !options_session(following_friday);
        let expiry = if adjusted {
            previous_options_session(wednesday)
        } else {
            Some(wednesday)
        };
        if let Some(expiry) = expiry {
            let mut item = event(
                Kind::VixExpiry,
                Scope::Vix,
                local(Chicago, expiry, 8, 0),
                "VIX 标准月度 VX 期货到期",
                VIX,
            );
            item.detail = Some(if adjusted {
                "涉及 Cboe 休市例外，按规则取该周三之前的最后一个营业日。时点为到期 VX 合约的交易结束参考。"
            } else {
                "按距次月第三个周五 30 日的周三推导。时点为到期 VX 合约的交易结束参考。"
            }.into());
            events.push(item);
        }
    }
}

fn quarter_events(year: i32, events: &mut Vec<MarketEvent>) {
    for month in [3, 6, 9, 12] {
        let (following_year, following_month) = next_month(year, month);
        let mut date = day(following_year, following_month, 1)
            .pred_opt()
            .expect("quarter end");
        let mut sessions = Vec::new();
        while sessions.len() < 3 {
            if equity_session(date) {
                sessions.push(date);
            }
            date = date.pred_opt().expect("prior session exists");
        }
        let last = sessions[0];
        let start = eastern(sessions[2], 9, 30);
        let end = eastern(
            last,
            if equity_early_close(last).is_some() {
                13
            } else {
                16
            },
            0,
        );
        for kind in [Kind::QuarterEnd, Kind::YearEnd] {
            if kind == Kind::YearEnd && month != 12 {
                continue;
            }
            let mut item = event(
                kind,
                Scope::UsEquities,
                start,
                if kind == Kind::QuarterEnd {
                    "季末观察窗口"
                } else {
                    "年末观察窗口"
                },
                NYSE,
            );
            item.ends_at = Some(end);
            item.detail = Some("按 NYSE 日历取末三个交易日。此观察区间不判断实际资金流向。".into());
            events.push(item);
        }
    }
}
