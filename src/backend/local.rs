// Craft Hub – local installation, update and removal of applications.
//
// @author    Mihai Calin Simion <simion.mihai.calin@gmail.com> | https://smcstylus.com
// @copyright Copyright (c) 2026 Mihai Calin Simion
// @license   MIT, see the LICENSE file
// @link      https://github.com/smcstylus/craft-hub

use super::{
    Asset, Backend, Installation, Release,
    catalog::{self, CatalogApp},
    desktop::{self, Icon, Integration},
    now, path_text,
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{Read, Write},
    path::{Component, Path, PathBuf},
    process::{Command, ExitStatus, Stdio},
    thread,
    time::{Duration, Instant, UNIX_EPOCH},
};
use tempfile::{NamedTempFile, TempDir, TempPath};

mod versions;

pub(super) fn safe_filename(name: &str) -> Result<()> {
    ensure!(
        !name.is_empty()
            && name.len() <= 220
            && !name.starts_with('.')
            && !name.starts_with('-')
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-+".contains(&b))
            && !name.contains(".."),
        "Unsafe asset filename"
    );
    Ok(())
}

pub(super) fn regular_or_missing(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) => ensure!(
            meta.is_file() && !meta.file_type().is_symlink(),
            "Refusing non-regular file: {}",
            path.display()
        ),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    Ok(())
}

pub(super) fn directory(parent: &Path, name: &str) -> Result<PathBuf> {
    safe_filename(name)?;
    let path = parent.join(name);
    match fs::symlink_metadata(&path) {
        Ok(meta) => ensure!(
            meta.is_dir() && !meta.file_type().is_symlink(),
            "Refusing unsafe directory: {}",
            path.display()
        ),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => fs::create_dir(&path)?,
        Err(e) => return Err(e.into()),
    }
    Ok(path)
}

pub(super) fn atomic_write(path: &Path, data: &[u8]) -> Result<()> {
    regular_or_missing(path)?;
    let parent = path.parent().context("Missing parent directory")?;
    let mut file = NamedTempFile::new_in(parent)?;
    file.write_all(data)?;
    file.as_file().sync_all()?;
    file.persist(path).map_err(|e| e.error)?;
    sync_directory(parent)?;
    Ok(())
}

fn sync_directory(path: &Path) -> Result<()> {
    #[cfg(unix)]
    File::open(path)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

pub(super) fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T> {
    regular_or_missing(path)?;
    ensure!(
        fs::metadata(path)?.len() <= 128 * 1024 * 1024,
        "Cache file is too large"
    );
    Ok(serde_json::from_reader(File::open(path)?)?)
}

pub(super) fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    atomic_write(path, &serde_json::to_vec_pretty(value)?)
}

#[derive(Clone, Serialize, Deserialize, PartialEq)]
struct Stamp {
    length: u64,
    seconds: u64,
    nanos: u32,
}

fn stamp(path: &Path) -> Result<Stamp> {
    let meta = fs::metadata(path)?;
    let modified = meta.modified()?.duration_since(UNIX_EPOCH)?;
    Ok(Stamp {
        length: meta.len(),
        seconds: modified.as_secs(),
        nanos: modified.subsec_nanos(),
    })
}

#[derive(Serialize, Deserialize)]
struct KnownVersion {
    stamp: Stamp,
    version: Option<String>,
}

pub(super) struct Package {
    id: String,
    installation: Installation,
}

/// Captures subprocess output to files, avoiding pipe deadlocks. A timed-out
/// process is killed and reaped before its private working directory is removed.
fn output(command: &mut Command, timeout: Duration) -> Result<(ExitStatus, String)> {
    let stdout = NamedTempFile::new()?;
    let stderr = NamedTempFile::new()?;
    let mut child = command
        .stdin(Stdio::null())
        .stdout(stdout.reopen()?)
        .stderr(stderr.reopen()?)
        .spawn()?;
    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if start.elapsed() > timeout {
            let _ = child.kill();
            let _ = child.wait();
            bail!("Command timed out after {} seconds", timeout.as_secs());
        }
        thread::sleep(Duration::from_millis(30));
    };
    let mut text = String::new();
    stdout
        .reopen()?
        .take(4 * 1024 * 1024)
        .read_to_string(&mut text)?;
    if !status.success() {
        let mut errors = String::new();
        stderr
            .reopen()?
            .take(64 * 1024)
            .read_to_string(&mut errors)?;
        text.push_str(&errors);
    }
    Ok((status, text))
}

fn command_text(command: &mut Command) -> Result<String> {
    let (status, text) = output(command, Duration::from_secs(15))?;
    ensure!(status.success(), "Command failed: {}", text.trim());
    Ok(text)
}

pub(super) fn packages(warnings: &mut Vec<String>) -> Vec<Package> {
    if !cfg!(target_os = "linux") {
        return vec![];
    }
    let mut result = Vec::new();
    let mut run = |command: &mut Command, kind: &str| -> Option<String> {
        match output(command, Duration::from_secs(15)) {
            Ok((status, text)) if status.success() => Some(text),
            Ok((_, text)) => {
                warnings.push(format!("{kind} package scan failed: {}", text.trim()));
                None
            }
            Err(e)
                if e.downcast_ref::<std::io::Error>()
                    .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
            {
                None
            }
            Err(e) => {
                warnings.push(format!("{kind} package scan failed: {e:#}"));
                None
            }
        }
    };
    if let Some(text) = run(
        Command::new("dpkg-query").args(["-W", "-f=${Package}\t${Status}\t${Version}\n"]),
        "Debian",
    ) {
        for line in text.lines() {
            let columns: Vec<_> = line.split('\t').collect();
            if columns.len() == 3
                && matches!(columns[1], "install ok installed" | "hold ok installed")
                && catalog::app(columns[0]).is_ok()
            {
                result.push(Package {
                    id: columns[0].into(),
                    installation: Installation {
                        format: "deb".into(),
                        path: format!("deb:{}", columns[0]),
                        version: nonempty(columns[2]),
                        scope: "system".into(),
                    },
                });
            }
        }
    }
    if let Some(text) = run(
        Command::new("rpm").args(["-qa", "--qf", "%{NAME}\t%{VERSION}-%{RELEASE}\n"]),
        "RPM",
    ) {
        for line in text.lines() {
            if let Some((id, version)) = line.split_once('\t')
                && catalog::app(id).is_ok()
            {
                result.push(Package {
                    id: id.into(),
                    installation: Installation {
                        format: "rpm".into(),
                        path: format!("rpm:{id}"),
                        version: nonempty(version),
                        scope: "system".into(),
                    },
                });
            }
        }
    }
    for scope in ["user", "system"] {
        if let Some(text) = run(
            Command::new("flatpak").args([
                "list",
                &format!("--{scope}"),
                "--app",
                "--columns=application,version",
            ]),
            "Flatpak",
        ) {
            for line in text.lines() {
                let (id, version) = line.split_once('\t').unwrap_or((line, ""));
                if let Some(app) = catalog::CATALOG
                    .iter()
                    .find(|a| id == format!("ai.storyteller.{}", a.id))
                {
                    result.push(Package {
                        id: app.id.into(),
                        installation: Installation {
                            format: "flatpak".into(),
                            path: format!("flatpak:{scope}:{id}"),
                            version: nonempty(version),
                            scope: scope.into(),
                        },
                    });
                }
            }
        }
    }
    result
}

fn nonempty(value: &str) -> Option<String> {
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_owned())
}

impl Backend {
    fn appimage_path(&self, app: &CatalogApp) -> PathBuf {
        self.applications.join(format!("{}.AppImage", app.name))
    }

    fn validated_appimage(&self, app: &CatalogApp, raw: &str) -> Result<PathBuf> {
        let expected = self.appimage_path(app);
        let path = Path::new(raw);
        if path != expected {
            return self.validated_parallel(app, path).map(|_| path.to_owned());
        }
        ensure!(
            path.is_absolute()
                && path
                    .components()
                    .all(|c| !matches!(c, Component::ParentDir | Component::CurDir))
                && path == expected,
            "Path is not this app's managed AppImage location"
        );
        ensure!(
            self.applications.canonicalize()? == self.applications,
            "AppImage directory was redirected"
        );
        regular_or_missing(path)?;
        ensure!(path.is_file(), "AppImage is not installed");
        Ok(expected)
    }

    pub(super) fn scan(
        &self,
        app: &CatalogApp,
        packages: &[Package],
        warnings: &mut Vec<String>,
    ) -> Vec<Installation> {
        let mut found: Vec<_> = packages
            .iter()
            .filter(|p| p.id == app.id)
            .map(|p| p.installation.clone())
            .collect();
        let path = self.appimage_path(app);
        if fs::symlink_metadata(&path).is_ok() {
            if let Err(e) = regular_or_missing(&path) {
                warnings.push(e.to_string());
            } else {
                let version = match self.local_version(&path) {
                    Ok(version) => version,
                    Err(e) => {
                        warnings.push(format!("{} version: {e:#}", app.name));
                        None
                    }
                };
                found.push(Installation {
                    format: "appimage".into(),
                    path: path.to_string_lossy().into_owned(),
                    version,
                    scope: "user".into(),
                });
            }
        }
        if app.id == "artcraft" {
            let web = self.desktops.join("artcraft-web.desktop");
            if regular_or_missing(&web).is_ok()
                && fs::read_to_string(&web)
                    .is_ok_and(|s| s.contains("https://app.getartcraft.com/"))
            {
                found.push(Installation {
                    format: "web".into(),
                    path: web.to_string_lossy().into_owned(),
                    version: None,
                    scope: "user".into(),
                });
            }
        }
        match self.parallel_installations(app) {
            Ok(versions) => found.extend(versions),
            Err(e) => warnings.push(format!("{} parallel versions: {e:#}", app.name)),
        }
        found
    }

    fn local_version(&self, path: &Path) -> Result<Option<String>> {
        let cache_path = self.state.join("installed-versions.json");
        let mut cache: BTreeMap<String, KnownVersion> = read_json(&cache_path).unwrap_or_default();
        let current = stamp(path)?;
        let key = path_text(path)?.to_owned();
        if let Some(known) = cache.get(&key).filter(|v| v.stamp == current) {
            return Ok(known.version.clone());
        }
        // Extraction mode only, in a private temporary directory; never opens the UI.
        // Failures remain unknown rather than guessing from the latest release.
        let version = extract_version(path).ok().flatten();
        cache.insert(
            key,
            KnownVersion {
                stamp: current,
                version: version.clone(),
            },
        );
        write_json(&cache_path, &cache)?;
        Ok(version)
    }

    fn record_version(&self, path: &Path, version: &str) -> Result<()> {
        let file = self.state.join("installed-versions.json");
        let mut cache: BTreeMap<String, KnownVersion> = read_json(&file).unwrap_or_default();
        cache.insert(
            path_text(path)?.to_owned(),
            KnownVersion {
                stamp: stamp(path)?,
                version: Some(version.into()),
            },
        );
        write_json(&file, &cache)
    }

    pub(super) fn icon_path(&self, app: &CatalogApp) -> Option<PathBuf> {
        let icons = self.state.join("icons");
        if let Ok(name) = read_json::<String>(&icons.join(format!("{}.icon.json", app.id)))
            && safe_filename(&name).is_ok()
        {
            let path = icons.join(name);
            if path.is_file() && regular_or_missing(&path).is_ok() {
                return Some(path);
            }
        }
        let cached = self.state.join("icons").join(format!("{}.png", app.id));
        if cached.is_file() && regular_or_missing(&cached).is_ok() {
            return Some(cached);
        }
        let local_data = self.desktops.parent()?;
        let mut bases = vec![local_data.join("icons/hicolor")];
        if self.host {
            bases.extend([
                PathBuf::from("/usr/share/icons/hicolor"),
                PathBuf::from("/usr/local/share/icons/hicolor"),
            ]);
        }
        for base in bases {
            for size in ["128x128", "256x256", "64x64", "512x512", "scalable"] {
                for name in [format!("ai.storyteller.{}", app.id), app.id.into()] {
                    let ext = if size == "scalable" { "svg" } else { "png" };
                    let path = base.join(size).join("apps").join(format!("{name}.{ext}"));
                    if path.is_file() {
                        return Some(path);
                    }
                }
            }
        }
        None
    }

    pub(super) fn install_appimage(
        &self,
        app: &CatalogApp,
        release: &Release,
        asset: &Asset,
        progress: &impl Fn(String),
    ) -> Result<String> {
        ensure!(
            cfg!(target_os = "linux"),
            "AppImages can only be installed on Linux"
        );
        let destination = self.appimage_path(app);
        regular_or_missing(&destination)?;
        let mut download = NamedTempFile::new_in(&self.applications)?;
        self.download(app, release, asset, download.as_file_mut(), progress)?;
        verify_appimage(download.path())?;
        executable(download.path())?;
        // Close the writable staging descriptor before extraction (Linux otherwise
        // rejects executing it with ETXTBSY). Only AppImage extraction mode runs.
        let download = download.into_temp_path();
        let (mut integration, icon) = appimage_integration(&download, app)?;
        integration.use_verified_runtime_identity(app, &release.tag);
        self.commit_appimage(app, release, download, &integration, &icon, progress)
    }

    fn commit_appimage(
        &self,
        app: &CatalogApp,
        release: &Release,
        download: TempPath,
        integration: &Integration,
        icon: &Icon,
        progress: &impl Fn(String),
    ) -> Result<String> {
        use sha2::{Digest, Sha256};
        let destination = self.appimage_path(app);
        regular_or_missing(&destination)?;
        let desktop_name = format!("{}.desktop", integration.desktop_id);
        let desktop_path = self.desktops.join(&desktop_name);
        regular_or_missing(&desktop_path)?;
        if desktop_path.exists() {
            ensure!(
                launcher_points_to(&desktop_path, &destination)?,
                "Existing desktop launcher belongs to another installation: {}",
                desktop_path.display()
            );
        }
        let launchers = matching_launchers(&self.desktops, &destination)?;
        let backup = if destination.exists() || !launchers.is_empty() {
            let dir = self.backup_dir(app)?;
            if destination.exists() {
                copy_durable(&destination, &dir.join(format!("{}.AppImage", app.name)))?;
            }
            for launcher in &launchers {
                copy_durable(
                    launcher,
                    &dir.join(launcher.file_name().context("Invalid launcher filename")?),
                )?;
            }
            Some(dir)
        } else {
            None
        };
        // A plain update of the managed AppImage keeps no old copy once the new one
        // is committed; legacy or duplicate launchers are still archived.
        let disposable = destination.exists() && launchers.iter().all(|l| *l == desktop_path);
        let icons = directory(&self.state, "icons")?;
        let icon_name = format!(
            "{}-{}.{}",
            app.id,
            hex::encode(Sha256::digest(&icon.bytes)),
            icon.extension
        );
        let icon_path = icons.join(&icon_name);
        atomic_write(&icon_path, &icon.bytes)?;
        readable(&icon_path)?;
        let desktop = format!(
            "[Desktop Entry]\nType=Application\nName={}\nComment={}\nExec={} {}\nIcon={}\nTerminal=false\nStartupNotify=true\nStartupWMClass={}\nCategories={}\nMimeType={}\nX-Craft-Hub-Managed=true\n",
            desktop_value(&integration.name),
            desktop_value(app.description),
            managed_exec(&destination, &integration.wm_class)?,
            integration.file_argument,
            desktop_value(path_text(&icon_path)?),
            integration.wm_class,
            integration.categories,
            integration.mime_types
        );
        let mut staged_desktop = NamedTempFile::new_in(&self.desktops)?;
        staged_desktop.write_all(desktop.as_bytes())?;
        staged_desktop.as_file().sync_all()?;
        readable(staged_desktop.path())?;
        progress(format!("Installing {} {}…", app.name, release.tag));
        download.persist(&destination).map_err(|e| e.error)?;
        sync_directory(&self.applications)?;
        self.record_version(&destination, &release.tag)
            .context("AppImage installed, but version cache could not be saved")?;
        staged_desktop
            .persist(&desktop_path)
            .map_err(|e| e.error)
            .context("AppImage installed, but desktop launcher could not be saved")?;
        write_json(&icons.join(format!("{}.icon.json", app.id)), &icon_name)?;
        // Every removed launcher was copied durably to this operation's backup.
        // Scan by exact Exec target, never by a name prefix or app-name substring.
        for launcher in launchers {
            if launcher != desktop_path {
                fs::remove_file(&launcher).context(
                    "AppImage installed, but a backed-up duplicate launcher could not be removed",
                )?;
            }
        }
        sync_directory(&self.desktops)?;
        let backup = match backup {
            // Best effort: a leftover backup is harmless, a failed update is not.
            Some(dir) if disposable => {
                let _ = fs::remove_dir_all(dir);
                None
            }
            other => other,
        };
        let backup_note = backup
            .map(|p| format!(" Previous version backed up at {}.", p.display()))
            .unwrap_or_default();
        Ok(format!(
            "Installed {} {} at {}.{backup_note}",
            app.name,
            release.tag,
            destination.display()
        ))
    }

    fn backup_dir(&self, app: &CatalogApp) -> Result<PathBuf> {
        let backups = directory(&self.applications, "CraftHubBackups")?;
        let dir = tempfile::Builder::new()
            .prefix(&format!("{}-{}-", app.id, now()))
            .tempdir_in(backups)?;
        Ok(dir.keep())
    }

    pub(super) fn install_deb(
        &self,
        app: &CatalogApp,
        release: &Release,
        asset: &Asset,
        progress: &impl Fn(String),
    ) -> Result<String> {
        ensure!(
            self.host,
            "System package operations are disabled for an isolated backend"
        );
        ensure!(
            cfg!(target_os = "linux") && Path::new("/usr/bin/apt-get").is_file(),
            "Debian installation requires Linux with apt-get"
        );
        let archives = directory(&self.state, "packages")?;
        let mut stage = NamedTempFile::new_in(&archives)?;
        let hash = self.download(app, release, asset, stage.as_file_mut(), progress)?;
        let metadata = deb_metadata(stage.path())?;
        validate_deb(app, release, &metadata)?;
        let (mut integration, icon) = verify_deb_integration(stage.path(), app)?;
        integration.use_verified_runtime_identity(app, &release.tag);
        let binary = PathBuf::from("/usr/bin").join(app.id);
        let desktop_path = self
            .desktops
            .join(format!("{}.desktop", integration.desktop_id));
        regular_or_missing(&desktop_path)?;
        ensure!(
            !desktop_path.exists() || launcher_points_to(&desktop_path, &binary)?,
            "A user launcher for another installation occupies {}; nothing was installed",
            desktop_path.display()
        );
        let archive = archives.join(format!("{}-{hash}.deb", app.id));
        regular_or_missing(&archive)?;
        stage.persist(&archive).map_err(|e| e.error)?;
        readable(&archive)?;
        let stale = stale_debs(&archives, app, &archive);
        progress(format!(
            "Requesting administrator authorization to install {}…",
            app.name
        ));
        let (status, text) = output(
            Command::new("pkexec")
                .args([
                    "/usr/bin/apt-get",
                    "-y",
                    "--no-remove",
                    "--allow-downgrades",
                    "install",
                    "--",
                ])
                .arg(&archive),
            Duration::from_secs(1800),
        )?;
        ensure!(
            status.success(),
            "Package installation failed or authorization was cancelled: {}",
            text.trim()
        );
        let installed = installed_deb(app)?;
        ensure!(
            installed.as_deref() == Some(metadata.version.as_str()),
            "apt-get finished, but dpkg did not confirm the selected version"
        );
        self.integrate_package_launcher(app, &integration, &icon)
            .context(
                "Debian package installed, but its user desktop integration could not be completed",
            )?;
        // Only the installed version's package is kept (needed for a reversible uninstall).
        for old in stale {
            let _ = fs::remove_file(old);
        }
        Ok(format!(
            "Installed {} {} with apt-get; verified package retained at {}",
            app.name,
            metadata.version,
            archive.display()
        ))
    }

    fn integrate_package_launcher(
        &self,
        app: &CatalogApp,
        integration: &Integration,
        icon: &Icon,
    ) -> Result<()> {
        use sha2::{Digest, Sha256};
        let binary = PathBuf::from("/usr/bin").join(app.id);
        let target = self
            .desktops
            .join(format!("{}.desktop", integration.desktop_id));
        regular_or_missing(&target)?;
        ensure!(
            !target.exists() || launcher_points_to(&target, &binary)?,
            "Desktop entry belongs to another installation"
        );
        let previous = matching_launchers(&self.desktops, &binary)?;
        if !previous.is_empty() {
            let backup = self.backup_dir(app)?;
            for path in &previous {
                copy_durable(
                    path,
                    &backup.join(path.file_name().context("Invalid launcher filename")?),
                )?;
            }
        }
        let icons = directory(&self.state, "icons")?;
        let icon_name = format!(
            "{}-{}.{}",
            app.id,
            hex::encode(Sha256::digest(&icon.bytes)),
            icon.extension
        );
        let icon_path = icons.join(&icon_name);
        atomic_write(&icon_path, &icon.bytes)?;
        readable(&icon_path)?;
        let content = format!(
            "[Desktop Entry]\nType=Application\nName={}\nExec={} {}\nIcon={}\nStartupWMClass={}\nTerminal=false\nStartupNotify=true\nCategories={}\nMimeType={}\nX-Craft-Hub-Managed=true\n",
            desktop_value(&integration.name),
            managed_exec(&binary, &integration.wm_class)?,
            integration.file_argument,
            desktop_value(path_text(&icon_path)?),
            integration.wm_class,
            integration.categories,
            integration.mime_types
        );
        // Identical desktop ID: XDG overrides the packaged entry instead of
        // showing a second menu item. The icon bytes come from that package.
        atomic_write(&target, content.as_bytes())?;
        readable(&target)?;
        write_json(&icons.join(format!("{}.icon.json", app.id)), &icon_name)?;
        for path in previous {
            if path != target {
                fs::remove_file(path)?;
            }
        }
        sync_directory(&self.desktops)?;
        Ok(())
    }

    pub(super) fn uninstall_local(&self, app: &CatalogApp, raw: &str) -> Result<String> {
        if raw == format!("deb:{}", app.id) {
            ensure!(
                self.host,
                "System package operations are disabled for an isolated backend"
            );
            return self.uninstall_deb(app);
        }
        if raw.starts_with("rpm:") || raw.starts_with("flatpak:") {
            bail!(
                "Uninstalling this package format is not supported. Use its package manager; do not remove application data."
            );
        }
        if app.id == "artcraft" && Path::new(raw) == self.desktops.join("artcraft-web.desktop") {
            let source = Path::new(raw);
            regular_or_missing(source)?;
            ensure!(
                fs::read_to_string(source)?.contains("https://app.getartcraft.com/"),
                "Not the ArtCraft web launcher"
            );
            let backup = self.backup_dir(app)?;
            fs::rename(source, backup.join("artcraft-web.desktop"))?;
            return Ok(format!(
                "Web launcher moved to {}. Browser data was preserved; restore the desktop file to undo.",
                backup.display()
            ));
        }
        let source = self.validated_appimage(app, raw)?;
        let backup = self.backup_dir(app)?;
        let launchers = matching_launchers(&self.desktops, &source)?;
        for launcher in &launchers {
            copy_durable(
                launcher,
                &backup.join(launcher.file_name().context("Invalid launcher filename")?),
            )?;
        }
        // Move only the selected binary and launchers that reference it. Documents,
        // preferences, caches, icons and every other installation are untouched.
        fs::rename(&source, backup.join(format!("{}.AppImage", app.name)))?;
        for from in launchers {
            fs::remove_file(&from).with_context(|| {
                format!(
                    "AppImage archived, but could not archive launcher {}",
                    from.display()
                )
            })?;
        }
        sync_directory(&self.applications)?;
        Ok(format!(
            "{} moved to {}. User data preserved. To undo, move the AppImage back to {} and the desktop files to {}.",
            app.name,
            backup.display(),
            source.parent().unwrap_or(&self.applications).display(),
            self.desktops.display()
        ))
    }

    fn uninstall_deb(&self, app: &CatalogApp) -> Result<String> {
        ensure!(
            self.host,
            "System package operations are disabled for an isolated backend"
        );
        let version = installed_deb(app)?.context("That Debian package is not installed")?;
        let archives = directory(&self.state, "packages")?;
        let backup = fs::read_dir(&archives)?
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e == "deb") && regular_or_missing(p).is_ok())
            .find(|p| deb_metadata(p).is_ok_and(|m| m.package == app.id && m.version == version));
        let backup = if let Some(path) = backup {
            path
        } else {
            // apt validates the repository package checksum. If the exact installed
            // version is unavailable, refuse removal because it cannot be undone.
            let stage = tempfile::Builder::new()
                .prefix("restore-")
                .tempdir_in(&archives)?;
            command_text(Command::new("/usr/bin/apt-get").arg("download").arg(format!("{}={version}", app.id)).current_dir(stage.path()))
                .context("Cannot obtain the exact installed .deb for reversible uninstall; nothing was removed")?;
            let source = fs::read_dir(stage.path())?
                .filter_map(|e| e.ok())
                .map(|e| e.path())
                .find(|p| p.extension().is_some_and(|e| e == "deb"))
                .context("apt-get did not download a restore package")?;
            let meta = deb_metadata(&source)?;
            ensure!(
                meta.package == app.id && meta.version == version,
                "Restore package does not match installed package"
            );
            let dest = archives.join(format!("{}-restore-{}.deb", app.id, now()));
            regular_or_missing(&dest)?;
            ensure!(
                !dest.exists(),
                "A restore package already exists at this path"
            );
            fs::rename(source, &dest)?;
            dest
        };
        let simulation = command_text(Command::new("/usr/bin/apt-get").env("LC_ALL", "C").args([
            "-s",
            "--no-auto-remove",
            "remove",
            "--",
            app.id,
        ]))?;
        for line in simulation.lines().filter(|s| s.starts_with("Remv ")) {
            ensure!(
                line.split_whitespace().nth(1) == Some(app.id),
                "Removal would affect other packages; nothing was removed"
            );
        }
        let launchers =
            matching_launchers(&self.desktops, &PathBuf::from("/usr/bin").join(app.id))?;
        let launcher_backup = if launchers.is_empty() {
            None
        } else {
            let directory = self.backup_dir(app)?;
            for path in &launchers {
                copy_durable(
                    path,
                    &directory.join(path.file_name().context("Invalid launcher filename")?),
                )?;
            }
            Some(directory)
        };
        let (status, text) = output(
            Command::new("pkexec").args([
                "/usr/bin/apt-get",
                "-y",
                "--no-auto-remove",
                "remove",
                "--",
                app.id,
            ]),
            Duration::from_secs(1800),
        )?;
        ensure!(
            status.success(),
            "Package removal failed or authorization was cancelled: {}",
            text.trim()
        );
        ensure!(
            installed_deb(app)?.is_none(),
            "dpkg still reports the package as installed"
        );
        for path in launchers {
            fs::remove_file(path)
                .context("Package removed; a backed-up user launcher could not be removed")?;
        }
        let desktop_note = launcher_backup
            .map(|path| format!(" Desktop launchers backed up at {}.", path.display()))
            .unwrap_or_default();
        Ok(format!(
            "Removed {} without purging configuration or user data. Restore with apt-get install {}.{desktop_note}",
            app.name,
            backup.display()
        ))
    }

    pub(super) fn launch_local(&self, app: &CatalogApp, raw: &str) -> Result<String> {
        let mut command;
        if app.id == "artcraft" && Path::new(raw) == self.desktops.join("artcraft-web.desktop") {
            regular_or_missing(Path::new(raw))?;
            ensure!(
                fs::read_to_string(raw)?.contains("https://app.getartcraft.com/"),
                "Not the ArtCraft web launcher"
            );
            command = Command::new("xdg-open");
            command.arg("https://app.getartcraft.com/");
        } else if raw.starts_with("deb:") || raw.starts_with("rpm:") || raw.starts_with("flatpak:")
        {
            ensure!(
                self.host,
                "System package operations are disabled for an isolated backend"
            );
            let mut warnings = Vec::new();
            let present = packages(&mut warnings)
                .into_iter()
                .find(|p| p.id == app.id && p.installation.path == raw)
                .context("The selected package is no longer installed")?;
            if present.installation.format == "flatpak" {
                command = Command::new("flatpak");
                command.args([
                    "run",
                    &format!("--{}", present.installation.scope),
                    &format!("ai.storyteller.{}", app.id),
                ]);
            } else {
                let binary = PathBuf::from("/usr/bin").join(app.id);
                ensure!(
                    binary.is_file(),
                    "Package executable not found at {}",
                    binary.display()
                );
                command = Command::new(binary);
                let mut integration = desktop::read_integration(
                    Path::new("/"),
                    Path::new("/usr/share/applications"),
                    app,
                )
                .context("Installed package lacks validated desktop integration")?;
                if let Some(version) = present.installation.version.as_deref() {
                    integration.use_verified_runtime_identity(app, version);
                }
                command.env("RESOURCE_NAME", integration.wm_class);
            }
        } else {
            let path = self.validated_appimage(app, raw)?;
            verify_appimage(&path)?;
            let launchers = matching_launchers(&self.desktops, &path)?;
            let resource_name = launchers.iter().find_map(|p| {
                let text = fs::read_to_string(p).ok()?;
                desktop::fields(&text).ok()?.get("StartupWMClass").cloned()
            }).context("AppImage has no desktop integration; reinstall it with Craft Hub before launching")?;
            ensure!(
                desktop::valid_identity(app, &resource_name),
                "Invalid launcher window identity"
            );
            command = Command::new(&path);
            command.env("RESOURCE_NAME", resource_name);
            if path != self.appimage_path(app) {
                self.configure_parallel(app, &path, &mut command)?;
            }
        }
        let mut child = command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .context("Could not launch app")?;
        // Reap the child without blocking the GUI/CLI operation.
        thread::spawn(move || {
            let _ = child.wait();
        });
        Ok(format!("Launched {}", app.name))
    }
}

/// Older archived packages of this app, never the one just installed.
fn stale_debs(archives: &Path, app: &CatalogApp, keep: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(archives) else {
        return Vec::new();
    };
    entries
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            p != keep
                && p.extension().is_some_and(|e| e == "deb")
                && regular_or_missing(p).is_ok()
                && deb_metadata(p).is_ok_and(|m| m.package == app.id)
        })
        .collect()
}

fn copy_durable(from: &Path, to: &Path) -> Result<()> {
    regular_or_missing(from)?;
    regular_or_missing(to)?;
    fs::copy(from, to)?;
    File::open(to)?.sync_all()?;
    Ok(())
}

fn executable(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

fn readable(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o644))?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

fn verify_appimage(path: &Path) -> Result<()> {
    let mut header = [0_u8; 20];
    File::open(path)?.read_exact(&mut header)?;
    ensure!(
        &header[..4] == b"\x7fELF" && &header[8..10] == b"AI" && matches!(header[10], 1 | 2),
        "Downloaded file is not an AppImage"
    );
    ensure!(header[5] == 1, "Unsupported AppImage byte order");
    let machine = u16::from_le_bytes([header[18], header[19]]);
    let expected = match std::env::consts::ARCH {
        "x86_64" => 62,
        "aarch64" => 183,
        "x86" => 3,
        "arm" => 40,
        _ => 0,
    };
    ensure!(
        machine == expected && expected != 0,
        "AppImage executable architecture does not match this computer"
    );
    Ok(())
}

fn extract_version(path: &Path) -> Result<Option<String>> {
    ensure!(
        cfg!(target_os = "linux"),
        "AppImage metadata extraction requires Linux"
    );
    verify_appimage(path)?;
    let directory = TempDir::new()?;
    let (status, _) = output(
        Command::new(path)
            .arg("--appimage-extract")
            .arg("*.desktop")
            .current_dir(directory.path()),
        Duration::from_secs(5),
    )?;
    ensure!(
        status.success(),
        "Could not extract AppImage desktop metadata"
    );
    let extracted = directory.path().join("squashfs-root");
    ensure!(
        fs::symlink_metadata(&extracted)?.is_dir()
            && !fs::symlink_metadata(&extracted)?.file_type().is_symlink(),
        "Unsafe extracted directory"
    );
    for entry in fs::read_dir(extracted)? {
        let path = entry?.path();
        if path.extension().is_some_and(|s| s == "desktop") && regular_or_missing(&path).is_ok() {
            ensure!(
                fs::metadata(&path)?.len() < 1024 * 1024,
                "Desktop metadata too large"
            );
            if let Some(version) = desktop_version(&fs::read_to_string(path)?) {
                return Ok(Some(version));
            }
        }
    }
    Ok(None)
}

fn desktop_version(text: &str) -> Option<String> {
    let mut section = false;
    for line in text.lines() {
        if line.starts_with('[') {
            section = line.trim() == "[Desktop Entry]";
        }
        if !section {
            continue;
        }
        // Desktop Entry's plain Version is the specification version, not the app.
        for key in ["X-AppImage-Version=", "X-AppVersion=", "X-Craft-Version="] {
            if let Some(v) = line.strip_prefix(key).and_then(nonempty) {
                return Some(v);
            }
        }
    }
    None
}

fn desktop_value(raw: &str) -> String {
    raw.replace('\\', "\\\\")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
        .replace('\t', "\\t")
}

fn desktop_exec(path: &Path) -> Result<String> {
    let raw = path_text(path)?;
    ensure!(
        !raw.chars().any(char::is_control),
        "Unsafe desktop executable path"
    );
    // Exec quoting is applied before Desktop Entry string escaping.
    let quoted = raw
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('`', "\\`")
        .replace('$', "\\$")
        .replace('%', "%%");
    Ok(format!("\"{}\"", desktop_value(&quoted)))
}

fn launcher_points_to(desktop: &Path, binary: &Path) -> Result<bool> {
    regular_or_missing(desktop)?;
    ensure!(
        fs::metadata(desktop)?.len() < 1024 * 1024,
        "Desktop file too large"
    );
    let text = fs::read_to_string(desktop)?;
    let fields = desktop::fields(&text)?;
    let Some(exec) = fields.get("Exec") else {
        return Ok(false);
    };
    let words = desktop::exec_words(exec)?;
    let mut index = 0;
    if words
        .first()
        .is_some_and(|s| s == "env" || s == "/usr/bin/env")
    {
        index = 1;
        while words.get(index).is_some_and(|s| {
            s.split_once('=').is_some_and(|(key, _)| {
                !key.is_empty() && key.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
            })
        }) {
            index += 1;
        }
    }
    Ok(words
        .get(index)
        .is_some_and(|program| program == path_text(binary).unwrap_or("")))
}

fn matching_launchers(directory: &Path, binary: &Path) -> Result<Vec<PathBuf>> {
    let mut matches = Vec::new();
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let path = entry.path();
        if path.extension().is_some_and(|e| e == "desktop")
            && launcher_points_to(&path, binary).unwrap_or(false)
        {
            matches.push(path);
        }
    }
    Ok(matches)
}

fn managed_exec(binary: &Path, resource_name: &str) -> Result<String> {
    ensure!(
        !resource_name.is_empty()
            && resource_name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)),
        "Unsafe window identity"
    );
    Ok(format!(
        "/usr/bin/env RESOURCE_NAME={resource_name} {}",
        desktop_exec(binary)?
    ))
}

fn appimage_integration(path: &Path, app: &CatalogApp) -> Result<(Integration, Icon)> {
    let directory = TempDir::new()?;
    let extract = |pattern: &str| -> Result<()> {
        let (status, text) = output(
            Command::new(path)
                .arg("--appimage-extract")
                .arg(pattern)
                .current_dir(directory.path()),
            Duration::from_secs(15),
        )?;
        ensure!(
            status.success(),
            "AppImage metadata extraction failed: {}",
            text.trim()
        );
        Ok(())
    };
    extract("*.desktop")?;
    let root = directory.path().join("squashfs-root");
    desktop::confined(directory.path(), &root)?;
    let integration = desktop::read_integration(&root, &root, app)?;
    extract(&format!("*{}.png", integration.icon_name))?;
    let icon = match desktop::read_icon(&root, &integration.icon_name) {
        Ok(icon) => icon,
        Err(_) => {
            extract(&format!("*{}.svg", integration.icon_name))?;
            desktop::read_icon(&root, &integration.icon_name)?
        }
    };
    Ok((integration, icon))
}

fn verify_deb_integration(path: &Path, app: &CatalogApp) -> Result<(Integration, Icon)> {
    let extracted = TempDir::new()?;
    let (status, text) = output(
        Command::new("dpkg-deb")
            .arg("--extract")
            .arg(path)
            .arg(extracted.path()),
        Duration::from_secs(45),
    )?;
    ensure!(
        status.success(),
        "Cannot inspect Debian desktop integration: {}",
        text.trim()
    );
    validate_deb_integration_tree(extracted.path(), app)
}

fn validate_deb_integration_tree(root: &Path, app: &CatalogApp) -> Result<(Integration, Icon)> {
    let integration = desktop::read_integration(root, &root.join("usr/share/applications"), app)
        .context("Debian package lacks valid Apps-menu integration; installation refused")?;
    let icon = desktop::read_icon(root, &integration.icon_name)
        .context("Debian package lacks the desktop entry's original icon; installation refused")?;
    let executable = desktop::confined(root, &root.join("usr/bin").join(app.id))?;
    ensure!(executable.is_file(), "Debian desktop executable is missing");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        ensure!(
            fs::metadata(executable)?.permissions().mode() & 0o111 != 0,
            "Debian desktop target is not executable"
        );
    }
    Ok((integration, icon))
}

struct DebMetadata {
    package: String,
    version: String,
    arch: String,
}

fn deb_metadata(path: &Path) -> Result<DebMetadata> {
    regular_or_missing(path)?;
    let field = |key| -> Result<String> {
        Ok(
            command_text(Command::new("dpkg-deb").arg("--field").arg(path).arg(key))?
                .trim()
                .to_owned(),
        )
    };
    Ok(DebMetadata {
        package: field("Package")?,
        version: field("Version")?,
        arch: field("Architecture")?,
    })
}

fn validate_deb(app: &CatalogApp, release: &Release, meta: &DebMetadata) -> Result<()> {
    ensure!(
        meta.package == app.id,
        "Debian package identity does not match {}",
        app.id
    );
    let arch = match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        "x86" => "i386",
        "arm" => "armhf",
        other => other,
    };
    ensure!(
        meta.arch == arch || meta.arch == "all",
        "Debian package architecture does not match this computer"
    );
    let deb_version = meta
        .version
        .split_once(':')
        .map(|(_, v)| v)
        .unwrap_or(&meta.version);
    let normalized_tag = catalog::version(&release.tag)
        .context("Release tag is not a recognized version")?
        .to_string();
    let tag = normalized_tag.as_str();
    // Accept a Debian packaging revision, but not a different upstream version.
    ensure!(
        deb_version == tag
            || deb_version
                .strip_prefix(tag)
                .is_some_and(|suffix| suffix.starts_with('-')
                    && suffix[1..].starts_with(|c: char| c.is_ascii_digit())),
        "Debian package version does not match the selected release"
    );
    Ok(())
}

fn installed_deb(app: &CatalogApp) -> Result<Option<String>> {
    let (status, text) = output(
        Command::new("dpkg-query").args(["-W", "-f=${Status}\t${Version}", "--", app.id]),
        Duration::from_secs(15),
    )?;
    if !status.success() {
        return Ok(None);
    }
    Ok(text
        .trim()
        .split_once('\t')
        .filter(|(s, _)| matches!(*s, "install ok installed" | "hold ok installed"))
        .and_then(|(_, v)| nonempty(v)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_entry(app: &CatalogApp, _id: &str, wm: &str) -> String {
        format!(
            "[Desktop Entry]\nType=Application\nName={}\nExec={} %F\nIcon={}\nStartupWMClass={wm}\nCategories=Graphics;\n",
            app.name, app.id, app.id
        )
    }

    fn test_release() -> Release {
        Release {
            tag: "v0.3.0".into(),
            name: String::new(),
            prerelease: false,
            published_at: String::new(),
            notes: String::new(),
            url: String::new(),
            assets: vec![],
        }
    }

    fn fixture_icon() -> Icon {
        // Only a fixture for integration-file validation; never displayed.
        Icon {
            bytes: b"\x89PNG\r\n\x1a\n0000000000000000".to_vec(),
            extension: "png",
        }
    }

    #[test]
    fn updates_archive_all_same_binary_launchers_and_preserve_other_installations() -> Result<()> {
        let root = tempfile::Builder::new()
            .prefix("craft desktop regression-")
            .tempdir()?;
        let backend = Backend::at(root.path().to_owned())?;
        let app = catalog::app("wordcraft")?;
        let binary = backend.appimage_path(app);
        let legacy = Integration::parse(
            app,
            "wordcraft.desktop",
            &test_entry(app, "wordcraft", "wordcraft"),
        )?;
        let modern = Integration::parse(
            app,
            "ai.storyteller.wordcraft.desktop",
            &test_entry(app, "ai.storyteller.wordcraft", "ai.storyteller.wordcraft"),
        )?;
        let stage = |bytes: &[u8]| -> Result<TempPath> {
            let mut stage = NamedTempFile::new_in(&backend.applications)?;
            stage.write_all(bytes)?;
            Ok(stage.into_temp_path())
        };
        backend.commit_appimage(
            app,
            &test_release(),
            stage(b"legacy binary")?,
            &legacy,
            &fixture_icon(),
            &|_| {},
        )?;
        fs::write(
            backend.desktops.join("old-custom-name.desktop"),
            format!(
                "[Desktop Entry]\nType=Application\nName=WordCraft\nExec={} %F\n",
                desktop_exec(&binary)?
            ),
        )?;
        let other = "[Desktop Entry]\nType=Application\nName=WordCraft\nExec=/different/install/WordCraft.AppImage\n";
        fs::write(backend.desktops.join("other-install.desktop"), other)?;
        let misleading = format!(
            "{other}[Desktop Action Open]\nExec={}\n",
            desktop_exec(&binary)?
        );
        fs::write(backend.desktops.join("other-action.desktop"), &misleading)?;
        backend.commit_appimage(
            app,
            &test_release(),
            stage(b"modern binary")?,
            &modern,
            &fixture_icon(),
            &|_| {},
        )?;
        assert_eq!(matching_launchers(&backend.desktops, &binary)?.len(), 1);
        assert!(!backend.desktops.join("wordcraft.desktop").exists());
        assert!(!backend.desktops.join("old-custom-name.desktop").exists());
        assert_eq!(
            fs::read_to_string(backend.desktops.join("other-install.desktop"))?,
            other
        );
        assert_eq!(
            fs::read_to_string(backend.desktops.join("other-action.desktop"))?,
            misleading
        );
        let current = backend.desktops.join("ai.storyteller.wordcraft.desktop");
        assert!(fs::read_to_string(&current)?.contains("RESOURCE_NAME=ai.storyteller.wordcraft"));
        let backups = fs::read_dir(backend.applications.join("CraftHubBackups"))?
            .collect::<std::io::Result<Vec<_>>>()?;
        assert_eq!(backups.len(), 1);
        let backup = backups[0].path();
        assert_eq!(
            fs::read(backup.join("WordCraft.AppImage"))?,
            b"legacy binary"
        );
        assert!(backup.join("wordcraft.desktop").is_file());
        assert!(backup.join("old-custom-name.desktop").is_file());
        // Reinstall/update the same identity: it still produces one menu entry.
        backend.commit_appimage(
            app,
            &test_release(),
            stage(b"next binary")?,
            &modern,
            &fixture_icon(),
            &|_| {},
        )?;
        assert_eq!(matching_launchers(&backend.desktops, &binary)?.len(), 1);
        backend.uninstall("wordcraft", path_text(&binary)?)?;
        assert!(!current.exists());
        assert_eq!(
            fs::read_to_string(backend.desktops.join("other-install.desktop"))?,
            other
        );
        Ok(())
    }

    #[test]
    fn desktop_exec_matching_is_exact_and_escape_aware() -> Result<()> {
        let root = TempDir::new()?;
        let binary = root.path().join("space $ percent% quote\".AppImage");
        let desktop = root.path().join("test.desktop");
        for exec in [desktop_exec(&binary)?, managed_exec(&binary, "wordcraft")?] {
            fs::write(&desktop, format!("[Desktop Entry]\nExec={exec} %F\n"))?;
            assert!(launcher_points_to(&desktop, &binary)?);
        }
        fs::write(
            &desktop,
            format!(
                "[Desktop Entry]\nExec={}\n",
                desktop_exec(&binary.with_extension("AppImage-other"))?
            ),
        )?;
        assert!(!launcher_points_to(&desktop, &binary)?);
        Ok(())
    }

    #[test]
    fn package_launcher_reuses_published_id_and_protects_another_installation() -> Result<()> {
        let root = TempDir::new()?;
        let backend = Backend::at(root.path().to_owned())?;
        let app = catalog::app("wordcraft")?;
        let integration = Integration::parse(
            app,
            "ai.storyteller.wordcraft.desktop",
            &test_entry(app, "wordcraft", "ai.storyteller.wordcraft"),
        )?;
        backend.integrate_package_launcher(app, &integration, &fixture_icon())?;
        backend.integrate_package_launcher(app, &integration, &fixture_icon())?;
        assert_eq!(
            matching_launchers(&backend.desktops, Path::new("/usr/bin/wordcraft"))?.len(),
            1
        );
        let target = backend.desktops.join("ai.storyteller.wordcraft.desktop");
        let other = format!(
            "[Desktop Entry]\nExec={}\n",
            desktop_exec(&backend.appimage_path(app))?
        );
        fs::write(&target, &other)?;
        assert!(
            backend
                .integrate_package_launcher(app, &integration, &fixture_icon())
                .is_err()
        );
        assert_eq!(fs::read_to_string(target)?, other);
        assert!(!backend.state.join("packages").exists());
        Ok(())
    }

    #[test]
    fn deb_integration_requires_visible_desktop_original_icon_and_executable() -> Result<()> {
        let root = TempDir::new()?;
        let app = catalog::app("wordcraft")?;
        let desktops = root.path().join("usr/share/applications");
        fs::create_dir_all(&desktops)?;
        let desktop = desktops.join("ai.storyteller.wordcraft.desktop");
        fs::write(
            &desktop,
            test_entry(app, "ai.storyteller.wordcraft", "ai.storyteller.wordcraft"),
        )?;
        assert!(validate_deb_integration_tree(root.path(), app).is_err());
        let icons = root.path().join("usr/share/icons/hicolor/64x64/apps");
        fs::create_dir_all(&icons)?;
        fs::write(icons.join("wordcraft.png"), fixture_icon().bytes)?;
        assert!(validate_deb_integration_tree(root.path(), app).is_err());
        let binaries = root.path().join("usr/bin");
        fs::create_dir_all(&binaries)?;
        let binary = binaries.join("wordcraft");
        fs::write(&binary, b"fixture; never executed")?;
        executable(&binary)?;
        validate_deb_integration_tree(root.path(), app)?;
        fs::write(
            desktops.join("wordcraft.desktop"),
            test_entry(app, "wordcraft", "wordcraft"),
        )?;
        assert!(validate_deb_integration_tree(root.path(), app).is_err());
        Ok(())
    }

    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    #[test]
    #[ignore = "Downloads and inspects official WordCraft .deb in a temporary directory; never invokes apt or installs packages"]
    fn official_deb_integration_inspection() -> Result<()> {
        let root = TempDir::new()?;
        let backend = Backend::at(root.path().to_owned())?;
        let app = catalog::app("wordcraft")?;
        let release = backend.fetch_release(app, "v0.3.0")?;
        let asset = release
            .assets
            .iter()
            .find(|a| a.name == "wordcraft-0.3.0-linux-x86_64.deb")
            .context("missing official .deb")?;
        let mut package = NamedTempFile::new_in(root.path())?;
        backend.download(app, &release, asset, package.as_file_mut(), &|s| {
            eprintln!("{s}")
        })?;
        let metadata = deb_metadata(package.path())?;
        validate_deb(app, &release, &metadata)?;
        verify_deb_integration(package.path(), app)?;
        assert!(!backend.host);
        assert!(!backend.state.join("packages").exists());
        eprintln!(
            "PASS: official Debian package identity/version/architecture, desktop entry, original icon and executable verified; no system package operations"
        );
        Ok(())
    }

    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    #[test]
    #[ignore = "Inspects installed WordCraft/PdfCraft/PhotoCraft AppImages read-only, running extracted GUIs only on private Xvfb displays with empty temporary homes"]
    fn craft_x11_identity_isolated() -> Result<()> {
        struct Reap(std::process::Child);
        impl Drop for Reap {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        for app_id in ["wordcraft", "pdfcraft", "photocraft"] {
            let app = catalog::app(app_id)?;
            let root = TempDir::new()?;
            let image = dirs::home_dir()
                .context("home unavailable")?
                .join(format!("Applications/ArtCraft/{}.AppImage", app.name));
            verify_appimage(&image)?;
            let (status, text) = output(
                Command::new(&image)
                    .arg("--appimage-extract")
                    .current_dir(root.path()),
                Duration::from_secs(30),
            )?;
            ensure!(status.success(), "Extraction failed: {text}");
            let binary = root.path().join("squashfs-root/usr/bin").join(app.id);
            ensure!(
                binary.is_file(),
                "Extracted {} executable missing",
                app.name
            );
            let display_file = NamedTempFile::new_in(root.path())?;
            let _server = Reap(
                Command::new("Xvfb")
                    .args([
                        "-displayfd",
                        "1",
                        "-screen",
                        "0",
                        "1280x800x24",
                        "-nolisten",
                        "tcp",
                        "-noreset",
                    ])
                    .stdin(Stdio::null())
                    .stdout(display_file.reopen()?)
                    .stderr(Stdio::null())
                    .spawn()?,
            );
            let start = Instant::now();
            let display = loop {
                let number = fs::read_to_string(display_file.path())?;
                if number.trim().parse::<u16>().is_ok() {
                    break format!(":{}", number.trim());
                }
                ensure!(
                    start.elapsed() < Duration::from_secs(10),
                    "Private Xvfb did not start"
                );
                thread::sleep(Duration::from_millis(100));
            };
            let expected = format!("ai.storyteller.{}", app.id);
            for resource in [None, Some(expected.as_str())] {
                let home = tempfile::Builder::new()
                    .prefix("empty-home-")
                    .tempdir_in(root.path())?;
                let runtime = directory(home.path(), "runtime")?;
                {
                    use std::os::unix::fs::PermissionsExt;
                    fs::set_permissions(&runtime, fs::Permissions::from_mode(0o700))?;
                }
                let log = NamedTempFile::new_in(root.path())?;
                let mut command = Command::new(&binary);
                command
                    .env_clear()
                    .env("PATH", "/usr/bin:/bin")
                    .env("HOME", home.path())
                    .env("XDG_CONFIG_HOME", home.path().join("config"))
                    .env("XDG_DATA_HOME", home.path().join("data"))
                    .env("XDG_CACHE_HOME", home.path().join("cache"))
                    .env("XDG_RUNTIME_DIR", &runtime)
                    .env("DISPLAY", &display)
                    .env("LIBGL_ALWAYS_SOFTWARE", "1")
                    .env("WGPU_BACKEND", "gl")
                    .env(
                        "DBUS_SESSION_BUS_ADDRESS",
                        format!("unix:path={}/no-session-bus", home.path().display()),
                    )
                    .current_dir(home.path())
                    .stdin(Stdio::null())
                    .stdout(log.reopen()?)
                    .stderr(log.reopen()?);
                if let Some(name) = resource {
                    command.env("RESOURCE_NAME", name);
                }
                let mut child = Reap(command.spawn()?);
                let start = Instant::now();
                let window = loop {
                    let tree = command_text(
                        Command::new("xwininfo")
                            .env("DISPLAY", &display)
                            .args(["-root", "-tree"]),
                    )?;
                    if let Some(id) = tree
                        .lines()
                        .find(|line| line.contains(&format!("\"{}", app.name)))
                        .and_then(|line| line.split_whitespace().next())
                        .filter(|id| id.starts_with("0x"))
                    {
                        break id.to_owned();
                    }
                    ensure!(
                        child.0.try_wait()?.is_none() && start.elapsed() < Duration::from_secs(20),
                        "{} did not create a headless window: {}",
                        app.name,
                        fs::read_to_string(log.path())?
                    );
                    thread::sleep(Duration::from_millis(150));
                };
                let props = command_text(Command::new("xprop").env("DISPLAY", &display).args([
                    "-id",
                    &window,
                    "WM_CLASS",
                    "_NET_WM_NAME",
                ]))?;
                eprintln!("{} RESOURCE_NAME={resource:?}: {props}", app.name);
                ensure!(
                    props
                        .lines()
                        .any(|line| line.starts_with("WM_CLASS(STRING)")
                            && line.contains(&format!("\"{expected}\""))),
                    "Unexpected runtime window identity"
                );
                let icon = command_text(Command::new("xprop").env("DISPLAY", &display).args([
                    "-id",
                    &window,
                    "_NET_WM_ICON",
                ]))?;
                ensure!(
                    !icon.contains("not found") && icon.contains("_NET_WM_ICON"),
                    "Runtime window has no icon"
                );
                eprintln!("Runtime _NET_WM_ICON present on private Xvfb {display}");
                drop(child);
            }
        }
        Ok(())
    }
    #[test]
    fn rejects_unsafe_filenames() {
        for name in [
            "../app", "/tmp/app", "a/b", "a\\b", "-option", "a\nfile", "$(id)", "", ".hidden",
            "a..b",
        ] {
            assert!(safe_filename(name).is_err(), "{name}");
        }
        assert!(safe_filename("photocraft-0.5.0-linux-x86_64.AppImage").is_ok());
    }
    #[test]
    fn desktop_version_is_not_specification_version() {
        assert_eq!(desktop_version("[Desktop Entry]\nVersion=1.0\n"), None);
        assert_eq!(
            desktop_version("[Desktop Entry]\nVersion=1.0\nX-AppImage-Version=0.5.0\n"),
            Some("0.5.0".into())
        );
    }
    #[test]
    fn uninstall_is_scoped_and_reversible() -> Result<()> {
        let temp = TempDir::new()?;
        let backend = Backend::at(temp.path().to_owned())?;
        let app = catalog::app("photocraft")?;
        let path = backend.appimage_path(app);
        fs::write(&path, b"test binary; never executed")?;
        let unrelated = backend.applications.join("Other.AppImage");
        fs::write(&unrelated, b"keep")?;
        assert!(
            backend
                .uninstall("photocraft", path_text(&unrelated)?)
                .is_err()
        );
        assert!(backend.uninstall("photocraft", "/etc/passwd").is_err());
        let message = backend.uninstall("photocraft", path_text(&path)?)?;
        assert!(message.contains("User data preserved"));
        assert!(!path.exists());
        assert!(unrelated.exists());
        let backup = fs::read_dir(backend.applications.join("CraftHubBackups"))?
            .next()
            .context("backup missing")??
            .path()
            .join("PhotoCraft.AppImage");
        assert_eq!(fs::read(backup)?, b"test binary; never executed");
        Ok(())
    }
    #[cfg(unix)]
    #[test]
    fn rejects_symlink_installations() -> Result<()> {
        use std::os::unix::fs::symlink;
        let temp = TempDir::new()?;
        let backend = Backend::at(temp.path().to_owned())?;
        let path = backend.appimage_path(catalog::app("photocraft")?);
        symlink("/etc/passwd", &path)?;
        assert!(backend.uninstall("photocraft", path_text(&path)?).is_err());
        assert!(path.symlink_metadata()?.file_type().is_symlink());
        Ok(())
    }
    #[test]
    fn operation_lock_prevents_collision() -> Result<()> {
        let temp = TempDir::new()?;
        let backend = Backend::at(temp.path().to_owned())?;
        let _guard = backend.lock()?;
        assert!(backend.snapshot().is_err());
        Ok(())
    }
    #[test]
    fn isolated_snapshot_has_full_catalog() -> Result<()> {
        let temp = TempDir::new()?;
        let backend = Backend::at(temp.path().to_owned())?;
        let snapshot = backend.snapshot()?;
        assert_eq!(snapshot.apps.len(), catalog::CATALOG.len());
        assert!(snapshot.apps.iter().all(|a| a.installations.is_empty()));
        assert_eq!(snapshot.checked_at, 0);
        Ok(())
    }

    #[test]
    fn isolated_backend_refuses_system_package_operations() -> Result<()> {
        let temp = TempDir::new()?;
        let backend = Backend::at(temp.path().to_owned())?;
        // The invalid tag proves the public install guard acts before HTTP.
        let error = backend
            .install("wordcraft", "", "wordcraft.deb", |_| {})
            .expect_err("isolated Debian install must fail");
        assert!(error.to_string().contains("isolated backend"));
        let error = backend
            .uninstall("wordcraft", "deb:wordcraft")
            .expect_err("isolated Debian uninstall must fail");
        assert!(error.to_string().contains("isolated backend"));
        let app = catalog::app("wordcraft")?;
        let release = Release {
            tag: "v0.3.0".into(),
            name: String::new(),
            prerelease: false,
            published_at: String::new(),
            notes: String::new(),
            url: String::new(),
            assets: vec![],
        };
        let asset = Asset {
            name: "wordcraft.deb".into(),
            url: String::new(),
            size: 1,
            digest: None,
            os: "linux".into(),
            arch: std::env::consts::ARCH.into(),
            format: "deb".into(),
            compatible: true,
        };
        assert!(
            backend
                .install_deb(app, &release, &asset, &|_| {})
                .expect_err("private Debian helper must also enforce isolation")
                .to_string()
                .contains("isolated backend")
        );
        assert!(
            backend
                .uninstall_deb(app)
                .expect_err("private Debian removal must enforce isolation")
                .to_string()
                .contains("isolated backend")
        );
        assert!(!backend.state.join("packages").exists());
        Ok(())
    }

    #[test]
    fn deb_metadata_requires_selected_identity_version_and_architecture() -> Result<()> {
        let app = catalog::app("wordcraft")?;
        let release = Release {
            tag: "wordcraft-v0.3.0".into(),
            name: String::new(),
            prerelease: false,
            published_at: String::new(),
            notes: String::new(),
            url: String::new(),
            assets: vec![],
        };
        let mut metadata = DebMetadata {
            package: "wordcraft".into(),
            version: "0.3.0-1".into(),
            arch: "all".into(),
        };
        validate_deb(app, &release, &metadata)?;
        metadata.package = "other-app".into();
        assert!(validate_deb(app, &release, &metadata).is_err());
        metadata.package = "wordcraft".into();
        metadata.version = "0.4.0".into();
        assert!(validate_deb(app, &release, &metadata).is_err());
        metadata.version = "0.3.0".into();
        metadata.arch = "not-this-architecture".into();
        assert!(validate_deb(app, &release, &metadata).is_err());
        Ok(())
    }

    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    #[test]
    #[ignore = "Downloads official WordCraft v0.3.0; installs and uninstalls only in an isolated temporary home"]
    fn official_appimage_install_roundtrip() -> Result<()> {
        use sha2::{Digest, Sha256};
        use std::os::unix::fs::PermissionsExt;

        const TAG: &str = "v0.3.0";
        const ASSET: &str = "wordcraft-0.3.0-linux-x86_64.AppImage";
        const SHA256: &str = "f25698266107f3d93800069990b6951096c7463690260dc01a87f09839d710ed";
        // Spaces exercise Desktop Entry Exec quoting. No real home or host
        // package APIs are used, and the downloaded app's UI is never launched.
        let root = tempfile::Builder::new()
            .prefix("craft hub e2e-")
            .tempdir()?;
        let backend = Backend::at(root.path().to_owned())?;
        let data = directory(root.path(), "user-data")?.join("document.txt");
        fs::write(&data, b"preserve this document")?;
        assert!(!backend.host);
        assert!(
            backend
                .snapshot()?
                .apps
                .iter()
                .all(|a| a.installations.is_empty())
        );

        let message = backend.install("wordcraft", TAG, ASSET, |s| eprintln!("{s}"))?;
        eprintln!("{message}");
        let appimage = backend.appimage_path(catalog::app("wordcraft")?);
        assert!(appimage.starts_with(root.path()));
        assert_eq!(fs::metadata(&appimage)?.len(), 54_630_904);
        assert_eq!(hex::encode(Sha256::digest(fs::read(&appimage)?)), SHA256);
        assert_ne!(fs::metadata(&appimage)?.permissions().mode() & 0o111, 0);

        let installed = backend.snapshot()?;
        let app = installed
            .apps
            .iter()
            .find(|a| a.id == "wordcraft")
            .context("missing WordCraft")?;
        assert_eq!(app.installations.len(), 1);
        assert_eq!(app.installations[0].version.as_deref(), Some(TAG));
        assert_eq!(app.installations[0].format, "appimage");
        assert_eq!(app.installations[0].path, path_text(&appimage)?);
        // Independently confirm the package's metadata rather than only the
        // installer receipt; extraction runs in a separate temporary directory.
        assert_eq!(extract_version(&appimage)?.as_deref(), Some("0.3.0"));
        let icon = PathBuf::from(
            app.icon_path
                .as_ref()
                .context("original app icon was not cached")?,
        );
        assert!(icon.starts_with(root.path()));
        assert!(fs::read(&icon)?.starts_with(b"\x89PNG\r\n\x1a\n"));
        let desktop = backend.desktops.join("ai.storyteller.wordcraft.desktop");
        let launcher = fs::read_to_string(&desktop)?;
        assert!(launcher.contains(&format!(
            "Exec={} %F\n",
            managed_exec(&appimage, "ai.storyteller.wordcraft")?
        )));
        assert!(launcher.contains("StartupWMClass=ai.storyteller.wordcraft\n"));
        assert!(launcher.contains(&format!("Icon={}\n", desktop_value(path_text(&icon)?))));

        let message = backend.uninstall("wordcraft", path_text(&appimage)?)?;
        eprintln!("{message}");
        assert!(!appimage.exists());
        assert!(!desktop.exists());
        assert!(icon.exists());
        assert_eq!(fs::read(&data)?, b"preserve this document");
        assert!(
            backend
                .snapshot()?
                .apps
                .iter()
                .all(|a| a.installations.is_empty())
        );
        let backups = fs::read_dir(backend.applications.join("CraftHubBackups"))?
            .collect::<std::io::Result<Vec<_>>>()?;
        assert_eq!(backups.len(), 1);
        let backup = backups[0].path();
        assert_eq!(
            hex::encode(Sha256::digest(fs::read(backup.join("WordCraft.AppImage"))?)),
            SHA256
        );
        assert_eq!(
            fs::read_to_string(backup.join("ai.storyteller.wordcraft.desktop"))?,
            launcher
        );
        assert!(!backend.state.join("packages").exists());
        eprintln!(
            "PASS: official SHA-256, metadata version, executable permissions, quoted desktop entry, original PNG icon, reversible backup, and preserved user data; no host package operations"
        );
        Ok(())
    }
}
