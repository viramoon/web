use super::*;
use finance_client::models::{ContractCoverage, OptionMinute, OptionPrint, QuoteMatch};

fn cursor(s: &str, query: &Prints) -> Option<(u32, i64)> {
    let s = s.strip_prefix(&query.prefix())?;
    if s.len() > 40 || !s.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        return None;
    }
    let (time, key) = s.split_once('.')?;
    let ms = time.parse().ok()?;
    let id = key.parse().ok()?;
    (clock(ms) && id > 0).then_some((ms, id))
}

fn minute(row: &OptionMinute) -> bool {
    let (g, f) = (opt(&row.greeks), opt(&row.flow));
    row.minute < 1440
        && (g.is_some() || f.is_some())
        && f.is_none_or(|v| {
            super::super::terms::minute(v)
                && chain::amounts(opt(&v.premium), opt(&v.buy), opt(&v.sell))
                && chain::signed_quantity(&v.volume, &v.unknown, opt(&v.dealer))
        })
        && g.is_none_or(|v| {
            v.ms / 60000 == row.minute
                && nanos(&v.available_ns)
                && opt(&v.gamma).is_none_or(|x| nonnegative(x) && opt(&v.spot).is_some())
                && opt(&v.iv).is_none_or(|x| positive(x))
                && opt(&v.spot_ms).is_none_or(|t| clock(*t))
                && opt(&v.spot).is_none_or(|x| {
                    positive(x) && opt(&v.spot_ms).is_some_and(|t| *t <= v.ms && v.ms - *t <= 90000)
                })
        })
}
fn history_matches(p: &OptionPrintPage) -> bool {
    let coverage = opt(&p.observed);
    if coverage.is_some_and(|o| !observed(o, &p.session_date)) {
        return false;
    }
    // Finance keeps previous-only rows to show gaps in the 62-day timeline.
    // Only days with evidence contribute to lifetime coverage (including zero OI).
    let mut days = 0;
    for h in &p.history {
        let c = &h.cell;
        if opt(&c.oi).is_none() && opt(&c.greek_source).is_none() && opt(&c.tape_volume).is_none() {
            continue;
        }
        days += 1;
        if coverage
            .is_none_or(|o| days > o.days || h.session_date < o.first || h.session_date > o.last)
        {
            return false;
        }
    }
    true
}
fn observed(o: &ContractCoverage, day: &str) -> bool {
    day_of(&o.first).is_some()
        && day_of(&o.last).is_some()
        && o.first <= o.last
        && o.last.as_str() <= day
        && (1..=10000).contains(&o.days)
        && o.flow_days <= o.days
        && o.pending_days <= o.days
        && match (opt(&o.volume), opt(&o.unknown)) {
            (Some(v), Some(u)) => o.flow_days > 0 && chain::signed_quantity(v, u, opt(&o.dealer)),
            (None, None) => o.flow_days == 0 && opt(&o.dealer).is_none(),
            _ => false,
        }
}

fn quote(sample: &QuoteMatch, ms: u32, source: &str, condition: u32) -> bool {
    if !nonnegative(&sample.price)
        || !count(&sample.size)
        || !nanos(&sample.available_ns)
        || !matches!(
            sample.side.as_str(),
            "buy"
                | "sell"
                | "correction"
                | "condition"
                | "missing"
                | "stale"
                | "thin"
                | "locked"
                | "outside"
                | "mid"
                | "contradiction"
                | "nonfirm"
        )
        || [&sample.bid_size, &sample.ask_size]
            .into_iter()
            .filter_map(opt)
            .any(|v| !count(v))
        || [
            &sample.trade_order,
            &sample.stream_start_ns,
            &sample.quote_order,
        ]
        .into_iter()
        .filter_map(opt)
        .any(|v| source != "live" || !nanos(v))
        || opt(&sample.stream_start_ns).is_some() != opt(&sample.trade_order).is_some()
        || opt(&sample.quote_order).is_some_and(|ord| {
            opt(&sample.trade_order)
                .is_none_or(|t| ord.parse::<u64>().ok() >= t.parse::<u64>().ok())
        })
        || (matches!(condition, 40..=44 | 117) != (sample.side == "correction"))
        || sample.side != "correction" && (!positive(&sample.price) || !positive(&sample.size))
    {
        return false;
    }
    let signed = matches!(sample.side.as_str(), "buy" | "sell");
    if signed != opt(&sample.dealer).is_some() {
        return false;
    }
    match (opt(&sample.quote_ms), opt(&sample.bid), opt(&sample.ask)) {
        (None, None, None) => {
            matches!(sample.side.as_str(), "missing" | "condition" | "correction")
                && opt(&sample.bid_size).is_none()
                && opt(&sample.ask_size).is_none()
                && opt(&sample.quote_order).is_none()
        }
        (Some(t), Some(bid), Some(ask))
            if *t <= ms
                && (source != "strict" || *t < ms)
                && nonnegative(bid)
                && nonnegative(ask)
                && sample.side != "missing" =>
        {
            if !signed {
                return true;
            }
            let (Some(d), Some(p), Some(q), Some(b), Some(a)) = (
                opt(&sample.dealer).and_then(|s| decimal(s)),
                decimal(&sample.price),
                decimal(&sample.size),
                decimal(bid),
                decimal(ask),
            ) else {
                return false;
            };
            let Some(w) = p
                .checked_sub(b)
                .and_then(|lo| lo.checked_sub(a.checked_sub(p)?))
                .and_then(|offset| offset.checked_div(a.checked_sub(b)?))
            else {
                return false;
            };
            let buy = sample.side == "buy";
            ms - *t <= 1500
                && b > Decimal::ZERO
                && b < a
                && (b..=a).contains(&p)
                && opt(&sample.bid_size).is_some_and(|v| positive(v))
                && opt(&sample.ask_size).is_some_and(|v| positive(v))
                && [&sample.bid_condition, &sample.ask_condition]
                    .into_iter()
                    .filter_map(opt)
                    .all(|v| matches!(v, 0 | 1 | 50))
                && matches!(condition, 0 | 18 | 95 | 145 | 146)
                && !(buy && condition == 146 || !buy && condition == 145)
                && w.abs() >= Decimal::new(5, 1)
                && (w > Decimal::ZERO) == buy
                && (-w).checked_mul(q).is_some_and(|n| {
                    n.round_dp_with_strategy(6, rust_decimal::RoundingStrategy::MidpointNearestEven)
                        == d
                })
        }
        _ => false,
    }
}
fn evidence(r: &OptionPrint) -> bool {
    let samples = [
        ("live", opt(&r.live)),
        ("ordered", opt(&r.ordered)),
        ("strict", opt(&r.strict)),
        ("inclusive", opt(&r.inclusive)),
    ];
    let Some(first) = samples.iter().find_map(|(_, s)| *s) else {
        return false;
    };
    if !samples
        .iter()
        .all(|(name, s)| s.is_none_or(|q| quote(q, r.ms, name, r.condition)))
    {
        return false;
    }
    let conflict = samples
        .iter()
        .filter_map(|(_, s)| *s)
        .any(|s| s.price != first.price || s.size != first.size);
    let disagree = samples
        .iter()
        .filter_map(|(_, s)| *s)
        .any(|s| s.side != first.side)
        || opt(&r.strict)
            .zip(opt(&r.inclusive))
            .is_some_and(|(a, b)| opt(&a.bid) != opt(&b.bid) || opt(&a.ask) != opt(&b.ask));
    let primary = opt(&r.live).is_some() || opt(&r.ordered).is_some();
    let signed = matches!(first.side.as_str(), "buy" | "sell");
    let quality = if first.side == "correction" {
        "correction"
    } else if conflict || r.quality == "conflict" {
        "conflict"
    } else if disagree {
        "unstable"
    } else if !signed {
        "unknown"
    } else if primary {
        "ordered"
    } else if opt(&r.strict).is_some() && opt(&r.inclusive).is_some() {
        "consistent"
    } else {
        "single"
    };
    quality == r.quality
        && (!r.unusual || !matches!(quality, "correction" | "conflict"))
        && opt(&r.cluster)
            .is_none_or(|v| r.unusual && positive(v) && matches!(quality, "ordered" | "consistent"))
}

impl Prints {
    fn prefix(&self) -> String {
        format!(
            "{}~{}~{}~{}~{}~{}~",
            self.session_date,
            self.root,
            self.expiry.map(|d| d.to_string()).unwrap_or_default(),
            self.strike
                .as_deref()
                .and_then(decimal)
                .map(|s| s.normalize().to_string())
                .unwrap_or_default(),
            self.right.as_deref().unwrap_or_default(),
            u8::from(self.unusual.unwrap_or(false))
        )
    }
    pub(super) fn valid(&self) -> bool {
        root(&self.root)
            && valid_day(self.session_date)
            && self
                .before
                .as_deref()
                .is_none_or(|s| cursor(s, self).is_some())
            && match (self.expiry, self.strike.as_deref(), self.right.as_deref()) {
                (Some(e), Some(v), Some("C" | "P")) => e >= self.session_date && strike(v),
                (None, None, None) => self.unusual == Some(true),
                _ => false,
            }
    }
    fn contract(&self, expiry: &str, price: &str, right: &str) -> bool {
        day_of(expiry).is_some_and(|d| d >= self.session_date && self.expiry.is_none_or(|x| x == d))
            && strike(price)
            && self
                .strike
                .as_deref()
                .is_none_or(|s| decimal(s) == decimal(price))
            && matches!(right, "C" | "P")
            && self.right.as_ref().is_none_or(|r| r == right)
    }
    pub(super) fn matches(&self, p: &OptionPrintPage) -> bool {
        let before = self.before.as_deref().and_then(|s| cursor(s, self));
        let mut keys = HashSet::new();
        if self.root != p.root
            || self.expiry.map(|d| d.to_string()).as_ref() != opt(&p.expiry)
            || self.right.as_ref() != opt(&p.right)
            || self.strike.as_deref().and_then(decimal) != opt(&p.strike).and_then(|s| decimal(s))
            || opt(&p.strike).is_some_and(|v| !strike(v))
            || self.unusual.unwrap_or(false) != p.unusual
            || self.before.as_ref() != opt(&p.before)
            || p.session_date != self.session_date.to_string()
            || p.rows.len() > 50
            || p.history.len() > 62
            || p.minutes.len() > 1440
            || (self.expiry.is_none() || before.is_some())
                && (!p.minutes.is_empty() || !p.history.is_empty() || opt(&p.observed).is_some())
            || !history_matches(p)
            || !p
                .history
                .windows(2)
                .all(|w| w[0].session_date < w[1].session_date)
            || !p.minutes.windows(2).all(|w| w[0].minute < w[1].minute)
            || !p.minutes.iter().all(minute)
            || !p.rows.windows(2).all(|w| w[0].ms >= w[1].ms)
        {
            return false;
        }
        if let Some(next) = opt(&p.next_cursor) {
            let Some(c) = cursor(next, self) else {
                return false;
            };
            if p.rows.len() != 50
                || p.rows.last().is_none_or(|r| r.ms != c.0)
                || before.is_some_and(|b| b <= c)
            {
                return false;
            }
        }
        p.history.iter().all(|h| {
            day_of(&h.session_date)
                .is_some_and(|d| (0..62).contains(&(self.session_date - d).num_days()))
                && self.contract(&h.cell.expiry, &h.cell.strike, &h.cell.right)
                && chain::cell(&h.cell, &h.session_date)
                && super::super::terms::cell(&p.root, &h.cell)
        }) && p.rows.iter().all(|r| {
            clock(r.ms)
                && before.is_none_or(|b| r.ms <= b.0)
                && self.contract(&r.expiry, &r.strike, &r.right)
                && signed(&r.sequence)
                && r.sequence.parse::<i64>().is_ok()
                && r.condition <= 65535
                && r.exchange <= 65535
                && keys.insert((
                    r.ms,
                    &r.expiry,
                    decimal(&r.strike),
                    &r.right,
                    &r.sequence,
                    r.condition,
                    r.exchange,
                ))
                && (!self.unusual.unwrap_or(false) || r.unusual)
                && super::super::terms::print(&p.root, r)
                && evidence(r)
        })
    }
}
