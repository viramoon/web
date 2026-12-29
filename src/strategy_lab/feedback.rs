//! Admin-only, bounded cross-study diagnostics. The SDK holds the private journal.
use super::{
    Action, Failure, invoke,
    wire::{id, present, sha, text},
};
use crate::{AppState, ErrorBody};
use axum::{
    Json,
    extract::{RawQuery, State},
};
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use utoipa::ToSchema;

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct LabFeedbackReport {
    schema: String,
    rounds: u32,
    records: u32,
    resumed: u32,
    failures: u32,
    clear: u32,
    issue: u32,
    blocked: u32,
    pending: u32,
    group_count: u32,
    groups: Vec<LabFeedbackGroup>,
    transfer_count: u32,
    transfers: Vec<LabMarketTransfer>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct LabFeedbackGroup {
    id: String,
    category: LabFeedbackCategory,
    status: LabFeedbackGroupStatus,
    priority: u8,
    occurrences: u32,
    studies: u32,
    refs: Vec<LabFeedbackRef>,
    code: String,
    observation: String,
    impact: String,
    follow_up: String,
    reproduce: String,
    workaround: String,
}

#[derive(Serialize, Deserialize, ToSchema, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
enum LabFeedbackKind {
    Sdk,
    Descriptive,
    Interruption,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum LabFeedbackCategory {
    Framework,
    Data,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum LabFeedbackGroupStatus {
    Resumed,
    Blocked,
    Issue,
    Pending,
}

#[derive(Serialize, Deserialize, ToSchema, PartialEq, Eq, Hash)]
#[serde(deny_unknown_fields)]
struct LabFeedbackRef {
    kind: LabFeedbackKind,
    study: String,
    round: u32,
    linked: bool,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum LabTransferState {
    Pending,
    Ready,
    Blocked,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct LabMarketTransfer {
    request: String,
    state: LabTransferState,
    code: String,
    required: u32,
    verified: u32,
    expires_at: u64,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(nullable = false)]
    frequency: Option<LabFrequency>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(nullable = false)]
    start_date: Option<NaiveDate>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(nullable = false)]
    end_date: Option<NaiveDate>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(nullable = false)]
    instrument_count: Option<u32>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(nullable = false)]
    source_coverage: Option<Vec<LabSourceCoverage>>,
}

#[derive(Serialize, Deserialize, ToSchema)]
enum LabFrequency {
    #[serde(rename = "1m")]
    Minute,
    #[serde(rename = "1d")]
    Day,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum LabMarketSource {
    Databento,
    Thetadata,
    IbkrReference,
    DriveMacro,
}

#[derive(PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum LabCoverageState {
    Pending,
    Partial,
    Ready,
    Blocked,
    Unknown,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct LabSourceCoverage {
    source: LabMarketSource,
    required: u32,
    verified: u32,
    state: LabCoverageState,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(nullable = false)]
    code: Option<String>,
}

fn label(s: &str) -> bool {
    text(s)
        && (1..=120).contains(&s.len())
        && s.as_bytes()[0].is_ascii_alphanumeric()
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_.-".contains(&c))
}

fn note(s: &str) -> bool {
    text(s)
        && s.chars().count() <= 4096
        && !s.contains("://")
        && !s.to_ascii_lowercase().contains("javascript:")
}

impl LabFeedbackGroup {
    fn valid(&self) -> bool {
        let priority = match self.status {
            LabFeedbackGroupStatus::Blocked => 1,
            LabFeedbackGroupStatus::Issue if self.occurrences > 1 => 2,
            LabFeedbackGroupStatus::Issue => 3,
            LabFeedbackGroupStatus::Pending | LabFeedbackGroupStatus::Resumed => 4,
        };
        let mut seen = HashSet::new();
        sha(&self.id)
            && self.priority == priority
            && (1..=self.occurrences).contains(&self.studies)
            && self.refs.len() == self.occurrences.min(12) as usize
            && self.refs.iter().all(|r| {
                label(&r.study)
                    && (1..=1_000_000).contains(&r.round)
                    && (!r.linked || (r.kind == LabFeedbackKind::Sdk && id(&r.study)))
                    && seen.insert((&r.kind, &r.study, r.round))
            })
            && (self.code.is_empty()
                || (label(&self.code)
                    && self.code.len() <= 64
                    && self.code.as_bytes()[0].is_ascii_lowercase()
                    && !self.code.bytes().any(|c| c.is_ascii_uppercase())))
            && [
                &self.observation,
                &self.impact,
                &self.follow_up,
                &self.reproduce,
                &self.workaround,
            ]
            .iter()
            .all(|s| note(s))
            && (matches!(self.status, LabFeedbackGroupStatus::Pending)
                || [&self.observation, &self.impact, &self.follow_up]
                    .iter()
                    .all(|s| !s.trim().is_empty()))
    }
}

impl LabMarketTransfer {
    // Each data-only ticket binds a single instrument and route. Drive task
    // coverage is a different multi-source contract, not inferred here.
    fn coverage_valid(&self) -> bool {
        let item = match (
            &self.frequency,
            self.start_date,
            self.end_date,
            self.instrument_count,
            self.source_coverage.as_deref(),
        ) {
            (None, None, None, None, None) => return true,
            (Some(_), Some(start), Some(end), Some(1), Some([item])) if start <= end => item,
            _ => return false,
        };
        let expected = match self.state {
            LabTransferState::Pending if 0 < self.verified && self.verified < self.required => {
                LabCoverageState::Partial
            }
            LabTransferState::Pending => LabCoverageState::Pending,
            LabTransferState::Ready => LabCoverageState::Ready,
            LabTransferState::Blocked => LabCoverageState::Blocked,
        };
        item.state == expected
            && item.required == self.required
            && item.verified == self.verified
            && item.code.as_ref().is_none_or(|code| code == &self.code)
    }

    fn valid(&self) -> bool {
        sha(&self.request)
            && self.coverage_valid()
            && (1..=100_000).contains(&self.required)
            && self.verified <= self.required
            && (1..=8_640_000_000_000).contains(&self.expires_at)
            && match self.state {
                LabTransferState::Ready => {
                    self.code == "verified" && self.verified == self.required
                }
                LabTransferState::Pending => {
                    matches!(self.code.as_str(), "missing" | "deferred" | "syncing")
                }
                LabTransferState::Blocked => matches!(
                    self.code.as_str(),
                    "catalog_missing"
                        | "unlisted"
                        | "identity_conflict"
                        | "outside_lifecycle"
                        | "ambiguous_source"
                        | "basis_conflict"
                        | "insufficient_granularity"
                        | "permission"
                        | "unconfigured"
                        | "contract"
                        | "as_of"
                        | "partial_coverage"
                        | "no_observations"
                        | "invalid"
                        | "expired"
                        | "limit"
                ),
            }
    }
}

impl LabFeedbackReport {
    fn valid(&self) -> bool {
        let mut ids = HashSet::new();
        let mut requests = HashSet::new();
        let observed = u64::from(self.resumed)
            + u64::from(self.blocked)
            + u64::from(self.pending)
            + u64::from(self.issue);
        let shown = self
            .groups
            .iter()
            .map(|g| u64::from(g.occurrences))
            .sum::<u64>();
        self.schema == "lab-feedback.v1"
            && self.rounds <= self.records
            && u64::from(self.records) <= 3 * u64::from(self.rounds)
            && observed + u64::from(self.clear) == 2 * u64::from(self.records)
            && self.groups.len() <= self.group_count.min(100) as usize
            && u64::from(self.group_count) <= observed
            && shown <= observed
            && (self.groups.len() != self.group_count as usize || shown == observed)
            && self.groups.iter().all(|g| ids.insert(&g.id) && g.valid())
            && self.transfers.len() == self.transfer_count.min(100) as usize
            && self
                .transfers
                .iter()
                .all(|t| requests.insert(&t.request) && t.valid())
    }
}

#[utoipa::path(get,path="/api/v1/strategy-lab/feedback",operation_id="strategyLabFeedback",security(("adminBearer"=[]),("adminSession"=[])),
    description="Read grouped framework and data checks and market request progress. Does not initiate work, modify reviews or grant access to market data.",
    responses((status=200,body=LabFeedbackReport),(status=401,body=ErrorBody),(status=403,body=ErrorBody),
    (status=404,body=ErrorBody),(status=409,body=ErrorBody),(status=422,body=ErrorBody),
    (status=429,body=ErrorBody),(status=502,body=ErrorBody),(status=503,body=ErrorBody),(status=504,body=ErrorBody)))]
pub(super) async fn read(
    State(s): State<AppState>,
    RawQuery(query): RawQuery,
) -> Result<Json<LabFeedbackReport>, Failure> {
    if query.is_some() {
        return Err(Failure::Invalid);
    }
    invoke(&s, Action::Feedback, b"{}", LabFeedbackReport::valid).await
}
