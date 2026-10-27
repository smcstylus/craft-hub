// Craft Hub – GitHub account dialog.
//
// @author    Mihai Calin Simion <simion.mihai.calin@gmail.com> | https://smcstylus.com
// @copyright Copyright (c) 2026 Mihai Calin Simion
// @license   MIT, see the LICENSE file
// @link      https://github.com/smcstylus/craft-hub

//! Account presentation; every blocking authentication operation runs on a worker.
use crate::{
    appearance::palette,
    github_account::{self, Account, DevicePrompt, View, countdown},
    i18n::{t, tf},
};
use eframe::egui::{self, RichText as R};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

enum Action {
    Refresh,
    Login(bool),
    Logout,
    Ip,
}
enum Event {
    Prompt(DevicePrompt),
    Finished(Result<(), String>, bool),
}

pub(super) struct AccountPanel {
    account: Option<Account>,
    open: bool,
    remember: bool,
    receiver: Option<mpsc::Receiver<Event>>,
    cancel: Arc<AtomicBool>,
    prompt: Option<DevicePrompt>,
    message: Option<String>,
    pub refresh_catalog: bool,
}

impl AccountPanel {
    pub fn new(offline: bool) -> Self {
        let account = if offline {
            Account::isolated()
        } else {
            Account::shared()
        };
        let message = account
            .as_ref()
            .err()
            .map(|_| "GitHub account service is unavailable.".into());
        Self {
            account: account.ok(),
            open: false,
            remember: true,
            receiver: None,
            cancel: Arc::new(AtomicBool::new(false)),
            prompt: None,
            message,
            refresh_catalog: false,
        }
    }
    pub fn initialize(&mut self, ctx: &egui::Context) {
        self.start(Action::Refresh, ctx);
    }
    pub fn show(&mut self) {
        self.open = true;
    }
    fn start(&mut self, action: Action, ctx: &egui::Context) {
        if self.receiver.is_some() {
            return;
        }
        let Some(account) = self.account.clone() else {
            return;
        };
        let (tx, rx) = mpsc::channel();
        self.receiver = Some(rx);
        self.message = None;
        self.prompt = None;
        self.cancel = Arc::new(AtomicBool::new(false));
        let cancel = self.cancel.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let logged_in = matches!(action, Action::Login(_));
            let result = match action {
                Action::Refresh => account.refresh_profile(),
                Action::Login(remember) => account.login(remember, &cancel, |prompt| {
                    let _ = tx.send(Event::Prompt(prompt));
                    ctx.request_repaint();
                }),
                Action::Logout => account.logout().and_then(|()| account.refresh_profile()),
                Action::Ip => account.detect_ip(),
            }
            .map_err(|e| e.to_string());
            let _ = tx.send(Event::Finished(result, logged_in));
            ctx.request_repaint();
        });
    }
    fn view(&self) -> View {
        self.account.as_ref().map(Account::view).unwrap_or_default()
    }
    pub fn toolbar(&mut self, ui: &mut egui::Ui) {
        let label = if self.view().profile.is_some() {
            t("GitHub profile")
        } else {
            t("Connect with GitHub")
        };
        if ui.button(label).clicked() {
            self.open = true;
        }
    }
    pub fn banner(&mut self, ui: &mut egui::Ui) {
        let view = self.view();
        if let Some(quota) = &view.quota
            && (quota.remaining == 0 || quota.retry_seconds().is_some())
        {
            egui::Frame::new()
                .fill(palette().soft)
                .corner_radius(8)
                .inner_margin(10)
                .show(ui, |ui| {
                    ui.label(
                        R::new(t("GitHub API limit reached"))
                            .color(palette().warning)
                            .strong(),
                    );
                    quota_labels(ui, &view);
                    if view.profile.is_none() && ui.button(t("Connect with GitHub")).clicked() {
                        self.open = true;
                    }
                });
            ui.ctx().request_repaint_after(Duration::from_secs(1));
        }
    }
    pub fn update(&mut self, ctx: &egui::Context) {
        let events: Vec<_> = self
            .receiver
            .as_ref()
            .map(|r| r.try_iter().collect())
            .unwrap_or_default();
        for event in events {
            match event {
                Event::Prompt(prompt) => self.prompt = Some(prompt),
                Event::Finished(result, login) => {
                    self.receiver = None;
                    self.prompt = None;
                    match result {
                        Ok(()) if login => {
                            self.refresh_catalog = true;
                            self.message = Some("Connected to GitHub.".into());
                        }
                        Ok(()) => {}
                        Err(error) => self.message = Some(error),
                    }
                }
            }
        }
        if self.receiver.is_some() {
            ctx.request_repaint_after(Duration::from_millis(200));
        }
        if !self.open {
            return;
        }
        let view = self.view();
        let busy = self.receiver.is_some();
        let mut open = true;
        egui::Window::new(t("GitHub account")).id(egui::Id::new("github-account"))
            .open(&mut open).resizable(false).default_width(500.0).default_height(600.0).vscroll(true).max_height(650.0).show(ctx, |ui| {
                ui.set_max_width(500.0);
                if let Some(profile) = &view.profile {
                    ui.heading(profile.name.as_deref().unwrap_or(&profile.login));
                    ui.hyperlink_to(format!("@{}", profile.login), format!("https://github.com/{}", profile.login));
                    ui.label(t(if view.environment { "Connected through GH_TOKEN / GITHUB_TOKEN." }
                        else if view.remembered { "Session saved in the system keyring." }
                        else { "Session is kept in memory until Craft Hub closes." }));
                } else {
                    ui.label(t("Connect on GitHub. Craft Hub never asks for your password."));
                    ui.label(t("Only public profile and public releases are needed; no repository write access."));
                }
                ui.add_space(8.0);
                quota_labels(ui, &view);
                if let Some(prompt) = &self.prompt {
                    ui.separator();
                    ui.label(t("Enter this code on GitHub:"));
                    ui.heading(&prompt.code);
                    ui.horizontal(|ui| {
                        if ui.button(t("Copy code")).clicked() { ctx.copy_text(prompt.code.clone()); }
                    });
                    let wait = prompt.expires_at.saturating_duration_since(Instant::now()).as_secs();
                    ui.label(tf("Code expires in {time}", &[("time", &countdown(wait))]));
                    if ui.button(t("Cancel sign-in")).clicked() { self.cancel.store(true, Ordering::SeqCst); }
                } else if view.profile.is_none() {
                    ui.add_enabled(!busy, egui::Checkbox::new(&mut self.remember, t("Remember on this device")));
                    if ui.add_enabled(!busy, egui::Button::new(t("Connect with GitHub"))).clicked() {
                        self.start(Action::Login(self.remember), ctx);
                    }
                }
                if view.profile.is_none() {
                    if self.prompt.is_none() { ui.label(t("Start sign-in to receive a code.")); }
                    device_link(ui);
                }
                if busy { ui.horizontal(|ui| { ui.spinner(); ui.label(t("Contacting GitHub…")); }); }
                if let Some(message) = &self.message { ui.label(R::new(t(message)).color(palette().warning)); }
                if let Some(message) = &view.notice { ui.label(R::new(t(message)).color(palette().warning)); }
                ui.separator();
                ui.horizontal(|ui| {
                    if ui.add_enabled(!busy, egui::Button::new(t("Refresh account status"))).clicked() { self.start(Action::Refresh, ctx); }
                    if ui.add_enabled(!busy, egui::Button::new(t("Log out of GitHub"))).clicked() { self.start(Action::Logout, ctx); }
                });
                ui.label(t("Logout removes this app's saved session. To revoke access everywhere, use GitHub permissions."));
                ui.hyperlink_to(t("Manage GitHub permissions"), github_account::PERMISSIONS_URL);
                ui.separator();
                if let Some(ip) = &view.public_ip { ui.label(tf("Public IP: {ip}", &[("ip", ip)])); }
                ui.label(t("IP lookup contacts ipify only when requested, without your GitHub token. VPN/proxy routing may differ from GitHub."));
                if ui.add_enabled(!busy, egui::Button::new(t("Detect public IP"))).clicked() { self.start(Action::Ip, ctx); }
            });
        self.open = open;
        // Closing the dialog also cancels a pending login, never a saved session.
        if !open {
            self.cancel.store(true, Ordering::SeqCst);
        }
        ctx.request_repaint_after(Duration::from_secs(1));
    }
}
fn device_link(ui: &mut egui::Ui) -> egui::Response {
    let button = ui.button(t("Open GitHub to authorize"));
    if button.clicked() {
        ui.ctx()
            .open_url(egui::OpenUrl::new_tab(github_account::DEVICE_URL));
    }
    ui.hyperlink_to(
        "https://github.com/login/device/",
        github_account::DEVICE_URL,
    );
    ui.label(t(
        "Already signed in on GitHub? Continue with your account, then enter the code from Craft Hub.",
    ));
    button
}
impl Drop for AccountPanel {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::SeqCst);
    }
}

fn quota_labels(ui: &mut egui::Ui, view: &View) {
    let authenticated = view
        .quota
        .as_ref()
        .map_or(view.profile.is_some(), |q| q.authenticated);
    ui.label(t(if authenticated {
        "Standard allowance: 5,000 requests/hour per account, not per IP."
    } else {
        "Anonymous allowance: 60 requests/hour per public IP."
    }));
    if let Some(q) = &view.quota {
        ui.label(tf(
            "GitHub reports {used}/{limit} requests used; {remaining} remaining.",
            &[
                ("used", &q.used.to_string()),
                ("limit", &q.limit.to_string()),
                ("remaining", &q.remaining.to_string()),
            ],
        ));
        let wait = q.reset_seconds();
        if wait > 0 {
            ui.label(tf("Quota resets in {time}", &[("time", &countdown(wait))]));
        } else {
            ui.label(t(
                "Reset time reached. Check again to obtain the new allowance.",
            ));
        }
        if let Some(retry) = q.retry_seconds()
            && retry > 0
        {
            ui.label(tf(
                "GitHub also requires a retry pause: {time}",
                &[("time", &countdown(retry))],
            ));
        }
        if let Some(date) = chrono::DateTime::from_timestamp(q.reset_at as i64, 0) {
            ui.label(
                R::new(
                    date.with_timezone(&chrono::Local)
                        .format("%Y-%m-%d %H:%M:%S %Z")
                        .to_string(),
                )
                .small(),
            );
        }
    } else {
        ui.label(t("Live quota and reset time have not been obtained yet."));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::{self, Language};

    #[test]
    fn device_activation_button_opens_only_the_official_page_without_signin() {
        for language in [Language::English, Language::Romanian] {
            i18n::set_current(language);
            let ctx = egui::Context::default();
            let mut rect = egui::Rect::NOTHING;
            let _ = ctx.run(egui::RawInput::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| rect = device_link(ui).rect);
            });
            let pos = rect.center();
            let mut commands = vec![];
            for pressed in [true, false] {
                let output = ctx.run(
                    egui::RawInput {
                        events: vec![
                            egui::Event::PointerMoved(pos),
                            egui::Event::PointerButton {
                                pos,
                                button: egui::PointerButton::Primary,
                                pressed,
                                modifiers: egui::Modifiers::NONE,
                            },
                        ],
                        ..Default::default()
                    },
                    |ctx| {
                        egui::CentralPanel::default().show(ctx, |ui| {
                            device_link(ui);
                        });
                    },
                );
                commands.extend(output.platform_output.commands);
            }
            assert!(commands.iter().any(|c| matches!(c, egui::OutputCommand::OpenUrl(url) if url.url == github_account::DEVICE_URL)));
        }
    }

    fn texts(shapes: &[egui::epaint::ClippedShape]) -> Vec<String> {
        fn visit(shape: &egui::epaint::Shape, out: &mut Vec<String>) {
            match shape {
                egui::epaint::Shape::Text(text) => out.push(text.galley.text().into()),
                egui::epaint::Shape::Vec(shapes) => {
                    for s in shapes {
                        visit(s, out);
                    }
                }
                _ => {}
            }
        }
        let mut result = Vec::new();
        for shape in shapes {
            visit(&shape.shape, &mut result);
        }
        result
    }

    #[test]
    fn account_and_login_presentations_render_in_both_languages_without_io() {
        for language in [Language::English, Language::Romanian] {
            i18n::set_current(language);
            for signed_in in [false, true] {
                let mut panel = AccountPanel::new(true);
                panel.account = Some(Account::fixture(View {
                    profile: signed_in.then(|| github_account::Profile {
                        login: "test-user".into(),
                        name: Some("Test User".into()),
                    }),
                    ..View::default()
                }));
                let ctx = egui::Context::default();
                let mut output = None;
                for _ in 0..3 {
                    output = Some(ctx.run(
                        egui::RawInput {
                            screen_rect: Some(egui::Rect::from_min_size(
                                egui::Pos2::ZERO,
                                egui::vec2(1340.0, 890.0),
                            )),
                            ..Default::default()
                        },
                        |ctx| {
                            egui::CentralPanel::default().show(ctx, |ui| panel.toolbar(ui));
                        },
                    ));
                }
                let labels = texts(&output.unwrap().shapes);
                assert!(
                    labels.contains(
                        &t(if signed_in {
                            "GitHub profile"
                        } else {
                            "Connect with GitHub"
                        })
                        .to_string()
                    )
                );
                panel.open = true;
                for _ in 0..3 {
                    let _ = ctx.run(egui::RawInput::default(), |ctx| panel.update(ctx));
                }
                assert!(panel.receiver.is_none());
                assert!(panel.prompt.is_none());
            }
        }
    }

    #[test]
    fn exhausted_quota_shows_account_or_ip_rule_and_login_only_when_signed_out() {
        for language in [Language::English, Language::Romanian] {
            i18n::set_current(language);
            for signed_in in [false, true] {
                let account = Account::fixture(View {
                    profile: signed_in.then(|| github_account::Profile {
                        login: "test-user".into(),
                        name: None,
                    }),
                    ..View::default()
                });
                let mut headers = reqwest::header::HeaderMap::new();
                headers.insert(
                    "x-ratelimit-limit",
                    if signed_in { "5000" } else { "60" }.parse().unwrap(),
                );
                headers.insert("x-ratelimit-remaining", "0".parse().unwrap());
                headers.insert(
                    "x-ratelimit-reset",
                    (chrono::Utc::now().timestamp() + 3600)
                        .to_string()
                        .parse()
                        .unwrap(),
                );
                account.observe(
                    &headers,
                    403,
                    &github_account::Access {
                        token: signed_in.then(|| zeroize::Zeroizing::new("test-token".into())),
                        epoch: 0,
                    },
                );
                let mut panel = AccountPanel::new(true);
                panel.account = Some(account);
                let ctx = egui::Context::default();
                let mut output = None;
                for _ in 0..3 {
                    output = Some(ctx.run(egui::RawInput::default(), |ctx| {
                        egui::CentralPanel::default().show(ctx, |ui| panel.banner(ui));
                    }));
                }
                let labels = texts(&output.unwrap().shapes);
                assert_eq!(
                    labels.contains(&t("Connect with GitHub").to_string()),
                    !signed_in
                );
                assert!(
                    labels.contains(
                        &t(if signed_in {
                            "Standard allowance: 5,000 requests/hour per account, not per IP."
                        } else {
                            "Anonymous allowance: 60 requests/hour per public IP."
                        })
                        .to_string()
                    )
                );
                assert!(
                    labels
                        .iter()
                        .any(|label| label.contains("00:") || label.contains("01:"))
                );
                assert!(panel.receiver.is_none());
            }
        }
    }
}
