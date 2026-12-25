//! mods, kept in the data directory's mods folder under the title's id, laid
//! out in the common mod folder layout (romfs/, exefs/, code patches). a
//! folder in it that holds a mod the same way is one more mod, unless it has a file called off; they go
//! over the title's own folder in the order of their names.

use std::path::{Path, PathBuf};

use zakuro_common::memory_map::PAGE_SIZE;
use zakuro_fs::ncch::ExHeader;
use zakuro_fs::{lz77, patch, FsError, Title};

/// the folder a title's mods go in.
pub fn dir(data_dir: &Path, program_id: u64) -> PathBuf {
    let mods = data_dir.join("mods");
    let upper = mods.join(format!("{program_id:016X}"));
    let lower = mods.join(format!("{program_id:016x}"));
    if !upper.exists() && lower.exists() { lower } else { upper }
}

/// whether a folder in a title's mods folder is a mod of its own, not a part
/// of the folder's mod or a leftover. the same rule as ModArchive.modName.
fn mod_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    !name.starts_with('.')
        && !lower.contains(".previous-")
        && !["romfs", "romfs_ext", "exefs", "textures", EXHEADER].contains(&lower.as_str())
        && !CODE.contains(&lower.as_str())
}

/// the folders of a title's mods that are on, in the order they apply: the
/// title's mods folder itself, then the mods in it by name, a later one
/// winning.
pub fn roots(data_dir: &Path, program_id: u64) -> Vec<PathBuf> {
    let dir = dir(data_dir, program_id);
    let Ok(entries) = std::fs::read_dir(&dir) else { return Vec::new() };
    let mut mods: Vec<PathBuf> = entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()) && entry.file_name().to_str().is_some_and(mod_name))
        .map(|entry| entry.path())
        .filter(|path| !path.join("off").exists())
        .collect();
    mods.sort();
    mods.insert(0, dir);
    mods
}

/// the folders of the title's texture packs, each laid out in the common
/// texture pack layout (textures/<title id>/), a later one's pictures over an earlier one's.
pub fn textures(data_dir: &Path, program_id: u64) -> Vec<PathBuf> {
    roots(data_dir, program_id).into_iter().map(|root| root.join("textures")).filter(|path| path.is_dir()).collect()
}

/// the files that change a title's code, each in the mod's folder or in its
/// exefs folder.
const CODE: [&str; 3] = ["code.bin", "code.ips", "code.bps"];

/// the extended header a mod gives in place of the title's, in its folder,
/// which a mod that makes the code longer needs.
const EXHEADER: &str = "exheader.bin";

/// whether the title's mods folder holds a mod.
pub fn present(data_dir: &Path, program_id: u64) -> bool {
    roots(data_dir, program_id).iter().any(|dir| {
        let files = ["romfs", "romfs_ext"].iter().any(|part| std::fs::read_dir(dir.join(part)).is_ok_and(|mut entries| entries.next().is_some()));
        files || CODE.iter().any(|name| find(dir, name).is_some()) || dir.join(EXHEADER).is_file()
    })
}

/// the exheader.bin of the title's mods, the 0x400 bytes that describe the
/// program and what they say, when it looks like the title's, its code
/// starting where the title's does, as an exheader still encrypted would
/// not. the code in the ExeFS is the game's own, so whether it is
/// compressed stays as the game's exheader says.
pub fn exheader(title: &Title, data_dir: &Path) -> Option<(Vec<u8>, ExHeader)> {
    roots(data_dir, title.program_id()).iter().rev().find_map(|dir| exheader_in(title, &dir.join(EXHEADER)))
}

fn exheader_in(title: &Title, path: &Path) -> Option<(Vec<u8>, ExHeader)> {
    let mut bytes = std::fs::read(path).ok()?;
    let Some(described) = bytes.get(..ExHeader::HASHED_SIZE) else {
        log::warn!("mods: {} is {} bytes, an exheader has {}", path.display(), bytes.len(), ExHeader::HASHED_SIZE);
        return None;
    };
    match ExHeader::parse(described) {
        Ok(mut exheader) if exheader.text.address == title.exheader.text.address => {
            exheader.compress_code = title.exheader.compress_code;
            bytes.truncate(ExHeader::HASHED_SIZE);
            bytes[0x0D] = bytes[0x0D] & !1 | title.exheader.compress_code as u8;
            Some((bytes, exheader))
        }
        Ok(_) => {
            log::warn!("mods: {} is not this game's exheader, or is still encrypted, it is left out", path.display());
            None
        }
        Err(error) => {
            log::warn!("mods: {}: {error}", path.display());
            None
        }
    }
}

fn find(dir: &Path, name: &str) -> Option<PathBuf> {
    [dir.join("exefs").join(name), dir.join(name)].into_iter().find(|path| path.is_file())
}

/// a patch format, applying a patch to data.
type Patch = fn(&[u8], &[u8]) -> Result<Vec<u8>, FsError>;

/// the title's code with its mods' changes to it, a code.bin in its place,
/// then a code.ips or code.bps patch over it, and whether there were any.
pub fn code(title: &Title, data_dir: Option<&Path>) -> Result<(Vec<u8>, bool), FsError> {
    let original = title.code()?;
    let Some(data_dir) = data_dir else {
        return Ok((original, false));
    };
    let mut code = original.clone();
    for dir in roots(data_dir, title.program_id()) {
        if let Some(path) = find(&dir, "code.bin") {
            match std::fs::read(&path) {
                Ok(bytes) => {
                    code = decompressed(bytes, title);
                    log::info!("mods: the game's code is {}", path.display());
                }
                Err(error) => log::warn!("mods: {}: {error}", path.display()),
            }
        }
        let patches: [(&str, Patch); 2] = [("code.ips", patch::ips), ("code.bps", patch::bps)];
        for (name, apply) in patches {
            let Some(path) = find(&dir, name) else { continue };
            match std::fs::read(&path).map_err(FsError::from).and_then(|patch| apply(&patch, &code)) {
                Ok(patched) => {
                    code = patched;
                    log::info!("mods: {} patched the game's code", path.display());
                }
                Err(error) => log::warn!("mods: {}: {error}", path.display()),
            }
        }
    }
    let modded = code != original;
    Ok((code, modded))
}

/// a code.bin as the game runs it. most are kept decompressed, one that is
/// too short for the segments the exheader describes is still compressed.
fn decompressed(bytes: Vec<u8>, title: &Title) -> Vec<u8> {
    let exheader = &title.exheader;
    let needed = (exheader.text.num_pages + exheader.rodata.num_pages) * PAGE_SIZE + exheader.data.size;
    if bytes.len() >= needed as usize {
        return bytes;
    }
    lz77::decompress(&bytes).unwrap_or(bytes)
}

/// lays the title's mods over it, saying in the log what they changed.
pub fn lay(title: &mut Title, data_dir: Option<&Path>) {
    let Some(data_dir) = data_dir else {
        return;
    };
    let dir = dir(data_dir, title.program_id());
    if !dir.is_dir() {
        return;
    }
    let dirs = roots(data_dir, title.program_id());
    if let Some((_, exheader)) = exheader(title, data_dir) {
        log::info!("mods: the game's exheader is a mod's");
        title.exheader = exheader;
    }
    match title.lay_mods(&dirs) {
        Ok(Some(changes)) => log::info!(
            "mods from {}: {} files replaced, {} added, {} patched, {} removed",
            dir.display(),
            changes.replaced,
            changes.added,
            changes.patched,
            changes.removed
        ),
        Ok(None) => log::info!("mods: {} changes nothing in the game's files", dir.display()),
        Err(error) => log::warn!("mods: {} can't be laid over the game: {error}", dir.display()),
    }
    // and over the update's files, which a game reads besides its own
    if let Some(update) = title.update_mut() {
        match update.title.lay_mods(&dirs) {
            Ok(Some(changes)) => log::info!(
                "mods over the update's files: {} replaced, {} added, {} patched, {} removed",
                changes.replaced,
                changes.added,
                changes.patched,
                changes.removed
            ),
            Ok(None) => {}
            Err(error) => log::warn!("mods: {} can't be laid over the update: {error}", dir.display()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_mods_that_are_on_apply_in_name_order() {
        let data = std::env::temp_dir().join(format!("zakuro-mod-roots-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        let id = 0x0004_0000_0005_5D00;
        assert!(roots(&data, id).is_empty());
        let mods = dir(&data, id);
        for name in ["b/textures", "a/romfs", "c off/romfs", "romfs", "textures", "exefs", ".deleting-x", "romfs.previous-1"] {
            std::fs::create_dir_all(mods.join(name)).unwrap();
        }
        std::fs::write(mods.join("c off").join("off"), b"").unwrap();
        std::fs::write(mods.join("note.txt"), b"").unwrap();
        assert_eq!(roots(&data, id), [mods.clone(), mods.join("a"), mods.join("b")]);
        assert_eq!(textures(&data, id), [mods.join("textures"), mods.join("b").join("textures")]);
        assert!(!present(&data, id), "empty folders and textures change no game files");
        std::fs::write(mods.join("a").join("code.ips"), b"PATCHEOF").unwrap();
        assert!(present(&data, id));
        std::fs::remove_dir_all(data).unwrap();
    }
}
