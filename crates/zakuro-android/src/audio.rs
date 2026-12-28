use crate::audio_queue::{enqueue_shared, Fill, Pace, Queue as Managed, Stretch};
use crate::output::Output;
use ndk::audio::{
    AudioCallbackResult, AudioDirection, AudioFormat, AudioPerformanceMode, AudioStream,
    AudioInputPreset, AudioStreamBuilder, AudioStreamDataCallback, AudioUsage,
};
use std::{
    cell::RefCell,
    collections::VecDeque,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
};

const CAPACITY: usize = 8192;
struct Legacy {
    frames: VecDeque<[i16; 2]>,
    fraction: f64,
    underruns: u64,
    pace: Pace,
    fill: Fill,
}
enum Shared {
    Legacy(Arc<Mutex<Legacy>>),
    Managed(Arc<Mutex<Managed>>, RefCell<Stretch>, RefCell<Vec<[f32; 2]>>),
}
pub struct Audio {
    stream: AudioStream,
    shared: Shared,
    disconnected: Arc<AtomicBool>,
}
impl Audio {
    pub fn open(managed: bool, low_latency: bool) -> Result<Self, String> {
        let disconnected = Arc::new(AtomicBool::new(false));
        let failed = disconnected.clone();
        let (shared, callback): (Shared, AudioStreamDataCallback) = if managed {
            let queue = Arc::new(Mutex::new(Managed::new(1.0)));
            let reader = queue.clone();
            let callback: AudioStreamDataCallback = Box::new(move |stream, data, count| {
                let output = unsafe {
                    std::slice::from_raw_parts_mut(data.cast::<[f32; 2]>(), count as usize)
                };
                let Ok(mut queue) = reader.lock() else {
                    output.fill([0.0; 2]);
                    return AudioCallbackResult::Continue;
                };
                queue.step = zakuro_core::AUDIO_SAMPLE_RATE / f64::from(stream.sample_rate());
                for out in output {
                    *out = queue.next();
                }
                AudioCallbackResult::Continue
            });
            (Shared::Managed(queue, RefCell::new(Stretch::new()), RefCell::default()), callback)
        } else {
            let queue = Arc::new(Mutex::new(Legacy {
                frames: VecDeque::with_capacity(CAPACITY),
                fraction: 0.0,
                underruns: 0,
                pace: Pace::new(),
                fill: Fill::default(),
            }));
            let reader = queue.clone();
            let callback: AudioStreamDataCallback = Box::new(move |stream, data, count| {
                let output = unsafe {
                    std::slice::from_raw_parts_mut(data.cast::<[f32; 2]>(), count as usize)
                };
                output.fill([0.0; 2]);
                let Ok(mut queue) = reader.try_lock() else {
                    return AudioCallbackResult::Continue;
                };
                let step = zakuro_core::AUDIO_SAMPLE_RATE / f64::from(stream.sample_rate()) * queue.pace.now();
                for out in output {
                    if queue.frames.len() < 2 {
                        queue.fraction = 0.0;
                        queue.underruns += 1;
                        break;
                    }
                    let a = queue.frames[0];
                    let b = queue.frames[1];
                    let t = queue.fraction as f32;
                    *out = std::array::from_fn(|i| {
                        (f32::from(a[i]) + (f32::from(b[i]) - f32::from(a[i])) * t) / 32768.0
                    });
                    queue.fraction += step;
                    while queue.fraction >= 1.0 && !queue.frames.is_empty() {
                        queue.frames.pop_front();
                        queue.fraction -= 1.0;
                    }
                }
                AudioCallbackResult::Continue
            });
            (Shared::Legacy(queue), callback)
        };
        let mut builder = AudioStreamBuilder::new().map_err(|e| e.to_string())?;
        if low_latency {
            builder = builder.session_id(None).usage(AudioUsage::Game);
        }
        let stream = builder
            .direction(AudioDirection::Output)
            .channel_count(2)
            .format(AudioFormat::PCM_Float)
            .performance_mode(AudioPerformanceMode::LowLatency)
            .error_callback(Box::new(move |_, _| {
                failed.store(true, Ordering::Relaxed);
            }))
            .data_callback(callback)
            .open_stream()
            .map_err(|e| e.to_string())?;
        if stream.channel_count() != 2
            || stream.format() != AudioFormat::PCM_Float
            || stream.sample_rate() <= 0
        {
            return Err("AAudio did not negotiate stereo float PCM".into());
        }
        log::info!(
            "AAudio stream rate={} burst={} buffer={}/{} performance={:?} managed={} low_latency={}",
            stream.sample_rate(),
            stream.frames_per_burst(),
            stream.buffer_size_in_frames(),
            stream.buffer_capacity_in_frames(),
            stream.performance_mode(),
            managed,
            low_latency
        );
        stream.request_start().map_err(|e| e.to_string())?;
        Ok(Self {
            stream,
            shared,
            disconnected,
        })
    }
    pub fn push(&self, frames: &[[i16; 2]], volume: f32, speed: i32) {
        match &self.shared {
            Shared::Managed(queue, stretch, samples) => {
                let scale = volume / 32768.0;
                let mut samples = samples.borrow_mut();
                samples.clear();
                samples.extend(frames.iter().map(|s| s.map(|v| f32::from(v) * scale)));
                enqueue_shared(queue, &mut stretch.borrow_mut(), &samples, speed);
            }
            Shared::Legacy(queue) => {
                if let Ok(mut guard) = queue.lock() {
                    let queue = &mut *guard;
                    queue.fill.note(queue.frames.len());
                    queue.pace.advance_one_tick();
                    let frames = &frames[frames.len().saturating_sub(CAPACITY)..];
                    let excess = (queue.frames.len() + frames.len()).saturating_sub(CAPACITY);
                    queue.frames.drain(..excess);
                    queue.frames.extend(frames.iter().map(|frame| {
                        frame.map(|v| {
                            (f32::from(v) * volume).round().clamp(-32768.0, 32767.0) as i16
                        })
                    }));
                    queue.fill.note(queue.frames.len());
                }
            }
        }
    }
    pub fn set_pace(&self, pace: f64) {
        match &self.shared {
            Shared::Managed(queue, ..) => {
                if let Ok(mut queue) = queue.lock() {
                    queue.set_pace(pace);
                }
            }
            Shared::Legacy(queue) => {
                if let Ok(mut queue) = queue.lock() {
                    queue.pace.set(pace);
                }
            }
        }
    }
    pub fn take_fill(&self) -> (f64, f64) {
        let (low, high) = match &self.shared {
            Shared::Managed(queue, ..) => queue.lock().map_or((0, 0), |mut queue| queue.take_fill()),
            Shared::Legacy(queue) => queue.lock().map_or((0, 0), |mut queue| {
                let queued = queue.frames.len();
                queue.fill.note(queued);
                queue.fill.take(queued)
            }),
        };
        (milliseconds(low), milliseconds(high))
    }
    pub fn take_stats(&self) -> (f64, u64) {
        let (len, underruns) = match &self.shared {
            Shared::Managed(queue, ..) => queue.lock().map_or((0, 0), |mut q| {
                (q.samples.len(), std::mem::take(&mut q.underruns))
            }),
            Shared::Legacy(queue) => queue.lock().map_or((0, 0), |mut q| {
                (q.frames.len(), std::mem::take(&mut q.underruns))
            }),
        };
        (milliseconds(len), underruns)
    }
    fn disconnected(&self) -> bool {
        self.disconnected.load(Ordering::Relaxed)
    }
}
fn milliseconds(samples: usize) -> f64 {
    samples as f64 * 1000.0 / zakuro_core::AUDIO_SAMPLE_RATE
}
impl Output for Audio {
    fn pause(&self) -> bool {
        self.stream.request_pause().inspect_err(|e| log::warn!("AAudio pause: {e}")).is_ok()
    }
    fn start(&self) -> bool {
        self.stream.request_start().inspect_err(|e| log::warn!("AAudio start: {e}")).is_ok()
    }
    fn lost(&self) -> bool {
        self.disconnected()
    }
    fn clear(&self) {
        match &self.shared {
            Shared::Managed(queue, stretch, _) => {
                if let Ok(mut queue) = queue.lock() {
                    queue.clear();
                }
                stretch.borrow_mut().clear();
            }
            Shared::Legacy(queue) => {
                if let Ok(mut queue) = queue.lock() {
                    queue.frames.clear();
                    queue.fraction = 0.0;
                }
            }
        }
    }
}
impl Drop for Audio {
    fn drop(&mut self) {
        let _ = self.stream.request_stop();
    }
}

pub fn listen(heard: Arc<Mutex<crate::input::Heard>>) -> Option<Box<dyn Send>> {
    let opened = AudioStreamBuilder::new().and_then(|builder| {
        builder
            .direction(AudioDirection::Input)
            .channel_count(1)
            .format(AudioFormat::PCM_I16)
            .input_preset(AudioInputPreset::Generic)
            .data_callback(Box::new(move |stream, data, count| {
                let samples = unsafe { std::slice::from_raw_parts(data.cast::<i16>(), count.max(0) as usize) };
                if let Ok(mut heard) = heard.lock() {
                    heard.push(f64::from(stream.sample_rate()), samples);
                }
                AudioCallbackResult::Continue
            }))
            .open_stream()
    });
    let stream = match opened {
        Ok(stream) => stream,
        Err(error) => {
            log::warn!("could not open the microphone, the game hears silence: {error}");
            return None;
        }
    };
    if stream.channel_count() != 1 || stream.format() != AudioFormat::PCM_I16 || stream.sample_rate() <= 0 {
        log::warn!("the microphone did not give mono 16-bit sound, the game hears silence");
        return None;
    }
    if let Err(error) = stream.request_start() {
        log::warn!("could not start the microphone, the game hears silence: {error}");
        return None;
    }
    log::info!("listening to the microphone at {} Hz", stream.sample_rate());
    Some(Box::new(Listening(stream)))
}

struct Listening(AudioStream);
unsafe impl Send for Listening {}
impl Drop for Listening {
    fn drop(&mut self) {
        let _ = self.0.request_stop();
    }
}
