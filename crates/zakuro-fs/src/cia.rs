use crate::reader::Reader;
use crate::FsError;

const HEADER_SIZE: u32 = 0x2020;
const ALIGN: u64 = 0x40;
const CONTENT_RECORDS: usize = 0xC4 + 64 * 0x24;
const CONTENT_RECORD_SIZE: usize = 0x30;
const CONTENT_ENCRYPTED: u16 = 0x0001;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TitleKind {
    Game,
    Update,
    Dlc,
    DlpChild,
}

pub fn version_name(version: u16) -> String {
    format!("{}.{}.{}", version >> 10, version >> 4 & 0x3F, version & 0xF)
}

impl TitleKind {
    pub fn of(title_id: u64) -> TitleKind {
        match title_id >> 32 {
            0x0004_000E => TitleKind::Update,
            0x0004_008C => TitleKind::Dlc,
            0x0004_0001 => TitleKind::DlpChild,
            _ => TitleKind::Game,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Cia {
    pub title_id: u64,
    pub version: u16,
    pub contents: Vec<Content>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Content {
    pub index: u16,
    pub id: u32,
    pub flags: u16,
    pub size: u64,
    pub offset: Option<u64>,
}

impl Content {
    pub fn encrypted(&self) -> bool {
        self.flags & CONTENT_ENCRYPTED != 0
    }
}

impl Cia {
    pub fn detect(data: &[u8]) -> bool {
        data.len() >= HEADER_SIZE as usize && data[..4] == HEADER_SIZE.to_le_bytes()
    }

    pub fn read(data: &[u8]) -> Result<Cia, FsError> {
        let r = Reader::new(data);
        let align = |n: u64| n.next_multiple_of(ALIGN);
        let certificates = r.u32(0x08)? as u64;
        let ticket = r.u32(0x0C)? as u64;
        let tmd_size = r.u32(0x10)? as u64;
        let tmd_offset = align(align(align(HEADER_SIZE as u64) + certificates) + ticket);
        let contents_offset = align(tmd_offset + tmd_size);

        let tmd = r.at(tmd_offset as usize)?;
        let signature = match tmd.u32_be(0)? & 0xFFFF {
            0x0000 | 0x0003 => 4 + 0x200 + 0x3C,
            0x0001 | 0x0004 => 4 + 0x100 + 0x3C,
            0x0002 | 0x0005 => 4 + 0x3C + 0x40,
            _ => return Err(FsError::BadCia("unknown TMD signature type")),
        };
        let tmd = tmd.at(signature)?;
        let title_id = tmd.u64_be(0x4C)?;
        let version = tmd.u16_be(0x9C)?;

        let present = |index: u16| {
            let byte = r.u8(0x20 + index as usize / 8).unwrap_or(0);
            byte & (0x80 >> (index % 8)) != 0
        };
        let mut offset = contents_offset;
        let mut contents = Vec::new();
        for i in 0..tmd.u16_be(0x9E)? as usize {
            let record = tmd.at(CONTENT_RECORDS + i * CONTENT_RECORD_SIZE)?;
            let index = record.u16_be(0x04)?;
            let size = record.u64_be(0x08)?;
            let here = present(index).then_some(offset);
            if here.is_some() {
                offset = align(offset + size);
            }
            contents.push(Content { index, id: record.u32_be(0x00)?, flags: record.u16_be(0x06)?, size, offset: here });
        }
        Ok(Cia { title_id, version, contents })
    }

    pub fn parse(data: &[u8]) -> Result<Cia, FsError> {
        let cia = Cia::read(data)?;
        match cia.kind() {
            TitleKind::Update => return Err(FsError::NotAGame("an update")),
            TitleKind::Dlc => return Err(FsError::NotAGame("downloadable content")),
            TitleKind::Game | TitleKind::DlpChild => {}
        }
        let executable = cia.content(0).filter(|content| content.offset.is_some()).ok_or(FsError::NoExecutablePartition)?;
        if executable.encrypted() {
            return Err(FsError::EncryptedCia);
        }
        Ok(cia)
    }

    pub fn kind(&self) -> TitleKind {
        TitleKind::of(self.title_id)
    }

    pub fn content(&self, index: u16) -> Option<Content> {
        self.contents.iter().find(|content| content.index == index).copied()
    }

    pub fn executable(&self) -> Option<(u64, u64)> {
        let content = self.content(0)?;
        Some((content.offset?, content.size))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cia(title_id: u64, content_type: u16, present: u8) -> Vec<u8> {
        let (certificates, ticket) = (0xA00u32, 0x350u32);
        let tmd_size = 0x140 + CONTENT_RECORDS + 2 * CONTENT_RECORD_SIZE;
        let mut data = vec![0u8; 0x2020];
        data[..4].copy_from_slice(&HEADER_SIZE.to_le_bytes());
        data[0x08..0x0C].copy_from_slice(&certificates.to_le_bytes());
        data[0x0C..0x10].copy_from_slice(&ticket.to_le_bytes());
        data[0x10..0x14].copy_from_slice(&(tmd_size as u32).to_le_bytes());
        data[0x20] = present;

        let tmd_offset = 0x2040 + 0xA00 + 0x380;
        data.resize(tmd_offset + tmd_size, 0);
        let tmd = &mut data[tmd_offset..];
        tmd[..4].copy_from_slice(&0x0001_0004u32.to_be_bytes());
        let header = &mut tmd[0x140..];
        header[0x4C..0x54].copy_from_slice(&title_id.to_be_bytes());
        header[0x9E..0xA0].copy_from_slice(&2u16.to_be_bytes());
        for (i, (index, size)) in [(0u16, 0x600u64), (1, 0x200)].into_iter().enumerate() {
            let record = &mut header[CONTENT_RECORDS + i * CONTENT_RECORD_SIZE..];
            record[0x04..0x06].copy_from_slice(&index.to_be_bytes());
            record[0x06..0x08].copy_from_slice(&if index == 0 { content_type } else { 0 }.to_be_bytes());
            record[0x08..0x10].copy_from_slice(&size.to_be_bytes());
        }
        data
    }

    #[test]
    fn the_executable_is_the_first_content() {
        let data = cia(0x0004_0000_0016_4800, 0, 0xC0);
        assert!(Cia::detect(&data));
        let cia = Cia::parse(&data).unwrap();
        assert_eq!(cia.title_id, 0x0004_0000_0016_4800);
        let tmd_end = 0x2040 + 0xA00 + 0x380 + 0x140 + CONTENT_RECORDS + 2 * CONTENT_RECORD_SIZE;
        assert_eq!(cia.executable(), Some(((tmd_end as u64).next_multiple_of(0x40), 0x600)));
        let manual = cia.content(1).unwrap();
        assert_eq!(manual.offset, Some(((tmd_end as u64).next_multiple_of(0x40) + 0x600).next_multiple_of(0x40)));
    }

    #[test]
    fn encrypted_updates_and_missing_games_are_refused() {
        assert!(matches!(Cia::parse(&cia(0x0004_0000_0016_4800, 1, 0xC0)), Err(FsError::EncryptedCia)));
        assert!(matches!(Cia::parse(&cia(0x0004_000E_0016_4800, 0, 0xC0)), Err(FsError::NotAGame(_))));
        assert!(matches!(Cia::parse(&cia(0x0004_0000_0016_4800, 0, 0x40)), Err(FsError::NoExecutablePartition)));
    }

    #[test]
    fn any_title_reads_with_the_contents_it_holds() {
        let mut data = cia(0x0004_008C_0016_4800, 0, 0x40);
        let tmd = 0x2040 + 0xA00 + 0x380 + 0x140;
        data[tmd + 0x9C..tmd + 0x9E].copy_from_slice(&0x0410u16.to_be_bytes());
        let cia = Cia::read(&data).unwrap();
        assert_eq!((cia.kind(), cia.version), (TitleKind::Dlc, 0x0410));
        assert_eq!(cia.content(0).unwrap().offset, None);
        assert!(cia.content(1).unwrap().offset.is_some());
        assert_eq!(TitleKind::of(0x0004_000E_0016_4800), TitleKind::Update);
        assert_eq!(TitleKind::of(0x0004_0000_0016_4800), TitleKind::Game);
    }
}
