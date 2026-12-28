mod bits;

use std::io::{Read, Write};

use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use zakuro_cpu::Cpu;
use zakuro_gpu::Gpu;

use crate::cro::CroManager;
use crate::kernel::Kernel;
use crate::memory::Layout;
use crate::services::uds::Activity;
use crate::services::{self, ServiceState};
use crate::{dual, System};
use bits::Bits;

const MAGIC: &[u8; 8] = b"PNSTATE\n";
const FORMAT: u32 = 1;
// Change this, and only then, when a type a state holds changes: states of another layout must be refused
const LAYOUT: &str = "0.7.1";
const PAGE: usize = zakuro_common::memory_map::PAGE_SIZE as usize;
const BLOCK_PAGES: usize = 256;

#[derive(Serialize, Deserialize)]
struct Clock {
    frames: u64,
    boot_clock: u64,
    next_frame_boundary: u64,
    frame_cycles: u64,
    frame_began: u64,
    next_audio_frame: u64,
    next_preempt: u64,
    core1_cycles: u64,
    core2_cycles: u64,
    lcd_force_black: bool,
    screen_buffers: Vec<u32>,
    flushed: Vec<(u32, u32)>,
}

#[derive(Serialize)]
struct Saving<'a> {
    clock: Clock,
    cpu: &'a Cpu,
    memory: Layout,
    kernel: &'a Kernel,
    services: &'a ServiceState,
    cro: &'a CroManager,
    gpu: &'a Gpu,
}

#[derive(Deserialize)]
struct Loading {
    clock: Clock,
    cpu: Box<Cpu>,
    memory: Layout,
    kernel: Kernel,
    services: ServiceState,
    cro: CroManager,
    gpu: Gpu,
}

fn zeros(page: &[u8]) -> bool {
    page.chunks(64).all(|chunk| chunk.iter().fold(0, |any, &byte| any | byte) == 0)
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, len: usize) -> Result<&'a [u8], String> {
        if self.0.len() < len {
            return Err(DAMAGED.into());
        }
        let (taken, rest) = self.0.split_at(len);
        self.0 = rest;
        Ok(taken)
    }

    fn u32(&mut self) -> Result<u32, String> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }

    fn u64(&mut self) -> Result<u64, String> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
}

const DAMAGED: &str = "The state is damaged";

impl System {
    pub fn state_refused(&self) -> Option<&'static str> {
        if dual::enabled(1) || dual::enabled(2) {
            return Some("Not with the second or third core on");
        }
        if !matches!(services::uds::activity(self), Activity::Off | Activity::Idle) || services::dlp::busy(self) {
            return Some("Not during wireless play");
        }
        if self.services.apt.library_applet.is_some() || self.services.apt.keyboard.is_some() {
            return Some("Not while a keyboard or applet is open");
        }
        // a state made or loaded now would cut the save being written in two
        if self.game_saving {
            return Some("The game is saving, try again in a moment");
        }
        None
    }

    pub fn save_state(&mut self) -> Result<Vec<u8>, String> {
        if let Some(refused) = self.state_refused() {
            return Err(refused.into());
        }
        self.wait_gpu();
        services::dsp::collect(self);
        self.gpu_work(&[], |gpu, _, guest| gpu.write_back_all(guest));
        self.wait_gpu_idle();

        let mut out = MAGIC.to_vec();
        out.extend(FORMAT.to_le_bytes());
        out.extend((LAYOUT.len() as u32).to_le_bytes());
        out.extend(LAYOUT.as_bytes());
        out.extend(self.kernel.program_id.to_le_bytes());
        for (_, store) in self.memory.phys.stores() {
            out.extend((store.len() as u32).to_le_bytes());
        }
        let clock = Clock {
            frames: self.frames,
            boot_clock: self.boot_clock,
            next_frame_boundary: self.next_frame_boundary,
            frame_cycles: self.frame_cycles,
            frame_began: self.frame_began,
            next_audio_frame: self.next_audio_frame,
            next_preempt: self.next_preempt,
            core1_cycles: self.core1_cycles,
            core2_cycles: self.core2_cycles,
            lcd_force_black: self.lcd_force_black,
            screen_buffers: self.screen_buffers.clone(),
            flushed: self.flushed.clone(),
        };
        let saving = Saving { clock, cpu: &self.cpu, memory: self.memory.layout(), kernel: &self.kernel, services: &self.services, cro: &self.cro, gpu: &self.gpu };
        let length = out.len();
        out.extend(0u64.to_le_bytes());
        saving.serialize(Bits(&mut serde_json::Serializer::new(&mut out))).map_err(|error| format!("The state could not be made, {error}"))?;
        let json = (out.len() - length - 8) as u64;
        out[length..length + 8].copy_from_slice(&json.to_le_bytes());

        let stores: Vec<&[u8]> = self.memory.phys.stores().into_iter().map(|(_, store)| &**store).collect();
        let mut blocks = Vec::new();
        for (index, store) in stores.iter().enumerate() {
            let used: Vec<bool> = store.par_chunks(PAGE).map(|page| !zeros(page)).collect();
            let mut page = 0;
            while page < used.len() {
                if !used[page] {
                    page += 1;
                    continue;
                }
                let run = used[page..].iter().take(BLOCK_PAGES).take_while(|&&used| used).count();
                blocks.push((index, page, run));
                page += run;
            }
        }
        let packed: Vec<Vec<u8>> = blocks
            .par_iter()
            .map(|&(index, first, pages)| {
                let mut encoder = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::fast());
                let _ = encoder.write_all(&stores[index][first * PAGE..(first + pages) * PAGE]);
                encoder.finish().unwrap_or_default()
            })
            .collect();
        out.extend((blocks.len() as u32).to_le_bytes());
        for (&(index, first, pages), packed) in blocks.iter().zip(&packed) {
            for value in [index as u32, first as u32, pages as u32, packed.len() as u32] {
                out.extend(value.to_le_bytes());
            }
            out.extend(packed);
        }
        Ok(out)
    }

    pub fn load_state(&mut self, state: &[u8]) -> Result<(), String> {
        if let Some(refused) = self.state_refused() {
            return Err(refused.into());
        }
        let mut reader = Reader(state);
        if reader.take(MAGIC.len()).ok() != Some(MAGIC.as_slice()) {
            return Err("Not a save state".into());
        }
        if reader.u32()? != FORMAT {
            return Err("It was made by another version of Zakuroishi".into());
        }
        let len = reader.u32()? as usize;
        if reader.take(len)?.split(|&byte| byte == b' ').next() != Some(LAYOUT.as_bytes()) {
            return Err("It was made by another version of Zakuroishi".into());
        }
        if reader.u64()? != self.kernel.program_id {
            return Err("A state of another game".into());
        }
        let sizes: Vec<usize> = self.memory.phys.stores().into_iter().map(|(_, store)| store.len()).collect();
        for size in &sizes {
            if reader.u32()? as usize != *size {
                return Err("A state of another console model".into());
            }
        }
        let len = reader.u64()? as usize;
        let json = reader.take(len)?;
        let mut deserializer = serde_json::Deserializer::from_slice(json);
        let loading = Loading::deserialize(Bits(&mut deserializer)).map_err(|error| {
            log::warn!("state: {error}");
            DAMAGED.to_owned()
        })?;
        let mut blocks = Vec::new();
        for _ in 0..reader.u32()? {
            let (index, first, pages, len) = (reader.u32()? as usize, reader.u32()? as usize, reader.u32()? as usize, reader.u32()? as usize);
            if sizes.get(index).is_none_or(|&size| (first + pages) * PAGE > size) {
                return Err(DAMAGED.into());
            }
            blocks.push((index, first, pages, reader.take(len)?));
        }
        let unpacked: Vec<Option<Vec<u8>>> = blocks
            .par_iter()
            .map(|&(_, _, pages, packed)| {
                let mut bytes = Vec::with_capacity(pages * PAGE);
                flate2::read::DeflateDecoder::new(packed).read_to_end(&mut bytes).ok()?;
                (bytes.len() == pages * PAGE).then_some(bytes)
            })
            .collect();
        if unpacked.iter().any(Option::is_none) {
            return Err(DAMAGED.into());
        }

        self.wait_gpu();
        services::dsp::collect(self);
        let Loading { clock, cpu, memory, kernel, mut services, cro, mut gpu } = loading;
        self.memory.set_layout(memory)?;
        let ranges: Vec<(u32, u32)> = self.memory.phys.stores().into_iter().map(|(paddr, store)| (paddr, store.len() as u32)).collect();
        for (paddr, len) in ranges {
            self.memory.phys.zero(paddr, len);
        }
        let stores = self.memory.phys.stores();
        for (&(index, first, _, _), bytes) in blocks.iter().zip(unpacked.into_iter().flatten()) {
            stores[index].1[first * PAGE..first * PAGE + bytes.len()].copy_from_slice(&bytes);
        }

        if let Some(library) = &self.recompiled {
            for (name, _) in &self.cro.placed {
                library.place(name, 0);
            }
            for (name, base) in &cro.placed {
                library.place(name, *base);
            }
            library.forget();
        }
        services.take_host(&mut self.services);
        gpu.take_host(&mut self.gpu);
        (self.cpu, self.kernel, self.services, self.cro, self.gpu) = (cpu, kernel, services, cro, gpu);
        self.gpu_work(&[], |gpu, _, guest| gpu.forget_memory(guest));
        self.wait_gpu_idle();

        self.frames = clock.frames;
        self.boot_clock = clock.boot_clock;
        self.next_frame_boundary = clock.next_frame_boundary;
        self.frame_cycles = clock.frame_cycles;
        self.frame_began = clock.frame_began;
        self.next_audio_frame = clock.next_audio_frame;
        self.next_preempt = clock.next_preempt;
        self.core1_cycles = clock.core1_cycles;
        self.core2_cycles = clock.core2_cycles;
        self.lcd_force_black = clock.lcd_force_black;
        self.screen_buffers = clock.screen_buffers;
        self.flushed = clock.flushed;
        (self.showing, self.panel) = ([None, None], (None, 0));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_state_is_saved_or_loaded_while_the_game_saves() {
        let (mut system, _) = crate::services::tests::system_with_thread();
        system.game_saving = true;
        let refused = Some("The game is saving, try again in a moment");
        assert_eq!(system.save_state().err().as_deref(), refused);
        assert_eq!(system.load_state(&[]).err().as_deref(), refused);
        system.game_saving = false;
        assert_eq!(system.state_refused(), None);
    }

    const RELEASED: &str = include_str!("state/released/0.9.0.hex");
    const PROGRAM: u64 = 0x0004_0000_0000_0001;
    const FILLED: std::ops::Range<u32> = 0x2000_0000..0x2000_3000;

    fn released() -> Vec<u8> {
        let digits: Vec<u8> = RELEASED.chars().filter_map(|digit| digit.to_digit(16)).map(|digit| digit as u8).collect();
        let packed: Vec<u8> = digits.chunks(2).map(|pair| pair[0] << 4 | pair[1]).collect();
        let mut state = Vec::new();
        flate2::read::DeflateDecoder::new(packed.as_slice()).read_to_end(&mut state).unwrap();
        state
    }

    fn stamped(state: &[u8], stamp: &str) -> Vec<u8> {
        let mut reader = Reader(state);
        let start = reader.take(MAGIC.len() + 4).unwrap();
        let len = reader.u32().unwrap() as usize;
        reader.take(len).unwrap();
        [start, &(stamp.len() as u32).to_le_bytes(), stamp.as_bytes(), reader.0].concat()
    }

    fn console(state: &[u8]) -> serde_json::Value {
        let state = stamped(state, "");
        let mut reader = Reader(&state);
        reader.take(MAGIC.len() + 4 + 4 + 8 + 4 * 4).unwrap();
        let len = reader.u64().unwrap() as usize;
        let mut console: serde_json::Value = serde_json::from_slice(reader.take(len).unwrap()).unwrap();
        zero_numbers(&mut console["gpu"]);
        console
    }

    fn zero_numbers(value: &mut serde_json::Value) {
        match value {
            serde_json::Value::Number(number) => *number = 0.into(),
            serde_json::Value::Array(values) => values.iter_mut().for_each(zero_numbers),
            serde_json::Value::Object(fields) => fields.values_mut().for_each(zero_numbers),
            _ => {}
        }
    }

    fn system_of_the_released_state() -> System {
        let (mut system, _) = crate::services::tests::system_with_thread();
        system.kernel.program_id = PROGRAM;
        system
    }

    #[test]
    fn a_released_state_loads_as_it_was() {
        let mut system = system_of_the_released_state();
        assert_eq!(system.load_state(&released()), Ok(()));
        assert_eq!(system.frames, 1234);
        let memory = system.memory.phys.host_slice_mut(FILLED.start, FILLED.len() as u32).unwrap();
        assert!(memory.iter().enumerate().all(|(at, &byte)| byte == (at / 7) as u8));
        let saved = system.save_state().unwrap();
        assert!(console(&saved) == console(&released()), "what a state holds changed, LAYOUT must change with it");
        assert_eq!(system.load_state(&saved), Ok(()));
    }

    #[test]
    fn a_state_of_another_layout_is_refused() {
        let mut system = system_of_the_released_state();
        for stamp in ["", "0.7", "0.7.10", "0.7.0 087366ac0c314e1e", "0.7.2 087366ac0c314e1e", " 0.7.1"] {
            let refused = Err("It was made by another version of Zakuroishi".to_owned());
            assert_eq!(system.load_state(&stamped(&released(), stamp)), refused, "{stamp:?}");
        }
        assert_eq!(system.frames, 0);
    }
}
