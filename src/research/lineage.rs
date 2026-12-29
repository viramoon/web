//! Administrator-only read-only gateway for the `ObjectRef` catalog, full forward/reverse
//! lineage graph, and Colab / 24h research node compute capacity summaries.
//! Never reads research-node secrets, raw private trade files, or host filesystem paths.

use super::evidence::Exact;
use super::*;
use crate::finance::Fault;
use axum::extract::RawQuery;
use finance_client::{apis::research_index_api, models};
use std::collections::BTreeSet;

pub(crate) const RESEARCH_CATALOG: &str = "/api/v1/research/catalog";
pub(crate) const RESEARCH_LINEAGE: &str = "/api/v1/research/lineage";
pub(crate) const RESEARCH_CAPACITY: &str = "/api/v1/research/capacity";

const MAX_SAFE_INT: u64 = (1 << 53) - 1;
const DEFAULT_CATALOG_LIMIT: u16 = 50;
const MAX_CATALOG_LIMIT: u16 = 200;

const MUTABLE_VERSIONS: &[&str] = &[
    "latest", "current", "head", "main", "master", "trunk", "tip", "mutable", "draft", "unpinned",
    "default", "*",
];

fn opt<T>(v: &Option<Option<T>>) -> Option<&T> {
    v.as_ref().and_then(Option::as_ref)
}

pub(super) fn hex64(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

pub(super) fn valid_prefixed_sha256(s: &str) -> bool {
    s.strip_prefix("sha256:").is_some_and(hex64)
}

pub(super) fn valid_study_digest(s: &str) -> bool {
    hex64(s) || valid_prefixed_sha256(s)
}

pub(super) fn is_mutable_version_alias(version: &str) -> bool {
    let lowered = version.trim().to_ascii_lowercase();
    MUTABLE_VERSIONS.contains(&lowered.as_str())
        || lowered.contains("latest")
        || lowered.contains('*')
        || lowered.contains('^')
        || lowered.contains('~')
}

fn is_pos_int_digits(s: &str) -> bool {
    (1..=10).contains(&s.len())
        && !s.starts_with('0')
        && s.bytes().all(|b| b.is_ascii_digit())
        && s.parse::<u32>()
            .is_ok_and(|n| (1..=i32::MAX as u32).contains(&n))
}

fn valid_semver(s: &str) -> bool {
    let (core, pre) = s
        .split_once('-')
        .map_or((s, None), |(left, right)| (left, Some(right)));
    let parts: Vec<&str> = core.split('.').collect();
    if parts.len() != 3 || s == "0.0.0" {
        return false;
    }
    let part_ok = parts.iter().all(|p| {
        !p.is_empty()
            && p.len() <= 9
            && (p.len() == 1 || !p.starts_with('0'))
            && p.bytes().all(|b| b.is_ascii_digit())
    });
    if !part_ok {
        return false;
    }
    pre.is_none_or(|tag| {
        (1..=32).contains(&tag.len())
            && (tag.as_bytes()[0].is_ascii_lowercase() || tag.as_bytes()[0].is_ascii_digit())
            && tag
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'-'))
    })
}

fn valid_revision_tag(s: &str) -> bool {
    let Some(rest) = s
        .strip_prefix("rev-")
        .or_else(|| s.strip_prefix('v'))
        .or_else(|| s.strip_prefix('r'))
    else {
        return false;
    };
    let parts: Vec<&str> = rest.split('.').collect();
    if !(1..=3).contains(&parts.len()) {
        return false;
    }
    let head = parts[0];
    if !(1..=18).contains(&head.len())
        || head.starts_with('0')
        || !head.bytes().all(|b| b.is_ascii_digit())
    {
        return false;
    }
    parts[1..]
        .iter()
        .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}

pub(crate) fn valid_pinned_version(version: &str) -> bool {
    !version.is_empty()
        && !is_mutable_version_alias(version)
        && (is_pos_int_digits(version) || valid_semver(version) || valid_revision_tag(version))
}

pub(super) fn category_for_kind(kind: &str) -> Option<models::ResearchLogicalCategory> {
    use models::ResearchLogicalCategory::*;
    Some(match kind {
        "dataset_bars" => Bars,
        "dataset_options" => Options,
        "dataset_macro" => Macro,
        "library_card" | "library_source" => Library,
        "factor_definition" | "factor_panel" | "factor_corr_matrix" => Factors,
        "study_plan" | "study_run" | "model_artifact" => Studies,
        "strategy_template" | "strategy_binding" | "backtest_report" => Strategies,
        _ => return None,
    })
}

pub(super) fn valid_object_id(id: &str) -> bool {
    if id.is_empty() || id.len() > 255 {
        return false;
    }
    let segments: Vec<&str> = id.split('/').collect();
    if !(1..=8).contains(&segments.len()) {
        return false;
    }
    segments.iter().all(|seg| {
        (1..=64).contains(&seg.len())
            && *seg != "."
            && *seg != ".."
            && (seg.as_bytes()[0].is_ascii_lowercase() || seg.as_bytes()[0].is_ascii_digit())
            && seg.bytes().all(|b| {
                b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.' | b'-')
            })
    })
}

pub(super) fn valid_source_slug(slug: &str) -> bool {
    let bytes = slug.as_bytes();
    (1..=64).contains(&bytes.len())
        && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes.iter().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(*b, b'.' | b'_' | b'-')
        })
}

fn valid_release_id(rel_id: &str) -> bool {
    let bytes = rel_id.as_bytes();
    (1..=128).contains(&bytes.len())
        && bytes[0].is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(*b, b'.' | b'_' | b'-'))
}

pub(super) fn valid_public_instrument(symbol: &str) -> bool {
    let bytes = symbol.as_bytes();
    (1..=32).contains(&bytes.len())
        && bytes[0].is_ascii_uppercase()
        && !symbol.ends_with(['.', '-'])
        && !symbol.contains("..")
        && bytes.iter().all(|c| {
            c.is_ascii_uppercase() || c.is_ascii_digit() || matches!(*c, b'.' | b'-' | b'_')
        })
        && !symbol
            .strip_prefix("DU")
            .or_else(|| symbol.strip_prefix('U'))
            .is_some_and(|v| !v.is_empty() && v.bytes().all(|c| c.is_ascii_digit()))
}

pub(super) fn valid_safe_relpath(p: &str) -> bool {
    if p.is_empty()
        || p.len() > 256
        || p.starts_with('/')
        || p.ends_with('/')
        || p.contains('\\')
        || p.contains("..")
    {
        return false;
    }
    p.split('/').all(|seg| {
        !seg.is_empty()
            && seg != "."
            && seg != ".."
            && seg
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    })
}

pub(super) fn exact_decimal(s: &str) -> Option<Exact<'_>> {
    Exact::research(s)
}

pub(super) fn exact_nonnegative(s: &str) -> bool {
    exact_decimal(s).is_some_and(|d| d >= Exact::ZERO)
}

pub(super) fn valid_object_ref(r: &models::ResearchObjectRef) -> bool {
    category_for_kind(&r.kind).is_some()
        && valid_object_id(&r.id)
        && valid_pinned_version(&r.version)
        && valid_prefixed_sha256(&r.digest)
}

pub(super) fn valid_license(lic: &models::ResearchLicenseSummary) -> bool {
    valid_source_slug(&lic.license_id)
        && (!lic.hosted_colab || lic.cross_device)
        && opt(&lic.expires_at_ns).is_none_or(|&ns| ns > 0)
        && opt(&lic.revoked_reason).is_none_or(|r| valid_source_slug(r))
}

fn valid_metadata(meta: &models::ResearchArtifactMetadata) -> bool {
    if !super::evidence::gaps(meta.gap_spans.as_deref(), 4096, |_, _| true) {
        return false;
    }
    if let Some(src) = opt(&meta.source_reference)
        && (src.source_ref.is_empty()
            || src.source_ref.starts_with('/')
            || src.source_ref.contains('\\')
            || src.source_ref.contains("..")
            || !valid_source_slug(&src.source_kind))
    {
        return false;
    }
    if let Some(interval) = opt(&meta.sample_interval)
        && (interval.start_ns < 0 || interval.end_ns < interval.start_ns)
    {
        return false;
    }
    if let Some(vh) = opt(&meta.validation_and_holdout) {
        if !vh.holdout_revealed && (opt(&vh.holdout_score).is_some() || vh.holdout_reveal_count > 0)
        {
            return false;
        }
        if vh.holdout_revealed && vh.holdout_reveal_count == 0 {
            return false;
        }
        for score in [
            &vh.validation_score,
            &vh.multiple_testing_deflated_score,
            &vh.holdout_score,
        ]
        .into_iter()
        .filter_map(opt)
        {
            if exact_decimal(score).is_none() {
                return false;
            }
        }
    }
    if let Some(corr) = opt(&meta.correlation_blocks) {
        for val in [&corr.max_abs_corr, &corr.mean_abs_corr]
            .into_iter()
            .filter_map(opt)
        {
            if !exact_decimal(val).is_some_and(|d| (Exact::ZERO..=Exact::ONE).contains(&d)) {
                return false;
            }
        }
    }
    if let Some(weights) = &meta.combination_weights
        && (weights.len() > 256 || weights.values().any(|w| exact_decimal(w).is_none()))
    {
        return false;
    }
    if let Some(params) = &meta.parameters
        && params.len() > 256
    {
        return false;
    }
    if let Some(gaps) = &meta.data_gaps
        && !gaps.iter().all(|g| {
            g.count <= MAX_SAFE_INT
                && g.affected_instruments
                    .as_ref()
                    .is_none_or(|list| list.iter().all(|inst| valid_public_instrument(inst)))
        })
    {
        return false;
    }
    true
}

fn valid_envelope(env: &models::ResearchEnvelopeView) -> bool {
    let expected_uri = format!(
        "fertile://{}/{}@{}#{}",
        env.object_ref.kind, env.object_ref.id, env.object_ref.version, env.object_ref.digest
    );
    env.schema_version == "object-ref.v1"
        && valid_object_ref(&env.object_ref)
        && category_for_kind(&env.object_ref.kind) == Some(env.category)
        && env.canonical_uri == expected_uri
        && valid_source_slug(&env.source)
        && env.created_at_ns >= 0
        && env.as_of_ns >= 0
        && env.as_of_ns <= env.created_at_ns
        && valid_license(&env.license)
        && matches!(env.visibility_partition.as_str(), "dev" | "holdout")
        && opt(&env.window_start_ns).is_some() == opt(&env.window_end_ns).is_some()
        && match (opt(&env.window_start_ns), opt(&env.window_end_ns)) {
            (Some(&s), Some(&e)) => s >= 0 && s <= e && e <= env.as_of_ns,
            _ => true,
        }
        && opt(&env.storage_relpath).is_none_or(|p| valid_safe_relpath(p))
        && env
            .instruments
            .iter()
            .all(|inst| valid_public_instrument(inst))
}

fn may_display(e: &models::ResearchEnvelopeView) -> bool {
    let now = chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default();
    let l = &e.license;
    e.visibility_partition == "dev"
        && matches!(e.quality_status.as_str(), "verified" | "synthetic")
        && e.review_state != "revoked"
        && e.as_of_ns <= now
        && l.display_allowed
        && !l.revoked.unwrap_or(false)
        && opt(&l.expires_at_ns).is_none_or(|&end| end > now)
}

fn valid_catalog_item(item: &models::ResearchCatalogItem) -> bool {
    valid_envelope(&item.envelope)
        && item.dependencies.iter().all(valid_object_ref)
        && item.outputs.iter().all(valid_object_ref)
        && item.consumers.iter().all(valid_object_ref)
        && item
            .legacy_aliases
            .iter()
            .all(|a| !a.is_empty() && !a.starts_with('/') && !a.contains('\\') && !a.contains(".."))
        && opt(&item.metadata).is_none_or(|m| may_display(&item.envelope) && valid_metadata(m))
}

fn valid_offset_cursor(cursor: &str) -> bool {
    cursor.strip_prefix("offset:").is_some_and(|digits| {
        (1..=9).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit())
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ResearchCatalogQuery {
    kind: Option<String>,
    category: Option<models::ResearchLogicalCategory>,
    id: Option<String>,
    instrument: Option<String>,
    topic: Option<String>,
    quality_status: Option<String>,
    review_state: Option<String>,
    visibility_partition: Option<String>,
    start_ns: Option<i64>,
    end_ns: Option<i64>,
    cursor: Option<String>,
    limit: Option<u16>,
}

impl ResearchCatalogQuery {
    fn valid(&self) -> bool {
        let limit = self.limit.unwrap_or(DEFAULT_CATALOG_LIMIT);
        (1..=MAX_CATALOG_LIMIT).contains(&limit)
            && self.cursor.as_deref().is_none_or(valid_offset_cursor)
            && self
                .kind
                .as_deref()
                .is_none_or(|k| category_for_kind(k).is_some())
            && self.id.as_deref().is_none_or(valid_object_id)
            && self
                .instrument
                .as_deref()
                .is_none_or(|inst| valid_public_instrument(&inst.to_ascii_uppercase()))
            && self.topic.as_deref().is_none_or(valid_source_slug)
            && self.quality_status.as_deref().is_none_or(valid_source_slug)
            && self.review_state.as_deref().is_none_or(valid_source_slug)
            && self
                .visibility_partition
                .as_deref()
                .is_none_or(|vp| matches!(vp, "dev" | "holdout"))
            && self.start_ns.is_none_or(|s| s >= 0)
            && self.end_ns.is_none_or(|e| e >= 0)
            && match (self.start_ns, self.end_ns) {
                (Some(s), Some(e)) => s <= e,
                _ => true,
            }
    }

    fn matches(&self, page: &models::ResearchCatalogPage) -> bool {
        let limit = usize::from(self.limit.unwrap_or(DEFAULT_CATALOG_LIMIT));
        if page.schema_version != "object-catalog.v1"
            || page.total > MAX_SAFE_INT
            || page.items.len() > limit
            || opt(&page.active_release_id).is_some_and(|id| !valid_release_id(id))
            || opt(&page.manifest_digest).is_some_and(|d| !valid_prefixed_sha256(d))
            || opt(&page.lineage_digest).is_some_and(|d| !valid_prefixed_sha256(d))
            || opt(&page.next_cursor).is_some_and(|c| !valid_offset_cursor(c))
        {
            return false;
        }
        let mut seen = BTreeSet::new();
        page.items.iter().all(|item| {
            let env = &item.envelope;
            let slot = (
                env.object_ref.kind.as_str(),
                env.object_ref.id.as_str(),
                env.object_ref.version.as_str(),
            );
            seen.insert(slot)
                && valid_catalog_item(item)
                && self.kind.as_ref().is_none_or(|k| &env.object_ref.kind == k)
                && self.category.is_none_or(|cat| env.category == cat)
                && self.id.as_ref().is_none_or(|id| &env.object_ref.id == id)
                && self
                    .quality_status
                    .as_ref()
                    .is_none_or(|qs| &env.quality_status == qs)
                && self
                    .review_state
                    .as_ref()
                    .is_none_or(|rs| &env.review_state == rs)
                && self
                    .visibility_partition
                    .as_ref()
                    .is_none_or(|vp| &env.visibility_partition == vp)
        })
    }
}

pub(super) async fn catalog(
    State(s): State<AppState>,
    query: Result<Query<ResearchCatalogQuery>, QueryRejection>,
) -> Response {
    let invalid_query = || {
        api_error(
            StatusCode::BAD_REQUEST,
            "invalid_research_catalog_query",
            "Invalid research catalog filter or cursor",
        )
    };
    let Query(q) = match query {
        Ok(q) => q,
        Err(_) => return invalid_query(),
    };
    if !q.valid() {
        return invalid_query();
    }
    let req = &q;
    let page = match s
        .finance
        .read(|cfg| async move {
            research_index_api::research_catalog(
                &cfg,
                req.kind.as_deref(),
                req.category,
                req.id.as_deref(),
                req.instrument.as_deref(),
                req.topic.as_deref(),
                req.quality_status.as_deref(),
                req.review_state.as_deref(),
                req.visibility_partition.as_deref(),
                req.start_ns,
                req.end_ns,
                req.cursor.as_deref(),
                req.limit.map(u32::from),
            )
            .await
        })
        .await
    {
        Ok(p) => p,
        Err(fault) if fault.status == StatusCode::BAD_REQUEST => return invalid_query(),
        Err(fault) => return unavailable(fault),
    };
    if !q.matches(&page) {
        return Fault::invalid_response().into_response();
    }
    Json(page).into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ResearchLineageQuery {
    kind: String,
    id: String,
    version: String,
    digest: Option<String>,
    transitive: Option<bool>,
    cursor: Option<String>,
    limit: Option<u16>,
}

fn metrics(n: &models::ResearchLineageNeighbor) -> bool {
    let m = opt(&n.metadata);
    let summary = m.and_then(|m| opt(&m.validation_and_holdout));
    let metric = opt(&n.primary_metric);
    let validation = opt(&n.validation_score);
    let deflated = opt(&n.deflated_score);
    let gaps = opt(&n.gap_count);
    let weight = opt(&n.combination_weight);
    if m.is_none()
        && metric.is_none()
        && validation.is_none()
        && deflated.is_none()
        && gaps.is_none()
        && weight.is_none()
    {
        return true;
    }
    !n.tainted_license
        && opt(&n.envelope).is_some_and(|e| may_display(e))
        && metric.is_none_or(|v| {
            valid_source_slug(v) && summary.and_then(|s| opt(&s.primary_metric)) == Some(v)
        })
        && validation.is_none_or(|v| {
            exact_decimal(v).is_some() && summary.and_then(|s| opt(&s.validation_score)) == Some(v)
        })
        && deflated.is_none_or(|v| {
            exact_decimal(v).is_some()
                && summary.and_then(|s| opt(&s.multiple_testing_deflated_score)) == Some(v)
        })
        && gaps.is_none_or(|&v| {
            v <= MAX_SAFE_INT
                && m.and_then(|m| m.data_gaps.as_ref()).is_some_and(|entries| {
                    !entries.is_empty()
                        && entries
                            .iter()
                            .try_fold(0u64, |sum, g| sum.checked_add(g.count))
                            == Some(v)
                })
        })
        && weight.is_none_or(|v| {
            matches!(n.relation.as_str(), "depends_on" | "consumed_by")
                && exact_decimal(v).is_some()
        })
}
fn valid_neighbor(n: &models::ResearchLineageNeighbor) -> bool {
    n.distance >= 1
        && matches!(
            n.relation.as_str(),
            "depends_on" | "produced_output" | "consumed_by"
        )
        && valid_object_ref(&n.object_ref)
        && opt(&n.envelope).is_none_or(|e| valid_envelope(e) && e.object_ref == n.object_ref)
        && opt(&n.metadata).is_none_or(|m| valid_metadata(m))
        && metrics(n)
}

impl ResearchLineageQuery {
    fn valid(&self) -> bool {
        let limit = self.limit.unwrap_or(DEFAULT_CATALOG_LIMIT);
        (1..=MAX_CATALOG_LIMIT).contains(&limit)
            && self.cursor.as_deref().is_none_or(valid_offset_cursor)
            && category_for_kind(&self.kind).is_some()
            && valid_object_id(&self.id)
            && valid_pinned_version(&self.version)
            && self.digest.as_deref().is_none_or(valid_prefixed_sha256)
    }

    fn matches(&self, resp: &models::ResearchLineageResponse) -> bool {
        let limit = usize::from(self.limit.unwrap_or(DEFAULT_CATALOG_LIMIT));
        let root_ref = &resp.root.envelope.object_ref;
        resp.schema_version == "lineage-index.v1"
            && resp.total_edges <= MAX_SAFE_INT
            && resp.edges.len() <= limit
            && opt(&resp.lineage_digest).is_none_or(|d| valid_prefixed_sha256(d))
            && opt(&resp.next_cursor).is_none_or(|c| valid_offset_cursor(c))
            && root_ref.kind == self.kind
            && root_ref.id == self.id
            && root_ref.version == self.version
            && self
                .digest
                .as_ref()
                .is_none_or(|expected| &root_ref.digest == expected)
            && valid_catalog_item(&resp.root)
            && resp.forward_dependencies.iter().all(valid_neighbor)
            && resp.reverse_consumers.iter().all(valid_neighbor)
            && resp.edges.iter().all(|e| {
                matches!(e.edge_type.as_str(), "depends_on" | "produces")
                    && valid_object_ref(&e.from)
                    && valid_object_ref(&e.to)
            })
    }
}

pub(super) async fn lineage(
    State(s): State<AppState>,
    query: Result<Query<ResearchLineageQuery>, QueryRejection>,
) -> Response {
    let invalid_query = || {
        api_error(
            StatusCode::BAD_REQUEST,
            "invalid_research_lineage_query",
            "Invalid research lineage object reference or pagination",
        )
    };
    let Query(q) = match query {
        Ok(q) => q,
        Err(_) => return invalid_query(),
    };
    if is_mutable_version_alias(&q.version) {
        return api_error(
            StatusCode::BAD_REQUEST,
            "mutable_version_forbidden",
            "Pinned ObjectRef version is required; mutable aliases such as 'latest' are forbidden",
        );
    }
    if !q.valid() {
        return invalid_query();
    }
    let req = &q;
    let resp = match s
        .finance
        .read(|cfg| async move {
            research_index_api::research_lineage(
                &cfg,
                &req.kind,
                &req.id,
                &req.version,
                req.digest.as_deref(),
                req.transitive,
                req.cursor.as_deref(),
                req.limit.map(u32::from),
            )
            .await
        })
        .await
    {
        Ok(r) => r,
        Err(fault) => {
            return match fault.status {
                StatusCode::BAD_REQUEST => invalid_query(),
                StatusCode::NOT_FOUND => api_error(
                    StatusCode::NOT_FOUND,
                    "research_object_not_found",
                    "Requested ObjectRef is not registered in the catalog",
                ),
                StatusCode::CONFLICT => api_error(
                    StatusCode::CONFLICT,
                    "object_ref_digest_mismatch",
                    "Registered ObjectRef digest does not match requested digest",
                ),
                _ => unavailable(fault),
            };
        }
    };
    if !q.matches(&resp) {
        return Fault::invalid_response().into_response();
    }
    Json(resp).into_response()
}

fn unavailable(fault: Fault) -> Response {
    match fault.status {
        StatusCode::FORBIDDEN => api_error(
            fault.status,
            "research_display_denied",
            "Research display is not authorised",
        ),
        s if s.is_client_error() => Fault::invalid_response().into_response(),
        _ => fault.into_response(),
    }
}

fn timestamp(s: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|v| v.timestamp())
}

fn active(resp: &models::ResearchCapacityResponse) -> bool {
    let now = chrono::Utc::now().timestamp();
    let recent = |time: i64| (now - 300..=now + 5).contains(&time);
    let current = opt(&resp.observed_at)
        .and_then(|v| timestamp(v))
        .is_some_and(recent);
    let valid = |rows: &[models::ActivePlanBinding]| {
        current
            && rows.len() <= 1024
            && rows.iter().all(|b| {
                hex64(&b.plan_digest)
                    && matches!(
                        b.active_venue_tier.as_str(),
                        "CPU" | "T4" | "L4" | "A100" | "H100"
                    )
                    && (1..=32).contains(&b.shard_count)
                    && b.lease_expires_at > now
                    && b.lease_expires_at <= now + 86405
            })
    };
    let d = &resp.dispatcher;
    let sessions = d.active_plans.as_deref().unwrap_or_default();
    if !sessions.is_empty()
        && (!valid(sessions)
            || resp.state != models::CapacitySnapshotState::Current
            || !matches!(
                d.status,
                models::DispatcherStatus::Running | models::DispatcherStatus::Attention
            )
            || sessions.iter().map(|b| b.shard_count).sum::<u32>() > d.active_colab_sessions)
    {
        return false;
    }
    resp.nodes.iter().all(|node| {
        let rows = node.active_plans.as_deref().unwrap_or_default();
        rows.is_empty()
            || (valid(rows)
                && node.state == models::ResearchNodeState::Running
                && node.verification_mode == models::NodeVerificationMode::HardwareVerified
                && timestamp(&node.verified_at).is_some_and(recent)
                && opt(&node.expires_at)
                    .and_then(|v| timestamp(v))
                    .is_some_and(|ts| ts > now)
                && rows.iter().all(|b| b.active_venue_tier == node.gpu_tier))
    })
}

fn valid_capacity(resp: &models::ResearchCapacityResponse) -> bool {
    let d = &resp.dispatcher;
    if !active(resp)
        || d.active_colab_sessions > d.max_colab_sessions
        || d.max_colab_sessions > 1024
        || d.online_research_nodes > 1024
        || d.reaped_orphans > MAX_SAFE_INT
        || opt(&d.remaining_daily_cu).is_some_and(|cu| !exact_nonnegative(cu))
    {
        return false;
    }
    if resp.state == models::CapacitySnapshotState::Unconfigured
        && (opt(&resp.observed_at).is_some() || !resp.nodes.is_empty())
    {
        return false;
    }
    let mut seen_nodes = BTreeSet::new();
    resp.nodes.len() <= 1024
        && resp.nodes.iter().all(|node| {
            seen_nodes.insert(node.node_id.as_str())
                && valid_source_slug(&node.node_id)
                && matches!(
                    node.gpu_tier.as_str(),
                    "T4" | "L4" | "A100" | "H100" | "OTHER_GPU" | "NONE"
                )
                && node.vram_mb <= MAX_SAFE_INT
                && opt(&node.free_vram_mb).is_none_or(|&free| free <= node.vram_mb)
                && (node.verification_mode != models::NodeVerificationMode::HardwareVerified
                    || (node.vram_mb > 0 && opt(&node.gpu_model).is_some()))
        })
}

pub(super) async fn capacity(State(s): State<AppState>, RawQuery(query): RawQuery) -> Response {
    if query.is_some() {
        return api_error(
            StatusCode::BAD_REQUEST,
            "invalid_research_capacity_query",
            "Research capacity endpoint accepts no query parameters",
        );
    }
    let resp = match s
        .finance
        .read(|cfg| async move { research_index_api::research_capacity(&cfg).await })
        .await
    {
        Ok(r) => r,
        Err(fault) if fault.status == StatusCode::BAD_REQUEST => {
            return api_error(
                StatusCode::BAD_REQUEST,
                "invalid_research_capacity_query",
                "Research capacity endpoint accepts no query parameters",
            );
        }
        Err(fault) => return unavailable(fault),
    };
    if !valid_capacity(&resp) {
        return Fault::invalid_response().into_response();
    }
    Json(resp).into_response()
}
