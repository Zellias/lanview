//! Tiny on-disk storage for the PIN and paired-device tokens (plain text, mode 0600).

use anyhow::{Context, Result, bail};
use std::{fs, io::Write, path::PathBuf};

pub fn config_dir() -> Result<PathBuf> {
    let home = std::env::var_os("HOME").context("HOME not set")?;
    let dir = PathBuf::from(home).join(".config").join("lanview");
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn unhex<const N: usize>(s: &str) -> Result<[u8; N]> {
    let s = s.trim();
    if s.len() != N * 2 {
        bail!("bad hex length");
    }
    let mut out = [0u8; N];
    for i in 0..N {
        out[i] = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16)?;
    }
    Ok(out)
}

pub fn write_private(path: &PathBuf, data: &str) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)?;
        f.write_all(data.as_bytes())?;
    }
    #[cfg(not(unix))]
    fs::write(path, data)?;
    Ok(())
}

// ---------- host side ----------

pub fn load_pin() -> Result<String> {
    let p = config_dir()?.join("pin");
    let pin = fs::read_to_string(&p)
        .with_context(|| "no PIN set yet; run `host set-pin 123456`")?;
    Ok(pin.trim().to_string())
}

pub fn save_pin(pin: &str) -> Result<()> {
    if pin.len() != 6 || !pin.chars().all(|c| c.is_ascii_digit()) {
        bail!("PIN must be exactly 6 digits");
    }
    write_private(&config_dir()?.join("pin"), pin)
}

/// Paired devices: one `idhex tokenhex` per line.
pub fn load_host_tokens() -> Vec<([u8; 16], [u8; 32])> {
    let Ok(dir) = config_dir() else { return vec![] };
    let Ok(text) = fs::read_to_string(dir.join("paired")) else { return vec![] };
    text.lines()
        .filter_map(|l| {
            let (a, b) = l.split_once(' ')?;
            Some((unhex::<16>(a).ok()?, unhex::<32>(b).ok()?))
        })
        .collect()
}

pub fn add_host_token(id: [u8; 16], token: [u8; 32]) -> Result<()> {
    let mut all = load_host_tokens();
    all.push((id, token));
    let text: String = all.iter().map(|(i, t)| format!("{} {}\n", hex(i), hex(t))).collect();
    write_private(&config_dir()?.join("paired"), &text)
}

pub fn forget_all_devices() -> Result<()> {
    write_private(&config_dir()?.join("paired"), "")
}

// ---------- viewer side ----------

/// Saved pairings on the viewer: `hostname idhex tokenhex` per line.
pub fn load_viewer_token(host: &str) -> Option<([u8; 16], [u8; 32])> {
    let text = fs::read_to_string(config_dir().ok()?.join("known_hosts")).ok()?;
    text.lines().find_map(|l| {
        let mut it = l.split(' ');
        if it.next()? != host {
            return None;
        }
        Some((unhex::<16>(it.next()?).ok()?, unhex::<32>(it.next()?).ok()?))
    })
}

pub fn save_viewer_token(host: &str, id: [u8; 16], token: [u8; 32]) -> Result<()> {
    let path = config_dir()?.join("known_hosts");
    let old = fs::read_to_string(&path).unwrap_or_default();
    let mut text: String = old
        .lines()
        .filter(|l| l.split(' ').next() != Some(host))
        .map(|l| format!("{l}\n"))
        .collect();
    text.push_str(&format!("{host} {} {}\n", hex(&id), hex(&token)));
    write_private(&path, &text)
}
