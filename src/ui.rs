// Craft Hub – main egui interface.
//
// @author    Mihai Calin Simion <simion.mihai.calin@gmail.com> | https://smcstylus.com
// @copyright Copyright (c) 2026 Mihai Calin Simion
// @license   MIT, see the LICENSE file
// @link      https://github.com/smcstylus/craft-hub

use crate::appearance::{Appearance, palette};
mod github;
mod settings;
mod tray;
use crate::i18n::{self, Language, t, tf};
use crate::update_schedule::{Interval, Schedule};
use crate::{
    backend::{self, AppState, Backend, Snapshot},
    fonts::{FontFamily, Fonts},
    integrations, release_label,
};
use anyhow::Result;
use eframe::egui::{self, Color32 as C, RichText as R, Stroke};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

include!(concat!(env!("OUT_DIR"), "/craft_fonts.rs"));

#[derive(Clone, Copy, PartialEq)]
enum Tab {
    Apps,
    Updates,
    Fonts,
    Mcp,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AboutTab {
    About,
    Contributors,
    Models,
}

#[derive(Clone)]
enum Task {
    Startup { online: bool },
    Refresh,
    History(String),
    Scan,
    Install(String, String, String),
    InstallConfigured(String, String, String, backend::InstallOptions),
    OpenSourceSetup(String),
    Uninstall(String, String),
    Launch(String, String),
    FontRefresh,
    FontInstall(String),
    FontUninstall(String),
    Connect(integrations::Client, String),
    Disconnect(integrations::Client, String),
    FontPreview(String),
    UpdateAll(Vec<(String, String, String)>),
}
struct InstallDialog {
    app: AppState,
    tag: String,
    asset: backend::Asset,
    options: backend::InstallOptions,
}

enum Message {
    History(String, Option<String>),
    Snapshot(Snapshot),
    Fonts(Vec<FontFamily>),
    Preview(String, std::path::PathBuf),
    Progress(String),
    Done(Result<String, String>),
}

pub fn run(screenshot: Option<String>) -> Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1340.0, 890.0])
            .with_min_inner_size([1020.0, 690.0])
            .with_app_id("local.craft.hub")
            .with_icon(Arc::new(window_icon()?)),
        ..Default::default()
    };
    eframe::run_native(
        "Craft Hub",
        options,
        Box::new(move |cc| Ok(Box::new(Hub::new(cc, screenshot)))),
    )
    .map_err(|e| anyhow::anyhow!("{e}"))
}

fn window_icon() -> Result<egui::IconData> {
    // A single original SVG supplies the menu, in-app logo and running-window icon.
    let pixels = egui_extras::image::load_svg_bytes(
        include_bytes!("../assets/craft-hub.svg"),
        &Default::default(),
    )
    .map_err(|e| anyhow::anyhow!("Craft Hub icon: {e}"))?;
    Ok(egui::IconData {
        width: pixels.width() as u32,
        height: pixels.height() as u32,
        rgba: pixels
            .pixels
            .iter()
            .flat_map(|p| p.to_srgba_unmultiplied())
            .collect(),
    })
}

/// Result of one background card preview: font file and the family's resolved name/category.
type LazyPreview = (String, Option<std::path::PathBuf>, Option<FontFamily>);

fn should_queue_lazy_preview(
    screenshot_mode: bool,
    busy: bool,
    loaded: bool,
    attempted: bool,
) -> bool {
    !screenshot_mode && !busy && !loaded && !attempted
}

struct Hub {
    github: github::AccountPanel,
    tray: Option<tray::Tray>,
    settings_open: bool,
    schedule: Schedule,
    language_preference: String,
    appearance: Appearance,
    applied_appearance: Appearance,
    tab: Tab,
    query: String,
    category: String,
    installed_only: bool,
    prerelease: bool,
    snapshot: Option<Snapshot>,
    fonts: Vec<FontFamily>,
    font_limit: usize,
    receiver: Option<mpsc::Receiver<Message>>,
    busy: bool,
    progress: String,
    notices: Vec<(bool, String)>,
    selected: Option<String>,
    history_selection: Option<String>,
    history_error: Option<String>,
    history_loading: bool,
    about: Option<AboutTab>,
    confirm: Option<(String, Task)>,
    install_dialog: Option<InstallDialog>,
    icons: HashMap<String, egui::TextureHandle>,
    svg_icons: HashMap<String, Arc<[u8]>>,
    font_defs: egui::FontDefinitions,
    font_previews: HashMap<String, String>,
    // Avoid retrying a failed automatic fetch on every egui frame. Explicit
    // Preview/Retry actions remain available to the user.
    font_preview_attempts: HashSet<String>,
    // Card previews load on their own thread so the page never counts as busy.
    lazy_preview: Option<mpsc::Receiver<LazyPreview>>,
    font_preview_dialog: Option<(String, String)>,
    font_sample: String,
    screenshot: Option<String>,
    started: Instant,
    screenshot_requested: bool,
    screenshot_preview: Option<String>,
    screenshot_install: Option<String>,
    font_loaded: bool,
    font_service: Option<Fonts>,
    font_category: String,
    font_installed_only: bool,
    integration_cache: Vec<integrations::Integration>,
    integration_client: integrations::Client,
}

impl Hub {
    fn new(cc: &eframe::CreationContext<'_>, screenshot: Option<String>) -> Self {
        let ctx = &cc.egui_ctx;
        let appearance_result = Appearance::load();
        let appearance = appearance_result.as_ref().copied().unwrap_or_default();
        appearance.apply(ctx);
        configure_ui_spacing(ctx);
        let mut font_defs = egui::FontDefinitions::default();
        font_defs.font_data.insert(
            "Outfit".into(),
            egui::FontData::from_static(include_bytes!("../assets/Outfit-Regular.ttf")).into(),
        );
        font_defs.font_data.insert(
            "Outfit Semibold".into(),
            egui::FontData::from_static(include_bytes!("../assets/Outfit-SemiBold.ttf")).into(),
        );
        font_defs.families.insert(
            egui::FontFamily::Name("Display".into()),
            vec!["Outfit Semibold".into(), "Outfit".into()],
        );
        font_defs
            .families
            .entry(egui::FontFamily::Proportional)
            .or_default()
            .insert(0, "Outfit".into());
        for (name, bytes) in CRAFT_FONTS {
            font_defs
                .font_data
                .insert((*name).into(), egui::FontData::from_static(bytes).into());
            font_defs
                .families
                .entry(egui::FontFamily::Proportional)
                .or_default()
                .push((*name).into());
        }
        ctx.set_fonts(font_defs.clone());
        egui_extras::install_image_loaders(ctx);
        let font_service = Fonts::new().ok();
        let fonts = font_service
            .as_ref()
            .map(|f| f.cached())
            .unwrap_or_default();
        let (language_preference, settings_error) = match i18n::load_preference() {
            Ok(preference) => (preference, None),
            Err(error) => ("auto".into(), Some(format!("Language settings: {error:#}"))),
        };
        i18n::set_current(Language::from_pref(&language_preference));
        let interval_result = Interval::load();
        // Invalid preferences must not silently enable automatic network work.
        let interval = interval_result
            .as_ref()
            .copied()
            .unwrap_or(Interval::Disabled);
        let mut hub = Self {
            github: github::AccountPanel::new(screenshot.is_some()),
            tray: None,
            settings_open: false,
            schedule: Schedule::new(interval, Instant::now()),
            language_preference,
            appearance,
            applied_appearance: appearance.resolved(ctx.system_theme()),
            tab: Tab::Apps,
            query: String::new(),
            category: "All".into(),
            installed_only: false,
            prerelease: false,
            snapshot: None,
            fonts,
            font_limit: 36,
            receiver: None,
            busy: false,
            progress: String::new(),
            notices: settings_error.into_iter().map(|e| (true, e)).collect(),
            selected: None,
            history_selection: None,
            history_error: None,
            history_loading: false,
            about: None,
            confirm: None,
            install_dialog: None,
            icons: HashMap::new(),
            svg_icons: HashMap::new(),
            font_defs,
            font_previews: HashMap::new(),
            font_preview_attempts: HashSet::new(),
            lazy_preview: None,
            font_preview_dialog: None,
            font_sample: String::new(),
            screenshot,
            started: Instant::now(),
            screenshot_requested: false,
            screenshot_preview: None,
            screenshot_install: None,
            font_loaded: false,
            font_service,
            font_category: "All".into(),
            font_installed_only: false,
            integration_cache: vec![],
            integration_client: integrations::Client::default(),
        };
        if let Err(error) = appearance_result {
            hub.notices
                .push((true, format!("Display settings: {error:#}")));
        }
        if let Err(error) = interval_result {
            hub.notices
                .push((true, format!("Update-check settings: {error:#}")));
        }
        if hub.screenshot.is_some() {
            if let Ok(theme) = std::env::var("CRAFT_HUB_SCREENSHOT_THEME") {
                hub.appearance = match theme.as_str() {
                    "dark" => Appearance::Dark,
                    "dark_green" => Appearance::DarkGreen,
                    "system" => Appearance::System,
                    _ => Appearance::Light,
                };
            }
            if let Ok(language) = std::env::var("CRAFT_HUB_SCREENSHOT_LANGUAGE") {
                hub.language_preference = language;
            }
            hub.selected = std::env::var("CRAFT_HUB_SCREENSHOT_APP").ok();
            hub.screenshot_preview = std::env::var("CRAFT_HUB_SCREENSHOT_FONT").ok();
            hub.screenshot_install = std::env::var("CRAFT_HUB_SCREENSHOT_INSTALL_APP").ok();
            hub.query = std::env::var("CRAFT_HUB_SCREENSHOT_QUERY").unwrap_or_default();
            match std::env::var("CRAFT_HUB_SCREENSHOT_TAB").as_deref() {
                Ok("fonts") => hub.tab = Tab::Fonts,
                Ok("updates") => hub.tab = Tab::Updates,
                Ok("mcp") => hub.tab = Tab::Mcp,
                Ok("about") => hub.about = Some(AboutTab::About),
                Ok("contributors") => hub.about = Some(AboutTab::Contributors),
                Ok("models") => hub.about = Some(AboutTab::Models),
                Ok("github") => hub.github.show(),
                Ok("settings") => hub.settings_open = true,
                _ => {}
            }
        }
        // Screenshots use an explicitly isolated fixture, never an online check.
        if hub.screenshot.is_none() {
            hub.github.initialize(ctx);
        }
        // Explicit screenshot test opt-in uses a private D-Bus session; normal
        // screenshots never register an icon with the user's desktop panel.
        if (hub.screenshot.is_none()
            || std::env::var("CRAFT_HUB_SCREENSHOT_TRAY").as_deref() == Ok("1"))
            && let Ok(icon) = window_icon()
        {
            hub.tray = Some(tray::Tray::start(
                ctx,
                icon,
                Language::from_pref(&hub.language_preference),
                cc.window_handle().is_ok_and(|handle| {
                    matches!(
                        handle.as_raw(),
                        RawWindowHandle::Xlib(_) | RawWindowHandle::Xcb(_)
                    )
                }),
            ));
        }
        hub.start(
            Task::Startup {
                online: hub.screenshot.is_none() && interval != Interval::Disabled,
            },
            ctx,
        );
        hub
    }

    fn start(&mut self, task: Task, ctx: &egui::Context) {
        if self.busy {
            return;
        }
        if matches!(task, Task::Refresh | Task::Startup { .. }) {
            self.schedule.restart(Instant::now());
        }
        let (tx, rx) = mpsc::channel();
        self.receiver = Some(rx);
        self.busy = true;
        self.progress = "Preparing the operation…".into();
        let ctx = ctx.clone();
        let prerelease = self.prerelease;
        std::thread::spawn(move || {
            let may_change_apps = matches!(
                &task,
                Task::Install(..)
                    | Task::InstallConfigured(..)
                    | Task::Uninstall(..)
                    | Task::UpdateAll(..)
                    | Task::Connect(..)
                    | Task::Disconnect(..)
            );
            let progress = |s: String| {
                let _ = tx.send(Message::Progress(s));
                ctx.request_repaint();
            };
            let outcome = (|| -> Result<String> {
                match task {
                    Task::FontRefresh => {
                        progress("Loading Google Fonts families…".into());
                        let f = Fonts::new()?;
                        let list = f.refresh()?;
                        let n = list.len();
                        let _ = tx.send(Message::Fonts(list));
                        Ok(format!(
                            "{n} font families in the catalog. {}",
                            f.last_warning().unwrap_or_default()
                        ))
                    }
                    Task::FontPreview(id) => {
                        progress("Downloading the font preview…".into());
                        let path = Fonts::new()?.fetch_preview(&id)?;
                        let _ = tx.send(Message::Preview(id, path));
                        Ok("Preview loaded. Font installation was not changed.".into())
                    }
                    Task::FontInstall(id) => {
                        progress("Downloading fonts and license…".into());
                        let f = Fonts::new()?;
                        let result = f.install(&id)?;
                        let _ = tx.send(Message::Fonts(f.cached()));
                        Ok(result)
                    }
                    Task::FontUninstall(id) => {
                        let f = Fonts::new()?;
                        let result = f.uninstall(&id)?;
                        let _ = tx.send(Message::Fonts(f.cached()));
                        Ok(result)
                    }
                    other => {
                        let b = Backend::new()?;
                        let result = match other {
                            Task::Startup { online } => {
                                let s = b.snapshot()?;
                                let _ = tx.send(Message::Snapshot(s));
                                ctx.request_repaint();
                                if online {
                                    let s = b.refresh_with_options(prerelease, progress)?;
                                    let result = catalog_check_result(&s);
                                    let _ = tx.send(Message::Snapshot(s));
                                    return result;
                                }
                                return Ok("Local inventory loaded; online check skipped.".into());
                            }
                            Task::Refresh => {
                                let _ = tx.send(Message::Snapshot(b.snapshot()?));
                                ctx.request_repaint();
                                let s = b.refresh_with_options(prerelease, progress)?;
                                let result = catalog_check_result(&s);
                                let _ = tx.send(Message::Snapshot(s));
                                return result;
                            }
                            Task::History(id) => {
                                let result = b.refresh_history(&id, progress);
                                let _ = tx.send(Message::History(
                                    id,
                                    result.as_ref().err().map(|e| format!("{e:#}")),
                                ));
                                let _ = tx.send(Message::Snapshot(result?));
                                return Ok("Release history checked; cached copy retained.".into());
                            }
                            Task::Scan => "Local installations checked.".into(),
                            Task::Install(id, tag, asset) => {
                                b.install(&id, &tag, &asset, progress)?
                            }
                            Task::InstallConfigured(id, tag, asset, options) => {
                                b.install_with_options(&id, &tag, &asset, &options, progress)?
                            }
                            Task::OpenSourceSetup(id) => backend::open_source_setup_terminal(&id)?,
                            Task::Uninstall(id, path) => b.uninstall(&id, &path)?,
                            Task::Launch(id, path) => b.launch(&id, &path)?,
                            Task::Connect(client, id) => {
                                integrations::connect_for(client, &id, &b.snapshot()?)?
                            }
                            Task::Disconnect(client, id) => {
                                integrations::disconnect_for(client, &id)?
                            }
                            Task::UpdateAll(items) => {
                                let mut done = 0;
                                for (id, tag, asset) in items {
                                    b.install(&id, &tag, &asset, progress)?;
                                    done += 1;
                                }
                                format!("{done} apps updated.")
                            }
                            _ => unreachable!(),
                        };
                        let _ = tx.send(Message::Snapshot(b.snapshot()?));
                        Ok(result)
                    }
                }
            })();
            if outcome.is_err()
                && may_change_apps
                && let Ok(snapshot) = Backend::new().and_then(|b| b.snapshot())
            {
                let _ = tx.send(Message::Snapshot(snapshot));
            }
            let _ = tx.send(Message::Done(outcome.map_err(|e| format!("{e:#}"))));
            ctx.request_repaint();
        });
    }

    fn pump(&mut self, ctx: &egui::Context) {
        let lazy = self.lazy_preview.as_ref().and_then(|r| match r.try_recv() {
            Ok(done) => Some(done),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => Some((String::new(), None, None)),
        });
        if let Some((id, path, resolved)) = lazy {
            self.lazy_preview = None;
            if let Some(resolved) = resolved
                && let Some(known) = self.fonts.iter_mut().find(|f| f.id == id)
            {
                known.name = resolved.name;
                known.category = resolved.category;
                known.styles = resolved.styles;
            }
            if let Some(path) = path {
                self.load_preview(&id, &path, ctx);
            }
            ctx.request_repaint();
        }
        let messages: Vec<_> = self
            .receiver
            .as_ref()
            .map(|r| r.try_iter().collect())
            .unwrap_or_default();
        for msg in messages {
            match msg {
                Message::History(id, error) => {
                    if self.history_selection.as_ref() == Some(&id) {
                        self.history_loading = false;
                        self.history_error = error;
                    }
                }
                Message::Snapshot(s) => {
                    if let Some(id) = self.screenshot_install.take()
                        && let Some(app) = s.apps.iter().find(|a| a.id == id)
                        && let Some((release, asset)) = app.releases.iter().find_map(|r| {
                            r.assets
                                .iter()
                                .find(|a| a.format == "appimage" && a.compatible)
                                .map(|a| (r, a))
                        })
                    {
                        self.install_dialog = Some(InstallDialog {
                            app: app.clone(),
                            tag: release.tag.clone(),
                            asset: asset.clone(),
                            options: backend::InstallOptions {
                                mode: backend::InstallMode::Parallel,
                                copy_from: app.installations.first().map(|i| i.path.clone()),
                                copy_plugins: false,
                            },
                        });
                    }
                    self.integration_cache = integrations::status_for(self.integration_client, &s);
                    self.snapshot = Some(s);
                }
                Message::Fonts(f) => {
                    self.fonts = f;
                    self.font_loaded = true;
                    self.font_service = Fonts::new().ok();
                }
                Message::Preview(id, path) => {
                    self.load_preview(&id, &path, ctx);
                }
                Message::Progress(s) => self.progress = s,
                Message::Done(r) => {
                    self.busy = false;
                    self.receiver = None;
                    if self.history_loading {
                        self.history_loading = false;
                        self.history_error = r.as_ref().err().cloned();
                    }
                    match r {
                        Ok(s) => self.notices.push((false, s)),
                        Err(e) => self.notices.push((true, e)),
                    }
                }
            }
        }
        if self.busy {
            ctx.request_repaint_after(Duration::from_millis(150));
        }
    }

    fn update_items(&self) -> Vec<(String, String, String, String, String)> {
        available_updates(self.snapshot.as_ref(), self.prerelease)
    }

    fn sidebar(&mut self, ctx: &egui::Context) {
        egui::SidePanel::left("navigation")
            .exact_width(222.0)
            .resizable(false)
            .frame(
                egui::Frame::new()
                    .fill(palette().surface)
                    .inner_margin(22.0),
            )
            .show(ctx, |ui| {
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    ui.add(
                        egui::Image::new(egui::include_image!("../assets/craft-hub.svg"))
                            .fit_to_exact_size(egui::vec2(36.0, 36.0)),
                    );
                    ui.label(
                        R::new(t("Craft Hub"))
                            .size(24.0)
                            .family(egui::FontFamily::Name("Display".into())),
                    );
                });
                ui.add_space(6.0);
                ui.label(
                    R::new(t("YOUR CREATIVE SPACE"))
                        .size(10.0)
                        .color(palette().muted),
                );
                ui.add_space(38.0);
                let count = self.update_items().len();
                for (tab, name, code) in [
                    (Tab::Apps, "Apps", "01"),
                    (Tab::Updates, "Updates", "02"),
                    (Tab::Fonts, "Google Fonts", "03"),
                    (Tab::Mcp, "MCP integrations", "04"),
                ] {
                    let name = t(name);
                    let selected = self.tab == tab;
                    let label = if tab == Tab::Updates && count > 0 {
                        format!("{code}   {name}   {count}")
                    } else {
                        format!("{code}   {name}")
                    };
                    if ui
                        .add_sized(
                            [178.0, 45.0],
                            egui::Button::new(R::new(label).color(if selected {
                                palette().accent
                            } else {
                                palette().muted
                            }))
                            .fill(if selected {
                                palette().soft
                            } else {
                                C::TRANSPARENT
                            })
                            .stroke(Stroke::NONE)
                            .corner_radius(9),
                        )
                        .clicked()
                    {
                        self.tab = tab;
                        self.query.clear();
                        self.font_limit = 36;
                    }
                    ui.add_space(2.0);
                }
                ui.add_space(32.0);
                ui.separator();
                ui.add_space(18.0);
                ui.label(
                    R::new(t("ON THIS DEVICE"))
                        .size(10.0)
                        .color(palette().muted),
                );
                if let Some(s) = &self.snapshot {
                    ui.label(R::new(&s.system.distro).strong().size(14.0));
                    ui.label(
                        R::new(format!("{} · {}", s.system.os, s.system.arch))
                            .small()
                            .color(palette().muted),
                    );
                    ui.add_space(12.0);
                    let n = s
                        .apps
                        .iter()
                        .filter(|a| !a.installations.is_empty())
                        .count();
                    ui.label(
                        R::new(tf("{count} apps detected", &[("count", &n.to_string())]))
                            .color(palette().accent),
                    );
                    ui.add_space(4.0);
                    ui.label(
                        R::new(t(
                            "AppImage, DEB and other installations are detected locally.",
                        ))
                        .small()
                        .color(palette().muted),
                    );
                } else {
                    ui.spinner();
                }
                ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
                    ui.label(
                        R::new(format!("CRAFT HUB  /  {}", env!("CARGO_PKG_VERSION")))
                            .size(10.0)
                            .color(palette().muted),
                    );
                    if ui.button(t("About Craft Hub")).clicked() {
                        self.about = Some(AboutTab::About);
                    }
                    if ui.button(t("Settings")).clicked() {
                        self.settings_open = true;
                    }
                    ui.label(
                        R::new(t("An independent manager, built in Rust."))
                            .small()
                            .color(palette().muted),
                    );
                    ui.hyperlink_to(
                        t("storytold projects ↗"),
                        "https://github.com/orgs/storytold/repositories?type=all",
                    );
                    ui.add_space(12.0);
                    let previous = self.language_preference.clone();
                    egui::ComboBox::from_id_salt("interface-language")
                        .selected_text(if previous == "auto" {
                            t("Follow system")
                        } else {
                            Language::from_pref(&previous).name()
                        })
                        .width(160.0)
                        .show_ui(ui, |ui| {
                            ui.selectable_value(
                                &mut self.language_preference,
                                "auto".into(),
                                t("Follow system"),
                            );
                            for language in Language::all() {
                                ui.selectable_value(
                                    &mut self.language_preference,
                                    language.code().into(),
                                    language.name(),
                                );
                            }
                        });
                    ui.label(
                        R::new(t("Interface language"))
                            .small()
                            .color(palette().muted),
                    );
                    if previous != self.language_preference {
                        if let Err(error) = i18n::save_preference(&self.language_preference) {
                            self.notices
                                .push((true, format!("Language settings: {error:#}")));
                        }
                        i18n::set_current(Language::from_pref(&self.language_preference));
                        if let Some(tray) = &self.tray {
                            tray.language(Language::from_pref(&self.language_preference));
                        }
                        ctx.request_repaint();
                    }
                });
            });
    }

    fn toolbar(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.query)
                    .hint_text(t(if self.tab == Tab::Fonts {
                        "Search font families…"
                    } else {
                        "Search the Craft collection…"
                    }))
                    .desired_width(330.0)
                    .margin(egui::vec2(14.0, 10.0)),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                self.theme_menu(ui);
                self.github.toolbar(ui);
                if ui
                    .add_enabled(!self.busy, egui::Button::new(t("↻  Check now")))
                    .clicked()
                {
                    self.start(
                        if self.tab == Tab::Fonts {
                            Task::FontRefresh
                        } else {
                            Task::Refresh
                        },
                        ctx,
                    );
                }
                if self.busy {
                    ui.spinner();
                } else {
                    ui.label(R::new(t("Local + GitHub")).small().color(palette().accent));
                }
            });
        });
        ui.add_space(12.0);
        self.github.banner(ui);
        if self.tab != Tab::Fonts {
            if let Some(snapshot) = &self.snapshot {
                catalog_check_status(ui, snapshot);
            }
            ui.add_space(12.0);
        }
    }

    fn theme_menu(&mut self, ui: &mut egui::Ui) {
        let before = self.appearance;
        let response = ui
            .menu_button("    ", |ui| {
                ui.label(R::new(t("Display theme")).strong());
                for (choice, label) in [
                    (Appearance::System, t("Use system setting")),
                    (Appearance::Light, t("Light gray")),
                    (Appearance::Dark, t("Dark gray")),
                    (Appearance::DarkGreen, t("Dark green")),
                ] {
                    if ui
                        .radio_value(&mut self.appearance, choice, label)
                        .clicked()
                    {
                        ui.close();
                    }
                }
            })
            .response
            .on_hover_text(t("Display theme"));
        response.widget_info(|| {
            egui::WidgetInfo::labeled(egui::WidgetType::Button, true, t("Display theme"))
        });
        let center = response.rect.center();
        let stroke = Stroke::new(1.5_f32, palette().ink);
        let painter = ui.painter();
        match self.appearance {
            Appearance::System => {
                painter.rect_stroke(
                    egui::Rect::from_center_size(
                        center - egui::vec2(0.0, 2.0),
                        egui::vec2(18.0, 12.0),
                    ),
                    2,
                    stroke,
                    egui::StrokeKind::Inside,
                );
                painter.line_segment(
                    [center + egui::vec2(0.0, 4.0), center + egui::vec2(0.0, 8.0)],
                    stroke,
                );
                painter.line_segment(
                    [
                        center + egui::vec2(-5.0, 8.0),
                        center + egui::vec2(5.0, 8.0),
                    ],
                    stroke,
                );
            }
            Appearance::Light => {
                painter.circle_stroke(center, 4.5, stroke);
                for i in 0..8 {
                    let direction = egui::Vec2::angled(i as f32 * std::f32::consts::TAU / 8.0);
                    painter.line_segment(
                        [center + direction * 7.0, center + direction * 10.0],
                        stroke,
                    );
                }
            }
            Appearance::Dark | Appearance::DarkGreen => {
                // Two circular arcs meet at the tips, forming a full, balanced
                // crescent instead of the previous narrow half-ellipse.
                painter.add(egui::Shape::closed_line(moon_outline(center), stroke));
            }
        }
        if self.appearance != before {
            if let Err(error) = self.appearance.save() {
                self.notices
                    .push((true, format!("Display settings: {error:#}")));
            }
            self.appearance.apply(ui.ctx());
            self.applied_appearance = self.appearance.resolved(ui.ctx().system_theme());
            ui.ctx().request_repaint();
        }
    }

    fn heading(ui: &mut egui::Ui, title: &str, subtitle: &str) {
        ui.label(
            R::new(t(title))
                .size(34.0)
                .family(egui::FontFamily::Name("Display".into())),
        );
        ui.add_space(3.0);
        ui.label(R::new(t(subtitle)).color(palette().muted));
        ui.add_space(20.0);
    }

    fn apps_view(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        Self::heading(
            ui,
            t("A home for everything you create."),
            t("Discover, install and keep your Craft apps up to date."),
        );
        egui::Frame::new()
            .fill(palette().brand)
            .corner_radius(14)
            .inner_margin(22.0)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(
                            R::new(t("THE CRAFT COLLECTION"))
                                .size(10.0)
                                .color(palette().brand_accent),
                        );
                        ui.label(
                            R::new(t("From first idea to final detail."))
                                .size(25.0)
                                .color(C::WHITE),
                        );
                        ui.label(
                            R::new(tf(
                                "{count} apps · photography, design, video, audio and documents",
                                &[(
                                    "count",
                                    &self
                                        .snapshot
                                        .as_ref()
                                        .map_or(0, |s| s.apps.len())
                                        .to_string(),
                                )],
                            ))
                            .color(palette().brand_muted),
                        );
                    });
                });
            });
        ui.add_space(20.0);
        let mut cats = vec!["All".to_string()];
        if let Some(s) = &self.snapshot {
            for category in s.apps.iter().flat_map(|a| a.category.split(',')) {
                if !cats.iter().any(|c| c == category) {
                    cats.push(category.to_owned());
                }
            }
        }
        ui.horizontal_wrapped(|ui| {
            for cat in cats {
                if ui
                    .selectable_label(self.category == cat, R::new(t(&cat)).size(13.0))
                    .clicked()
                {
                    self.category = cat;
                }
            }
        });
        ui.horizontal(|ui| {
            ui.checkbox(&mut self.installed_only, t("Installed only"));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(
                    R::new(t("Official packages · choose your version and format"))
                        .small()
                        .color(palette().muted),
                );
            });
        });
        ui.add_space(12.0);
        let apps: Vec<_> = self
            .snapshot
            .as_ref()
            .map(|s| {
                s.apps
                    .iter()
                    .filter(|a| app_matches(a, &self.category, self.installed_only, &self.query))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        ui.horizontal(|ui| {
            let total = self.snapshot.as_ref().map_or(0, |s| s.apps.len());
            ui.label(
                R::new(tf(
                    "Showing {count} of {total} apps",
                    &[
                        ("count", &apps.len().to_string()),
                        ("total", &total.to_string()),
                    ],
                ))
                .small()
                .color(palette().muted),
            );
            if (self.installed_only || self.category != "All" || !self.query.is_empty())
                && ui.small_button(t("Show all apps")).clicked()
            {
                self.installed_only = false;
                self.category = "All".into();
                self.query.clear();
            }
        });
        ui.add_space(8.0);
        if apps.is_empty() {
            self.empty(
                ui,
                t("No apps in this selection."),
                t("Change the filter or check the catalog again."),
            );
            return;
        }
        let cols = ((ui.available_width() / 300.0) as usize).clamp(1, 3);
        for row in apps.chunks(cols) {
            ui.columns(cols, |columns| {
                for (column, app) in columns.iter_mut().zip(row) {
                    self.app_card(column, app, ctx);
                }
            });
            ui.add_space(8.0);
        }
    }

    fn icon(&mut self, ui: &mut egui::Ui, app: &AppState, size: f32) {
        if let Some(path) = &app.icon_path {
            if path.ends_with(".svg") {
                if !self.svg_icons.contains_key(path)
                    && let Ok(bytes) = std::fs::read(path)
                    && bytes.len() < 2_000_000
                {
                    self.svg_icons.insert(path.clone(), bytes.into());
                }
                if let Some(bytes) = self.svg_icons.get(path) {
                    ui.add(
                        egui::Image::from_bytes(format!("bytes://{path}"), bytes.clone())
                            .fit_to_exact_size(egui::vec2(size, size)),
                    );
                    return;
                }
            }
            if !self.icons.contains_key(path)
                && let Ok(img) = image::open(path)
            {
                let rgba = img.to_rgba8();
                let image = egui::ColorImage::from_rgba_unmultiplied(
                    [rgba.width() as usize, rgba.height() as usize],
                    rgba.as_raw(),
                );
                self.icons.insert(
                    path.clone(),
                    ui.ctx().load_texture(path, image, Default::default()),
                );
            }
            if let Some(texture) = self.icons.get(path) {
                ui.image((texture.id(), egui::vec2(size, size)));
                return;
            }
        }
        let (rect, _) = ui.allocate_exact_size(egui::vec2(size, size), egui::Sense::hover());
        ui.painter().rect_filled(rect, 12, palette().brand);
        ui.painter().text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            app.name.chars().take(2).collect::<String>(),
            egui::FontId::proportional(size * 0.37),
            palette().brand_accent,
        );
    }

    fn app_card(&mut self, ui: &mut egui::Ui, app: &AppState, ctx: &egui::Context) {
        egui::Frame::new()
            .fill(palette().surface)
            .stroke(Stroke::new(1.0_f32, palette().line))
            .corner_radius(12)
            .inner_margin(18.0)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.set_min_height(263.0);
                ui.horizontal(|ui| {
                    self.icon(ui, app, 49.0);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        chip(
                            ui,
                            app.category.split(',').next().unwrap_or_default(),
                            palette().muted,
                        );
                    });
                });
                ui.add_space(10.0);
                ui.label(
                    R::new(&app.name)
                        .size(23.0)
                        .family(egui::FontFamily::Name("Display".into())),
                );
                ui.allocate_ui(egui::vec2(ui.available_width(), 45.0), |ui| {
                    ui.label(
                        R::new(t(&app.description))
                            .color(palette().muted)
                            .size(14.0),
                    );
                });
                let installed = app.installations.first();
                if let Some(i) = installed {
                    ui.label(
                        R::new(format!(
                            "●  {}  ·  {}",
                            i.version.as_deref().unwrap_or(t("Unknown version")),
                            i.format
                        ))
                        .size(12.0)
                        .color(palette().accent),
                    );
                } else {
                    ui.label(R::new(platforms(app)).small().color(palette().muted));
                }
                if let Some(release) = visible_latest(app, self.prerelease) {
                    ui.label(
                        R::new(release_label::latest(release))
                            .small()
                            .color(palette().muted),
                    );
                }
                if let Some(e) = &app.error {
                    ui.label(
                        R::new(t("Online data unavailable"))
                            .small()
                            .color(palette().warning),
                    )
                    .on_hover_text(e);
                }
                ui.add_space(5.0);
                ui.horizontal(|ui| {
                    if let Some(i) = installed {
                        if ui
                            .add_enabled(
                                !self.busy,
                                egui::Button::new(t("Open")).fill(palette().soft),
                            )
                            .clicked()
                        {
                            self.start(Task::Launch(app.id.clone(), i.path.clone()), ctx);
                        }
                    } else if source_setup_available(app) {
                        if ui
                            .add_enabled(!self.busy, primary("Open setup terminal"))
                            .clicked()
                        {
                            self.start(Task::OpenSourceSetup(app.id.clone()), ctx);
                        }
                    } else if ui
                        .add_enabled(
                            !self.busy,
                            primary(
                                if app.releases.iter().flat_map(|r| &r.assets).any(|a| {
                                    a.compatible
                                        && backend::supported_formats().contains(&a.format.as_str())
                                }) {
                                    "Install"
                                } else {
                                    "View releases"
                                },
                            ),
                        )
                        .clicked()
                    {
                        self.selected = Some(app.id.clone());
                    }
                    if ui.button(t("Details ↗")).clicked() {
                        self.selected = Some(app.id.clone());
                    }
                });
                if self.update_items().iter().any(|u| u.0 == app.id) {
                    ui.label(
                        R::new(t("↑  Update available"))
                            .small()
                            .color(palette().accent),
                    );
                }
            });
    }

    fn updates_view(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let items = self.update_items();
        Self::heading(
            ui,
            t("Fresh updates. Ready to create."),
            t("Compare local versions with compatible packages published on GitHub."),
        );
        ui.horizontal(|ui| {
            self.prerelease_toggle(ui, ctx);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add_enabled(!self.busy && !items.is_empty(), primary(t("Update all")))
                    .clicked()
                {
                    self.confirm = Some((
                        tf(
                            "Update {count} installations in their current format?",
                            &[("count", &items.len().to_string())],
                        ),
                        Task::UpdateAll(
                            items
                                .iter()
                                .map(|x| (x.0.clone(), x.1.clone(), x.2.clone()))
                                .collect(),
                        ),
                    ));
                }
            });
        });
        ui.add_space(16.0);
        if items.is_empty() {
            self.empty(
                ui,
                if self.snapshot.as_ref().is_none_or(catalog_incomplete) {
                    t("Update status is incomplete.")
                } else {
                    t("No compatible updates detected.")
                },
                t("An unknown local version is not automatically considered up to date."),
            );
        }
        for (id, tag, asset, current, format) in items {
            let app = self
                .snapshot
                .as_ref()
                .and_then(|s| s.apps.iter().find(|a| a.id == id))
                .cloned();
            if let Some(app) = app {
                egui::Frame::new()
                    .fill(palette().surface)
                    .stroke(Stroke::new(1.0_f32, palette().line))
                    .corner_radius(12)
                    .inner_margin(20.0)
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            self.icon(ui, &app, 52.0);
                            ui.vertical(|ui| {
                                ui.label(R::new(&app.name).size(22.0).strong());
                                ui.label(
                                    R::new(format!("{current}   →   {tag}     ·     {format}"))
                                        .color(palette().muted),
                                );
                            });
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui.add_enabled(!self.busy, primary(t("Update"))).clicked() {
                                        self.confirm = Some((
                                            tf(
                                                "Update {app} to {version} ({format})?",
                                                &[
                                                    ("app", &app.name),
                                                    ("version", &tag),
                                                    ("format", &format),
                                                ],
                                            ),
                                            Task::Install(id.clone(), tag.clone(), asset.clone()),
                                        ));
                                    }
                                    if ui.button(t("What's new")).clicked() {
                                        self.selected = Some(app.id.clone());
                                    }
                                    if ui
                                        .add_enabled(
                                            !self.busy && format == "appimage",
                                            egui::Button::new(t("Install separately")),
                                        )
                                        .clicked()
                                        && let Some(release) =
                                            app.releases.iter().find(|r| r.tag == tag)
                                        && let Some(asset) =
                                            release.assets.iter().find(|a| a.name == asset)
                                    {
                                        self.install_dialog = Some(InstallDialog {
                                            app: app.clone(),
                                            tag: tag.clone(),
                                            asset: asset.clone(),
                                            options: backend::InstallOptions {
                                                mode: backend::InstallMode::Parallel,
                                                copy_from: app
                                                    .installations
                                                    .iter()
                                                    .find(|i| {
                                                        i.scope != "version"
                                                            && i.format == "appimage"
                                                    })
                                                    .map(|i| i.path.clone()),
                                                copy_plugins: false,
                                            },
                                        });
                                    }
                                },
                            );
                        });
                    });
                ui.add_space(10.0);
            }
        }
        ui.add_space(22.0);
        ui.label(
            R::new(t("Published releases · all apps"))
                .size(21.0)
                .strong(),
        );
        ui.label(R::new(t("Repository commits and tags without a published release are not installable updates.")).small().color(palette().muted));
        ui.add_space(10.0);
        if let Some(snapshot) = &self.snapshot {
            for app in &snapshot.apps {
                let latest = visible_latest(app, self.prerelease);
                ui.horizontal_wrapped(|ui| {
                    ui.label(R::new(&app.name).strong());
                    if let Some(release) = latest {
                        ui.label(format!(
                            "{} · {}",
                            release.tag,
                            release_label::date(&release.published_at)
                        ));
                    } else {
                        ui.label(t("No published release"));
                    }
                    ui.label(
                        R::new(release_status(app, self.prerelease))
                            .small()
                            .color(palette().muted),
                    );
                    if ui.small_button(t("Details ↗")).clicked() {
                        self.selected = Some(app.id.clone());
                    }
                    ui.hyperlink_to(
                        t("GitHub releases ↗"),
                        format!("https://github.com/storytold/{}/releases", app.id),
                    );
                });
                if let Some(error) = &app.error {
                    ui.label(
                        R::new(t("Cached data · online check failed"))
                            .small()
                            .color(palette().warning),
                    )
                    .on_hover_text(error);
                }
                ui.add_space(4.0);
            }
        }
        ui.add_space(22.0);
        ui.label(R::new(t("Local inventory")).size(21.0).strong());
        ui.add_space(10.0);
        if let Some(s) = &self.snapshot {
            for app in &s.apps {
                for i in &app.installations {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(R::new(&app.name).strong());
                        chip(ui, &i.format, palette().muted);
                        ui.label(i.version.as_deref().unwrap_or(t("Unknown version")));
                        ui.label(R::new(scope_name(&i.scope)).small().color(palette().muted));
                    });
                }
            }
        }
        ui.add_space(18.0);
        if ui
            .add_enabled(!self.busy, egui::Button::new(t("Scan this computer again")))
            .clicked()
        {
            self.start(Task::Scan, ctx);
        }
        if let Some(s) = &self.snapshot {
            ui.add_space(12.0);
            for warning in &s.warnings {
                ui.label(
                    R::new(t("Check warning · hover for details"))
                        .small()
                        .color(palette().warning),
                )
                .on_hover_text(warning);
            }
        }
    }

    fn fonts_view(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        Self::heading(
            ui,
            t("Give your idea some character."),
            t("Google Fonts, installed for your user and available in desktop apps."),
        );
        if !self.font_loaded && self.fonts.is_empty() && !self.busy {
            self.font_loaded = true;
            self.start(Task::FontRefresh, ctx);
        }
        let mut cats: Vec<_> = self.fonts.iter().map(|f| f.category.clone()).collect();
        cats.sort();
        cats.dedup();
        ui.horizontal_wrapped(|ui| {
            chip(
                ui,
                &tf(
                    "{count} families",
                    &[("count", &self.fonts.len().to_string())],
                ),
                palette().accent,
            );
            ui.checkbox(&mut self.font_installed_only, t("Installed by Hub"));
            egui::ComboBox::from_id_salt("font-category")
                .selected_text(t(&self.font_category))
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.font_category, "All".into(), t("All categories"));
                    for cat in cats {
                        ui.selectable_value(&mut self.font_category, cat.clone(), t(&cat));
                    }
                });
            ui.label(
                R::new(t("Original fonts + their licenses"))
                    .small()
                    .color(palette().muted),
            );
        });
        ui.add_space(16.0);
        let fonts: Vec<_> = self
            .fonts
            .iter()
            .filter(|f| {
                (!self.font_installed_only || f.installed)
                    && (self.font_category == "All" || self.font_category == f.category)
                    && matches_query(&format!("{} {}", f.name, f.id), &self.query)
            })
            .take(self.font_limit)
            .cloned()
            .collect();
        if fonts.is_empty() {
            self.empty(
                ui,
                t("No font families to display yet."),
                t("Use ‘Check now’ to load the catalog or change your search."),
            );
        }
        let cols = ((ui.available_width() / 310.0) as usize).clamp(1, 3);
        for row in fonts.chunks(cols) {
            ui.columns(cols, |columns| {
                for (col, font) in columns.iter_mut().zip(row) {
                    egui::Frame::new()
                        .fill(palette().surface)
                        .corner_radius(12)
                        .stroke(Stroke::new(1.0_f32, palette().line))
                        .inner_margin(20.0)
                        .show(col, |ui| {
                            ui.set_width(ui.available_width());
                            ui.set_min_height(213.0);
                            ui.label(R::new(&font.name).size(20.0).strong());
                            ui.label(
                                R::new(format!("{}  ·  {}", t(&font.category), font.license))
                                    .small()
                                    .color(palette().muted),
                            );
                            ui.add_space(8.0);
                            let family = self.preview(font, ctx);
                            // Symbol/math fonts have huge or odd metrics: keep every sample on
                            // one clipped line inside a fixed-height block so cards stay aligned.
                            let (rect, _) = ui.allocate_exact_size(
                                egui::vec2(ui.available_width(), 84.0),
                                egui::Sense::hover(),
                            );
                            let mut sample = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                            sample.set_clip_rect(rect.intersect(ui.clip_rect()));
                            sample.add(
                                egui::Label::new(
                                    R::new(t("Aa Bb Cc")).size(36.0).family(family.clone()),
                                )
                                .truncate(),
                            );
                            sample.add(
                                egui::Label::new(
                                    R::new(t("Ideas taking shape.")).family(family).size(15.0),
                                )
                                .truncate(),
                            );
                            if !self.font_previews.contains_key(&font.id) {
                                ui.label(
                                    R::new(t("Temporary sample in the interface font"))
                                        .size(10.0)
                                        .color(palette().muted),
                                );
                            }
                            ui.add_space(8.0);
                            ui.horizontal(|ui| {
                                if font.installed {
                                    if ui
                                        .add_enabled(!self.busy, egui::Button::new(t("Remove")))
                                        .clicked()
                                    {
                                        self.confirm = Some((
                                            tf("Remove the {family} family installed by Craft Hub?", &[("family", &font.name)]),
                                            Task::FontUninstall(font.id.clone()),
                                        ));
                                    }
                                } else if ui
                                    .add_enabled(!self.busy, primary(t("Install family")))
                                    .clicked()
                                {
                                    self.start(Task::FontInstall(font.id.clone()), ctx);
                                }
                                if ui
                                    .add_enabled(!self.busy, egui::Button::new(t("Preview font")))
                                    .clicked()
                                {
                                    self.font_preview_dialog =
                                        Some((font.id.clone(), font.name.clone()));
                                    if self.font_sample.is_empty() {
                                        self.font_sample = t("Ideas taking shape.").into();
                                    }
                                    if !self.font_previews.contains_key(&font.id) {
                                        self.font_preview_attempts.insert(font.id.clone());
                                        self.start(Task::FontPreview(font.id.clone()), ctx);
                                    }
                                }
                                if font.installed {
                                    ui.label(R::new(t("Installed")).small().color(palette().muted));
                                }
                            });
                            self.queue_lazy_font_preview(&font.id, ctx);
                        });
                }
            });
            ui.add_space(8.0);
        }
        if fonts.len() >= self.font_limit && ui.button(t("More families")).clicked() {
            self.font_limit += 36;
        }
    }

    fn preview(&mut self, font: &FontFamily, ctx: &egui::Context) -> egui::FontFamily {
        if !self.font_previews.contains_key(&font.id) {
            if !font.installed {
                return egui::FontFamily::Proportional;
            }
            let path = self
                .font_service
                .as_ref()
                .and_then(|f| f.preview_path(&font.id));
            if let Some(path) = path {
                self.load_preview(&font.id, &path, ctx);
            }
            return egui::FontFamily::Proportional;
        }
        active_font(ctx, self.font_previews.get(&font.id).map(String::as_str))
    }

    /// Queues one displayed family at a time. `fetch_preview` first reuses the
    /// verified local preview cache, so a network request is only a cache miss.
    fn queue_lazy_font_preview(&mut self, id: &str, ctx: &egui::Context) {
        if should_queue_lazy_preview(
            self.screenshot.is_some(),
            self.busy || self.lazy_preview.is_some(),
            self.font_previews.contains_key(id),
            self.font_preview_attempts.contains(id),
        ) {
            self.font_preview_attempts.insert(id.into());
            let (tx, rx) = mpsc::channel();
            self.lazy_preview = Some(rx);
            let (id, ctx) = (id.to_owned(), ctx.clone());
            std::thread::spawn(move || {
                let service = Fonts::new().ok();
                let path = service.as_ref().and_then(|f| f.fetch_preview(&id).ok());
                // Names of families missing from Google's bulk feed come from their METADATA.pb.
                let resolved = service.as_ref().and_then(|f| f.metadata(&id).ok());
                let _ = tx.send((id, path, resolved));
                ctx.request_repaint();
            });
        }
    }

    fn load_preview(&mut self, id: &str, path: &std::path::Path, ctx: &egui::Context) {
        if let Ok(bytes) = std::fs::read(path)
            && bytes.len() < 20_000_000
        {
            let name = format!("preview-{id}");
            self.font_defs
                .font_data
                .insert(name.clone(), egui::FontData::from_owned(bytes).into());
            self.font_defs.families.insert(
                egui::FontFamily::Name(name.clone().into()),
                vec![name.clone(), "Outfit".into()],
            );
            self.font_previews.insert(id.into(), name);
            ctx.set_fonts(self.font_defs.clone());
            ctx.request_repaint();
        }
    }

    fn mcp_view(&mut self, ui: &mut egui::Ui, _ctx: &egui::Context) {
        Self::heading(
            ui,
            t("Your tools. Your agent's tools."),
            t("Connect Craft CLIs to your AI clients through MCP."),
        );
        ui.label(
            R::new(t(
                "Connections use local stdio processes. Restart the selected client after changes.",
            ))
            .color(palette().muted),
        );
        ui.add_space(12.0);
        let previous = self.integration_client;
        ui.horizontal_wrapped(|ui| {
            ui.label(t("MCP client"));
            for client in integrations::Client::ALL
                .into_iter()
                .filter(|c| c.visible())
            {
                ui.selectable_value(&mut self.integration_client, client, client.label());
            }
        });
        if previous != self.integration_client
            && let Some(snapshot) = &self.snapshot
        {
            self.integration_cache = integrations::status_for(self.integration_client, snapshot);
        }
        let client = self.integration_client;
        ui.label(R::new(t("Desktop, CLI and IDE variants share settings where supported. Project settings may override them.")).small().color(palette().muted));
        if let Ok(path) = client.path() {
            ui.label(
                R::new(path.display().to_string())
                    .small()
                    .color(palette().muted),
            );
        }
        ui.add_space(20.0);
        if self.snapshot.is_none() {
            ui.spinner();
            return;
        }
        for entry in self.integration_cache.clone() {
            if !matches_query(&entry.name, &self.query) {
                continue;
            }
            egui::Frame::new()
                .fill(palette().surface)
                .corner_radius(10)
                .stroke(Stroke::new(1.0_f32, palette().line))
                .inner_margin(18.0)
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(R::new(&entry.name).size(20.0).strong());
                    ui.label(
                        R::new(t(if entry.connected {
                            "Configured. Restart the client after changes."
                        } else if entry.available {
                            "MCP support will be verified when connecting."
                        } else {
                            "Client or MCP CLI unavailable; hover for details."
                        }))
                        .small()
                        .color(palette().muted),
                    )
                    .on_hover_text(&entry.detail);
                    ui.horizontal_wrapped(|ui| {
                        let action = if entry.connected {
                            t("Reconnect")
                        } else {
                            t("Connect")
                        };
                        if ui
                            .add_enabled(!self.busy && entry.available, primary(action))
                            .clicked()
                        {
                            self.confirm = Some((
                                tf(
                                    "Configure {app} in {client}? A scoped backup will be created.",
                                    &[("app", &entry.name), ("client", client.label())],
                                ),
                                Task::Connect(client, entry.id.clone()),
                            ));
                        }
                        // Keep removal available for a stale/missing CLI too. The
                        // backend refuses unrelated entries and no-ops if absent.
                        if ui
                            .add_enabled(!self.busy, egui::Button::new(t("Disconnect")))
                            .clicked()
                        {
                            self.confirm = Some((
                                tf(
                                    "Disconnect {app} from {client}?",
                                    &[("app", &entry.name), ("client", client.label())],
                                ),
                                Task::Disconnect(client, entry.id.clone()),
                            ));
                        }
                        if entry.connected {
                            chip(ui, "Connected", palette().accent);
                        }
                    });
                });
            ui.add_space(8.0);
        }
    }

    fn detail(&mut self, ctx: &egui::Context) {
        let Some(id) = self.selected.clone() else {
            self.history_selection = None;
            return;
        };
        if !self.busy && self.screenshot.is_none() && self.history_selection.as_ref() != Some(&id) {
            self.load_history(&id, ctx);
        }
        let Some(app) = self
            .snapshot
            .as_ref()
            .and_then(|s| s.apps.iter().find(|a| a.id == id))
            .cloned()
        else {
            return;
        };
        let mut open = true;
        egui::Window::new(tf("{app} · releases and installations", &[("app", &app.name)])).id(egui::Id::new("details"))
            .open(&mut open).default_width(850.0).default_height(720.0).max_width(950.0).max_height(ctx.screen_rect().height()-95.0).anchor(egui::Align2::CENTER_CENTER,[0.0,0.0])
            .show(ctx,|ui|{egui::ScrollArea::vertical().max_height(ctx.screen_rect().height()-170.0).show(ui,|ui|{
                ui.horizontal(|ui|{self.icon(ui,&app,64.0);ui.vertical(|ui|{ui.label(R::new(&app.name).size(30.0).strong());ui.label(t(&app.description));});});
                ui.add_space(10.0);ui.label(R::new(t(&app.maturity)).color(palette().muted));
                ui.hyperlink_to(t("Official repository ↗"),format!("https://github.com/storytold/{}",app.id));
                ui.add_space(14.0);
                if source_setup_available(&app) {
                    ui.label(R::new(t("ArtCraftX has no published Linux package yet. The terminal clones its public source and starts the official development launcher.")).color(palette().muted));
                    ui.label(R::new(t("The source launcher may download dependencies. Craft Hub does not install system packages automatically.")).small().color(palette().warning));
                    ui.horizontal_wrapped(|ui| {
                        if ui.button(t("Copy setup command")).clicked() {
                            match backend::source_setup_command(&app.id) {
                                Ok(command) => {
                                    ui.ctx().copy_text(command.into());
                                    self.notices.push((false, "Setup command copied. Paste it into a terminal to continue.".into()));
                                }
                                Err(error) => self.notices.push((true, format!("{error:#}"))),
                            }
                        }
                        if ui.add_enabled(!self.busy, primary(t("Open setup terminal"))).clicked() {
                            self.start(Task::OpenSourceSetup(app.id.clone()), ctx);
                        }
                    });
                    ui.add_space(16.0);ui.separator();ui.add_space(12.0);
                }
                if !app.installations.is_empty(){ui.label(R::new(t("Installed on this computer")).size(20.0).strong());}
                for i in &app.installations{
                    egui::Frame::new().fill(palette().bg).corner_radius(8).inner_margin(12.0).show(ui,|ui|{
                        ui.horizontal(|ui|{chip(ui,&i.format,palette().accent);ui.label(i.version.as_deref().unwrap_or(t("Unknown version")));ui.label(scope_name(&i.scope));
                            if ui.add_enabled(!self.busy, egui::Button::new(t("Open"))).clicked() { self.start(Task::Launch(app.id.clone(),i.path.clone()),ctx); }
                            if ui.add_enabled(!self.busy,egui::Button::new(t("Uninstall"))).clicked(){self.confirm=Some((tf("Uninstall {app} ({format}) from {path}? Documents and preferences are preserved.", &[("app", &app.name), ("format", &i.format), ("path", &i.path)]),Task::Uninstall(app.id.clone(),i.path.clone())));}
                        });ui.label(R::new(&i.path).small().color(palette().muted));
                    });
                }
                ui.add_space(16.0);ui.separator();ui.add_space(12.0);
                ui.horizontal_wrapped(|ui| {
                    self.prerelease_toggle(ui, ctx);
                    if ui.add_enabled(!self.busy, egui::Button::new(t("Refresh release history"))).clicked() { self.load_history(&id, ctx); }
                    if self.history_loading { ui.spinner(); ui.label(t("Loading release history…")); }
                });
                ui.label(R::new(t("History loads only for this app. Cached releases remain available if the check fails.")).small().color(palette().muted));
                if let Some(error) = &self.history_error {
                    ui.label(R::new(t("History check failed; showing cached releases.")).color(palette().warning)).on_hover_text(error);
                }
                ui.label(R::new(tf("Published releases ({count})", &[("count", &app.releases.iter().filter(|r| self.prerelease || !backend::is_prerelease(r)).count().to_string())])).size(21.0).strong());
                ui.label(R::new(t("‘Published’ means a GitHub release, not guaranteed stability. Versions 0.x are still in development.")).small().color(palette().muted));
                if app.releases.is_empty(){ui.label(t("No cached releases. Check the catalog now."));}
                for (index,release) in app.releases.iter().filter(|r| self.prerelease || !backend::is_prerelease(r)).enumerate(){
                    egui::CollapsingHeader::new(format!("{}   ·   {}   ·   {}",release.tag,if release.prerelease{t("Prerelease")}else{t("Published")},release_label::date(&release.published_at)))
                        .id_salt((&app.id,&release.tag)).default_open(index==0).show(ui,|ui|{
                        if !release.notes.is_empty(){ui.collapsing(t("Release notes"),|ui|{ui.label(&release.notes);});}
                        ui.hyperlink_to(t("Release on GitHub ↗"),&release.url);
                        for asset in release.assets.iter().filter(|a|a.format!="other"){
                            ui.horizontal_wrapped(|ui|{
                                ui.label(R::new(format!("{} / {} / {}",asset.os,asset.arch,asset.format)).strong());
                                ui.label(R::new(if asset.size == 0 { t("Size unavailable").into() } else { format!("{:.1} MB",asset.size as f64 / 1_048_576.0) }).small().color(palette().muted));
                                if asset.compatible {
                                    let supported=backend::supported_formats().contains(&asset.format.to_lowercase().as_str());
                                    if ui.add_enabled(!self.busy&&supported,primary(t("Install this version"))).clicked(){
                                        self.install_dialog=Some(InstallDialog {
                                            app: app.clone(), tag: release.tag.clone(), asset: asset.clone(),
                                            options: backend::InstallOptions {
                                                mode: if asset.format == "appimage" && !app.installations.is_empty() { backend::InstallMode::Parallel } else { backend::InstallMode::Replace },
                                                copy_from: app.installations.iter().find(|i| i.format == "appimage" || i.format == "deb").map(|i| i.path.clone()),
                                                copy_plugins: false,
                                            }
                                        });
                                    }
                                    if !supported {ui.label(R::new(t("Install using this format's package manager")).small().color(palette().muted));}
                                }else{ui.label(R::new(t("Other system / architecture")).small().color(palette().muted));}
                                ui.hyperlink_to(t("Package ↗"),&asset.url);
                            });ui.label(R::new(&asset.name).size(11.0).color(palette().muted));ui.add_space(4.0);
                        }
                    });
                }
            });});
        if !open {
            self.selected = None;
            self.history_selection = None;
        }
    }

    fn load_history(&mut self, id: &str, ctx: &egui::Context) {
        self.history_selection = Some(id.into());
        self.history_error = None;
        self.history_loading = true;
        self.start(Task::History(id.into()), ctx);
    }

    fn prerelease_toggle(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        if ui
            .add_enabled(
                !self.busy,
                egui::Checkbox::new(&mut self.prerelease, t("Include prereleases")),
            )
            .changed()
        {
            self.start(Task::Refresh, ctx);
        }
    }

    fn confirmation(&mut self, ctx: &egui::Context) {
        let Some((question, task)) = self.confirm.clone() else {
            return;
        };
        egui::Modal::new(egui::Id::new("confirm-action")).show(ctx, |ui| {
            ui.set_width(460.0);
            ui.label(R::new(t("Confirm action")).size(24.0).strong());
            ui.add_space(10.0);
            ui.label(question);
            ui.add_space(16.0);
            ui.horizontal(|ui| {
                if ui.add_enabled(!self.busy, primary(t("Continue"))).clicked() {
                    self.confirm = None;
                    self.start(task, ctx);
                }
                if ui.button(t("Cancel")).clicked() {
                    self.confirm = None;
                }
            });
        });
    }

    fn installation_options(&mut self, ctx: &egui::Context) {
        let Some(mut dialog) = self.install_dialog.take() else {
            return;
        };
        let mut keep = true;
        let mut install = false;
        egui::Modal::new(egui::Id::new("installation-options")).show(ctx, |ui| {
            ui.set_width(560.0);
            ui.label(R::new(tf("Install {app} {version}", &[("app", &dialog.app.name), ("version", &dialog.tag)])).size(24.0).strong());
            ui.label(&dialog.asset.name);
            ui.separator();
            ui.add_enabled_ui(dialog.asset.format == "appimage", |ui| {
                ui.radio_value(&mut dialog.options.mode, backend::InstallMode::Parallel, t("Install as a separate version"));
            });
            ui.radio_value(&mut dialog.options.mode, backend::InstallMode::Replace, t("Replace the primary installation"));
            if dialog.options.mode == backend::InstallMode::Parallel {
                ui.label(t("Keeps other versions installed. Separate versions are excluded from Update all."));
                ui.add_space(8.0);
                ui.label(R::new(t("Settings and plugins")).strong());
                egui::ComboBox::from_id_salt("profile-source")
                    .width(500.0)
                    .selected_text(dialog.options.copy_from.as_ref().and_then(|p| dialog.app.installations.iter().find(|i| &i.path == p)).map(|i| format!("{} · {} · {}", t("Copy from"), i.version.as_deref().unwrap_or(t("Unknown version")), scope_name(&i.scope))).unwrap_or_else(|| t("Start with a clean profile").into()))
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut dialog.options.copy_from, None, t("Start with a clean profile"));
                        for i in dialog.app.installations.iter().filter(|i| i.format == "appimage" || i.format == "deb") {
                            ui.selectable_value(&mut dialog.options.copy_from, Some(i.path.clone()), format!("{} · {} · {}", dialog.app.name, i.version.as_deref().unwrap_or(t("Unknown version")), scope_name(&i.scope))).on_hover_text(&i.path);
                        }
                    });
                ui.add_enabled_ui(dialog.options.copy_from.is_some(), |ui| {
                    ui.checkbox(&mut dialog.options.copy_plugins, t("Also copy plugins and extensions"));
                });
                ui.label(t("Copies recognized app folders from XDG config, data and state. The source remains unchanged. Close the source app before copying."));
                ui.label(R::new(t("Older versions may not understand newer settings or plugins. External plugin locations and non-XDG settings are not migrated; this profile is not a sandbox.")).small().color(palette().muted));
                ui.label(t("Removing a separate version retains its profile. Reinstalling the same version reuses that profile."));
            } else {
                ui.label(t("Replaces the primary executable, with a backup. Existing settings remain in place. Choosing an older release is a downgrade."));
                if dialog.asset.format == "deb" { ui.label(t("DEB packages cannot coexist under the same package name. Choose AppImage for a separate version.")); }
            }
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                if ui.add_enabled(!self.busy, primary(t("Install"))).clicked() { install = true; keep = false; }
                if ui.button(t("Cancel")).clicked() { keep = false; }
            });
        });
        if install {
            if dialog.options.mode == backend::InstallMode::Replace {
                dialog.options.copy_from = None;
                dialog.options.copy_plugins = false;
            }
            self.start(
                Task::InstallConfigured(
                    dialog.app.id,
                    dialog.tag,
                    dialog.asset.name,
                    dialog.options,
                ),
                ctx,
            );
        } else if keep {
            self.install_dialog = Some(dialog);
        }
    }

    fn empty(&self, ui: &mut egui::Ui, title: &str, body: &str) {
        egui::Frame::new()
            .fill(palette().soft)
            .corner_radius(12)
            .inner_margin(30.0)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(R::new(t(title)).size(22.0).strong());
                ui.label(R::new(t(body)).color(palette().muted));
            });
    }
}

impl eframe::App for Hub {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        i18n::set_current(Language::from_pref(&self.language_preference));
        let resolved = self.appearance.resolved(ctx.system_theme());
        if resolved != self.applied_appearance {
            self.appearance.apply(ctx);
            self.applied_appearance = resolved;
        }
        self.pump(ctx);
        if let Some(tray) = &mut self.tray
            && tray.tick(ctx, self.busy)
        {
            self.about = Some(AboutTab::About);
        }
        let quitting = self.tray.as_ref().is_some_and(|tray| tray.quitting);
        self.github.update(ctx);
        if !self.busy && self.github.refresh_catalog && !quitting {
            self.github.refresh_catalog = false;
            if self.schedule.interval != Interval::Disabled {
                self.start(Task::Refresh, ctx);
            }
        }
        if !quitting && !self.busy && self.screenshot.is_none() && self.schedule.due(Instant::now())
        {
            self.start(Task::Refresh, ctx);
        }
        ctx.request_repaint_after(Duration::from_secs(30));
        if self.screenshot.is_some() {
            if !self.busy
                && let Some(id) = self.screenshot_preview.take()
            {
                self.start(Task::FontPreview(id), ctx);
            }
            if !self.busy
                && !self.screenshot_requested
                && self.started.elapsed() > Duration::from_secs(12)
            {
                ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::UserData::default()));
                self.screenshot_requested = true;
            }
            let events = ctx.input(|i| i.events.clone());
            for event in events {
                if let egui::Event::Screenshot { image, .. } = event
                    && let Some(path) = &self.screenshot
                {
                    let rgba: Vec<u8> = image.pixels.iter().flat_map(|p| p.to_array()).collect();
                    if let Err(e) = image::save_buffer(
                        path,
                        &rgba,
                        image.width() as u32,
                        image.height() as u32,
                        image::ColorType::Rgba8,
                    ) {
                        eprintln!("Screenshot: {e}");
                    }
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
            ctx.request_repaint_after(Duration::from_millis(200));
        }
        self.sidebar(ctx);
        egui::TopBottomPanel::bottom("activity")
            .frame(
                egui::Frame::new()
                    .fill(palette().surface)
                    .inner_margin(egui::Margin::symmetric(24, 10)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if self.busy {
                        ui.spinner();
                        ui.label(
                            R::new(t(if quitting {
                                "Finishing the current operation before quitting…"
                            } else {
                                "Working…"
                            }))
                            .small(),
                        )
                        .on_hover_text(&self.progress);
                    } else if let Some((err, message)) = self.notices.last() {
                        ui.label(R::new(if *err { "!" } else { "●" }).color(if *err {
                            palette().error
                        } else {
                            palette().accent
                        }));
                        let label = if i18n::has_key(message) {
                            t(message)
                        } else if *err {
                            t("Operation failed. Hover for details.")
                        } else {
                            t("Operation completed. Hover for details.")
                        };
                        ui.add(egui::Label::new(R::new(label).small()).truncate())
                            .on_hover_text(message);
                    } else {
                        ui.label(
                            R::new(t("Ready. Nothing is installed without your request."))
                                .small()
                                .color(palette().muted),
                        );
                    }
                });
            });
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(palette().bg).inner_margin(28.0))
            .show(ctx, |ui| {
                self.toolbar(ui, ctx);
                egui::ScrollArea::vertical()
                    .id_salt(format!("page-{}", self.tab as u8))
                    .auto_shrink([false, false])
                    .show(ui, |ui| match self.tab {
                        Tab::Apps => self.apps_view(ui, ctx),
                        Tab::Updates => self.updates_view(ui, ctx),
                        Tab::Fonts => self.fonts_view(ui, ctx),
                        Tab::Mcp => self.mcp_view(ui, ctx),
                    });
            });
        self.detail(ctx);
        if let Some((id, name)) = self.font_preview_dialog.clone() {
            let mut open = true;
            egui::Window::new(tf("Font preview: {family}", &[("family", &name)]))
                .id(egui::Id::new("font-preview-dialog"))
                .open(&mut open)
                .default_width(520.0)
                .show(ctx, |ui| {
                    if self.font_previews.contains_key(&id) {
                        ui.label(t("Preview only. Installation is unchanged."));
                        ui.text_edit_singleline(&mut self.font_sample);
                        ui.add_space(16.0);
                        ui.label(R::new(&self.font_sample).size(36.0).family(active_font(
                            ctx,
                            self.font_previews.get(&id).map(String::as_str),
                        )));
                    } else if self.busy {
                        ui.spinner();
                        ui.label(t("Loading font preview…"));
                    } else if ui.button(t("Retry preview")).clicked() {
                        self.start(Task::FontPreview(id.clone()), ctx);
                    }
                });
            if !open {
                self.font_preview_dialog = None;
            }
        }
        about_window(ctx, &mut self.about);
        let before = self.schedule.interval;
        let quit = settings::window(
            ctx,
            &mut self.settings_open,
            &mut self.schedule.interval,
            self.tray.as_ref().is_some_and(|tray| tray.available),
        );
        if before != self.schedule.interval {
            match self.schedule.interval.save() {
                Ok(()) => self.schedule.restart(Instant::now()),
                Err(error) => {
                    self.schedule.interval = before;
                    self.notices
                        .push((true, format!("Update-check settings: {error:#}")));
                }
            }
        }
        if quit {
            if let Some(tray) = &mut self.tray {
                tray.quit();
            } else {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            ctx.request_repaint();
        }
        self.installation_options(ctx);
        self.confirmation(ctx);
    }
}

/// Offline credits, following Craft's About / Contributors / Models layout.
/// Names and the model attribution were explicitly supplied by the project owner.
/// No contribution statistics are inferred without a verifiable source history.
fn about_window(ctx: &egui::Context, state: &mut Option<AboutTab>) {
    let Some(mut tab) = *state else {
        return;
    };
    let mut open = true;
    let mut close = false;
    egui::Window::new(t("About Craft Hub"))
        .id(egui::Id::new("about-craft-hub"))
        .open(&mut open)
        .collapsible(false)
        .resizable(false)
        .default_width(600.0)
        .anchor(egui::Align2::CENTER_CENTER, [0.0, -20.0])
        .show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.add(
                    egui::Image::new(egui::include_image!("../assets/craft-hub.svg"))
                        .fit_to_exact_size(egui::vec2(58.0, 58.0)),
                );
                ui.vertical(|ui| {
                    ui.label(
                        R::new("Craft Hub")
                            .size(30.0)
                            .strong()
                            .color(palette().accent),
                    );
                    ui.label(
                        R::new(tf(
                            "Version {version}",
                            &[("version", env!("CARGO_PKG_VERSION"))],
                        ))
                        .color(palette().muted),
                    );
                });
            });
            ui.add_space(12.0);
            ui.horizontal_wrapped(|ui| {
                ui.selectable_value(&mut tab, AboutTab::About, t("About"));
                ui.selectable_value(&mut tab, AboutTab::Contributors, t("Contributors"));
                ui.selectable_value(&mut tab, AboutTab::Models, t("Models"));
            });
            ui.separator();
            egui::ScrollArea::vertical()
                .id_salt(("about-content", tab as u8))
                .max_height(300.0)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.add_space(12.0);
                    about_content(ui, tab);
                });
            ui.separator();
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                close = ui.button(t("Close")).clicked();
                ui.label(
                    R::new(t("Credits included with this build."))
                        .small()
                        .color(palette().muted),
                );
            });
        });
    if ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
        close = true;
    }
    *state = if open && !close { Some(tab) } else { None };
}

fn about_content(ui: &mut egui::Ui, tab: AboutTab) {
    match tab {
        AboutTab::About => {
            ui.label(
                R::new(t("Your creative tools, in one place."))
                    .size(22.0)
                    .strong(),
            );
            ui.label(t("A free, open-source desktop manager for Craft apps, updates, Google Fonts and local MCP connections. Built in Rust with egui/eframe."));
            ui.add_space(8.0);
            ui.label(
                R::new(t(
                    "An independent project. Not an official ArtCraft or Adobe product.",
                ))
                .small()
                .color(palette().muted),
            );
            ui.add_space(12.0);
            ui.hyperlink_to(
                t("Project maintainer on GitHub ↗"),
                "https://github.com/smcstylus",
            );
            ui.hyperlink_to(
                t("storytold projects ↗"),
                "https://github.com/orgs/storytold/repositories?type=all",
            );
            ui.add_space(12.0);
            ui.label(t("MIT License · Copyright © 2026 Craft Hub contributors"));
            ui.collapsing(t("Licenses and acknowledgements"), |ui| {
                ui.label(t("Craft Hub: MIT. Interface font: Outfit, SIL Open Font License 1.1. Craft app icons and dependencies retain their respective licenses."));
                ui.collapsing(t("Craft Hub license (original English text)"), |ui| {
                    ui.label(include_str!("../LICENSE"));
                });
                ui.collapsing(t("Third-party notices (original English text)"), |ui| {
                    ui.label(include_str!("../NOTICE"));
                });
                ui.collapsing(t("Outfit font license (original English text)"), |ui| {
                    ui.label(include_str!("../assets/Outfit-OFL.txt"));
                });
            });
        }
        AboutTab::Contributors => {
            ui.label(
                R::new(t("Project author and maintainer"))
                    .size(22.0)
                    .strong(),
            );
            ui.add_space(8.0);
            egui::Frame::new()
                .fill(palette().bg)
                .corner_radius(10)
                .inner_margin(18.0)
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.label(
                        R::new("SMCstylus")
                            .size(24.0)
                            .strong()
                            .color(palette().accent),
                    );
                    ui.add_space(8.0);
                    egui::Grid::new("about-contributor")
                        .spacing([24.0, 10.0])
                        .show(ui, |ui| {
                            ui.label(R::new(t("Username")).color(palette().muted));
                            ui.hyperlink_to("@smcstylus", "https://github.com/smcstylus");
                            ui.end_row();
                            ui.label(R::new(t("Display name")).color(palette().muted));
                            ui.label("SMCstylus");
                            ui.end_row();
                            ui.label(R::new(t("Real name")).color(palette().muted));
                            ui.label("Mihai Calin Simion");
                            ui.end_row();
                        });
                    ui.add_space(8.0);
                    ui.hyperlink_to("github.com/smcstylus", "https://github.com/smcstylus");
                });
        }
        AboutTab::Models => {
            ui.label(R::new(t("AI development credits")).size(22.0).strong());
            ui.label(t("Model attribution supplied by the project maintainer."));
            ui.add_space(12.0);
            for model in ["OpenAI GPT-6 Astra", "Claude Sonnet 5.5"] {
                egui::Frame::new()
                    .fill(palette().bg)
                    .corner_radius(10)
                    .inner_margin(18.0)
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.label(R::new(model).size(24.0).strong().color(palette().accent));
                        ui.label(t("Development assistance"));
                    });
                ui.add_space(12.0);
            }
            ui.label(R::new(t("These are development credits, not a model selector. Craft Hub does not connect to an AI model from this tab.")).small().color(palette().muted));
        }
    }
}

fn catalog_incomplete(snapshot: &Snapshot) -> bool {
    snapshot.checked_at == 0 || snapshot.apps.iter().any(|app| app.error.is_some())
}

fn catalog_check_result(snapshot: &Snapshot) -> Result<String> {
    anyhow::ensure!(
        !catalog_incomplete(snapshot) && snapshot.warnings.is_empty(),
        "Some checks failed. Cached releases are still available."
    );
    Ok("Catalog checked.".into())
}

fn catalog_check_status(ui: &mut egui::Ui, snapshot: &Snapshot) {
    ui.horizontal_wrapped(|ui| {
        if snapshot.checked_at == 0 {
            ui.label(
                R::new(t("No complete online check yet."))
                    .small()
                    .color(palette().warning),
            );
        } else if let Ok(seconds) = i64::try_from(snapshot.checked_at)
            && let Some(date) = chrono::DateTime::from_timestamp(seconds, 0)
        {
            let time = date
                .with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M")
                .to_string();
            ui.label(
                R::new(tf("Last complete check: {time}", &[("time", &time)]))
                    .small()
                    .color(palette().muted),
            );
        }
        let failed = snapshot.apps.iter().filter(|a| a.error.is_some()).count();
        if failed > 0 {
            ui.label(
                R::new(tf(
                    "{count} repositories could not be checked; cached versions may be outdated.",
                    &[("count", &failed.to_string())],
                ))
                .small()
                .color(palette().warning),
            );
        }
    });
}

fn visible_latest(app: &AppState, prerelease: bool) -> Option<&backend::Release> {
    // Backend cache ordering is newest first; old prereleases remain cached but hidden.
    app.releases
        .iter()
        .find(|r| prerelease || !backend::is_prerelease(r))
}

fn release_status(app: &AppState, prerelease: bool) -> &'static str {
    if app.installations.is_empty() {
        return t("Not installed");
    }
    let primary: Vec<_> = app
        .installations
        .iter()
        .filter(|i| i.scope != "version")
        .collect();
    if primary.is_empty() {
        return t("Separate version · pinned");
    }
    if primary
        .iter()
        .all(|i| !backend::supported_formats().contains(&i.format.as_str()))
    {
        return t("Managed outside automatic updates");
    }
    if primary.iter().any(|i| i.version.is_none()) {
        return t("Unknown version");
    }
    let Some(latest) = backend::latest_release(app) else {
        return t("No published release");
    };
    if primary.iter().any(|i| {
        backend::supported_formats().contains(&i.format.as_str())
            && i.version.as_ref().is_some_and(|current| {
                backend::latest_compatible(app, &i.format, prerelease)
                    .is_some_and(|(r, _)| backend::newer(&r.tag, current))
            })
    }) {
        return t("↑  Update available");
    }
    if primary.iter().any(|i| {
        i.version
            .as_ref()
            .is_some_and(|v| backend::newer(&latest.tag, v))
    }) {
        if !prerelease && backend::is_prerelease(latest) {
            return t("New prerelease · enable prereleases to compare");
        }
        return t("New release · no matching supported package");
    }
    t("No automatic update candidate")
}

fn app_matches(app: &AppState, category: &str, installed_only: bool, query: &str) -> bool {
    (category == "All" || app.category.split(',').any(|c| c == category))
        && (!installed_only || !app.installations.is_empty())
        && matches_query(
            &format!("{} {} {}", app.name, app.description, t(&app.description)),
            query,
        )
}

fn moon_outline(center: egui::Pos2) -> Vec<egui::Pos2> {
    // Outer circle centred at (0,0), inner circle at (4,-4). Their
    // intersections are (approximately) (-3.29,-7.29) and (7.29,3.29).
    let radius = 8.0_f32;
    let offset = egui::vec2(4.0, -4.0);
    let half = (offset.length() / (2.0 * radius)).acos();
    let direction = -std::f32::consts::FRAC_PI_4;
    let outer_start = direction + half;
    let outer_end = direction - half + std::f32::consts::TAU;
    let inner_start = direction + std::f32::consts::PI + half;
    let inner_end = direction + std::f32::consts::PI - half;
    (0..=40)
        .map(|i| {
            center
                + egui::Vec2::angled(outer_start + (outer_end - outer_start) * i as f32 / 40.0)
                    * radius
        })
        .chain((0..=24).map(|i| {
            center
                + offset
                + egui::Vec2::angled(inner_start + (inner_end - inner_start) * i as f32 / 24.0)
                    * radius
        }))
        .collect()
}

fn configure_ui_spacing(ctx: &egui::Context) {
    ctx.all_styles_mut(|s| {
        s.spacing.item_spacing = egui::vec2(12.0, 10.0);
        s.spacing.button_padding = egui::vec2(15.0, 9.0);
        s.spacing.interact_size.y = 34.0;
        s.text_styles
            .insert(egui::TextStyle::Body, egui::FontId::proportional(15.0));
        s.text_styles
            .insert(egui::TextStyle::Button, egui::FontId::proportional(14.0));
        s.text_styles
            .insert(egui::TextStyle::Small, egui::FontId::proportional(12.0));
        s.text_styles
            .insert(egui::TextStyle::Heading, egui::FontId::proportional(25.0));
    });
}

fn available_updates(
    snapshot: Option<&Snapshot>,
    prerelease: bool,
) -> Vec<(String, String, String, String, String)> {
    let mut out = vec![];
    if let Some(s) = snapshot {
        for app in &s.apps {
            for i in &app.installations {
                if i.scope == "version"
                    || !backend::supported_formats().contains(&i.format.as_str())
                {
                    continue;
                }
                if let Some(current) = &i.version
                    && let Some((r, a)) = backend::latest_compatible(app, &i.format, prerelease)
                    && backend::newer(&r.tag, current)
                {
                    out.push((
                        app.id.clone(),
                        r.tag.clone(),
                        a.name.clone(),
                        current.clone(),
                        i.format.clone(),
                    ));
                }
            }
        }
    }
    out
}

fn primary(text: &str) -> egui::Button<'_> {
    egui::Button::new(R::new(t(text)).color(C::WHITE))
        .fill(palette().brand)
        .corner_radius(7)
}
fn chip(ui: &mut egui::Ui, text: &str, color: C) {
    ui.label(
        R::new(t(text))
            .size(11.0)
            .color(color)
            .background_color(palette().soft),
    );
}
fn matches_query(value: &str, query: &str) -> bool {
    value.to_lowercase().contains(&query.to_lowercase())
}
// set_fonts becomes effective on the next pass, not immediately after a download.
fn active_font(ctx: &egui::Context, name: Option<&str>) -> egui::FontFamily {
    let Some(name) = name else {
        return egui::FontFamily::Proportional;
    };
    let family = egui::FontFamily::Name(name.into());
    if ctx.fonts(|fonts| fonts.families().contains(&family)) {
        family
    } else {
        egui::FontFamily::Proportional
    }
}
fn scope_name(value: &str) -> &str {
    match value {
        "user" => t("Your user only"),
        "system" => t("All users"),
        "version" => t("Separate version · pinned"),
        _ => value,
    }
}
fn platforms(app: &AppState) -> String {
    let mut items = vec![];
    for a in app.releases.iter().flat_map(|r| &r.assets) {
        if !items.contains(&a.os) && !a.os.is_empty() {
            items.push(a.os.clone());
        }
    }
    if items.is_empty() {
        t("Availability: check releases").into()
    } else {
        items.join(" · ")
    }
}

fn source_setup_available(app: &AppState) -> bool {
    app.id == "artcraftx" && app.releases.is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_changes_preserve_interface_spacing_and_font_sizes() {
        let ctx = egui::Context::default();
        configure_ui_spacing(&ctx);
        for appearance in [
            Appearance::Light,
            Appearance::Dark,
            Appearance::DarkGreen,
            Appearance::Light,
        ] {
            appearance.apply(&ctx);
            assert_eq!(ctx.style().spacing.interact_size.y, 34.0);
            assert_eq!(ctx.style().text_styles[&egui::TextStyle::Body].size, 15.0);
            assert_eq!(ctx.style().spacing.button_padding, egui::vec2(15.0, 9.0));
        }
    }

    #[test]
    fn moon_has_matching_tips_and_fills_the_icon_box() {
        let points = moon_outline(egui::Pos2::ZERO);
        assert!(points[40].distance(points[41]) < 0.001);
        assert!(points[0].distance(*points.last().expect("moon outline")) < 0.001);
        let bounds = egui::Rect::from_points(&points);
        assert!(bounds.width() > 15.0 && bounds.height() > 15.0);
        assert!(
            points
                .iter()
                .all(|p| p.x.abs() <= 8.01 && p.y.abs() <= 8.01)
        );
    }

    #[test]
    fn lazy_font_preview_only_queues_displayed_unloaded_fonts_once() {
        assert!(should_queue_lazy_preview(false, false, false, false));
        assert!(!should_queue_lazy_preview(true, false, false, false));
        assert!(!should_queue_lazy_preview(false, true, false, false));
        assert!(!should_queue_lazy_preview(false, false, true, false));
        assert!(!should_queue_lazy_preview(false, false, false, true));
    }

    #[test]
    fn pinned_versions_never_enter_update_all() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut snapshot = Backend::at(root.path().to_owned())?.snapshot()?;
        let app = &mut snapshot.apps[0];
        app.installations = vec![backend::Installation {
            path: "/test/version.AppImage".into(),
            format: "appimage".into(),
            version: Some("1.0.0".into()),
            scope: "version".into(),
        }];
        app.releases = vec![backend::Release {
            tag: "v2.0.0".into(),
            name: String::new(),
            prerelease: false,
            published_at: String::new(),
            notes: String::new(),
            url: String::new(),
            assets: vec![backend::Asset {
                name: "app.AppImage".into(),
                url: String::new(),
                size: 0,
                digest: None,
                os: "linux".into(),
                arch: "x86_64".into(),
                format: "appimage".into(),
                compatible: true,
            }],
        }];
        assert!(available_updates(Some(&snapshot), false).is_empty());
        assert_eq!(
            release_status(&snapshot.apps[0], false),
            t("Separate version · pinned")
        );
        snapshot.apps[0].installations[0].scope = "user".into();
        assert_eq!(available_updates(Some(&snapshot), false).len(), 1);
        assert_eq!(
            release_status(&snapshot.apps[0], false),
            t("↑  Update available")
        );
        snapshot.apps[0].releases[0].assets[0].compatible = false;
        assert!(available_updates(Some(&snapshot), false).is_empty());
        assert_eq!(
            release_status(&snapshot.apps[0], false),
            t("New release · no matching supported package")
        );
        snapshot.apps[0].releases[0].tag = "v2.0.0-rc.1".into();
        snapshot.apps[0].releases[0].assets[0].compatible = true;
        assert!(available_updates(Some(&snapshot), false).is_empty());
        assert_eq!(
            release_status(&snapshot.apps[0], false),
            t("New prerelease · enable prereleases to compare")
        );
        assert_eq!(available_updates(Some(&snapshot), true).len(), 1);
        snapshot.apps[0].releases[0].assets[0].format = "flatpak".into();
        snapshot.apps[0].installations[0].format = "flatpak".into();
        assert!(available_updates(Some(&snapshot), true).is_empty());
        assert_eq!(
            release_status(&snapshot.apps[0], true),
            t("Managed outside automatic updates")
        );
        Ok(())
    }

    #[test]
    fn failed_checks_are_never_reported_as_complete() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut snapshot = Backend::at(root.path().to_owned())?.snapshot()?;
        assert!(catalog_check_result(&snapshot).is_err());
        snapshot.checked_at = 123;
        assert_eq!(catalog_check_result(&snapshot)?, "Catalog checked.");
        snapshot.apps[8].error = Some("GitHub rate limit".into());
        assert!(catalog_incomplete(&snapshot));
        assert!(catalog_check_result(&snapshot).is_err());
        snapshot.apps[8].error = None;
        snapshot
            .warnings
            .push("Incomplete installation inventory".into());
        assert!(catalog_check_result(&snapshot).is_err());
        Ok(())
    }

    #[test]
    fn lightcraft_is_visible_in_the_full_catalog_and_photography_search() -> Result<()> {
        let root = tempfile::tempdir()?;
        let snapshot = Backend::at(root.path().to_owned())?.snapshot()?;
        let light = snapshot
            .apps
            .iter()
            .find(|a| a.id == "lightcraft")
            .expect("LightCraft must be in the catalog");
        assert!(app_matches(light, "All", false, ""));
        assert!(app_matches(light, "Photography", false, "LIGHT"));
        assert!(!app_matches(light, "All", true, ""));
        let photo = snapshot.apps.iter().find(|a| a.id == "photocraft").unwrap();
        assert!(
            app_matches(photo, "Design", false, "") && app_matches(photo, "Photography", false, "")
        );
        assert_eq!(release_status(light, false), t("Not installed"));
        Ok(())
    }

    #[test]
    fn artcraftx_offers_source_setup_only_while_no_release_is_available() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut snapshot = Backend::at(root.path().to_owned())?.snapshot()?;
        let app = snapshot
            .apps
            .iter_mut()
            .find(|app| app.id == "artcraftx")
            .expect("ArtCraftX must be in the catalog");
        assert!(source_setup_available(app));
        app.releases.push(backend::Release {
            tag: "v0.1.0".into(),
            name: String::new(),
            prerelease: false,
            published_at: String::new(),
            notes: String::new(),
            url: String::new(),
            assets: vec![],
        });
        assert!(!source_setup_available(app));
        Ok(())
    }

    fn about_frame(
        ctx: &egui::Context,
        state: &mut Option<AboutTab>,
        events: Vec<egui::Event>,
    ) -> egui::FullOutput {
        ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1020.0, 690.0),
                )),
                events,
                ..Default::default()
            },
            |ctx| about_window(ctx, state),
        )
    }

    fn text_shapes(shape: &egui::epaint::Shape) -> Vec<&egui::epaint::TextShape> {
        match shape {
            egui::epaint::Shape::Text(text) => vec![text],
            egui::epaint::Shape::Vec(shapes) => shapes.iter().flat_map(text_shapes).collect(),
            _ => vec![],
        }
    }

    #[test]
    fn about_tabs_render_offline_in_both_languages() {
        for language in Language::all() {
            i18n::set_current(language);
            for (tab, expected) in [
                (AboutTab::About, t("Your creative tools, in one place.")),
                (AboutTab::Contributors, "Mihai Calin Simion"),
                (AboutTab::Models, "OpenAI GPT-6 Astra"),
            ] {
                let ctx = egui::Context::default();
                egui_extras::install_image_loaders(&ctx);
                let mut state = Some(tab);
                about_frame(&ctx, &mut state, vec![]);
                let output = about_frame(&ctx, &mut state, vec![]);
                let texts: Vec<_> = output
                    .shapes
                    .iter()
                    .flat_map(|shape| text_shapes(&shape.shape))
                    .map(|text| text.galley.job.text.as_str())
                    .collect();
                assert!(texts.contains(&expected), "{language:?} {tab:?}: {texts:?}");
                assert!(texts.contains(&t("About Craft Hub")));
                assert!(texts.contains(&t("Close")));
                if tab == AboutTab::Contributors {
                    assert!(texts.contains(&"@smcstylus"));
                    assert!(texts.contains(&"SMCstylus"));
                }
                assert_eq!(state, Some(tab));
            }
        }
        i18n::set_current(Language::English);
    }

    #[test]
    fn about_models_tab_can_be_selected_with_the_pointer() {
        i18n::set_current(Language::English);
        let ctx = egui::Context::default();
        egui_extras::install_image_loaders(&ctx);
        let mut state = Some(AboutTab::About);
        about_frame(&ctx, &mut state, vec![]);
        let output = about_frame(&ctx, &mut state, vec![]);
        let label = output
            .shapes
            .iter()
            .flat_map(|shape| text_shapes(&shape.shape))
            .find(|text| text.galley.job.text == "Models")
            .expect("Models tab must be visible");
        let pos = label.pos + label.galley.size() * 0.5;
        for pressed in [true, false] {
            about_frame(
                &ctx,
                &mut state,
                vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
            );
        }
        assert_eq!(state, Some(AboutTab::Models));
    }

    #[test]
    fn escape_closes_about_without_changing_other_state() {
        let ctx = egui::Context::default();
        egui_extras::install_image_loaders(&ctx);
        let mut state = Some(AboutTab::Contributors);
        about_frame(&ctx, &mut state, vec![]);
        about_frame(
            &ctx,
            &mut state,
            vec![egui::Event::Key {
                key: egui::Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        assert_eq!(state, None);
    }

    #[test]
    fn downloaded_font_waits_for_the_next_frame() {
        let ctx = egui::Context::default();
        let mut definitions = egui::FontDefinitions::default();
        definitions.font_data.insert(
            "preview".into(),
            egui::FontData::from_static(include_bytes!("../assets/Outfit-Regular.ttf")).into(),
        );
        definitions.families.insert(
            egui::FontFamily::Name("preview".into()),
            vec!["preview".into()],
        );
        let _ = ctx.run(Default::default(), |ctx| {
            ctx.set_fonts(definitions.clone());
            assert_eq!(
                active_font(ctx, Some("preview")),
                egui::FontFamily::Proportional
            );
        });
        let _ = ctx.run(Default::default(), |ctx| {
            assert_eq!(
                active_font(ctx, Some("preview")),
                egui::FontFamily::Name("preview".into())
            );
        });
    }

    #[test]
    fn search_and_scope_labels() {
        assert!(matches_query("PhotoCraft", "PHOTO"));
        assert!(!matches_query("PhotoCraft", "film"));
        assert_eq!(scope_name("user"), "Your user only");
        assert_eq!(scope_name("system"), "All users");
    }

    #[test]
    fn running_window_uses_the_menu_icon() -> Result<()> {
        let icon = window_icon()?;
        assert_eq!((icon.width, icon.height), (256, 256));
        assert_eq!(icon.rgba.len(), 256 * 256 * 4);
        assert!(icon.rgba.as_chunks::<4>().0.contains(&[215, 237, 155, 255]));
        Ok(())
    }
}
