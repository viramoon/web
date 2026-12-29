//! The SDK binds references to immutable definitions. The current catalog
//! selection, readiness and the latest study page are outside those hashes.
use super::wire::sha;
use crate::research::valid_pinned_version;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use utoipa::ToSchema;

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct LabObjectRef {
    kind: String,
    id: String,
    version: String,
    /// sha256: followed by the full, lowercase SHA-256.
    digest: String,
}

pub(super) fn canonical_sha(mut value: Value) -> String {
    // lab_files.encode uses UTF-8, sorted keys, compact separators and a final newline.
    value.sort_all_objects();
    let mut h = Sha256::new();
    serde_json::to_writer(&mut h, &value).expect("serialize JSON evidence");
    h.update(b"\n");
    format!("{:x}", h.finalize())
}

impl LabObjectRef {
    pub(super) fn matches(&self, kind: &str, id: &str, version: &str, digest: &str) -> bool {
        self.kind == kind
            && self.id == id
            && self.version == version
            && valid_pinned_version(&self.version)
            && sha(digest)
            && self.digest.strip_prefix("sha256:") == Some(digest)
    }
}
