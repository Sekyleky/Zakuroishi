//! writable archives, kept as directories on the host.

use std::collections::BTreeSet;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use zakuro_common::result::{errors, ResultCode};

/// how an archive was formatted, which is what GetFormatInfo reports.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FormatInfo {
    pub total_size: u32,
    pub directories: u32,
    pub files: u32,
    pub duplicate_data: bool,
}

impl FormatInfo {
    fn encode(self) -> [u8; 16] {
        let mut out = [0u8; 16];
        out[0..4].copy_from_slice(&self.total_size.to_le_bytes());
        out[4..8].copy_from_slice(&self.directories.to_le_bytes());
        out[8..12].copy_from_slice(&self.files.to_le_bytes());
        out[12] = self.duplicate_data as u8;
        out
    }

    fn decode(data: &[u8]) -> Option<FormatInfo> {
        let word = |i: usize| Some(u32::from_le_bytes(data.get(i..i + 4)?.try_into().ok()?));
        Some(FormatInfo {
            total_size: word(0)?,
            directories: word(4)?,
            files: word(8)?,
            duplicate_data: *data.get(12)? != 0,
        })
    }
}

/// one entry of a directory listing.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DirectoryEntry {
    pub name: String,
    pub is_directory: bool,
    pub size: u64,
}

/// a writable archive, a host directory standing in for one of the
/// console's save filesystems.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct HostArchive {
    root: PathBuf,
}

impl HostArchive {
    pub fn at(root: impl Into<PathBuf>) -> HostArchive {
        HostArchive { root: root.into() }
    }

    /// the running title's own save data.
    pub fn save_data(base: &Path, program_id: u64) -> HostArchive {
        HostArchive::at(base.join("savedata").join(format!("{program_id:016X}")))
    }

    /// extra data, which titles keep outside their save, caches, downloaded
    /// content, data shared between versions of a game.
    pub fn ext_data(base: &Path, id: u64, shared: bool) -> HostArchive {
        let dir = if shared { "extdata/shared" } else { "extdata" };
        HostArchive::at(base.join(dir).join(format!("{id:016X}")))
    }

    pub fn system_save_data(base: &Path, id: u64) -> HostArchive {
        HostArchive::at(base.join("nand/system-save").join(format!("{id:016X}")))
    }

    pub fn sdmc(base: &Path) -> HostArchive {
        HostArchive::at(base.join("sdmc"))
    }

    /// moves it where moved says, false when that is nowhere.
    pub(crate) fn move_to(&mut self, moved: impl Fn(&Path) -> Option<PathBuf>) -> bool {
        moved(&self.root).map(|root| self.root = root).is_some()
    }

    pub fn exists(&self) -> Result<bool, ResultCode> {
        is_dir(&self.root)
    }

    /// creates the archive empty, discarding anything already in it, both
    /// how a title makes its save the first time and how it wipes one.
    pub fn format(&self, info: FormatInfo) -> Result<(), ResultCode> {
        let old = stat(&self.root)?.is_some();
        changing();
        if old {
            std::fs::remove_dir_all(&self.root).map_err(io_error)?;
        }
        std::fs::create_dir_all(&self.root).map_err(io_error)?;
        std::fs::write(self.format_path(), info.encode()).map_err(io_error)?;
        log::info!("fs: formatted {:?}", self.root);
        Ok(())
    }

    /// removes the archive entirely, so it reads as never created.
    pub fn delete(&self) -> Result<(), ResultCode> {
        if !self.exists()? {
            return Err(errors::FS_NOT_FOUND_INVALID_STATE);
        }
        changing();
        std::fs::remove_dir_all(&self.root).map_err(io_error)?;
        let _ = std::fs::remove_file(self.format_path());
        Ok(())
    }

    /// what the archive was formatted with, or None if it never was.
    pub fn format_info(&self) -> Result<Option<FormatInfo>, ResultCode> {
        if !self.exists()? {
            return Ok(None);
        }
        let data = std::fs::read(self.format_path()).unwrap_or_default();
        Ok(Some(FormatInfo::decode(&data).unwrap_or_default()))
    }

    fn format_path(&self) -> PathBuf {
        let mut name = self.root.clone().into_os_string();
        name.push(".format");
        PathBuf::from(name)
    }

    /// maps a path inside the archive to a host path, refusing anything
    /// that would step outside it.
    pub fn resolve(&self, path: &str) -> Result<PathBuf, ResultCode> {
        let mut host = self.root.clone();
        for part in path.split(['/', '\\']) {
            match part {
                "" | "." => {}
                ".." => return Err(errors::FS_INVALID_PATH),
                name => host.push(name),
            }
        }
        Ok(host)
    }

    fn parent_exists(host: &Path) -> Result<bool, ResultCode> {
        host.parent().map_or(Ok(false), is_dir)
    }

    /// the host file behind path, created empty first if create is set
    /// and it does not exist yet.
    pub fn open_file(&self, path: &str, create: bool) -> Result<PathBuf, ResultCode> {
        let host = self.resolve(path)?;
        if let Some(found) = stat(&host)? {
            if found.is_file() {
                return Ok(host);
            }
            if found.is_dir() {
                return Err(errors::FS_UNEXPECTED_FILE_OR_DIRECTORY);
            }
        }
        if !Self::parent_exists(&host)? {
            return Err(errors::FS_PATH_NOT_FOUND);
        }
        if !create {
            // homebrew knows this one as a missing file on the SD card, the
            // other makes its first save look broken
            return Err(if self.root.ends_with("sdmc") { errors::FS_NOT_FOUND } else { errors::FS_FILE_NOT_FOUND });
        }
        changing();
        create_new(&host).map_err(io_error)?;
        wrote(&host);
        Ok(host)
    }

    pub fn create_file(&self, path: &str, size: u64) -> Result<(), ResultCode> {
        let host = self.resolve(path)?;
        if stat(&host)?.is_some() {
            return Err(errors::FS_FILE_ALREADY_EXISTS);
        }
        if !Self::parent_exists(&host)? {
            return Err(errors::FS_PATH_NOT_FOUND);
        }
        changing();
        wrote(&host);
        let file = create_new(&host).map_err(io_error)?;
        file.set_len(size).map_err(|error| {
            // none rather than one of the wrong size, which the title would
            // take for its save
            let _ = std::fs::remove_file(&host);
            io_error(error)
        })
    }

    pub fn delete_file(&self, path: &str) -> Result<(), ResultCode> {
        let host = self.resolve(path)?;
        if !is_file(&host)? {
            return Err(errors::FS_FILE_NOT_FOUND);
        }
        changing();
        std::fs::remove_file(&host).map_err(io_error)?;
        unsynced().remove(&host);
        Ok(())
    }

    pub fn rename_file(&self, from: &str, to: &str) -> Result<(), ResultCode> {
        let (from, to) = (self.resolve(from)?, self.resolve(to)?);
        if !is_file(&from)? {
            return Err(errors::FS_FILE_NOT_FOUND);
        }
        if stat(&to)?.is_some() {
            return Err(errors::FS_FILE_ALREADY_EXISTS);
        }
        changing();
        std::fs::rename(&from, &to).map_err(io_error)?;
        // the new name is a write too, the next flush of the file takes it along
        unsynced().remove(&from);
        wrote(&to);
        Ok(())
    }

    pub fn create_directory(&self, path: &str) -> Result<(), ResultCode> {
        let host = self.resolve(path)?;
        if stat(&host)?.is_some() {
            return Err(errors::FS_DIRECTORY_ALREADY_EXISTS);
        }
        if !Self::parent_exists(&host)? {
            return Err(errors::FS_PATH_NOT_FOUND);
        }
        changing();
        std::fs::create_dir(host).map_err(io_error)
    }

    pub fn delete_directory(&self, path: &str, recursive: bool) -> Result<(), ResultCode> {
        let host = self.resolve(path)?;
        if !is_dir(&host)? || host == self.root {
            return Err(errors::FS_PATH_NOT_FOUND);
        }
        changing();
        if recursive {
            return std::fs::remove_dir_all(host).map_err(io_error);
        }
        if std::fs::read_dir(&host).map_err(io_error)?.next().is_some() {
            return Err(errors::FS_DIRECTORY_NOT_EMPTY);
        }
        std::fs::remove_dir(host).map_err(io_error)
    }

    pub fn rename_directory(&self, from: &str, to: &str) -> Result<(), ResultCode> {
        let (from, to) = (self.resolve(from)?, self.resolve(to)?);
        if !is_dir(&from)? {
            return Err(errors::FS_PATH_NOT_FOUND);
        }
        if stat(&to)?.is_some() {
            return Err(errors::FS_DIRECTORY_ALREADY_EXISTS);
        }
        changing();
        std::fs::rename(&from, &to).map_err(io_error)?;
        // the files still to be synced go along
        let mut files = unsynced();
        let moved: Vec<PathBuf> = files.iter().filter(|file| file.starts_with(&from)).cloned().collect();
        for file in moved {
            if let Ok(inside) = file.strip_prefix(&from) {
                files.insert(to.join(inside));
                files.remove(&file);
            }
        }
        Ok(())
    }

    /// lists a directory, sorted by name so the order is stable.
    pub fn list(&self, path: &str) -> Result<Vec<DirectoryEntry>, ResultCode> {
        let host = self.resolve(path)?;
        let found = stat(&host)?;
        if found.as_ref().is_some_and(|found| found.is_file()) {
            return Err(errors::FS_UNEXPECTED_FILE_OR_DIRECTORY);
        }
        if !found.is_some_and(|found| found.is_dir()) {
            return Err(errors::FS_PATH_NOT_FOUND);
        }
        let mut entries = Vec::new();
        for entry in std::fs::read_dir(host).map_err(io_error)? {
            let entry = entry.map_err(io_error)?;
            // None: gone since it was listed
            let Some(metadata) = stat(&entry.path())? else { continue };
            entries.push(DirectoryEntry {
                name: entry.file_name().to_string_lossy().into_owned(),
                is_directory: metadata.is_dir(),
                size: if metadata.is_dir() { 0 } else { metadata.len() },
            });
        }
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(entries)
    }
}

#[cfg(test)]
thread_local! {
    /// a path whose stat fails on this thread, as on a failing card.
    pub(crate) static UNREADABLE: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

/// what is at path, None only when the host says there is nothing. a host that
/// can't say is an I/O error: "not found" or "not formatted" would have a title
/// make its save anew over the one that is there.
fn stat(path: &Path) -> Result<Option<std::fs::Metadata>, ResultCode> {
    use std::io::ErrorKind::{InvalidFilename, NotADirectory, NotFound};
    let found = std::fs::metadata(path);
    #[cfg(test)]
    let found = match UNREADABLE.with_borrow(|bad| bad.as_deref() == Some(path)) {
        true => Err(std::io::ErrorKind::PermissionDenied.into()),
        false => found,
    };
    match found {
        Ok(found) => Ok(Some(found)),
        Err(error) if matches!(error.kind(), NotFound | NotADirectory | InvalidFilename) => Ok(None),
        Err(error) => Err(io_error(error)),
    }
}

fn is_file(path: &Path) -> Result<bool, ResultCode> {
    Ok(stat(path)?.is_some_and(|found| found.is_file()))
}

fn is_dir(path: &Path) -> Result<bool, ResultCode> {
    Ok(stat(path)?.is_some_and(|found| found.is_dir()))
}

/// a new empty file, never emptying one that is there.
fn create_new(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new().write(true).create_new(true).open(path)
}

/// reads up to buffer.len() bytes at offset, returning how many were
/// there to read, fewer only at the end of the file. a read the host fails
/// is an error: zeros or a short count with success look like damaged save
/// data to a title. the code is the one a failed write gives, neither "not
/// found" nor "not formatted", which would have a title make its save anew.
pub fn read_at(path: &Path, offset: u64, buffer: &mut [u8]) -> Result<usize, ResultCode> {
    let failed = |error| {
        log::error!("fs: reading {path:?} failed");
        io_error(error)
    };
    let mut file = std::fs::File::open(path).map_err(failed)?;
    file.seek(SeekFrom::Start(offset)).map_err(failed)?;
    let mut total = 0;
    while total < buffer.len() {
        match file.read(&mut buffer[total..]) {
            Ok(0) => break,
            Ok(n) => total += n,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(failed(error)),
        }
    }
    Ok(total)
}

thread_local! {
    static WRITES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// how often the save data was about to change so far, by this thread, the
/// one the console runs on.
pub(crate) fn writes() -> u64 {
    WRITES.get()
}

fn changing() {
    WRITES.set(WRITES.get() + 1);
}

/// writes data at offset, growing the file if needed.
pub fn write_at(path: &Path, offset: u64, data: &[u8]) -> Result<(), ResultCode> {
    changing();
    wrote(path);
    std::fs::OpenOptions::new()
        .write(true)
        .open(path)
        .and_then(|mut file| {
            file.seek(SeekFrom::Start(offset))?;
            file.write_all(data)
        })
        .map_err(|error| {
            log::error!("fs: writing {path:?} failed");
            io_error(error)
        })
}

/// the files written since they were last synced, the only ones flush has
/// anything to do for.
static UNSYNCED: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());

fn unsynced() -> MutexGuard<'static, BTreeSet<PathBuf>> {
    UNSYNCED.lock().unwrap_or_else(|e| e.into_inner())
}

/// the file at path has changes the next flush of it has to sync.
pub(crate) fn wrote(path: &Path) {
    unsynced().insert(path.to_path_buf());
}

/// makes what was written to a file reach the storage, a handheld's power
/// can go any moment after a save. a sync takes milliseconds, so a file not
/// written since its last one is left alone. true when it synced.
pub fn flush(path: &Path) -> bool {
    if !unsynced().remove(path) {
        return false;
    }
    // opened to write, which Windows flushes no file without
    if let Err(error) = std::fs::OpenOptions::new().write(true).open(path).and_then(|file| file.sync_all()) {
        log::warn!("fs: flushing {path:?} failed");
        // ponytail: the title is told nothing. its writes are in the host's cache and an error here could stop it
        // halfway through a save; answer Flush with it once the console's own code for that is known.
        // a full card is still reported to the player.
        let _ = io_error(error);
        wrote(path);
    }
    true
}

static FULL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// whether a save found no room since this was last asked.
pub fn storage_full() -> bool {
    FULL.swap(false, std::sync::atomic::Ordering::Relaxed)
}

pub fn size_of(path: &Path) -> u64 {
    std::fs::metadata(path).map_or(0, |m| m.len())
}

/// the size of an open host file, an error where the host can't say.
pub fn stat_size(path: &Path) -> Result<u64, ResultCode> {
    std::fs::metadata(path).map(|m| m.len()).map_err(io_error)
}

pub fn set_size(path: &Path, size: u64) -> Result<(), ResultCode> {
    changing();
    wrote(path);
    std::fs::OpenOptions::new()
        .write(true)
        .open(path)
        .and_then(|file| file.set_len(size))
        .map_err(io_error)
}

fn io_error(error: std::io::Error) -> ResultCode {
    log::error!("fs: host filesystem error: {error}");
    if error.kind() == std::io::ErrorKind::StorageFull {
        FULL.store(true, std::sync::atomic::Ordering::Relaxed);
        return errors::FS_NO_SPACE;
    }
    errors::FS_NOT_IMPLEMENTED
}

#[cfg(test)]
mod tests {
    use super::*;

    /// a host file that fails: a directory where the file was, or nothing.
    #[test]
    fn a_failing_host_file_is_an_error_not_zeros() {
        let root = std::env::temp_dir().join(format!("zakuro-io-error-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("broken")).unwrap();
        std::fs::write(root.join("short"), b"abc").unwrap();
        // the end of a file is not an error
        assert_eq!(read_at(&root.join("short"), 1, &mut [0; 8]), Ok(2));
        assert_eq!(read_at(&root.join("short"), 9, &mut [0; 8]), Ok(0));
        for bad in [root.join("broken"), root.join("gone")] {
            assert_eq!(read_at(&bad, 0, &mut [0; 8]), Err(errors::FS_NOT_IMPLEMENTED));
            assert_eq!(write_at(&bad, 0, b"x"), Err(errors::FS_NOT_IMPLEMENTED));
            assert_eq!(set_size(&bad, 1), Err(errors::FS_NOT_IMPLEMENTED));
            // still to be synced after a sync that failed
            assert!(flush(&bad));
            assert!(flush(&bad));
            unsynced().remove(&bad);
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// a stat the host fails is an I/O error, and nothing is created, emptied or replaced over it.
    #[test]
    fn a_failing_stat_is_not_a_missing_file() {
        let root = std::env::temp_dir().join(format!("zakuro-stat-error-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("dir")).unwrap();
        std::fs::write(root.join("save"), b"kept").unwrap();
        std::fs::write(root.join("other"), b"other").unwrap();
        let archive = HostArchive::at(root.clone());
        let io = errors::FS_NOT_IMPLEMENTED;
        let fails = |path: &Path| UNREADABLE.set(Some(path.to_path_buf()));

        fails(&root.join("save"));
        assert_eq!(archive.open_file("/save", false), Err(io));
        assert_eq!(archive.open_file("/save", true), Err(io));
        assert_eq!(archive.create_file("/save", 0), Err(io));
        assert_eq!(archive.rename_file("/other", "/save"), Err(io));
        assert_eq!(archive.rename_file("/save", "/moved"), Err(io));
        assert_eq!(archive.delete_file("/save"), Err(io));
        assert_eq!(archive.list("/"), Err(io));
        // the parent
        fails(&root.join("dir"));
        assert_eq!(archive.open_file("/dir/new", true), Err(io));
        assert_eq!(archive.create_file("/dir/new", 1), Err(io));
        assert_eq!(archive.create_directory("/dir"), Err(io));
        assert_eq!(archive.delete_directory("/dir", true), Err(io));
        assert_eq!(archive.rename_directory("/dir", "/moved"), Err(io));
        // the archive itself
        fails(&root);
        assert_eq!(archive.exists(), Err(io));
        assert_eq!(archive.format_info(), Err(io));
        assert_eq!(archive.format(FormatInfo::default()), Err(io));
        assert_eq!(archive.delete(), Err(io));
        UNREADABLE.set(None);

        assert_eq!(std::fs::read(root.join("save")).unwrap(), b"kept");
        assert_eq!(std::fs::read(root.join("other")).unwrap(), b"other");
        assert!(root.join("dir").is_dir() && !root.join("dir/new").exists() && !root.join("moved").exists());
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// only what was written is synced, and every write that was is.
    #[test]
    fn flush_syncs_only_written_files() {
        let root = std::env::temp_dir().join(format!("zakuro-flush-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("dir")).unwrap();
        std::fs::write(root.join("save"), b"old").unwrap();
        let archive = HostArchive::at(root.clone());

        // opened, read, closed
        let save = archive.open_file("/save", false).unwrap();
        assert_eq!(read_at(&save, 0, &mut [0; 3]), Ok(3));
        assert!(!flush(&save));
        // written, closed
        write_at(&save, 0, b"new").unwrap();
        assert!(flush(&save));
        // written, flushed, closed
        write_at(&save, 0, b"two").unwrap();
        assert!(flush(&save));
        assert!(!flush(&save));
        set_size(&save, 1).unwrap();
        assert!(flush(&save));

        // made by the title, then moved before any flush
        archive.create_file("/dir/a", 4).unwrap();
        archive.rename_directory("/dir", "/moved").unwrap();
        let a = archive.open_file("/moved/a", false).unwrap();
        assert!(flush(&a));
        archive.rename_file("/moved/a", "/moved/b").unwrap();
        assert!(flush(&archive.open_file("/moved/b", false).unwrap()));
        // made by opening it
        assert!(flush(&archive.open_file("/moved/c", true).unwrap()));
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// a mark leaves a path only when the file did, or was synced.
    #[test]
    fn a_failed_operation_keeps_the_mark() {
        let root = std::env::temp_dir().join(format!("zakuro-mark-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("dir")).unwrap();
        let archive = HostArchive::at(root.clone());
        let a = archive.open_file("/dir/a", true).unwrap();
        let marked = |path: &Path| unsynced().contains(path);

        // renames into a folder that is not there
        write_at(&a, 0, b"new").unwrap();
        assert!(archive.rename_file("/dir/a", "/none/a").is_err());
        assert!(marked(&a));
        assert!(archive.rename_directory("/dir", "/none/dir").is_err());
        assert!(marked(&a));

        // a delete the system refuses
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(&a).unwrap();
            assert!(archive.delete_file("/dir/a").is_err());
            drop(held);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let set = |mode| std::fs::set_permissions(root.join("dir"), std::fs::Permissions::from_mode(mode)).unwrap();
            set(0o555);
            // root deletes all the same
            let refused = std::fs::File::create(root.join("dir/probe")).is_err();
            if refused {
                assert!(archive.delete_file("/dir/a").is_err());
            }
            set(0o755);
        }
        assert!(marked(&a));
        assert!(flush(&a));

        // a sync that fails is tried again
        let late = root.join("late");
        wrote(&late);
        assert!(flush(&late));
        assert!(marked(&late));
        std::fs::write(&late, b"x").unwrap();
        assert!(flush(&late));
        assert!(!flush(&late));

        // a delete that works drops the mark
        write_at(&a, 0, b"end").unwrap();
        archive.delete_file("/dir/a").unwrap();
        assert!(!marked(&a));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn sdmc_missing_files_use_the_libctru_errno_compatible_result() {
        let base = scratch("sdmc-missing-file");
        let archive = HostArchive::sdmc(&base);
        std::fs::create_dir_all(base.join("sdmc")).unwrap();
        assert_eq!(archive.open_file("/emerald3ds.sav", false), Err(errors::FS_NOT_FOUND));
        assert_eq!(archive.open_file("/missing/file", false), Err(errors::FS_PATH_NOT_FOUND));
        let created = archive.open_file("/emerald3ds.sav", true).unwrap();
        assert_eq!(archive.open_file("/emerald3ds.sav", false), Ok(created));
        // The result expected by existing retail save-archive callers stays.
        std::fs::create_dir_all(base.join("other")).unwrap();
        let retail = HostArchive::at(base.join("other"));
        assert_eq!(retail.open_file("/absent", false), Err(errors::FS_FILE_NOT_FOUND));
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn opening_a_saved_file_as_a_directory_distinguishes_it_from_a_missing_replay() {
        let base = scratch("replay");
        let archive = HostArchive::save_data(&base, 0x0004_0000_0003_0800);
        archive.format(FormatInfo::default()).unwrap();
        archive.create_directory("/replay").unwrap();
        let replay = "//replay/replay04.dat";
        assert_eq!(archive.list(replay), Err(errors::FS_PATH_NOT_FOUND));
        archive.create_file(replay, 32).unwrap();
        assert_eq!(archive.list(replay), Err(errors::FS_UNEXPECTED_FILE_OR_DIRECTORY));
        assert!(archive.open_file(replay, false).is_ok());
        std::fs::remove_dir_all(base).unwrap();
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("zakuro-archive-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn an_archive_that_was_never_formatted_does_not_exist() {
        let base = scratch("fresh");
        let archive = HostArchive::save_data(&base, 0x0004_0000_0011_C500);
        assert_eq!(archive.exists(), Ok(false));
        assert_eq!(archive.format_info(), Ok(None));
    }

    #[test]
    fn format_records_its_parameters_and_empties_the_archive() {
        let base = scratch("format");
        let archive = HostArchive::save_data(&base, 1);
        let info = FormatInfo { total_size: 0x10_0000, directories: 4, files: 8, duplicate_data: true };
        archive.format(info).unwrap();
        archive.create_file("/main", 0x100).unwrap();
        assert_eq!(archive.format_info(), Ok(Some(info)));

        archive.format(info).unwrap();
        assert_eq!(archive.open_file("/main", false), Err(errors::FS_FILE_NOT_FOUND));
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn files_round_trip_through_the_host() {
        let base = scratch("files");
        let archive = HostArchive::ext_data(&base, 0x11C5, false);
        archive.format(FormatInfo::default()).unwrap();
        archive.create_directory("/dir").unwrap();
        archive.create_file("/dir/data.bin", 4).unwrap();
        assert_eq!(archive.create_file("/dir/data.bin", 4), Err(errors::FS_FILE_ALREADY_EXISTS));
        assert_eq!(archive.create_file("/missing/x", 4), Err(errors::FS_PATH_NOT_FOUND));

        let host = archive.open_file("/dir/data.bin", false).unwrap();
        assert_eq!(write_at(&host, 2, b"abcd"), Ok(()));
        assert_eq!(size_of(&host), 6);
        let mut buffer = [0u8; 8];
        assert_eq!(read_at(&host, 0, &mut buffer), Ok(6));
        assert_eq!(&buffer[..6], b"\0\0abcd");

        let listing = archive.list("/dir").unwrap();
        assert_eq!(listing, vec![DirectoryEntry { name: "data.bin".into(), is_directory: false, size: 6 }]);
        assert_eq!(archive.delete_directory("/dir", false), Err(errors::FS_DIRECTORY_NOT_EMPTY));
        archive.delete_directory("/dir", true).unwrap();
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn paths_cannot_escape_the_archive() {
        let archive = HostArchive::at("/tmp/zakuro-never-created");
        assert_eq!(archive.resolve("/../etc/passwd"), Err(errors::FS_INVALID_PATH));
    }
}
