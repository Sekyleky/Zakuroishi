use std::{
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
};

pub fn state_path(data: &Path, program_id: u64, slot: u8, key: &str) -> PathBuf {
    data.join("states")
        .join(format!("{program_id:016X}"))
        .join(key)
        .join(format!("{slot}.state"))
}

pub fn resume_path(data: &Path, program_id: u64, key: &str) -> PathBuf {
    state_path(data, program_id, 0, key).with_file_name("resume.state")
}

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

// file format, must match QuickResume.java header(): MARK, the JSON length (u32 LE), the JSON
#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct Mark {
    pub app: String,
    pub code: [u64; 2],
    pub saves: String,
    pub identity: String,
    pub mid_save: bool,
}
const MARK: &[u8; 8] = b"ZKRESUM1";
const MOST_MARK: usize = 4096;
const GONE: &str = "The kept spot is no longer there.";

pub fn code_stat(path: &Path) -> [u64; 2] {
    fs::metadata(path).map_or([0, 0], |file| {
        let time = file.modified().ok().and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok());
        [file.len(), time.map_or(0, |time| time.as_secs())]
    })
}

pub fn marked(mark: &Mark, state: &[u8]) -> Result<Vec<u8>, String> {
    let json = serde_json::to_vec(mark).map_err(|e| e.to_string())?;
    Ok([MARK.as_slice(), &(json.len() as u32).to_le_bytes(), &json, state].concat())
}

fn read_mark(file: &mut impl Read) -> Option<(Mark, usize)> {
    let mut start = [0; 12];
    file.read_exact(&mut start).ok()?;
    let length = u32::from_le_bytes(start[8..].try_into().ok()?) as usize;
    if &start[..8] != MARK || length > MOST_MARK {
        return None;
    }
    let mut json = vec![0; length];
    file.read_exact(&mut json).ok()?;
    Some((serde_json::from_slice(&json).ok()?, 12 + length))
}

const RESUME_WAIT_FRAMES: u32 = 600;

#[derive(Debug, PartialEq)]
pub enum Pending {
    Wait,
    Load,
    GiveUp,
    InRoom,
}

pub fn pending_resume(waited: u32, saving: bool, in_room: bool) -> Pending {
    match () {
        _ if in_room => Pending::InRoom,
        _ if waited > RESUME_WAIT_FRAMES => Pending::GiveUp,
        _ if saving => Pending::Wait,
        _ => Pending::Load,
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Ask {
    Save,
    Load,
    Rewind,
    Record,
    Play,
    Leave,
}

pub fn refusal(ask: Ask, waiting: bool, saving: bool) -> Option<&'static str> {
    match ask {
        Ask::Load | Ask::Record | Ask::Play | Ask::Leave if waiting => Some("the spot you left at is still loading, try again in a moment"),
        Ask::Save | Ask::Load | Ask::Rewind if saving => Some("the game is saving, try again in a moment"),
        _ => None,
    }
}

pub fn check_resume(path: &Path, app: &str, code: [u64; 2], identity: &str, saves: impl FnOnce() -> Result<String, String>) -> Result<Mark, String> {
    let cannot = |why: &str| format!("Quick Resume: could not load the kept spot: {why}");
    let drop_it = |message: String| {
        if let Err(error) = fs::remove_file(path) {
            log::error!("where you left off: the old file stays: {error}");
        }
        Err(message)
    };
    if app.is_empty() {
        return Err(cannot("the app's version is unknown"));
    }
    let mut file = File::open(path).map_err(|e| if e.kind() == std::io::ErrorKind::NotFound { GONE.into() } else { cannot(&e.to_string()) })?;
    let mark = read_mark(&mut file);
    drop(file);
    let Some((mark, _)) = mark else { return drop_it(cannot("it was kept by an older version or is damaged")) };
    if mark.app != app || mark.code != code || mark.identity != identity {
        return drop_it(cannot("the app or the game changed since you left"));
    }
    if saves().map_err(|e| cannot(&e))? != mark.saves {
        return drop_it("Your save changed since you left, so the game started normally.".into());
    }
    Ok(mark)
}

// renamed to resume.used before loading: a spot is never loaded twice
pub fn take_resume(path: &Path) -> Result<Vec<u8>, String> {
    let used = path.with_extension("used");
    fs::rename(path, &used).map_err(|e| if e.kind() == std::io::ErrorKind::NotFound { GONE.into() } else { format!("Could not open saved state: {e}") })?;
    let mut bytes = load(&used)?;
    let (_, start) = read_mark(&mut bytes.as_slice()).ok_or("the kept spot is damaged")?;
    bytes.drain(..start);
    Ok(bytes)
}

pub fn retire_resume(path: &Path) {
    if let Err(error) = fs::rename(path, path.with_extension("used")) {
        log::warn!("where you left off: could not put the spot aside: {error}");
    }
}

pub fn take_lost(path: &Path) -> bool {
    fs::remove_file(path.with_extension("lost")).is_ok()
}

#[derive(Default)]
pub struct Writer {
    thread: Option<(Option<u8>, std::thread::JoinHandle<Result<(), String>>)>,
    failed: Option<String>,
    saved: Vec<(u8, Result<(), String>)>,
}
impl Writer {
    pub fn wait(&mut self) {
        if let Some((slot, thread)) = self.thread.take() {
            let result = thread.join().unwrap_or_else(|_| Err("the state writer stopped".into()));
            match (slot, result) {
                (Some(slot), result) => self.saved.push((slot, result)),
                (None, Err(error)) => self.failed = Some(error),
                (None, Ok(())) => {}
            }
        }
    }
    fn look(&mut self) {
        if self.thread.as_ref().is_some_and(|(_, thread)| thread.is_finished()) {
            self.wait();
        }
    }
    pub fn error(&mut self) -> Option<String> {
        self.look();
        self.failed.take()
    }
    pub fn saved(&mut self) -> Vec<(u8, Result<(), String>)> {
        self.look();
        std::mem::take(&mut self.saved)
    }
    pub fn save_slot(&mut self, slot: u8, path: PathBuf, pack: impl FnOnce() -> Vec<u8> + Send + 'static) {
        self.wait();
        let write = std::thread::spawn(move || {
            let started = std::time::Instant::now();
            let bytes = pack();
            let packed = started.elapsed();
            let result = save(&path, &bytes);
            log::info!("state: {} bytes packed in {} ms, written in {} ms", bytes.len(), packed.as_millis(), (started.elapsed() - packed).as_millis());
            result
        });
        self.thread = Some((Some(slot), write));
    }
    fn start(&mut self, path: PathBuf, bytes: Vec<u8>) {
        self.wait();
        let write = std::thread::spawn(move || {
            let started = std::time::Instant::now();
            let result = save(&path, &bytes);
            match &result {
                Ok(()) => {
                    take_lost(&path);
                    let _ = fs::remove_file(path.with_extension("used"));
                }
                Err(_) => mark_lost(&path),
            }
            log::info!("resume state: {} bytes written in {} ms", bytes.len(), started.elapsed().as_millis());
            result
        });
        self.thread = Some((None, write));
    }
}
impl Drop for Writer {
    fn drop(&mut self) {
        self.wait();
        if let Some(error) = self.failed.take() {
            log::error!("where you left off not saved: {error}");
        }
        for (slot, result) in self.saved.drain(..) {
            if let Err(error) = result {
                log::error!("slot {slot} not saved: {error}");
            }
        }
    }
}

pub fn save_resume(writer: &mut Writer, path: &Path, in_room: bool, drawn: bool, state: impl FnOnce() -> Result<Vec<u8>, String>) -> Result<(), String> {
    if in_room || !drawn {
        writer.wait();
        take_lost(path);
        return match fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("Could not remove the old state: {e}")),
            _ => Ok(()),
        };
    }
    writer.wait();
    let started = std::time::Instant::now();
    let bytes = match state() {
        Ok(bytes) => bytes,
        Err(error) => {
            mark_lost(path);
            return Err(error);
        }
    };
    log::info!("resume state: built in {} ms", started.elapsed().as_millis());
    writer.start(path.to_owned(), bytes);
    Ok(())
}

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
    let length = file.metadata().map_err(|e| e.to_string())?.len();
    if length > LIMIT {
        return Err("Saved state is too large".into());
    }
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(length as usize + 1).map_err(|e| e.to_string())?;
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
        assert!(run(false, true, Err("no".into())).is_some());
        assert_eq!(run(false, true, Ok(b"old".to_vec())), None);
        assert!(!lost.exists());
        for (room, drawn) in [(true, true), (false, false)] {
            assert_eq!(run(false, true, Ok(b"old".to_vec())), None);
            assert_eq!(run(room, drawn, Err("no state is asked for".into())), None);
            assert!(!path.exists());
            assert_eq!(run(room, drawn, Err("no state is asked for".into())), None);
        }
        let (first, second) = (vec![1; 8 << 20], vec![2; 1 << 20]);
        save_resume(&mut writer, &path, false, true, || Ok(first)).unwrap();
        save_resume(&mut writer, &path, false, true, || Ok(second.clone())).unwrap();
        drop(writer);
        assert_eq!(load(&path).unwrap(), second);
        assert!(!path.with_extension("tmp").exists());
        let mut writer = Writer::default();
        save_resume(&mut writer, &path, false, true, || Ok(vec![3; 8 << 20])).unwrap();
        save_resume(&mut writer, &path, true, true, || panic!()).unwrap();
        drop(writer);
        assert!(!path.exists());
        fs::remove_dir_all(data).unwrap();
    }
    #[test]
    fn a_kept_spot_is_loaded_once_and_only_over_the_save_it_was_taken_with() {
        let data = std::env::temp_dir().join(format!("zakuro-mark-{}", std::process::id()));
        let path = resume_path(&data, 1, "");
        let used = path.with_extension("used");
        let mark = Mark { app: "29".into(), code: [0, 0], saves: String::new(), identity: String::new(), mid_save: false };
        let bytes = marked(&mark, b"ZAKUROST").unwrap();
        // must match the fixture in SaveArchiveCheck.quickResume
        let json = br#"{"app":"29","code":[0,0],"saves":"","identity":"","mid_save":false}"#;
        assert_eq!(bytes, [b"ZKRESUM1".as_slice(), &(json.len() as u32).to_le_bytes(), json, b"ZAKUROST"].concat());
        let check = |app: &str, code, identity: &str, saves: Result<&str, &str>| check_resume(&path, app, code, identity, || saves.map(str::to_owned).map_err(str::to_owned));
        let fits = || check("29", [0, 0], "", Ok(""));

        for length in 0..bytes.len() - 8 {
            save(&path, &bytes[..length]).unwrap();
            assert!(fits().is_err() && !path.exists(), "cut at {length}");
        }
        save(&path, b"ZAKUROST from before there was a mark").unwrap();
        assert!(fits().is_err() && !path.exists());
        for (app, code, identity, saves) in [("30", [0, 0], "", ""), ("29", [1, 0], "", ""), ("29", [0, 0], "x", ""), ("29", [0, 0], "", "x")] {
            save(&path, &bytes).unwrap();
            let why = check(app, code, identity, Ok(saves)).unwrap_err();
            assert!(!path.exists(), "{why}");
            assert_eq!(why.starts_with("Your save changed"), !saves.is_empty(), "{why}");
        }
        save(&path, &bytes).unwrap();
        assert!(check("", [0, 0], "", Ok("")).is_err() && check("29", [0, 0], "", Err("unreadable")).is_err());
        assert_eq!(load(&path).unwrap(), bytes);

        save(&path, &marked(&Mark { mid_save: true, ..mark }, b"ZAKUROST").unwrap()).unwrap();
        assert!(fits().unwrap().mid_save);
        assert!(check("29", [0, 0], "", Ok("written while booting")).is_err() && !path.exists());
        save(&path, &bytes).unwrap();
        assert!(!fits().unwrap().mid_save);
        assert_eq!(take_resume(&path).unwrap(), b"ZAKUROST");
        assert!(!path.exists() && used.exists());
        assert_eq!(fits().err().as_deref(), Some(GONE));
        assert_eq!(take_resume(&path), Err(GONE.into()));
        assert!(used.exists());

        let mut writer = Writer::default();
        assert!(save_resume(&mut writer, &path, false, true, || Err("no".into())).is_err());
        assert!(used.exists());
        save_resume(&mut writer, &path, false, true, || Ok(bytes.clone())).unwrap();
        writer.wait();
        assert!(path.exists() && !used.exists());
        retire_resume(&path);
        assert!(!path.exists() && used.exists());
        fs::remove_dir_all(data).unwrap();
    }
    #[test]
    fn a_resume_is_given_up_in_time_and_never_loads_into_a_room() {
        assert_eq!(pending_resume(1, false, false), Pending::Load);
        assert_eq!(pending_resume(1, true, false), Pending::Wait);
        assert_eq!(pending_resume(RESUME_WAIT_FRAMES, false, false), Pending::Load);
        for saving in [false, true] {
            assert_eq!(pending_resume(RESUME_WAIT_FRAMES + 1, saving, false), Pending::GiveUp);
            assert_eq!(pending_resume(1, saving, true), Pending::InRoom);
        }
    }
    #[test]
    fn the_kept_spot_wins_over_a_clip_a_slot_and_leaving_until_it_is_loaded() {
        let data = std::env::temp_dir().join(format!("zakuro-order-{}", std::process::id()));
        let path = resume_path(&data, 1, "");
        let mark = Mark { app: "29".into(), code: [0, 0], saves: String::new(), identity: String::new(), mid_save: false };
        for ask in [Ask::Load, Ask::Record, Ask::Play, Ask::Leave] {
            for asked_at in 0..6 {
                save(&path, &marked(&mark, b"SPOT").unwrap()).unwrap();
                let (mut waiting, mut waited, mut console) = (true, 0, b"BOOT".to_vec());
                for frame in 0..6 {
                    if frame == asked_at {
                        let why = refusal(ask, waiting, false);
                        assert_eq!(why.is_some(), frame <= 4, "{ask:?} at {frame}");
                        assert_eq!(path.exists(), waiting, "{ask:?} at {frame}");
                    }
                    if waiting && frame >= 2 {
                        waited += 1;
                        if pending_resume(waited, frame <= 3, false) == Pending::Load {
                            waiting = false;
                            console = take_resume(&path).unwrap();
                        }
                    }
                }
                assert_eq!(console, b"SPOT", "{ask:?} at {asked_at}");
            }
        }
        assert_eq!(refusal(Ask::Save, true, false).or(refusal(Ask::Rewind, true, false)), None);
        fs::remove_dir_all(data).unwrap();
    }
    #[test]
    fn a_slot_is_neither_saved_nor_loaded_in_the_middle_of_a_save() {
        for ask in [Ask::Save, Ask::Load, Ask::Rewind] {
            assert!(refusal(ask, false, true).is_some_and(|why| why.contains("saving")), "{ask:?}");
            assert_eq!(refusal(ask, false, false), None, "{ask:?}");
        }
        for ask in [Ask::Leave, Ask::Record, Ask::Play] {
            assert_eq!(refusal(ask, false, true), None, "{ask:?}");
        }
    }
    fn slow(bytes: &'static [u8]) -> (std::sync::mpsc::Sender<()>, impl FnOnce() -> Vec<u8> + Send + 'static) {
        let (go, wait) = std::sync::mpsc::channel::<()>();
        (go, move || {
            let _ = wait.recv();
            bytes.to_vec()
        })
    }
    fn soon(go: std::sync::mpsc::Sender<()>) {
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(50));
            drop(go);
        });
    }
    #[test]
    fn a_slot_is_told_only_once_it_is_on_the_disk_and_nothing_overtakes_it() {
        let data = std::env::temp_dir().join(format!("zakuro-slots-{}", std::process::id()));
        let path = |slot| state_path(&data, 1, slot, "");
        let (one, spot) = (path(1), resume_path(&data, 1, ""));
        save(&one, b"old").unwrap();
        let mut writer = Writer::default();

        let (go, pack) = slow(b"first");
        writer.save_slot(1, one.clone(), pack);
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert!(writer.saved().is_empty() && writer.error().is_none());
        assert_eq!(load(&one).unwrap(), b"old");
        drop(go);
        while writer.thread.as_ref().is_some_and(|(_, thread)| !thread.is_finished()) {
            std::thread::yield_now();
        }
        assert_eq!(writer.saved(), [(1, Ok(()))]);
        assert_eq!(load(&one).unwrap(), b"first");
        assert!(writer.saved().is_empty());

        let (go, pack) = slow(b"second");
        writer.save_slot(1, one.clone(), pack);
        soon(go);
        writer.wait();
        assert_eq!(load(&one).unwrap(), b"second");
        assert_eq!(writer.saved(), [(1, Ok(()))]);

        for (slot, bytes) in [(1, b"third".as_slice()), (1, b"fourth"), (2, b"other")] {
            let (go, pack) = slow(bytes);
            writer.save_slot(slot, path(slot), pack);
            soon(go);
        }
        writer.wait();
        assert_eq!(writer.saved(), [(1, Ok(())), (1, Ok(())), (2, Ok(()))]);
        assert_eq!((load(&one).unwrap(), load(&path(2)).unwrap()), (b"fourth".to_vec(), b"other".to_vec()));

        let (go, pack) = slow(b"fifth");
        writer.save_slot(1, one.clone(), pack);
        soon(go);
        save_resume(&mut writer, &spot, false, true, || {
            assert_eq!(load(&one).unwrap(), b"fifth");
            Ok(b"spot".to_vec())
        })
        .unwrap();
        writer.save_slot(1, one.clone(), || b"sixth".to_vec());
        assert_eq!(load(&spot).unwrap(), b"spot");
        writer.wait();
        assert_eq!(writer.saved(), [(1, Ok(())), (1, Ok(()))]);
        assert_eq!(writer.error(), None);

        let (go, pack) = slow(b"last");
        writer.save_slot(1, one.clone(), pack);
        soon(go);
        drop(writer);
        assert_eq!(load(&one).unwrap(), b"last");
        assert_eq!(fs::read_dir(one.parent().unwrap()).unwrap().count(), 3, "no temporary file stays");
        fs::remove_dir_all(data).unwrap();
    }
    #[test]
    fn a_slot_that_cannot_be_written_or_packed_is_told_as_failed_and_keeps_its_old_state() {
        let data = std::env::temp_dir().join(format!("zakuro-slot-fails-{}", std::process::id()));
        let path = state_path(&data, 1, 3, "");
        save(&path, b"old").unwrap();
        let mut writer = Writer::default();
        fs::create_dir(path.with_extension("tmp")).unwrap();
        writer.save_slot(3, path.clone(), || b"new".to_vec());
        writer.wait();
        fs::remove_dir(path.with_extension("tmp")).unwrap();
        writer.save_slot(3, path.clone(), || panic!("a pack that panics, on purpose"));
        writer.wait();
        let told = writer.saved();
        assert!(told.len() == 2 && told.iter().all(|(slot, result)| *slot == 3 && result.is_err()), "{told:?}");
        assert_eq!(writer.error(), None);
        assert_eq!(load(&path).unwrap(), b"old");
        writer.save_slot(3, path.clone(), || b"new".to_vec());
        writer.wait();
        assert_eq!(writer.saved(), [(3, Ok(()))]);
        assert_eq!(load(&path).unwrap(), b"new");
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
