// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) 2026 ReCraft contributors

//! App-level persistence (ADR-016 S7/S10).
//!
//! `%LOCALAPPDATA%\ReCraft\gpui-state.json` holds the window size, the graph
//! zoom, the UI language and the dock tree (`DockArea::dump`). Restoring the
//! dock tree goes through `PanelRegistry`, which `shell.rs` populates before the
//! area is created.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AppState {
    pub width: f32,
    pub height: f32,
    pub graph_zoom: f32,
    /// Whole-GUI scale (`Ctrl+=` / `Ctrl+-` / `Ctrl+0`), 0.75..=2.0.
    #[serde(default = "default_zoom")]
    pub zoom: f32,
    pub last_project: Option<String>,
    /// zh-CN or en-US.
    #[serde(default)]
    pub lang: Option<String>,
    /// "dark" or "light".
    #[serde(default)]
    pub theme: Option<String>,
    /// Recently opened projects, newest first (capped at [`RECENT_MAX`]).
    #[serde(default)]
    pub recent: Vec<String>,
    /// Dock tree (DockArea::dump) as JSON, restored through the panel registry.
    #[serde(default)]
    pub dock: Option<serde_json::Value>,
    /// MCP panel settings (transport, port, token, auto-start, write tools).
    #[serde(default)]
    pub mcp: Option<crate::mcp::Settings>,
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            width: 1400.0,
            height: 900.0,
            graph_zoom: 1.0,
            zoom: default_zoom(),
            last_project: None,
            lang: None,
            theme: None,
            recent: Vec::new(),
            dock: None,
            mcp: None,
        }
    }
}

fn default_zoom() -> f32 {
    1.0
}

/// Per-user state folder: `%LOCALAPPDATA%\ReCraft` on Windows, the XDG state
/// directory (or `~/.local/state/recraft`) elsewhere. Never falls back to the
/// current working directory, which may be an untrusted location.
fn state_dir() -> Option<PathBuf> {
    if let Some(base) = std::env::var_os("LOCALAPPDATA").filter(|value| !value.is_empty()) {
        return Some(PathBuf::from(base).join("ReCraft"));
    }
    if cfg!(unix) {
        if let Some(base) = std::env::var_os("XDG_STATE_HOME").filter(|value| !value.is_empty()) {
            return Some(PathBuf::from(base).join("recraft"));
        }
        if let Some(home) = std::env::var_os("HOME").filter(|value| !value.is_empty()) {
            return Some(
                PathBuf::from(home)
                    .join(".local")
                    .join("state")
                    .join("recraft"),
            );
        }
    }
    None
}

pub fn path() -> Option<PathBuf> {
    state_dir().map(|dir| dir.join("gpui-state.json"))
}

pub fn load() -> AppState {
    // Tests must not read the real profile: parallel tests would see each other
    // saved dock layouts and fail for unrelated reasons.
    if cfg!(test) && std::env::var("RECRAFT_STATE_READ").is_err() {
        return AppState::default();
    }
    path()
        .and_then(|path| std::fs::read_to_string(path).ok())
        // Editors and PowerShell's `Out-File` add a UTF-8 BOM; serde would trip.
        .map(|text| text.trim_start_matches('\u{feff}').to_owned())
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

#[cfg(unix)]
fn write_private(path: &std::path::Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    // `mode` only applies on creation; tighten a state file from an older run too.
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    file.write_all(text.as_bytes())
}

#[cfg(not(unix))]
fn write_private(path: &std::path::Path, text: &str) -> std::io::Result<()> {
    std::fs::write(path, text)
}

pub fn save(state: &AppState) {
    // Same reason as `load`: a test run must not overwrite the user profile.
    if cfg!(test) && std::env::var("RECRAFT_STATE_WRITE").is_err() {
        return;
    }
    let Some(path) = path() else {
        return;
    };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(text) = serde_json::to_string_pretty(state) {
        let _ = write_private(&path, &text);
    }
}

/// Theme used when the state file has none (first run): light.
pub const DEFAULT_THEME: &str = "light";

/// How many recent projects are remembered.
pub const RECENT_MAX: usize = 8;

/// Newest-first recent list: dedupe by path, cap at [`RECENT_MAX`].
pub fn push_recent(recent: &mut Vec<String>, path: &str) {
    recent.retain(|entry| entry != path);
    recent.insert(0, path.to_owned());
    recent.truncate(RECENT_MAX);
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_theme_is_light() {
        assert_eq!(
            crate::theme::ThemeKind::from_code(DEFAULT_THEME),
            crate::theme::ThemeKind::Light
        );
        assert!(
            AppState::default().theme.is_none(),
            "no saved choice means the default applies"
        );
    }

    #[test]
    fn mcp_settings_round_trip_and_an_old_file_still_loads() {
        let settings = crate::mcp::Settings {
            standard_port: false,
            port: 9000,
            write: true,
            ..crate::mcp::Settings::default()
        };
        let state = AppState {
            mcp: Some(settings),
            ..AppState::default()
        };
        let json = serde_json::to_string(&state).expect("serialize");
        let back: AppState = serde_json::from_str(&json).expect("deserialize");
        let mcp = back.mcp.expect("the pane settings survive");
        assert_eq!(mcp.effective_port(), 9000);
        assert!(mcp.write);
        // A file written before the MCP panel existed has no `mcp` key at all.
        let legacy: AppState = serde_json::from_str(
            r#"{"width":1400.0,"height":900.0,"graph_zoom":1.0,"last_project":null}"#,
        )
        .expect("legacy file parses");
        assert!(legacy.mcp.is_none());
    }

    #[test]
    fn recent_list_dedupes_and_caps() {
        let mut recent = Vec::new();
        push_recent(&mut recent, "a");
        push_recent(&mut recent, "b");
        push_recent(&mut recent, "a");
        assert_eq!(recent, vec!["a", "b"]);
        for index in 0..12 {
            push_recent(&mut recent, &format!("p{index}"));
        }
        assert_eq!(recent.len(), RECENT_MAX);
        assert_eq!(recent[0], "p11");
    }
}
