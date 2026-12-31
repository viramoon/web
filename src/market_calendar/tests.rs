use super::*;

fn dates(from: &str, until: &str) -> MarketCalendar {
    build(
        query_day(from).ok().expect("valid start date"),
        query_day(until).ok().expect("valid end date"),
    )
}

fn unique(events: &[MarketEvent], kind: Kind) -> &MarketEvent {
    let mut matching = events.iter().filter(|event| event.kind == kind);
    let event = matching.next().expect("expected calendar event");
    assert!(matching.next().is_none());
    event
}

#[test]
fn public_events_match_the_full_calendar_filter() {
    for now in [
        utc(day(2025, 12, 1), 0), // NYSE coverage starts exactly at the excluded end.
        utc(day(2025, 12, 2), 0),
        utc(day(2026, 3, 7), 12), // Weekend before the DST transition.
        eastern(day(2026, 3, 9), 9, 30), // An event starting now is excluded.
        utc(day(2026, 5, 18), 0), // VX expiry must stay private.
        utc(day(2026, 6, 17), 23), // Two option events share a start time.
        utc(day(2026, 11, 1), 5),
        utc(day(2026, 12, 28), 22), // Year-end and quarter-end overlap.
        utc(day(2028, 12, 31), 23),
    ] {
        let from = now.date_naive();
        let expected: Vec<_> = build(from, from + Days::new(31))
            .events
            .into_iter()
            .filter(|e| {
                e.starts_at > now
                    && e.symbols.is_empty()
                    && !matches!(e.kind, Kind::Funding | Kind::External)
                    && e.status != Status::Unverified
            })
            .take(16)
            .map(|e| (e.starts_at, e.title))
            .collect();
        assert_eq!(public_events(now), expected, "{now}");
    }
}

#[test]
fn public_candidates_skip_funding_and_vx_before_windowing_and_sorting() {
    let from = day(2026, 3, 1);
    let until = from + Days::new(31);
    let full = candidates(from, until, CalendarView::Full);
    let public = candidates(from, until, CalendarView::Public);
    // 32 dates including the prior day, plus one VX expiry per month of 2026.
    assert_eq!(full.len(), public.len() + 32 * (24 + 3) + 12);
    assert!(
        public
            .iter()
            .all(|e| !matches!(e.kind, Kind::Funding | Kind::VixExpiry))
    );

    // The UTC window retains 31 funding days and only the March VX expiry.
    let full = sorted_events(from, until, CalendarView::Full);
    let public = sorted_events(from, until, CalendarView::Public);
    assert_eq!(full.len(), public.len() + 31 * (24 + 3) + 1);
}

#[test]
fn official_holidays_and_early_closes_preserve_exchange_scope() {
    let holiday = dates("2026-11-26", "2026-11-27");
    let equity_close = unique(&holiday.events, Kind::EquityClosed);
    assert_eq!(equity_close.status, Status::Official);
    assert_eq!(
        equity_close.starts_at.to_rfc3339(),
        "2026-11-26T05:00:00+00:00"
    );
    assert_eq!(
        equity_close.ends_at.unwrap().to_rfc3339(),
        "2026-11-27T05:00:00+00:00"
    );
    assert!(
        !holiday
            .events
            .iter()
            .any(|event| event.kind == Kind::SessionOpen)
    );

    let early = dates("2026-11-27", "2026-11-28");
    let early_close = unique(&early.events, Kind::EquityEarlyClose);
    assert_eq!(early_close.status, Status::Official);
    assert_eq!(
        early_close.starts_at.to_rfc3339(),
        "2026-11-27T18:00:00+00:00"
    );
    assert!(!early.events.iter().any(|event| matches!(
        event.kind,
        Kind::MarketOnClose | Kind::SessionClose | Kind::ExtendedClose
    )));

    let bond = dates("2027-10-11", "2027-10-12");
    assert_eq!(
        unique(&bond.events, Kind::BondClosedEquitiesOpen).scope,
        Scope::UsBonds
    );
    let regular_close = unique(&bond.events, Kind::SessionClose);
    assert_eq!(
        regular_close.starts_at.to_rfc3339(),
        "2027-10-11T20:00:00+00:00"
    );
    assert_eq!(
        unique(&bond.events, Kind::MarketOnClose)
            .starts_at
            .to_rfc3339(),
        "2027-10-11T19:50:00+00:00"
    );
    assert_eq!(
        unique(&bond.events, Kind::ExtendedClose)
            .starts_at
            .to_rfc3339(),
        "2027-10-11T20:15:00+00:00"
    );
}

#[test]
fn dst_uses_the_transition_instant_and_three_local_calendar_days() {
    let spring = dates("2026-03-05", "2026-03-10");
    let reminder = unique(&spring.events, Kind::DstReminder);
    assert_eq!(reminder.starts_at.to_rfc3339(), "2026-03-05T14:00:00+00:00");
    assert_eq!(reminder.status, Status::RuleDerived);
    assert_eq!(
        unique(&spring.events, Kind::DstStart)
            .starts_at
            .to_rfc3339(),
        "2026-03-08T07:00:00+00:00"
    );

    let monday = dates("2026-03-09", "2026-03-10");
    assert_eq!(
        unique(&monday.events, Kind::SessionOpen)
            .starts_at
            .to_rfc3339(),
        "2026-03-09T13:30:00+00:00"
    );
    // London has not switched yet. This reference is 12:30 Eastern that week.
    assert_eq!(
        unique(&monday.events, Kind::EuropeCloseOverlap)
            .starts_at
            .to_rfc3339(),
        "2026-03-09T16:30:00+00:00"
    );

    let autumn = dates("2026-10-29", "2026-11-02");
    assert_eq!(
        unique(&autumn.events, Kind::DstReminder)
            .starts_at
            .to_rfc3339(),
        "2026-10-29T13:00:00+00:00"
    );
    assert_eq!(
        unique(&autumn.events, Kind::DstEnd).starts_at.to_rfc3339(),
        "2026-11-01T06:00:00+00:00"
    );
}

#[test]
fn quarterly_options_and_vix_exceptions_use_the_checked_cboe_calendar() {
    let june = dates("2026-06-18", "2026-06-20");
    for kind in [Kind::OptionsExpiry, Kind::QuarterlyWitching] {
        let expiry = unique(&june.events, kind);
        assert_eq!(expiry.starts_at.to_rfc3339(), "2026-06-18T04:00:00+00:00");
        assert_eq!(expiry.status, Status::RuleDerived);
    }
    let may = dates("2026-05-18", "2026-05-22");
    let vix = unique(&may.events, Kind::VixExpiry);
    assert_eq!(vix.starts_at.to_rfc3339(), "2026-05-19T13:00:00+00:00");
    assert_eq!(vix.status, Status::RuleDerived);
    assert_eq!(vix.symbols, ["VIX.CBOE"]);

    let unsupported = dates("2027-12-10", "2027-12-30");
    assert!(
        !unsupported
            .events
            .iter()
            .any(|event| event.kind == Kind::VixExpiry)
    );
    assert_eq!(
        unsupported
            .coverage
            .iter()
            .find(|row| row.scope == Scope::Vix)
            .unwrap()
            .until,
        day(2027, 12, 1)
    );
    let unsupported = dates("2029-11-22", "2029-11-24");
    assert!(!unsupported.events.iter().any(|event| matches!(
        event.kind,
        Kind::EquityClosed | Kind::EquityEarlyClose | Kind::SessionOpen
    )));
}

#[test]
fn funding_and_end_windows_use_a_half_open_query_and_stable_order() {
    let result = dates("2026-12-31", "2027-01-01");
    let binance = result
        .events
        .iter()
        .filter(|event| event.scope == Scope::BinanceStylePerp)
        .map(|event| event.starts_at.naive_utc().time())
        .collect::<Vec<_>>();
    assert_eq!(
        binance,
        [0, 8, 16].map(|hour| utc(day(2026, 12, 31), hour).time())
    );
    assert_eq!(
        result
            .events
            .iter()
            .filter(|event| event.scope == Scope::HyperliquidPerp)
            .count(),
        24
    );
    assert!(
        result
            .events
            .windows(2)
            .all(|pair| (pair[0].starts_at, &pair[0].id) < (pair[1].starts_at, &pair[1].id))
    );
    let year = unique(&result.events, Kind::YearEnd);
    assert_eq!(year.starts_at.to_rfc3339(), "2026-12-29T14:30:00+00:00");
    assert_eq!(
        year.ends_at.unwrap().to_rfc3339(),
        "2026-12-31T21:00:00+00:00"
    );
    assert!(
        !result
            .events
            .iter()
            .any(|event| event.kind == Kind::EquityClosed)
    );
}

#[test]
fn openapi_declares_the_shared_model_and_market_read_credentials() {
    let spec = crate::openapi();
    assert_eq!(
        spec["paths"][CALENDAR]["get"]["operationId"],
        "marketCalendar"
    );
    assert_eq!(
        spec["paths"][CALENDAR]["get"]["security"],
        serde_json::json!([{"adminSession":[]}, {"adminBearer":[]}])
    );
    for name in [
        "MarketEvent",
        "MarketEventKind",
        "MarketEventScope",
        "MarketEventStatus",
        "MarketEventImpact",
        "MarketEventSource",
    ] {
        assert!(
            spec["components"]["schemas"][name].is_object(),
            "missing {name}"
        );
    }
    assert!(query_day("2026-2-08").is_err());
    assert!(query_day("2026-02-30").is_err());
}
