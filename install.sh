#!/bin/bash
# LanView installer for Ubuntu/Debian:
#   curl -fsSL https://raw.githubusercontent.com/Zellias/lanview/main/install.sh | bash
set -euo pipefail
REPO="Zellias/lanview"
ARCH=$(dpkg --print-architecture)
URL=$(curl -fsSL "https://api.github.com/repos/$REPO/releases/latest" \
  | grep -o "https://[^\"]*_${ARCH}\.deb" | head -n1)
[ -n "$URL" ] || { echo "No .deb for $ARCH found in the latest release of $REPO" >&2; exit 1; }
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
echo "Downloading $URL"
curl -fL --progress-bar -o "$TMP/lanview.deb" "$URL"
sudo apt-get install -y "$TMP/lanview.deb"
echo "Done. Open LanView from your applications menu (or run: lanview)."
