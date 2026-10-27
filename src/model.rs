// Craft Hub – shared catalog data types.
//
// @author    Mihai Calin Simion <simion.mihai.calin@gmail.com> | https://smcstylus.com
// @copyright Copyright (c) 2026 Mihai Calin Simion
// @license   MIT, see the LICENSE file
// @link      https://github.com/smcstylus/craft-hub

//! Shared catalog data contracts for native CLI/MCP/GUI and browser WebAssembly.
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Snapshot {
    pub system: SystemInfo,
    pub apps: Vec<AppState>,
    pub checked_at: u64,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemInfo {
    pub os: String,
    pub distro: String,
    pub arch: String,
    pub recommended_format: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppState {
    pub id: String,
    pub name: String,
    pub description: String,
    pub category: String,
    pub maturity: String,
    pub icon_path: Option<String>,
    pub installations: Vec<Installation>,
    pub releases: Vec<Release>,
    pub error: Option<String>,
    pub mcp_supported: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Installation {
    pub format: String,
    pub path: String,
    pub version: Option<String>,
    pub scope: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallMode {
    #[default]
    Replace,
    Parallel,
}

/// Parallel AppImages get a separate XDG profile; copying never edits the source.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstallOptions {
    #[serde(default)]
    pub mode: InstallMode,
    #[serde(default)]
    pub copy_from: Option<String>,
    #[serde(default)]
    pub copy_plugins: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Release {
    pub tag: String,
    pub name: String,
    pub prerelease: bool,
    pub published_at: String,
    pub notes: String,
    pub url: String,
    pub assets: Vec<Asset>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Asset {
    pub name: String,
    pub url: String,
    pub size: u64,
    pub digest: Option<String>,
    pub os: String,
    pub arch: String,
    pub format: String,
    pub compatible: bool,
}
