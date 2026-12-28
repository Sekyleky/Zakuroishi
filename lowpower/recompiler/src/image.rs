use crate::rom::{CodeSetInfo, Error, Title};

use crate::discover::{Program, Source};

const PAGE_SIZE: usize = 0x1000;

pub struct Segment {
    pub base: u32,
    pub bytes: Vec<u8>,
}

impl Segment {
    pub fn end(&self) -> u32 {
        self.base + self.bytes.len() as u32
    }

    pub fn contains(&self, address: u32) -> bool {
        address >= self.base && address < self.end()
    }

    pub fn read32(&self, address: u32) -> Option<u32> {
        let offset = address.checked_sub(self.base)? as usize;
        let bytes = self.bytes.get(offset..offset + 4)?;
        Some(u32::from_le_bytes(bytes.try_into().unwrap()))
    }

    pub fn write32(&mut self, address: u32, value: u32) {
        let offset = (address - self.base) as usize;
        self.bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }

    pub fn read16(&self, address: u32) -> Option<u16> {
        let offset = address.checked_sub(self.base)? as usize;
        let bytes = self.bytes.get(offset..offset + 2)?;
        Some(u16::from_le_bytes(bytes.try_into().unwrap()))
    }

    pub fn words(&self) -> impl Iterator<Item = (u32, u32)> + '_ {
        self.bytes
            .as_chunks::<4>()
            .0
            .iter()
            .enumerate()
            .map(|(i, word)| (self.base + i as u32 * 4, u32::from_le_bytes(*word)))
    }
}

pub struct Image {
    pub entry: u32,
    pub text: Segment,
    pub text_end: u32,
    pub rodata: Segment,
    pub data: Segment,
}

impl Image {
    pub fn from_title(title: &Title) -> Result<Image, Error> {
        let code = title.code()?;
        let header = &title.exheader;
        let segment = |info: CodeSetInfo, offset: usize, size: usize| Segment {
            base: info.address,
            bytes: code.get(offset..(offset + size).min(code.len())).unwrap_or_default().to_vec(),
        };
        let rodata_offset = header.text.num_pages as usize * PAGE_SIZE;
        let data_offset = rodata_offset + header.rodata.num_pages as usize * PAGE_SIZE;
        Ok(Image {
            entry: header.text.address,
            text_end: header.text.address + header.text.size,
            text: segment(header.text, 0, rodata_offset),
            rodata: segment(header.rodata, rodata_offset, header.rodata.size as usize),
            data: segment(header.data, data_offset, header.data.size as usize),
        })
    }

    pub fn into_program(self, exports: &[u32], imported: &[u32]) -> Program {
        let entry = std::iter::once((self.entry, Source::Entry));
        let exports = exports.iter().map(|&address| (address, Source::Export));
        let imported = imported.iter().map(|&address| (address, Source::Import));
        let pointers = [&self.rodata, &self.data]
            .into_iter()
            .flat_map(Segment::words)
            .filter(|&(_, value)| self.text.contains(value & !1) && value & !1 < self.text_end)
            .map(|(_, value)| (value, Source::Pointer));
        let seeds = entry.chain(exports).chain(imported).chain(pointers).collect();
        Program { text: self.text, seeds, slots: None }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::discover::{self, Mode};

    const BASE: u32 = 0x0010_0000;

    fn segment(base: u32, words: &[u32]) -> Segment {
        Segment { base, bytes: words.iter().flat_map(|w| w.to_le_bytes()).collect() }
    }

    #[test]
    fn a_call_into_the_padding_after_text_is_followed_but_no_pointer_there() {
        let image = Image {
            entry: BASE,
            text: segment(BASE, &[0xEB00_0000, 0xE12F_FF1E, 0xE12F_FF1E]),
            text_end: BASE + 8,
            rodata: segment(0x0020_0000, &[BASE + 8]),
            data: segment(0x0030_0000, &[]),
        };
        let program = image.into_program(&[], &[]);
        assert_eq!(program.seeds.len(), 1);
        assert!(discover::analyze(&program).functions.contains_key(&(BASE + 8)));
    }

    #[test]
    fn pointers_in_data_become_functions() {
        let image = Image {
            entry: BASE,
            text: segment(BASE, &[0xE12F_FF1E, 0x4770_4770, 0xE12F_FF1E]),
            text_end: BASE + 12,
            rodata: segment(0x0020_0000, &[BASE + 8, 12345]),
            data: segment(0x0030_0000, &[BASE + 5]),
        };
        let program = image.into_program(&[], &[]);
        assert_eq!(program.seeds.len(), 3);
        let analysis = discover::analyze(&program);
        assert_eq!(analysis.functions[&(BASE + 8)].source, Source::Pointer);
        assert_eq!(analysis.functions[&(BASE + 4)].mode, Mode::Thumb);
    }
}
