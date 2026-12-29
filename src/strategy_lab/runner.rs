//! The host supplies the installed interpreter. Never run a shell, derive a
//! command from user input or pass the Web process's environment to Finance.
use super::{Action, Failure};
use crate::config::StrategyLab;
use std::{io, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
    time::timeout,
};

const MAX_OUTPUT: usize = 4 * 1024 * 1024;
// Both account lists may have 512 entries with 32 long instrument IDs each.
const MAX_ACCOUNT_OUTPUT: usize = 6 * 1024 * 1024;

pub(super) async fn run(
    config: &StrategyLab,
    action: Action,
    accounts_enabled: bool,
    request: &[u8],
) -> Result<(Option<i32>, Vec<u8>), Failure> {
    let _permit = config.slots.try_acquire().map_err(|_| Failure::Busy)?;
    let mut command = Command::new(&config.python);
    command.env_clear();
    // This host capability is necessary, never sufficient, for Paper. No
    // broker credentials or user-supplied overrides cross this boundary.
    if matches!(action, Action::StartPaper) && accounts_enabled {
        command.env("FERTILE_ENABLE_ACCOUNTS", "1");
    }
    let mut child = command
        .current_dir("/")
        .env("FERTILE_LAB_ROOT", &config.root)
        .args([
            "-I",
            "-B",
            "-m",
            "fertile_finance.runtime.strategy_lab",
            action.name(),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| Failure::Unavailable)?;
    // Drain stdout concurrently with the write and terminate on overflow.
    // Dropping the future at the outer HTTP deadline also kills the child.
    let mut input = child.stdin.take().ok_or(Failure::Protocol)?;
    let output = child.stdout.take().ok_or(Failure::Protocol)?;
    let send = async move {
        input.write_all(request).await?;
        input.shutdown().await
    };
    let limit = if matches!(action, Action::AccountStrategies) {
        MAX_ACCOUNT_OUTPUT
    } else {
        MAX_OUTPUT
    };
    let receive = async move {
        let mut bytes = Vec::new();
        output
            .take(limit as u64 + 1)
            .read_to_end(&mut bytes)
            .await?;
        if bytes.len() > limit {
            return Err(io::Error::from(io::ErrorKind::InvalidData));
        }
        Ok(bytes)
    };
    let exchange = async { tokio::try_join!(send, receive, child.wait()) };
    let (_, bytes, status) = timeout(Duration::from_secs(12), exchange)
        .await
        .map_err(|_| Failure::Timeout)?
        .map_err(|_| Failure::Protocol)?;
    Ok((status.code(), bytes))
}
