// Craft Hub – the fixed Craft application catalog.
//
// @author    Mihai Calin Simion <simion.mihai.calin@gmail.com> | https://smcstylus.com
// @copyright Copyright (c) 2026 Mihai Calin Simion
// @license   MIT, see the LICENSE file
// @link      https://github.com/smcstylus/craft-hub

use super::{AppState, Asset, Release, SystemInfo};
use anyhow::{Result, bail};
use semver::Version;
use std::{cmp::Ordering, fs};

pub(super) struct CatalogApp {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub category: &'static str,
    pub maturity: &'static str,
    pub mcp: bool,
}

macro_rules! app {
    ($id:literal,$name:literal,$description:literal,$category:literal,$maturity:literal,$mcp:literal) => {
        CatalogApp {
            id: $id,
            name: $name,
            description: $description,
            category: $category,
            maturity: $maturity,
            mcp: $mcp,
        }
    };
}

pub(super) const CATALOG: &[CatalogApp] = &[
    app!(
        "photocraft",
        "PhotoCraft",
        "Photo editing, layered images and PSD documents",
        // Comma-separated: the first is the card's label, every one is a filter.
        "Design,Photography",
        "In development · check release notes",
        true
    ),
    app!(
        "vectorcraft",
        "VectorCraft",
        "Vector illustration and SVG design",
        "Design",
        "In development · check release notes",
        true
    ),
    app!(
        "pdfcraft",
        "PdfCraft",
        "PDF editing and document tools",
        "Documents",
        "In development · check release notes",
        true
    ),
    app!(
        "effectcraft",
        "EffectCraft",
        "Motion graphics and visual effects",
        "Video",
        "In development · check release notes",
        true
    ),
    app!(
        "cadcraft",
        "CADCraft",
        "Computer-aided design and technical drawing",
        "Design",
        "In development · check release notes",
        true
    ),
    app!(
        "artcraft",
        "ArtCraft",
        "IDE for interactive AI image and video creation",
        "AI creation",
        "In development · check release notes",
        false
    ),
    app!(
        "lightcraft",
        "LightCraft",
        "RAW photography and digital development",
        "Photography",
        "In development · check release notes",
        true
    ),
    app!(
        "filmcraft",
        "FilmCraft",
        "Video editing and filmmaking",
        "Video",
        "In development · check release notes",
        true
    ),
    app!(
        "deckcraft",
        "DeckCraft",
        "Slides and presentations",
        "Documents",
        "In development · check release notes",
        true
    ),
    app!(
        "soundcraft",
        "SoundCraft",
        "Audio editing and music production",
        "Audio",
        "In development · check release notes",
        true
    ),
    app!(
        "wordcraft",
        "WordCraft",
        "Word processing and formatted documents",
        "Documents",
        "In development · check release notes",
        true
    ),
    app!(
        "gridcraft",
        "GridCraft",
        "Spreadsheets and data processing",
        "Documents",
        "In development · check release notes",
        true
    ),
    app!(
        "designcraft",
        "DesignCraft",
        "Page layout, publishing and visual design",
        "Design",
        "In development · check release notes",
        true
    ),
    app!(
        "artcraftx",
        "ArtCraftX",
        "Minimal AI creation app for images, video, audio and 3D",
        "AI creation",
        "Early experimental release · builds forthcoming",
        false
    ),
    app!(
        "figcraft",
        "FigCraft",
        "Interface design, components and prototyping",
        "Design",
        "Alpha · check release notes",
        true
    ),
    app!(
        "materialcraft",
        "MaterialCraft",
        "Procedural PBR materials with a node graph",
        "Design",
        "In development · check release notes",
        true
    ),
    app!(
        "texturecraft",
        "TextureCraft",
        "3D texture painting, baking and PBR export",
        "Design",
        "In development · check release notes",
        true
    ),
];

pub(super) fn app(id: &str) -> Result<&'static CatalogApp> {
    match CATALOG.iter().find(|a| a.id == id) {
        Some(app) => Ok(app),
        None => bail!("Unknown Craft app: {id}"),
    }
}

pub(super) fn version(raw: &str) -> Option<Version> {
    let raw = raw.trim();
    let raw = CATALOG
        .iter()
        .find_map(|app| {
            raw.strip_prefix(app.id)
                .and_then(|tail| tail.strip_prefix('-'))
        })
        .unwrap_or(raw);
    let raw = raw.strip_prefix('v').unwrap_or(raw);
    let core = raw.split(['-', '+']).next()?;
    let dots = core.matches('.').count();
    let normalized = match dots {
        0 => format!("{}.0.0{}", core, &raw[core.len()..]),
        1 => format!("{}.0{}", core, &raw[core.len()..]),
        _ => raw.to_owned(),
    };
    Version::parse(&normalized).ok()
}

/// SemVer precedence, including prereleases; unknown versions never imply updates.
/// Build metadata does not affect precedence.
pub fn newer(latest: &str, current: &str) -> bool {
    match (version(latest), version(current)) {
        (Some(a), Some(b)) => a.cmp_precedence(&b).is_gt(),
        _ => false,
    }
}

pub(super) fn release_cmp(a: &Release, b: &Release) -> Ordering {
    match (version(&a.tag), version(&b.tag)) {
        (Some(av), Some(bv)) => av
            .cmp_precedence(&bv)
            .then_with(|| a.published_at.cmp(&b.published_at)),
        (Some(_), None) => Ordering::Greater,
        (None, Some(_)) => Ordering::Less,
        (None, None) => a.published_at.cmp(&b.published_at),
    }
}

pub fn latest_compatible<'a>(
    app: &'a AppState,
    format: &str,
    include_prerelease: bool,
) -> Option<(&'a Release, &'a Asset)> {
    app.releases
        .iter()
        .filter(|r| include_prerelease || !is_prerelease(r))
        .filter_map(|r| {
            r.assets
                .iter()
                .find(|a| {
                    a.compatible && (format.is_empty() || a.format.eq_ignore_ascii_case(format))
                })
                .map(|a| (r, a))
        })
        .max_by(|(a, _), (b, _)| release_cmp(a, b))
}

/// Latest published version regardless of host/package compatibility. Use this
/// for disclosure, not as an assertion that an installable update exists.
pub fn latest_release(app: &AppState) -> Option<&Release> {
    app.releases.iter().max_by(|a, b| release_cmp(a, b))
}

pub fn is_prerelease(release: &Release) -> bool {
    release.prerelease || version(&release.tag).is_some_and(|v| !v.pre.is_empty())
}

pub(super) fn system_info() -> SystemInfo {
    let os = if cfg!(target_os = "macos") {
        "macos"
    } else {
        std::env::consts::OS
    };
    let release = fs::read_to_string("/etc/os-release").unwrap_or_default();
    let value = |key: &str| {
        release.lines().find_map(|line| {
            line.strip_prefix(&format!("{key}="))
                .map(|s| s.trim_matches('"').to_owned())
        })
    };
    let distro = value("PRETTY_NAME").unwrap_or_else(|| os.into());
    let recommended_format = match os {
        // Portable AppImages are reversible and do not require administrator access.
        "linux" => "appimage",
        "windows" => "msi",
        "macos" => "dmg",
        _ => "unknown",
    };
    SystemInfo {
        os: os.into(),
        distro,
        arch: std::env::consts::ARCH.into(),
        recommended_format: recommended_format.into(),
    }
}

pub(super) fn classify(asset: &mut Asset, system: &SystemInfo) {
    let n = asset.name.to_ascii_lowercase();
    let format = if n.ends_with(".appimage") {
        "appimage"
    } else if n.ends_with(".deb") {
        "deb"
    } else if n.ends_with(".rpm") {
        "rpm"
    } else if n.ends_with(".flatpak") || n.ends_with(".flatpakref") {
        "flatpak"
    } else if n.ends_with(".dmg") {
        "dmg"
    } else if n.ends_with(".pkg") {
        "pkg"
    } else if n.ends_with(".msi") {
        "msi"
    } else if n.ends_with(".exe") {
        "exe"
    } else if n.ends_with(".zip") {
        "zip"
    } else if n.ends_with(".tar.gz") || n.ends_with(".tar.xz") || n.ends_with(".tgz") {
        "archive"
    } else {
        "other"
    };
    let os = if n.contains("freebsd") {
        "freebsd"
    } else if n.contains("windows")
        || n.contains("win32")
        || n.contains("win64")
        || matches!(format, "msi" | "exe")
    {
        "windows"
    } else if n.contains("macos") || n.contains("darwin") || matches!(format, "dmg" | "pkg") {
        "macos"
    } else if n.contains("linux") || matches!(format, "appimage" | "deb" | "rpm" | "flatpak") {
        "linux"
    } else if n.contains("-web") || n.contains("wasm") {
        "web"
    } else {
        "unknown"
    };
    let tokens: Vec<_> = n.split(|c: char| !c.is_ascii_alphanumeric()).collect();
    let has = |s| tokens.contains(&s);
    let arch = if has("aarch64") || has("arm64") {
        "aarch64"
    } else if n.contains("x86_64") || has("amd64") || has("x64") {
        "x86_64"
    } else if has("i686") || has("i386") || has("x86") {
        "x86"
    } else if has("armv7") || has("armhf") {
        "arm"
    } else if has("universal") || has("universal2") || has("all") || has("noarch") {
        "universal"
    } else {
        "unknown"
    };
    asset.os = os.into();
    asset.arch = arch.into();
    asset.format = format.into();
    asset.compatible =
        os == system.os && (arch == system.arch || arch == "universal") && format != "other";
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn semver_precedence() {
        assert!(newer("v1.10.0", "1.9.9"));
        assert!(newer("1.0.0", "1.0.0-rc.10"));
        assert!(newer("1.0.0-rc.10", "1.0.0-rc.2"));
        assert!(!newer("1.0.0-alpha", "1.0.0"));
        assert!(!newer("1.0.0+build.2", "1.0.0+build.1"));
        assert!(newer("v0.5", "0.4"));
        assert!(newer("artcraft-v0.41.0", "artcraft-v0.40.0"));
        assert!(!newer("artcraft-v0.41.0", "v0.41.0"));
        assert!(!newer("nightly", "unknown"));
    }
    #[test]
    fn platforms_and_sidecars() {
        let sys = SystemInfo {
            os: "linux".into(),
            arch: "x86_64".into(),
            distro: "Test".into(),
            recommended_format: "appimage".into(),
        };
        for (name, os, arch, compatible) in [
            (
                "photocraft-1.0-linux-x86_64.AppImage",
                "linux",
                "x86_64",
                true,
            ),
            (
                "photocraft-1.0-linux-aarch64.deb",
                "linux",
                "aarch64",
                false,
            ),
            ("photocraft-1.0-windows-x64.msi", "windows", "x86_64", false),
            (
                "photocraft-1.0-macos-universal.dmg",
                "macos",
                "universal",
                false,
            ),
            (
                "photocraft-x86_64.AppImage.zsync",
                "unknown",
                "x86_64",
                false,
            ),
            ("photocraft.AppImage", "linux", "unknown", false),
            (
                "photocraft-1.0-freebsd-x86_64.tar.gz",
                "freebsd",
                "x86_64",
                false,
            ),
        ] {
            let mut a = Asset {
                name: name.into(),
                url: String::new(),
                size: 0,
                digest: None,
                os: String::new(),
                arch: String::new(),
                format: String::new(),
                compatible: false,
            };
            classify(&mut a, &sys);
            assert_eq!(
                (&*a.os, &*a.arch, a.compatible),
                (os, arch, compatible),
                "{name}"
            );
        }
    }
    #[test]
    fn figcraft_is_an_alpha_design_app_with_mcp() {
        let figcraft = app("figcraft").unwrap();
        assert_eq!(figcraft.name, "FigCraft");
        assert_eq!(figcraft.category, "Design");
        assert_eq!(figcraft.maturity, "Alpha · check release notes");
        assert!(figcraft.mcp);
        assert!(newer("v0.6.0", "figcraft-0.5.1"));
    }

    #[test]
    fn exact_catalog_only() {
        assert_eq!(CATALOG.len(), 17);
        assert!(app("photocraft").is_ok());
        assert!(app("materialcraft").is_ok());
        assert!(app("texturecraft").is_ok());
        for bad in ["../photocraft", "PhotoCraft", "photocraft;id", ""] {
            assert!(app(bad).is_err());
        }
    }
}
