//! Validate the private v2 catalog without consulting remote services or executing source material.
use super::*;
use crate::research::study_scope::{self, StudyScope};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{collections::HashMap, io::ErrorKind, os::unix::fs::MetadataExt, path::Path};

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(super) enum RefreshFailure {
    SourceChanged,
    SourceUnavailable,
    InvalidExport,
    RevisionConflict,
    OverlappingRanges,
    DuplicateSource,
    HistoryCorrupt,
    PublicationFailed,
    LimitExceeded,
    VersionMissing,
    UseRollback,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Marker {
    reason: RefreshFailure,
}

// A missing marker is normal. Withdrawal, missing permission, unrecognized
// states, links and malformed markers all fail closed before opening the file.
pub(super) fn read_failure(path: &Path) -> Option<Option<RefreshFailure>> {
    let mut location = path.as_os_str().to_owned();
    location.push(".status");
    let location = Path::new(&location);
    match location.symlink_metadata() {
        Err(e) if e.kind() == ErrorKind::NotFound => Some(None),
        Ok(_) => {
            let bytes = private_bytes(location, 1024)?;
            Some(Some(serde_json::from_slice::<Marker>(&bytes).ok()?.reason))
        }
        _ => None,
    }
}

// Managed files belong to a single non-public directory. Legacy v1 imports
// retain their documented read behavior.
fn private_location(path: &Path, file: &std::fs::Metadata) -> Option<()> {
    let parent = path.parent()?;
    let root = parent.symlink_metadata().ok()?;
    (parent.canonicalize().ok()? == parent
        && root.is_dir()
        && root.mode() & 0o7777 == 0o700
        && file.is_file()
        && file.mode() & 0o7777 == 0o600
        && root.uid() == file.uid()
        && file.uid() == rustix::process::geteuid().as_raw()
        && file.nlink() == 1)
        .then_some(())
}

fn private_bytes(path: &Path, limit: u64) -> Option<Vec<u8>> {
    let (bytes, metadata) = read_snapshot_bytes(path, limit)?;
    private_location(path, &metadata)?;
    Some(bytes)
}

fn absent(path: &Path) -> bool {
    path.symlink_metadata()
        .is_err_and(|e| e.kind() == ErrorKind::NotFound)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Publication {
    schema: String,
    current: String,
    valid_until: DateTime<Utc>,
    snapshot_sha256: String,
    index_sha256: String,
    archive_sha256: String,
}

#[derive(Deserialize)]
struct Catalog {
    schema: String,
    current: String,
    snapshot_sha256: String,
    valid_until: DateTime<Utc>,
    files: HashMap<String, String>,
    #[serde(default)]
    derivable: Vec<String>,
}

fn checked_bytes(path: &Path, checksum: &str) -> Option<Vec<u8>> {
    let bytes = private_bytes(path, LIMIT)?;
    (format!("{:x}", Sha256::digest(&bytes)) == checksum).then_some(bytes)
}

/// A stale warning is never authority to read. The publisher removes the
/// positive receipt before processing any policy change, even a failed one.
pub(super) fn read_publication(path: &Path) -> Option<(ResearchLibrary, Vec<String>)> {
    let root = path.with_added_extension("versions");
    let receipt = path.with_added_extension("readable");
    if absent(&root) && absent(&receipt) {
        let (bytes, _) = read_snapshot_bytes(path, LIMIT)?;
        let legacy: ResearchLibrary = serde_json::from_slice(&bytes).ok()?;
        return (legacy.version == 1).then_some((legacy, Vec::new()));
    }
    if !absent(&root.join("withdrawal.json")) || !absent(&root.join("next.json")) {
        return None;
    }
    let record: Publication = serde_json::from_slice(&private_bytes(&receipt, 1024)?).ok()?;
    if record.schema != "library-readable.v1"
        || !sha256(&record.current)
        || record.valid_until <= Utc::now()
    {
        return None;
    }
    let index: Catalog = serde_json::from_slice(&checked_bytes(
        &root.join("index.json"),
        &record.index_sha256,
    )?)
    .ok()?;
    if index.schema != "library-history.v1"
        || index.current != record.current
        || index.snapshot_sha256 != record.snapshot_sha256
        || index.valid_until != record.valid_until
        || index.files.get(&index.current)? != &record.archive_sha256
        || index.derivable.len() > 100
        || !index.derivable.windows(2).all(|v| v[0] < v[1])
        || !index.derivable.iter().all(|scope| sha256(scope))
    {
        return None;
    }
    checked_bytes(
        &root.join(format!("{}.json", record.current)),
        &record.archive_sha256,
    )?;
    let library: ResearchLibrary =
        serde_json::from_slice(&checked_bytes(path, &record.snapshot_sha256)?).ok()?;
    (library.version == 2 && library.valid_until == Some(record.valid_until))
        .then_some((library, index.derivable))
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum SourceRole {
    Body,
    Data,
    Guide,
    View,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum ColumnKind {
    Text,
    Identifier,
    Decimal,
    Percent,
    Date,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct LibraryColumn {
    name: String,
    label: String,
    kind: ColumnKind,
    unit: String,
    zone: String,
    missing: Vec<String>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct LibrarySource {
    entry_id: String,
    scope: String,
    role: SourceRole,
    revision: String,
    cutoff_ns: String,
    export_sha256: String,
    locator: String,
    columns: Vec<LibraryColumn>,
    digest: String,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct LibraryCard {
    research_id: String,
    version: u32,
    template: String,
    as_of_ns: String,
    documents: Vec<String>,
    tables: Vec<String>,
    hypothesis: String,
    formula: String,
    baseline: String,
    cost_bps: String,
    counterexamples: Vec<String>,
    data_gaps: Vec<String>,
    status: String,
    calendar: String,
    cutoffs: String,
    freeze_rule: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    study_scope: Option<StudyScope>,
    // Computed on read. A file cannot grant itself study access.
    #[serde(skip_serializing_if = "Option::is_none")]
    study_ready: Option<bool>,
    card_digest: String,
}

impl LibrarySource {
    pub(super) fn matches_filter(&self, entry_id: Option<&str>, q_lower: Option<&str>) -> bool {
        entry_id.is_none_or(|id| self.entry_id == id)
            && q_lower.is_none_or(|q| {
                self.entry_id.to_ascii_lowercase().contains(q)
                    || self.scope.to_ascii_lowercase().contains(q)
                    || self.locator.to_ascii_lowercase().contains(q)
            })
    }
}

impl LibraryCard {
    pub(super) fn matches_filter(
        &self,
        research_id: Option<&str>,
        template: Option<&str>,
        status: Option<&str>,
        study_ready: Option<bool>,
        entry_id: Option<&str>,
        q_lower: Option<&str>,
    ) -> bool {
        research_id.is_none_or(|id| self.research_id == id)
            && template.is_none_or(|t| self.template == t)
            && status.is_none_or(|st| self.status == st)
            && study_ready.is_none_or(|ready| self.study_ready.unwrap_or(false) == ready)
            && entry_id.is_none_or(|eid| {
                self.documents.iter().any(|d| d == eid) || self.tables.iter().any(|t| t == eid)
            })
            && q_lower.is_none_or(|q| {
                self.research_id.to_ascii_lowercase().contains(q)
                    || self.template.to_ascii_lowercase().contains(q)
                    || self.hypothesis.to_ascii_lowercase().contains(q)
                    || self.formula.to_ascii_lowercase().contains(q)
            })
    }
}

fn sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}

fn ns(value: &str) -> Option<i64> {
    if value.starts_with('0') || !value.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    value.parse().ok()
}

// Match the offline compiler's UTF-8, sorted, compact JSON. Neither timestamp
// nor display licence renewal changes the identity of an existing research card.
fn fingerprint(record: &impl Serialize, field: &str, evidence: &impl Serialize) -> Option<String> {
    let mut value = serde_json::to_value((record, evidence)).ok()?;
    value[0].as_object_mut()?.remove(field)?;
    value.sort_all_objects();
    Some(format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&value).ok()?)
    ))
}

fn valid_cost(value: &str) -> bool {
    let (whole, fraction) = value.split_once('.').unwrap_or((value, ""));
    !value.ends_with('.')
        && !whole.is_empty()
        && (whole == "0" || !whole.starts_with('0'))
        && whole
            .bytes()
            .chain(fraction.bytes())
            .all(|n| n.is_ascii_digit())
        && fraction.len() <= 16
        && rust_decimal::Decimal::from_str_exact(value)
            .is_ok_and(|cost| cost <= rust_decimal::Decimal::from(1000))
}

fn described(value: &str, max: usize) -> bool {
    !value.trim().is_empty() && text(value, max)
}

impl LibraryColumn {
    fn valid_zone(&self) -> bool {
        match self.zone.as_str() {
            "" => !matches!(self.kind, ColumnKind::Date),
            "UTC" | "Etc/UTC" => true,
            zone => {
                matches!(
                    zone.split_once('/').map(|(area, _)| area),
                    Some(
                        "Africa"
                            | "America"
                            | "Antarctica"
                            | "Arctic"
                            | "Asia"
                            | "Atlantic"
                            | "Australia"
                            | "Europe"
                            | "Indian"
                            | "Pacific"
                    )
                ) && zone.parse::<chrono_tz::Tz>().is_ok()
            }
        }
    }

    fn valid_missing(&self, token: &str) -> bool {
        if !text(token, 64) {
            return false;
        }
        if !matches!(self.kind, ColumnKind::Decimal | ColumnKind::Percent) {
            return true;
        }
        let raw = token.trim();
        let raw = raw.strip_suffix('%').unwrap_or(raw);
        let raw = raw.strip_prefix(['-', '+']).unwrap_or(raw);
        let (whole, fraction) = raw.split_once('.').unwrap_or((raw, ""));
        let mut parts = whole.split(',');
        let integer = parts.next().unwrap_or("");
        integer.is_empty()
            || !integer.bytes().all(|b| b == b'0')
            || !parts.all(|group| group == "000")
            || raw.ends_with('.')
            || !fraction.bytes().all(|b| b == b'0')
    }

    fn valid(&self, name: &str) -> bool {
        self.name == name
            && label(&self.label)
            && described(&self.unit, 64)
            && (!matches!(self.kind, ColumnKind::Percent) || self.unit == "%")
            && text(&self.zone, 64)
            && self.valid_zone()
            && self.missing.len() <= 12
            && self.missing.iter().all(|s| self.valid_missing(s))
            && self.missing.iter().collect::<HashSet<_>>().len() == self.missing.len()
    }
}

impl LibraryCard {
    fn valid(&self, sources: &HashMap<&str, &LibrarySource>) -> Option<()> {
        let id = &self.research_id;
        let cutoff = ns(&self.as_of_ns)?;
        if !(1..=48).contains(&id.len())
            || !id.as_bytes()[0].is_ascii_lowercase()
            || !id
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            || !(1..=1_000_000).contains(&self.version)
            || !study_scope::template(&self.template)
            || self.study_ready.is_some()
            || self
                .study_scope
                .as_ref()
                .is_some_and(|s| !s.approved(&self.template, &self.baseline))
            || !matches!(
                self.status.as_str(),
                "historical" | "awaiting_data" | "refuted"
            )
            || self.status == "awaiting_data" && self.data_gaps.is_empty()
            || self.counterexamples.is_empty()
            || !valid_cost(&self.cost_bps)
            || ![
                &self.hypothesis,
                &self.formula,
                &self.baseline,
                &self.calendar,
                &self.cutoffs,
                &self.freeze_rule,
            ]
            .iter()
            .all(|v| described(v, 2048))
            || ![&self.counterexamples, &self.data_gaps]
                .iter()
                .all(|items| items.len() <= 48 && items.iter().all(|v| described(v, 1024)))
        {
            return None;
        }
        let mut used = HashSet::new();
        let mut digests = Vec::new();
        for (entries, docs) in [(&self.documents, true), (&self.tables, false)] {
            if !(1..=100).contains(&entries.len()) {
                return None;
            }
            for entry in entries {
                let source = sources.get(entry.as_str())?;
                if !used.insert(entry)
                    || matches!(source.role, SourceRole::Body) != docs
                    || ns(&source.cutoff_ns)? > cutoff
                {
                    return None;
                }
                digests.push(&source.digest);
            }
        }
        (fingerprint(self, "card_digest", &digests)? == self.card_digest).then_some(())
    }
}

impl ResearchLibrary {
    /// Only data tables are derivative inputs. A guide, duplicate view or
    /// prose document can support a hypothesis but cannot stand in for data.
    pub(super) fn bind_permissions(&mut self, derivable: &[String]) {
        let (Some(cards), Some(sources)) = (&mut self.cards, &self.sources) else {
            return;
        };
        let data: HashMap<_, _> = sources
            .iter()
            .filter(|s| matches!(s.role, SourceRole::Data))
            .map(|s| {
                (
                    &s.entry_id,
                    derivable.binary_search(&s.scope).is_ok()
                        && self.tables.iter().any(|t| {
                            t.id == s.entry_id
                                && t.rows.iter().any(|row| {
                                    row.iter().zip(&s.columns).any(|(value, column)| {
                                        !value.trim().is_empty() && !column.missing.contains(value)
                                    })
                                })
                        }),
                )
            })
            .collect();
        for card in cards {
            if card.study_scope.is_some() {
                let mut inputs = card.tables.iter().filter_map(|id| data.get(id)).peekable();
                card.study_ready = Some(
                    self.stale_reason.is_none()
                        && card.status == "historical"
                        && card.data_gaps.is_empty()
                        && inputs.peek().is_some()
                        && inputs.all(|allowed| *allowed),
                );
            }
        }
    }

    pub(in crate::research) fn permits(&self, doc: &Value) -> bool {
        if self.stale_reason.is_some() {
            return false;
        }
        let Some(card) = self
            .cards
            .as_ref()
            .and_then(|cards| cards.iter().find(|c| doc["research_id"] == c.research_id))
        else {
            return false;
        };
        card.version == doc["version"]
            && doc["card_digest"] == card.card_digest
            && doc["template"] == card.template
            && doc["as_of_ns"] == card.as_of_ns
            && doc["cost_bps"] == card.cost_bps
            && doc["baseline"]
                .as_str()
                .is_some_and(|b| study_scope::baseline_matches(&card.baseline, b))
            && card
                .study_scope
                .as_ref()
                .is_none_or(|scope| StudyScope::from_request(doc).as_ref() == Some(scope))
            && (doc["snapshot"] == "synthetic"
                || (card.study_ready == Some(true)
                    && doc["snapshot"]
                        .as_str()
                        .is_some_and(|v| v.bytes().any(|b| b != b'0'))
                    && doc["expires_at"].as_i64().is_some_and(|expiry| {
                        self.valid_until
                            .is_some_and(|until| expiry <= until.timestamp())
                    })))
    }

    pub(super) fn valid_evidence(&self) -> bool {
        if self.version == 1 {
            return self.sources.is_none() && self.cards.is_none() && self.valid_until.is_none();
        }
        let (Some(entries), Some(cards), Some(until)) =
            (&self.sources, &self.cards, self.valid_until)
        else {
            return false;
        };
        if until <= Utc::now()
            || until <= self.published_at
            || self.published_at > Utc::now()
            || self.published_at.timestamp_subsec_nanos() != 0
            || until.timestamp_subsec_nanos() != 0
            || entries.len() != self.documents.len() + self.tables.len()
            || !(1..=100).contains(&cards.len())
        {
            return false;
        }
        let mut by_id = HashMap::new();
        let now = Utc::now().timestamp_nanos_opt().unwrap_or(0);
        let day_limit = self
            .as_of
            .and_hms_opt(23, 59, 59)
            .unwrap()
            .and_utc()
            .timestamp();
        for source in entries {
            if by_id.insert(source.entry_id.as_str(), source).is_some()
                || !sha256(&source.scope)
                || !sha256(&source.export_sha256)
                || !described(&source.revision, 160)
                || !label(&source.locator)
                || ns(&source.cutoff_ns).is_none_or(|v| v > now || v / 1_000_000_000 > day_limit)
            {
                return false;
            }
        }
        for doc in &self.documents {
            let Some(source) = by_id.get(doc.id.as_str()) else {
                return false;
            };
            if !matches!(source.role, SourceRole::Body)
                || !source.columns.is_empty()
                || fingerprint(source, "digest", doc).as_ref() != Some(&source.digest)
            {
                return false;
            }
        }
        for table in &self.tables {
            let Some(source) = by_id.get(table.id.as_str()) else {
                return false;
            };
            if matches!(source.role, SourceRole::Body)
                || source.columns.len() != table.columns.len()
                || !source
                    .columns
                    .iter()
                    .zip(&table.columns)
                    .all(|(c, name)| c.valid(name))
                || fingerprint(source, "digest", table).as_ref() != Some(&source.digest)
            {
                return false;
            }
        }
        let mut plans = HashSet::new();
        cards.iter().all(|c| {
            plans.insert(&c.research_id)
                && ns(&c.as_of_ns).is_some_and(|v| v <= now && v / 1_000_000_000 <= day_limit)
                && c.valid(&by_id).is_some()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numeric_zero_is_a_value_and_timezone_must_be_portable() {
        let mut column = LibraryColumn {
            name: "sample".into(),
            label: "sample".into(),
            kind: ColumnKind::Percent,
            unit: "%".into(),
            zone: "UTC".into(),
            missing: vec![String::new(), "N/A".into()],
        };
        for zone in ["UTC", "Etc/UTC", "America/New_York", "Asia/Shanghai"] {
            column.zone = zone.into();
            assert!(column.valid("sample"));
        }
        for zone in ["localtime", "posix/America/New_York", "US/Eastern"] {
            column.zone = zone.into();
            assert!(!column.valid("sample"));
        }
        column.zone = "UTC".into();
        for value in ["0", "+0.0%", "-0.00", "00.000%", "0,000.00%"] {
            column.missing = vec![value.into()];
            assert!(!column.valid("sample"));
        }
    }
}
