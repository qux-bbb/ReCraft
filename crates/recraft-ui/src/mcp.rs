// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) 2026 ReCraft contributors

//! MCP panel model: the settings the panel edits and the client configuration it prints.
//!
//! The panel hands the user a server, a set of port rules and an `opencode.json` entry;
//! the values are the ones the hosted server binds and the client snippet prints.
//!
//! Everything that can be checked without a window lives here — the transport choice, the
//! port rules, the bearer token and the `opencode.json` entry — so it can be unit tested.
//! The snippet is generated from the same values the pane shows and the server binds, so the
//! three can never disagree.

use std::path::{Path, PathBuf};

/// The port the pane calls standard: the CLI's default and the one clients expect.
pub const STANDARD_PORT: u16 = 8765;
/// Server name the client configuration registers.
pub const SERVER_NAME: &str = "recraft";

/// How a client reaches the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum Transport {
    /// This window hosts the server and answers `POST /mcp` on a loopback port.
    #[default]
    Http,
    /// The client starts `recraft-cli serve-mcp` itself and talks over stdio.
    Stdio,
}

fn standard_port() -> u16 {
    STANDARD_PORT
}

fn pinned() -> bool {
    true
}

/// What the pane remembers between runs (stored in `gpui-state.json`, per user).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Settings {
    #[serde(default)]
    pub transport: Transport,
    /// Port typed while the standard port is not pinned.
    #[serde(default = "standard_port")]
    pub port: u16,
    /// Pin [`STANDARD_PORT`] and disable the port field.
    #[serde(default = "pinned")]
    pub standard_port: bool,
    /// Start the server when the window opens.
    #[serde(default)]
    pub auto_start: bool,
    /// Serve read-only tools only; off by default so the journaled write tools (`rename`,
    /// `set_comment`, …) are available.
    #[serde(default)]
    pub read_only: bool,
    /// Folders instance tools are restricted to (empty, the default: unrestricted).
    /// The per-user projects folder stays accessible while a restriction is active.
    #[serde(default)]
    pub allow_dirs: Vec<String>,
    #[serde(default)]
    pub token: String,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            transport: Transport::default(),
            port: STANDARD_PORT,
            standard_port: true,
            auto_start: false,
            read_only: false,
            allow_dirs: Vec::new(),
            token: new_token(),
        }
    }
}

impl Settings {
    /// Port the server really binds: the standard one when pinned, and also when the field
    /// is 0 (an empty field means "the default", as the hint beside it says).
    pub fn effective_port(&self) -> u16 {
        if self.standard_port || self.port == 0 {
            STANDARD_PORT
        } else {
            self.port
        }
    }

    /// Loopback address the server binds.
    pub fn bind_address(&self) -> String {
        format!("127.0.0.1:{}", self.effective_port())
    }

    /// MCP endpoint a remote client posts to.
    pub fn endpoint(&self) -> String {
        format!("http://{}/mcp", self.bind_address())
    }

    /// The `recraft-cli` invocation a stdio client runs.
    pub fn stdio_invocation(&self, cli: &Path) -> String {
        let read_only = if self.read_only { " --read-only" } else { "" };
        format!("\"{}\" serve-mcp{read_only}", cli.display())
    }

    /// The `command` array of the stdio entry.
    fn stdio_command(&self, cli: &Path) -> Vec<String> {
        let mut command = vec![cli.display().to_string(), "serve-mcp".to_owned()];
        if self.read_only {
            command.push("--read-only".to_owned());
        }
        command
    }

    /// The `opencode.json` entry for the selected transport, in the shape OpenCode V2 reads
    /// (`mcp.servers`).
    ///
    /// The object is written line by line instead of through a `serde_json::Map`: maps keep
    /// their keys sorted, which buries `type`/`url` under `headers`, and the pane shows this
    /// text verbatim. Leaf values still go through `serde_json` so a Windows path stays a
    /// valid JSON string.
    pub fn config_json(&self, cli: &Path) -> String {
        let mut lines = vec![
            "{".to_owned(),
            "  \"$schema\": \"https://opencode.ai/config.json\",".to_owned(),
            "  \"mcp\": {".to_owned(),
            "    \"servers\": {".to_owned(),
            format!("      \"{SERVER_NAME}\": {{"),
        ];
        match self.transport {
            Transport::Http => {
                lines.push("        \"type\": \"remote\",".to_owned());
                lines.push(format!(
                    "        \"url\": {},",
                    json_string(&self.endpoint())
                ));
                lines.push("        \"oauth\": false,".to_owned());
                // One short line keeps the token readable instead of wrapping it.
                lines.push(format!(
                    "        \"headers\": {{ \"Authorization\": {} }}",
                    json_string(&format!("Bearer {}", self.token))
                ));
            }
            Transport::Stdio => {
                lines.push("        \"type\": \"local\",".to_owned());
                let command: Vec<String> = self
                    .stdio_command(cli)
                    .iter()
                    .map(|part| json_string(part))
                    .collect();
                lines.push(format!("        \"command\": [{}]", command.join(", ")));
            }
        }
        lines.push("      }".to_owned());
        lines.push("    }".to_owned());
        lines.push("  }".to_owned());
        lines.push("}".to_owned());
        lines.join("\n")
    }

    /// The `opencode mcp add …` command that writes the same entry, for users who would
    /// rather not edit the file by hand.
    pub fn opencode_command(&self, cli: &Path) -> String {
        match self.transport {
            Transport::Http => format!(
                "opencode mcp add {SERVER_NAME} --global --url {} --header Authorization=Bearer {}",
                self.endpoint(),
                self.token
            ),
            Transport::Stdio => format!(
                "opencode mcp add {SERVER_NAME} --global -- {}",
                self.stdio_invocation(cli)
            ),
        }
    }
}

/// A fresh bearer token from the operating system CSPRNG (64 hex digits).
pub fn new_token() -> String {
    recraft_mcp::generate_token()
}

/// A JSON string literal for `value` (quotes, backslashes and control characters escaped),
/// so a Windows path pasted into the snippet stays valid JSON.
fn json_string(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "\"\"".to_owned())
}

/// The command-line binary a stdio client should start: the one shipped next to this
/// executable, or its bare name (a PATH lookup by the client) when it is not there.
pub fn cli_path() -> PathBuf {
    let name = if cfg!(windows) {
        "recraft-cli.exe"
    } else {
        "recraft-cli"
    };
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join(name)))
        .filter(|path| path.is_file())
        .unwrap_or_else(|| PathBuf::from(name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn with(transport: Transport) -> Settings {
        Settings {
            transport,
            token: "0123456789abcdef".to_owned(),
            ..Settings::default()
        }
    }

    fn cli() -> PathBuf {
        PathBuf::from(r"C:\tools\ReCraft\recraft-cli.exe")
    }

    #[test]
    fn a_fresh_pane_pins_the_standard_port() {
        let settings = Settings::default();
        assert_eq!(settings.transport, Transport::Http);
        assert!(settings.standard_port);
        assert_eq!(settings.effective_port(), STANDARD_PORT);
        assert_eq!(settings.bind_address(), "127.0.0.1:8765");
        assert_eq!(settings.endpoint(), "http://127.0.0.1:8765/mcp");
        assert!(!settings.token.is_empty());
    }

    #[test]
    fn a_typed_port_is_used_only_when_not_pinned() {
        let mut settings = with(Transport::Http);
        settings.port = 9000;
        assert_eq!(settings.effective_port(), STANDARD_PORT);
        settings.standard_port = false;
        assert_eq!(settings.effective_port(), 9000);
        assert_eq!(settings.endpoint(), "http://127.0.0.1:9000/mcp");
        // An empty field (0) falls back to the standard port instead of a random one.
        settings.port = 0;
        assert_eq!(settings.effective_port(), STANDARD_PORT);
    }

    #[test]
    fn the_http_entry_carries_the_token_and_turns_oauth_off() {
        let settings = with(Transport::Http);
        let config: Value = serde_json::from_str(&settings.config_json(&cli())).unwrap();
        assert_eq!(config["$schema"], "https://opencode.ai/config.json");
        let entry = &config["mcp"]["servers"]["recraft"];
        assert_eq!(entry["type"], "remote");
        assert_eq!(entry["url"], "http://127.0.0.1:8765/mcp");
        // A header-only endpoint must not send the client hunting for an OAuth server.
        assert_eq!(entry["oauth"], false);
        assert_eq!(entry["headers"]["Authorization"], "Bearer 0123456789abcdef");
        assert!(entry.get("command").is_none());
    }

    #[test]
    fn the_stdio_entry_runs_the_cli_and_follows_the_read_only_switch() {
        let mut settings = with(Transport::Stdio);
        let config: Value = serde_json::from_str(&settings.config_json(&cli())).unwrap();
        let entry = &config["mcp"]["servers"]["recraft"];
        assert_eq!(entry["type"], "local");
        assert_eq!(
            entry["command"],
            serde_json::json!([r"C:\tools\ReCraft\recraft-cli.exe", "serve-mcp"])
        );
        assert!(entry.get("url").is_none());
        settings.read_only = true;
        let config: Value = serde_json::from_str(&settings.config_json(&cli())).unwrap();
        assert_eq!(
            config["mcp"]["servers"]["recraft"]["command"],
            serde_json::json!([
                r"C:\tools\ReCraft\recraft-cli.exe",
                "serve-mcp",
                "--read-only"
            ])
        );
    }

    #[test]
    fn the_snippet_is_valid_json_in_a_readable_order() {
        let http = with(Transport::Http).config_json(&cli());
        let parsed: Value = serde_json::from_str(&http).expect("valid JSON");
        assert_eq!(parsed["mcp"]["servers"]["recraft"]["type"], "remote");
        // Readability: the transport keys come before the header block, so the reader sees
        // what the entry is before the long token line.
        let type_at = http.find("\"type\"").expect("type line");
        let headers_at = http.find("\"headers\"").expect("headers line");
        assert!(type_at < headers_at, "{http}");

        // A Windows path must stay escaped: raw backslashes would make the snippet invalid.
        let stdio = with(Transport::Stdio).config_json(&cli());
        assert!(stdio.contains(r"C:\\tools\\ReCraft"), "{stdio}");
        let parsed: Value = serde_json::from_str(&stdio).expect("valid stdio JSON");
        assert_eq!(
            parsed["mcp"]["servers"]["recraft"]["command"][0],
            r"C:\tools\ReCraft\recraft-cli.exe"
        );
    }

    #[test]
    fn the_opencode_command_matches_the_transport() {
        let http = with(Transport::Http);
        assert_eq!(
            http.opencode_command(&cli()),
            "opencode mcp add recraft --global --url http://127.0.0.1:8765/mcp \
             --header Authorization=Bearer 0123456789abcdef"
        );
        let stdio = with(Transport::Stdio);
        assert_eq!(
            stdio.opencode_command(&cli()),
            r#"opencode mcp add recraft --global -- "C:\tools\ReCraft\recraft-cli.exe" serve-mcp"#
        );
    }

    #[test]
    fn tokens_are_hex_and_do_not_repeat() {
        let first = new_token();
        let second = new_token();
        assert_ne!(first, second);
        assert!(first.chars().all(|ch| ch.is_ascii_hexdigit()), "{first}");
        assert_eq!(first.len(), 64);
    }

    #[test]
    fn a_saved_state_round_trips_through_serde() {
        // The pane persists these values in `gpui-state.json`; a missing field from an older
        // file must fall back to the same defaults a fresh pane uses.
        let settings = Settings {
            standard_port: false,
            port: 9001,
            auto_start: true,
            read_only: true,
            allow_dirs: vec!["C:\\samples".to_owned()],
            ..Settings::default()
        };
        let json = serde_json::to_string(&settings).expect("serialize");
        let loaded: Settings = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(loaded.effective_port(), 9001);
        assert!(loaded.auto_start && loaded.read_only);
        assert_eq!(loaded.allow_dirs, ["C:\\samples"]);
        assert_eq!(loaded.token, settings.token);
        let empty: Settings = serde_json::from_str("{}").expect("defaults");
        assert!(empty.standard_port);
        assert_eq!(empty.effective_port(), STANDARD_PORT);
        assert!(!empty.auto_start && !empty.read_only);
        assert!(
            empty.allow_dirs.is_empty(),
            "older state without allow_dirs loads as unrestricted"
        );
        let legacy: Settings =
            serde_json::from_str(r#"{"write":false}"#).expect("old write field is ignored");
        assert!(
            !legacy.read_only,
            "the server is writable by default even when an old state saved write=false"
        );
    }
}
