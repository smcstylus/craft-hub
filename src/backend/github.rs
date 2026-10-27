// Craft Hub – GitHub release discovery and caching.
//
// @author    Mihai Calin Simion <simion.mihai.calin@gmail.com> | https://smcstylus.com
// @copyright Copyright (c) 2026 Mihai Calin Simion
// @license   MIT, see the LICENSE file
// @link      https://github.com/smcstylus/craft-hub

use super::{
    Asset, Backend, CachedApp, Release,
    catalog::{self, CatalogApp},
    local,
};
use anyhow::{Context, Result, bail, ensure};
use reqwest::{StatusCode, Url, blocking::Response};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    io::{Read, Write},
    time::{Duration, Instant},
};

#[path = "github/latest.rs"]
mod latest;

#[derive(Debug)]
struct RateLimited;
impl std::fmt::Display for RateLimited {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("GitHub rate limit reached; cached metadata is retained")
    }
}
impl std::error::Error for RateLimited {}

#[derive(Clone, Default, Serialize, Deserialize)]
pub(super) struct Page {
    etag: Option<String>,
    next: bool,
    releases: Vec<Release>,
}

#[derive(Deserialize)]
struct GithubRelease {
    tag_name: String,
    name: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    published_at: Option<String>,
    body: Option<String>,
    html_url: String,
    assets: Vec<GithubAsset>,
}

#[derive(Deserialize)]
struct GithubAsset {
    name: String,
    browser_download_url: String,
    size: u64,
    digest: Option<String>,
}

impl GithubRelease {
    fn into_release(self) -> Release {
        let system = catalog::system_info();
        Release {
            name: self.name.unwrap_or_else(|| self.tag_name.clone()),
            tag: self.tag_name,
            prerelease: self.prerelease,
            published_at: self.published_at.unwrap_or_default(),
            notes: self.body.unwrap_or_default(),
            url: self.html_url,
            assets: self
                .assets
                .into_iter()
                .map(|a| {
                    let mut asset = Asset {
                        name: a.name,
                        url: a.browser_download_url,
                        size: a.size,
                        digest: a.digest,
                        os: String::new(),
                        arch: String::new(),
                        format: String::new(),
                        compatible: false,
                    };
                    catalog::classify(&mut asset, &system);
                    asset
                })
                .collect(),
        }
    }
}

impl Backend {
    fn api_get(&self, url: Url, etag: Option<&str>) -> Result<Response> {
        ensure!(
            url.scheme() == "https" && url.host_str() == Some("api.github.com"),
            "Untrusted GitHub API host"
        );
        let mut request = self
            .client
            .get(self.request_url(url.as_str()))
            .header("Accept", "application/vnd.github+json")
            // Every explicit, startup and hourly check must revalidate even
            // through an HTTP cache. A 304 is a fresh server confirmation of
            // the ETag, not permission to skip the online request.
            .header("Cache-Control", "no-cache")
            .header("X-GitHub-Api-Version", "2022-11-28");
        if let Some(etag) = etag {
            request = request.header("If-None-Match", etag);
        }
        let access = self.account.access()?;
        if self
            .account
            .view()
            .quota
            .as_ref()
            .is_some_and(|q| q.blocked())
        {
            return Err(RateLimited.into());
        }
        if let Some(token) = &access.token {
            request = request.bearer_auth(token.as_str());
        }
        let response = request.send().context("Could not contact GitHub")?;
        self.account
            .observe(response.headers(), response.status().as_u16(), &access);
        if matches!(
            response.status(),
            StatusCode::NOT_MODIFIED | StatusCode::NOT_FOUND
        ) {
            return Ok(response);
        }
        checked_response(response)
    }

    pub(super) fn fetch_releases(
        &self,
        app: &CatalogApp,
        cached: &CachedApp,
        progress: &impl Fn(String),
    ) -> Result<CachedApp> {
        let mut pages = Vec::new();
        let mut releases = Vec::new();
        for page_number in 1..=1000 {
            let mut url = Url::parse(&format!(
                "https://api.github.com/repos/storytold/{}/releases",
                app.id
            ))?;
            url.query_pairs_mut()
                .append_pair("per_page", "100")
                .append_pair("page", &page_number.to_string());
            let old = cached.pages.get(page_number - 1);
            let response = self.api_get(url, old.and_then(|p| p.etag.as_deref()))?;
            let page = if response.status() == StatusCode::NOT_MODIFIED {
                old.context("GitHub returned 304 without a cached page")?
                    .clone()
            } else {
                let etag = response
                    .headers()
                    .get("etag")
                    .and_then(|h| h.to_str().ok())
                    .map(str::to_owned);
                let next = response
                    .headers()
                    .get("link")
                    .and_then(|h| h.to_str().ok())
                    .is_some_and(|h| h.split(',').any(|s| s.contains("rel=\"next\"")));
                let data: Vec<GithubRelease> =
                    serde_json::from_slice(&limited_bytes(response, 32 * 1024 * 1024)?)?;
                Page {
                    etag,
                    next,
                    releases: data
                        .into_iter()
                        .filter(|r| !r.draft)
                        .map(GithubRelease::into_release)
                        .collect(),
                }
            };
            let next = page.next;
            releases.extend(page.releases.iter().cloned());
            pages.push(page);
            if !next {
                releases.sort_by(|a, b| catalog::release_cmp(b, a));
                let mut seen = std::collections::HashSet::new();
                releases.retain(|r| seen.insert(r.tag.clone()));
                return Ok(CachedApp {
                    pages,
                    releases,
                    error: None,
                    ..cached.clone()
                });
            }
            progress(format!(
                "{}: fetched page {page_number}; loading older versions…",
                app.name
            ));
        }
        bail!("GitHub pagination exceeded the safety limit; previous complete cache retained")
    }

    pub(super) fn fetch_release(&self, app: &CatalogApp, tag: &str) -> Result<Release> {
        ensure!(
            !tag.is_empty() && tag.len() <= 200 && !tag.chars().any(char::is_control),
            "Invalid release tag"
        );
        let mut url = Url::parse(&format!(
            "https://api.github.com/repos/storytold/{}/releases/tags/",
            app.id
        ))?;
        url.path_segments_mut()
            .map_err(|_| anyhow::anyhow!("Invalid GitHub URL"))?
            .pop_if_empty()
            .push(tag);
        let response = match self.api_get(url, None) {
            Ok(response) => checked_response(response)?,
            Err(error) if error.is::<RateLimited>() => return self.release_from_manifest(app, tag),
            Err(error) => return Err(error),
        };
        let release: GithubRelease =
            serde_json::from_slice(&limited_bytes(response, 32 * 1024 * 1024)?)?;
        ensure!(
            !release.draft && release.tag_name == tag,
            "GitHub returned a different or unpublished release"
        );
        Ok(release.into_release())
    }

    fn expected_digest(
        &self,
        app: &CatalogApp,
        release: &Release,
        asset: &Asset,
    ) -> Result<String> {
        if let Some(hash) = asset
            .digest
            .as_deref()
            .and_then(|digest| digest.strip_prefix("sha256:"))
        {
            ensure!(valid_hash(hash), "Invalid SHA-256 digest from GitHub");
            return Ok(hash.to_ascii_lowercase());
        }
        for sums in release.assets.iter().filter(|a| {
            matches!(
                a.name.to_ascii_lowercase().as_str(),
                "sha256sums" | "sha256sums.txt" | "sha256sum.txt" | "checksums.txt"
            )
        }) {
            trusted_asset_url(app, &sums.url)?;
            let bytes = limited_bytes(
                checked_response(self.client.get(self.request_url(&sums.url)).send()?)?,
                2 * 1024 * 1024,
            )?;
            if let Some(hash) = sums
                .digest
                .as_deref()
                .and_then(|d| d.strip_prefix("sha256:"))
            {
                ensure!(
                    valid_hash(hash)
                        && hex::encode(Sha256::digest(&bytes)).eq_ignore_ascii_case(hash),
                    "Checksum manifest digest mismatch"
                );
            }
            if let Some(hash) = checksum_for(std::str::from_utf8(&bytes)?, &asset.name)? {
                return Ok(hash);
            }
        }
        bail!(
            "No trusted SHA-256 digest or SHA256SUMS entry is available for {}. Installation refused.",
            asset.name
        )
    }

    pub(super) fn download(
        &self,
        app: &CatalogApp,
        release: &Release,
        asset: &Asset,
        destination: &mut std::fs::File,
        progress: &impl Fn(String),
    ) -> Result<String> {
        local::safe_filename(&asset.name)?;
        trusted_asset_url(app, &asset.url)?;
        ensure!(
            asset.size <= 8 * 1024 * 1024 * 1024,
            "Unsupported asset size"
        );
        let expected = self.expected_digest(app, release, asset)?;
        progress(format!(
            "Downloading {} ({} MiB)…",
            asset.name,
            asset.size / 1024 / 1024
        ));
        let mut response = checked_response(
            self.client
                .get(self.request_url(&asset.url))
                .timeout(Duration::from_secs(1800))
                .send()?,
        )?;
        let mut buffer = [0_u8; 128 * 1024];
        let mut total = 0_u64;
        let mut hash = Sha256::new();
        let mut last = Instant::now();
        loop {
            let read = response.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            total += read as u64;
            ensure!(
                total <= 8 * 1024 * 1024 * 1024,
                "Download exceeded safety limit"
            );
            ensure!(
                asset.size == 0 || total <= asset.size,
                "Download exceeded the published size"
            );
            hash.update(&buffer[..read]);
            destination.write_all(&buffer[..read])?;
            if last.elapsed() > Duration::from_millis(500) {
                progress(format!(
                    "Downloading {}: {} MiB",
                    app.name,
                    total / 1_048_576
                ));
                last = Instant::now();
            }
        }
        ensure!(
            total > 0 && (asset.size == 0 || total == asset.size),
            "Incomplete download: received {total} of {} bytes",
            asset.size
        );
        let digest = hex::encode(hash.finalize());
        ensure!(
            digest == expected,
            "SHA-256 verification failed; the installed app has not been changed"
        );
        destination.sync_all()?;
        progress(format!("SHA-256 verified for {}", asset.name));
        Ok(digest)
    }

    pub(super) fn cache_icon(&self, app: &CatalogApp) -> Result<()> {
        if self.icon_path(app).is_some() {
            return Ok(());
        }
        let dir = local::directory(&self.state, "icons")?;
        // Original repository app icons, matching craft-repo-status-app's source.
        let mut paths = vec![
            format!(
                "assets/app-icon/hicolor/64x64/apps/ai.storyteller.{}.png",
                app.id
            ),
            format!("assets/app-icon/hicolor/64x64/apps/{}.png", app.id),
        ];
        if app.id == "artcraftx" {
            paths.push("crates/artcraftx/icons/128x128@2x.png".into());
        }
        for path in paths {
            let url = format!(
                "https://raw.githubusercontent.com/storytold/{}/HEAD/{path}",
                app.id
            );
            let response = self.client.get(url).send()?;
            if response.status() == StatusCode::NOT_FOUND {
                continue;
            }
            let bytes = limited_bytes(checked_response(response)?, 4 * 1024 * 1024)?;
            ensure!(
                bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
                "Repository icon is not a PNG"
            );
            local::atomic_write(&dir.join(format!("{}.png", app.id)), &bytes)?;
            return Ok(());
        }
        Ok(())
    }
}

fn checked_response(response: Response) -> Result<Response> {
    if response.status().is_success() {
        return Ok(response);
    }
    let status = response.status();
    let remaining = response
        .headers()
        .get("x-ratelimit-remaining")
        .and_then(|h| h.to_str().ok())
        .unwrap_or("")
        .to_owned();
    let reset = response
        .headers()
        .get("x-ratelimit-reset")
        .and_then(|h| h.to_str().ok())
        .unwrap_or("unknown")
        .to_owned();
    let retry = response
        .headers()
        .get("retry-after")
        .and_then(|h| h.to_str().ok())
        .unwrap_or("unknown")
        .to_owned();
    let body = String::from_utf8_lossy(&limited_bytes(response, 16 * 1024).unwrap_or_default())
        .into_owned();
    let message = serde_json::from_str::<serde_json::Value>(&body)
        .ok()
        .and_then(|v| v.get("message").and_then(|s| s.as_str()).map(str::to_owned))
        .unwrap_or_default();
    if status == StatusCode::TOO_MANY_REQUESTS
        || (status == StatusCode::FORBIDDEN
            && (remaining == "0" || message.to_lowercase().contains("rate limit")))
    {
        return Err(anyhow::Error::new(RateLimited).context(format!(
            "GitHub rate limit reached (reset Unix time {reset}; retry after {retry} seconds)"
        )));
    }
    bail!("GitHub returned HTTP {status}: {message}")
}

fn limited_bytes(response: Response, limit: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    response.take(limit + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= limit,
        "HTTP response exceeded safety limit"
    );
    Ok(bytes)
}

fn trusted_asset_url(app: &CatalogApp, raw: &str) -> Result<()> {
    let url = Url::parse(raw)?;
    ensure!(
        url.scheme() == "https"
            && url.host_str() == Some("github.com")
            && url.username().is_empty()
            && url.password().is_none()
            && url.port().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
            && url
                .path()
                .starts_with(&format!("/storytold/{}/releases/download/", app.id)),
        "Asset URL is outside the trusted catalog repository"
    );
    Ok(())
}

fn valid_hash(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn checksum_for(manifest: &str, name: &str) -> Result<Option<String>> {
    let mut found: Option<String> = None;
    for line in manifest.lines() {
        let Some((hash, rest)) = line.split_once(char::is_whitespace) else {
            continue;
        };
        let filename = rest
            .trim_start()
            .strip_prefix('*')
            .unwrap_or(rest.trim_start());
        let filename = filename.strip_prefix("./").unwrap_or(filename);
        if filename != name {
            continue;
        }
        ensure!(valid_hash(hash), "Malformed SHA256SUMS entry for {name}");
        let hash = hash.to_ascii_lowercase();
        ensure!(
            found.as_ref().is_none_or(|old| old == &hash),
            "Conflicting SHA256SUMS entries for {name}"
        );
        found = Some(hash);
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "Downloads the official ArtCraftX PNG into an isolated temporary home"]
    fn official_artcraftx_icon_fallback() -> Result<()> {
        let root = tempfile::TempDir::new()?;
        let backend = Backend::at(root.path().to_owned())?;
        let app = catalog::app("artcraftx")?;
        backend.cache_icon(app)?;
        let path = backend
            .icon_path(app)
            .context("ArtCraftX icon fallback did not resolve")?;
        assert!(path.starts_with(root.path()));
        let bytes = std::fs::read(&path)?;
        assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
        assert!(bytes.len() > 24);
        // The upstream @2x asset is 256 x 256; IHDR stores big-endian dimensions.
        assert_eq!(&bytes[16..24], &[0, 0, 1, 0, 0, 0, 1, 0]);
        eprintln!(
            "ArtCraftX original 256x256 PNG cached: {} bytes",
            bytes.len()
        );
        Ok(())
    }

    #[test]
    fn checksum_matches_exact_name() -> Result<()> {
        let hash = "ab".repeat(32);
        assert_eq!(
            checksum_for(&format!("{hash}  app.AppImage\n"), "app.AppImage")?,
            Some(hash.clone())
        );
        assert_eq!(
            checksum_for(&format!("{hash} *./app.AppImage\n"), "app.AppImage")?,
            Some(hash.clone())
        );
        assert_eq!(
            checksum_for(&format!("{hash}  evil-app.AppImage\n"), "app.AppImage")?,
            None
        );
        assert!(checksum_for("bad  app.AppImage", "app.AppImage").is_err());
        Ok(())
    }
    #[test]
    fn trusted_download_scope() -> Result<()> {
        let app = catalog::app("photocraft")?;
        assert!(
            trusted_asset_url(
                app,
                "https://github.com/storytold/photocraft/releases/download/v1/a.AppImage"
            )
            .is_ok()
        );
        for url in [
            "http://github.com/storytold/photocraft/releases/download/v1/a",
            "https://evil.com/storytold/photocraft/releases/download/v1/a",
            "https://github.com/storytold/vectorcraft/releases/download/v1/a",
            "https://github.com/storytold/photocraft/releases/download/../../other",
        ] {
            assert!(trusted_asset_url(app, url).is_err(), "{url}");
        }
        Ok(())
    }
}
