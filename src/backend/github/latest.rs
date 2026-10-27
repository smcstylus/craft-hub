// Craft Hub – lightweight latest-release checks and public-release fallback.
//
// @author    Mihai Calin Simion <simion.mihai.calin@gmail.com> | https://smcstylus.com
// @copyright Copyright (c) 2026 Mihai Calin Simion
// @license   MIT, see the LICENSE file
// @link      https://github.com/smcstylus/craft-hub

//! Lightweight latest checks, separate ETags, and a public-release fallback.
//! Independently implemented; no token is sent to public pages or asset hosts.
use super::*;

impl Backend {
    pub(in crate::backend) fn fetch_latest(
        &self,
        app: &CatalogApp,
        cached: &CachedApp,
        prerelease: bool,
        progress: &impl Fn(String),
    ) -> Result<CachedApp> {
        let old = if prerelease {
            &cached.preview
        } else {
            &cached.stable
        };
        let endpoint = if prerelease {
            "releases?per_page=30&page=1"
        } else {
            "releases/latest"
        };
        let url = Url::parse(&format!(
            "https://api.github.com/repos/storytold/{}/{endpoint}",
            app.id
        ))?;
        let mut updated = cached.clone();
        let page = match self.api_get(url, old.as_ref().and_then(|p| p.etag.as_deref())) {
            Ok(response) if response.status() == StatusCode::NOT_MODIFIED => old
                .clone()
                .context("GitHub returned 304 without a matching latest cache")?,
            Ok(response) if response.status() == StatusCode::NOT_FOUND => Page::default(),
            Ok(response) => {
                let etag = response
                    .headers()
                    .get("etag")
                    .and_then(|h| h.to_str().ok())
                    .map(str::to_owned);
                let bytes = limited_bytes(response, 8 * 1024 * 1024)?;
                let data: Vec<GithubRelease> = if prerelease {
                    serde_json::from_slice(&bytes)?
                } else {
                    vec![serde_json::from_slice(&bytes)?]
                };
                ensure!(data.len() <= 30, "Unexpected latest-release response size");
                let releases: Vec<_> = data
                    .into_iter()
                    .filter(|r| !r.draft)
                    .map(GithubRelease::into_release)
                    .filter(|r| prerelease || !catalog::is_prerelease(r))
                    .collect();
                Page {
                    etag,
                    next: false,
                    releases,
                }
            }
            Err(error) if !prerelease && error.is::<RateLimited>() => {
                progress(format!(
                    "{}: GitHub API quota exhausted; checking public stable release and SHA256SUMS.txt…",
                    app.name
                ));
                let releases = self.public_latest(app, cached)?.into_iter().collect();
                // Never reuse an API ETag for metadata reconstructed from a manifest.
                Page {
                    etag: None,
                    next: false,
                    releases,
                }
            }
            Err(error) => return Err(error),
        };
        merge_releases(&mut updated.releases, &page.releases);
        if prerelease {
            updated.preview = Some(page);
        } else {
            updated.stable = Some(page);
        }
        updated.error = None;
        Ok(updated)
    }

    fn public_latest(&self, app: &CatalogApp, cached: &CachedApp) -> Result<Option<Release>> {
        let url = format!("https://github.com/storytold/{}/releases/latest", app.id);
        let response = self
            .client
            .head(self.request_url(&url))
            .header("Cache-Control", "no-cache")
            .send()?;
        // A known release-list redirect (rather than an arbitrary 404/HTTP failure)
        // is the only public-page evidence accepted for no stable release.
        let final_url = self.response_url(&response);
        if final_url == format!("https://github.com/storytold/{}/releases", app.id) {
            checked_response(response)?;
            return Ok(None);
        }
        checked_response(response)?;
        let tag = tag_from_page(app, &final_url)?;
        // Refresh the manifest even for the same tag: assets can be replaced.
        let mut release = self.release_from_manifest(app, &tag)?;
        ensure!(
            !catalog::is_prerelease(&release),
            "Stable release redirect selected a prerelease"
        );
        if let Some(old) = cached
            .releases
            .iter()
            .find(|r| r.tag == tag && !catalog::is_prerelease(r))
        {
            release.name = old.name.clone();
            release.published_at = old.published_at.clone();
            release.notes = old.notes.clone();
        }
        Ok(Some(release))
    }

    pub(super) fn release_from_manifest(&self, app: &CatalogApp, tag: &str) -> Result<Release> {
        safe_tag(tag)?;
        let url = format!(
            "https://github.com/storytold/{}/releases/download/{tag}/SHA256SUMS.txt",
            app.id
        );
        let response = checked_response(
            self.client
                .get(self.request_url(&url))
                .header("Cache-Control", "no-cache")
                .send()?,
        )?;
        let bytes = limited_bytes(response, 2 * 1024 * 1024)?;
        manifest_release(app, tag, std::str::from_utf8(&bytes)?)
    }
}

fn safe_tag(tag: &str) -> Result<()> {
    ensure!(
        !tag.is_empty()
            && tag.len() <= 200
            && tag != "."
            && tag != ".."
            && tag
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-+".contains(&b)),
        "Unsafe release tag"
    );
    Ok(())
}

fn tag_from_page(app: &CatalogApp, raw: &str) -> Result<String> {
    let prefix = format!("https://github.com/storytold/{}/releases/tag/", app.id);
    let tag = raw
        .strip_prefix(&prefix)
        .context("Unexpected public release redirect")?;
    safe_tag(tag)?;
    Ok(tag.into())
}

fn manifest_release(app: &CatalogApp, tag: &str, text: &str) -> Result<Release> {
    safe_tag(tag)?;
    let system = catalog::system_info();
    let mut assets: std::collections::BTreeMap<String, Asset> = Default::default();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let (hash, name) = line
            .trim()
            .split_once(char::is_whitespace)
            .context("Malformed SHA256SUMS entry")?;
        let name = name
            .trim_start()
            .strip_prefix('*')
            .unwrap_or(name.trim_start());
        ensure!(valid_hash(hash), "Invalid SHA256SUMS digest");
        local::safe_filename(name)?;
        ensure!(
            name.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-+".contains(&b)),
            "Unsafe checksum filename"
        );
        let digest = format!("sha256:{}", hash.to_ascii_lowercase());
        if let Some(old) = assets.get(name) {
            ensure!(
                old.digest.as_deref() == Some(&digest),
                "Conflicting checksum entries"
            );
            continue;
        }
        let mut asset = Asset {
            name: name.into(),
            url: format!(
                "https://github.com/storytold/{}/releases/download/{tag}/{name}",
                app.id
            ),
            size: 0,
            digest: Some(digest),
            os: String::new(),
            arch: String::new(),
            format: String::new(),
            compatible: false,
        };
        catalog::classify(&mut asset, &system);
        assets.insert(name.into(), asset);
    }
    ensure!(
        !assets.is_empty(),
        "Release has no usable published SHA-256 checksums"
    );
    Ok(Release {
        tag: tag.into(),
        name: tag.into(),
        prerelease: catalog::version(tag).is_some_and(|v| !v.pre.is_empty()),
        published_at: String::new(),
        notes: String::new(),
        url: format!("https://github.com/storytold/{}/releases/tag/{tag}", app.id),
        assets: assets.into_values().collect(),
    })
}

fn merge_releases(cached: &mut Vec<Release>, fresh: &[Release]) {
    for release in fresh {
        cached.retain(|old| old.tag != release.tag);
        cached.push(release.clone());
    }
    cached.sort_by(|a, b| catalog::release_cmp(b, a));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_requires_safe_names_and_consistent_checksums() -> Result<()> {
        let app = catalog::app("wordcraft")?;
        let hash = "a".repeat(64);
        let manifest = format!("{hash}  wordcraft-linux-x86_64.AppImage\n{hash} *wordcraft.deb\n");
        let release = manifest_release(app, "v1.0.0", &manifest)?;
        assert_eq!(release.assets.len(), 2);
        assert!(release.published_at.is_empty());
        assert!(
            release
                .assets
                .iter()
                .all(|a| a.size == 0 && a.digest.is_some())
        );
        for invalid in [
            String::new(),
            "not a manifest".into(),
            format!("{hash} ../escape"),
            format!("{hash} file?query"),
            format!("{hash} file\n{} file", "b".repeat(64)),
        ] {
            assert!(manifest_release(app, "v1.0.0", &invalid).is_err());
        }
        for url in [
            "https://evil.test/storytold/wordcraft/releases/tag/v1",
            "https://github.com/storytold/pdfcraft/releases/tag/v1",
            "https://github.com/storytold/wordcraft/releases/tag/../bad",
            "https://github.com/storytold/wordcraft/releases/tag/v1?x=1",
        ] {
            assert!(tag_from_page(app, url).is_err());
        }
        Ok(())
    }
}
