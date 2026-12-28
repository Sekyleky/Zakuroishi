use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Mutex};

use zakuro_core::AUDIO_SAMPLE_RATE;

const PACE_LIMITS: (f64, f64) = (0.985, 1.015);
const PACE_JUMP_GUARD: f64 = 0.001;
const RELEASE_SLEW: f64 = 0.0001;
const DRIFT: f64 = 0.005;
const TRIM_GAIN: f64 = 3e-5;

static PACE: AtomicU64 = AtomicU64::new(1.0f64.to_bits());
static FILL: Mutex<Option<(f64, f64)>> = Mutex::new(None);

pub fn set_pace(pace: f64) {
    let pace = if pace.is_finite() { pace.clamp(PACE_LIMITS.0, PACE_LIMITS.1) } else { 1.0 };
    PACE.store(pace.to_bits(), Ordering::Relaxed);
}

pub fn take_fill() -> (f64, f64) {
    FILL.lock().ok().and_then(|mut fill| fill.take()).unwrap_or_default()
}

fn wanted_pace() -> f64 {
    f64::from_bits(PACE.load(Ordering::Relaxed))
}

fn note_fill(milliseconds: f64) {
    if let Ok(mut fill) = FILL.lock() {
        let (low, high) = fill.unwrap_or((milliseconds, milliseconds));
        *fill = Some((low.min(milliseconds), high.max(milliseconds)));
    }
}

trait Device {
    fn queued(&mut self) -> i64;
    fn write(&mut self, frames: &[[i16; 2]]);
    fn target(&self) -> f64 {
        0.1
    }
    fn underruns(&self) -> i32 {
        0
    }
    fn catch_up(&self) -> (f64, f64) {
        (self.target() * 4.0, self.target())
    }
    fn idle(&mut self, _idle: bool) {}
    fn bend(&mut self, _rate: f64) {}
}

pub fn play(samples: mpsc::Receiver<Vec<[i16; 2]>>) {
    std::thread::spawn(move || {
        let Ok(start) = samples.recv() else { return };
        let Some(mut device) = open() else {
            for _ in samples {}
            return;
        };
        let mut start = Some(start);
        let mut pacer = Pacer::new(device.target(), device.catch_up());
        let mut since_log = std::time::Instant::now();
        loop {
            let first = match start.take().map(Ok).unwrap_or_else(|| samples.recv_timeout(std::time::Duration::from_millis(500))) {
                Ok(first) => first,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    device.idle(true);
                    match samples.recv() {
                        Ok(first) => {
                            device.idle(false);
                            first
                        }
                        Err(_) => break,
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            };
            let mut input = first;
            for more in samples.try_iter() {
                input.extend_from_slice(&more);
            }
            if cfg!(target_os = "android") {
                pacer.wanted_pace = wanted_pace();
            }
            let behind = pacer.take(device.as_mut(), &input);
            note_fill(pacer.waiting / AUDIO_SAMPLE_RATE * 1000.0);
            if since_log.elapsed() >= std::time::Duration::from_secs(30) {
                log::info!(
                    "sound {:.0} ms behind, stretched {:.2} times (aiming at {:.2}), {} ms left out to catch up, {} underruns so far",
                    behind / AUDIO_SAMPLE_RATE * 1000.0,
                    pacer.applied,
                    pacer.ratio,
                    (std::mem::take(&mut pacer.dropped) as f64 / AUDIO_SAMPLE_RATE * 1000.0) as u64,
                    device.underruns()
                );
                since_log = std::time::Instant::now();
            }
        }
    });
}

struct Pacer {
    stretch: Stretch,
    target: f64,
    over: f64,
    to: f64,
    ratio: f64,
    applied: f64,
    wanted_pace: f64,
    pace: f64,
    trim: f64,
    rate: f64,
    waiting: f64,
    chunk: Vec<[i16; 2]>,
    dropped: usize,
}

impl Pacer {
    fn new(target_seconds: f64, (over, to): (f64, f64)) -> Pacer {
        let frames = |seconds: f64| AUDIO_SAMPLE_RATE * seconds;
        Pacer { stretch: Stretch::default(), target: frames(target_seconds), over: frames(over), to: frames(to), ratio: 1.0, applied: 1.0, wanted_pace: 1.0, pace: 1.0, trim: 0.0, rate: 1.0, waiting: 0.0, chunk: Vec::new(), dropped: 0 }
    }

    fn take(&mut self, device: &mut dyn Device, input: &[[i16; 2]]) -> f64 {
        self.stretch.feed(input);
        let queued = device.queued() as f64;
        let behind = queued + self.stretch.pending() as f64;
        if behind > self.over {
            self.dropped += self.stretch.skip((behind - self.to) as usize);
        }
        self.waiting = (queued + self.stretch.pending() as f64 - input.len() as f64).max(0.0);
        let (low, high) = (self.target * 0.6, self.target * 1.5 + (SEGMENT + SEEK) as f64);
        let enough = self.target * if self.applied == 1.0 { 0.5 } else { 0.9 };
        let short = queued < low && (!self.locked() || self.waiting < enough);
        let wanted = if short {
            1.0 + 4.0 * (low - queued) / self.target
        } else if behind > high {
            1.0 - (behind - high) / self.target
        } else {
            1.0
        };
        self.ratio += (wanted.clamp(0.75, 2.5) - self.ratio) * 0.1;
        let off = (self.ratio - 1.0).abs();
        let ratio = if off > 0.05 || (self.applied != 1.0 && off > 0.01) { self.ratio } else { 1.0 };
        self.applied = ratio;
        device.bend(self.steer());
        self.chunk.clear();
        self.stretch.stretch(ratio, &mut self.chunk);
        device.write(&self.chunk);
        behind
    }

    fn locked(&self) -> bool {
        self.wanted_pace != 1.0 || self.pace != 1.0
    }

    fn steer(&mut self) -> f64 {
        self.pace += (self.wanted_pace - self.pace).clamp(-PACE_JUMP_GUARD, PACE_JUMP_GUARD);
        if !self.locked() {
            self.trim = 0.0;
            self.rate += (1.0 - self.rate).clamp(-RELEASE_SLEW, RELEASE_SLEW);
        } else {
            let fill = ((self.waiting - self.target) / self.target).clamp(-1.0, 1.0);
            if self.applied == 1.0 {
                self.trim = (self.trim + fill * TRIM_GAIN).clamp(-DRIFT, DRIFT);
            }
            self.rate = self.pace * (1.0 + DRIFT * fill + self.trim);
        }
        self.rate
    }
}

#[cfg(not(target_os = "android"))]
fn open() -> Option<Box<dyn Device>> {
    Alsa::open().map(|alsa| Box::new(alsa) as Box<dyn Device>)
}

#[cfg(target_os = "android")]
fn open() -> Option<Box<dyn Device>> {
    AAudio::open().map(|aaudio| Box::new(aaudio) as Box<dyn Device>)
}

#[cfg(not(target_os = "android"))]
struct Alsa {
    _library: libloading::Library,
    pcm: *mut u8,
    write: unsafe extern "C" fn(*mut u8, *const u8, u64) -> i64,
    recover: unsafe extern "C" fn(*mut u8, i32, i32) -> i32,
    delay: unsafe extern "C" fn(*mut u8, *mut i64) -> i32,
    start: unsafe extern "C" fn(*mut u8) -> i32,
    broken: bool,
    dry: i32,
    idle: bool,
    stopped: bool,
}

#[cfg(not(target_os = "android"))]
impl Alsa {
    fn open() -> Option<Alsa> {
        unsafe {
            let Ok(alsa) = libloading::Library::new("libasound.so.2") else {
                log::warn!("no libasound, playing without sound");
                return None;
            };
            let open: libloading::Symbol<unsafe extern "C" fn(*mut *mut u8, *const u8, i32, i32) -> i32> = alsa.get(b"snd_pcm_open\0").ok()?;
            let set: libloading::Symbol<unsafe extern "C" fn(*mut u8, i32, i32, u32, u32, i32, u32) -> i32> = alsa.get(b"snd_pcm_set_params\0").ok()?;
            let write = *alsa.get::<unsafe extern "C" fn(*mut u8, *const u8, u64) -> i64>(b"snd_pcm_writei\0").ok()?;
            let recover = *alsa.get::<unsafe extern "C" fn(*mut u8, i32, i32) -> i32>(b"snd_pcm_recover\0").ok()?;
            let delay = *alsa.get::<unsafe extern "C" fn(*mut u8, *mut i64) -> i32>(b"snd_pcm_delay\0").ok()?;
            let start = *alsa.get::<unsafe extern "C" fn(*mut u8) -> i32>(b"snd_pcm_start\0").ok()?;
            let mut pcm = std::ptr::null_mut();
            if open(&mut pcm, c"default".as_ptr().cast(), 0, 0) < 0 || set(pcm, 2, 3, 2, AUDIO_SAMPLE_RATE.round() as u32, 1, 150_000) < 0 {
                log::warn!("could not open the sound device, playing without sound");
                return None;
            }
            if let Ok(get) = alsa.get::<unsafe extern "C" fn(*mut u8, *mut u64, *mut u64) -> i32>(b"snd_pcm_get_params\0") {
                let (mut buffer, mut period) = (0, 0);
                get(pcm, &mut buffer, &mut period);
                log::info!("sound at {} Hz, the device buffering {buffer} samples in periods of {period}", AUDIO_SAMPLE_RATE.round());
            }
            Some(Alsa { _library: alsa, pcm, write, recover, delay, start, broken: false, dry: 0, idle: false, stopped: false })
        }
    }
}

#[cfg(not(target_os = "android"))]
impl Device for Alsa {
    fn target(&self) -> f64 {
        0.15
    }

    fn catch_up(&self) -> (f64, f64) {
        (1.0, 1.0)
    }

    fn underruns(&self) -> i32 {
        self.dry
    }

    fn idle(&mut self, idle: bool) {
        self.idle |= idle;
    }

    fn queued(&mut self) -> i64 {
        let mut queued = 0i64;
        if unsafe { (self.delay)(self.pcm, &mut queued) } < 0 {
            queued = 0;
        }
        queued
    }

    fn write(&mut self, frames: &[[i16; 2]]) {
        let mut done = 0;
        while done < frames.len() {
            let written = unsafe { (self.write)(self.pcm, frames[done..].as_ptr().cast(), (frames.len() - done) as u64) };
            if written < 0 {
                self.dry += i32::from(written == -32 && !self.idle);
                let recovered = unsafe { (self.recover)(self.pcm, written as i32, 1) };
                self.stopped = true;
                if recovered < 0 {
                    if !self.broken {
                        log::warn!("the sound device failed ({written}) and did not recover ({recovered}), sound stops");
                        self.broken = true;
                    }
                    break;
                }
            } else {
                done += written as usize;
            }
        }
        if done > 0 {
            self.idle = false;
        }
        if self.stopped && self.queued() as f64 >= AUDIO_SAMPLE_RATE * self.target() / 2.0 {
            self.stopped = false;
            unsafe { (self.start)(self.pcm) };
        }
    }
}

#[cfg(any(target_os = "android", test))]
struct Resampler {
    step: f64,
    rate: f64,
    at: f64,
    last: [f32; 2],
}

#[cfg(any(target_os = "android", test))]
impl Resampler {
    fn new(step: f64) -> Resampler {
        Resampler { step, rate: 1.0, at: 0.0, last: [0.0; 2] }
    }

    fn resample(&mut self, frames: &[[i16; 2]], out: &mut Vec<[i16; 2]>) {
        let step = self.step * self.rate;
        for frame in frames {
            let next = frame.map(f32::from);
            while self.at < 1.0 {
                let t = self.at as f32;
                out.push([0, 1].map(|channel| (self.last[channel] + (next[channel] - self.last[channel]) * t) as i16));
                self.at += step;
            }
            self.at -= 1.0;
            self.last = next;
        }
    }
}

#[cfg(target_os = "android")]
const AAUDIO_TARGET: f64 = 0.1;

#[cfg(target_os = "android")]
struct AAudio {
    stream: ndk::audio::AudioStream,
    resampler: Resampler,
    out: Vec<[i16; 2]>,
    lost: Option<std::time::Instant>,
}

#[cfg(target_os = "android")]
impl AAudio {
    fn open() -> Option<AAudio> {
        use ndk::audio::{AudioDirection, AudioFormat, AudioPerformanceMode, AudioSharingMode, AudioStreamBuilder};
        let opened = AudioStreamBuilder::new().and_then(|builder| {
            builder
                .direction(AudioDirection::Output)
                .format(AudioFormat::PCM_I16)
                .channel_count(2)
                .sharing_mode(AudioSharingMode::Shared)
                .performance_mode(AudioPerformanceMode::None)
                .buffer_capacity_in_frames((AAUDIO_TARGET * 2.0 * 48_000.0) as i32)
                .open_stream()
        });
        let stream = match opened {
            Ok(stream) => stream,
            Err(error) => {
                log::warn!("could not open AAudio, playing without sound, {error:?}");
                return None;
            }
        };
        let burst = stream.frames_per_burst().max(64);
        let rate = stream.sample_rate().max(1) as f64;
        let wanted = ((AAUDIO_TARGET * 2.0 * rate) as u32).div_ceil(burst as u32).max(2) as i32 * burst;
        let _ = stream.set_buffer_size_in_frames(wanted);
        let size = stream.buffer_size_in_frames();
        if let Err(error) = stream.request_start() {
            log::warn!("could not start AAudio, playing without sound, {error:?}");
            return None;
        }
        log::info!("sound through AAudio at {rate} Hz, {burst} frames a burst, a buffer of {size} of {} frames, {:?}", stream.buffer_capacity_in_frames(), stream.performance_mode());
        Some(AAudio { resampler: Resampler::new(AUDIO_SAMPLE_RATE / rate as f64), stream, out: Vec::new(), lost: None })
    }
}

#[cfg(target_os = "android")]
impl Device for AAudio {
    fn queued(&mut self) -> i64 {
        let device = (self.stream.frames_written() - self.stream.frames_read()).max(0);
        (device as f64 * self.resampler.step) as i64
    }

    fn bend(&mut self, rate: f64) {
        self.resampler.rate = rate;
    }

    fn target(&self) -> f64 {
        AAUDIO_TARGET
    }

    fn underruns(&self) -> i32 {
        self.stream.x_run_count()
    }

    fn idle(&mut self, idle: bool) {
        let _ = if idle { self.stream.request_pause() } else { self.stream.request_start() };
    }

    fn write(&mut self, frames: &[[i16; 2]]) {
        self.out.clear();
        self.resampler.resample(frames, &mut self.out);
        let mut done = 0;
        while done < self.out.len() {
            match unsafe { self.stream.write(self.out[done..].as_ptr().cast(), (self.out.len() - done) as i32, 100_000_000) } {
                Err(ndk::audio::AudioError::Disconnected) => {
                    if self.lost.is_none_or(|lost| lost.elapsed().as_secs() >= 1) {
                        match AAudio::open() {
                            Some(fresh) => *self = fresh,
                            None => self.lost = Some(std::time::Instant::now()),
                        }
                    }
                    break;
                }
                Ok(0) | Err(_) => break,
                Ok(written) => done += written as usize,
            }
        }
    }
}

const SEGMENT: usize = 1024;
const OVERLAP: usize = 256;
const SEEK: usize = 192;
const HOP: usize = SEGMENT - OVERLAP;

#[derive(Default)]
struct Stretch {
    input: Vec<[f32; 2]>,
    at: f64,
    tail: Vec<[f32; 2]>,
    moved: bool,
}

impl Stretch {
    fn feed(&mut self, samples: &[[i16; 2]]) {
        self.input.extend(samples.iter().map(|&[l, r]| [l as f32, r as f32]));
    }

    fn pending(&self) -> usize {
        self.input.len().saturating_sub(self.at as usize)
    }

    fn skip(&mut self, frames: usize) -> usize {
        let frames = frames.min(self.pending());
        self.at += frames as f64;
        self.moved |= frames > 0;
        frames
    }

    fn stretch(&mut self, ratio: f64, out: &mut Vec<[i16; 2]>) {
        let step = HOP as f64 / ratio;
        loop {
            let base = self.at.round() as usize;
            if base + SEEK + SEGMENT > self.input.len() {
                break;
            }
            let mut best = (f32::MIN, base);
            if self.tail.is_empty() || (ratio == 1.0 && !self.moved) {
                best.1 = base;
            } else {
                for start in (base.saturating_sub(SEEK)..=base + SEEK).step_by(4) {
                    let score: f32 = (0..OVERLAP)
                        .step_by(2)
                        .map(|i| {
                            let (a, b) = (self.tail[i], self.input[start + i]);
                            (a[0] + a[1]) * (b[0] + b[1])
                        })
                        .sum();
                    if score > best.0 {
                        best = (score, start);
                    }
                }
            }
            let start = best.1;
            for i in 0..HOP {
                let sample = self.input[start + i];
                let mixed = if i < OVERLAP && !self.tail.is_empty() {
                    let w = i as f32 / OVERLAP as f32;
                    [self.tail[i][0] * (1.0 - w) + sample[0] * w, self.tail[i][1] * (1.0 - w) + sample[1] * w]
                } else {
                    sample
                };
                out.push(mixed.map(|value| value.clamp(-32768.0, 32767.0) as i16));
            }
            self.tail = self.input[start + HOP..start + SEGMENT].to_vec();
            self.at = if ratio == 1.0 { (start + HOP) as f64 } else { self.at + step };
            self.moved = ratio != 1.0;
        }
        let used = (self.at as usize).saturating_sub(SEEK);
        if used > 0 {
            self.input.drain(..used);
            self.at -= used as f64;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Simulated {
        capacity: usize,
        period: usize,
        target: f64,
        queued: usize,
        played: usize,
        dry: usize,
    }

    impl Device for Simulated {
        fn queued(&mut self) -> i64 {
            self.queued as i64
        }

        fn write(&mut self, frames: &[[i16; 2]]) {
            let mut left = frames.len();
            while left > 0 {
                let room = self.capacity - self.queued;
                if room == 0 {
                    let burst = self.period.min(self.queued);
                    self.queued -= burst;
                    self.played += burst;
                    continue;
                }
                let taken = room.min(left);
                self.queued += taken;
                left -= taken;
            }
        }

        fn target(&self) -> f64 {
            self.target
        }
    }

    fn run((capacity, period, target): (usize, usize, f64), speed: f64, minutes: f64, all_at_once: bool) -> (f64, usize) {
        let (behind, dry, _) = run_counted((capacity, period, target), speed, minutes, all_at_once);
        (behind, dry)
    }

    fn run_counted((capacity, period, target): (usize, usize, f64), speed: f64, minutes: f64, all_at_once: bool) -> (f64, usize, usize) {
        let mut device = Simulated { capacity, period, target, queued: 0, played: 0, dry: 0 };
        let mut pacer = Pacer::new(device.target(), device.catch_up());
        let per_frame = (AUDIO_SAMPLE_RATE / 60.0) as usize;
        let tone: Vec<[i16; 2]> = (0..per_frame).map(|i| [((i as f32 * 0.07).sin() * 8000.0) as i16; 2]).collect();
        let mut channel: std::collections::VecDeque<Vec<[i16; 2]>> = Default::default();
        let mut made = 0usize;
        let mut catch_up = |played: usize, channel: &mut std::collections::VecDeque<Vec<[i16; 2]>>| {
            while ((made + per_frame) as f64) <= played as f64 * speed + per_frame as f64 {
                channel.push_back(tone.clone());
                made += per_frame;
            }
        };
        let end = (AUDIO_SAMPLE_RATE * 60.0 * minutes) as usize;
        let mut flips = 0;
        while device.played < end {
            catch_up(device.played, &mut channel);
            let Some(first) = channel.pop_front() else {
                device.dry += usize::from(device.queued < device.period && device.played > AUDIO_SAMPLE_RATE as usize);
                let burst = device.period.min(device.queued).max(1);
                device.queued = device.queued.saturating_sub(burst);
                device.played += burst;
                continue;
            };
            let mut input = first;
            if all_at_once {
                input.extend(channel.drain(..).flatten());
            }
            let was = pacer.applied == 1.0;
            pacer.take(&mut device, &input);
            flips += usize::from(was != (pacer.applied == 1.0));
        }
        let waiting: usize = channel.iter().map(Vec::len).sum();
        ((waiting as f64 + pacer.stretch.pending() as f64 + device.queued as f64 / pacer.ratio) / AUDIO_SAMPLE_RATE, device.dry, flips)
    }

    #[test]
    fn a_slow_title_is_stretched_steadily() {
        for speed in [0.9, 0.75, 0.6, 0.5] {
            let (_, dry, turns) = run_counted((4909, 1227, 0.15), speed, 2.0, true);
            assert!(turns <= 10 && dry == 0, "at {speed}, {turns} turns in two minutes, {dry} times dry");
        }
    }

    #[test]
    fn a_small_buffer_does_not_drift() {
        let behind = run((192, 96, 0.05), 1.0, 5.0, true).0;
        assert!(behind < 0.2, "{:.0} ms behind after five minutes", behind * 1000.0);
    }

    #[test]
    fn a_roomy_buffer_stays_near_the_target() {
        let behind = run((4096, 96, 0.05), 1.0, 5.0, true).0;
        assert!(behind < 0.2, "{:.0} ms behind after five minutes", behind * 1000.0);
    }

    #[test]
    fn a_fast_title_does_not_drift() {
        let behind = run((4096, 96, 0.05), 1.05, 5.0, true).0;
        assert!(behind < 0.25, "{:.0} ms behind after five minutes", behind * 1000.0);
    }

    #[test]
    fn a_slow_title_keeps_the_device_playing() {
        for speed in [0.75, 0.6, 0.5] {
            let (_, dry) = run((4909, 1227, 0.15), speed, 2.0, false);
            assert_eq!(dry, 0, "at {speed} the device ran dry {dry} times");
        }
    }

    #[test]
    fn unstretched_sound_goes_out_as_it_came() {
        let square: Vec<[i16; 2]> = (0..48_000).map(|i| if (i / 37) % 2 == 0 { [6000; 2] } else { [-6000; 2] }).collect();
        let mut stretch = Stretch::default();
        let mut out = Vec::new();
        for chunk in square.chunks(547) {
            stretch.feed(chunk);
            stretch.stretch(1.0, &mut out);
        }
        assert!(out.len() > 40_000);
        assert!(out == square[..out.len()], "spliced at {:?}", out.iter().zip(&square).position(|(a, b)| a != b));
    }

    #[test]
    fn sound_near_the_target_goes_out_as_it_came() {
        struct Steady(Vec<[i16; 2]>);
        impl Device for Steady {
            fn queued(&mut self) -> i64 {
                (AUDIO_SAMPLE_RATE * 0.1) as i64
            }
            fn write(&mut self, frames: &[[i16; 2]]) {
                self.0.extend_from_slice(frames);
            }
        }
        let square: Vec<[i16; 2]> = (0..96_000).map(|i| if (i / 37) % 2 == 0 { [6000; 2] } else { [-6000; 2] }).collect();
        let (mut device, mut pacer) = (Steady(Vec::new()), Pacer::new(0.1, (0.4, 0.1)));
        for chunk in square.chunks(545) {
            pacer.take(&mut device, chunk);
        }
        assert!(device.0.len() > 80_000);
        assert!(device.0 == square[..device.0.len()], "spliced at {:?}", device.0.iter().zip(&square).position(|(a, b)| a != b));
    }

    #[test]
    fn stretching_then_not_leaves_no_splice() {
        let square: Vec<[i16; 2]> = (0..96_000).map(|i| if (i / 37) % 2 == 0 { [6000; 2] } else { [-6000; 2] }).collect();
        for chunks in [547, 1000, 2000] {
            let (mut stretch, mut out, mut turn) = (Stretch::default(), Vec::new(), 0);
            for (index, chunk) in square.chunks(chunks).enumerate() {
                if index == 40_000 / chunks {
                    turn = out.len();
                }
                stretch.feed(chunk);
                stretch.stretch(if turn == 0 { 1.3 } else { 1.0 }, &mut out);
            }
            let mixed = out[turn..].iter().filter(|sample| sample[0].abs() < 4000).count();
            assert!(out.len() - turn > 40_000 && mixed <= 8, "{mixed} samples mixed down after the turn, chunks of {chunks}");
        }
    }

    #[test]
    fn skipping_leaves_out_only_what_is_pending() {
        let mut stretch = Stretch::default();
        stretch.feed(&[[0; 2]; 1000]);
        assert_eq!(stretch.pending(), 1000);
        assert_eq!(stretch.skip(400), 400);
        assert_eq!(stretch.pending(), 600);
        assert_eq!(stretch.skip(10_000), 600);
        assert_eq!(stretch.pending(), 0);
    }

    const DEVICE_RATE: f64 = 48_000.0;
    const BURSTS: [usize; 3] = [192, 960, 1920];
    const TICK: f64 = 1.0 / 60.0;
    const SETTLING: f64 = 30.0;

    struct Speaker {
        resampler: Resampler,
        queued: usize,
        out: Vec<[i16; 2]>,
    }

    impl Device for Speaker {
        fn queued(&mut self) -> i64 {
            (self.queued as f64 * self.resampler.step) as i64
        }

        fn write(&mut self, frames: &[[i16; 2]]) {
            self.out.clear();
            self.resampler.resample(frames, &mut self.out);
            self.queued = (self.queued + self.out.len()).min((DEVICE_RATE * 0.2) as usize);
        }

        fn bend(&mut self, rate: f64) {
            self.resampler.rate = rate;
        }
    }

    #[derive(Debug)]
    struct Heard {
        low_ms: f64,
        high_ms: f64,
        device_low_ms: f64,
        stretched: usize,
        dry: usize,
        rate: (f64, f64),
    }

    fn listen(pace: f64, speed: f64, clock_error: f64, burst: usize, minutes: f64) -> Heard {
        let mut speaker = Speaker { resampler: Resampler::new(AUDIO_SAMPLE_RATE / DEVICE_RATE), queued: 0, out: Vec::new() };
        let mut pacer = Pacer::new(0.1, (0.4, 0.1));
        pacer.wanted_pace = pace;
        let tick_seconds = TICK / speed;
        let (mut made, mut sent) = (0.0, 0usize);
        let (mut played, mut consumed) = (0usize, 0.0);
        let mut heard = Heard { low_ms: f64::MAX, high_ms: 0.0, device_low_ms: f64::MAX, stretched: 0, dry: 0, rate: (f64::MAX, 0.0) };
        for tick in 0..(minutes * 60.0 / tick_seconds) as usize {
            let settled = tick as f64 * tick_seconds > SETTLING;
            consumed += DEVICE_RATE * (1.0 + clock_error) * tick_seconds;
            while consumed - played as f64 >= burst as f64 {
                played += burst;
                heard.dry += usize::from(speaker.queued < burst && tick as f64 * tick_seconds > 1.0);
                speaker.queued = speaker.queued.saturating_sub(burst);
            }
            if settled {
                heard.device_low_ms = heard.device_low_ms.min(speaker.queued as f64 / DEVICE_RATE * 1000.0);
            }
            made += AUDIO_SAMPLE_RATE * TICK;
            let count = made as usize - sent;
            sent += count;
            pacer.take(&mut speaker, &vec![[1000; 2]; count]);
            if settled {
                let waiting = pacer.waiting / AUDIO_SAMPLE_RATE * 1000.0;
                heard.low_ms = heard.low_ms.min(waiting);
                heard.high_ms = heard.high_ms.max(waiting);
                heard.stretched += usize::from(pacer.applied != 1.0);
                heard.rate = (heard.rate.0.min(pacer.rate), heard.rate.1.max(pacer.rate));
            }
        }
        heard
    }

    #[test]
    fn locked_to_the_screen_the_sound_follows_without_stretching() {
        for pace in [0.9938, 0.9966, 1.0038, 1.0067] {
            for clock_error in [-200e-6, 200e-6] {
                for burst in BURSTS {
                    let heard = listen(pace, pace, clock_error, burst, 10.0);
                    println!("pace {pace} clock {:+.0} ppm burst {burst}: {heard:?}", clock_error * 1e6);
                    assert!(heard.low_ms > 50.0 && heard.high_ms < 150.0, "at {pace}, {heard:?}");
                    assert!(heard.stretched == 0 && heard.dry == 0, "at {pace}, {heard:?}");
                    assert!(heard.rate.0 > pace - 0.006 && heard.rate.1 < pace + 0.006, "at {pace}, {heard:?}");
                }
            }
        }
    }

    #[test]
    fn without_the_pace_the_same_screen_makes_the_sound_stretch() {
        let heard = listen(1.0, 0.9938, 0.0, 960, 10.0);
        println!("no pace at 0.9938: {heard:?}");
        assert!(heard.stretched > 0 && heard.rate == (1.0, 1.0), "{heard:?}");
    }

    #[test]
    fn real_slowness_is_still_stretched_while_locked() {
        for speed in [0.9, 0.75, 0.5] {
            for burst in BURSTS {
                let heard = listen(0.9938, speed, 0.0, burst, 2.0);
                println!("speed {speed} burst {burst} locked: {heard:?}");
                assert!(heard.stretched > 0 && heard.dry == 0, "at {speed}, {heard:?}");
            }
        }
    }

    #[test]
    fn a_jumping_pace_is_held_back_and_comes_all_the_way_back() {
        let mut pacer = Pacer::new(0.1, (0.4, 0.1));
        pacer.waiting = pacer.target * 2.0;
        assert_eq!(pacer.steer(), 1.0);
        pacer.waiting = pacer.target;
        let mut before = pacer.rate;
        for wanted in [0.9938, 1.0] {
            pacer.wanted_pace = wanted;
            for _ in 0..200 {
                let rate = pacer.steer();
                assert!((rate - before).abs() <= PACE_JUMP_GUARD * 1.000_001, "from {before} to {rate}");
                before = rate;
            }
            assert_eq!(pacer.rate, wanted);
        }
    }

    #[test]
    fn a_pace_already_moving_slowly_is_followed_at_once() {
        let mut pacer = Pacer::new(0.1, (0.4, 0.1));
        pacer.waiting = pacer.target;
        for tick in 1..=124 {
            pacer.wanted_pace = if tick <= 62 { 1.0 - 0.0001 * f64::from(tick) } else { 1.0 - 0.0001 * f64::from(124 - tick) };
            pacer.steer();
            assert_eq!(pacer.pace, pacer.wanted_pace, "at tick {tick}");
        }
    }

    #[test]
    fn bending_the_rate_leaves_no_step_in_the_sound() {
        let step = AUDIO_SAMPLE_RATE / DEVICE_RATE;
        let tone: Vec<[i16; 2]> = (0..48_000).map(|i| [((i as f32 * 0.07).sin() * 8000.0) as i16; 2]).collect();
        let steepest = |out: &[[i16; 2]]| out[2..].windows(2).map(|w| (i32::from(w[1][0]) - i32::from(w[0][0])).abs()).max().unwrap_or(0);
        let mut plain = Vec::new();
        Resampler::new(step).resample(&tone, &mut plain);
        let (mut bent, mut resampler) = (Vec::new(), Resampler::new(step));
        for (index, chunk) in tone.chunks(545).enumerate() {
            resampler.rate = [1.0, 1.015, 0.985][index % 3];
            resampler.resample(chunk, &mut bent);
        }
        assert!(steepest(&bent) <= steepest(&plain) * 102 / 100, "{} against {}", steepest(&bent), steepest(&plain));
    }

    #[test]
    fn the_pace_is_limited_and_the_fill_is_taken_once() {
        for (asked, got) in [(2.0, 1.015), (0.5, 0.985), (f64::NAN, 1.0), (1.0, 1.0)] {
            set_pace(asked);
            assert_eq!(wanted_pace(), got);
        }
        take_fill();
        for milliseconds in [90.0, 70.0, 110.0] {
            note_fill(milliseconds);
        }
        assert_eq!(take_fill(), (70.0, 110.0));
        assert_eq!(take_fill(), (0.0, 0.0));
    }
}
