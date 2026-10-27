// Craft Hub – browser catalog data handling.
//
// @author    Mihai Calin Simion <simion.mihai.calin@gmail.com> | https://smcstylus.com
// @copyright Copyright (c) 2026 Mihai Calin Simion
// @license   MIT, see the LICENSE file
// @link      https://github.com/smcstylus/craft-hub

//! Pure browser catalog parsing and origin checks, also tested on native Rust.
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
use crate::{Asset, Release, SystemInfo, catalog};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const MAX_RESPONSE: usize = 32 * 1024 * 1024;
pub const MAX_CACHE: usize = 4 * 1024 * 1024;

#[derive(Clone, Default, Deserialize, Serialize)]
pub struct Cache {
    pub checked_at: u64,
    pub apps: BTreeMap<String, Vec<Release>>,
    #[serde(default)]
    pub errors: BTreeMap<String, String>,
    #[serde(default)]
    pub pages: BTreeMap<String, CachedPage>,
}

#[derive(Clone, Default, Deserialize, Serialize)]
pub struct CachedPage {
    pub etag: Option<String>,
    pub next: bool,
    pub releases: Vec<Release>,
}

pub fn merge_releases(cached: &mut Vec<Release>, fresh: Vec<Release>) {
    for release in fresh {
        cached.retain(|r| r.tag != release.tag);
        cached.push(release);
    }
    sort_releases(cached);
}

pub fn release_url(id: &str, history: bool, prereleases: bool, page: usize) -> String {
    let route = if history {
        format!("releases?per_page=100&page={page}")
    } else if prereleases {
        "releases?per_page=30&page=1".into()
    } else {
        "releases/latest".into()
    };
    format!("https://api.github.com/repos/storytold/{id}/{route}")
}

pub fn parse_latest(app: &str, json: &str, prereleases: bool) -> Result<Vec<Release>> {
    let mut releases = if prereleases {
        parse_page(app, json)?
    } else {
        parse_page(app, &format!("[{json}]"))?
    };
    releases.retain(|r| prereleases || !catalog::is_prerelease(r));
    sort_releases(&mut releases);
    Ok(releases)
}

#[derive(Deserialize)]
struct ApiRelease {
    tag_name: String,
    name: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    published_at: Option<String>,
    body: Option<String>,
    html_url: String,
    assets: Vec<ApiAsset>,
}

#[derive(Deserialize)]
struct ApiAsset {
    name: String,
    browser_download_url: String,
    size: u64,
    digest: Option<String>,
}

/// Local storage and remote strings are data, never executable URLs.
pub fn trusted_link(app: &str, raw: &str, asset: bool) -> bool {
    if catalog::app(app).is_err() {
        return false;
    }
    let Ok(url) = url::Url::parse(raw) else {
        return false;
    };
    let route = if asset { "download" } else { "tag" };
    url.scheme() == "https"
        && url.host_str() == Some("github.com")
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
        && url
            .path()
            .starts_with(&format!("/storytold/{app}/releases/{route}/"))
}

pub fn parse_page(app: &str, json: &str) -> Result<Vec<Release>> {
    catalog::app(app)?;
    ensure!(
        json.len() <= MAX_RESPONSE,
        "GitHub response exceeds safety limit"
    );
    let releases: Vec<ApiRelease> = serde_json::from_str(json)?;
    ensure!(releases.len() <= 100, "Unexpected GitHub page size");
    let system = SystemInfo {
        os: "unknown".into(),
        arch: "unknown".into(),
        distro: String::new(),
        recommended_format: String::new(),
    };
    releases
        .into_iter()
        .filter(|r| !r.draft)
        .map(|r| {
            ensure!(
                trusted_link(app, &r.html_url, false),
                "Release URL is outside the catalog repository"
            );
            ensure!(
                r.tag_name.len() <= 200 && !r.tag_name.chars().any(char::is_control),
                "Invalid release tag"
            );
            let mut assets = Vec::new();
            for item in r.assets {
                ensure!(
                    trusted_link(app, &item.browser_download_url, true),
                    "Asset URL is outside the catalog repository"
                );
                let mut asset = Asset {
                    name: item.name,
                    url: item.browser_download_url,
                    size: item.size,
                    digest: item.digest,
                    os: String::new(),
                    arch: String::new(),
                    format: String::new(),
                    compatible: false,
                };
                catalog::classify(&mut asset, &system);
                // Browser listings describe published targets, never local installation compatibility.
                asset.compatible = false;
                assets.push(asset);
            }
            Ok(Release {
                tag: r.tag_name.clone(),
                name: r.name.unwrap_or(r.tag_name),
                prerelease: r.prerelease,
                published_at: r.published_at.unwrap_or_default(),
                notes: r.body.unwrap_or_default(),
                url: r.html_url,
                assets,
            })
        })
        .collect()
}

pub fn sort_releases(releases: &mut Vec<Release>) {
    releases.sort_by(|a, b| catalog::release_cmp(b, a));
    let mut seen = std::collections::HashSet::new();
    releases.retain(|r| seen.insert(r.tag.clone()));
}

pub fn read_cache(json: &str) -> Result<Cache> {
    ensure!(
        json.len() <= MAX_CACHE,
        "Browser cache exceeds safety limit"
    );
    let mut cache: Cache = serde_json::from_str(json)?;
    for id in cache.errors.keys() {
        catalog::app(id)?;
    }
    for (id, releases) in &mut cache.apps {
        catalog::app(id)?;
        for r in releases.iter() {
            ensure!(trusted_link(id, &r.url, false), "Untrusted cached release");
            ensure!(
                r.assets.iter().all(|a| trusted_link(id, &a.url, true)),
                "Untrusted cached asset"
            );
        }
        sort_releases(releases);
    }
    for (raw, page) in &cache.pages {
        let url = url::Url::parse(raw)?;
        let prefix = "https://api.github.com/repos/storytold/";
        let id = raw
            .strip_prefix(prefix)
            .and_then(|s| s.split('/').next())
            .unwrap_or_default();
        catalog::app(id)?;
        ensure!(
            url.path() == format!("/repos/storytold/{id}/releases")
                || url.path() == format!("/repos/storytold/{id}/releases/latest"),
            "Untrusted cached endpoint"
        );
        for release in &page.releases {
            ensure!(
                trusted_link(id, &release.url, false)
                    && release
                        .assets
                        .iter()
                        .all(|a| trusted_link(id, &a.url, true)),
                "Untrusted cached page"
            );
        }
    }
    Ok(cache)
}

pub fn matches_package(asset: &Asset, os: &str, arch: &str) -> bool {
    (os == "all" || asset.os == os)
        && (arch == "all" || asset.arch == arch || asset.arch == "universal")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn latest_requests_are_distinct_from_opt_in_previews_and_history() -> Result<()> {
        assert!(release_url("lightcraft", false, false, 9).ends_with("/releases/latest"));
        assert!(release_url("lightcraft", false, true, 9).ends_with("per_page=30&page=1"));
        assert!(release_url("lightcraft", true, false, 2).ends_with("per_page=100&page=2"));
        let mut value = page()[0].clone();
        value["prerelease"] = true.into();
        assert!(parse_latest("lightcraft", &value.to_string(), false)?.is_empty());
        assert_eq!(
            parse_latest("lightcraft", &format!("[{value}]"), true)?.len(),
            1
        );
        assert!(
            read_cache(r#"{"checked_at":0,"apps":{}}"#)?
                .pages
                .is_empty()
        );
        Ok(())
    }
    fn page() -> serde_json::Value {
        serde_json::json!([{"tag_name":"v0.4.0","name":"LightCraft 0.4.0","prerelease":false,"published_at":"2026-10-08T12:00:00Z","body":"Notes","html_url":"https://github.com/storytold/lightcraft/releases/tag/v0.4.0","assets":[{"name":"lightcraft-0.4.0-linux-x86_64.AppImage","browser_download_url":"https://github.com/storytold/lightcraft/releases/download/v0.4.0/lightcraft-0.4.0-linux-x86_64.AppImage","size":100,"digest":null}]}])
    }
    #[test]
    fn published_assets_use_shared_platform_rules_without_claiming_local_access() -> Result<()> {
        let releases = parse_page("lightcraft", &page().to_string())?;
        let asset = &releases[0].assets[0];
        assert_eq!(asset.format, "appimage");
        assert!(matches_package(asset, "linux", "x86_64"));
        assert!(!matches_package(asset, "windows", "x86_64"));
        assert!(!asset.compatible);
        Ok(())
    }
    #[test]
    fn rejects_foreign_repositories_and_script_links_from_network_and_storage() {
        for bad in [
            "javascript:alert(1)",
            "https://evil.test/file",
            "https://github.com/storytold/pdfcraft/releases/tag/v1",
            "https://github.com/storytold/lightcraft/releases/tag/../../../../other",
            "https://user@github.com/storytold/lightcraft/releases/tag/v1",
        ] {
            assert!(!trusted_link("lightcraft", bad, false));
            let mut json = page();
            json[0]["html_url"] = bad.into();
            assert!(parse_page("lightcraft", &json.to_string()).is_err());
        }
        assert!(read_cache(r#"{"checked_at":0,"apps":{"evil":[]}}"#).is_err());
    }
    #[test]
    fn drafts_are_excluded_and_cache_roundtrips() -> Result<()> {
        let mut json = page();
        json[0]["draft"] = true.into();
        assert!(parse_page("lightcraft", &json.to_string())?.is_empty());
        let cache = Cache {
            checked_at: 123,
            errors: BTreeMap::new(),
            apps: BTreeMap::from([(
                "lightcraft".into(),
                parse_page("lightcraft", &page().to_string())?,
            )]),
            pages: BTreeMap::new(),
        };
        assert_eq!(
            read_cache(&serde_json::to_string(&cache)?)?.apps["lightcraft"][0].tag,
            "v0.4.0"
        );
        assert!(parse_page("not-in-catalog", "[]").is_err());
        Ok(())
    }
}
