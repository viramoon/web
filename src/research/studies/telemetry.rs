//! Runtime annotations cannot create a score, grant approval or replace a
//! verified journal. Only a fresh lease may identify a running tier.
use super::{models, opt_field as opt};
use std::collections::BTreeSet;

pub(super) fn dispatch_stop(row: &models::StudyEntry) -> bool {
    row.actions.is_empty()
        && row.revision == 0
        && row.stage_timestamps.as_ref().is_some_and(|v| !v.is_empty())
        && opt(&row.progress).is_some_and(|p| {
            p.status == row.state && matches!(row.state.as_str(), "paused" | "cancelled")
        })
}

fn stages(row: &models::StudyEntry, now: i64) -> bool {
    let mut previous = (0, 0);
    let stages = row.stage_timestamps.as_deref().unwrap_or_default();
    stages.len() <= 4
        && stages.iter().all(|s| {
            let seq = match s.stage.as_str() {
                "registered" => 1,
                "published" => 2,
                "claimed" => 3,
                "verified_complete" => 4,
                _ => return false,
            };
            let valid = seq > previous.0 && s.at > 0 && s.at >= previous.1 && s.at <= now + 5;
            previous = (seq, s.at);
            valid
        })
}

fn held(row: &models::StudyEntry) -> bool {
    let mut seen = BTreeSet::new();
    row.held_reasons.as_ref().is_none_or(|reasons| {
        reasons.iter().all(|r| {
            seen.insert(r)
                && matches!(
                    r.as_str(),
                    "approval_required"
                        | "program_required"
                        | "expired"
                        | "authority_unavailable"
                        | "budget_exhausted"
                        | "paused"
                        | "paused_production_health_guard"
                        | "route_to_local_node_only"
                        | "monitoring_24h_node_leases"
                        | "program_mismatch"
                        | "program_input_required"
                        | "missing_metadata"
                        | "metadata_mismatch"
                        | "release_required"
                        | "claimed_or_final"
                        | "resources"
                        | "failed"
                        | "unverified"
                        | "revoked"
                        | "cancelled"
                        | "withdrawn"
                        | "program_withdrawn"
                        | "not_enabled"
                        | "blocked_policy"
                        | "hosted_license_required"
                        | "hosted_evidence_required"
                )
        })
    })
}

fn reviews(row: &models::StudyEntry, now: i64) -> bool {
    let Some(items) = row.dispositions.as_deref().filter(|v| !v.is_empty()) else {
        return true;
    };
    let Some(progress) = opt(&row.progress) else {
        return false;
    };
    let Some(finding) = opt(&progress.matrix_finding) else {
        return false;
    };
    let mut seen = BTreeSet::new();
    row.state == "active"
        && progress.status == "complete"
        && items.len() <= finding.emitted_refs.len()
        && items.iter().all(|item| {
            let r = &item.object_ref;
            (1..=now + 5).contains(&item.reviewed_at)
                && item.reviewed_at == items[0].reviewed_at
                && matches!(
                    item.status.as_str(),
                    "pending_review"
                        | "adopted_to_validation"
                        | "rejected_counterexample"
                        | "deflated_below_threshold"
                )
                && seen.insert((&r.kind, &r.id, &r.version))
                && finding.emitted_refs.iter().any(|out| {
                    let version = match out.version.as_ref() {
                        models::PinnedVersion::Integer(v) => v.to_string(),
                        models::PinnedVersion::String(v) => v.clone(),
                    };
                    r.kind == out.kind
                        && r.id == out.id
                        && r.version == version
                        && r.digest == out.digest
                })
        })
}

pub(super) fn entry(row: &models::StudyEntry, schema: &str) -> bool {
    let now = chrono::Utc::now().timestamp();
    if !stages(row, now) || !held(row) || !reviews(row, now) {
        return false;
    }
    let Some(p) = opt(&row.progress) else {
        return true;
    };
    if schema != "colab-task.v1"
        && (opt(&p.frequency).is_some()
            || opt(&p.start_date).is_some()
            || opt(&p.end_date).is_some()
            || opt(&p.instrument_count).is_some()
            || p.source_coverage.is_some())
    {
        return false;
    }
    if schema != "research.v4" {
        return opt(&p.observed_trials).is_none()
            && opt(&p.active_venue_tier).is_none()
            && opt(&p.lease_expires_at).is_none()
            && opt(&p.total_shards).is_none()
            && opt(&p.completed_shards).is_none()
            && opt(&p.failed_shards).is_none();
    }
    true
}

pub(super) fn shards(p: &models::StudyProgress, req: &super::v4::V4Request) -> bool {
    let total = opt(&p.total_shards).copied();
    let done = opt(&p.completed_shards).copied();
    let failed = opt(&p.failed_shards).copied();
    let remaining = match (total, done, failed) {
        (None, None, None) => 0,
        (Some(t), Some(c), f)
            if t > 0
                && t <= req.matrix_mode.max_parallel_shards
                && c <= t
                && f.unwrap_or_default() <= t - c =>
        {
            if let Some(m) = opt(&p.matrix_finding)
                && (m.total_shards != t || m.completed_shards != c)
            {
                return false;
            }
            t - c - f.unwrap_or_default()
        }
        _ => return false,
    };
    match (opt(&p.active_venue_tier), opt(&p.lease_expires_at)) {
        (None, None) => true,
        (Some(tier), Some(&end)) => {
            let now = chrono::Utc::now().timestamp();
            p.status == "running"
                && remaining > 0
                && matches!(tier.as_str(), "CPU" | "T4" | "L4" | "A100" | "H100")
                && p.synced_at >= now - 300
                && end > now
                && end <= req.budget.expires_at
                && end <= p.synced_at.saturating_add(86400)
        }
        _ => false,
    }
}
