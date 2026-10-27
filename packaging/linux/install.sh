#!/usr/bin/env bash
# Craft Hub – install Craft Hub for the current user (no root needed).
#
# @author    Mihai Calin Simion <simion.mihai.calin@gmail.com> | https://smcstylus.com
# @copyright Copyright (c) 2026 Mihai Calin Simion
# @license   MIT, see the LICENSE file
# @link      https://github.com/smcstylus/craft-hub
#
# Shipped inside the .tar.gz release (run it from the extracted folder, it needs
# no compiler) and used by scripts/install.sh for a source checkout.
# Usage: ./install.sh              install into ~/Applications/ArtCraft/CraftHub and ~/.local
#        ./install.sh --uninstall  remove the app, the command, the menu entry and the icons
#
# Installs only Craft Hub; the other Craft applications, their profiles, the
# settings in ~/.config/craft-hub and the data in ~/.local/share/craft-hub are
# never touched.
set -euo pipefail

here="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)"
# From a source checkout this script lives in packaging/linux/.
[[ -f "$here/craft-hub" || -f "$here/LICENSE" ]] || here="$(cd -- "$here/../.." && pwd -P)"
user_root="${HOME:?HOME must be set}"
data_root="${XDG_DATA_HOME:-$user_root/.local/share}"
install_root="$user_root/Applications/ArtCraft/CraftHub"
bin_root="$user_root/.local/bin"
desktop_root="$data_root/applications"
icon_root="$data_root/icons/hicolor"
binary="$install_root/craft-hub"
sizes="32 48 64 128 256"

# Paths are inserted into a desktop-entry template, not evaluated by a shell.
for root in "$user_root" "$data_root"; do
    [[ "$root" == /* && "$root" != / ]] || { echo 'Expected an absolute user directory.' >&2; exit 1; }
    case "$root" in *[\"\`\$\\\%\&\|]*|*$'\n'*|*$'\r'*) echo 'Unsupported character in install path.' >&2; exit 1;; esac
done

refresh_caches() {
    if command -v update-desktop-database >/dev/null; then update-desktop-database "$desktop_root" >/dev/null 2>&1 || true; fi
    if command -v gtk-update-icon-cache >/dev/null && [[ -f "$icon_root/index.theme" ]]; then
        gtk-update-icon-cache -q -t -f "$icon_root" || true
    fi
}

if [[ "${1:-}" == --uninstall ]]; then
    if [[ -L "$bin_root/craft-hub" && "$(readlink -- "$bin_root/craft-hub")" == "$binary" ]]; then
        rm -f -- "$bin_root/craft-hub"
    fi
    rm -f -- "$desktop_root/local.craft.hub.desktop" "$icon_root/scalable/apps/local.craft.hub.svg"
    for s in $sizes; do rm -f -- "$icon_root/${s}x${s}/apps/local.craft.hub.png"; done
    if [[ -d "$install_root" && ! -L "$install_root" ]]; then rm -rf -- "$install_root"; fi
    refresh_caches
    echo 'Craft Hub removed. Settings, data, fonts and other Craft apps were left in place.'
    exit 0
fi
[[ $# -eq 0 ]] || { echo "Usage: $0 [--uninstall]" >&2; exit 2; }

source_binary="${CRAFT_HUB_BINARY:-$here/craft-hub}"
[[ -x "$source_binary" ]] || source_binary="$here/target/release/craft-hub"
[[ -x "$source_binary" ]] || { echo 'No craft-hub binary found. Build it first: scripts/install.sh' >&2; exit 1; }

for root in "$install_root" "$bin_root" "$desktop_root" "$icon_root/scalable/apps"; do
    [[ ! -L "$root" ]] || { echo "Refusing redirected install directory: $root" >&2; exit 1; }
    mkdir -p -- "$root"
done
if [[ -e "$bin_root/craft-hub" || -L "$bin_root/craft-hub" ]]; then
    [[ -L "$bin_root/craft-hub" && "$(readlink -- "$bin_root/craft-hub")" == "$binary" ]] || {
        echo 'An unrelated ~/.local/bin/craft-hub exists; left unchanged.' >&2; exit 1;
    }
fi
[[ ! -L "$binary" ]] || { echo 'Refusing a redirected binary.' >&2; exit 1; }
[[ ! -L "$desktop_root/local.craft.hub.desktop" ]] || { echo 'Refusing a redirected launcher.' >&2; exit 1; }
if [[ -f "$binary" ]] && ! cmp -s -- "$binary" "$source_binary"; then
    backup_root="$(mktemp -d "$install_root/previous.XXXXXXXX")"
    cp -p -- "$binary" "$backup_root/craft-hub"
    echo "Previous Craft Hub binary preserved: $backup_root"
fi
staged_binary="$(mktemp "$install_root/.craft-hub.XXXXXXXX")"
install -m 755 -- "$source_binary" "$staged_binary"
mv -f -- "$staged_binary" "$binary"
if [[ ! -L "$bin_root/craft-hub" ]]; then
    ln -s -- "$binary" "$bin_root/craft-hub"
fi

# The icon files sit in assets/ in a checkout and next to this script in the archive.
assets="$here/assets"; [[ -d "$assets" ]] || assets="$here"
install -m 644 -- "$assets/craft-hub.svg" "$icon_root/scalable/apps/local.craft.hub.svg"
for s in $sizes; do
    install -d -- "$icon_root/${s}x${s}/apps"
    install -m 644 -- "$assets/craft-hub_$s.png" "$icon_root/${s}x${s}/apps/local.craft.hub.png"
done
install -m 644 -- "$here/LICENSE" "$install_root/LICENSE"
install -m 644 -- "$here/NOTICE" "$install_root/NOTICE"
install -m 644 -- "$assets/Outfit-OFL.txt" "$install_root/Outfit-OFL.txt"

template="$here/packaging/local.craft.hub.desktop.in"; [[ -f "$template" ]] || template="$here/local.craft.hub.desktop.in"
staged_desktop="$(mktemp "$desktop_root/local.craft.hub.XXXXXXXX.desktop")"
sed "s|@BINARY@|$binary|g" "$template" > "$staged_desktop"
chmod 644 -- "$staged_desktop"
if command -v desktop-file-validate >/dev/null; then desktop-file-validate "$staged_desktop"; fi
mv -f -- "$staged_desktop" "$desktop_root/local.craft.hub.desktop"
refresh_caches
echo "Craft Hub installed: $binary"
echo 'Start it from the application menu: Craft Hub.'
case ":$PATH:" in *":$bin_root:"*) ;; *) echo "Note: $bin_root is not on your PATH (the menu entry works anyway)." ;; esac
