//! Plays the Mac's sound on this computer.
//!
//! Chunks arrive every ~20 ms over Wi-Fi, sometimes in bursts. A small jitter buffer (60 ms) smooths
//! that out; if it ever holds more than 200 ms (a burst after a stall) it is trimmed back so the sound
//! never drifts behind the picture.
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::collections::VecDeque;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

const TARGET_MS: usize = 60;
const MAX_MS: usize = 200;

struct Shared {
    /// Interleaved stereo frames at the device's sample rate.
    buf: Mutex<VecDeque<[f32; 2]>>,
    playing: AtomicBool,
    rate: u32,
}

pub struct Player {
    shared: Arc<Shared>,
    stop: Arc<AtomicBool>,
    resample: Resampler,
}

impl Drop for Player {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

impl Player {
    /// Opens the default output device. Errors if there is none (the session still works without sound).
    pub fn new() -> Result<Self, String> {
        let (tx, rx) = std::sync::mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        // cpal streams aren't Send on every platform: own it on a dedicated thread.
        std::thread::spawn(move || {
            let built = (|| -> Result<(cpal::Stream, Arc<Shared>), String> {
                let device = cpal::default_host().default_output_device().ok_or("no audio output device")?;
                let def = device.default_output_config().map_err(|e| e.to_string())?;
                let config = cpal::StreamConfig {
                    channels: def.channels(),
                    sample_rate: def.sample_rate(),
                    buffer_size: cpal::BufferSize::Default,
                };
                let shared = Arc::new(Shared {
                    buf: Mutex::new(VecDeque::new()),
                    playing: AtomicBool::new(false),
                    rate: def.sample_rate().0,
                });
                let stream = match def.sample_format() {
                    cpal::SampleFormat::F32 => build::<f32>(&device, &config, shared.clone()),
                    cpal::SampleFormat::I16 => build::<i16>(&device, &config, shared.clone()),
                    cpal::SampleFormat::I32 => build::<i32>(&device, &config, shared.clone()),
                    cpal::SampleFormat::U16 => build::<u16>(&device, &config, shared.clone()),
                    other => return Err(format!("unsupported audio format {other:?}")),
                }?;
                stream.play().map_err(|e| e.to_string())?;
                Ok((stream, shared))
            })();
            match built {
                Ok((stream, shared)) => {
                    let _ = tx.send(Ok(shared));
                    while !stop2.load(Ordering::SeqCst) {
                        std::thread::sleep(std::time::Duration::from_millis(100));
                    }
                    drop(stream);
                }
                Err(e) => {
                    let _ = tx.send(Err(e));
                }
            }
        });
        let shared = rx.recv().map_err(|_| "audio thread died".to_string())??;
        Ok(Self { shared, stop, resample: Resampler::default() })
    }

    /// Queue a chunk of interleaved 16-bit samples.
    pub fn push(&mut self, rate: u32, channels: u8, samples: &[i16]) {
        let ch = channels.max(1) as usize;
        let frames: Vec<[f32; 2]> = samples
            .chunks_exact(ch)
            .map(|f| {
                let l = f[0] as f32 / 32768.0;
                let r = if ch > 1 { f[1] as f32 / 32768.0 } else { l };
                [l, r]
            })
            .collect();
        let out = self.resample.run(rate, self.shared.rate, &frames);
        let per_ms = self.shared.rate as usize / 1000;
        let mut buf = self.shared.buf.lock().unwrap();
        buf.extend(out);
        if buf.len() > MAX_MS * per_ms {
            let excess = buf.len() - TARGET_MS * per_ms;
            buf.drain(..excess);
        }
    }
}

fn build<T>(device: &cpal::Device, config: &cpal::StreamConfig, shared: Arc<Shared>) -> Result<cpal::Stream, String>
where
    T: cpal::SizedSample + cpal::FromSample<f32>,
{
    let channels = config.channels as usize;
    let target = TARGET_MS * shared.rate as usize / 1000;
    device
        .build_output_stream(
            config,
            move |out: &mut [T], _| {
                let mut buf = shared.buf.lock().unwrap();
                if !shared.playing.load(Ordering::Relaxed) && buf.len() >= target {
                    shared.playing.store(true, Ordering::Relaxed); // pre-buffered: start
                }
                let playing = shared.playing.load(Ordering::Relaxed);
                for frame in out.chunks_mut(channels) {
                    let s = if playing { buf.pop_front() } else { None };
                    if playing && s.is_none() {
                        shared.playing.store(false, Ordering::Relaxed); // ran dry: re-buffer
                    }
                    let [l, r] = s.unwrap_or([0.0, 0.0]);
                    for (i, o) in frame.iter_mut().enumerate() {
                        let v = match (channels, i) {
                            (1, _) => (l + r) * 0.5,
                            (_, 0) => l,
                            (_, 1) => r,
                            _ => 0.0,
                        };
                        *o = T::from_sample(v);
                    }
                }
            },
            |e| eprintln!("audio output error: {e}"),
            None,
        )
        .map_err(|e| e.to_string())
}

/// Linear-interpolation resampler for when the speaker doesn't run at 48 kHz.
#[derive(Default)]
struct Resampler {
    pos: f64,
    prev: Option<[f32; 2]>,
}

impl Resampler {
    fn run(&mut self, from: u32, to: u32, input: &[[f32; 2]]) -> Vec<[f32; 2]> {
        if from == to || input.is_empty() {
            return input.to_vec();
        }
        let mut frames = Vec::with_capacity(input.len() + 1);
        frames.extend(self.prev);
        frames.extend_from_slice(input);
        let step = from as f64 / to as f64;
        let last = (frames.len() - 1) as f64;
        let mut out = Vec::with_capacity((input.len() as f64 / step) as usize + 2);
        while self.pos < last {
            let i = self.pos as usize;
            let f = (self.pos - i as f64) as f32;
            let (a, b) = (frames[i], frames[i + 1]);
            out.push([a[0] + (b[0] - a[0]) * f, a[1] + (b[1] - a[1]) * f]);
            self.pos += step;
        }
        self.pos -= last;
        self.prev = frames.last().copied();
        out
    }
}
