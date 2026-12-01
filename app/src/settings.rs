// SPDX-License-Identifier: GPL-3.0-only
// Copyright (c) 2026 8BC
//
//! User settings (file slots, theme, …) stored as JSON in the user config directory.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Number of file slots (SPEC 4.3).
pub const SLOT_COUNT: usize = 8;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Slot {
    /// Optional short name shown instead of the file name.
    pub name: String,
    /// Path to a .bit / .bin file; empty = unused.
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub slots: Vec<Slot>,
    /// Selected slot (0-based).
    pub selected_slot: usize,
    pub dark_theme: bool,
    pub ui_scale: f32,
    pub verify_after_programming: bool,
    /// Serial number of the last selected board.
    pub last_board_serial: String,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            slots: vec![Slot::default(); SLOT_COUNT],
            selected_slot: 0,
            dark_theme: true,
            ui_scale: 1.0,
            verify_after_programming: true,
            last_board_serial: String::new(),
        }
    }
}

impl Settings {
    /// `%APPDATA%\eLeMeNt Loader\settings.json`, `~/.config/eloader/settings.json`, …
    pub fn path() -> Option<PathBuf> {
        #[cfg(windows)]
        let base = std::env::var_os("APPDATA").map(|p| PathBuf::from(p).join("eLeMeNt Loader"));
        #[cfg(target_os = "macos")]
        let base = std::env::var_os("HOME")
            .map(|h| PathBuf::from(h).join("Library/Application Support/eLeMeNt Loader"));
        #[cfg(all(unix, not(target_os = "macos")))]
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
            .map(|p| p.join("eloader"));
        base.map(|b| b.join("settings.json"))
    }

    pub fn load() -> Settings {
        let mut s: Settings = Self::path()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        s.slots.resize(SLOT_COUNT, Slot::default());
        s.selected_slot = s.selected_slot.min(SLOT_COUNT - 1);
        s.ui_scale = s.ui_scale.clamp(0.5, 3.0);
        s
    }

    pub fn save(&self) -> std::io::Result<()> {
        let Some(path) = Self::path() else {
            return Ok(());
        };
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(path, serde_json::to_string_pretty(self).unwrap_or_default())
    }
}
