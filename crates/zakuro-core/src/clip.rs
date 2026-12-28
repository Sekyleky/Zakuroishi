use std::fs::File;
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};

use zakuro_gpu::raster::View;

use crate::camera::Camera;
use crate::cheats::Cheat;
use crate::memory::Permission;
use crate::microphone::{Microphone, Noise};
use crate::services::hid::{InputState, MotionSample};
use crate::services::{self, nfc::NfcState};
use crate::{FrameOutcome, System};

const START: &str = "ZKCLIP 1 ";
const LINE: usize = START.len() + 11;
const CHECK_EVERY: u32 = 300;
const MOST_FRAMES: u32 = 120 * 60 * 60;
const MOST_FILE: u64 = 512 << 20;
pub(crate) const OWN_VIEW: View = (1.0, 1.0);
const MOST_HEAD: usize = 4 << 20;
const MOST_SAVES: usize = 64 << 20;
const MOST_HASHED: u32 = 4 << 20;
pub const BREATH: f32 = 0.8;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Settings {
    region: u8,
    language: u8,
    username: String,
    console_id: u64,
    skip_idle_loops: bool,
    request_wait_idle: bool,
}

impl Settings {
    fn of(system: &System) -> Settings {
        let config = &system.config;
        Settings {
            region: config.region,
            language: config.language,
            username: config.username.clone(),
            console_id: config.console_id,
            skip_idle_loops: config.skip_idle_loops,
            request_wait_idle: config.request_wait_idle,
        }
    }

    fn put(self, system: &mut System) {
        let config = &mut system.config;
        config.region = self.region;
        config.language = self.language;
        config.username = self.username;
        config.console_id = self.console_id;
        config.skip_idle_loops = self.skip_idle_loops;
        config.request_wait_idle = self.request_wait_idle;
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Head {
    version: String,
    program_id: u64,
    build: Vec<u64>,
    mods: String,
    new3ds: bool,
    native: bool,
    refresh_rate: u32,
    settings: Settings,
    cheats: Vec<(String, Vec<String>, bool)>,
    user_dir: String,
    noise: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) enum Record {
    Input(InputState, Option<MotionSample>),
    Blow(bool),
    Keyboard(String, u32),
    Check(u64),
    Point(u64),
    End,
    View(f32, f32),
}

pub(crate) type Saves = Vec<(String, Option<Vec<u8>>)>;

pub struct Clip {
    head: Head,
    saves: Saves,
    state: Vec<u8>,
    records: Vec<(u32, Record)>,
    frames: u32,
    pub complete: bool,
}

fn hash(bytes: &[u8], seed: u64) -> u64 {
    const K: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut hash = seed ^ (bytes.len() as u64).wrapping_mul(K);
    let mut words = bytes.chunks_exact(8);
    for word in &mut words {
        hash = (hash ^ u64::from_le_bytes(word.try_into().unwrap())).wrapping_mul(K).rotate_left(29);
    }
    for &byte in words.remainder() {
        hash = (hash ^ byte as u64).wrapping_mul(K).rotate_left(29);
    }
    hash ^ hash >> 32
}

fn console_hash(system: &System) -> u64 {
    let mut sum = 0;
    hashed(system, |part| sum = hash(part, sum));
    sum
}

fn hashed(system: &System, mut part: impl FnMut(&[u8])) {
    part(&postcard::to_allocvec(&(&system.cpu, &system.kernel.threads)).unwrap_or_default());
    let mut page = |addr: u32| {
        if let Some(bytes) = system.memory.page_read(addr) {
            part(bytes);
        }
    };
    for thread in &system.kernel.threads {
        page(thread.context.regs[13]);
    }
    let mut left = MOST_HASHED;
    for mapping in system.memory.mappings() {
        if mapping.base >= 0x0800_0000 || !mapping.permission.contains(Permission::WRITE) {
            continue;
        }
        let size = mapping.size.min(left);
        left -= size;
        (mapping.base..mapping.base + size).step_by(0x1000).for_each(&mut page);
    }
}

#[derive(Default)]
pub(crate) struct Hashed {
    bytes: Vec<u8>,
    registers: usize,
}

impl Hashed {
    pub(crate) fn hash(&self) -> u64 {
        let (registers, pages) = self.bytes.split_at(self.registers);
        pages.chunks(0x1000).fold(hash(registers, 0), |sum, page| hash(page, sum))
    }
}

pub(crate) fn read_saves(folder: &Path) -> Result<Saves, String> {
    let mut saves = Saves::new();
    let mut size = 0;
    let mut folders = vec![String::new()];
    while let Some(inside) = folders.pop() {
        let Ok(entries) = std::fs::read_dir(folder.join(&inside)) else {
            if inside.is_empty() {
                break;
            }
            return Err("the save data could not be read".into());
        };
        for entry in entries {
            let failed = |error: std::io::Error| format!("the save data could not be read, {error}");
            let entry = entry.map_err(failed)?;
            let name = entry.file_name().into_string().map_err(|_| "the save data has a file with an odd name")?;
            let name = if inside.is_empty() { name } else { format!("{inside}/{name}") };
            let about = std::fs::metadata(entry.path()).map_err(failed)?;
            size += about.len() + 256;
            if size > MOST_SAVES as u64 {
                return Err(format!("the game's save data is over {} MB", MOST_SAVES >> 20));
            }
            if about.is_dir() {
                saves.push((name.clone(), None));
                folders.push(name);
            } else {
                saves.push((name, Some(std::fs::read(entry.path()).map_err(failed)?)));
            }
        }
    }
    Ok(saves)
}

const MOST_KEPT_SAVES: u64 = 512 << 20;

fn hash_saves(folder: &Path, most: u64) -> Result<String, String> {
    let failed = |error: std::io::Error| format!("the save data could not be read, {error}");
    let mut entries = Vec::new();
    let mut size = 0;
    let mut folders = vec![String::new()];
    while let Some(inside) = folders.pop() {
        let listed = match std::fs::read_dir(folder.join(&inside)) {
            Err(error) if inside.is_empty() && error.kind() == std::io::ErrorKind::NotFound => break,
            listed => listed.map_err(failed)?,
        };
        for entry in listed {
            let entry = entry.map_err(failed)?;
            let name = entry.file_name().into_string().map_err(|_| "the save data has a file with an odd name")?;
            let name = if inside.is_empty() { name } else { format!("{inside}/{name}") };
            let about = std::fs::metadata(entry.path()).map_err(failed)?;
            let folder = about.is_dir();
            size += if folder { 0 } else { about.len() };
            if size > most {
                log::warn!("where you left off: the save data is over {} MB, no spot is kept", most >> 20);
                return Err(format!("the game's save data is over {} MB", most >> 20));
            }
            if folder {
                folders.push(name.clone());
            }
            entries.push((name, folder));
        }
    }
    entries.sort();
    let mut sha = Sha1::new();
    let mut buffer = vec![0; 1 << 16];
    for (name, is_folder) in entries {
        sha.update(name.as_bytes());
        if is_folder {
            sha.update(b"\0d");
            continue;
        }
        let mut file = std::fs::File::open(folder.join(&name)).map_err(failed)?;
        sha.update(b"\0f");
        sha.update(file.metadata().map_err(failed)?.len().to_le_bytes());
        loop {
            let read = file.read(&mut buffer).map_err(failed)?;
            if read == 0 {
                break;
            }
            sha.update(&buffer[..read]);
        }
    }
    Ok(hex(sha))
}

fn hex(sha: Sha1) -> String {
    sha.finalize().iter().map(|byte| format!("{byte:02x}")).collect()
}

fn write_saves(folder: &Path, saves: &Saves) -> Result<(), String> {
    let failed = |error: std::io::Error| format!("its save data could not be put aside, {error}");
    match std::fs::remove_dir_all(folder) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(failed(error)),
        _ => {}
    }
    std::fs::create_dir_all(folder).map_err(failed)?;
    for (name, bytes) in saves {
        let plain = name.split('/').all(|part| !matches!(part, "" | "." | "..") && !part.contains(['\\', ':', '\0']));
        if !plain {
            return Err("it has a file outside the save data".into());
        }
        let path = folder.join(name);
        match bytes {
            Some(bytes) => std::fs::write(path, bytes),
            None => std::fs::create_dir_all(path),
        }
        .map_err(failed)?;
    }
    Ok(())
}

fn put_block(out: &mut impl Write, bytes: &[u8]) -> std::io::Result<()> {
    out.write_all(&(bytes.len() as u64).to_le_bytes())?;
    out.write_all(&hash(bytes, 0).to_le_bytes())?;
    out.write_all(bytes)
}

fn put_record(out: &mut impl Write, frame: u32, record: &Record) -> std::io::Result<()> {
    let bytes = postcard::to_allocvec(&(frame, record)).map_err(std::io::Error::other)?;
    let length = u16::try_from(bytes.len()).map_err(std::io::Error::other)?;
    out.write_all(&length.to_le_bytes())?;
    out.write_all(&bytes)?;
    out.write_all(&[hash(&bytes, 0) as u8])
}

fn take<'a>(from: &mut &'a [u8], length: usize) -> Option<&'a [u8]> {
    let (taken, rest) = from.split_at_checked(length)?;
    *from = rest;
    Some(taken)
}

fn take_block<'a>(from: &mut &'a [u8]) -> Option<&'a [u8]> {
    let length = u64::from_le_bytes(take(from, 8)?.try_into().ok()?);
    let sum = u64::from_le_bytes(take(from, 8)?.try_into().ok()?);
    let bytes = take(from, usize::try_from(length).ok()?)?;
    (hash(bytes, 0) == sum).then_some(bytes)
}

fn take_record(from: &mut &[u8]) -> Option<(u32, Record)> {
    let length = u16::from_le_bytes(take(from, 2)?.try_into().ok()?);
    let bytes = take(from, length as usize)?;
    if take(from, 1)? != [hash(bytes, 0) as u8] {
        return None;
    }
    postcard::from_bytes(bytes).ok()
}

fn unpack<T: for<'a> Deserialize<'a>>(packed: &[u8], most: usize) -> Option<T> {
    if u32::from_le_bytes(*packed.first_chunk()?) as usize > most {
        return None;
    }
    postcard::from_bytes(&lz4_flex::decompress_size_prepended(packed).ok()?).ok()
}

fn pack(value: &impl Serialize) -> Result<Vec<u8>, String> {
    let bytes = postcard::to_allocvec(value).map_err(|error| error.to_string())?;
    Ok(lz4_flex::compress_prepend_size(&bytes))
}

fn sane(input: &InputState, motion: &Option<MotionSample>) -> bool {
    let motion = motion.unwrap_or_default();
    [input.circle_x, input.circle_y, input.c_stick_x, input.c_stick_y]
        .into_iter()
        .chain(input.tilt)
        .chain(motion.acceleration)
        .chain(motion.angular_velocity)
        .all(f32::is_finite)
        && input.touch.is_none_or(|(x, y)| x < 320 && y < 240)
}

impl Clip {
    #[cfg(test)]
    pub(crate) fn forget_views(&mut self) {
        self.records.retain(|(_, record)| !matches!(record, Record::View(..)));
    }

    pub fn open(path: &Path) -> Result<Clip, String> {
        let failed = |error: std::io::Error| format!("the clip could not be read, {error}");
        if std::fs::metadata(path).map_err(failed)?.len() > MOST_FILE {
            return Err("the clip is too big".into());
        }
        Clip::parse(&std::fs::read(path).map_err(failed)?)
    }

    fn parse(bytes: &[u8]) -> Result<Clip, String> {
        let damaged = || "the clip is damaged".to_owned();
        let mut from = bytes;
        let line = take(&mut from, LINE).ok_or("it is not a clip")?;
        let digits = line.strip_prefix(START.as_bytes()).and_then(|rest| rest.strip_suffix(b"\n"));
        if !digits.is_some_and(|digits| digits.iter().all(u8::is_ascii_digit)) {
            return Err(if line.starts_with(b"ZKCLIP ") { "the clip is from another version of Zakuroishi" } else { "it is not a clip" }.into());
        }
        let head: Head = take_block(&mut from).and_then(|block| unpack(block, MOST_HEAD)).ok_or_else(damaged)?;
        let saves = take_block(&mut from).and_then(|block| unpack(block, MOST_SAVES)).ok_or_else(damaged)?;
        let state = take_block(&mut from).ok_or_else(damaged)?.to_vec();
        if !matches!(head.refresh_rate, 60 | 120) {
            return Err(damaged());
        }
        let (mut records, mut frames, mut complete) = (Vec::new(), 0, false);
        while let Some((frame, record)) = take_record(&mut from) {
            if frame < records.last().map_or(0, |&(last, _)| last) || frame > MOST_FRAMES {
                break;
            }
            match &record {
                Record::End => {
                    (frames, complete) = (frame, true);
                    break;
                }
                Record::Check(_) | Record::Point(_) => frames = frames.max(frame),
                Record::Input(input, motion) if !sane(input, motion) => break,
                _ => frames = frame + 1,
            }
            records.push((frame, record));
        }
        if frames == 0 {
            return Err("the clip has nothing in it".into());
        }
        Ok(Clip { head, saves, state, records, frames, complete })
    }

    pub fn length(&self) -> u32 {
        sixtieths(self.frames, self.head.refresh_rate)
    }
}

pub(crate) struct Moment {
    pub head: Head,
    pub saves: Saves,
    pub console: Vec<u8>,
    pub records: Vec<(u32, Record)>,
    pub frames: u32,
}

impl Moment {
    pub fn write(self, path: &Path, memories: [Vec<u8>; 4]) -> Result<(), String> {
        let state = crate::state::state_file(self.head.program_id, &self.console, [&memories[0], &memories[1], &memories[2], &memories[3]]);
        drop(memories);
        let part = path.with_extension("part");
        let written = Writer::create(&part, &self.head, &self.saves, &state).and_then(|mut writer| {
            let records = self.records.iter().try_for_each(|(frame, record)| put_record(&mut writer.out, *frame, record));
            records.map_err(|error| error.to_string())?;
            writer.finish(self.frames)
        });
        let written = written.and_then(|()| std::fs::rename(&part, path).map_err(|error| error.to_string()));
        if written.is_err() {
            let _ = std::fs::remove_file(&part);
        }
        written
    }
}

fn sixtieths(frames: u32, refresh_rate: u32) -> u32 {
    (frames as u64 * 60 / refresh_rate as u64) as u32
}

struct Writer {
    out: BufWriter<File>,
    path: PathBuf,
    refresh_rate: u32,
    done: bool,
}

impl Writer {
    fn create(path: &Path, head: &Head, saves: &Saves, state: &[u8]) -> Result<Writer, String> {
        let (packed_head, packed_saves) = (pack(head)?, pack(saves)?);
        let failed = |error: std::io::Error| {
            let _ = std::fs::remove_file(path);
            format!("the clip could not be written, {error}")
        };
        if let Some(folder) = path.parent() {
            std::fs::create_dir_all(folder).map_err(failed)?;
        }
        let mut out = BufWriter::new(File::create(path).map_err(failed)?);
        writeln!(out, "{START}{:010}", 0)
            .and_then(|()| put_block(&mut out, &packed_head))
            .and_then(|()| put_block(&mut out, &packed_saves))
            .and_then(|()| put_block(&mut out, state))
            .and_then(|()| out.flush())
            .map_err(failed)?;
        Ok(Writer { out, path: path.to_owned(), refresh_rate: head.refresh_rate, done: false })
    }

    fn record(&mut self, frame: u32, record: &Record) -> std::io::Result<()> {
        put_record(&mut self.out, frame, record)?;
        self.out.flush()
    }

    fn finish(&mut self, frame: u32) -> Result<(), String> {
        if std::mem::replace(&mut self.done, true) {
            return Ok(());
        }
        if frame == 0 {
            let _ = std::fs::remove_file(&self.path);
            return Err("there was nothing to record".into());
        }
        let length = sixtieths(frame, self.refresh_rate);
        self.record(frame, &Record::End)
            .and_then(|()| self.out.seek(SeekFrom::Start(START.len() as u64)))
            .and_then(|_| write!(self.out, "{length:010}"))
            .and_then(|()| self.out.flush())
            .and_then(|()| self.out.get_ref().sync_all())
            .map_err(|error| format!("the clip could not be written to the end, {error}"))
    }
}

struct Breath {
    noise: Noise,
    blowing: Arc<AtomicBool>,
}

impl Microphone for Breath {
    fn sampling(&mut self, _on: bool) {}

    fn read(&mut self, rate: f64, out: &mut [f32]) {
        out.fill(0.0);
        if self.blowing.load(Ordering::Relaxed) {
            self.noise.read(rate, out);
        }
    }
}

#[derive(Default)]
struct Host {
    camera: Option<Box<dyn Camera>>,
    microphone: Option<Box<dyn Microphone>>,
}

pub(crate) enum Session {
    Recording(Recorder),
    Playing(Box<Player>),
}

pub(crate) struct Recorder {
    writer: Writer,
    frame: u32,
    last: Option<InputState>,
    view: Option<View>,
    blowing: Arc<AtomicBool>,
    host: Host,
    ended: Option<String>,
}

impl Drop for Recorder {
    fn drop(&mut self) {
        if let Err(error) = self.writer.finish(self.frame) {
            log::warn!("clip: {error}");
        }
    }
}

pub(crate) struct Player {
    records: std::iter::Peekable<std::vec::IntoIter<(u32, Record)>>,
    frame: u32,
    frames: u32,
    input: InputState,
    blowing: Arc<AtomicBool>,
    ended: Option<String>,
    before: Vec<u8>,
    saving: bool,
    host: Host,
    nfc: NfcState,
    aac: services::dsp_aac::Aac,
    settings: Settings,
    cheats: Vec<Cheat>,
    refresh_rate: u32,
    user_dir: PathBuf,
    folder: PathBuf,
}

impl Drop for Player {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

impl System {
    pub fn records_clip(&self) -> bool {
        matches!(self.clip.as_deref(), Some(Session::Recording(_)))
    }

    pub fn plays_clip(&self) -> bool {
        matches!(self.clip.as_deref(), Some(Session::Playing(_)))
    }

    pub fn resume_state(&mut self) -> Result<Vec<u8>, String> {
        match self.clip.as_deref() {
            Some(Session::Playing(player)) => Ok(player.before.clone()),
            _ => self.save_state(),
        }
    }

    pub fn resume_identity(&self, mods: &str) -> String {
        let is = (crate::state::VERSION, self.kernel.program_id, self.clip_build(), mods, self.config.new3ds, self.recompiled.is_some(), self.guest_refresh_rate);
        let mut sha = Sha1::new();
        sha.update(format!("{is:?}"));
        hex(sha)
    }

    pub fn save_hash(&self) -> Result<String, String> {
        let folder = match self.clip.as_deref() {
            Some(Session::Playing(player)) => &player.user_dir,
            _ => &self.services.fs.user_dir,
        };
        hash_saves(folder, MOST_KEPT_SAVES)
    }

    pub fn resume_saving(&mut self) -> bool {
        match self.clip.as_deref() {
            Some(Session::Playing(player)) => player.saving,
            _ => self.saving(),
        }
    }

    pub fn clip_ended(&self) -> Option<&str> {
        match self.clip.as_deref()? {
            Session::Recording(recorder) => recorder.ended.as_deref(),
            Session::Playing(player) => player.ended.as_deref(),
        }
    }

    fn clip_build(&self) -> Vec<u64> {
        let (images, layers) = crate::state::images(self);
        let product = services::fs::product_info(self).unwrap_or_default();
        product.into_iter().map(u64::from).chain(images.iter().map(|image| image.len() as u64)).chain(layers.iter().map(|layer| layer.len())).collect()
    }

    pub(crate) fn clip_head(&self, mods: &str, noise: u32) -> Head {
        Head {
            version: crate::state::VERSION.into(),
            program_id: self.kernel.program_id,
            build: self.clip_build(),
            mods: mods.into(),
            new3ds: self.config.new3ds,
            native: self.recompiled.is_some(),
            refresh_rate: self.guest_refresh_rate,
            settings: Settings::of(self),
            cheats: self.cheats.iter().filter(|cheat| cheat.enabled).map(|cheat| (cheat.name.clone(), cheat.lines().to_vec(), cheat.builtin)).collect(),
            user_dir: self.services.fs.user_dir.to_string_lossy().into_owned(),
            noise,
        }
    }

    fn clip_saves(&self) -> PathBuf {
        self.services.fs.user_dir.with_file_name("clip-saves")
    }

    pub fn forget_clip_saves(&self) {
        if !self.plays_clip() {
            let _ = std::fs::remove_dir_all(self.clip_saves());
        }
    }

    fn not_repeatable(&self, host: &Host) -> Option<&'static str> {
        if self.room.is_some() {
            Some("local wireless with a room cannot be recorded")
        } else if self.services.mic.is_sampling() && host.microphone.as_ref().is_some_and(|microphone| microphone.hears_room()) {
            Some("the game listens to the microphone, which is not recorded")
        } else if host.camera.is_some() && services::cam::active(self) {
            Some("the game uses the camera, which is not recorded")
        } else if self.services.nfc.has_amiibo() {
            Some("an amiibo cannot be recorded, take it off first")
        } else {
            None
        }
    }

    pub(crate) fn moment_ends(&self) -> bool {
        let microphone = self.microphone.as_ref().filter(|_| self.services.mic.is_sampling());
        microphone.is_some_and(|microphone| microphone.hears_room() || microphone.blowing())
            || self.camera.is_some() && services::cam::active(self)
            || self.services.nfc.has_amiibo()
    }

    pub(crate) fn copy_hashed(&self, into: &mut Hashed) {
        into.bytes.clear();
        into.registers = 0;
        hashed(self, |part| {
            if into.bytes.is_empty() {
                into.registers = part.len();
            }
            into.bytes.extend_from_slice(part);
        });
    }

    pub fn record_clip(&mut self, path: &Path, mods: &str) -> Result<(), String> {
        if self.clip.is_some() {
            return Err("a clip is being recorded or played".into());
        }
        if self.exited || self.broke {
            return Err("the game has ended".into());
        }
        self.discard_prediction()?;
        let mut host = Host { camera: self.camera.take(), microphone: self.microphone.take() };
        let refused = self.not_repeatable(&host);
        (self.camera, self.microphone) = (host.camera.take(), host.microphone.take());
        if let Some(reason) = refused {
            return Err(reason.into());
        }
        let saves = read_saves(&self.services.fs.user_dir)?;
        let state = self.write_state()?;
        let noise = Noise::new(BREATH);
        let writer = Writer::create(path, &self.clip_head(mods, noise.seed), &saves, &state)?;
        host = Host { camera: self.camera.take(), microphone: self.microphone.take() };
        let blowing = Arc::new(AtomicBool::new(false));
        self.microphone = Some(Box::new(Breath { noise, blowing: blowing.clone() }));
        let mut recorder = Recorder { writer, frame: 0, last: None, view: None, blowing, host, ended: None };
        let result = self.read_state(&state, None);
        if result.is_ok() {
            recorder.write(&Record::Check(console_hash(self)));
        }
        self.clip = Some(Box::new(Session::Recording(recorder)));
        if let Err(error) = result {
            let _ = self.stop_clip();
            return Err(error);
        }
        Ok(())
    }

    pub fn play_clip(&mut self, clip: Clip, mods: &str) -> Result<(), String> {
        let Clip { head, saves, state, records, frames, .. } = clip;
        if self.clip.is_some() {
            return Err("a clip is being recorded or played".into());
        }
        if self.room.is_some() {
            return Err("leave the room first".into());
        }
        if head.version != crate::state::VERSION {
            return Err("it was recorded with another version of Zakuroishi".into());
        }
        if head.program_id != self.kernel.program_id {
            return Err("it is from another game".into());
        }
        if head.build != self.clip_build() {
            return Err("it was recorded with another version of the game, its update or its DLC".into());
        }
        if head.mods != mods {
            return Err("it was recorded with other game mods".into());
        }
        if head.new3ds != self.config.new3ds {
            return Err(format!("it needs New 3DS mode {}", if head.new3ds { "on" } else { "off" }));
        }
        if head.native != self.recompiled.is_some() {
            return Err(format!("it needs the game's native code {}", if head.native { "on" } else { "off" }));
        }
        if head.refresh_rate != self.guest_refresh_rate {
            return Err(format!("it was recorded at {} FPS and the game now runs at {}", head.refresh_rate, self.guest_refresh_rate));
        }
        let saving = self.saving();
        let before = self.write_state()?;
        let (user_dir, folder) = (self.services.fs.user_dir.clone(), self.clip_saves());
        if folder == user_dir {
            return Err("there is no place for its save data".into());
        }
        if let Err(error) = write_saves(&folder, &saves) {
            let _ = std::fs::remove_dir_all(&folder);
            return Err(error);
        }

        let blowing = Arc::new(AtomicBool::new(false));
        let mut noise = Noise::new(BREATH);
        noise.seed = head.noise;
        let mut nfc = NfcState::default();
        nfc.keep_amiibo(&mut self.services.nfc);
        let mut player = Player {
            records: records.into_iter().peekable(),
            frame: 0,
            frames,
            input: InputState::default(),
            blowing: blowing.clone(),
            ended: None,
            before,
            saving,
            host: Host { camera: self.camera.take(), microphone: self.microphone.replace(Box::new(Breath { noise, blowing })) },
            nfc,
            aac: std::mem::take(&mut self.services.dsp.aac),
            settings: Settings::of(self),
            cheats: std::mem::take(&mut self.cheats),
            refresh_rate: self.guest_refresh_rate,
            user_dir: std::mem::replace(&mut self.services.fs.user_dir, folder.clone()),
            folder: folder.clone(),
        };
        head.settings.put(self);
        self.gpu.set_view(None);
        self.cheats = head
            .cheats
            .into_iter()
            .map(|(name, lines, builtin)| {
                let mut cheat = Cheat::new(&name, lines, Vec::new());
                (cheat.enabled, cheat.builtin) = (true, builtin);
                cheat
            })
            .collect();
        let result = self.read_state(&state, Some((Path::new(&head.user_dir), &folder)));
        if result.is_ok() {
            player.check(self);
        }
        self.clip = Some(Box::new(Session::Playing(Box::new(player))));
        if let Err(error) = result {
            self.stop_clip()?;
            return Err(error);
        }
        Ok(())
    }

    pub fn stop_clip(&mut self) -> Result<Option<PathBuf>, String> {
        let Some(clip) = self.clip.take() else { return Ok(None) };
        self.gpu.set_view(None);
        match *clip {
            Session::Recording(mut recorder) => {
                let host = std::mem::take(&mut recorder.host);
                self.put_back_host(host);
                recorder.writer.finish(recorder.frame)?;
                Ok(Some(recorder.writer.path.clone()))
            }
            Session::Playing(mut player) => {
                std::mem::replace(&mut player.settings, Settings::of(self)).put(self);
                self.cheats = std::mem::take(&mut player.cheats);
                self.guest_refresh_rate = player.refresh_rate;
                self.services.fs.user_dir = std::mem::take(&mut player.user_dir);
                if let Err(error) = self.read_state(&player.before, None) {
                    // must never run on the real saves
                    self.broke = true;
                    return Err(error);
                }
                self.services.nfc.keep_amiibo(&mut player.nfc);
                self.services.dsp.aac = std::mem::take(&mut player.aac);
                self.services.dsp.output.clear();
                self.put_back_host(std::mem::take(&mut player.host));
                Ok(None)
            }
        }
    }

    fn put_back_host(&mut self, host: Host) {
        (self.camera, self.microphone) = (host.camera, host.microphone);
        services::cam::capturing(self);
        services::mic::sampling(self);
    }

    pub(crate) fn advance_clip(&mut self, input: InputState) -> (FrameOutcome, u64) {
        let Some(mut clip) = self.clip.take() else { return (FrameOutcome::Completed, 0) };
        let input = match &mut *clip {
            Session::Recording(recorder) => recorder.before_frame(self, input),
            Session::Playing(player) => player.before_frame(self),
        };
        self.set_input(input);
        let start = self.cpu.cycles;
        let outcome = self.run_frame();
        match &mut *clip {
            Session::Recording(recorder) => recorder.after_frame(self),
            Session::Playing(player) => player.after_frame(self, outcome),
        }
        self.clip = Some(clip);
        (outcome, self.cpu.cycles.saturating_sub(start))
    }

    pub(crate) fn clip_takes_answer(&mut self, text: &str, button: usize) -> bool {
        match self.clip.as_deref_mut() {
            Some(Session::Playing(_)) => return false,
            Some(Session::Recording(recorder)) => recorder.write(&Record::Keyboard(text.into(), button as u32)),
            None => self.rewind_answer(text, button as u32),
        }
        true
    }
}

impl Recorder {
    fn write(&mut self, record: &Record) {
        if self.ended.is_none() {
            if let Err(error) = self.writer.record(self.frame, record) {
                self.ended = Some(format!("it could not be written, {error}"));
            }
        }
    }

    fn before_frame(&mut self, system: &mut System, input: InputState) -> InputState {
        if self.ended.is_none() {
            self.ended = if system.guest_refresh_rate != self.writer.refresh_rate {
                Some("the game's frame rate changed".into())
            } else if self.frame >= MOST_FRAMES.min(self.writer.refresh_rate * 60 * 60) {
                Some("it is an hour long".into())
            } else {
                system.not_repeatable(&self.host).map(str::to_owned)
            };
        }
        let blowing = self.host.microphone.as_ref().is_some_and(|microphone| microphone.blowing());
        if self.blowing.swap(blowing, Ordering::Relaxed) != blowing {
            self.write(&Record::Blow(blowing));
        }
        if self.last != Some(input) {
            self.last = Some(input);
            self.write(&Record::Input(input, input.motion));
        }
        let view = zakuro_gpu::raster::view();
        if self.view != Some(view) {
            self.view = Some(view);
            self.write(&Record::View(view.0, view.1));
        }
        system.gpu.set_view(Some(view));
        input
    }

    fn after_frame(&mut self, system: &System) {
        if self.ended.is_none() {
            self.frame += 1;
            if self.frame.is_multiple_of(CHECK_EVERY) {
                self.write(&Record::Check(console_hash(system)));
            }
        }
    }
}

impl Player {
    fn check(&mut self, system: &mut System) {
        let frame = self.frame;
        while let Some((_, record)) = self.records.next_if(|(at, record)| *at == frame && matches!(record, Record::Check(_) | Record::Point(_))) {
            self.compare(system, &record);
        }
    }

    fn compare(&mut self, system: &mut System, record: &Record) {
        if matches!(record, Record::Point(_)) {
            system.forget_loops();
        }
        let (Record::Check(hash) | Record::Point(hash)) = record else { return };
        if *hash != console_hash(system) && self.ended.is_none() {
            self.ended = Some(format!("This replay went out of step after {} s, so it was stopped.", self.frame / system.guest_refresh_rate));
        }
    }

    fn before_frame(&mut self, system: &mut System) -> InputState {
        while let Some((_, record)) = self.records.next_if(|(at, _)| *at <= self.frame) {
            match record {
                Record::Input(input, motion) => self.input = InputState { motion, ..input },
                Record::Blow(on) => self.blowing.store(on, Ordering::Relaxed),
                Record::Keyboard(text, button) => services::keyboard::answer(system, &text, button as usize),
                Record::View(narrow, zoom) => system.gpu.set_view(Some((narrow, zoom))),
                Record::Check(_) | Record::Point(_) | Record::End => self.compare(system, &record),
            }
        }
        self.input
    }

    fn after_frame(&mut self, system: &mut System, outcome: FrameOutcome) {
        self.frame += 1;
        self.check(system);
        if self.ended.is_none() && (self.frame >= self.frames || outcome != FrameOutcome::Completed) {
            self.ended = Some("The clip has ended.".into());
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::kernel::object::{ClientSession, KObject};
    use crate::memory::{MemoryRegion, MemoryState};
    use crate::services::fs::{FileBacking, OpenFile};
    use crate::services::hid::PadState;
    use crate::services::host_archive::{FormatInfo, HostArchive};
    use crate::tests::one_thread_running;
    use crate::{Config, FrameOutcome};
    use zakuro_cpu::Bus;

    const WORK: u32 = 0x0010_0800;

    const GAME: [u32; 23] = [
        0xE594_101C,
        0xE596_2000,
        0xE082_2001,
        0xE022_23E2,
        0xE282_2001,
        0xE586_2000,
        0xE596_0010,
        0xE585_0000,
        0xE3A0_0000,
        0xE585_0004,
        0xE585_0008,
        0xE3A0_1004,
        0xE585_100C,
        0xE585_0010,
        0xE596_1014,
        0xE585_1014,
        0xE585_6018,
        0xE1A0_0007,
        0xEF00_0032,
        0xE1A0_0008,
        0xE3A0_1000,
        0xEF00_000A,
        0xEAFF_FFE8,
    ];

    pub(crate) fn game(name: &str) -> (System, PathBuf) {
        let data = std::env::temp_dir().join(format!("zakuro-clip-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        let mut system = System::new(Config { data_dir: Some(data.clone()), clock: Some(1_000_000), ..Config::default() });
        system.kernel.program_id = 0x0004_0000_0012_3400;
        let save = HostArchive::save_data(&data.join("user"), system.kernel.program_id);
        save.format(FormatInfo::default()).unwrap();
        save.create_file("/main", 16).unwrap();
        HostArchive::ext_data(&data.join("user"), 0x1234, false).format(FormatInfo::default()).unwrap();

        let id = one_thread_running(&mut system, &GAME);
        let hid = system.memory.phys.allocate(MemoryRegion::Base, 0x1000).unwrap();
        system.memory.map(0x1000_0000, hid.addr, 0x1000, Permission::READ, MemoryState::Shared);
        system.services.hid.shared_memory_paddr = hid.addr;
        system.services.fs.files.insert(1, OpenFile { path: "/main".into(), backing: FileBacking::Host(save.resolve("/main").unwrap()) });
        system.services.fs.next_file = 1;
        let object = system.kernel.objects.insert(KObject::ClientSession(ClientSession { service: "FSFile".into(), subhandle: 1 }));
        let file = system.kernel.handles.create(&mut system.kernel.objects, object, "save");
        system.memory.write32(WORK + 0x10, 0x0803_0102);
        system.memory.write32(WORK + 0x14, 4 << 4 | 0xA);
        let tls = system.kernel.thread(id).tls;
        system.cpu.regs[4..9].copy_from_slice(&[0x1000_0000, tls + 0x80, WORK, file, 5_000_000]);
        (system, data)
    }

    pub(crate) fn input(frame: u32) -> InputState {
        let turn = (frame / 3).wrapping_mul(0x9E37_79B9);
        InputState {
            buttons: PadState::from_bits_retain(turn >> 20 & 0xFFF),
            circle_x: (turn & 0xFF) as f32 / 255.0,
            touch: (turn & 0x100 != 0).then_some((turn as u16 % 320, 100)),
            motion: (frame % 2 == 0).then(|| MotionSample { acceleration: [0.1, -1.0, frame as f32], angular_velocity: [1.0; 3] }),
            ..InputState::default()
        }
    }

    pub(crate) fn everything(system: &System) -> u64 {
        let phys = &system.memory.phys;
        let registers = postcard::to_allocvec(&(&system.cpu, &system.kernel, system.frames)).unwrap();
        [&phys.fcram[..], &phys.vram, &phys.dsp_ram, &phys.axi_wram, &registers].iter().fold(0, |sum, part| hash(part, sum))
    }

    fn record(system: &mut System, path: &Path, frames: u32) -> Vec<u64> {
        system.record_clip(path, "mods").unwrap();
        let hashes = run(system, frames, input);
        assert_eq!(system.clip_ended(), None);
        assert_eq!(system.stop_clip().unwrap().as_deref(), Some(path));
        hashes
    }

    fn run(system: &mut System, frames: u32, input: impl Fn(u32) -> InputState) -> Vec<u64> {
        let mut hashes = Vec::new();
        for frame in 0..frames {
            assert_eq!(system.advance_frame(input(frame)).unwrap().0, FrameOutcome::Completed);
            if (frame + 1) % 100 == 0 {
                hashes.push(everything(system));
            }
        }
        hashes
    }

    #[test]
    fn a_clip_plays_the_same_frames_again() {
        let (mut system, data) = game("again");
        run(&mut system, 20, input);
        let path = data.join("a.clip");
        let recorded = record(&mut system, &path, 700);
        assert!(recorded.windows(2).all(|pair| pair[0] != pair[1]));
        assert!(std::fs::read(&path).unwrap().starts_with(b"ZKCLIP 1 0000000700\n"));
        run(&mut system, 30, |frame| input(frame + 5));
        let before = everything(&system);
        for _ in 0..2 {
            let clip = Clip::open(&path).unwrap();
            assert!(clip.complete && clip.length() == 700);
            system.play_clip(clip, "mods").unwrap();
            assert!(system.plays_clip() && system.save_state().is_err() && system.load_state(&[]).is_err());
            assert!(!system.predict_frame().unwrap());
            assert_eq!(run(&mut system, 699, |frame| input(frame + 9))[..], recorded[..6]);
            assert_eq!(system.clip_ended(), None);
            system.advance_frame(InputState::default()).unwrap();
            assert_eq!(everything(&system), recorded[6]);
            assert_eq!(system.clip_ended(), Some("The clip has ended."));
            system.stop_clip().unwrap();
            assert_eq!(everything(&system), before);
        }
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn a_save_hash_follows_the_bytes_and_nothing_else() {
        let (mut system, data) = game("hash");
        let user = system.services.fs.user_dir.clone();
        let start = system.save_hash().unwrap();
        let mut seen = vec![start.clone()];
        let mut differs = |system: &System, what: &str| {
            let hash = system.save_hash().unwrap();
            assert!(!seen.contains(&hash), "{what}");
            seen.push(hash);
        };
        std::fs::create_dir_all(user.join("sdmc")).unwrap();
        differs(&system, "a new folder");
        std::fs::write(user.join("sdmc/a"), b"one").unwrap();
        differs(&system, "a new file");
        let kept = system.save_hash().unwrap();
        std::fs::write(user.join("sdmc/a"), b"one").unwrap();
        assert_eq!(system.save_hash().unwrap(), kept, "the same bytes written again");
        std::fs::write(user.join("sdmc/a"), b"two").unwrap();
        differs(&system, "a changed byte");
        std::fs::rename(user.join("sdmc/a"), user.join("sdmc/b")).unwrap();
        differs(&system, "another name");

        let real = system.save_hash().unwrap();
        let path = data.join("a.clip");
        record(&mut system, &path, 10);
        let real_after = system.save_hash().unwrap();
        system.play_clip(Clip::open(&path).unwrap(), "mods").unwrap();
        std::fs::write(system.services.fs.user_dir.join("in-the-clip"), b"x").unwrap();
        assert_eq!(system.save_hash().unwrap(), real_after, "{real}");
        system.stop_clip().unwrap();

        let identity = system.resume_identity("mods");
        assert_eq!(identity, system.resume_identity("mods"));
        assert_ne!(identity, system.resume_identity("other mods"));
        system.set_guest_refresh_rate(120);
        assert_ne!(identity, system.resume_identity("mods"));
        system.set_guest_refresh_rate(60);
        system.config.new3ds = !system.config.new3ds;
        assert_ne!(identity, system.resume_identity("mods"));
        system.config.new3ds = !system.config.new3ds;
        system.kernel.program_id += 1;
        assert_ne!(identity, system.resume_identity("mods"));
        std::fs::remove_dir_all(&user).unwrap();
        assert_eq!(system.save_hash().unwrap(), "da39a3ee5e6b4b0d3255bfef95601890afd80709", "no save data");
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn a_clip_remembers_that_the_game_was_saving() {
        let (mut system, data) = game("midsave");
        let path = data.join("a.clip");
        record(&mut system, &path, 10);
        run(&mut system, 3, input);
        assert!(system.saving());
        system.play_clip(Clip::open(&path).unwrap(), "mods").unwrap();
        assert!(system.resume_saving());
        system.stop_clip().unwrap();
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn too_much_save_data_is_not_hashed() {
        let data = std::env::temp_dir().join(format!("zakuro-clip-much-{}", std::process::id()));
        std::fs::create_dir_all(data.join("sdmc")).unwrap();
        std::fs::write(data.join("sdmc/a"), [0; 10]).unwrap();
        std::fs::write(data.join("b"), [0; 10]).unwrap();
        assert!(hash_saves(&data, 20).is_ok());
        assert!(hash_saves(&data, 19).unwrap_err().contains("over"));
        std::fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn a_playback_leaves_the_save_data_alone() {
        use crate::kernel::ipc::{CommandBuffer, Header};
        use crate::services::{handle_request, Target};
        let (mut system, data) = game("saves");
        let (path, user) = (data.join("a.clip"), data.join("user"));
        record(&mut system, &path, 60);
        run(&mut system, 10, |frame| input(frame + 100));
        let sorted = |folder: &Path| {
            let mut saves = read_saves(folder).unwrap();
            saves.sort();
            saves
        };
        let real = sorted(&user);
        assert!(real.iter().any(|(name, bytes)| name.ends_with("/main") && bytes.as_ref().is_some_and(|bytes| bytes[..4] != [0; 4])));

        system.play_clip(Clip::open(&path).unwrap(), "mods").unwrap();
        let folder = data.join("clip-saves");
        let copy = sorted(&folder);
        run(&mut system, 30, input);
        assert_ne!(sorted(&folder), copy, "the game saved, on the copy");
        assert_eq!(sorted(&user), real);
        let buffer = CommandBuffer::new(system.kernel.threads[0].tls);
        system.kernel.current_thread = Some(0);
        for words in [[Header::new(0x0835, 2, 0).0, 1, 0x1234], [Header::new(0x080F, 6, 0).0, 1, 1]] {
            for (index, word) in (0..).zip(words) {
                buffer.set(&mut system.memory, index, word);
            }
            handle_request(&mut system, Target::service("fs:USER".into(), 0));
            assert_eq!(buffer.get(&mut system.memory, 1), 0);
        }
        assert!(sorted(&folder).iter().all(|(name, _)| !name.starts_with("extdata/") && !name.ends_with("main")));
        assert_eq!(sorted(&user), real);
        assert!(system.save_state().is_err());
        let kept = system.resume_state().unwrap();
        system.stop_clip().unwrap();
        assert!(kept == system.resume_state().unwrap());
        assert_eq!(sorted(&user), real);
        assert!(!folder.exists());
        std::fs::create_dir_all(folder.join("sdmc")).unwrap();
        system.forget_clip_saves();
        assert!(!folder.exists());
        assert_eq!(sorted(&user), real);
        system.play_clip(Clip::open(&path).unwrap(), "mods").unwrap();
        system.forget_clip_saves();
        assert!(folder.exists());
        system.stop_clip().unwrap();
        run(&mut system, 5, input);
        assert_ne!(sorted(&user), real, "the game saves to its own again");
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn a_playback_out_of_step_ends() {
        let (mut system, data) = game("step");
        let path = data.join("a.clip");
        record(&mut system, &path, 400);
        system.play_clip(Clip::open(&path).unwrap(), "mods").unwrap();
        run(&mut system, 50, input);
        system.memory.write32(WORK, 1);
        run(&mut system, 249, input);
        assert_eq!(system.clip_ended(), None);
        system.advance_frame(InputState::default()).unwrap();
        assert!(system.clip_ended().unwrap().contains("out of step after 5 s"));
        system.stop_clip().unwrap();
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn a_clip_cut_off_plays_and_a_damaged_one_does_not() {
        let (mut system, data) = game("cut");
        let path = data.join("a.clip");
        system.record_clip(&path, "mods").unwrap();
        run(&mut system, 40, input);
        let cut = std::fs::read(&path).unwrap();
        assert!(cut.starts_with(b"ZKCLIP 1 0000000000\n"));
        let clip = Clip::parse(&cut).unwrap();
        assert!(!clip.complete && clip.length() == 40);
        assert_eq!(Clip::parse(&cut[..cut.len() - 1]).unwrap().length(), 39);
        system.play_clip(clip, "mods").unwrap_err();
        system.stop_clip().unwrap();
        system.play_clip(Clip::parse(&cut).unwrap(), "mods").unwrap();
        run(&mut system, 40, input);
        assert_eq!(system.clip_ended(), Some("The clip has ended."));
        system.stop_clip().unwrap();

        let records = cut.len() - 40 * 60;
        for length in (0..200).chain((200..records).step_by(records / 50)).chain(records..cut.len()) {
            let _ = Clip::parse(&cut[..length]);
        }
        for at in (0..200).chain((200..records).step_by(records / 50)).chain((records..cut.len()).step_by(7)) {
            let mut damaged = cut.clone();
            damaged[at] ^= 0x55;
            if let Ok(clip) = Clip::parse(&damaged) {
                assert!(at >= START.len() + 11 && clip.length() <= 40);
            }
        }
        let mut huge = cut.clone();
        huge[LINE..LINE + 8].fill(0xFF);
        assert!(Clip::parse(&huge).is_err());
        assert!(unpack::<Head>(&[0xFF; 64], MOST_HEAD).is_none());
        assert!(Clip::parse(b"ZKCLIP 2 0000000000\n").err().unwrap().contains("another version"));
        assert!(Clip::parse(b"nothing").is_err());
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn a_clip_that_does_not_fit_is_turned_down() {
        let (mut system, data) = game("fit");
        let path = data.join("a.clip");
        record(&mut system, &path, 30);
        let before = everything(&system);
        let mut refused = |change: &dyn Fn(&mut Clip), mods: &str, reason: &str| {
            let mut clip = Clip::open(&path).unwrap();
            change(&mut clip);
            let error = system.play_clip(clip, mods).unwrap_err();
            assert!(error.contains(reason), "{error}");
            assert!(system.clip.is_none() && !data.join("clip-saves").exists());
            assert_eq!(everything(&system), before);
        };
        refused(&|clip| clip.head.program_id += 1, "mods", "another game");
        refused(&|clip| clip.head.version.push('x'), "mods", "another version of Zakuroishi");
        refused(&|clip| clip.head.build.push(1), "mods", "another version of the game");
        refused(&|clip| clip.head.new3ds = true, "mods", "New 3DS mode on");
        refused(&|clip| clip.head.native = true, "mods", "native code on");
        refused(&|clip| clip.head.refresh_rate = 120, "mods", "120 FPS");
        refused(&|_| {}, "", "other game mods");
        refused(&|clip| clip.saves.push(("../out".into(), Some(vec![1]))), "mods", "outside the save data");
        refused(&|clip| clip.head.user_dir.push_str("/elsewhere"), "mods", "outside the save data");
        refused(&|clip| clip.state.truncate(1000), "mods", "ends early");
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn a_recording_ends_at_what_cannot_be_repeated() {
        struct Mic(Arc<AtomicBool>, bool);
        impl Microphone for Mic {
            fn sampling(&mut self, _on: bool) {}
            fn read(&mut self, _rate: f64, _out: &mut [f32]) {}
            fn hears_room(&self) -> bool {
                self.1
            }
            fn blowing(&self) -> bool {
                self.0.load(Ordering::Relaxed)
            }
        }
        let (mut system, data) = game("ends");
        let (path, blow) = (data.join("a.clip"), Arc::new(AtomicBool::new(false)));
        system.microphone = Some(Box::new(Mic(blow.clone(), false)));
        system.record_clip(&path, "").unwrap();
        run(&mut system, 10, input);
        blow.store(true, Ordering::Relaxed);
        system.answer_keyboard("typed", 1);
        run(&mut system, 10, input);
        system.set_guest_refresh_rate(120);
        run(&mut system, 10, input);
        assert!(system.clip_ended().unwrap().contains("frame rate"));
        drop(system);
        let clip = Clip::open(&path).unwrap();
        assert!(clip.complete && clip.length() == 20);
        assert!(clip.records.contains(&(10, Record::Blow(true))));
        assert!(clip.records.contains(&(10, Record::Keyboard("typed".into(), 1))));

        let (mut system, _) = game("ends");
        system.record_clip(&path, "").unwrap();
        assert!(system.stop_clip().is_err() && !path.exists(), "nothing was recorded");
        let _ = std::fs::remove_dir_all(data);
    }
}
