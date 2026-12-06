# LanView

Personal LAN remote desktop in Rust, one app for both machines. Open it and it tells you what to do.
Mac mini = server (checklist: PIN, Screen Recording, Accessibility, start at login). Laptop = client
(finds the Mac by itself, asks for the PIN once). Video is H.264 (JPEG fallback), all traffic encrypted.

## Install
**Mac:**    `./packaging/macos/build-app.sh --install`   -> /Applications/LanView.app (+ dist/LanView.dmg)
**Ubuntu:** `./packaging/linux/build-deb.sh && sudo apt install ./dist/lanview_*.deb`
            (build deps: build-essential pkg-config cmake libxkbcommon-dev libwayland-dev libx11-dev libgl1-mesa-dev)
Rust is needed to build: https://rustup.rs

## Use
Mac: open LanView > "This Mac (server)", finish steps 1-4. Laptop: open LanView, pick the Mac, Connect.
In a session: Ctrl+Alt+F fullscreen, Ctrl+Alt+Q disconnect. "Ctrl = Cmd" makes Ctrl+C/V work like Cmd+C/V on the Mac.

## CLI (Mac)
`lanview run` headless server (the login item) | `set-pin 123456` | `install` | `uninstall` | `forget-devices` | `check`

## Code map
- `proto/`            messages (lib.rs), handshake + encryption (secure.rs), PIN/token storage (keys.rs)
- `lanview/src/host/` server: capture, H.264/JPEG encode, input injection, permissions, login item (macOS only)
- `lanview/src/viewer/` client: discovery, decode, input forwarding, session UI
- `lanview/src/gui/`  window + tabs + the Mac checklist
Config: ~/.config/lanview (PIN, paired devices), mode 0600.
