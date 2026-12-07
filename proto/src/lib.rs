//! Wire protocol + secure channel shared by host and viewer.
//!
//! Handshake (all on one TCP connection):
//!   1. client -> host: `Hello` (pair with PIN, or reconnect with a saved token)
//!   2. both sides derive a 32-byte secret (SPAKE2 from the PIN, or HKDF from the token)
//!   3. both sides prove they know it (key confirmation), then switch to ChaCha20-Poly1305 frames
//!   4. after a PIN pairing the host sends a fresh random token; later connections need no PIN.

pub mod keys;
pub mod secure;

use serde::{Deserialize, Serialize};

pub const DEFAULT_PORT: u16 = 21120;
pub const SERVICE_TYPE: &str = "_lanview._tcp.local.";

#[derive(Serialize, Deserialize, Debug)]
pub enum Hello {
    /// First-time pairing with the 6-digit PIN. Carries the SPAKE2 message.
    Pair { spake: Vec<u8> },
    /// Reconnect with a saved token. `id` selects the token, `nonce` is a fresh random value.
    Token { id: [u8; 16], nonce: [u8; 16] },
}

#[derive(Serialize, Deserialize, Debug)]
pub enum HelloReply {
    Pair { spake: Vec<u8> },
    Token { nonce: [u8; 16] },
    Rejected(String),
}

/// Messages host -> viewer (after the handshake).
#[derive(Serialize, Deserialize, Debug)]
pub enum ServerMsg {
    /// A full JPEG frame of the captured display (fallback codec).
    Frame { width: u32, height: u32, jpeg: Vec<u8> },
    /// One H.264 access unit (Annex-B). `keyframe` frames can be decoded on their own.
    Video { width: u32, height: u32, keyframe: bool, data: Vec<u8> },
    /// Sent once after a PIN pairing: the viewer must store this and use it next time.
    NewToken { id: [u8; 16], token: [u8; 32] },
    /// A human-readable problem on the Mac (e.g. missing permission) to show in the viewer.
    Notice(String),
    /// Keep-alive while the screen is static (only sent to viewers that announced `Caps { ping: true }`),
    /// so the viewer can notice a dead link within seconds and reconnect.
    Ping,
    /// System audio from the Mac: interleaved 16-bit PCM (only sent after `ClientMsg::Audio(true)`).
    Audio { rate: u32, channels: u8, samples: Vec<i16> },
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum Button {
    Left,
    Right,
    Middle,
}

/// Messages viewer -> host.
#[derive(Serialize, Deserialize, Debug)]
pub enum ClientMsg {
    /// Absolute pointer position, normalised to 0.0..=1.0 of the remote screen.
    MouseMove { x: f32, y: f32 },
    MouseButton { button: Button, down: bool },
    /// Scroll in lines (trackpad deltas already converted by the viewer).
    Scroll { dx: f32, dy: f32 },
    /// Physical key as a Linux evdev code (see `host/src/keymap.rs`).
    Key { evdev: u16, down: bool },
    /// Stream settings. `h264` selects the codec; `quality` (1..=100) only applies to JPEG;
    /// `bitrate_kbps` only to H.264.
    Settings { h264: bool, quality: u8, fps: u8, bitrate_kbps: u32, remote_cursor: bool },
    /// The viewer lost sync (decode error / new window): send a keyframe now.
    RequestKeyframe,
    /// What this viewer understands. Sent once after `Settings`.
    Caps { ping: bool },
    /// Turn the Mac's sound on/off for this viewer.
    Audio(bool),
}
