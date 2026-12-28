use std::collections::HashSet;
use std::fmt;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::Mutex;

const MEDIA_UNIT: u64 = 0x200;
const NCCH_HEADER_SIZE: u64 = 0x200;
const EXEFS_HEADER_SIZE: u64 = 0x200;
const NONE: u32 = 0xFFFF_FFFF;
const LARGEST_CODE: u64 = 256 << 20;
const LARGEST_ROMFS_TABLE: usize = 64 << 20;
const LONGEST_ROMFS_NAME: usize = 1024;

#[derive(Debug)]
pub struct Error(String);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(error: std::io::Error) -> Error {
        Error(error.to_string())
    }
}

fn error<T>(message: impl Into<String>) -> Result<T, Error> {
    Err(Error(message.into()))
}

fn u16_at(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([bytes[offset], bytes[offset + 1]])
}

pub(crate) fn u32_at(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

fn u64_at(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(bytes[offset..offset + 8].try_into().unwrap())
}

fn ascii(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

#[derive(Debug, Clone, Copy)]
pub struct CodeSetInfo {
    pub address: u32,
    pub num_pages: u32,
    pub size: u32,
}

impl CodeSetInfo {
    fn read(bytes: &[u8], offset: usize) -> CodeSetInfo {
        CodeSetInfo {
            address: u32_at(bytes, offset),
            num_pages: u32_at(bytes, offset + 4),
            size: u32_at(bytes, offset + 8),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ExHeader {
    pub title: String,
    pub compress_code: bool,
    pub text: CodeSetInfo,
    pub rodata: CodeSetInfo,
    pub data: CodeSetInfo,
    #[cfg_attr(not(feature = "verify"), allow(dead_code))]
    pub bss_size: u32,
}

#[derive(Debug, Clone)]
pub struct DirEntry {
    first_child: u32,
    first_file: u32,
    next_sibling: u32,
    pub name: String,
}

#[derive(Debug, Clone)]
pub struct FileEntry {
    next_sibling: u32,
    data_offset: u64,
    pub data_size: u64,
    pub name: String,
}

pub struct RomFs {
    data: u64,
    dirs: Vec<u8>,
    files: Vec<u8>,
}

fn utf16(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
    String::from_utf16_lossy(&units)
}

fn romfs_name_length(entry: &[u8], at: usize) -> Option<usize> {
    Some(u32_at(entry, at) as usize).filter(|&length| length <= LONGEST_ROMFS_NAME)
}

impl RomFs {
    fn dir(&self, offset: u32) -> Option<DirEntry> {
        let at = offset as usize;
        let entry = self.dirs.get(at..at + 0x18)?;
        let length = romfs_name_length(entry, 0x14)?;
        Some(DirEntry {
            next_sibling: u32_at(entry, 0x04),
            first_child: u32_at(entry, 0x08),
            first_file: u32_at(entry, 0x0C),
            name: utf16(self.dirs.get(at + 0x18..at + 0x18 + length)?),
        })
    }

    fn file(&self, offset: u32) -> Option<FileEntry> {
        let at = offset as usize;
        let entry = self.files.get(at..at + 0x20)?;
        let length = romfs_name_length(entry, 0x1C)?;
        Some(FileEntry {
            next_sibling: u32_at(entry, 0x04),
            data_offset: u64_at(entry, 0x08),
            data_size: u64_at(entry, 0x10),
            name: utf16(self.files.get(at + 0x20..at + 0x20 + length)?),
        })
    }

    pub fn root(&self) -> Result<DirEntry, Error> {
        self.dir(0).ok_or(Error("the RomFS has no root".into()))
    }

    pub fn subdirs(&self, dir: &DirEntry) -> Vec<(u32, DirEntry)> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        let mut cursor = dir.first_child;
        while cursor != NONE && seen.insert(cursor) {
            let Some(entry) = self.dir(cursor) else { break };
            let next = entry.next_sibling;
            out.push((cursor, entry));
            cursor = next;
        }
        out
    }

    pub fn files(&self, dir: &DirEntry) -> Vec<(u32, FileEntry)> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        let mut cursor = dir.first_file;
        while cursor != NONE && seen.insert(cursor) {
            let Some(entry) = self.file(cursor) else { break };
            let next = entry.next_sibling;
            out.push((cursor, entry));
            cursor = next;
        }
        out
    }

    pub fn lookup(&self, path: &str) -> Result<FileEntry, Error> {
        let missing = || Error(format!("{path} is not in the RomFS"));
        let mut dir = self.root()?;
        if let Some((_, nameless)) = self.subdirs(&dir).into_iter().find(|(_, d)| d.name.is_empty()) {
            dir = nameless;
        }
        let mut parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
        let name = parts.pop().ok_or_else(missing)?;
        for part in parts {
            dir = self
                .subdirs(&dir)
                .into_iter()
                .find(|(_, d)| d.name.eq_ignore_ascii_case(part))
                .map(|(_, d)| d)
                .ok_or_else(missing)?;
        }
        self.files(&dir)
            .into_iter()
            .find(|(_, f)| f.name.eq_ignore_ascii_case(name))
            .map(|(_, f)| f)
            .ok_or_else(missing)
    }
}

const CIA_HEADER_SIZE: u32 = 0x2020;

fn cia_executable(header: &[u8], mut read: impl FnMut(u64, usize) -> Result<Vec<u8>, Error>) -> Result<u64, Error> {
    let align = |n: u64| n.next_multiple_of(0x40);
    let bitmap = read(0x20, 0x2000)?;
    let tmd_offset = align(align(align(CIA_HEADER_SIZE as u64) + u32_at(header, 0x08) as u64) + u32_at(header, 0x0C) as u64);
    let contents = align(tmd_offset + u32_at(header, 0x10) as u64);
    let tmd = read(tmd_offset, u32_at(header, 0x10) as usize)?;
    let be16 = |at: usize| u16::from_be_bytes([tmd[at], tmd[at + 1]]);
    let be64 = |at: usize| u64::from_be_bytes(tmd[at..at + 8].try_into().unwrap());
    let signature = match u32::from_be_bytes(tmd[..4].try_into().unwrap()) & 0xFFFF {
        0x0000 | 0x0003 => 0x240,
        0x0001 | 0x0004 => 0x140,
        0x0002 | 0x0005 => 0x80,
        _ => return error("the .cia's TMD has an unknown signature"),
    };
    let mut offset = contents;
    for i in 0..be16(signature + 0x9E) as usize {
        let record = signature + 0xC4 + 64 * 0x24 + i * 0x30;
        let index = be16(record + 4) as usize;
        if bitmap[index / 8] & (0x80 >> (index % 8)) == 0 {
            continue;
        }
        if index == 0 {
            if be16(record + 6) & 1 != 0 {
                return error("the .cia is encrypted, it has to be decrypted first");
            }
            return Ok(offset);
        }
        offset = align(offset + be64(record + 8));
    }
    error("the .cia has no executable")
}

pub struct Title {
    file: Mutex<File>,
    program_id: u64,
    pub exheader: ExHeader,
    code: (u64, u64),
    patched: Option<Vec<u8>>,
    pub mod_modules: Vec<Vec<u8>>,
    pub romfs: Option<RomFs>,
}

impl Title {
    pub fn load(path: impl AsRef<Path>) -> Result<Title, Error> {
        Title::open(path.as_ref(), false)
    }

    pub fn with_update(&mut self, path: &Path) -> Result<(), Error> {
        let update = Title::open(path, true)?;
        if update.program_id != self.program_id & 0xFFFF_FFFF | 0x0004_000E_0000_0000 {
            return error(format!("is title {:016X}, not this game's update", update.program_id));
        }
        self.patched = Some(update.code()?);
        self.exheader = update.exheader;
        Ok(())
    }

    fn open(path: &Path, update: bool) -> Result<Title, Error> {
        let mut file = File::open(path)?;
        let size = file.metadata()?.len();
        let read = |file: &mut File, offset: u64, len: usize| -> Result<Vec<u8>, Error> {
            if offset.saturating_add(len as u64) > size {
                return error("the dump is cut short");
            }
            let mut bytes = vec![0; len];
            file.seek(SeekFrom::Start(offset))?;
            file.read_exact(&mut bytes)?;
            Ok(bytes)
        };

        let start = read(&mut file, 0, 0x200)?;
        let ncch = match &start[0x100..0x104] {
            b"NCSD" => u32_at(&start, 0x120) as u64 * MEDIA_UNIT,
            b"NCCH" => 0,
            _ if u32_at(&start, 0) == CIA_HEADER_SIZE => cia_executable(&start, |offset, len| read(&mut file, offset, len))?,
            _ => return error("not a 3DS cartridge image, .cia or executable"),
        };
        let header = read(&mut file, ncch, NCCH_HEADER_SIZE as usize)?;
        if &header[0x100..0x104] != b"NCCH" {
            return error("the executable partition has no NCCH header");
        }
        let flags = &header[0x188..0x190];
        if flags[7] & 0x04 == 0 && flags[3] != 0 {
            return error("the dump is encrypted, it has to be decrypted first");
        }
        let program_id = u64_at(&header, 0x118);
        match program_id >> 32 {
            0x0004_000E if !update => return error("this is an update, not a game: build from the game itself"),
            0x0004_008C => return error("this is downloadable content, not a game: build from the game itself"),
            _ => {}
        }
        let exefs = ncch + u32_at(&header, 0x1A0) as u64 * MEDIA_UNIT;
        let romfs_offset = ncch + u32_at(&header, 0x1B0) as u64 * MEDIA_UNIT;
        let romfs_size = u32_at(&header, 0x1B4) as u64 * MEDIA_UNIT;
        let has_romfs = romfs_size != 0 && flags[7] & 0x02 == 0;
        let need = (ncch + u32_at(&header, 0x104) as u64 * MEDIA_UNIT).min(if has_romfs { romfs_offset + romfs_size } else { exefs + u32_at(&header, 0x1A4) as u64 * MEDIA_UNIT });
        let have = file.metadata()?.len();
        if have < need {
            return error(format!("the dump is cut short, {} of the {} MiB the game needs: dump it again", have >> 20, need.div_ceil(1 << 20)));
        }

        let ex = read(&mut file, ncch + NCCH_HEADER_SIZE, 0x400)?;
        let exheader = ExHeader {
            title: ascii(&ex[..8]),
            compress_code: ex[0x0D] & 1 != 0,
            text: CodeSetInfo::read(&ex, 0x10),
            rodata: CodeSetInfo::read(&ex, 0x20),
            data: CodeSetInfo::read(&ex, 0x30),
            bss_size: u32_at(&ex, 0x3C),
        };

        let table = read(&mut file, exefs, EXEFS_HEADER_SIZE as usize)?;
        let code = table
            .as_chunks::<16>()
            .0
            .iter()
            .take(10)
            .find(|entry| ascii(&entry[..8]) == ".code")
            .map(|entry| (exefs + EXEFS_HEADER_SIZE + u32_at(entry, 8) as u64, u32_at(entry, 12) as u64))
            .ok_or(Error("the ExeFS has no .code".into()))?;

        let romfs = if has_romfs { read_romfs(&mut file, romfs_offset, read).ok() } else { None };
        Ok(Title { file: Mutex::new(file), program_id, exheader, code, patched: None, mod_modules: Vec::new(), romfs })
    }

    pub fn program_id(&self) -> u64 {
        self.program_id
    }

    fn read(&self, offset: u64, len: usize) -> Result<Vec<u8>, Error> {
        let mut file = self.file.lock().map_err(|_| Error("the dump was left half read".into()))?;
        let mut bytes = vec![0; len];
        file.seek(SeekFrom::Start(offset))?;
        file.read_exact(&mut bytes)?;
        Ok(bytes)
    }

    pub fn code(&self) -> Result<Vec<u8>, Error> {
        if let Some(patched) = &self.patched {
            return Ok(patched.clone());
        }
        if self.code.1 > LARGEST_CODE {
            return error("the game's code is larger than a 3DS can hold");
        }
        let raw = self.read(self.code.0, self.code.1 as usize)?;
        let code = if self.exheader.compress_code { decompress(&raw)? } else { raw };
        if gba_virtual_console(&code) {
            return error("a GBA Virtual Console game: the 3DS runs these on its GBA hardware, there is no 3DS code to recompile");
        }
        Ok(code)
    }

    pub fn patch_code(&mut self, code: Vec<u8>) {
        self.patched = Some(code);
    }

    pub fn mii_parts(&self) -> Option<Vec<u8>> {
        let romfs = self.romfs.as_ref()?;
        let mut dirs = vec![romfs.root().ok()?];
        while let Some(dir) = dirs.pop() {
            for (_, file) in romfs.files(&dir) {
                if (0x54..1 << 22).contains(&file.data_size) && self.read_romfs(&file, 0, 0x54).is_some_and(|head| mii_parts(&head, file.data_size)) {
                    return self.read_romfs(&file, 0, file.data_size as usize);
                }
            }
            dirs.extend(romfs.subdirs(&dir).into_iter().map(|(_, dir)| dir));
        }
        None
    }

    pub fn read_romfs(&self, file: &FileEntry, offset: u64, len: usize) -> Option<Vec<u8>> {
        let romfs = self.romfs.as_ref()?;
        let len = len.min(file.data_size.saturating_sub(offset) as usize);
        self.read(romfs.data + file.data_offset + offset, len).ok()
    }
}

pub fn mii_parts(head: &[u8], size: u64) -> bool {
    head.len() >= 0x54 && u32_at(head, 0) == 0x0509_0014 && u32_at(head, 4) == 0x54 && (1..20).all(|k| u32_at(head, 4 * k) <= u32_at(head, 4 * k + 4)) && (u32_at(head, 80) as u64) < size
}

fn read_romfs(
    file: &mut File,
    offset: u64,
    read: impl Fn(&mut File, u64, usize) -> Result<Vec<u8>, Error>,
) -> Result<RomFs, Error> {
    let ivfc = read(file, offset, 0x60)?;
    if &ivfc[..4] != b"IVFC" {
        return error("the RomFS has no IVFC header");
    }
    let master_hash = u32_at(&ivfc, 0x08) as u64;
    let block = 1u64 << u32_at(&ivfc, 0x0C + 2 * 0x18 + 0x10).min(31);
    let level3 = offset + (0x60 + master_hash).next_multiple_of(block);
    let header = read(file, level3, 0x28)?;
    if u32_at(&header, 0) != 0x28 {
        return error("the RomFS level 3 header is not 0x28 bytes");
    }
    let table = |file: &mut File, at: usize| -> Result<Vec<u8>, Error> {
        let length = u32_at(&header, at + 4) as usize;
        if length > LARGEST_ROMFS_TABLE {
            return error("the RomFS has a table no game needs");
        }
        read(file, level3 + u32_at(&header, at) as u64, length)
    };
    Ok(RomFs {
        dirs: table(file, 0x0C)?,
        files: table(file, 0x1C)?,
        data: level3 + u32_at(&header, 0x24) as u64,
    })
}

fn gba_virtual_console(code: &[u8]) -> bool {
    code.len() >= 16 && &code[code.len() - 16..code.len() - 12] == b".CAA" && u32_at(code, code.len() - 12) == 1
}

pub fn decompress(compressed: &[u8]) -> Result<Vec<u8>, Error> {
    let size = compressed.len();
    if size < 8 {
        return error("compressed code shorter than its footer");
    }
    let out_size = size + u32_at(compressed, size - 4) as usize;
    let footer = u32_at(compressed, size - 8);
    let footer_size = (footer >> 24) as usize;
    let span = (footer & 0x00FF_FFFF) as usize;
    if footer_size > size || span > size {
        return error("the compressed code's footer points outside it");
    }
    if out_size as u64 > LARGEST_CODE {
        return error("the compressed code unpacks to more than a 3DS can hold");
    }

    let mut out = vec![0u8; out_size];
    out[..size].copy_from_slice(compressed);
    let mut index = size - footer_size;
    let stop = size - span;
    let mut cursor = out_size;
    while index > stop {
        index -= 1;
        let mut control = compressed[index];
        for _ in 0..8 {
            if index <= stop || index == 0 || cursor == 0 {
                break;
            }
            if control & 0x80 != 0 {
                if index < 2 {
                    return error("a back reference is cut short");
                }
                index -= 2;
                let pair = u16_at(compressed, index) as usize;
                let (length, distance) = ((pair >> 12) + 3, (pair & 0xFFF) + 2);
                if cursor < length {
                    return error("a run goes past the start");
                }
                for _ in 0..length {
                    let from = cursor + distance;
                    let byte = *out.get(from).ok_or(Error("a run reads past the end".into()))?;
                    cursor -= 1;
                    out[cursor] = byte;
                }
            } else {
                index -= 1;
                cursor -= 1;
                out[cursor] = compressed[index];
            }
            control <<= 1;
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_update_repacked_as_a_cartridge_is_refused() {
        let mut image = vec![0; 0x400];
        image[0x100..0x104].copy_from_slice(b"NCSD");
        image[0x120] = 1;
        image[0x300..0x304].copy_from_slice(b"NCCH");
        image[0x318..0x320].copy_from_slice(&0x0004_000E_001C_7700u64.to_le_bytes());
        let path = std::env::temp_dir().join(format!("pn-update-{}.3ds", std::process::id()));
        std::fs::write(&path, &image).unwrap();
        let refused = Title::load(&path).err().map(|error| error.to_string());
        std::fs::remove_file(&path).unwrap();
        assert!(refused.as_deref().is_some_and(|error| error.contains("an update")), "{refused:?}");
    }

    fn tables(dirs: &[[u32; 6]], files: &[[u32; 8]]) -> RomFs {
        let bytes = |words: Vec<u32>| words.iter().flat_map(|word| word.to_le_bytes()).collect();
        RomFs { data: 0, dirs: bytes(dirs.concat()), files: bytes(files.concat()) }
    }

    #[test]
    fn entries_in_a_circle_are_listed_once() {
        let (folder, file) = (0x18, 0x20);
        let around = tables(&[[0, NONE, folder, 0, NONE, 0], [0, 2 * folder, NONE, NONE, NONE, 0], [0, folder, NONE, NONE, NONE, 0]], &[[0, file, 0, 0, 0, 0, NONE, 0], [0, 0, 0, 0, 0, 0, NONE, 0]]);
        let root = around.root().unwrap();
        assert_eq!(around.subdirs(&root).iter().map(|(at, _)| *at).collect::<Vec<_>>(), [folder, 2 * folder]);
        assert_eq!(around.files(&root).iter().map(|(at, _)| *at).collect::<Vec<_>>(), [0, file]);
        let itself = tables(&[[0, 0, 0, 0, NONE, 0]], &[[0, 0, 0, 0, 0, 0, NONE, 0]]);
        let root = itself.root().unwrap();
        assert_eq!((itself.subdirs(&root).len(), itself.files(&root).len()), (1, 1));
    }

    #[test]
    fn a_name_longer_than_any_game_s_ends_the_list() {
        let mut long = tables(&[[0, NONE, NONE, 0, NONE, 0]], &[[0, NONE, 0, 0, 0, 0, NONE, LONGEST_ROMFS_NAME as u32 + 1]]);
        long.files.resize(0x1000, 0);
        assert!(long.files(&long.root().unwrap()).is_empty());
        long.files[0x1C..0x20].copy_from_slice(&(LONGEST_ROMFS_NAME as u32).to_le_bytes());
        assert_eq!(long.files(&long.root().unwrap()).len(), 1);
    }

    fn image(patches: &[(usize, u32)]) -> std::path::PathBuf {
        static MADE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let mut image = vec![0; 0x1000];
        image[0x100..0x104].copy_from_slice(b"NCCH");
        image[0x18F] = 4;
        image[0x600..0x605].copy_from_slice(b".code");
        image[0xA00..0xA04].copy_from_slice(b"IVFC");
        for &(at, word) in [(0x1A0, 3), (0x1B0, 5), (0x1B4, 3), (0x60C, 0x100), (0xC00, 0x28), (0xC10, 0x18)].iter().chain(patches) {
            image[at..at + 4].copy_from_slice(&u32::to_le_bytes(word));
        }
        let made = MADE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("pn-sizes-{}-{made}.3ds", std::process::id()));
        std::fs::write(&path, image).unwrap();
        path
    }

    #[test]
    fn oversized_header_sizes_are_refused() {
        const ROMFS_BLOCK: usize = 0xA00 + 0x4C;
        const TABLE_SIZES: [usize; 2] = [0xC10, 0xC20];
        const CODE_SIZE: usize = 0x60C;
        let opened = |patches: &[(usize, u32)]| {
            let path = image(&[&[(ROMFS_BLOCK, 9)], patches].concat());
            let title = Title::load(&path);
            let _ = std::fs::remove_file(path);
            title.unwrap()
        };
        let whole = opened(&[]);
        assert!(whole.romfs.is_some() && whole.code().is_ok_and(|code| code.len() == 0x100));
        for table in TABLE_SIZES {
            for size in [0x2000, LARGEST_ROMFS_TABLE as u32 + 1, u32::MAX] {
                assert!(opened(&[(table, size)]).romfs.is_none(), "{table:x} {size:x}");
            }
        }
        for size in [0x2000, LARGEST_CODE as u32 + 1, u32::MAX] {
            assert!(opened(&[(CODE_SIZE, size)]).code().is_err(), "{size:x}");
        }
    }

    #[test]
    fn code_that_unpacks_past_a_3ds_is_refused() {
        let mut packed = vec![0; 16];
        packed[8..12].copy_from_slice(&(8u32 << 24 | 8).to_le_bytes());
        packed[12..].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(decompress(&packed).is_err());
        packed[12..].copy_from_slice(&16u32.to_le_bytes());
        assert_eq!(decompress(&packed).unwrap().len(), 32);
    }

    #[test]
    fn mii_parts_are_known_by_their_header() {
        let words = |words: [u32; 21]| words.iter().flat_map(|word| word.to_le_bytes()).collect::<Vec<u8>>();
        let console = words([0x0509_0014, 0x54, 0x7D0, 0x2CDC, 0x5F14, 0xA848, 0xA894, 0x76E80, 0x7C1C8, 0x7C790, 0x7DF24, 0x7E92C, 0xBCC1C, 0xC2964, 0xC31B0, 0xC5E68, 0xD0F80, 0xD9034, 0xD90F4, 0xFE2B8, 0xFF728]);
        let placeholder = words([0x0509_0014, 0x54, 0x6C, 0x494, 0xA6C, 0xE94, 0xED4, 0x657C, 0x69D4, 0x6EA4, 0x6EF4, 0x710C, 0x7BBC, 0x7FE4, 0x8070, 0x8288, 0x84A0, 0x8634, 0x8694, 0x8CF8, 0x8E08]);
        assert!(mii_parts(&console, 1_083_400));
        assert!(mii_parts(&placeholder, 73_448));
        assert!(!mii_parts(&console, 0xFF728));
        let mut shuffled = console.clone();
        shuffled[8..16].rotate_left(4);
        assert!(!mii_parts(&shuffled, 1_083_400));
        assert!(!mii_parts(&console[..0x50], 1_083_400));
    }

    #[test]
    fn gba_virtual_console_code_is_told_apart() {
        let mut code = vec![0; 64];
        code[48..52].copy_from_slice(b".CAA");
        code[52] = 1;
        assert!(gba_virtual_console(&code));
        code[52] = 0;
        assert!(!gba_virtual_console(&code));
        assert!(!gba_virtual_console(b".CAA"));
    }

    #[test]
    fn backwards_lzss_decompresses() {
        let mut stream = vec![0xFF, 0xFF];
        stream.extend_from_slice(&0x0000u16.to_le_bytes());
        stream.extend_from_slice(b"abc");
        stream.push(0b0001_0000);
        let span = (stream.len() + 8 - 2) as u32;
        stream.extend_from_slice(&((8u32 << 24) | span).to_le_bytes());
        stream.extend_from_slice(&3u32.to_le_bytes());
        let out = decompress(&stream).unwrap();
        assert_eq!(&out[out.len() - 6..], b"abcabc");
    }
}
