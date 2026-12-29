//! The cursor is opaque and tied to the original set of filters by Finance.
use super::*;
use crate::research::{evidence::research_label, lineage};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct List {
    pub schema: Option<String>,
    pub state: Option<String>,
    pub study_id: Option<String>,
    pub limit: Option<u16>,
    pub after: Option<String>,
}

pub(super) fn invalid() -> Response {
    api_error(
        StatusCode::BAD_REQUEST,
        "invalid_study_query",
        "Invalid study filter or cursor",
    )
}

fn study_id(value: &str) -> bool {
    research_label(value, 64) && !value.contains('.') && lineage::valid_source_slug(value)
}

impl List {
    pub fn valid(&self) -> bool {
        self.limit.is_none_or(|n| (1..=64).contains(&n))
            && self.after.as_deref().is_none_or(|s| hex(s, 64))
            && self.study_id.as_deref().is_none_or(study_id)
            && self.schema.as_deref().is_none_or(|s| {
                matches!(
                    s,
                    "research.v2" | "research.v3" | "research.v4" | "colab-task.v1"
                )
            })
            && self.state.as_deref().is_none_or(|s| {
                matches!(
                    s,
                    "active"
                        | "paused"
                        | "cancelled"
                        | "DISCOVERED"
                        | "CHECKING_DATA"
                        | "PULLING_DATABENTO"
                        | "PULLING_IBKR"
                        | "PULLING_THETADATA"
                        | "PULLING_BOTH"
                        | "SYNCING_CLOUD"
                        | "READY_FOR_COLAB"
                        | "RUNNING_COLAB"
                        | "COMPLETED"
                        | "BLOCKED"
                        | "FAILED"
                        | "CONFLICT"
                        | "CANCELLED"
                )
            })
    }

    pub fn matches(&self, row: &models::StudyEntry, schema: &str) -> bool {
        let plan = &row.plan;
        let id = opt_field(&row.study_id);
        let round = opt_field(&row.round_number);
        self.schema.as_deref().is_none_or(|s| s == schema)
            && self.state.as_ref().is_none_or(|s| s == &row.state)
            && self.study_id.as_ref().is_none_or(|s| Some(s) == id)
            && id.is_some() == round.is_some()
            && id.is_none_or(|s| study_id(s))
            && round.is_none_or(|n| (1..=999_999).contains(n))
            && opt_field(&row.title).is_none_or(|s| research_label(s, 160))
            && opt_field(&row.hypothesis_summary).is_none_or(|s| research_label(s, 512))
            && opt_field(&row.parent_plan_digest).is_none_or(|s| hex(s, 64) && *s != plan.digest)
            && opt_field(&row.object_ref).is_none_or(|r| {
                let mut expected = opt_field(&plan.request_id).map_or_else(
                    || plan.research_id.clone(),
                    |req| format!("plans/{}/{req}", plan.research_id),
                );
                if !lineage::valid_object_id(&expected) {
                    expected = format!("drive/{}", plan.digest)
                }
                lineage::valid_object_ref(r)
                    && r.kind == "study_plan"
                    && r.id == expected
                    && r.version == plan.version.to_string()
                    && r.digest == format!("sha256:{}", plan.digest)
            })
    }
}
