//! The public board is an independent, closed projection. No account DTO,
//! research card, upstream payload, quote or raw trading event is forwarded.
use crate::{AppState, accounts, market_calendar};
use axum::{
    Json, Router,
    extract::{RawQuery, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use chrono::{DateTime, Days, NaiveDate, Utc};
use finance_client::{
    apis::accounts_api,
    models::{AccountActivityPage, AccountEvent, AccountSummary},
};

use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

pub(crate) const BOARD: &str = "/public/board";
pub(crate) const SETTINGS: &str = "/manage/publication";
const RECENT_GROUPS: u32 = 100;
const CONCURRENT_READS: usize = 3;

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route(BOARD, get(board))
        .route(SETTINGS, get(settings).put(update))
}

#[derive(Serialize, Deserialize, PartialEq, Eq, Default, Clone)]
#[serde(deny_unknown_fields)]
struct Publication {
    accounts: BTreeMap<String, BTreeSet<String>>,
    kol: Vec<String>,
}

impl Publication {
    fn etag(&self) -> String {
        let bytes = serde_json::to_vec(self).expect("publication has only string keys and values");
        format!("\"{:x}\"", Sha256::digest(bytes))
    }

    fn valid(&self) -> bool {
        self.accounts.len() <= 24
            && self.accounts.iter().all(|(key, strategies)| {
                accounts::alias(key)
                    && strategies.len() <= 32
                    && strategies.iter().all(|s| accounts::name(s) && s != "mixed")
            })
            && self.kol.len() <= 16
            && self.kol.iter().all(|line| {
                !line.trim().is_empty()
                    && line.chars().count() <= 240
                    && !line.chars().any(char::is_control)
                    && !line.contains("://")
                    && !line.contains(['<', '>'])
            })
    }
}

fn private_file(dir: &Path) -> Option<PathBuf> {
    let meta = dir.symlink_metadata().ok()?;
    if !meta.is_dir()
        || meta.mode() & 0o077 != 0
        || meta.uid() != rustix::process::geteuid().as_raw()
        || std::fs::canonicalize(dir).ok()? != dir
    {
        return None;
    }
    Some(dir.join("guest-publication.json"))
}

fn load(dir: &Path) -> Option<Publication> {
    let path = private_file(dir)?;
    if !path.try_exists().ok()? {
        return Some(Publication::default());
    }
    let (bytes, meta) = crate::ops::read_snapshot_bytes(&path, 131072)?;
    if meta.uid() != rustix::process::geteuid().as_raw()
        || meta.mode() & 0o077 != 0
        || meta.nlink() != 1
    {
        return None;
    }
    serde_json::from_slice::<Publication>(&bytes)
        .ok()
        .filter(Publication::valid)
}

fn save(dir: &Path, publi: &Publication) -> Option<()> {
    let path = private_file(dir)?;
    if !publi.valid() {
        return None;
    }
    let content = serde_json::to_vec(publi).ok()?;
    if content.len() > 131072 {
        return None;
    }
    let mut file = NamedTempFile::new_in(dir).ok()?;
    file.write_all(&content).ok()?;
    file.as_file().sync_all().ok()?;
    file.persist(path).ok()?;
    std::fs::File::open(dir).ok()?.sync_all().ok()
}

fn unavailable() -> Response {
    StatusCode::SERVICE_UNAVAILABLE.into_response()
}

type Choices = BTreeMap<String, BTreeSet<String>>;

// Already selected strategies may temporarily leave the recent activity page.
// Revalidate additions only, so a missing series cannot block an unrelated edit.
fn additions(previous: &Publication, request: &Publication) -> Choices {
    let mut result = Choices::new();
    for (id, names) in &request.accounts {
        if let Some(old) = previous.accounts.get(id) {
            if !names.is_subset(old) {
                result.insert(id.clone(), names.difference(old).cloned().collect());
            }
        } else {
            result.insert(id.clone(), names.clone());
        }
    }
    result
}

fn eligible_names(a: &AccountSummary, requested: Option<&BTreeSet<String>>) -> BTreeSet<String> {
    a.statistics
        .iter()
        .filter(|v| {
            v.dimension == "strategy"
                && !matches!(v.name.as_str(), "mixed" | "unknown" | "unassigned")
                && accounts::name(&v.name)
                && v.currency == a.currency
                && requested.is_none_or(|names| names.contains(&v.name))
        })
        .map(|v| v.name.clone())
        .collect()
}

async fn candidates(s: &AppState, accounts: &[AccountSummary], added: Option<&Choices>) -> Choices {
    let mut choices = Choices::new();
    for batch in accounts.chunks(CONCURRENT_READS) {
        let work = batch
            .iter()
            .filter(|a| {
                a.state != "error"
                    && matches!(a.mode.as_str(), "live" | "paper")
                    && added.is_none_or(|values| values.contains_key(&a.id))
            })
            .map(|a| async move {
                let selected = eligible_names(a, added.and_then(|values| values.get(&a.id)));
                let names = if !selected.is_empty()
                    && card(a).is_some()
                    && let Some(page) = recent_groups(s, &a.id).await
                {
                    completed_groups(a, &selected, page).into_keys().collect()
                } else {
                    BTreeSet::new()
                };
                (a.id.clone(), names)
            });
        choices.extend(futures_util::future::join_all(work).await);
    }
    choices
}

async fn settings(State(s): State<AppState>, RawQuery(query): RawQuery) -> Response {
    if query.is_some() {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let Some(current) = s.config.ops.guest_board_dir.as_deref().and_then(load) else {
        return unavailable();
    };
    let choices = match accounts::read(&s, None).await {
        Ok(r) => candidates(&s, &r.accounts, None).await,
        Err(_) => Choices::new(),
    };
    (
        [(header::ETAG, current.etag())],
        Json(json!({"current":current,"choices":choices})),
    )
        .into_response()
}

async fn update(
    State(s): State<AppState>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
    body: Result<Json<Publication>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let Ok(Json(request)) = body else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if query.is_some() || !request.valid() {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let Some(dir) = s.config.ops.guest_board_dir.as_deref() else {
        return unavailable();
    };
    // Removing an existing publication must work even when Finance is down.
    let Some(previous) = load(dir) else {
        return unavailable();
    };
    let mut tags = headers.get_all(header::IF_MATCH).iter();
    if let Some(tag) = tags.next()
        && (tags.next().is_some() || tag.as_bytes() != previous.etag().as_bytes())
    {
        return StatusCode::CONFLICT.into_response();
    }
    let added = additions(&previous, &request);
    if !added.is_empty() {
        let Ok(source) = accounts::read(&s, None).await else {
            return unavailable();
        };
        let choices = candidates(&s, &source.accounts, Some(&added)).await;
        if added
            .iter()
            .any(|(id, v)| choices.get(id).is_none_or(|p| !v.is_subset(p)))
        {
            return StatusCode::CONFLICT.into_response();
        }
    }
    match commit_publication(dir, &previous, &request) {
        StatusCode::NO_CONTENT => {
            (StatusCode::NO_CONTENT, [(header::ETAG, request.etag())]).into_response()
        }
        status => status.into_response(),
    }
}

// A slow validation must not undo a concurrent opt-out. No network I/O occurs
// while comparing the current publication and replacing it atomically.
fn commit_publication(dir: &Path, previous: &Publication, request: &Publication) -> StatusCode {
    static WRITER: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let Ok(_writer) = WRITER.lock() else {
        return StatusCode::SERVICE_UNAVAILABLE;
    };
    if load(dir).as_ref() != Some(previous) {
        return StatusCode::CONFLICT;
    }
    if save(dir, request).is_none() {
        return StatusCode::SERVICE_UNAVAILABLE;
    }
    StatusCode::NO_CONTENT
}

#[derive(Serialize)]
struct Day {
    day: NaiveDate,
    pnl: Option<String>,
    percent: Option<String>,
}
#[derive(Serialize)]
struct Card {
    currency: String,
    valued_at: DateTime<Utc>,
    equity: String,
    days: Vec<Day>,
}
#[derive(Serialize)]
struct Closed {
    opened: NaiveDate,
    closed: NaiveDate,
    percent: String,
}
#[derive(Serialize)]
struct Board {
    accounts: Vec<Card>,
    strategies: Vec<Vec<Closed>>,
    kol: Vec<String>,
    events: Vec<(DateTime<Utc>, String)>,
}

fn card(a: &AccountSummary) -> Option<Card> {
    if !matches!(a.mode.as_str(), "live" | "paper") || a.state == "error" {
        return None;
    }
    let valued_at = DateTime::from_timestamp_millis(a.as_of_ms.flatten()?)?;
    let equity = a.equity.clone().flatten()?;
    let mut history = BTreeMap::new();
    for record in &a.history {
        if record.at_ms > valued_at.timestamp_millis() {
            continue;
        }
        let day = DateTime::from_timestamp_millis(record.at_ms)?.date_naive();
        if day.to_string() != record.day {
            return None;
        }
        history.insert(day, record);
    }
    let days = (0..90)
        .rev()
        .filter_map(|distance| {
            let day = valued_at
                .date_naive()
                .checked_sub_days(Days::new(distance))?;
            let sample = history
                .get(&day)
                .filter(|r| !r.gap && r.external.as_ref().is_some_and(Option::is_some));
            // Finance already subtracts deposits and withdrawals before computing P&L.
            let pnl = sample.and_then(|r| r.pnl.clone().flatten());
            let percent = pnl
                .as_ref()
                .and_then(|_| sample?.return_pct.clone().flatten());
            Some(Day {
                day,
                pnl: if distance < 7 { pnl } else { None },
                percent,
            })
        })
        .collect();
    Some(Card {
        currency: a.currency.clone(),
        valued_at,
        equity,
        days,
    })
}

fn closed(group: &AccountEvent, as_of: i64, currency: &str) -> Option<Closed> {
    // Finance only marks a complete, conflict-free group as matched after
    // every leg is flat. A matched FIFO trade alone can still be a partial close.
    if group.kind != "group"
        || group.currency != currency
        || group.at_ms > as_of
        || group.check.as_ref()?.as_deref()? != "matched"
        || group.group_id.as_ref()?.as_ref()?.is_empty()
    {
        return None;
    }
    let start = group.opened_ms.flatten()?;
    if start > group.at_ms || start < 0 {
        return None;
    }
    let percent = group.return_pct.clone().flatten()?;
    // Match Finance MoneyText, including exact returns with 32 decimal places.
    if !accounts::decimal(&percent) {
        return None;
    }
    Some(Closed {
        opened: DateTime::from_timestamp_millis(start)?.date_naive(),
        closed: DateTime::from_timestamp_millis(group.at_ms)?.date_naive(),
        percent,
    })
}

async fn completed(
    s: &AppState,
    a: &AccountSummary,
    selected: &BTreeSet<String>,
) -> Vec<Vec<Closed>> {
    if selected.is_empty() {
        return Vec::new();
    }
    let names = eligible_names(a, Some(selected));
    if !names.is_empty()
        && let Some(page) = recent_groups(s, &a.id).await
    {
        return completed_page(a, &names, page);
    }
    Vec::new()
}

async fn recent_groups(s: &AppState, id: &str) -> Option<AccountActivityPage> {
    s.finance
        .read_accounts(|cfg| async move {
            accounts_api::account_activity(
                &cfg,
                id,
                "group",
                None,
                None,
                None,
                None,
                None,
                Some(RECENT_GROUPS),
                None,
            )
            .await
        })
        .await
        .ok()
}

fn completed_page(
    a: &AccountSummary,
    selected: &BTreeSet<String>,
    page: AccountActivityPage,
) -> Vec<Vec<Closed>> {
    // Only the anonymous series cross the guest boundary.
    completed_groups(a, selected, page)
        .into_values()
        .map(|mut series| {
            series.sort_by_key(|p| p.closed);
            series
        })
        .collect()
}

fn completed_groups(
    a: &AccountSummary,
    selected: &BTreeSet<String>,
    page: AccountActivityPage,
) -> BTreeMap<String, Vec<Closed>> {
    // Aliases survive a ledger swap. Only join events from the overview's view.
    if page.account != a.id
        || page.view_id != a.view_id
        || a.view_id.is_empty()
        || page.state != "ready"
        || page.items.len() > RECENT_GROUPS as usize
    {
        return BTreeMap::new();
    }
    let mut results = BTreeMap::<String, Vec<Closed>>::new();
    for group in page.items {
        if let Some(strategy) = group.strategy.as_ref().and_then(Option::as_ref)
            && selected.contains(strategy)
            && strategy != "mixed"
            && let Some(point) = closed(&group, a.as_of_ms.flatten().unwrap_or(0), &a.currency)
        {
            results.entry(strategy.clone()).or_default().push(point)
        }
    }
    results
}

async fn board(State(s): State<AppState>, RawQuery(query): RawQuery) -> Response {
    if query.is_some() {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let Some(dir) = s.config.ops.guest_board_dir.as_deref() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Some(policy) = load(dir) else {
        return unavailable();
    };
    let mut result = Board {
        accounts: vec![],
        strategies: vec![],
        kol: policy.kol.clone(),
        events: market_calendar::public_events(Utc::now()),
    };
    if !policy.accounts.is_empty()
        && let Ok(source) = accounts::read(&s, None).await
    {
        let mut pending = Vec::new();
        for a in &source.accounts {
            if let Some(strategies) = policy.accounts.get(&a.id)
                && let Some(card) = card(a)
            {
                result.accounts.push(card);
                pending.push(completed(&s, a, strategies));
                if pending.len() == CONCURRENT_READS {
                    result.strategies.extend(
                        futures_util::future::join_all(pending.drain(..))
                            .await
                            .into_iter()
                            .flatten(),
                    );
                }
            }
        }
        result.strategies.extend(
            futures_util::future::join_all(pending)
                .await
                .into_iter()
                .flatten(),
        );
    }
    // An opt-out during downstream reads invalidates this whole response.
    if load(dir).as_ref() != Some(&policy) {
        return StatusCode::CONFLICT.into_response();
    }
    Json(result).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use finance_client::models::{AccountDay, AccountStats};
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn guest_disclosure_is_opt_in_and_removable() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(load(dir.path()).unwrap().accounts.is_empty());
        let mut policy = Publication::default();
        policy.accounts.insert("approved".into(), BTreeSet::new());
        save(dir.path(), &policy).unwrap();
        assert_eq!(load(dir.path()).unwrap().accounts.len(), 1);
        assert_eq!(
            commit_publication(dir.path(), &policy, &Publication::default()),
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            commit_publication(dir.path(), &policy, &policy),
            StatusCode::CONFLICT
        );
        assert!(load(dir.path()).unwrap().accounts.is_empty());
        policy.kol.push("https://private.invalid".into());
        assert!(save(dir.path(), &policy).is_none());
    }

    #[test]
    fn guest_daily_equity_is_not_cash_and_disclosures_never_mix_accounts() {
        let mut a = AccountSummary {
            mode: "live".into(),
            state: "ready".into(),
            currency: "USD".into(),
            id: "private-account".into(),
            equity: Some(Some("1125.00".into())),
            cash: Some(Some("750".into())),
            as_of_ms: Some(Some(172800000)),
            ..Default::default()
        };
        let mut day = AccountDay::new(172800000, "1970-01-03".into(), false);
        day.pnl = Some(Some("0".into()));
        day.return_pct = Some(Some("0".into()));
        day.external = Some(Some("125.00".into()));
        a.history.push(day);
        let data = serde_json::to_value(card(&a).unwrap()).unwrap();
        assert_eq!(data["equity"], "1125.00");
        assert_eq!(data["days"][89]["percent"], "0");
        assert_eq!(data["days"][89]["pnl"], "0");
        assert!(data["days"][88]["percent"].is_null());
        for key in [
            "external",
            "private-account",
            "positions",
            "cash",
            "strategy",
            "source",
            "account_id",
        ] {
            assert!(!data.to_string().contains(key));
        }
        a.currency = "EUR".into();
        a.history[0].gap = true;
        let next = card(&a).unwrap();
        assert_eq!(next.currency, "EUR");
        assert!(next.days[89].pnl.is_none());
        a.mode = "backtest".into();
        assert!(card(&a).is_none());
    }

    #[test]
    fn validate_only_new_publications_even_when_a_selected_series_is_temporarily_absent() {
        let mut old = Publication::default();
        old.accounts
            .insert("paper".into(), BTreeSet::from(["waiting".to_string()]));
        old.accounts.insert("drop".into(), BTreeSet::new());
        let mut next = old.clone();
        next.accounts.remove("drop");
        assert!(additions(&old, &next).is_empty());
        next.accounts.get_mut("paper").unwrap().insert("new".into());
        next.accounts.insert("card".into(), BTreeSet::new());
        assert_eq!(
            additions(&old, &next),
            BTreeMap::from([
                ("paper".to_string(), BTreeSet::from(["new".to_string()])),
                ("card".to_string(), BTreeSet::new()),
            ])
        );
    }

    #[test]
    fn public_strategy_choices_require_the_same_closed_groups_as_the_guest_series() {
        let account = AccountSummary {
            id: "paper".into(),
            view_id: "a".repeat(32),
            currency: "USD".into(),
            as_of_ms: Some(Some(172800000)),
            statistics: [
                "baseline",
                "second",
                "partial",
                "outside",
                "mixed",
                "other_currency",
            ]
            .into_iter()
            .map(|name| AccountStats {
                dimension: "strategy".into(),
                currency: if name == "other_currency" {
                    "EUR"
                } else {
                    "USD"
                }
                .into(),
                name: name.into(),
                ..Default::default()
            })
            .collect(),
            ..Default::default()
        };
        let names = eligible_names(&account, None);
        let events: Vec<_> = [
            "baseline",
            "second",
            "partial",
            "no_stats",
            "mixed",
            "other_currency",
        ]
        .into_iter()
        .map(|name| AccountEvent {
            kind: "group".into(),
            strategy: Some(Some(name.into())),
            group_id: Some(Some("private".into())),
            at_ms: 172800000,
            currency: "USD".into(),
            check: Some(Some(
                if name == "partial" {
                    "incomplete"
                } else {
                    "matched"
                }
                .into(),
            )),
            opened_ms: Some(Some(86400000)),
            return_pct: Some(Some(if name == "baseline" { "1.25" } else { "5" }.into())),
            ..Default::default()
        })
        .collect();
        let mut page = AccountActivityPage::new(
            account.id.clone(),
            172800000,
            events,
            "ready".into(),
            account.view_id.clone(),
        );
        let choices = completed_groups(&account, &names, page.clone());
        assert_eq!(
            choices.into_keys().collect::<Vec<_>>(),
            ["baseline", "second"]
        );
        let selected = BTreeSet::from([
            "baseline".to_string(),
            "partial".to_string(),
            "no_stats".to_string(),
        ]);
        let allowed = eligible_names(&account, Some(&selected));
        assert_eq!(
            serde_json::to_value(completed_page(&account, &allowed, page.clone())).unwrap(),
            json!([[{"opened":"1970-01-02","closed":"1970-01-03","percent":"1.25"}]])
        );
        page.view_id = "b".repeat(32);
        assert!(completed_groups(&account, &names, page.clone()).is_empty());
        page.view_id = account.view_id.clone();
        page.items = vec![page.items[0].clone(); 101];
        assert!(completed_groups(&account, &names, page).is_empty());
    }

    #[test]
    fn guest_trade_requires_complete_group_and_never_reveals_price_or_symbol() {
        let mut g = AccountEvent::new(
            "group".into(),
            172800000,
            "USD".into(),
            "private-event".into(),
            "group".into(),
        );
        g.group_id = Some(Some("private-group".into()));
        g.symbol = Some(Some("private-symbol".into()));
        g.opened_ms = Some(Some(86400000));
        g.return_pct = Some(Some("1.25".into()));
        for state in ["open", "incomplete", "group_conflict"] {
            g.check = Some(Some(state.into()));
            assert!(closed(&g, 172800000, "USD").is_none());
        }
        g.check = Some(Some("matched".into()));
        assert!(closed(&g, 172800000, "EUR").is_none());
        assert!(closed(&g, 172799999, "USD").is_none());
        assert_eq!(
            serde_json::to_value(closed(&g, 172800000, "USD")).unwrap(),
            json!({"opened":"1970-01-02","closed":"1970-01-03","percent":"1.25"})
        );
        g.strategy = Some(Some("baseline".into()));
        let selected = BTreeSet::from(["baseline".to_string()]);
        let mut account = AccountSummary {
            id: "paper_main".into(),
            view_id: "a".repeat(32),
            currency: "USD".into(),
            as_of_ms: Some(Some(172800000)),
            ..Default::default()
        };
        let mut page = AccountActivityPage::new(
            account.id.clone(),
            172800000,
            vec![g.clone()],
            "ready".into(),
            account.view_id.clone(),
        );
        assert_eq!(completed_page(&account, &selected, page.clone()).len(), 1);
        page.view_id = "b".repeat(32);
        let stale = completed_page(&account, &selected, page.clone());
        assert!(stale.is_empty());
        account.id = "paper_other".into();
        page.account = account.id.clone();
        account.view_id = page.view_id.clone();
        let valid = completed_page(&account, &selected, page);
        assert_eq!(valid.len(), 1);
        assert_eq!(valid[0][0].percent, "1.25");

        let exact = "0.12345678901234567890123456789012";
        g.return_pct = Some(Some(exact.into()));
        assert_eq!(closed(&g, 172800000, "USD").unwrap().percent, exact);
        g.return_pct = Some(Some("1_0".into()));
        assert!(closed(&g, 172800000, "USD").is_none());
        g.return_pct = Some(Some("1.25".into()));
        g.kind = "trade".into();
        assert!(closed(&g, 172800000, "USD").is_none());
    }
}
