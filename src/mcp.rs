// Craft Hub – MCP server over stdio.
//
// @author    Mihai Calin Simion <simion.mihai.calin@gmail.com> | https://smcstylus.com
// @copyright Copyright (c) 2026 Mihai Calin Simion
// @license   MIT, see the LICENSE file
// @link      https://github.com/smcstylus/craft-hub

//! Line-delimited JSON-RPC over stdio, sharing the GUI/CLI operations.
//! No listener, background refresh, startup install, or notification-triggered
//! mutation is permitted. stdout is reserved exclusively for protocol messages.
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::io::{self, BufRead, Write};
use std::path::Path;

use crate::backend::{Backend, InstallMode, InstallOptions, Snapshot};
use crate::fonts::{FontFamily, Fonts};
use crate::integrations;

const VERSIONS: &[&str] = &["2024-11-05", "2025-03-26", "2025-06-18"];
const LATEST: &str = "2025-06-18";
const MAX_MESSAGE_BYTES: usize = 1024 * 1024;

pub fn serve() -> Result<()> {
    let input = io::stdin();
    let output = io::stdout();
    serve_io(
        input.lock(),
        output.lock(),
        &mut SharedOperations::default(),
    )
}

#[derive(Default)]
struct SharedOperations {
    backend: Option<Backend>,
    fonts: Option<Fonts>,
}

impl SharedOperations {
    fn backend(&mut self) -> Result<&Backend> {
        if self.backend.is_none() {
            self.backend = Some(Backend::new()?);
        }
        self.backend
            .as_ref()
            .context("Backend initialization failed")
    }

    fn fonts(&mut self) -> Result<&Fonts> {
        if self.fonts.is_none() {
            self.fonts = Some(Fonts::new()?);
        }
        self.fonts
            .as_ref()
            .context("Font catalog initialization failed")
    }
}

trait Operations {
    fn execute(&mut self, operation: Operation) -> Result<Value>;
}

impl Operations for SharedOperations {
    fn execute(&mut self, operation: Operation) -> Result<Value> {
        // Progress stays on stderr; none of these shared calls may write stdout.
        let progress = |message: String| eprintln!("Craft Hub: {message}");
        match operation {
            Operation::ListApps => Ok(app_summaries(&self.backend()?.snapshot()?)),
            Operation::ListReleases(args) => {
                let snapshot = self.backend()?.snapshot()?;
                let app = snapshot
                    .apps
                    .iter()
                    .find(|app| app.id == args.app_id)
                    .context("Unknown catalog app ID")?;
                Ok(json!({"app_id": app.id, "releases": app.releases,
                    "checked_at": snapshot.checked_at, "error": app.error, "warnings": snapshot.warnings}))
            }
            Operation::RefreshReleases(args) => {
                let snapshot = self.backend()?.refresh_history(&args.app_id, progress)?;
                let app = snapshot
                    .apps
                    .iter()
                    .find(|a| a.id == args.app_id)
                    .context("Unknown catalog app ID")?;
                Ok(json!({"app_id":app.id,"releases":app.releases}))
            }
            Operation::RefreshCatalog(args) => Ok(app_summaries(
                &self
                    .backend()?
                    .refresh_with_options(args.include_prereleases, progress)?,
            )),
            Operation::InstallApp(args) => {
                Ok(json!({"message": self.backend()?.install_with_options(
                &args.app_id, &args.tag, &args.asset_name, &InstallOptions { mode: args.mode, copy_from: args.copy_from, copy_plugins: args.copy_plugins }, progress)?}))
            }
            Operation::UninstallApp(args) => {
                Ok(json!({"message": self.backend()?.uninstall(&args.app_id, &args.install_path)?}))
            }
            Operation::LaunchApp(args) => {
                Ok(json!({"message": self.backend()?.launch(&args.app_id, &args.install_path)?}))
            }
            Operation::ListFonts(args) => Ok(font_page(&self.fonts()?.cached(), &args)),
            Operation::RefreshFonts => {
                let fonts = self.fonts()?;
                let families = fonts.refresh()?;
                Ok(font_refresh_summary(&families, fonts.last_warning()))
            }
            Operation::InstallFont(args) => {
                Ok(json!({"message": self.fonts()?.install(&args.id)?}))
            }
            Operation::UninstallFont(args) => {
                Ok(json!({"message": self.fonts()?.uninstall(&args.id)?}))
            }
            Operation::ListIntegrations(args) => Ok(
                json!({"client": args.client, "integrations": integrations::status_for(args.client, &self.backend()?.snapshot()?)}),
            ),
            Operation::ConnectIntegration(args) => Ok(
                json!({"message": integrations::connect_for(args.client, &args.app_id, &self.backend()?.snapshot()?)?}),
            ),
            Operation::DisconnectIntegration(args) => {
                Ok(json!({"message": integrations::disconnect_for(args.client, &args.app_id)?}))
            }
        }
    }
}

/// Compact MCP projection; the shared snapshot and CLI retain full release data.
/// `latest_release` follows the backend's newest-first cached release ordering,
/// includes prereleases, and is null when no releases have been cached.
fn app_summaries(snapshot: &Snapshot) -> Value {
    let apps: Vec<_> = snapshot
        .apps
        .iter()
        .map(|app| {
            let latest_release = app.releases.first().map(|release| {
                json!({
                    "tag": release.tag,
                    "prerelease": release.prerelease,
                    "published_at": release.published_at,
                })
            });
            json!({
                "id": app.id,
                "name": app.name,
                "description": app.description,
                "category": app.category,
                "maturity": app.maturity,
                "installations": app.installations,
                "error": app.error,
                "mcp_supported": app.mcp_supported,
                "release_count": app.releases.len(),
                "latest_release": latest_release,
            })
        })
        .collect();
    json!({"system": snapshot.system, "apps": apps,
        "checked_at": snapshot.checked_at, "warnings": snapshot.warnings})
}

/// Pagination applies after filtering the backend's stable name/ID ordering.
fn font_page(families: &[FontFamily], args: &ListFontsArgs) -> Value {
    let query = args.query.trim().to_lowercase();
    let matching: Vec<_> = families
        .iter()
        .filter(|family| {
            query.is_empty()
                || [&family.id, &family.name, &family.category]
                    .iter()
                    .any(|text| text.to_lowercase().contains(&query))
        })
        .collect();
    let page: Vec<_> = matching
        .iter()
        .skip(args.offset)
        .take(args.limit)
        .copied()
        .collect();
    let end = args.offset.saturating_add(page.len());
    let next_offset = (end < matching.len()).then_some(end);
    json!({"total":families.len(), "matching":matching.len(), "offset":args.offset,
        "fonts":page, "next_offset":next_offset})
}

fn font_refresh_summary(families: &[FontFamily], warning: Option<String>) -> Value {
    json!({"count":families.len(), "warnings":warning.into_iter().collect::<Vec<_>>()})
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct EmptyArgs {}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AppArgs {
    app_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ClientArgs {
    #[serde(default)]
    client: integrations::Client,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct IntegrationArgs {
    app_id: String,
    #[serde(default)]
    client: integrations::Client,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RefreshArgs {
    #[serde(default)]
    include_prereleases: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct InstallArgs {
    app_id: String,
    tag: String,
    asset_name: String,
    #[serde(default)]
    mode: InstallMode,
    #[serde(default)]
    copy_from: Option<String>,
    #[serde(default)]
    copy_plugins: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PathArgs {
    app_id: String,
    install_path: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FontArgs {
    id: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ListFontsArgs {
    #[serde(default)]
    query: String,
    #[serde(default = "default_font_limit")]
    limit: usize,
    #[serde(default)]
    offset: usize,
}

fn default_font_limit() -> usize {
    50
}

#[derive(Debug)]
enum Operation {
    ListApps,
    ListReleases(AppArgs),
    RefreshReleases(AppArgs),
    RefreshCatalog(RefreshArgs),
    InstallApp(InstallArgs),
    UninstallApp(PathArgs),
    LaunchApp(PathArgs),
    ListFonts(ListFontsArgs),
    RefreshFonts,
    InstallFont(FontArgs),
    UninstallFont(FontArgs),
    ListIntegrations(ClientArgs),
    ConnectIntegration(IntegrationArgs),
    DisconnectIntegration(IntegrationArgs),
}

fn bounded_text(value: &str, field: &str, max: usize) -> Result<()> {
    ensure!(
        !value.trim().is_empty() && value.len() <= max && !value.chars().any(char::is_control),
        "{field} must be nonempty, at most {max} bytes, and contain no control characters"
    );
    Ok(())
}

fn app_id(id: &str) -> Result<()> {
    bounded_text(id, "app_id", 80)?;
    ensure!(
        id.bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
            && id.as_bytes()[0].is_ascii_alphanumeric(),
        "Invalid catalog app_id"
    );
    Ok(())
}

fn valid_install_selector(app: &str, selected: &str) -> bool {
    if Path::new(selected).is_absolute() {
        return true;
    }
    if ["deb", "rpm"]
        .iter()
        .any(|kind| selected == format!("{kind}:{app}"))
    {
        return true;
    }
    let Some(flatpak) = selected.strip_prefix("flatpak:") else {
        return false;
    };
    let flatpak = flatpak
        .strip_prefix("user:")
        .or_else(|| flatpak.strip_prefix("system:"))
        .unwrap_or(flatpak);
    flatpak == app || flatpak == format!("ai.storyteller.{app}")
}

fn parse_operation(name: &str, args: Value) -> Result<Operation> {
    Ok(match name {
        "list_apps" | "refresh_fonts" => {
            let _: EmptyArgs = serde_json::from_value(args)?;
            match name {
                "list_apps" => Operation::ListApps,
                "refresh_fonts" => Operation::RefreshFonts,
                _ => unreachable!(),
            }
        }
        "list_integrations" => Operation::ListIntegrations(serde_json::from_value(args)?),
        "refresh_catalog" => Operation::RefreshCatalog(serde_json::from_value(args)?),
        "list_fonts" => {
            let args: ListFontsArgs = serde_json::from_value(args)?;
            ensure!(
                (1..=100).contains(&args.limit),
                "limit must be between 1 and 100"
            );
            ensure!(
                args.query.chars().count() <= 256 && !args.query.chars().any(char::is_control),
                "query must be at most 256 characters and contain no control characters"
            );
            Operation::ListFonts(args)
        }
        "list_releases" | "refresh_releases" => {
            let args: AppArgs = serde_json::from_value(args)?;
            app_id(&args.app_id)?;
            match name {
                "list_releases" => Operation::ListReleases(args),
                "refresh_releases" => Operation::RefreshReleases(args),
                _ => unreachable!(),
            }
        }
        "connect_integration" | "disconnect_integration" => {
            let args: IntegrationArgs = serde_json::from_value(args)?;
            app_id(&args.app_id)?;
            if name == "connect_integration" {
                Operation::ConnectIntegration(args)
            } else {
                Operation::DisconnectIntegration(args)
            }
        }
        "install_app" => {
            let args: InstallArgs = serde_json::from_value(args)?;
            app_id(&args.app_id)?;
            bounded_text(&args.tag, "tag", 256)?;
            bounded_text(&args.asset_name, "asset_name", 512)?;
            ensure!(
                args.mode == InstallMode::Parallel
                    || (args.copy_from.is_none() && !args.copy_plugins),
                "Profile copying requires mode=parallel"
            );
            ensure!(
                args.mode != InstallMode::Parallel
                    || args.asset_name.to_ascii_lowercase().ends_with(".appimage"),
                "Parallel installation requires an AppImage"
            );
            if let Some(source) = &args.copy_from {
                bounded_text(source, "copy_from", 4096)?;
                ensure!(
                    valid_install_selector(&args.app_id, source),
                    "copy_from must be this app's exact installation selector"
                );
            }
            ensure!(
                !args.asset_name.contains(['/', '\\'])
                    && args.asset_name != "."
                    && args.asset_name != "..",
                "asset_name must be a release asset filename"
            );
            Operation::InstallApp(args)
        }
        "uninstall_app" | "launch_app" => {
            let args: PathArgs = serde_json::from_value(args)?;
            app_id(&args.app_id)?;
            bounded_text(&args.install_path, "install_path", 4096)?;
            ensure!(
                valid_install_selector(&args.app_id, &args.install_path),
                "install_path must be an absolute installed path or exact package selector from list_apps"
            );
            if name == "uninstall_app" {
                Operation::UninstallApp(args)
            } else {
                Operation::LaunchApp(args)
            }
        }
        "install_font" | "uninstall_font" => {
            let args: FontArgs = serde_json::from_value(args)?;
            bounded_text(&args.id, "id", 256)?;
            if name == "install_font" {
                Operation::InstallFont(args)
            } else {
                Operation::UninstallFont(args)
            }
        }
        _ => bail!("Unknown tool: {name}"),
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CallParams {
    name: String,
    #[serde(default = "empty_object")]
    arguments: Value,
    #[serde(rename = "_meta")]
    _meta: Option<serde_json::Map<String, Value>>,
}

fn empty_object() -> Value {
    json!({})
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListParams {
    cursor: Option<String>,
    #[serde(rename = "_meta")]
    _meta: Option<serde_json::Map<String, Value>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PingParams {
    #[serde(rename = "_meta")]
    _meta: Option<serde_json::Map<String, Value>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct InitializeParams {
    protocol_version: String,
    capabilities: serde_json::Map<String, Value>,
    client_info: ClientInfo,
}

#[derive(Deserialize)]
struct ClientInfo {
    name: String,
    version: String,
}

#[derive(Default)]
enum Lifecycle {
    #[default]
    New,
    AwaitingInitialized(String),
    Ready(String),
}

#[derive(Default)]
struct Session {
    lifecycle: Lifecycle,
}

fn response_error(id: Value, code: i32, message: impl Into<String>) -> Value {
    json!({"jsonrpc":"2.0", "id":id, "error":{"code":code,"message":message.into()}})
}

fn response_ok(id: Value, result: Value) -> Value {
    json!({"jsonrpc":"2.0", "id":id, "result":result})
}

impl Session {
    fn handle(&mut self, raw: &[u8], operations: &mut impl Operations) -> Option<Value> {
        let request: Value = match serde_json::from_slice(raw) {
            Ok(request) => request,
            Err(_) => return Some(response_error(Value::Null, -32700, "Parse error")),
        };
        let Some(object) = request.as_object() else {
            return Some(response_error(
                Value::Null,
                -32600,
                "Expected a JSON-RPC object; batches are not supported",
            ));
        };
        let id = object.get("id");
        let valid_id = id
            .filter(|v| v.is_string() || v.is_i64() || v.is_u64())
            .cloned();
        if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
            || object.get("method").and_then(Value::as_str).is_none()
            || (id.is_some() && valid_id.is_none())
            || object.contains_key("result")
            || object.contains_key("error")
        {
            return Some(response_error(
                valid_id.unwrap_or(Value::Null),
                -32600,
                "Invalid JSON-RPC request",
            ));
        }
        let method = object["method"].as_str().unwrap_or_default();
        let params = object.get("params").cloned().unwrap_or_else(empty_object);
        // Notifications must never execute tools, even if they use a request
        // method name. They never receive a response.
        let Some(id) = valid_id else {
            if method == "notifications/initialized"
                && serde_json::from_value::<PingParams>(params).is_ok()
                && let Lifecycle::AwaitingInitialized(version) = &self.lifecycle
            {
                self.lifecycle = Lifecycle::Ready(version.clone());
            }
            return None;
        };
        if !params.is_object() {
            return Some(response_error(id, -32602, "params must be an object"));
        }
        if method == "ping" {
            return Some(match serde_json::from_value::<PingParams>(params) {
                Ok(_) => response_ok(id, json!({})),
                Err(error) => response_error(id, -32602, error.to_string()),
            });
        }
        if method == "initialize" {
            return Some(self.initialize(id, params));
        }
        let Lifecycle::Ready(version) = &self.lifecycle else {
            return Some(response_error(
                id,
                -32002,
                "Initialize and send notifications/initialized before calling tools",
            ));
        };
        Some(match method {
            "tools/list" => match serde_json::from_value::<ListParams>(params) {
                Ok(params) if params.cursor.is_none() => {
                    response_ok(id, json!({"tools": tool_list(version)}))
                }
                Ok(_) => {
                    response_error(id, -32602, "This server has one page of tools; omit cursor")
                }
                Err(error) => response_error(id, -32602, error.to_string()),
            },
            "tools/call" => match serde_json::from_value::<CallParams>(params) {
                Ok(params) => match parse_operation(&params.name, params.arguments) {
                    Ok(operation) => {
                        response_ok(id, tool_result(operations.execute(operation), version))
                    }
                    Err(error) => response_error(id, -32602, format!("{error:#}")),
                },
                Err(error) => response_error(id, -32602, error.to_string()),
            },
            _ => response_error(id, -32601, format!("Method not found: {method}")),
        })
    }

    fn initialize(&mut self, id: Value, params: Value) -> Value {
        if !matches!(self.lifecycle, Lifecycle::New) {
            return response_error(id, -32600, "Session is already initialized");
        }
        let params: InitializeParams = match serde_json::from_value(params) {
            Ok(params) => params,
            Err(error) => return response_error(id, -32602, error.to_string()),
        };
        let date = &params.protocol_version;
        let date_valid = date.len() == 10
            && date.bytes().enumerate().all(|(i, c)| {
                if i == 4 || i == 7 {
                    c == b'-'
                } else {
                    c.is_ascii_digit()
                }
            })
            && chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d").is_ok();
        if !date_valid
            || bounded_text(&params.client_info.name, "clientInfo.name", 256).is_err()
            || bounded_text(&params.client_info.version, "clientInfo.version", 256).is_err()
        {
            return response_error(id, -32602, "Invalid protocolVersion or clientInfo");
        }
        let _ = params.capabilities; // No optional client capabilities are needed.
        // MCP negotiation: unsupported versions receive our latest supported
        // version; the client must accept it before notifying initialized.
        let version = if VERSIONS.contains(&date.as_str()) {
            date.as_str()
        } else {
            LATEST
        };
        self.lifecycle = Lifecycle::AwaitingInitialized(version.to_string());
        response_ok(
            id,
            json!({
                "protocolVersion": version,
                "capabilities": {"tools": {"listChanged": false}},
                "serverInfo": {"name":"craft-hub", "version":env!("CARGO_PKG_VERSION")},
                "instructions":"Manage Craft apps and fonts through the same operations as Craft Hub. Read cached catalogs first. Refresh only when requested. Install/uninstall/launch/connect tools act only on the explicit arguments; request user approval in your client before changes. Reconnect an app integration after updating its CLI."
            }),
        )
    }
}

fn tool_result(result: Result<Value>, version: &str) -> Value {
    match result {
        Ok(data) => {
            let mut result =
                json!({"content":[{"type":"text","text":data.to_string()}],"isError":false});
            if version == "2025-06-18" {
                result["structuredContent"] = data;
            }
            result
        }
        Err(error) => {
            json!({"content":[{"type":"text","text":format!("{error:#}")}],"isError":true})
        }
    }
}

fn tool_list(version: &str) -> Vec<Value> {
    let string = |description: &str, max: usize| json!({"type":"string","minLength":1,"maxLength":max,"description":description});
    let id = || json!({"type":"string","minLength":1,"maxLength":80,"pattern":"^[a-z0-9][a-z0-9-]*$","description":"Exact app_id from list_apps, or craft-hub for its own integration."});
    let app = || json!({"app_id":id()});
    let client = || json!({"type":"string","enum":integrations::Client::ALL,"default":"codex","description":"User-scoped client. Codex shares settings across desktop/CLI/IDE; kilo targets modern shared config. Legacy Kilo targets require an existing settings file. Claude Desktop on Linux requires a compatible client configuration."});
    let integration = || json!({"app_id":id(),"client":client()});
    let install = json!({"app_id":id(),"tag":string("Exact release tag from list_releases.",256),"asset_name":string("Exact compatible release asset filename, not a URL.",512),
        "mode":{"type":"string","enum":["replace","parallel"],"default":"replace","description":"parallel keeps other versions and creates a separate XDG profile; AppImage only."},
        "copy_from":string("Optional exact installation selector from list_apps for the same app. Copies recognized XDG settings/data into the new profile; parallel only. Omit for a clean profile.",4096),
        "copy_plugins":{"type":"boolean","default":false,"description":"Include plugin/extension directories when copying a profile. Compatibility is not guaranteed; external paths are not copied."}});
    let path = || json!({"app_id":id(),"install_path":string("Exact installation path or package selector (such as deb:pdfcraft) returned by list_apps.",4096)});
    let font = || json!({"id":string("Exact font family ID returned by list_fonts.",256)});
    // name, description, properties, required, read-only, destructive, idempotent, open-world
    let definitions = vec![
        (
            "list_apps",
            "Read compact Craft app summaries and installations, with release_count and latest_release {tag, prerelease, published_at} (null without cached releases). Latest follows backend release order and may be a prerelease. Includes system, checked_at and warnings. Use list_releases for release history, notes and assets. No network refresh.",
            json!({}),
            vec![],
            true,
            false,
            true,
            false,
        ),
        (
            "list_releases",
            "Read cached releases and assets for one catalog app. History may be partial until refresh_releases is explicitly requested. Does not refresh or install.",
            app(),
            vec!["app_id"],
            true,
            false,
            true,
            false,
        ),
        (
            "refresh_releases",
            "Fetch/revalidate the complete published release history of one requested catalog app, including prereleases returned by GitHub's history endpoint. Retains previous cache on failure. Does not install. Only call when history is requested.",
            app(),
            vec!["app_id"],
            false,
            false,
            true,
            true,
        ),
        (
            "refresh_catalog",
            "Check latest stable releases with ETags and public-page/SHA256SUMS fallback on API quota exhaustion. Optional include_prereleases reads one recent page instead. Never loads full history; preserves cached older releases. Returns compact app summaries. Does not install apps.",
            json!({"include_prereleases":{"type":"boolean","default":false}}),
            vec![],
            false,
            false,
            true,
            true,
        ),
        (
            "install_app",
            "Install one exact release. Default mode=replace updates/downgrades the primary installation. mode=parallel is AppImage-only, keeps existing versions, and pins the new version with separate XDG settings. A retained profile is reused on reinstall. Profiles are not a sandbox; non-XDG data may still be shared. Never auto-connects MCP.",
            install,
            vec!["app_id", "tag", "asset_name"],
            false,
            true,
            false,
            true,
        ),
        (
            "uninstall_app",
            "Remove the exact selected installation. Does not remove other installations or disconnect MCP.",
            path(),
            vec!["app_id", "install_path"],
            false,
            true,
            false,
            false,
        ),
        (
            "launch_app",
            "Launch exactly the selected installed app.",
            path(),
            vec!["app_id", "install_path"],
            false,
            false,
            false,
            true,
        ),
        (
            "list_fonts",
            "Read one page of cached font families and installation status. Optional query matches name, ID or category by case-insensitive substring; empty query matches all. limit defaults to 50 (1–100), offset defaults to 0 and applies after filtering. Returns total, matching, offset, fonts and next_offset (null at the end). Keep the same query when requesting the next page. No network refresh.",
            json!({
                "query":{"type":"string","maxLength":256,"default":"","description":"Case-insensitive substring in family name, ID or category; surrounding whitespace is ignored."},
                "limit":{"type":"integer","minimum":1,"maximum":100,"default":50},
                "offset":{"type":"integer","minimum":0,"default":0}
            }),
            vec![],
            true,
            false,
            true,
            false,
        ),
        (
            "refresh_fonts",
            "Fetch the font catalog and update its cache. Returns only {count, warnings}; warnings explain stale-cache fallback or partial metadata. Use list_fonts to browse results. Does not install fonts.",
            json!({}),
            vec![],
            false,
            false,
            true,
            true,
        ),
        (
            "install_font",
            "Download and install exactly the selected font family for this user.",
            font(),
            vec!["id"],
            false,
            true,
            false,
            true,
        ),
        (
            "uninstall_font",
            "Remove exactly the selected Craft Hub managed font family.",
            font(),
            vec!["id"],
            false,
            true,
            false,
            false,
        ),
        (
            "list_integrations",
            "Read installed app MCP availability and the selected client's saved configuration status without probing executables. Not a live connection check. Defaults to Codex.",
            json!({"client":client()}),
            vec![],
            true,
            false,
            true,
            false,
        ),
        (
            "connect_integration",
            "Verify the selected installed CLI and connect/reconnect it in the selected client's user settings (Codex by default). Creates a scoped backup. AppImages may be extracted locally; unrelated servers and permissions are preserved. Only call for an explicitly requested client/app.",
            integration(),
            vec!["app_id"],
            false,
            true,
            false,
            false,
        ),
        (
            "disconnect_integration",
            "Remove only the selected Craft Hub managed server entry in the requested client (Codex by default), with a scoped backup. Leaves the installed app, other clients and extracted CLI intact.",
            integration(),
            vec!["app_id"],
            false,
            true,
            true,
            false,
        ),
    ];
    definitions.into_iter().map(|(name, description, properties, required, read_only, destructive, idempotent, open_world)| {
        let mut tool = json!({"name":name,"description":description,"inputSchema":{
            "type":"object","properties":properties,"required":required,"additionalProperties":false
        }});
        if version != "2024-11-05" {
            tool["annotations"] = json!({"readOnlyHint":read_only,"destructiveHint":destructive,
                "idempotentHint":idempotent,"openWorldHint":open_world});
        }
        tool
    }).collect()
}

enum Frame {
    Eof,
    Message(Vec<u8>),
    Oversized,
}

/// Drain an oversized line without ever allocating more than the message limit.
/// The next newline-delimited request remains readable after the error response.
fn read_frame(reader: &mut impl BufRead) -> io::Result<Frame> {
    let mut bytes = Vec::new();
    let mut oversized = false;
    loop {
        let buffer = reader.fill_buf()?;
        if buffer.is_empty() {
            return Ok(if oversized {
                Frame::Oversized
            } else if bytes.is_empty() {
                Frame::Eof
            } else {
                Frame::Message(bytes)
            });
        }
        let newline = buffer.iter().position(|&b| b == b'\n');
        let count = newline.map_or(buffer.len(), |index| index + 1);
        if !oversized {
            if bytes.len().saturating_add(count) > MAX_MESSAGE_BYTES {
                oversized = true;
                bytes.clear();
            } else {
                bytes.extend_from_slice(&buffer[..count]);
            }
        }
        reader.consume(count);
        if newline.is_some() {
            return Ok(if oversized {
                Frame::Oversized
            } else {
                Frame::Message(bytes)
            });
        }
    }
}

fn serve_io(
    mut reader: impl BufRead,
    mut writer: impl Write,
    operations: &mut impl Operations,
) -> Result<()> {
    let mut session = Session::default();
    loop {
        let response = match read_frame(&mut reader)? {
            Frame::Eof => break,
            Frame::Oversized => Some(response_error(
                Value::Null,
                -32600,
                "Message exceeds 1 MiB limit",
            )),
            Frame::Message(bytes) => session.handle(&bytes, operations),
        };
        if let Some(response) = response {
            serde_json::to_writer(&mut writer, &response)?;
            writer.write_all(b"\n")?;
            writer.flush()?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufReader, Cursor};

    fn font_fixture() -> Vec<FontFamily> {
        (0..2056)
            .map(|index| FontFamily {
                id: format!("ofl/font{index:04}"),
                name: format!("Font {index:04}"),
                category: if index % 2 == 0 { "serif" } else { "display" }.into(),
                installed: index == 0,
                styles: 4,
                license: "OFL".into(),
            })
            .collect()
    }

    fn list_font_args(value: Value) -> ListFontsArgs {
        let Operation::ListFonts(args) = parse_operation("list_fonts", value).unwrap() else {
            panic!("wrong operation");
        };
        args
    }

    #[test]
    fn font_pages_default_to_fifty_and_filter_before_offset() {
        let families = font_fixture();
        let page = font_page(&families, &list_font_args(json!({})));
        assert_eq!(page["total"], 2056);
        assert_eq!(page["matching"], 2056);
        assert_eq!(page["offset"], 0);
        assert_eq!(page["fonts"].as_array().unwrap().len(), 50);
        assert_eq!(page["fonts"][0]["installed"], true);
        assert_eq!(page["next_offset"], 50);
        for version in VERSIONS {
            let wire = response_ok(json!(1), tool_result(Ok(page.clone()), version)).to_string();
            assert!(
                wire.len() < 32 * 1024,
                "default font page must stay compact"
            );
        }

        let filtered = font_page(
            &families,
            &list_font_args(json!({"query":"  FONT 000  ","offset":3,"limit":4})),
        );
        assert_eq!(filtered["total"], 2056);
        assert_eq!(filtered["matching"], 10);
        assert_eq!(filtered["offset"], 3);
        assert_eq!(filtered["fonts"][0]["id"], "ofl/font0003");
        assert_eq!(filtered["fonts"][3]["id"], "ofl/font0006");
        assert_eq!(filtered["next_offset"], 7);
        let last = font_page(
            &families,
            &list_font_args(json!({"query":"FONT 000","offset":7,"limit":4})),
        );
        assert_eq!(last["fonts"].as_array().unwrap().len(), 3);
        assert_eq!(last["fonts"][0]["id"], "ofl/font0007");
        assert!(last["next_offset"].is_null());

        let category = font_page(
            &families,
            &list_font_args(json!({"query":"DISPLAY","limit":100})),
        );
        assert_eq!(category["matching"], 1028);
        assert_eq!(category["fonts"].as_array().unwrap().len(), 100);
        let id = font_page(&families, &list_font_args(json!({"query":"OFL/FONT2055"})));
        assert_eq!(id["matching"], 1);
        assert_eq!(id["fonts"][0]["id"], "ofl/font2055");
    }

    #[test]
    fn empty_or_out_of_range_font_pages_end_without_overflow() {
        let families = font_fixture();
        for args in [
            json!({"query":"absent"}),
            json!({"offset":2056}),
            json!({"offset":usize::MAX}),
        ] {
            let page = font_page(&families, &list_font_args(args));
            assert_eq!(page["fonts"], json!([]));
            assert!(page["next_offset"].is_null());
        }
        let page = font_page(&[], &list_font_args(json!({})));
        assert_eq!(page["total"], 0);
        assert_eq!(page["matching"], 0);
        assert!(page["next_offset"].is_null());
    }

    #[test]
    fn font_pagination_arguments_are_strict_and_refresh_stays_unpaginated() {
        for args in [
            json!({"limit":0}),
            json!({"limit":101}),
            json!({"limit":-1}),
            json!({"limit":1.5}),
            json!({"limit":"50"}),
            json!({"limit":null}),
            json!({"offset":-1}),
            json!({"offset":0.5}),
            json!({"offset":"0"}),
            json!({"query":false}),
            json!({"query":"x".repeat(257)}),
            json!({"query":"bad\nquery"}),
            json!({"unknown":true}),
        ] {
            assert!(
                parse_operation("list_fonts", args.clone()).is_err(),
                "{args}"
            );
        }
        assert!(parse_operation("refresh_fonts", json!({"limit":50})).is_err());
        let schema = tool_list(LATEST)
            .into_iter()
            .find(|tool| tool["name"] == "list_fonts")
            .unwrap();
        assert_eq!(schema["inputSchema"]["properties"]["limit"]["maximum"], 100);
        assert_eq!(schema["inputSchema"]["properties"]["limit"]["default"], 50);
        assert_eq!(schema["inputSchema"]["properties"]["offset"]["minimum"], 0);
    }

    #[test]
    fn font_refresh_returns_only_count_and_warnings() {
        let families = font_fixture();
        let summary = font_refresh_summary(&families, Some("Using cached fonts".into()));
        assert_eq!(
            summary,
            json!({"count":2056,"warnings":["Using cached fonts"]})
        );
        assert_eq!(
            font_refresh_summary(&families, None),
            json!({"count":2056,"warnings":[]})
        );
        assert!(summary.get("fonts").is_none());
        assert!(summary.to_string().len() < 128);
    }

    #[test]
    fn app_listing_omits_large_release_history_and_preserves_summary_metadata() {
        let release = json!({
            "tag":"v2.0.0-rc.1", "name":"Release", "prerelease":true,
            "published_at":"2026-10-10T00:00:00Z", "notes":"historical-notes-sentinel".repeat(1024),
            "url":"https://example.invalid/release",
            "assets":[{"name":"private-asset-sentinel.AppImage", "url":"https://example.invalid/asset",
                "size":123, "digest":null, "os":"linux", "arch":"x86_64", "format":"appimage", "compatible":true}]
        });
        let snapshot: Snapshot = serde_json::from_value(json!({
            "system":{"os":"linux","distro":"test","arch":"x86_64","recommended_format":"appimage"},
            "checked_at":123, "warnings":["cached data"],
            "apps":[{
                "id":"wordcraft", "name":"WordCraft", "description":"Documents", "category":"Documents", "maturity":"Alpha",
                "icon_path":null, "error":"refresh unavailable", "mcp_supported":true,
                "installations":[{"format":"deb","path":"deb:wordcraft","scope":"system","version":"1.0.0"}],
                "releases":vec![release; 100]
            }]
        })).unwrap();
        assert!(serde_json::to_vec(&snapshot).unwrap().len() > 1024 * 1024);
        let summary = app_summaries(&snapshot);
        let app = &summary["apps"][0];
        for key in [
            "id",
            "name",
            "description",
            "category",
            "maturity",
            "installations",
            "error",
            "mcp_supported",
        ] {
            assert_eq!(
                app[key],
                serde_json::to_value(&snapshot.apps[0]).unwrap()[key]
            );
        }
        assert_eq!(app["release_count"], 100);
        assert_eq!(
            app["latest_release"],
            json!({"tag":"v2.0.0-rc.1","prerelease":true,"published_at":"2026-10-10T00:00:00Z"})
        );
        assert_eq!(summary["checked_at"], 123);
        assert_eq!(summary["warnings"], json!(["cached data"]));
        assert_eq!(summary["system"]["os"], "linux");
        assert!(app.get("releases").is_none());
        for version in VERSIONS {
            // Newer protocol responses carry both text and structured content.
            let wire = response_ok(json!(1), tool_result(Ok(summary.clone()), version)).to_string();
            assert!(wire.len() < 4096);
            assert!(!wire.contains("historical-notes-sentinel"));
            assert!(!wire.contains("private-asset-sentinel"));
        }
        let mut empty = snapshot;
        empty.apps[0].releases.clear();
        let summary = app_summaries(&empty);
        assert_eq!(summary["apps"][0]["release_count"], 0);
        assert!(summary["apps"][0]["latest_release"].is_null());
    }

    #[derive(Default)]
    struct FakeOperations {
        calls: Vec<Operation>,
        fail: bool,
    }
    impl Operations for FakeOperations {
        fn execute(&mut self, operation: Operation) -> Result<Value> {
            self.calls.push(operation);
            if self.fail {
                bail!("intentional backend failure");
            }
            Ok(json!({"ok":true}))
        }
    }

    fn send(
        session: &mut Session,
        operations: &mut FakeOperations,
        request: Value,
    ) -> Option<Value> {
        session.handle(&serde_json::to_vec(&request).unwrap(), operations)
    }

    fn initialize(session: &mut Session, operations: &mut FakeOperations, version: &str) -> Value {
        send(session, operations, json!({"jsonrpc":"2.0","id":0,"method":"initialize","params":{
            "protocolVersion":version,"capabilities":{},"clientInfo":{"name":"test","version":"1"}
        }})).unwrap()
    }

    fn ready() -> (Session, FakeOperations) {
        let mut session = Session::default();
        let mut operations = FakeOperations::default();
        initialize(&mut session, &mut operations, LATEST);
        send(
            &mut session,
            &mut operations,
            json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        );
        (session, operations)
    }

    #[test]
    fn lifecycle_negotiates_and_requires_initialized_notification() {
        for version in VERSIONS {
            let mut session = Session::default();
            let mut operations = FakeOperations::default();
            let list = json!({"jsonrpc":"2.0","id":"list","method":"tools/list"});
            assert_eq!(
                send(&mut session, &mut operations, list.clone()).unwrap()["error"]["code"],
                -32002
            );
            assert_eq!(
                initialize(&mut session, &mut operations, version)["result"]["protocolVersion"],
                *version
            );
            assert_eq!(
                send(&mut session, &mut operations, list.clone()).unwrap()["error"]["code"],
                -32002
            );
            assert!(
                send(
                    &mut session,
                    &mut operations,
                    json!({"jsonrpc":"2.0","method":"notifications/initialized"})
                )
                .is_none()
            );
            let result = send(&mut session, &mut operations, list).unwrap();
            assert_eq!(result["id"], "list");
            assert_eq!(result["result"]["tools"].as_array().unwrap().len(), 14);
            assert!(operations.calls.is_empty());
            assert!(
                initialize(&mut session, &mut operations, version)
                    .get("error")
                    .is_some()
            );
        }
        let mut session = Session::default();
        let mut operations = FakeOperations::default();
        assert_eq!(
            initialize(&mut session, &mut operations, "invalid")["error"]["code"],
            -32602
        );
        assert_eq!(
            initialize(&mut session, &mut operations, "2030-01-01")["result"]["protocolVersion"],
            LATEST
        );
    }

    #[test]
    fn invalid_or_notification_calls_do_not_execute_any_operation() {
        let (mut session, mut operations) = ready();
        for arguments in [
            json!({}),
            json!({"app_id":"pdfcraft","tag":"v1","asset_name":"x.AppImage","mode":"invalid"}),
            json!({"app_id":"pdfcraft","tag":"v1","asset_name":"x.deb","mode":"parallel"}),
            json!({"app_id":"pdfcraft","tag":"v1","asset_name":"x.AppImage","copy_from":"/tmp/source"}),
            json!({"app_id":"pdfcraft","tag":"v1","asset_name":"x.AppImage","mode":"parallel","copy_from":"deb:wordcraft"}),
            json!({"app_id":"pdfcraft","tag":"v1","asset_name":"x","shell":"bad"}),
            json!({"app_id":"../bad","tag":"v1","asset_name":"x"}),
            json!({"app_id":"pdfcraft","tag":"v1","asset_name":"../bad"}),
            Value::Null,
        ] {
            let result = send(
                &mut session,
                &mut operations,
                json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
                "params":{"name":"install_app","arguments":arguments}}),
            )
            .unwrap();
            assert_eq!(result["error"]["code"], -32602);
        }
        assert!(send(&mut session, &mut operations, json!({"jsonrpc":"2.0","method":"tools/call",
            "params":{"name":"uninstall_app","arguments":{"app_id":"pdfcraft","install_path":"/tmp/app"}}})).is_none());
        assert!(operations.calls.is_empty());
    }

    #[test]
    fn only_the_requested_action_runs_and_failures_are_tool_errors() {
        let (mut session, mut operations) = ready();
        let request = json!({"jsonrpc":"2.0","id":42,"method":"tools/call","params":{
            "name":"install_app","arguments":{"app_id":"pdfcraft","tag":"v1.2.3","asset_name":"PdfCraft.AppImage"}}});
        let response = send(&mut session, &mut operations, request.clone()).unwrap();
        assert_eq!(response["result"]["isError"], false);
        assert_eq!(response["result"]["structuredContent"]["ok"], true);
        assert_eq!(operations.calls.len(), 1);
        let Operation::InstallApp(args) = &operations.calls[0] else {
            panic!("wrong operation");
        };
        assert_eq!(
            (&*args.app_id, &*args.tag, &*args.asset_name),
            ("pdfcraft", "v1.2.3", "PdfCraft.AppImage")
        );
        operations.fail = true;
        let response = send(&mut session, &mut operations, request).unwrap();
        assert_eq!(response["result"]["isError"], true);
        assert!(response.get("error").is_none());
    }

    #[test]
    fn parallel_install_arguments_reach_the_shared_operation_unchanged() {
        let operation = parse_operation("install_app", json!({"app_id":"pdfcraft","tag":"v0.2.0","asset_name":"PdfCraft.AppImage","mode":"parallel","copy_from":"/tmp/PdfCraft.AppImage","copy_plugins":true})).unwrap();
        let Operation::InstallApp(args) = operation else {
            panic!("Wrong operation")
        };
        assert_eq!(args.mode, InstallMode::Parallel);
        assert_eq!(args.copy_from.as_deref(), Some("/tmp/PdfCraft.AppImage"));
        assert!(args.copy_plugins);
    }

    #[test]
    fn strict_arguments_cover_every_tool() {
        for tool in tool_list(LATEST) {
            let name = tool["name"].as_str().unwrap();
            assert!(
                parse_operation(name, json!({"unexpected":true})).is_err(),
                "{name}"
            );
            assert_eq!(tool["inputSchema"]["additionalProperties"], false);
            if name.starts_with("uninstall_") || name == "install_app" {
                assert_eq!(tool["annotations"]["destructiveHint"], true);
                assert_eq!(tool["annotations"]["readOnlyHint"], false);
            }
        }
        assert!(parse_operation("unknown", json!({})).is_err());
        assert!(tool_list("2024-11-05")[0].get("annotations").is_none());
        assert!(
            tool_result(Ok(json!({"x":1})), "2025-03-26")
                .get("structuredContent")
                .is_none()
        );
    }

    #[test]
    fn refresh_and_client_arguments_are_opt_in_and_strict() {
        let Operation::RefreshCatalog(args) =
            parse_operation("refresh_catalog", json!({})).unwrap()
        else {
            panic!("wrong operation")
        };
        assert!(!args.include_prereleases);
        assert!(parse_operation("refresh_catalog", json!({"include_prereleases":"yes"})).is_err());
        assert!(parse_operation("refresh_releases", json!({"app_id":"../bad"})).is_err());
        let Operation::ConnectIntegration(args) =
            parse_operation("connect_integration", json!({"app_id":"craft-hub"})).unwrap()
        else {
            panic!("wrong operation")
        };
        assert_eq!(args.client, integrations::Client::Codex);
        for client in integrations::Client::ALL {
            assert!(
                parse_operation(
                    "connect_integration",
                    json!({"app_id":"craft-hub","client":client})
                )
                .is_ok()
            );
            assert!(parse_operation("list_integrations", json!({"client":client})).is_ok());
        }
        for invalid in [
            json!({"client":"unknown"}),
            json!({"client":null}),
            json!({"client":"kilo","auto_approve":true}),
        ] {
            assert!(parse_operation("list_integrations", invalid).is_err());
        }
    }

    #[test]
    fn package_installation_selectors_match_the_selected_app() {
        for selected in [
            "deb:pdfcraft",
            "rpm:pdfcraft",
            "flatpak:pdfcraft",
            "flatpak:user:ai.storyteller.pdfcraft",
            "flatpak:system:ai.storyteller.pdfcraft",
            "/tmp/PdfCraft.AppImage",
        ] {
            assert!(
                parse_operation(
                    "uninstall_app",
                    json!({"app_id":"pdfcraft","install_path":selected})
                )
                .is_ok(),
                "{selected}"
            );
        }
        for selected in [
            "deb:wordcraft",
            "relative/file",
            "flatpak:user:ai.storyteller.wordcraft",
            "deb:pdfcraft;id",
            "flatpak:arbitrary:pdfcraft",
        ] {
            assert!(
                parse_operation(
                    "uninstall_app",
                    json!({"app_id":"pdfcraft","install_path":selected})
                )
                .is_err(),
                "{selected}"
            );
        }
    }

    #[test]
    fn malformed_messages_and_ids_are_handled_without_panics() {
        let mut session = Session::default();
        let mut operations = FakeOperations::default();
        assert_eq!(
            session.handle(b"{", &mut operations).unwrap()["error"]["code"],
            -32700
        );
        for raw in [
            b"[]".as_slice(),
            b"null",
            b"{\"jsonrpc\":\"2.0\",\"id\":null,\"method\":\"ping\"}",
            b"{\"jsonrpc\":\"2.0\",\"id\":1.5,\"method\":\"ping\"}",
            b"{\"jsonrpc\":\"2.0\",\"id\":{},\"method\":\"ping\"}",
        ] {
            let response = session.handle(raw, &mut operations).unwrap();
            assert_eq!(response["error"]["code"], -32600);
            assert!(response["id"].is_null());
        }
        for id in [json!(0), json!(-3), json!(u64::MAX), json!("request-1")] {
            let response = send(
                &mut session,
                &mut operations,
                json!({"jsonrpc":"2.0","id":id,"method":"ping"}),
            )
            .unwrap();
            assert_eq!(response["id"], id);
            assert_eq!(response["result"], json!({}));
        }
        assert!(operations.calls.is_empty());
    }

    #[test]
    fn oversized_lines_are_bounded_and_next_frame_survives() {
        let mut input = vec![b'x'; MAX_MESSAGE_BYTES + 2048];
        input.extend_from_slice(b"\n{\"jsonrpc\":\"2.0\",\"id\":\"next\",\"method\":\"ping\"}\n");
        let mut output = Vec::new();
        let mut operations = FakeOperations::default();
        serve_io(
            BufReader::with_capacity(17, Cursor::new(input)),
            &mut output,
            &mut operations,
        )
        .unwrap();
        let responses: Vec<Value> = String::from_utf8(output)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(responses.len(), 2);
        assert_eq!(responses[0]["error"]["code"], -32600);
        assert_eq!(responses[1]["id"], "next");
        assert!(operations.calls.is_empty());
    }
}
