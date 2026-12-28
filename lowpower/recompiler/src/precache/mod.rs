mod bch;
mod cgfx;
mod lists;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

#[cfg(test)]
pub(crate) use lists::raw_key;
pub use lists::{learn, Files, TITLE_HEADER};

use crate::rom::Title;
use crate::shaders::{self, Limits, Shbin};

pub const HEADER: &str = "pocket-native precache 1";

const STAGES: [usize; 6] = [0xC0, 0xC8, 0xD0, 0xD8, 0xF0, 0xF8];
const UNIT_PARAMS: [usize; 3] = [0x83, 0x93, 0x9B];
const COORDINATES: [u32; 6] = [0, 0x2000, 0x2100, 0x2200, 0x100, 0x200];
const DISABLE: [u32; 6] = [20, 21, 22, 16, 17, 19];
const FOG_MODES: [u32; 2] = [0, 5];
const ETC1A4: u32 = 13;
const MOST: usize = 2000;
const LONGEST_NAME: usize = 1024;

struct Found<'a> {
    limits: &'a Limits<'a>,
    formats: HashMap<String, u32>,
    cgfx: cgfx::Models,
    bch: bch::Models,
}

impl<'a> Found<'a> {
    fn new(limits: &'a Limits<'a>) -> Found<'a> {
        Found { limits, formats: HashMap::new(), cgfx: cgfx::Models::default(), bch: bch::Models::default() }
    }
}

pub fn write(title: &Title, found: &[Shbin], dir: &Path, lists: &[&Path], limits: &Limits) -> std::io::Result<usize> {
    let mut seen = Found::new(limits);
    shaders::files(title, limits, &mut |data, source| {
        if data.starts_with(b"CGFX") {
            cgfx::read(data, source, &mut seen);
        } else if data.starts_with(b"BCH\0") {
            bch::read(data, source, &mut seen);
        }
    });
    let named: HashSet<Vec<u8>> = title.code().map(|code| code.split(|&byte| byte == 0).filter(|piece| could_be_a_name(piece)).map(<[u8]>::to_vec).collect()).unwrap_or_default();
    let mut lines = cgfx::lines(&seen, found, &named);
    bch::lines(&seen, found, &mut lines);
    lists::add(title, found, dir, lists, limits, &mut lines)?;
    unfolded_out(&mut lines);
    let mut lines: Vec<(String, usize)> = lines.into_iter().collect();
    if lines.is_empty() {
        return Ok(0);
    }
    lines.sort_by_cached_key(|(line, rank)| (!writes_shadows(line), std::cmp::Reverse(*rank), line.clone()));
    if lines.len() > MOST {
        println!("{} shaders worked out, the {MOST} the most materials share kept", lines.len());
        lines.truncate(MOST);
    }
    std::fs::write(dir.join("precache.txt"), std::iter::once(HEADER).chain(lines.iter().map(|(line, _)| line.as_str())).collect::<Vec<_>>().join("\n") + "\n")?;
    Ok(lines.len())
}

fn could_be_a_name(piece: &[u8]) -> bool {
    (1..=LONGEST_NAME).contains(&piece.len()) && piece.iter().all(|byte| (b' '..=b'~').contains(byte))
}

fn writes_shadows(line: &str) -> bool {
    const FRAGMENT_OPERATION: &str = "100";
    const SHADOW: u32 = 3;
    line.split(' ').filter_map(|field| field.split_once('=')).any(|(register, value)| register == FRAGMENT_OPERATION && u32::from_str_radix(value, 16).is_ok_and(|value| value & 3 == SHADOW))
}

fn unfolded_out(lines: &mut HashMap<String, usize>) {
    let folded: HashSet<String> = lines.keys().filter_map(|line| Some(line.split(' ').next()?.rsplit_once(":s")?.0.to_owned())).collect();
    lines.retain(|line, _| line.split(' ').next().is_none_or(|vertex| !folded.contains(vertex)));
}

fn light_regs(config0: u32, config1: u32, [absolute, inputs, scales]: [u32; 3], light: u32, count: u32) -> BTreeMap<usize, u32> {
    let slots = (0..count).fold(0, |slots, slot| slots | slot << (4 * slot));
    let mut regs = BTreeMap::from([(0x8F, 1), (0x1C2, count - 1), (0x1C3, config0), (0x1C4, config1), (0x1D0, absolute), (0x1D1, inputs), (0x1D2, scales), (0x1D9, slots)]);
    for slot in 0..8 {
        regs.insert(0x149 + 0x10 * slot, if slot < count as usize { light } else { 1 });
    }
    regs
}

fn commands(d: &[u8], at: usize, words: usize, regs: &mut BTreeMap<usize, u32>) -> Option<()> {
    let w = (0..words).map(|k| u32_at(d, at + 4 * k)).collect::<Option<Vec<u32>>>()?;
    let mut j = 0;
    while j + 1 < w.len() {
        let (param, header) = (w[j], w[j + 1]);
        let (register, mask, extra, sequential) = ((header & 0xFFFF) as usize, header >> 16 & 0xF, (header >> 20 & 0xFF) as usize, header >> 31 != 0);
        if header == 0 || register >= 0x300 || mask == 0 {
            break;
        }
        let bytes = (0..4).filter(|byte| mask >> byte & 1 != 0).fold(0u32, |bits, byte| bits | 0xFF << (8 * byte));
        for (k, value) in std::iter::once(param).chain(w[(j + 2).min(w.len())..(j + 2 + extra).min(w.len())].iter().copied()).enumerate() {
            let target = if sequential { register + k } else { register };
            let old = regs.get(&target).copied().unwrap_or(0);
            regs.insert(target, old & !bytes | value & bytes);
        }
        j += 2 + extra + (extra & 1);
    }
    Some(())
}

fn u16_at(d: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(d.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(d: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(d.get(at..at + 4)?.try_into().ok()?))
}

fn cstr(d: &[u8], at: usize) -> Option<String> {
    let end = d.get(at..)?.iter().take(LONGEST_NAME + 1).position(|&byte| byte == 0)?;
    Some(d[at..at + end].iter().map(|&byte| byte as char).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_keep_what_their_byte_masks_leave() {
        let mut regs = BTreeMap::from([(0x107, 0x1F00)]);
        let words: Vec<u8> = [0x41u32, 0x0001_0107, 0x0300_0000, 0x000F_0126].iter().flat_map(|word| word.to_le_bytes()).collect();
        commands(&words, 0, 4, &mut regs).unwrap();
        assert_eq!(regs[&0x107], 0x1F41);
        assert_eq!(regs[&0x126], 0x0300_0000);
    }

    #[test]
    fn a_line_that_writes_shadows_is_told_by_its_fragment_operation() {
        assert!(writes_shadows("3:1c 2000 c0=1 100=e40103"));
        assert!(!writes_shadows("3:1c 2000 c0=3 100=e40100 1003=3"));
        assert!(!writes_shadows("3:1c 2000 c0=3"));
    }

    #[test]
    fn whole_lines_of_a_folded_program_are_left_out() {
        let mut lines: HashMap<String, usize> = ["3:1c:s5 a", "3:1c b", "3:1d b", "0 c"].into_iter().map(|line| (line.to_owned(), 1)).collect();
        unfolded_out(&mut lines);
        let mut left: Vec<&str> = lines.keys().map(String::as_str).collect();
        left.sort();
        assert_eq!(left, ["0 c", "3:1c:s5 a", "3:1d b"]);
    }

    #[test]
    fn another_game_s_list_counts_where_its_materials_are_ours() {
        assert_eq!(lists::material("2000 c0=e3 c1=4 c2=1 83=6 f8=ff c8=1f d9=3 cc=2"), "c0=e3 c2=1 c8=1f f8=ff");
        let ours: HashSet<String> = ["1 c0=a c8=b", "1 c0=c"].into_iter().map(lists::material).collect();
        assert!(lists::shares_materials(&ours, ["2 83=6 c0=a c8=b 100=1", "1 c0=d", "1 c0=e", "1 c0=f"].into_iter()));
        assert!(!lists::shares_materials(&ours, ["1 c0=d", "1 c0=e", "1 c0=f", "1 c0=a 2=1", "1 c0=g"].into_iter()));
        assert!(lists::shares_materials(&HashSet::new(), ["1 c0=d"].into_iter()));
    }

    #[test]
    fn a_list_line_s_switches_go_into_the_precache() {
        let files = HashMap::from([("00000000000000ab".to_owned(), 3)]);
        let raw = HashMap::from([("r12@code@8+9@30+4".to_owned(), 5)]);
        let numbered = |vertex: &str| lists::numbered(vertex, true, &files, &raw);
        assert_eq!(numbered("00000000000000ab:1c:s5").as_deref(), Some("3:1c:s5"));
        assert_eq!(numbered("r12@code@8+9@30+4:4:5:6:s1f").as_deref(), Some("5:4:5:6:s1f"));
        assert_eq!(numbered("00000000000000ab:1c").as_deref(), Some("3:1c"));
        assert_eq!(numbered("00000000000000cd:1c:s5"), None);
        assert_eq!(numbered("0").as_deref(), Some("0"));
    }
}

pub fn learn_into(rom: &Path, recorded: &Path, list: &Path) -> Result<String, String> {
    let title = Title::load(rom).map_err(|e| format!("{}: {e}", rom.display()))?;
    let found = shaders::find(&title, &Limits::DESKTOP).binaries;
    let (mut lines, unknown) = learn(&|file| _ = shaders::files(&title, &Limits::DESKTOP, file), &found, recorded).map_err(|e| format!("{}: {e}", recorded.display()))?;
    let learned = lines.len();
    let before = std::fs::read_to_string(list).unwrap_or_default();
    if before.lines().next() == Some(TITLE_HEADER) {
        lines.extend(before.lines().skip(1).map(str::to_owned));
    }
    let added = lines.len() - before.lines().count().saturating_sub(1);
    let text = std::iter::once(TITLE_HEADER.to_owned()).chain(lines).collect::<Vec<_>>().join("\n") + "\n";
    list.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| std::fs::write(list, text)).map_err(|e| format!("{}: {e}", list.display()))?;
    Ok(format!("{learned} shaders from the run, {added} new to {}{}", list.display(), if unknown > 0 { format!(", {unknown} with a vertex program the game's files have not") } else { String::new() }))
}
