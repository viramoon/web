use super::ConfigError;
use serde::Deserialize;
use std::{
    fs,
    path::{Component, Path, PathBuf},
};

#[derive(Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpsConfig {
    pub(crate) backup_status_file: Option<PathBuf>,
    pub(crate) backup_restore_file: Option<PathBuf>,
    pub(crate) quality_status_file: Option<PathBuf>,
}

impl OpsConfig {
    pub(crate) fn overlay(&mut self, get: &impl Fn(&str) -> Option<String>) {
        for (destination, key) in [
            (&mut self.backup_status_file, "WEB_BACKUP_STATUS_FILE"),
            (&mut self.backup_restore_file, "WEB_BACKUP_RESTORE_FILE"),
            (&mut self.quality_status_file, "WEB_QUALITY_STATUS_FILE"),
        ] {
            if let Some(path) = get(key) {
                *destination = Some(PathBuf::from(path));
            }
        }
    }

    pub(crate) fn validate(&self, static_root: &Path) -> Result<(), ConfigError> {
        if self.backup_restore_file.is_some() && self.backup_status_file.is_none() {
            return Err("backup restore status requires a backup status file".into());
        }
        for path in [
            self.backup_status_file.as_deref(),
            self.backup_restore_file.as_deref(),
            self.quality_status_file.as_deref(),
        ]
        .into_iter()
        .flatten()
        {
            if !path.is_absolute()
                || path.file_name().is_none()
                || path.components().any(|part| part == Component::ParentDir)
                || path.starts_with(static_root)
                || fs::canonicalize(static_root)
                    .ok()
                    .zip(
                        path.parent()
                            .and_then(|parent| fs::canonicalize(parent).ok()),
                    )
                    .is_some_and(|(root, parent)| parent.starts_with(root))
            {
                return Err(
                    "operations status files require absolute paths outside the static root".into(),
                );
            }
        }
        Ok(())
    }
}
