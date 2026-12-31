//! Public shape of the private study ledger. Only typed, bounded summaries
//! cross the process boundary. The gateway never opens a study or model file.
use super::{
    Action, Failure,
    curve::{self, LabPoint, stamp},
    identity::{LabObjectRef, canonical_sha},
    invoke,
    wire::{LabQuintile, LabResult, decimal, id, present, sha, text, version},
};
use crate::{AppState, ErrorBody};
use axum::{
    Json,
    extract::{RawQuery, State},
};
use chrono::{DateTime, NaiveDate, NaiveDateTime};
mod model;
use model::{LabModel, models};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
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
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(nullable = false)]
    object_ref: Option<LabObjectRef>,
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
    /// When the current licence hides the benchmark, SHA-256 of the
    /// entire displayed object with original identifiers but without this key.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(nullable = false)]
    projection_digest: Option<String>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(nullable = false, max_items = 128)]
    plan_digests: Option<Vec<String>>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(nullable = false, max_items = 128)]
    transfer_requests: Option<Vec<String>>,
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
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(nullable = false)]
    start_at: Option<String>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(nullable = false)]
    validation_start_at: Option<String>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(nullable = false)]
    end_at: Option<String>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(nullable = false)]
    observations_only: Option<bool>,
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
struct LabTrial {
    /// Holding period in bars, independent of the prediction horizon.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(nullable = false, minimum = 1, maximum = 100000)]
    holding_bars: Option<u32>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(nullable = false, maximum = 500000)]
    missing_signals: Option<u32>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(nullable = false, maximum = 500000)]
    missing_labels: Option<u32>,
    /// Full SHA-256 of the separate, reviewed curve when the preview is shorter.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(nullable = false)]
    curve_digest: Option<String>,
    primary_factor: LabStudyRef,
    replayable: bool,
    label: String,
    result: LabResult,
    factors: Vec<LabStudyRef>,
    stops: u32,
    path_digest: String,
    #[schema(max_items = 1500)]
    curve: Vec<LabPoint>,
    funnel: LabFunnel,
    segments: Vec<LabSegment>,
    /// Prediction horizon in bars, including for minute trials.
    #[schema(minimum = 1, maximum = 100000)]
    horizon_days: u32,
    #[schema(min_items = 5, max_items = 5)]
    horizon_groups: [LabQuintile; 5],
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
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(nullable = false)]
    start_at: Option<String>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(nullable = false)]
    end_at: Option<String>,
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
        && items.iter().all(|r| {
            id(&r.id)
                && text(&r.id)
                && version(&r.version)
                && text(&r.version)
                && seen.insert((&r.id, &r.version))
        })
}

fn linked_digests(digests: Option<&[String]>) -> bool {
    let mut seen = HashSet::new();
    digests.is_none_or(|ds| ds.len() <= 128 && ds.iter().all(|d| sha(d) && seen.insert(d)))
}

struct Window {
    minute: bool,
    start: NaiveDateTime,
    boundary: NaiveDateTime,
    end: NaiveDateTime,
}

impl LabSample {
    fn window(&self, aborted: bool) -> Option<Window> {
        // Aborted minute experiments can predate the first usable bar.
        let minute = self.frequency == "1m" && (!aborted || self.start_at.is_some());
        let start = stamp(self.start, self.start_at.as_deref(), minute)?;
        let boundary = stamp(
            self.validation_start,
            self.validation_start_at.as_deref(),
            minute,
        )?;
        let end = stamp(self.end, self.end_at.as_deref(), minute)?;
        let annual_limit = if self.frequency == "1m" {
            1_000_000
        } else {
            366
        };
        if !(start..=end).contains(&boundary)
            || !(1..=annual_limit).contains(&self.annual_periods)
            || (minute && self.first_signal.is_some())
            || self
                .domain
                .split(['/', '-', '_', '.'])
                .any(|v| v.eq_ignore_ascii_case("holdout"))
        {
            return None;
        }
        Some(Window {
            minute,
            start,
            boundary,
            end,
        })
    }
}

impl LabTrial {
    fn path_valid(&self, data: &LabSample, w: &Window) -> bool {
        if self.result.validation_start.is_none() {
            return !w.minute
                && self.result.equity_curve.is_none()
                && self.curve_digest.is_none()
                && curve::legacy(&self.curve, data.validation_start, data.end);
        }
        self.curve_digest.as_deref().is_none_or(sha)
            && self
                .result
                .equity_curve
                .as_ref()
                .is_none_or(|v| v == &self.curve)
            && self.curve.first().and_then(|p| p.time(w.minute)) == Some(w.start)
            && self.curve.last().and_then(|p| p.time(w.minute)) == Some(w.end)
            && self.result.path(
                &self.curve,
                w.boundary,
                w.minute,
                data.first_signal,
                self.curve_digest.is_some(),
            )
    }

    fn segments_valid(&self, w: &Window) -> bool {
        let full = self.result.validation_start.is_some();
        let mut prior = None;
        let mut trades = 0u64;
        if self.segments.len() > 3 {
            return false;
        }
        for s in &self.segments {
            let (Some(from), Some(to)) = (
                stamp(s.start, s.start_at.as_deref(), w.minute),
                stamp(s.end, s.end_at.as_deref(), w.minute),
            ) else {
                return false;
            };
            if !(w.boundary..=w.end).contains(&from)
                || !(from..=w.end).contains(&to)
                || !decimal(&s.total_return)
                || prior.is_some_and(|p| p >= from)
                || (full && prior.is_none() && from != w.boundary)
            {
                return false;
            }
            trades += u64::from(s.trades);
            prior = Some(to);
        }
        (!full || prior == Some(w.end)) && trades == u64::from(self.funnel.funded)
    }

    fn valid(&self, sample: &LabSample, window: &Window) -> bool {
        let f = &self.funnel;
        let missing = self.missing_signals.unwrap_or(0);
        let missing_labels = self.missing_labels.unwrap_or(0);
        let holding = self.holding_bars.unwrap_or(1);
        text(&self.label)
            && !self.label.trim().is_empty()
            && self.label.chars().count() <= 192
            && refs(&self.factors)
            && self
                .factors
                .iter()
                .any(|f| f.id == self.primary_factor.id && f.version == self.primary_factor.version)
            && sha(&self.path_digest)
            && (1..=100_000).contains(&self.horizon_days)
            && (1..=100_000).contains(&holding)
            && (!self.replayable || (holding == 1 && missing == 0 && !window.minute))
            && missing_labels <= missing
            && missing <= f.periods
            && f.periods <= 500_000
            && self.result.training_periods.is_some_and(|p| p <= 500_000)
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
                + u64::from(missing_labels)
                == u64::from(f.periods.saturating_sub(self.horizon_days - 1))
            && f.periods - missing >= f.passed_gates
            && f.passed_gates >= f.passed_score
            && f.passed_score >= f.funded
            && f.funded >= self.stops
            && self
                .result
                .recorded(&self.factors, f.periods, f.funded, missing)
            && self.path_valid(sample, window)
            && self.segments_valid(window)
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
        let Some(window) = data.window(matches!(self.verdict, LabVerdict::Aborted)) else {
            return false;
        };
        (1..=999_999).contains(&self.number)
            && (self.number == 1) == self.parent.is_none()
            && linked_digests(self.plan_digests.as_deref())
            && linked_digests(self.transfer_requests.as_deref())
            && data
                .observations_only
                .is_none_or(|only| only && self.trials.is_empty() && self.models.is_empty())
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
            && text(&data.version)
            && utc(&data.as_of)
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
            && self.trials.iter().all(|t| t.valid(data, &window))
            && self.extended_digest_valid()
    }

    fn extended_digest_valid(&self) -> bool {
        if let Some(key) = &self.projection_digest {
            // The SDK first verifies the complete archived record and keeps
            // its identity. Check the separate displayed record and ensure a
            // derived-only grant cannot expose a buy-and-hold price path.
            let mut shown = serde_json::json!(self);
            shown
                .as_object_mut()
                .expect("round object")
                .remove("projection_digest");
            if !sha(key)
                || key == &self.digest
                || canonical_sha(shown.clone()) != *key
                || !self
                    .trials
                    .iter()
                    .any(|t| t.result.validation_start.is_some())
                || !self.trials.iter().all(|t| {
                    t.curve
                        .iter()
                        .chain(t.result.equity_curve.iter().flatten())
                        .all(LabPoint::no_benchmark)
                })
            {
                return false;
            }
            shown
                .as_object_mut()
                .expect("round object")
                .remove("digest");
            return canonical_sha(shown) != self.digest;
        }
        // Old summaries predate the complete evidence shape. For a new
        // cross-reference, check that the digest commits to its target(s).
        if self.plan_digests.is_none()
            && self.transfer_requests.is_none()
            && self.trials.iter().all(|t| t.curve_digest.is_none())
        {
            return true;
        }
        let mut record = serde_json::json!(self);
        record
            .as_object_mut()
            .expect("round object")
            .remove("digest");
        canonical_sha(record) == self.digest
    }
}

impl LabStudy {
    fn valid_rounds(&self) -> bool {
        let mut by_number = HashMap::new();
        let mut by_digest = HashMap::new();
        for round in &self.rounds {
            if !round.valid()
                || by_number.insert(round.number, &round.digest).is_some()
                || by_digest.insert(&round.digest, round.number).is_some()
            {
                return false;
            }
        }
        // A page may arrive newest-first or omit the preceding round. Check
        // both directions when either the claimed digest or number is visible.
        self.rounds.iter().all(|round| {
            round.parent.as_ref().is_none_or(|parent| {
                let previous = round.number - 1;
                by_number
                    .get(&previous)
                    .is_none_or(|digest| *digest == parent)
                    && by_digest.get(parent).is_none_or(|n| *n == previous)
            })
        })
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
                id(&s.id)
                && text(&s.id)
                && ids.insert(&s.id)
                && s.object_ref.as_ref().is_none_or(|r| {
                    let digest = canonical_sha(serde_json::json!({
                        "id":s.id, "title":s.title, "question":s.question, "documents":s.documents,
                    }));
                    r.matches("study_run", &s.id, "1", &digest)
                })
                && text(&s.title)
                && text(&s.question)
                && refs(&s.documents)
                && s.rounds.len() <= 64
                && s.valid_rounds()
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
        let mut columns = HashSet::new();
        text(&self.title)
            && self.title.chars().count() <= 256
            && text(&self.description)
            && self.description.chars().count() <= 4096
            && (1..=10).contains(&self.columns.len())
            && self
                .columns
                .iter()
                .all(|c| text(&c.name) && c.name.chars().count() <= 128 && columns.insert(&c.name))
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
                                LabUnit::Text => v.chars().count() <= 512 && text(v),
                                LabUnit::Count => {
                                    v.len() <= 320 && v.bytes().all(|b| b.is_ascii_digit())
                                }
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
