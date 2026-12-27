//! fs:USER, the filesystem service, plus the file and directory sessions it
//! hands out.

use std::borrow::Cow;
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};

use zakuro_common::result::{errors, ResultCode};

use crate::kernel::ipc::{CommandBuffer, Descriptor, Header};
use crate::kernel::thread::nanos_to_ticks;
use crate::services::host_archive::{self, DirectoryEntry, FormatInfo, HostArchive};
use crate::kernel::object::{ClientSession, KObject};
use crate::services::Target;
use crate::System;

/// archive ids, as FS_ArchiveID defines them.
pub const ARCHIVE_SELF_NCCH: u32 = 0x0000_0003;
pub const ARCHIVE_SAVEDATA: u32 = 0x0000_0004;
pub const ARCHIVE_EXTDATA: u32 = 0x0000_0006;
pub const ARCHIVE_SHARED_EXTDATA: u32 = 0x0000_0007;
pub const ARCHIVE_SYSTEM_SAVEDATA: u32 = 0x0000_0008;
pub const ARCHIVE_SDMC: u32 = 0x0000_0009;
/// "Title access", reaches an NCCH by program ID rather than the implicit self
/// that ARCHIVE_SELF_NCCH gives.
pub const ARCHIVE_NCCH: u32 = 0x2345_678A;

/// another title's save data, by media type and program id, or by media type
/// and unique id.
pub const ARCHIVE_OTHER_SAVEDATA: u32 = 0x5678_90B2;
pub const ARCHIVE_OTHER_SAVEDATA_PERMITTED: u32 = 0x5678_90B4;

/// media the NCCH archive's path can select.
const MEDIA_NAND: u8 = 0;
const MEDIA_SDMC: u8 = 1;
const MEDIA_GAMECARD: u8 = 2;

/// high title IDs of the two NAND archives a game reads shared data from.
const SHARED_DATA_ARCHIVE: u32 = 0x0004_009B;
const SYSTEM_DATA_ARCHIVE: u32 = 0x0004_00DB;

/// low title IDs of the individual shared data files.
const SYSTEM_FILE_MII_DATA: u32 = 0x0001_0202;
const SYSTEM_FILE_BAD_WORD_LIST: u32 = 0x0001_0302;
const SYSTEM_FILE_REGION_MANIFEST: u32 = 0x0001_0402;
const SYSTEM_FILE_TLS_ROOT_CERTIFICATES: u32 = 0x0001_0602;
const SYSTEM_FILE_SHARED_FONT: u32 = 0x0001_4002;

/// which title an NCCH-archive path points at.
#[derive(Debug, Clone, Copy, Default, serde::Serialize, serde::Deserialize)]
pub struct NcchArchivePath {
    pub low_program_id: u32,
    pub high_program_id: u32,
    pub media_type: u8,
}

impl NcchArchivePath {
    /// decodes the 16-byte binary path, the program ID as two words, then
    /// the media type as a single byte at offset 8.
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

    /// a human-readable name for the shared data file this points at, for logs.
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

/// path encodings.
pub const PATH_INVALID: u32 = 0;
pub const PATH_EMPTY: u32 = 1;
pub const PATH_BINARY: u32 = 2;
pub const PATH_ASCII: u32 = 3;
pub const PATH_UTF16: u32 = 4;

/// which part of its own NCCH a title is asking for.
const SELF_NCCH_ROMFS: u32 = 0;
const SELF_NCCH_CODE: u32 = 1;
const SELF_NCCH_EXEFS: u32 = 2;
/// the RomFS of the title's update, which is its own RomFS while no update
/// is installed.
const SELF_NCCH_UPDATE_ROMFS: u32 = 5;

/// OpenFile flags.
const OPEN_CREATE: u32 = 1 << 2;

/// size of one entry a directory read returns.
const DIRECTORY_ENTRY_SIZE: u32 = 0x228;

/// an open file, and where its bytes come from.
#[derive(Debug, Clone)]
pub enum FileBacking {
    /// a window into a ROM image, the title's, its update's or its DLC's.
    RomImage { image: std::sync::Arc<zakuro_fs::RomImage>, offset: u64, size: u64 },
    /// a file in one of the writable archives, kept on the host.
    Host(PathBuf),
    /// read-only bytes generated in memory.
    Memory(Vec<u8>),
    /// a RomFS with mods over it, and the image it is in.
    Layered(std::sync::Arc<zakuro_fs::layered::Layered>, std::sync::Arc<zakuro_fs::RomImage>),
}

impl FileBacking {
    pub fn size(&self) -> u64 {
        match self {
            FileBacking::RomImage { size, .. } => *size,
            FileBacking::Host(path) => host_archive::size_of(path),
            FileBacking::Memory(data) => data.len() as u64,
            FileBacking::Layered(layered, _) => layered.len(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct OpenFile {
    pub path: String,
    pub backing: FileBacking,
}

/// an open file as a saved state keeps it, the ROM image it reads by its
/// place among the title's, see state::images.
#[derive(serde::Serialize, serde::Deserialize)]
pub struct SavedFile<'a> {
    path: String,
    backing: SavedBacking<'a>,
}

#[derive(serde::Serialize, serde::Deserialize)]
enum SavedBacking<'a> {
    RomImage { image: u32, offset: u64, size: u64 },
    Host(PathBuf),
    /// the open file's own, borrowed to be written.
    Memory(#[serde(serialize_with = "crate::state::arrays::bytes")] Cow<'a, [u8]>),
    Layered { layered: u32, image: u32 },
}

type Images<'a> = (&'a [std::sync::Arc<zakuro_fs::RomImage>], &'a [std::sync::Arc<zakuro_fs::layered::Layered>]);

impl OpenFile {
    /// the file as a saved state keeps it, none when it reads an image the
    /// title does not have.
    pub fn save(&self, (images, layers): Images) -> Option<SavedFile<'_>> {
        let place = |image: &std::sync::Arc<zakuro_fs::RomImage>| images.iter().position(|known| std::sync::Arc::ptr_eq(known, image)).map(|i| i as u32);
        let backing = match &self.backing {
            FileBacking::RomImage { image, offset, size } => SavedBacking::RomImage { image: place(image)?, offset: *offset, size: *size },
            FileBacking::Host(path) => SavedBacking::Host(path.clone()),
            FileBacking::Memory(bytes) => SavedBacking::Memory(Cow::Borrowed(bytes)),
            FileBacking::Layered(layered, image) => SavedBacking::Layered {
                layered: layers.iter().position(|known| std::sync::Arc::ptr_eq(known, layered))? as u32,
                image: place(image)?,
            },
        };
        Some(SavedFile { path: self.path.clone(), backing })
    }
}

impl SavedFile<'_> {
    /// the file open again, on the title's images.
    pub fn open(self, (images, layers): Images) -> Option<OpenFile> {
        let backing = match self.backing {
            SavedBacking::RomImage { image, offset, size } => FileBacking::RomImage { image: images.get(image as usize)?.clone(), offset, size },
            SavedBacking::Host(path) => {
                // a kept spot can carry a write no run has synced yet
                host_archive::wrote(&path);
                FileBacking::Host(path)
            }
            SavedBacking::Memory(bytes) => FileBacking::Memory(bytes.into_owned()),
            SavedBacking::Layered { layered, image } => {
                FileBacking::Layered(layers.get(layered as usize)?.clone(), images.get(image as usize)?.clone())
            }
        };
        Some(OpenFile { path: self.path, backing })
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct OpenArchive {
    pub id: u32,
    /// for [ARCHIVE_NCCH], which title the archive was opened on, a file
    /// opened through it means nothing without knowing that.
    pub ncch_path: Option<NcchArchivePath>,
    /// for the writable archives, the host directory behind it.
    pub host: Option<HostArchive>,
}

/// an open directory, its listing, taken when it was opened, and how much
/// of it has been read.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct OpenDirectory {
    entries: Vec<DirectoryEntry>,
    cursor: usize,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct FsState {
    /// where the writable archives live on the host, this run's.
    #[serde(skip)]
    pub user_dir: PathBuf,
    pub archives: HashMap<u64, OpenArchive>,
    pub next_archive: u64,
    /// the files, which a saved state keeps apart, see SavedFile.
    #[serde(skip)]
    pub files: HashMap<u32, OpenFile>,
    pub next_file: u32,
    pub directories: HashMap<u32, OpenDirectory>,
    pub next_directory: u32,
    pub priority: u32,
    /// the tick each medium, the game's and the SD card, is busy until. a
    /// medium reads one request after another.
    pub busy_until: [u64; 2],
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
            priority: 0,
        }
    }
}

impl FsState {
    /// has the archives and files open in the save data under from be the
    /// same ones under to, false when one is anywhere else.
    pub(crate) fn move_saves(&mut self, files: &mut HashMap<u32, OpenFile>, from: &Path, to: &Path) -> bool {
        self.move_paths(files, |path| below(from, path).map(|inside| to.join(inside)))
    }

    /// has every archive and file open be in the save data under user_dir,
    /// false when one is not: a saved state's paths are only its word.
    pub(crate) fn keep_inside(&mut self, files: &mut HashMap<u32, OpenFile>, user_dir: &Path) -> bool {
        self.move_paths(files, |path| own_path(user_dir, path))
    }

    fn move_paths(&mut self, files: &mut HashMap<u32, OpenFile>, moved: impl Fn(&Path) -> Option<PathBuf>) -> bool {
        self.archives.values_mut().filter_map(|archive| archive.host.as_mut()).all(|host| host.move_to(&moved))
            && files.values_mut().all(|file| match &mut file.backing {
                FileBacking::Host(path) => moved(path).map(|to| *path = to).is_some(),
                _ => true,
            })
    }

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

/// path without dir before it, when it is below dir with nothing that leads
/// back out.
fn below<'a>(dir: &Path, path: &'a Path) -> Option<&'a Path> {
    let inside = path.strip_prefix(dir).ok()?;
    let mut parts = inside.components().peekable();
    parts.peek()?;
    parts.all(|part| matches!(part, Component::Normal(_))).then_some(inside)
}

/// path with the links of what of it exists followed.
fn real(path: &Path) -> Option<PathBuf> {
    path.ancestors().find_map(|there| Some(there.canonicalize().ok()?.join(path.strip_prefix(there).ok()?)))
}

/// a saved state's path as this run has it, none when it is not in the save
/// data under user_dir.
fn own_path(user_dir: &Path, path: &Path) -> Option<PathBuf> {
    // as this run writes it, links the player made inside stay
    if below(user_dir, path).is_some() {
        return Some(path.to_owned());
    }
    // the same folder by another name, as Android's /data/user/0 is
    if let Some(inside) = below(&real(user_dir)?, &real(path)?) {
        return Some(user_dir.join(inside));
    }
    // an Android import since replaced, imports/<one>/data/user, which led
    // to the save data this one does
    let imports = user_dir.ancestors().nth(3).filter(|imports| imports.ends_with("imports") && user_dir.ends_with("data/user"))?;
    let mut parts = below(imports, path)?.components();
    parts.next()?;
    below(Path::new("data/user"), parts.as_path()).map(|inside| user_dir.join(inside))
}

pub fn handle(
    system: &mut System,
    buffer: &CommandBuffer,
    header: Header,
    target: &Target,
) -> bool {
    // file and directory sessions carry the object id in the session's
    // subhandle.
    if let Target::Service { name, subhandle } = target {
        match &**name {
            "FSFile" => return file_command(system, buffer, header, *subhandle),
            "FSDirectory" => return directory_command(system, buffer, header, *subhandle),
            _ => {}
        }
    }
    user_command(system, buffer, header)
}

/// replies with nothing but result's code, success or not.
fn reply_result(system: &mut System, buffer: &CommandBuffer, command: u16, result: Result<(), ResultCode>) {
    if let Err(code) = &result {
        if super::qa_trace("fs failed", command) {
            log::info!("qa fs command {command:04X} failed: {:08X}", code.0);
        }
    }
    match result {
        Ok(()) => buffer.reply(&mut system.memory, command, &[]),
        Err(code) => buffer.reply_error(&mut system.memory, command, code.0),
    }
}

/// reads an IPC path argument as raw bytes.
fn path_bytes(system: &mut System, size: u32, pointer: u32) -> Vec<u8> {
    let mut bytes = vec![0u8; size.min(0x400) as usize];
    system.memory.read_bytes(pointer, &mut bytes);
    bytes
}

/// the host directory behind a writable archive, whether or not it has
/// been created yet. None for archives that are not writable.
fn host_archive_for(system: &System, archive_id: u32, path: &[u8]) -> Option<HostArchive> {
    let base = &system.services.fs.user_dir;
    let word = |i: usize| {
        path.get(i..i + 4)
            .map_or(0, |b| u32::from_le_bytes(b.try_into().unwrap()))
    };
    match archive_id {
        ARCHIVE_SAVEDATA => Some(HostArchive::save_data(base, system.kernel.program_id)),
        // path, media type, then the 64-bit extra data id.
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

/// the 0x14 bytes GetProductInfo answers with, of the only process there is.
pub(crate) fn product_info(system: &System) -> Option<[u32; 5]> {
    let base = system.title.as_ref()?;
    let title = base.update().map_or(base, |update| &update.title);
    let mut info = [0u8; 0x14];
    let mut put = |at: usize, length: usize, bytes: &[u8]| {
        let length = bytes.len().min(length);
        info[at..at + length].copy_from_slice(&bytes[..length]);
    };
    put(0, 0x10, title.ncch.product_code.as_bytes());
    put(0x10, 2, title.ncch.maker_code.as_bytes());
    put(0x12, 2, &title.exheader.remaster_version.to_le_bytes());
    Some(std::array::from_fn(|i| u32::from_le_bytes(info[i * 4..i * 4 + 4].try_into().unwrap())))
}

/// opens a writable archive, failing the way a console does when it was
/// never created, each kind has its own code, and titles tell "create it"
/// apart from "it is broken" by exactly which one comes back.
fn open_host_archive(system: &System, archive_id: u32, path: &[u8]) -> Result<HostArchive, ResultCode> {
    let archive = host_archive_for(system, archive_id, path).ok_or(errors::FS_NOT_FOUND)?;
    if archive_id == ARCHIVE_SDMC {
        // the SD card is simply there.
        let _ = std::fs::create_dir_all(archive.resolve("").unwrap_or_default());
        return Ok(archive);
    }
    let id = path.get(4..8).map_or(0, |b| u32::from_le_bytes(b.try_into().unwrap()));
    if archive_id == ARCHIVE_SHARED_EXTDATA && id == PLAY_COINS {
        if !archive.exists()? {
            make_play_coins(&archive)?;
        }
        make_mii_database(&archive, &system.config.username)?;
    }
    if archive.exists()? {
        return Ok(archive);
    }
    Err(match archive_id {
        ARCHIVE_EXTDATA => errors::FS_NOT_FOUND_INVALID_STATE,
        _ => errors::FS_NOT_FORMATTED,
    })
}

/// the shared extra data holding the play coins and the Mii database, which
/// every console has and titles open without ever creating it.
const PLAY_COINS: u32 = 0xF000_000B;

/// the Mii database with the console's Mii, when there is none: Mario Kart 7
/// stops at "There are currently no Mii characters" without one. one with no
/// Mii in any of its hundred places is the title's own, from versions that
/// had none to give it.
fn make_mii_database(archive: &HostArchive, name: &str) -> Result<(), ResultCode> {
    let file = archive.resolve("CFL_DB.dat")?;
    let empty = match std::fs::read(&file) {
        Ok(db) => db.get(8..8 + 100 * 0x5C).is_some_and(|miis| miis.iter().all(|&byte| byte == 0)),
        Err(error) => error.kind() == std::io::ErrorKind::NotFound,
    };
    if !empty {
        return Ok(());
    }
    host_archive::wrote(&file);
    std::fs::write(file, super::mii_selector::database(name)).map_err(|_| errors::FS_NOT_FORMATTED)
}

/// makes the play coins' extra data the way a console that never walked
/// anywhere has it, a magic, 42 coins, no steps and the date they were
/// last counted.
fn make_play_coins(archive: &HostArchive) -> Result<(), ResultCode> {
    archive.format(FormatInfo::default())?;
    let mut coins = Vec::with_capacity(20);
    coins.extend_from_slice(&0x4F00u32.to_le_bytes());
    coins.extend_from_slice(&42u16.to_le_bytes());
    coins.extend_from_slice(&[0; 10]);
    coins.extend_from_slice(&2014u16.to_le_bytes());
    coins.extend_from_slice(&[12, 29]);
    let file = archive.resolve("gamecoin.dat")?;
    host_archive::wrote(&file);
    std::fs::write(file, coins).map_err(|_| errors::FS_NOT_FORMATTED)
}

/// the writable archive an archive handle refers to.
fn archive_of(system: &System, handle: u64) -> Result<HostArchive, ResultCode> {
    match system.services.fs.archives.get(&handle) {
        Some(OpenArchive { host: Some(host), .. }) => Ok(host.clone()),
        // read-only archives have nowhere to put anything.
        Some(_) => Err(errors::FS_UNEXPECTED_FILE_OR_DIRECTORY),
        None => Err(errors::FS_ARCHIVE_NOT_MOUNTED),
    }
}

fn user_command(system: &mut System, buffer: &CommandBuffer, header: Header) -> bool {
    let command = header.command_id();
    match command {
        // initialize / InitializeWithSdkVersion
        0x0801 | 0x0861 => {
            buffer.reply(&mut system.memory, command, &[]);
            true
        }

        // OpenFile(transaction, archive handle, path type, path size, flags,
        //          attributes, <path>)
        0x0802 => {
            let archive = read_u64(system, buffer, 2);
            let path_type = buffer.get(&mut system.memory, 4);
            let path_size = buffer.get(&mut system.memory, 5);
            let flags = buffer.get(&mut system.memory, 6);
            let path_ptr = buffer.get(&mut system.memory, 9);
            let open = system.services.fs.archives.get(&archive).cloned();

            let result = match open {
                Some(OpenArchive { id, host: Some(host), .. }) => {
                    open_host_file(system, &host, command, id, path_type, path_size, path_ptr, flags)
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

        // OpenFileDirectly(transaction, archive id, archive path type,
        //   archive path size, file path type, file path size, flags,
        //   attributes, <archive path>, <file path>)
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
                    open_host_file(system, &host, command, archive_id, file_path_type, file_path_size, file_path_ptr, flags)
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

        // DeleteFile / DeleteDirectory / DeleteDirectoryRecursively
        //   (transaction, archive handle, path type, path size, <path>)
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
            if option_env!("ZAKURO_QA_TRACE").is_some() {
                let id = system.services.fs.archives.get(&archive).map_or(0, |a| a.id);
                qa_file_op(command, id, &path, 0, result);
            }
            log::debug!("fs: delete '{path}' (command 0x{command:04X}) -> {result:?}");
            reply_result(system, buffer, command, result);
            true
        }

        // RenameFile / RenameDirectory(transaction, source archive, source
        //   path type, source path size, destination archive, destination
        //   path type, destination path size, <source>, <destination>)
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
            // renames only ever happen within one archive.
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

        // CreateFile(transaction, archive handle, path type, path size,
        //   attributes, size u64, <path>)
        0x0808 => {
            let archive = read_u64(system, buffer, 2);
            let path_type = buffer.get(&mut system.memory, 4);
            let path_size = buffer.get(&mut system.memory, 5);
            let size = read_u64(system, buffer, 7);
            let path_ptr = buffer.get(&mut system.memory, 10);
            let path = decode_path(system, path_type, path_size, path_ptr);
            let result = archive_of(system, archive).and_then(|host| host.create_file(&path, size));
            if option_env!("ZAKURO_QA_TRACE").is_some() {
                let id = system.services.fs.archives.get(&archive).map_or(0, |a| a.id);
                qa_file_op(command, id, &path, 0, result);
            }
            log::debug!("fs: create file '{path}' of 0x{size:X} bytes -> {result:?}");
            reply_result(system, buffer, command, result);
            true
        }

        // CreateDirectory(transaction, archive handle, path type, path
        //   size, attributes, <path>)
        0x0809 => {
            let archive = read_u64(system, buffer, 2);
            let path_type = buffer.get(&mut system.memory, 4);
            let path_size = buffer.get(&mut system.memory, 5);
            let path_ptr = buffer.get(&mut system.memory, 8);
            let path = decode_path(system, path_type, path_size, path_ptr);
            let result = archive_of(system, archive).and_then(|host| host.create_directory(&path));
            if option_env!("ZAKURO_QA_TRACE").is_some() {
                let id = system.services.fs.archives.get(&archive).map_or(0, |a| a.id);
                qa_file_op(command, id, &path, 0, result);
            }
            log::debug!("fs: create directory '{path}' -> {result:?}");
            reply_result(system, buffer, command, result);
            true
        }

        // OpenDirectory(archive handle, path type, path size, <path>)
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

        // OpenArchive(archive id, path type, path size, <path>)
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
                        qa_archive_failure(command, archive_id, code);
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

        // ControlArchive(archive handle, action, input size, output size,
        //   <input>, <output>). The one action titles use commits save
        //   data, which host files do on every write anyway.
        0x080D => {
            let descriptors: Vec<u32> = (6..10).map(|i| buffer.get(&mut system.memory, i)).collect();
            buffer.set(&mut system.memory, 0, Header::new(command, 1, 4).0);
            buffer.set(&mut system.memory, 1, 0);
            for (i, word) in descriptors.into_iter().enumerate() {
                buffer.set(&mut system.memory, 2 + i as u32, word);
            }
            true
        }

        // CloseArchive
        0x080E => {
            let archive = read_u64(system, buffer, 1);
            system.services.fs.archives.remove(&archive);
            buffer.reply(&mut system.memory, command, &[]);
            true
        }

        // FormatThisUserSaveData(block size, directories, files, directory
        //   buckets, file buckets, duplicate data)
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

        // FormatSaveData(archive id, path type, path size, block size,
        //   directories, files, directory buckets, file buckets, duplicate
        //   data, <path>)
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

        // GetFreeBytes(archive handle) -> u64. Plenty.
        0x0812 => {
            let free: u64 = 512 * 1024 * 1024;
            buffer.reply(&mut system.memory, command, &[free as u32, (free >> 32) as u32]);
            true
        }

        // GetCardType, a CTR card.
        0x0813 => {
            buffer.reply(&mut system.memory, command, &[0]);
            true
        }

        // GetSdmcArchiveResource / GetNandArchiveResource /
        // GetArchiveResource(media type), sector size, cluster size, total
        // and free clusters.
        0x0814 | 0x0815 | 0x0849 => {
            buffer.reply(&mut system.memory, command, &[0x200, 0x4000, 0x8_0000, 0x8_0000]);
            true
        }

        // IsSdmcDetected / IsSdmcWritable / CardSlotIsInserted
        0x0817 | 0x0818 | 0x0821 => {
            buffer.reply(&mut system.memory, command, &[1]);
            true
        }

        // GetProductInfo(process id), the product code, maker code and
        // remaster version of what runs, the update's when there is one
        0x082E => {
            match product_info(system) {
                Some(words) => buffer.reply(&mut system.memory, command, &words),
                None => buffer.reply_error(&mut system.memory, command, errors::FS_ARCHIVE_NOT_MOUNTED.0),
            }
            true
        }

        // GetProgramLaunchInfo(process id), the title id and the media it
        // runs from, SD for an installed CIA and the game card otherwise
        0x082F => {
            let installed = system.title.as_ref().is_some_and(|title| zakuro_fs::Cia::detect(title.image().data()));
            let media = if installed { 1 } else { 2 };
            let id = system.kernel.program_id;
            buffer.reply(&mut system.memory, command, &[id as u32, (id >> 32) as u32, media, 0]);
            true
        }

        // CheckAuthorityToAccessExtSaveData, yes.
        0x083D => {
            buffer.reply(&mut system.memory, command, &[1]);
            true
        }

        // AbnegateAccessRight / SetArchivePriority / SetFsCompatibilityInfo
        0x0840 | 0x085A | 0x085D => {
            buffer.reply(&mut system.memory, command, &[]);
            true
        }

        // GetFormatInfo(archive id, path type, path size, <path>) -> total
        // size, directories, files, duplicate data
        0x0845 => {
            let archive_id = buffer.get(&mut system.memory, 1);
            let path_size = buffer.get(&mut system.memory, 3);
            let path_ptr = buffer.get(&mut system.memory, 5);
            let path = path_bytes(system, path_size, path_ptr);
            match host_archive_for(system, archive_id, &path).map_or(Ok(None), |a| a.format_info()) {
                Ok(Some(info)) => buffer.reply(
                    &mut system.memory,
                    command,
                    &[info.total_size, info.directories, info.files, info.duplicate_data as u32],
                ),
                Err(code) => {
                    qa_archive_failure(command, archive_id, code);
                    buffer.reply_error(&mut system.memory, command, code.0);
                }
                Ok(None) => {
                    log::debug!("fs: format info of archive 0x{archive_id:08X}: not formatted");
                    qa_archive_failure(command, archive_id, errors::FS_NOT_FORMATTED);
                    buffer.reply_error(&mut system.memory, command, errors::FS_NOT_FORMATTED.0);
                }
            }
            true
        }

        // CreateExtSaveData(media type, id low, id high, unknown,
        //   directories, files, size limit u64, icon size, <icon>), and
        //   the older one MH3U calls, (media type, id low, id high, icon
        //   size, directories, files, <icon>)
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
                // creating extra data that is already there leaves its
                // contents alone.
                Some(archive) => match archive.exists() {
                    Ok(true) => Ok(()),
                    Ok(false) => archive.format(info),
                    Err(code) => Err(code),
                },
                None => Err(errors::FS_INVALID_PATH),
            };
            log::debug!("fs: create extra data {path:02X?} -> {result:?}");
            buffer.set(&mut system.memory, 0, Header::new(command, 1, 2).0);
            buffer.set(&mut system.memory, 1, result.err().map_or(0, |code| code.0));
            buffer.set(&mut system.memory, 2, icon_descriptor);
            buffer.set(&mut system.memory, 3, icon_ptr);
            true
        }

        // DeleteExtSaveData(media type, id low, id high, unknown), and the
        //   older one, (media type, id low)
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

        // SetPriority / GetPriority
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

        // SetThisSaveDataSecureValue(slot, value) / GetThisSaveDataSecureValue
        // (slot) -> exists, on a game card, value. the value only keeps a
        // save from being swapped for an older one, which nothing here
        // checks, and a title finding none takes the save as it is, the
        // Pokémon games that set one when saving among them
        0x086E => {
            buffer.reply(&mut system.memory, command, &[]);
            true
        }
        0x086F => {
            buffer.reply(&mut system.memory, command, &[0, 0, 0, 0]);
            true
        }

        _ => false,
    }
}

/// opens a file inside a writable archive.
fn open_host_file(
    system: &mut System,
    host: &HostArchive,
    command: u16,
    archive_id: u32,
    path_type: u32,
    path_size: u32,
    path_ptr: u32,
    flags: u32,
) -> Result<u32, ResultCode> {
    let path = decode_path(system, path_type, path_size, path_ptr);
    let result = host.open_file(&path, flags & OPEN_CREATE != 0);
    if option_env!("ZAKURO_QA_TRACE").is_some() {
        qa_file_op(command, archive_id, &path, flags, result.as_ref().map(|_| ()).map_err(|e| *e));
    }
    log::debug!("fs: open '{path}' (flags {flags:#X}) -> {:?}", result.as_ref().map(|_| ()));
    let host_path = result?;
    let id = system.services.fs.add_file(OpenFile {
        path,
        backing: FileBacking::Host(host_path),
    });
    // ties the line above to the session's later reads and writes
    if super::qa_trace("fs session", command) {
        log::info!("qa fs session={id}");
    }
    Ok(id)
}

fn qa_archive_failure(command: u16, archive: u32, code: ResultCode) {
    if super::qa_trace("fs archive", command) {
        log::info!("qa fs command {command:04X} archive={archive:08X} failed: {:08X}", code.0);
    }
}

/// a file session's reads, writes, resizes and closes, for saves and extra
/// data only, the ROM's reads would drown them, and any that failed.
fn qa_session(command: u16, file: u32, backing: Option<&FileBacking>, offset: u64, size: u64, result: u32) {
    let rom = backing.is_some() && !matches!(backing, Some(FileBacking::Host(_)));
    if (!rom || result != 0) && super::qa_trace("fs session command", command) {
        log::info!("qa fs session={file} command {command:04X} offset={offset:X} size={size:X} result={result:08X}");
    }
}

/// Assign per-process IDs without recording guest filenames or their hashes.
fn qa_file_op(command: u16, archive: u32, path: &str, flags: u32, result: Result<(), ResultCode>) {
    if option_env!("ZAKURO_QA_TRACE").is_some() {
        use std::hash::BuildHasher;
        use std::sync::{Mutex, OnceLock};
        static HASH: OnceLock<std::collections::hash_map::RandomState> = OnceLock::new();
        static IDS: OnceLock<Mutex<HashMap<u64, u32>>> = OnceLock::new();
        if !super::qa_trace("fs op", command) { return; }
        let key = HASH.get_or_init(Default::default).hash_one((archive, path));
        let mut ids = IDS.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
        let next = ids.len() as u32 + 1;
        let id = *ids.entry(key).or_insert(next);
        log::info!("qa fs op={command:04X} archive={archive:08X} file={id} flags={flags:X} result={:08X}",
            result.err().map_or(0, |e| e.0));
    }
}

fn reply_with_file(
    system: &mut System,
    buffer: &CommandBuffer,
    command: u16,
    result: Result<u32, ResultCode>,
) {
    if let Err(code) = &result {
        if super::qa_trace("fs file failed", command) {
            log::info!("qa fs file command {command:04X} failed: {:08X}", code.0);
        }
    }
    match result {
        Ok(id) => {
            let handle = make_session(system, "FSFile", id);
            buffer.reply_with_handle(&mut system.memory, command, handle);
        }
        Err(code) => buffer.reply_error(&mut system.memory, command, code.0),
    }
}

/// commands sent to a file session.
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
        // read(offset u64, size, <mapped buffer>)
        0x0802 => {
            let offset = read_u64(system, buffer, 1);
            let size = buffer.get(&mut system.memory, 3);
            let dest = buffer.get(&mut system.memory, 5);
            log::trace!("fs: file {file_id} read offset 0x{offset:X} size 0x{size:X}");

            let (result, read) = match read_file(system, file_id, offset, size, dest) {
                Ok(read) => (0, read),
                Err(code) => (code.0, 0),
            };
            qa_session(command, file_id, backing.as_ref(), offset, read.into(), result);
            buffer.set(&mut system.memory, 0, Header::new(command, 2, 2).0);
            buffer.set(&mut system.memory, 1, result);
            buffer.set(&mut system.memory, 2, read);
            buffer.set(&mut system.memory, 3, (size << 4) | 0xC);
            buffer.set(&mut system.memory, 4, dest);
            // the thread waits as long as the console would take, after the
            // reads the medium is still busy with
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
        // write(offset u64, size, flags, <mapped buffer>)
        0x0803 => {
            let offset = read_u64(system, buffer, 1);
            let size = buffer.get(&mut system.memory, 3);
            let source = buffer.get(&mut system.memory, 6);

            let (result, written) = match &backing {
                Some(FileBacking::Host(path)) => {
                    let mut data = vec![0u8; size as usize];
                    system.memory.read_bytes(source, &mut data);
                    match host_archive::write_at(path, offset, &data) {
                        Ok(()) => (0, size),
                        Err(code) => (code.0, 0),
                    }
                }
                // anything else is read-only, the ROM image and the
                // generated system archives have nowhere to put writes.
                _ => (0, 0),
            };
            qa_session(command, file_id, backing.as_ref(), offset, written.into(), result);

            buffer.set(&mut system.memory, 0, Header::new(command, 2, 2).0);
            buffer.set(&mut system.memory, 1, result);
            buffer.set(&mut system.memory, 2, written);
            buffer.set(&mut system.memory, 3, (size << 4) | 0xA);
            buffer.set(&mut system.memory, 4, source);
            true
        }
        // GetSize -> u64
        0x0804 => {
            // a size of zero would pass for an emptied save
            if let Some(FileBacking::Host(path)) = &backing {
                if let Err(code) = host_archive::stat_size(path) {
                    buffer.reply_error(&mut system.memory, command, code.0);
                    return true;
                }
            }
            let size = backing.map_or(0, |b| b.size());
            buffer.reply(
                &mut system.memory,
                command,
                &[size as u32, (size >> 32) as u32],
            );
            true
        }
        // SetSize(size u64)
        0x0805 => {
            let size = read_u64(system, buffer, 1);
            let result = match &backing {
                Some(FileBacking::Host(path)) => host_archive::set_size(path, size),
                _ => Ok(()),
            };
            qa_session(command, file_id, backing.as_ref(), 0, size, result.err().map_or(0, |code| code.0));
            reply_result(system, buffer, command, result);
            true
        }
        // GetAttributes, an ordinary file.
        0x0806 => {
            buffer.reply(&mut system.memory, command, &[0]);
            true
        }
        // close and Flush, what the title wrote goes to the card, a
        // handheld's power can go any moment after a save
        0x0808 | 0x0809 => {
            if let Some(FileBacking::Host(path)) = &backing {
                host_archive::flush(path);
            }
            if command == 0x0808 {
                qa_session(command, file_id, backing.as_ref(), 0, 0, 0);
                system.services.fs.files.remove(&file_id);
            }
            buffer.reply(&mut system.memory, command, &[]);
            true
        }
        // SetAttributes / SetPriority
        0x0807 | 0x080A => {
            buffer.reply(&mut system.memory, command, &[]);
            true
        }
        // GetPriority
        0x080B => {
            buffer.reply(&mut system.memory, command, &[0]);
            true
        }
        // OpenLinkFile, hand back another session onto the same file.
        0x080C => {
            let handle = make_session(system, "FSFile", file_id);
            buffer.reply_with_handle(&mut system.memory, command, handle);
            true
        }
        _ => false,
    }
}

/// commands sent to a directory session.
fn directory_command(
    system: &mut System,
    buffer: &CommandBuffer,
    header: Header,
    directory_id: u32,
) -> bool {
    let command = header.command_id();
    match command {
        // read(count, <mapped buffer>) -> entries read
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
                system.write_from_service(dest + i as u32 * DIRECTORY_ENTRY_SIZE, &raw);
            }
            buffer.set(&mut system.memory, 0, Header::new(command, 2, 2).0);
            buffer.set(&mut system.memory, 1, 0);
            buffer.set(&mut system.memory, 2, entries.len() as u32);
            buffer.set(&mut system.memory, 3, descriptor);
            buffer.set(&mut system.memory, 4, dest);
            true
        }
        // close
        0x0802 => {
            system.services.fs.directories.remove(&directory_id);
            buffer.reply(&mut system.memory, command, &[]);
            true
        }
        _ => false,
    }
}

/// lays out one directory entry the way FSDir:Read returns them, the
/// UTF-16 name, an 8.3 short name and extension, flags, and the size.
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

/// creates the session object a file or directory is reached through.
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

/// opens a file in one of the read-only archives, the title's own NCCH
/// and the system's shared data.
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

            // the media type in the *archive* path decides what this is, a game
            // reaching into its own cartridge, or, far more often, a read of
            // one of the system's shared data archives on NAND, which has
            // nothing to do with this title's content.
            let archive_path = archive_path.unwrap_or_default();
            match archive_path.media_type {
                MEDIA_NAND => open_system_archive(system, archive_path),
                MEDIA_GAMECARD => {
                    let kind = system.memory.read32(path_ptr + 8);
                    open_ncch_kind(system, kind)
                }
                MEDIA_SDMC => {
                    let content_index = system.memory.read32(path_ptr + 4) as u16;
                    let kind = system.memory.read32(path_ptr + 8);
                    let title_id = (archive_path.high_program_id as u64) << 32 | archive_path.low_program_id as u64;
                    open_sd_title(system, title_id, content_index, kind)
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
    // a binary path selects which part of the NCCH, an empty path means RomFS.
    let kind = if path_type == PATH_BINARY && path_size >= 4 {
        use zakuro_cpu::Bus;
        system.memory.read32(path_ptr)
    } else {
        SELF_NCCH_ROMFS
    };

    open_ncch_kind(system, kind)
}

/// opens one of the system's shared data archives on NAND.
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

/// stand-in contents for a shared data archive.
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
        // the update's RomFS, which a game opens besides its own, its own
        // when there is no update
        SELF_NCCH_ROMFS | SELF_NCCH_UPDATE_ROMFS => {
            let update = title.update().filter(|_| kind == SELF_NCCH_UPDATE_ROMFS);
            let (backing, path) = match update {
                Some(update) => (romfs_backing(&update.title)?, "patch:/"),
                None => (romfs_backing(title)?, "romfs:/"),
            };
            log::debug!("fs: opened {path}, {} MiB", backing.size() / (1024 * 1024));
            Some(system.services.fs.add_file(OpenFile { path: path.into(), backing }))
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

/// what a title's RomFS reads through, with its mods over it when it has
/// any.
fn romfs_backing(title: &zakuro_fs::Title) -> Option<FileBacking> {
    if let Some(layered) = title.layered.clone() {
        return Some(FileBacking::Layered(layered, title.shared_image()));
    }
    let romfs = title.romfs.as_ref()?;
    // from level 3 to the end of the RomFS
    let end = title.ncch_offset() + title.ncch.romfs_offset + title.ncch.romfs_size;
    Some(FileBacking::RomImage { image: title.shared_image(), offset: romfs.base, size: end.saturating_sub(romfs.base) })
}

/// opens a title on the SD card through the NCCH archive, the game itself
/// installed from a CIA, its update, or the content of an index of its DLC.
fn open_sd_title(system: &mut System, title_id: u64, content_index: u16, kind: u32) -> Option<u32> {
    let title = system.title.as_ref()?;
    if title_id == title.program_id() {
        return open_ncch_kind(system, kind);
    }
    if title.update().is_some_and(|update| update.title_id == title_id) {
        return open_ncch_kind(system, if kind == SELF_NCCH_ROMFS { SELF_NCCH_UPDATE_ROMFS } else { kind });
    }
    let Some(dlc) = system.dlc.iter().find(|dlc| dlc.title_id == title_id) else {
        log::warn!("fs: {title_id:016X} is not on the SD card");
        return None;
    };
    if kind != SELF_NCCH_ROMFS {
        log::warn!("fs: DLC {title_id:016X} opened as path type {kind}, which DLC does not have");
        return None;
    }
    let Some((offset, size)) = dlc.romfs(content_index) else {
        log::warn!("fs: DLC {title_id:016X} has no content {content_index}");
        return None;
    };
    let image = dlc.image();
    log::debug!("fs: opened DLC {title_id:016X} content {content_index}, {} KiB", size / 1024);
    Some(system.services.fs.add_file(OpenFile {
        path: format!("dlc:/{content_index}"),
        backing: FileBacking::RomImage { image, offset, size },
    }))
}

/// how long a read of length bytes takes on the console, in nanoseconds,
/// the numbers Citra measured reading a game card on an Old 3DS. titles
/// that load on a worker thread count on their other threads getting
/// ahead meanwhile, Animal Crossing runs out of memory when a load is
/// done before it asks.
fn read_delay(length: u32) -> u64 {
    (u64::from(length) * 94 + 582_778).max(663_124)
}

/// the bytes put at dest; a host file or a mod's that can't be read is an error, and dest is left as it was.
fn read_file(system: &mut System, file_id: u32, offset: u64, size: u32, dest: u32) -> Result<u32, ResultCode> {
    let Some(file) = system.services.fs.files.get(&file_id).cloned() else {
        return Ok(0);
    };

    Ok(match file.backing {
        FileBacking::RomImage {
            image,
            offset: base,
            size: total,
        } => {
            if offset >= total {
                return Ok(0);
            }
            let count = (size as u64).min(total - offset) as usize;
            let start = (base + offset) as usize;
            let Some(slice) = image.data().get(start..start + count) else {
                log::warn!("fs: read past the end of the ROM image");
                return Ok(0);
            };
            image.will_need(start, count);
            system.write_from_service(dest, slice);
            count as u32
        }
        FileBacking::Host(path) => {
            let mut data = vec![0u8; size as usize];
            let count = host_archive::read_at(&path, offset, &mut data)?;
            system.write_from_service(dest, &data[..count]);
            count as u32
        }
        FileBacking::Memory(data) => {
            if offset >= data.len() as u64 {
                return Ok(0);
            }
            let start = offset as usize;
            let count = (size as usize).min(data.len() - start);
            system.write_from_service(dest, &data[start..start + count]);
            count as u32
        }
        FileBacking::Layered(layered, image) => {
            let mut data = vec![0u8; (size as u64).min(layered.len().saturating_sub(offset)) as usize];
            let count = layered.read(image.data(), offset, &mut data).map_err(|error| {
                log::error!("fs: reading a mod file failed: {error}");
                errors::FS_NOT_IMPLEMENTED
            })?;
            system.write_from_service(dest, &data[..count]);
            count as u32
        }
    })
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

/// kept so the descriptor helper stays in scope for the mapped-buffer replies
/// above, which build their descriptors by hand.
pub const _MAPPED_BUFFER_RW: u32 = Descriptor::static_buffer(0, 0);

#[cfg(test)]
mod tests {
    /// the same saves by another name, and by an import since replaced, are
    /// this run's, a link out of them is not.
    #[test]
    fn a_states_path_is_found_in_the_saves_or_refused() {
        let root = std::env::temp_dir().join(format!("zakuro-own-path-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let link = |to: &Path, at: &Path| {
            // mklink takes no forward slashes
            let (to, at): (PathBuf, PathBuf) = (to.components().collect(), at.components().collect());
            #[cfg(unix)]
            std::os::unix::fs::symlink(to, at).unwrap();
            #[cfg(windows)]
            assert!(std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(at).arg(to).output().unwrap().status.success());
        };
        let files = root.join("0");
        std::fs::create_dir_all(files.join("savedata/user/sdmc")).unwrap();
        std::fs::create_dir_all(files.join("imports/new/data")).unwrap();
        // as /data/user/0 names /data/data, and an import's data/user the saves
        link(&files, &root.join("alias"));
        link(&files.join("savedata/user"), &files.join("imports/new/data/user"));
        let user = root.join("alias").join("imports").join("new").join("data").join("user");
        let own = user.join("sdmc").join("a");
        assert_eq!(own_path(&user, &own), Some(own.clone()));
        for other_name in [files.join("imports/new/data/user/sdmc/a"), files.join("savedata/user/sdmc/a"), root.join("alias/imports/old/data/user/sdmc/a")] {
            assert_eq!(own_path(&user, &other_name), Some(own.clone()), "{other_name:?}");
        }
        link(&root, &files.join("savedata/user/out"));
        for outside in ["alias/imports/old/data/other", "0/savedata/a", "alias/imports/old/data/user/../../a", "alias/imports/old/data/user"] {
            assert_eq!(own_path(&user, &root.join(outside)), None, "{outside}");
        }
        assert_eq!(own_path(&user, &files.join("savedata/user/out/a")), None);
        let _ = std::fs::remove_dir_all(root);
    }

    /// cargo test --release -p zakuro-core --lib rom_read_speed -- --ignored --nocapture
    /// what a ROM read cost with its copy on the way and without.
    #[test]
    #[ignore]
    fn rom_read_speed() {
        use std::hint::black_box;
        let mut system = crate::System::new(crate::Config::default());
        let (dest, permission) = (0x1F00_0000, crate::memory::Permission::READ | crate::memory::Permission::WRITE);
        system.memory.map(dest, 0x1800_0000, 0x40_0000, permission, crate::memory::MemoryState::Static);
        for size in [4 << 10, 64 << 10, 1 << 20] {
            let rom = vec![7u8; size];
            let times = (256 << 20) / size;
            let mut each = |copy: bool| {
                let start = std::time::Instant::now();
                for _ in 0..times {
                    let slice = black_box(&rom[..]);
                    if copy {
                        system.write_from_service(dest, &slice.to_vec());
                    } else {
                        system.write_from_service(dest, slice);
                    }
                }
                start.elapsed().as_secs_f64() * 1e6 / times as f64
            };
            let (before, after) = (each(true), each(false));
            eprintln!("rom read of {} KB: {before:.2} us before, {after:.2} us after", size >> 10);
        }
    }

    /// a save the host can't stat: neither "not formatted" nor "not found", and it is left as it was.
    #[test]
    fn a_failing_stat_answers_an_io_error_and_keeps_the_save() {
        use crate::services::host_archive::UNREADABLE;
        let (mut system, buffer) = crate::services::tests::system_with_thread();
        let user = std::env::temp_dir().join(format!("zakuro-stat-save-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&user);
        system.services.fs.user_dir = user.clone();
        let archive = HostArchive::save_data(&user, system.kernel.program_id);
        archive.format(FormatInfo::default()).unwrap();
        let root = archive.resolve("").unwrap();
        std::fs::write(root.join("main"), b"kept").unwrap();
        let failed = errors::FS_NOT_IMPLEMENTED;

        UNREADABLE.set(Some(root.clone()));
        // OpenArchive, GetFormatInfo
        for command in [0x080C, 0x0845] {
            buffer.set(&mut system.memory, 0, Header::new(command, 3, 2).0);
            for (i, word) in [ARCHIVE_SAVEDATA, PATH_EMPTY, 0, 0, 0].into_iter().enumerate() {
                buffer.set(&mut system.memory, 1 + i as u32, word);
            }
            let header = Header(buffer.get(&mut system.memory, 0));
            assert!(user_command(&mut system, &buffer, header));
            assert_eq!(buffer.get(&mut system.memory, 1), failed.0);
        }
        UNREADABLE.set(Some(root.join("main")));
        assert_eq!(archive.open_file("/main", true), Err(failed));
        UNREADABLE.set(None);
        assert_eq!(std::fs::read(root.join("main")).unwrap(), b"kept");
        std::fs::remove_dir_all(&user).unwrap();
    }

    /// a host file the storage fails: the title gets an error and no bytes, not success over zeros.
    #[test]
    fn a_failing_save_file_fails_its_commands() {
        let (mut system, buffer) = crate::services::tests::system_with_thread();
        // a directory where the file was opened
        let broken = std::env::temp_dir().join(format!("zakuro-broken-save-{}", std::process::id()));
        std::fs::create_dir_all(&broken).unwrap();
        let gone = broken.join("gone");
        for (path, size_fails) in [(broken.clone(), false), (gone, true)] {
            let file = system.services.fs.add_file(OpenFile { path: "/save".into(), backing: FileBacking::Host(path) });
            let dest = system.kernel.thread(system.kernel.current_thread.unwrap()).tls + 0x200;
            let send = |system: &mut System, id: u16, words: &[u32]| {
                buffer.set(&mut system.memory, 0, Header::new(id, words.len() as u32, 0).0);
                for (i, word) in words.iter().enumerate() {
                    buffer.set(&mut system.memory, 1 + i as u32, *word);
                }
                let header = Header(buffer.get(&mut system.memory, 0));
                assert!(file_command(system, &buffer, header, file));
                (buffer.get(&mut system.memory, 1), buffer.get(&mut system.memory, 2))
            };
            let failed = errors::FS_NOT_IMPLEMENTED.0;
            system.memory.write_bytes(dest, &[0x5A; 4]);
            assert_eq!(send(&mut system, 0x0802, &[0, 0, 4, (4 << 4) | 0xC, dest]), (failed, 0));
            let mut left = [0; 4];
            system.memory.read_bytes(dest, &mut left);
            assert_eq!(left, [0x5A; 4]);
            assert_eq!(send(&mut system, 0x0803, &[0, 0, 4, 0, (4 << 4) | 0xA, dest]), (failed, 0));
            assert_eq!(send(&mut system, 0x0805, &[1, 0]).0, failed);
            assert_eq!(send(&mut system, 0x0804, &[]).0 == failed, size_fails);
            // a failed sync at close stays the host's business
            assert_eq!(send(&mut system, 0x0808, &[]).0, 0);
        }
        std::fs::remove_dir_all(&broken).unwrap();
    }

    use super::*;
    use crate::services::tests::system_with_thread;
    use crate::services::{handle_request, Target};

    /// a title asks where it was started from and what it is.
    #[test]
    fn a_title_learns_what_it_is() {
        use zakuro_fs::testing::{ncch, write};
        const GAME: u64 = 0x0004_0000_00AB_CD00;
        let mut bytes = ncch(GAME, Some(&[1; 8]), &[]);
        bytes[0x110..0x112].copy_from_slice(b"01");
        bytes[0x150..0x15A].copy_from_slice(b"CTR-P-ABCE");
        bytes[0x20E] = 2;
        let path = write("launch-info", "game.cxi", &bytes);
        let (mut system, buffer) = system_with_thread();
        system.title = Some(zakuro_fs::Title::load(&path).unwrap());
        system.kernel.program_id = GAME;
        let mut ask = |command: u16| {
            buffer.set(&mut system.memory, 0, Header::new(command, 1, 0).0);
            handle_request(&mut system, Target::service("fs:USER".into(), 0));
            let header = buffer.header(&mut system.memory);
            (header, (1..=6).map(|i| buffer.get(&mut system.memory, i)).collect::<Vec<_>>())
        };
        let (header, words) = ask(0x082F);
        assert_eq!(header, Header::new(0x082F, 5, 0));
        assert_eq!(words[..5], [0, GAME as u32, (GAME >> 32) as u32, 2, 0]);
        let (header, words) = ask(0x082E);
        assert_eq!(header, Header::new(0x082E, 6, 0));
        let le = |b: &[u8; 4]| u32::from_le_bytes(*b);
        assert_eq!(words, [0, le(b"CTR-"), le(b"P-AB"), le(b"CE\0\0"), 0, le(b"01\x02\0")]);
        let _ = std::fs::remove_file(path);
    }

    /// MH3U makes its extra data on the SD card with the older calls,
    /// deleting it first, and asks for an SD card when they fail.
    #[test]
    fn older_extra_data_calls_make_and_delete_it() {
        let (mut system, buffer) = system_with_thread();
        let dir = std::env::temp_dir().join(format!("zakuro-extdata-{}", std::process::id()));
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
        assert_eq!(archive.exists(), Ok(true));
        assert_eq!(buffer.get(&mut system.memory, 3), 0x1000);
        buffer.set(&mut system.memory, 3, 0xDEAD);
        assert_eq!(call(&mut system, &[Header::new(0x0835, 2, 0).0, 1, 0xAE4]), 0);
        assert_eq!(archive.exists(), Ok(false));
        assert!(system.services.unimplemented.is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Fantasy Life reads another title's save by its unique id: not
    /// formatted while that title never saved, there once it did.
    #[test]
    fn another_titles_save_opens_by_unique_id() {
        use zakuro_cpu::Bus;
        let (mut system, buffer) = system_with_thread();
        let dir = std::env::temp_dir().join(format!("zakuro-othersave-{}", std::process::id()));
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

    /// files written other than by the title's own calls, and those open in
    /// a kept spot, are synced when it closes them.
    #[test]
    fn made_and_restored_files_are_still_to_be_synced() {
        let dir = std::env::temp_dir().join(format!("zakuro-made-files-{}", std::process::id()));
        let archive = HostArchive::ext_data(&dir, PLAY_COINS as u64, true);
        make_play_coins(&archive).unwrap();
        make_mii_database(&archive, "Player").unwrap();
        let coins = archive.resolve("gamecoin.dat").unwrap();
        assert!(host_archive::flush(&coins));
        assert!(host_archive::flush(&archive.resolve("CFL_DB.dat").unwrap()));

        assert!(!host_archive::flush(&coins));
        let open = OpenFile { path: "/gamecoin.dat".into(), backing: FileBacking::Host(coins.clone()) };
        open.save((&[], &[])).unwrap().open((&[], &[])).unwrap();
        assert!(host_archive::flush(&coins));
        std::fs::remove_dir_all(dir).unwrap();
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
        // the user's own, a Mii in a later place
        db[8 + 0x5C * 3] = 3;
        std::fs::write(&file, &db).unwrap();
        make_mii_database(&archive, "Player").unwrap();
        assert!(std::fs::read(&file).unwrap() == db);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
