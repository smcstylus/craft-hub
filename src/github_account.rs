// Craft Hub – GitHub device-flow sign-in and API quota.
//
// @author    Mihai Calin Simion <simion.mihai.calin@gmail.com> | https://smcstylus.com
// @copyright Copyright (c) 2026 Mihai Calin Simion
// @license   MIT, see the LICENSE file
// @link      https://github.com/smcstylus/craft-hub

//! GitHub public-client device login. Blocking operations belong on workers.
//! Tokens never enter snapshots, diagnostics, ordinary settings, or URLs.

use anyhow::{Context, Result, bail, ensure};
use reqwest::{blocking::Client, header::HeaderMap};
use serde::{Deserialize, Serialize};
use std::{
    io::Read,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

pub const CLIENT_ID: &str = "Ov23liuqbsxNgNNnvOeo";
pub const DEVICE_URL: &str = "https://github.com/login/device";
pub const PERMISSIONS_URL: &str =
    "https://github.com/settings/connections/applications/Ov23liuqbsxNgNNnvOeo";
const SERVICE: &str = "io.github.smcstylus.CraftHub.GitHub";

#[derive(Clone, Default)]
pub struct View {
    pub profile: Option<Profile>,
    pub quota: Option<Quota>,
    pub notice: Option<String>,
    pub public_ip: Option<String>,
    pub environment: bool,
    pub remembered: bool,
}

#[derive(Clone, Deserialize)]
pub struct Profile {
    pub login: String,
    pub name: Option<String>,
}

#[derive(Clone)]
pub struct Quota {
    pub limit: u64,
    pub remaining: u64,
    pub used: u64,
    pub reset_at: u64,
    pub authenticated: bool,
    observed: Instant,
    reset_wait: u64,
    retry_wait: Option<u64>,
}

impl Quota {
    pub fn reset_seconds(&self) -> u64 {
        self.reset_wait
            .saturating_sub(self.observed.elapsed().as_secs())
    }
    pub fn retry_seconds(&self) -> Option<u64> {
        self.retry_wait
            .map(|n| n.saturating_sub(self.observed.elapsed().as_secs()))
    }
    pub fn blocked(&self) -> bool {
        self.retry_seconds().is_some_and(|n| n > 0)
            || (self.remaining == 0 && self.reset_seconds() > 0)
    }
}

pub fn countdown(seconds: u64) -> String {
    format!(
        "{:02}:{:02}:{:02}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60
    )
}

#[derive(Clone)]
pub struct DevicePrompt {
    pub code: String,
    pub expires_at: Instant,
}

#[derive(Clone, Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
struct Tokens {
    access: String,
    refresh: Option<String>,
    expires_at: Option<u64>,
    refresh_expires_at: Option<u64>,
}

pub struct Access {
    pub token: Option<Zeroizing<String>>,
    pub epoch: u64,
}

#[derive(Default)]
struct State {
    view: View,
    tokens: Option<Tokens>,
    loaded: bool,
    environment_disabled: bool,
    epoch: u64,
}

#[derive(Clone)]
pub struct Account(Arc<Inner>);
struct Inner {
    state: Mutex<State>,
    operation: Mutex<()>,
    api: Box<dyn Api>,
    vault: Box<dyn Vault>,
    clock: Box<dyn Clock>,
    environment: Option<Zeroizing<String>>,
}

trait Vault: Send + Sync {
    fn load(&self) -> Result<Option<Zeroizing<String>>>;
    fn save(&self, value: &str) -> Result<()>;
    fn delete(&self) -> Result<()>;
}

struct KeyringVault;
impl KeyringVault {
    fn entry() -> Result<keyring::Entry> {
        keyring::Entry::new(SERVICE, CLIENT_ID)
            .map_err(|_| anyhow::anyhow!("System keyring is unavailable."))
    }
}
impl Vault for KeyringVault {
    fn load(&self) -> Result<Option<Zeroizing<String>>> {
        match Self::entry()?.get_password() {
            Ok(s) => Ok(Some(Zeroizing::new(s))),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(_) => bail!("System keyring is unavailable."),
        }
    }
    fn save(&self, value: &str) -> Result<()> {
        Self::entry()?
            .set_password(value)
            .map_err(|_| anyhow::anyhow!("System keyring is unavailable."))
    }
    fn delete(&self) -> Result<()> {
        match Self::entry()?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(_) => {
                bail!("The saved GitHub session could not be removed from the system keyring.")
            }
        }
    }
}

// Isolated backends and screenshots must never access the user's keyring/env.
struct SessionVault;
impl Vault for SessionVault {
    fn load(&self) -> Result<Option<Zeroizing<String>>> {
        Ok(None)
    }
    fn save(&self, _: &str) -> Result<()> {
        bail!("Session-only credential store")
    }
    fn delete(&self) -> Result<()> {
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Endpoint {
    Device,
    Token,
    User,
    Rate,
    Ip,
}
impl Endpoint {
    fn url(self) -> &'static str {
        match self {
            Self::Device => "https://github.com/login/device/code",
            Self::Token => "https://github.com/login/oauth/access_token",
            Self::User => "https://api.github.com/user",
            Self::Rate => "https://api.github.com/rate_limit",
            Self::Ip => "https://api64.ipify.org?format=json",
        }
    }
}
struct Reply {
    status: u16,
    headers: HeaderMap,
    body: Zeroizing<Vec<u8>>,
}
trait Api: Send + Sync {
    fn request(
        &self,
        endpoint: Endpoint,
        token: Option<&str>,
        form: &[(&str, &str)],
    ) -> Result<Reply>;
}
struct HttpApi(Client);
impl Api for HttpApi {
    fn request(
        &self,
        endpoint: Endpoint,
        token: Option<&str>,
        form: &[(&str, &str)],
    ) -> Result<Reply> {
        // Never attach a GitHub credential to the IP service or OAuth endpoints.
        ensure!(
            token.is_none() || matches!(endpoint, Endpoint::User | Endpoint::Rate),
            "Invalid credential destination"
        );
        let mut request = if matches!(endpoint, Endpoint::Device | Endpoint::Token) {
            self.0.post(endpoint.url()).form(form)
        } else {
            self.0.get(endpoint.url())
        };
        request = request
            .header("Accept", "application/json")
            .header("Cache-Control", "no-cache");
        if let Some(token) = token {
            request = request.bearer_auth(token);
        }
        let response = request.send().map_err(|_| {
            anyhow::anyhow!("Could not contact the authentication service. Please retry.")
        })?;
        let status = response.status().as_u16();
        let headers = response.headers().clone();
        let mut body = Zeroizing::new(Vec::new());
        response
            .take(64 * 1024 + 1)
            .read_to_end(&mut body)
            .map_err(|_| anyhow::anyhow!("Could not read the authentication response."))?;
        ensure!(
            body.len() <= 64 * 1024,
            "Authentication response exceeds the safety limit."
        );
        Ok(Reply {
            status,
            headers,
            body,
        })
    }
}

trait Clock: Send + Sync {
    fn now(&self) -> u64;
    fn wait(&self, seconds: u64, cancelled: &AtomicBool) -> bool;
}
struct RealClock;
impl Clock for RealClock {
    fn now(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
    }
    fn wait(&self, seconds: u64, cancelled: &AtomicBool) -> bool {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(seconds) {
            if cancelled.load(Ordering::SeqCst) {
                return false;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        !cancelled.load(Ordering::SeqCst)
    }
}

impl Account {
    pub fn shared() -> Result<Self> {
        static ACCOUNT: OnceLock<Account> = OnceLock::new();
        if let Some(account) = ACCOUNT.get() {
            return Ok(account.clone());
        }
        let mut account = Self::create(Box::new(KeyringVault))?;
        let environment = std::env::var("GITHUB_TOKEN")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                std::env::var("GH_TOKEN")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
            });
        if let Some(inner) = Arc::get_mut(&mut account.0) {
            inner.environment = environment.map(Zeroizing::new);
        }
        let _ = ACCOUNT.set(account);
        ACCOUNT
            .get()
            .cloned()
            .context("GitHub account initialization failed")
    }
    pub fn isolated() -> Result<Self> {
        Self::create(Box::new(SessionVault))
    }
    fn create(vault: Box<dyn Vault>) -> Result<Self> {
        let client = Client::builder()
            .user_agent(concat!("Craft-Hub/", env!("CARGO_PKG_VERSION")))
            .https_only(true)
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(20))
            .build()?;
        Ok(Self(Arc::new(Inner {
            state: Mutex::new(State::default()),
            operation: Mutex::new(()),
            api: Box::new(HttpApi(client)),
            vault,
            clock: Box::new(RealClock),
            environment: None,
        })))
    }
    pub fn view(&self) -> View {
        self.0
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .view
            .clone()
    }
    #[cfg(test)]
    pub fn fixture(view: View) -> Self {
        let account = Self::isolated().expect("isolated account fixture");
        account.state().view = view;
        account
    }
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.state.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn load(&self) {
        if self.state().loaded {
            return;
        }
        let saved = self.0.vault.load();
        let mut s = self.state();
        s.loaded = true;
        match saved {
            Ok(Some(json)) => match serde_json::from_str::<Tokens>(&json) {
                Ok(tokens) if valid_secret(&tokens.access) => {
                    s.tokens = Some(tokens);
                    s.view.remembered = true;
                }
                _ => s.view.notice = Some("Saved GitHub session is invalid. Connect again.".into()),
            },
            Ok(None) => {}
            Err(_) => {
                s.view.notice = Some(
                    "System keyring is unavailable. Sign-in will last only for this session."
                        .into(),
                )
            }
        }
        if s.tokens.is_none()
            && !s.environment_disabled
            && let Some(token) = &self.0.environment
            && valid_secret(token)
        {
            s.tokens = Some(Tokens {
                access: token.to_string(),
                refresh: None,
                expires_at: None,
                refresh_expires_at: None,
            });
            s.view.environment = true;
        }
    }
    /// Resolve a token lazily on a worker; rotate expiring device tokens before use.
    pub fn access(&self) -> Result<Access> {
        let _work = self.0.operation.lock().unwrap_or_else(|e| e.into_inner());
        self.load();
        let tokens = self.state().tokens.clone();
        if let Some(tokens) = tokens
            && tokens
                .expires_at
                .is_some_and(|t| t <= self.0.clock.now().saturating_add(60))
        {
            let refresh = tokens.refresh.as_deref().filter(|s| valid_secret(s));
            if refresh.is_none()
                || tokens
                    .refresh_expires_at
                    .is_some_and(|t| t <= self.0.clock.now())
            {
                self.expire();
                bail!("GitHub session expired. Connect again.");
            }
            let response = self.0.api.request(
                Endpoint::Token,
                None,
                &[
                    ("client_id", CLIENT_ID),
                    ("grant_type", "refresh_token"),
                    ("refresh_token", refresh.unwrap_or_default()),
                ],
            )?;
            let reply = token_reply(&response)?;
            if reply.error.as_deref() == Some("bad_refresh_token") {
                self.expire();
                bail!("GitHub session expired. Connect again.");
            }
            let updated = reply.into_tokens(self.0.clock.now())?;
            // Rotation invalidates the previous refresh token immediately. Keep
            // the replacement even if the subsequent profile request is offline.
            let remember = self.state().view.remembered;
            self.persist(&updated, remember);
            let epoch = {
                let mut s = self.state();
                s.tokens = Some(updated.clone());
                s.view.profile = None;
                s.view.quota = None;
                s.epoch += 1;
                s.epoch
            };
            let (user, _) = self.fetch_profile(&updated.access, Some(epoch))?;
            self.state().view.profile = Some(user);
        }
        let s = self.state();
        Ok(Access {
            token: s.tokens.as_ref().map(|t| Zeroizing::new(t.access.clone())),
            epoch: s.epoch,
        })
    }
    fn expire(&self) {
        let mut s = self.state();
        s.tokens = None;
        s.view.profile = None;
        s.view.quota = None;
        s.epoch += 1;
        s.environment_disabled = true;
        s.view.notice = Some("GitHub session expired. Connect again.".into());
    }
    fn persist(&self, tokens: &Tokens, remember: bool) {
        if !remember {
            return;
        }
        let saved = serde_json::to_string(tokens)
            .map(Zeroizing::new)
            .map_err(anyhow::Error::from)
            .and_then(|value| self.0.vault.save(&value));
        let mut s = self.state();
        s.view.remembered = saved.is_ok();
        if saved.is_err() {
            s.view.notice = Some(
                "System keyring is unavailable. Sign-in will last only for this session.".into(),
            );
        }
    }
    pub fn observe(&self, headers: &HeaderMap, status: u16, access: &Access) {
        let mut s = self.state();
        if s.epoch != access.epoch {
            return;
        }
        if let Some(quota) =
            quota_from_headers(headers, status, access.token.is_some(), self.0.clock.now())
        {
            s.view.quota = Some(quota);
        }
        if status == 401 {
            s.tokens = None;
            s.view.profile = None;
            // The rejected account's allowance no longer describes this session.
            s.view.quota = None;
            s.epoch += 1;
            s.environment_disabled = true;
            s.view.notice = Some("GitHub session expired. Connect again.".into());
        }
    }
    fn fetch_profile(&self, token: &str, epoch: Option<u64>) -> Result<(Profile, HeaderMap)> {
        let reply = self.0.api.request(Endpoint::User, Some(token), &[])?;
        if let Some(epoch) = epoch {
            let access = Access {
                token: Some(Zeroizing::new(token.into())),
                epoch,
            };
            self.observe(&reply.headers, reply.status, &access);
        }
        ensure!(
            reply.status == 200,
            "Could not verify the GitHub account. Please retry or connect again."
        );
        let profile: Profile = serde_json::from_slice(&reply.body)
            .map_err(|_| anyhow::anyhow!("Invalid GitHub profile response."))?;
        ensure!(
            !profile.login.is_empty()
                && profile.login.len() <= 39
                && profile
                    .login
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'-'),
            "Invalid GitHub profile response."
        );
        ensure!(
            profile
                .name
                .as_ref()
                .is_none_or(|s| s.len() <= 256 && !s.chars().any(char::is_control)),
            "Invalid GitHub profile response."
        );
        Ok((profile, reply.headers))
    }
    pub fn refresh_profile(&self) -> Result<()> {
        let access = self.access()?;
        if let Some(token) = &access.token {
            let (profile, _) = self.fetch_profile(token, Some(access.epoch))?;
            let mut s = self.state();
            if s.epoch == access.epoch {
                s.view.profile = Some(profile);
            }
        } else {
            let reply = self.0.api.request(Endpoint::Rate, None, &[])?;
            self.observe(&reply.headers, reply.status, &access);
            ensure!(
                reply.status == 200,
                "Could not read GitHub quota. Please retry."
            );
        }
        Ok(())
    }
    /// Login is explicit; only the verification code (never the device secret)
    /// crosses to the UI. Poll cadence and expiry are controlled by GitHub.
    pub fn login(
        &self,
        remember: bool,
        cancelled: &AtomicBool,
        show: impl Fn(DevicePrompt),
    ) -> Result<()> {
        let epoch = self.state().epoch;
        let reply = self.0.api.request(
            Endpoint::Device,
            None,
            &[("client_id", CLIENT_ID), ("scope", "offline_access")],
        )?;
        ensure!(
            reply.status == 200,
            "GitHub could not start sign-in. Check that Device Flow is enabled."
        );
        let device: Device = serde_json::from_slice(&reply.body)
            .map_err(|_| anyhow::anyhow!("Invalid GitHub sign-in response."))?;
        device.validate()?;
        check_cancel(cancelled)?;
        show(DevicePrompt {
            code: device.user_code.clone(),
            expires_at: Instant::now() + Duration::from_secs(device.expires_in),
        });
        let deadline = self.0.clock.now().saturating_add(device.expires_in);
        let mut interval = device.interval.unwrap_or(5).max(5);
        loop {
            let left = deadline.saturating_sub(self.0.clock.now());
            ensure!(left > 0, "GitHub sign-in code expired. Try again.");
            ensure!(
                self.0.clock.wait(interval.min(left), cancelled),
                "GitHub sign-in cancelled."
            );
            ensure!(
                self.0.clock.now() < deadline,
                "GitHub sign-in code expired. Try again."
            );
            let reply = self.0.api.request(
                Endpoint::Token,
                None,
                &[
                    ("client_id", CLIENT_ID),
                    ("device_code", &device.device_code),
                    ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                ],
            )?;
            if reply.status == 429 {
                interval = interval
                    .saturating_add(5)
                    .max(header_number(&reply.headers, "retry-after").unwrap_or(0));
                continue;
            }
            let result = token_reply(&reply)?;
            match result.error.as_deref() {
                Some("authorization_pending") => continue,
                Some("slow_down") => {
                    interval = interval.saturating_add(5).max(result.interval.unwrap_or(0));
                    continue;
                }
                Some("access_denied") => bail!("GitHub sign-in was declined."),
                Some("expired_token" | "token_expired") => {
                    bail!("GitHub sign-in code expired. Try again.")
                }
                Some(_) => bail!("GitHub sign-in failed. Please retry."),
                None => {}
            }
            check_cancel(cancelled)?;
            let tokens = result.into_tokens(self.0.clock.now())?;
            let _work = self.0.operation.lock().unwrap_or_else(|e| e.into_inner());
            ensure!(self.state().epoch == epoch, "GitHub sign-in cancelled.");
            let (profile, headers) = self.fetch_profile(&tokens.access, None)?;
            check_cancel(cancelled)?;
            if !remember && self.state().view.remembered {
                self.0.vault.delete()?;
            }
            self.persist(&tokens, remember);
            let mut s = self.state();
            s.tokens = Some(tokens);
            s.loaded = true;
            s.epoch += 1;
            s.view.profile = Some(profile);
            s.view.quota = quota_from_headers(&headers, 200, true, self.0.clock.now());
            s.view.environment = false;
            if !remember {
                s.view.remembered = false;
            }
            if s.view.remembered {
                s.view.notice = None;
            }
            return Ok(());
        }
    }
    pub fn logout(&self) -> Result<()> {
        let _work = self.0.operation.lock().unwrap_or_else(|e| e.into_inner());
        // Attempt deletion even if memory has already been cleared after expiry.
        let removed = self.0.vault.delete();
        let mut s = self.state();
        s.tokens = None;
        s.loaded = true;
        s.epoch += 1;
        s.environment_disabled = true;
        s.view = View::default();
        if removed.is_err() {
            s.view.notice = Some("Signed out here, but the saved session could not be removed. Unlock the keyring and retry logout, or revoke access on GitHub.".into());
        } else if self.0.environment.is_some() {
            s.view.notice =
                Some("Environment credentials are disabled until Craft Hub restarts.".into());
        }
        removed
    }
    pub fn detect_ip(&self) -> Result<()> {
        let reply = self.0.api.request(Endpoint::Ip, None, &[])?;
        ensure!(
            reply.status == 200,
            "Could not detect the public IP address."
        );
        #[derive(Deserialize)]
        struct Ip {
            ip: std::net::IpAddr,
        }
        let ip: Ip = serde_json::from_slice(&reply.body)
            .map_err(|_| anyhow::anyhow!("Invalid public IP response."))?;
        self.state().view.public_ip = Some(ip.ip.to_string());
        Ok(())
    }
}

fn valid_secret(s: &str) -> bool {
    !s.is_empty() && s.len() <= 4096 && s.bytes().all(|b| b.is_ascii_graphic())
}
fn check_cancel(cancelled: &AtomicBool) -> Result<()> {
    ensure!(
        !cancelled.load(Ordering::SeqCst),
        "GitHub sign-in cancelled."
    );
    Ok(())
}

#[derive(Deserialize, Zeroize, ZeroizeOnDrop)]
struct Device {
    device_code: String,
    user_code: String,
    verification_uri: String,
    expires_in: u64,
    interval: Option<u64>,
}
impl Device {
    fn validate(&self) -> Result<()> {
        ensure!(
            self.verification_uri == DEVICE_URL
                && valid_secret(&self.device_code)
                && (1..=1800).contains(&self.expires_in)
                && self.interval.unwrap_or(5) <= 300
                && (4..=32).contains(&self.user_code.len())
                && self
                    .user_code
                    .bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'-'),
            "Invalid GitHub sign-in response."
        );
        Ok(())
    }
}
#[derive(Deserialize, Zeroize, ZeroizeOnDrop)]
struct TokenReply {
    access_token: Option<String>,
    refresh_token: Option<String>,
    token_type: Option<String>,
    expires_in: Option<u64>,
    refresh_token_expires_in: Option<u64>,
    scope: Option<String>,
    error: Option<String>,
    interval: Option<u64>,
}
fn token_reply(reply: &Reply) -> Result<TokenReply> {
    ensure!(
        matches!(reply.status, 200 | 400),
        "GitHub sign-in service is unavailable. Please retry."
    );
    serde_json::from_slice(&reply.body)
        .map_err(|_| anyhow::anyhow!("Invalid GitHub token response."))
}
impl TokenReply {
    fn into_tokens(mut self, now: u64) -> Result<Tokens> {
        ensure!(
            self.error.is_none(),
            "GitHub could not renew the session. Please connect again."
        );
        ensure!(
            self.token_type
                .as_deref()
                .is_some_and(|t| t.eq_ignore_ascii_case("bearer")),
            "Invalid GitHub token response."
        );
        ensure!(
            self.scope
                .as_deref()
                .unwrap_or("")
                .split([',', ' '])
                .filter(|s| !s.is_empty())
                .all(|s| s == "offline_access"),
            "Unexpected GitHub permissions. Revoke the old Craft Hub grant and connect again."
        );
        let access = self
            .access_token
            .take()
            .filter(|s| valid_secret(s))
            .context("Invalid GitHub token response.")?;
        ensure!(
            self.refresh_token.as_ref().is_none_or(|s| valid_secret(s)),
            "Invalid GitHub token response."
        );
        ensure!(
            self.expires_in.is_none_or(|s| s > 0 && s <= 31_536_000),
            "Invalid GitHub token expiry."
        );
        Ok(Tokens {
            access,
            refresh: self.refresh_token.take(),
            expires_at: self.expires_in.map(|s| now.saturating_add(s)),
            refresh_expires_at: self.refresh_token_expires_in.map(|s| now.saturating_add(s)),
        })
    }
}

fn header_number(headers: &HeaderMap, key: &str) -> Option<u64> {
    headers.get(key)?.to_str().ok()?.parse().ok()
}
fn quota_from_headers(
    headers: &HeaderMap,
    status: u16,
    authenticated: bool,
    now: u64,
) -> Option<Quota> {
    let limit = header_number(headers, "x-ratelimit-limit")?;
    let remaining = header_number(headers, "x-ratelimit-remaining")?;
    let reset_at = header_number(headers, "x-ratelimit-reset")?;
    if remaining > limit {
        return None;
    }
    let server_now = headers
        .get("date")
        .and_then(|s| s.to_str().ok())
        .and_then(|s| chrono::DateTime::parse_from_rfc2822(s).ok())
        .and_then(|s| u64::try_from(s.timestamp()).ok())
        .unwrap_or(now);
    let retry_wait = header_number(headers, "retry-after").or_else(|| {
        headers
            .get("retry-after")
            .and_then(|s| s.to_str().ok())
            .and_then(|s| chrono::DateTime::parse_from_rfc2822(s).ok())
            .and_then(|s| u64::try_from(s.timestamp()).ok())
            .map(|t| t.saturating_sub(server_now))
    });
    Some(Quota {
        limit,
        remaining,
        used: header_number(headers, "x-ratelimit-used").unwrap_or(limit - remaining),
        reset_at,
        authenticated,
        observed: Instant::now(),
        reset_wait: reset_at.saturating_sub(server_now),
        retry_wait: if matches!(status, 403 | 429) {
            retry_wait
        } else {
            None
        },
    })
}

#[cfg(test)]
mod tests;
