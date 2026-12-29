use super::*;
use finance_client::models::OptionCell;

pub(super) fn amounts(
    premium: Option<&String>,
    buy: Option<&String>,
    sell: Option<&String>,
) -> bool {
    match (premium, buy, sell) {
        (None, None, None) => true,
        (Some(p), Some(a), Some(b)) if nonnegative(p) && nonnegative(a) && nonnegative(b) => {
            decimal(a)
                .zip(decimal(b))
                .and_then(|(a, b)| a.checked_add(b))
                .is_some_and(|v| Some(v) <= decimal(p))
        }
        _ => false,
    }
}
pub(super) fn signed_quantity(volume: &str, unknown: &str, dealer: Option<&String>) -> bool {
    if !unsigned(volume) || !unsigned(unknown) {
        return false;
    }
    let Some((v, u)) = decimal(volume).zip(decimal(unknown)) else {
        return false;
    };
    match dealer {
        None => v == u,
        Some(d) => v > u && decimal(d).is_some_and(|x| x.abs() <= v - u),
    }
}
pub(super) fn cell(c: &OptionCell, day: &str) -> bool {
    if !is_date(&c.expiry)
        || !is_date(&c.last_trade)
        || c.expiry.as_str() < day
        || c.last_trade > c.expiry
        || !strike(&c.strike)
        || !matches!(c.right.as_str(), "C" | "P")
        || [
            &c.oi,
            &c.previous,
            &c.eod_volume,
            &c.tape_volume,
            &c.volume,
            &c.unknown,
        ]
        .into_iter()
        .filter_map(opt)
        .any(|n| !count(n))
        || opt(&c.volume) != opt(&c.eod_volume).or(opt(&c.tape_volume))
        || !amounts(opt(&c.premium), opt(&c.buy), opt(&c.sell))
        || ![&c.gex, &c.gamma]
            .into_iter()
            .filter_map(opt)
            .all(|x| nonnegative(x))
        || ![&c.spot, &c.iv]
            .into_iter()
            .filter_map(opt)
            .all(|x| positive(x))
        || [&c.oi_ns, &c.greek_ns]
            .into_iter()
            .filter_map(opt)
            .any(|x| !nanos(x))
        || [&c.greek_ms, &c.publication_ms]
            .into_iter()
            .filter_map(opt)
            .any(|x| !clock(*x))
        || opt(&c.spot_ms).is_some_and(|t| !clock(*t))
        || opt(&c.spot).is_some()
            && !opt(&c.spot_ms)
                .zip(opt(&c.greek_ms))
                .is_some_and(|(a, b)| a <= b)
        || opt(&c.oi_ns).is_some() != opt(&c.oi).is_some()
        || opt(&c.publication_ms).is_some() != opt(&c.oi).is_some()
        || opt(&c.greek_ns).is_some() != opt(&c.greek_source).is_some()
        || opt(&c.greek_ms).is_some() != opt(&c.greek_source).is_some()
        || opt(&c.greek_source).is_some_and(|x| !matches!(x.as_str(), "minute" | "eod"))
        || opt(&c.gamma).is_some() && (opt(&c.spot).is_none() || opt(&c.greek_source).is_none())
        || opt(&c.gex).is_some() && (opt(&c.oi).is_none() || opt(&c.gamma).is_none())
        || opt(&c.flow_gex).is_some_and(|x| {
            decimal(x).is_none() || opt(&c.dealer).is_none() || opt(&c.gamma).is_none()
        })
    {
        return false;
    }
    match (opt(&c.tape_volume), opt(&c.unknown)) {
        (None, None) if opt(&c.premium).is_none() && opt(&c.dealer).is_none() => {}
        (Some(v), Some(u)) if signed_quantity(v, u, opt(&c.dealer)) => {}
        _ => return false,
    }
    match (opt(&c.oi), opt(&c.previous), opt(&c.change)) {
        (Some(a), Some(b), Some(d)) => {
            signed(d)
                && a.parse::<i128>()
                    .ok()
                    .zip(b.parse::<i128>().ok())
                    .map(|(a, b)| a - b)
                    == d.parse().ok()
        }
        (Some(_), Some(_), None) => false,
        (_, _, None) => true,
        _ => false,
    }
}

impl Heatmap {
    pub(super) fn matches(&self, p: &OptionHeatmap) -> bool {
        if self.root != p.root
            || p.session_date != self.session_date.to_string()
            || p.strike_count > 100_000
            || p.expiry_count > 10_000
            || p.expiry_offset != self.expiry_offset.unwrap_or_default().min(p.expiry_count)
            || p.strike_offset > p.strike_count
            || self
                .strike_offset
                .is_some_and(|n| p.strike_offset != n.min(p.strike_count))
            || p.strikes.len() != (p.strike_count - p.strike_offset).min(21) as usize
            || p.expiries.len() != (p.expiry_count - p.expiry_offset).min(8) as usize
            || !p.strikes.iter().all(|s| strike(s))
            || !p
                .strikes
                .windows(2)
                .all(|w| decimal(&w[0]) > decimal(&w[1]))
            || !p
                .expiries
                .iter()
                .all(|s| is_date(s) && s >= &p.session_date)
            || !p.expiries.windows(2).all(|w| w[0] < w[1])
            || p.cells.len() > p.strikes.len() * p.expiries.len() * 2
        {
            return false;
        }
        match opt(&p.report) {
            Some(s)
                if s.session_date == p.session_date
                    && s.pending == p.pending
                    && s.contracts >= p.cells.len() as u32
                    && session::valid(s, false) => {}
            None if p.strike_count == 0 && p.expiry_count == 0 => {}
            _ => return false,
        }
        let mut keys = HashSet::new();
        p.cells.iter().all(|c| {
            cell(c, &p.session_date)
                && super::super::terms::cell(&p.root, c)
                && p.strikes.contains(&c.strike)
                && p.expiries.contains(&c.expiry)
                && (!self.zero_dte.unwrap_or(false) || c.last_trade == p.session_date)
                && keys.insert((&c.strike, &c.expiry, &c.right))
        })
    }
}
