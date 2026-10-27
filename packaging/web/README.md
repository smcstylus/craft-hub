# Craft Hub WebAssembly

This is a real Rust/egui browser application, following PdfCraft's Trunk static-site
model. Trunk generates the JavaScript loader and hashed WebAssembly file. There is
no server-side API, local native bridge, automatic installer, or handwritten JS
application frontend.

## Build and run

```sh
rustup target add wasm32-unknown-unknown
cargo install trunk --locked
bash scripts/build-web.sh
python3 -m http.server 8768 --bind 127.0.0.1 --directory dist/web
```

Open `http://127.0.0.1:8768/`. Alternatively, run `trunk serve` from
`apps/craft-hub-web` during development. Set `TRUNK=/path/to/trunk` when using a
nonstandard build-tool installation. Desktop builds remain the workspace default.
The Rust release build uses LTO. Trunk's optional wasm-opt pass is disabled because
its default Binaryen version rejects bulk-memory instructions emitted by the
current Rust toolchain; browsers still validate the WebAssembly module normally.

## Browser capabilities

- The same 15-app catalog, shared Rust release/version/platform types and rules,
  shared palettes (system, light, neutral dark gray, dark green), and shared EN/RO
  translation catalogs as desktop. Native disk/settings functions are excluded
  from the WebAssembly target.
- Asynchronous release discovery at each page load, on Check now, and hourly.
  Stable checks request only `/releases/latest`; previews require the explicit
  prerelease toggle and use one recent page per app. Full history is fetched only
  for the selected app on Details, not in bulk. Endpoint-specific ETags and
  `If-None-Match` revalidate latest/history responses; partial failures
  retain prior results and never advance the last-complete timestamp.
- Release history, published target OS/architecture filters, original GitHub
  release notes and package download links. Download links never execute packages.
- Browser-local preferences and release cache, scoped to the hosting origin.
  A disabled/full localStorage produces an explicit warning; the app keeps running.
- Google Fonts links and desktop-only MCP explanations. About and license texts
  are embedded offline, including maintainer-supplied contributor/model credits.

The browser cannot inspect installed applications, run apt, execute an AppImage,
install system fonts, or edit Codex settings. Those remain desktop functions.
There is no GitHub login/token storage in the web build. Logging into github.com
in another tab does not authenticate the API requests. Anonymous GitHub limits
still apply; use the official release links while the API quota is exhausted.
The native public-page redirect/SHA256SUMS fallback is not exposed in the browser:
GitHub's public pages/assets do not offer the required cross-origin fetch access.

## Static hosting

Upload the contents of `dist/web` to an HTTPS static host. Relative URLs support
both a domain root and a subdirectory such as `/tools/craft-hub/`. Serve `.wasm`
as `application/wasm`, and `.js` as `text/javascript`. Enable gzip or Brotli.
Hashed assets may be cached indefinitely; `index.html` must revalidate.
Example Netlify/Cloudflare header rules are included. No SharedArrayBuffer or
cross-origin isolation headers are required. Do not deploy with `file://`.

The browser needs WebAssembly and WebGL2. The loading screen reports a renderer
startup failure rather than silently showing an empty canvas. Browser security
or content blockers can prevent GitHub API calls; errors leave release links usable.

## Verification

```sh
cargo test --workspace --locked
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
cargo clippy -p craft-hub-web --target wasm32-unknown-unknown --locked -- -D warnings
cargo fmt --all --check
```

The browser smoke test in `scripts/test-web.cjs` uses Playwright and a private
browser context. Every GitHub request is mocked, including rate-limit responses;
it never spends the user's API quota or modifies desktop settings. It checks
fresh load/reload/manual refresh, cache preservation on errors, and screenshots.
