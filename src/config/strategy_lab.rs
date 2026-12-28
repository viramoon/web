use super::ConfigError;
use crate::strategy_lab::RequestKeys;
use std::{
    path::{Component, Path, PathBuf},
    sync::Arc,
};
use tokio::sync::{Mutex, Semaphore};

#[derive(Clone)]
pub(crate) struct StrategyLab {
    pub(crate) python: PathBuf,
    pub(crate) root: PathBuf,
    pub(crate) keys: Arc<RequestKeys>,
    pub(crate) slots: Arc<Semaphore>,
    pub(crate) signal_switch: Arc<Mutex<()>>,
}

impl StrategyLab {
    pub(super) fn load(
        get: &impl Fn(&str) -> Option<String>,
        static_root: &Path,
    ) -> Result<Option<Self>, ConfigError> {
        let (python, root) = match (get("WEB_STRATEGY_LAB_PYTHON"), get("FERTILE_LAB_ROOT")) {
            (None, None) => return Ok(None),
            (Some(python), Some(root)) => (PathBuf::from(python), PathBuf::from(root)),
            _ => return Err("both strategy lab paths are required".into()),
        };
        for path in [&python, &root] {
            if !path.is_absolute()
                || path.file_name().is_none()
                || path.components().any(|part| part == Component::ParentDir)
                || path.starts_with(static_root)
                || static_root.starts_with(path)
                || std::fs::canonicalize(static_root)
                    .ok()
                    .zip(std::fs::canonicalize(path).ok())
                    .is_some_and(|(site, location)| {
                        location.starts_with(&site) || site.starts_with(location)
                    })
            {
                return Err("strategy lab requires absolute paths outside the static site".into());
            }
        }
        Ok(Some(Self {
            python,
            root,
            keys: Arc::default(),
            slots: Arc::new(Semaphore::new(2)),
            signal_switch: Arc::default(),
        }))
    }
}
