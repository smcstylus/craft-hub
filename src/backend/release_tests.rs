// Craft Hub – offline release-handling tests.
//
// @author    Mihai Calin Simion <simion.mihai.calin@gmail.com> | https://smcstylus.com
// @copyright Copyright (c) 2026 Mihai Calin Simion
// @license   MIT, see the LICENSE file
// @link      https://github.com/smcstylus/craft-hub

//! Offline HTTP fixtures. No credentials, real cache, installers or GitHub calls.
use super::*;
use std::{
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    thread,
};

struct Reply {
    route: &'static str,
    status: u16,
    headers: String,
    body: String,
    etag: Option<&'static str>,
}
fn reply(route: &'static str, status: u16, headers: &str, body: String) -> Reply {
    Reply {
        route,
        status,
        headers: headers.into(),
        body,
        etag: None,
    }
}
fn fixture(replies: Vec<Reply>) -> (tempfile::TempDir, Backend, thread::JoinHandle<()>) {
    let root = tempfile::tempdir().unwrap();
    let mut backend = Backend::at(root.path().into()).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    backend.test_origin = Some(origin.clone());
    backend.client = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let worker = thread::spawn(move || {
        for expected in replies {
            let deadline = std::time::Instant::now() + Duration::from_secs(8);
            let mut stream = loop {
                if let Ok((stream, _)) = listener.accept() {
                    break stream;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "No request for {}",
                    expected.route
                );
                thread::sleep(Duration::from_millis(5));
            };
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut request = String::new();
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" || line.is_empty() {
                    break;
                }
                request.push_str(&line);
            }
            assert_eq!(
                request.lines().next().unwrap(),
                format!("{} HTTP/1.1", expected.route)
            );
            let lower = request.to_ascii_lowercase();
            assert!(
                !lower.contains("authorization:"),
                "Fixture must never use real tokens"
            );
            if let Some(etag) = expected.etag {
                assert!(lower.contains(&format!("if-none-match: {etag}")));
            }
            let headers = expected.headers.replace("ORIGIN", &origin);
            write!(
                stream,
                "HTTP/1.1 {} Fixture\r\nContent-Length: {}\r\nConnection: close\r\n{}\r\n{}",
                expected.status,
                expected.body.len(),
                headers,
                expected.body
            )
            .unwrap();
        }
    });
    (root, backend, worker)
}
fn release(tag: &str, prerelease: bool) -> serde_json::Value {
    serde_json::json!({"tag_name":tag,"name":tag,"prerelease":prerelease,"draft":false,"published_at":"2026-10-10T00:00:00Z","body":"Notes","html_url":format!("https://github.com/storytold/wordcraft/releases/tag/{tag}"),"assets":[]})
}

#[test]
fn stable_checks_use_latest_and_its_own_etag_without_history_or_prereleases() {
    let mut unchanged = reply(
        "GET /api.github.com/repos/storytold/wordcraft/releases/latest",
        304,
        "",
        String::new(),
    );
    unchanged.etag = Some("\"stable\"");
    let (_root, backend, worker) = fixture(vec![
        reply(
            "GET /api.github.com/repos/storytold/wordcraft/releases/latest",
            200,
            "ETag: \"stable\"\r\n",
            release("v2.0.0", false).to_string(),
        ),
        unchanged,
    ]);
    let app = catalog::app("wordcraft").unwrap();
    let old: CachedApp =
        serde_json::from_value(serde_json::json!({"releases":[],"pages":[],"error":null})).unwrap();
    let first = backend.fetch_latest(app, &old, false, &|_| {}).unwrap();
    assert!(first.pages.is_empty() && first.preview.is_none());
    let second = backend.fetch_latest(app, &first, false, &|_| {}).unwrap();
    assert_eq!(second.releases[0].tag, "v2.0.0");
    worker.join().unwrap();
}

#[test]
fn preview_opt_in_reads_only_one_recent_page_and_preserves_existing_history() {
    let (_root, backend, worker) = fixture(vec![
        reply(
            "GET /api.github.com/repos/storytold/wordcraft/releases/latest",
            200,
            "ETag: \"stable\"\r\n",
            release("v1.0.0", false).to_string(),
        ),
        reply(
            "GET /api.github.com/repos/storytold/wordcraft/releases?per_page=30&page=1",
            200,
            "Link: <unused>; rel=\"next\"\r\nETag: \"preview\"\r\n",
            serde_json::json!([release("v2.0.0-rc.1", true)]).to_string(),
        ),
    ]);
    let app = catalog::app("wordcraft").unwrap();
    let first = backend
        .fetch_latest(app, &CachedApp::default(), false, &|_| {})
        .unwrap();
    let second = backend.fetch_latest(app, &first, true, &|_| {}).unwrap();
    assert_eq!(second.releases.len(), 2);
    assert_eq!(second.releases[0].tag, "v2.0.0-rc.1");
    assert!(second.stable.is_some() && second.preview.is_some() && second.pages.is_empty());
    worker.join().unwrap();
}

#[test]
fn explicit_history_failure_does_not_replace_cached_pages_or_complete_check_time() {
    let (_root, backend, worker) = fixture(vec![
        reply(
            "GET /api.github.com/repos/storytold/wordcraft/releases?per_page=100&page=1",
            200,
            "Link: <unused>; rel=\"next\"\r\n",
            serde_json::json!([release("v2.0.0", false)]).to_string(),
        ),
        reply(
            "GET /api.github.com/repos/storytold/wordcraft/releases?per_page=100&page=2",
            500,
            "",
            "{}".into(),
        ),
    ]);
    let cache = Cache {
        checked_at: 123,
        ..Default::default()
    };
    let path = backend.state.join("releases.json");
    local::write_json(&path, &cache).unwrap();
    let before = fs::read(&path).unwrap();
    assert!(backend.refresh_history("wordcraft", |_| {}).is_err());
    assert_eq!(fs::read(&path).unwrap(), before);
    worker.join().unwrap();
}

#[test]
fn history_is_explicit_paginated_and_retained_during_later_latest_checks() {
    let (_root, backend, worker) = fixture(vec![
        reply(
            "GET /api.github.com/repos/storytold/wordcraft/releases?per_page=100&page=1",
            200,
            "ETag: \"history\"\r\nLink: <unused>; rel=\"next\"\r\n",
            serde_json::json!([release("v2.0.0", false)]).to_string(),
        ),
        reply(
            "GET /api.github.com/repos/storytold/wordcraft/releases?per_page=100&page=2",
            200,
            "",
            serde_json::json!([release("v1.0.0", false)]).to_string(),
        ),
        reply(
            "GET /api.github.com/repos/storytold/wordcraft/releases/latest",
            200,
            "",
            release("v3.0.0", false).to_string(),
        ),
    ]);
    backend.refresh_history("wordcraft", |_| {}).unwrap();
    let (cache, _) = backend.load_cache();
    assert_eq!(cache.checked_at, 0);
    let old = &cache.apps["wordcraft"];
    assert!(old.history_checked_at > 0);
    let next = backend
        .fetch_latest(catalog::app("wordcraft").unwrap(), old, false, &|_| {})
        .unwrap();
    assert_eq!(next.releases.len(), 3);
    assert_eq!(next.pages.len(), 2);
    worker.join().unwrap();
}

#[test]
fn quota_fallback_discovers_and_downloads_with_mandatory_checksum_without_api() {
    use sha2::{Digest, Sha256};
    let bytes = "verified fixture";
    let manifest = format!(
        "{}  wordcraft-1.0.0-linux-x86_64.AppImage\n",
        hex::encode(Sha256::digest(bytes.as_bytes()))
    );
    let (_root, backend, worker) = fixture(vec![
        reply(
            "GET /api.github.com/repos/storytold/wordcraft/releases/latest",
            403,
            "X-RateLimit-Limit: 60\r\nX-RateLimit-Remaining: 0\r\nX-RateLimit-Reset: 4102444800\r\n",
            "{\"message\":\"API rate limit exceeded\"}".into(),
        ),
        reply(
            "HEAD /github.com/storytold/wordcraft/releases/latest",
            302,
            "Location: ORIGIN/github.com/storytold/wordcraft/releases/tag/v1.0.0\r\n",
            String::new(),
        ),
        reply(
            "HEAD /github.com/storytold/wordcraft/releases/tag/v1.0.0",
            200,
            "",
            String::new(),
        ),
        reply(
            "GET /github.com/storytold/wordcraft/releases/download/v1.0.0/SHA256SUMS.txt",
            200,
            "",
            manifest.clone(),
        ),
        reply(
            "GET /github.com/storytold/wordcraft/releases/download/v1.0.0/SHA256SUMS.txt",
            200,
            "",
            manifest,
        ),
        reply(
            "GET /github.com/storytold/wordcraft/releases/download/v1.0.0/wordcraft-1.0.0-linux-x86_64.AppImage",
            200,
            "",
            bytes.into(),
        ),
    ]);
    let app = catalog::app("wordcraft").unwrap();
    let discovered = backend
        .fetch_latest(app, &CachedApp::default(), false, &|_| {})
        .unwrap();
    assert_eq!(discovered.releases[0].tag, "v1.0.0");
    assert!(discovered.releases[0].published_at.is_empty());
    // Installation metadata must also survive the exhausted quota, not just discovery.
    let selected = backend.fetch_release(app, "v1.0.0").unwrap();
    assert!(selected.assets[0].digest.is_some());
    assert_eq!(selected.assets[0].size, 0);
    let mut dest = tempfile::tempfile().unwrap();
    backend
        .download(app, &selected, &selected.assets[0], &mut dest, &|_| {})
        .unwrap();
    worker.join().unwrap();
}
