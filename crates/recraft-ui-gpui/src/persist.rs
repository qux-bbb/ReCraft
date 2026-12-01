// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) 2026 ReCraft contributors

//! App-level persistence (ADR-016 S7/S10).
//!
//! `%LOCALAPPDATA%\ReCraft\gpui-state.json` holds the window size, the graph
//! zoom, the UI language and the dock tree (`DockArea::dump`). It is a separate
//! file from the egui build's `layout.json`, so the two UIs never overwrite each
//! other. Restoring the dock tree goes through `PanelRegistry`, which `shell.rs`
//! populates before the area is created.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AppState {
    pub width: f32,
    pub height: f32,
    pub graph_zoom: f32,
    pub last_project: Option<String>,
    /// zh-CN or en-US.
    #[serde(default)]
    pub lang: Option<String>,
    /// "dark" or "light".
    #[serde(default)]
    pub theme: Option<String>,
    /// Dock tree (DockArea::dump) as JSON, restored through the panel registry.
    #[serde(default)]
    pub dock: Option<serde_json::Value>,
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            width: 1400.0,
            height: 900.0,
            graph_zoom: 1.0,
            last_project: None,
            lang: None,
            theme: None,
            dock: None,
        }
    }
}

pub fn path() -> PathBuf {
    let base = std::env::var("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("."));
    base.join("ReCraft").join("gpui-state.json")
}

pub fn load() -> AppState {
    std::fs::read_to_string(path())
        .ok()
        // Editors and PowerShell's `Out-File` add a UTF-8 BOM; serde would trip.
        .map(|text| text.trim_start_matches('\u{feff}').to_owned())
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

pub fn save(state: &AppState) {
    let path = path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(text) = serde_json::to_string_pretty(state) {
        let _ = std::fs::write(path, text);
    }
}
