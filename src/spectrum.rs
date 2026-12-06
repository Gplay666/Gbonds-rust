//! Live playback spectrum for the details equalizer.
//!
//! mpv does not expose a spectrum property, so gbonds taps the system monitor
//! source with `parec` and runs an FFT over the PCM stream. That is the same
//! signal cava visualizes and it follows volume, effects and silence.
//!
//! Capture is currently Unix/PulseAudio only. On Windows the analyzer still
//! works, but the equalizer stays at its quiet baseline until a WASAPI
//! loopback source is plugged into `Capture`.

use std::f32::consts::PI;
use std::io::Read;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use rustfft::num_complex::Complex;
use rustfft::{Fft, FftPlanner};

pub const BANDS: usize = 12;

const FFT_SIZE: usize = 2048;
const SAMPLE_RATE: f32 = 48_000.0;
const CAPTURE_RATE: u32 = 48_000;
const CAPTURE_LATENCY_MS: u32 = 40;
const CHANNELS: usize = 2;
const SAMPLE_BYTES: usize = 4;
const FRAME_BYTES: usize = CHANNELS * SAMPLE_BYTES;
const CHUNK_QUEUE: usize = 64;
const CAPTURE_AVAILABLE: bool = cfg!(unix);
const STALE_AFTER: Duration = Duration::from_millis(250);
const RETRY_AFTER: Duration = Duration::from_secs(8);
const MIN_HZ: f32 = 38.0;
const MAX_HZ: f32 = 16_000.0;
const DB_FLOOR: f32 = -58.0;
const DB_CEIL: f32 = -5.0;
const DECAY_RATE: f32 = 8.0;
const ATTACK_SECONDS: f32 = 0.02;
const RELEASE_SECONDS: f32 = 0.13;

pub struct Spectrum {
    capture: Option<Capture>,
    retry_at: Option<Instant>,
    bands: [f32; BANDS],
    ring_l: [f32; FFT_SIZE],
    ring_r: [f32; FFT_SIZE],
    write_pos: usize,
    window: [f32; FFT_SIZE],
    norm: f32,
    fft: Arc<dyn Fft<f32>>,
    buf_l: Vec<Complex<f32>>,
    buf_r: Vec<Complex<f32>>,
    scratch: Vec<Complex<f32>>,
    ranges: [(usize, usize); BANDS],
    last_update: Instant,
    last_sample: Instant,
}

impl Spectrum {
    pub fn new() -> Self {
        let mut window = [0.0; FFT_SIZE];
        for (index, value) in window.iter_mut().enumerate() {
            *value = 0.5 * (1.0 - (2.0 * PI * index as f32 / (FFT_SIZE - 1) as f32).cos());
        }
        let mut planner = FftPlanner::<f32>::new();
        let fft = planner.plan_fft_forward(FFT_SIZE);
        let scratch = vec![Complex::new(0.0, 0.0); fft.get_inplace_scratch_len()];
        let now = Instant::now();
        Self {
            capture: None,
            retry_at: None,
            bands: [0.0; BANDS],
            ring_l: [0.0; FFT_SIZE],
            ring_r: [0.0; FFT_SIZE],
            write_pos: 0,
            window,
            norm: 2.0 / window.iter().sum::<f32>(),
            fft,
            buf_l: vec![Complex::new(0.0, 0.0); FFT_SIZE],
            buf_r: vec![Complex::new(0.0, 0.0); FFT_SIZE],
            scratch,
            ranges: band_ranges(),
            last_update: now,
            last_sample: now,
        }
    }

    pub fn bands(&self) -> &[f32; BANDS] {
        &self.bands
    }

    pub fn tick(&mut self, active: bool) {
        let now = Instant::now();
        let dt = now
            .duration_since(self.last_update)
            .as_secs_f32()
            .clamp(0.001, 0.25);
        self.last_update = now;

        if !active {
            self.stop();
            self.decay(dt);
            return;
        }
        if !CAPTURE_AVAILABLE {
            self.decay(dt);
            return;
        }

        if self.capture.is_none() && self.retry_at.is_none_or(|retry_at| now >= retry_at) {
            match Capture::start() {
                Some(capture) => {
                    self.capture = Some(capture);
                    self.retry_at = None;
                    self.last_sample = now;
                    self.clear_window();
                }
                None => self.retry_at = Some(now + RETRY_AFTER),
            }
        }

        let mut new_frames = 0usize;
        let mut disconnected = false;
        if let Some(capture) = self.capture.as_ref() {
            for _ in 0..CHUNK_QUEUE {
                match capture.receiver.try_recv() {
                    Ok(samples) => {
                        for frame in samples.as_chunks::<CHANNELS>().0 {
                            self.ring_l[self.write_pos] = frame[0];
                            self.ring_r[self.write_pos] = frame[1];
                            self.write_pos = (self.write_pos + 1) % FFT_SIZE;
                            new_frames += 1;
                        }
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
        }
        if disconnected {
            self.capture = None;
            self.retry_at = Some(now + RETRY_AFTER);
        }
        if new_frames > 0 {
            self.last_sample = now;
        }

        if now.duration_since(self.last_sample) > STALE_AFTER {
            self.decay(dt);
        } else {
            self.analyze(dt);
        }
    }

    pub fn stop(&mut self) {
        self.capture = None;
        self.retry_at = None;
        self.clear_window();
        self.last_sample = Instant::now();
    }

    fn clear_window(&mut self) {
        self.ring_l.fill(0.0);
        self.ring_r.fill(0.0);
        self.write_pos = 0;
    }

    fn decay(&mut self, dt: f32) {
        let decay = (-DECAY_RATE * dt).exp();
        for band in &mut self.bands {
            *band *= decay;
            if *band < 0.0015 {
                *band = 0.0;
            }
        }
    }

    fn analyze(&mut self, dt: f32) {
        for index in 0..FFT_SIZE {
            let source = (self.write_pos + index) % FFT_SIZE;
            let window = self.window[index];
            self.buf_l[index] = Complex::new(self.ring_l[source] * window, 0.0);
            self.buf_r[index] = Complex::new(self.ring_r[source] * window, 0.0);
        }
        self.fft
            .process_with_scratch(&mut self.buf_l, &mut self.scratch);
        self.fft
            .process_with_scratch(&mut self.buf_r, &mut self.scratch);

        let attack = 1.0 - (-dt / ATTACK_SECONDS).exp();
        let release = 1.0 - (-dt / RELEASE_SECONDS).exp();
        for band in 0..BANDS {
            let (low, high) = self.ranges[band];
            let mut power = 0.0f32;
            for bin in low..high {
                power += (self.buf_l[bin].norm_sqr() + self.buf_r[bin].norm_sqr()) * 0.5;
            }
            let magnitude = (power / (high - low).max(1) as f32).sqrt() * self.norm;
            let tilt = 1.0 + (band as f32 / BANDS as f32) * 1.25;
            let db = 20.0 * (magnitude * tilt + 1e-7).log10();
            let mut level = ((db - DB_FLOOR) / (DB_CEIL - DB_FLOOR)).clamp(0.0, 1.0);
            if level < 0.03 {
                level = 0.0;
            }

            let current = self.bands[band];
            let alpha = if level > current { attack } else { release };
            let next = current + (level - current) * alpha;
            self.bands[band] = if next < 0.0015 { 0.0 } else { next };
        }
    }
}

impl Default for Spectrum {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for Spectrum {
    fn drop(&mut self) {
        self.capture = None;
    }
}

struct Capture {
    child: Child,
    receiver: Receiver<Vec<f32>>,
}

impl Capture {
    fn start() -> Option<Self> {
        let device = std::env::var("GBONDS_EQ_DEVICE")
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "@DEFAULT_MONITOR@".to_string());
        let mut child = Command::new("parec")
            .arg(format!("--device={device}"))
            .arg("--format=float32le")
            .arg(format!("--rate={CAPTURE_RATE}"))
            .arg(format!("--channels={CHANNELS}"))
            .arg(format!("--latency-msec={CAPTURE_LATENCY_MS}"))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let stdout = child.stdout.take()?;
        let (sender, receiver) = mpsc::sync_channel(CHUNK_QUEUE);
        let reader = thread::Builder::new()
            .name("gbonds-spectrum".to_string())
            .spawn(move || read_pcm(stdout, sender));
        if reader.is_err() {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        Some(Self { child, receiver })
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn read_pcm(mut stdout: impl Read, sender: SyncSender<Vec<f32>>) {
    let mut buffer = [0u8; 8192];
    let mut carry: Vec<u8> = Vec::with_capacity(buffer.len() + FRAME_BYTES);
    loop {
        let read = match stdout.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => read,
            Err(_) => break,
        };
        carry.extend_from_slice(&buffer[..read]);
        let frames = carry.len() / FRAME_BYTES;
        if frames == 0 {
            continue;
        }
        let usable = frames * FRAME_BYTES;
        let mut samples = Vec::with_capacity(frames * CHANNELS);
        for frame in carry[..usable].as_chunks::<FRAME_BYTES>().0 {
            for channel in 0..CHANNELS {
                let start = channel * SAMPLE_BYTES;
                let value = f32::from_le_bytes([
                    frame[start],
                    frame[start + 1],
                    frame[start + 2],
                    frame[start + 3],
                ]);
                samples.push(if value.is_finite() { value } else { 0.0 });
            }
        }
        carry.drain(..usable);
        if sender.try_send(samples).is_err() {
            break;
        }
    }
}

fn band_ranges() -> [(usize, usize); BANDS] {
    let bin_hz = SAMPLE_RATE / FFT_SIZE as f32;
    let max_bin = FFT_SIZE / 2;
    let max_hz = MAX_HZ.min(SAMPLE_RATE * 0.45);
    let log_min = MIN_HZ.ln();
    let log_max = max_hz.ln();
    let mut ranges = [(1usize, 2usize); BANDS];
    let mut previous_high = 1usize;
    for (band, range) in ranges.iter_mut().enumerate() {
        let start = band as f32 / BANDS as f32;
        let end = (band + 1) as f32 / BANDS as f32;
        let low_hz = (log_min + (log_max - log_min) * start).exp();
        let high_hz = (log_min + (log_max - log_min) * end).exp();
        let low = ((low_hz / bin_hz).floor() as usize)
            .max(previous_high)
            .clamp(1, max_bin - 1);
        let high = ((high_hz / bin_hz).ceil() as usize)
            .max(low + 1)
            .min(max_bin);
        *range = (low, high);
        previous_high = high;
    }
    ranges
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed_sine(spectrum: &mut Spectrum, frequency: f32) {
        for index in 0..FFT_SIZE {
            let sample = (2.0 * PI * frequency * index as f32 / SAMPLE_RATE).sin() * 0.5;
            spectrum.ring_l[spectrum.write_pos] = sample;
            spectrum.ring_r[spectrum.write_pos] = sample;
            spectrum.write_pos = (spectrum.write_pos + 1) % FFT_SIZE;
        }
        for _ in 0..12 {
            spectrum.analyze(0.02);
        }
    }

    #[test]
    fn fft_finds_bass_in_the_low_bands() {
        let mut spectrum = Spectrum::new();
        feed_sine(&mut spectrum, 60.0);
        assert!(spectrum.bands[0] > 0.2, "{:?}", spectrum.bands);
        assert!(spectrum.bands[0] > spectrum.bands[BANDS - 1]);
    }

    #[test]
    fn fft_finds_mids_higher_than_bass() {
        let mut spectrum = Spectrum::new();
        feed_sine(&mut spectrum, 1_000.0);
        let peak = spectrum
            .bands
            .iter()
            .enumerate()
            .max_by(|left, right| left.1.total_cmp(right.1))
            .map(|(index, _)| index)
            .unwrap();
        assert!(
            (4..=9).contains(&peak),
            "peak band {peak}: {:?}",
            spectrum.bands
        );
    }

    #[test]
    fn silence_decays_to_minimum() {
        let mut spectrum = Spectrum::new();
        spectrum.bands.fill(0.8);
        for _ in 0..40 {
            spectrum.decay(0.05);
        }
        assert!(spectrum.bands.iter().all(|band| *band == 0.0));
    }
}
