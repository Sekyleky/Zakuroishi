use std::{
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
};

/// `data/states/<PROGRAM_ID>/<slot>.state`; slot 0 is the quick state.
pub fn state_path(data: &Path, program_id: u64, slot: u8, key: &str) -> PathBuf {
    data.join("states")
        .join(format!("{program_id:016X}"))
        .join(key)
        .join(format!("{slot}.state"))
}

/// Where the game was left, beside its numbered states.
pub fn resume_path(data: &Path, program_id: u64, key: &str) -> PathBuf {
    state_path(data, program_id, 0, key).with_file_name("resume.state")
}

/// A spot that could not be written must not be offered as if it were current: the older one is
/// put aside as resume.lost, which also says at the next start that it happened.
fn mark_lost(path: &Path) {
    let lost = path.with_extension("lost");
    if fs::rename(path, &lost).is_err() {
        if let Err(error) = File::create(&lost) {
            log::error!("where you left off: could not note the failure: {error}");
        }
        if let Err(error) = fs::remove_file(path) {
            if error.kind() != std::io::ErrorKind::NotFound {
                log::error!("where you left off: the old file stays: {error}");
            }
        }
    }
}

/// Whether writing the spot failed and the player has not been told yet.
pub fn take_lost(path: &Path) -> bool {
    fs::remove_file(path.with_extension("lost")).is_ok()
}

/// The one thread writing resume.state, so the loop does not wait for the disk. Dropping it, on
/// every way out of the game, waits for an open write.
#[derive(Default)]
pub struct Writer {
    thread: Option<std::thread::JoinHandle<Result<(), String>>>,
    failed: Option<String>,
}
impl Writer {
    /// Waits for the open write, if any.
    pub fn wait(&mut self) {
        if let Some(thread) = self.thread.take() {
            if let Err(error) = thread.join().unwrap_or_else(|_| Err("the state writer stopped".into())) {
                self.failed = Some(error);
            }
        }
    }
    /// A write that failed since the last call; does not wait.
    pub fn error(&mut self) -> Option<String> {
        if self.thread.as_ref().is_some_and(|thread| thread.is_finished()) {
            self.wait();
        }
        self.failed.take()
    }
    /// Saves after the write before it is done: the newest wins, and the temporary file has one writer.
    fn start(&mut self, path: PathBuf, bytes: Vec<u8>) {
        self.wait();
        self.thread = Some(std::thread::spawn(move || {
            let started = std::time::Instant::now();
            let result = save(&path, &bytes);
            match &result {
                Ok(()) => drop(take_lost(&path)),
                Err(_) => mark_lost(&path),
            }
            log::info!("resume state: {} bytes written in {} ms", bytes.len(), started.elapsed().as_millis());
            result
        }));
    }
}
impl Drop for Writer {
    fn drop(&mut self) {
        self.wait();
        if let Some(error) = self.failed.take() {
            log::error!("where you left off not saved: {error}");
        }
    }
}

/// Writes where the game is left. A room or a game that has drawn nothing yet
/// gives nothing to come back to: the old file goes instead, and `state` is not asked for.
pub fn save_resume(writer: &mut Writer, path: &Path, in_room: bool, drawn: bool, state: impl FnOnce() -> Result<Vec<u8>, String>) -> Result<(), String> {
    if in_room || !drawn {
        writer.wait();
        take_lost(path);
        return match fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("Could not remove the old state: {e}")),
            _ => Ok(()),
        };
    }
    let started = std::time::Instant::now();
    let bytes = match state() {
        Ok(bytes) => bytes,
        Err(error) => {
            writer.wait();
            mark_lost(path);
            return Err(error);
        }
    };
    log::info!("resume state: built in {} ms", started.elapsed().as_millis());
    writer.start(path.to_owned(), bytes);
    Ok(())
}

/// A failed save leaves the previous slot untouched.
pub fn save(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = path.parent().ok_or("state path has no parent")?;
    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let temporary = path.with_extension("tmp");
    let result = (|| {
        let mut file = File::create(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result.map_err(|e| format!("Could not save state: {e}"))
}
pub fn load(path: &Path) -> Result<Vec<u8>, String> {
    const LIMIT: u64 = 512 * 1024 * 1024;
    let file = File::open(path).map_err(|e| format!("Could not open saved state: {e}"))?;
    if file.metadata().map_err(|e| e.to_string())?.len() > LIMIT {
        return Err("Saved state is too large".into());
    }
    let mut bytes = Vec::new();
    file.take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > LIMIT {
        return Err("Saved state grew while being read".into());
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn slot_zero_keeps_the_quick_state_path() {
        let data = Path::new("data");
        let id = 0x00040000001B5100;
        assert_eq!(
            state_path(data, id, 0, ""),
            data.join("states").join("00040000001B5100").join("0.state")
        );
        assert_eq!(state_path(data, id, 7, "patched"), data.join("states/00040000001B5100/patched/7.state"));
        assert_eq!(state_path(data, id, 7, "").file_name().unwrap(), "7.state");
    }
    #[test]
    fn resume_state_lies_beside_the_slots_and_is_written_whole_or_not_at_all() {
        let data = std::env::temp_dir().join(format!("zakuro-resume-{}", std::process::id()));
        let path = resume_path(&data, 0x00040000001B5100, "patched");
        assert_eq!(path, state_path(&data, 0x00040000001B5100, 1, "patched").with_file_name("resume.state"));
        let mut writer = Writer::default();
        let mut run = |room, drawn, state: Result<Vec<u8>, String>| {
            let result = save_resume(&mut writer, &path, room, drawn, || state);
            writer.wait();
            result.err().or_else(|| writer.error())
        };
        // a state that cannot be made or written puts the older one aside, noted once, and leaves no half one
        let lost = path.with_extension("lost");
        for made in [false, true] {
            assert_eq!(run(false, true, Ok(b"old".to_vec())), None);
            if made {
                fs::create_dir(path.with_extension("tmp")).unwrap();
                assert!(run(false, true, Ok(b"new".to_vec())).is_some());
                fs::remove_dir(path.with_extension("tmp")).unwrap();
            } else {
                assert!(run(false, true, Err("no".into())).is_some());
            }
            assert!(!path.exists());
            assert_eq!(load(&lost).unwrap(), b"old");
            assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
            assert!(take_lost(&path));
            assert!(!take_lost(&path));
        }
        // a later spot that is written takes the note away
        assert!(run(false, true, Err("no".into())).is_some());
        assert_eq!(run(false, true, Ok(b"old".to_vec())), None);
        assert!(!lost.exists());
        for (room, drawn) in [(true, true), (false, false)] {
            assert_eq!(run(false, true, Ok(b"old".to_vec())), None);
            assert_eq!(run(room, drawn, Err("no state is asked for".into())), None);
            assert!(!path.exists());
            assert_eq!(run(room, drawn, Err("no state is asked for".into())), None);
        }
        // two quick saves: the newest wins, and dropping the writer waits for it
        let (first, second) = (vec![1; 8 << 20], vec![2; 1 << 20]);
        save_resume(&mut writer, &path, false, true, || Ok(first)).unwrap();
        save_resume(&mut writer, &path, false, true, || Ok(second.clone())).unwrap();
        drop(writer);
        assert_eq!(load(&path).unwrap(), second);
        assert!(!path.with_extension("tmp").exists());
        // removing waits for the open write, which would bring the file back
        let mut writer = Writer::default();
        save_resume(&mut writer, &path, false, true, || Ok(vec![3; 8 << 20])).unwrap();
        save_resume(&mut writer, &path, true, true, || panic!()).unwrap();
        drop(writer);
        assert!(!path.exists());
        fs::remove_dir_all(data).unwrap();
    }
    #[test]
    fn replaces_a_slot_and_preserves_it_when_parent_is_unwritable() {
        let root = std::env::temp_dir().join(format!(
            "zakuro-state-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let path = root.join("slot.zs");
        save(&path, b"old").unwrap();
        save(&path, b"new").unwrap();
        assert_eq!(load(&path).unwrap(), b"new");
        assert!(save(&path.join("invalid-child"), b"bad").is_err());
        assert_eq!(load(&path).unwrap(), b"new");
        fs::remove_file(path).unwrap();
        fs::remove_dir(root).unwrap();
    }
}
