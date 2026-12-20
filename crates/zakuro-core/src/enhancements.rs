//! enhancements, the community's codes that make games run at 60 FPS and
//! the like, for the builds of games they were tested on, which a player
//! turns on by name instead of finding and pasting the code.

use crate::cheats::Cheat;

/// the codes, one game after another, its title id and name, then each
/// enhancement, its name, the build it is for, who made it and what to know
/// about it, and its code.
const LIST: &str = include_str!("enhancements.txt");

/// Pocket Native's patches that fit any game with the code they look for, a
/// line each, "name = patch", see found.
const FOUND: &str = include_str!("found.txt");

/// one enhancement for a game.
#[derive(Debug, Clone, PartialEq)]
pub struct Enhancement {
    pub name: String,
    pub author: String,
    /// what a player should know before turning it on, empty if nothing.
    pub note: String,
    pub lines: Vec<String>,
}

/// the build a title runs, which an enhancement's code has to be made for:
/// its update's version, or else its cartridge's revision.
pub fn build(title: &zakuro_fs::Title) -> String {
    match title.update() {
        Some(update) => format!("update {}.{}", update.version >> 10, update.version >> 4 & 0x3F),
        None => format!("rev{}", title.exheader.remaster_version),
    }
}

/// the enhancements for a game of program_id running build.
pub fn for_title(program_id: u64, build: &str) -> Vec<Enhancement> {
    let mut found: Vec<Enhancement> = Vec::new();
    let (mut game, mut taking) = (false, false);
    for line in LIST.lines().map(str::trim).filter(|line| !line.is_empty() && !line.starts_with('#')) {
        if let Some(header) = line.strip_prefix('=') {
            let id = header.split_whitespace().next().and_then(|id| u64::from_str_radix(id, 16).ok());
            game = id == Some(program_id);
            taking = false;
        } else if let Some((name, rest)) = line.split_once('|').filter(|_| game) {
            let mut fields = rest.split('|').map(str::trim);
            let made_for = fields.next().unwrap_or_default();
            taking = made_for == "any" || made_for == build;
            if taking {
                found.push(Enhancement {
                    name: name.trim().to_owned(),
                    author: fields.next().unwrap_or_default().to_owned(),
                    note: fields.next().unwrap_or_default().to_owned(),
                    lines: Vec::new(),
                });
            }
        } else if game && taking {
            if let Some(enhancement) = found.last_mut() {
                enhancement.lines.push(line.to_owned());
            }
        }
    }
    found
}

/// the game's enhancements as cheats of its own, the ones named in on
/// turned on, which go nowhere near the player's cheat file.
pub fn cheats(program_id: u64, build: &str, on: &[String]) -> Vec<Cheat> {
    for_title(program_id, build)
        .into_iter()
        .map(|enhancement| {
            let credit = if enhancement.name == "No Outlines" {
                "Community code from the CTRPF code archive; matches the existing Ultra Moon v1.0 override.".to_owned()
            } else {
                format!("Code by {}, from the 60 FPS thread on GBAtemp.", enhancement.author)
            };
            let notes = [enhancement.note, credit].into_iter().filter(|line| !line.is_empty()).collect();
            let mut cheat = Cheat::new(&enhancement.name, enhancement.lines, notes);
            cheat.builtin = true;
            cheat.enabled = on.contains(&enhancement.name);
            cheat
        })
        .collect()
}

/// the enhancements for what its code, at base, has that one of the patches
/// looks for, without those named in have, which it has codes of its own for.
pub fn found(code: &[u8], base: u32, have: &[String], on: &[String]) -> Vec<Cheat> {
    let mut cheats: Vec<Cheat> = Vec::new();
    for (name, patch) in FOUND.lines().filter_map(|line| line.split_once(" = ")) {
        if have.iter().any(|have| have.contains(name)) || cheats.iter().any(|cheat| cheat.name == name) {
            continue;
        }
        if let Some(codes) = crate::found::find(patch, code, base, 60) {
            let lines = codes.iter().map(|(address, value)| format!("{address:08X} {value:08X}")).collect();
            let mut cheat = Cheat::new(name, lines, vec!["Found by the game's code, with a patch from Pocket Native. Not tested with every game it fits.".to_owned()]);
            cheat.builtin = true;
            cheat.enabled = on.iter().any(|on| on == name);
            cheats.push(cheat);
        }
    }
    cheats
}

#[cfg(test)]
mod tests {
    use super::*;

    /// each enhancement is for its own game and build, with its note and
    /// who made it, and only its own code.
    #[test]
    fn a_game_gets_the_enhancements_for_its_build() {
        let enhancements = for_title(0x0004_0000_0008_C300, "rev2");
        assert_eq!(enhancements.len(), 1);
        let fps = &enhancements[0];
        assert_eq!((fps.name.as_str(), fps.author.as_str()), ("60 FPS", "Hazerou"));
        assert!(!fps.note.is_empty());
        assert_eq!(fps.lines, ["D3000000 08000000", "2020A748 0000003C", "D2000000 00000000"]);
        assert!(for_title(0x0004_0000_0008_C300, "rev0").is_empty());
        assert!(for_title(0x0004_0000_0008_C300, "update 1.1").is_empty());

        let cheats = cheats(0x0004_0000_0008_C300, "rev2", &["60 FPS".to_owned()]);
        assert!(cheats[0].enabled && cheats[0].builtin);
        assert_eq!(cheats[0].notes.len(), 2);
    }

    #[test]
    fn ultra_moon_outlines_patch_is_limited_to_the_original_build() {
        let id = 0x0004_0000_001B_5100;
        let original = for_title(id, "rev0");
        let outlines = original.iter().find(|code| code.name == "No Outlines").unwrap();
        assert_eq!(outlines.lines, ["0042E2B8 E320F000"]);
        assert!(!for_title(id, "rev1").iter().any(|code| code.name == "No Outlines"));
        assert!(!for_title(id, "update 1.2").iter().any(|code| code.name == "No Outlines"));
        let cheats = cheats(id, "rev0", &["No Outlines".into()]);
        assert!(cheats.iter().find(|cheat| cheat.name == "No Outlines").unwrap().enabled);
        assert!(!cheats.iter().find(|cheat| cheat.name == "60 FPS").unwrap().enabled);
    }

    #[test]
    fn every_listed_code_is_code() {
        for line in LIST.lines().map(str::trim).filter(|line| !line.is_empty() && !line.starts_with('#') && !line.starts_with('=') && !line.contains('|')) {
            assert!(crate::cheats::is_code(line), "{line}");
        }
    }
}
