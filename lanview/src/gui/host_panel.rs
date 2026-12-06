//! "This Mac (server)" checklist. Only built on macOS.
use crate::host::{self, HostState, HostStatus, perm};
use eframe::egui::{self, Color32, RichText};
use proto::keys;
use std::{sync::{Arc, Mutex}, time::{Duration, Instant}};

pub struct HostPanel {
    status: HostStatus,
    pin_input: String,
    pin_set: bool,
    msg: Option<(bool, String)>,
    screen_ok: bool,
    ax_ok: bool,
    autostart: bool,
    autostart_stale: bool,
    paired: usize,
    last_poll: Instant,
}

const OK: Color32 = Color32::from_rgb(60, 170, 90);
const WARN: Color32 = Color32::from_rgb(220, 140, 40);

impl HostPanel {
    pub fn new(ctx: &egui::Context) -> Self {
        let status: HostStatus = Arc::new(Mutex::new(HostState::default()));
        let s = status.clone();
        let c = ctx.clone();
        // The server lives inside this app while it is open (and in the background service if enabled).
        std::thread::spawn(move || {
            // wait until a PIN exists so the server never starts unprotected
            while keys::load_pin().is_err() {
                std::thread::sleep(Duration::from_millis(500));
            }
            let _ = host::serve(s);
            c.request_repaint();
        });
        let mut p = Self {
            status,
            pin_input: String::new(),
            pin_set: false,
            msg: None,
            screen_ok: false,
            ax_ok: false,
            autostart: false,
            autostart_stale: false,
            paired: 0,
            last_poll: Instant::now() - Duration::from_secs(10),
        };
        p.poll();
        p
    }

    fn poll(&mut self) {
        self.pin_set = keys::load_pin().is_ok();
        self.screen_ok = perm::screen_recording_granted();
        self.ax_ok = perm::accessibility_granted();
        self.autostart = host::autostart_enabled();
        self.autostart_stale = self.autostart && !host::autostart_current();
        self.paired = keys::load_host_tokens().len();
        self.last_poll = Instant::now();
    }

    pub fn ui(&mut self, ui: &mut egui::Ui) {
        if self.last_poll.elapsed() > Duration::from_secs(1) {
            self.poll();
        }
        ui.ctx().request_repaint_after(Duration::from_secs(1));
        let st = self.status.lock().unwrap().clone();
        let serving = st.port.is_some() || st.already_running;

        ui.heading("This Mac is the server");
        ui.label("Finish this checklist once. Then open LanView on your laptop and connect.");
        ui.add_space(8.0);

        // 1 — PIN
        step(ui, 1, "Choose a 6-digit PIN", self.pin_set, |ui| {
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut self.pin_input).password(true).char_limit(6).desired_width(90.0).hint_text("123456"));
                self.pin_input.retain(|c| c.is_ascii_digit());
                if ui.button(if self.pin_set { "Change PIN" } else { "Save PIN" }).clicked() {
                    self.msg = Some(match keys::save_pin(&self.pin_input) {
                        Ok(()) => {
                            self.pin_input.clear();
                            self.pin_set = true;
                            (true, "PIN saved.".into())
                        }
                        Err(e) => (false, e.to_string()),
                    });
                }
            });
            ui.label(RichText::new("You enter it on the laptop the first time only.").small().weak());
        });

        // 2 — screen recording
        step(ui, 2, "Allow Screen Recording", self.screen_ok, |ui| {
            if ui.button("Open the setting").clicked() {
                perm::request_screen_recording();
            }
            ui.label(RichText::new("Switch LanView on in the list, then quit and reopen LanView.").small().weak());
        });

        // 3 — accessibility
        step(ui, 3, "Allow Accessibility (so the laptop can use the mouse and keyboard)", self.ax_ok, |ui| {
            if ui.button("Open the setting").clicked() {
                perm::open_accessibility_settings();
            }
            ui.label(RichText::new("Switch LanView on in the list.").small().weak());
        });

        // 4 — autostart
        step(ui, 4, "Start automatically when the Mac turns on", self.autostart && !self.autostart_stale, |ui| {
            if self.autostart_stale {
                ui.colored_label(WARN, "The login item runs an old copy of LanView, which can't get permissions. Fix it:");
                if ui.button("Update login item").clicked() {
                    self.msg = Some(match host::enable_autostart() {
                        Ok(()) => (true, "Login item updated. Now allow steps 2 and 3 for LanView.".into()),
                        Err(e) => (false, e.to_string()),
                    });
                    self.poll();
                }
                return;
            }
            let label = if self.autostart { "Turn off" } else { "Turn on" };
            if ui.button(label).clicked() {
                let r = if self.autostart { host::disable_autostart() } else { host::enable_autostart() };
                self.msg = Some(match r {
                    Ok(()) => (true, if self.autostart { "Autostart off.".into() } else { "Autostart on – LanView will run in the background at every login.".into() }),
                    Err(e) => (false, e.to_string()),
                });
                self.poll();
            }
            ui.label(RichText::new("Needed for headless use. Also turn on automatic login in System Settings > Users & Groups.").small().weak());
        });

        if let Some((ok, m)) = &self.msg {
            ui.colored_label(if *ok { OK } else { WARN }, m);
        }
        ui.add_space(10.0);
        ui.separator();

        let ready = self.pin_set && self.screen_ok && self.ax_ok && serving;
        if ready {
            ui.colored_label(OK, RichText::new("Ready").heading());
            ui.label(format!("On your laptop open LanView and pick “{}”, or type: {}", host::hostname(), local_ip()));
        } else {
            ui.colored_label(WARN, RichText::new("Not ready yet").heading());
            ui.label("Complete the numbered steps above.");
        }
        ui.add_space(6.0);
        if st.already_running {
            ui.label("Server: running in the background");
        } else if let Some(p) = st.port {
            ui.label(format!("Server: listening on port {p} (while this window is open)"));
        } else if let Some(e) = &st.error {
            ui.colored_label(WARN, format!("Server error: {e}"));
        } else if !self.pin_set {
            ui.label("Server: waiting for a PIN");
        }
        match &st.viewer {
            Some(v) => ui.colored_label(OK, format!("Laptop connected: {v}")),
            None => ui.label("No laptop connected right now."),
        };
        ui.horizontal(|ui| {
            ui.label(format!("Paired laptops: {}", self.paired));
            if self.paired > 0 && ui.button("Forget all").clicked() {
                let _ = keys::forget_all_devices();
                self.poll();
            }
        });
    }
}

fn step(ui: &mut egui::Ui, n: u32, title: &str, done: bool, body: impl FnOnce(&mut egui::Ui)) {
    ui.group(|ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            if done {
                ui.colored_label(OK, RichText::new("DONE").strong());
            } else {
                ui.colored_label(WARN, RichText::new(format!("{n}")).strong());
            }
            ui.label(RichText::new(title).strong());
        });
        if !done {
            body(ui);
        } else {
            ui.horizontal(|ui| {
                // allow redoing (e.g. change PIN / turn autostart off)
                body(ui);
            });
        }
    });
}

pub fn local_ip() -> String {
    std::net::UdpSocket::bind("0.0.0.0:0")
        .and_then(|s| s.connect("8.8.8.8:80").map(|_| s))
        .and_then(|s| s.local_addr())
        .map(|a| a.ip().to_string())
        .unwrap_or_else(|_| "this Mac's IP address".into())
}
