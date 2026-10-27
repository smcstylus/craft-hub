#!/usr/bin/env bash
# Craft Hub – build the static WebAssembly site into dist/web.
#
# @author    Mihai Calin Simion <simion.mihai.calin@gmail.com> | https://smcstylus.com
# @copyright Copyright (c) 2026 Mihai Calin Simion
# @license   MIT, see the LICENSE file
# @link      https://github.com/smcstylus/craft-hub
# Generates only the static WebAssembly distribution. Never modifies native apps.
set -euo pipefail
project_root="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)"
trunk_bin="${TRUNK:-trunk}"
if ! command -v "$trunk_bin" >/dev/null 2>&1; then
    echo 'Install Trunk with cargo install trunk --locked, or set TRUNK to its executable.' >&2
    exit 1
fi
cd "$project_root/apps/craft-hub-web"
NO_COLOR=true "$trunk_bin" --skip-version-check build --release --locked
install -m 644 "$project_root/LICENSE" "$project_root/dist/web/LICENSE.txt"
install -m 644 "$project_root/NOTICE" "$project_root/dist/web/NOTICE.txt"
install -m 644 "$project_root/assets/Outfit-OFL.txt" "$project_root/dist/web/Outfit-OFL.txt"
install -m 644 "$project_root/packaging/web/_headers" "$project_root/dist/web/_headers"
echo "WebAssembly site ready: $project_root/dist/web"
