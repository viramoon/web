//! Bounded, whole-window paths. Finance verifies the reviewed round and its
//! current input grants under the lab lock. Web never opens the source files.
use super::{
    Action, Failure,
    identity::canonical_sha,
    invoke,
    wire::{LabResult, exact, id, present, sha, text},
};
use crate::{AppState, ErrorBody, research::evidence::Exact};
use axum::{
    Json,
    extract::{Query, State, rejection::QueryRejection},
};
use chrono::{DateTime, NaiveDate, NaiveDateTime, SecondsFormat, Timelike};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

pub(super) const LIMIT: usize = 1500;

#[derive(PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct LabPoint {
    pub(super) date: NaiveDate,
    /// UTC nanosecond bar timestamp, required for minute evidence.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(nullable = false)]
    at: Option<String>,
    total_return: String,
    drawdown: String,
    /// Gross buy-and-hold return from the first close, when available.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(nullable = false)]
    benchmark_return: Option<String>,
}

pub(super) fn stamp(day: NaiveDate, at: Option<&str>, minute: bool) -> Option<NaiveDateTime> {
    match (minute, at) {
        (false, None) => day.and_hms_opt(0, 0, 0),
        (true, Some(s)) if s.len() == 30 && s.ends_with('Z') => {
            let t = DateTime::parse_from_rfc3339(s).ok()?;
            (t.date_naive() == day
                && t.nanosecond() < 1_000_000_000
                && t.to_rfc3339_opts(SecondsFormat::Nanos, true) == s)
                .then_some(t.naive_utc())
        }
        _ => None,
    }
}

impl LabPoint {
    pub(super) fn no_benchmark(&self) -> bool {
        self.benchmark_return.is_none()
    }
    pub(super) fn time(&self, minute: bool) -> Option<NaiveDateTime> {
        stamp(self.date, self.at.as_deref(), minute)
    }

    fn valid(&self) -> bool {
        exact(&self.total_return).is_some_and(|v| v >= Exact::MINUS_ONE)
            && exact(&self.drawdown).is_some_and(|v| (Exact::ZERO..=Exact::ONE).contains(&v))
            && self
                .benchmark_return
                .as_deref()
                .is_none_or(|s| exact(s).is_some_and(|v| v > Exact::MINUS_ONE))
    }
}

pub(super) fn legacy(points: &[LabPoint], start: NaiveDate, end: NaiveDate) -> bool {
    points.len() <= 120
        && points.windows(2).all(|p| p[0].date < p[1].date)
        && points.iter().all(|p| {
            p.at.is_none()
                && p.benchmark_return.is_none()
                && (start..=end).contains(&p.date)
                && p.valid()
        })
}

// Return the first validation settlement's index. Day-only timestamps cannot
// be mixed with minute timestamps, even when the window crosses midnight.
fn full_window(points: &[LabPoint], boundary: NaiveDateTime, minute: bool) -> Option<usize> {
    let first = points.first()?;
    if !(3..=LIMIT).contains(&points.len())
        || exact(&first.total_return)? != Exact::ZERO
        || exact(&first.drawdown)? != Exact::ZERO
        || first
            .benchmark_return
            .as_deref()
            .is_some_and(|s| exact(s) != Some(Exact::ZERO))
    {
        return None;
    }
    let mut previous = None;
    let mut split = None;
    for (i, point) in points.iter().enumerate() {
        let time = point.time(minute)?;
        if previous.is_some_and(|prior| prior >= time) || !point.valid() {
            return None;
        }
        previous = Some(time);
        if time == boundary {
            split = Some(i);
        }
    }
    split.filter(|i| *i >= 2)
}

impl LabResult {
    pub(super) fn direct_path(&self) -> bool {
        match (&self.equity_curve, self.validation_start) {
            (None, None) => true,
            (Some(points), Some(day)) => stamp(day, None, false)
                .is_some_and(|boundary| self.path(points, boundary, false, None, false)),
            _ => false,
        }
    }

    pub(super) fn path(
        &self,
        points: &[LabPoint],
        boundary: NaiveDateTime,
        minute: bool,
        first_signal: Option<NaiveDate>,
        shortened: bool,
    ) -> bool {
        let (Some(training), Some(validation)) = (self.training_periods, self.validation_periods)
        else {
            return false;
        };
        let Some(split) = full_window(points, boundary, minute) else {
            return false;
        };
        let limit = (u64::from(training) + u64::from(validation) + 1).min(LIMIT as u64) as usize;
        let length_ok = if shortened {
            points.len() < limit
        } else {
            points.len() == limit
        };
        length_ok
            && self.validation_start == Some(boundary.date())
            && split - 1 <= training as usize
            && points.len() - split <= validation as usize
            && first_signal.is_none_or(|signal| points[split - 1].date == signal)
            && points
                .last()
                .is_some_and(|p| Some(&p.total_return) == self.metrics.total_return.as_ref())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CurveRequest {
    study: String,
    number: u32,
    digest: String,
    trial: u8,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct LabStudyCurve {
    schema: String,
    study: String,
    number: u32,
    digest: String,
    trial: u8,
    label: String,
    original_points: u32,
    curve_digest: String,
    /// When the current licence hides the benchmark, SHA-256 of the
    /// entire displayed object with original identifiers but without this key.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(nullable = false)]
    projection_digest: Option<String>,
    validation_start: NaiveDate,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(nullable = false)]
    validation_start_at: Option<String>,
    #[schema(min_items = 3, max_items = 1500)]
    curve: Vec<LabPoint>,
}

impl LabStudyCurve {
    fn matches(&self, request: &CurveRequest) -> bool {
        let minute = self.validation_start_at.is_some();
        let boundary = stamp(
            self.validation_start,
            self.validation_start_at.as_deref(),
            minute,
        );
        self.schema == "strategy-curve.v1"
            && self.study == request.study
            && self.number == request.number
            && self.digest == request.digest
            && self.trial == request.trial
            && text(&self.label)
            && !self.label.trim().is_empty()
            && self.label.chars().count() <= 192
            && (3..=1_000_001).contains(&self.original_points)
            && self.curve.len() == LIMIT.min(self.original_points as usize)
            && boundary.is_some_and(|t| full_window(&self.curve, t, minute).is_some())
            && sha(&self.curve_digest)
            && self.valid_projection()
    }

    fn valid_projection(&self) -> bool {
        let curve_sha = canonical_sha(serde_json::json!(self.curve));
        let Some(key) = &self.projection_digest else {
            return curve_sha == self.curve_digest;
        };
        let mut shown = serde_json::json!(self);
        shown
            .as_object_mut()
            .expect("curve object")
            .remove("projection_digest");
        sha(key)
            && key != &self.curve_digest
            && key != &self.digest
            && curve_sha != self.curve_digest
            && self.curve.iter().all(LabPoint::no_benchmark)
            && canonical_sha(shown) == *key
    }
}

#[utoipa::path(get,path="/api/v1/strategy-lab/study-curve",operation_id="strategyLabStudyCurve",security(("adminBearer"=[]),("adminSession"=[])),
    params(("study"=String,Query,description="Exact study id"),
        ("number"=u32,Query,minimum=1,maximum=999999,description="One-based round number"),
        ("digest"=String,Query,description="Full lowercase SHA-256 of the reviewed round"),
        ("trial"=u8,Query,minimum=0,maximum=31,description="Zero-based trial index in the round")),
    description="Read a single approved higher-density curve. Match curve_digest and the selected trial to the current preview. No replay, market requests or orders.",
    responses((status=200,body=LabStudyCurve),(status=401,body=ErrorBody),(status=403,body=ErrorBody),
    (status=404,body=ErrorBody),(status=409,body=ErrorBody),(status=422,body=ErrorBody),
    (status=429,body=ErrorBody),(status=502,body=ErrorBody),(status=503,body=ErrorBody),(status=504,body=ErrorBody)))]
pub(super) async fn read(
    State(s): State<AppState>,
    query: Result<Query<CurveRequest>, QueryRejection>,
) -> Result<Json<LabStudyCurve>, Failure> {
    let Query(q) = query.map_err(|_| Failure::Invalid)?;
    if !id(&q.study)
        || !text(&q.study)
        || !(1..=999_999).contains(&q.number)
        || !sha(&q.digest)
        || q.trial >= 32
    {
        return Err(Failure::Invalid);
    }
    let payload = serde_json::to_vec(&q).map_err(|_| Failure::Invalid)?;
    invoke(
        &s,
        Action::StudyCurve,
        &payload,
        |response: &LabStudyCurve| response.matches(&q),
    )
    .await
}
