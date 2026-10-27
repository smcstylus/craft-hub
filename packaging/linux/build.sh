#!/bin/bash
# Craft Hub – build the Ubuntu packages (.deb and .tar.gz) into dist/.
#
# @author    Mihai Calin Simion <simion.mihai.calin@gmail.com> | https://smcstylus.com
# @copyright Copyright (c) 2026 Mihai Calin Simion
# @license   MIT, see the LICENSE file
# @link      https://github.com/smcstylus/craft-hub
#
# Usage: packaging/linux/build.sh
#        CARGO_TARGET_DIR=<dir> packaging/linux/build.sh   (build outside the tree)
# Output: dist/craft-hub_<v>_amd64.deb, dist/craft-hub-<v>-linux-x86_64.tar.gz, dist/SHA256SUMS
# The release binary is built with `cargo build --release --locked` first.
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
cd "$ROOT"

PKG=craft-hub
APP_ID=local.craft.hub
VER=$(sed -n '/^\[workspace.package\]/,/^\[/s/^version = "\(.*\)"/\1/p' Cargo.toml)
SIZES="32 48 64 128 256"
DIST="$ROOT/dist"
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT

command -v dpkg-deb >/dev/null || { echo "dpkg-deb is required (Debian/Ubuntu)." >&2; exit 1; }
command -v cargo >/dev/null || { echo "cargo is required (see the README, Prerequisites)." >&2; exit 1; }
[ -n "$VER" ] || { echo "no version in Cargo.toml" >&2; exit 1; }

TARGET="${CARGO_TARGET_DIR:-$ROOT/target}"
# Keep the builder's home, checkout and target paths out of the shipped binary (panic locations).
export RUSTFLAGS="${RUSTFLAGS:-} --remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=/cargo --remap-path-prefix=${RUSTUP_HOME:-$HOME/.rustup}=/rustup --remap-path-prefix=$TARGET=/target --remap-path-prefix=$ROOT=/build/$PKG --remap-path-prefix=$HOME=/home/builder"
nice -n 10 cargo build --release --locked
BINARY="$TARGET/release/craft-hub"
[ -x "$BINARY" ] || { echo "release binary not found: $BINARY" >&2; exit 1; }
# Same file for both packages, without the .comment section lintian objects to.
cp "$BINARY" "$WORK/craft-hub"
strip --strip-unneeded --remove-section=.comment "$WORK/craft-hub"

rm -rf "$DIST/$PKG"_* "$DIST/$PKG"-* "$DIST/SHA256SUMS"; mkdir -p "$DIST"

# ---- .deb ----
D="$WORK/deb"
install -Dm 755 "$WORK/craft-hub" "$D/usr/bin/$PKG"
install -d "$D/usr/share/applications"
sed "s|^Exec=.*|Exec=$PKG|; /^TryExec=/d" "packaging/$APP_ID.desktop.in" > "$D/usr/share/applications/$APP_ID.desktop"
chmod 644 "$D/usr/share/applications/$APP_ID.desktop"
install -Dm 644 "assets/craft-hub.svg" "$D/usr/share/icons/hicolor/scalable/apps/$APP_ID.svg"
for s in $SIZES; do
    install -Dm 644 "assets/craft-hub_$s.png" "$D/usr/share/icons/hicolor/${s}x${s}/apps/$APP_ID.png"
done
DOC="$D/usr/share/doc/$PKG"
mkdir -p "$DOC"
{
    echo "Upstream-Name: Craft Hub"
    echo "Source: https://github.com/smcstylus/craft-hub"
    echo
    cat LICENSE
    echo
    cat NOTICE
    echo
    cat assets/Outfit-OFL.txt
} > "$DOC/copyright"
gzip -9n -c CHANGELOG.md > "$DOC/changelog.gz"
# Debian changelog of the package itself (the upstream one is changelog.gz)
MAINT="Mihai Calin Simion <simion.mihai.calin@gmail.com>"
{
    echo "$PKG ($VER-1) noble; urgency=medium"
    echo
    echo "  * Package of upstream release $VER."
    echo
    echo " -- $MAINT  $(LC_ALL=C date -R)"
} | gzip -9n > "$DOC/changelog.Debian.gz"
chmod 644 "$DOC/copyright" "$DOC/changelog.gz" "$DOC/changelog.Debian.gz"

install -d "$D/usr/share/man/man1"
gzip -9n -c "packaging/linux/$PKG.1" > "$D/usr/share/man/man1/$PKG.1.gz"
chmod 644 "$D/usr/share/man/man1/$PKG.1.gz"

install -d "$D/usr/share/lintian/overrides"
cat > "$D/usr/share/lintian/overrides/$PKG" <<OVR
# Packaged for direct download, not for the Debian archive: no ITP bug exists.
$PKG: initial-upload-closes-no-bugs [usr/share/doc/$PKG/changelog.Debian.gz:*]
OVR
chmod 644 "$D/usr/share/lintian/overrides/$PKG"

SIZE_KB=$(du -sk "$D" | cut -f1)
mkdir -p "$D/DEBIAN"
cat > "$D/DEBIAN/control" <<CTL
Package: $PKG
Version: $VER-1
Architecture: amd64
Maintainer: $MAINT
Installed-Size: $SIZE_KB
Depends: libc6 (>= 2.39), libgcc-s1, libgl1, libegl1, libx11-6, libxcursor1, libxi6, libxrandr2, libxkbcommon0, libxkbcommon-x11-0, libwayland-client0
Recommends: pkexec, xdg-utils
Section: utils
Priority: optional
Homepage: https://github.com/smcstylus/craft-hub
Description: unofficial desktop manager for the storytold Craft applications
 Independent desktop app, written in Rust, that lists the Craft applications
 with their release history, installs and updates them from the official
 GitHub releases (SHA-256 verified), installs Google Fonts per user and
 connects the Craft command-line tools to Codex, Claude Code, Claude Desktop
 and Kilo Code through MCP. It is not an official ArtCraft or Adobe product.
CTL
cat > "$D/DEBIAN/postinst" <<'HOOK'
#!/bin/sh
set -e
command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database -q /usr/share/applications || true
command -v gtk-update-icon-cache >/dev/null 2>&1 && gtk-update-icon-cache -q -t -f /usr/share/icons/hicolor || true
exit 0
HOOK
cp "$D/DEBIAN/postinst" "$D/DEBIAN/postrm"
chmod 755 "$D/DEBIAN/postinst" "$D/DEBIAN/postrm"
find "$D" -type d -exec chmod 755 {} +
(cd "$D" && find usr -type f -print0 | sort -z | xargs -0 md5sum > DEBIAN/md5sums)
chmod 644 "$D/DEBIAN/md5sums"
nice -n 19 dpkg-deb --root-owner-group --build "$D" "$DIST/${PKG}_${VER}_amd64.deb" >/dev/null

if command -v lintian >/dev/null; then
    LOUT=$(nice -n 19 lintian --info --pedantic "$DIST/${PKG}_${VER}_amd64.deb" || true)
    echo "$LOUT"
    if grep -q '^E:' <<<"$LOUT"; then echo "lintian reported errors." >&2; exit 1; fi
else
    echo "lintian not installed; skipping the package check (sudo apt install lintian)."
fi

# ---- .tar.gz ----
NAME="$PKG-$VER-linux-x86_64"
T="$WORK/$NAME"
install -Dm 755 "$WORK/craft-hub" "$T/craft-hub"
install -m 755 packaging/linux/install.sh "$T/install.sh"
install -m 644 "packaging/$APP_ID.desktop.in" "$T/"
install -m 644 assets/craft-hub.svg assets/Outfit-OFL.txt "$T/"
for s in $SIZES; do install -m 644 "assets/craft-hub_$s.png" "$T/"; done
install -m 644 LICENSE NOTICE "$T/"
{
    echo "Craft Hub $VER"
    echo "Unofficial desktop manager for the storytold Craft applications."
    echo
    echo "Install for your user, no compiler needed: ./install.sh"
    echo "Remove it again: ./install.sh --uninstall"
    echo "Documentation: https://github.com/smcstylus/craft-hub"
} > "$T/README.txt"
chmod 644 "$T/README.txt"
find "$T" -type d -exec chmod 755 {} +
tar --owner=0 --group=0 --numeric-owner --sort=name -C "$WORK" -czf "$DIST/$NAME.tar.gz" "$NAME"

(cd "$DIST" && sha256sum "${PKG}_${VER}_amd64.deb" "$NAME.tar.gz" > SHA256SUMS)
ls -l "$DIST"
