// Craft Hub – browser storage and network access.
//
// @author    Mihai Calin Simion <simion.mihai.calin@gmail.com> | https://smcstylus.com
// @copyright Copyright (c) 2026 Mihai Calin Simion
// @license   MIT, see the LICENSE file
// @link      https://github.com/smcstylus/craft-hub

use crate::{
    Release,
    appearance::{Appearance, palette},
    catalog, data,
    i18n::{self, Language, t, tf},
    release_label,
};
use eframe::{
    egui::{self, RichText as R, Stroke},
    wasm_bindgen::{JsCast, JsValue, closure::Closure},
};
use serde::{Deserialize, Serialize};
use std::{
    cell::RefCell,
    collections::{BTreeMap, VecDeque},
    rc::Rc,
};
use wasm_bindgen_futures::{JsFuture, spawn_local};

const CACHE_KEY: &str = "craft-hub.web.catalog.v1";
const PREFS_KEY: &str = "craft-hub.web.preferences.v1";

pub fn start() {
    spawn_local(async {
        let result = async {
            let document = web_sys::window()
                .and_then(|w| w.document())
                .ok_or_else(|| JsValue::from_str("Browser document unavailable"))?;
            let canvas = document
                .get_element_by_id("craft-hub")
                .ok_or_else(|| JsValue::from_str("Canvas missing"))?
                .dyn_into::<web_sys::HtmlCanvasElement>()?;
            eframe::WebRunner::new()
                .start(
                    canvas,
                    eframe::WebOptions::default(),
                    Box::new(|cc| Ok(Box::new(WebHub::new(cc)))),
                )
                .await?;
            if let Some(loading) = document.get_element_by_id("loading") {
                loading.remove();
            }
            Ok::<_, JsValue>(())
        }
        .await;
        if let Err(error) = result {
            web_sys::console::error_1(&error);
            if let Some(loading) = web_sys::window()
                .and_then(|w| w.document())
                .and_then(|d| d.get_element_by_id("loading"))
            {
                loading.set_text_content(Some("Craft Hub could not start. WebAssembly and WebGL2 are required. / Craft Hub nu a putut porni. Sunt necesare WebAssembly și WebGL2."));
            }
        }
    });
}

#[derive(Deserialize, Serialize)]
#[serde(default)]
struct Preferences {
    language: String,
    appearance: Appearance,
    prereleases: bool,
}
impl Default for Preferences {
    fn default() -> Self {
        Self {
            language: "auto".into(),
            appearance: Appearance::System,
            prereleases: false,
        }
    }
}

enum Message {
    App(String, Result<ReleaseFetch, String>),
    History(String, Result<ReleaseFetch, String>),
    Done,
}

#[derive(PartialEq, Clone, Copy)]
enum Tab {
    Apps,
    Fonts,
    Mcp,
    About,
}

struct WebHub {
    prefs: Preferences,
    applied: Appearance,
    tab: Tab,
    cache: data::Cache,
    errors: BTreeMap<String, String>,
    storage_error: Option<String>,
    inbox: Rc<RefCell<VecDeque<Message>>>,
    busy: bool,
    checked: usize,
    next_check: f64,
    query: String,
    category: String,
    os: String,
    arch: String,
    selected: Option<String>,
    history_selection: Option<String>,
    history_loading: bool,
    history_error: Option<String>,
}

impl WebHub {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let prefs = stored(PREFS_KEY)
            .ok()
            .flatten()
            .filter(|s| s.len() < 16_384)
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        let cached = stored(CACHE_KEY).and_then(|json| {
            json.map_or(Ok(data::Cache::default()), |s| {
                data::read_cache(&s).map_err(|e| e.to_string())
            })
        });
        let (cache, storage_error) = match cached {
            Ok(c) => (c, None),
            Err(e) => (data::Cache::default(), Some(e)),
        };
        let mut app = Self {
            prefs,
            applied: Appearance::Light,
            tab: Tab::Apps,
            errors: cache.errors.clone(),
            cache,
            storage_error,
            inbox: Rc::new(RefCell::new(VecDeque::new())),
            busy: false,
            checked: 0,
            next_check: 0.0,
            query: String::new(),
            category: "All".into(),
            os: "all".into(),
            arch: "all".into(),
            selected: None,
            history_selection: None,
            history_loading: false,
            history_error: None,
        };
        i18n::set_current(Language::from_pref(&app.prefs.language));
        egui_extras::install_image_loaders(&cc.egui_ctx);
        let mut fonts = egui::FontDefinitions::default();
        fonts.font_data.insert(
            "Outfit".into(),
            egui::FontData::from_static(include_bytes!("../../../assets/Outfit-Regular.ttf"))
                .into(),
        );
        fonts
            .families
            .entry(egui::FontFamily::Proportional)
            .or_default()
            .insert(0, "Outfit".into());
        cc.egui_ctx.set_fonts(fonts);
        cc.egui_ctx.all_styles_mut(|s| {
            s.spacing.item_spacing = egui::vec2(12.0, 10.0);
            s.spacing.button_padding = egui::vec2(14.0, 9.0);
            s.spacing.interact_size.y = 34.0;
            s.text_styles
                .insert(egui::TextStyle::Body, egui::FontId::proportional(15.0));
        });
        app.prefs.appearance.apply(&cc.egui_ctx);
        app.applied = app.prefs.appearance.resolved(cc.egui_ctx.system_theme());
        app.refresh(&cc.egui_ctx);
        app
    }

    fn refresh(&mut self, ctx: &egui::Context) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.checked = 0;
        self.next_check = js_sys::Date::now() + 3_600_000.0;
        let inbox = self.inbox.clone();
        let ctx = ctx.clone();
        let pages = self.cache.pages.clone();
        let prereleases = self.prefs.prereleases;
        let mut ids: Vec<_> = catalog::CATALOG.iter().map(|a| a.id).collect();
        ids.sort_by_key(|id| !self.errors.contains_key(*id) && self.cache.apps.contains_key(*id));
        spawn_local(async move {
            let mut rate_error: Option<String> = None;
            for id in ids {
                let result = match &rate_error {
                    Some(error) => Err(error.clone()),
                    None => fetch_releases(id, false, prereleases, &pages).await,
                };
                if let Err(error) = &result
                    && error.contains("rate limit")
                {
                    rate_error = Some(error.clone());
                }
                inbox
                    .borrow_mut()
                    .push_back(Message::App(id.into(), result));
                ctx.request_repaint();
            }
            inbox.borrow_mut().push_back(Message::Done);
            ctx.request_repaint();
        });
    }

    fn pump(&mut self) {
        let messages: Vec<_> = self.inbox.borrow_mut().drain(..).collect();
        for message in messages {
            match message {
                Message::App(id, Ok(fetched)) => {
                    self.checked += 1;
                    self.errors.remove(&id);
                    data::merge_releases(self.cache.apps.entry(id).or_default(), fetched.releases);
                    self.cache.pages.extend(fetched.pages);
                }
                Message::App(id, Err(error)) => {
                    self.checked += 1;
                    self.errors.insert(id, error);
                }
                Message::Done => {
                    self.busy = false;
                    self.cache.errors = self.errors.clone();
                    if self.errors.is_empty() {
                        self.cache.checked_at = (js_sys::Date::now() / 1000.0) as u64;
                    }
                    self.save_cache();
                }
                Message::History(id, result) => {
                    self.busy = false;
                    self.history_loading = false;
                    match result {
                        Ok(fetched) => {
                            self.cache.apps.insert(id, fetched.releases);
                            self.cache.pages.extend(fetched.pages);
                            self.history_error = None;
                            self.save_cache();
                        }
                        Err(error) => self.history_error = Some(error),
                    }
                }
            }
        }
    }

    fn save_cache(&mut self) {
        let saved = serde_json::to_string(&self.cache)
            .map_err(|e| e.to_string())
            .and_then(|json| {
                if json.len() > data::MAX_CACHE {
                    return Err("Catalog exceeds browser storage budget".into());
                }
                persist(CACHE_KEY, &json)
            });
        if let Err(error) = saved {
            self.storage_error = Some(error);
        }
    }

    fn nav(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.add(
                egui::Image::new(egui::include_image!("../../../assets/craft-hub.svg"))
                    .fit_to_exact_size(egui::vec2(36.0, 36.0)),
            );
            ui.label(R::new("Craft Hub").size(24.0).strong());
        });
        ui.label(
            R::new(t("Web edition · WebAssembly"))
                .small()
                .color(palette().muted),
        );
        ui.add_space(16.0);
        for (tab, label) in [
            (Tab::Apps, t("Apps")),
            (Tab::Fonts, t("Google Fonts")),
            (Tab::Mcp, t("MCP integrations")),
            (Tab::About, t("About Craft Hub")),
        ] {
            ui.selectable_value(&mut self.tab, tab, label);
        }
    }

    fn toolbar(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let before = (
            self.prefs.language.clone(),
            self.prefs.appearance,
            self.prefs.prereleases,
        );
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(!self.busy, egui::Button::new(t("↻  Check now")))
                .clicked()
            {
                self.refresh(ctx);
            }
            if self.busy {
                ui.spinner();
                ui.label(format!("{} / {}", self.checked, catalog::CATALOG.len()));
            }
            if ui
                .add_enabled(
                    !self.busy,
                    egui::Checkbox::new(&mut self.prefs.prereleases, t("Include prereleases")),
                )
                .changed()
            {
                self.refresh(ctx);
            }
            ui.menu_button(t("Display theme"), |ui| {
                for (choice, label) in [
                    (Appearance::System, t("Use system setting")),
                    (Appearance::Light, t("Light gray")),
                    (Appearance::Dark, t("Dark gray")),
                    (Appearance::DarkGreen, t("Dark green")),
                ] {
                    if ui
                        .radio_value(&mut self.prefs.appearance, choice, label)
                        .clicked()
                    {
                        ui.close();
                    }
                }
            });
            egui::ComboBox::from_id_salt("language")
                .selected_text(Language::from_pref(&self.prefs.language).name())
                .show_ui(ui, |ui| {
                    ui.selectable_value(
                        &mut self.prefs.language,
                        "auto".into(),
                        t("Follow system"),
                    );
                    for language in Language::all() {
                        ui.selectable_value(
                            &mut self.prefs.language,
                            language.code().into(),
                            language.name(),
                        );
                    }
                });
        });
        if before
            != (
                self.prefs.language.clone(),
                self.prefs.appearance,
                self.prefs.prereleases,
            )
        {
            self.prefs.appearance.apply(ctx);
            if let Err(error) = serde_json::to_string(&self.prefs)
                .map_err(|e| e.to_string())
                .and_then(|s| persist(PREFS_KEY, &s))
            {
                self.storage_error = Some(error);
            }
            ctx.request_repaint();
        }
        ui.add_space(12.0);
        ui.label(R::new(t("Browser mode: browse releases and download packages. Installing apps, system fonts and MCP connections requires Craft Hub desktop.")).small().color(palette().muted));
        if self.cache.checked_at != 0 {
            let date = js_sys::Date::new(&JsValue::from_f64(self.cache.checked_at as f64 * 1000.0))
                .to_iso_string()
                .as_string()
                .unwrap_or_default();
            ui.label(
                R::new(tf(
                    "Last complete check: {time}",
                    &[("time", &date.replace('T', " ").replace('Z', " UTC"))],
                ))
                .small()
                .color(palette().muted),
            );
        }
        if !self.errors.is_empty() {
            ui.label(
                R::new(tf(
                    "{count} repositories could not be checked; cached versions may be outdated.",
                    &[("count", &self.errors.len().to_string())],
                ))
                .color(palette().warning),
            );
        }
        if self.errors.values().any(|e| e.contains("rate limit")) {
            ui.label(R::new(t("GitHub API limit reached. Wait for the quota reset; release-page links still work.")).small().color(palette().warning));
        }
        if let Some(error) = &self.storage_error {
            ui.label(
                R::new(t(
                    "Browser storage unavailable; changes may not survive a reload.",
                ))
                .small()
                .color(palette().warning),
            )
            .on_hover_text(error);
        }
        ui.separator();
    }

    fn apps(&mut self, ui: &mut egui::Ui) {
        ui.heading(t("THE CRAFT COLLECTION"));
        ui.label(t(
            "Repository commits and tags without a published release are not installable updates.",
        ));
        ui.add_space(12.0);
        ui.horizontal_wrapped(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.query)
                    .hint_text(t("Search the Craft collection…"))
                    .desired_width(260.0),
            );
            egui::ComboBox::from_id_salt("category")
                .selected_text(t(&self.category))
                .show_ui(ui, |ui| {
                    for category in [
                        "All",
                        "Photography",
                        "Design",
                        "Documents",
                        "Video",
                        "AI creation",
                        "Audio",
                    ] {
                        ui.selectable_value(&mut self.category, category.into(), t(category));
                    }
                });
        });
        ui.add_space(14.0);
        let query = self.query.to_lowercase();
        let apps: Vec<_> = catalog::CATALOG
            .iter()
            .filter(|a| {
                (self.category == "All" || a.category.split(',').any(|c| c == self.category))
                    && format!("{} {} {}", a.name, a.description, t(a.description))
                        .to_lowercase()
                        .contains(&query)
            })
            .collect();
        ui.label(tf(
            "Showing {count} of {total} apps",
            &[
                ("count", &apps.len().to_string()),
                ("total", &catalog::CATALOG.len().to_string()),
            ],
        ));
        let cols = ((ui.available_width() / 310.0) as usize).clamp(1, 3);
        for row in apps.chunks(cols) {
            ui.columns(cols, |columns| {
                for (column, app) in columns.iter_mut().zip(row) {
                    egui::Frame::new()
                        .fill(palette().surface)
                        .stroke(Stroke::new(1.0_f32, palette().line))
                        .corner_radius(12)
                        .inner_margin(18.0)
                        .show(column, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.set_min_height(215.0);
                            ui.label(R::new(app.name).size(24.0).strong());
                            ui.label(
                                R::new(t(app.category.split(',').next().unwrap_or_default()))
                                    .small()
                                    .color(palette().accent),
                            );
                            ui.label(t(app.description));
                            ui.add_space(10.0);
                            if let Some(latest) = self.cache.apps.get(app.id).and_then(|releases| {
                                releases
                                    .iter()
                                    .find(|r| self.prefs.prereleases || !catalog::is_prerelease(r))
                            }) {
                                ui.label(release_label::latest(latest));
                            } else {
                                ui.label(
                                    R::new(t("No cached releases yet"))
                                        .small()
                                        .color(palette().muted),
                                );
                            }
                            if let Some(error) = self.errors.get(app.id) {
                                ui.label(
                                    R::new(t("Cached data · online check failed"))
                                        .small()
                                        .color(palette().warning),
                                )
                                .on_hover_text(error);
                            }
                            if ui.button(t("View releases")).clicked() {
                                self.selected = Some(app.id.into());
                            }
                            ui.hyperlink_to(
                                t("GitHub releases ↗"),
                                format!("https://github.com/storytold/{}/releases", app.id),
                            );
                        });
                }
            });
            ui.add_space(14.0);
        }
    }

    fn details(&mut self, ctx: &egui::Context) {
        let Some(id) = self.selected.clone() else {
            self.history_selection = None;
            return;
        };
        if !self.busy && self.history_selection.as_ref() != Some(&id) {
            self.load_history(&id, ctx);
        }
        let Ok(app) = catalog::app(&id) else {
            return;
        };
        let mut open = true;
        egui::Window::new(app.name).open(&mut open).default_width(760.0).max_width((ctx.screen_rect().width()-24.0).max(260.0)).show(ctx, |ui| {
            ui.horizontal_wrapped(|ui| {
                if ui.add_enabled(!self.busy, egui::Button::new(t("Refresh release history"))).clicked() { self.load_history(&id, ctx); }
                if self.history_loading { ui.spinner(); ui.label(t("Loading release history…")); }
            });
            ui.label(t("History loads only for this app. Cached releases remain available if the check fails."));
            if let Some(error) = &self.history_error { ui.label(t("History check failed; showing cached releases.")).on_hover_text(error); }
            ui.label(t("Package filters describe download targets, not this browser's installation compatibility."));
            ui.horizontal_wrapped(|ui| {
                egui::ComboBox::from_id_salt("package-os").selected_text(&self.os).show_ui(ui,|ui| { for os in ["all","linux","windows","macos","web","freebsd"] { ui.selectable_value(&mut self.os,os.into(),os); } });
                egui::ComboBox::from_id_salt("package-arch").selected_text(&self.arch).show_ui(ui,|ui| { for arch in ["all","x86_64","aarch64","universal"] { ui.selectable_value(&mut self.arch,arch.into(),arch); } });
            });
            egui::ScrollArea::vertical().max_height((ctx.screen_rect().height()-220.0).max(180.0)).show(ui,|ui| {
                if let Some(releases)=self.cache.apps.get(&id) {
                    for r in releases.iter().filter(|r| self.prefs.prereleases || !catalog::is_prerelease(r)) {
                        egui::CollapsingHeader::new(format!("{} · {} · {}",r.tag,if catalog::is_prerelease(r){t("Prerelease")}else{t("Published")},release_label::date(&r.published_at))).id_salt((&id,&r.tag)).show(ui,|ui| {
                            if data::trusted_link(&id,&r.url,false) { ui.hyperlink_to(t("What's new"),&r.url); }
                            for asset in r.assets.iter().filter(|a| data::matches_package(a,&self.os,&self.arch)) {
                                if data::trusted_link(&id,&asset.url,true) { ui.hyperlink_to(&asset.name,&asset.url); }
                            }
                        });
                    }
                    if releases.is_empty() { ui.label(t("No published release")); }
                } else { ui.label(t("No cached releases yet")); }
                ui.hyperlink_to(t("GitHub releases ↗"),format!("https://github.com/storytold/{id}/releases"));
            });
        });
        if !open {
            self.selected = None;
            self.history_selection = None;
        }
    }

    fn load_history(&mut self, id: &str, ctx: &egui::Context) {
        self.history_selection = Some(id.into());
        self.history_loading = true;
        self.history_error = None;
        self.busy = true;
        let pages = self.cache.pages.clone();
        let inbox = self.inbox.clone();
        let ctx = ctx.clone();
        let id = id.to_owned();
        spawn_local(async move {
            let result = fetch_releases(&id, true, true, &pages).await;
            inbox.borrow_mut().push_back(Message::History(id, result));
            ctx.request_repaint();
        });
    }
}

impl eframe::App for WebHub {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        i18n::set_current(Language::from_pref(&self.prefs.language));
        let resolved = self.prefs.appearance.resolved(ctx.system_theme());
        if resolved != self.applied {
            self.prefs.appearance.apply(ctx);
            self.applied = resolved;
        }
        self.pump();
        if !self.busy && js_sys::Date::now() >= self.next_check {
            self.refresh(ctx);
        }
        ctx.request_repaint_after(std::time::Duration::from_secs(30));
        if ctx.screen_rect().width() > 800.0 {
            egui::SidePanel::left("navigation")
                .exact_width(210.0)
                .frame(
                    egui::Frame::new()
                        .fill(palette().surface)
                        .inner_margin(20.0),
                )
                .show(ctx, |ui| self.nav(ui));
        } else {
            egui::TopBottomPanel::top("navigation").show(ctx, |ui| {
                ui.horizontal_wrapped(|ui| self.nav(ui));
            });
        }
        egui::CentralPanel::default().frame(egui::Frame::new().fill(palette().bg).inner_margin(22.0)).show(ctx,|ui| {
            self.toolbar(ui,ctx);
            egui::ScrollArea::vertical().show(ui,|ui|match self.tab {
                Tab::Apps=>self.apps(ui),
                Tab::Fonts=>{ ui.heading(t("Google Fonts")); ui.label(t("Browser font previews and downloads are available on Google Fonts. System installation requires Craft Hub desktop.")); ui.hyperlink_to(t("Open Google Fonts ↗"),"https://fonts.google.com/"); },
                Tab::Mcp=>{ ui.heading(t("MCP integrations")); ui.label(t("Local MCP uses stdio and requires the desktop app. This website cannot modify Codex settings or launch local servers.")); },
                Tab::About=>{
                    ui.heading(t("About Craft Hub")); ui.label(tf("Version {version}",&[("version",env!("CARGO_PKG_VERSION"))]));
                    ui.label(t("An independent project. Not an official ArtCraft or Adobe product."));
                    ui.label(t("Project author and maintainer")); ui.label("SMCstylus · Mihai Calin Simion"); ui.hyperlink_to("@smcstylus","https://github.com/smcstylus");
                    ui.collapsing(t("Models"),|ui| { ui.label("OpenAI GPT-6 Astra"); ui.label("Claude Sonnet 5.5"); ui.label(t("Model attribution supplied by the project maintainer.")); });
                    ui.collapsing(t("Craft Hub license (original English text)"),|ui|{ui.label(include_str!("../../../LICENSE"));});
                    ui.collapsing(t("Third-party notices (original English text)"),|ui|{ui.label(include_str!("../../../NOTICE"));});
                }
            });
        });
        self.details(ctx);
    }
}

fn storage() -> Result<web_sys::Storage, String> {
    web_sys::window()
        .ok_or("No browser window")?
        .local_storage()
        .map_err(|e| format!("{e:?}"))?
        .ok_or_else(|| "Browser storage disabled".into())
}
fn stored(key: &str) -> Result<Option<String>, String> {
    storage()?.get_item(key).map_err(|e| format!("{e:?}"))
}
fn persist(key: &str, value: &str) -> Result<(), String> {
    storage()?
        .set_item(key, value)
        .map_err(|e| format!("{e:?}"))
}

struct ReleaseFetch {
    releases: Vec<Release>,
    pages: BTreeMap<String, data::CachedPage>,
}

async fn fetch_releases(
    id: &str,
    history: bool,
    prereleases: bool,
    cached: &BTreeMap<String, data::CachedPage>,
) -> Result<ReleaseFetch, String> {
    let mut releases = Vec::new();
    let mut pages = BTreeMap::new();
    let mut received = 0_usize;
    for page in 1..=1000 {
        let url = data::release_url(id, history, prereleases, page);
        let old = cached.get(&url);
        let (body, next, etag) = fetch_page(
            &url,
            old.and_then(|p| p.etag.as_deref()),
            !history && !prereleases,
        )
        .await?;
        received += body.as_ref().map_or(0, String::len);
        if received > data::MAX_RESPONSE {
            return Err("GitHub release history exceeds browser safety limit".into());
        }
        let parsed = match body {
            Some(body) => data::CachedPage {
                etag,
                next,
                releases: if body == "[]" {
                    vec![]
                } else if history {
                    data::parse_page(id, &body).map_err(|e| e.to_string())?
                } else {
                    data::parse_latest(id, &body, prereleases).map_err(|e| e.to_string())?
                },
            },
            None => old
                .cloned()
                .ok_or("GitHub returned 304 without cached releases")?,
        };
        let next = parsed.next;
        releases.extend(parsed.releases.iter().cloned());
        pages.insert(url, parsed);
        if !history || !next {
            data::sort_releases(&mut releases);
            return Ok(ReleaseFetch { releases, pages });
        }
    }
    Err("GitHub pagination exceeded the safety limit; previous cache retained".into())
}

async fn fetch_page(
    url: &str,
    etag: Option<&str>,
    allow_missing: bool,
) -> Result<(Option<String>, bool, Option<String>), String> {
    let window = web_sys::window().ok_or("No browser window")?;
    let controller = web_sys::AbortController::new().map_err(|e| format!("{e:?}"))?;
    let abort = controller.clone();
    let timeout = Closure::once(move || abort.abort());
    let timer = window
        .set_timeout_with_callback_and_timeout_and_arguments_0(
            timeout.as_ref().unchecked_ref(),
            45_000,
        )
        .map_err(|e| format!("{e:?}"))?;
    let result = async {
        let options = web_sys::RequestInit::new();
        options.set_cache(web_sys::RequestCache::NoCache);
        options.set_signal(Some(&controller.signal()));
        let request =
            web_sys::Request::new_with_str_and_init(url, &options).map_err(|e| format!("{e:?}"))?;
        if let Some(etag) = etag {
            request
                .headers()
                .set("If-None-Match", etag)
                .map_err(|e| format!("{e:?}"))?;
        }
        let response = JsFuture::from(window.fetch_with_request(&request))
            .await
            .map_err(|e| format!("Network request failed or timed out: {e:?}"))?
            .dyn_into::<web_sys::Response>()
            .map_err(|e| format!("{e:?}"))?;
        if response.status() == 304 {
            return Ok((None, false, None));
        }
        if response.status() == 404 && allow_missing {
            return Ok((Some("[]".into()), false, None));
        }
        if !response.ok() {
            if matches!(response.status(), 403 | 429) {
                return Err(format!(
                    "GitHub rate limit or access restriction (HTTP {}); cached releases retained",
                    response.status()
                ));
            }
            return Err(format!(
                "GitHub HTTP {}; cached releases retained",
                response.status()
            ));
        }
        let headers = response.headers();
        if let Some(size) = headers
            .get("content-length")
            .ok()
            .flatten()
            .and_then(|s| s.parse::<usize>().ok())
            && size > data::MAX_RESPONSE
        {
            return Err("GitHub response exceeds safety limit".into());
        }
        let next = headers
            .get("link")
            .ok()
            .flatten()
            .is_some_and(|s| s.split(',').any(|v| v.contains("rel=\"next\"")));
        let body = JsFuture::from(response.text().map_err(|e| format!("{e:?}"))?)
            .await
            .map_err(|e| format!("{e:?}"))?
            .as_string()
            .ok_or("Invalid response text")?;
        if body.len() > data::MAX_RESPONSE {
            return Err("GitHub response exceeds safety limit".into());
        }
        let etag = headers.get("etag").ok().flatten();
        Ok((Some(body), next, etag))
    }
    .await;
    window.clear_timeout_with_handle(timer);
    result
}
