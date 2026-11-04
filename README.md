<div align="center">

<img src="assets/craft-hub_256.png" alt="Craft Hub" width="96">

# Craft Hub

**An independent desktop manager for the storytold Craft applications: catalog, release history, installs, updates, Google Fonts and MCP connections, in one native Rust window.**

[![Rust](https://img.shields.io/badge/Rust-edition_2024-dea584?logo=rust&logoColor=white)](#requirements)
[![Ubuntu](https://img.shields.io/badge/Ubuntu-24.04-e95420?logo=ubuntu&logoColor=white)](#requirements)
[![i18n](https://img.shields.io/badge/i18n-EN_%C2%B7_RO-0a7ea4)](#features)
[![License: MIT](https://img.shields.io/badge/License-MIT-2ea44f)](LICENSE)

[What it does](#what-it-does) · [Requirements](#requirements) · [Install](#install) · [Features](#features) · [Configuration](#configuration)

</div>

---

<a href="media/readme/main.png"><img src="media/readme/main.png" alt="Apps screen with the Craft application cards" width="900"></a>

<sub>The Apps screen: the 17 Craft applications as cards with their latest published release, an Install button and Details.</sub>

Craft Hub is an independent, unofficial project. It is not an ArtCraft or Adobe product and is not affiliated with either; the Craft applications it manages belong to their respective authors.

## What it does

| | |
| --- | --- |
| 🧰 **App catalog**<br>The 17 Craft applications with categories, original icons, installed versions and every published GitHub release with its notes. | ⬆️ **Updates**<br>Semantic-version comparison against compatible releases; packages are installed only after their published SHA-256 matches. |
| 🔤 **Google Fonts**<br>Browse the official catalog, preview a family with your own text and install it for your user, with its license and a recoverable removal. | 🔌 **MCP connections**<br>Connect the installed Craft command-line tools, or Craft Hub itself, to Codex, Claude Code, Claude Desktop and Kilo Code. |
| 🗂 **Parallel versions**<br>Keep several AppImage releases side by side, each with its own XDG profile. | 🌍 **English and Romanian**<br>Follows the system language or a saved choice, plus light, gray and green themes. |

It also ships as a static WebAssembly site (catalog and release history only) and as a command-line tool that prints JSON and can run as an MCP server.

## Requirements

- **Ubuntu 24.04** on x86_64 (the tested system), X11 or Wayland with OpenGL/EGL.
- **To install a package:** nothing else; the `.deb` pulls in what it needs.
- **To build from source:** Rust 1.88 or newer (edition 2024; tested with 1.99.0), a C compiler and `pkg-config`. No Node frontend, Electron runtime or local web service.
- **Optional:** a StatusNotifierItem-capable panel for the tray icon, `pkexec` (PolicyKit) to install or remove `.deb` packages of other Craft apps, a Secret Service keyring (GNOME Keyring, KWallet) to remember a GitHub sign-in.

Installing and updating other Craft applications works for Linux **AppImage** and **Debian** packages. Other platforms and formats are shown for reference only. Some upstream projects have no Linux package or no release yet.

## Install

### Download (Ubuntu)

Get the files of the current version from [`dist/`](dist/) in this repository, or from the [Releases page](https://github.com/smcstylus/craft-hub/releases) (`<v>` is the version, e.g. `0.7.0`).

**`.deb` package** (system-wide, shows up in the applications menu):

```bash
sudo apt install ./craft-hub_<v>_amd64.deb
sudo apt remove craft-hub                       # uninstall
```

**`.tar.gz` archive** (your user only, no root, no compiler):

```bash
tar xzf craft-hub-<v>-linux-x86_64.tar.gz
cd craft-hub-<v>-linux-x86_64
./install.sh                                    # ./install.sh --uninstall to remove
```

Check the downloads against [`SHA256SUMS`](dist/SHA256SUMS) with `sha256sum -c SHA256SUMS --ignore-missing`.

### Install from source

#### Prerequisites

On a fresh Ubuntu 24.04:

```bash
sudo apt install git curl build-essential pkg-config
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh     # Rust; open a new terminal afterwards
```

#### Install

```bash
git clone https://github.com/smcstylus/craft-hub.git
cd craft-hub
./scripts/install.sh
```

The script checks the tools, builds the release binary (a few minutes the first time) and installs for your user only:

| Path | What |
|---|---|
| `~/Applications/ArtCraft/CraftHub/craft-hub` | the program (a previous different binary is kept in a `previous.*` folder) |
| `~/.local/bin/craft-hub` | the command (a symlink; an unrelated file with that name is never replaced) |
| `~/.local/share/applications/local.craft.hub.desktop` | menu entry, under Graphics |
| `~/.local/share/icons/hicolor/<size>/apps/local.craft.hub.*` | icons (SVG and PNG) |

Use `./scripts/install.sh --no-build` to install an already built `target/release/craft-hub`. It does not touch the other Craft applications.

### First run

Start **Craft Hub** from the applications menu or run `craft-hub`. There is nothing to set up: it shows the cached catalog at once and checks the official releases online in the background. Nothing is installed, updated or removed unless you ask for it.

### Update

Install the newer `.deb` the same way, or extract the newer `.tar.gz` and run its `./install.sh`. From source: `git pull && ./scripts/install.sh`.

## Features

### Apps

The cards above show each app's category, supported platforms, latest published version and date; use the category tabs, **Installed only** and the search box to narrow them down.

Every app has a **Details** page with all published releases, their notes, operating systems, architectures and package formats. The latest release shows its publication date; a missing date is shown as unavailable, never replaced by a repository activity time.

**Install this version** can replace the primary installation or **install as a separate version**: a clean profile, or a copy of the recognised config, data and state folders of another installed version (plugins are a separate opt-in; close the source app first). Separate versions live in `~/Applications/ArtCraft/CraftHubVersions/<app>/<release-hash>/`, are pinned and left out of **Update all**. This is XDG profile separation, not a sandbox, and plugins or newer settings may not suit an older release; prefer a clean profile when testing an old one.

An update replaces the installed AppImage or package and keeps no older copy; use a separate installation for several versions. Removed AppImages, and legacy launchers replaced by an installation, are archived in `~/Applications/ArtCraft/CraftHubBackups/`. Uninstalling an app never removes its documents or preferences. Debian removal asks for an exact restore package and refuses changes that would affect other packages.

### Updates

<a href="media/readme/updates.png"><img src="media/readme/updates.png" alt="Updates screen listing the latest releases" width="900"></a>

<sub>The Updates screen: every catalog app with its latest published release, install state and links.</sub>

The Updates page lists the latest published version of every catalog app, including apps that are not installed, pinned versions and prereleases. Only compatible updates of primary installations enter **Update all**, and an update keeps the package format already installed. Unknown versions are never reported as up to date, and prereleases need an explicit opt-in. Repository tags without a published release are not updates.

Checks run on every start, on **Check now** and hourly (change it in **Settings → Automatic update checks**: 1 hour, 6 hours, 12 hours, 1 day, 1 week or Disabled). A normal check asks only for each app's latest release, with ETags; the full history is loaded when you open **Details**. When GitHub's API rate limit is reached, the desktop app follows the public `releases/latest` redirect and reads that release's `SHA256SUMS.txt`; without a published checksum nothing is installed.

### Google Fonts

<a href="media/readme/fonts.png"><img src="media/readme/fonts.png" alt="Google Fonts screen with family cards" width="900"></a>

<sub>The Google Fonts screen: official families with category, license, Install family and Preview font.</sub>

Search and filter the official catalog; cards load their preview one at a time, reusing the verified local cache. **Preview font** opens an editable sample before or after installing. Fonts install per user in `~/.local/share/fonts/craft-hub/` together with their license; removal moves them to `~/.local/share/craft-hub/font-backups/`. The filter shows the fonts Craft Hub manages, not every font on the computer.

### MCP integrations

<a href="media/readme/mcp.png"><img src="media/readme/mcp.png" alt="MCP integrations screen" width="900"></a>

<sub>The MCP integrations screen: pick a client, then connect or disconnect each Craft app.</sub>

Pick a client, then **Connect**, **Reconnect** or **Disconnect** for the Craft app you want. Nothing is connected automatically, and the CLI is checked before it is registered. Restart the client afterwards; the saved status is not a live handshake.

| Client ID | User configuration |
| --- | --- |
| `codex` (default) | `~/.codex/config.toml`, or `$CODEX_HOME/config.toml` |
| `claude-code` | `~/.claude.json`, or `$CLAUDE_CONFIG_DIR/.claude.json` (user `mcpServers` only) |
| `claude-desktop` | `Claude/claude_desktop_config.json` in the user config directory |
| `kilo` | `~/.config/kilo/kilo.jsonc` (an existing `kilo.json` or `config.json` is also recognised) |
| `kilo-vscode-legacy`, `kilo-antigravity-legacy` | the editor's `kilocode.kilo-code` `mcp_settings.json`; shown only when detected |

Only the selected entry is edited: TOML keeps its comments, JSON and JSONC edits splice a single property, and a private `.craft-hub-mcp-backup-*` file beside the config holds the previous entry. For JSON clients a `.craft-hub-*.managed.json` receipt marks the entries Craft Hub owns, so unrelated or externally modified entries are refused rather than adopted. No permission or auto-approval policy is changed. Claude Desktop has no official Linux build: Craft Hub only edits the config directory of a compatible port that already created one.

### Signing in to GitHub

Anonymous GitHub API limits are usually 60 requests per hour per public IP; a signed-in account usually gets 5,000. Use **Connect with GitHub** in the top bar: copy the code, open GitHub, confirm. Craft Hub uses the GitHub Device Flow with its public client ID, never asks for your password, has no client secret and requests no repository write or private-repo permission. The dialog shows your verified username, the real allowance, the requests used and left, and a countdown to the reset.

**Remember on this device** keeps the session in the OS credential store (Secret Service), not in a settings file; if no keyring is available the sign-in stays in memory. **Log out of GitHub** deletes it, and **Manage GitHub permissions** opens the page where you can revoke the authorization. `GH_TOKEN` or `GITHUB_TOKEN` in the environment is used when there is no saved session. The optional **Detect public IP** button contacts `api64.ipify.org` only when clicked.

### Tray

On Linux/X11 with a StatusNotifierItem panel, closing the window hides it in the tray so scheduled checks keep running. Right-click the icon for **Show**, **About** or **Quit**; **Settings → Quit Craft Hub** also exits, waiting for a running install or download. If the tray cannot be registered, closing simply quits. Native Wayland also quits on close. Craft Hub does not register itself to start at login.

### Command line and MCP server

```bash
craft-hub list                       # local inventory and cached releases (JSON)
craft-hub refresh [--prereleases]    # check the official releases
craft-hub releases wordcraft --refresh
craft-hub fonts-refresh
craft-hub integrations [CLIENT]
craft-hub connect craft-hub kilo     # connect Craft Hub's own MCP server to a client
craft-hub install-parallel APP TAG ASSET [SOURCE_PATH] [--copy-plugins]
craft-hub launch APP PATH
craft-hub mcp                        # MCP server on stdin/stdout, no network port
```

`craft-hub --help` lists every command, and `man craft-hub` is installed with the `.deb`. The window, the CLI and the MCP server share one implementation (14 MCP tools), and localisation never changes a command, package name, path or protocol field. Release notes and technical diagnostics from upstream are shown in their original language.

### WebAssembly browser edition

A static Rust/egui site with the same catalog, translations and themes. It browses release history and links to downloads; installing apps and fonts and configuring MCP stay desktop-only, and there is no GitHub sign-in. Build and hosting notes: [packaging/web/README.md](packaging/web/README.md).

```bash
rustup target add wasm32-unknown-unknown
cargo install trunk --locked
bash scripts/build-web.sh
python3 -m http.server 8768 --bind 127.0.0.1 --directory dist/web      # then open http://127.0.0.1:8768/
```

## Configuration

| What | Where |
|---|---|
| Language, theme and update interval | `~/.config/craft-hub/settings.json` |
| Cached releases, backups, other manager data | `~/.local/share/craft-hub/` |
| Font catalog and preview cache | `~/.cache/craft-hub/` |
| Fonts installed by Craft Hub | `~/.local/share/fonts/craft-hub/` |
| Craft AppImages and the program itself (source/archive install) | `~/Applications/ArtCraft/` |

XDG variables are respected where they apply. In the window, **Settings** holds the update interval and the language (automatic, English or Romanian); the theme button at the top right selects system, Light gray, Dark gray or Dark green. `craft-hub language [auto|en|ro]` sets the language from a terminal.

Optional build input: `CRAFT_FONTS_DIR=/path/to/craft-fonts cargo build` embeds the fonts of a `craft-fonts` checkout. Distribute such a build only together with each font's license and the repository's attribution file.

## Uninstall

```bash
sudo apt remove craft-hub                  # installed from the .deb
./scripts/install.sh --uninstall           # installed from source (or ./install.sh --uninstall from the archive)
```

This removes the program, the command, the menu entry and the icons. Left in place: the settings and data folders above, installed fonts, every other Craft application with its profile, archived backups, and the MCP entries written into your clients (disconnect them in **MCP integrations** first if you want them gone). A GitHub session saved in the keyring is removed with **Log out of GitHub**.

## Build and test

```bash
cargo fmt --check
cargo test --locked
cargo clippy --all-targets --all-features --locked -- -D warnings
cargo build --release --locked
packaging/linux/build.sh                   # writes the .deb, the .tar.gz and SHA256SUMS to dist/
```

`cargo test --workspace --locked` also covers the browser edition. Opt-in smoke tests: `scripts/test-tray.py` (private X server and D-Bus) and `scripts/test-web.cjs` (Playwright with mocked GitHub). `packaging/linux/build.sh` needs `dpkg-deb` and runs `lintian --info --pedantic` when it is installed (`sudo apt install lintian`), failing on errors.

Source layout: `src/backend*` (catalog, GitHub releases, local installs), `src/fonts.rs`, `src/integrations*` (MCP clients), `src/mcp.rs`, `src/github_account*`, `src/ui*` (egui interface and tray), `src/i18n*` (translations), `apps/craft-hub-web` (WebAssembly edition). Translations are English-keyed TSV catalogs in `src/i18n/`; both catalogs change together and the tests reject missing keys and mismatched placeholders (see [src/i18n/README.md](src/i18n/README.md)).

## Links

- Repository: <https://github.com/smcstylus/craft-hub>
- Changelog: [CHANGELOG.md](CHANGELOG.md)
- Issues: <https://github.com/smcstylus/craft-hub/issues>

## License

MIT. See [LICENSE](LICENSE), and [NOTICE](NOTICE) for the parts that come from others.

© Mihai Calin Simion · [simion.mihai.calin@gmail.com](mailto:simion.mihai.calin@gmail.com) · [smcstylus.com](https://smcstylus.com) · [github.com/smcstylus](https://github.com/smcstylus)
