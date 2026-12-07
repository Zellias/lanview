//! Captures what the Mac is playing (system audio, via ScreenCaptureKit) for the viewer.
//!
//! The Screen Recording permission covers this, so no extra setup is needed. Audio is sent as
//! 48 kHz stereo 16-bit PCM in 20 ms chunks (~1.5 Mbit/s): no codec, no extra latency.
// The high-level `screencapturekit` wrapper reads video frame info from every sample buffer and
// crashes on audio ones, so this talks to the `-sys` layer directly.
use screencapturekit_sys::{
    cm_sample_buffer_ref::CMSampleBufferRef,
    content_filter::{UnsafeContentFilter, UnsafeInitParams},
    os_types::rc::Id,
    shareable_content::UnsafeSCShareableContent,
    stream::UnsafeSCStream,
    stream_configuration::UnsafeStreamConfiguration,
    stream_error_handler::UnsafeSCStreamError,
    stream_output_handler::UnsafeSCStreamOutput,
};
use std::sync::mpsc::SyncSender;

pub const RATE: u32 = 48_000;
pub const CHANNELS: u8 = 2;
const CHUNK_FRAMES: usize = RATE as usize / 50; // 20 ms

struct Errors;
impl UnsafeSCStreamError for Errors {
    fn handle_error(&self) {
        eprintln!("audio capture stream error");
    }
}

struct Output {
    tx: SyncSender<Vec<i16>>,
    pending: std::sync::Mutex<Vec<i16>>,
}

impl UnsafeSCStreamOutput for Output {
    fn did_output_sample_buffer(&self, sample: Id<CMSampleBufferRef>, of_type: u8) {
        if of_type != 1 {
            return; // 0 = screen, 1 = audio
        }
        // A panic here would abort the whole server (it runs inside an Objective-C callback).
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.handle(&sample)));
    }
}

impl Output {
    fn handle(&self, sample: &CMSampleBufferRef) {
        // Float32, one buffer per channel (non-interleaved).
        let bufs = sample.get_av_audio_buffer_list();
        let as_f32 = |b: &[u8]| -> Vec<f32> { b.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect() };
        let (left, right) = match bufs.len() {
            0 => return,
            1 if bufs[0].number_channels >= 2 => {
                // interleaved in one buffer
                let all = as_f32(&bufs[0].data);
                let n = bufs[0].number_channels as usize;
                (all.iter().step_by(n).copied().collect(), all.iter().skip(1).step_by(n).copied().collect())
            }
            1 => {
                let m = as_f32(&bufs[0].data);
                (m.clone(), m)
            }
            _ => (as_f32(&bufs[0].data), as_f32(&bufs[1].data)),
        };
        let to_i16 = |v: f32| (v.clamp(-1.0, 1.0) * 32767.0) as i16;
        let mut p = self.pending.lock().unwrap();
        for (l, r) in left.iter().zip(right.iter()) {
            p.push(to_i16(*l));
            p.push(to_i16(*r));
        }
        while p.len() >= CHUNK_FRAMES * 2 {
            let chunk: Vec<i16> = p.drain(..CHUNK_FRAMES * 2).collect();
            let _ = self.tx.try_send(chunk); // sender busy: drop 20 ms rather than build up delay
        }
    }
}

/// A running capture; dropping it stops the audio (UnsafeSCStream stops itself on drop).
pub struct Capture(#[allow(dead_code)] Id<UnsafeSCStream>);

pub fn start(tx: SyncSender<Vec<i16>>) -> Result<Capture, String> {
    let display = UnsafeSCShareableContent::get()?.displays().pop().ok_or("no display to attach audio capture to")?;
    let filter = UnsafeContentFilter::init(UnsafeInitParams::Display(display));
    let config = UnsafeStreamConfiguration {
        // ScreenCaptureKit always needs a video size; keep it tiny since only audio is used.
        width: 2,
        height: 2,
        captures_audio: 1,
        sample_rate: RATE,
        channel_count: CHANNELS as u32,
        excludes_current_process_audio: 1,
        ..Default::default()
    };
    let stream = UnsafeSCStream::init(filter, config.into(), Errors);
    stream.add_stream_output(Output { tx, pending: Default::default() }, 1);
    stream.start_capture()?;
    Ok(Capture(stream))
}
