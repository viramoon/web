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

#[derive(PartialEq, Serialize, Deserialize, ToSchema)]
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
    /// Counts request partitions, which may share a trading date.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(nullable = false)]
    coverage_unit: Option<LabCoverageUnit>,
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
#[serde(rename_all = "snake_case")]
enum LabCoverageUnit {
    Partition,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum LabFrequency {
    #[serde(rename = "1m")]
    Minute,
    #[serde(rename = "1d")]
    Day,
    Mixed,
    Event,
}

#[derive(PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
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

impl LabTransferState {
    fn from_code(code: &str) -> Option<Self> {
        match code {
            "verified" => Some(Self::Ready),
            "missing" | "deferred" | "syncing" => Some(Self::Pending),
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
            | "cancelled"
            | "not_entitled"
            | "retry_exhausted" => Some(Self::Blocked),
            _ => None,
        }
    }

    fn coverage_state(&self, verified: u32, required: u32) -> LabCoverageState {
        match self {
            Self::Pending if 0 < verified && verified < required => LabCoverageState::Partial,
            Self::Pending => LabCoverageState::Pending,
            Self::Ready => LabCoverageState::Ready,
            Self::Blocked => LabCoverageState::Blocked,
        }
    }
}

impl LabMarketTransfer {
    // Old single-instrument scope must still match the whole ticket. The
    // partition contract instead reports an exhaustive set of provider totals.
    fn coverage_valid(&self) -> bool {
        let (frequency, count, rows) = match (
            &self.frequency,
            self.start_date,
            self.end_date,
            self.instrument_count,
            self.source_coverage.as_deref(),
        ) {
            (None, None, None, None, None) => return self.coverage_unit.is_none(),
            (Some(frequency), Some(start), Some(end), Some(count), Some(rows)) if start <= end => {
                (frequency, count, rows)
            }
            _ => return false,
        };
        if self.coverage_unit.is_some() {
            return self.partitions_valid(frequency, count, rows);
        }
        let [item] = rows else {
            return false;
        };
        count == 1
            && matches!(frequency, LabFrequency::Minute | LabFrequency::Day)
            && item.state == self.state.coverage_state(self.verified, self.required)
            && item.required == self.required
            && item.verified == self.verified
            && item.code.as_ref().is_none_or(|code| code == &self.code)
    }

    fn partitions_valid(
        &self,
        frequency: &LabFrequency,
        count: u32,
        rows: &[LabSourceCoverage],
    ) -> bool {
        if !(1..=self.required.min(500)).contains(&count)
            || !(1..=3).contains(&rows.len())
            || rows.len() > count as usize
            || (matches!(frequency, LabFrequency::Mixed) && self.required < 2)
        {
            return false;
        }
        let mut seen = HashSet::new();
        let (mut verified, mut required) = (0, 0);
        // Mirror the owner: waiting work precedes blocks. Within each class use
        // the first reason in lexical order, independent of the provider order.
        let mut leading = (2, "verified");
        for row in rows {
            let Some(code) = row.code.as_deref() else {
                return false;
            };
            let Some(state) = LabTransferState::from_code(code) else {
                return false;
            };
            if matches!(row.source, LabMarketSource::DriveMacro)
                || (matches!(frequency, LabFrequency::Event)
                    && !matches!(row.source, LabMarketSource::Thetadata))
                || !seen.insert(&row.source)
                || !(1..=self.required).contains(&row.required)
                || row.verified > row.required
                || (state == LabTransferState::Ready && row.verified != row.required)
                || state.coverage_state(row.verified, row.required) != row.state
            {
                return false;
            }
            verified += row.verified;
            required += row.required;
            let rank = match state {
                LabTransferState::Pending => 0,
                LabTransferState::Blocked => 1,
                LabTransferState::Ready => 2,
            };
            leading = leading.min((rank, code));
        }
        required == self.required && verified == self.verified && leading.1 == self.code
    }

    fn valid(&self) -> bool {
        sha(&self.request)
            && (1..=100_000).contains(&self.required)
            && self.verified <= self.required
            && (1..=8_640_000_000_000).contains(&self.expires_at)
            && LabTransferState::from_code(&self.code).as_ref() == Some(&self.state)
            && (self.state != LabTransferState::Ready || self.verified == self.required)
            && self.coverage_valid()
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
