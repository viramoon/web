//! Daily rows are a separate, bounded read projection. They do not change
//! the entity, active reservations, or lifetime totals used by controls.
use super::*;
use chrono::NaiveDate;

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Page {
    pub daily_sub_account_id: Option<String>,
    pub daily_after: Option<String>,
    pub daily_limit: Option<u16>,
}

pub(super) fn invalid() -> Response {
    api_error(
        StatusCode::BAD_REQUEST,
        "invalid_subaccount_query",
        "Invalid daily attribution query",
    )
}

fn key<'a>(day: &str, child: Option<&'a str>) -> Option<(NaiveDate, Option<&'a str>)> {
    let date = day.parse::<NaiveDate>().ok()?;
    (date.to_string() == day && child.is_none_or(alias)).then_some((date, child))
}

fn cursor(input: &str) -> Option<(NaiveDate, Option<&str>)> {
    let (day, child) = input.split_once('@')?;
    key(day, (!child.is_empty()).then_some(child))
}

impl Page {
    fn limit(&self) -> usize {
        usize::from(self.daily_limit.unwrap_or(1500))
    }
    fn allows(&self, child: Option<&str>) -> bool {
        self.daily_sub_account_id.is_none() || self.daily_sub_account_id.as_deref() == child
    }
    pub fn valid(&self) -> bool {
        (1..=1500).contains(&self.limit())
            && self.daily_sub_account_id.as_deref().is_none_or(alias)
            && self
                .daily_after
                .as_deref()
                .is_none_or(|s| cursor(s).is_some_and(|(_, child)| self.allows(child)))
    }

    pub fn matches(&self, detail: &models::EntityAccountDetail) -> bool {
        let rows = detail
            .daily_attribution_series
            .as_deref()
            .unwrap_or_default();
        let after = self.daily_after.as_deref().and_then(cursor);
        let mut previous = None;
        // Every page is ascending. "After" requests strictly older rows,
        // including other children sharing the boundary date.
        rows.len() <= self.limit()
            && rows.iter().all(|row| {
                let Some(current) = key(&row.date, opt_double_str(&row.sub_account_id)) else {
                    return false;
                };
                self.allows(current.1)
                    && previous.replace(current).is_none_or(|last| last < current)
                    && after.is_none_or(|boundary| current < boundary)
                    && valid_breakdown(&row.attribution, true)
            })
            && opt_double_str(&detail.daily_attribution_next_cursor).is_none_or(|s| {
                rows.len() == self.limit()
                    && rows.first().is_some_and(|first| {
                        cursor(s) == key(&first.date, opt_double_str(&first.sub_account_id))
                    })
            })
    }
}

pub(super) fn valid_breakdown(view: &models::AttributionBreakdownView, daily: bool) -> bool {
    let mut observed = false;
    let valid = [
        (&view.signal_hypothetical, "signal_hypothetical"),
        (&view.backtest, "backtest"),
        (&view.simulation, "simulation"),
        (&view.paper, "paper"),
        (&view.live, "live"),
    ]
    .into_iter()
    .all(|(b, name)| {
        observed |= b.event_count > 0;
        validate_attribution_bucket(b, name, name == "signal_hypothetical")
            && (!daily
                || (opt_double_str(&b.unrealized_pnl).is_none()
                    && b.filled_event_count <= b.event_count
                    && (b.event_count != 0
                        || (opt_double_str(&b.known_fees).is_none()
                            && opt_double_str(&b.net_realized_pnl).is_none()
                            && b.total_filled_shares_abs == 0))))
    });
    valid && (!daily || observed)
}
