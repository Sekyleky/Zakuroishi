use std::path::{Path, PathBuf};

use super::{key_of, unique, Dynamic, FragmentInputs, PipelineKey, VertexStage, MOST_KEY_BYTES};

pub(super) const MOST_SCANNED: usize = 300;
const HEADER: &str = "pocket-native precache 1";
const REGISTERS: usize = 0x300;

pub(super) fn trying_path(cache: &Path) -> PathBuf {
    cache.with_extension("trying")
}

pub(super) fn mark_trying(cache: &Path) {
    let mark = trying_path(cache);
    if mark.exists() {
        return;
    }
    let written = mark.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| std::fs::write(&mark, b""));
    if let Err(error) = written {
        log::warn!("could not write {}, {error}", mark.display());
    }
}

pub(super) fn keys_to_try(cache: &Path, scan: &Path, dynamic: Dynamic) -> Vec<PipelineKey> {
    if trying_path(cache).exists() {
        log::warn!("pipelines from the game's files are left out, the game ended while they were made");
        return Vec::new();
    }
    let list = scan.join("precache.txt");
    match std::fs::metadata(&list) {
        Ok(meta) if meta.len() <= MOST_KEY_BYTES => std::fs::read_to_string(&list).map(|text| scanned_keys(&text, dynamic)).unwrap_or_default(),
        _ => Vec::new(),
    }
}

pub(crate) fn scanned_keys(text: &str, dynamic: Dynamic) -> Vec<PipelineKey> {
    let mut lines = text.lines();
    if lines.next() != Some(HEADER) {
        return Vec::new();
    }
    unique(lines.filter_map(scanned_key).map(|key| key.for_driver(dynamic, true)))
}

fn scanned_key(line: &str) -> Option<PipelineKey> {
    let mut fields = line.split_whitespace().skip(1);
    let flags = u32::from_str_radix(fields.next()?, 16).ok()?;
    let mut registers = [0u32; REGISTERS];
    for field in fields {
        let (register, value) = field.split_once('=')?;
        *registers.get_mut(usize::from_str_radix(register, 16).ok()?)? = u32::from_str_radix(value, 16).ok()?;
    }
    let w_buffer = flags >> 12 & 1;
    let inputs = FragmentInputs { textures: flags & 7, lit: flags & 1 << 17 != 0, depth_flags: w_buffer, writes_depth: w_buffer != 0 };
    Some(key_of(&registers, inputs, true, VertexStage::Placed))
}

#[cfg(test)]
mod tests {
    use super::super::{GENERIC, WRITES_DEPTH};
    use super::*;
    use crate::blend::LogicOp;

    const FIXED: Dynamic = Dynamic { blend: false, logic_op: false };
    const FREE: Dynamic = Dynamic { blend: true, logic_op: true };

    fn random_registers(seed: &mut u32) -> [u32; REGISTERS] {
        let mut registers = [0; REGISTERS];
        for register in [
            0x80, 0xC0, 0xC1, 0xC2, 0xC4, 0xC8, 0xC9, 0xCA, 0xCC, 0xD0, 0xD8, 0xE0, 0xF0, 0xF8, 0xFC, 0x100, 0x101, 0x102, 0x104, 0x107, 0x112, 0x113,
        ] {
            *seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            registers[register] = *seed ^ *seed >> 15;
        }
        registers
    }

    fn line_of(registers: &[u32], flags: u32) -> String {
        let fields = registers.iter().enumerate().filter(|(_, &value)| value != 0).map(|(register, value)| format!(" {register:x}={value:x}"));
        format!("3:1c {flags:x}{}", fields.collect::<String>())
    }

    #[test]
    fn a_line_makes_the_key_a_draw_with_those_registers_makes() {
        let mut seed = 9;
        for case in 0..500u32 {
            let registers = random_registers(&mut seed);
            let (textures, w_buffer, lit) = (case & 7, case >> 3 & 1, case >> 4 & 1 != 0);
            let flags = textures | (2 | w_buffer) << 12 | w_buffer << 16 | (lit as u32) << 17;
            let text = format!("{HEADER}\n{}\n", line_of(&registers, flags));
            let drawn = key_of(&registers, FragmentInputs { textures, lit, depth_flags: w_buffer, writes_depth: w_buffer != 0 }, true, VertexStage::Placed);
            for dynamic in [FIXED, FREE] {
                assert_eq!(scanned_keys(&text, dynamic), [drawn.for_driver(dynamic, true)], "case {case}");
            }
            assert_eq!(drawn.fragment[28], w_buffer * (1 | WRITES_DEPTH));
        }
    }

    #[test]
    fn a_known_line_reads_as_its_registers_say() {
        let text = format!("{HEADER}\n0 22001 80=12001 c0=e30e3 c1=5 100=e40100 101=76760000 104=ff51 107=1f41 113=f\n");
        let keys = scanned_keys(&text, FIXED);
        assert_eq!(keys.len(), 1);
        let key = keys[0];
        assert_eq!((key.blend, key.logic_op, key.mask, key.depth), (Some(0x7676_0000), None, 0xF, true));
        assert_eq!((key.fragment[0], key.fragment[6], key.fragment[25], key.fragment[26], key.fragment[27]), (0xE_00E3, 5, 0x2001, 1, 0x51));
        assert!(!key.is_generic() && GENERIC != key.fragment);
        let logic = scanned_keys(&format!("{HEADER}\n0 2000 100=e40000 102=9 107=700 113=1\n"), FIXED);
        assert_eq!((logic[0].blend, logic[0].logic_op, logic[0].mask), (None, Some(LogicOp::Or), 7));
    }

    #[test]
    fn lines_that_draw_alike_count_once_and_broken_ones_not_at_all() {
        let text = format!("{HEADER}\n1:0 2001 c0=1 e0=5\n2:8 2001 c0=1 e0=0\n1:0 2001 c0=2\n1:0\n1:0 zz c0=1\n1:0 2001 c0\n1:0 2001 300=1\n1:0 2001 c0=x\n\n");
        assert_eq!(scanned_keys(&text, FIXED).len(), 2);
        let blended = format!("{HEADER}\n1:0 2001 100=100 101=76760000 107=f00 113=f\n1:0 2001 100=100 101=1010000 107=f00 113=f\n");
        assert_eq!((scanned_keys(&blended, FIXED).len(), scanned_keys(&blended, FREE).len()), (2, 1));
        assert!(scanned_keys(&text.replacen('1', "2", 1), FIXED).is_empty(), "another version");
        assert!(scanned_keys("", FIXED).is_empty());
    }

    #[test]
    fn a_mark_left_behind_leaves_the_scan_out() {
        let dir = std::env::temp_dir().join(format!("zakuro-trying-{}", std::process::id()));
        let cache = dir.join("pipelines/game.bin");
        std::fs::create_dir_all(&dir).unwrap();
        assert!(keys_to_try(&cache, &dir, FIXED).is_empty(), "no list");
        std::fs::write(dir.join("precache.txt"), format!("{HEADER}\n0 2001 c0=1\n")).unwrap();
        assert_eq!(keys_to_try(&cache, &dir, FIXED).len(), 1);
        mark_trying(&cache);
        assert!(trying_path(&cache).exists() && keys_to_try(&cache, &dir, FIXED).is_empty());
        std::fs::remove_file(trying_path(&cache)).unwrap();
        assert_eq!(keys_to_try(&cache, &dir, FIXED).len(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }
}
