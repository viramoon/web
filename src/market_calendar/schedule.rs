use chrono::{Datelike, NaiveDate, Weekday};

pub(super) type Source = (&'static str, &'static str);

pub(super) const NYSE: Source = (
    "NYSE 交易时段与节假日",
    "https://www.nyse.com/trade/hours-calendars",
);
pub(super) const SIFMA: Source = (
    "SIFMA 固定收益市场节假日建议",
    "https://www.sifma.org/resources/general/holiday-schedule",
);
pub(super) const CBOE: Source = (
    "Cboe 美国期权时段与节假日",
    "https://www.cboe.com/about/hours/us-options/",
);
pub(super) const VIX: Source = (
    "Cboe VX 期货合约规格",
    "https://www.cboe.com/tradable_products/vix/vix_futures/specifications/",
);
pub(super) const DST: Source = (
    "美国 NIST 夏令时规则",
    "https://www.nist.gov/pml/time-and-frequency-division/popular-links/daylight-saving-time-dst",
);
pub(super) const LONDON: Source = ("伦敦常规收盘时点参考", "");
pub(super) const HYPERLIQUID: Source = (
    "Hyperliquid 资金费率文档",
    "https://hyperliquid.gitbook.io/hyperliquid-docs/trading/funding",
);
pub(super) const BINANCE: Source = (
    "Binance 默认资金间隔说明",
    "https://www.binance.com/en/support/faq/detail/360033525031",
);

pub(super) const EQUITY_YEARS: std::ops::Range<i32> = 2026..2029;
pub(super) const BOND_YEARS: std::ops::Range<i32> = 2026..2028;
pub(super) const OPTIONS_YEARS: std::ops::Range<i32> = 2026..2028;
pub(super) const RULE_YEARS: std::ops::Range<i32> = 2007..2101;
pub(super) const FUNDING_YEARS: std::ops::Range<i32> = 2026..2101;

type Holiday = (&'static str, &'static str);

// The official NYSE holidays are bounded by the published table. For 2026–2027
// the Cboe regular-session full closures match these dates.
const HOLIDAYS: &[Holiday] = &[
    ("2026-01-01", "元旦"),
    ("2026-01-19", "马丁·路德·金纪念日"),
    ("2026-02-16", "华盛顿诞辰纪念日"),
    ("2026-04-03", "耶稣受难日"),
    ("2026-05-25", "阵亡将士纪念日"),
    ("2026-06-19", "六月节"),
    ("2026-07-03", "独立日补休"),
    ("2026-09-07", "劳动节"),
    ("2026-11-26", "感恩节"),
    ("2026-12-25", "圣诞节"),
    ("2027-01-01", "元旦"),
    ("2027-01-18", "马丁·路德·金纪念日"),
    ("2027-02-15", "华盛顿诞辰纪念日"),
    ("2027-03-26", "耶稣受难日"),
    ("2027-05-31", "阵亡将士纪念日"),
    ("2027-06-18", "六月节补休"),
    ("2027-07-05", "独立日补休"),
    ("2027-09-06", "劳动节"),
    ("2027-11-25", "感恩节"),
    ("2027-12-24", "圣诞节补休"),
    ("2028-01-17", "马丁·路德·金纪念日"),
    ("2028-02-21", "华盛顿诞辰纪念日"),
    ("2028-04-14", "耶稣受难日"),
    ("2028-05-29", "阵亡将士纪念日"),
    ("2028-06-19", "六月节"),
    ("2028-07-04", "独立日"),
    ("2028-09-04", "劳动节"),
    ("2028-11-23", "感恩节"),
    ("2028-12-25", "圣诞节"),
];

const EARLY_CLOSES: &[Holiday] = &[
    ("2026-11-27", "感恩节次日"),
    ("2026-12-24", "圣诞夜"),
    ("2027-11-26", "感恩节次日"),
    ("2028-07-03", "独立日前一日"),
    ("2028-11-24", "感恩节次日"),
];

const BOND_ONLY_HOLIDAYS: &[Holiday] = &[
    ("2026-10-12", "哥伦布日"),
    ("2026-11-11", "退伍军人节"),
    ("2027-10-11", "哥伦布日"),
    ("2027-11-11", "退伍军人节"),
];

fn holiday(known: &[Holiday], day: NaiveDate) -> Option<&'static str> {
    let date = day.format("%F").to_string();
    known
        .iter()
        .find_map(|(key, label)| (*key == date).then_some(*label))
}

pub(super) fn equity_holiday(day: NaiveDate) -> Option<&'static str> {
    holiday(HOLIDAYS, day)
}

pub(super) fn equity_early_close(day: NaiveDate) -> Option<&'static str> {
    holiday(EARLY_CLOSES, day)
}

pub(super) fn bond_only_holiday(day: NaiveDate) -> Option<&'static str> {
    holiday(BOND_ONLY_HOLIDAYS, day)
}

pub(super) fn equity_session(day: NaiveDate) -> bool {
    EQUITY_YEARS.contains(&day.year()) && weekday(day) && equity_holiday(day).is_none()
}

pub(super) fn options_session(day: NaiveDate) -> bool {
    OPTIONS_YEARS.contains(&day.year()) && weekday(day) && equity_holiday(day).is_none()
}

fn weekday(day: NaiveDate) -> bool {
    !matches!(day.weekday(), Weekday::Sat | Weekday::Sun)
}
