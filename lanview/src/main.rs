//! LanView: one app for both machines.
//!   `lanview`            open the app (Mac: server checklist + client; elsewhere: client)
//!   `lanview run`        headless server (what the login item starts) – macOS only
//!   `lanview set-pin N`, `install`, `uninstall`, `check`, `forget-devices` – macOS server CLI

#[cfg(target_os = "macos")]
mod host;
mod gui;
mod update;
mod viewer;

use anyhow::Result;

const HOST_CMDS: &[&str] = &["run", "set-pin", "install", "uninstall", "check", "forget-devices", "bench-encode"];

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("probe") => viewer::probe(&args[1..]),
        Some("check-update") => {
            match update::check()? {
                Some(r) => println!("update available: {} ({})", r.version, r.page),
                None => println!("up to date"),
            }
            Ok(())
        }
        Some(c) if HOST_CMDS.contains(&c) => run_host(args),
        _ => gui::run(),
    }
}

#[cfg(target_os = "macos")]
fn run_host(args: Vec<String>) -> Result<()> {
    host::main(args)
}

#[cfg(not(target_os = "macos"))]
fn run_host(_: Vec<String>) -> Result<()> {
    anyhow::bail!("the server runs on the Mac; here just open LanView and connect")
}
