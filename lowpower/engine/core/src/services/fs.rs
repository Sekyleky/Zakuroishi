use serde::{Deserialize, Serialize};

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use zakuro_common::result::{errors, ResultCode};

use crate::kernel::ipc::{CommandBuffer, Header};
use crate::kernel::thread::nanos_to_ticks;
use crate::services::host_archive::{self, DirectoryEntry, FormatInfo, HostArchive};
use crate::kernel::object::{ClientSession, KObject};
use crate::services::Target;
use crate::System;

pub const ARCHIVE_SELF_NCCH: u32 = 0x0000_0003;
pub const ARCHIVE_SAVEDATA: u32 = 0x0000_0004;
pub const ARCHIVE_EXTDATA: u32 = 0x0000_0006;
pub const ARCHIVE_SHARED_EXTDATA: u32 = 0x0000_0007;
pub const ARCHIVE_SYSTEM_SAVEDATA: u32 = 0x0000_0008;
pub const ARCHIVE_SDMC: u32 = 0x0000_0009;
pub const ARCHIVE_NCCH: u32 = 0x2345_678A;
pub const ARCHIVE_OTHER_SAVEDATA: u32 = 0x5678_90B2;
pub const ARCHIVE_OTHER_SAVEDATA_PERMITTED: u32 = 0x5678_90B4;

const MEDIA_NAND: u8 = 0;
const MEDIA_GAMECARD: u8 = 2;

const SHARED_DATA_ARCHIVE: u32 = 0x0004_009B;
const SYSTEM_DATA_ARCHIVE: u32 = 0x0004_00DB;

const SYSTEM_FILE_MII_DATA: u32 = 0x0001_0202;
const SYSTEM_FILE_BAD_WORD_LIST: u32 = 0x0001_0302;
const SYSTEM_FILE_REGION_MANIFEST: u32 = 0x0001_0402;
const SYSTEM_FILE_TLS_ROOT_CERTIFICATES: u32 = 0x0001_0602;
const SYSTEM_FILE_SHARED_FONT: u32 = 0x0001_4002;

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct NcchArchivePath {
    pub low_program_id: u32,
    pub high_program_id: u32,
    pub media_type: u8,
}

impl NcchArchivePath {
    fn decode(system: &mut System, path_size: u32, path_ptr: u32) -> Option<NcchArchivePath> {
        use zakuro_cpu::Bus;
        if path_size < 12 {
            return None;
        }
        Some(NcchArchivePath {
            low_program_id: system.memory.read32(path_ptr),
            high_program_id: system.memory.read32(path_ptr + 4),
            media_type: system.memory.read8(path_ptr + 8),
        })
    }

    fn system_file_name(&self) -> Option<&'static str> {
        match (self.high_program_id, self.low_program_id) {
            (SHARED_DATA_ARCHIVE, SYSTEM_FILE_MII_DATA) => Some("Mii data"),
            (SHARED_DATA_ARCHIVE, SYSTEM_FILE_REGION_MANIFEST) => Some("region manifest"),
            (SHARED_DATA_ARCHIVE, SYSTEM_FILE_TLS_ROOT_CERTIFICATES) => {
                Some("TLS root certificates")
            }
            (SHARED_DATA_ARCHIVE, SYSTEM_FILE_SHARED_FONT) => Some("shared font"),
            (SYSTEM_DATA_ARCHIVE, SYSTEM_FILE_BAD_WORD_LIST) => Some("bad word list"),
            _ => None,
        }
    }
}

pub const PATH_INVALID: u32 = 0;
pub const PATH_EMPTY: u32 = 1;
pub const PATH_BINARY: u32 = 2;
pub const PATH_ASCII: u32 = 3;
pub const PATH_UTF16: u32 = 4;

const SELF_NCCH_ROMFS: u32 = 0;
const SELF_NCCH_CODE: u32 = 1;
const SELF_NCCH_EXEFS: u32 = 2;
const SELF_NCCH_UPDATE_ROMFS: u32 = 5;

const OPEN_CREATE: u32 = 1 << 2;

const DIRECTORY_ENTRY_SIZE: u32 = 0x228;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum FileBacking {
    RomImage { offset: u64, size: u64 },
    UpdateImage { offset: u64, size: u64 },
    Host(PathBuf),
    Memory(Vec<u8>),
    Mods { size: u64 },
}

impl FileBacking {
    pub fn size(&self) -> u64 {
        match self {
            FileBacking::RomImage { size, .. } | FileBacking::UpdateImage { size, .. } => *size,
            FileBacking::Host(path) => host_archive::size_of(path),
            FileBacking::Memory(data) => data.len() as u64,
            FileBacking::Mods { size } => *size,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpenFile {
    pub path: String,
    pub backing: FileBacking,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpenArchive {
    pub id: u32,
    pub ncch_path: Option<NcchArchivePath>,
    pub host: Option<HostArchive>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpenDirectory {
    entries: Vec<DirectoryEntry>,
    cursor: usize,
}

#[derive(Serialize, Deserialize)]
pub struct FsState {
    #[serde(skip)]
    pub user_dir: PathBuf,
    pub archives: HashMap<u64, OpenArchive>,
    pub next_archive: u64,
    pub files: HashMap<u32, OpenFile>,
    pub next_file: u32,
    pub directories: HashMap<u32, OpenDirectory>,
    pub next_directory: u32,
    pub priority: u32,
    pub busy_until: [u64; 2],
    #[serde(skip)]
    pub mods: Option<std::sync::Arc<zakuro_fs::overlay::Overlay>>,
}

impl Default for FsState {
    fn default() -> Self {
        FsState {
            user_dir: PathBuf::from("user"),
            archives: HashMap::new(),
            next_archive: 0,
            files: HashMap::new(),
            next_file: 0,
            directories: HashMap::new(),
            next_directory: 0,
            busy_until: [0; 2],
            mods: None,
            priority: 0,
        }
    }
}

impl FsState {
    fn add_archive(&mut self, archive: OpenArchive) -> u64 {
        self.next_archive += 1;
        let handle = self.next_archive;
        self.archives.insert(handle, archive);
        handle
    }

    fn add_file(&mut self, file: OpenFile) -> u32 {
        self.next_file += 1;
        let id = self.next_file;
        self.files.insert(id, file);
        id
    }

    fn add_directory(&mut self, directory: OpenDirectory) -> u32 {
        self.next_directory += 1;
        let id = self.next_directory;
        self.directories.insert(id, directory);
        id
    }
}

pub fn handle(
    system: &mut System,
    buffer: &CommandBuffer,
    header: Header,
    target: &Target,
) -> bool {
    if let Target::Service { name, subhandle } = target {
        match name.as_str() {
            "FSFile" => return file_command(system, buffer, header, *subhandle),
            "FSDirectory" => return directory_command(system, buffer, header, *subhandle),
            _ => {}
        }
    }
    user_command(system, buffer, header)
}

fn reply_result(system: &mut System, buffer: &CommandBuffer, command: u16, result: Result<(), ResultCode>) {
    match result {
        Ok(()) => buffer.reply(&mut system.memory, command, &[]),
        Err(code) => buffer.reply_error(&mut system.memory, command, code.0),
    }
}

fn path_bytes(system: &mut System, size: u32, pointer: u32) -> Vec<u8> {
    let mut bytes = vec![0u8; size.min(0x400) as usize];
    system.memory.read_bytes(pointer, &mut bytes);
    bytes
}

fn host_archive_for(system: &System, archive_id: u32, path: &[u8]) -> Option<HostArchive> {
    let base = &system.services.fs.user_dir;
    let word = |i: usize| {
        path.get(i..i + 4)
            .map_or(0, |b| u32::from_le_bytes(b.try_into().unwrap()))
    };
    match archive_id {
        ARCHIVE_SAVEDATA => Some(HostArchive::save_data(base, system.kernel.program_id)),
        ARCHIVE_EXTDATA | ARCHIVE_SHARED_EXTDATA => {
            let id = word(4) as u64 | ((word(8) as u64) << 32);
            Some(HostArchive::ext_data(base, id, archive_id == ARCHIVE_SHARED_EXTDATA))
        }
        ARCHIVE_SYSTEM_SAVEDATA => {
            let id = word(4) as u64 | ((word(0) as u64) << 32);
            Some(HostArchive::system_save_data(base, id))
        }
        ARCHIVE_SDMC => Some(HostArchive::sdmc(base)),
        ARCHIVE_OTHER_SAVEDATA => Some(HostArchive::save_data(base, word(4) as u64 | ((word(8) as u64) << 32))),
        ARCHIVE_OTHER_SAVEDATA_PERMITTED => {
            Some(HostArchive::save_data(base, 0x0004_0000_0000_0000 | (word(4) as u64) << 8))
        }
        _ => None,
    }
}

fn open_host_archive(system: &System, archive_id: u32, path: &[u8]) -> Result<HostArchive, ResultCode> {
    let archive = host_archive_for(system, archive_id, path).ok_or(errors::FS_NOT_FOUND)?;
    if archive_id == ARCHIVE_SDMC {
        let _ = std::fs::create_dir_all(archive.resolve("").unwrap_or_default());
        return Ok(archive);
    }
    let id = path.get(4..8).map_or(0, |b| u32::from_le_bytes(b.try_into().unwrap()));
    if archive_id == ARCHIVE_SHARED_EXTDATA && id == PLAY_COINS {
        if !archive.exists() {
            make_play_coins(&archive, system.config.play_coins)?;
        }
        make_mii_database(&archive, &system.config.user_name)?;
    }
    if archive.exists() {
        return Ok(archive);
    }
    Err(match archive_id {
        ARCHIVE_EXTDATA => errors::FS_NOT_FOUND_INVALID_STATE,
        _ => errors::FS_NOT_FORMATTED,
    })
}

const PLAY_COINS: u32 = 0xF000_000B;

fn make_mii_database(archive: &HostArchive, name: &str) -> Result<(), ResultCode> {
    let file = archive.resolve("CFL_DB.dat")?;
    let empty = match std::fs::read(&file) {
        Ok(db) => db.get(8..8 + 100 * 0x5C).is_some_and(|miis| miis.iter().all(|&byte| byte == 0)),
        Err(error) => error.kind() == std::io::ErrorKind::NotFound,
    };
    if !empty {
        return Ok(());
    }
    std::fs::write(file, super::mii_selector::database(name)).map_err(|_| errors::FS_NOT_FORMATTED)
}

pub const FIRST_PLAY_COINS: u16 = 42;
const PLAY_COINS_MAGIC: u32 = 0x4F00;

fn make_play_coins(archive: &HostArchive, count: u16) -> Result<(), ResultCode> {
    archive.format(FormatInfo::default())?;
    let mut coins = Vec::with_capacity(20);
    coins.extend_from_slice(&PLAY_COINS_MAGIC.to_le_bytes());
    coins.extend_from_slice(&count.to_le_bytes());
    coins.extend_from_slice(&[0; 10]);
    coins.extend_from_slice(&2014u16.to_le_bytes());
    coins.extend_from_slice(&[12, 29]);
    let file = archive.resolve("gamecoin.dat")?;
    std::fs::write(file, coins).map_err(|_| errors::FS_NOT_FORMATTED)
}

fn play_coins_file(data_dir: &Path) -> PathBuf {
    HostArchive::ext_data(&data_dir.join("user"), PLAY_COINS as u64, true).resolve("gamecoin.dat").unwrap_or_default()
}

pub fn play_coins(data_dir: &Path) -> Option<u16> {
    let file = std::fs::read(play_coins_file(data_dir)).ok()?;
    let head = file.get(..6)?;
    (head[..4] == PLAY_COINS_MAGIC.to_le_bytes()).then(|| u16::from_le_bytes([head[4], head[5]]))
}

pub fn set_play_coins(data_dir: &Path, count: u16) {
    let path = play_coins_file(data_dir);
    let Ok(mut file) = std::fs::read(&path) else { return };
    if file.len() < 6 || file[..4] != PLAY_COINS_MAGIC.to_le_bytes() || file[4..6] == count.to_le_bytes() {
        return;
    }
    file[4..6].copy_from_slice(&count.to_le_bytes());
    if let Err(error) = std::fs::write(&path, file) {
        log::warn!("fs: could not write {}, {error}", path.display());
    }
}

fn archive_of(system: &System, handle: u64) -> Result<HostArchive, ResultCode> {
    match system.services.fs.archives.get(&handle) {
        Some(OpenArchive { host: Some(host), .. }) => Ok(host.clone()),
        Some(_) => Err(errors::FS_UNEXPECTED_FILE_OR_DIRECTORY),
        None => Err(errors::FS_ARCHIVE_NOT_MOUNTED),
    }
}

fn user_command(system: &mut System, buffer: &CommandBuffer, header: Header) -> bool {
    let command = header.command_id();
    match command {
        0x0801 | 0x0861 => {
            buffer.reply(&mut system.memory, command, &[]);
            true
        }

        0x0802 => {
            let archive = read_u64(system, buffer, 2);
            let path_type = buffer.get(&mut system.memory, 4);
            let path_size = buffer.get(&mut system.memory, 5);
            let flags = buffer.get(&mut system.memory, 6);
            let path_ptr = buffer.get(&mut system.memory, 9);
            let open = system.services.fs.archives.get(&archive).cloned();

            let result = match open {
                Some(OpenArchive { host: Some(host), .. }) => {
                    open_host_file(system, &host, path_type, path_size, path_ptr, flags)
                }
                Some(open) => {
                    open_file(system, open.id, open.ncch_path, path_type, path_size, path_ptr)
                        .ok_or(errors::FS_NOT_FOUND)
                }
                None => Err(errors::FS_ARCHIVE_NOT_MOUNTED),
            };
            reply_with_file(system, buffer, command, result);
            true
        }

        0x0803 => {
            let archive_id = buffer.get(&mut system.memory, 2);
            let archive_path_size = buffer.get(&mut system.memory, 4);
            let file_path_type = buffer.get(&mut system.memory, 5);
            let file_path_size = buffer.get(&mut system.memory, 6);
            let flags = buffer.get(&mut system.memory, 7);
            let archive_path_ptr = buffer.get(&mut system.memory, 10);
            let file_path_ptr = buffer.get(&mut system.memory, 12);

            let archive_path = path_bytes(system, archive_path_size, archive_path_ptr);
            let result = if host_archive_for(system, archive_id, &archive_path).is_some() {
                open_host_archive(system, archive_id, &archive_path).and_then(|host| {
                    open_host_file(system, &host, file_path_type, file_path_size, file_path_ptr, flags)
                })
            } else {
                let ncch_path = if archive_id == ARCHIVE_NCCH {
                    NcchArchivePath::decode(system, archive_path_size, archive_path_ptr)
                } else {
                    None
                };
                open_file(system, archive_id, ncch_path, file_path_type, file_path_size, file_path_ptr)
                    .ok_or(errors::FS_NOT_FOUND)
            };
            reply_with_file(system, buffer, command, result);
            true
        }

        0x0804 | 0x0806 | 0x0807 => {
            let archive = read_u64(system, buffer, 2);
            let path_type = buffer.get(&mut system.memory, 4);
            let path_size = buffer.get(&mut system.memory, 5);
            let path_ptr = buffer.get(&mut system.memory, 7);
            let path = decode_path(system, path_type, path_size, path_ptr);
            let result = archive_of(system, archive).and_then(|host| match command {
                0x0804 => host.delete_file(&path),
                _ => host.delete_directory(&path, command == 0x0807),
            });
            log::debug!("fs: delete '{path}' (command 0x{command:04X}) -> {result:?}");
            reply_result(system, buffer, command, result);
            true
        }

        0x0805 | 0x080A => {
            let source_archive = read_u64(system, buffer, 2);
            let source_type = buffer.get(&mut system.memory, 4);
            let source_size = buffer.get(&mut system.memory, 5);
            let dest_type = buffer.get(&mut system.memory, 8);
            let dest_size = buffer.get(&mut system.memory, 9);
            let source_ptr = buffer.get(&mut system.memory, 11);
            let dest_ptr = buffer.get(&mut system.memory, 13);
            let source = decode_path(system, source_type, source_size, source_ptr);
            let dest = decode_path(system, dest_type, dest_size, dest_ptr);
            let result = archive_of(system, source_archive).and_then(|host| {
                if command == 0x0805 {
                    host.rename_file(&source, &dest)
                } else {
                    host.rename_directory(&source, &dest)
                }
            });
            log::debug!("fs: rename '{source}' -> '{dest}' -> {result:?}");
            reply_result(system, buffer, command, result);
            true
        }

        0x0808 => {
            let archive = read_u64(system, buffer, 2);
            let path_type = buffer.get(&mut system.memory, 4);
            let path_size = buffer.get(&mut system.memory, 5);
            let size = read_u64(system, buffer, 7);
            let path_ptr = buffer.get(&mut system.memory, 10);
            let path = decode_path(system, path_type, path_size, path_ptr);
            let result = archive_of(system, archive).and_then(|host| host.create_file(&path, size));
            log::debug!("fs: create file '{path}' of 0x{size:X} bytes -> {result:?}");
            reply_result(system, buffer, command, result);
            true
        }

        0x0809 => {
            let archive = read_u64(system, buffer, 2);
            let path_type = buffer.get(&mut system.memory, 4);
            let path_size = buffer.get(&mut system.memory, 5);
            let path_ptr = buffer.get(&mut system.memory, 8);
            let path = decode_path(system, path_type, path_size, path_ptr);
            let result = archive_of(system, archive).and_then(|host| host.create_directory(&path));
            log::debug!("fs: create directory '{path}' -> {result:?}");
            reply_result(system, buffer, command, result);
            true
        }

        0x080B => {
            let archive = read_u64(system, buffer, 1);
            let path_type = buffer.get(&mut system.memory, 3);
            let path_size = buffer.get(&mut system.memory, 4);
            let path_ptr = buffer.get(&mut system.memory, 6);
            let path = decode_path(system, path_type, path_size, path_ptr);
            match archive_of(system, archive).and_then(|host| host.list(&path)) {
                Ok(entries) => {
                    log::debug!("fs: opened directory '{path}' ({} entries)", entries.len());
                    let id = system
                        .services
                        .fs
                        .add_directory(OpenDirectory { entries, cursor: 0 });
                    let handle = make_session(system, "FSDirectory", id);
                    buffer.reply_with_handle(&mut system.memory, command, handle);
                }
                Err(code) => {
                    log::debug!("fs: directory '{path}' -> {code:?}");
                    buffer.reply_error(&mut system.memory, command, code.0);
                }
            }
            true
        }

        0x080C => {
            let archive_id = buffer.get(&mut system.memory, 1);
            let path_size = buffer.get(&mut system.memory, 3);
            let path_ptr = buffer.get(&mut system.memory, 5);
            let path = path_bytes(system, path_size, path_ptr);

            let host = if host_archive_for(system, archive_id, &path).is_some() {
                match open_host_archive(system, archive_id, &path) {
                    Ok(host) => Some(host),
                    Err(code) => {
                        log::debug!("fs: archive 0x{archive_id:08X} {path:02X?} -> {code:?}");
                        buffer.reply_error(&mut system.memory, command, code.0);
                        return true;
                    }
                }
            } else {
                None
            };
            let ncch_path = if archive_id == ARCHIVE_NCCH {
                NcchArchivePath::decode(system, path_size, path_ptr)
            } else {
                None
            };
            let handle = system.services.fs.add_archive(OpenArchive {
                id: archive_id,
                ncch_path,
                host,
            });
            log::debug!("fs: opened archive 0x{archive_id:08X} -> {handle}");
            buffer.set(&mut system.memory, 0, Header::new(command, 3, 0).0);
            buffer.set(&mut system.memory, 1, 0);
            buffer.set(&mut system.memory, 2, handle as u32);
            buffer.set(&mut system.memory, 3, (handle >> 32) as u32);
            true
        }

        0x080D => {
            let descriptors: Vec<u32> = (6..10).map(|i| buffer.get(&mut system.memory, i)).collect();
            buffer.set(&mut system.memory, 0, Header::new(command, 1, 4).0);
            buffer.set(&mut system.memory, 1, 0);
            for (i, word) in descriptors.into_iter().enumerate() {
                buffer.set(&mut system.memory, 2 + i as u32, word);
            }
            true
        }

        0x080E => {
            let archive = read_u64(system, buffer, 1);
            system.services.fs.archives.remove(&archive);
            buffer.reply(&mut system.memory, command, &[]);
            true
        }

        0x080F => {
            let info = FormatInfo {
                total_size: buffer.get(&mut system.memory, 1).wrapping_mul(512),
                directories: buffer.get(&mut system.memory, 2),
                files: buffer.get(&mut system.memory, 3),
                duplicate_data: buffer.get(&mut system.memory, 6) & 0xFF != 0,
            };
            let archive = HostArchive::save_data(&system.services.fs.user_dir, system.kernel.program_id);
            let result = archive.format(info);
            reply_result(system, buffer, command, result);
            true
        }

        0x084C => {
            let archive_id = buffer.get(&mut system.memory, 1);
            let path_size = buffer.get(&mut system.memory, 3);
            let info = FormatInfo {
                total_size: buffer.get(&mut system.memory, 4).wrapping_mul(512),
                directories: buffer.get(&mut system.memory, 5),
                files: buffer.get(&mut system.memory, 6),
                duplicate_data: buffer.get(&mut system.memory, 9) & 0xFF != 0,
            };
            let path_ptr = buffer.get(&mut system.memory, 11);
            let path = path_bytes(system, path_size, path_ptr);
            let result = match host_archive_for(system, archive_id, &path) {
                Some(archive) if archive_id == ARCHIVE_SAVEDATA => archive.format(info),
                _ => Err(errors::FS_INVALID_PATH),
            };
            log::debug!("fs: format archive 0x{archive_id:08X} with {info:?} -> {result:?}");
            reply_result(system, buffer, command, result);
            true
        }

        0x0812 => {
            let free: u64 = 512 * 1024 * 1024;
            buffer.reply(&mut system.memory, command, &[free as u32, (free >> 32) as u32]);
            true
        }

        0x0813 => {
            buffer.reply(&mut system.memory, command, &[0]);
            true
        }

        0x0814 | 0x0815 | 0x0849 => {
            buffer.reply(&mut system.memory, command, &[0x200, 0x4000, 0x8_0000, 0x8_0000]);
            true
        }

        0x0817 | 0x0818 | 0x0821 => {
            buffer.reply(&mut system.memory, command, &[1]);
            true
        }

        0x083D => {
            buffer.reply(&mut system.memory, command, &[1]);
            true
        }

        0x0840 | 0x085A | 0x085D => {
            buffer.reply(&mut system.memory, command, &[]);
            true
        }

        0x0845 => {
            let archive_id = buffer.get(&mut system.memory, 1);
            let path_size = buffer.get(&mut system.memory, 3);
            let path_ptr = buffer.get(&mut system.memory, 5);
            let path = path_bytes(system, path_size, path_ptr);
            match host_archive_for(system, archive_id, &path).and_then(|a| a.format_info()) {
                Some(info) => buffer.reply(
                    &mut system.memory,
                    command,
                    &[info.total_size, info.directories, info.files, info.duplicate_data as u32],
                ),
                None => {
                    log::debug!("fs: format info of archive 0x{archive_id:08X}: not formatted");
                    buffer.reply_error(&mut system.memory, command, errors::FS_NOT_FORMATTED.0);
                }
            }
            true
        }

        0x0830 | 0x0851 => {
            let path: Vec<u8> = (1..4)
                .flat_map(|i| buffer.get(&mut system.memory, i).to_le_bytes())
                .collect();
            let info = FormatInfo {
                total_size: 0,
                directories: buffer.get(&mut system.memory, 5),
                files: buffer.get(&mut system.memory, 6),
                duplicate_data: false,
            };
            let icon = if command == 0x0830 { 7 } else { 10 };
            let icon_descriptor = buffer.get(&mut system.memory, icon);
            let icon_ptr = buffer.get(&mut system.memory, icon + 1);
            let result = match host_archive_for(system, ARCHIVE_EXTDATA, &path) {
                Some(archive) if archive.exists() => Ok(()),
                Some(archive) => archive.format(info),
                None => Err(errors::FS_INVALID_PATH),
            };
            log::debug!("fs: create extra data {path:02X?} -> {result:?}");
            buffer.set(&mut system.memory, 0, Header::new(command, 1, 2).0);
            buffer.set(&mut system.memory, 1, result.err().map_or(0, |code| code.0));
            buffer.set(&mut system.memory, 2, icon_descriptor);
            buffer.set(&mut system.memory, 3, icon_ptr);
            true
        }

        0x0835 | 0x0852 => {
            let mut path: Vec<u8> = (1..if command == 0x0835 { 3 } else { 4 })
                .flat_map(|i| buffer.get(&mut system.memory, i).to_le_bytes())
                .collect();
            path.resize(12, 0);
            let result = host_archive_for(system, ARCHIVE_EXTDATA, &path)
                .ok_or(errors::FS_INVALID_PATH)
                .and_then(|archive| archive.delete());
            reply_result(system, buffer, command, result);
            true
        }

        0x0862 => {
            system.services.fs.priority = buffer.get(&mut system.memory, 1);
            buffer.reply(&mut system.memory, command, &[]);
            true
        }
        0x0863 => {
            let priority = system.services.fs.priority;
            buffer.reply(&mut system.memory, command, &[priority]);
            true
        }

        0x086E => {
            buffer.reply(&mut system.memory, command, &[]);
            true
        }
        0x086F => {
            buffer.reply(&mut system.memory, command, &[0, 1, 0, 0]);
            true
        }

        _ => false,
    }
}

fn open_host_file(
    system: &mut System,
    host: &HostArchive,
    path_type: u32,
    path_size: u32,
    path_ptr: u32,
    flags: u32,
) -> Result<u32, ResultCode> {
    let path = decode_path(system, path_type, path_size, path_ptr);
    let result = host.open_file(&path, flags & OPEN_CREATE != 0);
    log::debug!("fs: open '{path}' (flags {flags:#X}) -> {:?}", result.as_ref().map(|_| ()));
    let host_path = result?;
    Ok(system.services.fs.add_file(OpenFile {
        path,
        backing: FileBacking::Host(host_path),
    }))
}

fn reply_with_file(
    system: &mut System,
    buffer: &CommandBuffer,
    command: u16,
    result: Result<u32, ResultCode>,
) {
    match result {
        Ok(id) => {
            let handle = make_session(system, "FSFile", id);
            buffer.reply_with_handle(&mut system.memory, command, handle);
        }
        Err(code) => buffer.reply_error(&mut system.memory, command, code.0),
    }
}

fn file_command(
    system: &mut System,
    buffer: &CommandBuffer,
    header: Header,
    file_id: u32,
) -> bool {
    let command = header.command_id();
    if log::log_enabled!(log::Level::Trace) {
        let name = system
            .services
            .fs
            .files
            .get(&file_id)
            .map(|f| f.path.clone())
            .unwrap_or_else(|| "<closed>".into());
        log::trace!("fs: file {file_id} ('{name}') command 0x{command:04X}");
    }
    let backing = system.services.fs.files.get(&file_id).map(|f| f.backing.clone());
    match command {
        0x0802 => {
            let offset = read_u64(system, buffer, 1);
            let size = buffer.get(&mut system.memory, 3);
            let dest = buffer.get(&mut system.memory, 5);
            log::trace!("fs: file {file_id} read offset 0x{offset:X} size 0x{size:X}");

            let read = read_file(system, file_id, offset, size, dest);
            buffer.set(&mut system.memory, 0, Header::new(command, 2, 2).0);
            buffer.set(&mut system.memory, 1, 0);
            buffer.set(&mut system.memory, 2, read);
            buffer.set(&mut system.memory, 3, (size << 4) | 0xC);
            buffer.set(&mut system.memory, 4, dest);
            let medium = match &backing {
                Some(FileBacking::Host(_)) => 1,
                _ => 0,
            };
            let tick = system.cpu.cycles;
            let busy = &mut system.services.fs.busy_until[medium];
            *busy = (*busy).max(tick) + nanos_to_ticks(read_delay(read));
            let wait = *busy - tick;
            system.kernel.sleep_current(wait, tick);
            true
        }
        0x0803 => {
            let offset = read_u64(system, buffer, 1);
            let size = buffer.get(&mut system.memory, 3);
            let source = buffer.get(&mut system.memory, 6);

            let (result, written) = match backing {
                Some(FileBacking::Host(path)) => {
                    let mut data = vec![0u8; size as usize];
                    system.memory.read_bytes(source, &mut data);
                    match host_archive::write_at(&path, offset, &data) {
                        Ok(()) => (0, size),
                        Err(code) => (code.0, 0),
                    }
                }
                _ => (0, 0),
            };

            buffer.set(&mut system.memory, 0, Header::new(command, 2, 2).0);
            buffer.set(&mut system.memory, 1, result);
            buffer.set(&mut system.memory, 2, written);
            buffer.set(&mut system.memory, 3, (size << 4) | 0xA);
            buffer.set(&mut system.memory, 4, source);
            true
        }
        0x0804 => {
            let size = backing.map_or(0, |b| b.size());
            buffer.reply(
                &mut system.memory,
                command,
                &[size as u32, (size >> 32) as u32],
            );
            true
        }
        0x0805 => {
            let size = read_u64(system, buffer, 1);
            let result = match backing {
                Some(FileBacking::Host(path)) => host_archive::set_size(&path, size),
                _ => Ok(()),
            };
            reply_result(system, buffer, command, result);
            true
        }
        0x0806 => {
            buffer.reply(&mut system.memory, command, &[0]);
            true
        }
        0x0808 | 0x0809 => {
            if let Some(FileBacking::Host(path)) = &backing {
                host_archive::flush(path);
            }
            if command == 0x0808 {
                system.services.fs.files.remove(&file_id);
            }
            buffer.reply(&mut system.memory, command, &[]);
            true
        }
        0x0807 | 0x080A => {
            buffer.reply(&mut system.memory, command, &[]);
            true
        }
        0x080B => {
            buffer.reply(&mut system.memory, command, &[0]);
            true
        }
        0x080C => {
            let handle = make_session(system, "FSFile", file_id);
            buffer.reply_with_handle(&mut system.memory, command, handle);
            true
        }
        _ => false,
    }
}

fn directory_command(
    system: &mut System,
    buffer: &CommandBuffer,
    header: Header,
    directory_id: u32,
) -> bool {
    let command = header.command_id();
    match command {
        0x0801 => {
            let count = buffer.get(&mut system.memory, 1);
            let descriptor = buffer.get(&mut system.memory, 2);
            let dest = buffer.get(&mut system.memory, 3);
            let entries: Vec<DirectoryEntry> = match system.services.fs.directories.get_mut(&directory_id) {
                Some(directory) => {
                    let end = (directory.cursor + count as usize).min(directory.entries.len());
                    let batch = directory.entries[directory.cursor..end].to_vec();
                    directory.cursor = end;
                    batch
                }
                None => Vec::new(),
            };
            for (i, entry) in entries.iter().enumerate() {
                let raw = encode_directory_entry(entry);
                system
                    .memory
                    .write_bytes(dest + i as u32 * DIRECTORY_ENTRY_SIZE, &raw);
            }
            buffer.set(&mut system.memory, 0, Header::new(command, 2, 2).0);
            buffer.set(&mut system.memory, 1, 0);
            buffer.set(&mut system.memory, 2, entries.len() as u32);
            buffer.set(&mut system.memory, 3, descriptor);
            buffer.set(&mut system.memory, 4, dest);
            true
        }
        0x0802 => {
            system.services.fs.directories.remove(&directory_id);
            buffer.reply(&mut system.memory, command, &[]);
            true
        }
        _ => false,
    }
}

fn encode_directory_entry(entry: &DirectoryEntry) -> [u8; DIRECTORY_ENTRY_SIZE as usize] {
    let mut raw = [0u8; DIRECTORY_ENTRY_SIZE as usize];
    for (i, unit) in entry.name.encode_utf16().take(0x105).enumerate() {
        raw[i * 2..i * 2 + 2].copy_from_slice(&unit.to_le_bytes());
    }
    let (stem, extension) = match entry.name.rsplit_once('.') {
        Some((stem, extension)) if !entry.is_directory => (stem, extension),
        _ => (entry.name.as_str(), ""),
    };
    for (i, byte) in stem.bytes().take(8).enumerate() {
        raw[0x20C + i] = byte.to_ascii_uppercase();
    }
    for (i, byte) in extension.bytes().take(3).enumerate() {
        raw[0x216 + i] = byte.to_ascii_uppercase();
    }
    raw[0x21A] = 1;
    raw[0x21C] = entry.is_directory as u8;
    raw[0x21E] = !entry.is_directory as u8;
    raw[0x220..0x228].copy_from_slice(&entry.size.to_le_bytes());
    raw
}

fn read_u64(system: &mut System, buffer: &CommandBuffer, index: u32) -> u64 {
    let low = buffer.get(&mut system.memory, index) as u64;
    let high = buffer.get(&mut system.memory, index + 1) as u64;
    low | (high << 32)
}

fn make_session(system: &mut System, service: &str, id: u32) -> u32 {
    let object = system
        .kernel
        .objects
        .insert(KObject::ClientSession(ClientSession {
            service: service.into(),
            subhandle: id,
        }));
    system
        .kernel
        .handles
        .create(&mut system.kernel.objects, object, service)
}

fn open_file(
    system: &mut System,
    archive_id: u32,
    archive_path: Option<NcchArchivePath>,
    path_type: u32,
    path_size: u32,
    path_ptr: u32,
) -> Option<u32> {
    match archive_id {
        ARCHIVE_SELF_NCCH => open_self_ncch(system, path_type, path_size, path_ptr),
        ARCHIVE_NCCH if path_type == PATH_BINARY && path_size >= 12 => {
            use zakuro_cpu::Bus;
            let access_type = system.memory.read32(path_ptr);
            if access_type != 0 {
                log::warn!("fs: NCCH archive access type {access_type} is not implemented");
                return None;
            }

            let archive_path = archive_path.unwrap_or_default();
            match archive_path.media_type {
                MEDIA_NAND => open_system_archive(system, archive_path),
                MEDIA_GAMECARD => {
                    let kind = system.memory.read32(path_ptr + 8);
                    open_ncch_kind(system, kind)
                }
                other => {
                    log::warn!(
                        "fs: NCCH archive media type {other} is not implemented ({:08X}{:08X})",
                        archive_path.high_program_id,
                        archive_path.low_program_id
                    );
                    None
                }
            }
        }
        other => {
            log::warn!("fs: unknown archive 0x{other:08X}");
            None
        }
    }
}

fn open_self_ncch(
    system: &mut System,
    path_type: u32,
    path_size: u32,
    path_ptr: u32,
) -> Option<u32> {
    let kind = if path_type == PATH_BINARY && path_size >= 4 {
        use zakuro_cpu::Bus;
        system.memory.read32(path_ptr)
    } else {
        SELF_NCCH_ROMFS
    };

    open_ncch_kind(system, kind)
}

fn open_system_archive(system: &mut System, path: NcchArchivePath) -> Option<u32> {
    let Some(name) = path.system_file_name() else {
        log::warn!(
            "fs: unknown NAND shared archive {:08X}/{:08X}",
            path.high_program_id,
            path.low_program_id
        );
        return None;
    };

    let data = system_archive_data(path, system.config.data_dir.as_deref());
    log::debug!("fs: opened the system's {name} ({} bytes)", data.len());
    Some(system.services.fs.add_file(OpenFile {
        path: format!("nand:/{name}"),
        backing: FileBacking::Memory(data),
    }))
}

fn system_archive_data(path: NcchArchivePath, data_dir: Option<&std::path::Path>) -> Vec<u8> {
    use crate::services::system_archives;
    match (path.high_program_id, path.low_program_id) {
        (SHARED_DATA_ARCHIVE, SYSTEM_FILE_REGION_MANIFEST) => system_archives::region_manifest(),
        (SYSTEM_DATA_ARCHIVE, SYSTEM_FILE_BAD_WORD_LIST) => system_archives::bad_word_list(),
        (SHARED_DATA_ARCHIVE, SYSTEM_FILE_MII_DATA) => system_archives::mii_data(data_dir),
        _ => Vec::new(),
    }
}

fn open_ncch_kind(system: &mut System, kind: u32) -> Option<u32> {
    let title = system.title.as_ref()?;
    match kind {
        SELF_NCCH_UPDATE_ROMFS if title.update_romfs().is_some() => {
            let (offset, size) = title.update_romfs()?;
            log::debug!("fs: opened the update's RomFS, {} MiB", size >> 20);
            Some(system.services.fs.add_file(OpenFile {
                path: "romfs:/".into(),
                backing: FileBacking::UpdateImage { offset, size },
            }))
        }
        SELF_NCCH_ROMFS | SELF_NCCH_UPDATE_ROMFS => {
            let romfs = title.romfs.as_ref()?;
            let size = title.ncch.romfs_size.saturating_sub(0x1000);
            let backing = match &system.services.fs.mods {
                Some(mods) => FileBacking::Mods { size: mods.size() },
                None => FileBacking::RomImage {
                    offset: romfs.base,
                    size,
                },
            };
            log::debug!(
                "fs: opened SelfNCCH RomFS at file offset 0x{:X}, {} MiB",
                romfs.base,
                size / (1024 * 1024)
            );
            Some(system.services.fs.add_file(OpenFile {
                path: "romfs:/".into(),
                backing,
            }))
        }
        SELF_NCCH_CODE | SELF_NCCH_EXEFS => {
            let data = title.exefs_file(".code")?.to_vec();
            Some(system.services.fs.add_file(OpenFile {
                path: "exefs:/.code".into(),
                backing: FileBacking::Memory(data),
            }))
        }
        other => {
            log::warn!("fs: SelfNCCH path type {other} is not implemented");
            None
        }
    }
}

static ROM_READS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

pub const ROM_BLOCK: usize = 64 << 10;

static ROM_BLOCKS: std::sync::Mutex<(Option<HashSet<u32>>, Vec<u32>)> = std::sync::Mutex::new((None, Vec::new()));

pub fn rom_blocks() -> Vec<u32> {
    ROM_BLOCKS.lock().unwrap().1.clone()
}

pub fn rom_reads() -> (u64, u64) {
    (ROM_READS[0].swap(0, std::sync::atomic::Ordering::Relaxed), ROM_READS[1].swap(0, std::sync::atomic::Ordering::Relaxed))
}

fn read_delay(length: u32) -> u64 {
    (u64::from(length) * 94 + 582_778).max(663_124)
}

fn note_rom_blocks(start: usize, count: usize) {
    let mut blocks = ROM_BLOCKS.lock().unwrap();
    let (seen, order) = &mut *blocks;
    let seen = seen.get_or_insert_with(HashSet::new);
    for block in start / ROM_BLOCK..=(start + count.max(1) - 1) / ROM_BLOCK {
        if seen.insert(block as u32) {
            order.push(block as u32);
        }
    }
}

fn read_file(system: &mut System, file_id: u32, offset: u64, size: u32, dest: u32) -> u32 {
    let Some(file) = system.services.fs.files.get(&file_id).cloned() else {
        return 0;
    };

    let update = matches!(file.backing, FileBacking::UpdateImage { .. });
    match file.backing {
        FileBacking::RomImage {
            offset: base,
            size: total,
        }
        | FileBacking::UpdateImage {
            offset: base,
            size: total,
        } => {
            if offset >= total {
                return 0;
            }
            let count = (size as u64).min(total - offset) as usize;
            let Some(image) = system.title.as_ref().and_then(|title| if update { title.update_image() } else { Some(title.image()) }) else {
                return 0;
            };
            let start = (base + offset) as usize;
            let Some(slice) = image.data().get(start..start + count) else {
                log::warn!("fs: read past the end of the ROM image");
                return 0;
            };
            if !update {
                note_rom_blocks(start, count);
            }
            let started = std::time::Instant::now();
            let data = slice.to_vec();
            ROM_READS[0].fetch_add(started.elapsed().as_micros() as u64, std::sync::atomic::Ordering::Relaxed);
            ROM_READS[1].fetch_add(count as u64, std::sync::atomic::Ordering::Relaxed);
            system.memory.write_bytes(dest, &data);
            count as u32
        }
        FileBacking::Mods { .. } => {
            let (Some(mods), Some(title)) = (system.services.fs.mods.clone(), system.title.as_ref()) else {
                return 0;
            };
            let image = title.image().data();
            let mut data = vec![0u8; size as usize];
            let count = mods.read(offset, &mut data, &mut |at, out| match image.get(at as usize..at as usize + out.len()) {
                Some(slice) => {
                    note_rom_blocks(at as usize, out.len());
                    out.copy_from_slice(slice);
                }
                None => log::warn!("fs: read past the end of the ROM image"),
            });
            system.memory.write_bytes(dest, &data[..count]);
            count as u32
        }
        FileBacking::Host(path) => {
            let mut data = vec![0u8; size as usize];
            let count = host_archive::read_at(&path, offset, &mut data);
            system.memory.write_bytes(dest, &data[..count]);
            count as u32
        }
        FileBacking::Memory(data) => {
            if offset >= data.len() as u64 {
                return 0;
            }
            let start = offset as usize;
            let count = (size as usize).min(data.len() - start);
            system.memory.write_bytes(dest, &data[start..start + count]);
            count as u32
        }
    }
}

fn decode_path(system: &mut System, path_type: u32, path_size: u32, path_ptr: u32) -> String {
    match path_type {
        PATH_ASCII => system.memory.read_cstring(path_ptr, path_size as usize),
        PATH_UTF16 => {
            let mut bytes = vec![0u8; path_size as usize];
            system.memory.read_bytes(path_ptr, &mut bytes);
            let units: Vec<u16> = bytes
                .as_chunks::<2>().0.iter()
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .take_while(|&u| u != 0)
                .collect();
            String::from_utf16_lossy(&units)
        }
        PATH_EMPTY => String::new(),
        PATH_BINARY => {
            let mut bytes = vec![0u8; path_size.min(64) as usize];
            system.memory.read_bytes(path_ptr, &mut bytes);
            format!("<binary {bytes:02X?}>")
        }
        _ => "<invalid>".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::tests::system_with_thread;
    use crate::services::{handle_request, Target};

    #[test]
    fn secure_values_say_none_as_a_game_card() {
        let (mut system, buffer) = system_with_thread();
        buffer.set(&mut system.memory, 0, Header::new(0x086F, 1, 0).0);
        buffer.set(&mut system.memory, 1, 0x1000);
        handle_request(&mut system, Target::service("fs:USER".into(), 0));
        assert_eq!(buffer.header(&mut system.memory), Header::new(0x086F, 5, 0));
        let words: Vec<u32> = (1..6).map(|index| buffer.get(&mut system.memory, index)).collect();
        assert_eq!(words, [0, 0, 1, 0, 0]);

        buffer.set(&mut system.memory, 0, Header::new(0x086E, 3, 0).0);
        buffer.set(&mut system.memory, 1, 0x1000);
        buffer.set(&mut system.memory, 2, 0xB6A1_B7EA);
        buffer.set(&mut system.memory, 3, 0x8000_921D);
        handle_request(&mut system, Target::service("fs:USER".into(), 0));
        assert_eq!(buffer.header(&mut system.memory), Header::new(0x086E, 1, 0));
        assert_eq!(buffer.get(&mut system.memory, 1), 0);
        assert!(system.services.unimplemented.is_empty());
    }

    #[test]
    fn older_extra_data_calls_make_and_delete_it() {
        let (mut system, buffer) = system_with_thread();
        let dir = std::env::temp_dir().join(format!("pn-extdata-{}", std::process::id()));
        system.services.fs.user_dir = dir.clone();
        let call = |system: &mut System, words: &[u32]| {
            for (index, &word) in (0..).zip(words) {
                buffer.set(&mut system.memory, index, word);
            }
            handle_request(system, Target::service("fs:USER".into(), 0));
            buffer.get(&mut system.memory, 1)
        };
        let archive = HostArchive::ext_data(&dir, 0xAE4, false);
        buffer.set(&mut system.memory, 3, 0xDEAD);
        call(&mut system, &[Header::new(0x0835, 2, 0).0, 1, 0xAE4]);
        assert_eq!(call(&mut system, &[Header::new(0x0830, 6, 2).0, 1, 0xAE4, 0, 0x36C0, 0x40, 0x40, 0x36C0 << 4 | 0xA, 0x1000]), 0);
        assert!(archive.exists());
        assert_eq!(buffer.get(&mut system.memory, 3), 0x1000);
        buffer.set(&mut system.memory, 3, 0xDEAD);
        assert_eq!(call(&mut system, &[Header::new(0x0835, 2, 0).0, 1, 0xAE4]), 0);
        assert!(!archive.exists());
        assert!(system.services.unimplemented.is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn another_titles_save_opens_by_unique_id() {
        use zakuro_cpu::Bus;
        let (mut system, buffer) = system_with_thread();
        let dir = std::env::temp_dir().join(format!("pn-othersave-{}", std::process::id()));
        system.services.fs.user_dir = dir.clone();
        let path = system.kernel.thread(system.kernel.current_thread.unwrap()).tls + 0x400;
        system.memory.write32(path, 1);
        system.memory.write32(path + 4, 0x1132);
        let open = |system: &mut System| {
            let words = [Header::new(0x080C, 3, 2).0, ARCHIVE_OTHER_SAVEDATA_PERMITTED, PATH_BINARY, 8, 8 << 14 | 2, path];
            for (index, word) in (0..).zip(words) {
                buffer.set(&mut system.memory, index, word);
            }
            handle_request(system, Target::service("fs:USER".into(), 0));
            buffer.get(&mut system.memory, 1)
        };
        assert_eq!(open(&mut system), errors::FS_NOT_FORMATTED.0);
        HostArchive::save_data(&dir, 0x0004_0000_0011_3200).format(FormatInfo::default()).unwrap();
        assert_eq!(open(&mut system), 0);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_mii_database_with_no_mii_gets_one_and_any_other_stays() {
        let dir = std::env::temp_dir().join(format!("zakuro-mii-database-{}", std::process::id()));
        let archive = HostArchive::ext_data(&dir, PLAY_COINS as u64, true);
        archive.format(FormatInfo::default()).unwrap();
        let file = archive.resolve("CFL_DB.dat").unwrap();
        let made = super::super::mii_selector::database("Player");
        let mut db = made.clone();
        db[8..8 + 0x5C].fill(0);
        std::fs::write(&file, &db).unwrap();
        make_mii_database(&archive, "Player").unwrap();
        assert!(std::fs::read(&file).unwrap() == made);
        db[8 + 0x5C * 3] = 3;
        std::fs::write(&file, &db).unwrap();
        make_mii_database(&archive, "Player").unwrap();
        assert!(std::fs::read(&file).unwrap() == db);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn play_coins_change_keeping_the_rest() {
        let dir = std::env::temp_dir().join(format!("pn-play-coins-{}", std::process::id()));
        assert_eq!(play_coins(&dir), None);
        make_play_coins(&HostArchive::ext_data(&dir.join("user"), PLAY_COINS as u64, true), 120).unwrap();
        assert_eq!(play_coins(&dir), Some(120));
        let made = std::fs::read(play_coins_file(&dir)).unwrap();
        set_play_coins(&dir, 300);
        let changed = std::fs::read(play_coins_file(&dir)).unwrap();
        assert_eq!((play_coins(&dir), changed.len()), (Some(300), 20));
        assert_eq!((&made[..4], &made[6..]), (&changed[..4], &changed[6..]));
        let _ = std::fs::remove_dir_all(dir);
    }
}
