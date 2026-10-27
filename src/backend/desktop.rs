// Craft Hub – validated desktop-entry metadata of installed applications.
//
// @author    Mihai Calin Simion <simion.mihai.calin@gmail.com> | https://smcstylus.com
// @copyright Copyright (c) 2026 Mihai Calin Simion
// @license   MIT, see the LICENSE file
// @link      https://github.com/smcstylus/craft-hub

//! Validated desktop metadata. Desktop ID (Wayland) and StartupWMClass (X11)
//! are independent: neither is synthesized from the catalog repository name.
use super::catalog::CatalogApp;
use anyhow::{Context, Result, bail, ensure};
use std::{
    collections::BTreeMap,
    fs,
    path::{Component, Path, PathBuf},
};

pub(super) struct Integration {
    pub desktop_id: String,
    pub wm_class: String,
    pub name: String,
    pub icon_name: String,
    pub categories: String,
    pub mime_types: String,
    pub file_argument: String,
}

pub(super) struct Icon {
    pub bytes: Vec<u8>,
    pub extension: &'static str,
}

pub(super) fn valid_identity(app: &CatalogApp, value: &str) -> bool {
    value == app.id || value == app.name || value == format!("ai.storyteller.{}", app.id)
}

pub(super) fn fields(text: &str) -> Result<BTreeMap<String, String>> {
    ensure!(
        text.len() < 1024 * 1024 && !text.contains('\0'),
        "Invalid desktop metadata"
    );
    let mut active = false;
    let mut seen = false;
    let mut values = BTreeMap::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.starts_with('[') {
            active = line == "[Desktop Entry]";
            if active {
                ensure!(!seen, "Duplicate Desktop Entry section");
                seen = true;
            }
        } else if active && !line.starts_with('#') && !line.is_empty() {
            let (key, value) = line
                .split_once('=')
                .context("Malformed Desktop Entry field")?;
            ensure!(
                values.insert(key.trim().into(), value.into()).is_none(),
                "Duplicate Desktop Entry field: {key}"
            );
        }
    }
    ensure!(seen, "Missing Desktop Entry section");
    Ok(values)
}

/// Parses Desktop Entry string escapes, double-quote Exec escaping and literal
/// percent signs. It is not a shell parser and never evaluates anything.
pub(super) fn exec_words(raw: &str) -> Result<Vec<String>> {
    let mut decoded = String::new();
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            decoded.push(c);
            continue;
        }
        decoded.push(match chars.next().context("Incomplete desktop escape")? {
            's' => ' ',
            'n' => '\n',
            't' => '\t',
            'r' => '\r',
            '\\' => '\\',
            _ => bail!("Invalid Desktop Entry escape"),
        });
    }
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quoted = false;
    let mut chars = decoded.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => quoted = !quoted,
            '\\' => word.push(chars.next().context("Incomplete Exec escape")?),
            c if c.is_whitespace() && !quoted => {
                if !word.is_empty() {
                    words.push(std::mem::take(&mut word));
                }
            }
            c => word.push(c),
        }
    }
    ensure!(!quoted, "Unclosed Exec quote");
    if !word.is_empty() {
        words.push(word);
    }
    for word in &mut words {
        *word = word.replace("%%", "%");
    }
    Ok(words)
}

impl Integration {
    /// Exact releases audited under isolated Xvfb: the packaged X11 hint is
    /// stale; use the observed class while retaining the packaged desktop ID.
    /// Other versions keep their validated original metadata.
    pub fn use_verified_runtime_identity(&mut self, app: &CatalogApp, tag: &str) {
        let version = super::catalog::version(tag).map(|v| v.to_string());
        if matches!(
            (app.id, version.as_deref()),
            ("photocraft", Some("0.5.0")) | ("pdfcraft", Some("0.4.0"))
        ) {
            self.desktop_id = format!("ai.storyteller.{}", app.id);
            self.wm_class = self.desktop_id.clone();
        }
        // FigCraft 0.6.0 ignores RESOURCE_NAME and reports the case-sensitive
        // class "FigCraft", not the packaged lowercase "figcraft" hint.
        if app.id == "figcraft" && version.as_deref() == Some("0.6.0") {
            self.wm_class = app.name.into();
        }
    }

    pub fn parse(app: &CatalogApp, filename: &str, text: &str) -> Result<Self> {
        let desktop_id = filename
            .strip_suffix(".desktop")
            .context("Not a desktop file")?;
        ensure!(
            valid_identity(app, desktop_id),
            "Desktop ID is outside this app's allowlist"
        );
        let values = fields(text)?;
        let get = |key: &str| {
            values
                .get(key)
                .map(String::as_str)
                .with_context(|| format!("Desktop entry lacks {key}"))
        };
        ensure!(
            get("Type")? == "Application",
            "Desktop entry is not an application"
        );
        ensure!(
            get("Name")?.eq_ignore_ascii_case(app.name),
            "Desktop name does not match {}",
            app.name
        );
        for key in ["Hidden", "NoDisplay", "Terminal", "DBusActivatable"] {
            ensure!(
                values.get(key).is_none_or(|v| v == "false"),
                "Desktop entry is not a visible native app ({key})"
            );
        }
        ensure!(
            !values.contains_key("OnlyShowIn") && !values.contains_key("NotShowIn"),
            "Desktop entry hides the app on some desktops"
        );
        let wm_class = get("StartupWMClass")?;
        ensure!(
            valid_identity(app, wm_class),
            "StartupWMClass is outside this app's allowlist"
        );
        let icon_name = get("Icon")?;
        let icon_stem = icon_name
            .strip_suffix(".png")
            .or_else(|| icon_name.strip_suffix(".svg"))
            .unwrap_or(icon_name);
        ensure!(
            valid_identity(app, icon_stem),
            "Icon identity is outside this app's allowlist"
        );
        let exec = exec_words(get("Exec")?)?;
        let program = exec.first().context("Empty desktop Exec")?;
        ensure!(
            program == app.id || program == app.name || program == &format!("/usr/bin/{}", app.id),
            "Desktop executable does not match the catalog app"
        );
        ensure!(
            exec.len() <= 2
                && exec
                    .get(1)
                    .is_none_or(|v| matches!(v.as_str(), "%f" | "%F" | "%u" | "%U")),
            "Unsupported desktop Exec arguments"
        );
        let categories = get("Categories")?;
        ensure!(
            categories.ends_with(';')
                && categories
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b";-".contains(&b)),
            "Invalid desktop categories"
        );
        let mime_types = values.get("MimeType").cloned().unwrap_or_default();
        ensure!(
            mime_types
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"/;.+-_".contains(&b)),
            "Invalid desktop MIME types"
        );
        Ok(Self {
            desktop_id: desktop_id.into(),
            wm_class: wm_class.into(),
            name: get("Name")?.into(),
            icon_name: icon_stem.into(),
            categories: categories.into(),
            mime_types,
            file_argument: exec.get(1).cloned().unwrap_or_default(),
        })
    }
}

pub(super) fn read_integration(
    root: &Path,
    directory: &Path,
    app: &CatalogApp,
) -> Result<Integration> {
    confined(root, directory)?;
    let mut matches = Vec::new();
    for entry in fs::read_dir(directory)? {
        let path = entry?.path();
        if path.extension().is_none_or(|e| e != "desktop") {
            continue;
        }
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .context("Invalid desktop filename")?;
        let stem = name.strip_suffix(".desktop").unwrap_or("");
        if !valid_identity(app, stem) {
            continue;
        }
        let text = read_text(root, &path)?;
        matches.push(Integration::parse(app, name, &text)?);
    }
    ensure!(
        matches.len() == 1,
        "Package must contain exactly one validated desktop entry for {} (found {})",
        app.name,
        matches.len()
    );
    matches.pop().context("Package lacks desktop integration")
}

pub(super) fn confined(root: &Path, path: &Path) -> Result<PathBuf> {
    ensure!(
        path.components()
            .all(|c| !matches!(c, Component::ParentDir)),
        "Unsafe package path"
    );
    let path = path.canonicalize()?;
    ensure!(
        path.starts_with(root.canonicalize()?),
        "Package file points outside its extraction directory"
    );
    Ok(path)
}

fn read_text(root: &Path, path: &Path) -> Result<String> {
    let path = confined(root, path)?;
    ensure!(
        fs::metadata(&path)?.is_file() && fs::metadata(&path)?.len() < 1024 * 1024,
        "Invalid desktop file"
    );
    Ok(fs::read_to_string(path)?)
}

pub(super) fn read_icon(root: &Path, name: &str) -> Result<Icon> {
    let mut directories = vec![root.to_owned()];
    let mut candidates = Vec::new();
    let mut visited = 0;
    while let Some(directory) = directories.pop() {
        for entry in fs::read_dir(directory)? {
            visited += 1;
            ensure!(visited < 50_000, "Too many files in package metadata");
            let entry = entry?;
            let path = entry.path();
            if entry.file_type()?.is_dir() {
                directories.push(path);
                continue;
            }
            let filename = entry.file_name();
            if filename == format!("{name}.png").as_str()
                || filename == format!("{name}.svg").as_str()
            {
                let path = confined(root, &path)?;
                let size = fs::metadata(&path)?.len();
                ensure!(
                    size > 0 && size <= 4 * 1024 * 1024,
                    "Invalid package icon size"
                );
                candidates.push(path);
            }
        }
    }
    candidates.sort_by_key(|p| {
        (
            p.extension().is_some_and(|e| e == "png"),
            fs::metadata(p).map(|m| m.len()).unwrap_or_default(),
        )
    });
    let path = candidates
        .last()
        .context("Package does not contain the desktop entry's original icon")?;
    let bytes = fs::read(path)?;
    let extension = if path.extension().is_some_and(|e| e == "png") {
        ensure!(
            bytes.starts_with(b"\x89PNG\r\n\x1a\n") && bytes.len() >= 24,
            "Package icon is not a PNG"
        );
        "png"
    } else {
        ensure!(
            std::str::from_utf8(&bytes)?.contains("<svg"),
            "Package icon is not an SVG"
        );
        "svg"
    };
    Ok(Icon { bytes, extension })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::catalog;

    fn entry(id: &str, wm: &str) -> String {
        format!(
            "[Desktop Entry]\nType=Application\nName=PdfCraft\nExec=pdfcraft %F\nIcon={id}\nStartupWMClass={wm}\nCategories=Office;Viewer;\n"
        )
    }

    #[test]
    fn preserves_independent_wayland_and_x11_identities() -> Result<()> {
        let app = catalog::app("pdfcraft")?;
        let current = Integration::parse(
            app,
            "ai.storyteller.pdfcraft.desktop",
            &entry("ai.storyteller.pdfcraft", "pdfcraft"),
        )?;
        assert_eq!(current.desktop_id, "ai.storyteller.pdfcraft");
        assert_eq!(current.wm_class, "pdfcraft");
        let legacy = Integration::parse(app, "pdfcraft.desktop", &entry("pdfcraft", "pdfcraft"))?;
        assert_eq!(legacy.desktop_id, "pdfcraft");
        Ok(())
    }

    #[test]
    fn rejects_foreign_hidden_or_injected_metadata() -> Result<()> {
        let app = catalog::app("pdfcraft")?;
        let valid = entry("pdfcraft", "pdfcraft");
        for bad in [
            valid.replace("StartupWMClass=pdfcraft", "StartupWMClass=../other"),
            valid.replace("Exec=pdfcraft %F", "Exec=/bin/sh -c bad"),
            format!("{valid}Hidden=true\n"),
            format!("{valid}Exec=other\n"),
            valid.replace("Icon=pdfcraft", "Icon=/etc/passwd"),
        ] {
            assert!(Integration::parse(app, "pdfcraft.desktop", &bad).is_err());
        }
        assert!(Integration::parse(app, "other.desktop", &valid).is_err());
        Ok(())
    }

    #[test]
    fn figcraft_runtime_class_correction_is_release_scoped() -> Result<()> {
        let app = catalog::app("figcraft")?;
        let desktop = "[Desktop Entry]\nType=Application\nName=FigCraft\nExec=figcraft %U\nIcon=ai.storyteller.figcraft\nStartupWMClass=figcraft\nCategories=Graphics;2DGraphics;VectorGraphics;X-Design;\n";
        for (tag, expected_class) in [("v0.6.0", "FigCraft"), ("v0.7.0", "figcraft")] {
            let mut integration =
                Integration::parse(app, "ai.storyteller.figcraft.desktop", desktop)?;
            integration.use_verified_runtime_identity(app, tag);
            assert_eq!(integration.wm_class, expected_class);
            assert_eq!(integration.desktop_id, "ai.storyteller.figcraft");
            assert_eq!(integration.name, "FigCraft");
        }
        Ok(())
    }

    #[test]
    fn applies_only_verified_release_window_corrections() -> Result<()> {
        let app = catalog::app("pdfcraft")?;
        let mut current = Integration::parse(
            app,
            "ai.storyteller.pdfcraft.desktop",
            &entry("ai.storyteller.pdfcraft", "pdfcraft"),
        )?;
        current.use_verified_runtime_identity(app, "v0.4.0");
        assert_eq!(current.wm_class, "ai.storyteller.pdfcraft");
        let mut legacy =
            Integration::parse(app, "pdfcraft.desktop", &entry("pdfcraft", "pdfcraft"))?;
        legacy.use_verified_runtime_identity(app, "v0.1.0");
        assert_eq!(legacy.wm_class, "pdfcraft");
        assert_eq!(legacy.desktop_id, "pdfcraft");
        Ok(())
    }
}
