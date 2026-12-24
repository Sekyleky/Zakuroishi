//! saved states, the whole console as it was at a moment, to go back to. a
//! file holds a header, then the state of everything but memory as
//! postcard writes it, then each memory, all of them in LZ4. a state is for
//! the game it was saved from and the version of Zakuro that saved it.

pub(crate) mod arrays;

use std::path::Path;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use std::collections::BTreeMap;

use crate::cheats::Overwrote;
use crate::cro::CroManager;
use crate::kernel::Kernel;
use crate::memory::MapState;
use crate::services::fs::SavedFile;
use crate::services::ServiceState;
use crate::{GuestMemory, Pacing, System, HISTORY_LENGTH};

/// the open files, by handle.
type Files = std::collections::HashMap<u32, crate::services::fs::OpenFile>;

const MAGIC: &[u8; 8] = b"ZAKUROST";
/// what a state holds changes from one version to the next.
/// +mic1: the microphone service joined the services, so states of the
/// same crate version from before it are refused rather than misread.
pub(crate) const VERSION: &str = concat!(env!("CARGO_PKG_VERSION"), "+mic1");

/// the most bytes a part takes: a New 3DS's memory, and far more than
/// everything else of any title.
const MOST_STATE: usize = 256 << 20;

/// everything but memory, as it is written.
#[derive(Serialize)]
struct SavedRef<'a> {
    cpu: &'a zakuro_cpu::Cpu,
    kernel: &'a Kernel,
    services: &'a ServiceState,
    files: Vec<(u32, SavedFile)>,
    cro: &'a CroManager,
    gpu: zakuro_gpu::state::GpuState,
    map: MapState,
    console: Console,
}

/// the same, as it is read back.
#[derive(Deserialize)]
struct Saved {
    cpu: zakuro_cpu::Cpu,
    kernel: Kernel,
    services: ServiceState,
    files: Vec<(u32, SavedFile)>,
    cro: CroManager,
    gpu: zakuro_gpu::state::GpuState,
    map: MapState,
    console: Console,
}

/// the system's own, how far it ran and what it is due to do next.
#[derive(Serialize, Deserialize)]
struct Console {
    exited: bool,
    broke: bool,
    debug_output: String,
    fatal_errors: Vec<String>,
    lcd_force_black: bool,
    frames: u64,
    boot_clock: u64,
    next_frame_boundary: u64,
    next_audio_frame: u64,
    next_preempt: u64,
    #[serde(with = "arrays")]
    history: [u32; HISTORY_LENGTH],
    history_index: u64,
    interpreted_instructions: u64,
    recompiled_instructions: u64,
    /// what each enhancement overwrote, by its name, so that turning it
    /// off after loading puts that back too.
    enhancements: Vec<(String, BTreeMap<u32, Overwrote>)>,
}

/// the ROM images and the RomFS layers the title's files read, in the
/// order a state names them by.
pub(crate) type Images = (Vec<Arc<zakuro_fs::RomImage>>, Vec<Arc<zakuro_fs::layered::Layered>>);

pub(crate) fn images(system: &System) -> Images {
    let (mut images, mut layers) = (Vec::new(), Vec::new());
    if let Some(title) = &system.title {
        images.push(title.shared_image());
        layers.extend(title.layered.clone());
        if let Some(update) = title.update() {
            images.push(update.title.shared_image());
            layers.extend(update.title.layered.clone());
        }
    }
    images.extend(system.dlc.iter().map(|dlc| dlc.image()));
    (images, layers)
}

impl System {
    /// the console as it is, between frames, as a saved state.
    pub fn save_state(&mut self) -> Result<Vec<u8>, String> {
        if self.plays_clip() {
            // it would hold the clip's console and its copy of the save data
            return Err("a clip is playing".into());
        }
        self.write_state()
    }

    pub(crate) fn write_state(&mut self) -> Result<Vec<u8>, String> {
        self.discard_prediction()?;
        let console = self.write_console()?;
        let phys = &self.memory.phys;
        Ok(state_file(self.kernel.program_id, &console, [&phys.fcram, &phys.vram, &phys.dsp_ram, &phys.axi_wram]))
    }

    /// everything but memory, which holds what the host's GPU drew after.
    pub(crate) fn write_console(&mut self) -> Result<Vec<u8>, String> {
        // what the host's GPU drew comes down first, so that memory holds
        // all of it
        let linear_base = self.kernel.linear_base;
        self.gpu.write_back_all(&mut GuestMemory { memory: &mut self.memory, linear_base, writes: 0 });
        let (images, layers) = images(self);
        let mut files = Vec::with_capacity(self.services.fs.files.len());
        for (&handle, file) in &self.services.fs.files {
            let saved = file.save((&images, &layers)).ok_or_else(|| format!("the open file {} reads from no image of the game's", file.path))?;
            files.push((handle, saved));
        }
        let console = Console {
            exited: self.exited,
            broke: self.broke,
            debug_output: self.debug_output.clone(),
            fatal_errors: self.fatal_errors.clone(),
            lcd_force_black: self.lcd_force_black,
            frames: self.frames,
            boot_clock: self.boot_clock,
            next_frame_boundary: self.next_frame_boundary,
            next_audio_frame: self.next_audio_frame,
            next_preempt: self.next_preempt,
            history: self.history,
            history_index: self.history_index as u64,
            interpreted_instructions: self.interpreted_instructions,
            recompiled_instructions: self.recompiled_instructions,
            enhancements: self
                .cheats
                .iter()
                .filter(|cheat| cheat.builtin && !cheat.overwrote.is_empty())
                .map(|cheat| (cheat.name.clone(), cheat.overwrote.clone()))
                .collect(),
        };
        let saved = SavedRef {
            cpu: &self.cpu,
            kernel: &self.kernel,
            services: &self.services,
            files,
            cro: &self.cro,
            gpu: self.gpu.save_state(),
            map: self.memory.save_map(),
            console,
        };
        let mut state = postcard::to_allocvec(&saved).map_err(|error| format!("the state could not be written, {error}"))?;
        // Download Play's client last, which a state from before it lacks
        state.extend(postcard::to_allocvec(&self.services.dlp_client).map_err(|error| format!("the state could not be written, {error}"))?);
        Ok(state)
    }

    /// puts the console back as a saved state had it. nothing changes when
    /// the state is not one this game and this Zakuro can take.
    pub fn load_state(&mut self, bytes: &[u8]) -> Result<(), String> {
        if self.clip.is_some() {
            return Err("a clip is being recorded or played".into());
        }
        self.read_state(bytes, None)
    }

    /// load_state, for a clip with the save data the state has open moved
    /// from the folder it was in to another, see crate::clip.
    pub(crate) fn read_state(&mut self, bytes: &[u8], moved: Option<(&Path, &Path)>) -> Result<(), String> {
        self.discard_prediction()?;
        self.forget_loops();
        let mut reader = Reader(bytes);
        if reader.take(MAGIC.len())? != MAGIC {
            return Err("it is not a saved state".into());
        }
        let length = reader.u32()? as usize;
        let version = String::from_utf8_lossy(reader.take(length)?).into_owned();
        if version != VERSION {
            return Err("it was made by another version of Zakuroishi".into());
        }
        if reader.u64()? != self.kernel.program_id {
            return Err("it was saved from another game".into());
        }
        let state = reader.section(MOST_STATE)?;
        let phys = &self.memory.phys;
        let sizes = [phys.fcram.len(), phys.vram.len(), phys.dsp_ram.len(), phys.axi_wram.len()];
        let mut memories = Vec::with_capacity(sizes.len());
        for _ in sizes {
            memories.push(reader.section(MOST_STATE)?);
        }
        if memories.iter().zip(sizes).any(|(memory, size)| memory.len() != size) {
            return Err("the console's memory is not the size the state has".into());
        }
        let (mut saved, mut files) = self.read_console(&state)?;
        if let Some((from, to)) = moved {
            if !saved.services.fs.move_saves(&mut files, from, to) {
                return Err("the state has a file open outside the save data".into());
            }
        }

        // all of it read, the console takes it
        self.forget_points();
        let phys = &mut self.memory.phys;
        for (memory, store) in memories.iter().zip([&mut phys.fcram, &mut phys.vram, &mut phys.dsp_ram, &mut phys.axi_wram]) {
            store.copy_from_slice(memory);
        }
        self.take_console(saved, files)
    }

    /// what write_console gave, with memory already as it was then.
    pub(crate) fn put_console(&mut self, state: &[u8]) -> Result<(), String> {
        self.forget_loops();
        let (saved, files) = self.read_console(state)?;
        self.take_console(saved, files)
    }

    /// the loops watched start over, their waits count in cycles of the run
    /// so far.
    pub(crate) fn forget_loops(&mut self) {
        self.idle_interrupted(false);
        self.idle = crate::idle::IdleLoops::new(self.config.skip_idle_loops);
        self.spin.forget();
    }

    fn read_console(&self, state: &[u8]) -> Result<(Saved, Files), String> {
        let unreadable = |error| format!("the state could not be read, {error}");
        let (mut saved, rest): (Saved, _) = postcard::take_from_bytes(state).map_err(unreadable)?;
        if !rest.is_empty() {
            let (client, left) = postcard::take_from_bytes(rest).map_err(unreadable)?;
            if !left.is_empty() {
                return Err("the state could not be read, it has bytes left over".into());
            }
            saved.services.dlp_client = client;
        }
        let (images, layers) = images(self);
        let mut files = Files::new();
        for (handle, file) in std::mem::take(&mut saved.files) {
            let file = file.open((&images, &layers)).ok_or("an open file of the state reads from no image of the game's")?;
            files.insert(handle, file);
        }
        Ok((saved, files))
    }

    fn take_console(&mut self, saved: Saved, files: Files) -> Result<(), String> {
        self.memory.load_map(saved.map)?;
        self.cpu = saved.cpu;
        self.kernel = saved.kernel;
        let user_dir = std::mem::take(&mut self.services.fs.user_dir);
        self.services = saved.services;
        self.services.fs.user_dir = user_dir;
        self.services.fs.files = files;
        // the computer's camera on while the state has a camera capturing
        crate::services::cam::capturing(self);
        // and the microphone while it has a title sampling
        crate::services::mic::sampling(self);
        // the recompiled code of the modules goes where the state has them
        if let Some(library) = &mut self.recompiled {
            for module in &self.cro.modules {
                library.place(&module.name, 0, &mut self.memory);
            }
        }
        self.cro = saved.cro;
        if let Some(library) = &mut self.recompiled {
            for module in &self.cro.modules {
                library.place(&module.name, module.base, &mut self.memory);
            }
        }
        self.gpu.load_state(&saved.gpu)?;
        let console = saved.console;
        self.exited = console.exited;
        self.broke = console.broke;
        self.debug_output = console.debug_output;
        self.fatal_errors = console.fatal_errors;
        self.lcd_force_black = console.lcd_force_black;
        self.frames = console.frames;
        self.boot_clock = console.boot_clock;
        self.next_frame_boundary = console.next_frame_boundary;
        self.next_audio_frame = console.next_audio_frame;
        self.next_preempt = console.next_preempt;
        self.history = console.history;
        self.history_index = console.history_index as usize % HISTORY_LENGTH;
        self.interpreted_instructions = console.interpreted_instructions;
        self.recompiled_instructions = console.recompiled_instructions;
        // an enhancement off now, that was on when the state was saved, puts
        // back what it overwrote at the next frame
        let mut overwrote: std::collections::HashMap<String, BTreeMap<u32, Overwrote>> = console.enhancements.into_iter().collect();
        for cheat in self.cheats.iter_mut().filter(|cheat| cheat.builtin) {
            cheat.overwrote = overwrote.remove(&cheat.name).unwrap_or_default();
        }
        // what was about to be shown, and the pace of the pictures in
        // between, start again
        self.showing = [None, None, None];
        self.pacing = Pacing::default();
        self.prefetch_aborts.clear();
        self.undefined_seen.clear();
        Ok(())
    }
}

/// a saved state's file, of what write_console gave and the memories.
pub(crate) fn state_file(program_id: u64, console: &[u8], memories: [&[u8]; 4]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&(VERSION.len() as u32).to_le_bytes());
    out.extend_from_slice(VERSION.as_bytes());
    out.extend_from_slice(&program_id.to_le_bytes());
    section(&mut out, console);
    for memory in memories {
        section(&mut out, memory);
    }
    out
}

/// a part of the file, how long it is in LZ4 and its bytes in LZ4.
fn section(out: &mut Vec<u8>, bytes: &[u8]) {
    let compressed = lz4_flex::compress_prepend_size(bytes);
    out.extend_from_slice(&(compressed.len() as u64).to_le_bytes());
    out.extend_from_slice(&compressed);
}

/// reads a state's file from the start on.
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, length: usize) -> Result<&'a [u8], String> {
        if self.0.len() < length {
            return Err("the state ends early".into());
        }
        let (taken, rest) = self.0.split_at(length);
        self.0 = rest;
        Ok(taken)
    }

    fn u32(&mut self) -> Result<u32, String> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }

    fn u64(&mut self) -> Result<u64, String> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }

    /// a part, of most bytes at most.
    fn section(&mut self, most: usize) -> Result<Vec<u8>, String> {
        let length = self.u64()?;
        let compressed = self.take(usize::try_from(length).map_err(|_| "a part of the state is too long")?)?;
        // the size it says it has is made room for before a byte is read
        if compressed.first_chunk().is_none_or(|size| u32::from_le_bytes(*size) as usize > most) {
            return Err("a part of the state is not the size it can have".into());
        }
        lz4_flex::decompress_size_prepended(compressed).map_err(|error| format!("a part of the state is damaged, {error}"))
    }
}

#[cfg(test)]
mod tests {
    use crate::kernel::sync::ResetType;
    use crate::memory::{MemoryRegion, MemoryState, Permission};
    use crate::services::tests::system_with_thread;

    /// what changes after a state is saved goes back to how it was when it
    /// is loaded, registers, memory, the memory map and the kernel's objects.
    #[test]
    fn a_state_puts_everything_back() {
        let (mut system, _) = system_with_thread();
        let page = system.memory.phys.allocate(MemoryRegion::Application, 0x2000).unwrap();
        system.memory.map(0x0800_0000, page.addr, 0x2000, Permission::RW, MemoryState::Private);
        system.memory.write_bytes(0x0800_0000, b"saved");
        system.cpu.regs[3] = 7;
        let (event, handle) = system.kernel.create_event(ResetType::OneShot, "saved");
        system.frames = 600;

        let state = system.save_state().unwrap();
        system.memory.write_bytes(0x0800_0000, b"after");
        system.memory.unmap(0x0800_1000, 0x1000);
        system.cpu.regs[3] = 9;
        system.kernel.handles.close(&mut system.kernel.objects, handle);
        system.frames = 900;

        system.load_state(&state).unwrap();
        let mut bytes = [0u8; 5];
        system.memory.read_bytes(0x0800_0000, &mut bytes);
        assert_eq!(&bytes, b"saved");
        assert!(system.memory.mapping_at(0x0800_1000).is_some());
        assert_eq!(system.cpu.regs[3], 7);
        assert_eq!(system.kernel.resolve(handle), Some(event));
        assert_eq!(system.frames, 600);
    }

    /// an enhancement on when a state was saved and off when it is loaded,
    /// in another session, puts back what it overwrote.
    #[test]
    fn a_state_keeps_what_an_enhancement_overwrote() {
        let (mut system, _) = system_with_thread();
        let page = system.memory.phys.allocate(MemoryRegion::Application, 0x1000).unwrap();
        system.memory.map(0x0800_0000, page.addr, 0x1000, Permission::RW, MemoryState::Private);
        system.memory.write_bytes(0x0800_0000, &[1]);
        let mut fps = crate::cheats::Cheat::new("60 FPS", vec!["28000000 00000000".into()], Vec::new());
        fps.builtin = true;
        fps.enabled = true;
        system.cheats = vec![fps];
        crate::cheats::run(&mut system);
        let state = system.save_state().unwrap();

        // Zakuro started again, with the enhancement off
        system.cheats[0].enabled = false;
        system.cheats[0].overwrote.clear();
        system.load_state(&state).unwrap();
        let mut byte = [9];
        system.memory.read_bytes(0x0800_0000, &mut byte);
        assert_eq!(byte, [0], "the state has what the enhancement wrote");
        crate::cheats::run(&mut system);
        system.memory.read_bytes(0x0800_0000, &mut byte);
        assert_eq!(byte, [1]);
    }

    /// a state of another game, or not a state at all, is turned down and
    /// nothing changes.
    #[test]
    fn a_state_of_another_game_is_turned_down() {
        let (mut system, _) = system_with_thread();
        let state = system.save_state().unwrap();
        system.cpu.regs[0] = 5;
        system.kernel.program_id = 0x0004_0000_0000_1234;
        assert!(system.load_state(&state).is_err());
        assert!(system.load_state(b"nothing").is_err());
        assert_eq!(system.cpu.regs[0], 5);
    }

    /// a state as 0.8.3 wrote it ends where the console's own ends, with no
    /// Download Play client after it, and loads with a fresh one.
    #[test]
    fn a_state_from_before_download_play_loads() {
        let (mut system, _) = system_with_thread();
        system.cpu.regs[0] = 7;
        let state = system.save_state().unwrap();
        let at = super::MAGIC.len() + 4 + super::VERSION.len() + 8;
        let mut reader = super::Reader(&state[at..]);
        let section = reader.section(super::MOST_STATE).unwrap();
        let client = postcard::to_allocvec(&crate::services::ServiceState::default().dlp_client).unwrap();
        assert!(section.ends_with(&client));
        let mut old = state[..at].to_vec();
        super::section(&mut old, &section[..section.len() - client.len()]);
        old.extend_from_slice(reader.0);
        system.cpu.regs[0] = 0;
        system.load_state(&old).unwrap();
        assert_eq!(system.cpu.regs[0], 7);
    }

    /// bytes past the last part are a damaged state, not one to take.
    #[test]
    fn a_state_with_bytes_left_over_is_turned_down() {
        let (mut system, _) = system_with_thread();
        let state = system.save_state().unwrap();
        let at = super::MAGIC.len() + 4 + super::VERSION.len() + 8;
        let mut reader = super::Reader(&state[at..]);
        let mut section = reader.section(super::MOST_STATE).unwrap();
        section.push(0);
        let mut long = state[..at].to_vec();
        super::section(&mut long, &section);
        long.extend_from_slice(reader.0);
        assert!(system.load_state(&long).is_err());
    }

    /// a state of the same crate version from before the microphone is
    /// turned down by its header, and nothing changes.
    #[test]
    fn a_state_from_before_the_microphone_is_turned_down() {
        let (mut system, _) = system_with_thread();
        let state = system.save_state().unwrap();
        let old = env!("CARGO_PKG_VERSION");
        let mut bytes = super::MAGIC.to_vec();
        bytes.extend_from_slice(&(old.len() as u32).to_le_bytes());
        bytes.extend_from_slice(old.as_bytes());
        bytes.extend_from_slice(&state[super::MAGIC.len() + 4 + super::VERSION.len()..]);
        system.cpu.regs[0] = 5;
        let error = system.load_state(&bytes).unwrap_err();
        assert!(error.contains("another version of Zakuroishi"), "{error}");
        assert_eq!(system.cpu.regs[0], 5);
    }
}
