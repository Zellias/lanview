mod audio;
mod gpu;
mod keys;
pub mod net;

use eframe::egui::{self, Color32, Key, RichText, Sense, TextureHandle, TextureOptions};
use proto::{Button, ClientMsg, keys as pkeys};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU64, Ordering},
    mpsc,
};

#[derive(Default)]
struct Shared {
    /// Decoded frames waiting to be shown, oldest first (drawn one per screen refresh).
    frames: Mutex<std::collections::VecDeque<net::Frame>>,
    status: Mutex<String>,
    need_pin: AtomicBool,
    paired: AtomicBool,
    notice: Mutex<Option<String>>,
    decoded: AtomicU64,
    decode_us: AtomicU64,
}

struct Active {
    ctl: Arc<net::Control>,
    tx: mpsc::Sender<ClientMsg>,
    name: String,
}

pub struct ViewerPanel {
    hosts: Arc<Mutex<Vec<net::Target>>>,
    shared: Arc<Shared>,
    active: Option<Active>,
    manual: String,
    pin: String,
    message: Option<String>,
    texture: Option<TextureHandle>,
    gpu: Arc<gpu::YuvGpu>,
    /// Size of the picture currently shown and whether it is drawn by the GPU YUV path.
    picture: Option<(egui::Vec2, bool)>,
    backlog_since: Option<std::time::Instant>,
    upload_us_seen: u64,
    // prefs
    h264: bool,
    bitrate_mbps: u32,
    ctrl_as_cmd: bool,
    natural_scroll: bool,
    remote_cursor: bool,
    audio: bool,
    ui_us: u64,
    // input state
    prev_mods: egui::Modifiers,
    pressed_mods: Vec<u16>,
    last_pos: (f32, f32),
    fullscreen: bool,
    pending_target: Option<net::Dest>,
    stats: (std::time::Instant, u64, u64, u64, u32), // window start, decoded, decode_us, shown, shown count
    stats_text: String,
    shown: u64,
}

impl ViewerPanel {
    pub fn new(ctx: &egui::Context) -> Self {
        let hosts = Arc::new(Mutex::new(vec![]));
        let c = ctx.clone();
        net::browse(hosts.clone(), move || c.request_repaint());
        Self {
            hosts,
            shared: Arc::new(Shared::default()),
            active: None,
            manual: String::new(),
            pin: String::new(),
            message: None,
            texture: None,
            gpu: Arc::new(gpu::YuvGpu::default()),
            picture: None,
            backlog_since: None,
            upload_us_seen: 0,
            h264: true,
            bitrate_mbps: 20, // 40+ = highest quality, but big bursts on weak Wi-Fi
            ctrl_as_cmd: !cfg!(target_os = "macos"),
            natural_scroll: false,
            remote_cursor: false,
            audio: true,
            ui_us: 0,
            prev_mods: Default::default(),
            pressed_mods: vec![],
            last_pos: (-1.0, -1.0),
            fullscreen: false,
            pending_target: None,
            stats: (std::time::Instant::now(), 0, 0, 0, 0),
            stats_text: String::new(),
            shown: 0,
        }
        // Testing aid: LANVIEW_CONNECT=<ip[:port]> [LANVIEW_PIN=123456] connects at start-up.
        .with_autoconnect()
    }

    fn with_autoconnect(mut self) -> Self {
        if let Ok(addr) = std::env::var("LANVIEW_CONNECT") {
            self.pin = std::env::var("LANVIEW_PIN").unwrap_or_default();
            self.pending_target = Some(net::Dest::Arg(Some(addr)));
        }
        self
    }

    pub fn in_session(&self) -> bool {
        self.active.is_some()
    }

    fn prefs(&self) -> net::StreamPrefs {
        net::StreamPrefs { h264: self.h264, bitrate_kbps: self.bitrate_mbps * 1000, remote_cursor: self.remote_cursor, audio: self.audio }
    }

    fn connect(&mut self, ctx: &egui::Context, dest: net::Dest, name: String, pin: Option<String>) {
        let ctl = Arc::new(net::Control::default());
        let (tx, rx) = mpsc::channel();
        let shared = self.shared.clone();
        shared.need_pin.store(false, Ordering::SeqCst);
        shared.paired.store(false, Ordering::SeqCst);
        shared.frames.lock().unwrap().clear();
        *shared.notice.lock().unwrap() = None;
        let c = ctx.clone();
        let (ctl2, prefs) = (ctl.clone(), self.prefs());
        std::thread::spawn(move || {
            net::run(dest, pin, prefs, rx, ctl2, move |e| {
                match e {
                    net::Event::Frame(f) => {
                        shared.decoded.fetch_add(1, Ordering::Relaxed);
                        shared.decode_us.fetch_add(f.decode_us as u64, Ordering::Relaxed);
                        let mut q = shared.frames.lock().unwrap();
                        q.push_back(f);
                        while q.len() > 4 {
                            q.pop_front(); // window hidden / UI stalled: never build up lag
                        }
                    }
                    net::Event::Status(s) => *shared.status.lock().unwrap() = s,
                    net::Event::NeedPin => shared.need_pin.store(true, Ordering::SeqCst),
                    net::Event::Paired => shared.paired.store(true, Ordering::SeqCst),
                    net::Event::Notice(m) => *shared.notice.lock().unwrap() = Some(m),
                }
                c.request_repaint();
            });
        });
        self.active = Some(Active { ctl, tx, name });
        self.message = None;
    }

    fn disconnect(&mut self) {
        if let Some(a) = self.active.take() {
            a.ctl.disconnect();
        }
        self.release_mods();
        self.texture = None;
        self.picture = None;
        self.fullscreen = false;
    }

    fn release_mods(&mut self) {
        self.pressed_mods.clear();
        self.prev_mods = Default::default();
    }

    pub fn ui(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        if self.shared.need_pin.swap(false, Ordering::SeqCst) {
            self.disconnect();
            self.message = Some("This Mac doesn't know this laptop yet (or the pairing was reset). Enter the 6-digit PIN.".into());
        }
        if self.active.is_some() {
            self.session_ui(ui, &ctx);
        } else {
            self.connect_ui(ui, &ctx);
        }
        if let Some(dest) = self.pending_target.take() {
            let name = match &dest {
                net::Dest::Target(t) => t.name.clone(),
                net::Dest::Arg(a) => a.clone().unwrap_or_default(),
            };
            let pin = (self.pin.len() == 6).then(|| self.pin.clone());
            self.connect(&ctx, dest, name, pin);
        }
    }

    // ---------------------------------------------------------------- connect screen

    fn connect_ui(&mut self, ui: &mut egui::Ui, _ctx: &egui::Context) {
        ui.heading("Connect to your Mac");
        ui.label("See and control your Mac mini from this computer, over your home network.");
        ui.add_space(8.0);

        ui.group(|ui| {
            ui.label(RichText::new("What to do").strong());
            ui.label("1.  On the Mac, open LanView > \"This Mac (server)\" and finish its checklist.");
            ui.label("2.  Both computers must be on the same Wi-Fi / network.");
            ui.label("3.  Pick the Mac below (or type its IP) and press Connect.");
            ui.label("4.  The first time only, enter the 6-digit PIN you set on the Mac. After that it connects without a PIN.");
        });
        ui.add_space(8.0);

        if let Some(m) = &self.message {
            ui.colored_label(Color32::from_rgb(220, 140, 40), m);
            ui.add_space(4.0);
        }

        ui.label(RichText::new("Macs found on this network").strong());
        let hosts = self.hosts.lock().unwrap().clone();
        if hosts.is_empty() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Searching… (make sure LanView is running on the Mac)");
            });
        }
        let mut clicked: Option<net::Target> = None;
        for t in &hosts {
            let paired = pkeys::load_viewer_token(&t.name).is_some();
            ui.horizontal(|ui| {
                ui.label(format!("{}  ({})", t.name, t.addr.ip()));
                if paired {
                    ui.colored_label(Color32::from_rgb(60, 170, 90), "paired");
                }
                if ui.button("Connect").clicked() {
                    clicked = Some(t.clone());
                }
            });
        }

        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.label("Or type an address:");
            ui.add(egui::TextEdit::singleline(&mut self.manual).hint_text("192.168.1.20").desired_width(160.0));
            if ui.button("Connect").clicked() && !self.manual.trim().is_empty() {
                self.pending_target = Some(net::Dest::Arg(Some(self.manual.trim().to_string())));
            }
        });
        ui.horizontal(|ui| {
            ui.label("PIN (first time only):");
            ui.add(egui::TextEdit::singleline(&mut self.pin).password(true).char_limit(6).desired_width(80.0));
            self.pin.retain(|c| c.is_ascii_digit());
        });
        if let Some(t) = clicked {
            self.pending_target = Some(net::Dest::Target(t));
        }

        ui.add_space(10.0);
        ui.collapsing("Settings", |ui| {
            ui.checkbox(&mut self.h264, "H.264 video (smooth, low bandwidth)");
            ui.add(egui::Slider::new(&mut self.bitrate_mbps, 2..=100).text("max quality (Mbit/s, adapts to Wi-Fi)"));
            ui.checkbox(&mut self.ctrl_as_cmd, "Use Ctrl as Cmd on the Mac (Ctrl+C = copy)");
            ui.checkbox(&mut self.natural_scroll, "Reverse scroll direction");
            ui.checkbox(&mut self.audio, "Play the Mac's sound on this computer");
            ui.checkbox(&mut self.remote_cursor, "Draw the Mac's cursor in the picture (laggier; applies on next connect)");
        });
    }

    // ---------------------------------------------------------------- session screen

    fn session_ui(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let (name, status) = (
            self.active.as_ref().map(|a| a.name.clone()).unwrap_or_default(),
            self.shared.status.lock().unwrap().clone(),
        );

        if !self.fullscreen {
            ui.horizontal(|ui| {
                if ui.button("Disconnect").clicked() {
                    self.disconnect();
                    return;
                }
                if ui.button("Fullscreen").clicked() {
                    self.fullscreen = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(true));
                }
                let mut changed = false;
                changed |= ui.checkbox(&mut self.h264, "H.264").changed();
                changed |= ui.add(egui::Slider::new(&mut self.bitrate_mbps, 2..=100).text("max quality (Mbit/s, adapts to Wi-Fi)")).changed();
                if changed {
                    if let Some(a) = &self.active {
                        let _ = a.tx.send(self.prefs().message());
                    }
                }
                if ui.checkbox(&mut self.audio, "Sound").changed() {
                    if let Some(a) = &self.active {
                        let _ = a.tx.send(ClientMsg::Audio(self.audio));
                    }
                }
                ui.checkbox(&mut self.ctrl_as_cmd, "Ctrl = Cmd");
                ui.checkbox(&mut self.natural_scroll, "Reverse scroll");
                ui.separator();
                ui.label(format!("{name} – {status}"));
                ui.label(RichText::new(&self.stats_text).small().weak());
            });
            ui.label(RichText::new("Ctrl+Alt+F fullscreen · Ctrl+Alt+Q disconnect").small().weak());
            if let Some(n) = self.shared.notice.lock().unwrap().clone() {
                ui.colored_label(Color32::from_rgb(230, 150, 40), n);
            }
        }
        if self.active.is_none() {
            return;
        }

        // stats once per second: frames decoded (= what the Mac sent us), frames drawn, decode cost
        if self.stats.0.elapsed().as_secs_f64() >= 1.0 {
            let secs = self.stats.0.elapsed().as_secs_f64();
            let dec = self.shared.decoded.load(Ordering::Relaxed);
            let dus = self.shared.decode_us.load(Ordering::Relaxed);
            let (d_frames, d_us) = (dec - self.stats.1, dus - self.stats.2);
            self.stats_text = format!(
                "{:.0} fps received · {:.0} fps shown · decode {:.1} ms · upload {:.1} ms",
                d_frames as f64 / secs,
                (self.shown - self.stats.3) as f64 / secs,
                d_us as f64 / 1000.0 / d_frames.max(1) as f64,
                {
                    let up = self.gpu.upload_us.load(Ordering::Relaxed);
                    let gpu_us = up - self.upload_us_seen;
                    self.upload_us_seen = up;
                    (self.ui_us + gpu_us) as f64 / 1000.0 / (self.shown - self.stats.3).max(1) as f64
                }
            );
            if std::env::var_os("LANVIEW_DEBUG").is_some() {
                eprintln!("[viewer] {}", self.stats_text);
            }
            self.ui_us = 0;
            self.stats = (std::time::Instant::now(), dec, dus, self.shown, 0);
        }
        ctx.request_repaint_after(std::time::Duration::from_secs(1));

        // Show exactly one new frame per screen refresh, in order. Taking only the newest one
        // made the picture skip whenever two frames landed between two refreshes (network jitter),
        // which is what showed up as 40-50 fps. A small backlog is played out instead, and only
        // trimmed if it lingers, so latency stays at most one frame higher.
        let next = {
            let mut q = self.shared.frames.lock().unwrap();
            while q.len() > 2 {
                q.pop_front();
            }
            if q.len() > 1 {
                let since = *self.backlog_since.get_or_insert_with(std::time::Instant::now);
                if since.elapsed() > std::time::Duration::from_millis(300) {
                    q.pop_front();
                    self.backlog_since = None;
                }
            } else {
                self.backlog_since = None;
            }
            let f = q.pop_front();
            if !q.is_empty() {
                ctx.request_repaint(); // next one at the next refresh
            }
            f
        };
        if let Some(f) = next {
            self.shown += 1;
            let t_up = std::time::Instant::now();
            let size = egui::vec2(f.w as f32, f.h as f32);
            match f.pixels {
                net::Pixels::Yuv(p) if !self.gpu.failed() => {
                    self.gpu.set(p);
                    self.picture = Some((size, true));
                }
                other => {
                    let px = match other {
                        net::Pixels::Yuv(p) => p.to_rgba(),
                        net::Pixels::Rgba(px) => px,
                    };
                    let img = egui::ColorImage::new([f.w, f.h], px);
                    match &mut self.texture {
                        Some(t) => t.set(img, TextureOptions::LINEAR),
                        None => self.texture = Some(ctx.load_texture("remote", img, TextureOptions::LINEAR)),
                    }
                    self.picture = Some((size, false));
                }
            }
            self.ui_us += t_up.elapsed().as_micros() as u64;
        }

        let avail = ui.available_size();
        let (rect, resp) = ui.allocate_exact_size(avail, Sense::click_and_drag());
        ui.painter().rect_filled(rect, 0.0, Color32::BLACK);
        let Some((ts, on_gpu)) = self.picture else {
            ui.painter().text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                format!("{status}\nWaiting for the first picture…"),
                egui::FontId::proportional(18.0),
                Color32::GRAY,
            );
            return;
        };
        let scale = (rect.width() / ts.x).min(rect.height() / ts.y);
        let img_rect = egui::Rect::from_center_size(rect.center(), ts * scale);
        if on_gpu {
            ui.painter().add(self.gpu.callback(img_rect));
        } else if let Some(tex) = &self.texture {
            ui.painter().image(
                tex.id(),
                img_rect,
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                Color32::WHITE,
            );
        }

        // keep keyboard focus here and stop egui from using Tab/arrows/Esc for navigation
        resp.request_focus();
        ui.memory_mut(|m| {
            m.set_focus_lock_filter(
                resp.id,
                egui::EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: true },
            )
        });
        if resp.hovered() && self.remote_cursor {
            ctx.set_cursor_icon(egui::CursorIcon::None); // the Mac draws its own cursor in the picture
        }
        self.forward_input(ctx, img_rect);
    }

    fn send(&self, m: ClientMsg) {
        if let Some(a) = &self.active {
            let _ = a.tx.send(m);
        }
    }

    fn mod_code(&self, base: u16) -> u16 {
        if base == keys::EV_CTRL && self.ctrl_as_cmd { keys::EV_CMD } else { base }
    }

    fn forward_input(&mut self, ctx: &egui::Context, img: egui::Rect) {
        let (events, mods, focused) = ctx.input(|i| (i.events.clone(), i.modifiers, i.focused));
        if !focused {
            // window lost focus: release everything so nothing stays stuck on the Mac
            for code in std::mem::take(&mut self.pressed_mods) {
                self.send(ClientMsg::Key { evdev: code, down: false });
            }
            self.prev_mods = Default::default();
            return;
        }

        // local hotkeys (never forwarded)
        if mods.ctrl && mods.alt {
            if ctx.input(|i| i.key_pressed(Key::Q)) {
                self.disconnect();
                return;
            }
            if ctx.input(|i| i.key_pressed(Key::F)) {
                self.fullscreen = !self.fullscreen;
                ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(self.fullscreen));
                return;
            }
        }

        // modifier keys: egui only gives us their state, so diff it
        let want = [
            (mods.shift, keys::EV_SHIFT),
            (mods.ctrl, self.mod_code(keys::EV_CTRL)),
            (mods.alt, keys::EV_ALT),
        ];
        let had = [
            (self.prev_mods.shift, keys::EV_SHIFT),
            (self.prev_mods.ctrl, self.mod_code(keys::EV_CTRL)),
            (self.prev_mods.alt, keys::EV_ALT),
        ];
        for ((now, code), (before, _)) in want.iter().zip(had.iter()) {
            if now != before {
                self.send(ClientMsg::Key { evdev: *code, down: *now });
                if *now {
                    self.pressed_mods.push(*code);
                } else {
                    self.pressed_mods.retain(|c| c != code);
                }
            }
        }
        if mods.mac_cmd != self.prev_mods.mac_cmd {
            self.send(ClientMsg::Key { evdev: keys::EV_CMD, down: mods.mac_cmd });
        }
        self.prev_mods = mods;

        let norm = |p: egui::Pos2| {
            (
                ((p.x - img.min.x) / img.width()).clamp(0.0, 1.0),
                ((p.y - img.min.y) / img.height()).clamp(0.0, 1.0),
            )
        };
        for ev in events {
            match ev {
                egui::Event::PointerMoved(p) => {
                    let n = norm(p);
                    if n != self.last_pos {
                        self.last_pos = n;
                        self.send(ClientMsg::MouseMove { x: n.0, y: n.1 });
                    }
                }
                egui::Event::PointerButton { pos, button, pressed, .. } => {
                    if pressed && !img.contains(pos) {
                        continue;
                    }
                    let b = match button {
                        egui::PointerButton::Primary => Button::Left,
                        egui::PointerButton::Secondary => Button::Right,
                        egui::PointerButton::Middle => Button::Middle,
                        _ => continue,
                    };
                    let n = norm(pos);
                    self.send(ClientMsg::MouseMove { x: n.0, y: n.1 });
                    self.send(ClientMsg::MouseButton { button: b, down: pressed });
                }
                egui::Event::MouseWheel { unit, delta, .. } => {
                    let k = match unit {
                        egui::MouseWheelUnit::Line => 40.0,
                        egui::MouseWheelUnit::Page => 400.0,
                        egui::MouseWheelUnit::Point => 1.0,
                    };
                    let s = if self.natural_scroll { -k } else { k };
                    self.send(ClientMsg::Scroll { dx: delta.x * s, dy: delta.y * s });
                }
                egui::Event::Key { key, physical_key, pressed, .. } => {
                    if let Some(code) = keys::to_evdev(physical_key.unwrap_or(key)) {
                        if pressed {
                            if !self.pressed_mods.contains(&code) {
                                self.pressed_mods.push(code);
                            }
                        } else {
                            self.pressed_mods.retain(|&c| c != code);
                        }
                        self.send(ClientMsg::Key { evdev: code, down: pressed });
                    }
                }
                // egui turns Ctrl+C/X/V into these instead of key events
                egui::Event::Copy => self.tap(46),
                egui::Event::Cut => self.tap(45),
                egui::Event::Paste(_) => self.tap(47),
                _ => {}
            }
        }
    }

    fn tap(&self, evdev: u16) {
        self.send(ClientMsg::Key { evdev, down: true });
        self.send(ClientMsg::Key { evdev, down: false });
    }
}

/// Headless check: `lanview probe 192.168.1.20 [--pin 123456]` prints the received frame rate for 8 seconds.
pub fn probe(args: &[String]) -> anyhow::Result<()> {
    let addr = args.first().cloned();
    let pin = args.iter().position(|a| a == "--pin").and_then(|i| args.get(i + 1)).cloned();
    let (tx, rx) = mpsc::channel::<ClientMsg>();
    let (etx, erx) = mpsc::channel();
    let ctl = Arc::new(net::Control::default());
    let c2 = ctl.clone();
    let prefs = net::StreamPrefs { h264: std::env::var_os("LANVIEW_JPEG").is_none(), bitrate_kbps: 8000, remote_cursor: false, audio: std::env::var_os("LANVIEW_AUDIO").is_some() };
    std::thread::spawn(move || net::run(net::Dest::Arg(addr), pin, prefs, rx, c2, move |e| { let _ = etx.send(e); }));
    let _keep = tx;
    let (mut n, mut first, mut t0) = (0u32, true, std::time::Instant::now());
    let end = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while std::time::Instant::now() < end {
        match erx.recv_timeout(std::time::Duration::from_millis(500)) {
            Ok(net::Event::Frame(f)) => {
                if first { first = false; t0 = std::time::Instant::now(); println!("first frame {}x{}", f.w, f.h); } else { n += 1; }
            }
            Ok(net::Event::Notice(m)) => println!("notice: {m}"),
            Ok(net::Event::NeedPin) => { println!("PIN needed"); break; }
            Ok(net::Event::Status(s)) => eprintln!("status: {s}"),
            _ => {}
        }
    }
    ctl.disconnect();
    println!("received {:.1} fps", n as f64 / t0.elapsed().as_secs_f64());
    Ok(())
}
