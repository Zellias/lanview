//! Viewer networking: discovery, handshake, receive/decode loop, auto-reconnect.
use anyhow::{Context, Result, bail};
use openh264::formats::YUVSource;
use proto::{ClientMsg, DEFAULT_PORT, SERVICE_TYPE, ServerMsg, keys, secure};
use std::{
    net::{SocketAddr, TcpStream, ToSocketAddrs},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, RecvTimeoutError},
    },
    time::Duration,
};

pub struct Frame {
    pub w: usize,
    pub h: usize,
    /// Ready for the GPU texture: built on the decoder thread so the UI thread only hands it over.
    pub pixels: Vec<eframe::egui::Color32>,
    pub decode_us: u32,
}

pub enum Event {
    Frame(Frame),
    Status(String),
    /// The saved pairing is gone/invalid: the user must enter the PIN again.
    NeedPin,
    Paired,
    Notice(String),
}

#[derive(Clone, Debug)]
pub struct Target {
    pub name: String, // key in known_hosts and label in the UI
    pub addr: SocketAddr,
}

pub enum Dest {
    Target(Target),
    /// An IP[:port] or an mDNS instance name (None = first host found).
    Arg(Option<String>),
}

/// Lets the UI stop a running session and unblock its socket.
#[derive(Default)]
pub struct Control {
    pub stop: AtomicBool,
    pub stream: Mutex<Option<TcpStream>>,
}

impl Control {
    pub fn disconnect(&self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(s) = self.stream.lock().unwrap().take() {
            let _ = s.shutdown(std::net::Shutdown::Both);
        }
    }
}

#[derive(Clone, Copy)]
pub struct StreamPrefs {
    pub h264: bool,
    pub bitrate_kbps: u32,
    pub remote_cursor: bool,
}

impl StreamPrefs {
    pub fn message(self) -> ClientMsg {
        ClientMsg::Settings { h264: self.h264, quality: 75, fps: 60, bitrate_kbps: self.bitrate_kbps, remote_cursor: self.remote_cursor }
    }
}

/// Browse mDNS forever and keep `hosts` up to date.
pub fn browse(hosts: Arc<Mutex<Vec<Target>>>, on_change: impl Fn() + Send + 'static) {
    std::thread::spawn(move || {
        let Ok(daemon) = mdns_sd::ServiceDaemon::new() else { return };
        let Ok(rx) = daemon.browse(SERVICE_TYPE) else { return };
        while let Ok(ev) = rx.recv() {
            match ev {
                mdns_sd::ServiceEvent::ServiceResolved(info) => {
                    let name = info.get_fullname().split('.').next().unwrap_or("host").to_string();
                    if let Some(ip) = info.get_addresses_v4().into_iter().next() {
                        let t = Target { name: name.clone(), addr: SocketAddr::new(ip.into(), info.get_port()) };
                        let mut h = hosts.lock().unwrap();
                        h.retain(|x| x.name != name);
                        h.push(t);
                    }
                }
                mdns_sd::ServiceEvent::ServiceRemoved(_, full) => {
                    let name = full.split('.').next().unwrap_or("").to_string();
                    hosts.lock().unwrap().retain(|x| x.name != name);
                }
                _ => continue,
            }
            on_change();
        }
    });
}

pub fn resolve(arg: Option<&str>) -> Result<Target> {
    if let Some(a) = arg {
        if a.contains('.') || a.contains(':') {
            let with_port = if a.contains(':') { a.to_string() } else { format!("{a}:{DEFAULT_PORT}") };
            let addr = with_port.to_socket_addrs()?.next().context("bad address")?;
            return Ok(Target { name: a.to_string(), addr });
        }
    }
    let hosts = Arc::new(Mutex::new(vec![]));
    browse(hosts.clone(), || {});
    for _ in 0..40 {
        std::thread::sleep(Duration::from_millis(200));
        let h = hosts.lock().unwrap();
        if let Some(t) = h.iter().find(|t| arg.is_none_or(|f| t.name.eq_ignore_ascii_case(f))) {
            return Ok(t.clone());
        }
    }
    bail!("no LanView server found on this network")
}

fn rgb_to_pixels(rgb: &[u8]) -> Vec<eframe::egui::Color32> {
    rgb.chunks_exact(3).map(|p| eframe::egui::Color32::from_rgb(p[0], p[1], p[2])).collect()
}

/// RGBA bytes -> Color32 without copying when possible (Color32 is 4 bytes, alignment 1).
fn rgba_to_pixels(rgba: Vec<u8>) -> Vec<eframe::egui::Color32> {
    match bytemuck::try_cast_vec::<u8, eframe::egui::Color32>(rgba) {
        Ok(v) => v,
        Err((_, rgba)) => rgba.chunks_exact(4).map(|p| eframe::egui::Color32::from_rgba_premultiplied(p[0], p[1], p[2], p[3])).collect(),
    }
}

fn connect_once(
    target: &Target,
    pin: &Option<String>,
    rx: &Arc<Mutex<Receiver<ClientMsg>>>,
    ctl: &Arc<Control>,
    prefs: StreamPrefs,
    emit: &(dyn Fn(Event) + Sync),
) -> Result<bool> {
    emit(Event::Status(format!("Connecting to {}…", target.name)));
    let stream = TcpStream::connect_timeout(&target.addr, Duration::from_secs(5))?;
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    *ctl.stream.lock().unwrap() = Some(stream.try_clone()?);

    let mut session = match keys::load_viewer_token(&target.name) {
        Some((id, token)) => match secure::client_connect_token(stream.try_clone()?, id, token) {
            Ok(s) => s,
            Err(_) => match pin {
                Some(pin) => secure::client_connect_pin(TcpStream::connect(target.addr)?, pin)?,
                None => {
                    emit(Event::NeedPin);
                    return Ok(false);
                }
            },
        },
        None => match pin {
            Some(pin) => secure::client_connect_pin(stream.try_clone()?, pin)?,
            None => {
                emit(Event::NeedPin);
                return Ok(false);
            }
        },
    };
    stream.set_read_timeout(None)?;
    emit(Event::Status(format!("Connected to {}", target.name)));

    let done = Arc::new(AtomicBool::new(false));
    let writer = Arc::new(Mutex::new(session.writer));
    let (writer_w, rx_w, done_w) = (writer.clone(), rx.clone(), done.clone());
    let wt = std::thread::spawn(move || {
        let _ = writer_w.lock().unwrap().send(&prefs.message());
        let rx = rx_w.lock().unwrap();
        while !done_w.load(Ordering::SeqCst) {
            match rx.recv_timeout(Duration::from_millis(200)) {
                Ok(m) => {
                    if writer_w.lock().unwrap().send(&m).is_err() {
                        break;
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
    });

    let notice: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));

    // Receiving and decoding run on separate threads so a slow decode never stalls the socket.
    // The queue is bounded: if decoding falls behind we drop it all and ask for a fresh keyframe
    // (bounded latency instead of an ever-growing lag).
    #[derive(Default)]
    struct Queue {
        items: std::collections::VecDeque<ServerMsg>,
        closed: bool,
        resync: bool,
    }
    let q: Arc<(Mutex<Queue>, std::sync::Condvar)> = Arc::new(Default::default());

    let result = std::thread::scope(|scope| {
        let decoder = scope.spawn(|| -> Result<()> {
            let mut h264 = openh264::decoder::Decoder::new()?;
            let mut need_key = true;
            loop {
                let msg = {
                    let (m, cv) = &*q;
                    let mut g = m.lock().unwrap();
                    while g.items.is_empty() && !g.closed {
                        g = cv.wait(g).unwrap();
                    }
                    if g.resync {
                        g.resync = false;
                        need_key = true;
                    }
                    match g.items.pop_front() {
                        Some(m) => m,
                        None => return Ok(()), // closed and drained
                    }
                };
                let t = std::time::Instant::now();
                match msg {
                    ServerMsg::Video { keyframe, data, .. } => {
                        if need_key && !keyframe {
                            continue;
                        }
                        match h264.decode(&data) {
                            Ok(Some(yuv)) => {
                                need_key = false;
                                let (w, h) = yuv.dimensions();
                                let mut rgba = vec![0u8; w * h * 4];
                                yuv.write_rgba8(&mut rgba);
                                emit(Event::Frame(Frame { w, h, pixels: rgba_to_pixels(rgba), decode_us: t.elapsed().as_micros() as u32 }));
                            }
                            Ok(None) => {}
                            Err(_) => {
                                need_key = true;
                                writer.lock().unwrap().send(&ClientMsg::RequestKeyframe)?;
                            }
                        }
                    }
                    ServerMsg::Frame { jpeg, .. } => {
                        let mut dec = zune_jpeg::JpegDecoder::new(zune_core::bytestream::ZCursor::new(&jpeg));
                        let rgb = dec.decode().map_err(|e| anyhow::anyhow!("jpeg: {e:?}"))?;
                        let info = dec.info().context("no jpeg info")?;
                        emit(Event::Frame(Frame {
                            w: info.width as usize,
                            h: info.height as usize,
                            pixels: rgb_to_pixels(&rgb),
                            decode_us: t.elapsed().as_micros() as u32,
                        }));
                    }
                    _ => {}
                }
            }
        });

        let recv_result = (|| -> Result<()> {
            let mut last_resync = std::time::Instant::now() - Duration::from_secs(10);
            loop {
                match session.reader.recv::<ServerMsg>()? {
                    ServerMsg::NewToken { id, token } => {
                        keys::save_viewer_token(&target.name, id, token)?;
                        emit(Event::Paired);
                    }
                    ServerMsg::Notice(m) => {
                        *notice.lock().unwrap() = Some(m.clone());
                        emit(Event::Notice(m))
                    }
                    video => {
                        let (m, cv) = &*q;
                        let mut g = m.lock().unwrap();
                        // A Wi-Fi hiccup delivers a burst of frames at once; that is normal and gets decoded
                        // quickly. Only give up (drop + keyframe, which is itself expensive) when really far behind.
                        if g.items.len() >= 45 && last_resync.elapsed() > Duration::from_secs(3) {
                            g.items.clear();
                            g.resync = true;
                            last_resync = std::time::Instant::now();
                            drop(g);
                            writer.lock().unwrap().send(&ClientMsg::RequestKeyframe)?;
                            g = m.lock().unwrap();
                        }
                        g.items.push_back(video);
                        cv.notify_one();
                    }
                }
            }
        })();
        {
            let (m, cv) = &*q;
            m.lock().unwrap().closed = true;
            cv.notify_all();
        }
        let dec_result = decoder.join().unwrap_or_else(|_| Err(anyhow::anyhow!("decoder crashed")));
        recv_result.and(dec_result)
    });
    done.store(true, Ordering::SeqCst);
    let _ = stream.shutdown(std::net::Shutdown::Both);
    let _ = wt.join();
    // If the Mac told us why it hung up, show that instead of a bare "connection closed".
    if let (Err(_), Some(n)) = (&result, notice.lock().unwrap().clone()) {
        bail!("{n}");
    }
    result.map(|_| true)
}

/// Connect and keep the session alive: if the link drops, retry until `ctl` says stop.
pub fn run(
    dest: Dest,
    pin: Option<String>,
    prefs: StreamPrefs,
    rx: Receiver<ClientMsg>,
    ctl: Arc<Control>,
    emit: impl Fn(Event) + Send + Sync + 'static,
) {
    let rx = Arc::new(Mutex::new(rx));
    let (mut target, arg) = match dest {
        Dest::Target(t) => (Some(t), None),
        Dest::Arg(a) => (None, a),
    };
    let fixed = target.is_some();
    while !ctl.stop.load(Ordering::SeqCst) {
        if target.is_none() {
            emit(Event::Status("Searching for the Mac…".into()));
            match resolve(arg.as_deref()) {
                Ok(t) => target = Some(t),
                Err(e) => {
                    emit(Event::Status(format!("{e:#}")));
                    std::thread::sleep(Duration::from_secs(2));
                    continue;
                }
            }
        }
        match connect_once(target.as_ref().unwrap(), &pin, &rx, &ctl, prefs, &emit) {
            Ok(false) => return, // PIN needed: UI takes over
            Ok(true) | Err(_) if ctl.stop.load(Ordering::SeqCst) => return,
            Ok(true) => emit(Event::Status("Connection lost – reconnecting…".into())),
            Err(e) => {
                emit(Event::Status(format!("{e:#}  (retrying…)")));
                if !fixed && arg.as_deref().is_none_or(|a| !(a.contains('.') || a.contains(':'))) {
                    target = None; // address may have changed: rediscover
                }
            }
        }
        std::thread::sleep(Duration::from_secs(3));
        while rx.lock().unwrap().try_recv().is_ok() {}
    }
}
