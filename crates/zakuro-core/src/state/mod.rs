pub(crate) mod arrays;

use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use serde::{Deserialize, Serialize};

use std::collections::BTreeMap;

use crate::cheats::Overwrote;
use crate::cro::CroManager;
use crate::kernel::Kernel;
use crate::memory::MapState;
use crate::services::fs::SavedFile;
use crate::services::ServiceState;
use crate::{GuestMemory, Pacing, System, HISTORY_LENGTH};

type Files = std::collections::HashMap<u32, crate::services::fs::OpenFile>;

const MAGIC: &[u8; 8] = b"ZAKUROST";
// bump the suffix whenever what a state holds changes, or old states are misread
pub(crate) const VERSION: &str = concat!(env!("CARGO_PKG_VERSION"), "+mic1");

const MOST_STATE: usize = 256 << 20;
const OTHER_LAYOUT: &str = "this save state was made by an older version and cannot be loaded";

// field order is the save-state format: write_console writes the fields in this order
#[derive(Deserialize)]
struct Saved {
    cpu: zakuro_cpu::Cpu,
    kernel: Kernel,
    services: ServiceState,
    files: Vec<(u32, SavedFile<'static>)>,
    cro: CroManager,
    gpu: zakuro_gpu::state::GpuState,
    map: MapState,
    console: Console,
}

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
    enhancements: Vec<(String, BTreeMap<u32, Overwrote>)>,
}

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
    pub fn save_state(&mut self) -> Result<Vec<u8>, String> {
        if self.plays_clip() {
            return Err("a clip is playing".into());
        }
        self.write_state()
    }

    pub fn save_state_later(&mut self) -> Result<impl FnOnce() -> Vec<u8> + Send + 'static, String> {
        if self.plays_clip() {
            return Err("a clip is playing".into());
        }
        self.discard_prediction()?;
        let start = Instant::now();
        let console = self.write_console()?;
        let written = start.elapsed();
        let phys = &self.memory.phys;
        let memories = [&phys.fcram, &phys.vram, &phys.dsp_ram, &phys.axi_wram].map(|memory| copied(memory));
        log::info!("state: held the game for {:.1} ms, of which {:.1} ms copying memory", start.elapsed().as_secs_f64() * 1000.0, (start.elapsed() - written).as_secs_f64() * 1000.0);
        let program_id = self.kernel.program_id;
        Ok(move || state_file(program_id, &console, [&memories[0], &memories[1], &memories[2], &memories[3]]))
    }

    pub(crate) fn write_state(&mut self) -> Result<Vec<u8>, String> {
        self.discard_prediction()?;
        let console = self.write_console()?;
        let phys = &self.memory.phys;
        Ok(state_file(self.kernel.program_id, &console, [&phys.fcram, &phys.vram, &phys.dsp_ram, &phys.axi_wram]))
    }

    pub(crate) fn write_back_gpu(&mut self) {
        let linear_base = self.kernel.linear_base;
        self.gpu.write_back_all(&mut GuestMemory { memory: &mut self.memory, linear_base, writes: 0 });
    }

    pub(crate) fn write_back_gpu_later(&mut self) -> Option<zakuro_gpu::Drawn> {
        let linear_base = self.kernel.linear_base;
        let drawn = self.gpu.write_back_later(&mut GuestMemory { memory: &mut self.memory, linear_base, writes: 0 })?;
        Some(Box::new(move || {
            let mut pieces = drawn()?;
            for (addr, _) in &mut pieces {
                *addr = crate::physical(linear_base, *addr).ok_or("the GPU drew outside of memory")?;
            }
            Ok(pieces)
        }))
    }

    pub(crate) fn write_console(&mut self) -> Result<Vec<u8>, String> {
        self.write_back_gpu();
        self.write_console_as_is()
    }

    pub(crate) fn write_console_as_is(&mut self) -> Result<Vec<u8>, String> {
        let start = Instant::now();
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
        let listed = start.elapsed();
        let unwritable = |error| format!("the state could not be written, {error}");
        let mut state = Vec::with_capacity(self.state_size + self.state_size / 16);
        state = postcard::to_extend(&self.cpu, state).map_err(unwritable)?;
        state = postcard::to_extend(&self.kernel, state).map_err(unwritable)?;
        let before = start.elapsed();
        state = postcard::to_extend(&self.services, state).map_err(unwritable)?;
        let services = start.elapsed();
        state = postcard::to_extend(&files, state).map_err(unwritable)?;
        let written = start.elapsed();
        state = postcard::to_extend(&self.cro, state).map_err(unwritable)?;
        state = postcard::to_extend(&self.gpu.save_state(), state).map_err(unwritable)?;
        let gpu = start.elapsed();
        state = self.memory.write_map(state).map_err(unwritable)?;
        let map = start.elapsed();
        state = postcard::to_extend(&console, state).map_err(unwritable)?;
        // must stay last: older states end before it
        state = postcard::to_extend(&self.services.dlp_client, state).map_err(unwritable)?;
        self.state_size = state.len();
        self.state_parts = [services - before, listed + (written - services), map - gpu];
        Ok(state)
    }

    pub fn load_state(&mut self, bytes: &[u8]) -> Result<(), String> {
        if self.clip.is_some() {
            return Err("a clip is being recorded or played".into());
        }
        if self.saving() {
            return Err(crate::rewind::SAVING.into());
        }
        self.read_state(bytes, None)
    }

    pub(crate) fn read_state(&mut self, bytes: &[u8], moved: Option<(&Path, &Path)>) -> Result<(), String> {
        self.discard_prediction()?;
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

        if !saved.services.fs.keep_inside(&mut files, &self.services.fs.user_dir) {
            return Err("the state names a file outside this game's save data".into());
        }

        self.forget_loops();
        self.forget_points();
        let phys = &mut self.memory.phys;
        for (memory, store) in memories.iter().zip([&mut phys.fcram, &mut phys.vram, &mut phys.dsp_ram, &mut phys.axi_wram]) {
            store.copy_from_slice(memory);
        }
        self.take_console(saved, files)
    }

    pub(crate) fn put_console(&mut self, state: &[u8]) -> Result<(), String> {
        self.forget_loops();
        let (saved, files) = self.read_console(state)?;
        self.take_console(saved, files)
    }

    pub(crate) fn forget_loops(&mut self) {
        self.idle_interrupted(false);
        self.idle = crate::idle::IdleLoops::new(self.config.skip_idle_loops);
        self.spin.forget();
    }

    fn read_console(&self, state: &[u8]) -> Result<(Saved, Files), String> {
        let unreadable = |error| {
            log::warn!("state: {error}");
            OTHER_LAYOUT.to_string()
        };
        let (mut saved, rest): (Saved, _) = postcard::take_from_bytes(state).map_err(unreadable)?;
        if !rest.is_empty() {
            let (client, left) = postcard::take_from_bytes(rest).map_err(unreadable)?;
            if !left.is_empty() {
                return Err(OTHER_LAYOUT.into());
            }
            saved.services.dlp_client = client;
        }
        let (images, layers) = images(self);
        let mut files = Files::new();
        for (handle, file) in std::mem::take(&mut saved.files) {
            let file = file.open((&images, &layers)).ok_or("an open file of the state reads from no image of the game's")?;
            files.insert(handle, file);
        }
        self.memory.check_map(&saved.map)?;
        zakuro_gpu::Gpu::new().load_state(&saved.gpu)?;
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
        crate::services::cam::capturing(self);
        crate::services::mic::sampling(self);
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
        let mut overwrote: std::collections::HashMap<String, BTreeMap<u32, Overwrote>> = console.enhancements.into_iter().collect();
        for cheat in self.cheats.iter_mut().filter(|cheat| cheat.builtin) {
            cheat.overwrote = overwrote.remove(&cheat.name).unwrap_or_default();
        }
        self.showing = [None, None, None];
        self.pacing = Pacing::default();
        self.prefetch_aborts.clear();
        self.undefined_seen.clear();
        Ok(())
    }
}

fn copied(memory: &[u8]) -> Vec<u8> {
    const PART: usize = 32 << 20;
    let mut copy = vec![0; memory.len()];
    std::thread::scope(|scope| {
        let mut parts = copy.chunks_mut(PART).zip(memory.chunks(PART));
        let own = parts.next();
        for (into, from) in parts {
            scope.spawn(move || into.copy_from_slice(from));
        }
        if let Some((into, from)) = own {
            into.copy_from_slice(from);
        }
    });
    copy
}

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

fn section(out: &mut Vec<u8>, bytes: &[u8]) {
    let compressed = lz4_flex::compress_prepend_size(bytes);
    out.extend_from_slice(&(compressed.len() as u64).to_le_bytes());
    out.extend_from_slice(&compressed);
}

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

    fn section(&mut self, most: usize) -> Result<Vec<u8>, String> {
        let length = self.u64()?;
        let compressed = self.take(usize::try_from(length).map_err(|_| "a part of the state is too long")?)?;
        if compressed.first_chunk().is_none_or(|size| u32::from_le_bytes(*size) as usize > most) {
            return Err("a part of the state is not the size it can have".into());
        }
        lz4_flex::decompress_size_prepended(compressed).map_err(|error| format!("a part of the state is damaged, {error}"))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use crate::kernel::sync::ResetType;
    use crate::memory::{MemoryRegion, MemoryState, Permission};
    use crate::services::tests::system_with_thread;

    pub(crate) fn ones<T: serde::de::DeserializeOwned>() -> T {
        postcard::take_from_bytes(&[1; 1 << 16]).unwrap().0
    }

    fn filled() -> crate::System {
        use crate::kernel::object::KObject;
        use crate::services::fs::{FileBacking, OpenArchive, OpenFile};
        let (mut system, _) = system_with_thread();
        let page = system.memory.phys.allocate(MemoryRegion::Application, 0x2000).unwrap();
        system.memory.map(0x0800_0000, page.addr, 0x2000, Permission::RW, MemoryState::Private);
        system.cpu.regs = std::array::from_fn(|i| 100 + i as u32);
        let kernel = &mut system.kernel;
        kernel.threads.push(ones());
        for object in [
            KObject::Event(ones()),
            KObject::Mutex(ones()),
            KObject::Semaphore(ones()),
            KObject::Timer(ones()),
            KObject::AddressArbiter(ones()),
            KObject::SharedMemory(ones()),
            KObject::ClientSession(ones()),
            KObject::ClientPort(ones()),
            KObject::Process,
            KObject::ResourceLimit,
        ] {
            kernel.objects.insert(object);
        }
        (kernel.timers, kernel.pulsed) = ones();
        let s = &mut system.services;
        (s.srv, s.apt, s.gsp, s.hid, s.ir, s.ir_rst, s.y2r, s.nfc, s.cecd, s.boss, s.cam, s.mic, s.uds, s.dlp, s.unimplemented, s.dlp_client) = ones();
        s.dsp.fill_first();
        s.fs.archives.insert(2, OpenArchive { id: 3, ncch_path: ones(), host: None });
        s.fs.directories = ones();
        (s.fs.next_archive, s.fs.next_file, s.fs.next_directory, s.fs.priority, s.fs.busy_until) = (4, 5, 6, 7, [8, 9]);
        s.fs.files.insert(1, OpenFile { path: "exefs:/.code".into(), backing: FileBacking::Memory(vec![1, 2, 3].into()) });
        system.cro = ones();
        system.gpu.write_external(0x10, 7);
        let mut cheat = crate::cheats::Cheat::new("60 FPS", Vec::new(), Vec::new());
        cheat.builtin = true;
        cheat.overwrote = ones();
        system.cheats = vec![cheat];
        (system.debug_output, system.fatal_errors, system.lcd_force_black) = ones();
        (system.frames, system.boot_clock, system.next_frame_boundary, system.next_audio_frame, system.next_preempt) = (10, 11, 12, 13, 14);
        (system.history_index, system.interpreted_instructions, system.recompiled_instructions) = (15, 16, 17);
        system
    }

    const RELEASED: [(&str, &str); 2] = [("0.6.1 to 0.8.3", include_str!("released/0.6.1.hex")), ("0.9.0 and later", include_str!("released/0.9.0.hex"))];

    fn released(hex: &str) -> Vec<u8> {
        let digits: Vec<u8> = hex.bytes().filter(u8::is_ascii_hexdigit).collect();
        let packed: Vec<u8> = digits.chunks(2).map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap()).collect();
        lz4_flex::decompress_size_prepended(&packed).unwrap()
    }

    fn state_of(system: &crate::System, console: &[u8]) -> Vec<u8> {
        let phys = &system.memory.phys;
        super::state_file(system.kernel.program_id, console, [&phys.fcram, &phys.vram, &phys.dsp_ram, &phys.axi_wram])
    }

    #[test]
    fn what_a_state_holds_changes_only_with_its_version() {
        assert_eq!(super::VERSION, "0.2.32+mic1");
        let written = filled().write_console_as_is().unwrap();
        assert!(written == released(RELEASED[1].1), "the layout of a state changed: bump VERSION and keep reading the released ones");
    }

    #[test]
    fn states_of_released_versions_load_as_they_were() {
        for (version, hex) in RELEASED {
            let console = released(hex);
            let (mut system, _) = system_with_thread();
            system.cheats = std::mem::take(&mut filled().cheats);
            let state = state_of(&system, &console);
            system.load_state(&state).unwrap_or_else(|error| panic!("{version}: {error}"));
            assert!(system.write_console_as_is().unwrap().starts_with(&console), "{version} was misread");
        }
    }

    #[test]
    fn a_state_of_another_layout_is_refused_in_plain_words() {
        let source = filled();
        let console = released(RELEASED[1].1);
        let services = postcard::to_allocvec(&source.services).unwrap();
        let last = postcard::to_allocvec(&source.services.unimplemented).unwrap().len();
        let at = console.windows(services.len()).position(|window| window == services).unwrap() + services.len() - last;
        for client in [&source.services.dlp_client, &crate::services::ServiceState::default().dlp_client] {
            let mut other = console.clone();
            other.splice(at..at, postcard::to_allocvec(client).unwrap());
            let (mut system, _) = system_with_thread();
            let state = state_of(&system, &other);
            refused(&mut system, &state, super::OTHER_LAYOUT, "another layout");
        }
    }

    fn busy() -> crate::System {
        use crate::services::fs::{FileBacking, OpenFile};
        let (mut system, _) = system_with_thread();
        for i in 0..32u32 {
            let page = system.memory.phys.allocate(MemoryRegion::Application, 0x18_0000).unwrap();
            system.memory.map(0x0800_0000 + i * 0x80_0000, page.addr, 0x18_0000, Permission::RW, MemoryState::Private);
        }
        let backing = FileBacking::Memory((0..4 << 20).map(|i: u32| (i * 7) as u8).collect());
        system.services.fs.files.insert(1, OpenFile { path: "exefs:/.code".into(), backing });
        system.services.dsp.fill_busy();
        system.services.apt.capture_info = vec![9; 0x4000];
        system.cro.modules = (0..20)
            .map(|m| crate::cro::Module {
                name: format!("module{m}"),
                base: m << 20,
                size: 1 << 20,
                exports: [("an_exported_symbol".to_string(), 4)].into(),
                indexed_exports: (0..2000).collect(),
                segments: vec![0; 4],
                auto_link: true,
            })
            .collect();
        system.boot_clock = 1;
        system.debug_output = "a line the game printed\n".repeat(2000);
        system
    }

    #[test]
    #[ignore]
    fn write_bench() {
        use std::time::Instant;
        let mut system = busy();
        fn best<T>(mut work: impl FnMut() -> T) -> (f64, T) {
            let mut best = f64::MAX;
            let mut out = None;
            for _ in 0..30 {
                let start = Instant::now();
                let value = std::hint::black_box(work());
                best = best.min(start.elapsed().as_secs_f64() * 1000.0);
                out = Some(value);
            }
            (best, out.unwrap())
        }
        macro_rules! part {
            ($name:literal, $value:expr) => {
                let (ms, bytes) = best(|| postcard::to_allocvec($value).unwrap());
                println!("{:12} {ms:7.3} ms {:9} bytes", $name, bytes.len());
            };
        }
        part!("cpu", &system.cpu);
        part!("kernel", &system.kernel);
        part!("dsp", &system.services.dsp);
        part!("services", &system.services);
        part!("cro", &system.cro);
        let (images, layers) = super::images(&system);
        let (ms, bytes) = best(|| {
            let files: Vec<_> = system.services.fs.files.iter().map(|(&h, f)| (h, f.save((&images, &layers)).unwrap())).collect();
            postcard::to_allocvec(&files).unwrap()
        });
        println!("{:12} {ms:7.3} ms {:9} bytes", "files", bytes.len());
        let (ms, bytes) = best(|| postcard::to_allocvec(&system.gpu.save_state()).unwrap());
        println!("{:12} {ms:7.3} ms {:9} bytes", "gpu", bytes.len());
        let (ms, bytes) = best(|| system.memory.write_map(Vec::new()).unwrap());
        println!("{:12} {ms:7.3} ms {:9} bytes", "map", bytes.len());
        let (ms, bytes) = best(|| system.write_console_as_is().unwrap());
        println!("{:12} {ms:7.3} ms {:9} bytes", "all", bytes.len());
        if let Ok(path) = std::env::var("STATE_OUT") {
            std::fs::write(path, bytes).unwrap();
        }
    }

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

    #[test]
    fn a_state_packed_later_is_of_the_moment_it_was_asked_for() {
        let mut system = busy();
        for at in (0..system.memory.phys.fcram.len()).step_by(0x10_0001) {
            system.memory.phys.fcram[at] = at as u8 | 1;
        }
        system.memory.phys.vram[5] = 5;
        system.cpu.regs[3] = 7;
        system.frames = 600;
        let at_once = system.save_state().unwrap();
        let pack = system.save_state_later().unwrap();
        system.memory.phys.fcram.fill(9);
        system.memory.phys.vram.fill(9);
        system.cpu.regs[3] = 9;
        system.frames = 900;
        let later = std::thread::spawn(pack).join().unwrap();
        assert!(later == at_once);
        system.load_state(&later).unwrap();
        assert_eq!((system.cpu.regs[3], system.frames, system.memory.phys.vram[5]), (7, 600, 5));
        assert_eq!(system.memory.phys.fcram[0x10_0001], 1);
    }

    #[test]
    #[ignore]
    fn pack_bench() {
        use std::time::Instant;
        let mut memory = vec![0u8; 135 << 20];
        let third = memory.len() / 3;
        let mut seed = 1u64;
        for (i, word) in memory[third..].chunks_exact_mut(8).enumerate() {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let value = if i * 8 < third { (i as u64 / 6) & 0xFFFF_00FF } else { seed ^ seed >> 29 };
            word.copy_from_slice(&value.to_le_bytes());
        }
        let time = |name: &str, work: &dyn Fn() -> Vec<u8>| {
            let mut best = f64::MAX;
            let mut size = 0;
            for _ in 0..8 {
                let start = Instant::now();
                size = std::hint::black_box(work()).len();
                best = best.min(start.elapsed().as_secs_f64() * 1000.0);
            }
            println!("{name:10} {best:7.1} ms {size:10} bytes");
        };
        time("to_vec", &|| memory.to_vec());
        time("copied", &|| super::copied(&memory));
        time("lz4", &|| lz4_flex::compress_prepend_size(&memory));
        let packed = lz4_flex::compress_prepend_size(&memory);
        time("unpack", &|| lz4_flex::decompress_size_prepended(&packed).unwrap());
        assert!(lz4_flex::decompress_size_prepended(&packed).unwrap() == memory);
    }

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

    fn play(system: &mut crate::System, frames: std::ops::Range<u32>) {
        for frame in frames {
            system.advance_frame(crate::clip::tests::input(frame)).unwrap();
        }
    }

    #[test]
    fn a_state_resumes_in_a_fresh_console() {
        use crate::clip::tests::{everything, game};
        let (mut old, _) = game("resume");
        play(&mut old, 0..60);
        old.gpu.write_external(0x10, 7);
        let state = old.save_state().unwrap();
        let saved = (everything(&old), old.memory.write_map(Vec::new()).unwrap(), postcard::to_allocvec(&old.gpu.save_state()).unwrap());
        drop(old);

        let (mut new, data) = game("resume");
        assert_ne!(everything(&new), saved.0);
        new.read_state(&state, None).unwrap();
        assert!(saved == (everything(&new), new.memory.write_map(Vec::new()).unwrap(), postcard::to_allocvec(&new.gpu.save_state()).unwrap()));
        play(&mut new, 60..70);
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn a_state_with_a_path_outside_the_saves_is_refused() {
        use crate::clip::tests::game;
        use crate::services::fs::{FileBacking, OpenArchive};
        use crate::services::host_archive::HostArchive;
        let (mut source, data) = game("outside");
        let user = data.join("user");
        let good = source.write_state().unwrap();
        let outside = [data.join("elsewhere"), user.join("savedata/../../elsewhere"), user.clone()];
        for path in &outside {
            let (mut source, _) = game("outside");
            source.services.fs.files.get_mut(&1).unwrap().backing = FileBacking::Host(path.clone());
            let as_file = source.write_state().unwrap();
            let (mut source, _) = game("outside");
            source.services.fs.archives.insert(1, OpenArchive { id: 4, ncch_path: None, host: Some(HostArchive::at(path)) });
            let as_archive = source.write_state().unwrap();
            let (mut target, _) = game("outside");
            refused(&mut target, &as_file, "outside this game's save data", "a file");
            refused(&mut target, &as_archive, "outside this game's save data", "an archive");
        }
        let (mut target, _) = game("outside");
        target.read_state(&good, None).unwrap();
        let _ = std::fs::remove_dir_all(data);
    }

    fn refused(target: &mut crate::System, state: &[u8], why: &str, what: &str) {
        let before = target.write_state().unwrap();
        let error = target.read_state(state, None).expect_err(what);
        assert!(error.contains(why), "{what}: {error}");
        assert!(target.write_state().unwrap() == before, "{what} changed the console");
    }

    #[test]
    fn a_damaged_state_changes_nothing() {
        use crate::clip::tests::game;
        let (mut source, data) = game("damaged");
        play(&mut source, 0..30);
        let state = source.save_state().unwrap();
        let at = super::MAGIC.len() + 4 + super::VERSION.len() + 8;
        let mut reader = super::Reader(&state[at..]);
        let console = reader.section(super::MOST_STATE).unwrap();
        let damaged = |part: &[u8], other: Vec<u8>| {
            let found = console.windows(part.len()).position(|window| window == part).unwrap();
            let mut console = console.clone();
            console.splice(found..found + part.len(), other);
            let mut out = state[..at].to_vec();
            super::section(&mut out, &console);
            out.extend_from_slice(reader.0);
            out
        };
        let map = source.memory.write_map(Vec::new()).unwrap();
        let pages = source.memory.phys.allocation().0.len();
        let past = (Vec::<u8>::new(), vec![(u32::MAX, u32::MAX, u32::MAX)], vec![false; pages], [(0u32, 0u32); 3]);
        let bad_map = damaged(&map, postcard::to_allocvec(&past).unwrap());
        let gpu = postcard::to_allocvec(&source.gpu.save_state()).unwrap();
        let (mut registers, rest) = postcard::take_from_bytes::<Vec<u32>>(&gpu).unwrap();
        registers.pop();
        let mut short = postcard::to_allocvec(&registers).unwrap();
        short.extend_from_slice(rest);
        let bad_gpu = damaged(&gpu, short);

        play(&mut source, 30..90);
        for length in [0, 5, at, state.len() / 2, state.len() - 1] {
            refused(&mut source, &state[..length], "", &format!("a state cut at {length}"));
        }
        refused(&mut source, &bad_map, "past the memory map", "a page past the map");
        refused(&mut source, &bad_gpu, "registers do not fit", "a GPU register short");
        source.read_state(&state, None).unwrap();
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn a_state_of_another_program_changes_nothing() {
        use crate::clip::tests::game;
        let (mut system, data) = game("program");
        let state = system.save_state().unwrap();
        play(&mut system, 0..30);
        system.kernel.program_id += 1;
        refused(&mut system, &state, "another game", "another program's state");
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    #[ignore]
    fn resume_bench() {
        use std::time::Instant;
        let (mut system, data) = crate::clip::tests::game("bench");
        play(&mut system, 0..30);
        let spread = |mut ms: Vec<f64>| {
            ms.sort_by(f64::total_cmp);
            format!("median {:.1} ms, {:.1} to {:.1} ms", ms[2], ms[0], ms[4])
        };
        for noisy in [false, true] {
            if noisy {
                let mut x = 0x9E37_79B9_7F4A_7C15u64;
                let half = system.memory.phys.fcram.len() / 2;
                for chunk in system.memory.phys.fcram[half..].chunks_exact_mut(8) {
                    x ^= x << 13;
                    x ^= x >> 7;
                    x ^= x << 17;
                    chunk.copy_from_slice(&x.to_le_bytes());
                }
            }
            let (mut saves, mut loads, mut size) = (Vec::new(), Vec::new(), 0);
            for _ in 0..5 {
                let start = Instant::now();
                let state = system.save_state().unwrap();
                saves.push(start.elapsed().as_secs_f64() * 1000.0);
                size = state.len();
                let start = Instant::now();
                system.read_state(&state, None).unwrap();
                loads.push(start.elapsed().as_secs_f64() * 1000.0);
            }
            let what = if noisy { "half of FCRAM noise" } else { "nearly empty" };
            println!("{what}: {size} bytes; save {}; load {}", spread(saves), spread(loads));
            let state = system.save_state().unwrap();
            drop(system);
            let loads = (0..5).map(|_| {
                let (mut fresh, _) = crate::clip::tests::game("bench");
                let start = Instant::now();
                fresh.read_state(&state, None).unwrap();
                start.elapsed().as_secs_f64() * 1000.0
            });
            println!("{what}: bytes; save n/a; load into a fresh console {}", spread(loads.collect()));
            system = crate::clip::tests::game("bench").0;
            system.read_state(&state, None).unwrap();
        }
        let _ = std::fs::remove_dir_all(data);
    }
}
