//! Purpose: Persist explicit launch hotkey mappings and bake repository-derived mappings once.
//! Invariants: History scanning occurs outside the writer lock and imported state is checked again under the final transaction.
//! Outbound module/file tree:
//! crates/jcode-base/src/config/config_hotkeys.rs
//! ├── crates/jcode-base/src/config/config_file.rs
//! ├── crates/jcode-base/src/config/config_transaction.rs
//! ├── crates/jcode-base/src/logging.rs
//! ├── crates/jcode-base/src/storage.rs
//! ├── external: anyhow [runtime]
//! ├── external: chrono [runtime]
//! ├── external: dirs [runtime]
//! ├── external: jcode-config-types [runtime]
//! ├── external: jcode-import-core [runtime]
//! └── external: std [runtime]
//! Inbound consuming file tree:
//! crates/jcode-base/src/config/config_hotkeys.rs
//! └── crates/jcode-base/src/config/config_file.rs
use super::*;

impl Config {
    pub fn set_launch_hotkeys(
        entries: Vec<jcode_config_types::LaunchHotkeyEntry>,
        enabled: bool,
    ) -> anyhow::Result<()> {
        let mut cfg = Self::load_for_update()?;
        cfg.launch_hotkeys.entries = entries;
        cfg.launch_hotkeys.enabled = Some(enabled);
        cfg.launch_hotkeys.imported = true;
        cfg.save()?;
        crate::logging::info(&format!(
            "Saved {} launch hotkey(s) to config (enabled={enabled})",
            cfg.launch_hotkeys.entries.len()
        ));
        Ok(())
    }

    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    pub fn bake_launch_hotkeys_once() -> bool {
        let cfg = Self::load();
        if cfg.launch_hotkeys.imported {
            return false;
        }
        let Ok(directory) = jcode_dir() else {
            return false;
        };
        let sessions = directory.join("sessions");
        let Some(home) = dirs::home_dir() else {
            return false;
        };
        let count = std::fs::read_dir(&sessions)
            .map(|entries| {
                entries
                    .flatten()
                    .filter(|entry| {
                        entry
                            .file_name()
                            .to_str()
                            .is_some_and(|name| name.ends_with(".json"))
                    })
                    .count()
            })
            .unwrap_or(0);
        if count < 3 {
            return false;
        }
        let plan = jcode_import_core::repo_ranking::plan_launch_hotkeys_from_sessions(
            &sessions,
            &home,
            chrono::Utc::now(),
        );
        if plan.len() < 2 && count < 50 {
            return false;
        }
        let entries = if plan.len() < 2 {
            Vec::new()
        } else {
            plan.into_iter()
                .map(|entry| jcode_config_types::LaunchHotkeyEntry {
                    chord: entry.chord,
                    dir: if entry.label == "home" {
                        "$HOME".to_string()
                    } else {
                        entry.dir
                    },
                    label: entry.label,
                    self_dev: false,
                })
                .collect()
        };
        let wrote_mapping = !entries.is_empty();
        let result = (|| -> anyhow::Result<bool> {
            let mut cfg = Self::load_for_update()?;
            if cfg.launch_hotkeys.imported {
                return Ok(false);
            }
            cfg.launch_hotkeys.entries = entries;
            cfg.launch_hotkeys.enabled = Some(true);
            cfg.launch_hotkeys.imported = true;
            cfg.save()?;
            Ok(wrote_mapping)
        })();
        match result {
            Ok(changed) => changed,
            Err(error) => {
                crate::logging::warn(&format!("launch hotkey bake failed to persist: {error}"));
                false
            }
        }
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    pub fn bake_launch_hotkeys_once() -> bool {
        false
    }
}
