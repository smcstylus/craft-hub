# Changelog

All notable changes to this project are documented in this file.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [0.7.0] - 2026-10-27

First public release, under the MIT licence. Needs Ubuntu 24.04 (x86_64) with X11 or Wayland and OpenGL; building from source needs Rust 1.88 or newer.

### Added
- Desktop manager for the 15 storytold Craft applications: catalog, release history with notes, install, update and remove for AppImage and Debian packages (SHA-256 verified), and side-by-side versions with separate profiles.
- Google Fonts catalog with previews and per-user installation.
- MCP connections to Codex, Claude Code, Claude Desktop and Kilo Code, a command-line interface that prints JSON, and an MCP server over stdio.
- GitHub device-flow sign-in with live API quota, system tray, automatic update checks, English and Romanian, light, gray and green themes.
- WebAssembly browser edition (catalog and release history).
- Ubuntu packages in `dist/` (`.deb`, `.tar.gz` with its own `install.sh`, `SHA256SUMS`) and `scripts/install.sh` for installing from source.
