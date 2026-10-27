// Craft Hub – shared backend for the interface, CLI and MCP server.
//
// @author    Mihai Calin Simion <simion.mihai.calin@gmail.com> | https://smcstylus.com
// @copyright Copyright (c) 2026 Mihai Calin Simion
// @license   MIT, see the LICENSE file
// @link      https://github.com/smcstylus/craft-hub

//! Blocking backend shared by the GUI, CLI and MCP server. Run on a worker thread.
//! Only the fixed Craft catalog is trusted; installation never runs shell scripts.

mod catalog;
mod desktop;
mod github;
mod local;
#[cfg(test)]
#[path = "backend/release_tests.rs"]
mod release_tests;

use anyhow::{Context, Result, bail, ensure};
use fs2::FileExt;
use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub use catalog::{is_prerelease, latest_compatible, latest_release, newer};

/// Installation formats implemented on this host. Asset `compatible` describes
/// platform/CPU compatibility; it does not promise an installer for that format.
pub fn supported_formats() -> &'static [&'static str] {
    if cfg!(target_os = "linux") {
        if Path::new("/usr/bin/apt-get").is_file() {
            &["appimage", "deb"]
        } else {
            &["appimage"]
        }
    } else {
        &[]
    }
}

const ARTCRAFTX_SETUP_COMMAND: &str = r#"destination="$HOME/Applications/ArtCraft/ArtCraftX-source"
if [ -e "$destination" ] && [ ! -d "$destination/.git" ]; then
  printf '%s\n' "Refusing to use $destination: it is not an ArtCraftX Git checkout."
elif [ ! -e "$destination" ]; then
  mkdir -p "$HOME/Applications/ArtCraft" && git clone https://github.com/storytold/artcraftx.git "$destination"
fi
if [ -d "$destination/.git" ]; then
  cd "$destination" && ./script/unix_dev.sh
fi
printf '%s\n' 'ArtCraftX launcher stopped. Review any output above before closing this terminal.'
exec bash
"#;

/// The upstream ArtCraftX checkout is the only source-only catalog entry.
/// It is a fixed command: no user input is interpolated into the shell script.
pub fn source_setup_command(app_id: &str) -> Result<&'static str> {
    ensure!(
        app_id == "artcraftx",
        "Source setup is not available for {app_id}"
    );
    Ok(ARTCRAFTX_SETUP_COMMAND)
}

/// Open Ubuntu's terminal with the fixed official ArtCraftX source launcher.
/// The terminal stays open so the user can inspect prerequisites and errors.
pub fn open_source_setup_terminal(app_id: &str) -> Result<String> {
    let command = source_setup_command(app_id)?;
    Command::new("gnome-terminal")
        .args(["--", "bash", "-lc", command])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("Could not open GNOME Terminal for ArtCraftX setup")?;
    Ok(
        "ArtCraftX setup terminal opened. Follow its output; Craft Hub did not install a package."
            .into(),
    )
}

pub use crate::model::{
    AppState, Asset, InstallMode, InstallOptions, Installation, Release, Snapshot, SystemInfo,
};

#[derive(Clone)]
pub struct Backend {
    state: PathBuf,
    applications: PathBuf,
    desktops: PathBuf,
    host: bool,
    client: Client,
    account: crate::github_account::Account,
    #[cfg(test)]
    test_origin: Option<String>,
}

#[derive(Default, Serialize, Deserialize)]
struct Cache {
    #[serde(default)]
    checked_at: u64,
    #[serde(default)]
    apps: BTreeMap<String, CachedApp>,
}

#[derive(Default, Clone, Serialize, Deserialize)]
struct CachedApp {
    #[serde(default)]
    releases: Vec<Release>,
    #[serde(default)]
    pages: Vec<github::Page>,
    #[serde(default)]
    stable: Option<github::Page>,
    #[serde(default)]
    preview: Option<github::Page>,
    #[serde(default)]
    history_checked_at: u64,
    error: Option<String>,
}

impl Cache {
    fn refresh_order(&self) -> Vec<&'static catalog::CatalogApp> {
        let mut apps: Vec<_> = catalog::CATALOG.iter().collect();
        // Retry incomplete repositories first so a low shared API allowance
        // cannot keep refreshing the same prefix and starving the others.
        apps.sort_by_key(|app| {
            self.apps
                .get(app.id)
                .is_some_and(|cached| cached.error.is_none())
        });
        apps
    }

    fn mark_complete_check(&mut self, timestamp: u64) {
        if catalog::CATALOG.iter().all(|app| {
            self.apps
                .get(app.id)
                .is_some_and(|cached| cached.error.is_none())
        }) {
            self.checked_at = timestamp;
        }
    }
}

impl Backend {
    pub fn new() -> Result<Self> {
        let home = dirs::home_dir().context("Cannot locate your home directory")?;
        Self::build(home, true)
    }

    /// Isolated home directory for tests/portable use. Never scans host packages,
    /// invokes host package installation, or uses the real home/XDG directories.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn at(root: PathBuf) -> Result<Self> {
        Self::build(root, false)
    }

    fn build(home: PathBuf, host: bool) -> Result<Self> {
        fs::create_dir_all(&home)?;
        let home = home.canonicalize()?;
        let data = if host {
            dirs::data_local_dir().unwrap_or_else(|| home.join(".local/share"))
        } else {
            home.join(".local/share")
        };
        // Canonicalize only the explicitly configured roots; reject symlinks below them.
        fs::create_dir_all(&data)?;
        let data = data.canonicalize()?;
        let state = local::directory(&data, "craft-hub")?;
        let desktops = local::directory(&data, "applications")?;
        let apps_parent = local::directory(&home, "Applications")?;
        let applications = local::directory(&apps_parent, "ArtCraft")?;
        let client = Client::builder()
            .user_agent("Craft-Hub/0.1")
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(45))
            .https_only(true)
            .redirect(reqwest::redirect::Policy::custom(|attempt| {
                let host = attempt.url().host_str().unwrap_or("");
                if attempt.previous().len() >= 8 {
                    return attempt.error("Too many redirects");
                }
                if matches!(
                    host,
                    "github.com"
                        | "api.github.com"
                        | "raw.githubusercontent.com"
                        | "release-assets.githubusercontent.com"
                        | "objects.githubusercontent.com"
                ) {
                    attempt.follow()
                } else {
                    attempt.error("Unexpected download redirect host")
                }
            }))
            .build()?;
        Ok(Self {
            state,
            applications,
            desktops,
            host,
            client,
            #[cfg(test)]
            test_origin: None,
            account: if host {
                crate::github_account::Account::shared()?
            } else {
                crate::github_account::Account::isolated()?
            },
        })
    }

    fn request_url(&self, url: &str) -> String {
        #[cfg(test)]
        if let Some(origin) = &self.test_origin {
            return format!("{origin}/{}", url.trim_start_matches("https://"));
        }
        url.into()
    }

    fn response_url(&self, response: &reqwest::blocking::Response) -> String {
        #[cfg(test)]
        if let Some(origin) = &self.test_origin {
            return response
                .url()
                .as_str()
                .replacen(&format!("{origin}/"), "https://", 1);
        }
        response.url().to_string()
    }

    fn lock(&self) -> Result<File> {
        for directory in [&self.state, &self.applications, &self.desktops] {
            anyhow::ensure!(
                directory.canonicalize()? == *directory,
                "A managed directory was redirected: {}",
                directory.display()
            );
        }
        let path = self.state.join("operation.lock");
        local::regular_or_missing(&path)?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;
        file.try_lock_exclusive()
            .context("Another Craft Hub operation is running. Try again after it finishes.")?;
        Ok(file)
    }

    fn load_cache(&self) -> (Cache, Vec<String>) {
        let path = self.state.join("releases.json");
        if !path.exists() {
            return (Cache::default(), vec![]);
        }
        match local::read_json(&path) {
            Ok(cache) => (cache, vec![]),
            Err(e) => (
                Cache::default(),
                vec![format!("Release cache could not be read: {e:#}")],
            ),
        }
    }

    /// Reads cached releases and scans installed apps; performs no network calls.
    pub fn snapshot(&self) -> Result<Snapshot> {
        let _lock = self.lock()?;
        let (cache, warnings) = self.load_cache();
        self.make_snapshot(cache, warnings)
    }

    fn make_snapshot(&self, cache: Cache, mut warnings: Vec<String>) -> Result<Snapshot> {
        let system = catalog::system_info();
        let packages = if self.host {
            local::packages(&mut warnings)
        } else {
            vec![]
        };
        let mut apps = Vec::new();
        for app in catalog::CATALOG {
            let cached = cache.apps.get(app.id);
            let mut releases = cached.map(|c| c.releases.clone()).unwrap_or_default();
            for release in &mut releases {
                for asset in &mut release.assets {
                    catalog::classify(asset, &system);
                }
            }
            let installations = self.scan(app, &packages, &mut warnings);
            apps.push(AppState {
                id: app.id.into(),
                name: app.name.into(),
                description: app.description.into(),
                category: app.category.into(),
                maturity: app.maturity.into(),
                icon_path: self
                    .icon_path(app)
                    .map(|p| p.to_string_lossy().into_owned()),
                installations,
                releases,
                error: cached.and_then(|c| c.error.clone()),
                mcp_supported: app.mcp,
            });
        }
        Ok(Snapshot {
            system,
            apps,
            checked_at: cache.checked_at,
            warnings,
        })
    }

    /// Checks latest stable releases only. Cached history is retained, not fetched.
    pub fn refresh(&self, progress: impl Fn(String)) -> Result<Snapshot> {
        self.refresh_with_options(false, progress)
    }

    /// Prerelease discovery is an explicit opt-in and reads only the recent page.
    pub fn refresh_with_options(
        &self,
        prerelease: bool,
        progress: impl Fn(String),
    ) -> Result<Snapshot> {
        let _lock = self.lock()?;
        let (mut cache, mut warnings) = self.load_cache();
        for app in cache.refresh_order() {
            progress(format!("Checking {} releases…", app.name));
            let held = cache.apps.entry(app.id.into()).or_default();
            match self.fetch_latest(app, held, prerelease, &progress) {
                Ok(updated) => {
                    *held = updated;
                }
                Err(error) => {
                    let message = format!("{error:#}");
                    held.error = Some(message.clone());
                    warnings.push(format!("{}: {message}", app.name));
                }
            }
            if let Err(e) = self.cache_icon(app) {
                warnings.push(format!("{} icon: {e:#}", app.name));
            }
        }
        // This is the last *complete* check, never the time one repository
        // succeeded while the rest remained stale or rate-limited.
        cache.mark_complete_check(now());
        local::write_json(&self.state.join("releases.json"), &cache)?;
        self.make_snapshot(cache, warnings)
    }

    /// Fetch/revalidate history for one explicitly requested app. Failed pages
    /// never replace the previous complete history or advance the catalog check.
    pub fn refresh_history(&self, app_id: &str, progress: impl Fn(String)) -> Result<Snapshot> {
        let app = catalog::app(app_id)?;
        let _lock = self.lock()?;
        let (mut cache, warnings) = self.load_cache();
        let held = cache.apps.entry(app.id.into()).or_default();
        let mut updated = self.fetch_releases(app, held, &progress)?;
        updated.history_checked_at = now();
        updated.error = held.error.clone();
        *held = updated;
        local::write_json(&self.state.join("releases.json"), &cache)?;
        self.make_snapshot(cache, warnings)
    }

    /// Installs one exact release asset, with its checksum obtained afresh from
    /// the catalog's GitHub repository. Update uses this same operation.
    pub fn install(
        &self,
        app_id: &str,
        tag: &str,
        asset_name: &str,
        progress: impl Fn(String),
    ) -> Result<String> {
        self.install_with_options(
            app_id,
            tag,
            asset_name,
            &InstallOptions::default(),
            progress,
        )
    }

    pub fn install_with_options(
        &self,
        app_id: &str,
        tag: &str,
        asset_name: &str,
        options: &InstallOptions,
        progress: impl Fn(String),
    ) -> Result<String> {
        let app = catalog::app(app_id)?;
        local::safe_filename(asset_name)?;
        anyhow::ensure!(
            options.mode == InstallMode::Parallel
                || (options.copy_from.is_none() && !options.copy_plugins),
            "Profile copying is available only for parallel installations"
        );
        anyhow::ensure!(
            options.mode != InstallMode::Parallel
                || asset_name.to_ascii_lowercase().ends_with(".appimage"),
            "Parallel installation requires an AppImage; DEB packages replace the system package"
        );
        if !self.host && asset_name.to_ascii_lowercase().ends_with(".deb") {
            bail!("System package operations are disabled for an isolated backend");
        }
        let _lock = self.lock()?;
        let release = self.fetch_release(app, tag)?;
        let asset = release
            .assets
            .iter()
            .find(|a| a.name == asset_name)
            .context("That asset is not in the selected GitHub release")?;
        if !asset.compatible {
            bail!(
                "{} is not compatible with this operating system and architecture",
                asset.name
            );
        }
        if !supported_formats().contains(&asset.format.as_str()) {
            bail!(
                "Installing {} is not supported on this host. Supported formats: {}",
                asset.format,
                supported_formats().join(", ")
            );
        }
        match asset.format.as_str() {
            "appimage" if options.mode == InstallMode::Parallel => {
                self.install_parallel(app, &release, asset, options, &progress)
            }
            "appimage" => self.install_appimage(app, &release, asset, &progress),
            "deb" if self.host => self.install_deb(app, &release, asset, &progress),
            "deb" => bail!("System package operations are disabled for an isolated backend"),
            format => bail!(
                "Installing {format} is not supported yet. Use the platform package manager; Craft Hub supports AppImage and Debian installation on Linux."
            ),
        }
    }

    pub fn uninstall(&self, app_id: &str, install_path: &str) -> Result<String> {
        let app = catalog::app(app_id)?;
        let _lock = self.lock()?;
        self.uninstall_local(app, install_path)
    }

    pub fn launch(&self, app_id: &str, install_path: &str) -> Result<String> {
        let app = catalog::app(app_id)?;
        let _lock = self.lock()?;
        self.launch_local(app, install_path)
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn path_text(path: &Path) -> Result<&str> {
    path.to_str().context("Path is not valid UTF-8")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn artcraftx_source_setup_is_fixed_and_exclusive() {
        let command = source_setup_command("artcraftx").expect("ArtCraftX setup command");
        assert!(command.contains("https://github.com/storytold/artcraftx.git"));
        assert!(command.contains("./script/unix_dev.sh"));
        assert!(source_setup_command("photocraft").is_err());
    }

    #[test]
    fn incomplete_checks_keep_the_last_complete_timestamp_and_retry_failed_apps_first() {
        let mut cache = Cache {
            checked_at: 123,
            ..Cache::default()
        };
        cache.mark_complete_check(456);
        assert_eq!(cache.checked_at, 123);
        for app in catalog::CATALOG {
            cache.apps.insert(app.id.into(), CachedApp::default());
        }
        cache
            .apps
            .get_mut("lightcraft")
            .expect("catalog entry")
            .error = Some("GitHub rate limit".into());
        cache.mark_complete_check(456);
        assert_eq!(cache.checked_at, 123);
        assert_eq!(cache.refresh_order()[0].id, "lightcraft");
        cache
            .apps
            .get_mut("lightcraft")
            .expect("catalog entry")
            .error = None;
        cache.mark_complete_check(789);
        assert_eq!(cache.checked_at, 789);
        assert_eq!(cache.refresh_order()[0].id, "photocraft");
    }

    #[test]
    fn cached_snapshot_retains_releases_and_repository_error() -> Result<()> {
        let root = tempfile::TempDir::new()?;
        let backend = Backend::at(root.path().to_owned())?;
        let mut cache = Cache {
            checked_at: 123,
            ..Cache::default()
        };
        cache.apps.insert(
            "photocraft".into(),
            CachedApp {
                releases: vec![Release {
                    tag: "v0.5.0".into(),
                    name: "0.5.0".into(),
                    prerelease: false,
                    published_at: "2026-01-01".into(),
                    notes: String::new(),
                    url: String::new(),
                    assets: vec![],
                }],
                error: Some("GitHub rate limit reached; cached releases retained".into()),
                pages: vec![],
                ..Default::default()
            },
        );
        local::write_json(&backend.state.join("releases.json"), &cache)?;
        let snapshot = backend.snapshot()?;
        assert_eq!(snapshot.checked_at, 123);
        let app = &snapshot.apps[0];
        assert_eq!(app.releases[0].tag, "v0.5.0");
        assert!(app.error.as_ref().is_some_and(|e| e.contains("rate limit")));
        Ok(())
    }

    #[test]
    #[ignore = "Contacts official GitHub endpoints; uses only an isolated temporary home"]
    fn github_catalog_smoke() -> Result<()> {
        let root = tempfile::TempDir::new()?;
        let backend = Backend::at(root.path().to_owned())?;
        let snapshot = backend.refresh(|message| eprintln!("{message}"))?;
        assert_eq!(snapshot.apps.len(), catalog::CATALOG.len());
        let photo = snapshot
            .apps
            .iter()
            .find(|a| a.id == "photocraft")
            .context("Missing catalog app")?;
        anyhow::ensure!(
            !photo.releases.is_empty(),
            "No PhotoCraft releases: {:?}",
            photo.error
        );
        assert!(
            photo
                .releases
                .iter()
                .flat_map(|r| &r.assets)
                .any(|a| a.format == "appimage" && a.os == "linux")
        );
        let cached = backend.snapshot()?;
        assert_eq!(
            cached.apps[0].releases.len(),
            snapshot.apps[0].releases.len()
        );
        for app in &snapshot.apps {
            eprintln!(
                "{}: {} releases, error={:?}",
                app.id,
                app.releases.len(),
                app.error
            );
        }
        assert!(snapshot.apps.iter().all(|a| a.installations.is_empty()));
        Ok(())
    }
}
