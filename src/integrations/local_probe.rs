mod drive;
mod files;

use super::store::{Outcome, TestInput};
use crate::config::{LocalProbeConfig, LocalProbeSlot};
use rustix::fs::{MemfdFlags, memfd_create};
use serde::{Deserialize, Serialize};
use std::{
    fs::{File, OpenOptions, Permissions},
    io::{self, Seek, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::Path,
    process::{ExitStatus, Stdio},
    time::Duration,
};
use tokio::{io::AsyncReadExt, process::Command, time::timeout};
use utoipa::ToSchema;

pub(super) fn available(config: &LocalProbeConfig, connector: &str) -> bool {
    [&config.primary, &config.secondary]
        .into_iter()
        .any(|slot| target(config, connector, slot).is_some())
}

fn target<'a>(
    config: &'a LocalProbeConfig,
    connector: &str,
    slot: &'a LocalProbeSlot,
) -> Option<Target<'a>> {
    match connector {
        "strategy_file" => Some(Target::Strategy(
            config.strategy_compiler.as_deref()?,
            slot.strategy_file.as_deref()?,
        )),
        "research_file" => Some(Target::Research(
            config.research_python.as_deref()?,
            slot.research_manifest.as_deref()?,
        )),
        "google_drive" => Some(Target::Drive(
            config
                .rclone
                .as_deref()
                .unwrap_or_else(|| Path::new("/usr/bin/rclone")),
            slot.drive_test_root.as_deref()?,
        )),
        _ => None,
    }
}

enum Target<'a> {
    Strategy(&'a Path, &'a Path),
    Research(&'a Path, &'a Path),
    Drive(&'a Path, &'a Path),
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct LocalEvidence {
    result: LocalProbeResult,
    strategy: Option<files::StrategyPreview>,
    research: Option<files::ResearchPreview>,
    drive: Option<drive::LocalDrivePreview>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum LocalProbeResult {
    Verified,
    NotConfigured,
    InvalidFile,
    HashMismatch,
    InvalidProducerResponse,
    ToolUnavailable,
    ValidationFailed,
    RemoteFailed,
    RoundTripMismatch,
    CleanupFailed,
    DeadlineExceeded,
}

impl LocalEvidence {
    fn from_result(result: LocalProbeResult) -> Self {
        Self {
            result,
            strategy: None,
            research: None,
            drive: None,
        }
    }
}

pub(super) async fn test(config: &LocalProbeConfig, input: &TestInput) -> (Outcome, LocalEvidence) {
    let slot = match input
        .settings
        .get("profile")
        .and_then(|value| value.as_str())
    {
        Some("primary") => &config.primary,
        Some("secondary") => &config.secondary,
        _ => {
            return (
                Outcome::Failed,
                LocalEvidence::from_result(LocalProbeResult::InvalidFile),
            );
        }
    };
    let Some(target) = target(config, &input.connector, slot) else {
        return (
            Outcome::Unavailable,
            LocalEvidence::from_result(LocalProbeResult::NotConfigured),
        );
    };
    probe(target).await
}

async fn probe(target: Target<'_>) -> (Outcome, LocalEvidence) {
    let verify = async {
        let mut evidence = LocalEvidence::from_result(LocalProbeResult::Verified);
        match target {
            Target::Strategy(binary, path) => {
                evidence.strategy = Some(files::strategy(binary, path).await?);
            }
            Target::Research(binary, manifest) => {
                evidence.research = Some(files::research(binary, manifest).await?);
            }
            Target::Drive(binary, root) => {
                evidence.drive = Some(drive::probe(binary, root).await?);
            }
        }
        Ok(evidence)
    };
    let result = timeout(Duration::from_secs(12), verify)
        .await
        .unwrap_or(Err(LocalProbeResult::DeadlineExceeded));
    match result {
        Ok(evidence) => (Outcome::Passed, evidence),
        Err(result @ (LocalProbeResult::DeadlineExceeded | LocalProbeResult::ToolUnavailable)) => {
            (Outcome::Unavailable, LocalEvidence::from_result(result))
        }
        Err(result) => (Outcome::Failed, LocalEvidence::from_result(result)),
    }
}

fn command(binary: &Path) -> Command {
    let mut command = Command::new(binary);
    command
        .env_clear()
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    command
}

async fn capture(
    command: &mut Command,
    limit: usize,
) -> Result<(ExitStatus, Vec<u8>), LocalProbeResult> {
    let mut child = command
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|_| LocalProbeResult::ToolUnavailable)?;
    let stdout = child.stdout.take().expect("subprocess stdout is piped");
    let mut bytes = Vec::new();
    stdout
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|_| LocalProbeResult::InvalidProducerResponse)?;
    if bytes.len() > limit {
        return Err(LocalProbeResult::InvalidProducerResponse);
    }
    let status = child
        .wait()
        .await
        .map_err(|_| LocalProbeResult::ToolUnavailable)?;
    Ok((status, bytes))
}

fn memory_file(contents: &[u8]) -> io::Result<File> {
    let mut file = File::from(memfd_create("web-integration-probe", MemfdFlags::CLOEXEC)?);
    file.write_all(contents)?;
    file.rewind()?;
    Ok(file)
}

fn private_tempdir(prefix: &str, root: &Path) -> io::Result<tempfile::TempDir> {
    tempfile::Builder::new()
        .prefix(prefix)
        .permissions(Permissions::from_mode(0o700))
        .tempdir_in(root)
}

fn regular_file(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("probe input must be a regular file"));
    }
    Ok(file)
}

async fn read_file(path: &Path, max_bytes: usize) -> Result<Vec<u8>, LocalProbeResult> {
    let mut bytes = Vec::new();
    tokio::fs::File::from_std(regular_file(path).map_err(|_| LocalProbeResult::InvalidFile)?)
        .take(max_bytes as u64 + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|_| LocalProbeResult::InvalidFile)?;
    if bytes.is_empty() || bytes.len() > max_bytes {
        return Err(LocalProbeResult::InvalidFile);
    }
    Ok(bytes)
}
