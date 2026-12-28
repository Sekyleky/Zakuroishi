use std::io::Read;
use std::path::Path;

use super::{DESCRIPTOR_SIZE, PROGRAM_SIZE};

const MOST_INDEX_BYTES: usize = 1 << 20;
const MOST_PROGRAM_BYTES: usize = 4 * (PROGRAM_SIZE + DESCRIPTOR_SIZE);
const MOST_BINARIES: usize = 4096;
const MOST_ENTRIES: usize = 4096;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScannedProgram {
    pub code: Vec<u32>,
    pub descriptors: Vec<u32>,
    pub entry: u32,
}

pub fn scanned_programs(dir: &Path) -> Vec<ScannedProgram> {
    let Some(index) = read_at_most(&dir.join("index.tsv"), MOST_INDEX_BYTES) else { return Vec::new() };
    let index = String::from_utf8_lossy(&index);
    index.lines().take(MOST_BINARIES).filter_map(|line| programs_of_line(dir, line)).flatten().take(MOST_ENTRIES).collect()
}

fn programs_of_line(dir: &Path, line: &str) -> Option<Vec<ScannedProgram>> {
    let mut fields = line.split('\t');
    let number: u32 = fields.next()?.parse().ok()?;
    let code_words: usize = fields.next()?.parse().ok()?;
    let entries: Vec<u32> = fields.next()?.split(',').filter_map(entry_point).filter(|&entry| (entry as usize) < code_words).collect();
    if entries.is_empty() || code_words > PROGRAM_SIZE {
        return None;
    }
    let bytes = read_at_most(&dir.join(format!("{number}.bin")), MOST_PROGRAM_BYTES)?;
    let (words, cut_word) = bytes.as_chunks::<4>();
    if !cut_word.is_empty() {
        return None;
    }
    let words: Vec<u32> = words.iter().map(|&word| u32::from_le_bytes(word)).collect();
    let (code, descriptors) = words.split_at_checked(code_words)?;
    if descriptors.len() > DESCRIPTOR_SIZE {
        return None;
    }
    let program = |entry| ScannedProgram { code: code.to_vec(), descriptors: descriptors.to_vec(), entry };
    Some(entries.into_iter().map(program).collect())
}

fn entry_point(field: &str) -> Option<u32> {
    let (start, _) = field.strip_prefix(['v', 'g'])?.split_once('-')?;
    u32::from_str_radix(start, 16).ok()
}

fn read_at_most(path: &Path, most: usize) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    std::fs::File::open(path).ok()?.take(most as u64 + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() <= most).then_some(bytes)
}

#[cfg(test)]
pub(super) struct ScanFolder(pub(super) std::path::PathBuf);

#[cfg(test)]
impl ScanFolder {
    pub(super) fn new(name: &str) -> ScanFolder {
        let dir = std::env::temp_dir().join(format!("zakuro-scan-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a folder for the test");
        ScanFolder(dir)
    }

    pub(super) fn write(&self, name: &str, bytes: &[u8]) {
        std::fs::write(self.0.join(name), bytes).expect("a file for the test");
    }
}

#[cfg(test)]
impl Drop for ScanFolder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(words: &[u32]) -> Vec<u8> {
        words.iter().flat_map(|word| word.to_le_bytes()).collect()
    }

    #[test]
    fn vertex_and_geometry_entries_share_their_binary() {
        let folder = ScanFolder::new("entries");
        folder.write("index.tsv", b"0\t3\tv0-1,g2-2\t/one\n1\t1\tv0-0\tcode\n");
        folder.write("0.bin", &bytes(&[1, 2, 3, 9, 8]));
        folder.write("1.bin", &bytes(&[4]));
        let program = |code: &[u32], descriptors: &[u32], entry| ScannedProgram { code: code.to_vec(), descriptors: descriptors.to_vec(), entry };
        let expected = [program(&[1, 2, 3], &[9, 8], 0), program(&[1, 2, 3], &[9, 8], 2), program(&[4], &[], 0)];
        assert_eq!(scanned_programs(&folder.0), expected);
    }

    #[test]
    fn a_missing_index_gives_nothing() {
        let folder = ScanFolder::new("missing");
        assert!(scanned_programs(&folder.0).is_empty());
        assert!(scanned_programs(&folder.0.join("nowhere")).is_empty());
    }

    #[test]
    fn damaged_lines_and_files_are_left_out_and_the_rest_kept() {
        let folder = ScanFolder::new("damaged");
        let lines: [&[u8]; 12] = [
            b"",
            b"junk",
            b"../0\t1\tv0-0\t/outside",
            b"7\t1\tv0-0\t/no such binary",
            b"1\t9\tv0-0\t/shorter than it says",
            b"1\t4097\tv0-0\t/more code than fits",
            b"2\t1\tv0-0\t/more descriptors than fit",
            b"3\t1\tv0-0\t/cut within a word",
            b"0\t1\tv1-1,x0-0,v,vzz-1,v-1\t/no usable entry",
            b"0\t99999999999999999999\tv0-0\t/no number",
            b"4\t1\tv0-0\t/larger than any program",
            b"0\t1\tv5-6,v0-0\t\xFF\xFE",
        ];
        folder.write("index.tsv", &lines.join(&b'\n'));
        folder.write("0.bin", &bytes(&[5]));
        folder.write("1.bin", &bytes(&[5, 6]));
        folder.write("2.bin", &bytes(&[0; 2 + DESCRIPTOR_SIZE]));
        folder.write("3.bin", &[0; 7]);
        folder.write("4.bin", &vec![0; MOST_PROGRAM_BYTES + 4]);
        assert_eq!(scanned_programs(&folder.0), [ScannedProgram { code: vec![5], descriptors: vec![], entry: 0 }]);
    }

    #[test]
    fn the_largest_program_is_read_and_an_oversized_index_is_not() {
        let folder = ScanFolder::new("sizes");
        folder.write("index.tsv", b"0\t4096\tvfff-fff\t/full\n");
        folder.write("0.bin", &vec![1; MOST_PROGRAM_BYTES]);
        let found = scanned_programs(&folder.0);
        assert_eq!((found.len(), found[0].entry, found[0].code.len(), found[0].descriptors.len()), (1, 0xFFF, PROGRAM_SIZE, DESCRIPTOR_SIZE));
        let mut index = b"0\t4096\tv0-0\t/full\n".to_vec();
        index.resize(MOST_INDEX_BYTES + 1, b'\n');
        folder.write("index.tsv", &index);
        assert!(scanned_programs(&folder.0).is_empty());
    }
}
