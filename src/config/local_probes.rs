use super::ConfigError;
use serde::Deserialize;
use std::path::{Component, Path, PathBuf};

#[derive(Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocalProbeConfig {
    pub(crate) strategy_compiler: Option<PathBuf>,
    pub(crate) research_python: Option<PathBuf>,
    pub(crate) rclone: Option<PathBuf>,
    #[serde(default)]
    pub(crate) primary: LocalProbeSlot,
    #[serde(default)]
    pub(crate) secondary: LocalProbeSlot,
}

#[derive(Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LocalProbeSlot {
    pub(crate) strategy_file: Option<PathBuf>,
    pub(crate) research_manifest: Option<PathBuf>,
    pub(crate) drive_test_root: Option<PathBuf>,
}

impl LocalProbeConfig {
    pub(crate) fn overlay(&mut self, get: &impl Fn(&str) -> Option<String>) {
        for (key, path) in [
            ("WEB_STRATEGY_COMPILER", &mut self.strategy_compiler),
            ("WEB_RESEARCH_PYTHON", &mut self.research_python),
            ("WEB_TEST_RCLONE", &mut self.rclone),
        ] {
            if let Some(value) = get(key) {
                *path = Some(value.into());
            }
        }
        for (prefix, slot) in [
            ("WEB_INTEGRATION_PRIMARY", &mut self.primary),
            ("WEB_INTEGRATION_SECONDARY", &mut self.secondary),
        ] {
            for (suffix, path) in [
                ("STRATEGY_FILE", &mut slot.strategy_file),
                ("RESEARCH_MANIFEST", &mut slot.research_manifest),
                ("DRIVE_TEST_ROOT", &mut slot.drive_test_root),
            ] {
                if let Some(value) = get(&format!("{prefix}_{suffix}")) {
                    *path = Some(value.into());
                }
            }
        }
    }

    pub(crate) fn validate(&self, static_root: &Path) -> Result<(), ConfigError> {
        for path in [
            &self.strategy_compiler,
            &self.research_python,
            &self.rclone,
            &self.primary.strategy_file,
            &self.primary.research_manifest,
            &self.primary.drive_test_root,
            &self.secondary.strategy_file,
            &self.secondary.research_manifest,
            &self.secondary.drive_test_root,
        ]
        .into_iter()
        .flatten()
        {
            if !path.is_absolute()
                || path == Path::new("/")
                || path.components().any(|part| part == Component::ParentDir)
            {
                return Err("integration probe paths must be absolute and confined to the configured targets".into());
            }
        }
        for slot in [&self.primary, &self.secondary] {
            let paths = [
                (slot.strategy_file.as_deref(), false),
                (slot.research_manifest.as_deref(), false),
                (slot.drive_test_root.as_deref(), true),
            ];
            for (path, directory) in paths {
                if let Some(path) = path {
                    let overlaps = |root: &Path, path: &Path| {
                        path.starts_with(root) || (directory && root.starts_with(path))
                    };
                    if overlaps(static_root, path)
                        || static_root
                            .canonicalize()
                            .ok()
                            .zip(path.canonicalize().ok())
                            .is_some_and(|(root, path)| overlaps(&root, &path))
                    {
                        return Err("integration probe files and test remote must be outside the static root".into());
                    }
                }
            }
        }
        Ok(())
    }
}
