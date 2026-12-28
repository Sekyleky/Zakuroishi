use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Instant;

const READ_AHEAD_BLOCKS: usize = 2048;

fn read_ahead(path: &str, blocks: Vec<u32>) {
    let Ok(file) = std::fs::File::open(path) else { return };
    std::thread::spawn(move || {
        use std::os::unix::fs::FileExt;
        unsafe {
            libc::nice(19);
            libc::syscall(libc::SYS_ioprio_set, 1, 0, 3 << 13);
        }
        let started = Instant::now();
        let block = zakuro_core::services::fs::ROM_BLOCK;
        let mut buffer = vec![0u8; block];
        let mut read = 0usize;
        for &index in blocks.iter().take(READ_AHEAD_BLOCKS) {
            read += file.read_at(&mut buffer, index as u64 * block as u64).unwrap_or(0);
        }
        log::info!("read {} MiB of the ROM ahead in {:.1} s", read >> 20, started.elapsed().as_secs_f64());
    });
}

pub struct ReadAhead {
    path: PathBuf,
    earlier: Vec<u32>,
    saved: Arc<Mutex<Vec<u8>>>,
    writing: Option<JoinHandle<()>>,
}

impl ReadAhead {
    pub fn start(rom: &str, data: &Path, read: bool) -> ReadAhead {
        let path = data.join("rom-blocks");
        let saved = std::fs::read(&path).unwrap_or_default();
        let earlier: Vec<u32> = saved.as_chunks::<4>().0.iter().map(|b| u32::from_le_bytes(*b)).collect();
        if read {
            read_ahead(rom, earlier.clone());
        } else {
            log::info!("switch: ROM read-ahead off");
        }
        ReadAhead { path, earlier, saved: Arc::new(Mutex::new(saved)), writing: None }
    }

    pub fn save(&mut self) {
        if self.writing.as_ref().is_some_and(|writing| !writing.is_finished()) {
            return;
        }
        let now = zakuro_core::services::fs::rom_blocks();
        let seen: HashSet<u32> = now.iter().copied().collect();
        let merged: Vec<u8> = now.iter().chain(self.earlier.iter().filter(|block| !seen.contains(block))).take(READ_AHEAD_BLOCKS * 2).flat_map(|block| block.to_le_bytes()).collect();
        if *self.saved.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) == merged {
            return;
        }
        let (path, saved) = (self.path.clone(), self.saved.clone());
        self.writing = Some(std::thread::spawn(move || {
            if crate::settings::write_safely(&path, &merged).is_err() {
                log::warn!("could not save {}", path.display());
            } else {
                *saved.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = merged;
            }
        }));
    }

    pub fn finish(mut self) {
        self.wait();
        self.save();
        self.wait();
    }

    fn wait(&mut self) {
        if let Some(writing) = self.writing.take() {
            let _ = writing.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_is_written_only_when_it_changed() {
        let data = std::env::temp_dir().join(format!("zakuro-readahead-{}", std::process::id()));
        std::fs::create_dir_all(&data).unwrap();
        let path = data.join("rom-blocks");
        std::fs::write(&path, 7u32.to_le_bytes()).unwrap();
        let mut list = ReadAhead::start("/nonexistent", &data, false);
        std::fs::remove_file(&path).unwrap();
        list.save();
        list.wait();
        assert!(!path.exists());
        list.earlier.push(9);
        list.finish();
        assert_eq!(std::fs::read(&path).unwrap(), [7u32.to_le_bytes(), 9u32.to_le_bytes()].concat());
        let _ = std::fs::remove_dir_all(data);
    }
}
