// Craft Hub – Google Fonts catalog and per-user font installation.
//
// @author    Mihai Calin Simion <simion.mihai.calin@gmail.com> | https://smcstylus.com
// @copyright Copyright (c) 2026 Mihai Calin Simion
// @license   MIT, see the LICENSE file
// @link      https://github.com/smcstylus/craft-hub

//! Google Fonts catalog and managed, per-user font installation.
//!
//! `new` and `cached` never access the network. Run `refresh`, `metadata`,
//! `install`, `uninstall`, `fetch_preview`, and preview loading on the UI's background worker.
//! A refresh pins the complete official repository tree to one commit; raw
//! downloads never follow the moving branch. No API key is needed. The optional
//! Google Fonts metadata feed supplies display names, never download URLs.
//!
//! Only this module's manifest-bearing directories are managed. Removed families
//! are moved outside fontconfig's search path into craft-hub/font-backups; they
//! are not deleted. Requires the application's existing anyhow, dirs, fs2, hex,
//! reqwest (blocking + rustls), serde (derive), serde_json, sha2 and tempfile.

use anyhow::{Context, Result, bail, ensure};
use fs2::FileExt;
use reqwest::{StatusCode, Url, blocking::Client, redirect::Policy};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{
    Arc, RwLock,
    atomic::{AtomicU64, Ordering},
};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const API: &str = "https://api.github.com/repos/google/fonts";
const NOTO_API: &str = "https://api.github.com/repos/notofonts/noto-fonts";
const METADATA_URL: &str = "https://fonts.google.com/metadata/fonts";
const MANIFEST: &str = ".craft-hub-font.json";
const OWNER: &str = "craft-hub/google-fonts/v1";
const MAX_JSON: u64 = 48 * 1024 * 1024;
const MAX_FONT: u64 = 96 * 1024 * 1024;
const MAX_TEXT: u64 = 1024 * 1024;
const MAX_FAMILY: u64 = 512 * 1024 * 1024;
const MAX_FILES: usize = 512;
const MAX_FAMILIES: usize = 20_000;
const REFRESH_INTERVAL: u64 = 60;

/// A repository family. `id` is an official path such as `ofl/outfit`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FontFamily {
    pub id: String,
    pub name: String,
    pub category: String,
    pub installed: bool,
    /// Advertised styles when available; otherwise the number of font files.
    pub styles: usize,
    pub license: String,
}

/// Cloneable handle; clones share the catalog and rate-limit state.
#[derive(Clone)]
pub struct Fonts {
    inner: Arc<Inner>,
}

struct Inner {
    client: Client,
    cache_file: PathBuf,
    state_dir: PathBuf,
    install_dir: PathBuf,
    catalog: RwLock<Snapshot>,
    warning: RwLock<Option<String>>,
    api_retry_at: AtomicU64,
    last_refresh: AtomicU64,
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct Snapshot {
    version: u32,
    revision: String,
    #[serde(default)]
    ref_etag: Option<String>,
    /// Pinned notofonts/noto-fonts commit; empty until the Noto source is loaded.
    #[serde(default)]
    noto_revision: String,
    families: Vec<CatalogFamily>,
}

impl Snapshot {
    /// Each family downloads from the commit its own source was pinned to.
    fn revision_for(&self, id: &str) -> &str {
        if id.starts_with("noto/") {
            &self.noto_revision
        } else {
            &self.revision
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct CatalogFamily {
    family: FontFamily,
    files: Vec<RemoteFile>,
    #[serde(default)]
    metadata_resolved: bool,
}

#[derive(Clone, Serialize, Deserialize)]
struct RemoteFile {
    /// Relative to the family, not to the repository.
    path: String,
    size: u64,
    sha: String,
}

#[derive(Deserialize)]
struct Tree {
    tree: Vec<TreeEntry>,
    // Missing this field must never silently turn a partial response into a catalog.
    truncated: bool,
}

#[derive(Deserialize)]
struct TreeEntry {
    path: String,
    mode: String,
    #[serde(rename = "type")]
    kind: String,
    sha: String,
    size: Option<u64>,
}

#[derive(Serialize, Deserialize)]
struct Installed {
    owner: String,
    revision: String,
    family: FontFamily,
    files: Vec<InstalledFile>,
}

#[derive(Serialize, Deserialize)]
struct InstalledFile {
    path: String,
    size: u64,
    sha256: String,
}

struct Download {
    bytes: Vec<u8>,
    etag: Option<String>,
}

impl Fonts {
    /// Opens the last valid snapshot without any network requests.
    pub fn new() -> Result<Self> {
        let data = dirs::data_local_dir().context("Cannot locate the user's data directory")?;
        let cache = dirs::cache_dir().context("Cannot locate the user's cache directory")?;
        Self::with_paths(
            cache.join("craft-hub/google-fonts-v1.json"),
            data.join("craft-hub"),
            data.join("fonts/craft-hub"),
        )
    }

    fn with_paths(cache_file: PathBuf, state_dir: PathBuf, install_dir: PathBuf) -> Result<Self> {
        let client = Client::builder()
            .user_agent("Craft-Hub-Google-Fonts/1.0")
            .https_only(true)
            .redirect(Policy::none())
            .connect_timeout(Duration::from_secs(12))
            .timeout(Duration::from_secs(120))
            .build()
            .context("Create font download client")?;
        let (catalog, warning) = match load_snapshot(&cache_file) {
            Ok(snapshot) => (snapshot, None),
            Err(e) if !cache_file.exists() => (
                Snapshot::default(),
                Some(format!("No cached font catalog yet: {e:#}")),
            ),
            Err(e) => (
                Snapshot::default(),
                Some(format!("Ignored invalid font catalog cache: {e:#}")),
            ),
        };
        Ok(Self {
            inner: Arc::new(Inner {
                client,
                cache_file,
                state_dir,
                install_dir,
                catalog: RwLock::new(catalog),
                warning: RwLock::new(warning),
                api_retry_at: AtomicU64::new(0),
                last_refresh: AtomicU64::new(0),
            }),
        })
    }

    /// Returns a fixed in-memory snapshot, overlaid with managed installations.
    /// An empty first-run catalog means a background refresh is needed.
    pub fn cached(&self) -> Vec<FontFamily> {
        let mut families: BTreeMap<String, FontFamily> = self
            .snapshot()
            .families
            .into_iter()
            .map(|record| {
                let mut f = record.family;
                f.installed = false;
                (f.id.clone(), f)
            })
            .collect();
        for installed in self.installed_families() {
            let mut f = installed.family;
            f.installed = true;
            families
                .entry(f.id.clone())
                .and_modify(|known| known.installed = true)
                .or_insert(f);
        }
        let mut families: Vec<_> = families.into_values().collect();
        families.sort_by_cached_key(|f| (f.name.to_lowercase(), f.id.clone()));
        families
    }

    /// Refreshes the complete official tree and atomically replaces its cache.
    /// A failed refresh retains and returns an existing catalog; `last_warning`
    /// explains stale/partial metadata. Without any catalog, failure is an error.
    pub fn refresh(&self) -> Result<Vec<FontFamily>> {
        let now = unix_time();
        let previous = self.inner.last_refresh.load(Ordering::Relaxed);
        if previous != 0 && now.saturating_sub(previous) < REFRESH_INTERVAL {
            let families = self.cached();
            ensure!(
                !families.is_empty(),
                "Font refresh was attempted recently; retry in a minute"
            );
            return Ok(families);
        }
        let _lock = self.operation_lock()?;
        self.inner.last_refresh.store(now, Ordering::Relaxed);
        self.set_warning(None);
        let google = self.refresh_catalog();
        // Noto is an optional extra source; its failure never hides the Google catalog.
        if google.is_ok()
            && let Err(error) = self.refresh_noto()
        {
            self.set_warning(Some(format!("Noto fonts unavailable: {error:#}")));
        }
        match google {
            Ok(()) => Ok(self.cached()),
            Err(error) => {
                self.set_warning(Some(format!(
                    "Using cached fonts; refresh failed: {error:#}"
                )));
                let cached = self.cached();
                if cached.is_empty() {
                    Err(error)
                } else {
                    Ok(cached)
                }
            }
        }
    }

    /// Optional UI status for offline fallback, rate limits, or metadata failure.
    pub fn last_warning(&self) -> Option<String> {
        self.inner
            .warning
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Lazily resolves authoritative METADATA.pb for a selected family.
    /// Useful for families absent from the optional bulk metadata endpoint.
    pub fn metadata(&self, id: &str) -> Result<FontFamily> {
        validate_id(id)?;
        let _lock = self.operation_lock()?;
        let mut snapshot = self.snapshot();
        let record = snapshot
            .families
            .iter_mut()
            .find(|r| r.family.id == id)
            .context("Font family is absent from the cached official catalog; refresh first")?;
        if !record.metadata_resolved {
            self.resolve_metadata(&snapshot.revision, record)?;
            self.save_snapshot(&snapshot)?;
            self.replace_snapshot(snapshot);
        }
        self.cached()
            .into_iter()
            .find(|f| f.id == id)
            .context("Font family is unavailable")
    }

    /// Downloads official font files and their license, validates them, then
    /// publishes one complete directory by rename. Existing directories are never overwritten.
    pub fn install(&self, id: &str) -> Result<String> {
        let safe = validate_id(id)?;
        let _lock = self.operation_lock()?;
        ensure_dir(&self.inner.install_dir)?;
        let destination = self.inner.install_dir.join(&safe);
        if fs::symlink_metadata(&destination).is_ok() {
            self.read_installed(&destination, Some(id))
                .context("Refusing to overwrite an unmanaged or damaged font directory")?;
            return Ok(format!("{id} is already installed"));
        }
        let snapshot = self.snapshot();
        let mut record = snapshot
            .families
            .iter()
            .find(|r| r.family.id == id)
            .cloned()
            .context("Font family is absent from the cached official catalog; refresh first")?;
        validate_catalog_family(&record)?;
        ensure!(
            record.files.iter().any(|f| is_license(&f.path)),
            "Official family contains no license; installation refused"
        );
        let mut expected_total = 0u64;
        for remote in &record.files {
            let limit = if is_font(&remote.path) {
                MAX_FONT
            } else {
                MAX_TEXT
            };
            ensure!(
                remote.size <= limit,
                "Official file {} exceeds its size limit",
                remote.path
            );
            expected_total = expected_total
                .checked_add(remote.size)
                .context("Font family size overflow")?;
        }
        ensure!(
            expected_total <= MAX_FAMILY,
            "Font family exceeds the 512 MiB installation limit"
        );
        let revision = snapshot.revision_for(id).to_owned();
        ensure!(is_sha(&revision), "No pinned official catalog available");
        let staging_root = self.inner.state_dir.join("font-staging");
        ensure_dir(&staging_root)?;
        let staging = tempfile::Builder::new()
            .prefix("family-")
            .tempdir_in(&staging_root)?;
        let staged_family = staging.path().join(&safe);
        ensure_dir(&staged_family)?;
        let mut manifest = Installed {
            owner: OWNER.to_owned(),
            revision: revision.clone(),
            family: record.family.clone(),
            files: Vec::new(),
        };
        let mut total = 0u64;
        let mut fonts = 0;
        let mut licenses = 0;
        for remote in &record.files {
            let limit = if is_font(&remote.path) {
                MAX_FONT
            } else {
                MAX_TEXT
            };
            total = total
                .checked_add(remote.size)
                .context("Font family size overflow")?;
            ensure!(
                total <= MAX_FAMILY,
                "Font family exceeds the 512 MiB installation limit"
            );
            let bytes = self.download_file(&revision, id, remote, limit)?;
            if is_font(&remote.path) {
                validate_font(&bytes).with_context(|| format!("Invalid font {}", remote.path))?;
                fonts += 1;
            } else if is_license(&remote.path) {
                validate_license(&bytes)?;
                licenses += 1;
            } else if remote.path == "METADATA.pb" {
                apply_metadata(&mut manifest.family, &bytes)?;
                record.metadata_resolved = true;
            }
            let path = staged_family.join(&remote.path);
            ensure_dir(path.parent().context("Missing font parent directory")?)?;
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
            manifest.files.push(InstalledFile {
                path: remote.path.clone(),
                size: bytes.len() as u64,
                sha256: hex::encode(Sha256::digest(&bytes)),
            });
        }
        ensure!(
            fonts > 0,
            "Official family contains no installable TTF/OTF fonts"
        );
        ensure!(
            licenses > 0,
            "Official family contains no license; installation refused"
        );
        manifest.family.installed = true;
        write_json(&staged_family.join(MANIFEST), &manifest)?;
        // Recheck immediately before commit. The advisory lock serializes all Craft Hub handles.
        ensure_no_symlinks(&self.inner.install_dir)?;
        ensure!(
            fs::symlink_metadata(&destination).is_err(),
            "Font destination appeared during installation"
        );
        fs::rename(&staged_family, &destination).context(
            "Atomically publish font family (staging and fonts must be on the same filesystem)",
        )?;
        sync_dir(&self.inner.install_dir)?;
        // Saving the nicer display name is optional after installation has committed.
        let mut updated = snapshot;
        if let Some(entry) = updated.families.iter_mut().find(|r| r.family.id == id) {
            entry.family = manifest.family.clone();
            entry.family.installed = false;
            entry.metadata_resolved = record.metadata_resolved;
        }
        if let Err(e) = self.save_snapshot(&updated) {
            self.set_warning(Some(format!(
                "Fonts installed, but catalog cache could not be updated: {e:#}"
            )));
        }
        self.replace_snapshot(updated);
        Ok(format!(
            "Installed {} ({} font files){}",
            manifest.family.name,
            fonts,
            self.refresh_fontconfig()
        ))
    }

    /// Moves only a manifest-bearing managed family to a recoverable backup.
    /// The returned message includes the backup location.
    pub fn uninstall(&self, id: &str) -> Result<String> {
        let _lock = self.operation_lock()?;
        let backup = self.move_to_backup(id)?;
        Ok(format!(
            "Removed {id}; recoverable backup: {}{}",
            backup.display(),
            self.refresh_fontconfig()
        ))
    }

    /// Returns a verified TTF/OTF from a managed installation, never a remote URL.
    pub fn preview_path(&self, id: &str) -> Option<PathBuf> {
        let directory = self.inner.install_dir.join(validate_id(id).ok()?);
        let installed = self.read_installed(&directory, Some(id)).ok()?;
        let mut files: Vec<_> = installed
            .files
            .iter()
            .filter(|f| is_font(&f.path))
            .collect();
        files.sort_by_key(|f| {
            (
                !f.path.to_ascii_lowercase().contains("regular"),
                f.path.clone(),
            )
        });
        files.into_iter().find_map(|file| {
            let path = directory.join(&file.path);
            let bytes = read_regular(&path, MAX_FONT).ok()?;
            (bytes.len() as u64 == file.size
                && hex::encode(Sha256::digest(&bytes)) == file.sha256
                && validate_font(&bytes).is_ok())
            .then_some(path)
        })
    }

    /// Fetches one pinned official font into a preview-only cache. This never
    /// installs fonts or runs fontconfig. Subsequent previews work offline.
    pub fn fetch_preview(&self, id: &str) -> Result<PathBuf> {
        validate_id(id)?;
        if let Some(path) = self.preview_path(id) {
            return Ok(path);
        }
        let snapshot = self.snapshot();
        let record = snapshot
            .families
            .iter()
            .find(|r| r.family.id == id)
            .context("Font family is absent from the cached official catalog; refresh first")?;
        let remote = record
            .files
            .iter()
            .filter(|f| is_font(&f.path))
            .min_by_key(|f| (!f.path.to_ascii_lowercase().contains("regular"), f.size))
            .context("Family has no previewable font")?;
        let previews = self
            .inner
            .cache_file
            .parent()
            .context("Missing preview cache directory")?
            .join("font-previews");
        let extension = if remote.path.to_ascii_lowercase().ends_with(".otf") {
            "otf"
        } else {
            "ttf"
        };
        let path = previews.join(format!("{}.{}", remote.sha, extension));
        let checksum = previews.join(format!("{}.json", remote.sha));
        let cached = || -> Result<()> {
            let bytes = read_regular(&path, MAX_FONT)?;
            let digest: String = serde_json::from_slice(&read_regular(&checksum, 256)?)?;
            ensure!(
                bytes.len() as u64 == remote.size && hex::encode(Sha256::digest(&bytes)) == digest,
                "Preview cache checksum mismatch"
            );
            validate_font(&bytes)
        };
        if cached().is_ok() {
            return Ok(path);
        }
        // Resolve names lazily as a family is selected, including families
        // absent from the bulk feed. Check cached previews first so an offline
        // preview never waits for a network timeout just to improve its name.
        if !record.metadata_resolved
            && let Err(error) = self.metadata(id)
        {
            self.set_warning(Some(format!("Preview will use cached metadata: {error:#}")));
        }
        let _lock = self.operation_lock()?;
        let bytes = self.download_file(snapshot.revision_for(id), id, remote, MAX_FONT)?;
        validate_font(&bytes)?;
        ensure_dir(&previews)?;
        ensure_no_symlinks(&path)?;
        let mut temp = tempfile::NamedTempFile::new_in(&previews)?;
        temp.write_all(&bytes)?;
        temp.as_file().sync_all()?;
        temp.persist(&path)
            .map_err(|e| e.error)
            .context("Save font preview")?;
        write_json(&checksum, &hex::encode(Sha256::digest(&bytes)))?;
        Ok(path)
    }

    fn snapshot(&self) -> Snapshot {
        self.inner
            .catalog
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn replace_snapshot(&self, snapshot: Snapshot) {
        *self
            .inner
            .catalog
            .write()
            .unwrap_or_else(|e| e.into_inner()) = snapshot;
    }

    fn set_warning(&self, warning: Option<String>) {
        *self
            .inner
            .warning
            .write()
            .unwrap_or_else(|e| e.into_inner()) = warning;
    }

    fn operation_lock(&self) -> Result<File> {
        ensure_dir(&self.inner.state_dir)?;
        let path = self.inner.state_dir.join("google-fonts.lock");
        ensure_no_symlinks(&path)?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;
        FileExt::try_lock_exclusive(&file)
            .context("Another Craft Hub font operation is running; try again shortly")?;
        Ok(file)
    }

    fn save_snapshot(&self, snapshot: &Snapshot) -> Result<()> {
        validate_snapshot(snapshot)?;
        write_json(&self.inner.cache_file, snapshot)
    }

    fn refresh_catalog(&self) -> Result<()> {
        let mut old = self.snapshot();
        let response = self.download(
            &format!("{API}/git/ref/heads/main"),
            MAX_TEXT,
            old.ref_etag.as_deref(),
        )?;
        let Some(response) = response else {
            ensure!(
                !old.families.is_empty(),
                "Server returned unchanged for an empty cache"
            );
            self.enrich_display_metadata(&mut old);
            self.save_snapshot(&old)?;
            self.replace_snapshot(old);
            return Ok(());
        };
        let value: serde_json::Value = serde_json::from_slice(&response.bytes)?;
        let revision = value
            .pointer("/object/sha")
            .and_then(|v| v.as_str())
            .context("Missing official main commit")?;
        ensure!(is_sha(revision), "Invalid official main commit");
        if old.revision == revision && !old.families.is_empty() {
            old.ref_etag = response.etag;
            self.enrich_display_metadata(&mut old);
            self.save_snapshot(&old)?;
            self.replace_snapshot(old);
            return Ok(());
        }
        let tree = self.full_tree(revision)?;
        let mut next = catalog_from_tree(revision, tree)?;
        next.ref_etag = response.etag;
        // Keep names resolved from a previous pinned METADATA.pb when its blob is unchanged.
        let previous: BTreeMap<_, _> = old
            .families
            .iter()
            .map(|f| (f.family.id.as_str(), f))
            .collect();
        for record in &mut next.families {
            if let Some(prior) = previous.get(record.family.id.as_str()) {
                let sha = |r: &CatalogFamily| {
                    r.files
                        .iter()
                        .find(|f| f.path == "METADATA.pb")
                        .map(|f| f.sha.clone())
                };
                if sha(prior).is_some() && sha(prior) == sha(record) {
                    record.family.name = prior.family.name.clone();
                    record.family.category = prior.family.category.clone();
                    record.family.styles = prior.family.styles;
                    record.family.license = prior.family.license.clone();
                    record.metadata_resolved = prior.metadata_resolved;
                }
            }
        }
        self.enrich_display_metadata(&mut next);
        self.save_snapshot(&next)?;
        self.replace_snapshot(next);
        Ok(())
    }

    /// Adds the families of notofonts/noto-fonts (`unhinted/ttf`) that Google Fonts
    /// does not already carry, pinned to one commit like the Google catalog.
    fn refresh_noto(&self) -> Result<()> {
        let mut snapshot = self.snapshot();
        let reference = self
            .download(&format!("{NOTO_API}/git/ref/heads/main"), MAX_TEXT, None)?
            .context("Empty Noto reference response")?;
        let value: serde_json::Value = serde_json::from_slice(&reference.bytes)?;
        let revision = value
            .pointer("/object/sha")
            .and_then(|v| v.as_str())
            .context("Missing Noto main commit")?;
        ensure!(is_sha(revision), "Invalid Noto main commit");
        let has_noto = snapshot
            .families
            .iter()
            .any(|f| f.family.id.starts_with("noto/"));
        if snapshot.noto_revision == revision && has_noto {
            return Ok(());
        }
        let fetch = |path: &str| -> Result<Tree> {
            let download = self
                .download(
                    &format!("{NOTO_API}/git/trees/{revision}{path}"),
                    MAX_JSON,
                    None,
                )?
                .context("Empty Noto tree response")?;
            serde_json::from_slice(&download.bytes).context("Parse Noto tree")
        };
        let fonts = fetch(":unhinted/ttf?recursive=1")?;
        ensure!(!fonts.truncated, "Noto font tree is truncated");
        let root = fetch("")?;
        let license = root
            .tree
            .into_iter()
            .find(|e| e.path == "LICENSE" && e.kind == "blob")
            .context("Noto repository has no LICENSE")?;
        snapshot
            .families
            .retain(|f| !f.family.id.starts_with("noto/"));
        let taken: BTreeSet<String> = snapshot
            .families
            .iter()
            .map(|f| compact(f.family.id.split_once('/').map_or("", |p| p.1)))
            .collect();
        snapshot
            .families
            .extend(noto_families(fonts.tree, &license, &taken)?);
        snapshot.noto_revision = revision.to_owned();
        self.save_snapshot(&snapshot)?;
        self.replace_snapshot(snapshot);
        Ok(())
    }

    fn enrich_display_metadata(&self, snapshot: &mut Snapshot) {
        match self.download(METADATA_URL, MAX_JSON, None).and_then(|r| {
            enrich_catalog(
                snapshot,
                &r.context("Empty Google Fonts metadata response")?.bytes,
            )
        }) {
            Ok(()) => {}
            Err(e) => self.set_warning(Some(format!(
                "Full official font tree loaded; some display metadata is unavailable: {e:#}"
            ))),
        }
    }

    fn full_tree(&self, revision: &str) -> Result<Vec<TreeEntry>> {
        let tree = self.fetch_tree(revision, true)?;
        if !tree.truncated {
            return Ok(tree.tree);
        }
        // GitHub can truncate recursive trees. Retry complete subtrees, pinned to
        // their hashes; never publish a partial tree as the complete catalog.
        let root = self.fetch_tree(revision, false)?;
        ensure!(!root.truncated, "Official root tree is truncated");
        let mut pending = VecDeque::new();
        for entry in root.tree {
            if entry.kind == "tree" && matches!(entry.path.as_str(), "ofl" | "apache" | "ufl") {
                pending.push_back((entry.path, entry.sha));
            }
        }
        ensure!(!pending.is_empty(), "Official font roots are absent");
        let mut all = Vec::new();
        let mut requests = 2;
        while let Some((prefix, sha)) = pending.pop_front() {
            ensure!(
                requests < 48,
                "Official tree requires too many requests; cached catalog retained to respect GitHub's anonymous API limit"
            );
            ensure!(is_sha(&sha), "Invalid subtree hash");
            let tree = self.fetch_tree(&sha, true)?;
            requests += 1;
            if tree.truncated {
                let shallow = self.fetch_tree(&sha, false)?;
                requests += 1;
                ensure!(!shallow.truncated, "Official subtree is truncated");
                for mut entry in shallow.tree {
                    validate_relative(&entry.path)?;
                    entry.path = format!("{prefix}/{}", entry.path);
                    if entry.kind == "tree" {
                        pending.push_back((entry.path, entry.sha));
                    } else {
                        all.push(entry);
                    }
                }
            } else {
                for mut entry in tree.tree {
                    validate_relative(&entry.path)?;
                    entry.path = format!("{prefix}/{}", entry.path);
                    all.push(entry);
                }
            }
            ensure!(
                all.len() <= 200_000,
                "Official font tree exceeds the entry limit"
            );
        }
        Ok(all)
    }

    fn fetch_tree(&self, revision: &str, recursive: bool) -> Result<Tree> {
        ensure!(is_sha(revision), "Invalid tree revision");
        let suffix = if recursive { "?recursive=1" } else { "" };
        let download = self
            .download(
                &format!("{API}/git/trees/{revision}{suffix}"),
                MAX_JSON,
                None,
            )?
            .context("Empty tree response")?;
        serde_json::from_slice(&download.bytes).context("Parse official Google Fonts tree")
    }

    fn resolve_metadata(&self, revision: &str, record: &mut CatalogFamily) -> Result<()> {
        let remote = record
            .files
            .iter()
            .find(|f| f.path == "METADATA.pb")
            .context("This official family has no METADATA.pb")?;
        let bytes = self.download_file(revision, &record.family.id, remote, MAX_TEXT)?;
        apply_metadata(&mut record.family, &bytes)?;
        record.metadata_resolved = true;
        Ok(())
    }

    fn download_file(
        &self,
        revision: &str,
        id: &str,
        file: &RemoteFile,
        limit: u64,
    ) -> Result<Vec<u8>> {
        ensure!(
            file.size > 0 && file.size <= limit,
            "Official file {} exceeds its size limit",
            file.path
        );
        let url = raw_url(revision, id, &file.path)?;
        let download = self
            .download(url.as_str(), limit, None)?
            .context("Empty font response")?;
        ensure!(
            download.bytes.len() as u64 == file.size,
            "Incomplete download of {}",
            file.path
        );
        Ok(download.bytes)
    }

    fn download(&self, url: &str, limit: u64, etag: Option<&str>) -> Result<Option<Download>> {
        let url = Url::parse(url)?;
        validate_origin(&url)?;
        let api = url.host_str() == Some("api.github.com");
        if api {
            let retry_at = self.inner.api_retry_at.load(Ordering::Relaxed);
            ensure!(
                unix_time() >= retry_at,
                "GitHub API rate limit; retry after Unix time {retry_at}"
            );
        }
        let mut request = self.inner.client.get(url.clone());
        if api {
            request = request
                .header("Accept", "application/vnd.github+json")
                .header("X-GitHub-Api-Version", "2022-11-28");
        }
        if let Some(etag) = etag {
            request = request.header("If-None-Match", etag);
        }
        let response = request.send().with_context(|| {
            format!("Fetch {}", url.host_str().unwrap_or("official font source"))
        })?;
        if response.status() == StatusCode::NOT_MODIFIED {
            ensure!(etag.is_some(), "Unexpected unmodified response");
            return Ok(None);
        }
        if matches!(
            response.status(),
            StatusCode::FORBIDDEN | StatusCode::TOO_MANY_REQUESTS
        ) {
            let header_number = |name: &str| {
                response
                    .headers()
                    .get(name)
                    .and_then(|s| s.to_str().ok())
                    .and_then(|s| s.parse::<u64>().ok())
            };
            let retry_at = header_number("x-ratelimit-reset")
                .unwrap_or(0)
                .max(unix_time().saturating_add(header_number("retry-after").unwrap_or(60)));
            if api {
                self.inner.api_retry_at.store(retry_at, Ordering::Relaxed);
            }
            bail!(
                "Official font source returned {}; retry after Unix time {retry_at}",
                response.status()
            );
        }
        ensure!(
            response.status().is_success(),
            "Official font source returned HTTP {}",
            response.status()
        );
        ensure!(
            response.content_length().unwrap_or(0) <= limit,
            "Official response exceeds download limit"
        );
        let etag = response
            .headers()
            .get("etag")
            .and_then(|s| s.to_str().ok())
            .map(str::to_owned);
        let mut bytes = Vec::new();
        response.take(limit + 1).read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() as u64 <= limit,
            "Official response exceeds download limit"
        );
        Ok(Some(Download { bytes, etag }))
    }

    fn installed_families(&self) -> Vec<Installed> {
        if ensure_no_symlinks(&self.inner.install_dir).is_err() {
            return Vec::new();
        }
        let Ok(entries) = fs::read_dir(&self.inner.install_dir) else {
            return Vec::new();
        };
        entries
            .take(MAX_FAMILIES)
            .filter_map(|entry| self.read_installed(&entry.ok()?.path(), None).ok())
            .collect()
    }

    fn read_installed(&self, directory: &Path, id: Option<&str>) -> Result<Installed> {
        ensure!(
            directory.parent() == Some(self.inner.install_dir.as_path()),
            "Directory is outside the managed font root"
        );
        let bytes = read_regular(&directory.join(MANIFEST), MAX_TEXT)?;
        let installed: Installed = serde_json::from_slice(&bytes)?;
        ensure!(
            installed.owner == OWNER && is_sha(&installed.revision),
            "Not a Craft Hub font manifest"
        );
        let safe = validate_id(&installed.family.id)?;
        ensure!(
            directory.file_name().and_then(|s| s.to_str()) == Some(safe.as_str()),
            "Manifest family does not match its directory"
        );
        if let Some(id) = id {
            ensure!(
                installed.family.id == id,
                "Installed family ID does not match"
            );
        }
        ensure!(
            !installed.files.is_empty() && installed.files.len() <= MAX_FILES,
            "Invalid manifest file count"
        );
        let mut paths = BTreeSet::new();
        let mut total = 0u64;
        for file in &installed.files {
            validate_relative(&file.path)?;
            ensure!(
                is_font(&file.path) || is_license(&file.path) || file.path == "METADATA.pb",
                "Unexpected managed file"
            );
            ensure!(paths.insert(&file.path), "Duplicate managed file");
            ensure!(
                file.sha256.len() == 64 && file.sha256.bytes().all(|b| b.is_ascii_hexdigit()),
                "Invalid file checksum"
            );
            ensure!(
                file.size > 0
                    && file.size
                        <= if is_font(&file.path) {
                            MAX_FONT
                        } else {
                            MAX_TEXT
                        },
                "Invalid managed file size"
            );
            total = total
                .checked_add(file.size)
                .context("Manifest size overflow")?;
        }
        ensure!(total <= MAX_FAMILY, "Manifest exceeds family size limit");
        ensure!(
            installed.files.iter().any(|f| is_font(&f.path))
                && installed.files.iter().any(|f| is_license(&f.path)),
            "Incomplete managed manifest"
        );
        Ok(installed)
    }

    fn move_to_backup(&self, id: &str) -> Result<PathBuf> {
        let directory = self.inner.install_dir.join(validate_id(id)?);
        self.read_installed(&directory, Some(id))
            .context("Refusing to remove a directory without a matching Craft Hub manifest")?;
        let backup_root = self.inner.state_dir.join("font-backups");
        ensure_dir(&backup_root)?;
        // Persist the wrapper first so no destructor can delete a moved family.
        let backup = tempfile::Builder::new()
            .prefix("removed-")
            .tempdir_in(&backup_root)?
            .keep();
        let target = backup.join(validate_id(id)?);
        ensure_no_symlinks(&directory)?;
        fs::rename(&directory, &target)
            .context("Move font family to recoverable backup (must be on the same filesystem)")?;
        sync_dir(&self.inner.install_dir)?;
        sync_dir(&backup)?;
        Ok(target)
    }

    fn refresh_fontconfig(&self) -> String {
        // This is called only after an explicitly requested install/uninstall.
        // Scope the scan to our root; do not scan or change unrelated font folders.
        match Command::new("fc-cache")
            .arg("-f")
            .arg(&self.inner.install_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
        {
            Ok(status) if status.success() => String::new(),
            Ok(status) => format!("; font files were updated, but fc-cache exited with {status}"),
            Err(e) => format!("; font files were updated, but fc-cache could not run: {e}"),
        }
    }
}

fn unix_time() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn is_sha(value: &str) -> bool {
    value.len() == 40 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn validate_id(id: &str) -> Result<String> {
    let (root, family) = id
        .split_once('/')
        .context("Font ID must be a repository family path")?;
    ensure!(
        matches!(root, "ofl" | "apache" | "ufl" | "noto"),
        "Unknown official font root"
    );
    // Noto directory names are CamelCase; Google's are lower-case slugs.
    let allowed = |b: u8| {
        if root == "noto" {
            b.is_ascii_alphanumeric()
        } else {
            b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_'
        }
    };
    ensure!(
        !family.is_empty()
            && family.len() <= 160
            && family.as_bytes()[0].is_ascii_alphanumeric()
            && family.bytes().all(allowed),
        "Unsafe font family ID"
    );
    Ok(format!("{root}-{family}"))
}

fn validate_relative(path: &str) -> Result<()> {
    ensure!(
        !path.is_empty() && path.len() <= 1024,
        "Invalid relative font path length"
    );
    let parts: Vec<_> = path.split('/').collect();
    ensure!(parts.len() <= 12, "Font path is too deeply nested");
    for part in parts {
        ensure!(
            !part.is_empty()
                && part.len() <= 255
                && !part.starts_with('.')
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_. [],()+".contains(&b)),
            "Unsafe relative font path: {path}"
        );
    }
    Ok(())
}

fn is_font(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.ends_with(".ttf") || lower.ends_with(".otf")
}

fn is_license(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or("").to_ascii_uppercase();
    matches!(
        name.as_str(),
        "OFL.TXT" | "OFL" | "LICENSE" | "LICENSE.TXT" | "LICENCE" | "LICENCE.TXT" | "UFL.TXT"
    )
}

fn validate_origin(url: &Url) -> Result<()> {
    ensure!(
        url.scheme() == "https"
            && url.port_or_known_default() == Some(443)
            && url.username().is_empty()
            && url.password().is_none()
            && url.fragment().is_none(),
        "Unsafe font download origin"
    );
    let valid = match url.host_str() {
        Some("api.github.com") => {
            url.path().starts_with("/repos/google/fonts/git/")
                || url.path().starts_with("/repos/notofonts/noto-fonts/git/")
        }
        Some("raw.githubusercontent.com") => {
            (url.path().starts_with("/google/fonts/")
                || url.path().starts_with("/notofonts/noto-fonts/"))
                && url.query().is_none()
        }
        Some("fonts.google.com") => url.path() == "/metadata/fonts" && url.query().is_none(),
        _ => false,
    };
    ensure!(
        valid,
        "Font download is outside the official Google Fonts and Noto origins"
    );
    Ok(())
}

fn raw_url(revision: &str, id: &str, path: &str) -> Result<Url> {
    ensure!(is_sha(revision), "Font downloads require a fixed commit");
    validate_id(id)?;
    validate_relative(path)?;
    let mut url = Url::parse("https://raw.githubusercontent.com")?;
    let mut segments = url
        .path_segments_mut()
        .map_err(|_| anyhow::anyhow!("Invalid raw font URL"))?;
    if let Some(family) = id.strip_prefix("noto/") {
        segments.extend(["notofonts", "noto-fonts", revision]);
        // The one OFL text lives at the repository root, not in each family.
        if path == "LICENSE" {
            segments.push("LICENSE");
        } else {
            segments
                .extend(["unhinted", "ttf", family])
                .extend(path.split('/'));
        }
    } else {
        segments
            .extend(["google", "fonts", revision])
            .extend(id.split('/'))
            .extend(path.split('/'));
    }
    drop(segments);
    validate_origin(&url)?;
    Ok(url)
}

fn compact(name: &str) -> String {
    name.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// "NotoSansJP" -> "Noto Sans JP".
fn noto_display_name(dir: &str) -> String {
    let chars: Vec<char> = dir.chars().collect();
    let mut out = String::new();
    for (i, &c) in chars.iter().enumerate() {
        if i > 0 {
            let prev = chars[i - 1];
            let next_lower = chars.get(i + 1).is_some_and(|n| n.is_ascii_lowercase());
            if c.is_ascii_uppercase()
                && (prev.is_ascii_lowercase()
                    || prev.is_ascii_digit()
                    || (prev.is_ascii_uppercase() && next_lower))
            {
                out.push(' ');
            }
        }
        out.push(c);
    }
    out
}

/// Families of `unhinted/ttf` (paths relative to it) that no other source already
/// carries. Every family shares the repository's single OFL text.
fn noto_families(
    entries: Vec<TreeEntry>,
    license: &TreeEntry,
    taken: &BTreeSet<String>,
) -> Result<Vec<CatalogFamily>> {
    ensure!(is_sha(&license.sha), "Invalid Noto license hash");
    let license_size = license.size.context("Noto license has no size")?;
    let mut dirs: BTreeMap<String, Vec<RemoteFile>> = BTreeMap::new();
    for entry in entries {
        if entry.kind != "blob" || !matches!(entry.mode.as_str(), "100644" | "100755") {
            continue;
        }
        let Some((dir, file)) = entry.path.split_once('/') else {
            continue;
        };
        if file.contains('/') || !is_font(file) || validate_relative(file).is_err() {
            continue;
        }
        let (Some(size), true) = (entry.size, is_sha(&entry.sha)) else {
            continue;
        };
        dirs.entry(dir.to_owned()).or_default().push(RemoteFile {
            path: file.to_owned(),
            size,
            sha: entry.sha,
        });
    }
    let mut families = Vec::new();
    for (dir, mut files) in dirs {
        let id = format!("noto/{dir}");
        if validate_id(&id).is_err()
            || taken.contains(&compact(&dir))
            || files.len() > MAX_FILES - 1
        {
            continue;
        }
        files.sort_by(|a, b| a.path.cmp(&b.path));
        let styles = files.len();
        files.push(RemoteFile {
            path: "LICENSE".to_owned(),
            size: license_size,
            sha: license.sha.clone(),
        });
        let category = if dir.contains("Mono") {
            "Monospace"
        } else if dir.contains("Sans") {
            "Sans Serif"
        } else if dir.contains("Serif") {
            "Serif"
        } else {
            "Unknown"
        };
        families.push(CatalogFamily {
            family: FontFamily {
                name: noto_display_name(&dir),
                category: category.to_owned(),
                installed: false,
                styles,
                license: "OFL-1.1".to_owned(),
                id,
            },
            files,
            metadata_resolved: true,
        });
    }
    Ok(families)
}

fn catalog_from_tree(revision: &str, entries: Vec<TreeEntry>) -> Result<Snapshot> {
    ensure!(is_sha(revision), "Invalid catalog commit");
    ensure!(
        entries.len() <= 200_000,
        "Official tree exceeds the entry limit"
    );
    let mut families: BTreeMap<String, Vec<RemoteFile>> = BTreeMap::new();
    for entry in entries {
        // Some official fonts/licenses have Git's executable bit set. Treat
        // both regular blob modes as data; never preserve executable permissions.
        if entry.kind != "blob" || !matches!(entry.mode.as_str(), "100644" | "100755") {
            continue;
        }
        let mut parts = entry.path.splitn(3, '/');
        let (Some(root), Some(family), Some(path)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        if !matches!(root, "ofl" | "apache" | "ufl") {
            continue;
        }
        if !is_font(path) && !is_license(path) && path != "METADATA.pb" {
            continue;
        }
        let id = format!("{root}/{family}");
        validate_id(&id)?;
        validate_relative(path)?;
        ensure!(is_sha(&entry.sha), "Invalid official blob hash");
        families.entry(id).or_default().push(RemoteFile {
            path: path.to_owned(),
            size: entry.size.context("Official file has no size")?,
            sha: entry.sha,
        });
    }
    let families = families
        .into_iter()
        .filter(|(_, files)| files.iter().any(|f| is_font(&f.path)))
        .map(|(id, mut files)| {
            files.sort_by(|a, b| a.path.cmp(&b.path));
            let license = match id.split('/').next() {
                Some("ofl") => "OFL-1.1",
                Some("apache") => "Apache-2.0",
                _ => "Ubuntu-font-1.0",
            }
            .to_owned();
            CatalogFamily {
                family: FontFamily {
                    // This is an honest repository ID, not an invented display name.
                    name: id.clone(),
                    category: "Unknown".to_owned(),
                    installed: false,
                    styles: files.iter().filter(|f| is_font(&f.path)).count(),
                    license,
                    id,
                },
                files,
                metadata_resolved: false,
            }
        })
        .collect();
    let snapshot = Snapshot {
        version: 1,
        revision: revision.to_owned(),
        ref_etag: None,
        noto_revision: String::new(),
        families,
    };
    validate_snapshot(&snapshot)?;
    Ok(snapshot)
}

fn validate_catalog_family(record: &CatalogFamily) -> Result<()> {
    validate_id(&record.family.id)?;
    ensure!(
        !record.files.is_empty() && record.files.len() <= MAX_FILES,
        "Invalid font family file count"
    );
    ensure!(
        record.family.name.len() <= 512
            && record.family.category.len() <= 128
            && record.family.license.len() <= 128,
        "Invalid family metadata length"
    );
    let mut paths = BTreeSet::new();
    for file in &record.files {
        validate_relative(&file.path)?;
        ensure!(
            is_font(&file.path) || is_license(&file.path) || file.path == "METADATA.pb",
            "Unexpected catalog file"
        );
        ensure!(
            paths.insert(&file.path) && is_sha(&file.sha),
            "Invalid or duplicate official file"
        );
        // Oversized families remain browsable; install enforces download limits.
        ensure!(
            file.size > 0 && file.size <= 1024 * 1024 * 1024,
            "Invalid official file size"
        );
    }
    ensure!(
        record.files.iter().any(|f| is_font(&f.path)),
        "Family has no fonts"
    );
    Ok(())
}

fn validate_snapshot(snapshot: &Snapshot) -> Result<()> {
    ensure!(
        snapshot.version == 1 && is_sha(&snapshot.revision),
        "Unsupported font catalog cache"
    );
    ensure!(
        !snapshot.families.is_empty() && snapshot.families.len() <= MAX_FAMILIES,
        "Invalid font catalog count"
    );
    let mut ids = BTreeSet::new();
    for record in &snapshot.families {
        ensure!(ids.insert(&record.family.id), "Duplicate font family");
        validate_catalog_family(record)?;
    }
    ensure!(
        snapshot.noto_revision.is_empty() || is_sha(&snapshot.noto_revision),
        "Invalid Noto catalog commit"
    );
    if let Some(etag) = &snapshot.ref_etag {
        ensure!(
            etag.len() <= 512 && !etag.contains(['\r', '\n']),
            "Invalid catalog ETag"
        );
    }
    Ok(())
}

fn load_snapshot(path: &Path) -> Result<Snapshot> {
    let snapshot = serde_json::from_slice(&read_regular(path, MAX_JSON)?)?;
    validate_snapshot(&snapshot)?;
    Ok(snapshot)
}

/// Google Fonts returns JSON, sometimes with the conventional XSSI prefix.
fn enrich_catalog(snapshot: &mut Snapshot, bytes: &[u8]) -> Result<()> {
    let text = std::str::from_utf8(bytes)?
        .trim_start_matches('\u{feff}')
        .trim_start();
    let json = if text.starts_with(")]}'") {
        text.split_once('\n')
            .context("Invalid metadata XSSI prefix")?
            .1
    } else {
        text
    };
    let value: serde_json::Value = serde_json::from_str(json)?;
    let families = value
        .get("familyMetadataList")
        .and_then(|v| v.as_array())
        .context("Google Fonts metadata schema changed")?;
    ensure!(
        !families.is_empty() && families.len() <= MAX_FAMILIES,
        "Invalid Google Fonts metadata count"
    );
    let slug = |name: &str| {
        name.chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect::<String>()
    };
    let mut names: BTreeMap<String, Option<(&str, &str, usize)>> = BTreeMap::new();
    for family in families {
        let Some(name) = family.get("family").and_then(|v| v.as_str()) else {
            continue;
        };
        let Some(category) = family.get("category").and_then(|v| v.as_str()) else {
            continue;
        };
        if name.is_empty() || name.len() > 512 || category.len() > 128 {
            continue;
        }
        let styles = family
            .get("fonts")
            .and_then(|v| v.as_object())
            .map_or(0, |fonts| fonts.len());
        names
            .entry(slug(name))
            .and_modify(|entry| *entry = None)
            .or_insert(Some((name, category, styles)));
    }
    for record in &mut snapshot.families {
        if record.metadata_resolved {
            continue;
        }
        let leaf = record.family.id.split('/').nth(1).unwrap_or("");
        if let Some(Some((name, category, styles))) = names.get(&slug(leaf)) {
            record.family.name = (*name).to_owned();
            record.family.category = normalize_category(category);
            if *styles > 0 {
                record.family.styles = *styles;
            }
        }
    }
    Ok(())
}

fn normalize_category(category: &str) -> String {
    match category
        .to_ascii_uppercase()
        .replace([' ', '-'], "_")
        .as_str()
    {
        "SANS_SERIF" => "Sans Serif".to_owned(),
        "SERIF" => "Serif".to_owned(),
        "DISPLAY" => "Display".to_owned(),
        "HANDWRITING" => "Handwriting".to_owned(),
        "MONOSPACE" => "Monospace".to_owned(),
        _ => category.to_owned(),
    }
}

/// Reads top-level protobuf text strings without mistaking nested font/source
/// fields for family metadata. Quoted braces and # comments do not affect depth.
fn metadata_fields(bytes: &[u8]) -> Result<BTreeMap<String, String>> {
    ensure!(
        bytes.len() as u64 <= MAX_TEXT,
        "METADATA.pb exceeds its limit"
    );
    let text = std::str::from_utf8(bytes).context("METADATA.pb is not UTF-8")?;
    let mut fields = BTreeMap::new();
    let mut depth = 0usize;
    for line in text.lines() {
        let line = line.trim();
        if depth == 0
            && let Some((key, value)) = line.split_once(':')
            && matches!(key.trim(), "name" | "category" | "license")
        {
            let value = value.trim_start();
            let mut stream = serde_json::Deserializer::from_str(value).into_iter::<String>();
            if let Some(Ok(value)) = stream.next() {
                ensure!(
                    !value.is_empty() && value.len() <= 512 && !value.chars().any(char::is_control),
                    "Invalid family metadata string"
                );
                fields.entry(key.trim().to_owned()).or_insert(value);
            }
        }
        let mut quoted = false;
        let mut escaped = false;
        for c in line.chars() {
            if escaped {
                escaped = false;
                continue;
            }
            if quoted && c == '\\' {
                escaped = true;
                continue;
            }
            if c == '"' {
                quoted = !quoted;
                continue;
            }
            if !quoted {
                if c == '#' {
                    break;
                }
                if c == '{' {
                    depth += 1;
                    ensure!(depth <= 32, "METADATA.pb nesting is too deep");
                }
                if c == '}' {
                    depth = depth.checked_sub(1).context("Unbalanced METADATA.pb")?;
                }
            }
        }
        ensure!(!quoted, "Unterminated METADATA.pb string");
    }
    ensure!(depth == 0, "Unbalanced METADATA.pb");
    ensure!(
        fields.contains_key("name") && fields.contains_key("category"),
        "METADATA.pb is missing family name/category"
    );
    Ok(fields)
}

fn apply_metadata(family: &mut FontFamily, bytes: &[u8]) -> Result<()> {
    let fields = metadata_fields(bytes)?;
    family.name = fields.get("name").context("Missing family name")?.clone();
    family.category =
        normalize_category(fields.get("category").context("Missing family category")?);
    if let Some(license) = fields.get("license") {
        family.license = match license.as_str() {
            "OFL" => "OFL-1.1",
            "APACHE2" => "Apache-2.0",
            "UFL" => "Ubuntu-font-1.0",
            other => other,
        }
        .to_owned();
    }
    Ok(())
}

fn validate_font(bytes: &[u8]) -> Result<()> {
    ensure!(
        bytes.len() >= 12 && bytes.len() as u64 <= MAX_FONT,
        "Invalid font length"
    );
    ensure!(
        matches!(&bytes[..4], b"\x00\x01\x00\x00" | b"OTTO" | b"true"),
        "Not a TTF/OTF font (invalid SFNT magic)"
    );
    let count = u16::from_be_bytes([bytes[4], bytes[5]]) as usize;
    ensure!(
        count > 0 && count <= 512 && 12 + count * 16 <= bytes.len(),
        "Invalid SFNT table directory"
    );
    for entry in bytes[12..12 + count * 16].as_chunks::<16>().0 {
        let offset = u32::from_be_bytes([entry[8], entry[9], entry[10], entry[11]]) as u64;
        let length = u32::from_be_bytes([entry[12], entry[13], entry[14], entry[15]]) as u64;
        ensure!(
            offset >= (12 + count * 16) as u64 && offset + length <= bytes.len() as u64,
            "SFNT table is outside the font file"
        );
    }
    Ok(())
}

fn validate_license(bytes: &[u8]) -> Result<()> {
    let text = std::str::from_utf8(bytes)
        .context("Font license is not UTF-8")?
        .to_ascii_lowercase();
    ensure!(
        bytes.len() as u64 <= MAX_TEXT
            && !text.contains("<!doctype html")
            && !text.contains("<html"),
        "Invalid license response"
    );
    ensure!(
        text.contains("sil open font license")
            || text.contains("apache license")
            || text.contains("ubuntu font licence")
            || text.contains("ubuntu font license"),
        "Unrecognized official font license"
    );
    Ok(())
}

fn ensure_no_symlinks(path: &Path) -> Result<()> {
    ensure!(path.is_absolute(), "Font storage path must be absolute");
    let mut current = PathBuf::new();
    for component in path.components() {
        ensure!(
            !matches!(component, Component::ParentDir | Component::CurDir),
            "Unsafe font storage path"
        );
        current.push(component.as_os_str());
        match fs::symlink_metadata(&current) {
            Ok(metadata) => ensure!(
                !metadata.file_type().is_symlink(),
                "Refusing symlink in font storage: {}",
                current.display()
            ),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e).with_context(|| format!("Inspect {}", current.display())),
        }
    }
    Ok(())
}

fn ensure_dir(path: &Path) -> Result<()> {
    ensure_no_symlinks(path)?;
    fs::create_dir_all(path)?;
    ensure_no_symlinks(path)?;
    ensure!(
        fs::metadata(path)?.is_dir(),
        "Font storage path is not a directory"
    );
    Ok(())
}

fn read_regular(path: &Path, limit: u64) -> Result<Vec<u8>> {
    ensure_no_symlinks(path)?;
    let file = File::open(path)?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.len() <= limit,
        "Invalid or oversized font storage file"
    );
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= limit,
        "Font storage file exceeds its limit"
    );
    Ok(bytes)
}

fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    let parent = path.parent().context("Missing cache parent directory")?;
    ensure_dir(parent)?;
    ensure_no_symlinks(path)?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer(temp.as_file_mut(), value)?;
    temp.as_file_mut().sync_all()?;
    temp.persist(path)
        .map_err(|e| e.error)
        .context("Atomically save font data")?;
    sync_dir(parent)
}

fn sync_dir(path: &Path) -> Result<()> {
    File::open(path)?
        .sync_all()
        .with_context(|| format!("Sync font directory {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const REVISION: &str = "0123456789abcdef0123456789abcdef01234567";

    fn font_bytes(magic: &[u8; 4]) -> Vec<u8> {
        let mut bytes = vec![0; 32];
        bytes[..4].copy_from_slice(magic);
        bytes[5] = 1;
        bytes[12..16].copy_from_slice(b"name");
        bytes[23] = 28;
        bytes[27] = 4;
        bytes
    }

    fn entry(path: &str) -> TreeEntry {
        TreeEntry {
            path: path.to_owned(),
            mode: "100644".into(),
            kind: "blob".into(),
            sha: REVISION.into(),
            size: Some(32),
        }
    }

    fn catalog() -> Snapshot {
        catalog_from_tree(
            REVISION,
            vec![
                entry("ofl/outfit/Outfit[wght].ttf"),
                entry("ofl/outfit/OFL.txt"),
                entry("ofl/outfit/METADATA.pb"),
            ],
        )
        .unwrap()
    }

    fn isolated(root: &Path) -> Fonts {
        Fonts::with_paths(
            root.join("cache/fonts.json"),
            root.join("data/craft-hub"),
            root.join("data/fonts/craft-hub"),
        )
        .unwrap()
    }

    #[test]
    fn noto_source_skips_google_duplicates_and_downloads_from_its_own_repository() {
        let taken: BTreeSet<String> = ["notosans".to_owned()].into();
        let families = noto_families(
            vec![
                entry("NotoSans/NotoSans-Regular.ttf"),
                entry("NotoSansAdlam/NotoSansAdlam-Regular.ttf"),
                entry("NotoSansMonoCJKjp/readme.txt"),
                entry("NotoSansNKo/deep/NotoSansNKo-Regular.ttf"),
            ],
            &entry("LICENSE"),
            &taken,
        )
        .unwrap();
        assert_eq!(families.len(), 1);
        let f = &families[0];
        assert_eq!(
            (
                f.family.id.as_str(),
                f.family.name.as_str(),
                f.family.category.as_str()
            ),
            ("noto/NotoSansAdlam", "Noto Sans Adlam", "Sans Serif")
        );
        assert_eq!(f.files.last().unwrap().path, "LICENSE");
        assert_eq!(noto_display_name("NotoSansJP"), "Noto Sans JP");
        let font = raw_url(REVISION, &f.family.id, "NotoSansAdlam-Regular.ttf").unwrap();
        assert_eq!(
            font.path(),
            format!(
                "/notofonts/noto-fonts/{REVISION}/unhinted/ttf/NotoSansAdlam/NotoSansAdlam-Regular.ttf"
            )
        );
        let license = raw_url(REVISION, &f.family.id, "LICENSE").unwrap();
        assert_eq!(
            license.path(),
            format!("/notofonts/noto-fonts/{REVISION}/LICENSE")
        );
        assert!(validate_id("noto/../x").is_err() && validate_id("noto/Noto-Sans").is_err());
    }

    #[test]
    fn ids_and_file_paths_cannot_escape_the_managed_root() {
        assert_eq!(validate_id("ofl/outfit").unwrap(), "ofl-outfit");
        for id in [
            "",
            "outfit",
            "/ofl/outfit",
            "ofl/../outfit",
            "ofl/outfit/other",
            "ofl/%2e%2e",
            "ofl/outfit\\x",
            "ofl/Outfit",
            "evil/outfit",
            "ofl/-outfit",
        ] {
            assert!(validate_id(id).is_err(), "accepted {id}");
        }
        for path in [
            "../a.ttf",
            "/a.ttf",
            "a/../../b.ttf",
            "a//b.ttf",
            "a\\b.ttf",
            "a/%2e%2e/b.ttf",
            "a?download=1.ttf",
            ".hidden.ttf",
            "a\n.ttf",
            "C:/a.ttf",
        ] {
            assert!(validate_relative(path).is_err(), "accepted {path}");
        }
        assert!(validate_relative("static/Outfit-Regular.ttf").is_ok());
        assert!(validate_relative("Family[ital,wght].ttf").is_ok());
        assert_ne!(
            validate_id("ofl/outfit").unwrap(),
            validate_id("apache/outfit").unwrap()
        );
    }

    #[test]
    fn only_official_origins_and_pinned_encoded_raw_paths_are_used() {
        let url = raw_url(REVISION, "ofl/outfit", "Outfit[wght].ttf").unwrap();
        assert_eq!(url.host_str(), Some("raw.githubusercontent.com"));
        assert!(url.path().contains(REVISION));
        assert!(url.query().is_none());
        assert!(raw_url("main", "ofl/outfit", "a.ttf").is_err());
        for url in [
            "http://raw.githubusercontent.com/google/fonts/main/a.ttf",
            "https://raw.githubusercontent.com.evil.test/google/fonts/a",
            "https://evil@raw.githubusercontent.com/google/fonts/a",
            "https://raw.githubusercontent.com/other/fonts/a",
            "https://api.github.com/repos/other/fonts/git/trees/main",
            "https://fonts.google.com:444/metadata/fonts",
            "https://fonts.google.com/metadata/fonts#fragment",
        ] {
            assert!(
                validate_origin(&Url::parse(url).unwrap()).is_err(),
                "accepted {url}"
            );
        }
    }

    #[test]
    fn protobuf_metadata_uses_family_fields_and_ignores_nested_strings() {
        let data = br##"# official protobuf text
name: "A \"Quoted\" Family" # braces { in comments are ignored
fonts {
  name: "Wrong nested name"
  copyright: "quoted } and { braces"
}
category: "SANS_SERIF"
license: "OFL"
source {
  files {
    name: "Also wrong"
  }
}
"##;
        let mut family = catalog().families.remove(0).family;
        apply_metadata(&mut family, data).unwrap();
        assert_eq!(family.name, "A \"Quoted\" Family");
        assert_eq!(family.category, "Sans Serif");
        assert_eq!(family.license, "OFL-1.1");
        for bad in [
            b"name: \"Missing category\"".as_slice(),
            b"name: \"unterminated",
            b"}",
            b"fonts {\nname: \"Nested only\"\ncategory: \"SERIF\"\n}",
        ] {
            assert!(metadata_fields(bad).is_err());
        }
    }

    #[test]
    fn bulk_metadata_supports_xssi_and_never_creates_a_catalog_family() {
        let mut snapshot = catalog();
        enrich_catalog(&mut snapshot, b")]}'\n{\"familyMetadataList\":[{\"family\":\"Outfit\",\"category\":\"Sans Serif\",\"fonts\":{\"400\":{},\"700\":{}}},{\"family\":\"Imaginary Font\",\"category\":\"Serif\",\"fonts\":{}}]}").unwrap();
        assert_eq!(snapshot.families.len(), 1);
        assert_eq!(snapshot.families[0].family.name, "Outfit");
        assert_eq!(snapshot.families[0].family.styles, 2);
        assert!(enrich_catalog(&mut snapshot, b"<html>unavailable</html>").is_err());
        assert!(enrich_catalog(&mut snapshot, b"{}").is_err());
    }

    #[test]
    fn font_validation_rejects_html_truncation_and_invalid_table_ranges() {
        for magic in [b"\x00\x01\x00\x00", b"OTTO", b"true"] {
            validate_font(&font_bytes(magic)).unwrap();
        }
        assert!(validate_font(b"<html>not a font</html>").is_err());
        assert!(validate_font(b"OTTO").is_err());
        assert!(validate_font(&font_bytes(b"wOF2")).is_err());
        let mut font = font_bytes(b"OTTO");
        font[23] = 255;
        assert!(validate_font(&font).is_err());
        font[23] = 0;
        assert!(validate_font(&font).is_err());
        let mut font = font_bytes(b"OTTO");
        font[4] = 255;
        assert!(validate_font(&font).is_err());
    }

    #[test]
    fn catalog_includes_all_families_and_filters_git_symlinks_and_unrelated_files() {
        let mut link = entry("ofl/unsafe/Evil.ttf");
        link.mode = "120000".into();
        let mut license = entry("ofl/outfit/OFL.txt");
        license.mode = "100755".into();
        let snapshot = catalog_from_tree(
            REVISION,
            vec![
                entry("ofl/outfit/Outfit.ttf"),
                entry("apache/roboto/static/Roboto-Bold.ttf"),
                entry("ufl/ubuntu/Ubuntu.ttf"),
                entry("docs/sample.ttf"),
                link,
                license,
                entry("ofl/outfit/DESCRIPTION.en_us.html"),
            ],
        )
        .unwrap();
        assert_eq!(snapshot.families.len(), 3);
        assert!(
            snapshot
                .families
                .iter()
                .find(|r| r.family.id == "ofl/outfit")
                .unwrap()
                .files
                .iter()
                .any(|f| f.path == "OFL.txt")
        );
        assert!(
            snapshot
                .families
                .iter()
                .all(|r| r.family.name == r.family.id)
        );
        assert!(catalog_from_tree(REVISION, vec![entry("ofl/outfit/../../outside.ttf")]).is_err());
        assert!(
            catalog_from_tree(
                REVISION,
                vec![entry("ofl/outfit/a.ttf"), entry("ofl/outfit/a.ttf")]
            )
            .is_err()
        );
    }

    #[test]
    fn cache_round_trip_is_offline_and_corrupt_cache_is_not_trusted() {
        let root = tempfile::tempdir().unwrap();
        let fonts = isolated(root.path());
        fonts.save_snapshot(&catalog()).unwrap();
        let reopened = isolated(root.path());
        assert_eq!(reopened.cached().len(), 1);
        let mut bad = catalog();
        bad.families[0].files[0].path = "../outside.ttf".into();
        assert!(fonts.save_snapshot(&bad).is_err());
        assert_eq!(
            load_snapshot(&fonts.inner.cache_file)
                .unwrap()
                .families
                .len(),
            1
        );
        fs::write(&fonts.inner.cache_file, b"incomplete JSON").unwrap();
        assert!(isolated(root.path()).cached().is_empty());
    }

    fn seed_install(fonts: &Fonts) -> PathBuf {
        let directory = fonts.inner.install_dir.join("ofl-outfit");
        ensure_dir(&directory).unwrap();
        let bytes = font_bytes(b"\x00\x01\x00\x00");
        fs::write(directory.join("Outfit.ttf"), &bytes).unwrap();
        let license = b"SIL OPEN FONT LICENSE Version 1.1";
        fs::write(directory.join("OFL.txt"), license).unwrap();
        let installed = Installed {
            owner: OWNER.into(),
            revision: REVISION.into(),
            family: catalog().families.remove(0).family,
            files: vec![
                InstalledFile {
                    path: "Outfit.ttf".into(),
                    size: bytes.len() as u64,
                    sha256: hex::encode(Sha256::digest(&bytes)),
                },
                InstalledFile {
                    path: "OFL.txt".into(),
                    size: license.len() as u64,
                    sha256: hex::encode(Sha256::digest(license)),
                },
            ],
        };
        write_json(&directory.join(MANIFEST), &installed).unwrap();
        directory
    }

    #[test]
    fn preview_checks_integrity_and_uninstall_preserves_user_files_in_backup() {
        let root = tempfile::tempdir().unwrap();
        let fonts = isolated(root.path());
        let directory = seed_install(&fonts);
        assert!(fonts.cached()[0].installed);
        assert_eq!(
            fonts.preview_path("ofl/outfit"),
            Some(directory.join("Outfit.ttf"))
        );
        fs::write(directory.join("user-note.txt"), b"keep this").unwrap();
        fs::write(directory.join("Outfit.ttf"), b"modified").unwrap();
        assert!(fonts.preview_path("ofl/outfit").is_none());
        // Exercise the exact removal implementation without running fc-cache.
        let backup = fonts.move_to_backup("ofl/outfit").unwrap();
        assert!(!directory.exists());
        assert_eq!(
            fs::read(backup.join("user-note.txt")).unwrap(),
            b"keep this"
        );
        assert_eq!(fs::read(backup.join("Outfit.ttf")).unwrap(), b"modified");
        assert!(fonts.cached().is_empty());
        assert!(fonts.preview_path("ofl/outfit").is_none());
    }

    #[test]
    fn removal_refuses_unmanaged_directories_and_mismatched_manifests() {
        let root = tempfile::tempdir().unwrap();
        let fonts = isolated(root.path());
        let unmanaged = fonts.inner.install_dir.join("ofl-unmanaged");
        ensure_dir(&unmanaged).unwrap();
        fs::write(unmanaged.join("personal.ttf"), b"personal").unwrap();
        assert!(fonts.install("ofl/unmanaged").is_err());
        assert!(fonts.move_to_backup("ofl/unmanaged").is_err());
        assert!(unmanaged.join("personal.ttf").exists());
        let directory = seed_install(&fonts);
        fs::rename(&directory, fonts.inner.install_dir.join("ofl-wrong")).unwrap();
        assert!(fonts.move_to_backup("ofl/wrong").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_storage_and_preview_files_are_refused() {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().unwrap();
        let fonts = isolated(root.path());
        let directory = seed_install(&fonts);
        let outside = root.path().join("outside.ttf");
        fs::rename(directory.join("Outfit.ttf"), &outside).unwrap();
        symlink(&outside, directory.join("Outfit.ttf")).unwrap();
        assert!(fonts.preview_path("ofl/outfit").is_none());
        let link = root.path().join("link");
        symlink(&directory, &link).unwrap();
        assert!(ensure_dir(&link.join("nested")).is_err());
        assert!(!directory.join("nested").exists());
    }

    #[test]
    fn operation_lock_is_shared_across_handles() {
        let root = tempfile::tempdir().unwrap();
        let first = isolated(root.path());
        let second = isolated(root.path());
        let lock = first.operation_lock().unwrap();
        assert!(second.operation_lock().is_err());
        drop(lock);
        assert!(second.operation_lock().is_ok());
    }

    #[test]
    fn missing_license_is_rejected_before_staging_or_network_access() {
        let root = tempfile::tempdir().unwrap();
        let fonts = isolated(root.path());
        let mut snapshot = catalog();
        snapshot.families[0]
            .files
            .retain(|file| !is_license(&file.path));
        fonts.replace_snapshot(snapshot);
        let error = fonts.install("ofl/outfit").unwrap_err().to_string();
        assert!(error.contains("no license"));
        assert!(!fonts.inner.install_dir.join("ofl-outfit").exists());
        assert!(!fonts.inner.state_dir.join("font-staging").exists());
    }

    #[test]
    fn rate_limited_refresh_retains_offline_snapshot() {
        let root = tempfile::tempdir().unwrap();
        let fonts = isolated(root.path());
        fonts.replace_snapshot(catalog());
        fonts
            .inner
            .api_retry_at
            .store(unix_time() + 3600, Ordering::Relaxed);
        assert_eq!(fonts.refresh().unwrap().len(), 1);
        assert!(fonts.last_warning().unwrap().contains("rate limit"));
    }

    #[test]
    fn cached_preview_never_installs_fonts() {
        let root = tempfile::tempdir().unwrap();
        let fonts = isolated(root.path());
        let snapshot = catalog();
        let remote = snapshot.families[0]
            .files
            .iter()
            .find(|f| is_font(&f.path))
            .unwrap();
        let previews = root.path().join("cache/font-previews");
        ensure_dir(&previews).unwrap();
        let path = previews.join(format!("{}.ttf", remote.sha));
        let bytes = font_bytes(b"OTTO");
        fs::write(&path, &bytes).unwrap();
        write_json(
            &previews.join(format!("{}.json", remote.sha)),
            &hex::encode(Sha256::digest(&bytes)),
        )
        .unwrap();
        fonts.replace_snapshot(snapshot);
        assert_eq!(fonts.fetch_preview("ofl/outfit").unwrap(), path);
        assert!(!fonts.inner.install_dir.exists());
        assert!(fonts.preview_path("ofl/outfit").is_none());
    }

    /// Opt-in read-only network verification. Every cache path is temporary;
    /// no installed fonts are touched and fc-cache is never run.
    #[test]
    #[ignore = "requires access to official Google Fonts and GitHub endpoints"]
    fn official_catalog_and_preview_smoke() {
        let root = tempfile::tempdir().unwrap();
        let fonts = isolated(root.path());
        let catalog = fonts.refresh().unwrap();
        assert!(
            catalog.len() > 1000,
            "A full official catalog must be available"
        );
        let outfit = catalog.iter().find(|f| f.id == "ofl/outfit").unwrap();
        assert_eq!(outfit.name, "Outfit");
        assert_eq!(outfit.category, "Sans Serif");
        assert_eq!(fonts.metadata("ofl/outfit").unwrap().name, "Outfit");
        let path = fonts.fetch_preview("ofl/outfit").unwrap();
        assert!(path.starts_with(root.path()));
        assert!(path.is_file());
        assert!(!fonts.inner.install_dir.exists());
        let reopened = isolated(root.path());
        assert_eq!(reopened.cached().len(), catalog.len());
        assert_eq!(reopened.fetch_preview("ofl/outfit").unwrap(), path);
        eprintln!(
            "Verified {} official font families and an isolated Outfit preview",
            catalog.len()
        );
    }
}
