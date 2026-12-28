//! Public shape of the private study ledger. Only typed, bounded summaries
//! cross the process boundary. The gateway never opens a study or model file.
use super::{
    Action, Failure, invoke,
    wire::{LabQuintile, LabResult, decimal, id, sha, text, version},
};
use crate::{AppState, ErrorBody};
use axum::{
    Json,
    extract::{RawQuery, State},
};
use chrono::{DateTime, NaiveDate};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use utoipa::ToSchema;

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct LabStudies {
    schema: String,
    #[schema(required = true)]
    #[serde(deserialize_with = "Option::deserialize")]
    scope: Option<String>,
    #[schema(required = true)]
    #[serde(deserialize_with = "Option::deserialize")]
    next_cursor: Option<String>,
    studies: Vec<LabStudy>,
    models: Vec<LabModel>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct LabStudy {
    id: String,
    title: String,
    question: String,
    documents: Vec<LabStudyRef>,
    rounds: Vec<LabRound>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct LabStudyRef {
    pub(super) id: String,
    version: String,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum LabVerdict {
    Pending,
    Reject,
    Revise,
    Retain,
    Inconclusive,
    Aborted,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum LabVenue {
    LocalWorker,
    HostedColab,
    SimulatedColab,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct LabRound {
    number: u32,
    digest: String,
    #[schema(required = true)]
    parent: Option<String>,
    registered_at: String,
    hypothesis: String,
    method: String,
    change: String,
    expected: String,
    verdict: LabVerdict,
    feedback: LabRoundFeedback,
    failure_count: u32,
    finding: String,
    counterexample: String,
    next_step: String,
    scope: String,
    venue: LabVenue,
    data: LabSample,
    models: Vec<LabModel>,
    trials: Vec<LabTrial>,
    #[serde(default)]
    #[schema(max_items = 24)]
    exhibits: Vec<LabExhibit>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct LabSample {
    clock: LabVisibilityClock,
    domain: String,
    instrument: String,
    frequency: String,
    version: String,
    digest: String,
    start: NaiveDate,
    end: NaiveDate,
    validation_start: NaiveDate,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    first_signal: Option<NaiveDate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    first_settlement: Option<NaiveDate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    first_target: Option<NaiveDate>,
    annual_periods: u32,
    as_of: String,
    fields: Vec<String>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct LabModel {
    id: String,
    version: String,
    digest: String,
    architecture: String,
    venue: LabVenue,
    /// Huber loss on the validation sample. Passing is not execution approval.
    validation_loss: String,
    loss_limit: String,
    meets_threshold: bool,
    inputs: Vec<String>,
    outputs: Vec<LabOutput>,
    /// Research-only counterfactual roles. Never part of an active binding.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    effects: Vec<LabOutput>,
    /// Both fields are null for a research forecast with no strategy binding.
    #[schema(required = true)]
    #[serde(deserialize_with = "Option::deserialize")]
    strategy_id: Option<String>,
    #[schema(required = true)]
    #[serde(deserialize_with = "Option::deserialize")]
    strategy_version: Option<String>,
    trained_through: NaiveDate,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct LabOutput {
    name: String,
    role: LabOutputRole,
    unit: String,
    horizon: u32,
    #[schema(required = true)]
    limit: Option<String>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum LabOutputRole {
    Forecast,
    Score,
    Feature,
    RiskCap,
    RiskFilter,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct LabTrial {
    primary_factor: LabStudyRef,
    replayable: bool,
    label: String,
    result: LabResult,
    factors: Vec<LabStudyRef>,
    stops: u32,
    path_digest: String,
    curve: Vec<LabPoint>,
    funnel: LabFunnel,
    segments: Vec<LabSegment>,
    #[schema(minimum = 1, maximum = 365)]
    horizon_days: u32,
    #[schema(min_items = 5, max_items = 5)]
    horizon_groups: [LabQuintile; 5],
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct LabPoint {
    date: NaiveDate,
    total_return: String,
    drawdown: String,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct LabFunnel {
    periods: u32,
    passed_gates: u32,
    passed_score: u32,
    funded: u32,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct LabSegment {
    start: NaiveDate,
    end: NaiveDate,
    trades: u32,
    total_return: String,
}

fn utc(s: &str) -> bool {
    s.ends_with('Z') && DateTime::parse_from_rfc3339(s).is_ok()
}

fn refs(items: &[LabStudyRef]) -> bool {
    let mut seen = HashSet::new();
    items.len() <= 32
        && items
            .iter()
            .all(|r| id(&r.id) && version(&r.version) && seen.insert((&r.id, &r.version)))
}

// Decimal strings are canonical and may be longer than a fixed point i128.
// Compare the integer digit count first and trim insignificant trailing zeroes.
fn loss_key(s: &str) -> Option<(usize, &str, &str)> {
    if !decimal(s) || s.starts_with('-') {
        return None;
    }
    let (integer, fraction) = s.split_once('.').unwrap_or((s, ""));
    Some((integer.len(), integer, fraction.trim_end_matches('0')))
}

fn models(items: &[LabModel], study: bool) -> bool {
    items.len() <= 32
        && items.iter().all(|m| {
            let binding = match (&m.strategy_id, &m.strategy_version) {
                (Some(i), Some(v)) => {
                    m.effects.is_empty()
                        && id(i)
                        && version(v)
                        && m.outputs
                            .iter()
                            .all(|o| !matches!(o.role, LabOutputRole::Forecast))
                }
                (None, None) => {
                    study
                        && !m.outputs.is_empty()
                        && m.effects.len() <= m.outputs.len()
                        && m.effects.iter().all(|effect| {
                            let role = match effect.name.as_str() {
                                "volatility" => matches!(effect.role, LabOutputRole::RiskCap),
                                "drawdown" => matches!(effect.role, LabOutputRole::RiskFilter),
                                "forecast_return" => matches!(effect.role, LabOutputRole::Score),
                                _ => false,
                            };
                            role && m.effects.iter().filter(|e| e.name == effect.name).count() == 1
                                && effect.limit.as_deref().is_some_and(decimal)
                                && m.outputs.iter().any(|o| {
                                    o.name == effect.name
                                        && o.unit == effect.unit
                                        && o.horizon == effect.horizon
                                })
                        })
                        && m.outputs.iter().all(|o| {
                            matches!(o.role, LabOutputRole::Forecast)
                                && o.limit.is_none()
                                && (1..=64).contains(&o.horizon)
                        })
                }
                _ => false,
            };
            binding
                && id(&m.id)
                && version(&m.version)
                && sha(&m.digest)
                && text(&m.architecture)
                && loss_key(&m.validation_loss)
                    .zip(loss_key(&m.loss_limit))
                    .is_some_and(|(loss, limit)| (loss <= limit) == m.meets_threshold)
                && m.inputs.len() <= 32
                && m.inputs.iter().all(|s| text(s))
                && m.outputs.len() <= 8
                && m.outputs.iter().all(|out| {
                    text(&out.name) && text(&out.unit) && out.limit.as_deref().is_none_or(decimal)
                })
        })
}

impl LabTrial {
    fn valid(&self, sample: &LabSample) -> bool {
        let f = &self.funnel;
        let in_slice = |d| sample.validation_start <= d && d <= sample.end;
        text(&self.label)
            && refs(&self.factors)
            && self
                .factors
                .iter()
                .any(|f| f.id == self.primary_factor.id && f.version == self.primary_factor.version)
            && sha(&self.path_digest)
            && (1..=365).contains(&self.horizon_days)
            && self
                .horizon_groups
                .iter()
                .enumerate()
                .all(|(i, g)| g.valid_group(i))
            && self
                .horizon_groups
                .iter()
                .map(|q| u64::from(q.count))
                .sum::<u64>()
                == u64::from(f.periods.saturating_sub(self.horizon_days - 1))
            && f.periods >= f.passed_gates
            && f.passed_gates >= f.passed_score
            && f.passed_score >= f.funded
            && f.funded >= self.stops
            && self.result.recorded(&self.factors, f.periods, f.funded)
            && self.curve.len() <= 120
            && self.curve.windows(2).all(|p| p[0].date < p[1].date)
            && self
                .curve
                .iter()
                .all(|p| in_slice(p.date) && decimal(&p.total_return) && decimal(&p.drawdown))
            && self.segments.len() <= 3
            && self.segments.windows(2).all(|s| s[0].end < s[1].start)
            && self.segments.iter().all(|s| {
                in_slice(s.start) && in_slice(s.end) && s.start <= s.end && decimal(&s.total_return)
            })
            && self
                .segments
                .iter()
                .map(|s| u64::from(s.trades))
                .sum::<u64>()
                == u64::from(f.funded)
    }
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct LabRoundFeedback {
    framework: LabFeedback,
    data: LabFeedback,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct LabFeedback {
    status: LabFeedbackStatus,
    observation: String,
    impact: String,
    follow_up: String,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum LabFeedbackStatus {
    Pending,
    Clear,
    Issue,
    Blocked,
}

impl LabFeedback {
    fn valid(&self, verdict: &LabVerdict) -> bool {
        let fields = [&self.observation, &self.impact, &self.follow_up];
        if !fields.iter().all(|v| text(v)) {
            return false;
        }
        match self.status {
            LabFeedbackStatus::Pending => {
                matches!(verdict, LabVerdict::Pending) && fields.iter().all(|v| v.is_empty())
            }
            LabFeedbackStatus::Clear => !self.observation.trim().is_empty(),
            LabFeedbackStatus::Blocked if matches!(verdict, LabVerdict::Retain) => false,
            LabFeedbackStatus::Issue | LabFeedbackStatus::Blocked => {
                fields.iter().all(|v| !v.trim().is_empty())
            }
        }
    }
}

impl LabRound {
    fn valid(&self) -> bool {
        let data = &self.data;
        self.number > 0
            && self.feedback.framework.valid(&self.verdict)
            && self.feedback.data.valid(&self.verdict)
            && (!matches!(self.verdict, LabVerdict::Aborted)
                || (self.trials.is_empty()
                    && self.exhibits.is_empty()
                    && [&self.finding, &self.counterexample, &self.next_step]
                        .iter()
                        .all(|s| !s.trim().is_empty())))
            && sha(&self.digest)
            && sha(&self.scope)
            && utc(&self.registered_at)
            && self
                .parent
                .as_deref()
                .is_none_or(|v| sha(v) && v != self.digest)
            && [
                &self.hypothesis,
                &self.method,
                &self.change,
                &self.expected,
                &self.finding,
                &self.counterexample,
                &self.next_step,
                &data.domain,
                &data.instrument,
                &data.frequency,
            ]
            .into_iter()
            .all(|v| text(v))
            && sha(&data.digest)
            && version(&data.version)
            && utc(&data.as_of)
            && data.annual_periods > 0
            && data.start <= data.validation_start
            && data.validation_start <= data.end
            && match data.first_signal {
                Some(signal) => {
                    data.start <= signal
                        && signal <= data.end
                        && data.first_settlement.unwrap_or(signal) == data.validation_start
                        && [data.first_settlement, data.first_target]
                            .into_iter()
                            .flatten()
                            .all(|when| signal < when && when <= data.end)
                }
                None => data.first_settlement.is_none() && data.first_target.is_none(),
            }
            && data.fields.iter().all(|s| text(s))
            && models(&self.models, true)
            && self.exhibits.len() <= 24
            && self.exhibits.iter().all(LabExhibit::valid)
            && self.trials.len() <= 32
            && self.trials.iter().all(|t| t.valid(data))
    }
}

impl LabStudies {
    fn valid(&self) -> bool {
        let mut ids = HashSet::new();
        self.schema == "strategy-studies.v1"
            && self.scope.as_deref().is_none_or(sha)
            && self
                .next_cursor
                .as_deref()
                .is_none_or(|next| sha(next) && self.studies.iter().any(|s| !s.rounds.is_empty()))
            && models(&self.models, false)
            && self.studies.len() <= 50
            && self.studies.iter().all(|s| {
                let mut digests = HashSet::new();
                let mut numbers = HashSet::new();
                id(&s.id)
                    && ids.insert(&s.id)
                    && text(&s.title)
                    && text(&s.question)
                    && refs(&s.documents)
                    && s.rounds.len() <= 64
                    && s.rounds
                        .iter()
                        .all(|r| digests.insert(&r.digest) && numbers.insert(r.number) && r.valid())
            })
    }
}

#[utoipa::path(get,path="/api/v1/strategy-lab/studies",operation_id="strategyLabStudies",security(("adminBearer"=[]),("adminSession"=[])),
    params(("cursor" = Option<String>, Query, description="Opaque lowercase SHA-256 cursor from the preceding page of this ledger. Expired cursors return 409.")),
    description="Read versioned private research rounds, validation evidence and model summaries. Does not run an experiment or grant execution authority.",
    responses((status=200,body=LabStudies),(status=401,body=ErrorBody),(status=403,body=ErrorBody),
    (status=404,body=ErrorBody),(status=409,body=ErrorBody),(status=422,body=ErrorBody),
    (status=429,body=ErrorBody),(status=502,body=ErrorBody),(status=503,body=ErrorBody),(status=504,body=ErrorBody)))]
pub(super) async fn read(
    State(s): State<AppState>,
    RawQuery(query): RawQuery,
) -> Result<Json<LabStudies>, Failure> {
    let cursor = query
        .as_deref()
        .map(|q| {
            q.strip_prefix("cursor=")
                .filter(|value| sha(value))
                .ok_or(Failure::Invalid)
        })
        .transpose()?;
    let payload = cursor.map_or_else(
        || b"{}".to_vec(),
        |c| serde_json::json!({"cursor":c}).to_string().into_bytes(),
    );
    invoke(&s, Action::Studies, &payload, |ledger: &LabStudies| {
        ledger.valid() && (cursor.is_none() || ledger.next_cursor.as_deref() != cursor)
    })
    .await
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct LabExhibit {
    title: String,
    description: String,
    kind: LabExhibitKind,
    columns: Vec<LabColumn>,
    rows: Vec<Vec<String>>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum LabExhibitKind {
    Table,
    Line,
    Bar,
    Metrics,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct LabColumn {
    name: String,
    unit: LabUnit,
}

#[derive(Serialize, Deserialize, ToSchema, PartialEq)]
#[serde(rename_all = "snake_case")]
enum LabUnit {
    Text,
    Decimal,
    Percent,
    Count,
    Date,
    Bps,
}

impl LabExhibit {
    fn valid(&self) -> bool {
        text(&self.title)
            && text(&self.description)
            && (1..=10).contains(&self.columns.len())
            && self.columns.iter().all(|c| text(&c.name))
            && (1..=120).contains(&self.rows.len())
            && match self.kind {
                LabExhibitKind::Table => true,
                LabExhibitKind::Metrics => self.rows.len() == 1,
                LabExhibitKind::Line | LabExhibitKind::Bar => {
                    self.columns.len() > 1
                        && self.columns[1..].iter().all(|c| {
                            c.unit == self.columns[1].unit
                                && !matches!(c.unit, LabUnit::Text | LabUnit::Date)
                        })
                }
            }
            && self.rows.iter().all(|row| {
                row.len() == self.columns.len()
                    && row.iter().zip(&self.columns).all(|(v, c)| {
                        v.is_empty()
                            || match c.unit {
                                LabUnit::Text => text(v),
                                LabUnit::Count => v.bytes().all(|b| b.is_ascii_digit()),
                                LabUnit::Date => {
                                    v.len() == 10
                                        && NaiveDate::parse_from_str(v, "%Y-%m-%d")
                                            .is_ok_and(|d| d.to_string() == *v)
                                }
                                _ => decimal(v),
                            }
                    })
            })
    }
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum LabVisibilityClock {
    Public,
    Recorded,
}
