#!/bin/bash
# Run on Ubuntu/Debian. Builds dist/lanview_<version>_<arch>.deb  (install: sudo apt install ./dist/lanview_*.deb)
# Build deps:  sudo apt install build-essential pkg-config libxkbcommon-dev libwayland-dev libx11-dev libgl1-mesa-dev cmake
set -euo pipefail
cd "$(dirname "$0")/../.."
VERSION=$(grep -m1 '^version' lanview/Cargo.toml | cut -d'"' -f2)
ARCH=$(dpkg --print-architecture)
PKG=dist/lanview_${VERSION}_${ARCH}
cargo build --release
rm -rf "$PKG" && mkdir -p "$PKG/DEBIAN" "$PKG/usr/bin" "$PKG/usr/share/applications" "$PKG/usr/share/icons/hicolor/256x256/apps"
install -m755 target/release/lanview "$PKG/usr/bin/lanview"
install -m644 packaging/icon/lanview-256.png "$PKG/usr/share/icons/hicolor/256x256/apps/lanview.png"
cat > "$PKG/usr/share/applications/lanview.desktop" <<DESK
[Desktop Entry]
Type=Application
Name=LanView
Comment=See and control your Mac from this computer over your home network
Exec=lanview
Icon=lanview
Terminal=false
Categories=Network;RemoteAccess;
StartupWMClass=lanview
DESK
cat > "$PKG/DEBIAN/control" <<CTL
Package: lanview
Version: $VERSION
Section: net
Priority: optional
Architecture: $ARCH
Depends: curl, policykit-1 | pkexec, libc6, libxkbcommon0, libxkbcommon-x11-0, libwayland-client0, libx11-6, libgl1, libasound2t64 | libasound2
Maintainer: LanView <lanview@localhost>
Description: Personal LAN remote desktop viewer
 Connects to the LanView server on your Mac mini.
CTL
dpkg-deb --build --root-owner-group "$PKG" >/dev/null
echo "Built $PKG.deb"
