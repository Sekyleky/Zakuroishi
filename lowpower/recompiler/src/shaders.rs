use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::rom::{DirEntry, FileEntry, Title};

pub struct Limits<'a> {
    pub largest_file: u64,
    pub largest_unpacked: usize,
    pub most_materials: usize,
    pub stopped: &'a dyn Fn() -> bool,
}

impl Limits<'_> {
    pub const DESKTOP: Limits<'static> = Limits { largest_file: 2 << 30, largest_unpacked: 512 << 20, most_materials: usize::MAX, stopped: &never };

    pub fn on_a_device(largest: u64, stopped: &dyn Fn() -> bool) -> Limits<'_> {
        Limits { largest_file: largest, largest_unpacked: largest as usize, most_materials: 1 << 15, stopped }
    }

    pub(crate) fn full(&self, kept: usize) -> bool {
        kept >= self.most_materials || (self.stopped)()
    }

    pub(crate) fn full_of_lines(&self, kept: usize) -> bool {
        self.full(kept / 4)
    }

    pub(crate) fn full_of_binaries(&self, kept: usize) -> bool {
        self.full(kept.saturating_mul(8))
    }
}

fn never() -> bool {
    false
}

pub struct Shbin {
    pub source: String,
    pub code: Vec<u32>,
    pub descriptors: Vec<u32>,
    pub entries: Vec<Entry>,
}

pub struct Entry {
    pub geometry: bool,
    pub main: u32,
    pub end: u32,
    pub outputs: Vec<(u16, u16, u32)>,
}

impl Shbin {
    pub fn key(&self) -> u64 {
        self.code.iter().chain(&self.descriptors).flat_map(|word| word.to_le_bytes()).fold(0xCBF2_9CE4_8422_2325, |hash, byte| (hash ^ byte as u64).wrapping_mul(0x100_0000_01B3))
    }
}

impl Entry {
    pub fn outmap(&self) -> (u32, u32, [u32; 7]) {
        let mut map = [0x1F1F_1F1Fu32; 7];
        let mut mask = 0u32;
        for &(kind, register, components) in &self.outputs {
            let register = register as usize;
            if register >= 7 {
                continue;
            }
            mask |= 1 << register;
            let (mut semantic, mut left) = match kind {
                0 => (0x00, 4),
                1 => (0x04, 4),
                2 => (0x08, 4),
                3 => (0x0C, 2),
                4 => (0x10, 1),
                5 => (0x0E, 2),
                6 => (0x16, 2),
                8 => (0x12, 3),
                _ => continue,
            };
            for component in 0..4 {
                if left > 0 && components & (1 << component) != 0 {
                    map[register] = (map[register] & !(0xFF << (component * 8))) | semantic << (component * 8);
                    semantic += 1;
                    left -= 1;
                }
            }
        }
        (mask, mask.count_ones(), map)
    }
}

pub fn write_vertex_list(found: &[Shbin], dir: &std::path::Path) -> std::io::Result<usize> {
    if !found.iter().any(|shbin| shbin.entries.iter().any(|entry| !entry.geometry)) {
        return Ok(0);
    }
    let mut list = String::from("pocket-native vertex 1\n");
    let mut count = 0;
    for (n, shbin) in found.iter().enumerate() {
        let mut words = vec![0u32; 4096 + 128];
        words[..shbin.code.len()].copy_from_slice(&shbin.code);
        words[4096..4096 + shbin.descriptors.len()].copy_from_slice(&shbin.descriptors);
        std::fs::write(dir.join(format!("{n}.pica")), words.iter().flat_map(|w| w.to_le_bytes()).collect::<Vec<u8>>())?;
        for entry in shbin.entries.iter().filter(|entry| !entry.geometry) {
            let (mask, total, map) = entry.outmap();
            list += &format!("{n} {:x} {mask:x} {total} {}\n", entry.main, map.map(|word| format!("{word:x}")).join(" "));
            count += 1;
        }
    }
    std::fs::write(dir.join("vertex.txt"), list)?;
    Ok(count)
}

const PACK: usize = 16 << 20;
const MEMBER: usize = 64 << 20;
const MOST_BINARIES: usize = 512;
const DEEPEST_FOLDER: usize = 64;
const BETWEEN_QUESTIONS: usize = 4 << 20;
const GROUPS_BETWEEN_QUESTIONS: usize = 1 << 16;

pub struct Found {
    pub binaries: Vec<Shbin>,
    pub too_large: usize,
}

pub fn find(title: &Title, limits: &Limits) -> Found {
    let mut binaries = Vec::new();
    let mut seen = HashSet::new();
    let too_large = files(title, limits, &mut |data, source| {
        let mut at = 0;
        while let Some(next) = next_binary(data, at, limits) {
            if binaries.len() >= MOST_BINARIES {
                return;
            }
            if let Some(shbin) = dvlb(&data[next..], source).filter(|shbin| seen.insert((shbin.code.clone(), shbin.descriptors.clone()))) {
                binaries.push(shbin);
            }
            at = next + 4;
        }
    });
    Found { binaries, too_large }
}

fn next_binary(data: &[u8], mut at: usize, limits: &Limits) -> Option<usize> {
    while !(limits.stopped)() {
        let end = data.len().min(at + BETWEEN_QUESTIONS + 3);
        if let Some(next) = data[at..end].windows(4).position(|window| window == b"DVLB") {
            return Some(at + next);
        }
        if end == data.len() {
            return None;
        }
        at += BETWEEN_QUESTIONS;
    }
    None
}

pub fn files(title: &Title, limits: &Limits, file: &mut dyn FnMut(&[u8], &str)) -> usize {
    let mut walk = Walk::new(limits, file);
    if let Ok(code) = title.code() {
        walk.visit_whole(&code, "code");
    }
    if let Some(root) = title.romfs.as_ref().and_then(|romfs| romfs.root().ok()) {
        walk.folder(title, &root, String::new(), 0);
    }
    walk.too_large
}

struct Walk<'a> {
    limits: &'a Limits<'a>,
    file: &'a mut dyn FnMut(&[u8], &str),
    held: usize,
    too_large: usize,
    seen_folders: HashSet<u32>,
    seen_files: HashSet<u32>,
}

enum Unpacked {
    Plain(Vec<u8>),
    TooLarge,
    Damaged,
}

fn u16_at(data: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(data.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(data.get(at..at + 4)?.try_into().ok()?))
}

impl<'a> Walk<'a> {
    fn new(limits: &'a Limits<'a>, file: &'a mut dyn FnMut(&[u8], &str)) -> Walk<'a> {
        Walk { limits, file, held: 0, too_large: 0, seen_folders: HashSet::new(), seen_files: HashSet::new() }
    }

    fn folder(&mut self, title: &Title, dir: &DirEntry, path: String, depth: usize) {
        let Some(romfs) = &title.romfs else { return };
        for (offset, entry) in romfs.files(dir) {
            if (self.limits.stopped)() {
                return;
            }
            if !self.seen_files.insert(offset) {
                continue;
            }
            if entry.data_size > self.limits.largest_file {
                self.too_large += 1;
                continue;
            }
            if let Some(data) = self.read(title, &entry) {
                self.visit_whole(&data, &format!("{path}/{}", entry.name));
            }
        }
        for (offset, sub) in romfs.subdirs(dir) {
            if depth < DEEPEST_FOLDER && self.seen_folders.insert(offset) {
                let name = format!("{path}/{}", sub.name);
                self.folder(title, &sub, name, depth + 1);
            }
        }
    }

    fn read(&self, title: &Title, entry: &FileEntry) -> Option<Vec<u8>> {
        let mut data = Vec::new();
        while (data.len() as u64) < entry.data_size {
            if (self.limits.stopped)() {
                return None;
            }
            data.extend(title.read_romfs(entry, data.len() as u64, BETWEEN_QUESTIONS)?);
        }
        Some(data)
    }

    fn visit_whole(&mut self, data: &[u8], source: &str) {
        self.holding(data.len(), |walk| walk.visit(data, source, 0));
    }

    fn holding(&mut self, bytes: usize, visit: impl FnOnce(&mut Self)) {
        self.held += bytes;
        visit(self);
        self.held -= bytes;
    }

    fn room_to_unpack(&self) -> usize {
        let most_held = 2 * self.limits.largest_file;
        self.limits.largest_unpacked.min(most_held.saturating_sub(self.held as u64) as usize)
    }

    fn visit(&mut self, data: &[u8], source: &str, depth: u32) {
        if depth > 4 || data.len() < 8 || (self.limits.stopped)() {
            return;
        }
        let room = self.room_to_unpack();
        let (unpacked, how) = match data[0] {
            0x10 => (lz10(data, room, self.limits), "lz10"),
            0x11 => (lz11(data, room, self.limits), "lz11"),
            b'Y' if &data[0..4] == b"Yaz0" => (yaz0(data, room, self.limits), "yaz0"),
            _ => (Unpacked::Damaged, ""),
        };
        match unpacked {
            Unpacked::Plain(plain) => {
                self.holding(plain.len(), |walk| walk.visit(&plain, &format!("{source} ({how})"), depth + 1));
                return;
            }
            Unpacked::TooLarge => self.too_large += 1,
            Unpacked::Damaged => {}
        }
        if (self.limits.stopped)() {
            return;
        }
        let members = match &data[0..4] {
            b"SARC" => sarc(data),
            b"darc" => darc(data),
            b"CRAG" => garc(data),
            b"NARC" => narc(data),
            _ => mini(data),
        };
        if let Some(members) = members {
            for (index, (start, end)) in members.into_iter().enumerate() {
                if let Some(member) = data.get(start..end) {
                    self.visit(member, &format!("{source}#{index}"), depth + 1);
                }
            }
            return;
        }
        if data.len() >= PACK && self.packed(data, source, depth) {
            return;
        }
        (self.file)(data, source);
    }

    fn packed(&mut self, data: &[u8], source: &str, depth: u32) -> bool {
        let mut any = false;
        for at in (0..data.len() - 1).step_by(4) {
            if data[at] != 0x78 || (u16::from(data[at]) << 8 | u16::from(data[at + 1])) % 31 != 0 {
                continue;
            }
            if (self.limits.stopped)() {
                return true;
            }
            if let Ok(plain) = miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(&data[at..], MEMBER.min(self.room_to_unpack())) {
                self.holding(plain.len(), |walk| walk.visit(&plain, &format!("{source}@{at:x}"), depth + 1));
                any = true;
            }
        }
        any
    }
}

pub(crate) fn dvlb(data: &[u8], source: &str) -> Option<Shbin> {
    let count = u32_at(data, 4)? as usize;
    if count == 0 || count > 64 {
        return None;
    }
    let dvlp = 8 + 4 * count;
    if data.get(dvlp..dvlp + 4)? != b"DVLP" {
        return None;
    }
    let (code_at, words) = (dvlp + u32_at(data, dvlp + 8)? as usize, u32_at(data, dvlp + 0xC)? as usize);
    let (descriptors_at, descriptor_count) = (dvlp + u32_at(data, dvlp + 0x10)? as usize, u32_at(data, dvlp + 0x14)? as usize);
    if words == 0 || words > 4096 || descriptor_count > 128 {
        return None;
    }
    let code = (0..words).map(|i| u32_at(data, code_at + i * 4)).collect::<Option<Vec<u32>>>()?;
    let descriptors = (0..descriptor_count).map(|i| u32_at(data, descriptors_at + i * 8)).collect::<Option<Vec<u32>>>()?;
    let mut entries = Vec::new();
    for i in 0..count {
        let dvle = u32_at(data, 8 + 4 * i)? as usize;
        if data.get(dvle..dvle + 4)? != b"DVLE" {
            return None;
        }
        let (outputs_at, output_count) = (dvle + u32_at(data, dvle + 0x28)? as usize, u32_at(data, dvle + 0x2C)? as usize);
        let outputs = (0..output_count.min(16)).filter_map(|o| Some((u16_at(data, outputs_at + o * 8)?, u16_at(data, outputs_at + o * 8 + 2)?, u32_at(data, outputs_at + o * 8 + 4)?))).collect();
        entries.push(Entry { geometry: *data.get(dvle + 6)? != 0, main: u32_at(data, dvle + 8)?, end: u32_at(data, dvle + 0xC)?, outputs });
    }
    Some(Shbin { source: source.to_owned(), code, descriptors, entries })
}

fn unpacked(size: Option<usize>, room: usize, unpack: impl FnOnce(usize) -> Option<Vec<u8>>) -> Unpacked {
    match size {
        None | Some(0) => Unpacked::Damaged,
        Some(size) if size > room => Unpacked::TooLarge,
        Some(size) => unpack(size).map_or(Unpacked::Damaged, Unpacked::Plain),
    }
}

fn next_flags(data: &[u8], at: &mut usize, groups: &mut usize, limits: &Limits) -> Option<u8> {
    *groups += 1;
    if (*groups).is_multiple_of(GROUPS_BETWEEN_QUESTIONS) && (limits.stopped)() {
        return None;
    }
    let flags = *data.get(*at)?;
    *at += 1;
    Some(flags)
}

fn lz11(data: &[u8], room: usize, limits: &Limits) -> Unpacked {
    let short = u32_at(data, 0).map(|word| (word >> 8) as usize);
    match short {
        Some(0) => unpacked(u32_at(data, 4).map(|size| size as usize), room, |size| lz11_from(data, 8, size, limits)),
        size => unpacked(size, room, |size| lz11_from(data, 4, size, limits)),
    }
}

fn lz11_from(data: &[u8], mut at: usize, size: usize, limits: &Limits) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(size);
    let mut groups = 0;
    while out.len() < size {
        let flags = next_flags(data, &mut at, &mut groups, limits)?;
        for bit in (0..8).rev() {
            if out.len() >= size {
                break;
            }
            if flags & (1 << bit) == 0 {
                out.push(*data.get(at)?);
                at += 1;
                continue;
            }
            let first = *data.get(at)? as usize;
            let (length, distance) = match first >> 4 {
                0 => {
                    let (b1, b2) = (*data.get(at + 1)? as usize, *data.get(at + 2)? as usize);
                    at += 3;
                    (((first & 0xF) << 4 | b1 >> 4) + 0x11, ((b1 & 0xF) << 8 | b2) + 1)
                }
                1 => {
                    let (b1, b2, b3) = (*data.get(at + 1)? as usize, *data.get(at + 2)? as usize, *data.get(at + 3)? as usize);
                    at += 4;
                    (((first & 0xF) << 12 | b1 << 4 | b2 >> 4) + 0x111, ((b2 & 0xF) << 8 | b3) + 1)
                }
                high => {
                    let b1 = *data.get(at + 1)? as usize;
                    at += 2;
                    (high + 1, ((first & 0xF) << 8 | b1) + 1)
                }
            };
            if distance > out.len() {
                return None;
            }
            for _ in 0..length {
                out.push(out[out.len() - distance]);
            }
        }
    }
    out.truncate(size);
    Some(out)
}

fn lz10(data: &[u8], room: usize, limits: &Limits) -> Unpacked {
    unpacked(u32_at(data, 0).map(|word| (word >> 8) as usize), room, |size| lz10_sized(data, size, limits))
}

fn lz10_sized(data: &[u8], size: usize, limits: &Limits) -> Option<Vec<u8>> {
    let (mut out, mut at) = (Vec::with_capacity(size), 4);
    let mut groups = 0;
    while out.len() < size {
        let flags = next_flags(data, &mut at, &mut groups, limits)?;
        for bit in (0..8).rev() {
            if out.len() >= size {
                break;
            }
            if flags & (1 << bit) == 0 {
                out.push(*data.get(at)?);
                at += 1;
            } else {
                let (b0, b1) = (*data.get(at)? as usize, *data.get(at + 1)? as usize);
                at += 2;
                let (length, distance) = ((b0 >> 4) + 3, ((b0 & 0xF) << 8 | b1) + 1);
                if distance > out.len() {
                    return None;
                }
                for _ in 0..length {
                    out.push(out[out.len() - distance]);
                }
            }
        }
    }
    out.truncate(size);
    Some(out)
}

fn yaz0(data: &[u8], room: usize, limits: &Limits) -> Unpacked {
    unpacked(u32_at(data, 4).map(|size| size.swap_bytes() as usize), room, |size| yaz0_sized(data, size, limits))
}

fn yaz0_sized(data: &[u8], size: usize, limits: &Limits) -> Option<Vec<u8>> {
    let (mut out, mut at) = (Vec::with_capacity(size), 16);
    let mut groups = 0;
    while out.len() < size {
        let flags = next_flags(data, &mut at, &mut groups, limits)?;
        for bit in (0..8).rev() {
            if out.len() >= size {
                break;
            }
            if flags & (1 << bit) != 0 {
                out.push(*data.get(at)?);
                at += 1;
            } else {
                let (b0, b1) = (*data.get(at)? as usize, *data.get(at + 1)? as usize);
                at += 2;
                let distance = ((b0 & 0xF) << 8 | b1) + 1;
                let length = if b0 >> 4 == 0 {
                    at += 1;
                    *data.get(at - 1)? as usize + 0x12
                } else {
                    (b0 >> 4) + 2
                };
                if distance > out.len() {
                    return None;
                }
                for _ in 0..length {
                    out.push(out[out.len() - distance]);
                }
            }
        }
    }
    out.truncate(size);
    Some(out)
}

fn sarc(data: &[u8]) -> Option<Vec<(usize, usize)>> {
    let header = u16_at(data, 4)? as usize;
    let base = u32_at(data, 0xC)? as usize;
    if data.get(header..header + 4)? != b"SFAT" {
        return None;
    }
    let nodes = u16_at(data, header + 6)? as usize;
    (0..nodes).map(|n| Some((base + u32_at(data, header + 0xC + n * 16 + 8)? as usize, base + u32_at(data, header + 0xC + n * 16 + 12)? as usize))).collect()
}

fn narc(data: &[u8]) -> Option<Vec<(usize, usize)>> {
    let (mut at, mut table, mut image) = (u16_at(data, 0xC)? as usize, None, None);
    for _ in 0..u16_at(data, 0xE)? {
        match data.get(at..at + 4)? {
            b"BTAF" => table = Some(at),
            b"GMIF" => image = Some(at + 8),
            _ => {}
        }
        at += u32_at(data, at + 4)? as usize;
    }
    let (table, image) = (table?, image?);
    (0..u16_at(data, table + 8)? as usize).map(|n| Some((image + u32_at(data, table + 12 + n * 8)? as usize, image + u32_at(data, table + 16 + n * 8)? as usize))).collect()
}

fn darc(data: &[u8]) -> Option<Vec<(usize, usize)>> {
    let table = u32_at(data, 0x10)? as usize;
    let count = u32_at(data, table + 8)? as usize;
    let mut members = Vec::new();
    for entry in 0..count.min(100_000) {
        let at = table + entry * 12;
        if u32_at(data, at)? & 0x0100_0000 != 0 {
            continue;
        }
        let (offset, size) = (u32_at(data, at + 4)? as usize, u32_at(data, at + 8)? as usize);
        members.push((offset, offset + size));
    }
    Some(members)
}

fn mini(data: &[u8]) -> Option<Vec<(usize, usize)>> {
    if !data[0].is_ascii_uppercase() || !data[1].is_ascii_uppercase() {
        return None;
    }
    let count = u16_at(data, 2)? as usize;
    if count == 0 || count > 4096 {
        return None;
    }
    let offsets = (0..=count).map(|i| u32_at(data, 4 + i * 4).map(|o| o as usize)).collect::<Option<Vec<usize>>>()?;
    let sane = offsets[0] >= 4 + (count + 1) * 4 && offsets.windows(2).all(|pair| pair[0] <= pair[1]) && offsets[count] <= data.len();
    sane.then(|| offsets.windows(2).map(|pair| (pair[0], pair[1])).collect())
}

fn garc(data: &[u8]) -> Option<Vec<(usize, usize)>> {
    let header = u32_at(data, 4)? as usize;
    let base = u32_at(data, 0x10)? as usize;
    if data.get(header..header + 4)? != b"OTAF" {
        return None;
    }
    let fatb = header + u32_at(data, header + 4)? as usize;
    if data.get(fatb..fatb + 4)? != b"BTAF" {
        return None;
    }
    let files = u32_at(data, fatb + 8)? as usize;
    let mut members = Vec::new();
    let mut at = fatb + 12;
    for _ in 0..files.min(100_000) {
        let mut mask = u32_at(data, at)?;
        at += 4;
        while mask != 0 {
            let (start, end) = (u32_at(data, at)? as usize, u32_at(data, at + 4)? as usize);
            members.push((base + start, base + end));
            at += 12;
            mask &= mask - 1;
        }
    }
    Some(members)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn visit(data: &[u8], source: &str, limits: &Limits, file: &mut dyn FnMut(&[u8], &str)) -> usize {
        let mut walk = Walk::new(limits, file);
        walk.visit_whole(data, source);
        walk.too_large
    }

    #[test]
    fn no_shaders_found_leaves_no_list() {
        let dir = std::env::temp_dir().join(format!("pn-vertex-list-{}", std::process::id()));
        assert_eq!(write_vertex_list(&[], &dir).unwrap(), 0);
        assert!(!dir.join("vertex.txt").exists());
    }

    #[test]
    fn an_entry_maps_its_outputs_as_libctru_does() {
        let entry = Entry { geometry: false, main: 0, end: 0, outputs: vec![(0, 0, 0xF), (2, 1, 0xF), (3, 2, 0x3)] };
        assert_eq!(entry.outmap(), (0b111, 3, [0x0302_0100, 0x0B0A_0908, 0x1F1F_0D0C, 0x1F1F_1F1F, 0x1F1F_1F1F, 0x1F1F_1F1F, 0x1F1F_1F1F]));
    }

    #[test]
    fn a_run_s_vertex_program_is_found_by_its_binary() {
        let shbin = |code: Vec<u32>| Shbin { source: String::new(), code, descriptors: vec![7], entries: Vec::new() };
        let found = [shbin(vec![1, 2]), shbin(vec![1, 2, 3])];
        let dir = std::env::temp_dir().join(format!("pn-learn-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("shaders.txt.vertex")).unwrap();
        let mut words = vec![0u32; 4096 + 128];
        words[..4].copy_from_slice(&[1, 2, 3, 9]);
        words[4096] = 7;
        std::fs::write(dir.join("shaders.txt.vertex").join("00000000000000ab.pica"), words.iter().flat_map(|w| w.to_le_bytes()).collect::<Vec<u8>>()).unwrap();
        let mut words = vec![0u32; 4096 + 128];
        words[..9].copy_from_slice(&[11, 12, 13, 14, 15, 16, 17, 18, 19]);
        words[4096..4100].copy_from_slice(&[21, 22, 23, 24]);
        std::fs::write(dir.join("shaders.txt.vertex").join("00000000000000ef.pica"), words.iter().flat_map(|w| w.to_le_bytes()).collect::<Vec<u8>>()).unwrap();
        std::fs::write(dir.join("shaders.txt"), "zakuro-gles 5\nab:1c:0:1 1 c0=f\ncd:0:0:1 1 c0=e\nef:4:5:6 3 c0=c\n0 2 c0=d\n").unwrap();
        let file: Vec<u8> = [0u32, 0, 11, 12, 13, 14, 15, 16, 17, 18, 19, 99, 21, 22, 23, 24, 98].iter().flat_map(|w| w.to_le_bytes()).collect();
        let (lines, unknown) = crate::precache::learn(&|walk| walk(&file, "code"), &found, &dir.join("shaders.txt")).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(unknown, 1);
        let raw = crate::precache::raw_key(&[11, 12, 13, 14, 15, 16, 17, 18, 19], &[21, 22, 23, 24]);
        assert_eq!(lines.into_iter().collect::<Vec<_>>(), vec!["0 2 c0=d".to_owned(), format!("{:016x}:1c 1 c0=f", found[1].key()), format!("r{raw:016x}@code@8+9@30+4:4:5:6 3 c0=c")]);
    }

    #[test]
    fn a_run_s_switches_stay_with_its_lines() {
        let shbin = |code: Vec<u32>| Shbin { source: String::new(), code, descriptors: vec![7], entries: Vec::new() };
        let found = [shbin(vec![1, 2]), shbin(vec![1, 2, 3])];
        let dir = std::env::temp_dir().join(format!("pn-learn-switches-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("shaders.txt.vertex")).unwrap();
        let pica = |code: &[u32], descriptors: &[u32]| {
            let mut words = vec![0u32; 4096 + 128];
            words[..code.len()].copy_from_slice(code);
            words[4096..4096 + descriptors.len()].copy_from_slice(descriptors);
            words.iter().flat_map(|w| w.to_le_bytes()).collect::<Vec<u8>>()
        };
        std::fs::write(dir.join("shaders.txt.vertex").join("00000000000000ab.pica"), pica(&[1, 2, 3], &[7])).unwrap();
        std::fs::write(dir.join("shaders.txt.vertex").join("00000000000000ef.pica"), pica(&[11, 12, 13, 14, 15, 16, 17, 18, 19], &[21, 22, 23, 24])).unwrap();
        let uploaded = format!("12:3:{}:{:x}:s2", ["0"; 24].join(":"), found[0].key());
        std::fs::write(dir.join("shaders.txt"), format!("zakuro-gles 5\nab:1c:0:1:s5 1 c0=a\n{uploaded} 1 c0=9\nef:4:5:6:s1F 3 c0=b\nab:1c:0:1:sz 1 c0=8\n")).unwrap();
        let file: Vec<u8> = [0u32, 0, 11, 12, 13, 14, 15, 16, 17, 18, 19, 99, 21, 22, 23, 24, 98].iter().flat_map(|w| w.to_le_bytes()).collect();
        let (lines, unknown) = crate::precache::learn(&|walk| walk(&file, "code"), &found, &dir.join("shaders.txt")).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(unknown, 0);
        let raw = crate::precache::raw_key(&[11, 12, 13, 14, 15, 16, 17, 18, 19], &[21, 22, 23, 24]);
        let mut expected = vec![format!("{:016x}:1c:s5 1 c0=a", found[1].key()), format!("{:016x}:3:s2 1 c0=9", found[0].key()), format!("r{raw:016x}@code@8+9@30+4:4:5:6:s1f 3 c0=b")];
        expected.sort();
        assert_eq!(lines.into_iter().collect::<Vec<_>>(), expected);
    }

    #[test]
    fn a_narc_gives_its_files() {
        let mut data = b"NARC\xFE\xFF\x00\x01\0\0\0\0\x10\0\x03\0".to_vec();
        data.extend(b"BTAF\x1C\0\0\0\x02\0\0\0");
        data.extend([0u32, 2, 2, 5].iter().flat_map(|word| word.to_le_bytes()));
        data.extend(b"BTNF\x08\0\0\0GMIF\x0D\0\0\0abcde");
        let image = data.len() - 5;
        assert_eq!(narc(&data), Some(vec![(image, image + 2), (image + 2, image + 5)]));
    }

    #[test]
    fn a_large_file_s_zlib_streams_are_files_of_their_own() {
        let mut data = vec![0xCC; PACK];
        let (one, two) = (miniz_oxide::deflate::compress_to_vec_zlib(b"first file", 6), miniz_oxide::deflate::compress_to_vec_zlib(b"DVLB and more", 6));
        data[0x40..0x40 + one.len()].copy_from_slice(&one);
        data[0x1000..0x1000 + two.len()].copy_from_slice(&two);
        let mut seen = Vec::new();
        visit(&data, "/dt", &Limits::DESKTOP, &mut |file, source| seen.push((source.to_owned(), file.to_vec())));
        assert_eq!(seen, [("/dt@40".to_owned(), b"first file".to_vec()), ("/dt@1000".to_owned(), b"DVLB and more".to_vec())]);
        let mut seen = Vec::new();
        visit(&data[..PACK - 1], "/dt", &Limits::DESKTOP, &mut |_, source| seen.push(source.to_owned()));
        assert_eq!(seen, ["/dt"]);
    }

    #[test]
    fn lz11_unpacks_literals_and_copies() {
        let packed = [0x11, 9, 0, 0, 0b0001_0000, b'a', b'b', b'c', 0x50, 0x02];
        assert!(matches!(lz11(&packed, 9, &Limits::DESKTOP), Unpacked::Plain(plain) if plain == b"abcabcabc"));
        assert!(matches!(lz11(&packed, 8, &Limits::DESKTOP), Unpacked::TooLarge));
        assert!(matches!(lz11(&packed[..6], 9, &Limits::DESKTOP), Unpacked::Damaged));
    }

    fn le(words: &[u32]) -> Vec<u8> {
        words.iter().flat_map(|word| word.to_le_bytes()).collect()
    }

    fn shader_binary(code: &[u32], descriptors: &[u32], entries: &[(bool, u32, u32)]) -> Vec<u8> {
        let program_at = 8 + 4 * entries.len() as u32;
        let descriptors_at = 0x18 + 4 * code.len() as u32;
        let first_entry = program_at + descriptors_at + 8 * descriptors.len() as u32;
        let mut out = b"DVLB".to_vec();
        out.extend(le(&[entries.len() as u32]));
        out.extend((0..entries.len() as u32).flat_map(|n| (first_entry + 0x40 * n).to_le_bytes()));
        out.extend(b"DVLP");
        out.extend(le(&[0, 0x18, code.len() as u32, descriptors_at, descriptors.len() as u32]));
        out.extend(le(code));
        out.extend(descriptors.iter().flat_map(|&word| le(&[word, 0])));
        for &(geometry, main, end) in entries {
            let mut entry = b"DVLE".to_vec();
            entry.extend([0, 0, geometry as u8, 0]);
            entry.extend(le(&[main, end]));
            entry.resize(0x40, 0);
            out.extend(entry);
        }
        out
    }

    fn one_program(first_word: u32) -> Vec<u8> {
        shader_binary(&[first_word, 2, 3], &[7, 8], &[(false, 0, 2)])
    }

    fn literals_only(mut out: Vec<u8>, flags: u8, data: &[u8]) -> Vec<u8> {
        for group in data.chunks(8) {
            out.push(flags);
            out.extend(group);
        }
        out
    }

    fn as_lz(kind: u8, data: &[u8]) -> Vec<u8> {
        literals_only((kind as u32 | (data.len() as u32) << 8).to_le_bytes().to_vec(), 0, data)
    }

    fn as_yaz0(data: &[u8]) -> Vec<u8> {
        let mut header = b"Yaz0".to_vec();
        header.extend((data.len() as u32).to_be_bytes());
        header.resize(16, 0);
        literals_only(header, 0xFF, data)
    }

    fn as_sarc(data: &[u8]) -> Vec<u8> {
        let mut out = b"SARC\x14\0\xFF\xFE\0\0\0\0\x30\0\0\0\0\0\0\0SFAT\x0C\0\x01\0\0\0\0\0".to_vec();
        out.extend(le(&[0, 0, 0, data.len() as u32]));
        out.extend(data);
        out
    }

    fn as_darc(data: &[u8]) -> Vec<u8> {
        let mut out = b"darc".to_vec();
        out.extend(le(&[0, 0, 0, 0x14, 0x0100_0000, 0, 2, 0, 0x2C, data.len() as u32]));
        out.extend(data);
        out
    }

    fn as_garc(data: &[u8]) -> Vec<u8> {
        let mut out = b"CRAG".to_vec();
        out.extend(le(&[0x14, 0, 0, 0x3C]));
        out.extend(b"OTAF");
        out.extend(le(&[0x0C, 0]));
        out.extend(b"BTAF");
        out.extend(le(&[0x1C, 1, 1, 0, data.len() as u32, data.len() as u32]));
        out.extend(data);
        out
    }

    fn as_narc(data: &[u8]) -> Vec<u8> {
        let mut out = b"NARC\xFE\xFF\x00\x01\0\0\0\0\x10\0\x02\0BTAF\x14\0\0\0\x01\0\0\0".to_vec();
        out.extend(le(&[0, data.len() as u32]));
        out.extend(b"GMIF");
        out.extend(le(&[8 + data.len() as u32]));
        out.extend(data);
        out
    }

    fn as_mini(data: &[u8]) -> Vec<u8> {
        let mut out = b"AB\x01\0".to_vec();
        out.extend(le(&[12, 12 + data.len() as u32]));
        out.extend(data);
        out
    }

    fn as_zlib_pack(data: &[u8]) -> Vec<u8> {
        let packed = miniz_oxide::deflate::compress_to_vec_zlib(data, 6);
        let mut out = vec![0xCC; PACK];
        out[0x40..0x40 + packed.len()].copy_from_slice(&packed);
        out
    }

    const TITLE_ID: u64 = 0x0004_0000_0FF3_FF00;
    const ROMFS_AT: usize = 0xC00;
    const FILE_TABLE_POINTER: usize = ROMFS_AT + 0x1000 + 0x1C;

    fn rom_of(code: &[u8], files: &[(&str, Vec<u8>)]) -> Vec<u8> {
        let put = |out: &mut Vec<u8>, at: usize, bytes: &[u8]| out[at..at + bytes.len()].copy_from_slice(bytes);
        let mut out = vec![0; ROMFS_AT];
        assert!(code.len() <= ROMFS_AT - 0x800);
        put(&mut out, 0x100, b"NCCH");
        put(&mut out, 0x118, &TITLE_ID.to_le_bytes());
        out[0x18F] = 4;
        put(&mut out, 0x1A0, &3u32.to_le_bytes());
        put(&mut out, 0x600, b".code");
        put(&mut out, 0x60C, &(code.len() as u32).to_le_bytes());
        put(&mut out, 0x800, code);
        out.resize(ROMFS_AT + 0x60, 0);
        put(&mut out, ROMFS_AT, b"IVFC");
        out[ROMFS_AT + 0x4C] = 12;
        out.resize(ROMFS_AT + 0x1000, 0);
        let files: Vec<_> = files.iter().map(|(path, data)| zakuro_fs::romfs_build::BuildFile { path: path.to_string(), data: data.clone() }).collect();
        let tree = zakuro_fs::romfs_build::build(&files);
        out.extend(tree);
        let units = (out.len() - ROMFS_AT).div_ceil(0x200);
        out.resize(ROMFS_AT + units * 0x200, 0);
        put(&mut out, 0x1B0, &((ROMFS_AT / 0x200) as u32).to_le_bytes());
        put(&mut out, 0x1B4, &(units as u32).to_le_bytes());
        out
    }

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Folder {
            let dir = std::env::temp_dir().join(format!("pn-scan-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(dir.join("data")).unwrap();
            Folder(dir)
        }

        fn rom(&self) -> PathBuf {
            self.0.join("secret-name.3ds")
        }

        fn out(&self) -> PathBuf {
            self.0.join("data").join("vertex")
        }

        fn scan(&self, rom: &[u8], limits: &Limits) -> Result<Scan, String> {
            std::fs::write(self.rom(), rom).unwrap();
            scan(&self.rom(), &self.0.join("lists"), &self.out(), limits)
        }

        fn left_in_data(&self) -> Vec<String> {
            let mut names: Vec<String> = std::fs::read_dir(self.0.join("data")).unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect();
            names.sort();
            names
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    const ROOMY: u64 = 64 << 20;

    fn roomy() -> Limits<'static> {
        Limits::on_a_device(ROOMY, &never)
    }

    mod normal_engine {
        pub const PROGRAM_SIZE: usize = 4096;
        pub const DESCRIPTOR_SIZE: usize = 128;
        pub mod ahead {
            include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../crates/zakuro-gpu/src/shader/ahead.rs"));
        }
    }

    type Wrapping = fn(&[u8]) -> Vec<u8>;
    const CONTAINERS: [(&str, Wrapping); 10] = [
        ("bare", |data| data.to_vec()),
        ("lz10", |data| as_lz(0x10, data)),
        ("lz11", |data| as_lz(0x11, data)),
        ("yaz0", as_yaz0),
        ("sarc", as_sarc),
        ("darc", as_darc),
        ("garc", as_garc),
        ("narc", as_narc),
        ("mini", as_mini),
        ("lz11 in yaz0 in sarc", |data| as_sarc(&as_yaz0(&as_lz(0x11, data)))),
    ];

    #[test]
    fn the_normal_engine_reads_back_a_scan_of_every_container() {
        let folder = Folder::new("containers");
        let mut files: Vec<(String, Vec<u8>)> = CONTAINERS.iter().enumerate().map(|(n, (name, wrap))| (format!("deep/{n}/{name}"), wrap(&one_program(100 + n as u32)))).collect();
        files.push(("pack".to_owned(), as_zlib_pack(&one_program(200))));
        files.push(("again".to_owned(), one_program(100)));
        let files: Vec<(&str, Vec<u8>)> = files.iter().map(|(name, data)| (name.as_str(), data.clone())).collect();
        let in_code = shader_binary(&[300, 1, 1, 1], &[9], &[(false, 1, 2), (true, 3, 3)]);
        let done = folder.scan(&rom_of(&in_code, &files), &roomy()).unwrap();
        assert_eq!(done, Scan { binaries: 12, vertex_programs: 12, shaders: 0, too_large: 0 });
        assert_eq!(folder.left_in_data(), ["vertex"]);

        let read = normal_engine::ahead::scanned_programs(&folder.out());
        let mut first_words: Vec<u32> = read.iter().map(|program| program.code[0]).collect();
        first_words.sort_unstable();
        assert_eq!(first_words, (100..110).chain([200, 300, 300]).collect::<Vec<u32>>());
        let from_code: Vec<_> = read.iter().filter(|program| program.code[0] == 300).map(|program| (program.code.len(), program.descriptors.clone(), program.entry)).collect();
        assert_eq!(from_code, [(4, vec![9], 1), (4, vec![9], 3)]);
        assert!(read.iter().filter(|program| program.code[0] != 300).all(|program| program.code[1..] == [2, 3] && program.descriptors == [7, 8] && program.entry == 0));

        let rom_size = std::fs::metadata(folder.rom()).unwrap().len();
        assert_eq!(std::fs::read_to_string(folder.out().join("scan.txt")).unwrap(), format!("zakuro-scan 1\n{rom_size}\n12\n0\n"));
        let list = std::fs::read_to_string(folder.out().join("vertex.txt")).unwrap();
        assert_eq!((list.lines().next(), list.lines().count()), (Some("pocket-native vertex 1"), 13));
        assert_eq!(std::fs::metadata(folder.out().join("11.pica")).unwrap().len(), 4 * (4096 + 128));
    }

    #[test]
    fn the_largest_scan_stays_within_what_the_normal_engine_reads() {
        let folder = Folder::new("largest");
        let entries: Vec<(bool, u32, u32)> = (0..64).map(|n| (n % 2 == 1, n, 4095)).collect();
        let long_name = "n".repeat(200) + "\nx\ty";
        let files: Vec<(String, Vec<u8>)> = (0..MOST_BINARIES as u32 + 40)
            .map(|n| {
                let code: Vec<u32> = std::iter::once(n).chain(std::iter::repeat_n(5, 4095)).collect();
                (format!("{long_name}{n}"), shader_binary(&code, &[3; 128], &entries))
            })
            .collect();
        let files: Vec<(&str, Vec<u8>)> = files.iter().map(|(name, data)| (name.as_str(), data.clone())).collect();
        assert_eq!(folder.scan(&rom_of(&[], &files), &roomy()).unwrap().binaries, MOST_BINARIES);
        assert!(std::fs::metadata(folder.out().join("index.tsv")).unwrap().len() <= 1 << 20);
        let read = normal_engine::ahead::scanned_programs(&folder.out());
        assert_eq!(read.len(), 4096);
        assert_eq!(read.iter().map(|program| program.entry).take(64).collect::<Vec<_>>(), (0..64).collect::<Vec<_>>());
    }

    #[test]
    fn a_game_without_programs_is_a_finished_scan_too() {
        let folder = Folder::new("none");
        assert_eq!(folder.scan(&rom_of(&[], &[("text", vec![b'a'; 64])]), &roomy()).unwrap().binaries, 0);
        assert!(folder.out().join("scan.txt").is_file());
        assert!(normal_engine::ahead::scanned_programs(&folder.out()).is_empty());
    }

    #[test]
    fn what_is_too_large_is_left_out_and_counted() {
        let folder = Folder::new("oversize");
        let mut large = one_program(1);
        large.resize(5000, 0);
        let files = [("large", large.clone()), ("grows", as_lz(0x11, &large)[..600].to_vec()), ("small", one_program(2))];
        let done = folder.scan(&rom_of(&[], &files), &Limits::on_a_device(4096, &never)).unwrap();
        assert_eq!((done.binaries, done.too_large), (1, 2));
        assert_eq!(std::fs::read_to_string(folder.out().join("scan.txt")).unwrap().lines().nth(3), Some("2"));
    }

    #[test]
    fn unpacked_files_inside_one_another_share_one_budget() {
        let inner = vec![b'z'; 3000];
        let nested = as_lz(0x10, &as_lz(0x10, &as_lz(0x10, &inner)));
        let mut seen = 0;
        let too_large = visit(&nested, "", &Limits::on_a_device(nested.len() as u64, &never), &mut |_, _| seen += 1);
        assert_eq!((too_large, seen), (1, 1));
    }

    #[test]
    fn a_stopped_scan_leaves_nothing_and_keeps_the_one_before() {
        let folder = Folder::new("stopped");
        let files: Vec<(String, Vec<u8>)> = (0..20).map(|n| (format!("{n}"), one_program(n))).collect();
        let files: Vec<(&str, Vec<u8>)> = files.iter().map(|(name, data)| (name.as_str(), data.clone())).collect();
        let rom = rom_of(&[], &files);
        let asked = std::cell::Cell::new(0);
        let count = || {
            asked.set(asked.get() + 1);
            false
        };
        folder.scan(&rom, &Limits::on_a_device(ROOMY, &count)).unwrap();
        let questions = asked.get();
        assert!(questions > 40);
        let _ = std::fs::remove_dir_all(folder.out());
        for at in 0..questions {
            asked.set(0);
            let stop = || {
                asked.set(asked.get() + 1);
                asked.get() > at
            };
            assert_eq!(folder.scan(&rom, &Limits::on_a_device(ROOMY, &stop)), Err("stopped".to_owned()), "at question {at}");
            assert!(folder.left_in_data().is_empty());
        }
        folder.scan(&rom, &roomy()).unwrap();
        assert!(folder.scan(&rom, &Limits::on_a_device(ROOMY, &|| true)).is_err());
        assert_eq!(folder.left_in_data(), ["vertex"]);
        assert!(folder.out().join("scan.txt").is_file());
    }

    #[test]
    fn long_work_on_one_file_asks_whether_to_stop() {
        let asked = std::cell::Cell::new(0);
        let stop_at_third = || {
            asked.set(asked.get() + 1);
            asked.get() >= 3
        };
        let limits = Limits::on_a_device(ROOMY, &stop_at_third);
        let zeros = vec![0; 16 << 20];
        assert_eq!(next_binary(&zeros, 0, &limits), None);
        assert_eq!(asked.get(), 3);
        for packed in [as_lz(0x10, &zeros[..8 << 20]), as_lz(0x11, &zeros[..8 << 20]), as_yaz0(&zeros[..8 << 20])] {
            asked.set(0);
            visit(&packed, "", &limits, &mut |_, _| panic!("a stopped file was handed on"));
            assert!(asked.get() >= 3);
        }
    }

    #[test]
    fn a_binary_across_two_search_steps_is_found() {
        for at in BETWEEN_QUESTIONS - 5..BETWEEN_QUESTIONS + 5 {
            let mut data = vec![0; BETWEEN_QUESTIONS + 64];
            data[at..at + 4].copy_from_slice(b"DVLB");
            assert_eq!(next_binary(&data, 0, &Limits::DESKTOP), Some(at));
            assert_eq!(next_binary(&data, at + 4, &Limits::DESKTOP), None);
        }
    }

    #[test]
    fn a_file_read_in_pieces_is_whole() {
        let folder = Folder::new("pieces");
        let mut large = vec![0; BETWEEN_QUESTIONS + 100];
        large.extend(one_program(77));
        assert_eq!(folder.scan(&rom_of(&[], &[("large", large)]), &roomy()).unwrap().binaries, 1);
    }

    #[test]
    fn a_scan_replaces_what_an_earlier_one_left() {
        let folder = Folder::new("replaces");
        std::fs::create_dir_all(folder.out()).unwrap();
        std::fs::write(folder.out().join("77.bin"), "old").unwrap();
        std::fs::create_dir_all(folder.0.join("data").join("vertex.new")).unwrap();
        std::fs::write(folder.0.join("data").join("vertex.new").join("88.bin"), "half").unwrap();
        folder.scan(&rom_of(&[], &[("a", one_program(1))]), &roomy()).unwrap();
        assert_eq!(folder.left_in_data(), ["vertex"]);
        let mut names: Vec<String> = std::fs::read_dir(folder.out()).unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect();
        names.sort();
        assert_eq!(names, ["0.bin", "0.pica", "index.tsv", "scan.txt", "vertex.txt"]);
    }

    #[test]
    fn a_game_deleted_meanwhile_is_not_brought_back() {
        let folder = Folder::new("deleted");
        std::fs::remove_dir_all(folder.0.join("data")).unwrap();
        assert!(folder.scan(&rom_of(&[], &[("a", one_program(1))]), &roomy()).is_err());
        assert!(!folder.0.join("data").exists());
    }

    #[test]
    fn neither_the_summary_nor_an_error_names_a_file() {
        let folder = Folder::new("quiet");
        let done = folder.scan(&rom_of(&[], &[("hidden-level", one_program(1))]), &roomy()).unwrap().to_string();
        assert_eq!(done, "1 shader binaries, 1 vertex programs, 0 shaders to prepare, 0 files too large");
        let missing = scan(&folder.0.join("gone.3ds"), &folder.0, &folder.out(), &roomy()).unwrap_err();
        let damaged = folder.scan(b"no game at all", &roomy()).unwrap_err();
        assert!([missing, damaged].iter().all(|error| !error.contains("3ds") && !error.contains("pn-scan")));
    }

    #[test]
    fn shadow_writers_come_first() {
        let folder = Folder::new("shadows");
        let program = one_program(1);
        let key = dvlb(&program, "").unwrap().key();
        let list = |id: &str, lines: &str| {
            std::fs::create_dir_all(folder.0.join("lists").join(id)).unwrap();
            std::fs::write(folder.0.join("lists").join(id).join("shaders.txt"), format!("{}\n{lines}", crate::precache::TITLE_HEADER)).unwrap();
        };
        list("0004000000000001", &format!("{key:016x}:0 2000 c0=9 100=e40103\n{key:016x}:0 2000 c0=8\n"));
        list(&format!("{TITLE_ID:016X}"), &format!("{key:016x}:0 2000 c0=1\n{key:016x}:0 2000 c0=2 100=e40103\n"));
        assert_eq!(folder.scan(&rom_of(&[], &[("a", program)]), &roomy()).unwrap().shaders, 4);
        let text = std::fs::read_to_string(folder.out().join("precache.txt")).unwrap();
        assert_eq!(text.lines().collect::<Vec<_>>(), [crate::precache::HEADER, "0:0 2000 c0=2 100=e40103", "0:0 2000 c0=9 100=e40103", "0:0 2000 c0=1", "0:0 2000 c0=8"]);
    }

    struct Noise(u64);

    impl Noise {
        fn below(&mut self, limit: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 16) as usize % limit
        }
    }

    #[test]
    fn cut_and_damaged_containers_never_panic() {
        let limits = Limits::on_a_device(1 << 20, &never);
        let mut noise = Noise(0x9E37_79B9_7F4A_7C15);
        for (_, wrap) in CONTAINERS {
            let whole = wrap(&one_program(1));
            for length in 0..whole.len() {
                visit(&whole[..length], "", &limits, &mut |_, _| {});
            }
            for _ in 0..4000 {
                let mut damaged = whole.clone();
                for _ in 0..1 + noise.below(4) {
                    let at = noise.below(damaged.len());
                    damaged[at] = [0, 0xFF, 0x7F, noise.below(256) as u8][noise.below(4)];
                }
                visit(&damaged, "", &limits, &mut |data, _| {
                    for at in 0..data.len().min(256) {
                        dvlb(&data[at..], "");
                    }
                });
            }
        }
    }

    #[test]
    fn a_damaged_game_ends_with_a_scan_or_an_error() {
        let folder = Folder::new("damaged");
        let models = [("cgfx", b"CGFX\xFF\xFE\x14\0MTOBTXOBDATA".repeat(20)), ("bch", b"BCH\0\x21\0\0\0\x44\0\0\0".repeat(40)), ("a/b/c", one_program(1)), ("sarc", as_sarc(&one_program(2)))];
        let whole = rom_of(&one_program(3), &models);
        let mut noise = Noise(0x1234_5678_9ABC_DEF1);
        for _ in 0..400 {
            let mut damaged = whole.clone();
            for _ in 0..1 + noise.below(6) {
                let at = noise.below(damaged.len());
                damaged[at] = [0, 0xFF, 0x7F, noise.below(256) as u8][noise.below(4)];
            }
            damaged.truncate(whole.len() - [0, 0, 0, noise.below(whole.len())][noise.below(4)]);
            let done = folder.scan(&damaged, &roomy()).is_ok();
            assert_eq!(done, folder.out().join("scan.txt").is_file());
            assert!(!folder.0.join("data").join("vertex.new").exists());
            let _ = std::fs::remove_dir_all(folder.out());
        }
    }

    #[test]
    fn a_file_list_that_points_in_a_circle_ends() {
        let folder = Folder::new("circle");
        let mut rom = rom_of(&[], &[("a", one_program(1)), ("b", one_program(2)), ("c", one_program(3))]);
        let table = ROMFS_AT + 0x1000 + u32_at(&rom, FILE_TABLE_POINTER).unwrap() as usize;
        let length = u32_at(&rom, FILE_TABLE_POINTER + 4).unwrap() as usize;
        let last = (0..length).step_by(4).rev().find(|at| u32_at(&rom, table + at + 4) == Some(u32::MAX) && u32_at(&rom, table + at + 0x1C) == Some(2)).unwrap();
        rom[table + last + 4..table + last + 8].copy_from_slice(&0u32.to_le_bytes());
        assert_eq!(folder.scan(&rom, &roomy()).unwrap().binaries, 3);
    }
}

fn entries_of(shbin: &Shbin) -> String {
    shbin.entries.iter().map(|e| format!("{}{:x}-{:x}", if e.geometry { "g" } else { "v" }, e.main, e.end)).collect::<Vec<_>>().join(",")
}

fn write_binaries(found: &[Shbin], dir: &Path) -> std::io::Result<()> {
    let mut index = String::new();
    for (n, shbin) in found.iter().enumerate() {
        let one_line_source: String = shbin.source.chars().take(LONGEST_SOURCE).map(|c| if c.is_control() { ' ' } else { c }).collect();
        index += &format!("{n}\t{}\t{}\t{one_line_source}\n", shbin.code.len(), entries_of(shbin));
        let words: Vec<u8> = shbin.code.iter().chain(&shbin.descriptors).flat_map(|w| w.to_le_bytes()).collect();
        std::fs::write(dir.join(format!("{n}.bin")), words)?;
    }
    std::fs::write(dir.join("index.tsv"), index)
}

const LONGEST_SOURCE: usize = 256;
const SCAN_HEADER: &str = "zakuro-scan 1";

#[derive(Debug, PartialEq, Eq)]
pub struct Scan {
    pub binaries: usize,
    pub vertex_programs: usize,
    pub shaders: usize,
    pub too_large: usize,
}

impl std::fmt::Display for Scan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Scan { binaries, vertex_programs, shaders, too_large } = self;
        write!(f, "{binaries} shader binaries, {vertex_programs} vertex programs, {shaders} shaders to prepare, {too_large} files too large")
    }
}

pub fn scan(rom: &Path, lists: &Path, out: &Path, limits: &Limits) -> Result<Scan, String> {
    let unfinished = out.with_extension("new");
    let _ = std::fs::remove_dir_all(&unfinished);
    let scanned = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| scan_into(rom, lists, &unfinished, limits)))
        .unwrap_or_else(|_| Err("the game's files are damaged".to_owned()))
        .and_then(|scan| {
            let _ = std::fs::remove_dir_all(out);
            std::fs::rename(&unfinished, out).map_err(|error| error.to_string())?;
            Ok(scan)
        });
    if scanned.is_err() {
        let _ = std::fs::remove_dir_all(&unfinished);
    }
    scanned
}

fn scan_into(rom: &Path, lists: &Path, dir: &Path, limits: &Limits) -> Result<Scan, String> {
    let failed = |error: std::io::Error| error.to_string();
    let going_on = || if (limits.stopped)() { Err("stopped".to_owned()) } else { Ok(()) };
    let rom_size = std::fs::metadata(rom).map_err(failed)?.len();
    let title = Title::load(rom).map_err(|error| error.to_string())?;
    let found = find(&title, limits);
    going_on()?;
    std::fs::create_dir(dir).map_err(failed)?;
    write_binaries(&found.binaries, dir).map_err(failed)?;
    let vertex_programs = write_vertex_list(&found.binaries, dir).map_err(failed)?;
    let lists = title_lists(lists, title.program_id());
    let lists: Vec<&Path> = lists.iter().map(PathBuf::as_path).collect();
    let shaders = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| crate::precache::write(&title, &found.binaries, dir, &lists, limits)));
    going_on()?;
    let shaders = shaders.map_or(Ok(0), |written| written).map_err(failed)?;
    let scan = Scan { binaries: found.binaries.len(), vertex_programs, shaders, too_large: found.too_large };
    std::fs::write(dir.join("scan.txt"), format!("{SCAN_HEADER}\n{rom_size}\n{}\n{}\n", scan.binaries, scan.too_large)).map_err(failed)?;
    for entry in std::fs::read_dir(dir).map_err(failed)? {
        going_on()?;
        std::fs::OpenOptions::new().write(true).open(entry.map_err(failed)?.path()).and_then(|file| file.sync_all()).map_err(failed)?;
    }
    Ok(scan)
}

fn title_lists(lists: &Path, title: u64) -> Vec<PathBuf> {
    let own = lists.join(format!("{title:016X}")).join("shaders.txt");
    let mut others: Vec<PathBuf> = std::fs::read_dir(lists).into_iter().flatten().flatten().map(|entry| entry.path().join("shaders.txt")).filter(|list| *list != own && list.is_file()).collect();
    others.sort();
    std::iter::once(own).chain(others).collect()
}

pub fn extract(rom: &Path, dir: Option<&Path>, precache: Option<&[&Path]>, say: &dyn Fn(String)) -> Result<(), String> {
    let title = Title::load(rom).map_err(|e| format!("{}: {e}", rom.display()))?;
    let found = find(&title, &Limits::DESKTOP).binaries;
    for (n, shbin) in found.iter().enumerate() {
        say(format!("{n:4} {:5} words {:3} descriptors {} {}", shbin.code.len(), shbin.descriptors.len(), entries_of(shbin), shbin.source));
    }
    if let Some(dir) = dir {
        let _ = std::fs::create_dir_all(dir).and_then(|()| write_binaries(&found, dir));
        match write_vertex_list(&found, dir) {
            Ok(0) => say("no vertex shaders to list".to_owned()),
            Ok(count) => say(format!("{count} vertex shaders listed in {}", dir.join("vertex.txt").display())),
            Err(error) => say(format!("could not write the vertex list: {error}")),
        }
        if let Some(lists) = precache {
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| crate::precache::write(&title, &found, dir, lists, &Limits::DESKTOP))) {
                Ok(Ok(0)) => say("no shaders to precache, they get built as the game needs them".to_owned()),
                Ok(Ok(count)) => say(format!("{count} shaders to precache listed in {}", dir.join("precache.txt").display())),
                Ok(Err(error)) => say(format!("could not write the precache list, the shaders get built as the game needs them: {error}")),
                Err(_) => say("could not work out the shaders to precache, they get built as the game needs them".to_owned()),
            }
        }
    }
    say(format!("{} shader binaries, {} shaders", found.len(), found.iter().map(|s| s.entries.len()).sum::<usize>()));
    Ok(())
}
