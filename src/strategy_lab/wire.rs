//! Narrow wire types for both sides of the gateway. Never reflect arbitrary
//! JSON, native exception text or private account/execution configuration.
use super::{
    curve::LabPoint,
    identity::{LabObjectRef, canonical_sha},
};
use crate::research::evidence::{Exact, display_text};
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use url::Url;
use utoipa::ToSchema;

pub(super) fn id(s: &str) -> bool {
    (1..=64).contains(&s.len())
        && s.as_bytes()[0].is_ascii_alphanumeric()
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_-".contains(&b))
}

pub(super) fn version(s: &str) -> bool {
    (1..=40).contains(&s.len())
        && s.as_bytes()[0].is_ascii_alphanumeric()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

pub(super) fn sha(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

// Check decimal syntax without a floating point round trip.
pub(super) fn decimal(s: &str) -> bool {
    let unsigned = s.strip_prefix('-').unwrap_or(s);
    let (whole, fraction) = unsigned.split_once('.').unwrap_or((unsigned, "0"));
    !whole.is_empty()
        && !fraction.is_empty()
        && (whole == "0" || !whole.starts_with('0'))
        && s.len() <= 320
        && whole
            .bytes()
            .chain(fraction.bytes())
            .all(|b| b.is_ascii_digit())
}

pub(super) fn exact(s: &str) -> Option<Exact<'_>> {
    if s.len() > 320 {
        return None;
    }
    Exact::parse(s, 320, 320)
}

// Finance accepts up to 18 integer and 16 fractional digits. Even the
// longest accepted input fits an i128 scaled by 10^16, without rounding.
const SCALE: i128 = 10_000_000_000_000_000;
fn scaled(s: &str) -> Option<i128> {
    if !decimal(s) {
        return None;
    }
    let unsigned = s.strip_prefix('-').unwrap_or(s);
    let (whole, fraction) = unsigned.split_once('.').unwrap_or((unsigned, "0"));
    if whole.len() > 18 || fraction.len() > 16 {
        return None;
    }
    let magnitude = whole.parse::<i128>().ok()? * SCALE
        + fraction.parse::<i128>().ok()? * 10_i128.pow(16 - fraction.len() as u32);
    Some(if s.starts_with('-') {
        -magnitude
    } else {
        magnitude
    })
}

fn metric(value: &Option<String>) -> bool {
    value.as_deref().is_none_or(decimal)
}

pub(super) fn text(s: &str) -> bool {
    display_text(s)
}

fn link(s: &str) -> bool {
    s.is_empty()
        || (!s.chars().any(char::is_control)
            && Url::parse(s).is_ok_and(|url| {
                url.scheme() == "https"
                    && matches!(url.host_str(), Some("docs.google.com" | "drive.google.com"))
                    && url.port().is_none()
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.path().len() > 1
            }))
}

#[derive(Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(super) enum LabMode {
    Linear,
    Sequential,
    Neural,
}

#[derive(Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(super) enum LabSizing {
    FixedAmount,
    FixedPercent,
    Kelly,
    HalfKelly,
}

#[derive(Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(super) enum LabActivation {
    Tanh,
    Relu,
}

#[derive(Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct LabNetwork {
    weights: Vec<Vec<String>>,
    bias: Vec<String>,
    output: Vec<String>,
    output_bias: String,
    activation: LabActivation,
}

#[derive(Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct LabConfig {
    mode: LabMode,
    weights: Vec<String>,
    threshold: String,
    gates: Vec<String>,
    neural: LabNetwork,
    sizing: LabSizing,
    amount: String,
    percent: String,
    stop_loss: String,
    initial_cash: String,
    cost_bps: String,
}

impl LabConfig {
    fn valid(&self, n: usize) -> bool {
        let net = &self.neural;
        (1..=32).contains(&n)
            && self.weights.len() == n
            && self.gates.len() == n
            && (1..=64).contains(&net.weights.len())
            && net.weights.len() == net.bias.len()
            && net.bias.len() == net.output.len()
            && net.weights.iter().all(|row| row.len() == n)
            && scaled(&self.amount).is_some_and(|v| v > 0)
            && scaled(&self.initial_cash).is_some_and(|v| v > 0)
            && scaled(&self.percent).is_some_and(|v| (1..=SCALE).contains(&v))
            && scaled(&self.stop_loss).is_some_and(|v| (0..SCALE).contains(&v))
            && scaled(&self.cost_bps).is_some_and(|v| (0..=1000 * SCALE).contains(&v))
            && [&self.threshold, &net.output_bias]
                .into_iter()
                .chain(&self.weights)
                .chain(&self.gates)
                .chain(&net.bias)
                .chain(&net.output)
                .chain(net.weights.iter().flatten())
                .all(|v| scaled(v).is_some())
    }
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct LabBacktest {
    /// Bind this run to the scope returned by the catalog.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(nullable = false)]
    scope: Option<String>,
    strategy_id: String,
    version: String,
    config: LabConfig,
}

impl LabBacktest {
    pub(super) fn valid(&self) -> bool {
        id(&self.strategy_id)
            && version(&self.version)
            && self.scope.as_deref().is_none_or(sha)
            && self.config.valid(self.config.weights.len())
    }
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct LabActivate {
    strategy_id: String,
    version: String,
    run_id: String,
    /// Confirm selection or withdrawal of this exact run. Does not bind an account or enable orders.
    confirm: bool,
}

impl LabActivate {
    pub(super) fn valid(&self) -> bool {
        self.confirm && id(&self.strategy_id) && version(&self.version) && sha(&self.run_id)
    }
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct LabActive {
    strategy_id: String,
    version: String,
    run_id: String,
    status: String,
}

impl LabActive {
    pub(super) fn matches(&self, req: &LabActivate, status: &str) -> bool {
        self.status == status
            && self.strategy_id == req.strategy_id
            && self.version == req.version
            && self.run_id == req.run_id
    }
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct LabMetrics {
    sharpe: Option<String>,
    annual_return: Option<String>,
    max_drawdown: Option<String>,
    p95_drawdown: Option<String>,
    pub(super) total_return: Option<String>,
    trades: u32,
}

impl LabMetrics {
    fn valid(&self) -> bool {
        [
            &self.sharpe,
            &self.annual_return,
            &self.max_drawdown,
            &self.p95_drawdown,
            &self.total_return,
        ]
        .into_iter()
        .all(metric)
    }
}

// Older installations may omit additions. An explicitly present field must
// still have its declared type, including when it carries a loss or false.
pub(super) fn present<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    de: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(de).map(Some)
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct LabQuintile {
    bucket: u8,
    pub(super) count: u32,
    mean_return: Option<String>,
}

impl LabQuintile {
    pub(super) fn valid_group(&self, i: usize) -> bool {
        usize::from(self.bucket) == i + 1
            && metric(&self.mean_return)
            && (self.count > 0 || self.mean_return.is_none())
    }
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct LabAttribution {
    id: String,
    p95_drawdown: Option<String>,
    quintiles: Vec<LabQuintile>,
    /// Training p20, p40, p60, p80 in ascending order. Ties go to the lower bucket.
    #[serde(
        default,
        deserialize_with = "cutpoints",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(nullable = false, min_items = 4, max_items = 4)]
    cutpoints: Option<[String; 4]>,
}

// Missing on older Finance builds. An explicit null is not an interval.
fn cutpoints<'de, D: serde::Deserializer<'de>>(de: D) -> Result<Option<[String; 4]>, D::Error> {
    let values = <[String; 4]>::deserialize(de)?;
    let mut last = i128::MIN;
    for value in &values {
        last = scaled(value)
            .filter(|v| *v >= last)
            .ok_or_else(|| serde::de::Error::custom("invalid training cutpoints"))?;
    }
    Ok(Some(values))
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct LabResult {
    run_id: String,
    strategy_id: String,
    version: String,
    config: LabConfig,
    pub(super) metrics: LabMetrics,
    /// Validation-only performance. Negative returns and Sharpe ratios retain their sign.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(nullable = false)]
    validation_metrics: Option<LabMetrics>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(nullable = false, minimum = 1)]
    pub(super) training_periods: Option<u32>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(nullable = false, minimum = 1)]
    pub(super) validation_periods: Option<u32>,
    /// Whole window. Nested trials may omit this redundant copy of curve.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(nullable = false, min_items = 3, max_items = 1500)]
    pub(super) equity_curve: Option<Vec<LabPoint>>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(nullable = false)]
    pub(super) validation_start: Option<NaiveDate>,
    factors: Vec<LabAttribution>,
    validation_sharpe: Option<String>,
}

impl LabResult {
    pub(super) fn matches(&self, req: &LabBacktest) -> bool {
        self.strategy_id == req.strategy_id
            && self.version == req.version
            && self.config == req.config
            && self.valid()
            && self.direct_path()
    }

    pub(super) fn recorded(
        &self,
        factors: &[super::studies::LabStudyRef],
        periods: u32,
        trades: u32,
        missing: u32,
    ) -> bool {
        self.valid()
            && self.validation_periods == Some(periods)
            && self
                .validation_metrics
                .as_ref()
                .is_some_and(|v| v.trades == trades)
            && self.factors.len() == factors.len()
            && self.factors.iter().zip(factors).all(|(factor, r)| {
                factor.id == r.id
                    && factor
                        .quintiles
                        .iter()
                        .map(|q| u64::from(q.count))
                        .sum::<u64>()
                        + u64::from(missing)
                        == u64::from(periods)
            })
    }

    fn valid(&self) -> bool {
        let split_valid = match (
            &self.validation_metrics,
            self.training_periods,
            self.validation_periods,
        ) {
            (None, None, None) => true,
            (Some(m), Some(train @ 1..), Some(validation @ 1..)) => {
                // A raw Sharpe can be reported for a flat path. Only funded
                // validation trades produce an eligible comparison score.
                m.valid()
                    && m.trades <= validation
                    && m.trades <= self.metrics.trades
                    && self.metrics.trades <= train.saturating_add(validation)
                    && if m.trades == 0 {
                        self.validation_sharpe.is_none()
                    } else {
                        self.validation_sharpe == m.sharpe
                    }
            }
            _ => false,
        };
        let mut ids = HashSet::new();
        sha(&self.run_id)
            && id(&self.strategy_id)
            && text(&self.strategy_id)
            && version(&self.version)
            && text(&self.version)
            && self.config.valid(self.factors.len())
            && self.factors.len() == self.config.weights.len()
            && self.metrics.valid()
            && metric(&self.validation_sharpe)
            && split_valid
            && self.factors.iter().all(|f| {
                id(&f.id)
                    && text(&f.id)
                    && ids.insert(&f.id)
                    && metric(&f.p95_drawdown)
                    && f.quintiles.len() == 5
                    && f.quintiles
                        .iter()
                        .enumerate()
                        .all(|(i, q)| q.valid_group(i))
            })
    }
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct LabDocument {
    id: String,
    version: String,
    title: String,
    summary: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    url: String,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct LabFactor {
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(nullable = false)]
    object_ref: Option<LabObjectRef>,
    id: String,
    version: String,
    title: String,
    summary: String,
    formula: String,
    /// True when this factor can filter a strategy but cannot set its direction.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(nullable = false)]
    gate_only: Option<bool>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct LabBest {
    run_id: String,
    config: LabConfig,
    validation_sharpe: Option<String>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct LabSelection {
    run_id: String,
    config: LabConfig,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct LabStrategy {
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(nullable = false)]
    object_ref: Option<LabObjectRef>,
    id: String,
    version: String,
    title: String,
    summary: String,
    factor_ids: Vec<String>,
    config: LabConfig,
    best: Option<LabBest>,
    active: Option<LabSelection>,
    ready: bool,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct LabLink {
    from: String,
    to: String,
    relation: String,
    #[serde(default)]
    anchor: String,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct LabDataset {
    id: String,
    version: String,
    rows: u32,
    annual_periods: u32,
    start: NaiveDate,
    end: NaiveDate,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct LabCatalog {
    /// Changes on each new registration, including same-name data.
    scope: Option<String>,
    schema: String,
    documents: Vec<LabDocument>,
    factors: Vec<LabFactor>,
    strategies: Vec<LabStrategy>,
    links: Vec<LabLink>,
    dataset: Option<LabDataset>,
    can_activate: bool,
}

impl LabCatalog {
    pub(super) fn valid(&self) -> bool {
        let mut nodes = HashSet::new();
        let mut node = |kind: &str, name: &str, v: &str, title: &str, summary: &str| {
            id(name)
                && text(name)
                && version(v)
                && text(v)
                && !title.trim().is_empty()
                && text(title)
                && text(summary)
                && nodes.insert(format!("{kind}:{name}@{v}"))
        };
        let factors: HashSet<_> = self.factors.iter().map(|f| &f.id).collect();
        self.schema == "strategy-lab.v1"
            && self.scope.as_deref().is_none_or(sha)
            && self.dataset.as_ref().is_none_or(|d| {
                id(&d.id)
                    && version(&d.version)
                    && d.rows > 0
                    && d.annual_periods > 0
                    && d.start <= d.end
            })
            && self.documents.iter().all(|d| {
                node("document", &d.id, &d.version, &d.title, &d.summary)
                    && text(&d.body)
                    && link(&d.url)
            })
            && self.factors.iter().all(|f| {
                node("factor", &f.id, &f.version, &f.title, &f.summary)
                    && text(&f.formula)
                    && f.object_ref.as_ref().is_none_or(|r| {
                        let digest = canonical_sha(serde_json::json!({
                            "id":f.id, "version":f.version, "title":f.title,
                            "summary":f.summary, "formula":f.formula,
                        }));
                        r.matches("factor_definition", &f.id, &f.version, &digest)
                    })
            })
            && self.strategies.iter().all(|s| {
                let n = s.factor_ids.len();
                let mut seen = HashSet::new();
                node("strategy", &s.id, &s.version, &s.title, &s.summary)
                    && s.factor_ids
                        .iter()
                        .all(|f| factors.contains(f) && seen.insert(f))
                    && (!s.ready || self.dataset.is_some())
                    && s.config.valid(n)
                    && s.object_ref.as_ref().is_none_or(|r| {
                        let digest = canonical_sha(serde_json::json!({
                            "id":s.id, "version":s.version, "title":s.title,
                            "summary":s.summary, "factor_ids":s.factor_ids, "config":s.config,
                        }));
                        r.matches("strategy_template", &s.id, &s.version, &digest)
                    })
                    && s.best.as_ref().is_none_or(|b| {
                        sha(&b.run_id) && b.config.valid(n) && metric(&b.validation_sharpe)
                    })
                    && s.active
                        .as_ref()
                        .is_none_or(|a| sha(&a.run_id) && a.config.valid(n))
            })
            && self.links.iter().all(|l| {
                nodes.contains(&l.from)
                    && nodes.contains(&l.to)
                    && id(&l.relation)
                    && text(&l.anchor)
            })
    }
}
