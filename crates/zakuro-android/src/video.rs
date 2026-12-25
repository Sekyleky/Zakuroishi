//! The game as a video file: both screens and the sound, H.264 and AAC in an MP4, made on a thread of its own.
//! files/videos/<name>.mp4.part becomes <name>.mp4 once it is whole. It holds picture and sound, nothing of the game's memory.
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TrySendError};
use std::sync::Arc;

/// Both screens at twice the console's size, the top one above the bottom one.
pub const WIDTH: usize = 800;
pub const HEIGHT: usize = 960;
/// The sound's rate, one every phone's AAC encoder takes.
pub const RATE: u32 = 48_000;
const CPU_HZ: u64 = 268_111_856;
/// The DSP gives a sample every this many cycles, zakuro_core::AUDIO_SAMPLE_RATE.
const CYCLES_PER_SAMPLE: u64 = 8192;
/// Pictures waiting for the encoder at most: at 5x each is 17 MB.
const WAITING: usize = 2;
/// The sound may be this many of the DSP's samples off the picture, 0.1 s, before silence goes in or some goes out.
const SLACK: u64 = 3273;
/// Left free on the phone, and the longest file, under the 4 GB an MP4 of the phone's muxer ends at: about an hour.
const LEAVE_FREE: u64 = 64 << 20;
const LONGEST: u64 = 3500 << 20;

/// A screen's RGBA pixels, width and height.
pub type Picture = (Arc<Vec<u8>>, u32, u32);

/// Both screens as they were at a time in CPU cycles, and the sound since the last one, up to `end`.
pub struct Frame {
    screens: [Picture; 2],
    at: u64,
    sound: Vec<[i16; 2]>,
    end: u64,
}

/// What turns the picture and the sound into a file, the phone's encoders or a test's stand-in. Each call waits its turn.
pub trait Encoder {
    fn picture(&mut self, picture: &Canvas, us: u64) -> Result<(), String>;
    fn sound(&mut self, sound: &[[i16; 2]], us: u64) -> Result<(), String>;
    /// Writes what is left; the file plays only after it.
    fn finish(&mut self) -> Result<(), String>;
}

/// A finished video, and why it ends before it was told to.
#[derive(Debug, PartialEq)]
pub struct Video {
    pub path: PathBuf,
    pub why: Option<&'static str>,
}

fn microseconds(cycles: u64) -> u64 {
    (u128::from(cycles) * 1_000_000 / u128::from(CPU_HZ)) as u64
}

// --- the picture ---

/// Both screens as RGBA, WIDTH by HEIGHT, black beside the bottom one.
pub struct Canvas(Vec<u8>);

impl Canvas {
    fn new() -> Canvas {
        Canvas([0, 0, 0, 255].repeat(WIDTH * HEIGHT))
    }

    fn draw(&mut self, screens: &[Picture; 2]) {
        for (screen, x, y, width) in [(&screens[0], 0, 0, 800), (&screens[1], 80, 480, 640)] {
            let (pixels, wide, high) = (screen.0.as_slice(), screen.1 as usize, screen.2 as usize);
            if wide == 0 || high == 0 || pixels.len() < wide * high * 4 {
                continue;
            }
            let out = &mut self.0[(y * WIDTH + x) * 4..];
            if wide > width {
                shrink(pixels, wide, high, out, width, 480);
            } else {
                enlarge(pixels, wide, high, out, width, 480);
            }
        }
    }

    /// The canvas as BT.709 limited range YUV 4:2:0 in an encoder's buffer, and how many bytes of it that is.
    pub fn yuv(&self, layout: &Layout, out: &mut [u8]) -> Result<usize, String> {
        if out.len() < layout.least() {
            return Err("the phone's video encoder gave too small a buffer".into());
        }
        let (luma, chroma) = out.split_at_mut(layout.stride * layout.slice);
        for (row, out) in self.0.chunks_exact(WIDTH * 4).zip(luma.chunks_mut(layout.stride)) {
            for (pixel, out) in row.chunks_exact(4).zip(out) {
                let [r, g, b] = [pixel[0], pixel[1], pixel[2]].map(u32::from);
                *out = (((47 * r + 157 * g + 16 * b + 128) >> 8) + 16) as u8;
            }
        }
        // planar has all of U before all of V, each in rows half as long
        let (step, u_row, v_start) = if layout.planar { (1, layout.stride / 2, layout.stride / 2 * (layout.slice / 2)) } else { (2, layout.stride, 1) };
        for (y, rows) in self.0.chunks_exact(WIDTH * 8).enumerate() {
            let (above, below) = rows.split_at(WIDTH * 4);
            for (x, (above, below)) in above.chunks_exact(8).zip(below.chunks_exact(8)).enumerate() {
                let [r, g, b] = [0, 1, 2].map(|c| i32::from(above[c]) + i32::from(above[c + 4]) + i32::from(below[c]) + i32::from(below[c + 4]));
                let at = y * u_row + x * step;
                chroma[at] = (((-26 * r - 87 * g + 113 * b + 512) >> 10) + 128).min(240) as u8;
                chroma[v_start + at] = (((112 * r - 102 * g - 10 * b + 512) >> 10) + 128) as u8;
            }
        }
        Ok(out.len().min(layout.stride * layout.slice * 3 / 2))
    }
}

/// Up to twice the size: each pixel stays a sharp square.
fn enlarge(pixels: &[u8], wide: usize, high: usize, out: &mut [u8], width: usize, height: usize) {
    for y in 0..height {
        let from = y * high / height;
        let at = y * WIDTH * 4;
        if y > 0 && from == (y - 1) * high / height {
            out.copy_within(at - WIDTH * 4..at - WIDTH * 4 + width * 4, at);
            continue;
        }
        let row = &pixels[from * wide * 4..][..wide * 4];
        let out = &mut out[at..][..width * 4];
        if wide == width {
            out.copy_from_slice(row);
        } else {
            for (x, out) in out.chunks_exact_mut(4).enumerate() {
                out.copy_from_slice(&row[x * wide / width * 4..][..4]);
            }
        }
    }
}

/// Smaller: each pixel is the average of the area it covers.
fn shrink(pixels: &[u8], wide: usize, high: usize, out: &mut [u8], width: usize, height: usize) {
    // the rows first, which the compiler does many pixels at a time, then few rows are left for the columns
    let part = (1u64 << 40).div_ceil((wide * high) as u64);
    let mut sums = vec![0u32; wide * 4];
    for y in 0..height {
        let (top, bottom) = (y * high, (y + 1) * high);
        sums.fill(0);
        for from in top / height..bottom.div_ceil(height) {
            let share = (((from + 1) * height).min(bottom) - (from * height).max(top)) as u32;
            for (sum, value) in sums.iter_mut().zip(&pixels[from * wide * 4..][..wide * 4]) {
                *sum += u32::from(*value) * share;
            }
        }
        for (x, out) in out[y * WIDTH * 4..][..width * 4].chunks_exact_mut(4).enumerate() {
            let (left, right) = (x * wide, (x + 1) * wide);
            let mut sum = [0u32; 3];
            for from in left / width..right.div_ceil(width) {
                let share = (((from + 1) * width).min(right) - (from * width).max(left)) as u32;
                for (sum, value) in sum.iter_mut().zip(&sums[from * 4..]) {
                    *sum += value * share;
                }
            }
            for (out, sum) in out.iter_mut().zip(sum) {
                *out = ((u64::from(sum) * part + (1 << 39)) >> 40).min(255) as u8;
            }
        }
    }
}

/// How the encoder wants its pictures: Y rows `stride` apart and `slice` of them, then the colours.
#[derive(Debug, PartialEq)]
pub struct Layout {
    stride: usize,
    slice: usize,
    planar: bool,
}

impl Layout {
    /// MediaCodecInfo's COLOR_FormatYUV420SemiPlanar and COLOR_FormatYUV420Planar, in the order they are asked for.
    pub const FORMATS: [i32; 2] = [21, 19];
    const FLEXIBLE: i32 = 0x7F42_0888;

    /// From the format asked for and what the encoder says it takes. A flexible one is the one asked for.
    pub fn new(asked: i32, color: Option<i32>, stride: Option<i32>, slice: Option<i32>) -> Result<Layout, String> {
        let planar = match color.filter(|color| ![0, Self::FLEXIBLE].contains(color)).unwrap_or(asked) {
            21 => false,
            19 => true,
            other => return Err(format!("the phone's video encoder wants a picture format this app does not have ({other:#x})")),
        };
        let given = |value: Option<i32>, least: usize| match value {
            None | Some(0) => Ok(least),
            Some(value) => usize::try_from(value).ok().filter(|value| (least..=16384).contains(value) && value % 2 == 0)
                .ok_or(format!("the phone's video encoder wants a picture layout this app does not have ({value})")),
        };
        Ok(Layout { stride: given(stride, WIDTH)?, slice: given(slice, HEIGHT)?, planar })
    }

    /// Bytes up to the last one written.
    fn least(&self) -> usize {
        let rows = HEIGHT / 2 - 1;
        self.stride * self.slice + if self.planar { self.stride / 2 * (self.slice / 2 + rows) + WIDTH / 2 } else { self.stride * rows + WIDTH }
    }
}

// --- the sound ---

/// The DSP's 32728 Hz as RATE, a line between two samples as the game's own output draws it, and no further from the
/// picture than SLACK: silence stands in for sound the game did not make.
#[derive(Default)]
struct Sound {
    last: [i16; 2],
    /// Where the next sample lies after `last`, in 1/(CYCLES_PER_SAMPLE * RATE) of a DSP sample.
    phase: u64,
    taken: u64,
    given: u64,
}

impl Sound {
    /// The sound up to a time of the game, and the time it starts at in the file.
    fn feed(&mut self, sound: &[[i16; 2]], end: u64) -> (Vec<[i16; 2]>, u64) {
        const WHOLE: u64 = CYCLES_PER_SAMPLE * RATE as u64;
        let due = end / CYCLES_PER_SAMPLE;
        let have = self.taken + sound.len() as u64;
        let silence = if due > have + SLACK { due - have } else { 0 };
        let kept = sound.len() - (if have > due + SLACK { have - due } else { 0 }).min(sound.len() as u64) as usize;
        self.taken += silence + kept as u64;
        let start = self.given * 1_000_000 / u64::from(RATE);
        let mut out = Vec::with_capacity((silence as usize + kept) * 3 / 2 + 2);
        for sample in std::iter::repeat_n([0; 2], silence as usize).chain(sound[..kept].iter().copied()) {
            while self.phase < WHOLE {
                out.push([0, 1].map(|c| {
                    let (a, b) = (i64::from(self.last[c]), i64::from(sample[c]));
                    (a + (b - a) * self.phase as i64 / WHOLE as i64) as i16
                }));
                self.phase += CPU_HZ;
            }
            self.phase -= WHOLE;
            self.last = sample;
        }
        self.given += out.len() as u64;
        (out, start)
    }
}

// --- the file ---

/// files/videos/<name>.mp4, or "<name> 2.mp4" and so on when there is one. The name comes from the game's, so what a
/// file cannot be called goes.
pub fn free_name(files: &Path, name: &str) -> PathBuf {
    let name: String = name.chars().map(|c| if c.is_control() || "/\\:*?\"<>|".contains(c) { ' ' } else { c }).take(56).collect();
    let name = match name.trim_matches([' ', '.']) {
        "" => "Zakuroishi",
        name => name,
    };
    let folder = files.join("videos");
    std::iter::once(String::new()).chain((2u32..).map(|number| format!(" {number}")))
        .map(|number| folder.join(format!("{name}{number}.mp4")))
        .find(|path| !path.exists() && !part(path).exists())
        .unwrap_or_default()
}

fn part(path: &Path) -> PathBuf {
    path.with_extension("mp4.part")
}

/// The file being written, gone again unless it is kept.
struct Part(PathBuf);

impl Drop for Part {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Why a file of this size ends here, with this much free.
fn enough(written: u64, free: u64) -> Option<&'static str> {
    // moving it to the phone's Movies takes its size once more
    if free < written + LEAVE_FREE {
        Some("the storage is nearly full")
    } else if written > LONGEST {
        Some("it is as long as a video can be")
    } else {
        None
    }
}

/// The game thread's side of a video being made.
pub struct Recorder {
    frames: Option<SyncSender<Frame>>,
    thread: Option<std::thread::JoinHandle<Result<Option<Video>, String>>>,
    cancel: Arc<AtomicBool>,
    /// Waits for the encoder, or else leaves pictures out.
    waits: bool,
    count: u64,
    cycles: u64,
    /// When the next picture begins, and the sound no picture took yet.
    start: u64,
    sound: Vec<[i16; 2]>,
}

impl Recorder {
    /// `free` is the phone's free space in bytes. The encoder is opened on the thread, so what stops it comes from `done`.
    pub fn start<E: Encoder>(
        path: PathBuf,
        waits: bool,
        free: impl Fn() -> u64 + Send + 'static,
        open: impl FnOnce(std::fs::File) -> Result<E, String> + Send + 'static,
    ) -> Result<Recorder, String> {
        let (frames, taken) = sync_channel(WAITING);
        let cancel = Arc::new(AtomicBool::new(false));
        let cancelled = cancel.clone();
        let thread = std::thread::Builder::new()
            .name("video".into())
            .spawn(move || make(&path, taken, &cancelled, free, open))
            .map_err(|error| error.to_string())?;
        Ok(Recorder { frames: Some(frames), thread: Some(thread), cancel, waits, count: 0, cycles: 0, start: 0, sound: Vec::new() })
    }

    /// Adds a frame of the game. A game at 120 FPS gives every second picture. `screens` gets its time and gives it with
    /// the picture, or an earlier one's that is ready only now.
    pub fn add(&mut self, cycles: u64, refresh_rate: u32, sound: &[[i16; 2]], screens: impl FnOnce(u64) -> Option<(u64, [Picture; 2])>) {
        let Some(frames) = &self.frames else { return };
        self.sound.extend_from_slice(sound);
        self.cycles += cycles;
        self.count += 1;
        if self.count % u64::from(refresh_rate / 60).max(1) != 0 {
            return;
        }
        let start = std::mem::replace(&mut self.start, self.cycles);
        let Some((at, screens)) = screens(start) else { return };
        let frame = Frame { screens, at, sound: std::mem::take(&mut self.sound), end: self.cycles };
        let left = if self.waits { frames.send(frame).err().map(|error| error.0) } else {
            match frames.try_send(frame) {
                Ok(()) => None,
                Err(TrySendError::Full(frame)) => Some(frame),
                Err(TrySendError::Disconnected(_)) => None,
            }
        };
        if let Some(frame) = left {
            self.sound = frame.sound;
        }
    }

    /// Seconds of the game in it so far.
    pub fn seconds(&self) -> f64 {
        self.cycles as f64 / CPU_HZ as f64
    }

    /// No more is coming: the file is finished on its thread, or dropped.
    pub fn end(&mut self, keep: bool) {
        if !keep {
            self.cancel.store(true, Ordering::Relaxed);
        }
        self.frames = None;
    }

    /// Whether the video is still being added to.
    pub fn runs(&self) -> bool {
        self.frames.is_some()
    }

    /// How it went, once: the video, none when it was cancelled, or why there is none.
    pub fn done(&mut self) -> Option<Result<Option<Video>, String>> {
        self.thread.take_if(|thread| thread.is_finished())?.join().ok().or(Some(Err("it stopped halfway".into())))
    }
}

/// However the game is left, the file is whole or gone before its thread is.
impl Drop for Recorder {
    fn drop(&mut self) {
        // half of a clip is not the clip
        let keep = !(self.waits && self.runs());
        self.end(keep);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn make<E: Encoder>(
    path: &Path,
    frames: Receiver<Frame>,
    cancel: &AtomicBool,
    free: impl Fn() -> u64,
    open: impl FnOnce(std::fs::File) -> Result<E, String>,
) -> Result<Option<Video>, String> {
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder).map_err(|error| error.to_string())?;
    }
    if let Some(why) = enough(0, free()) {
        return Err(why.into());
    }
    let part = Part(part(path));
    let file = std::fs::File::options().read(true).write(true).create(true).truncate(true).open(&part.0).map_err(|error| error.to_string())?;
    let mut encoder = open(file)?;
    let (mut canvas, mut sound) = (Canvas::new(), Sound::default());
    let (mut count, mut why) = (0u32, None);
    for frame in frames {
        if cancel.load(Ordering::Relaxed) {
            return Ok(None);
        }
        canvas.draw(&frame.screens);
        encoder.picture(&canvas, microseconds(frame.at))?;
        let (samples, start) = sound.feed(&frame.sound, frame.end);
        encoder.sound(&samples, start)?;
        count += 1;
        if count % 60 == 0 {
            why = enough(std::fs::metadata(&part.0).map_or(0, |file| file.len()), free());
            if why.is_some() {
                break;
            }
        }
    }
    if cancel.load(Ordering::Relaxed) {
        return Ok(None);
    }
    if count == 0 {
        return Err("nothing was recorded".into());
    }
    encoder.finish()?;
    drop(encoder);
    std::fs::rename(&part.0, path).map_err(|error| error.to_string())?;
    Ok(Some(Video { path: path.into(), why }))
}

#[cfg(target_os = "android")]
pub use phone::{free_space, Phone};

/// The phone's own encoders and MP4 writer.
#[cfg(target_os = "android")]
mod phone {
    use super::*;
    use ndk::media::media_codec::{DequeuedInputBufferResult, DequeuedOutputBufferInfoResult, MediaCodec, MediaCodecDirection};
    use ndk::media::media_format::MediaFormat;
    use std::os::{fd::AsRawFd, unix::ffi::OsStrExt};
    use std::ptr::NonNull;
    use std::time::{Duration, Instant};

    /// An encoder that takes or gives nothing for this long has stopped.
    const STUCK: Duration = Duration::from_secs(5);
    const CODEC_CONFIG: u32 = 2;
    const END_OF_STREAM: u32 = 4;

    /// Free bytes for the app where a file lies; as much as there can be when it cannot be told, writing will say.
    pub fn free_space(folder: &Path) -> u64 {
        let Ok(folder) = std::ffi::CString::new(folder.as_os_str().as_bytes()) else { return u64::MAX / 2 };
        // SAFETY: statvfs is plain numbers, and the call fills it from a path that ends in zero.
        let mut stats: libc::statvfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statvfs(folder.as_ptr(), &mut stats) } != 0 {
            return u64::MAX / 2;
        }
        stats.f_bavail as u64 * stats.f_frsize as u64
    }

    struct Track {
        codec: MediaCodec,
        /// Its number in the file, once its format is known.
        index: Option<usize>,
        ended: bool,
    }

    struct Packet {
        track: usize,
        bytes: Vec<u8>,
        us: i64,
        flags: u32,
    }

    /// AMediaMuxer, which ndk has no wrapper for.
    struct Muxer {
        raw: NonNull<ndk_sys::AMediaMuxer>,
        started: bool,
        /// What came out before both formats were known.
        held: Vec<Packet>,
    }

    impl Muxer {
        fn write(&self, packet: &Packet) -> Result<(), String> {
            let info = ndk_sys::AMediaCodecBufferInfo { offset: 0, size: packet.bytes.len() as i32, presentationTimeUs: packet.us, flags: packet.flags };
            // SAFETY: started, and the info covers exactly these bytes.
            status(unsafe { ndk_sys::AMediaMuxer_writeSampleData(self.raw.as_ptr(), packet.track, packet.bytes.as_ptr(), &info) }, "the video could not be written")
        }
    }

    impl Drop for Muxer {
        fn drop(&mut self) {
            // SAFETY: made by AMediaMuxer_new and not deleted before.
            unsafe { ndk_sys::AMediaMuxer_delete(self.raw.as_ptr()) };
        }
    }

    fn status(status: ndk_sys::media_status_t, what: &str) -> Result<(), String> {
        if status == ndk_sys::media_status_t::AMEDIA_OK { Ok(()) } else { Err(format!("{what} ({})", status.0)) }
    }

    pub struct Phone {
        tracks: [Track; 2],
        muxer: Muxer,
        layout: Layout,
        /// The time after the last sound, for the end of its track.
        sound_us: u64,
        _file: std::fs::File,
    }

    fn encoder(mime: &str, format: &MediaFormat) -> Result<MediaCodec, String> {
        let codec = MediaCodec::from_encoder_type(mime).ok_or("this phone has no encoder for it")?;
        codec.configure(format, None, MediaCodecDirection::Encoder).map_err(|error| format!("the phone's {mime} encoder refused: {error}"))?;
        codec.start().map_err(|error| format!("the phone's {mime} encoder did not start: {error}"))?;
        Ok(codec)
    }

    impl Phone {
        /// Made and used on one thread, the video's.
        pub fn open(file: std::fs::File) -> Result<Phone, String> {
            let picture = |color: i32| {
                let mut format = MediaFormat::new();
                format.set_str("mime", "video/avc");
                for (key, value) in [
                    ("width", WIDTH as i32), ("height", HEIGHT as i32), ("color-format", color), ("bitrate", 8_000_000), ("frame-rate", 60), ("i-frame-interval", 1),
                    // BT.709, limited range, SDR: what yuv makes
                    ("color-standard", 1), ("color-range", 2), ("color-transfer", 3),
                ] {
                    format.set_i32(key, value);
                }
                encoder("video/avc", &format).map(|codec| (color, codec))
            };
            let [first, second] = Layout::FORMATS;
            let (color, codec) = picture(first).or_else(|error| {
                log::warn!("video: {error}, trying another picture format");
                picture(second)
            })?;
            let input = codec.input_format();
            log::info!("video: picture format asked for {color}, encoder takes {input:?}");
            let layout = Layout::new(color, input.i32("color-format"), input.i32("stride"), input.i32("slice-height"))?;
            let mut format = MediaFormat::new();
            format.set_str("mime", "audio/mp4a-latm");
            for (key, value) in [("sample-rate", RATE as i32), ("channel-count", 2), ("bitrate", 192_000), ("aac-profile", 2)] {
                format.set_i32(key, value);
            }
            let sound = encoder("audio/mp4a-latm", &format)?;
            // SAFETY: the file is open and stays open as long as the muxer.
            let raw = unsafe { ndk_sys::AMediaMuxer_new(file.as_raw_fd(), ndk_sys::OutputFormat::AMEDIAMUXER_OUTPUT_FORMAT_MPEG_4) };
            let muxer = Muxer { raw: NonNull::new(raw).ok_or("the phone could not make an MP4 file")?, started: false, held: Vec::new() };
            let tracks = [codec, sound].map(|codec| Track { codec, index: None, ended: false });
            Ok(Phone { tracks, muxer, layout, sound_us: 0, _file: file })
        }

        /// Writes what an encoder has ready, waiting this long for it.
        fn drain(&mut self, which: usize, wait: Duration) -> Result<(), String> {
            while !self.tracks[which].ended {
                let track = &mut self.tracks[which];
                match track.codec.dequeue_output_buffer(wait).map_err(|error| format!("the phone's encoder failed: {error}"))? {
                    DequeuedOutputBufferInfoResult::TryAgainLater => return Ok(()),
                    DequeuedOutputBufferInfoResult::OutputBuffersChanged => {}
                    DequeuedOutputBufferInfoResult::OutputFormatChanged => {
                        if track.index.is_some() {
                            return Err("the phone's encoder changed its format halfway".into());
                        }
                        // SAFETY: the muxer copies the format.
                        let index = unsafe { ndk_sys::AMediaMuxer_addTrack(self.muxer.raw.as_ptr(), track.codec.output_format().as_ptr()) };
                        track.index = Some(usize::try_from(index).map_err(|_| format!("the phone could not put this into an MP4 file ({index})"))?);
                        if self.tracks.iter().all(|track| track.index.is_some()) {
                            // SAFETY: both tracks are added.
                            status(unsafe { ndk_sys::AMediaMuxer_start(self.muxer.raw.as_ptr()) }, "the MP4 file could not be started")?;
                            self.muxer.started = true;
                            for mut packet in std::mem::take(&mut self.muxer.held) {
                                packet.track = self.tracks[packet.track].index.unwrap_or_default();
                                self.muxer.write(&packet)?;
                            }
                        }
                    }
                    DequeuedOutputBufferInfoResult::Buffer(buffer) => {
                        let info = *buffer.info();
                        // the format holds the encoder's setup already
                        if info.size() > 0 && info.flags() & CODEC_CONFIG == 0 {
                            let (offset, size) = (info.offset() as usize, info.size() as usize);
                            let bytes = buffer.buffer().get(offset..offset + size).ok_or("the phone's encoder gave a broken packet")?.to_vec();
                            let packet = Packet { track: which, bytes, us: info.presentation_time_us(), flags: info.flags() };
                            match track.index.filter(|_| self.muxer.started) {
                                Some(index) => self.muxer.write(&Packet { track: index, ..packet })?,
                                None => self.muxer.held.push(packet),
                            }
                        }
                        track.ended = info.flags() & END_OF_STREAM != 0;
                        track.codec.release_output_buffer(buffer, false).map_err(|error| format!("the phone's encoder failed: {error}"))?;
                    }
                }
            }
            Ok(())
        }

        /// Fills an encoder's next free buffer, `fill` says how many bytes it put there. Both encoders are emptied while
        /// it waits, as a full output stops the input.
        fn give(&mut self, which: usize, us: u64, flags: u32, fill: impl FnOnce(&Layout, &mut [u8]) -> Result<usize, String>) -> Result<(), String> {
            let since = Instant::now();
            loop {
                self.drain(0, Duration::ZERO)?;
                self.drain(1, Duration::ZERO)?;
                let codec = &self.tracks[which].codec;
                if let DequeuedInputBufferResult::Buffer(mut buffer) = codec.dequeue_input_buffer(Duration::from_millis(5)).map_err(|error| format!("the phone's encoder failed: {error}"))? {
                    let room = buffer.buffer_mut();
                    // SAFETY: the codec's memory is there and any bytes are bytes.
                    let room = unsafe { std::slice::from_raw_parts_mut(room.as_mut_ptr().cast::<u8>(), room.len()) };
                    let size = fill(&self.layout, room)?;
                    return codec.queue_input_buffer(buffer, 0, size, us, flags).map_err(|error| format!("the phone's encoder failed: {error}"));
                }
                if since.elapsed() > STUCK {
                    return Err("the phone's encoder stopped answering".into());
                }
            }
        }
    }

    impl Encoder for Phone {
        fn picture(&mut self, picture: &Canvas, us: u64) -> Result<(), String> {
            self.give(0, us, 0, |layout, room| picture.yuv(layout, room))
        }

        fn sound(&mut self, mut sound: &[[i16; 2]], mut us: u64) -> Result<(), String> {
            while !sound.is_empty() {
                let mut taken = 0;
                self.give(1, us, 0, |_, room| {
                    taken = sound.len().min(room.len() / 4);
                    for (out, sample) in room.chunks_exact_mut(4).zip(sound) {
                        out[..2].copy_from_slice(&sample[0].to_ne_bytes());
                        out[2..].copy_from_slice(&sample[1].to_ne_bytes());
                    }
                    if taken == 0 { Err("the phone's sound encoder gave no room".into()) } else { Ok(taken * 4) }
                })?;
                us += taken as u64 * 1_000_000 / u64::from(RATE);
                sound = &sound[taken..];
            }
            self.sound_us = us;
            Ok(())
        }

        fn finish(&mut self) -> Result<(), String> {
            // the picture's own time does not matter, an end holds no picture
            self.give(0, self.sound_us, END_OF_STREAM, |_, _| Ok(0))?;
            self.give(1, self.sound_us, END_OF_STREAM, |_, _| Ok(0))?;
            let since = Instant::now();
            while !self.tracks.iter().all(|track| track.ended) {
                self.drain(0, Duration::from_millis(5))?;
                self.drain(1, Duration::from_millis(5))?;
                if since.elapsed() > STUCK {
                    return Err("the phone's encoder did not finish".into());
                }
            }
            if !self.muxer.started {
                return Err("the phone's encoder gave nothing".into());
            }
            // SAFETY: started, and nothing is written after it.
            status(unsafe { ndk_sys::AMediaMuxer_stop(self.muxer.raw.as_ptr()) }, "the video could not be finished")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn picture(wide: u32, high: u32, color: impl Fn(u32, u32) -> [u8; 3]) -> Picture {
        let pixels = (0..high).flat_map(|y| (0..wide).map(move |x| (x, y))).flat_map(|(x, y)| {
            let [r, g, b] = color(x, y);
            [r, g, b, 255]
        });
        (Arc::new(pixels.collect()), wide, high)
    }

    fn drawn(top: Picture, bottom: Picture) -> Canvas {
        let mut canvas = Canvas::new();
        canvas.draw(&[top, bottom]);
        canvas
    }

    impl Canvas {
        fn at(&self, x: usize, y: usize) -> [u8; 3] {
            self.0[(y * WIDTH + x) * 4..][..3].try_into().unwrap()
        }
    }

    #[test]
    fn known_colours_come_out_as_bt709_in_every_layout() {
        // the standard's values, limited range
        let colors = [
            ([255, 255, 255], [235, 128, 128]), ([0, 0, 0], [16, 128, 128]), ([128, 128, 128], [126, 128, 128]),
            ([255, 0, 0], [63, 102, 240]), ([0, 255, 0], [173, 42, 26]), ([0, 0, 255], [32, 240, 118]),
        ];
        for (rgb, expected) in colors {
            let canvas = drawn(picture(400, 240, |_, _| rgb), picture(320, 240, |_, _| rgb));
            for (color, stride, slice) in [(21, 0, 0), (21, 896, 976), (19, 832, 960), (19, 0, 0)] {
                let layout = Layout::new(color, Some(color), Some(stride), Some(slice)).unwrap();
                let mut out = vec![0xAA; layout.least()];
                canvas.yuv(&layout, &mut out).unwrap();
                let chroma = layout.stride * layout.slice;
                let (u, v) = |x: usize, y: usize| -> (usize, usize) {
                    if layout.planar {
                        let at = chroma + y / 2 * (layout.stride / 2) + x / 2;
                        (at, at + layout.stride / 2 * (layout.slice / 2))
                    } else {
                        let at = chroma + y / 2 * layout.stride + x / 2 * 2;
                        (at, at + 1)
                    }
                }(718, 958);
                for (got, wanted) in [out[958 * layout.stride + 718], out[u], out[v]].into_iter().zip(expected) {
                    assert!(got.abs_diff(wanted) <= 1, "{rgb:?} in {layout:?}: {got}, not {wanted}");
                }
                // black beside the bottom screen, and nothing written between the rows
                assert_eq!(out[958 * layout.stride], 16);
                assert!(layout.stride == WIDTH || out[958 * layout.stride + WIDTH] == 0xAA);
            }
        }
    }

    #[test]
    fn a_layout_the_app_does_not_have_is_refused() {
        assert_eq!(Layout::new(21, Some(Layout::FLEXIBLE), None, None), Ok(Layout { stride: 800, slice: 960, planar: false }));
        assert!(Layout::new(21, Some(0x7FA3_0C04), None, None).is_err());
        assert!(Layout::new(21, None, Some(640), None).is_err());
        assert!(Layout::new(21, None, Some(-1), None).is_err());
        let canvas = Canvas::new();
        assert!(canvas.yuv(&Layout::new(21, None, None, None).unwrap(), &mut [0; 1000]).is_err());
    }

    #[test]
    fn small_pictures_stay_sharp_and_large_ones_are_averaged() {
        let checks = |x: u32, y: u32| if (x + y) % 2 == 0 { [255; 3] } else { [0; 3] };
        // 1x: every pixel a square of two
        let canvas = drawn(picture(400, 240, checks), picture(320, 240, checks));
        assert_eq!([0, 1, 2, 3].map(|x| canvas.at(x, 1)[0]), [255, 255, 0, 0]);
        assert_eq!([79, 80, 81, 82, 719, 720].map(|x| canvas.at(x, 480)[0]), [0, 255, 255, 0, 0, 0]);
        // 2x as it is
        let canvas = drawn(picture(800, 480, checks), picture(640, 480, checks));
        assert_eq!([0, 1, 2].map(|x| canvas.at(x, 0)[0]), [255, 0, 255]);
        // 4x halved: a fine pattern is grey, a flat colour stays
        let canvas = drawn(picture(1600, 960, checks), picture(1280, 960, |_, _| [10, 200, 77]));
        assert_eq!((canvas.at(400, 200), canvas.at(400, 700)), ([128; 3], [10, 200, 77]));
        // 5x and 3x keep a picture's brightness and its ends
        for (wide, high) in [(2000, 1200), (1200, 720), (1000, 600)] {
            let canvas = drawn(picture(wide, high, |x, _| [(x * 255 / (wide - 1)) as u8; 3]), picture(320, 240, |_, _| [0; 3]));
            for x in [0, 200, 400, 799] {
                assert!(canvas.at(x, 300)[0].abs_diff((x * 255 / 799) as u8) <= 1, "{wide} at {x}");
            }
        }
        // a screen that is not there leaves what was
        drawn((Arc::new(Vec::new()), 0, 0), picture(320, 240, checks));
    }

    #[test]
    fn sound_keeps_its_length_and_pitch() {
        let rate = CPU_HZ as f64 / CYCLES_PER_SAMPLE as f64;
        let (mut sound, mut out, mut at) = (Sound::default(), Vec::new(), 0u64);
        for frame in 1..=600u64 {
            let end = frame * 4_481_136;
            let samples: Vec<_> = (at..end / CYCLES_PER_SAMPLE).map(|n| [((n as f64 / rate * 440.0 * std::f64::consts::TAU).sin() * 20000.0) as i16, 0]).collect();
            at = end / CYCLES_PER_SAMPLE;
            let (part, start) = sound.feed(&samples, end);
            assert_eq!(start, out.len() as u64 * 1_000_000 / 48_000);
            out.extend(part);
        }
        let seconds = 600.0 * 4_481_136.0 / CPU_HZ as f64;
        assert!((out.len() as f64 - seconds * 48_000.0).abs() < 4.0);
        let rises = out.windows(2).filter(|pair| pair[0][0] < 0 && pair[1][0] >= 0).count();
        assert!((rises as f64 - seconds * 440.0).abs() <= 1.0, "{rises}");
        assert!(out.iter().map(|s| s[0]).max().unwrap() > 19500 && out.iter().all(|s| s[1] == 0));
    }

    #[test]
    fn missing_sound_is_silence_and_too_much_goes() {
        let second = CPU_HZ;
        let mut sound = Sound::default();
        // nothing for a second, then as it should be, then far too much
        assert!(sound.feed(&[], second).0.len().abs_diff(48_000) < 4);
        assert!(sound.feed(&vec![[1; 2]; 32728], 2 * second).0.len().abs_diff(48_000) < 4);
        assert!(sound.feed(&vec![[1; 2]; 90_000], 3 * second).0.len().abs_diff(48_000) < 4);
        // a little off is left alone
        assert_eq!(sound.feed(&[], 3 * second + 1000 * CYCLES_PER_SAMPLE).0.len(), 0);
    }

    /// Notes what it is given, and fails where a test says so.
    #[derive(Default)]
    struct Log {
        pictures: Vec<u64>,
        sound: usize,
        finished: bool,
        /// The first picture waits here until the sender is gone.
        gate: Option<std::sync::mpsc::Receiver<()>>,
    }
    struct Fake {
        log: Arc<Mutex<Log>>,
        file: std::fs::File,
        fails_at: usize,
    }
    impl Encoder for Fake {
        fn picture(&mut self, _: &Canvas, us: u64) -> Result<(), String> {
            use std::io::Write;
            let gate = self.log.lock().unwrap().gate.take();
            if let Some(gate) = gate {
                let _ = gate.recv_timeout(std::time::Duration::from_secs(10));
            }
            let mut log = self.log.lock().unwrap();
            log.pictures.push(us);
            if log.pictures.len() == self.fails_at {
                return Err("No space left on device".into());
            }
            self.file.write_all(&[7; 100]).map_err(|error| error.to_string())
        }
        fn sound(&mut self, sound: &[[i16; 2]], _: u64) -> Result<(), String> {
            self.log.lock().unwrap().sound += sound.len();
            Ok(())
        }
        fn finish(&mut self) -> Result<(), String> {
            self.log.lock().unwrap().finished = true;
            Ok(())
        }
    }

    struct Scene {
        files: PathBuf,
        path: PathBuf,
        log: Arc<Mutex<Log>>,
        recorder: Option<Recorder>,
    }
    impl Scene {
        fn new(name: &str, waits: bool, fails_at: usize, free: impl Fn() -> u64 + Send + 'static) -> Scene {
            let files = std::env::temp_dir().join(format!("zakuro-video-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&files);
            let (path, log) = (free_name(&files, "A game: 2"), Arc::new(Mutex::new(Log::default())));
            let given = log.clone();
            let open = move |file| Ok(Fake { log: given, file, fails_at });
            let recorder = Recorder::start(path.clone(), waits, free, open).ok();
            Scene { files, path, log, recorder }
        }
        fn add(&mut self, frames: usize, rate: u32) {
            for _ in 0..frames {
                let cycles = 4_481_136 * 60 / u64::from(rate);
                let small = || [picture(4, 4, |_, _| [9; 3]), picture(4, 4, |_, _| [9; 3])];
                self.recorder.as_mut().unwrap().add(cycles, rate, &vec![[5; 2]; (cycles / CYCLES_PER_SAMPLE) as usize], |at| Some((at, small())));
            }
        }
        fn done(&mut self) -> Result<Option<Video>, String> {
            loop {
                if let Some(result) = self.recorder.as_mut().unwrap().done() {
                    return result;
                }
                std::thread::yield_now();
            }
        }
        /// The files left, by name.
        fn left(&self) -> Vec<String> {
            std::fs::read_dir(self.files.join("videos")).into_iter().flatten().flatten().map(|entry| entry.file_name().into_string().unwrap()).collect()
        }
    }
    impl Drop for Scene {
        fn drop(&mut self) {
            self.recorder = None;
            let _ = std::fs::remove_dir_all(&self.files);
        }
    }

    #[test]
    fn a_finished_video_has_every_picture_at_its_time() {
        let mut scene = Scene::new("whole", true, 0, || u64::MAX / 2);
        scene.add(120, 60);
        assert!((scene.recorder.as_ref().unwrap().seconds() - 2.0057).abs() < 0.001);
        scene.recorder.as_mut().unwrap().end(true);
        assert_eq!(scene.done(), Ok(Some(Video { path: scene.path.clone(), why: None })));
        assert_eq!(scene.left(), ["A game  2.mp4"]);
        assert_eq!(free_name(&scene.files, "A game: 2").file_name().unwrap(), "A game  2 2.mp4");
        let log = scene.log.lock().unwrap();
        assert!(log.finished);
        assert_eq!((log.pictures.len(), log.pictures[0], log.pictures[1], log.pictures[119]), (120, 0, 16_713, 1_988_928));
        assert!(log.sound.abs_diff(96_270) < 300, "{}", log.sound);
    }

    #[test]
    fn a_120_fps_game_gives_every_second_picture_and_all_sound() {
        let mut scene = Scene::new("fast", true, 0, || u64::MAX / 2);
        scene.add(240, 120);
        scene.recorder.as_mut().unwrap().end(true);
        scene.done().unwrap();
        let log = scene.log.lock().unwrap();
        assert_eq!((log.pictures.len(), log.pictures[1]), (120, 16_713));
        assert!(log.sound.abs_diff(96_270) < 300, "{}", log.sound);
    }

    #[test]
    fn cancelled_failed_or_empty_leaves_no_file() {
        let mut scene = Scene::new("cancel", true, 0, || u64::MAX / 2);
        scene.add(10, 60);
        scene.recorder.as_mut().unwrap().end(false);
        assert_eq!((scene.done(), scene.left().len()), (Ok(None), 0));

        let mut scene = Scene::new("fail", true, 5, || u64::MAX / 2);
        // the game goes on past the failure
        scene.add(30, 60);
        assert_eq!((scene.done(), scene.left().len()), (Err("No space left on device".into()), 0));

        let mut scene = Scene::new("empty", true, 0, || u64::MAX / 2);
        scene.recorder.as_mut().unwrap().end(true);
        assert_eq!((scene.done(), scene.left().len()), (Err("nothing was recorded".into()), 0));

        let mut scene = Scene::new("full", true, 0, || LEAVE_FREE - 1);
        assert_eq!((scene.done(), scene.left().len()), (Err("the storage is nearly full".into()), 0));
    }

    #[test]
    fn a_storage_filling_up_ends_the_video_with_what_it_has() {
        let asked = std::sync::atomic::AtomicU64::new(0);
        let mut scene = Scene::new("filling", true, 0, move || if asked.fetch_add(1, Ordering::Relaxed) < 2 { u64::MAX / 2 } else { LEAVE_FREE });
        scene.add(300, 60);
        assert_eq!(scene.done(), Ok(Some(Video { path: scene.path.clone(), why: Some("the storage is nearly full") })));
        assert_eq!(scene.log.lock().unwrap().pictures.len(), 120);
        assert_eq!(enough(LONGEST + 1, u64::MAX), Some("it is as long as a video can be"));
        // the file has to fit once more
        assert!(enough(LEAVE_FREE, LEAVE_FREE * 2 - 1).is_some() && enough(LEAVE_FREE, LEAVE_FREE * 2).is_none());
    }

    #[test]
    fn a_recording_never_waits_and_keeps_all_sound() {
        let mut scene = Scene::new("live", false, 0, || u64::MAX / 2);
        // the encoder sits on the first picture until go is dropped
        let (go, gate) = std::sync::mpsc::channel();
        scene.log.lock().unwrap().gate = Some(gate);
        let since = std::time::Instant::now();
        scene.add(50, 60);
        assert!(since.elapsed() < std::time::Duration::from_secs(5), "it waited for the encoder");
        drop(go);
        // one more that waits for room, so that the last one is sure to get in
        scene.recorder.as_mut().unwrap().waits = true;
        scene.add(1, 60);
        scene.recorder.as_mut().unwrap().waits = false;
        // leaving the game finishes it
        scene.recorder = None;
        assert_eq!(scene.left(), ["A game  2.mp4"]);
        let log = scene.log.lock().unwrap();
        assert!(log.finished && log.pictures.len() <= 4);
        assert_eq!(*log.pictures.last().unwrap(), 50 * 4_481_136 * 1_000_000 / CPU_HZ);
        assert!(log.sound.abs_diff(51 * 802) < 300, "{}", log.sound);
    }

    #[test]
    fn a_picture_that_comes_late_keeps_its_time() {
        let mut scene = Scene::new("late", true, 0, || u64::MAX / 2);
        let mut ready = std::collections::VecDeque::new();
        for _ in 0..30 {
            let late = |at| {
                ready.push_back((at, [picture(4, 4, |_, _| [9; 3]), picture(4, 4, |_, _| [9; 3])]));
                if ready.len() > 2 { ready.pop_front() } else { None }
            };
            scene.recorder.as_mut().unwrap().add(4_481_136, 60, &[[5; 2]; 547], late);
        }
        scene.recorder.as_mut().unwrap().end(true);
        scene.done().unwrap();
        let log = scene.log.lock().unwrap();
        assert_eq!((log.pictures.len(), log.pictures[0], log.pictures[1]), (28, 0, 16_713));
        assert!(log.sound.abs_diff(30 * 802) < 100, "{}", log.sound);
    }

    #[test]
    fn leaving_the_game_drops_half_a_clip_but_not_a_whole_one() {
        let mut scene = Scene::new("left", true, 0, || u64::MAX / 2);
        scene.add(10, 60);
        scene.recorder = None;
        assert_eq!(scene.left().len(), 0);
        let mut scene = Scene::new("ended", true, 0, || u64::MAX / 2);
        scene.add(10, 60);
        scene.recorder.as_mut().unwrap().end(true);
        scene.recorder = None;
        assert_eq!(scene.left().len(), 1);
    }

    #[test]
    fn a_name_is_one_a_file_can_have() {
        let files = Path::new("nowhere");
        for (name, file) in [("../..", "Zakuroishi.mp4"), ("a/b\\c\n", "a b c.mp4"), ("", "Zakuroishi.mp4"), ("ポケモン", "ポケモン.mp4")] {
            assert_eq!(free_name(files, name), files.join("videos").join(file), "{name:?}");
        }
        assert!(free_name(files, &"ポ".repeat(200)).file_name().unwrap().len() < 200);
        assert_eq!(part(&free_name(files, "St. A")), files.join("videos").join("St. A.mp4.part"));
    }
}
