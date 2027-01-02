// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

//! What the application remembers, as JSON in the user's configuration folder.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// A folder with receiver programs, looked in before the others.
    pub tools_folder: Option<PathBuf>,
}

impl Settings {
    /// The settings in `file`; the defaults if there is no such file.
    pub fn load(file: &Path) -> Result<Self, String> {
        let failed = |e: &dyn std::fmt::Display| format!("cannot read {}: {e}", file.display());
        match std::fs::read(file) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| failed(&e)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(failed(&e)),
        }
    }

    pub fn save(&self, file: &Path) -> Result<(), String> {
        let failed = |e: &dyn std::fmt::Display| format!("cannot write {}: {e}", file.display());
        let text = serde_json::to_string_pretty(self).map_err(|e| failed(&e))?;
        if let Some(folder) = file.parent() {
            std::fs::create_dir_all(folder).map_err(|e| failed(&e))?;
        }
        // written beside it and moved, so that a crash cannot leave half a file
        let new = file.with_extension("json.new");
        std::fs::write(&new, text).map_err(|e| failed(&e))?;
        std::fs::rename(&new, file).map_err(|e| failed(&e))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saves_and_loads() {
        let dir = tempfile::tempdir().expect("tmp");
        let file = dir.path().join("sub").join("settings.json");
        assert_eq!(Settings::load(&file), Ok(Settings::default()));
        for folder in ["a", "b"] {
            let s = Settings {
                tools_folder: Some(folder.into()),
            };
            s.save(&file).expect("save");
            assert_eq!(Settings::load(&file), Ok(s));
        }
        std::fs::write(&file, "{").expect("write");
        assert!(Settings::load(&file).is_err());
    }
}
