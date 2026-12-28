use recomp3ds::{codegen, discover, image::Image, rom::ExHeader};

pub fn sources(header: &ExHeader, original: &[u8], patched: Vec<u8>) -> Vec<(String, String)> {
    let base = header.text.address;
    let mut next = u64::from(base);
    for segment in [header.text, header.rodata, header.data] {
        if segment.num_pages != 0 && u64::from(segment.address) != next {
            return Vec::new();
        }
        next += u64::from(segment.num_pages) * 4096;
    }
    if u64::from(base) + patched.len() as u64 > u64::from(u32::MAX) {
        return Vec::new();
    }
    let mut program = Image::from_code(header, &patched).into_program(&[], &[]);
    program.text.bytes = patched;
    let mut analysis = discover::analyze(&program);
    analysis.functions.retain(|&entry, function| {
        codegen::recompiles(entry, function) && function.instructions.iter().any(|&address| {
            let offset = (address - base) as usize;
            let width = if function.mode == discover::Mode::Thumb
                && !program.text.read16(address).is_some_and(|op| op >> 11 == 0b11110) {
                2
            } else {
                4
            };
            program.text.bytes.get(offset..offset + width).is_some_and(|bytes| {
                bytes.iter().enumerate().any(|(i, &byte)| original.get(offset + i).copied().unwrap_or(0) != byte)
            })
        })
    });
    if analysis.functions.is_empty() {
        return Vec::new();
    }
    codegen::generate(&[codegen::Unit { module: None, program: &program, analysis: &analysis }], &[])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emits_only_changed_code_including_padding_and_bss() {
        let mut ex = [0; 0x400];
        ex[0x10..0x1c].copy_from_slice(&[0x100000u32, 1, 24].map(u32::to_le_bytes).concat());
        let mut header = ExHeader::read(&ex);
        let mut original = vec![0; 4096];
        original[..24].copy_from_slice(&[0xeb000002u32, 0xe1a00000, 0xe12fff1e, 0, 0xe3a00001, 0xe12fff1e].map(u32::to_le_bytes).concat());
        assert!(sources(&header, &original, original.clone()).is_empty());
        let mut patched = original.clone();
        patched[4..8].copy_from_slice(&0xeb000005u32.to_le_bytes());
        patched[32..40].copy_from_slice(&[0xeb0003f6u32, 0xe12fff1e].map(u32::to_le_bytes).concat());
        patched.extend_from_slice(&[0xe3a00002u32, 0xe12fff1e].map(u32::to_le_bytes).concat());
        let files = sources(&header, &original, patched.clone());
        let tables = &files.iter().find(|(_, text)| text.contains("origin_pieces[]")).unwrap().1;
        for at in ["0x00100000u", "0x00100020u", "0x00101000u"] {
            assert!(tables.contains(at), "{tables}");
        }
        assert!(!tables.contains("0x00100010u"), "{tables}");
        header.data.num_pages = 1;
        header.data.address = 0x200000;
        assert!(sources(&header, &original, patched).is_empty());
    }
}
