// Craft Hub – supported MCP client configuration targets.
//
// @author    Mihai Calin Simion <simion.mihai.calin@gmail.com> | https://smcstylus.com
// @copyright Copyright (c) 2026 Mihai Calin Simion
// @license   MIT, see the LICENSE file
// @link      https://github.com/smcstylus/craft-hub

//! User-scoped client targets; never write project policy, credentials or approvals.
use super::*;
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Client {
    #[default]
    Codex,
    ClaudeCode,
    ClaudeDesktop,
    Kilo,
    KiloVscodeLegacy,
    KiloAntigravityLegacy,
}

impl Client {
    pub const ALL: [Self; 6] = [
        Self::Codex,
        Self::ClaudeCode,
        Self::ClaudeDesktop,
        Self::Kilo,
        Self::KiloVscodeLegacy,
        Self::KiloAntigravityLegacy,
    ];

    pub fn parse(id: &str) -> Result<Self> {
        serde_json::from_value(json!(id)).context("Unknown MCP client")
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Codex => "Codex · Desktop / CLI / IDE",
            Self::ClaudeCode => "Claude Code · CLI / IDE",
            Self::ClaudeDesktop => "Claude Desktop",
            Self::Kilo => "Kilo Code · Desktop / CLI / IDE",
            Self::KiloVscodeLegacy => "Kilo Code · VS Code (legacy)",
            Self::KiloAntigravityLegacy => "Kilo Code · Antigravity (legacy)",
        }
    }

    pub fn visible(self) -> bool {
        !self.legacy() || self.path().is_ok_and(|p| p.is_file())
    }
    fn legacy(self) -> bool {
        matches!(self, Self::KiloVscodeLegacy | Self::KiloAntigravityLegacy)
    }
    fn container(self) -> &'static str {
        if self == Self::Kilo {
            "mcp"
        } else {
            "mcpServers"
        }
    }

    pub fn path(self) -> Result<PathBuf> {
        let home = dirs::home_dir().context("Cannot determine home directory")?;
        let config = dirs::config_dir().context("Cannot determine user config directory")?;
        let path = match self {
            Self::Codex => config_path()?,
            Self::ClaudeCode => std::env::var_os("CLAUDE_CONFIG_DIR")
                .map(PathBuf::from)
                .map(|p| p.join(".claude.json"))
                .unwrap_or_else(|| home.join(".claude.json")),
            Self::ClaudeDesktop => config.join("Claude/claude_desktop_config.json"),
            Self::Kilo => {
                ensure!(
                    std::env::var_os("KILO_CONFIG_CONTENT").is_none(),
                    "KILO_CONFIG_CONTENT overrides file settings; configure MCP in Kilo directly"
                );
                if let Some(path) = std::env::var_os("KILO_CONFIG") {
                    PathBuf::from(path)
                } else {
                    let root = std::env::var_os("KILO_CONFIG_DIR")
                        .map(PathBuf::from)
                        .unwrap_or_else(|| config.join("kilo"));
                    ["kilo.jsonc", "kilo.json", "config.json"]
                        .iter()
                        .map(|name| root.join(name))
                        .find(|p| p.exists())
                        .unwrap_or_else(|| root.join("kilo.jsonc"))
                }
            }
            Self::KiloVscodeLegacy => {
                config.join("Code/User/globalStorage/kilocode.kilo-code/settings/mcp_settings.json")
            }
            Self::KiloAntigravityLegacy => config.join(
                "Antigravity/User/globalStorage/kilocode.kilo-code/settings/mcp_settings.json",
            ),
        };
        ensure!(path.is_absolute(), "MCP config path must be absolute");
        Ok(path)
    }

    pub fn ready(self) -> Result<()> {
        let path = self.path()?;
        if self.legacy() {
            ensure!(
                path.is_file(),
                "No legacy Kilo settings detected; use the shared Kilo client"
            );
        }
        #[cfg(target_os = "linux")]
        if self == Self::ClaudeDesktop {
            ensure!(
                path.parent().is_some_and(Path::is_dir),
                "Claude Desktop Linux configuration was not detected. Install/open a compatible Linux desktop client first; official desktop support is platform-dependent"
            );
        }
        Ok(())
    }

    pub(super) fn read(self) -> Result<Config> {
        let path = self.path()?;
        if self == Self::Codex {
            return Ok(Config::Toml(read_config(&path)?.1));
        }
        let doc = read_json(&path, self == Self::Kilo)?;
        // Validate the selected container even when no app entry exists yet.
        doc.entry(self.container(), HUB_ID)?;
        Ok(Config::Json {
            doc,
            receipts: receipts(&path)?,
            client: self,
        })
    }

    pub(super) fn edit(self, id: &str, cli: Option<&Path>) -> Result<Option<PathBuf>> {
        if self == Self::Codex {
            edit_config(&self.path()?, id, cli)
        } else {
            edit_json(&self.path()?, self, id, cli)
        }
    }
}

pub(super) enum Config {
    Toml(DocumentMut),
    Json {
        doc: jsonc::Document,
        receipts: BTreeMap<String, Vec<Value>>,
        client: Client,
    },
}

impl Config {
    pub fn check(&self, id: &str) -> Result<()> {
        match self {
            Self::Toml(doc) => {
                if let Some(entry) = server(doc, id) {
                    ensure!(
                        managed(entry, id),
                        "An unrelated Codex server already uses this ID; left unchanged"
                    );
                }
            }
            Self::Json {
                doc,
                receipts,
                client,
            } => {
                if let Some(entry) = doc.entry(client.container(), id)? {
                    ensure!(
                        receipts.get(id).is_some_and(|known| known.contains(entry)),
                        "An unrelated or externally modified server uses this ID; left unchanged"
                    );
                }
            }
        }
        Ok(())
    }
    pub fn contains(&self, id: &str) -> bool {
        match self {
            Self::Toml(doc) => server(doc, id).is_some(),
            Self::Json { doc, client, .. } => doc
                .value
                .get(client.container())
                .and_then(|v| v.get(id))
                .is_some(),
        }
    }
    pub fn detail(&self, id: &str) -> (bool, String) {
        match self {
            Self::Toml(doc) => connection_detail(doc, id),
            Self::Json { doc, client, .. } => {
                if let Err(error) = self.check(id) {
                    return (false, error.to_string());
                }
                let Some(entry) = doc.value.get(client.container()).and_then(|v| v.get(id)) else {
                    return (false, "Not configured in this client.".into());
                };
                let command = json_command(entry);
                let args_ok = if *client == Client::Kilo {
                    entry["command"]
                        .as_array()
                        .is_some_and(|a| a.len() == 2 && a[1] == "mcp")
                } else {
                    entry["args"] == json!(["mcp"])
                };
                let enabled = entry["enabled"] != false && entry["disabled"] != true;
                let connected = enabled
                    && args_ok
                    && command
                        .is_some_and(|p| Path::new(p).is_absolute() && is_executable(Path::new(p)));
                (connected, if connected { "Configured for local stdio. Restart this client to load changes. Reconnect after an app update or move. This is configuration status, not a live handshake; project settings and client policy may override it." } else { "The saved connection is disabled or its CLI is missing. Reconnect and restart the client." }.into())
            }
        }
    }
    pub fn references(&self) -> DocumentMut {
        match self {
            Self::Toml(doc) => doc.clone(),
            Self::Json { doc, client, .. } => {
                let mut result = DocumentMut::new();
                if let Some(entries) = doc.value.get(client.container()).and_then(Value::as_object)
                {
                    for (id, entry) in entries {
                        if let Some(command) = json_command(entry) {
                            result["mcp_servers"][id]["command"] = value(command);
                        }
                    }
                }
                result
            }
        }
    }
}

fn json_command(entry: &Value) -> Option<&str> {
    entry["command"]
        .as_str()
        .or_else(|| entry["command"].get(0).and_then(Value::as_str))
}

fn read_text(path: &Path) -> Result<String> {
    no_symlinks(path)?;
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(String::new()),
        Err(e) => return Err(e.into()),
    };
    ensure!(
        meta.is_file() && meta.len() <= CONFIG_LIMIT,
        "Settings must be a regular file of at most 4 MiB"
    );
    user_owned(&meta)?;
    let mut text = String::new();
    File::open(path)?
        .take(CONFIG_LIMIT + 1)
        .read_to_string(&mut text)?;
    ensure!(text.len() as u64 <= CONFIG_LIMIT, "Settings exceed 4 MiB");
    Ok(text)
}
fn read_json(path: &Path, comments: bool) -> Result<jsonc::Document> {
    jsonc::Document::parse(read_text(path)?, comments)
}
fn receipt_path(path: &Path) -> Result<PathBuf> {
    Ok(path.with_file_name(format!(
        ".craft-hub-{}.managed.json",
        path.file_name()
            .and_then(|n| n.to_str())
            .context("Invalid config filename")?
    )))
}
fn receipts(path: &Path) -> Result<BTreeMap<String, Vec<Value>>> {
    let text = read_text(&receipt_path(path)?)?;
    if text.is_empty() {
        Ok(BTreeMap::new())
    } else {
        Ok(serde_json::from_str(&text)
            .context("Invalid Craft Hub ownership receipt; settings left unchanged")?)
    }
}
fn replace(path: &Path, before: &str, after: &str, preserve_mode: bool) -> Result<()> {
    let parent = path.parent().context("Missing config parent")?;
    let mut temp = NamedTempFile::new_in(parent)?;
    if preserve_mode && path.exists() {
        temp.as_file()
            .set_permissions(fs::metadata(path)?.permissions())?;
    }
    temp.write_all(after.as_bytes())?;
    temp.as_file().sync_all()?;
    ensure!(
        read_text(path)? == before,
        "Settings changed concurrently; retry"
    );
    temp.persist(path).map_err(|e| e.error)?;
    File::open(parent)?.sync_all()?;
    Ok(())
}

fn edit_json(path: &Path, client: Client, id: &str, cli: Option<&Path>) -> Result<Option<PathBuf>> {
    let before = read_text(path)?;
    let doc = jsonc::Document::parse(before.clone(), client == Client::Kilo)?;
    let old = doc.entry(client.container(), id)?.cloned();
    if cli.is_none() && old.is_none() {
        return Ok(None);
    }
    let parent = path.parent().context("Missing config parent")?;
    private_dir(parent)?;
    let lock_path = parent.join(".craft-hub-mcp.lock");
    no_symlinks(&lock_path)?;
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let lock = options.open(&lock_path)?;
    user_owned(&lock.metadata()?)?;
    lock.try_lock_exclusive()
        .context("Another Craft Hub connection change is in progress")?;
    ensure!(
        read_text(path)? == before,
        "Settings changed concurrently; retry"
    );
    let receipt = receipt_path(path)?;
    let receipt_before = read_text(&receipt)?;
    let mut owned = receipts(path)?;
    if let Some(old) = &old {
        ensure!(
            owned.get(id).is_some_and(|known| known.contains(old)),
            "Refusing to modify an unrelated or externally modified server entry"
        );
    }
    let next = cli
        .map(|cli| -> Result<Value> {
            let command = cli.to_str().context("CLI path is not valid UTF-8")?;
            Ok(if client == Client::Kilo {
                json!({"type":"local","command":[command,"mcp"],"enabled":true})
            } else if client == Client::ClaudeCode {
                json!({"type":"stdio","command":command,"args":["mcp"]})
            } else if client.legacy() {
                json!({"command":command,"args":["mcp"],"disabled":false,"alwaysAllow":[]})
            } else {
                json!({"command":command,"args":["mcp"]})
            })
        })
        .transpose()?;
    if old == next {
        return Ok(None);
    }
    let after = doc.edit(client.container(), id, next.as_ref())?;
    jsonc::Document::parse(after.clone(), client == Client::Kilo)?;
    let mut backup = Builder::new()
        .prefix(".craft-hub-mcp-backup-")
        .suffix(".json")
        .tempfile_in(parent)?;
    backup.write_all(serde_json::to_string_pretty(&json!({"app_id":id,"client":client,"previously_present":old.is_some(),"previous_entry":old}))?.as_bytes())?;
    backup.as_file().sync_all()?;
    let (_, backup_path) = backup.keep()?;
    // Commit a receipt recognizing both states first. A crash/failure leaves the
    // old configuration recognizable and the scoped backup available for recovery.
    owned.insert(id.into(), old.into_iter().chain(next).collect());
    replace(
        &receipt,
        &receipt_before,
        &serde_json::to_string_pretty(&owned)?,
        false,
    )?;
    replace(path, &before, &after, true)?;
    Ok(Some(backup_path))
}

/// Read all supported JSON client files before pruning shared AppImage bundles.
/// Unreadable/invalid settings abort cleanup rather than guessing references.
pub(super) struct References {
    path: PathBuf,
    before: String,
    pub doc: DocumentMut,
}

impl References {
    pub fn unchanged(&self) -> Result<bool> {
        Ok(read_text(&self.path)? == self.before)
    }
}

pub(super) fn extra_references() -> Result<Vec<References>> {
    Client::ALL
        .into_iter()
        .filter(|c| *c != Client::Codex && c.visible())
        .map(|client| {
            let path = client.path()?;
            let before = read_text(&path)?;
            let doc = jsonc::Document::parse(before.clone(), client == Client::Kilo)?;
            doc.entry(client.container(), HUB_ID)?;
            let references = Config::Json {
                doc,
                receipts: BTreeMap::new(),
                client,
            }
            .references();
            Ok(References {
                path,
                before,
                doc: references,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn each_client_roundtrips_with_scoped_backup_and_no_other_changes() -> Result<()> {
        for client in [
            Client::ClaudeCode,
            Client::ClaudeDesktop,
            Client::Kilo,
            Client::KiloVscodeLegacy,
        ] {
            let temp = tempfile::tempdir()?;
            let path = temp.path().join("config.json");
            let text = format!(
                "{{\"preferences\":{{\"secret\":\"unrelated\"}},\"{}\":{{\"other\":{{\"command\":\"elsewhere\"}}}}}}",
                client.container()
            );
            fs::write(&path, &text)?;
            let backup = edit_json(
                &path,
                client,
                "craft-hub",
                Some(Path::new("/opt/craft hub")),
            )?
            .unwrap();
            assert!(!fs::read_to_string(&backup)?.contains("unrelated"));
            let connected = read_json(&path, client == Client::Kilo)?;
            let entry = connected.entry(client.container(), "craft-hub")?.unwrap();
            assert_eq!(json_command(entry), Some("/opt/craft hub"));
            assert!(
                fs::read_to_string(&path)?.contains("\"preferences\":{\"secret\":\"unrelated\"}")
            );
            assert!(
                edit_json(
                    &path,
                    client,
                    "craft-hub",
                    Some(Path::new("/opt/craft hub"))
                )?
                .is_none()
            );
            assert!(edit_json(&path, client, "other", None).is_err());
            edit_json(&path, client, "craft-hub", None)?;
            assert_eq!(
                read_json(&path, client == Client::Kilo)?.value,
                serde_json::from_str::<Value>(&text)?
            );
        }
        Ok(())
    }
    #[test]
    fn conflicts_external_changes_and_symlinks_are_never_overwritten() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("settings.json");
        fs::write(
            &path,
            r#"{"mcpServers":{"craft-hub":{"command":"custom"}}}"#,
        )?;
        let before = fs::read(&path)?;
        assert!(
            edit_json(
                &path,
                Client::ClaudeCode,
                "craft-hub",
                Some(Path::new("/app"))
            )
            .is_err()
        );
        assert_eq!(fs::read(&path)?, before);
        let new = temp.path().join("new.json");
        edit_json(
            &new,
            Client::ClaudeCode,
            "craft-hub",
            Some(Path::new("/app")),
        )?;
        let mut modified: Value = serde_json::from_str(&fs::read_to_string(&new)?)?;
        modified["mcpServers"]["craft-hub"]["command"] = json!("/changed");
        fs::write(&new, modified.to_string())?;
        assert!(edit_json(&new, Client::ClaudeCode, "craft-hub", None).is_err());
        #[cfg(unix)]
        {
            let link = temp.path().join("link.json");
            std::os::unix::fs::symlink(&new, &link)?;
            assert!(edit_json(&link, Client::ClaudeCode, "craft-hub", None).is_err());
        }
        Ok(())
    }

    #[test]
    fn json_client_references_protect_shared_extractions_and_notice_edits() -> Result<()> {
        for client in [Client::ClaudeCode, Client::ClaudeDesktop, Client::Kilo] {
            let temp = tempfile::tempdir()?;
            let path = temp.path().join("client.json");
            let root = temp.path().join("mcp/wordcraft");
            let command = root.join("a".repeat(64)).join("usr/bin/wordcraft-cli");
            edit_json(&path, client, "wordcraft", Some(&command))?;
            let config = Config::Json {
                doc: read_json(&path, client == Client::Kilo)?,
                receipts: receipts(&path)?,
                client,
            };
            let refs = References {
                path: path.clone(),
                before: read_text(&path)?,
                doc: config.references(),
            };
            let mut keep = BTreeSet::new();
            referenced_generations(&refs.doc, &root, &mut keep);
            assert!(keep.contains(&"a".repeat(64)));
            assert!(refs.unchanged()?);
            fs::write(&path, "{}")?;
            assert!(!refs.unchanged()?);
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn common_group_writable_settings_keep_their_mode_and_backups_are_private() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("config.jsonc");
        fs::write(&path, "{ // keep\n \"preferences\": {\"value\": 42},\n}\n")?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o664))?;
        let backup = edit_json(&path, Client::Kilo, "craft-hub", Some(Path::new("/app")))?.unwrap();
        assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o777, 0o664);
        assert_eq!(fs::metadata(backup)?.permissions().mode() & 0o777, 0o600);
        assert_eq!(
            fs::metadata(receipt_path(&path)?)?.permissions().mode() & 0o777,
            0o600
        );
        assert!(fs::read_to_string(&path)?.contains("// keep"));
        Ok(())
    }
}
