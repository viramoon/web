//! Filter and page the private observation ledger, independently of the live pool.
use super::{
    AppState, Json, NaiveDate, OptionReadError, PrintKind, Query, QueryRejection, RawValue, State,
    TakerSide, clock, decimal, grant, invalid, opt, parsed, root, valid_alert,
};
use finance_client::{
    apis::radar_alerts_api,
    models::{RadarAlert, RadarAlertPage},
};
use serde::Deserialize;
use sha2::{Digest, Sha256};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AlertQuery {
    session_date: NaiveDate,
    symbol: Option<String>,
    expiry: Option<NaiveDate>,
    kind: Option<PrintKind>,
    taker: Option<TakerSide>,
    min_premium: Option<String>,
    before: Option<String>,
}

fn key(a: &RadarAlert) -> (u32, String) {
    let id = format!(
        "{}:{}:{}:{}:{}:{}:{}",
        a.root, a.expiry, a.strike, a.right, a.exchange, a.sequence, a.condition
    );
    (a.ms, format!("{:x}", Sha256::digest(id.as_bytes())))
}

impl AlertQuery {
    fn bound(&self) -> Option<(u32, String)> {
        if self.symbol.as_deref().is_some_and(|s| !root(s))
            || self.expiry.is_some_and(|d| d < self.session_date)
            || self.min_premium.as_deref().is_some_and(|v| {
                !(1..=12).contains(&v.len()) || !v.bytes().all(|b| b.is_ascii_digit())
            })
        {
            return None;
        }
        let Some(c) = &self.before else {
            return Some((86_400_000, String::new()));
        };
        let (date, tail) = c.split_once('.')?;
        let (time, hash) = tail.split_once('.')?;
        if date != self.session_date.format("%Y%m%d").to_string()
            || hash.len() != 64
            || !hash
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            || !(1..=8).contains(&time.len())
            || !time.bytes().all(|b| b.is_ascii_digit())
        {
            return None;
        }
        let ms = time.parse().ok()?;
        clock(ms).then(|| (ms, hash.to_string()))
    }
    fn matches(&self, page: &RadarAlertPage, mut last: (u32, String)) -> bool {
        let c = &page.coverage;
        let dates = match (opt(&c.first_ms), opt(&c.last_ms)) {
            (None, None) => None,
            (Some(start), Some(end)) if start <= end && clock(*end) => Some(*start..=*end),
            _ => return false,
        };
        if page.session != self.session_date.to_string()
            || page.rows.len() > 100
            || page.access.source != "thetadata"
            || c.interruptions > c.connections
        {
            return false;
        }
        let min = self.min_premium.as_deref().and_then(decimal);
        let expiry = self.expiry.map(|d| d.to_string());
        for a in &page.rows {
            let position = key(a);
            if !valid_alert(a, &page.session)
                || self.symbol.as_ref().is_some_and(|s| s != &a.symbol)
                || expiry.as_ref().is_some_and(|d| d != &a.expiry)
                || self.kind.is_some_and(|v| v != a.kind)
                || self.taker.is_some_and(|v| v != a.taker)
                || decimal(opt(&a.cluster_premium).unwrap_or(&a.premium_estimate)) < min
                || dates.as_ref().is_some_and(|range| !range.contains(&a.ms))
                || position >= last
            {
                return false;
            }
            last = position;
        }
        opt(&page.next_cursor).is_none_or(|v| {
            page.rows.len() == 100
                && *v
                    == format!(
                        "{}.{}.{}",
                        self.session_date.format("%Y%m%d"),
                        last.0,
                        last.1
                    )
        })
    }
}

pub(crate) async fn read(
    State(state): State<AppState>,
    query: Result<Query<AlertQuery>, QueryRejection>,
) -> Result<Json<RadarAlertPage>, OptionReadError> {
    let q = parsed(query)?;
    let bound = q.bound().ok_or(OptionReadError::InvalidQuery)?;
    let symbol = q.symbol.as_deref();
    let min = q.min_premium.as_deref();
    let cursor = q.before.as_deref();
    let raw: Box<RawValue> = state
        .finance
        .radar()
        .read_optional_market(|cfg| async move {
            radar_alerts_api::radar_alerts(
                &cfg,
                q.session_date.to_string(),
                symbol,
                q.expiry.map(|d| d.to_string()),
                q.kind,
                q.taker,
                min,
                cursor,
            )
            .await
        })
        .await?;
    let result: RadarAlertPage = serde_json::from_str(raw.get()).map_err(|_| invalid())?;
    grant(&result.access)?;
    if !q.matches(&result, bound) {
        return Err(invalid());
    }
    Ok(Json(result))
}
