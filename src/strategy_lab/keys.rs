use super::{Action, Failure};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};

type Hash = [u8; 32];

struct Bound {
    when: Instant,
    content: Hash,
    signal: Option<Hash>,
    superseded: bool,
}

// Finance owns content-addressed runs and signal state. Bind retries to the
// same normalized payload here, but never cache authorization or read models.
#[derive(Default)]
pub(crate) struct RequestKeys(Mutex<HashMap<Hash, Bound>>);

impl RequestKeys {
    pub(super) fn bind(
        &self,
        key: &str,
        action: Action,
        payload: &[u8],
        signal: Option<&str>,
    ) -> Result<(), Failure> {
        let key: Hash = Sha256::digest(key.as_bytes()).into();
        let content: Hash = Sha256::new()
            .chain_update(action.name())
            .chain_update(payload)
            .finalize()
            .into();
        let signal = signal.map(|s| Sha256::digest(s.as_bytes()).into());
        let mut map = self.0.lock().map_err(|_| Failure::Unavailable)?;
        let now = Instant::now();
        map.retain(|_, prior| now.duration_since(prior.when) < Duration::from_secs(600));
        if let Some(prior) = map.get(&key) {
            return if !prior.superseded && prior.content == content {
                Ok(())
            } else {
                Err(Failure::Conflict)
            };
        }
        if map.len() >= 1024 {
            return Err(Failure::Busy);
        }
        // A delayed retry must not undo a more recent confirmation for this
        // exact strategy version. Execution has its own host-issued revision.
        if signal.is_some() {
            for prior in map.values_mut() {
                if prior.signal == signal && prior.content != content {
                    prior.superseded = true;
                }
            }
        }
        map.insert(
            key,
            Bound {
                when: now,
                content,
                signal,
                superseded: false,
            },
        );
        Ok(())
    }
}
