use std::collections::hash_map::DefaultHasher;
use std::collections::BTreeMap;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

use super::{key_of, unique, Dynamic, FragmentInputs, PipelineKey, VertexStage, MOST_KEY_BYTES};

pub(super) const MOST_SCANNED: usize = 300;
const HEADER: &str = "pocket-native precache 1";
const REGISTERS: usize = 0x300;

pub(super) fn trying_path(cache: &Path) -> PathBuf {
    cache.with_extension("trying")
}

const ENDS_BEFORE_LEFT_OUT: u8 = 2;

#[derive(Default)]
struct Trial {
    ends: u8,
    making: bool,
}

pub(super) struct Trials {
    path: PathBuf,
    stamp: String,
    entries: BTreeMap<u64, Trial>,
    in_background: bool,
}

impl Trials {
    pub(super) fn open(cache: &Path, stamp: String) -> Trials {
        let path = trying_path(cache);
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        let mut lines = text.lines();
        let kept = lines.next() == Some(stamp.as_str());
        let entries = lines
            .filter(|_| kept)
            .filter_map(|line| {
                let mut fields = line.split(' ');
                let id = u64::from_str_radix(fields.next()?, 16).ok()?;
                let ends: u8 = fields.next()?.parse().ok()?;
                let ended_while_making = fields.next()? == "1";
                Some((id, Trial { ends: ends.saturating_add(ended_while_making as u8), making: false }))
            })
            .collect();
        let trials = Trials { path, stamp, entries, in_background: false };
        trials.save();
        trials
    }

    pub(super) fn leaves_out(&self, key: &PipelineKey) -> bool {
        self.entries.get(&id_of(key)).is_some_and(|trial| trial.ends >= ENDS_BEFORE_LEFT_OUT)
    }

    pub(super) fn begin(&mut self, key: &PipelineKey) {
        if !self.in_background {
            self.entries.entry(id_of(key)).or_default().making = true;
            self.save();
        }
    }

    pub(super) fn made(&mut self, key: &PipelineKey) {
        if self.entries.remove(&id_of(key)).is_some() {
            self.save();
        }
    }

    pub(super) fn set_in_background(&mut self, in_background: bool) {
        self.in_background = in_background;
        if in_background {
            for trial in self.entries.values_mut() {
                trial.making = false;
            }
            self.save();
        }
    }

    fn save(&self) {
        let lines: String = self
            .entries
            .iter()
            .filter(|(_, trial)| trial.ends > 0 || trial.making)
            .map(|(id, trial)| format!("{id:x} {} {}\n", trial.ends, trial.making as u8))
            .collect();
        let written = if lines.is_empty() {
            match std::fs::remove_file(&self.path) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
                _ => Ok(()),
            }
        } else {
            let partial = self.path.with_extension("trying.new");
            self.path
                .parent()
                .map_or(Ok(()), std::fs::create_dir_all)
                .and_then(|()| std::fs::write(&partial, format!("{}\n{lines}", self.stamp)))
                .and_then(|()| std::fs::rename(&partial, &self.path))
        };
        if let Err(error) = written {
            log::warn!("could not update {}, {error}", self.path.display());
        }
    }
}

fn id_of(key: &PipelineKey) -> u64 {
    let mut hasher = DefaultHasher::new();
    key.hash(&mut hasher);
    hasher.finish()
}

pub(super) fn keys_to_try(scan: &Path, dynamic: Dynamic) -> Vec<PipelineKey> {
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
    fn a_pipeline_is_left_out_only_after_two_starts_ended_while_making_it() {
        let dir = std::env::temp_dir().join(format!("zakuro-trying-{}", std::process::id()));
        let cache = dir.join("pipelines/game.bin");
        std::fs::create_dir_all(&dir).unwrap();
        assert!(keys_to_try(&dir, FIXED).is_empty(), "no list");
        std::fs::write(dir.join("precache.txt"), format!("{HEADER}\n0 2001 c0=1\n0 2001 c0=2\n")).unwrap();
        let keys = keys_to_try(&dir, FIXED);
        let (bad, good) = (keys[0], keys[1]);
        let open = || Trials::open(&cache, "build 1".to_owned());
        open().begin(&bad);
        let mut after_one = open();
        assert!(!after_one.leaves_out(&bad), "killed once, tried again");
        after_one.begin(&bad);
        let after_two = open();
        assert!(after_two.leaves_out(&bad) && !after_two.leaves_out(&good), "killed twice, the rest still made");
        assert!(open().leaves_out(&bad), "stays left out");
        assert!(!Trials::open(&cache, "build 2".to_owned()).leaves_out(&bad), "a new build or driver tries again");

        let mut exited = open();
        exited.begin(&good);
        exited.made(&good);
        assert!(!trying_path(&cache).exists(), "no mark after a normal exit");
        let mut paused = open();
        paused.begin(&good);
        paused.set_in_background(true);
        paused.begin(&bad);
        assert!(!trying_path(&cache).exists(), "no mark after a pause");
        let _ = std::fs::remove_dir_all(dir);
    }
}
