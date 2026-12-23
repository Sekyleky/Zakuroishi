//! Revision-locked game patches. Only the signed app's assets supply patch bytes.
use sha2::{Digest, Sha256};

#[derive(Default, Debug)]
pub struct Applied {
    pub bss: u32,
    pub high_refresh: bool,
    /// The 120 FPS patch sizes each step by the frame's measured time, so it also runs right at 60 Hz.
    pub adaptive_step: bool,
    pub wide: bool,
    pub free_camera: bool,
    pub state_key: String,
}

fn variant<'a>(manifest: &'a str, hash: &str) -> Result<(&'a str, u32), &'static str> {
    let parse = |s: &str| {
        u32::from_str_radix(s.trim_start_matches("0x"), 16).map_err(|_| "Invalid mod memory size")
    };
    let mut matched = false;
    let mut bss = 0;
    for (key, value) in manifest.lines().filter_map(|line| line.split_once('=')) {
        let value = value.trim();
        match key.trim() {
            "code_hash" => matched = value == hash,
            "bss" => bss = parse(value)?,
            "code_variant" => {
                let mut fields = value.split_whitespace();
                if fields.next() == Some(hash) && fields.next() == Some("code_rev0.ips") {
                    return Ok((
                        "code_rev0.ips",
                        parse(fields.next().ok_or("Missing variant memory size")?)?,
                    ));
                }
            }
            _ => {}
        }
    }
    matched
        .then_some(("code.ips", bss))
        .ok_or("Different game revision, update or external code patch")
}

pub fn apply(
    id: u64,
    image: &mut Vec<u8>,
    selected: &str,
    read: impl Fn(&str) -> Option<Vec<u8>>,
) -> Result<Applied, &'static str> {
    let mut ids: Vec<_> = selected.split('+').collect();
    ids.sort_unstable();
    ids.dedup();
    if ids.iter().filter(|s| s.starts_with("fps")).count() > 1 {
        return Err("Choose one frame rate");
    }
    let hash = format!("{:x}", Sha256::digest(&*image));
    let mut result = Applied::default();
    let mut state = Sha256::new();
    state.update(hash.as_bytes());
    // Resolve every selection against the same executable. Publish only a complete set.
    let mut patched: Option<Vec<u8>> = None;
    for name in ids {
        match name {
            "fps60" => {}
            "fps120" => result.high_refresh = true,
            "wide169" | "widefade" => result.wide = true,
            "freecam" => result.free_camera = true,
            "nolod" => {}
            _ => return Err("Unknown game mod"),
        }
        let base = format!("mods/{id:016X}/{name}");
        let ini = read(&format!("{base}/mod.ini")).ok_or("Mod unavailable for this region")?;
        let (file, bss) = variant(
            std::str::from_utf8(&ini).map_err(|_| "Invalid mod metadata")?,
            &hash,
        ).map_err(|error| {
            #[cfg(target_os = "android")] // log is an Android-only dependency; host tests compile this file
            log::warn!("built-in mod {name} for {id:016X}: {error}; code SHA256 {hash}");
            error
        })?;
        let bytes = read(&format!("{base}/{file}")).ok_or("Missing game patch")?;
        result.bss = result.bss.max(bss);
        if name == "fps120" {
            // GetSystemTick, compared with 3 350 000 ticks (between a 120 Hz and a 60 Hz frame)
            let has = |word: u32| bytes.windows(4).any(|w| w == word.to_le_bytes());
            result.adaptive_step = has(0xef00_0028) && has(3_350_000);
        }
        state.update(name);
        state.update(&bytes);
        patched = Some(
            zakuro_fs::patch::ips(&bytes, patched.as_ref().unwrap_or(image))
                .map_err(|_| "Invalid game patch")?,
        );
    }
    *image = patched.ok_or("No mod selected")?;
    result.state_key = format!("{:x}", state.finalize());
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_revision_composes_and_failure_is_atomic() {
        let original = vec![1, 2, 3];
        let hash = format!("{:x}", Sha256::digest(&original));
        let read = |path: &str| {
            if path.ends_with("mod.ini") {
                return Some(format!("code_hash = {hash}\nbss = 0x1234").into_bytes());
            }
            if path.ends_with("fps120/code.ips") {
                return Some(b"PATCH\0\0\0\0\x01aEOF".to_vec());
            }
            if path.ends_with("freecam/code.ips") {
                return Some(b"PATCH\0\0\x02\0\x01bEOF".to_vec());
            }
            None
        };
        let mut code = original.clone();
        assert!(apply(1, &mut code, "fps120+nolod", read).is_err());
        assert_eq!(code, original);
        assert!(apply(1, &mut code, "fps60+fps120", read).is_err());
        let applied = apply(1, &mut code, "freecam+fps120", read).unwrap();
        assert!(applied.high_refresh && applied.free_camera && !applied.wide);
        assert_eq!(applied.bss, 0x1234);
        assert_eq!(code, b"a\x02b");
        assert!(apply(1, &mut code, "fps120", read).is_err());
        assert!(!applied.adaptive_step);
        // a patch that reads the tick count and compares it with the frame threshold
        let timed = |path: &str| {
            if path.ends_with("mod.ini") {
                return read(path);
            }
            Some([&b"PATCH\0\0\0\0\x08"[..], &0xef00_0028u32.to_le_bytes(), &3_350_000u32.to_le_bytes(), b"EOF"].concat())
        };
        assert!(apply(1, &mut original.clone(), "fps120", timed).unwrap().adaptive_step);
        assert!(!apply(1, &mut original.clone(), "fps60", timed).unwrap().adaptive_step);
        assert_eq!(
            variant("code_variant = abc code_rev0.ips 0x1000", "abc").unwrap(),
            ("code_rev0.ips", 4096)
        );
    }
}
