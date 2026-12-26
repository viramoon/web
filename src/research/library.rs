//! Read a bounded, operator-published snapshot. No requests to document providers.
use super::safe_segment;
use crate::{AppState, ErrorBody, api_error, ops::read_snapshot_bytes};
use axum::{
    Json,
    extract::{Query, RawQuery, State, rejection::QueryRejection},
    http::StatusCode,
    response::Response,
};
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use tokio::sync::Semaphore;
use utoipa::{IntoParams, ToSchema};

mod evidence;
use evidence::{LibraryCard, LibrarySource, RefreshFailure, read_failure};

pub(super) const PATH: &str = "/api/v1/research/library";
pub(super) const SUMMARY_PATH: &str = "/api/v1/research/library/summary";
const LIMIT: u64 = 6 * 1024 * 1024;
static READERS: Semaphore = Semaphore::const_new(3);

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum LibraryKind {
    Strategy,
    Kol,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct LibrarySection {
    heading: String,
    // Plain text. Paragraphs are separated by newlines.
    body: String,
    // The first row contains the column labels. Empty for prose-only sections.
    table: Vec<Vec<String>>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct LibraryDocument {
    id: String,
    kind: LibraryKind,
    title: String,
    source_url: String,
    sections: Vec<LibrarySection>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct LibraryTable {
    id: String,
    kind: LibraryKind,
    title: String,
    description: String,
    source_url: String,
    columns: Vec<String>,
    date_column: Option<String>,
    category_column: Option<String>,
    // Original formatted text, including precise prices, dates and identifiers.
    rows: Vec<Vec<String>>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ResearchLibrary {
    version: u8,
    as_of: NaiveDate,
    published_at: DateTime<Utc>,
    documents: Vec<LibraryDocument>,
    tables: Vec<LibraryTable>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sources: Option<Vec<LibrarySource>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cards: Option<Vec<LibraryCard>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    valid_until: Option<DateTime<Utc>>,
    // Only the status file written by the importer controls the warning.
    #[serde(skip_serializing_if = "Option::is_none")]
    stale_reason: Option<RefreshFailure>,
}

fn valid_id(id: &str) -> bool {
    id.len() <= 96 && safe_segment(id)
}

fn text(value: &str, max: usize) -> bool {
    value.len() <= max
        && !value
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\t'))
}

fn label(value: &str) -> bool {
    !value.trim().is_empty() && text(value, 512)
}

// Use a canonical HTTPS path. Reject embedded credentials, redirects and arbitrary queries.
fn source(value: &str, spreadsheet: bool, version: u8) -> bool {
    let prefix = if spreadsheet {
        "https://docs.google.com/spreadsheets/d/"
    } else {
        "https://docs.google.com/document/d/"
    };
    let Some((id, suffix)) = value.strip_prefix(prefix).and_then(|s| s.split_once('/')) else {
        return false;
    };
    (1..=160).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        && (suffix == "edit" && version == 1
            || (!spreadsheet
                && version == 2
                && suffix.strip_prefix("edit?tab=").is_some_and(valid_id))
            || (spreadsheet
                && suffix.strip_prefix("edit#gid=").is_some_and(|x| {
                    !x.is_empty()
                        && x.bytes().all(|b| b.is_ascii_digit())
                        && x.parse::<u32>().is_ok()
                })))
}

fn rectangular(rows: &[Vec<String>], width: usize, slots: &mut usize) -> bool {
    let Some(left) = slots.checked_sub(rows.len().saturating_mul(width)) else {
        return false;
    };
    *slots = left;
    (1..=48).contains(&width)
        && rows.len() <= 20_000
        && rows
            .iter()
            .all(|r| r.len() == width && r.iter().all(|x| text(x, 16_384)))
}

impl ResearchLibrary {
    fn valid(&self) -> bool {
        let mut names = HashSet::new();
        let mut slots = 240_000;
        self.stale_reason.is_none()
            && matches!(self.version, 1 | 2)
            && self.documents.len() <= 100
            && self.tables.len() <= 100
            && self.documents.iter().all(|d| {
                valid_id(&d.id)
                    && names.insert(&d.id)
                    && label(&d.title)
                    && source(&d.source_url, false, self.version)
                    && (1..=200).contains(&d.sections.len())
                    && d.sections.iter().all(|s| {
                        label(&s.heading)
                            && text(&s.body, 131_072)
                            && (!s.body.trim().is_empty() || !s.table.is_empty())
                            && s.table.first().is_none_or(|hdr| {
                                hdr.iter().all(|c| label(c))
                                    && rectangular(&s.table, hdr.len(), &mut slots)
                            })
                    })
            })
            && self.tables.iter().all(|t| {
                valid_id(&t.id)
                    && names.insert(&t.id)
                    && label(&t.title)
                    && text(&t.description, 2048)
                    && source(&t.source_url, true, self.version)
                    && t.columns.iter().all(|c| label(c))
                    && t.columns.iter().collect::<HashSet<_>>().len() == t.columns.len()
                    && [&t.date_column, &t.category_column]
                        .into_iter()
                        .flatten()
                        .all(|key| t.columns.contains(key))
                    && rectangular(&t.rows, t.columns.len(), &mut slots)
            })
            && self.valid_evidence()
    }
}

#[utoipa::path(get, path = "/api/v1/research/library",
    security(("adminBearer" = []), ("adminSession" = [])),
    responses((status = 200, body = ResearchLibrary), (status = 401, body = ErrorBody),
        (status = 403, body = ErrorBody), (status = 422, body = ErrorBody),
        (status = 503, body = ErrorBody), (status = 504, body = ErrorBody)))]
pub(crate) async fn research_library(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
) -> Result<Json<ResearchLibrary>, Response> {
    if query.is_some() {
        return Err(api_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_request",
            "The library does not accept query parameters",
        ));
    }
    read_locked(&state).await.map(|(_, data)| Json(data))
}

#[derive(Deserialize, IntoParams)]
#[serde(deny_unknown_fields)]
#[into_params(parameter_in = Query)]
pub(crate) struct ResearchLibrarySummaryQuery {
    kind: Option<LibraryKind>,
    research_id: Option<String>,
    template: Option<String>,
    status: Option<String>,
    study_ready: Option<bool>,
    entry_id: Option<String>,
    q: Option<String>,
    limit: Option<u16>,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct LibraryDocumentSummary {
    id: String,
    kind: LibraryKind,
    title: String,
    source_url: String,
    section_count: usize,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct LibraryTableSummary {
    id: String,
    kind: LibraryKind,
    title: String,
    description: String,
    source_url: String,
    columns: Vec<String>,
    date_column: Option<String>,
    category_column: Option<String>,
    row_count: usize,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct ResearchLibrarySummary {
    version: u8,
    as_of: NaiveDate,
    published_at: DateTime<Utc>,
    document_count: usize,
    table_count: usize,
    source_count: usize,
    card_count: usize,
    documents: Vec<LibraryDocumentSummary>,
    tables: Vec<LibraryTableSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sources: Option<Vec<LibrarySource>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cards: Option<Vec<LibraryCard>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    valid_until: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stale_reason: Option<RefreshFailure>,
}

#[utoipa::path(get, path = "/api/v1/research/library/summary",
    operation_id = "research_library_summary",
    params(ResearchLibrarySummaryQuery),
    security(("adminBearer" = []), ("adminSession" = [])),
    responses((status = 200, body = ResearchLibrarySummary), (status = 400, body = ErrorBody),
        (status = 401, body = ErrorBody), (status = 403, body = ErrorBody),
        (status = 503, body = ErrorBody), (status = 504, body = ErrorBody)))]
pub(crate) async fn research_library_summary(
    State(state): State<AppState>,
    query: Result<Query<ResearchLibrarySummaryQuery>, QueryRejection>,
) -> Result<Json<ResearchLibrarySummary>, Response> {
    let invalid = || {
        api_error(
            StatusCode::BAD_REQUEST,
            "invalid_library_summary_query",
            "Invalid research library summary filter",
        )
    };
    let Query(q) = query.map_err(|_| invalid())?;
    let limit = usize::from(q.limit.unwrap_or(50));
    if !(1..=100).contains(&limit)
        || q.research_id.as_deref().is_some_and(|s| !valid_id(s))
        || q.template.as_deref().is_some_and(|s| !valid_id(s))
        || q.status.as_deref().is_some_and(|s| !valid_id(s))
        || q.entry_id.as_deref().is_some_and(|s| !valid_id(s))
        || q.q
            .as_deref()
            .is_some_and(|s| s.trim().is_empty() || !text(s, 128))
    {
        return Err(invalid());
    }
    let (_, data) = read_locked(&state).await?;
    let q_lower = q.q.as_deref().map(|s| s.trim().to_ascii_lowercase());
    let q_ref = q_lower.as_deref();

    let document_count = data.documents.len();
    let table_count = data.tables.len();
    let source_count = data.sources.as_ref().map_or(0, Vec::len);
    let card_count = data.cards.as_ref().map_or(0, Vec::len);

    let documents = data
        .documents
        .into_iter()
        .filter(|d| {
            q.kind.is_none_or(|k| d.kind == k)
                && q.entry_id.as_deref().is_none_or(|id| d.id == id)
                && q_ref.is_none_or(|needle| {
                    d.id.to_ascii_lowercase().contains(needle)
                        || d.title.to_ascii_lowercase().contains(needle)
                })
        })
        .take(limit)
        .map(|d| LibraryDocumentSummary {
            id: d.id,
            kind: d.kind,
            title: d.title,
            source_url: d.source_url,
            section_count: d.sections.len(),
        })
        .collect();

    let tables = data
        .tables
        .into_iter()
        .filter(|t| {
            q.kind.is_none_or(|k| t.kind == k)
                && q.entry_id.as_deref().is_none_or(|id| t.id == id)
                && q_ref.is_none_or(|needle| {
                    t.id.to_ascii_lowercase().contains(needle)
                        || t.title.to_ascii_lowercase().contains(needle)
                        || t.description.to_ascii_lowercase().contains(needle)
                })
        })
        .take(limit)
        .map(|t| LibraryTableSummary {
            id: t.id,
            kind: t.kind,
            title: t.title,
            description: t.description,
            source_url: t.source_url,
            columns: t.columns,
            date_column: t.date_column,
            category_column: t.category_column,
            row_count: t.rows.len(),
        })
        .collect();

    let sources = data.sources.map(|items| {
        items
            .into_iter()
            .filter(|s| s.matches_filter(q.entry_id.as_deref(), q_ref))
            .take(limit)
            .collect()
    });

    let cards = data.cards.map(|items| {
        items
            .into_iter()
            .filter(|c| {
                c.matches_filter(
                    q.research_id.as_deref(),
                    q.template.as_deref(),
                    q.status.as_deref(),
                    q.study_ready,
                    q.entry_id.as_deref(),
                    q_ref,
                )
            })
            .take(limit)
            .collect()
    });

    Ok(Json(ResearchLibrarySummary {
        version: data.version,
        as_of: data.as_of,
        published_at: data.published_at,
        document_count,
        table_count,
        source_count,
        card_count,
        documents,
        tables,
        sources,
        cards,
        valid_until: data.valid_until,
        stale_reason: data.stale_reason,
    }))
}

/// A v3 write keeps the shared directory lock until the single upstream
/// request finishes. A refresh cannot replace the validated card mid-write.
pub(super) async fn read_locked(
    state: &AppState,
) -> Result<(std::fs::File, ResearchLibrary), Response> {
    let Some(path) = state.config.ops.research_library_file.clone() else {
        return Err(api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "library_unconfigured",
            "Research library is not configured",
        ));
    };
    let unavailable = || {
        api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "library_unavailable",
            "Research library is temporarily unavailable",
        )
    };
    let permit = READERS.try_acquire().map_err(|_| unavailable())?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        // The offline publisher holds an exclusive flock on this directory.
        // Do not race a shortened licence or read a partially committed refresh.
        let directory = std::fs::File::open(path.parent()?).ok()?;
        directory.try_lock_shared().ok()?;
        // Check for withdrawn access before opening any content, and once
        // more after validation in case a revocation raced the read.
        read_failure(&path)?;
        let (mut data, derivable) = evidence::read_publication(&path)?;
        if !data.valid() {
            return None;
        }
        data.stale_reason = read_failure(&path)?;
        data.bind_permissions(&derivable);
        if data.valid_until.is_some_and(|until| until <= Utc::now()) {
            return None;
        }
        Some((directory, data))
    })
    .await
    .ok()
    .flatten()
    .ok_or_else(unavailable)
}
