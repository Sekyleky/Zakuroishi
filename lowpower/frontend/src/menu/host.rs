use serde_json::{json, Value};

use super::{change, help, label, map_step, mapped, sections, Action, Field, Page, ON_OFF, RESTART};
use crate::input::MAPPED;
use crate::profile::Profile;
use crate::settings::{GameSettings, Settings};

const PAGES: [Page; 14] = [Page::Settings, Page::Device, Page::Controls, Page::Game, Page::Advanced, Page::Hacks, Page::Graphics, Page::Cpu, Page::Loading, Page::System, Page::Buttons, Page::Sticks, Page::Cheats, Page::Mods];
const MOST_VALUES: usize = 64;

fn left_out(field: Field) -> bool {
    use Field::*;
    match field {
        Open(Page::Filters) => false,
        Layout | Aspect | Widescreen | Resolution | Smooth | OwnScreens | SetDefault | SmallCorner | SmallSize | SmallSolid | Stretch | Interpolate | Rotation => false,
        FrameCap | FollowScreen | GameThreadsFirst | FastForward | Power | Toggle(_) | FrameSkip | Option(_) | TouchSpeed | Cursor | Buttons | LeftStick | Dpad | RightStick => false,
        ReverseTiltX | ReverseTiltY | Invert(_) | DeadZone(_) | Language | Region | PlayCoins | Amiibo | Compatible | Defaults | Mod(_) | Map(_) | Unmap | Cheat(_) | Import => false,
        Open(_) | Back | Resume | StateSlot | SaveState | LoadState | Reset | Quit | Restart => true,
        ShowFps | ShowClock | ShowBuilding | ShowSaving | TouchControls | EditControls => true,
        EditLayout | Name | ImportDriver | Add | Adding(_) | NotCode(_) | Save | Edit | Shortcut(_) | Unbind | Layer => true,
        BuiltIn(_) | Filter(_) | AboveFilters | NoFilters | NoCheats | NoMods => true,
        Renderer | GpuDriver => true,
        Wireless | WirelessStatus | Port | Peer(_) | AddPeer | Found(_) | NoPlayers | Favorite(_) | Blocked(_) | Player | Invite | Favorited | Kick | Block => true,
        Session(_) | NoSessions | Joining | Leave | Accept | Identity | Room | RoomAddress | RoomPassword | RoomStatus => true,
    }
}

#[derive(Clone, Copy)]
struct Entry {
    field: Field,
    all_games: bool,
}

impl Entry {
    fn id(self) -> String {
        let id = match self.field {
            Field::Toggle(index) => format!("Toggle/{}", super::TOGGLES[index].0),
            field => format!("{field:?}"),
        };
        if self.all_games { format!("AllGames/{id}") } else { id }
    }
}

enum Kind {
    Stepped,
    Switched,
    Amiibo,
    Filters,
    Run,
}

fn kind(field: Field) -> Kind {
    match field {
        Field::Cheat(_) | Field::Mod(_) => Kind::Switched,
        Field::Amiibo => Kind::Amiibo,
        Field::Open(Page::Filters) => Kind::Filters,
        Field::SetDefault | Field::Unmap | Field::Compatible | Field::Defaults | Field::Import => Kind::Run,
        _ => Kind::Stepped,
    }
}

struct Listed {
    title: String,
    entries: Vec<Entry>,
}

fn listed(page: Page, profile: &Profile, settings: &Settings) -> Vec<Listed> {
    let mut listed: Vec<Listed> = sections(page, profile, settings)
        .into_iter()
        .map(|(title, fields)| Listed { title: title.to_owned(), entries: fields.into_iter().filter(|&field| !left_out(field)).map(|field| Entry { field, all_games: false }).collect() })
        .filter(|section| !section.entries.is_empty())
        .collect();
    if page == Page::Buttons {
        let all_games: Vec<Listed> = listed
            .iter()
            .map(|section| Listed {
                title: if section.title.is_empty() { "All games".to_owned() } else { format!("{} (all games)", section.title) },
                entries: section.entries.iter().map(|&entry| Entry { all_games: true, ..entry }).collect(),
            })
            .collect();
        listed.extend(all_games);
    }
    listed
}

#[derive(Clone)]
struct State {
    shown: String,
    settings: Settings,
    game: GameSettings,
}

impl State {
    fn of(entry: Entry, settings: Settings, game: GameSettings, profile: &Profile) -> State {
        let shown = match entry.field {
            Field::Map(index) => {
                let map = if entry.all_games { &settings.mapping } else { &game.buttons };
                let key = mapped(index, &settings, &game, entry.all_games).0;
                if map.contains_key(MAPPED[index].0) { key } else { format!("Default ({key})") }
            }
            field => label(field, &settings, &game, profile).1,
        };
        State { shown, settings, game }
    }

    fn stepped(&self, entry: Entry, by: isize, profile: &Profile) -> State {
        let (mut settings, mut game) = (self.settings.clone(), self.game.clone());
        run(entry, by, &mut settings, &mut game, profile);
        State::of(entry, settings, game, profile)
    }
}

fn run(entry: Entry, by: isize, settings: &mut Settings, game: &mut GameSettings, profile: &Profile) {
    match entry.field {
        Field::Map(index) if entry.all_games => map_step(&mut settings.mapping, MAPPED[index].0, by),
        Field::Unmap if entry.all_games => settings.mapping.clear(),
        field => change(field, by, settings, game, profile),
    }
}

fn cycle(entry: Entry, settings: &Settings, game: &GameSettings, profile: &Profile) -> Vec<State> {
    let mut states = vec![State::of(entry, settings.clone(), game.clone(), profile)];
    for by in [1, -1] {
        let mut last = states[0].clone();
        let mut stuck_at_an_end = false;
        while states.len() < MOST_VALUES {
            let next = last.stepped(entry, by, profile);
            if states.iter().any(|state| state.shown == next.shown) {
                stuck_at_an_end = next.shown == last.shown;
                break;
            }
            states.insert(if by > 0 { states.len() } else { 0 }, next.clone());
            last = next;
        }
        if !stuck_at_an_end {
            break;
        }
    }
    states
}

fn rank(shown: &str) -> Option<u32> {
    match shown {
        "Off" => Some(0),
        "Native" => Some(1),
        "Unlimited" => Some(u32::MAX),
        _ => shown.trim_start_matches("Up to ").split(|c: char| !c.is_ascii_digit()).next()?.parse().ok(),
    }
}

struct Choices {
    states: Vec<State>,
    at: usize,
}

fn choices(entry: Entry, settings: &Settings, game: &GameSettings, profile: &Profile) -> Choices {
    let mut states = cycle(entry, settings, game, profile);
    let current = State::of(entry, settings.clone(), game.clone(), profile).shown;
    if states.iter().all(|state| rank(&state.shown).is_some()) {
        states.sort_by_key(|state| rank(&state.shown));
    } else {
        let usual: Vec<String> = cycle(entry, &Settings::default(), &GameSettings::default(), profile).into_iter().map(|state| state.shown).collect();
        states.sort_by_key(|state| usual.iter().position(|shown| *shown == state.shown));
    }
    let at = states.iter().position(|state| state.shown == current).unwrap_or(0);
    Choices { states, at }
}

fn filters(current: &str) -> Vec<String> {
    let mut paths: Vec<String> = crate::filters::built_in().map(str::to_owned).collect();
    let mut shelf = crate::filters::lock();
    let browsing = shelf.at().to_owned();
    let mut folders = std::collections::VecDeque::from([String::new()]);
    while let Some(folder) = folders.pop_front().filter(|_| paths.len() < MOST_VALUES) {
        shelf.open(folder);
        for row in &shelf.rows {
            match row {
                crate::filters::Row::Folder(path) => folders.push_back(path.clone()),
                crate::filters::Row::Filter(path) if paths.len() < MOST_VALUES && !paths.contains(path) => paths.push(path.clone()),
                crate::filters::Row::Filter(_) => {}
            }
        }
    }
    shelf.open(browsing);
    if !paths.iter().any(|path| path == current) {
        paths.push(current.to_owned());
    }
    paths
}

fn filter_name(path: &str) -> String {
    match path.rsplit_once('/') {
        Some((folder, _)) => format!("{folder}/{}", crate::filters::title(path)),
        None => crate::filters::title(path),
    }
}

fn needs_restart(section: &str, field: Field) -> bool {
    match field {
        Field::Resolution | Field::Widescreen | Field::Rotation | Field::GameThreadsFirst | Field::Compatible | Field::Defaults | Field::Mod(_) => true,
        Field::Cheat(index) => crate::cheats::lock().builds_code(index),
        _ => section == RESTART,
    }
}

fn row(section: &str, entry: Entry, settings: &Settings, game: &GameSettings, profile: &Profile) -> Value {
    let (title, shown) = label(entry.field, settings, game, profile);
    let help = match entry.field {
        Field::Map(_) => "",
        field => help(field, profile),
    };
    let (values, at): (Option<Vec<String>>, usize) = match kind(entry.field) {
        Kind::Stepped => {
            let choices = choices(entry, settings, game, profile);
            (Some(choices.states.into_iter().map(|state| state.shown).collect()), choices.at)
        }
        Kind::Switched => (Some(ON_OFF.map(str::to_owned).to_vec()), usize::from(shown.starts_with(ON_OFF[1]))),
        Kind::Amiibo => {
            let (names, at) = crate::amiibo::choices();
            (Some(names), at)
        }
        Kind::Filters => {
            let paths = filters(&settings.screens.filter);
            let at = paths.iter().position(|path| *path == settings.screens.filter).unwrap_or(0);
            (Some(paths.iter().map(|path| filter_name(path)).collect()), at)
        }
        Kind::Run => (None, 0),
    };
    let mut row = json!({"id": entry.id(), "title": title, "help": help, "at": at, "restart": needs_restart(section, entry.field)});
    if let Some(values) = values {
        row["values"] = json!(values);
    }
    row
}

pub fn rows(settings: &Settings, game: &GameSettings, profile: &Profile) -> String {
    let pages: Vec<Value> = PAGES
        .into_iter()
        .filter_map(|page| {
            let sections: Vec<Value> = listed(page, profile, settings)
                .into_iter()
                .map(|section| {
                    let rows: Vec<Value> = section.entries.iter().map(|&entry| row(&section.title, entry, settings, game, profile)).collect();
                    json!({"title": section.title, "rows": rows})
                })
                .collect();
            (!sections.is_empty()).then(|| json!({"page": format!("{page:?}"), "sections": sections}))
        })
        .collect();
    json!({"pages": pages}).to_string()
}

pub fn set(id: &str, at: i32, settings: &mut Settings, game: &mut GameSettings, profile: &Profile) -> Action {
    let found = PAGES.into_iter().flat_map(|page| listed(page, profile, settings)).flat_map(|section| section.entries).find(|entry| entry.id() == id);
    let Some(entry) = found else { return Action::None };
    if let Kind::Run = kind(entry.field) {
        if at != -1 {
            return Action::None;
        }
        run(entry, 1, settings, game, profile);
        return Action::Changed;
    }
    let Ok(at) = usize::try_from(at) else { return Action::None };
    match kind(entry.field) {
        Kind::Stepped => {
            let mut choices = choices(entry, settings, game, profile);
            if at == choices.at || at >= choices.states.len() {
                return Action::None;
            }
            let chosen = choices.states.swap_remove(at);
            (*settings, *game) = (chosen.settings, chosen.game);
        }
        Kind::Switched => {
            let on = label(entry.field, settings, game, profile).1.starts_with(ON_OFF[1]);
            if at > 1 || (at == 1) == on {
                return Action::None;
            }
            run(entry, 1, settings, game, profile);
        }
        Kind::Amiibo => {
            let (names, on) = crate::amiibo::choices();
            if at == on || at >= names.len() {
                return Action::None;
            }
            crate::amiibo::step(at as isize - on as isize);
        }
        Kind::Filters => {
            let paths = filters(&settings.screens.filter);
            let Some(path) = paths.get(at).filter(|&path| *path != settings.screens.filter) else { return Action::None };
            settings.screens.filter = path.clone();
            settings.keep_screens(game);
        }
        Kind::Run => return Action::None,
    }
    Action::Changed
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::super::tests::CHEATS;
    use super::super::every;
    use super::*;
    use crate::settings::{Advanced, Layout};

    const EVERY_PAGE: [Page; 21] = [Page::Main, Page::Settings, Page::Device, Page::Controls, Page::Multiplayer, Page::Game, Page::Advanced, Page::Hacks, Page::Graphics, Page::Cpu, Page::Loading, Page::System, Page::Buttons, Page::Sticks, Page::Shortcuts, Page::Cheats, Page::Adding, Page::Mods, Page::Filters, Page::Player, Page::DownloadPlay];
    const NOT_IN_ROWS: [&str; 21] = ["renderer", "gpu_driver", "layout", "swapped", "resolution_follows", "show_fps", "show_clock", "show_building", "show_saving", "touch_controls", "shortcuts", "name", "local_wireless", "wireless_peers", "favorites", "blocked", "wireless_port", "room", "cheats", "flat", "separable_shaders"];

    fn profile() -> Profile {
        toml::from_str("name = 'Game'\n[[option]]\nname = 'Smooth \"camera\"'\nhelp = 'Help'\n").unwrap()
    }

    fn parsed(settings: &Settings, game: &GameSettings, profile: &Profile) -> Vec<Value> {
        let json: Value = serde_json::from_str(&rows(settings, game, profile)).unwrap();
        let pages = json["pages"].as_array().unwrap().clone();
        pages.iter().flat_map(|page| page["sections"].as_array().unwrap().clone()).flat_map(|section| section["rows"].as_array().unwrap().clone()).collect()
    }

    fn find<'a>(rows: &'a [Value], id: &str) -> &'a Value {
        rows.iter().find(|row| row["id"] == id).unwrap_or_else(|| panic!("no row {id}"))
    }

    fn chosen(row: &Value) -> Value {
        row["values"][row["at"].as_u64().unwrap() as usize].clone()
    }

    fn bases() -> [(Settings, GameSettings); 3] {
        let mut overlay = Settings::default();
        overlay.screens.layout = Layout::Overlay;
        let odd = Settings { resolution: 1.5, play_coins: Some(42), ..Settings::default() };
        [(Settings::default(), GameSettings::default()), (overlay, GameSettings::default()), (odd, GameSettings::default())]
    }

    #[test]
    fn every_field_has_a_row_or_is_left_out_on_purpose() {
        let _one = CHEATS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let profile = profile();
        for (settings, _) in bases() {
            let listed: Vec<Field> = PAGES.into_iter().flat_map(|page| listed(page, &profile, &settings)).flat_map(|section| section.entries).map(|entry| entry.field).collect();
            for field in EVERY_PAGE.into_iter().flat_map(|page| sections(page, &profile, &settings)).flat_map(|(_, fields)| fields) {
                assert!(left_out(field) || listed.contains(&field), "{field:?} has no row");
            }
        }
    }

    fn keys(settings: &Settings, game: &GameSettings, profile: &Profile) -> [(String, Value); 3] {
        let mut settings_keys = serde_json::to_value(settings).unwrap();
        settings_keys["screens"] = json!(settings.default_screens);
        [("settings".to_owned(), settings_keys), ("game".to_owned(), serde_json::to_value(game).unwrap()), ("advanced".to_owned(), serde_json::to_value(Advanced::of(game, profile)).unwrap())]
    }

    #[test]
    fn every_saved_setting_is_changed_by_some_row() {
        let _one = CHEATS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let (profile, settings, game) = (profile(), Settings::default(), GameSettings::default());
        let before = keys(&settings, &game, &profile);
        let mut changed = BTreeSet::new();
        let mut known: BTreeSet<String> = before.iter().flat_map(|(_, map)| map.as_object().unwrap().keys().cloned()).collect();
        for field in EVERY_PAGE.into_iter().flat_map(|page| every(page, &profile, &settings)).flat_map(|(_, fields)| fields).filter(|&field| !left_out(field)) {
            for all_games in [false, true] {
                let entry = Entry { field, all_games };
                if field == Field::Import || matches!(kind(field), Kind::Switched | Kind::Amiibo | Kind::Filters) {
                    continue;
                }
                let (mut now, mut mine) = (settings.clone(), game.clone());
                if matches!(field, Field::Unmap) {
                    run(Entry { field: Field::Map(0), all_games }, 1, &mut now, &mut mine, &profile);
                    assert_ne!((&now, &mine), (&settings, &game), "{}", entry.id());
                }
                if matches!(field, Field::Defaults) {
                    run(Entry { field: Field::Toggle(1), all_games }, 1, &mut now, &mut mine, &profile);
                }
                run(entry, 1, &mut now, &mut mine, &profile);
                for ((_, old), (_, new)) in before.iter().zip(keys(&now, &mine, &profile)) {
                    for (key, value) in new.as_object().unwrap() {
                        known.insert(key.clone());
                        if old.get(key) != Some(value) {
                            changed.insert(key.clone());
                        }
                    }
                }
            }
        }
        changed.extend(["screens".to_owned()]);
        let missing: Vec<&String> = known.iter().filter(|key| !changed.contains(*key) && !NOT_IN_ROWS.contains(&key.as_str())).collect();
        assert!(missing.is_empty(), "settings without a row: {missing:?}");
    }

    #[test]
    fn every_value_of_every_row_sets_and_reads_back() {
        let _one = CHEATS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let profile = profile();
        for (settings, game) in bases() {
            let rows_now = parsed(&settings, &game, &profile);
            let ids: BTreeSet<&str> = rows_now.iter().map(|row| row["id"].as_str().unwrap()).collect();
            assert_eq!(ids.len(), rows_now.len(), "two rows share an id");
            for row in &rows_now {
                let id = row["id"].as_str().unwrap();
                let Some(values) = row["values"].as_array() else {
                    let (mut now, mut mine) = (settings.clone(), game.clone());
                    assert!(matches!(set(id, 0, &mut now, &mut mine, &profile), Action::None), "{id}");
                    continue;
                };
                for (at, value) in values.iter().enumerate() {
                    let (mut now, mut mine) = (settings.clone(), game.clone());
                    let same = at as u64 == row["at"].as_u64().unwrap();
                    let action = set(id, at as i32, &mut now, &mut mine, &profile);
                    assert_eq!(matches!(action, Action::None), same, "{id} at {at}");
                    let after = parsed(&now, &mine, &profile);
                    assert_eq!(&chosen(find(&after, id)), value, "{id} at {at}");
                    set(id, row["at"].as_i64().unwrap() as i32, &mut now, &mut mine, &profile);
                }
                for at in [-1, values.len() as i32] {
                    let (mut now, mut mine) = (settings.clone(), game.clone());
                    assert!(matches!(set(id, at, &mut now, &mut mine, &profile), Action::None), "{id} at {at}");
                    assert_eq!((now, mine), (settings.clone(), game.clone()), "{id} at {at}");
                }
            }
            let (mut now, mut mine) = (settings.clone(), game.clone());
            assert!(matches!(set("Nothing", 0, &mut now, &mut mine, &profile), Action::None));
            assert_eq!((now, mine), (settings, game));
        }
    }

    #[test]
    fn rows_read_in_order_and_name_what_the_menu_names() {
        let _one = CHEATS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let (profile, settings, game) = (profile(), Settings { play_coins: Some(42), ..Settings::default() }, GameSettings::default());
        let rows_now = parsed(&settings, &game, &profile);
        assert_eq!(find(&rows_now, "Resolution")["values"][0], "Native");
        assert_eq!(find(&rows_now, "FrameSkip")["values"], json!(["Off", "Up to 1", "Up to 2", "Up to 3"]));
        let coins = find(&rows_now, "PlayCoins")["values"].as_array().unwrap();
        assert_eq!((coins.len(), coins[0].as_str(), coins[31].as_str()), (32, Some("0"), Some("300")));
        assert_eq!(find(&rows_now, "Map(0)")["values"].as_array().unwrap().len(), crate::input::keys().count() + 2);
        assert_eq!(find(&rows_now, "AllGames/Map(0)")["values"].as_array().unwrap().len(), crate::input::keys().count() + 2);
        assert_eq!(find(&rows_now, "Option(0)")["title"], "Smooth \"camera\"");
        assert_eq!(find(&rows_now, "Open(Filters)")["values"].as_array().unwrap()[..3], [json!("Off"), json!("LCD grid"), json!("Scanlines")]);
        assert!(find(&rows_now, "SetDefault").get("values").is_none());
        for id in ["FollowScreen", "GameThreadsFirst", "Toggle/Draw display copies", "Toggle/Skip hidden frames"] {
            find(&rows_now, id);
        }
        assert_eq!(find(&rows_now, "Toggle/Speed hacks")["restart"], true);
        assert_eq!(find(&rows_now, "FollowScreen")["restart"], false);
        for id in ["ShowFps", "ShowClock", "ShowBuilding", "ShowSaving", "TouchControls", "EditControls", "Name", "Reset", "Quit", "Restart"] {
            assert!(rows_now.iter().all(|row| row["id"] != id), "{id}");
        }
    }

    #[test]
    fn no_row_offers_vulkan_or_a_driver() {
        let _one = CHEATS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let saved = Settings { renderer: Some(crate::settings::Renderer::Vulkan), gpu_driver: Some("mesa-25".into()), ..Settings::default() };
        for mut settings in [Settings::default(), saved] {
            let (mut game, profile, before) = (GameSettings::default(), profile(), settings.clone());
            let text = rows(&settings, &game, &profile);
            for word in ["Vulkan", "Graphics API", "driver", "Driver", "mesa-25"] {
                assert!(!text.contains(word), "{word}");
            }
            for id in ["Renderer", "GpuDriver", "ImportDriver"] {
                for at in [-1, 0, 1] {
                    assert!(matches!(set(id, at, &mut settings, &mut game, &profile), Action::None), "{id} at {at}");
                }
            }
            assert_eq!(settings, before);
        }
    }

    #[test]
    fn cheats_are_switched_only_when_asked_and_quotes_stay_json() {
        let _one = CHEATS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let root = std::env::temp_dir().join(format!("pn-rows-{}", std::process::id()));
        let folder = zakuro_core::folders::Folders::new(&root);
        std::fs::create_dir_all(folder.saves("0004000000055D00")).unwrap();
        std::fs::create_dir_all(folder.cheats_folder()).unwrap();
        std::fs::write(folder.cheats("0004000000055D00"), "[Say \"hi\" \\ there]\n08123456 0098967F\n").unwrap();
        let (cheats, _) = crate::cheats::Cheats::load(&folder, &folder.saves("0004000000055D00"), 0x0004_0000_0005_5D00, 0x0010_0000..0x0020_0000, &mut Default::default());
        crate::cheats::set(cheats);
        let (mut settings, mut game, profile) = (Settings::default(), GameSettings::default(), Profile::default());
        let written = std::fs::read_to_string(folder.cheats("0004000000055D00")).unwrap();
        let rows_now = parsed(&settings, &game, &profile);
        let cheat = find(&rows_now, "Cheat(0)");
        assert_eq!((cheat["title"].as_str(), &cheat["values"], cheat["at"].as_u64()), (Some("Say \"hi\" \\ there"), &json!(["Off", "On"]), Some(0)));
        assert_eq!(std::fs::read_to_string(folder.cheats("0004000000055D00")).unwrap(), written);
        assert!(!crate::cheats::lock().list[0].enabled);
        assert!(matches!(set("Cheat(0)", 1, &mut settings, &mut game, &profile), Action::Changed));
        assert!(crate::cheats::lock().list[0].enabled);
        assert!(matches!(set("Cheat(0)", 1, &mut settings, &mut game, &profile), Action::None));
        std::fs::remove_dir_all(root).unwrap();
    }
}
