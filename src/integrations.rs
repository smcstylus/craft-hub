// Craft Hub – MCP connections to Codex, Claude and Kilo Code.
//
// @author    Mihai Calin Simion <simion.mihai.calin@gmail.com> | https://smcstylus.com
// @copyright Copyright (c) 2026 Mihai Calin Simion
// @license   MIT, see the LICENSE file
// @link      https://github.com/smcstylus/craft-hub

//! User-scoped stdio connections for the installed Craft catalog.
//!
//! Configuration is edited at entry scope. No shell, privilege escalation, or
//! automatic reconnect is used; reconnect explicitly re-detects the installed CLI.
use anyhow::{Context, Result, bail, ensure};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use tempfile::{Builder, NamedTempFile};
use toml_edit::{Array, DocumentMut, Item, Table, value};

use crate::backend::{AppState, Snapshot};
mod clients;
mod jsonc;
pub use clients::Client;

const CONFIG_LIMIT: u64 = 4 * 1024 * 1024;
const HUB_ID: &str = "craft-hub";

#[derive(Clone, Serialize, Deserialize)]
pub struct Integration {
    pub id: String,
    pub name: String,
    pub available: bool,
    pub connected: bool,
    pub detail: String,
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 80
        && id
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
        && id.as_bytes()[0].is_ascii_alphanumeric()
}

fn config_path() -> Result<PathBuf> {
    let directory = match std::env::var_os("CODEX_HOME") {
        Some(path) => PathBuf::from(path),
        None => dirs::home_dir()
            .context("Cannot determine home directory")?
            .join(".codex"),
    };
    ensure!(
        directory.is_absolute(),
        "CODEX_HOME must be an absolute path"
    );
    Ok(directory.join("config.toml"))
}

fn cache_root() -> Result<PathBuf> {
    Ok(dirs::data_local_dir()
        .context("Cannot determine user data directory")?
        .join("craft-hub")
        .join("mcp"))
}

/// Reject links in managed/config paths, including existing ancestors. Executable
/// symlinks inside an extracted bundle are checked separately against its root.
fn no_symlinks(path: &Path) -> Result<()> {
    ensure!(
        path.is_absolute(),
        "Expected absolute path: {}",
        path.display()
    );
    let mut prefix = PathBuf::new();
    for component in path.components() {
        ensure!(
            !matches!(component, Component::ParentDir),
            "Parent traversal is not allowed"
        );
        prefix.push(component);
        match fs::symlink_metadata(&prefix) {
            Ok(meta) => ensure!(
                !meta.file_type().is_symlink(),
                "Refusing symlink: {}",
                prefix.display()
            ),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

fn user_owned(meta: &fs::Metadata) -> Result<()> {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(
            meta.uid() == fs::metadata("/proc/self")?.uid(),
            "Path is not owned by the current user"
        );
        ensure!(meta.mode() & 0o002 == 0, "Path is writable by everyone");
    }
    let _ = meta;
    Ok(())
}

fn private_dir(path: &Path) -> Result<()> {
    no_symlinks(path)?;
    if !path.exists() {
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(path)?;
    }
    let meta = fs::symlink_metadata(path)?;
    ensure!(meta.is_dir(), "Not a directory: {}", path.display());
    user_owned(&meta)
}

fn read_config(path: &Path) -> Result<(String, DocumentMut)> {
    no_symlinks(path)?;
    let text = match fs::symlink_metadata(path) {
        Ok(meta) => {
            ensure!(meta.is_file(), "Config is not a regular file");
            user_owned(&meta)?;
            ensure!(meta.len() <= CONFIG_LIMIT, "Codex config exceeds 4 MiB");
            let mut text = String::new();
            File::open(path)?
                .take(CONFIG_LIMIT + 1)
                .read_to_string(&mut text)?;
            ensure!(
                text.len() as u64 <= CONFIG_LIMIT,
                "Codex config exceeds 4 MiB"
            );
            text
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error.into()),
    };
    let document = text
        .parse::<DocumentMut>()
        .context("Codex config is invalid TOML; left unchanged")?;
    Ok((text, document))
}

fn marker(id: &str) -> String {
    format!("# Managed by Craft Hub: {id}\n")
}

fn server<'a>(doc: &'a DocumentMut, id: &str) -> Option<&'a Item> {
    doc.get("mcp_servers")?.as_table_like()?.get(id)
}

fn managed(entry: &Item, id: &str) -> bool {
    entry
        .as_table()
        .and_then(|t| t.decor().prefix())
        .and_then(|s| s.as_str())
        .is_some_and(|comment| comment.lines().any(|line| line == marker(id).trim_end()))
}

fn connection_detail(doc: &DocumentMut, id: &str) -> (bool, String) {
    let Some(entry) = server(doc, id) else {
        return (false, "Not connected to Codex.".into());
    };
    if !managed(entry, id) {
        return (
            false,
            "An existing Codex entry uses this ID; Craft Hub will not replace it.".into(),
        );
    }
    let enabled = entry.get("enabled").and_then(Item::as_bool) != Some(false);
    let command = entry.get("command").and_then(Item::as_str);
    let args_ok = entry.get("args").and_then(Item::as_array).is_some_and(|a| {
        a.len() == 1 && a.get(0).and_then(toml_edit::Value::as_str) == Some("mcp")
    });
    let executable =
        command.is_some_and(|c| Path::new(c).is_absolute() && is_executable(Path::new(c)));
    let connected = enabled && args_ok && executable;
    let detail = if connected {
        "Connected to Codex. After updating or moving the app, reconnect to detect the new CLI. Restart Codex to load changes."
    } else {
        "The saved connection is disabled or its CLI is missing or changed. Reconnect to detect the CLI, then restart Codex."
    };
    (connected, detail.into())
}

pub fn status(snapshot: &Snapshot) -> Vec<Integration> {
    status_for(Client::Codex, snapshot)
}

pub fn status_for(client: Client, snapshot: &Snapshot) -> Vec<Integration> {
    let config = client.read();
    let ready = client.ready();
    let mut entries = vec![(HUB_ID.to_string(), "Craft Hub".to_string(), true, true)];
    entries.extend(
        snapshot
            .apps
            .iter()
            .filter(|app| app.id != HUB_ID)
            .map(|app| {
                (
                    app.id.clone(),
                    app.name.clone(),
                    app.mcp_supported,
                    app.installations
                        .iter()
                        .any(|i| installation_available(&app.id, &i.format, &i.path)),
                )
            }),
    );
    entries
        .into_iter()
        .map(|(id, name, supported, installed)| {
            let (connected, mut detail) = match &config {
                Ok(doc) => doc.detail(&id),
                Err(error) => (false, format!("Cannot read client settings: {error:#}")),
            };
            let safe = config.as_ref().is_ok_and(|doc| doc.check(&id).is_ok());
            if let Err(error) = &ready { detail = format!("{error:#}. {detail}"); }
            if !supported {
                detail = format!("The catalog does not advertise MCP support for this app. {detail}");
            } else if !installed {
                detail = format!("Install the app as a .deb package or AppImage to enable its MCP CLI. {detail}");
            } else if !connected {
                detail = format!("The catalog advertises MCP support; the CLI is verified when connecting. {detail}");
            }
            Integration {
                available: supported && installed && valid_id(&id) && ready.is_ok() && safe,
                id,
                name,
                connected,
                detail,
            }
        })
        .collect()
}

fn installation_available(id: &str, format: &str, path: &str) -> bool {
    (format.eq_ignore_ascii_case("deb") && path == format!("deb:{id}"))
        || (format.eq_ignore_ascii_case("appimage") && Path::new(path).is_file())
}

/// Connect only catalog-supported, installed apps (or this executable). This does
/// not start the MCP server; probing executes only the selected CLI's `--help`.
pub fn connect(app_id: &str, snapshot: &Snapshot) -> Result<String> {
    connect_for(Client::Codex, app_id, snapshot)
}

pub fn connect_for(client: Client, app_id: &str, snapshot: &Snapshot) -> Result<String> {
    ensure!(valid_id(app_id), "Invalid app ID");
    client.ready()?;
    let app = if app_id == HUB_ID {
        None
    } else {
        let app = snapshot
            .apps
            .iter()
            .find(|app| app.id == app_id)
            .context("Unknown catalog app ID")?;
        ensure!(app.mcp_supported, "This catalog app does not support MCP");
        Some(app)
    };
    // Refuse an unrelated entry before doing expensive extraction.
    let doc = client.read()?;
    doc.check(app_id)?;
    let cache = if app_id == HUB_ID {
        None
    } else {
        Some(cache_root()?)
    };
    // Serialize extraction and pruning for this app, including the config commit.
    let _cache_lock = cache
        .as_ref()
        .map(|root| cache_lock(root, app_id))
        .transpose()?;
    let cli = if app_id == HUB_ID {
        let path = std::env::current_exe()?.canonicalize()?;
        ensure!(
            is_executable(&path),
            "Craft Hub executable is not available"
        );
        path
    } else {
        detect_cli(
            app.context("Missing catalog app")?,
            cache.as_deref().context("Missing app cache directory")?,
        )?
    };
    // External CLIs were probed by detect_cli. The current executable implements
    // `mcp` by contract, without spawning a second Craft Hub process.
    let backup = client.edit(app_id, Some(&cli))?;
    let mut cleanup_note = String::new();
    if let Some(root) = &cache {
        // Read the committed config afresh, retaining every referenced generation
        // plus this app's prior command for one-step rollback.
        match config_path().and_then(|path| {
            prune_generations(
                root,
                app_id,
                &path,
                &doc.references(),
                &clients::extra_references()?,
            )
        }) {
            Ok(removed) if removed > 0 => {
                cleanup_note = format!(
                    " Removed {removed} older unreferenced extraction(s); active and previous CLIs retained. Older extracted copies can be recreated by reconnecting their installed AppImage."
                )
            }
            Err(error) => cleanup_note = format!(" Cache cleanup skipped: {error:#}."),
            _ => (),
        }
    }
    Ok(format!(
        "Configured {app_id} in {} using {} mcp. Restart the client.{}",
        client.label(),
        cli.display(),
        backup
            .map(|p| format!(" Scoped backup: {}.", p.display()))
            .unwrap_or_default()
            + &cleanup_note
    ))
}

pub fn disconnect(app_id: &str) -> Result<String> {
    disconnect_for(Client::Codex, app_id)
}

pub fn disconnect_for(client: Client, app_id: &str) -> Result<String> {
    ensure!(valid_id(app_id), "Invalid app ID");
    // Read-only no-op must not create settings directories.
    let config = client.read()?;
    config.check(app_id)?;
    if !config.contains(app_id) {
        return Ok(format!("{app_id} is not configured in {}.", client.label()));
    }
    let backup = client.edit(app_id, None)?;
    Ok(format!(
        "Disconnected {app_id} from {}. Restart the client.{}",
        client.label(),
        backup
            .map(|p| format!(" Scoped backup: {}.", p.display()))
            .unwrap_or_default()
    ))
}

fn edit_config(path: &Path, id: &str, cli: Option<&Path>) -> Result<Option<PathBuf>> {
    let parent = path.parent().context("Config has no parent")?;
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
    let (before, mut doc) = read_config(path)?;
    let old = server(&doc, id).cloned();
    if let Some(entry) = &old {
        ensure!(
            managed(entry, id),
            "Refusing to modify an unrelated Codex server entry"
        );
    }
    if cli.is_none() && old.is_none() {
        return Ok(None);
    }
    if doc.get("mcp_servers").is_none() {
        doc["mcp_servers"] = Item::Table(Table::new());
    }
    let servers = doc
        .get_mut("mcp_servers")
        .and_then(Item::as_table_like_mut)
        .context("mcp_servers must be a TOML table; config left unchanged")?;
    if let Some(cli) = cli {
        let command = cli.to_str().context("CLI path is not valid UTF-8")?;
        let mut entry = old.clone().unwrap_or_else(|| Item::Table(Table::new()));
        let table = entry
            .as_table_mut()
            .context("Managed server is not a table")?;
        if old.is_none() {
            table.decor_mut().set_prefix(marker(id));
        }
        table.insert("command", value(command));
        let mut args = Array::new();
        args.push("mcp");
        table.insert("args", value(args));
        // Reconnect also re-enables a previously disabled managed connection.
        table.remove("enabled");
        ensure!(
            !table.contains_key("url"),
            "Managed entry contains an HTTP URL; resolve it manually"
        );
        servers.insert(id, entry);
    } else {
        servers.remove(id);
    }
    let after = doc.to_string();
    if before == after {
        return Ok(None);
    }

    // A scoped backup never copies unrelated credentials/settings. It records an
    // absent previous entry explicitly, so first-time connections are reversible.
    let mut backup_doc = DocumentMut::new();
    backup_doc["app_id"] = value(id);
    backup_doc["previously_present"] = value(old.is_some());
    if let Some(entry) = old {
        backup_doc["mcp_servers"] = Item::Table(Table::new());
        backup_doc["mcp_servers"][id] = entry;
    }
    let mut backup = Builder::new()
        .prefix(".craft-hub-mcp-backup-")
        .suffix(".toml")
        .tempfile_in(parent)?;
    backup.write_all(backup_doc.to_string().as_bytes())?;
    backup.as_file().sync_all()?;
    let (_, backup_path) = backup.keep()?;

    let mut replacement = NamedTempFile::new_in(parent)?;
    if path.exists() {
        replacement
            .as_file()
            .set_permissions(fs::metadata(path)?.permissions())?;
    }
    replacement.write_all(after.as_bytes())?;
    replacement.as_file().sync_all()?;
    // The lock serializes Craft Hub writers. Detect other editors before rename.
    ensure!(
        read_config(path)?.0 == before,
        "Codex config changed concurrently; retry the connection change"
    );
    replacement.persist(path).map_err(|e| e.error)?;
    File::open(parent)?.sync_all()?;
    Ok(Some(backup_path))
}

fn is_executable(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn cli_names(id: &str) -> [String; 2] {
    [format!("{id}-cli"), id.to_string()]
}

fn detect_cli(app: &AppState, root: &Path) -> Result<PathBuf> {
    let mut errors = Vec::new();
    // Prefer a package-managed CLI, whose package file list establishes identity.
    for installation in &app.installations {
        let detected = if installation.format.eq_ignore_ascii_case("deb") {
            deb_cli(&app.id, &installation.path)
        } else if installation.format.eq_ignore_ascii_case("appimage") {
            extract_cli(&app.id, Path::new(&installation.path), root)
        } else {
            continue;
        };
        match detected {
            Ok(path) => return Ok(path),
            Err(error) => errors.push(format!("{}: {error:#}", installation.path)),
        }
    }
    bail!(
        "No verified installed MCP CLI for {}. {}",
        app.name,
        errors.join("; ")
    )
}

fn deb_cli(id: &str, installed_path: &str) -> Result<PathBuf> {
    ensure!(
        installed_path == format!("deb:{id}"),
        "Selected package installation does not match {id}"
    );
    let query = Path::new("/usr/bin/dpkg-query");
    ensure!(is_executable(query), "dpkg-query is unavailable");
    let mut status = Command::new(query);
    status.args(["-W", "-f=${Status}", "--", id]);
    ensure!(
        matches!(
            run_bounded(&mut status, Duration::from_secs(10), 64 * 1024)?.trim(),
            "install ok installed" | "hold ok installed"
        ),
        "Package {id} is not installed"
    );
    let mut listing = Command::new(query);
    listing.args(["-L", "--", id]);
    let listing = run_bounded(&mut listing, Duration::from_secs(10), 4 * 1024 * 1024)?;
    let files: Vec<PathBuf> = listing
        .lines()
        .filter(|p| p.starts_with('/'))
        .map(PathBuf::from)
        .collect();
    for name in cli_names(id) {
        for candidate in files
            .iter()
            .filter(|p| p.file_name().is_some_and(|n| n == name.as_str()))
        {
            if is_executable(candidate) && verify_mcp(candidate).is_ok() {
                return Ok(candidate.canonicalize()?);
            }
        }
    }
    bail!("Installed package does not provide a CLI advertising mcp")
}

fn verify_mcp(cli: &Path) -> Result<()> {
    let mut command = Command::new(cli);
    command.arg("--help");
    let help = run_bounded(&mut command, Duration::from_secs(10), 1024 * 1024)?;
    ensure!(
        advertises_mcp(&help, cli),
        "{} --help does not advertise an mcp subcommand. Help: {}",
        cli.display(),
        help.chars().take(3000).collect::<String>()
    );
    Ok(())
}

fn advertises_mcp(help: &str, cli: &Path) -> bool {
    let executable_name = cli.file_name().and_then(|name| name.to_str());
    help.lines().any(|line| {
        let mut words = line.split_whitespace();
        let first = words.next();
        // Accept both clap-style subcommand lists and Craft's full usage lines.
        // A prose mention, URL, or `mcp-server` token is insufficient.
        first == Some("mcp")
            || (first.is_some() && first == executable_name && words.next() == Some("mcp"))
    })
}

fn run_bounded(command: &mut Command, timeout: Duration, limit: u64) -> Result<String> {
    let mut output = tempfile::tempfile()?;
    let mut child = command
        .stdin(Stdio::null())
        .stdout(output.try_clone()?)
        .stderr(output.try_clone()?)
        .spawn()?;
    let started = Instant::now();
    let status = loop {
        if started.elapsed() >= timeout || output.metadata()?.len() > limit {
            let _ = child.kill();
            let _ = child.wait();
            bail!("Command exceeded its time or output limit");
        }
        if let Some(status) = child.try_wait()? {
            break status;
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    ensure!(
        output.metadata()?.len() <= limit,
        "Command output exceeds limit"
    );
    output.seek(SeekFrom::Start(0))?;
    let mut bytes = Vec::new();
    output.take(limit).read_to_end(&mut bytes)?;
    let text = String::from_utf8_lossy(&bytes).into_owned();
    ensure!(
        status.success(),
        "Command failed ({status}): {}",
        text.chars().take(1000).collect::<String>()
    );
    Ok(text)
}

fn image_digest(path: &Path) -> Result<String> {
    no_symlinks(path)?;
    ensure!(is_executable(path), "AppImage is not executable");
    let mut file = File::open(path)?;
    let mut header = [0u8; 11];
    file.read_exact(&mut header)?;
    ensure!(
        &header[..4] == b"\x7fELF" && &header[8..10] == b"AI" && matches!(header[10], 1 | 2),
        "Selected installation is not an AppImage"
    );
    file.seek(SeekFrom::Start(0))?;
    let mut digest = Sha256::new();
    let mut buffer = [0; 64 * 1024];
    loop {
        let size = file.read(&mut buffer)?;
        if size == 0 {
            break;
        }
        digest.update(&buffer[..size]);
    }
    Ok(hex::encode(digest.finalize()))
}

fn cache_lock(root: &Path, id: &str) -> Result<File> {
    private_dir(root)?;
    let app_root = root.join(id);
    private_dir(&app_root)?;
    let path = app_root.join(".generation.lock");
    no_symlinks(&path)?;
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(path)?;
    user_owned(&file.metadata()?)?;
    file.try_lock_exclusive()
        .context("Another connection change for this app is in progress")?;
    Ok(file)
}

fn generation_marker(id: &str, digest: &str) -> String {
    format!("craft-hub-mcp-generation-v1\n{id}\n{digest}\n")
}

fn owned_generation(path: &Path, id: &str, digest: &str) -> Result<bool> {
    no_symlinks(path)?;
    if !path.is_dir() {
        return Ok(false);
    }
    user_owned(&fs::symlink_metadata(path)?)?;
    let marker = path.join(".craft-hub-generation");
    no_symlinks(&marker)?;
    let meta = match fs::symlink_metadata(&marker) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    ensure!(
        meta.is_file() && meta.len() < 512,
        "Invalid extraction ownership marker"
    );
    user_owned(&meta)?;
    let mut text = String::new();
    File::open(marker)?.take(512).read_to_string(&mut text)?;
    Ok(text == generation_marker(id, digest))
}

fn referenced_generations(doc: &DocumentMut, app_root: &Path, keep: &mut BTreeSet<String>) {
    if let Some(servers) = doc.get("mcp_servers").and_then(Item::as_table_like) {
        for (_, entry) in servers.iter() {
            if let Some(command) = entry.get("command").and_then(Item::as_str)
                && let Ok(relative) = Path::new(command).strip_prefix(app_root)
                && let Some(Component::Normal(generation)) = relative.components().next()
            {
                keep.insert(generation.to_string_lossy().into_owned());
            }
        }
    }
}

/// Prunes only positively identified generations, never arbitrary cache entries.
/// Active references in this Codex config and the pre-change config are retained.
fn prune_generations(
    root: &Path,
    id: &str,
    config: &Path,
    previous: &DocumentMut,
    extra: &[clients::References],
) -> Result<usize> {
    let app_root = root.join(id);
    no_symlinks(&app_root)?;
    if !app_root.exists() {
        return Ok(0);
    }
    let (before, current) = read_config(config)?;
    let mut keep = BTreeSet::new();
    referenced_generations(&current, &app_root, &mut keep);
    referenced_generations(previous, &app_root, &mut keep);
    // Retain every other client's active generation, managed by us or not.
    for snapshot in extra {
        referenced_generations(&snapshot.doc, &app_root, &mut keep);
    }
    let mut removed = 0;
    for entry in fs::read_dir(&app_root)? {
        let path = entry?.path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if name.len() != 64 || !name.bytes().all(|c| c.is_ascii_hexdigit()) || keep.contains(name) {
            continue;
        }
        if owned_generation(&path, id, name)? {
            for snapshot in extra {
                ensure!(
                    snapshot.unchanged()?,
                    "Another client's settings changed during cleanup; older extractions retained"
                );
            }
            ensure!(
                read_config(config)?.0 == before,
                "Config changed during cleanup; older extractions retained"
            );
            // remove_dir_all does not follow directory symlinks. The exact target
            // and its ownership marker have both been validated above.
            fs::remove_dir_all(&path)?;
            removed += 1;
        }
    }
    Ok(removed)
}

fn extract_cli(id: &str, image: &Path, root: &Path) -> Result<PathBuf> {
    let digest = image_digest(image)?;
    private_dir(root)?;
    let app_root = root.join(id);
    private_dir(&app_root)?;
    let destination = app_root.join(&digest);
    no_symlinks(&destination)?;
    if destination.exists() {
        private_dir(&destination)?;
        ensure!(
            owned_generation(&destination, id, &digest)?,
            "Existing extraction has no matching Craft Hub ownership marker"
        );
        return find_bundle_cli(&destination.join("squashfs-root"), id);
    }
    // A fresh 0700 directory is essential: AppImage extractors write relative to
    // cwd and must never traverse pre-existing directories or symlinks.
    let work = Builder::new().prefix(".extract-").tempdir_in(&app_root)?;
    let mut command = Command::new(image);
    command.arg("--appimage-extract").current_dir(work.path());
    run_bounded(&mut command, Duration::from_secs(120), 16 * 1024 * 1024)?;
    ensure!(
        image_digest(image)? == digest,
        "AppImage changed during extraction; reconnect after the update finishes"
    );
    let cli = find_bundle_cli(&work.path().join("squashfs-root"), id)?;
    let relative = cli.strip_prefix(work.path())?.to_path_buf();
    let mut receipt = NamedTempFile::new_in(work.path())?;
    receipt.write_all(generation_marker(id, &digest).as_bytes())?;
    receipt.as_file().sync_all()?;
    receipt
        .persist_noclobber(work.path().join(".craft-hub-generation"))
        .map_err(|error| error.error)?;
    // Never overwrite an existing generation (including one created concurrently).
    ensure!(
        !destination.try_exists()?,
        "Another extraction finished concurrently; reconnect"
    );
    fs::rename(work.path(), &destination)?;
    let _ = work.keep();
    Ok(destination.join(relative))
}

fn find_bundle_cli(root: &Path, id: &str) -> Result<PathBuf> {
    no_symlinks(root)?;
    ensure!(
        fs::symlink_metadata(root)?.is_dir(),
        "Missing squashfs-root directory"
    );
    let canonical_root = root.canonicalize()?;
    let mut files = Vec::new();
    validate_bundle(&canonical_root, &canonical_root, 0, &mut 0, &mut files)?;
    let mut failures = Vec::new();
    for name in cli_names(id) {
        // When a dedicated CLI exists but cannot be verified, do not launch its
        // companion GUI binary as a fallback (some apps ignore GUI --help).
        if name == id && !failures.is_empty() {
            break;
        }
        for path in files
            .iter()
            .filter(|p| p.file_name().is_some_and(|n| n == name.as_str()))
        {
            if is_executable(path) {
                match verify_mcp(path) {
                    Ok(()) => return Ok(path.to_path_buf()),
                    Err(error) => failures.push(format!("{}: {error:#}", path.display())),
                }
            }
        }
    }
    if failures.is_empty() {
        failures = files
            .iter()
            .filter_map(|path| path.file_name()?.to_str())
            .filter(|name| name.to_ascii_lowercase().contains(id))
            .take(16)
            .map(str::to_string)
            .collect();
    }
    bail!(
        "No {id}-cli or {id} binary advertising mcp was found in the installed AppImage. Candidates: {}",
        failures.join("; ")
    )
}

fn validate_bundle(
    root: &Path,
    directory: &Path,
    depth: usize,
    count: &mut usize,
    files: &mut Vec<PathBuf>,
) -> Result<()> {
    ensure!(depth <= 64, "Extracted bundle is nested too deeply");
    for entry in fs::read_dir(directory)? {
        let path = entry?.path();
        *count += 1;
        ensure!(
            *count <= 200_000,
            "Extracted bundle contains too many entries"
        );
        let meta = fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() {
            let target = path
                .canonicalize()
                .context("Bundle contains a broken or cyclic symlink")?;
            ensure!(
                target.starts_with(root),
                "Bundle symlink escapes extraction: {}",
                path.display()
            );
            if target.is_file() {
                files.push(path);
            }
        } else if meta.is_dir() {
            validate_bundle(root, &path, depth + 1, count, files)?;
        } else {
            ensure!(meta.is_file(), "Bundle contains a special file");
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                ensure!(
                    meta.mode() & 0o6000 == 0 && meta.nlink() == 1,
                    "Bundle contains privileged bits or hardlinks"
                );
            }
            files.push(path);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_craft_usage_and_subcommand_lists_without_false_positives() {
        let cli = Path::new("/bundle/usr/bin/wordcraft-cli");
        for help in [
            "Commands:\n  mcp  MCP server on stdio",
            "USAGE:\n  wordcraft-cli mcp [--connect HOST:PORT]     MCP server on stdio",
        ] {
            assert!(advertises_mcp(help, cli));
        }
        for help in [
            "mcp-server is available separately",
            "See https://example.com/mcp",
            "Use another-cli mcp",
            "another-cli mcp",
            "wordcraft-cli commands   lists mcp commands",
            "",
        ] {
            assert!(!advertises_mcp(help, cli));
        }
    }

    /// Opt in explicitly: reads the installed AppImage, extracts into a private
    /// TempDir, writes only an isolated Codex config, and calls no mutation tools.
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "Requires the installed WordCraft AppImage; extracts it only into a private temporary directory"]
    fn installed_wordcraft_cli_smoke() -> Result<()> {
        use serde_json::{Value, json};

        struct ChildGuard(std::process::Child);
        impl Drop for ChildGuard {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }

        fn read_output(path: &Path) -> Result<String> {
            let mut text = String::new();
            File::open(path)?
                .take(2 * 1024 * 1024 + 1)
                .read_to_string(&mut text)?;
            ensure!(
                text.len() <= 2 * 1024 * 1024,
                "Smoke-test process exceeded output limit"
            );
            Ok(text)
        }

        fn response(
            child: &mut ChildGuard,
            output: &Path,
            errors: &Path,
            id: &str,
        ) -> Result<Value> {
            let started = Instant::now();
            loop {
                let text = read_output(output)?;
                let stderr = read_output(errors)?;
                for line in text
                    .split_inclusive('\n')
                    .filter(|line| line.ends_with('\n'))
                {
                    let message: Value =
                        serde_json::from_str(line).context("CLI wrote non-JSON to MCP stdout")?;
                    ensure!(
                        message["jsonrpc"] == "2.0",
                        "CLI returned a non-JSON-RPC response"
                    );
                    if message["id"] == id {
                        ensure!(
                            message.get("error").is_none(),
                            "CLI returned an MCP error: {message}"
                        );
                        return Ok(message);
                    }
                }
                ensure!(
                    started.elapsed() < Duration::from_secs(15),
                    "Timed out awaiting {id}; stderr: {stderr}"
                );
                ensure!(
                    child.0.try_wait()?.is_none(),
                    "CLI exited before {id}; stderr: {stderr}"
                );
                std::thread::sleep(Duration::from_millis(25));
            }
        }

        let image = dirs::home_dir()
            .context("Missing home directory")?
            .join("Applications/ArtCraft/WordCraft.AppImage");
        let source_digest = image_digest(&image)?;
        let live_config = config_path()?;
        let config_fingerprint = || -> Result<Option<Vec<u8>>> {
            match File::open(&live_config) {
                Ok(file) => {
                    let mut bytes = Vec::new();
                    file.take(CONFIG_LIMIT + 1).read_to_end(&mut bytes)?;
                    ensure!(
                        bytes.len() as u64 <= CONFIG_LIMIT,
                        "Config exceeds read limit"
                    );
                    Ok(Some(Sha256::digest(bytes).to_vec()))
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(error) => Err(error.into()),
            }
        };
        let config_before = config_fingerprint()?;
        let temp = tempfile::tempdir()?;
        let outcome = (|| -> Result<()> {
            let root = temp.path().join("mcp");
            let cli = extract_cli("wordcraft", &image, &root)?;
            ensure!(
                cli.starts_with(&root),
                "CLI escaped the temporary extraction root"
            );
            // Probe the final stable path, after relocation, from outside the bundle.
            verify_mcp(&cli).context("Extracted CLI cannot run after relocation")?;
            let config = temp.path().join("codex/config.toml");
            edit_config(&config, "wordcraft", Some(&cli))?;
            let (_, document) = read_config(&config)?;
            let entry = server(&document, "wordcraft").context("Missing temporary connection")?;
            let command = entry
                .get("command")
                .and_then(Item::as_str)
                .context("Missing command")?;
            let args: Vec<_> = entry
                .get("args")
                .and_then(Item::as_array)
                .context("Missing arguments")?
                .iter()
                .map(|arg| arg.as_str().context("Non-string argument"))
                .collect::<Result<_>>()?;
            ensure!(
                Path::new(command) == cli && args == ["mcp"],
                "Unexpected configured CLI/arguments"
            );

            let test_home = temp.path().join("home");
            private_dir(&test_home)?;
            let output = NamedTempFile::new_in(temp.path())?;
            let errors = NamedTempFile::new_in(temp.path())?;
            // Override only the child environment, never process-wide HOME or
            // the live settings. Do not inject library/resource search paths:
            // this must work with the exact command Codex will execute.
            let mut child = ChildGuard(
                Command::new(command)
                    .args(&args)
                    .current_dir(&test_home)
                    .env("HOME", &test_home)
                    .env("XDG_CONFIG_HOME", test_home.join(".config"))
                    .env("XDG_DATA_HOME", test_home.join(".local/share"))
                    .env("XDG_CACHE_HOME", test_home.join(".cache"))
                    .env(
                        "CODEX_HOME",
                        config.parent().context("Missing config parent")?,
                    )
                    .stdin(Stdio::piped())
                    .stdout(output.as_file().try_clone()?)
                    .stderr(errors.as_file().try_clone()?)
                    .spawn()?,
            );
            let mut input = child.0.stdin.take().context("Missing MCP stdin")?;
            writeln!(
                input,
                "{}",
                json!({"jsonrpc":"2.0","id":"smoke-init","method":"initialize","params":{
                    "protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"craft-hub-isolated-smoke","version":"1"}
                }})
            )?;
            input.flush()?;
            let initialized = response(&mut child, output.path(), errors.path(), "smoke-init")?;
            let result = &initialized["result"];
            ensure!(
                matches!(
                    result["protocolVersion"].as_str(),
                    Some("2024-11-05" | "2025-03-26" | "2025-06-18")
                ),
                "Unexpected negotiated protocol: {result}"
            );
            ensure!(
                result["capabilities"]["tools"].is_object(),
                "WordCraft did not advertise tools"
            );
            writeln!(
                input,
                "{}",
                json!({"jsonrpc":"2.0","method":"notifications/initialized"})
            )?;
            writeln!(
                input,
                "{}",
                json!({"jsonrpc":"2.0","id":"smoke-list","method":"tools/list","params":{}})
            )?;
            input.flush()?;
            let listed = response(&mut child, output.path(), errors.path(), "smoke-list")?;
            let tools = listed["result"]["tools"]
                .as_array()
                .context("Missing WordCraft tool list")?;
            ensure!(!tools.is_empty(), "WordCraft returned an empty tool list");
            println!(
                "Installed WordCraft verified: {} mcp; server={}, protocol={}, tools={}; private config/extraction only",
                cli.display(),
                result["serverInfo"],
                result["protocolVersion"],
                tools.len()
            );
            drop(input);
            Ok(())
        })();
        ensure!(
            image_digest(&image)? == source_digest,
            "Installed AppImage changed during smoke test"
        );
        ensure!(
            config_fingerprint()? == config_before,
            "Live Codex settings changed during smoke test"
        );
        outcome
    }

    #[test]
    fn package_selectors_are_available_without_filesystem_paths() {
        assert!(installation_available("pdfcraft", "deb", "deb:pdfcraft"));
        assert!(!installation_available("pdfcraft", "deb", "deb:wordcraft"));
        assert!(!installation_available(
            "pdfcraft",
            "deb",
            "/usr/bin/pdfcraft"
        ));
        assert!(!installation_available(
            "pdfcraft",
            "flatpak",
            "flatpak:user:ai.storyteller.pdfcraft"
        ));
        assert!(!installation_available(
            "pdfcraft",
            "appimage",
            "/does-not-exist/PdfCraft.AppImage"
        ));
    }

    #[cfg(unix)]
    #[test]
    fn normal_user_group_permissions_are_preserved_and_new_backups_are_private() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        fs::set_permissions(temp.path(), fs::Permissions::from_mode(0o775)).unwrap();
        let path = temp.path().join("config.toml");
        fs::write(&path, "# ordinary umask 002 config\nmodel = 'keep'\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o664)).unwrap();
        assert!(read_config(&path).is_ok());
        let backup = edit_config(&path, "pdfcraft", Some(Path::new("/opt/pdfcraft-cli")))
            .unwrap()
            .unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o664
        );
        assert_eq!(
            fs::metadata(temp.path()).unwrap().permissions().mode() & 0o777,
            0o775
        );
        assert_eq!(
            fs::metadata(backup).unwrap().permissions().mode() & 0o777,
            0o600
        );
        fs::set_permissions(&path, fs::Permissions::from_mode(0o666)).unwrap();
        assert!(read_config(&path).is_err());
    }

    #[test]
    fn pruning_preserves_active_previous_other_server_and_unowned_generations() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("mcp");
        let app_root = root.join("pdfcraft");
        private_dir(&app_root).unwrap();
        let names: Vec<_> = (0..5).map(|index| format!("{index:064x}")).collect();
        for name in &names {
            let generation = app_root.join(name);
            private_dir(&generation).unwrap();
            if name != &names[4] {
                fs::write(
                    generation.join(".craft-hub-generation"),
                    generation_marker("pdfcraft", name),
                )
                .unwrap();
            }
            fs::write(generation.join("resource"), "retain resource tree").unwrap();
        }
        let mut previous = DocumentMut::new();
        previous["mcp_servers"]["pdfcraft"]["command"] =
            value(app_root.join(&names[1]).join("cli").to_str().unwrap());
        let mut current = DocumentMut::new();
        current["mcp_servers"]["pdfcraft"]["command"] =
            value(app_root.join(&names[2]).join("cli").to_str().unwrap());
        current["mcp_servers"]["unrelated"]["command"] =
            value(app_root.join(&names[3]).join("cli").to_str().unwrap());
        let config = temp.path().join("config.toml");
        fs::write(&config, current.to_string()).unwrap();
        assert_eq!(
            prune_generations(&root, "pdfcraft", &config, &previous, &[]).unwrap(),
            1
        );
        assert!(!app_root.join(&names[0]).exists());
        for name in &names[1..] {
            assert!(app_root.join(name).join("resource").exists());
        }
    }

    #[test]
    fn config_changes_are_scoped_and_reversible() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("config.toml");
        let original = "# keep this comment\nmodel = 'chosen'\n\n[mcp_servers.other]\ncommand = '/other' # keep\nargs = ['serve']\n";
        fs::write(&path, original).unwrap();
        let backup = edit_config(&path, "pdfcraft", Some(Path::new("/opt/pdfcraft-cli")))
            .unwrap()
            .unwrap();
        let (text, document) = read_config(&path).unwrap();
        assert!(text.contains("model = 'chosen'"));
        assert!(text.contains("command = '/other' # keep"));
        assert!(managed(server(&document, "pdfcraft").unwrap(), "pdfcraft"));
        let backup = fs::read_to_string(backup).unwrap();
        assert!(backup.contains("previously_present = false"));
        assert!(!backup.contains("chosen"));
        edit_config(&path, "pdfcraft", Some(Path::new("/opt/new/pdfcraft-cli"))).unwrap();
        let backup = edit_config(&path, "pdfcraft", None).unwrap().unwrap();
        assert!(
            fs::read_to_string(backup)
                .unwrap()
                .contains("/opt/new/pdfcraft-cli")
        );
        assert!(server(&read_config(&path).unwrap().1, "pdfcraft").is_none());
        assert!(
            fs::read_to_string(path)
                .unwrap()
                .contains("command = '/other' # keep")
        );
    }

    #[test]
    fn unrelated_entries_and_invalid_toml_are_never_changed() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("config.toml");
        for text in [
            "[mcp_servers.pdfcraft]\ncommand = 'mine'\n",
            "mcp_servers = { pdfcraft = {command = 'mine'} }\n",
            "invalid = [",
        ] {
            fs::write(&path, text).unwrap();
            assert!(edit_config(&path, "pdfcraft", Some(Path::new("/new"))).is_err());
            assert!(edit_config(&path, "pdfcraft", None).is_err());
            assert_eq!(fs::read_to_string(&path).unwrap(), text);
        }
    }

    #[test]
    fn rejects_path_traversal_ids() {
        for id in ["", "../foo", "a/b", "-foo", "foo;bar", "Foo", "foo bar"] {
            assert!(!valid_id(id));
        }
        assert!(valid_id("craft-hub"));
    }

    #[cfg(unix)]
    #[test]
    fn rejects_config_and_bundle_symlink_escapes() {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("actual.toml");
        fs::write(&target, "keep = true").unwrap();
        let path = temp.path().join("config.toml");
        symlink(&target, &path).unwrap();
        assert!(read_config(&path).is_err());
        assert!(edit_config(&path, "pdfcraft", None).is_err());
        let root = temp.path().join("bundle");
        fs::create_dir(&root).unwrap();
        symlink(&target, root.join("escape")).unwrap();
        assert!(validate_bundle(&root, &root, 0, &mut 0, &mut Vec::new()).is_err());
        assert_eq!(fs::read_to_string(target).unwrap(), "keep = true");
    }
}
