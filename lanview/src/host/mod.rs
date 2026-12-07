mod audio;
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

/// Keeps the Mac's display awake (and wakes it) while a viewer is connected; ends with the session.
struct StayAwake(Option<std::process::Child>);

impl StayAwake {
    fn start() -> Self {
        Self(std::process::Command::new("/usr/bin/caffeinate").args(["-d", "-i", "-u"]).spawn().ok())
    }
}

impl Drop for StayAwake {
    fn drop(&mut self) {
        if let Some(c) = &mut self.0 {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

/// A small kernel send buffer: when Wi-Fi slows down, frames are skipped at the source instead of
/// piling up seconds of video in the socket (that pile-up is what turns a hiccup into lag).
fn limit_send_buffer(stream: &TcpStream) {
    use std::os::fd::AsRawFd;
    let size: libc::c_int = 256 * 1024;
    unsafe {
        libc::setsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_SNDBUF,
            &size as *const _ as *const libc::c_void,
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        );
    }
}

fn handle(stream: TcpStream, status: &HostStatus, peer: &str) -> Result<()> {
    stream.set_nodelay(true)?;
    limit_send_buffer(&stream);
    // a viewer that vanished (laptop closed, Wi-Fi gone) is noticed instead of blocking forever
    stream.set_write_timeout(Some(Duration::from_secs(10)))?;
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
    let _awake = StayAwake::start();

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
                ClientMsg::Settings { h264, quality, fps, bitrate_kbps, remote_cursor } => {
                    st_r.quality.store(quality.clamp(10, 100), Ordering::Relaxed);
                    st_r.fps.store(fps.clamp(5, 60), Ordering::Relaxed);
                    st_r.bitrate_kbps.store(bitrate_kbps.clamp(500, 100_000), Ordering::Relaxed);
                    // start moderate and let the controller climb: a too-high start floods weak Wi-Fi
                    st_r.target_kbps.store(bitrate_kbps.clamp(500, 100_000).min(6000), Ordering::Relaxed);
                    st_r.h264.store(h264, Ordering::Relaxed);
                    st_r.remote_cursor.store(remote_cursor, Ordering::Relaxed);
                    st_r.ready.store(true, Ordering::SeqCst);
                    st_r.keyframe.store(true, Ordering::Relaxed);
                }
                ClientMsg::RequestKeyframe => st_r.keyframe.store(true, Ordering::Relaxed),
                ClientMsg::Caps { ping } => st_r.ping.store(ping, Ordering::Relaxed),
                ClientMsg::Audio(on) => st_r.audio.store(on, Ordering::Relaxed),
                other => inj.handle(other),
            }
        }
        inj.release_all();
        alive_r.store(false, Ordering::SeqCst);
        let _ = sock.shutdown(std::net::Shutdown::Both);
    });

    let mut writer = session.writer;
    if !perm::accessibility_granted() {
        let _ = writer.send(&ServerMsg::Notice(
            "Mac: Accessibility is not allowed for LanView, so mouse and keyboard are blocked. On the Mac: open LanView > This Mac (server) > step 3.".into(),
        ));
    }
    let result = stream_screen(&mut writer, &alive, &st, std::os::fd::AsRawFd::as_raw_fd(&stream));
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
    /// Draw the Mac's own cursor into the video. Off by default: the viewer shows its local cursor (no lag).
    remote_cursor: AtomicBool,
    /// The viewer's first Settings message has arrived (capture waits for it to pick the cursor mode).
    ready: AtomicBool,
    /// The viewer understands `ServerMsg::Ping`.
    ping: AtomicBool,
    /// Adaptive bitrate: what the link can carry right now (<= bitrate_kbps, the user's ceiling).
    target_kbps: AtomicU32,
    /// The viewer wants the Mac's sound.
    audio: AtomicBool,
}

impl Default for StreamSettings {
    fn default() -> Self {
        Self {
            h264: AtomicBool::new(false),
            quality: AtomicU8::new(70),
            fps: AtomicU8::new(30),
            bitrate_kbps: AtomicU32::new(8000),
            keyframe: AtomicBool::new(true),
            remote_cursor: AtomicBool::new(false),
            ready: AtomicBool::new(false),
            ping: AtomicBool::new(false),
            target_kbps: AtomicU32::new(6000),
            audio: AtomicBool::new(false),
        }
    }
}

fn make_encoder(_w: usize, _h: usize, st: &StreamSettings) -> Result<openh264::encoder::Encoder> {
    use openh264::encoder::*;
    // Bitrate mode without frame skipping: every frame is kept, the encoder raises the QP when the
    // adaptive target (what the network can carry right now) is low. The slider sets the ceiling,
    // and the best quality allowed (min QP).
    let min_qp = match st.bitrate_kbps.load(Ordering::Relaxed) {
        40_000.. => 10,
        20_000.. => 12,
        8_000.. => 16,
        4_000.. => 18,
        _ => 20,
    };
    let target = st.target_kbps.load(Ordering::Relaxed).max(500);
    let cfg = EncoderConfig::new()
        .usage_type(UsageType::ScreenContentRealTime)
        .max_frame_rate(FrameRate::from_hz(60.0))
        .rate_control_mode(RateControlMode::Bitrate)
        .bitrate(BitRate::from_bps(target * 1000))
        .skip_frames(false)
        .qp(QpRange::new(min_qp, 44))
        .complexity(Complexity::Low)
        .intra_frame_period(IntraFramePeriod::from_num_frames(3600))
        // No periodic keyframes: TCP never loses data, and a big keyframe stalls Wi-Fi every few seconds.
        // Slices let OpenH264 encode one frame on several cores (12.8 -> 4.9 ms at 1080p, +6% size).
        .max_slice_len(30000)
        .num_threads(8);
    Ok(Encoder::with_api_config(openh264::OpenH264API::from_source(), cfg)?)
}

/// Change the encoder's target bitrate without restarting it (a restart would cost a keyframe).
fn set_encoder_bitrate(enc: &mut openh264::encoder::Encoder, kbps: u32) {
    let mut info = openh264_sys2::TagBitrateInfo { iLayer: openh264_sys2::SPATIAL_LAYER_ALL, iBitrate: (kbps * 1000) as i32 };
    unsafe {
        enc.raw_api().set_option(openh264_sys2::ENCODER_OPTION_BITRATE, &mut info as *mut _ as *mut std::ffi::c_void);
    }
}

/// Bytes written to the socket that the network has not taken yet (macOS SO_NWRITE).
fn unsent_bytes(fd: std::os::fd::RawFd) -> u32 {
    let mut v: libc::c_int = 0;
    let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
    let r = unsafe { libc::getsockopt(fd, libc::SOL_SOCKET, libc::SO_NWRITE, &mut v as *mut _ as *mut libc::c_void, &mut len) };
    if r == 0 { v.max(0) as u32 } else { 0 }
}

/// Newest captured frame, shared between the capture thread and the encoder loop.
/// Older frames are overwritten, so a slow encoder never builds up a queue (= no growing lag).
#[derive(Default)]
struct Slot {
    frame: Option<(usize, usize, Vec<u8>)>, // width, height, BGRA data
    seq: u64,
    error: Option<String>,
}

fn capture_thread(slot: Arc<(Mutex<Slot>, std::sync::Condvar)>, alive: Arc<AtomicBool>, st: Arc<StreamSettings>) {
    // the viewer's first Settings message says whether to draw the Mac cursor into the picture
    let t0 = Instant::now();
    while !st.ready.load(Ordering::SeqCst) && t0.elapsed() < Duration::from_millis(1500) {
        std::thread::sleep(Duration::from_millis(10));
    }
    let fail = |msg: String| {
        let (m, cv) = &*slot;
        m.lock().unwrap().error = Some(msg);
        cv.notify_all();
    };
    // Ask for frames at the display's own refresh rate. Asking for 60 on a 100 Hz display makes macOS
    // skip every other refresh (=> 50 fps). The encoder loop below paces the stream to the target fps.
    let refresh = core_graphics::display::CGDisplay::main().display_mode().map(|m| m.refresh_rate()).unwrap_or(0.0);
    let capture_fps = (refresh.round() as u32).clamp(60, 144);
    let mut cap = match Capturer::build(Options {
        fps: capture_fps,
        show_cursor: st.remote_cursor.load(Ordering::Relaxed),
        show_highlight: false,
        target: None,
        crop_area: None,
        output_type: FrameType::BGRAFrame,
        output_resolution: resolution(),
        excluded_targets: None,
    }) {
        Ok(c) => c,
        Err(e) => return fail(format!("cannot start capture: {e}")),
    };
    cap.start_capture();
    while alive.load(Ordering::SeqCst) {
        let Ok(frame) = cap.get_next_frame() else { break };
        let Frame::BGRA(f) = frame else { continue };
        let (w, h) = (f.width as usize, f.height as usize);
        if w == 0 || h == 0 || f.data.len() < w * h * 4 {
            continue;
        }
        let (m, cv) = &*slot;
        let mut g = m.lock().unwrap();
        g.frame = Some((w, h, f.data));
        g.seq += 1;
        cv.notify_one();
    }
    cap.stop_capture();
}

enum Job {
    Yuv { w: usize, h: usize, yuv: openh264::formats::YUVBuffer },
    Bgra { w: usize, h: usize, data: Vec<u8> },
}

/// Three-stage pipeline so convert / encode / send overlap on different frames:
///   this thread: pace + newest frame + BGRA->YUV   ->   encoder thread   ->   sender thread
fn stream_screen(
    writer: &mut secure::SecureWriter,
    alive: &Arc<AtomicBool>,
    st_arc: &Arc<StreamSettings>,
    fd: std::os::fd::RawFd,
) -> Result<()> {
    let st: &StreamSettings = st_arc;
    use std::sync::atomic::AtomicU64;
    use std::sync::mpsc::sync_channel;
    let fps = &st.fps;
    let slot = Arc::new((Mutex::new(Slot::default()), std::sync::Condvar::new()));
    {
        let (slot, alive, st) = (slot.clone(), alive.clone(), st_arc.clone());
        std::thread::spawn(move || capture_thread(slot, alive, st));
    }
    let failed = AtomicBool::new(false);
    let err: Mutex<Option<String>> = Mutex::new(None);
    let (sent, bytes, busy_us) = (AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0));
    let audio_chunks = AtomicU64::new(0);
    let audio_chunks = &audio_chunks;
    let debug = std::env::var_os("LANVIEW_DEBUG").is_some();

    std::thread::scope(|sc| {
        let (jtx, jrx) = sync_channel::<Job>(1); // capacity 1: if the encoder is busy we skip frames at the source
        let (otx, orx) = sync_channel::<ServerMsg>(3);
        let ping_tx = otx.clone();
        let (failed, err, sent, bytes, busy_us) = (&failed, &err, &sent, &bytes, &busy_us);

        // audio: captured only while the viewer asks for it
        let (atx, arx) = sync_channel::<Vec<i16>>(8);
        sc.spawn(move || {
            let mut cap: Option<audio::Capture> = None;
            let mut warned = false;
            while alive.load(Ordering::SeqCst) && !failed.load(Ordering::SeqCst) {
                let want = st.audio.load(Ordering::Relaxed);
                if want && cap.is_none() {
                    match audio::start(atx.clone()) {
                        Ok(c) => cap = Some(c),
                        Err(e) if !warned => {
                            eprintln!("audio capture failed: {e}");
                            warned = true;
                        }
                        Err(_) => {}
                    }
                } else if !want && cap.is_some() {
                    cap = None;
                }
                std::thread::sleep(Duration::from_millis(200));
            }
        });

        // stage 3: network. Audio goes first: a late audio chunk is an audible glitch, a late frame isn't.
        sc.spawn(move || {
            let send = |writer: &mut secure::SecureWriter, m: &ServerMsg| -> bool {
                if let Err(e) = writer.send(m) {
                    *err.lock().unwrap() = Some(e.to_string());
                    failed.store(true, Ordering::SeqCst);
                    return false;
                }
                true
            };
            'outer: loop {
                while let Ok(samples) = arx.try_recv() {
                    if !st.audio.load(Ordering::Relaxed) {
                        continue;
                    }
                    let m = ServerMsg::Audio { rate: audio::RATE, channels: audio::CHANNELS, samples };
                    audio_chunks.fetch_add(1, Ordering::Relaxed);
                    if !send(writer, &m) {
                        break 'outer;
                    }
                }
                match orx.recv_timeout(Duration::from_millis(5)) {
                    Ok(m) => {
                        if !send(writer, &m) {
                            break;
                        }
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        });

        // stage 2: encode
        sc.spawn(move || {
            let mut encoder: Option<(openh264::encoder::Encoder, usize, usize, u32)> = None;
            let mut applied_target = 0u32;
            let mut jpeg = Vec::with_capacity(512 * 1024);
            for job in jrx {
                let t = Instant::now();
                let msg: Result<ServerMsg> = (|| match job {
                    Job::Yuv { w, h, yuv } => {
                        let kbps = st.bitrate_kbps.load(Ordering::Relaxed);
                        if encoder.as_ref().is_none_or(|(_, ew, eh, ek)| (*ew, *eh, *ek) != (w & !1, h & !1, kbps)) {
                            encoder = Some((make_encoder(w, h, st)?, w & !1, h & !1, kbps));
                            applied_target = st.target_kbps.load(Ordering::Relaxed);
                            st.keyframe.store(true, Ordering::Relaxed);
                        }
                        let (enc, _, _, _) = encoder.as_mut().unwrap();
                        let target = st.target_kbps.load(Ordering::Relaxed);
                        if target != applied_target {
                            set_encoder_bitrate(enc, target);
                            applied_target = target;
                        }
                        if st.keyframe.swap(false, Ordering::Relaxed) {
                            enc.force_intra_frame();
                        }
                        let bits = enc.encode(&yuv)?;
                        let keyframe = matches!(bits.frame_type(), openh264::encoder::FrameType::IDR | openh264::encoder::FrameType::I);
                        Ok(ServerMsg::Video { width: w as u32, height: h as u32, keyframe, data: bits.to_vec() })
                    }
                    Job::Bgra { w, h, data } => {
                        jpeg.clear();
                        jpeg_encoder::Encoder::new(&mut jpeg, st.quality.load(Ordering::Relaxed))
                            .encode(&data, w as u16, h as u16, jpeg_encoder::ColorType::Bgra)?;
                        Ok(ServerMsg::Frame { width: w as u32, height: h as u32, jpeg: jpeg.clone() })
                    }
                })();
                match msg {
                    Ok(m) => {
                        if let ServerMsg::Video { data, .. } = &m {
                            if data.is_empty() {
                                continue;
                            }
                            bytes.fetch_add(data.len() as u64, Ordering::Relaxed);
                        }
                        sent.fetch_add(1, Ordering::Relaxed);
                        busy_us.fetch_add(t.elapsed().as_micros() as u64, Ordering::Relaxed);
                        if otx.send(m).is_err() {
                            break;
                        }
                    }
                    Err(e) => {
                        *err.lock().unwrap() = Some(e.to_string());
                        failed.store(true, Ordering::SeqCst);
                        break;
                    }
                }
            }
        });

        // stage 1: pace, take the newest frame, convert
        let (mut last_seq, mut next_due, mut last_out) = (0u64, Instant::now(), Instant::now());
        // Adaptive bitrate controller: watch how much video is still waiting in the socket.
        // A backlog means the Wi-Fi can't carry the current rate -> cut it quickly (that backlog is
        // exactly what shows up as lag and stutter). An empty socket for a while -> raise it slowly.
        let (mut abr_t, mut abr_good) = (Instant::now(), 0u32);
        let (mut stat_t, mut stat_seq, mut stat_sent, mut stat_bytes, mut stat_busy) = (Instant::now(), 0u64, 0u64, 0u64, 0u64);
        while alive.load(Ordering::SeqCst) && !failed.load(Ordering::SeqCst) {
            // Fixed-schedule pacing: sleep() wakes ~1 ms late on macOS, which would otherwise add up (56 fps instead of 60).
            let gap = Duration::from_micros(1_000_000 / fps.load(Ordering::Relaxed).max(1) as u64);
            next_due += gap;
            let now = Instant::now();
            if next_due + gap < now {
                next_due = now; // fell behind (keyframe, load): don't catch up with a burst
            }
            if let Some(wait) = next_due.checked_duration_since(now) {
                if wait > Duration::from_millis(2) {
                    std::thread::sleep(wait - Duration::from_millis(1));
                }
                while Instant::now() < next_due {
                    std::thread::yield_now();
                }
            }
            let (w, h, data) = {
                let (m, cv) = &*slot;
                let mut g = m.lock().unwrap();
                while g.seq == last_seq && g.error.is_none() && alive.load(Ordering::SeqCst) && !failed.load(Ordering::SeqCst) {
                    g = cv.wait_timeout(g, Duration::from_millis(250)).unwrap().0;
                    // static screen = no frames: send a keep-alive so the viewer knows the link is up
                    if st.ping.load(Ordering::Relaxed) && last_out.elapsed() > Duration::from_secs(1) {
                        let _ = ping_tx.try_send(ServerMsg::Ping);
                        last_out = Instant::now();
                    }
                }
                if let Some(e) = g.error.clone() {
                    *err.lock().unwrap() = Some(e);
                    failed.store(true, Ordering::SeqCst);
                    break;
                }
                if !alive.load(Ordering::SeqCst) || failed.load(Ordering::SeqCst) {
                    break;
                }
                last_seq = g.seq;
                match g.frame.take() {
                    Some(f) => f,
                    None => continue,
                }
            };
            let stride = data.len() / h;
            let data = if stride == w * 4 {
                data
            } else {
                let mut v = Vec::with_capacity(w * h * 4);
                for row in 0..h {
                    v.extend_from_slice(&data[row * stride..row * stride + w * 4]);
                }
                v
            };
            let job = if st.h264.load(Ordering::Relaxed) {
                let src = openh264::formats::BgraSliceU8::new(&data, (w, h));
                Job::Yuv { w, h, yuv: openh264::formats::YUVBuffer::from_rgb8_source(src) }
            } else {
                Job::Bgra { w, h, data }
            };
            if jtx.send(job).is_err() {
                break;
            }
            last_out = Instant::now();

            if abr_t.elapsed() >= Duration::from_millis(200) {
                abr_t = Instant::now();
                let ceiling = st.bitrate_kbps.load(Ordering::Relaxed);
                let target = st.target_kbps.load(Ordering::Relaxed);
                // how long the queued bytes take to leave at the current rate
                let queued_ms = unsent_bytes(fd) as u64 * 8 / target.max(1) as u64;
                let new = if queued_ms > 80 {
                    abr_good = 0;
                    (target * 7 / 10).max(1500)
                } else if queued_ms < 20 {
                    abr_good += 1;
                    if abr_good >= 10 { abr_good = 0; (target * 115 / 100).min(ceiling) } else { target }
                } else {
                    abr_good = 0;
                    target
                };
                let new = new.min(ceiling);
                if new != target {
                    st.target_kbps.store(new, Ordering::Relaxed);
                    if debug {
                        eprintln!("[abr] queued {queued_ms} ms -> target {} kbit/s", new);
                    }
                }
            }

            if debug && stat_t.elapsed() >= Duration::from_secs(5) {
                let secs = stat_t.elapsed().as_secs_f64();
                let seq = slot.0.lock().unwrap().seq;
                let (s_now, b_now, u_now) = (sent.load(Ordering::Relaxed), bytes.load(Ordering::Relaxed), busy_us.load(Ordering::Relaxed));
                let n = (s_now - stat_sent).max(1) as f64;
                eprintln!(
                    "[stats] captured {:.1} fps, sent {:.1} fps, {:.1} Mbit/s (target {:.1}), encode {:.1} ms/frame, audio chunks {}",
                    (seq - stat_seq) as f64 / secs,
                    (s_now - stat_sent) as f64 / secs,
                    (b_now - stat_bytes) as f64 * 8.0 / 1e6 / secs,
                    st.target_kbps.load(Ordering::Relaxed) as f64 / 1000.0,
                    (u_now - stat_busy) as f64 / 1000.0 / n,
                    audio_chunks.load(Ordering::Relaxed)
                );
                (stat_t, stat_seq, stat_sent, stat_bytes, stat_busy) = (Instant::now(), seq, s_now, b_now, u_now);
            }
        }
        drop(jtx); // ends the encoder stage, which ends the sender stage
    });

    if failed.load(Ordering::SeqCst) {
        let e = err.lock().unwrap().take().unwrap_or_else(|| "stream stopped".into());
        bail!("{e}");
    }
    Ok(())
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
    // a "document" taller than the screen: lines of glyph-like blocks on white, plus a coloured header
    let doc_h = h * 3;
    let mut doc = vec![255u8; w * doc_h * 4];
    let mut seed = 12345u32;
    for line in 0..doc_h / 22 {
        let y0 = line * 22 + 4;
        let mut x = 40 + (line % 5) * 10;
        while x < w - 60 {
            seed = seed.wrapping_mul(1103515245).wrapping_add(12345);
            let gw = 4 + (seed >> 16) as usize % 9;
            if (seed >> 8) % 7 != 0 {
                for yy in y0..y0 + 12 {
                    for xx in x..x + gw {
                        if (xx + yy + (seed as usize >> 4)) % 3 != 0 {
                            let i = (yy * w + xx) * 4;
                            doc[i] = 30; doc[i + 1] = 30; doc[i + 2] = 30;
                        }
                    }
                }
            }
            x += gw + 2;
        }
    }
    let frame = |t: usize| -> Vec<u8> {
        let off = (t * 12) % (doc_h - h); // scrolling 12 px per frame (fast scroll)
        let mut v = doc[off * w * 4..(off + h) * w * 4].to_vec();
        for y in 0..60 {
            for x in 0..w {
                let i = (y * w + x) * 4;
                v[i] = 200; v[i + 1] = 120; v[i + 2] = 40;
            }
        }
        v
    };
    let frames: Vec<Vec<u8>> = (0..120).map(frame).collect();
    let mk = |threads: u16, cx: Complexity| {
        EncoderConfig::new().usage_type(UsageType::ScreenContentRealTime).max_frame_rate(FrameRate::from_hz(60.0))
            .rate_control_mode(RateControlMode::Quality).skip_frames(false).qp(QpRange::new(16, 34)).complexity(cx).num_threads(threads)
    };
    let br = |kbps: u32| {
        mk(8, Complexity::Low).max_slice_len(30000).rate_control_mode(RateControlMode::Bitrate)
            .bitrate(BitRate::from_bps(kbps * 1000)).qp(QpRange::new(12, 44))
    };
    let configs: Vec<(&str, EncoderConfig)> = vec![
        ("quality x8thr", mk(8, Complexity::Low).max_slice_len(30000)),
        ("bitrate 3M", br(3000)),
        ("bitrate 6M", br(6000)),
        ("bitrate 12M", br(12000)),
    ];
    for (name, cfg) in configs {
        let mut enc = Encoder::with_api_config(openh264::OpenH264API::from_source(), cfg)?;
        let (mut conv, mut encode, mut out, mut bytes) = (0.0, 0.0, 0, 0usize);
        for (i, f) in frames.iter().cycle().take(frames.len() * 4).enumerate() {
            if i < frames.len() * 3 {
                // warm-up (rate control settles): only the last second is measured
                let yuv = openh264::formats::YUVBuffer::from_rgb8_source(openh264::formats::BgraSliceU8::new(f, (w, h)));
                let _ = enc.encode(&yuv)?;
                continue;
            }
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
        println!("{name:22} convert {:.1} ms  encode {:.1} ms  => max {:.0} fps | frames kept {out}/{} | {:.1} Mbit/s@60fps",
            conv / n * 1000.0, encode / n * 1000.0, 1.0 / ((conv + encode) / n), frames.len(), bytes as f64 * 8.0 / 1e6 / (n / 60.0));
    }
    Ok(())
}
