use std::path::{Path, PathBuf};

use serde::Deserialize;

#[derive(Debug, Default, Deserialize)]
pub struct Profile {
    pub name: String,
    #[serde(default, rename = "option")]
    pub options: Vec<GameOption>,
    #[serde(default)]
    pub advanced: Option<crate::settings::Advanced>,
    #[serde(default)]
    pub cheats_on: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub struct GameOption {
    pub name: String,
    #[serde(default)]
    pub default: bool,
    #[serde(default = "on_off")]
    pub values: [String; 2],
    #[serde(default)]
    pub help: String,
    #[serde(default)]
    pub drops_when_off: Vec<String>,
    #[serde(default)]
    pub bottom_full_rate_when_on: bool,
}

fn on_off() -> [String; 2] {
    ["Off".to_owned(), "On".to_owned()]
}

pub fn titles_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("POCKET_NATIVE_TITLES") {
        return dir.into();
    }
    let program = std::env::current_exe().ok();
    program.and_then(|program| program.parent().map(|dir| dir.join("titles"))).unwrap_or_else(|| "titles".into())
}

pub fn find(titles: &Path, title_id: u64) -> Option<Profile> {
    let path = titles.join(format!("{title_id:016X}")).join("profile.toml");
    let text = std::fs::read_to_string(&path).ok()?;
    match toml::from_str(&text) {
        Ok(profile) => Some(profile),
        Err(error) => {
            log::warn!("{} is not readable, {error}", path.display());
            None
        }
    }
}
