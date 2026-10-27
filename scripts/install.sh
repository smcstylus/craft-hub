#!/usr/bin/env bash
# Craft Hub – install Craft Hub from source for the current user.
#
# @author    Mihai Calin Simion <simion.mihai.calin@gmail.com> | https://smcstylus.com
# @copyright Copyright (c) 2026 Mihai Calin Simion
# @license   MIT, see the LICENSE file
# @link      https://github.com/smcstylus/craft-hub
#
# Usage: scripts/install.sh               check the tools, build the release binary, install
#        scripts/install.sh --no-build    install an already built target/release/craft-hub
#        scripts/install.sh --uninstall   remove the app, the command, the menu entry and the icons
# Installs only Craft Hub. Does not modify other Craft apps.
set -euo pipefail
project_root="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)"
installer="$project_root/packaging/linux/install.sh"

case "${1:-}" in
    --uninstall) exec "$installer" --uninstall ;;
    --no-build) ;;
    "")
        cargo_bin="$(command -v cargo || true)"
        [[ -n "$cargo_bin" ]] || cargo_bin="${HOME:?HOME must be set}/.cargo/bin/cargo"
        if [[ ! -x "$cargo_bin" ]]; then
            echo 'Rust is missing. Install it with rustup, then run this script again:' >&2
            echo "  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh" >&2
            exit 1
        fi
        if ! command -v cc >/dev/null; then
            echo 'A C compiler is missing: sudo apt install build-essential pkg-config' >&2
            exit 1
        fi
        "$cargo_bin" build --manifest-path "$project_root/Cargo.toml" --release --locked
        ;;
    *) echo "Usage: $0 [--no-build | --uninstall]" >&2; exit 2 ;;
esac
# CARGO_TARGET_DIR is honoured when the binary was built elsewhere.
binary="${CARGO_TARGET_DIR:-$project_root/target}/release/craft-hub"
[[ -x "$binary" ]] || { echo 'Build the release binary first.' >&2; exit 1; }
CRAFT_HUB_BINARY="$binary" exec "$installer"
