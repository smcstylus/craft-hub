// Craft Hub – persisted display theme and colour palettes.
//
// @author    Mihai Calin Simion <simion.mihai.calin@gmail.com> | https://smcstylus.com
// @copyright Copyright (c) 2026 Mihai Calin Simion
// @license   MIT, see the LICENSE file
// @link      https://github.com/smcstylus/craft-hub

//! Persisted display theme with distinct neutral-gray and green dark palettes.
#[cfg(not(target_arch = "wasm32"))]
use anyhow::{Context, Result};
use eframe::egui::{self, Color32 as C, Stroke};
use serde::{Deserialize, Serialize};

thread_local! { static ACTIVE: std::cell::Cell<Appearance> = const { std::cell::Cell::new(Appearance::Light) }; }
pub fn palette() -> Palette {
    Palette::new(ACTIVE.get())
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Appearance {
    System,
    #[default]
    Light,
    // Keep the existing setting/key, but make its advertised gray palette real.
    Dark,
    #[serde(rename = "dark_green")]
    DarkGreen,
}

impl Appearance {
    #[cfg(not(target_arch = "wasm32"))]
    pub fn load() -> Result<Self> {
        let settings = crate::i18n::read_settings(&crate::i18n::settings_path()?)?;
        settings.get("theme").map_or(Ok(Self::default()), |v| {
            serde_json::from_value(v.clone()).context("Invalid display theme")
        })
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn save(self) -> Result<()> {
        crate::i18n::save_setting_at(
            &crate::i18n::settings_path()?,
            "theme",
            serde_json::to_value(self)?,
        )
    }

    pub fn resolved(self, system: Option<egui::Theme>) -> Self {
        match self {
            Self::System if system == Some(egui::Theme::Dark) => Self::Dark,
            Self::System => Self::Light,
            explicit => explicit,
        }
    }

    pub fn dark(self, system: Option<egui::Theme>) -> bool {
        matches!(self.resolved(system), Self::Dark | Self::DarkGreen)
    }

    pub fn apply(self, ctx: &egui::Context) {
        let resolved = self.resolved(ctx.system_theme());
        let dark = self.dark(ctx.system_theme());
        ACTIVE.set(resolved);
        ctx.set_theme(if dark {
            egui::Theme::Dark
        } else {
            egui::Theme::Light
        });
        let p = Palette::new(resolved);
        let mut v = if dark {
            egui::Visuals::dark()
        } else {
            egui::Visuals::light()
        };
        v.override_text_color = Some(p.ink);
        v.panel_fill = p.bg;
        v.window_fill = p.surface;
        v.extreme_bg_color = p.surface;
        v.faint_bg_color = p.soft;
        v.hyperlink_color = p.accent;
        v.selection.bg_fill = p.soft;
        v.selection.stroke.color = p.accent;
        v.window_stroke = Stroke::new(1.0_f32, p.line);
        for w in [
            &mut v.widgets.inactive,
            &mut v.widgets.hovered,
            &mut v.widgets.active,
            &mut v.widgets.open,
        ] {
            w.bg_fill = p.soft;
            w.weak_bg_fill = p.soft;
            w.bg_stroke = Stroke::new(1.0_f32, p.line);
            w.fg_stroke.color = p.ink;
        }
        ctx.set_visuals(v);
    }
}

#[derive(Clone, Copy)]
pub struct Palette {
    pub ink: C,
    pub muted: C,
    pub accent: C,
    pub soft: C,
    pub bg: C,
    pub surface: C,
    pub line: C,
    pub warning: C,
    pub error: C,
    pub brand: C,
    pub brand_accent: C,
    pub brand_muted: C,
}
impl Palette {
    pub fn new(appearance: Appearance) -> Self {
        match appearance {
            Appearance::Dark => Self {
                ink: C::from_gray(242),
                muted: C::from_gray(190),
                accent: C::from_gray(222),
                soft: C::from_gray(57),
                bg: C::from_gray(25),
                surface: C::from_gray(34),
                line: C::from_gray(76),
                warning: C::from_rgb(245, 184, 111),
                error: C::from_rgb(255, 145, 145),
                brand: C::from_gray(66),
                brand_accent: C::from_gray(230),
                brand_muted: C::from_gray(211),
            },
            Appearance::DarkGreen => Self {
                ink: C::from_rgb(234, 242, 235),
                muted: C::from_rgb(175, 192, 181),
                accent: C::from_rgb(174, 215, 161),
                soft: C::from_rgb(48, 66, 53),
                bg: C::from_rgb(24, 30, 27),
                surface: C::from_rgb(34, 42, 37),
                line: C::from_rgb(68, 83, 72),
                warning: C::from_rgb(245, 184, 111),
                error: C::from_rgb(255, 145, 145),
                brand: C::from_rgb(23, 81, 68),
                brand_accent: C::from_rgb(220, 236, 179),
                brand_muted: C::from_rgb(194, 218, 203),
            },
            Appearance::Light | Appearance::System => Self {
                ink: C::from_rgb(29, 45, 42),
                muted: C::from_rgb(80, 97, 90),
                accent: C::from_rgb(23, 81, 68),
                soft: C::from_rgb(220, 236, 179),
                bg: C::from_rgb(247, 248, 244),
                surface: C::WHITE,
                line: C::from_rgb(225, 230, 220),
                warning: C::from_rgb(144, 78, 20),
                error: C::DARK_RED,
                brand: C::from_rgb(23, 81, 68),
                brand_accent: C::from_rgb(220, 236, 179),
                brand_muted: C::from_rgb(194, 218, 203),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn all_palettes_keep_text_readable() {
        fn luminance(c: C) -> f32 {
            let channel = |b: u8| {
                let s = b as f32 / 255.0;
                if s <= 0.04045 {
                    s / 12.92
                } else {
                    ((s + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * channel(c.r()) + 0.7152 * channel(c.g()) + 0.0722 * channel(c.b())
        }
        for appearance in [Appearance::Light, Appearance::Dark, Appearance::DarkGreen] {
            let p = Palette::new(appearance);
            for fg in [p.ink, p.muted, p.accent] {
                for bg in [p.bg, p.surface, p.soft] {
                    let (a, b) = (luminance(fg) + 0.05, luminance(bg) + 0.05);
                    assert!(
                        a.max(b) / a.min(b) >= 4.5,
                        "Theme {appearance:?}: {fg:?} on {bg:?}"
                    );
                }
            }
            for fg in [C::WHITE, p.brand_accent, p.brand_muted] {
                assert!((luminance(fg) + 0.05) / (luminance(p.brand) + 0.05) >= 4.5);
            }
        }
    }
    #[test]
    fn system_theme_and_explicit_choices() {
        assert!(Appearance::System.dark(Some(egui::Theme::Dark)));
        assert!(!Appearance::System.dark(None));
        assert!(!Appearance::Light.dark(Some(egui::Theme::Dark)));
        assert!(Appearance::Dark.dark(Some(egui::Theme::Light)));
        assert!(Appearance::DarkGreen.dark(None));
        assert_eq!(
            Appearance::System.resolved(Some(egui::Theme::Dark)),
            Appearance::Dark
        );
    }
    #[test]
    fn gray_is_neutral_and_green_remains_a_distinct_persisted_choice() -> Result<()> {
        let p = Palette::new(Appearance::Dark);
        for c in [
            p.ink,
            p.muted,
            p.accent,
            p.soft,
            p.bg,
            p.surface,
            p.line,
            p.brand,
            p.brand_accent,
            p.brand_muted,
        ] {
            assert_eq!(c.r(), c.g());
            assert_eq!(c.g(), c.b());
        }
        let green = Palette::new(Appearance::DarkGreen);
        assert!(green.bg.g() > green.bg.r());
        assert_ne!(green.bg, p.bg);
        assert_eq!(
            serde_json::from_str::<Appearance>("\"dark\"")?,
            Appearance::Dark
        );
        assert_eq!(
            serde_json::from_str::<Appearance>("\"dark_green\"")?,
            Appearance::DarkGreen
        );
        assert_eq!(
            serde_json::to_string(&Appearance::DarkGreen)?,
            "\"dark_green\""
        );
        let ctx = egui::Context::default();
        for choice in [Appearance::Dark, Appearance::DarkGreen, Appearance::Dark] {
            choice.apply(&ctx);
            assert_eq!(palette().bg, Palette::new(choice).bg);
            assert_eq!(ctx.style().visuals.panel_fill, palette().bg);
        }
        Ok(())
    }
    #[test]
    fn theme_settings_preserve_language_and_unknown_keys() -> Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("settings.json");
        std::fs::write(&path, br#"{"language":"ro","other":42}"#)?;
        crate::i18n::save_setting_at(&path, "theme", serde_json::to_value(Appearance::Dark)?)?;
        let settings = crate::i18n::read_settings(&path)?;
        assert_eq!(settings["language"], "ro");
        assert_eq!(settings["other"], 42);
        assert_eq!(settings["theme"], "dark");
        Ok(())
    }
}
