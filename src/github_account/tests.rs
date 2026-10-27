// Craft Hub – offline tests for the GitHub sign-in flow.
//
// @author    Mihai Calin Simion <simion.mihai.calin@gmail.com> | https://smcstylus.com
// @copyright Copyright (c) 2026 Mihai Calin Simion
// @license   MIT, see the LICENSE file
// @link      https://github.com/smcstylus/craft-hub

use super::*;
use serde_json::json;
use std::{collections::VecDeque, sync::atomic::AtomicU64};

#[derive(Default)]
struct MemoryVault {
    data: Mutex<Option<String>>,
    fail: AtomicBool,
}
impl Vault for Arc<MemoryVault> {
    fn load(&self) -> Result<Option<Zeroizing<String>>> {
        if self.fail.load(Ordering::SeqCst) {
            bail!("locked");
        }
        Ok(self.data.lock().unwrap().clone().map(Zeroizing::new))
    }
    fn save(&self, s: &str) -> Result<()> {
        if self.fail.load(Ordering::SeqCst) {
            bail!("locked");
        }
        *self.data.lock().unwrap() = Some(s.into());
        Ok(())
    }
    fn delete(&self) -> Result<()> {
        if self.fail.load(Ordering::SeqCst) {
            bail!("locked");
        }
        *self.data.lock().unwrap() = None;
        Ok(())
    }
}
#[derive(Default)]
struct FakeClock {
    now: AtomicU64,
    waits: Mutex<Vec<u64>>,
}
impl Clock for Arc<FakeClock> {
    fn now(&self) -> u64 {
        self.now.load(Ordering::SeqCst)
    }
    fn wait(&self, seconds: u64, cancel: &AtomicBool) -> bool {
        self.waits.lock().unwrap().push(seconds);
        self.now.fetch_add(seconds, Ordering::SeqCst);
        !cancel.load(Ordering::SeqCst)
    }
}
type Call = (Endpoint, Option<String>, Vec<(String, String)>);
#[derive(Default)]
struct MockApi {
    replies: Mutex<VecDeque<(Endpoint, Reply)>>,
    calls: Mutex<Vec<Call>>,
}
impl Api for Arc<MockApi> {
    fn request(
        &self,
        endpoint: Endpoint,
        token: Option<&str>,
        form: &[(&str, &str)],
    ) -> Result<Reply> {
        self.calls.lock().unwrap().push((
            endpoint,
            token.map(str::to_owned),
            form.iter()
                .map(|(a, b)| (a.to_string(), b.to_string()))
                .collect(),
        ));
        let (expected, reply) = self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected network request");
        assert_eq!(endpoint, expected);
        Ok(reply)
    }
}
fn reply(value: serde_json::Value) -> Reply {
    Reply {
        status: 200,
        headers: headers(5000, 4999, 3600),
        body: Zeroizing::new(serde_json::to_vec(&value).unwrap()),
    }
}
fn headers(limit: u64, remaining: u64, reset: u64) -> HeaderMap {
    let mut h = HeaderMap::new();
    for (k, v) in [
        ("x-ratelimit-limit", limit),
        ("x-ratelimit-remaining", remaining),
        ("x-ratelimit-reset", reset),
    ] {
        h.insert(k, v.to_string().parse().unwrap());
    }
    h
}
fn device() -> Reply {
    reply(
        json!({"device_code":"private-device-code", "user_code":"ABCD-EFGH", "verification_uri":DEVICE_URL,"expires_in":900,"interval":5}),
    )
}
fn token(access: &str) -> Reply {
    reply(
        json!({"access_token":access,"token_type":"bearer","refresh_token":"private-refresh-token","scope":"offline_access","expires_in":28800,"refresh_token_expires_in":15897600}),
    )
}
fn user() -> Reply {
    reply(json!({"login":"test-user","name":"Test User"}))
}
fn fixture(
    responses: Vec<(Endpoint, Reply)>,
) -> (Account, Arc<MockApi>, Arc<MemoryVault>, Arc<FakeClock>) {
    let api = Arc::new(MockApi {
        replies: Mutex::new(responses.into()),
        ..Default::default()
    });
    let vault = Arc::new(MemoryVault::default());
    let clock = Arc::new(FakeClock::default());
    let account = Account(Arc::new(Inner {
        state: Mutex::new(State::default()),
        operation: Mutex::new(()),
        api: Box::new(api.clone()),
        vault: Box::new(vault.clone()),
        clock: Box::new(clock.clone()),
        environment: None,
    }));
    (account, api, vault, clock)
}

#[test]
fn device_login_obeys_pending_slowdown_and_only_commits_verified_profile() {
    let (account, api, vault, clock) = fixture(vec![
        (Endpoint::Device, device()),
        (
            Endpoint::Token,
            reply(json!({"error":"authorization_pending"})),
        ),
        (Endpoint::Token, reply(json!({"error":"slow_down"}))),
        (Endpoint::Token, token("test-access-one")),
        (Endpoint::User, user()),
    ]);
    account
        .login(true, &AtomicBool::new(false), |p| {
            assert_eq!(p.code, "ABCD-EFGH")
        })
        .unwrap();
    assert_eq!(*clock.waits.lock().unwrap(), vec![5, 5, 10]);
    assert_eq!(account.view().profile.unwrap().login, "test-user");
    assert!(account.view().remembered);
    assert!(
        vault
            .data
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .contains("test-access-one")
    );
    let calls = api.calls.lock().unwrap();
    assert_eq!(
        calls[0].2,
        vec![
            ("client_id".into(), CLIENT_ID.into()),
            ("scope".into(), "offline_access".into())
        ]
    );
    assert!(calls[..4].iter().all(|c| c.1.is_none()));
    assert_eq!(calls[4].1.as_deref(), Some("test-access-one"));
}

#[test]
fn cancellation_and_denial_never_save_credentials() {
    let (account, api, vault, _) = fixture(vec![(Endpoint::Device, device())]);
    let cancel = AtomicBool::new(false);
    assert!(
        account
            .login(true, &cancel, |_| cancel.store(true, Ordering::SeqCst))
            .is_err()
    );
    assert_eq!(api.calls.lock().unwrap().len(), 1);
    assert!(vault.data.lock().unwrap().is_none());
    let (account, _, vault, _) = fixture(vec![
        (Endpoint::Device, device()),
        (Endpoint::Token, reply(json!({"error":"access_denied"}))),
    ]);
    assert!(
        account
            .login(true, &AtomicBool::new(false), |_| {})
            .unwrap_err()
            .to_string()
            .contains("declined")
    );
    assert!(vault.data.lock().unwrap().is_none());
}

#[test]
fn untrusted_verification_urls_and_excessive_permissions_are_rejected() {
    let (account, _, vault, _) = fixture(vec![(
        Endpoint::Device,
        reply(
            json!({"device_code":"secret", "user_code":"ABCD-EFGH", "verification_uri":"https://evil.invalid/login", "expires_in":900}),
        ),
    )]);
    assert!(
        account
            .login(true, &AtomicBool::new(false), |_| panic!(
                "untrusted prompt"
            ))
            .is_err()
    );
    assert!(vault.data.lock().unwrap().is_none());
    let bad = reply(json!({"access_token":"test-access","token_type":"bearer","scope":"repo"}));
    assert!(token_reply(&bad).unwrap().into_tokens(0).is_err());
}

#[test]
fn token_refresh_rotates_both_secrets_and_checks_identity() {
    let (account, api, vault, _) = fixture(vec![
        (Endpoint::Token, token("rotated-access")),
        (Endpoint::User, user()),
    ]);
    *vault.data.lock().unwrap() = Some(
        serde_json::to_string(&Tokens {
            access: "old-access".into(),
            refresh: Some("old-refresh".into()),
            expires_at: Some(10),
            refresh_expires_at: Some(10000),
        })
        .unwrap(),
    );
    let access = account.access().unwrap();
    assert_eq!(
        access.token.as_deref().map(String::as_str),
        Some("rotated-access")
    );
    assert!(
        api.calls.lock().unwrap()[0]
            .2
            .contains(&("refresh_token".into(), "old-refresh".into()))
    );
    assert!(
        !vault
            .data
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .contains("old-refresh")
    );
}

#[test]
fn expired_refresh_token_requires_signin_without_network() {
    let (account, api, vault, _) = fixture(vec![]);
    *vault.data.lock().unwrap() = Some(
        serde_json::to_string(&Tokens {
            access: "old-access".into(),
            refresh: Some("old-refresh".into()),
            expires_at: Some(0),
            refresh_expires_at: Some(0),
        })
        .unwrap(),
    );
    assert!(account.access().is_err());
    assert!(account.view().profile.is_none());
    assert!(api.calls.lock().unwrap().is_empty());
}

#[test]
fn keyring_failure_is_session_only_and_logout_drops_memory_even_if_locked() {
    let (account, _, vault, _) = fixture(vec![
        (Endpoint::Device, device()),
        (Endpoint::Token, token("test-access")),
        (Endpoint::User, user()),
    ]);
    vault.fail.store(true, Ordering::SeqCst);
    account
        .login(true, &AtomicBool::new(false), |_| {})
        .unwrap();
    assert!(!account.view().remembered);
    assert!(
        account
            .view()
            .notice
            .unwrap()
            .contains("only for this session")
    );
    assert!(account.logout().is_err());
    assert!(account.view().profile.is_none());
    assert!(account.access().unwrap().token.is_none());
}

#[test]
fn rotated_credentials_survive_a_failed_profile_request() {
    let mut offline = user();
    offline.status = 503;
    let (account, _, vault, _) = fixture(vec![
        (Endpoint::Token, token("rotated-access")),
        (Endpoint::User, offline),
    ]);
    *vault.data.lock().unwrap() = Some(
        serde_json::to_string(&Tokens {
            access: "old-access".into(),
            refresh: Some("old-refresh".into()),
            expires_at: Some(10),
            refresh_expires_at: Some(10000),
        })
        .unwrap(),
    );
    assert!(account.access().is_err());
    assert!(
        vault
            .data
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .contains("rotated-access")
    );
    assert_eq!(
        account
            .access()
            .unwrap()
            .token
            .as_deref()
            .map(String::as_str),
        Some("rotated-access")
    );
    assert!(account.view().profile.is_none());
}

#[test]
fn excessive_poll_backoff_cannot_outlive_the_device_code() {
    let (account, _, vault, clock) = fixture(vec![
        (Endpoint::Device, device()),
        (
            Endpoint::Token,
            reply(json!({"error":"slow_down","interval":18446744073709551615u64})),
        ),
    ]);
    assert!(
        account
            .login(false, &AtomicBool::new(false), |_| {})
            .unwrap_err()
            .to_string()
            .contains("expired")
    );
    assert_eq!(*clock.waits.lock().unwrap(), vec![5, 895]);
    assert!(vault.data.lock().unwrap().is_none());
}

#[test]
fn session_only_login_does_not_require_an_available_keyring() {
    let (account, _, vault, _) = fixture(vec![
        (Endpoint::Device, device()),
        (Endpoint::Token, token("test-access")),
        (Endpoint::User, user()),
    ]);
    vault.fail.store(true, Ordering::SeqCst);
    account
        .login(false, &AtomicBool::new(false), |_| {})
        .unwrap();
    assert!(account.view().profile.is_some());
    assert!(!account.view().remembered);
    assert!(vault.data.lock().unwrap().is_none());
}

#[test]
fn logout_deletes_only_the_scoped_entry_and_ignores_stale_responses() {
    let (account, _, vault, _) = fixture(vec![
        (Endpoint::Device, device()),
        (Endpoint::Token, token("test-access")),
        (Endpoint::User, user()),
    ]);
    account
        .login(true, &AtomicBool::new(false), |_| {})
        .unwrap();
    let old = account.access().unwrap();
    account.logout().unwrap();
    account.observe(&headers(5000, 0, 3600), 403, &old);
    assert!(vault.data.lock().unwrap().is_none());
    assert!(account.view().quota.is_none());
    assert!(account.access().unwrap().token.is_none());
}

#[test]
fn rejected_credentials_clear_account_quota_and_ignore_inflight_responses() {
    let (account, _, _, _) = fixture(vec![
        (Endpoint::Device, device()),
        (Endpoint::Token, token("test-access")),
        (Endpoint::User, user()),
    ]);
    account
        .login(false, &AtomicBool::new(false), |_| {})
        .unwrap();
    let old = account.access().unwrap();
    account.observe(&headers(5000, 0, 3600), 401, &old);
    assert!(account.view().profile.is_none());
    assert!(account.view().quota.is_none());
    assert!(account.access().unwrap().token.is_none());
    account.observe(&headers(5000, 0, 3600), 403, &old);
    assert!(account.view().quota.is_none());
}

#[test]
fn server_time_not_local_clock_controls_real_countdown_and_304_updates_quota() {
    let mut h = headers(60, 0, 1577836860);
    h.insert("date", "Wed, 01 Jan 2020 00:00:00 GMT".parse().unwrap());
    h.insert("retry-after", "120".parse().unwrap());
    let mut q = quota_from_headers(&h, 403, false, 1).unwrap();
    assert_eq!(q.reset_seconds(), 60);
    assert_eq!(q.retry_seconds(), Some(120));
    q.observed = Instant::now() - Duration::from_secs(80);
    assert_eq!(q.reset_seconds(), 0);
    assert!(q.blocked());
    assert_eq!(countdown(3661), "01:01:01");
    let (account, _, _, _) = fixture(vec![]);
    account.observe(
        &headers(5000, 4995, 3600),
        304,
        &Access {
            token: Some(Zeroizing::new("test-token".into())),
            epoch: 0,
        },
    );
    assert_eq!(account.view().quota.unwrap().remaining, 4995);
}

#[test]
fn no_tokens_leak_to_ip_lookup_or_network_error_messages() {
    let (account, api, _, _) = fixture(vec![(Endpoint::Ip, reply(json!({"ip":"2001:db8::1"})))]);
    account.detect_ip().unwrap();
    assert_eq!(account.view().public_ip.as_deref(), Some("2001:db8::1"));
    assert!(api.calls.lock().unwrap()[0].1.is_none());
    let error = token_reply(&reply(json!("private-token-in-invalid-response")))
        .err()
        .unwrap()
        .to_string();
    assert!(!error.contains("private-token"));
}

#[test]
fn isolated_accounts_never_import_host_credentials_or_keyring() {
    let account = Account::isolated().unwrap();
    assert!(account.access().unwrap().token.is_none());
    assert!(account.view().profile.is_none());
}

#[test]
#[ignore = "Requests one GitHub device code and immediately cancels; never authorizes an account or saves tokens"]
fn live_device_code_configuration_smoke() {
    let account = Account::isolated().unwrap();
    let cancel = AtomicBool::new(false);
    let shown = AtomicBool::new(false);
    let result = account.login(false, &cancel, |_| {
        shown.store(true, Ordering::SeqCst);
        cancel.store(true, Ordering::SeqCst);
    });
    assert!(
        shown.load(Ordering::SeqCst),
        "GitHub did not issue a valid device prompt: {}",
        result.err().map(|e| e.to_string()).unwrap_or_default()
    );
    assert!(account.view().profile.is_none());
}
