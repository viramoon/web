//! Administrator read of the append-only sub-account execution audit ledger.
//!
//! The table stores one row per phase (`intent`, `succeeded`, `rejected`,
//! `timeout_unknown`, `reconciled`, `replayed`). This read groups the rows of
//! one idempotent operation and exposes only governance fields: no operator,
//! request id, confirmation metadata, version labels or response snapshots.
use super::ensure_accounts_enabled;
use crate::{AppState, ErrorBody, accounts::alias, api_error, database::is_timeout};
use axum::{
    Json,
    extract::{Query, State, rejection::QueryRejection},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

pub(crate) const AUDIT: &str = "/api/v1/accounts/subaccounts/audit";
const DEFAULT_LIMIT: u32 = 50;
const MAX_LIMIT: u32 = 100;
const ACTIONS: [&str; 6] = [
    "allocate",
    "bind_dry_run",
    "bind",
    "set_execution_mode",
    "strategy_switch",
    "stop_new_orders",
];

#[derive(Default, Deserialize, IntoParams)]
#[serde(deny_unknown_fields)]
#[into_params(parameter_in = Query)]
pub(crate) struct AuditQuery {
    /// Exact sanitized entity account alias.
    account_id: Option<String>,
    /// Exact virtual sub-account alias. An empty value is not accepted.
    sub_account_id: Option<String>,
    /// One of allocate, bind_dry_run, bind, set_execution_mode, strategy_switch, stop_new_orders.
    action: Option<String>,
    /// 1..100, default 50.
    limit: Option<u32>,
    /// Exclusive `audit_id` upper bound taken from `next_before`.
    before: Option<i64>,
}

impl AuditQuery {
    fn valid(&self) -> bool {
        self.account_id.as_deref().is_none_or(alias)
            && self.sub_account_id.as_deref().is_none_or(alias)
            && self
                .action
                .as_deref()
                .is_none_or(|action| ACTIONS.contains(&action))
            && self
                .limit
                .is_none_or(|limit| (1..=MAX_LIMIT).contains(&limit))
            && self.before.is_none_or(|before| before > 0)
    }
}

/// One idempotent operation in the execution-control audit ledger.
#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct SubaccountAuditEntry {
    /// First ledger row of the operation; stable pagination anchor.
    pub audit_id: i64,
    /// allocate, bind_dry_run, bind, set_execution_mode, strategy_switch or stop_new_orders.
    pub action: String,
    /// Sanitized entity account alias. Empty for global fences.
    pub target_account_id: String,
    /// Virtual sub-account id. Empty when the action targets the entity or a global fence.
    pub target_sub_account_id: String,
    pub idempotency_key: String,
    /// Lowercase SHA-256 of the canonical request body.
    pub request_sha256: String,
    /// Latest non-replay phase: intent (no outcome yet), succeeded, rejected, timeout_unknown or reconciled.
    pub outcome_status: String,
    pub http_status: Option<i32>,
    /// Stable outcome code for rejected and timeout_unknown operations; null otherwise.
    pub error_code: Option<String>,
    pub created_at: DateTime<Utc>,
    /// Time of the latest outcome; null while the operation is still at intent.
    pub completed_at: Option<DateTime<Utc>>,
}

/// Newest-first page of execution-control operations.
#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct SubaccountAuditPage {
    pub items: Vec<SubaccountAuditEntry>,
    /// Pass as `before` to read older operations; null on the last page.
    pub next_before: Option<i64>,
}

fn invalid_query() -> Response {
    api_error(
        StatusCode::BAD_REQUEST,
        "invalid_audit_query",
        "Invalid audit filter or pagination",
    )
}

fn database_unavailable(err: &sqlx::Error) -> Response {
    let timeout = err
        .as_database_error()
        .is_some_and(|db| is_timeout(db.code().as_deref().unwrap_or_default()));
    tracing::warn!(timeout, "sub-account audit read failed");
    api_error(
        StatusCode::SERVICE_UNAVAILABLE,
        "database_unavailable",
        "Audit database is unavailable",
    )
}

#[utoipa::path(get, path = "/api/v1/accounts/subaccounts/audit", params(AuditQuery),
    description = "Administrator-only, newest-first read of execution-control operations recorded in the append-only audit ledger. Rows of one Idempotency-Key and request digest are grouped; replay rows do not change the outcome. Operator, request id, confirmation metadata and response snapshots are never returned.",
    security(("adminBearer" = []), ("adminSession" = [])),
    responses((status=200,body=SubaccountAuditPage),(status=400,body=ErrorBody),(status=401,body=ErrorBody),
    (status=403,body=ErrorBody),(status=503,body=ErrorBody),(status=504,body=ErrorBody)))]
pub(crate) async fn audit(
    State(state): State<AppState>,
    query: Result<Query<AuditQuery>, QueryRejection>,
) -> Response {
    if let Err(denied) = ensure_accounts_enabled(&state) {
        return denied.into_response();
    }
    let query = match query {
        Ok(Query(query)) if query.valid() => query,
        _ => return invalid_query(),
    };
    match read_page(&state, &query).await {
        Ok(page) => Json(page).into_response(),
        Err(err) => database_unavailable(&err),
    }
}

async fn read_page(
    state: &AppState,
    query: &AuditQuery,
) -> Result<SubaccountAuditPage, sqlx::Error> {
    let limit = query.limit.unwrap_or(DEFAULT_LIMIT);
    let mut conn = state.db.connection().await?;
    let mut items = sqlx::query_as!(
        SubaccountAuditEntry,
        r#"WITH operations AS (
               SELECT min(audit_id) AS audit_id,
                      action_kind,
                      target_account_id,
                      target_sub_account_id,
                      idempotency_key,
                      request_sha256,
                      min(occurred_at) AS created_at,
                      max(audit_id) FILTER (WHERE phase <> 'replayed') AS outcome_id
               FROM app.subaccount_execution_audit
               WHERE ($1::text IS NULL OR target_account_id = $1)
                 AND ($2::text IS NULL OR target_sub_account_id = $2)
                 AND ($3::text IS NULL OR action_kind = $3)
               GROUP BY idempotency_key, request_sha256, action_kind,
                        target_account_id, target_sub_account_id
               HAVING ($4::bigint IS NULL OR min(audit_id) < $4)
           )
           SELECT operations.audit_id AS "audit_id!",
                  operations.action_kind AS "action!",
                  operations.target_account_id AS "target_account_id!",
                  operations.target_sub_account_id AS "target_sub_account_id!",
                  operations.idempotency_key AS "idempotency_key!",
                  operations.request_sha256 AS "request_sha256!",
                  COALESCE(outcome.phase, 'intent') AS "outcome_status!",
                  outcome.http_status AS "http_status?",
                  CASE WHEN outcome.phase IN ('rejected', 'timeout_unknown')
                       THEN outcome.outcome_code END AS "error_code?",
                  operations.created_at AS "created_at!",
                  CASE WHEN outcome.phase <> 'intent'
                       THEN outcome.occurred_at END AS "completed_at?"
           FROM operations
           LEFT JOIN app.subaccount_execution_audit AS outcome
                  ON outcome.audit_id = operations.outcome_id
           ORDER BY operations.audit_id DESC
           LIMIT $5"#,
        query.account_id.as_deref(),
        query.sub_account_id.as_deref(),
        query.action.as_deref(),
        query.before,
        i64::from(limit) + 1,
    )
    .fetch_all(&mut *conn)
    .await?;
    let next_before = if items.len() > limit as usize {
        items.truncate(limit as usize);
        items.last().map(|item| item.audit_id)
    } else {
        None
    };
    Ok(SubaccountAuditPage { items, next_before })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn query(uri: &str) -> Option<AuditQuery> {
        let uri = uri.parse().unwrap();
        Query::<AuditQuery>::try_from_uri(&uri)
            .ok()
            .map(|Query(q)| q)
            .filter(AuditQuery::valid)
    }

    #[test]
    fn audit_query_accepts_documented_filters_and_rejects_the_rest() {
        assert!(query("/a").is_some());
        assert!(
            query("/a?account_id=paper-main&sub_account_id=alpha_1&action=bind_dry_run&limit=100&before=9")
                .is_some()
        );
        for bad in [
            "/a?limit=0",
            "/a?limit=101",
            "/a?before=0",
            "/a?before=-1",
            "/a?action=delete",
            "/a?account_id=U1234567",
            "/a?account_id=Upper",
            "/a?sub_account_id=",
            "/a?sub_account_id=a%20b",
            "/a?sub_account_id=Alpha",
            "/a?operator=admin",
            "/a?limit=1.5",
        ] {
            assert!(query(bad).is_none(), "{bad}");
        }
        let long = format!("/a?sub_account_id={}", "a".repeat(32));
        assert!(query(&long).is_none());
    }
}
