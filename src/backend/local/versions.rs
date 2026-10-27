// Craft Hub – side-by-side AppImage versions and profile copying.
//
// @author    Mihai Calin Simion <simion.mihai.calin@gmail.com> | https://smcstylus.com
// @copyright Copyright (c) 2026 Mihai Calin Simion
// @license   MIT, see the LICENSE file
// @link      https://github.com/smcstylus/craft-hub

//! Side-by-side AppImages and copy-on-install XDG profiles. No shell wrappers,
//! automatic upgrades, profile sharing, or deletion of retained user data.
use super::*;
use crate::backend::InstallOptions;
use sha2::{Digest, Sha256};

const MANIFEST: &str = "craft-hub-version.json";
const MAX_FILES: usize = 20_000;
const MAX_BYTES: u64 = 2 * 1024 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct VersionProfile {
    owner: String,
    app_id: String,
    tag: String,
    copied_files: usize,
    copied_plugins: bool,
}

fn key(tag: &str) -> String {
    hex::encode(Sha256::digest(tag.as_bytes()))
}

fn checked_dir(path: &Path) -> Result<()> {
    ensure!(path.is_absolute(), "Profile path must be absolute");
    let mut cursor = PathBuf::new();
    for part in path.components() {
        ensure!(
            !matches!(part, Component::ParentDir | Component::CurDir),
            "Unsafe profile path"
        );
        cursor.push(part.as_os_str());
        let meta = fs::symlink_metadata(&cursor)?;
        ensure!(
            meta.is_dir() && !meta.file_type().is_symlink(),
            "Refusing redirected profile directory: {}",
            cursor.display()
        );
    }
    Ok(())
}

fn private_dir(parent: &Path, name: &str) -> Result<PathBuf> {
    let existed = parent.join(name).exists();
    let path = directory(parent, name)?;
    #[cfg(unix)]
    if !existed {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700))?;
    }
    Ok(path)
}

impl Backend {
    fn versions_root(&self, app: &CatalogApp) -> PathBuf {
        self.applications.join("CraftHubVersions").join(app.id)
    }

    fn read_profile(&self, app: &CatalogApp, slot: &Path) -> Result<VersionProfile> {
        ensure!(
            slot.parent() == Some(self.versions_root(app).as_path()),
            "Not this app's version directory"
        );
        checked_dir(slot)?;
        let profile: VersionProfile = read_json(&slot.join(MANIFEST))?;
        ensure!(
            profile.owner == "craft-hub/parallel/v1"
                && profile.app_id == app.id
                && slot
                    .file_name()
                    .is_some_and(|n| n == key(&profile.tag).as_str()),
            "Invalid version profile identity"
        );
        for folder in ["config", "data", "state", "cache"] {
            checked_dir(&slot.join(folder))?;
        }
        Ok(profile)
    }

    pub(super) fn validated_parallel(&self, app: &CatalogApp, binary: &Path) -> Result<()> {
        ensure!(
            binary
                .file_name()
                .is_some_and(|n| n == format!("{}.AppImage", app.name).as_str()),
            "Wrong version executable"
        );
        let slot = binary.parent().context("Missing version directory")?;
        self.read_profile(app, slot)?;
        regular_or_missing(binary)?;
        ensure!(binary.is_file(), "Parallel version is not installed");
        Ok(())
    }

    pub(super) fn parallel_installations(&self, app: &CatalogApp) -> Result<Vec<Installation>> {
        let root = self.versions_root(app);
        if fs::symlink_metadata(&root).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) {
            return Ok(vec![]);
        }
        checked_dir(&root)?;
        let mut result = Vec::new();
        for entry in fs::read_dir(&root)? {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.len() != 64 || !name.bytes().all(|b| b.is_ascii_hexdigit()) {
                continue;
            }
            let slot = entry.path();
            let profile = self.read_profile(app, &slot)?;
            let binary = slot.join(format!("{}.AppImage", app.name));
            regular_or_missing(&binary)?;
            if binary.is_file() {
                result.push(Installation {
                    format: "appimage".into(),
                    path: path_text(&binary)?.into(),
                    version: Some(profile.tag),
                    scope: "version".into(),
                });
            }
        }
        result.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(result)
    }

    fn source_roots(&self, app: &CatalogApp, source: &str) -> Result<[PathBuf; 3]> {
        let binary = Path::new(source);
        if source == format!("deb:{}", app.id) {
            ensure!(
                self.host && installed_deb(app)?.is_some(),
                "Source package is not installed"
            );
        } else {
            self.validated_appimage(app, source)?;
            if binary != self.appimage_path(app) {
                let parent = binary.parent().context("Missing source profile")?;
                return Ok([
                    parent.join("config"),
                    parent.join("data"),
                    parent.join("state"),
                ]);
            }
        }
        let home = self
            .applications
            .parent()
            .and_then(Path::parent)
            .context("Missing home directory")?;
        let config = if self.host {
            dirs::config_dir().unwrap_or_else(|| home.join(".config"))
        } else {
            home.join(".config")
        };
        let data = if self.host {
            dirs::data_local_dir().unwrap_or_else(|| home.join(".local/share"))
        } else {
            home.join(".local/share")
        };
        let state = if self.host {
            std::env::var_os("XDG_STATE_HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .unwrap_or_else(|| home.join(".local/state"))
        } else {
            home.join(".local/state")
        };
        Ok([config, data, state])
    }

    fn prepare_profile(
        &self,
        app: &CatalogApp,
        tag: &str,
        options: &InstallOptions,
        stage: &Path,
    ) -> Result<()> {
        for folder in ["config", "data", "state", "cache"] {
            private_dir(stage, folder)?;
        }
        let mut count = 0;
        let mut bytes = 0;
        if let Some(source) = &options.copy_from {
            let roots = self.source_roots(app, source)?;
            let mut names = vec![
                app.id.to_owned(),
                app.name.to_owned(),
                format!("ai.storyteller.{}", app.id),
            ];
            if app.id == "pdfcraft" {
                names.extend(["printcraft".into(), "PrintCraft".into()]);
            }
            names.sort();
            names.dedup();
            for (root, target) in roots.into_iter().zip(["config", "data", "state"]) {
                for name in &names {
                    let source = root.join(name);
                    if fs::symlink_metadata(&source)
                        .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
                    {
                        continue;
                    }
                    checked_dir(&source)?;
                    copy_profile(
                        &source,
                        &stage.join(target).join(name),
                        options.copy_plugins,
                        0,
                        &mut count,
                        &mut bytes,
                    )?;
                }
            }
        }
        write_json(
            &stage.join(MANIFEST),
            &VersionProfile {
                owner: "craft-hub/parallel/v1".into(),
                app_id: app.id.into(),
                tag: tag.into(),
                copied_files: count,
                copied_plugins: options.copy_plugins,
            },
        )
    }

    pub(in crate::backend) fn install_parallel(
        &self,
        app: &CatalogApp,
        release: &Release,
        asset: &Asset,
        options: &InstallOptions,
        progress: &impl Fn(String),
    ) -> Result<String> {
        ensure!(
            cfg!(target_os = "linux"),
            "Parallel AppImages require Linux"
        );
        let root = private_dir(
            &private_dir(&self.applications, "CraftHubVersions")?,
            app.id,
        )?;
        let slot = root.join(key(&release.tag));
        let destination = slot.join(format!("{}.AppImage", app.name));
        ensure!(
            !destination.exists(),
            "This separate version is already installed; existing files were not replaced"
        );
        let stage = tempfile::Builder::new()
            .prefix(".install-")
            .tempdir_in(&root)?;
        if slot.exists() {
            self.read_profile(app, &slot)?;
        } else {
            progress(
                "Copying the selected app's XDG settings and data into a private profile…".into(),
            );
            self.prepare_profile(app, &release.tag, options, stage.path())?;
        }
        let mut download = NamedTempFile::new_in(stage.path())?;
        self.download(app, release, asset, download.as_file_mut(), progress)?;
        verify_appimage(download.path())?;
        executable(download.path())?;
        let download = download.into_temp_path();
        let (mut integration, icon) = appimage_integration(&download, app)?;
        integration.use_verified_runtime_identity(app, &release.tag);
        self.commit_parallel(app, release, stage, download, &integration, &icon)
    }

    fn commit_parallel(
        &self,
        app: &CatalogApp,
        release: &Release,
        stage: TempDir,
        download: TempPath,
        integration: &Integration,
        icon: &Icon,
    ) -> Result<String> {
        let slot = self.versions_root(app).join(key(&release.tag));
        let destination = slot.join(format!("{}.AppImage", app.name));
        let desktop = self.desktops.join(format!(
            "local.craft.hub.{}.{}.desktop",
            app.id,
            key(&release.tag)
        ));
        regular_or_missing(&desktop)?;
        ensure!(
            !desktop.exists(),
            "A launcher already exists for this separate version; nothing was replaced"
        );
        regular_or_missing(&destination)?;
        ensure!(!destination.exists(), "Separate version already installed");
        let icon_path = stage.path().join(format!("icon.{}", icon.extension));
        atomic_write(&icon_path, &icon.bytes)?;
        let retained = slot.exists();
        if retained {
            self.read_profile(app, &slot)?;
            // Restore a removed executable, keeping its retained profile untouched.
            download
                .persist_noclobber(&destination)
                .map_err(|e| e.error)?;
            atomic_write(&slot.join(format!("icon.{}", icon.extension)), &icon.bytes)?;
        } else {
            download
                .persist_noclobber(stage.path().join(format!("{}.AppImage", app.name)))
                .map_err(|e| e.error)?;
            fs::rename(stage.path(), &slot)?;
        }
        let env = profile_environment(&slot);
        let mut exec = format!("/usr/bin/env RESOURCE_NAME={}", integration.wm_class);
        for (name, path) in env {
            exec.push(' ');
            exec.push_str(&desktop_exec(Path::new(&format!(
                "{name}={}",
                path_text(&path)?
            )))?);
        }
        exec.push(' ');
        exec.push_str(&desktop_exec(&destination)?);
        let text = format!(
            "[Desktop Entry]\nType=Application\nName={} ({})\nComment={}\nExec={} {}\nIcon={}\nTerminal=false\nStartupNotify=true\nStartupWMClass={}\nCategories={}\nX-Craft-Hub-Managed=true\n",
            desktop_value(app.name),
            desktop_value(&release.tag),
            desktop_value(app.description),
            exec,
            integration.file_argument,
            desktop_value(path_text(&slot.join(format!("icon.{}", icon.extension)))?),
            integration.wm_class,
            integration.categories
        );
        if let Err(error) = atomic_write(&desktop, text.as_bytes()).and_then(|_| readable(&desktop))
        {
            return Err(error).context(
                "Separate version saved, but launcher failed; profile and executable were retained",
            );
        }
        sync_directory(&slot)?;
        Ok(format!(
            "Installed {} {} separately at {}. {} Other installations were not changed. XDG profiles are not a sandbox; plugins and older settings may be incompatible.",
            app.name,
            release.tag,
            destination.display(),
            if retained {
                "Previously retained profile reused."
            } else {
                "Separate XDG profile created."
            }
        ))
    }

    pub(super) fn configure_parallel(
        &self,
        app: &CatalogApp,
        binary: &Path,
        command: &mut Command,
    ) -> Result<()> {
        self.validated_parallel(app, binary)?;
        let slot = binary.parent().context("Missing profile")?;
        for (key, path) in profile_environment(slot) {
            command.env(key, path);
        }
        Ok(())
    }
}

fn profile_environment(slot: &Path) -> [(&'static str, PathBuf); 4] {
    [
        ("XDG_CONFIG_HOME", slot.join("config")),
        ("XDG_DATA_HOME", slot.join("data")),
        ("XDG_STATE_HOME", slot.join("state")),
        ("XDG_CACHE_HOME", slot.join("cache")),
    ]
}

fn copy_profile(
    source: &Path,
    destination: &Path,
    plugins: bool,
    depth: usize,
    count: &mut usize,
    bytes: &mut u64,
) -> Result<()> {
    ensure!(depth < 32, "Profile nesting exceeds safety limit");
    fs::create_dir(destination)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(destination, fs::Permissions::from_mode(0o700))?;
    }
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let name = entry.file_name();
        let name_lower = name.to_string_lossy().to_ascii_lowercase();
        if matches!(name_lower.as_str(), "cache" | "logs" | "lock" | ".lock")
            || name_lower.ends_with(".lock")
        {
            continue;
        }
        if !plugins
            && matches!(
                name_lower.as_str(),
                "plugins" | "plug-ins" | "extensions" | "addons" | "add-ons"
            )
        {
            continue;
        }
        *count += 1;
        ensure!(*count <= MAX_FILES, "Profile contains too many files");
        let meta = entry.metadata()?;
        ensure!(
            !entry.file_type()?.is_symlink(),
            "Profile contains a symlink; source was left untouched"
        );
        let target = destination.join(name);
        if meta.is_dir() {
            copy_profile(&entry.path(), &target, plugins, depth + 1, count, bytes)?;
        } else {
            ensure!(meta.is_file(), "Profile contains a non-regular file");
            *bytes = bytes
                .checked_add(meta.len())
                .context("Profile size overflow")?;
            ensure!(
                *bytes <= MAX_BYTES,
                "Profile exceeds 2 GiB; nothing in the source was changed"
            );
            let mut input = File::open(entry.path())?;
            let mut options = fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
                options.mode(0o600 | (meta.permissions().mode() & 0o100));
            }
            let mut output = options.open(&target)?;
            let copied = std::io::copy(&mut (&mut input).take(meta.len() + 1), &mut output)?;
            ensure!(
                copied == meta.len() && input.metadata()?.modified()? == meta.modified()?,
                "Source profile changed while copying; close the source app and retry"
            );
            output.sync_all()?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::InstallMode;

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "Copies the installed PdfCraft AppImage read-only; launches only the temporary parallel copy with private XDG data on Xvfb"]
    fn installed_pdfcraft_parallel_smoke() -> Result<()> {
        struct Reap(std::process::Child);
        impl Drop for Reap {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let source = dirs::home_dir()
            .context("Missing home")?
            .join("Applications/ArtCraft/PdfCraft.AppImage");
        verify_appimage(&source)?;
        let before = stamp(&source)?;
        let root = TempDir::new()?;
        let backend = Backend::at(root.path().to_owned())?;
        let app = catalog::app("pdfcraft")?;
        let (mut integration, icon) = appimage_integration(&source, app)?;
        let version = backend
            .local_version(&source)?
            .context("Installed PdfCraft version not detected")?;
        integration.use_verified_runtime_identity(app, &version);
        let release = Release {
            tag: version.clone(),
            name: version,
            prerelease: false,
            published_at: String::new(),
            notes: String::new(),
            url: String::new(),
            assets: vec![],
        };
        let versions = private_dir(
            &private_dir(&backend.applications, "CraftHubVersions")?,
            app.id,
        )?;
        let stage = tempfile::Builder::new()
            .prefix(".smoke-")
            .tempdir_in(versions)?;
        backend.prepare_profile(app, &release.tag, &InstallOptions::default(), stage.path())?;
        let mut binary = NamedTempFile::new_in(stage.path())?;
        std::io::copy(&mut File::open(&source)?, binary.as_file_mut())?;
        executable(binary.path())?;
        backend.commit_parallel(
            app,
            &release,
            stage,
            binary.into_temp_path(),
            &integration,
            &icon,
        )?;
        let installed = backend.parallel_installations(app)?.remove(0);
        let path = Path::new(&installed.path);
        let slot = path.parent().unwrap();
        let launchers = matching_launchers(&backend.desktops, path)?;
        let result = Command::new("desktop-file-validate")
            .arg(&launchers[0])
            .output()?;
        ensure!(
            result.status.success(),
            "Desktop validation: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        let display_file = NamedTempFile::new_in(root.path())?;
        let _server = Reap(
            Command::new("Xvfb")
                .args([
                    "-displayfd",
                    "1",
                    "-screen",
                    "0",
                    "1440x1000x24",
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
            let text = fs::read_to_string(display_file.path())?;
            if text.trim().parse::<u16>().is_ok() {
                break format!(":{}", text.trim());
            }
            ensure!(start.elapsed() < Duration::from_secs(10), "Xvfb timeout");
            thread::sleep(Duration::from_millis(100));
        };
        let log = NamedTempFile::new_in(root.path())?;
        let mut command = Command::new(path);
        backend.configure_parallel(app, path, &mut command)?;
        command
            .env_remove("WAYLAND_DISPLAY")
            .env("DISPLAY", &display)
            .env("PDFCRAFT_RENDERER", "gl")
            .env("RESOURCE_NAME", &integration.wm_class)
            .stdin(Stdio::null())
            .stdout(log.reopen()?)
            .stderr(log.reopen()?);
        let mut child = Reap(command.spawn()?);
        let start = Instant::now();
        loop {
            let windows = Command::new("xwininfo")
                .env("DISPLAY", &display)
                .args(["-root", "-tree"])
                .output()?;
            if String::from_utf8_lossy(&windows.stdout).contains("\"PdfCraft\"") {
                break;
            }
            ensure!(
                child.0.try_wait()?.is_none(),
                "PdfCraft exited: {}",
                fs::read_to_string(log.path())?
            );
            ensure!(
                start.elapsed() < Duration::from_secs(25),
                "PdfCraft window timeout: {}",
                fs::read_to_string(log.path())?
            );
            thread::sleep(Duration::from_millis(100));
        }
        ensure!(
            slot.join("data/pdfcraft").is_dir(),
            "PdfCraft did not use its separate XDG data directory"
        );
        assert!(stamp(&source)? == before);
        drop(child);
        backend.uninstall("pdfcraft", &installed.path)?;
        assert!(!path.exists());
        assert!(slot.join("data/pdfcraft").is_dir());
        eprintln!(
            "PASS: installed PdfCraft AppImage copied read-only, versioned launcher validated, actual GUI launched on private Xvfb with separate XDG data, uninstall retained the profile"
        );
        Ok(())
    }

    fn fixture(backend: &Backend, tag: &str, options: &InstallOptions) -> Result<PathBuf> {
        let app = catalog::app("pdfcraft")?;
        let root = private_dir(
            &private_dir(&backend.applications, "CraftHubVersions")?,
            app.id,
        )?;
        let stage = tempfile::Builder::new().prefix(".test-").tempdir_in(root)?;
        let slot = backend.versions_root(app).join(key(tag));
        if !slot.exists() {
            backend.prepare_profile(app, tag, options, stage.path())?;
        }
        let mut binary = NamedTempFile::new_in(stage.path())?;
        binary.write_all(b"test executable, never launched")?;
        let integration = Integration {
            name: app.name.into(),
            desktop_id: "ai.storyteller.pdfcraft".into(),
            wm_class: "ai.storyteller.pdfcraft".into(),
            icon_name: "pdfcraft".into(),
            categories: "Office;".into(),
            mime_types: "application/pdf;".into(),
            file_argument: "%F".into(),
        };
        let release = Release {
            tag: tag.into(),
            name: tag.into(),
            prerelease: false,
            published_at: String::new(),
            notes: String::new(),
            url: String::new(),
            assets: vec![],
        };
        backend.commit_parallel(
            app,
            &release,
            stage,
            binary.into_temp_path(),
            &integration,
            &Icon {
                bytes: b"test icon".to_vec(),
                extension: "png",
            },
        )?;
        Ok(slot.join("PdfCraft.AppImage"))
    }

    #[test]
    fn parallel_versions_keep_primary_and_other_versions_and_profiles() -> Result<()> {
        let root = TempDir::new()?;
        let backend = Backend::at(root.path().to_owned())?;
        let app = catalog::app("pdfcraft")?;
        let primary = backend.appimage_path(app);
        fs::write(&primary, b"original primary")?;
        let source = root.path().join(".local/share/pdfcraft");
        fs::create_dir_all(source.join("plugins"))?;
        fs::write(source.join("app.ron"), b"original settings")?;
        fs::write(source.join("plugins/example.so"), b"test plugin")?;
        let mut options = InstallOptions {
            mode: InstallMode::Parallel,
            copy_from: Some(path_text(&primary)?.into()),
            copy_plugins: false,
        };
        let first = fixture(&backend, "v0.3.0", &options)?;
        let first_data = first.parent().unwrap().join("data/pdfcraft");
        assert_eq!(fs::read(first_data.join("app.ron"))?, b"original settings");
        assert!(!first_data.join("plugins").exists());
        options.copy_plugins = true;
        let second = fixture(&backend, "v0.2.0", &options)?;
        assert!(
            second
                .parent()
                .unwrap()
                .join("data/pdfcraft/plugins/example.so")
                .is_file()
        );
        assert_eq!(backend.parallel_installations(app)?.len(), 2);
        assert!(
            backend
                .parallel_installations(app)?
                .iter()
                .all(|i| i.scope == "version")
        );
        let launchers = matching_launchers(&backend.desktops, &first)?;
        assert_eq!(launchers.len(), 1);
        let launcher = fs::read_to_string(&launchers[0])?;
        assert!(launcher.contains("Name=PdfCraft (v0.3.0)"));
        assert!(launcher.contains("XDG_DATA_HOME="));
        assert!(!launcher.contains("\nMimeType=")); // Do not claim the primary PDF handler.
        let mut command = Command::new(&first);
        backend.configure_parallel(app, &first, &mut command)?;
        assert_eq!(command.get_envs().count(), 4);
        fs::write(first_data.join("app.ron"), b"edited private settings")?;
        backend.uninstall("pdfcraft", path_text(&first)?)?;
        assert!(!first.exists());
        assert!(second.is_file());
        assert_eq!(fs::read(&primary)?, b"original primary");
        assert_eq!(fs::read(source.join("app.ron"))?, b"original settings");
        assert_eq!(
            fs::read(first_data.join("app.ron"))?,
            b"edited private settings"
        );
        fixture(&backend, "v0.3.0", &InstallOptions::default())?;
        assert_eq!(
            fs::read(first_data.join("app.ron"))?,
            b"edited private settings"
        );
        assert!(fixture(&backend, "v0.3.0", &options).is_err());
        assert_eq!(fs::read(&primary)?, b"original primary");
        Ok(())
    }

    #[test]
    fn profile_can_be_copied_from_another_parallel_version() -> Result<()> {
        let root = TempDir::new()?;
        let backend = Backend::at(root.path().to_owned())?;
        let first = fixture(&backend, "v0.3.0", &InstallOptions::default())?;
        let settings = first.parent().unwrap().join("config/pdfcraft");
        fs::create_dir(&settings)?;
        fs::write(settings.join("preferences.json"), b"custom preferences")?;
        let second = fixture(
            &backend,
            "v0.2.0",
            &InstallOptions {
                mode: InstallMode::Parallel,
                copy_from: Some(path_text(&first)?.into()),
                copy_plugins: true,
            },
        )?;
        assert_eq!(
            fs::read(
                second
                    .parent()
                    .unwrap()
                    .join("config/pdfcraft/preferences.json")
            )?,
            b"custom preferences"
        );
        assert_eq!(
            fs::read(settings.join("preferences.json"))?,
            b"custom preferences"
        );
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn redirected_profiles_and_unrelated_sources_are_rejected() -> Result<()> {
        let root = TempDir::new()?;
        let backend = Backend::at(root.path().to_owned())?;
        let app = catalog::app("pdfcraft")?;
        let other = root.path().join("unrelated");
        fs::write(&other, b"unrelated")?;
        assert!(backend.source_roots(app, path_text(&other)?).is_err());
        let source = root.path().join("source");
        fs::create_dir(&source)?;
        std::os::unix::fs::symlink(&other, source.join("link"))?;
        assert!(copy_profile(&source, &root.path().join("copy"), true, 0, &mut 0, &mut 0).is_err());
        assert_eq!(fs::read(&other)?, b"unrelated");
        let first = fixture(&backend, "v0.3.0", &InstallOptions::default())?;
        let data = first.parent().unwrap().join("data");
        fs::remove_dir(&data)?;
        std::os::unix::fs::symlink(root.path(), &data)?;
        assert!(backend.validated_parallel(app, &first).is_err());
        assert!(backend.uninstall("pdfcraft", path_text(&first)?).is_err());
        assert!(first.is_file());
        Ok(())
    }

    #[test]
    fn parallel_deb_is_rejected_before_network_or_package_actions() -> Result<()> {
        let root = TempDir::new()?;
        let backend = Backend::at(root.path().to_owned())?;
        let options = InstallOptions {
            mode: InstallMode::Parallel,
            ..Default::default()
        };
        let result =
            backend.install_with_options("pdfcraft", "v0.3.0", "pdfcraft.deb", &options, |_| {});
        assert!(result.unwrap_err().to_string().contains("AppImage"));
        Ok(())
    }
}
