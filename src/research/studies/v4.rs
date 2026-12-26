//! Gateway validation and canonical verification for `research.v4` matrix and GPU study plans.
//! Preserves verbatim `content` transport while failing closed on floats, duplicate keys,
//! mutable versions, cross-window label leakage, or inconsistent shard/tier receipts.

use finance_client::models;
use rust_decimal::Decimal;
use serde::{Deserialize, Deserializer, Serialize, de};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
};

pub(super) const SCHEMA_V4: &str = "research.v4";
const RESULT_SCHEMA_V4: &str = "research-v4-result.v1";
pub(super) const MAX_V4_BYTES: usize = 65_536;
pub(super) const MAX_DOC_BYTES: usize = MAX_V4_BYTES + 4096;

const TASK_TYPES: &[&str] = &[
    "factor_mining",
    "factor_correlation",
    "deep_learning_factor",
    "factor_combination_search",
];
const EXECUTION_VENUES: &[&str] = &["local_worker", "research_node", "hosted_colab"];
const MATRIX_LAYOUTS: &[&str] = &[
    "panel_chunked",
    "time_major",
    "asset_major",
    "symmetric_tiles",
];
const COMPUTE_DTYPES: &[&str] = &["decimal_exact", "float64", "float32"];
const GPU_TIERS: &[&str] = &["T4", "L4", "A100", "H100"];

const OBJECT_KINDS: &[&str] = &[
    "dataset_bars",
    "dataset_options",
    "dataset_macro",
    "library_card",
    "library_source",
    "factor_definition",
    "factor_panel",
    "factor_corr_matrix",
    "study_plan",
    "study_run",
    "model_artifact",
    "strategy_template",
    "strategy_binding",
    "backtest_report",
];
const UNIVERSE_KINDS: &[&str] = &[
    "dataset_bars",
    "dataset_options",
    "dataset_macro",
    "library_card",
    "library_source",
];
const DATASET_KINDS: &[&str] = &["dataset_bars", "dataset_options", "dataset_macro"];
const FACTOR_KINDS: &[&str] = &["factor_definition", "factor_panel"];

const MUTABLE_VERSIONS: &[&str] = &[
    "latest", "current", "head", "main", "master", "trunk", "tip", "mutable", "draft", "unpinned",
    "default", "*",
];
const ALLOWED_ARCHITECTURES: &[&str] = &[
    "ridge_linear_v1",
    "elastic_net_v1",
    "mlp_tabular_v1",
    "tcn_sequence_v1",
    "gru_sequence_v1",
];
const ALLOWED_WEIGHTS_FORMATS: &[&str] = &["safetensors", "canonical_json_weights"];
const FORBIDDEN_UNSAFE_TOKENS: &[&str] = &[
    ".pkl",
    ".pickle",
    ".pt",
    ".pth",
    ".ckpt",
    ".joblib",
    ".dill",
    ".cloudpickle",
    ".marshal",
    ".pyc",
    ".py",
    ".so",
    "pickle",
    "joblib",
    "torch.load",
    "eval(",
    "exec(",
    "__import__",
];

#[derive(Clone, Debug)]
enum StrictJson {
    Null,
    Bool(bool),
    Int(i64),
    Uint(u64),
    Str(String),
    Array(Vec<Self>),
    Object(BTreeMap<String, Self>),
}

impl StrictJson {
    fn into_serde_value(self) -> serde_json::Value {
        match self {
            Self::Null => serde_json::Value::Null,
            Self::Bool(v) => serde_json::Value::Bool(v),
            Self::Int(v) => serde_json::Value::Number(v.into()),
            Self::Uint(v) => serde_json::Value::Number(v.into()),
            Self::Str(v) => serde_json::Value::String(v),
            Self::Array(items) => {
                serde_json::Value::Array(items.into_iter().map(Self::into_serde_value).collect())
            }
            Self::Object(map) => {
                let mut out = serde_json::Map::with_capacity(map.len());
                for (k, v) in map {
                    out.insert(k, v.into_serde_value());
                }
                serde_json::Value::Object(out)
            }
        }
    }
}

impl<'de> Deserialize<'de> for StrictJson {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct StrictVisitor;

        impl<'de> de::Visitor<'de> for StrictVisitor {
            type Value = StrictJson;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("canonical JSON value without floats or duplicate keys")
            }

            fn visit_bool<E: de::Error>(self, v: bool) -> Result<Self::Value, E> {
                Ok(StrictJson::Bool(v))
            }

            fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
                Ok(StrictJson::Int(v))
            }

            fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
                Ok(StrictJson::Uint(v))
            }

            fn visit_f64<E: de::Error>(self, _v: f64) -> Result<Self::Value, E> {
                Err(E::custom("floating-point JSON numbers are forbidden"))
            }

            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                if !v.is_ascii() || v.bytes().any(|b| b < 0x20 || b == 0x7f) {
                    return Err(E::custom("non-ASCII or control characters are forbidden"));
                }
                Ok(StrictJson::Str(v.to_owned()))
            }

            fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
                self.visit_str(&v)
            }

            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(StrictJson::Null)
            }

            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(StrictJson::Null)
            }

            fn visit_seq<A: de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut out = Vec::new();
                while let Some(elem) = seq.next_element::<StrictJson>()? {
                    out.push(elem);
                }
                Ok(StrictJson::Array(out))
            }

            fn visit_map<A: de::MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut out = BTreeMap::new();
                while let Some((key, val)) = map.next_entry::<String, StrictJson>()? {
                    if !key.is_ascii() || key.bytes().any(|b| b < 0x20 || b == 0x7f) {
                        return Err(de::Error::custom("non-ASCII JSON key"));
                    }
                    if out.insert(key, val).is_some() {
                        return Err(de::Error::custom("duplicate JSON key"));
                    }
                }
                Ok(StrictJson::Object(out))
            }
        }

        deserializer.deserialize_any(StrictVisitor)
    }
}

pub(super) fn is_v4_candidate(s: &str) -> bool {
    if s.len() > MAX_V4_BYTES || !s.trim_start().starts_with('{') {
        return false;
    }
    #[derive(Deserialize)]
    struct SchemaPeek {
        schema: Option<String>,
    }
    serde_json::from_str::<SchemaPeek>(s)
        .ok()
        .and_then(|p| p.schema)
        .is_some_and(|schema| schema == SCHEMA_V4)
}

fn parse_strict_object(s: &str, limit: usize) -> Option<serde_json::Value> {
    if s.len() > limit || !s.trim_start().starts_with('{') {
        return None;
    }
    let parsed: StrictJson = serde_json::from_str(s).ok()?;
    if !matches!(parsed, StrictJson::Object(_)) {
        return None;
    }
    Some(parsed.into_serde_value())
}

fn canonical_json_value(value: &serde_json::Value, out: &mut String) -> Option<()> {
    match value {
        serde_json::Value::Null => out.push_str("null"),
        serde_json::Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        serde_json::Value::Number(n) => {
            if n.is_f64() {
                return None;
            }
            out.push_str(&n.to_string());
        }
        serde_json::Value::String(s) => {
            if !s.is_ascii() || s.bytes().any(|b| b < 0x20 || b == 0x7f) {
                return None;
            }
            out.push_str(&serde_json::to_string(s).ok()?);
        }
        serde_json::Value::Array(items) => {
            out.push('[');
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                canonical_json_value(item, out)?;
            }
            out.push(']');
        }
        serde_json::Value::Object(map) => {
            let mut sorted: Vec<(&String, &serde_json::Value)> = map.iter().collect();
            sorted.sort_by(|a, b| a.0.cmp(b.0));
            out.push('{');
            for (idx, (k, v)) in sorted.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(k).ok()?);
                out.push(':');
                canonical_json_value(v, out)?;
            }
            out.push('}');
        }
    }
    Some(())
}

fn to_canonical_json<T: Serialize>(item: &T) -> Option<String> {
    let val = serde_json::to_value(item).ok()?;
    let mut out = String::new();
    canonical_json_value(&val, &mut out)?;
    Some(out)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub(super) enum PinnedVersion {
    Int(u32),
    Text(String),
}

impl PinnedVersion {
    fn key(&self) -> String {
        match self {
            Self::Int(v) => v.to_string(),
            Self::Text(s) => s.clone(),
        }
    }

    fn valid(&self) -> bool {
        match self {
            Self::Int(v) => (1..=i32::MAX as u32).contains(v),
            Self::Text(s) => valid_pinned_version_str(s),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CanonicalObjectRef {
    pub kind: String,
    pub id: String,
    pub version: PinnedVersion,
    pub digest: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(untagged)]
enum ObjectRefWire {
    Object(CanonicalObjectRef),
    Uri(String),
}

impl CanonicalObjectRef {
    fn parse_uri(uri: &str) -> Option<Self> {
        let rest = uri.strip_prefix("fertile://")?;
        let (left, digest) = rest.split_once('#')?;
        let (kind_and_id, ver_str) = left.split_once('@')?;
        let (kind, id) = kind_and_id.split_once('/')?;
        if ver_str.is_empty() {
            return None;
        }
        let version = if is_pos_int_digits(ver_str) {
            PinnedVersion::Int(ver_str.parse::<u32>().ok()?)
        } else {
            PinnedVersion::Text(ver_str.to_owned())
        };
        Some(Self {
            kind: kind.to_owned(),
            id: id.to_owned(),
            version,
            digest: digest.to_owned(),
        })
    }

    fn identity_slot(&self) -> (String, String, String) {
        (self.kind.clone(), self.id.clone(), self.version.key())
    }

    fn validate(&self, allowed_kinds: &[&str]) -> bool {
        OBJECT_KINDS.contains(&self.kind.as_str())
            && allowed_kinds.contains(&self.kind.as_str())
            && valid_object_id(&self.id)
            && !contains_holdout_token(&self.id)
            && self.version.valid()
            && valid_prefixed_sha256(&self.digest)
    }
}

fn validate_client_ref(item: &models::CanonicalObjectRef, allowed_kinds: &[&str]) -> bool {
    let ver_ok = match item.version.as_ref() {
        models::PinnedVersion::Integer(v) => (1..=i32::MAX as u32).contains(v),
        models::PinnedVersion::String(s) => valid_pinned_version_str(s),
    };
    OBJECT_KINDS.contains(&item.kind.as_str())
        && allowed_kinds.contains(&item.kind.as_str())
        && valid_object_id(&item.id)
        && !contains_holdout_token(&item.id)
        && ver_ok
        && valid_prefixed_sha256(&item.digest)
}

fn deserialize_ref<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<CanonicalObjectRef, D::Error> {
    match ObjectRefWire::deserialize(deserializer)? {
        ObjectRefWire::Object(obj) => Ok(obj),
        ObjectRefWire::Uri(uri) => CanonicalObjectRef::parse_uri(&uri)
            .ok_or_else(|| de::Error::custom("invalid ObjectRef URI")),
    }
}

fn deserialize_ref_vec<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<CanonicalObjectRef>, D::Error> {
    let wires = Vec::<ObjectRefWire>::deserialize(deserializer)?;
    let mut out = Vec::with_capacity(wires.len());
    for wire in wires {
        match wire {
            ObjectRefWire::Object(obj) => out.push(obj),
            ObjectRefWire::Uri(uri) => out.push(
                CanonicalObjectRef::parse_uri(&uri)
                    .ok_or_else(|| de::Error::custom("invalid ObjectRef URI"))?,
            ),
        }
    }
    Ok(out)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct WindowSpan {
    pub start_ns: String,
    pub end_ns: String,
    pub bars: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StudyWindowsV4 {
    pub train: WindowSpan,
    pub validation: WindowSpan,
    pub bar_interval_ns: String,
    pub label_horizon_bars: u32,
    pub purge_bars: u32,
    pub embargo_bars: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CostModelV4 {
    pub commission_bps: String,
    pub slippage_bps: String,
    pub borrow_bps_annual: String,
    pub min_trade_notional: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SearchSpaceV4 {
    pub method: String,
    pub seed: u32,
    pub trials: u32,
    pub batch_size: u32,
    pub param_grid: BTreeMap<String, Vec<String>>,
    pub architecture_id: Option<String>,
    pub weights_format: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ConstraintsV4 {
    pub long_only: bool,
    pub max_turnover: String,
    pub max_pairwise_corr: String,
    pub min_single_weight: String,
    pub max_single_weight: String,
    pub min_coverage_ratio: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ObjectiveV4 {
    pub primary_metric: String,
    pub direction: String,
    pub min_accept_threshold: String,
    pub weights: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct BudgetV4 {
    pub max_wall_seconds: u32,
    pub max_compute_units: String,
    pub max_attempts: u32,
    pub priority: u32,
    pub expires_at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct VerificationPolicyV4 {
    pub mode: String,
    pub abs_tol: String,
    pub rel_tol: String,
    pub spotcheck_fraction: String,
    pub deterministic_seed: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct MatrixModeV4 {
    pub layout: String,
    pub tensor_shape: [u32; 3],
    pub block_shape: [u32; 2],
    pub max_parallel_shards: u32,
    pub compute_dtype: String,
    pub verification_policy: VerificationPolicyV4,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct GpuPolicyV4 {
    pub estimated_vram_mb: u32,
    pub preferred_tiers: Vec<String>,
    pub allow_chunk_downsize: bool,
    pub min_block_shape: [u32; 2],
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct V4Request {
    pub schema: String,
    pub task_type: String,
    pub request_id: String,
    pub research_id: String,
    pub version: u32,
    pub as_of_ns: String,
    pub execution_venue: String,
    #[serde(deserialize_with = "deserialize_ref")]
    pub universe_ref: CanonicalObjectRef,
    #[serde(deserialize_with = "deserialize_ref_vec")]
    pub dataset_refs: Vec<CanonicalObjectRef>,
    #[serde(deserialize_with = "deserialize_ref_vec")]
    pub factor_refs: Vec<CanonicalObjectRef>,
    #[serde(deserialize_with = "deserialize_ref_vec")]
    pub corr_matrix_refs: Vec<CanonicalObjectRef>,
    #[serde(deserialize_with = "deserialize_ref_vec")]
    pub model_refs: Vec<CanonicalObjectRef>,
    pub windows: StudyWindowsV4,
    pub cost_model: CostModelV4,
    pub search_space: SearchSpaceV4,
    pub constraints: ConstraintsV4,
    pub objective: ObjectiveV4,
    pub budget: BudgetV4,
    pub matrix_mode: MatrixModeV4,
    pub compute: String,
    pub cpu_fallback: bool,
    pub gpu_policy: GpuPolicyV4,
}

fn parse_nanos(text: &str) -> Option<u64> {
    if text.is_empty() || (text.len() > 1 && text.starts_with('0')) {
        return None;
    }
    if !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse::<u64>().ok().filter(|v| *v <= i64::MAX as u64)
}

fn hash_ok(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn is_pos_int_digits(s: &str) -> bool {
    (1..=10).contains(&s.len())
        && !s.starts_with('0')
        && s.bytes().all(|b| b.is_ascii_digit())
        && s.parse::<u32>().is_ok_and(|n| n <= i32::MAX as u32)
}

fn valid_semver(s: &str) -> bool {
    let (core, pre) = s
        .split_once('-')
        .map_or((s, None), |(left, right)| (left, Some(right)));
    let parts: Vec<&str> = core.split('.').collect();
    if parts.len() != 3 || core == "0.0.0" {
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
        .all(|p| !p.is_empty() && p.len() <= 9 && p.bytes().all(|b| b.is_ascii_digit()))
}

fn valid_pinned_version_str(s: &str) -> bool {
    if s.is_empty() || s.len() > 64 {
        return false;
    }
    let lowered = s.trim().to_ascii_lowercase();
    if MUTABLE_VERSIONS.contains(&lowered.as_str())
        || lowered.contains("latest")
        || lowered.contains('*')
        || lowered.contains('^')
        || lowered.contains('~')
    {
        return false;
    }
    is_pos_int_digits(s) || valid_semver(s) || valid_revision_tag(s)
}

fn valid_prefixed_sha256(s: &str) -> bool {
    s.strip_prefix("sha256:").is_some_and(hash_ok)
}

fn valid_object_id(s: &str) -> bool {
    if s.is_empty() || s.len() > 255 {
        return false;
    }
    let segments: Vec<&str> = s.split('/').collect();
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

fn contains_holdout_token(id: &str) -> bool {
    id.split(['/', '_', '-', '.'])
        .any(|tok| tok.eq_ignore_ascii_case("holdout"))
}

fn valid_research_id(s: &str) -> bool {
    let bytes = s.as_bytes();
    (1..=48).contains(&bytes.len())
        && bytes[0].is_ascii_lowercase()
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

fn valid_request_id(s: &str) -> bool {
    let bytes = s.as_bytes();
    (1..=64).contains(&bytes.len())
        && bytes[0].is_ascii_lowercase()
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(*b, b'-' | b'_'))
}

fn valid_ident_key(s: &str) -> bool {
    let bytes = s.as_bytes();
    (1..=64).contains(&bytes.len())
        && bytes[0].is_ascii_lowercase()
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_')
}

fn parse_exact_decimal(text: &str, signed: bool) -> Option<Decimal> {
    if text.is_empty() || text.len() > 36 {
        return None;
    }
    let unsigned = if let Some(rest) = text.strip_prefix('-') {
        if !signed {
            return None;
        }
        rest
    } else {
        if text.starts_with('+') {
            return None;
        }
        text
    };
    let (whole, frac) = match unsigned.split_once('.') {
        Some((w, f)) => {
            if f.is_empty() || f.len() > 16 {
                return None;
            }
            (w, f)
        }
        None => (unsigned, ""),
    };
    if whole.is_empty()
        || whole.len() > 18
        || (whole.len() > 1 && whole.starts_with('0'))
        || !whole
            .bytes()
            .chain(frac.bytes())
            .all(|b| b.is_ascii_digit())
    {
        return None;
    }
    if text.starts_with('-') && whole.bytes().all(|b| b == b'0') && frac.bytes().all(|b| b == b'0')
    {
        return None;
    }
    Decimal::from_str_exact(text).ok()
}

fn has_unsafe_token(s: &str) -> bool {
    let lowered = s.to_ascii_lowercase();
    FORBIDDEN_UNSAFE_TOKENS
        .iter()
        .any(|tok| lowered.contains(tok))
}

impl V4Request {
    pub(super) fn is_synthetic(&self) -> bool {
        self.universe_ref.id.starts_with("synthetic/")
            && self
                .dataset_refs
                .iter()
                .all(|r| r.id.starts_with("synthetic/"))
    }

    fn validate_refs(&self) -> bool {
        if !self.universe_ref.validate(UNIVERSE_KINDS)
            || self.dataset_refs.len() > 64
            || self.factor_refs.len() > 256
            || self.corr_matrix_refs.len() > 16
            || self.model_refs.len() > 16
            || !self.dataset_refs.iter().all(|r| r.validate(DATASET_KINDS))
            || !self.factor_refs.iter().all(|r| r.validate(FACTOR_KINDS))
            || !self
                .corr_matrix_refs
                .iter()
                .all(|r| r.validate(&["factor_corr_matrix"]))
            || !self
                .model_refs
                .iter()
                .all(|r| r.validate(&["model_artifact"]))
        {
            return false;
        }

        let mut slots: BTreeMap<(String, String, String), String> = BTreeMap::new();
        for item in std::iter::once(&self.universe_ref)
            .chain(&self.dataset_refs)
            .chain(&self.factor_refs)
            .chain(&self.corr_matrix_refs)
            .chain(&self.model_refs)
        {
            let slot = item.identity_slot();
            if let Some(prev) = slots.get(&slot) {
                if prev != &item.digest {
                    return false;
                }
            } else {
                slots.insert(slot, item.digest.clone());
            }
        }

        match self.task_type.as_str() {
            "factor_mining" => !self.dataset_refs.is_empty(),
            "factor_correlation" => {
                self.factor_refs.len() >= 2
                    || (!self.factor_refs.is_empty() && self.corr_matrix_refs.len() == 1)
            }
            "deep_learning_factor" => !self.dataset_refs.is_empty() || !self.factor_refs.is_empty(),
            "factor_combination_search" => {
                self.factor_refs.len() >= 2
                    && (!self.corr_matrix_refs.is_empty() || !self.dataset_refs.is_empty())
            }
            _ => false,
        }
    }

    fn validate_windows_and_matrix(&self, cutoff_ns: u64) -> bool {
        let w = &self.windows;
        let (Some(tr_start), Some(tr_end), Some(va_start), Some(va_end), Some(bar_ns)) = (
            parse_nanos(&w.train.start_ns),
            parse_nanos(&w.train.end_ns),
            parse_nanos(&w.validation.start_ns),
            parse_nanos(&w.validation.end_ns),
            parse_nanos(&w.bar_interval_ns),
        ) else {
            return false;
        };
        if !(60_000_000_000..=31_622_400_000_000_000).contains(&bar_ns)
            || !(5..=1_000_000).contains(&w.train.bars)
            || !(3..=1_000_000).contains(&w.validation.bars)
            || tr_start == 0
            || tr_start >= tr_end
            || va_start >= va_end
            || va_end > cutoff_ns
            || w.label_horizon_bars > 10_000
            || w.purge_bars > 10_000
            || w.embargo_bars > 10_000
            || (self.task_type != "factor_correlation" && w.label_horizon_bars == 0)
            || w.purge_bars < w.label_horizon_bars
        {
            return false;
        }
        let required_gap_bars = u128::from(w.purge_bars) + u128::from(w.embargo_bars);
        let min_va_start = u128::from(tr_end) + required_gap_bars * u128::from(bar_ns);
        if u128::from(va_start) < min_va_start {
            return false;
        }

        let m = &self.matrix_mode;
        let [t, n, f] = m.tensor_shape;
        let [b_rows, b_cols] = m.block_shape;
        if !MATRIX_LAYOUTS.contains(&m.layout.as_str())
            || !COMPUTE_DTYPES.contains(&m.compute_dtype.as_str())
            || !(1..=1_000_000).contains(&t)
            || !(1..=100_000).contains(&n)
            || !(1..=100_000).contains(&f)
            || !(1..=65_536).contains(&b_rows)
            || !(1..=65_536).contains(&b_cols)
            || !(1..=32).contains(&m.max_parallel_shards)
        {
            return false;
        }
        let min_total_bars = u64::from(w.train.bars)
            + u64::from(w.purge_bars)
            + u64::from(w.embargo_bars)
            + u64::from(w.validation.bars);
        if u64::from(t) < min_total_bars {
            return false;
        }
        if m.layout == "symmetric_tiles" {
            if b_rows != b_cols || b_rows > f {
                return false;
            }
        } else if b_rows > t || b_cols > n.max(f) {
            return false;
        }

        let vp = &m.verification_policy;
        if vp.deterministic_seed > i32::MAX as u32 {
            return false;
        }
        let (Some(abs_tol), Some(rel_tol), Some(frac)) = (
            parse_exact_decimal(&vp.abs_tol, false),
            parse_exact_decimal(&vp.rel_tol, false),
            parse_exact_decimal(&vp.spotcheck_fraction, false),
        ) else {
            return false;
        };
        match vp.mode.as_str() {
            "exact_decimal" => {
                m.compute_dtype == "decimal_exact"
                    && abs_tol.is_zero()
                    && rel_tol.is_zero()
                    && frac == Decimal::ONE
            }
            "seeded_cpu_spotcheck" => {
                let max_abs = Decimal::new(1, 2);
                let max_rel = Decimal::new(5, 2);
                abs_tol > Decimal::ZERO
                    && abs_tol <= max_abs
                    && rel_tol > Decimal::ZERO
                    && rel_tol <= max_rel
                    && frac > Decimal::ZERO
                    && frac <= Decimal::ONE
            }
            _ => false,
        }
    }

    fn validate_economics_and_search(&self) -> bool {
        let cm = &self.cost_model;
        let (Some(comm), Some(slip), Some(borrow), Some(min_notional)) = (
            parse_exact_decimal(&cm.commission_bps, false),
            parse_exact_decimal(&cm.slippage_bps, false),
            parse_exact_decimal(&cm.borrow_bps_annual, false),
            parse_exact_decimal(&cm.min_trade_notional, false),
        ) else {
            return false;
        };
        if comm > Decimal::from(1_000)
            || slip > Decimal::from(1_000)
            || borrow > Decimal::from(10_000)
            || min_notional > Decimal::from(1_000_000_000)
        {
            return false;
        }

        let ss = &self.search_space;
        if !matches!(
            ss.method.as_str(),
            "grid" | "random" | "sobol" | "bayes" | "coordinate_descent" | "adamw_deterministic"
        ) || ss.seed > i32::MAX as u32
            || !(1..=4_096).contains(&ss.trials)
            || !(1..=ss.trials).contains(&ss.batch_size)
            || !(1..=32).contains(&ss.param_grid.len())
            || !ss.param_grid.iter().all(|(k, vals)| {
                valid_ident_key(k)
                    && (1..=64).contains(&vals.len())
                    && vals
                        .iter()
                        .all(|v| !v.is_empty() && v.len() <= 128 && !has_unsafe_token(v))
            })
        {
            return false;
        }
        if self.task_type == "deep_learning_factor" {
            if !ss
                .architecture_id
                .as_deref()
                .is_some_and(|a| ALLOWED_ARCHITECTURES.contains(&a))
                || !ss
                    .weights_format
                    .as_deref()
                    .is_some_and(|w| ALLOWED_WEIGHTS_FORMATS.contains(&w))
            {
                return false;
            }
        } else if ss
            .architecture_id
            .as_deref()
            .is_some_and(|a| !ALLOWED_ARCHITECTURES.contains(&a))
            || ss
                .weights_format
                .as_deref()
                .is_some_and(|w| !ALLOWED_WEIGHTS_FORMATS.contains(&w))
        {
            return false;
        }

        let c = &self.constraints;
        let (Some(turnover), Some(corr), Some(min_w), Some(max_w), Some(cov)) = (
            parse_exact_decimal(&c.max_turnover, false),
            parse_exact_decimal(&c.max_pairwise_corr, false),
            parse_exact_decimal(&c.min_single_weight, true),
            parse_exact_decimal(&c.max_single_weight, false),
            parse_exact_decimal(&c.min_coverage_ratio, false),
        ) else {
            return false;
        };
        if turnover <= Decimal::ZERO
            || turnover > Decimal::from(100)
            || corr <= Decimal::ZERO
            || corr > Decimal::ONE
            || min_w < -Decimal::ONE
            || min_w > Decimal::ONE
            || (c.long_only && min_w < Decimal::ZERO)
            || max_w <= Decimal::ZERO
            || max_w > Decimal::ONE
            || min_w > max_w
            || cov <= Decimal::ZERO
            || cov > Decimal::ONE
        {
            return false;
        }

        let obj = &self.objective;
        let single_asset = self.matrix_mode.tensor_shape[1] == 1;
        if !matches!(
            obj.primary_metric.as_str(),
            "rank_ic"
                | "ic_ir"
                | "net_sharpe"
                | "net_return"
                | "matrix_reconstruction"
                | "validation_huber_loss"
        ) || (single_asset && matches!(obj.primary_metric.as_str(), "rank_ic" | "ic_ir"))
            || !matches!(obj.direction.as_str(), "maximize" | "minimize")
            || parse_exact_decimal(&obj.min_accept_threshold, true).is_none()
            || !(1..=16).contains(&obj.weights.len())
        {
            return false;
        }
        let mut has_nonzero = false;
        for (k, v) in &obj.weights {
            if !valid_ident_key(k) {
                return false;
            }
            let Some(w) = parse_exact_decimal(v, true) else {
                return false;
            };
            if !w.is_zero() {
                has_nonzero = true;
            }
        }
        has_nonzero
    }

    fn validate_compute_and_budget(&self, cutoff_ns: u64) -> bool {
        let b = &self.budget;
        let Some(max_cu) = parse_exact_decimal(&b.max_compute_units, false) else {
            return false;
        };
        if !(30..=86_400).contains(&b.max_wall_seconds)
            || max_cu <= Decimal::ZERO
            || max_cu > Decimal::from(100_000)
            || !(1..=128).contains(&b.max_attempts)
            || b.priority > 9
            || !(1..=1_i64 << 40).contains(&b.expires_at)
            || u128::from(cutoff_ns) > b.expires_at as u128 * 1_000_000_000
        {
            return false;
        }

        if !matches!(
            self.compute.as_str(),
            "cpu" | "data_local" | "prefer_gpu" | "gpu_only"
        ) || (self.cpu_fallback && self.compute != "prefer_gpu")
        {
            return false;
        }

        let gp = &self.gpu_policy;
        let [b_rows, b_cols] = self.matrix_mode.block_shape;
        let [min_rows, min_cols] = gp.min_block_shape;
        if min_rows == 0
            || min_cols == 0
            || min_rows > b_rows
            || min_cols > b_cols
            || (!gp.allow_chunk_downsize && gp.min_block_shape != self.matrix_mode.block_shape)
            || (self.matrix_mode.layout == "symmetric_tiles" && min_rows != min_cols)
        {
            return false;
        }

        match self.compute.as_str() {
            "cpu" | "data_local" => {
                gp.estimated_vram_mb == 0
                    && gp.preferred_tiers.is_empty()
                    && !gp.allow_chunk_downsize
            }
            "prefer_gpu" | "gpu_only" => {
                let mut seen = BTreeSet::new();
                (128..=655_360).contains(&gp.estimated_vram_mb)
                    && (1..=4).contains(&gp.preferred_tiers.len())
                    && gp
                        .preferred_tiers
                        .iter()
                        .all(|t| GPU_TIERS.contains(&t.as_str()) && seen.insert(t.as_str()))
            }
            _ => false,
        }
    }

    pub(super) fn validate(&self) -> bool {
        if self.schema != SCHEMA_V4
            || !TASK_TYPES.contains(&self.task_type.as_str())
            || !valid_request_id(&self.request_id)
            || !valid_research_id(&self.research_id)
            || !(1..=1_000_000).contains(&self.version)
            || !EXECUTION_VENUES.contains(&self.execution_venue.as_str())
        {
            return false;
        }
        let Some(cutoff_ns) = parse_nanos(&self.as_of_ns).filter(|&v| v > 0) else {
            return false;
        };
        self.validate_refs()
            && self.validate_windows_and_matrix(cutoff_ns)
            && self.validate_economics_and_search()
            && self.validate_compute_and_budget(cutoff_ns)
    }
}

pub(super) fn compile_canonical(s: &str) -> Option<(V4Request, String)> {
    let val = parse_strict_object(s, MAX_V4_BYTES)?;
    let req: V4Request = serde_json::from_value(val).ok()?;
    if !req.validate() {
        return None;
    }
    let canonical = to_canonical_json(&req)?;
    (canonical.len() <= MAX_V4_BYTES).then_some((req, canonical))
}

fn opt<T>(v: &Option<Option<T>>) -> Option<&T> {
    v.as_ref().and_then(Option::as_ref)
}

fn valid_matrix_finding(mf: &models::MatrixFinding, r: &V4Request, expected_digest: &str) -> bool {
    if mf.schema != RESULT_SCHEMA_V4
        || mf.task_type != r.task_type
        || mf.request_digest != expected_digest
        || mf.total_shards == 0
        || mf.total_shards > r.matrix_mode.max_parallel_shards
        || mf.completed_shards != mf.total_shards
        || mf.verification_mode != r.matrix_mode.verification_policy.mode
        || !mf.verification_passed
        || mf.primary_metric_name != r.objective.primary_metric
        || parse_exact_decimal(&mf.primary_metric_value, true).is_none()
        || mf.emitted_refs.is_empty()
        || mf.emitted_refs.len() > 64
        || !mf
            .emitted_refs
            .iter()
            .all(|item| validate_client_ref(item, OBJECT_KINDS))
        || mf.wall_seconds == 0
        || mf.wall_seconds > r.budget.max_wall_seconds
        || !valid_ident_key(&mf.degradation_reason)
        || !matches!(
            mf.execution_verification.as_str(),
            "hardware_verified" | "simulated_verification" | "cpu_exact"
        )
    {
        return false;
    }
    if r.matrix_mode.tensor_shape[1] == 1 && opt(&mf.rank_ic).is_some() {
        return false;
    }
    if let Some(ic) = opt(&mf.rank_ic) {
        let Some(val) = parse_exact_decimal(ic, true) else {
            return false;
        };
        if val.abs() > Decimal::ONE {
            return false;
        }
    }
    if let Some(ret) = opt(&mf.net_return)
        && parse_exact_decimal(ret, true).is_none()
    {
        return false;
    }
    if let Some(turn) = opt(&mf.turnover)
        && parse_exact_decimal(turn, false).is_none()
    {
        return false;
    }

    let (Some(abs_err), Some(rel_err), Some(abs_tol), Some(rel_tol), Some(cu), Some(max_cu)) = (
        parse_exact_decimal(&mf.max_abs_error, false),
        parse_exact_decimal(&mf.max_rel_error, false),
        parse_exact_decimal(&r.matrix_mode.verification_policy.abs_tol, false),
        parse_exact_decimal(&r.matrix_mode.verification_policy.rel_tol, false),
        parse_exact_decimal(&mf.compute_units_charged, false),
        parse_exact_decimal(&r.budget.max_compute_units, false),
    ) else {
        return false;
    };
    if abs_err > abs_tol || rel_err > rel_tol || cu > max_cu {
        return false;
    }

    match mf.allocated_tier.as_str() {
        "CPU" => {
            matches!(r.compute.as_str(), "cpu" | "data_local")
                || (r.compute == "prefer_gpu" && r.cpu_fallback)
        }
        tier if GPU_TIERS.contains(&tier) => {
            matches!(r.compute.as_str(), "prefer_gpu" | "gpu_only") && mf.peak_vram_mb > 0
        }
        _ => false,
    }
}

pub(super) fn valid_summary(
    p: &models::StudyProgress,
    r: &V4Request,
    expected_digest: &str,
) -> bool {
    if opt(&p.finding).is_some() || opt(&p.event_finding).is_some() || opt(&p.event_gaps).is_some()
    {
        return false;
    }
    let completed = p.status == "complete";
    let synthetic = r.is_synthetic();
    let permission_ok = p.permission == "unknown"
        || (p.permission == "generated" && synthetic)
        || (matches!(p.permission.as_str(), "policy_derived" | "report_approved") && !synthetic);
    if !permission_ok || (completed && p.permission == "unknown") {
        return false;
    }

    if completed {
        let Some(mf) = opt(&p.matrix_finding) else {
            return false;
        };
        if !hash_ok(&p.report)
            || p.reason != "none"
            || !p.pending.is_empty()
            || p.accepted.len() != r.search_space.trials as usize
            || p.attempts < r.search_space.trials
            || p.conflicts != 0
            || !valid_matrix_finding(mf, r, expected_digest)
            || if synthetic {
                p.verdict != "simulation"
            } else {
                !matches!(
                    p.verdict.as_str(),
                    "inconclusive" | "rejected" | "candidate_verified"
                )
            }
        {
            return false;
        }
    } else if p.verdict != "unknown" || !p.report.is_empty() || opt(&p.matrix_finding).is_some() {
        return false;
    }

    let mut seen_trials = BTreeSet::new();
    p.synced_at > 0
        && p.synced_at <= chrono::Utc::now().timestamp() + 60
        && p.sessions.len() <= 64
        && p.sessions.iter().all(|s| {
            s.accepted <= s.attempts
                && s.attempts <= p.attempts
                && s.session.len() == 12
                && s.session.bytes().all(|b| b.is_ascii_hexdigit())
                && matches!(s.capability.as_str(), "cpu" | "gpu")
                && matches!(
                    s.availability.as_str(),
                    "ready" | "busy" | "protected" | "incompatible"
                )
        })
        && p.accepted
            .iter()
            .chain(&p.pending)
            .all(|n| (1..=r.search_space.trials).contains(n) && seen_trials.insert(*n))
        && p.accepted.len() <= r.search_space.trials as usize
        && matches!(
            p.status.as_str(),
            "queued"
                | "running"
                | "paused"
                | "cancelled"
                | "blocked"
                | "complete"
                | "review"
                | "expired"
        )
        && matches!(
            p.reason.as_str(),
            "none"
                | "budget"
                | "ownership"
                | "expired"
                | "cancelled"
                | "paused"
                | "permission"
                | "resources"
                | "incompatible"
                | "lease"
                | "conflict"
                | "input"
                | "no_score"
                | "holdout"
                | "offline"
                | "unverified"
                | "divergence"
                | "failed"
        )
        && u64::from(p.attempts)
            >= p.accepted.len() as u64 + u64::from(p.duplicates) + u64::from(p.failures)
        && matches!(
            p.resource_trend.as_str(),
            "unknown" | "rising" | "stable" | "falling"
        )
        && matches!(
            p.coverage.as_str(),
            "unknown" | "ready" | "review" | "blocked"
        )
        && matches!(p.paper.as_str(), "unknown" | "matched" | "review")
}
