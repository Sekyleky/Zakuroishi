use crate::reader::Reader;
use crate::{NcchHeader, Ncsd, RomFs};

pub fn child_cia(image: &[u8]) -> Option<(u64, u64)> {
    if !Ncsd::detect(image) {
        return None;
    }
    let partition = Ncsd::parse(image).ok()?.partitions[2];
    if !partition.is_present() {
        return None;
    }
    let ncch = NcchHeader::parse(image.get(partition.offset as usize..)?).ok()?;
    if ncch.romfs_size == 0 {
        return None;
    }
    let romfs = RomFs::parse(image, partition.offset + ncch.romfs_offset).ok()?;
    let mut dirs = vec![romfs.root().ok()?];
    while let Some(dir) = dirs.pop() {
        let found = romfs.files(&dir).into_iter().find(|(_, file)| file.name.to_ascii_lowercase().ends_with(".cia"));
        if let Some((_, file)) = found {
            return Some((romfs.file_data_offset(&file), file.data_size));
        }
        dirs.extend(romfs.subdirs(&dir).into_iter().map(|(_, dir)| dir));
    }
    None
}

pub fn cia_icon(cia: &[u8]) -> Option<&[u8]> {
    const ALIGN: u64 = 0x40;
    const SMDH_SIZE: usize = 0x36C0;
    let r = Reader::new(cia);
    let align = |n: u64| n.next_multiple_of(ALIGN);
    let header = r.u32(0x00).ok()? as u64;
    let certificates = r.u32(0x08).ok()? as u64;
    let ticket = r.u32(0x0C).ok()? as u64;
    let tmd = r.u32(0x10).ok()? as u64;
    let meta = r.u32(0x14).ok()? as usize;
    let contents = r.u64(0x18).ok()?;
    if meta < 0x400 + SMDH_SIZE {
        return None;
    }
    let at = align(align(align(align(align(header) + certificates) + ticket) + tmd) + contents) as usize + 0x400;
    let smdh = cia.get(at..at + SMDH_SIZE)?;
    (&smdh[..4] == b"SMDH").then_some(smdh)
}
