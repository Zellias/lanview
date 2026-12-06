#!/bin/bash
# Builds dist/LanView.app and dist/LanView.dmg.  Add --install to also copy it to /Applications.
set -euo pipefail
cd "$(dirname "$0")/../.."
VERSION=$(grep -m1 '^version' lanview/Cargo.toml | cut -d'"' -f2)
APP=dist/LanView.app

cargo build --release
rm -rf dist && mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp target/release/lanview "$APP/Contents/MacOS/lanview"

# icon: png -> iconset -> icns
ICONSET=$(mktemp -d)/LanView.iconset && mkdir -p "$ICONSET"
for s in 16 32 128 256 512; do
  sips -z $s $s packaging/icon/lanview-1024.png --out "$ICONSET/icon_${s}x${s}.png" >/dev/null
  sips -z $((s*2)) $((s*2)) packaging/icon/lanview-1024.png --out "$ICONSET/icon_${s}x${s}@2x.png" >/dev/null
done
iconutil -c icns "$ICONSET" -o "$APP/Contents/Resources/LanView.icns"

cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleName</key><string>LanView</string>
  <key>CFBundleDisplayName</key><string>LanView</string>
  <key>CFBundleIdentifier</key><string>local.lanview.app</string>
  <key>CFBundleExecutable</key><string>lanview</string>
  <key>CFBundleIconFile</key><string>LanView</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$VERSION</string>
  <key>CFBundleVersion</key><string>$VERSION</string>
  <key>LSMinimumSystemVersion</key><string>13.0</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.utilities</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSLocalNetworkUsageDescription</key><string>LanView finds and connects to your computers on the local network.</string>
  <key>NSBonjourServices</key><array><string>_lanview._tcp</string></array>
</dict></plist>
PLIST

# Ad-hoc signature (no Apple developer account needed) with a requirement based on the bundle id only.
# The default ad-hoc requirement is the binary's hash, which changes on every build and makes macOS
# forget the Screen Recording / Accessibility permissions after each update.
codesign --force --deep --sign - --identifier local.lanview.app \
  -r='designated => identifier "local.lanview.app"' "$APP"

# disk image with an Applications shortcut
STAGE=$(mktemp -d) && cp -R "$APP" "$STAGE/" && ln -s /Applications "$STAGE/Applications"
hdiutil create -quiet -volname LanView -srcfolder "$STAGE" -ov -format UDZO dist/LanView.dmg
echo "Built $APP and dist/LanView.dmg"

if [[ "${1:-}" == "--install" ]]; then
  pkill -x lanview 2>/dev/null || true
  rm -rf /Applications/LanView.app && cp -R "$APP" /Applications/LanView.app
  echo "Installed to /Applications/LanView.app"
fi
