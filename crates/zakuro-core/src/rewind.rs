// no point is taken while a save is half written: loading it would cut that save in two

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use zakuro_gpu::raster::View;

use crate::clip::{Hashed, Moment, Record, OWN_VIEW};
use crate::services::hid::InputState;
use crate::services::host_archive;
use crate::System;

const SPACING: u64 = 5;
const MOST_SPACING: u64 = 15;
const SLOW_POINTS: u32 = 3;
const STEP: u64 = 3;
const BUDGET: usize = 256 << 20;
const PAGE: usize = 0x1000;
const TOGETHER: usize = 64;

struct Packed(Vec<(Vec<u32>, Vec<u8>)>);

impl Packed {
    fn new(pages: HashMap<u32, Box<[u8]>>) -> Packed {
        let mut pages = pages.into_iter();
        let mut parts = Vec::with_capacity(pages.len().div_ceil(TOGETHER));
        while pages.len() > 0 {
            let (mut at, mut raw) = (Vec::with_capacity(TOGETHER), Vec::with_capacity(TOGETHER * PAGE));
            for (page, bytes) in pages.by_ref().take(TOGETHER) {
                at.push(page);
                raw.extend_from_slice(&bytes);
            }
            let mut packed = lz4_flex::compress_prepend_size(&raw);
            packed.shrink_to_fit();
            parts.push((at, packed));
        }
        Packed(parts)
    }

    fn size(&self) -> usize {
        self.0.iter().map(|(pages, bytes)| pages.len() * 4 + bytes.len()).sum()
    }

    fn each(&self, mut put: impl FnMut(u32, &[u8])) {
        for (pages, bytes) in &self.0 {
            let raw = lz4_flex::decompress_size_prepended(bytes).expect("what Packed::new packed");
            pages.iter().zip(raw.chunks_exact(PAGE)).for_each(|(&page, bytes)| put(page, bytes));
        }
    }
}

type Kept = Result<Vec<(u32, Vec<u8>)>, String>;

fn kept_pieces(kept: &Kept) -> Result<impl Iterator<Item = (u32, Vec<u8>)> + '_, String> {
    let pieces = kept.as_ref().map_err(Clone::clone)?;
    Ok(pieces.iter().map(|(addr, packed)| (*addr, lz4_flex::decompress_size_prepended(packed).expect("what a point's thread packed"))))
}

struct Point {
    frame: u64,
    console: Vec<u8>,
    hash: Arc<OnceLock<u64>>,
    drawn: Arc<OnceLock<Kept>>,
    undo: Option<Arc<OnceLock<Packed>>>,
    input: Option<InputState>,
    view: View,
    saves: u64,
    odd: u64,
}

impl Point {
    fn size(&self) -> usize {
        let drawn = self.drawn.get().and_then(|drawn| drawn.as_ref().ok());
        self.console.len()
            + drawn.map_or(0, |drawn| drawn.iter().map(|(_, packed)| packed.len()).sum())
            + self.undo.as_ref().and_then(|undo| undo.get()).map_or(0, Packed::size)
    }
}

#[derive(Default)]
struct Cost {
    point: Duration,
    parts: [Duration; 3],
    state_parts: [Duration; 3],
    thread: Arc<AtomicU64>,
    first: Option<(Duration, usize)>,
    worst: Duration,
}

pub(crate) struct Rewind {
    seconds: u64,
    spacing: u64,
    points: VecDeque<Point>,
    hashed: Arc<Mutex<Hashed>>,
    hashing: Option<Arc<OnceLock<u64>>>,
    #[cfg(test)]
    late: Duration,
    #[cfg(test)]
    pretend: Option<zakuro_gpu::Drawn>,
    packing: Arc<AtomicUsize>,
    next: u64,
    saves: u64,
    odd: u64,
    refresh_rate: u32,
    records: VecDeque<(u64, Record)>,
    input: Option<InputState>,
    view: View,
    cost: Cost,
    usual: Option<Duration>,
    slow: u32,
}

pub(crate) const SAVING: &str = "the game is saving, try again in a moment";

pub(crate) struct Saving {
    writes: u64,
    left: u32,
}

impl Saving {
    pub(crate) fn new(writes: u64) -> Saving {
        Saving { writes, left: 0 }
    }

    fn look(&mut self, writes: u64, refresh_rate: u32, frame_ran: bool) -> bool {
        if self.writes != writes {
            (self.writes, self.left) = (writes, refresh_rate);
        } else if frame_ran {
            self.left = self.left.saturating_sub(1);
        }
        self.left > 0
    }
}

impl System {
    pub fn saving(&mut self) -> bool {
        self.save_window.look(host_archive::writes(), self.guest_refresh_rate, false)
    }

    pub(crate) fn saving_after_frame(&mut self) {
        self.save_window.look(host_archive::writes(), self.guest_refresh_rate, true);
    }

    pub fn start_rewind(&mut self, seconds: u32) -> Result<(), String> {
        self.discard_prediction()?;
        self.forget_points();
        self.save_window = Saving::new(host_archive::writes());
        self.rewind = Some(Box::new(Rewind {
            seconds: seconds.into(),
            spacing: SPACING,
            points: VecDeque::new(),
            hashed: Arc::default(),
            hashing: None,
            #[cfg(test)]
            late: Duration::ZERO,
            #[cfg(test)]
            pretend: None,
            usual: None,
            packing: Arc::default(),
            next: 0,
            saves: host_archive::writes(),
            odd: 0,
            refresh_rate: self.guest_refresh_rate,
            records: VecDeque::new(),
            input: None,
            view: OWN_VIEW,
            cost: Cost::default(),
            slow: 0,
        }));
        Ok(())
    }

    pub fn forget_points(&mut self) {
        if let Some(rewind) = &mut self.rewind {
            rewind.points.clear();
            rewind.records.clear();
            rewind.next = 0;
            self.memory.end_undo();
        }
    }

    pub(crate) fn before_rewindable(&mut self, input: InputState) {
        let odd = self.moment_ends();
        let Some(rewind) = &mut self.rewind else { return };
        if rewind.refresh_rate != self.guest_refresh_rate || self.room.is_some() {
            rewind.refresh_rate = self.guest_refresh_rate;
            self.forget_points();
            if self.room.is_some() {
                return;
            }
        }
        let Some(mut rewind) = self.rewind.take() else { return };
        let saving = self.saving();
        rewind.saves = host_archive::writes();
        rewind.odd += u64::from(odd);
        self.make_room(&mut rewind);
        if self.frames >= rewind.next && !saving {
            if let Err(error) = self.take_point(&mut rewind) {
                log::warn!("rewind: no point taken, {error}");
                rewind.points.clear();
                self.memory.end_undo();
            }
            rewind.next = self.frames + rewind.spacing * u64::from(rewind.refresh_rate);
        }
        if rewind.input != Some(input) {
            rewind.input = Some(input);
            rewind.records.push_back((self.frames, Record::Input(input, input.motion)));
        }
        let view = zakuro_gpu::raster::view();
        if rewind.view != view {
            rewind.view = view;
            rewind.records.push_back((self.frames, Record::View(view.0, view.1)));
        }
        let oldest = rewind.points.front().map_or(u64::MAX, |point| point.frame);
        while rewind.records.front().is_some_and(|&(frame, _)| frame < oldest) {
            rewind.records.pop_front();
        }
        self.rewind = Some(rewind);
    }

    pub(crate) fn after_rewindable(&mut self, took: Duration) {
        let pages = self.memory.undo_size() / PAGE;
        let Some(rewind) = self.rewind.as_mut().filter(|rewind| !rewind.points.is_empty()) else { return };
        rewind.frame_took(took, pages);
    }

    fn make_room(&mut self, rewind: &mut Rewind) {
        let reach = rewind.seconds * u64::from(rewind.refresh_rate);
        while rewind.points.get(1).is_some_and(|point| self.frames - point.frame >= reach) {
            rewind.points.pop_front();
        }
        while !rewind.points.is_empty() && self.held(rewind) > BUDGET {
            rewind.points.pop_front();
            if rewind.points.is_empty() {
                self.memory.end_undo();
            }
        }
    }

    fn held(&self, rewind: &Rewind) -> usize {
        self.memory.undo_size() * 2 + rewind.packing.load(Ordering::Acquire) + rewind.points.iter().map(Point::size).sum::<usize>()
    }

    fn take_point(&mut self, rewind: &mut Rewind) -> Result<(), String> {
        let start = Instant::now();
        self.forget_loops();
        let later = self.write_back_gpu_later();
        #[cfg(test)]
        let later = rewind.pretend.take().or(later);
        let readback = start.elapsed();
        let console = self.write_console_as_is()?;
        let written = start.elapsed() - readback;
        let state_parts = self.state_parts;
        self.make_room(rewind);
        let pages = self.memory.next_undo();
        let changed = pages.len();
        let hashing = Instant::now();
        let buffer = rewind.hashed.clone();
        if let Some(before) = &rewind.hashing {
            before.wait();
        }
        self.copy_hashed(&mut buffer.lock().expect("the thread before does not panic"));
        let hashed = hashing.elapsed();
        let last = rewind.points.back_mut().map(|last| {
            let (undo, size) = (Arc::new(OnceLock::new()), changed * PAGE * 2);
            last.undo = Some(undo.clone());
            rewind.packing.fetch_add(size, Ordering::AcqRel);
            (undo, size)
        });
        let (hash, packing) = (Arc::new(OnceLock::new()), rewind.packing.clone());
        let (drawn, spent) = (Arc::new(OnceLock::new()), Arc::new(AtomicU64::new(0)));
        let size = last.as_ref().map_or(0, |last| last.1);
        let work = {
            let (hash, drawn, spent) = (hash.clone(), drawn.clone(), spent.clone());
            #[cfg(test)]
            let late = std::mem::take(&mut rewind.late);
            move || {
                #[cfg(test)]
                std::thread::sleep(late);
                let start = Instant::now();
                let _ = hash.set(buffer.lock().expect("only copied into").hash());
                let kept = later.map_or(Ok(Vec::new()), |later| later()).map(|pieces| {
                    pieces.into_iter().map(|(addr, bytes)| (addr, lz4_flex::compress_prepend_size(&bytes))).collect()
                });
                if let Err(error) = &kept {
                    log::error!("rewind: what the GPU drew for a point was lost, {error}");
                }
                let _ = drawn.set(kept);
                if let Some((undo, size)) = last {
                    let _ = undo.set(Packed::new(pages));
                    packing.fetch_sub(size, Ordering::AcqRel);
                }
                spent.store(start.elapsed().as_micros() as u64, Ordering::Release);
            }
        };
        if let Err(error) = std::thread::Builder::new().name("rewind".into()).spawn(work) {
            rewind.packing.fetch_sub(size, Ordering::AcqRel);
            return Err(error.to_string());
        }
        rewind.hashing = Some(hash.clone());
        rewind.records.push_back((self.frames, Record::Point(0)));
        rewind.points.push_back(Point { frame: self.frames, console, hash, drawn, undo: None, input: rewind.input, view: rewind.view, saves: rewind.saves, odd: rewind.odd });
        let before = std::mem::replace(&mut rewind.cost, Cost { point: start.elapsed(), parts: [readback, written, hashed], state_parts, thread: spent, ..Cost::default() });
        if let Some((first, pages)) = before.first {
            let [readback, written, hashed] = before.parts.map(|part| part.as_secs_f64() * 1000.0);
            let [services, files, map] = before.state_parts.map(|part| part.as_secs_f64() * 1000.0);
            log::info!(
                "rewind: the last point took {:.1} ms (readback {readback:.1}, state {written:.1} of which services {services:.1}, files {files:.1}, map {map:.1}, hash copy {hashed:.1}) and {:.1} ms on its thread, the frame after it {:.1} ms with {pages} pages copied, the worst frame until now {:.1} ms, {changed} pages in all, {} points, {} MB, {} s apart",
                before.point.as_secs_f64() * 1000.0,
                before.thread.load(Ordering::Acquire) as f64 / 1000.0,
                first.as_secs_f64() * 1000.0,
                before.worst.as_secs_f64() * 1000.0,
                rewind.points.len(),
                self.held(rewind) >> 20,
                rewind.spacing,
            );
        }
        Ok(())
    }

    pub fn rewind(&mut self) -> Result<f32, String> {
        self.rewind_by(STEP as u32)
    }

    pub fn rewind_by(&mut self, seconds: u32) -> Result<f32, String> {
        if self.clip.is_some() {
            return Err("a clip is being recorded or played".into());
        }
        if self.room.is_some() {
            return Err("leave the room first".into());
        }
        let Some(mut rewind) = self.rewind.take() else { return Err("Rewind is off".into()) };
        let result = self.rewind_to(&mut rewind, seconds);
        self.rewind = Some(rewind);
        result
    }

    fn rewind_to(&mut self, rewind: &mut Rewind, seconds: u32) -> Result<f32, String> {
        rewind.saves = host_archive::writes();
        if self.saving() {
            return Err(SAVING.into());
        }
        let now = self.frames;
        let index = rewind.points.iter().rposition(|point| now - point.frame >= u64::from(seconds) * u64::from(rewind.refresh_rate)).unwrap_or(0);
        match rewind.points.get(index) {
            None => return Err("there is nothing to go back to yet".into()),
            Some(point) if point.frame == now => return Err("this is as far back as it goes".into()),
            _ => {}
        }
        let drawn = rewind.points[index].drawn.clone();
        if drawn.wait().is_err() {
            rewind.points.clear();
            rewind.records.clear();
            rewind.next = 0;
            self.memory.end_undo();
            return Err("that moment could not be kept, try again in a few seconds".into());
        }
        self.memory.undo();
        while rewind.points.len() > index + 1 {
            rewind.points.pop_back();
            let undo = rewind.points.back().and_then(|point| point.undo.as_ref()).expect("only the newest point has none");
            undo.wait().each(|page, bytes| self.memory.put_page(page, bytes));
        }
        let point = rewind.points.back_mut().expect("index is in it");
        point.undo = None;
        if let Err(error) = self.put_console(&point.console) {
            self.broke = true;
            return Err(error);
        }
        self.services.dsp.output.clear();
        self.memory.next_undo();
        kept_pieces(drawn.wait())?.for_each(|(addr, bytes)| self.memory.put_page(addr, &bytes));
        let (frame, input) = (point.frame, point.input);
        (rewind.input, rewind.view) = (input, point.view);
        rewind.next = frame + rewind.spacing * u64::from(rewind.refresh_rate);
        rewind.cost = Cost::default();
        rewind.records.truncate(rewind.record_of(frame) + 1);
        Ok((now - frame) as f32 / rewind.refresh_rate as f32)
    }

    pub fn last_moments(&mut self, path: &Path, mods: &str) -> Result<(f32, impl FnOnce() -> Result<PathBuf, String> + Send + 'static), String> {
        if self.clip.is_some() {
            return Err("a clip is being recorded or played".into());
        }
        let now = self.frames;
        let head = self.clip_head(mods, 0);
        let Some(rewind) = &mut self.rewind else { return Err("Rewind is off".into()) };
        rewind.saves = host_archive::writes();
        let first = rewind.points.iter().position(|point| point.saves == rewind.saves && point.odd == rewind.odd && point.frame < now);
        let Some(first) = first else {
            return Err("there is nothing yet since the game last saved or used what a clip cannot have, try again in a few seconds".into());
        };
        let saves = crate::clip::read_saves(&self.services.fs.user_dir)?;
        let phys = &self.memory.phys;
        let mut memories = [&phys.fcram, &phys.vram, &phys.dsp_ram, &phys.axi_wram].map(|memory| memory.to_vec());
        self.memory.each_undo(|page, bytes| crate::memory::put_in(&mut memories, page, bytes));
        let undo: Vec<_> = rewind.points.range(first..).rev().filter_map(|point| point.undo.clone()).collect();
        let hashes: Vec<_> = rewind.points.range(first..).map(|point| point.hash.clone()).collect();
        let point = &rewind.points[first];
        let drawn = point.drawn.clone();
        let mut records: Vec<_> = point.input.map(|input| (0, Record::Input(input, input.motion))).into_iter().collect();
        records.push((0, Record::View(point.view.0, point.view.1)));
        records.extend(rewind.records.range(rewind.record_of(point.frame)..).map(|(frame, record)| ((frame - point.frame) as u32, record.clone())));
        let frames = (now - point.frame) as u32;
        let mut moment = Moment { head, saves, console: point.console.clone(), records, frames };
        let path = path.to_owned();
        let write = move || {
            let points = moment.records.iter_mut().filter_map(|(_, record)| match record {
                Record::Point(hash) => Some(hash),
                _ => None,
            });
            points.zip(hashes).for_each(|(into, hash)| *into = *hash.wait());
            for packed in undo {
                packed.wait().each(|page, bytes| crate::memory::put_in(&mut memories, page, bytes));
            }
            kept_pieces(drawn.wait())?.for_each(|(addr, bytes)| crate::memory::put_in(&mut memories, addr, &bytes));
            moment.write(&path, memories)?;
            Ok(path)
        };
        Ok((frames as f32 / rewind.refresh_rate as f32, write))
    }

    pub(crate) fn rewind_answer(&mut self, text: &str, button: u32) {
        if let Some(rewind) = &mut self.rewind {
            rewind.records.push_back((self.frames, Record::Keyboard(text.into(), button)));
        }
    }
}

impl Rewind {
    fn record_of(&self, frame: u64) -> usize {
        self.records.iter().rposition(|(at, record)| *at == frame && matches!(record, Record::Point(_))).expect("each point has its record")
    }

    fn frame_took(&mut self, took: Duration, pages: usize) {
        self.cost.worst = self.cost.worst.max(took);
        if self.cost.first.is_some() {
            self.usual = Some(self.usual.map_or(took, |usual| (usual * 15 + took) / 16));
        } else {
            self.cost.first = Some((took, pages));
            self.point_cost(self.cost.point + took.saturating_sub(self.usual.unwrap_or(took)));
        }
    }

    fn point_cost(&mut self, took: Duration) {
        self.slow = if took > Duration::from_secs(1) / self.refresh_rate { self.slow + 1 } else { 0 };
        if self.slow >= SLOW_POINTS && self.spacing < MOST_SPACING {
            self.slow = 0;
            self.spacing += SPACING;
            log::warn!("rewind: points take too long, one every {} s from now on", self.spacing);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clip::tests::{everything, game, input};
    use crate::clip::Clip;
    use crate::memory::{MemoryRegion, MemoryState, Permission};
    use crate::FrameOutcome;
    use zakuro_cpu::Bus;

    const HEAP: u32 = 0x1400_0000;

    fn quiet_game(name: &str, pages: u32) -> (System, PathBuf, u32) {
        let (mut system, data) = game(name);
        let heap = system.memory.phys.allocate(MemoryRegion::Application, pages << 12).unwrap().addr;
        system.memory.map(HEAP, heap, pages << 12, Permission::RW, MemoryState::Private);
        let file = system.cpu.regs[7];
        save_to(&mut system, 0);
        (system, data, file)
    }

    fn save_to(system: &mut System, file: u32) {
        system.cpu.regs[7] = file;
        for thread in &mut system.kernel.threads {
            thread.context.regs[7] = file;
        }
    }

    fn scribble(system: &mut System, pages: u32, count: u32) {
        let (frame, heap) = (system.frames as u32, system.memory.mappings().find(|mapping| mapping.base == HEAP).unwrap().paddr);
        for i in 0..count {
            let page = frame.wrapping_mul(count).wrapping_add(i).wrapping_mul(0x9E37_79B1) % pages;
            if i % 2 == 0 {
                system.memory.write32(HEAP + (page << 12) + frame % 0x400 * 4, frame ^ i);
            } else {
                system.memory.phys.host_slice_mut(heap + (page << 12) + 8, 4).unwrap().copy_from_slice(&frame.to_le_bytes());
            }
        }
    }

    fn frame(system: &mut System) {
        let input = input(system.frames as u32);
        assert_eq!(system.advance_frame(input).unwrap().0, FrameOutcome::Completed);
    }

    fn run(system: &mut System, to: u64, pages: u32, count: u32) -> HashMap<u64, u64> {
        let mut hashes = HashMap::new();
        while system.frames < to {
            scribble(system, pages, count);
            if system.rewind.as_ref().is_some_and(|rewind| system.frames >= rewind.next) {
                hashes.insert(system.frames, everything(system));
            }
            frame(system);
        }
        hashes
    }

    fn points(system: &System) -> Vec<u64> {
        system.rewind.as_ref().unwrap().points.iter().map(|point| point.frame).collect()
    }

    #[test]
    fn going_back_has_everything_as_it_was() {
        let (mut plain, other, _) = quiet_game("plain", 2000);
        run(&mut plain, 2500, 2000, 40);
        assert_eq!(plain.memory.undo_size(), 0);
        let end = everything(&plain);
        let _ = std::fs::remove_dir_all(other);

        let (mut system, data, _) = quiet_game("back", 2000);
        assert!(system.rewind().unwrap_err().contains("off"));
        system.start_rewind(30).unwrap();
        assert!(system.rewind().unwrap_err().contains("nothing"));
        let mut hashes = run(&mut system, 2500, 2000, 40);
        assert_eq!(everything(&system), end, "points change nothing");
        assert!(!system.predict_frame().unwrap());
        for _ in 0..2 {
            let mut kept = points(&system);
            assert!(kept.len() >= 3 && 2500 - kept[0] >= 1500, "{kept:?}");
            kept.retain(|&point| 2500 - point >= 180);
            while let Some(point) = kept.pop() {
                let from = system.frames;
                assert_eq!(system.rewind().unwrap(), (from - point) as f32 / 60.0);
                assert_eq!((system.frames, everything(&system)), (point, hashes[&point]));
            }
            assert!(system.rewind().unwrap_err().contains("as far back"));
            hashes.extend(run(&mut system, 2500, 2000, 40));
            assert_eq!(everything(&system), end);
        }
        let state = system.save_state().unwrap();
        system.load_state(&state).unwrap();
        assert!(points(&system).is_empty() && system.memory.undo_size() == 0);
        frame(&mut system);
        assert_eq!(points(&system), [2500]);
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn rewind_goes_back_the_chosen_seconds() {
        let (mut system, data, _) = quiet_game("duration", 200);
        system.start_rewind(30).unwrap();
        let hashes = run(&mut system, 1200, 200, 40);
        let from = system.frames;
        let point = points(&system).into_iter().filter(|&point| from - point >= 600).last().unwrap();
        assert_eq!(system.rewind_by(10).unwrap(), (from - point) as f32 / 60.0);
        assert_eq!((system.frames, everything(&system)), (point, hashes[&point]));
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn rewind_uses_the_oldest_point_when_the_requested_age_is_not_there() {
        let (mut system, data, _) = quiet_game("oldest", 200);
        system.start_rewind(30).unwrap();
        let hashes = run(&mut system, 600, 200, 40);
        assert_eq!(system.rewind_by(60).unwrap(), 10.0);
        assert_eq!((system.frames, everything(&system)), (0, hashes[&0]));
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn chosen_duration_rejects_empty_history() {
        let (mut system, data, _) = quiet_game("empty", 200);
        system.start_rewind(30).unwrap();
        assert!(system.rewind_by(10).unwrap_err().contains("nothing"));
        assert!(points(&system).is_empty());
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn zero_duration_command_keeps_the_legacy_step() {
        let (mut system, data, _) = quiet_game("legacy", 200);
        system.start_rewind(30).unwrap();
        let hashes = run(&mut system, 600, 200, 40);
        let point = points(&system).into_iter().filter(|&point| 600 - point >= STEP * 60).last().unwrap();
        assert_eq!(system.rewind().unwrap(), (600 - point) as f32 / 60.0);
        assert_eq!((system.frames, everything(&system)), (point, hashes[&point]));
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn chosen_duration_includes_a_point_at_the_exact_age() {
        let (mut system, data, _) = quiet_game("boundary", 200);
        system.start_rewind(30).unwrap();
        let hashes = run(&mut system, 1200, 200, 40);
        assert_eq!(system.rewind_by(5).unwrap(), 5.0);
        assert_eq!((system.frames, everything(&system)), (900, hashes[&900]));
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn saving_lasts_a_second_of_frames_after_the_last_write() {
        let mut saving = Saving::new(5);
        assert!(!saving.look(5, 60, true));
        assert!(saving.look(6, 60, false));
        assert!((0..59).all(|_| saving.look(6, 60, true)));
        assert!(saving.look(6, 60, false));
        assert!(!saving.look(6, 60, true));
    }

    #[test]
    fn a_state_is_not_loaded_while_the_game_saves() {
        let (mut system, data, file) = quiet_game("loading", 10);
        let state = system.save_state().unwrap();
        run(&mut system, 70, 10, 1);
        system.load_state(&state).unwrap();
        save_to(&mut system, file);
        run(&mut system, 10, 10, 1);
        assert!(system.load_state(&state).unwrap_err().contains("saving"));
        save_to(&mut system, 0);
        run(&mut system, 60, 10, 1);
        assert!(system.load_state(&state).unwrap_err().contains("saving"));
        run(&mut system, 80, 10, 1);
        system.load_state(&state).unwrap();
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn saving_a_state_keeps_the_points_and_loading_drops_them() {
        let (mut system, data, _) = quiet_game("resume", 200);
        system.start_rewind(30).unwrap();
        let hashes = run(&mut system, 1500, 200, 40);
        let before = points(&system);
        let state = system.save_state().unwrap();
        assert_eq!(points(&system), before);
        system.rewind().unwrap();
        assert_eq!(everything(&system), hashes[&system.frames]);
        system.load_state(&state).unwrap();
        assert!(points(&system).is_empty() && system.memory.undo_size() == 0);
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn the_budget_holds() {
        let pages = 15_000;
        let (mut system, data, _) = quiet_game("budget", pages);
        let (mut noise, heap) = (1u32, system.memory.mappings().find(|mapping| mapping.base == HEAP).unwrap().paddr);
        system.memory.phys.host_slice_mut(heap, pages << 12).unwrap().chunks_exact_mut(4).for_each(|word| {
            noise = noise.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            word.copy_from_slice(&(noise ^ noise >> 15).to_le_bytes());
        });
        system.start_rewind(60).unwrap();
        let (mut hashes, mut most) = (HashMap::new(), 0);
        for _ in 0..40 {
            let to = system.frames + 60;
            hashes.extend(run(&mut system, to, pages, 100));
            while system.rewind.as_ref().unwrap().packing.load(Ordering::Acquire) != 0 {
                std::thread::yield_now();
            }
            let held = system.held(system.rewind.as_ref().unwrap());
            most = most.max(held);
            assert!(held <= BUDGET + 200 * PAGE * 2, "{held}");
        }
        assert!(most > BUDGET / 2, "{most}");
        assert!(points(&system)[0] > 0, "the oldest went");
        system.rewind().unwrap();
        assert_eq!(everything(&system), hashes[&system.frames]);
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn a_save_is_not_cut_in_two() {
        let (mut system, data, file) = quiet_game("saving", 10);
        let main = data.join("user/savedata/0004000000123400/main");
        system.start_rewind(30).unwrap();
        run(&mut system, 290, 10, 1);
        save_to(&mut system, file);
        run(&mut system, 310, 10, 1);
        assert_eq!(points(&system), [0]);
        assert!(system.rewind().unwrap_err().contains("saving"));
        save_to(&mut system, 0);
        run(&mut system, 360, 10, 1);
        assert_eq!(points(&system), [0]);
        run(&mut system, 380, 10, 1);
        let kept = points(&system);
        assert!(kept.len() == 2 && (360..=372).contains(&kept[1]), "{kept:?}");
        let saved = std::fs::read(&main).unwrap();
        assert_ne!(saved[..4], [0; 4]);
        system.rewind().unwrap();
        assert_eq!((system.frames, std::fs::read(&main).unwrap()), (0, saved));
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn the_last_moments_are_a_clip() {
        let (mut system, data, file) = quiet_game("moment", 10);
        let path = data.join("m.clip");
        assert!(system.last_moments(&path, "").err().unwrap().contains("off"));
        system.start_rewind(20).unwrap();
        let play = |system: &mut System, frames: u64| {
            for _ in 0..frames {
                frame(system);
            }
        };
        play(&mut system, 100);
        save_to(&mut system, file);
        play(&mut system, 10);
        save_to(&mut system, 0);
        assert!(system.last_moments(&path, "").err().unwrap().contains("last saved"));
        play(&mut system, 890);
        system.answer_keyboard("typed", 1);
        play(&mut system, 77);
        system.rewind().unwrap();
        play(&mut system, 400);
        let (kept, end) = (points(&system), everything(&system));
        let first = kept.iter().find(|&&point| point > 110).unwrap();
        let (seconds, write) = system.last_moments(&path, "").unwrap();
        assert_eq!(seconds, (system.frames - first) as f32 / 60.0);
        play(&mut system, 50);
        assert_eq!(std::thread::spawn(write).join().unwrap().unwrap(), path);
        assert!(!path.with_extension("part").exists());
        let clip = Clip::open(&path).unwrap();
        assert!(clip.complete && clip.length() as f32 == seconds * 60.0);
        let before = everything(&system);
        system.play_clip(clip, "").unwrap();
        assert!(system.rewind().unwrap_err().contains("clip"));
        while system.clip_ended().is_none() {
            system.advance_frame(InputState::default()).unwrap();
            assert!(system.memory.undo_size() == 0 && points(&system).is_empty());
        }
        assert_eq!(system.clip_ended(), Some("The clip has ended."));
        assert_eq!(everything(&system), end);
        system.stop_clip().unwrap();
        assert_eq!(everything(&system), before);
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn what_the_gpu_drew_is_part_of_its_point_alone() {
        let (mut system, data, _) = quiet_game("drawn", 10);
        let heap = system.memory.mappings().find(|mapping| mapping.base == HEAP).unwrap().paddr;
        let at = heap + (9 << 12) + 100;
        let read = |system: &System| system.memory.phys.host_slice(at, 4).unwrap().to_vec();
        system.start_rewind(30).unwrap();
        let play = |system: &mut System, frames: u64| (0..frames).for_each(|_| frame(system));
        play(&mut system, 300);
        system.rewind.as_mut().unwrap().pretend = Some(Box::new(move || Ok(vec![(at, vec![1, 2, 3, 4])])));
        play(&mut system, 300);
        assert_eq!((points(&system), read(&system)), (vec![0, 300], vec![0; 4]), "memory is left alone");
        let path = data.join("m.clip");
        system.rewind.as_mut().unwrap().points.pop_front();
        system.last_moments(&path, "").unwrap().1().unwrap();
        system.play_clip(Clip::open(&path).unwrap(), "").unwrap();
        assert_eq!(read(&system), [1, 2, 3, 4]);
        system.stop_clip().unwrap();

        system.forget_points();
        system.rewind.as_mut().unwrap().next = 0;
        play(&mut system, 300);
        system.rewind.as_mut().unwrap().pretend = Some(Box::new(move || Ok(vec![(at, vec![1, 2, 3, 4])])));
        play(&mut system, 300);
        system.rewind().unwrap();
        assert_eq!(read(&system), [1, 2, 3, 4], "gone back to it");
        system.rewind().unwrap();
        assert_eq!(read(&system), [0; 4], "and to the one before");

        play(&mut system, 100);
        system.rewind.as_mut().unwrap().pretend = Some(Box::new(|| Err("lost".into())));
        system.rewind.as_mut().unwrap().next = 0;
        play(&mut system, 200);
        assert!(system.rewind().unwrap_err().contains("could not be kept"));
        assert!(points(&system).is_empty());
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn a_late_thread_hashes_its_own_point() {
        let (mut system, data, _) = quiet_game("late", 10);
        system.start_rewind(20).unwrap();
        system.rewind.as_mut().unwrap().late = Duration::from_millis(500);
        let mut first = Hashed::default();
        system.copy_hashed(&mut first);
        frame(&mut system);
        scribble(&mut system, 10, 10);
        system.rewind.as_mut().unwrap().next = 0;
        frame(&mut system);
        let points = &system.rewind.as_ref().unwrap().points;
        assert_eq!((points.len(), *points[0].hash.wait()), (2, first.hash()));
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn a_clip_plays_with_the_view_it_was_recorded_with() {
        use zakuro_gpu::raster::set_field_of_view;
        let (mut system, data, _) = quiet_game("view", 1);
        let (own, wide, moments) = (data.join("own.clip"), data.join("wide.clip"), data.join("moments.clip"));
        let record = |system: &mut System, path: &Path| {
            system.record_clip(path, "").unwrap();
            for _ in 0..10 {
                frame(system);
            }
            system.stop_clip().unwrap();
        };
        record(&mut system, &own);
        let own_moments = data.join("own_moments.clip");
        let play = |system: &mut System, clip: Clip| {
            system.play_clip(clip, "").unwrap();
            for _ in 0..5 {
                system.advance_frame(InputState::default()).unwrap();
            }
            let view = system.gpu.view();
            system.stop_clip().unwrap();
            assert_eq!(system.gpu.view(), None);
            view
        };
        system.start_rewind(20).unwrap();
        for _ in 0..90 {
            frame(&mut system);
        }
        system.last_moments(&own_moments, "").unwrap().1().unwrap();
        system.forget_points();
        set_field_of_view(125);
        for _ in 0..90 {
            frame(&mut system);
        }
        system.last_moments(&moments, "").unwrap().1().unwrap();
        record(&mut system, &wide);
        let wider = (1.0, 100.0 / 125.0);
        for (path, now, view) in [(&own, 125, OWN_VIEW), (&own_moments, 125, OWN_VIEW), (&wide, 100, wider), (&moments, 100, wider)] {
            set_field_of_view(now);
            assert_eq!(play(&mut system, Clip::open(path).unwrap()), Some(view), "{path:?}");
            let mut old = Clip::open(path).unwrap();
            old.forget_views();
            assert_eq!(play(&mut system, old), None, "{path:?} without a note uses what is set");
        }
        set_field_of_view(100);
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn slow_points_come_less_often() {
        let (mut system, data, _) = quiet_game("slow", 1);
        system.start_rewind(30).unwrap();
        let rewind = system.rewind.as_mut().unwrap();
        for (took, spacing) in [(20, 5), (20, 5), (10, 5), (20, 5), (20, 5), (20, 10), (20, 10), (20, 10), (20, 15), (20, 15), (20, 15), (20, 15)] {
            rewind.point_cost(Duration::from_millis(took));
            assert_eq!(rewind.spacing, spacing);
        }
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn a_heavy_game_keeps_cheap_points_close() {
        let (mut system, data, _) = quiet_game("heavy", 1);
        system.start_rewind(30).unwrap();
        let rewind = system.rewind.as_mut().unwrap();
        let ms = Duration::from_millis;
        let mut round = |point, first| {
            rewind.cost = Cost { point: ms(point), ..Cost::default() };
            rewind.frame_took(ms(first), 0);
            (0..20).for_each(|_| rewind.frame_took(ms(15), 0));
            rewind.spacing
        };
        for _ in 0..6 {
            assert_eq!(round(4, 18), 5);
        }
        assert_eq!([round(4, 30), round(4, 30), round(4, 30)], [5, 5, 10]);
        assert_eq!([round(20, 15), round(20, 15), round(20, 15)], [10, 10, 15]);
        let _ = std::fs::remove_dir_all(data);
    }
}
