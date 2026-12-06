//! Self-update from GitHub Releases (checks at startup; installs the .deb on Linux).
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::process::Command;

const REPO: &str = "Zellias/lanview";

#[derive(Clone, Debug)]
pub struct Release {
    pub version: String,
    pub deb_url: Option<String>,
    pub page: String,
}

#[derive(Deserialize)]
struct Gh {
    tag_name: String,
    html_url: String,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
}

fn parse(v: &str) -> Option<(u32, u32, u32)> {
    let mut it = v.trim_start_matches('v').split('.').map(|p| p.parse::<u32>().ok());
    Some((it.next()??, it.next()??, it.next()??))
}

fn current() -> String {
    // LANVIEW_TEST_VERSION lets me test the update banner without a real older build.
    std::env::var("LANVIEW_TEST_VERSION").unwrap_or_else(|_| env!("CARGO_PKG_VERSION").to_string())
}

fn arch() -> &'static str {
    if cfg!(target_arch = "aarch64") { "arm64" } else { "amd64" }
}

fn curl(args: &[&str]) -> Result<Vec<u8>> {
    let out = Command::new("curl").args(["-fsSL", "-H", "User-Agent: lanview"]).args(args).output().context("curl not found")?;
    if !out.status.success() {
        bail!("curl failed: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(out.stdout)
}

/// Returns the latest release if it is newer than this build.
pub fn check() -> Result<Option<Release>> {
    let body = curl(&[&format!("https://api.github.com/repos/{REPO}/releases/latest")])?;
    let gh: Gh = serde_json::from_slice(&body)?;
    let (Some(new), Some(cur)) = (parse(&gh.tag_name), parse(&current())) else { return Ok(None) };
    if new <= cur {
        return Ok(None);
    }
    let want = format!("_{}.deb", arch());
    let deb_url = gh.assets.iter().find(|a| a.name.ends_with(&want)).map(|a| a.browser_download_url.clone());
    Ok(Some(Release { version: gh.tag_name.trim_start_matches('v').to_string(), deb_url, page: gh.html_url }))
}

/// Download and install the update. Linux: .deb via polkit-authenticated apt. Elsewhere: open the release page.
pub fn install(r: &Release) -> Result<()> {
    #[cfg(target_os = "linux")]
    {
        let url = r.deb_url.as_deref().context("no .deb for this CPU in the release")?;
        let dir = std::env::temp_dir().join(format!("lanview-update-{}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        let deb = dir.join("lanview.deb");
        curl(&["-o", deb.to_str().unwrap(), url])?;
        let st = Command::new("pkexec").args(["apt-get", "install", "-y", deb.to_str().unwrap()]).status().context("pkexec not found")?;
        let _ = std::fs::remove_dir_all(&dir);
        if !st.success() {
            bail!("installation was cancelled or failed");
        }
        Command::new("lanview").spawn().context("restart failed")?;
        std::process::exit(0);
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = Command::new("open").arg(&r.page).status();
        Ok(())
    }
}
