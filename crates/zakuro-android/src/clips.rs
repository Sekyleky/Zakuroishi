//! Where a game's clips lie, files/clips/<TITLE ID>/<name>.clip with a small picture <name>.png beside it, as Clips.java
//! reads them. They hold game memory: they never leave the device.
use std::path::{Path, PathBuf};

/// Playback speeds in percent, in the order the Speed button goes through them (Game.SPEEDS).
pub const SPEEDS: [i32; 4] = [100, 200, 400, 50];

pub fn folder(files: &Path, program_id: u64) -> PathBuf {
    files.join("clips").join(format!("{program_id:016X}"))
}

/// The first "<what> 1.clip", "<what> 2.clip" and so on that is not there.
pub fn free_name(folder: &Path, what: &str) -> PathBuf {
    (1u32..).map(|number| folder.join(format!("{what} {number}.clip"))).find(|path| !path.exists()).unwrap_or_default()
}

/// Drops what a moment still being written left when the app was closed.
pub fn forget_parts(folder: &Path) {
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        if entry.path().extension().is_some_and(|extension| extension == "part") {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// The clip a path names, only when it lies in the game's folder itself; a link out of there does not.
pub fn inside(folder: &Path, path: &Path) -> Result<PathBuf, String> {
    let (folder, path) = folder.canonicalize().and_then(|folder| Ok((folder, path.canonicalize()?))).map_err(|_| "it is not there")?;
    if path.parent() != Some(folder.as_path()) || path.extension().is_none_or(|extension| extension != "clip") {
        return Err("it is not one of this game's clips".into());
    }
    Ok(path)
}

/// An RGBA picture a whole number of times smaller, at most `most` pixels wide.
pub fn smaller((pixels, width, height): (Vec<u8>, u32, u32), most: u32) -> (Vec<u8>, u32, u32) {
    let step = width.div_ceil(most).max(1);
    let (wide, high) = (width / step, height / step);
    let mut out = Vec::with_capacity((wide * high * 4) as usize);
    for y in 0..high {
        for x in 0..wide {
            let at = ((y * step * width + x * step) * 4) as usize;
            out.extend_from_slice(&pixels[at..at + 4]);
        }
    }
    (out, wide, high)
}

/// The picture beside a clip.
pub fn write_picture(clip: &Path, (pixels, width, height): (Vec<u8>, u32, u32)) -> Result<(), String> {
    let file = std::fs::File::create(clip.with_extension("png")).map_err(|e| e.to_string())?;
    let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.write_header().and_then(|mut writer| writer.write_image_data(&pixels)).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_games_own_clips_play_and_new_ones_get_free_names() {
        let files = std::env::temp_dir().join(format!("zakuro-clips-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&files);
        let (mine, other) = (folder(&files, 0x0004_0000_001B_5100), folder(&files, 1));
        assert!(mine.ends_with("clips/00040000001B5100"));
        std::fs::create_dir_all(&mine).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        assert_eq!(free_name(&mine, "Clip"), mine.join("Clip 1.clip"));
        for file in [mine.join("Clip 1.clip"), mine.join("Clip 1.png"), other.join("Clip 1.clip")] {
            std::fs::write(file, b"x").unwrap();
        }
        assert_eq!(free_name(&mine, "Clip"), mine.join("Clip 2.clip"));
        assert!(inside(&mine, &mine.join("Clip 1.clip")).is_ok());
        assert!(inside(&mine, &mine.join("../0000000000000001/../00040000001B5100/Clip 1.clip")).is_ok());
        for bad in [mine.join("Clip 1.png"), mine.join("Clip 9.clip"), mine.join("../0000000000000001/Clip 1.clip"), mine.clone(), PathBuf::new()] {
            assert!(inside(&mine, &bad).is_err(), "{}", bad.display());
        }
        std::fs::write(mine.join("Moment 1.part"), b"x").unwrap();
        forget_parts(&mine);
        assert!(!mine.join("Moment 1.part").exists() && mine.join("Clip 1.clip").exists());
        std::fs::remove_dir_all(files).unwrap();
    }

    #[test]
    fn a_picture_shrinks_by_whole_steps() {
        let pixels: Vec<u8> = (0..8 * 4).flat_map(|i| [i as u8; 4]).collect();
        let (out, w, h) = smaller((pixels, 8, 4), 4);
        assert_eq!((w, h, out.len()), (4, 2, 32));
        assert_eq!((out[0], out[4], out[16]), (0, 2, 16));
        assert_eq!(smaller((vec![0; 16], 2, 2), 400).1, 2);
    }
}
