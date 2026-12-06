mod input;
mod keymap;
pub mod perm;

use anyhow::{Context, Result, bail};
use proto::{ClientMsg, DEFAULT_PORT, SERVICE_TYPE, ServerMsg, keys, secure};
use scap::{
    capturer::{Capturer, Options, Resolution},
    frame::{Frame, FrameType},
};
use std::{
    net::{TcpListener, TcpStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering},
    },
    time::{Duration, Instant},
};

#[derive(Default, Clone)]
pub struct HostState {
    pub port: Option<u16>,
    /// Another LanView process (the background service) already owns the port.
    pub already_running: bool,
    pub error: Option<String>,
    pub viewer: Option<String>,
}

pub type HostStatus = Arc<Mutex<HostState>>;

static FAILS: Mutex<(u32, Option<Instant>)> = Mutex::new((0, None));
static CURRENT: Mutex<Option<Arc<AtomicBool>>> = Mutex::new(None);

pub fn main(args: Vec<String>) -> Result<()> {
    match args.first().map(String::as_str) {
        Some("set-pin") => {
            let pin = args.get(1).context("usage: lanview set-pin 123456")?;
            keys::save_pin(pin)?;
            println!("PIN saved. Viewers must enter it once; after that they are remembered.");
            Ok(())
        }
        Some("forget-devices") => {
            keys::forget_all_devices()?;
            println!("All paired devices removed.");
            Ok(())
        }
        Some("check") => {
            println!("screen recording permission: {}", scap::has_permission());
            if !scap::has_permission() {
                scap::request_permission();
            }
            Ok(())
        }
        Some("bench-encode") => bench_encode(),
        Some("install") => install(),
        Some("uninstall") => uninstall(),
        Some("run") => run(),
        None => run(),
        Some(other) => bail!("unknown command {other}; use: run | set-pin <6 digits> | forget-devices | check"),
    }
}

fn advertise(port: u16) -> Result<mdns_sd::ServiceDaemon> {
    let name = hostname();
    let daemon = mdns_sd::ServiceDaemon::new()?;
    let info = mdns_sd::ServiceInfo::new(
        SERVICE_TYPE,
        &name,
        &format!("{name}.local."),
        "",
        port,
        None::<std::collections::HashMap<String, String>>,
    )?
    .enable_addr_auto();
    daemon.register(info)?;
    Ok(daemon)
}

fn run() -> Result<()> {
    keys::load_pin().context("set a PIN first: lanview set-pin 123456")?;
    serve(Default::default())
}

pub fn hostname() -> String {
    let mut buf = [0u8; 256];
    unsafe { libc::gethostname(buf.as_mut_ptr() as *mut _, buf.len()) };
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..end]).trim_end_matches(".local").to_string()
}

/// Run the server until the process exits. Used by the CLI/background service and by the GUI.
pub fn serve(status: HostStatus) -> Result<()> {
    if !scap::has_permission() {
        eprintln!("Screen Recording permission missing. Run `lanview check` and allow it in System Settings.");
        scap::request_permission();
    }
    let port = std::env::var("LANVIEW_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(DEFAULT_PORT);
    let listener = match TcpListener::bind(("0.0.0.0", port)) {
        Ok(l) => l,
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
            status.lock().unwrap().already_running = true;
            bail!("LanView server is already running in the background");
        }
        Err(e) => {
            status.lock().unwrap().error = Some(e.to_string());
            return Err(e.into());
        }
    };
    status.lock().unwrap().port = Some(port);
    if !perm::accessibility_granted() {
        perm::request_accessibility(); // shows macOS's own dialog once
    }
    let _mdns = advertise(port).map_err(|e| eprintln!("mDNS advertise failed: {e}")).ok();
    eprintln!("lanview host '{}' listening on port {port}", hostname());

    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        let status = status.clone();
        std::thread::spawn(move || {
            let peer = stream.peer_addr().map(|a| a.to_string()).unwrap_or_default();
            if let Err(e) = handle(stream, &status, &peer) {
                eprintln!("[{peer}] session ended: {e:#}");
            }
        });
    }
    Ok(())
}

fn pin_if_allowed() -> Option<String> {
    let mut f = FAILS.lock().unwrap();
    if let Some(until) = f.1 {
        if Instant::now() < until {
            return None;
        }
        *f = (0, None);
    }
    keys::load_pin().ok()
}

fn handle(stream: TcpStream, status: &HostStatus, peer: &str) -> Result<()> {
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    let pin = pin_if_allowed();
    let session = match secure::host_accept(stream.try_clone()?, pin.as_deref()) {
        Ok(s) => s,
        Err(e) => {
            let mut f = FAILS.lock().unwrap();
            f.0 += 1;
            if f.0 >= 5 {
                f.1 = Some(Instant::now() + Duration::from_secs(60));
                eprintln!("too many failed attempts: PIN pairing locked for 60s");
            }
            return Err(e);
        }
    };
    FAILS.lock().unwrap().0 = 0;
    stream.set_read_timeout(None)?;
    eprintln!("viewer connected (new pairing: {})", session.paired_now);
    status.lock().unwrap().viewer = Some(peer.to_string());

    // Only one viewer at a time: the newest one wins.
    let alive = Arc::new(AtomicBool::new(true));
    if let Some(old) = CURRENT.lock().unwrap().replace(alive.clone()) {
        old.store(false, Ordering::SeqCst);
    }

    let st = Arc::new(StreamSettings::default());

    // input thread
    let mut reader = session.reader;
    let (alive_r, st_r) = (alive.clone(), st.clone());
    let sock = stream.try_clone()?;
    std::thread::spawn(move || {
        let mut inj = input::Injector::new();
        while let Ok(msg) = reader.recv::<ClientMsg>() {
            match msg {
                ClientMsg::Settings { h264, quality, fps, bitrate_kbps } => {
                    st_r.quality.store(quality.clamp(10, 100), Ordering::Relaxed);
                    st_r.fps.store(fps.clamp(5, 60), Ordering::Relaxed);
                    st_r.bitrate_kbps.store(bitrate_kbps.clamp(500, 100_000), Ordering::Relaxed);
                    st_r.h264.store(h264, Ordering::Relaxed);
                    st_r.keyframe.store(true, Ordering::Relaxed);
                }
                ClientMsg::RequestKeyframe => st_r.keyframe.store(true, Ordering::Relaxed),
                other => inj.handle(other),
            }
        }
        alive_r.store(false, Ordering::SeqCst);
        let _ = sock.shutdown(std::net::Shutdown::Both);
    });

    let mut writer = session.writer;
    if !perm::accessibility_granted() {
        let _ = writer.send(&ServerMsg::Notice(
            "Mac: Accessibility is not allowed for LanView, so mouse and keyboard are blocked. On the Mac: open LanView > This Mac (server) > step 3.".into(),
        ));
    }
    let result = stream_screen(&mut writer, &alive, &st);
    if let Err(e) = &result {
        let _ = writer.send(&ServerMsg::Notice(format!("Mac: {e:#}")));
    }
    alive.store(false, Ordering::SeqCst);
    let _ = stream.shutdown(std::net::Shutdown::Both);
    {
        let mut s = status.lock().unwrap();
        if s.viewer.as_deref() == Some(peer) {
            s.viewer = None;
        }
    }
    result
}

fn resolution() -> Resolution {
    match std::env::var("LANVIEW_RES").as_deref() {
        Ok("720p") => Resolution::_720p,
        Ok("1440p") => Resolution::_1440p,
        Ok("2160p") => Resolution::_2160p,
        Ok("captured") => Resolution::Captured,
        _ => Resolution::_1080p,
    }
}

struct StreamSettings {
    h264: AtomicBool,
    quality: AtomicU8,
    fps: AtomicU8,
    bitrate_kbps: AtomicU32,
    keyframe: AtomicBool,
}

impl Default for StreamSettings {
    fn default() -> Self {
        Self {
            h264: AtomicBool::new(false),
            quality: AtomicU8::new(70),
            fps: AtomicU8::new(30),
            bitrate_kbps: AtomicU32::new(8000),
            keyframe: AtomicBool::new(true),
        }
    }
}

fn make_encoder(_w: usize, _h: usize, st: &StreamSettings) -> Result<openh264::encoder::Encoder> {
    use openh264::encoder::*;
    // Quality mode keeps every frame (bitrate mode + frame skipping dropped ~60% of frames in motion).
    // The "Mbit/s" slider picks how coarse the picture may get.
    let max_qp = match st.bitrate_kbps.load(Ordering::Relaxed) {
        20_000.. => 28,
        8_000.. => 34,
        4_000.. => 38,
        _ => 42,
    };
    let cfg = EncoderConfig::new()
        .usage_type(UsageType::ScreenContentRealTime)
        .max_frame_rate(FrameRate::from_hz(60.0))
        .rate_control_mode(RateControlMode::Quality)
        .skip_frames(false)
        .qp(QpRange::new(16, max_qp))
        .complexity(Complexity::Low)
        .intra_frame_period(IntraFramePeriod::from_num_frames(240))
        .num_threads(4);
    Ok(Encoder::with_api_config(openh264::OpenH264API::from_source(), cfg)?)
}

fn stream_screen(writer: &mut secure::SecureWriter, alive: &AtomicBool, st: &StreamSettings) -> Result<()> {
    let (quality, fps) = (&st.quality, &st.fps);
    let mut encoder: Option<(openh264::encoder::Encoder, usize, usize, u32)> = None;
    let mut cap = Capturer::build(Options {
        fps: 60,
        show_cursor: true,
        show_highlight: false,
        target: None,
        crop_area: None,
        output_type: FrameType::BGRAFrame,
        output_resolution: resolution(),
        excluded_targets: None,
    })
    .map_err(|e| anyhow::anyhow!("cannot start capture: {e}"))?;
    cap.start_capture();

    let mut last_sent = Instant::now() - Duration::from_secs(1);
    let debug = std::env::var_os("LANVIEW_DEBUG").is_some();
    let (mut stat_t, mut got, mut sent, mut bytes) = (Instant::now(), 0u32, 0u32, 0usize);
    let mut jpeg = Vec::with_capacity(512 * 1024);
    let result = (|| -> Result<()> {
        while alive.load(Ordering::SeqCst) {
            let frame = cap.get_next_frame().context("capture stopped")?;
            got += 1;
            let t_frame = Instant::now();
            if debug && stat_t.elapsed() >= Duration::from_secs(5) {
                let s = stat_t.elapsed().as_secs_f64();
                eprintln!("[stats] captured {:.1} fps, sent {:.1} fps, {:.1} Mbit/s", got as f64 / s, sent as f64 / s, bytes as f64 * 8.0 / 1e6 / s);
                (stat_t, got, sent, bytes) = (Instant::now(), 0, 0, 0);
            }
            if !alive.load(Ordering::SeqCst) {
                break;
            }
            let min_gap = Duration::from_micros(1_000_000 / fps.load(Ordering::Relaxed).max(1) as u64);
            // 4 ms of slack: otherwise capture cadence (e.g. every 19 ms) aliases against the cap and halves the rate
            if last_sent.elapsed() + Duration::from_millis(4) < min_gap {
                continue; // drop frames above the requested fps
            }
            let Frame::BGRA(f) = frame else { continue };
            let (w, h) = (f.width as usize, f.height as usize);
            if w == 0 || h == 0 || f.data.len() < w * h * 4 {
                continue;
            }
            let stride = f.data.len() / h;
            let packed: std::borrow::Cow<[u8]> = if stride == w * 4 {
                std::borrow::Cow::Borrowed(&f.data[..])
            } else {
                let mut v = Vec::with_capacity(w * h * 4);
                for row in 0..h {
                    v.extend_from_slice(&f.data[row * stride..row * stride + w * 4]);
                }
                std::borrow::Cow::Owned(v)
            };
            if st.h264.load(Ordering::Relaxed) {
                // (re)create the encoder when size or bitrate changes
                let kbps = st.bitrate_kbps.load(Ordering::Relaxed);
                if encoder.as_ref().is_none_or(|(_, ew, eh, ek)| (*ew, *eh, *ek) != (w & !1, h & !1, kbps)) {
                    encoder = Some((make_encoder(w, h, st)?, w & !1, h & !1, kbps));
                    st.keyframe.store(true, Ordering::Relaxed);
                }
                let (enc, ew, eh, _) = encoder.as_mut().unwrap();
                if st.keyframe.swap(false, Ordering::Relaxed) {
                    enc.force_intra_frame();
                }
                // H.264 needs even dimensions: crop one pixel row/column if odd.
                let src = openh264::formats::BgraSliceU8::new(&packed, (w, h));
                let yuv = openh264::formats::YUVBuffer::from_rgb8_source(src);
                let _ = (*ew, *eh);
                let bits = enc.encode(&yuv)?;
                let keyframe = matches!(bits.frame_type(), openh264::encoder::FrameType::IDR | openh264::encoder::FrameType::I);
                let data = bits.to_vec();
                if data.is_empty() {
                    continue;
                }
                bytes += data.len();
                sent += 1;
                writer.send(&ServerMsg::Video { width: w as u32, height: h as u32, keyframe, data })?;
            } else {
                jpeg.clear();
                jpeg_encoder::Encoder::new(&mut jpeg, quality.load(Ordering::Relaxed))
                    .encode(&packed, w as u16, h as u16, jpeg_encoder::ColorType::Bgra)?;
                writer.send(&ServerMsg::Frame { width: w as u32, height: h as u32, jpeg: jpeg.clone() })?;
            }
            last_sent = t_frame; // pace from when the frame arrived, not when encoding finished
        }
        Ok(())
    })();
    cap.stop_capture();
    result
}

const LABEL: &str = "local.lanview.host";

fn plist_path() -> Result<std::path::PathBuf> {
    let home = std::env::var_os("HOME").context("HOME")?;
    Ok(std::path::PathBuf::from(home).join("Library/LaunchAgents").join(format!("{LABEL}.plist")))
}

/// True if the login item exists AND launches this very executable (not a stale copy).
pub fn autostart_current() -> bool {
    let (Ok(p), Ok(exe)) = (plist_path(), std::env::current_exe()) else { return false };
    std::fs::read_to_string(p).map(|t| t.contains(&exe.to_string_lossy().to_string())).unwrap_or(false)
}

pub fn autostart_enabled() -> bool {
    plist_path().map(|p| p.exists()).unwrap_or(false)
}

fn install() -> Result<()> {
    keys::load_pin().context("set a PIN first: lanview set-pin 123456")?;
    enable_autostart()
}

/// Register a LaunchAgent that keeps the server running at login.
/// Inside LanView.app the bundle's own executable is used (so macOS permissions stay with the app);
/// otherwise the binary is copied to ~/.local/bin.
pub fn enable_autostart() -> Result<()> {
    let home = std::env::var("HOME")?;
    let exe = std::env::current_exe()?;
    let dest = if exe.to_string_lossy().contains(".app/Contents/MacOS") {
        exe
    } else {
        let dest = std::path::PathBuf::from(&home).join(".local/bin/lanview");
        std::fs::create_dir_all(dest.parent().unwrap())?;
        std::fs::copy(&exe, &dest)?;
        dest
    };
    let log = format!("{home}/Library/Logs/lanview.log");
    let plist = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>Label</key><string>{LABEL}</string>
  <key>ProgramArguments</key><array><string>{}</string><string>run</string></array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><true/>
  <key>ProcessType</key><string>Interactive</string>
  <key>StandardOutPath</key><string>{log}</string>
  <key>StandardErrorPath</key><string>{log}</string>
</dict></plist>
"#,
        dest.display()
    );
    let p = plist_path()?;
    std::fs::create_dir_all(p.parent().unwrap())?;
    std::fs::write(&p, plist)?;
    let uid = unsafe { libc::getuid() };
    let domain = format!("gui/{uid}");
    let _ = std::process::Command::new("launchctl").args(["bootout", &domain, p.to_str().unwrap()]).status();
    let st = std::process::Command::new("launchctl").args(["bootstrap", &domain, p.to_str().unwrap()]).status()?;
    if !st.success() {
        bail!("launchctl bootstrap failed");
    }
    println!("Installed. Binary: {}\nLog: {log}", dest.display());
    println!("Now grant it Screen Recording and Accessibility in System Settings > Privacy & Security.");
    Ok(())
}

pub fn disable_autostart() -> Result<()> {
    uninstall()
}

fn uninstall() -> Result<()> {
    let p = plist_path()?;
    let uid = unsafe { libc::getuid() };
    let _ = std::process::Command::new("launchctl").args(["bootout", &format!("gui/{uid}"), p.to_str().unwrap()]).status();
    let _ = std::fs::remove_file(&p);
    println!("Service removed.");
    Ok(())
}

/// Synthetic 1080p motion through the encoder with different settings: `lanview bench-encode`.
fn bench_encode() -> Result<()> {
    use openh264::encoder::*;
    let (w, h) = (1920usize, 1080usize);
    let frame = |t: usize| -> Vec<u8> {
        let mut v = vec![255u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let i = (y * w + x) * 4;
                let bx = (x + t * 24) % 512;
                let by = (y + t * 9) % 512;
                v[i] = ((bx ^ by) & 255) as u8;
                v[i + 1] = ((bx * 3 + t) & 255) as u8;
                v[i + 2] = ((by * 2) & 255) as u8;
            }
        }
        v
    };
    let frames: Vec<Vec<u8>> = (0..60).map(frame).collect();
    let configs: Vec<(&str, EncoderConfig)> = vec![
        ("bitrate 8M + skip", EncoderConfig::new().usage_type(UsageType::ScreenContentRealTime).bitrate(BitRate::from_bps(8_000_000)).max_frame_rate(FrameRate::from_hz(30.0)).rate_control_mode(RateControlMode::Bitrate).skip_frames(true).complexity(Complexity::Low).num_threads(4)),
        ("bitrate 20M no-skip", EncoderConfig::new().usage_type(UsageType::ScreenContentRealTime).bitrate(BitRate::from_bps(20_000_000)).max_frame_rate(FrameRate::from_hz(60.0)).rate_control_mode(RateControlMode::Bitrate).skip_frames(false).complexity(Complexity::Low).num_threads(4)),
        ("quality qp18-34", EncoderConfig::new().usage_type(UsageType::ScreenContentRealTime).max_frame_rate(FrameRate::from_hz(60.0)).rate_control_mode(RateControlMode::Quality).skip_frames(false).qp(QpRange::new(18, 34)).complexity(Complexity::Low).num_threads(4)),
    ];
    for (name, cfg) in configs {
        let mut enc = Encoder::with_api_config(openh264::OpenH264API::from_source(), cfg)?;
        let (mut conv, mut encode, mut out, mut bytes) = (0.0, 0.0, 0, 0usize);
        for f in &frames {
            let t = Instant::now();
            let yuv = openh264::formats::YUVBuffer::from_rgb8_source(openh264::formats::BgraSliceU8::new(f, (w, h)));
            conv += t.elapsed().as_secs_f64();
            let t = Instant::now();
            let bits = enc.encode(&yuv)?;
            let d = bits.to_vec();
            encode += t.elapsed().as_secs_f64();
            if !d.is_empty() {
                out += 1;
                bytes += d.len();
            }
        }
        let n = frames.len() as f64;
        println!("{name:22} convert {:.1} ms  encode {:.1} ms  => max {:.0} fps | frames kept {out}/{} | {:.1} Mbit/s@30fps",
            conv / n * 1000.0, encode / n * 1000.0, 1.0 / ((conv + encode) / n), frames.len(), bytes as f64 * 8.0 / 1e6 / (n / 30.0));
    }
    Ok(())
}
