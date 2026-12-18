// SPDX-License-Identifier: GPL-3.0-only
// Copyright (c) 2026 Jan Kucera / LMN128
//
//! User settings (file slots, theme, …) stored as JSON next to the executable.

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

/// Window position and size in native points.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct WindowGeometry {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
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
    /// Chip Erase before Program Flash (destroys data stored after the bitstream).
    pub erase_whole_flash: bool,
    /// Maximum JTAG clock for flash operations in MHz (30, 15 or 10).
    pub flash_speed_mhz: u32,
    /// Key (serial|description) of the last selected board.
    pub last_board_serial: String,
    /// Last window geometry (when not maximized).
    pub window: Option<WindowGeometry>,
    pub window_maximized: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            slots: vec![Slot::default(); SLOT_COUNT],
            selected_slot: 0,
            dark_theme: true,
            ui_scale: 1.0,
            verify_after_programming: true,
            erase_whole_flash: false,
            flash_speed_mhz: 30,
            last_board_serial: String::new(),
            window: None,
            window_maximized: false,
        }
    }
}

impl Settings {
    /// `eloader-settings.json` next to the executable (portable: settings travel with the exe).
    pub fn path() -> Option<PathBuf> {
        std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(|dir| dir.join("eloader-settings.json")))
    }

    pub fn load() -> Settings {
        let mut s: Settings = Self::path()
            .and_then(|p| std::fs::read_to_string(p).ok())
            // One-time migration from the location used by v1.08 / v1.09.
            .or_else(|| {
                std::env::var_os("APPDATA").and_then(|a| {
                    std::fs::read_to_string(
                        PathBuf::from(a)
                            .join("eLeMeNt Loader")
                            .join("settings.json"),
                    )
                    .ok()
                })
            })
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
        std::fs::write(path, serde_json::to_string_pretty(self).unwrap_or_default())?;
        Self::remove_legacy_file();
        Ok(())
    }

    /// Delete the settings file used by v1.08 / v1.09 (`%APPDATA%\eLeMeNt Loader`) once the
    /// settings live next to the executable.
    fn remove_legacy_file() {
        if let Some(appdata) = std::env::var_os("APPDATA") {
            let dir = PathBuf::from(appdata).join("eLeMeNt Loader");
            let _ = std::fs::remove_file(dir.join("settings.json"));
            let _ = std::fs::remove_dir(dir); // only succeeds when empty
        }
    }
}
