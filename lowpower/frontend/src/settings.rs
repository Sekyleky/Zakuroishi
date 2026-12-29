use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use zakuro_core::services::cfg::{language_for, REGION_EUROPE, REGION_JAPAN, REGION_USA};

#[path = "../../recompiler/src/phone.rs"]
#[allow(dead_code)]
mod phone;

pub fn strong() -> bool {
    static STRONG: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *STRONG.get_or_init(|| {
        let strong = match std::env::var("ZAKURO_STRONG").as_deref() {
            Ok("1") => true,
            Ok("0") => false,
            _ => {
                let read = |path| std::fs::read_to_string(path).unwrap_or_default();
                let (cpuinfo, meminfo) = (read("/proc/cpuinfo"), read("/proc/meminfo"));
                let kib = meminfo.lines().find_map(|line| line.strip_prefix("MemTotal:")?.split_whitespace().next()?.parse::<u64>().ok()).unwrap_or(0);
                if cpuinfo.contains("vendor_id") { kib >= 6_815_744 } else { phone::judge(&cpuinfo, &meminfo).tier == phone::Tier::Fine }
            }
        };
        log::info!("{} device, its defaults", if strong { "a strong" } else { "a small" });
        strong
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Layout {
    BigTop,
    TopOnly,
    SideBySide,
    Original,
    BigBeside,
    Overlay,
    Hybrid,
    Custom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Corner {
    TopRight,
    TopLeft,
    #[default]
    BottomRight,
    BottomLeft,
}

impl Corner {
    pub const ALL: [Corner; 4] = [Corner::TopRight, Corner::TopLeft, Corner::BottomRight, Corner::BottomLeft];
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(from = "[f32; 4]", into = "[f32; 4]")]
pub struct Spot {
    pub x: f32,
    pub y: f32,
    pub size: f32,
    pub solid: u32,
}

impl From<[f32; 4]> for Spot {
    fn from([x, y, size, solid]: [f32; 4]) -> Spot {
        Spot { x, y, size, solid: solid as u32 }
    }
}

impl From<Spot> for [f32; 4] {
    fn from(spot: Spot) -> [f32; 4] {
        [spot.x, spot.y, spot.size, spot.solid as f32]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Stretch {
    #[default]
    Off,
    Top,
    Bottom,
    Both,
}

impl Stretch {
    pub const ALL: [Stretch; 4] = [Stretch::Off, Stretch::Top, Stretch::Bottom, Stretch::Both];

    pub fn stretches(self, top: bool) -> bool {
        matches!((self, top), (Stretch::Both, _) | (Stretch::Top, true) | (Stretch::Bottom, false))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Aspect {
    #[default]
    Original,
    Integer,
    FourThree,
    SixteenTen,
    SixteenNine,
    Stretch,
    Crop,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Widescreen {
    #[default]
    Auto,
    On,
    Off,
}

impl Aspect {
    pub const ALL: [Aspect; 7] = [Aspect::Original, Aspect::Integer, Aspect::FourThree, Aspect::SixteenTen, Aspect::SixteenNine, Aspect::Stretch, Aspect::Crop];

    pub fn ratio(self) -> f32 {
        match self {
            Aspect::FourThree | Aspect::Crop => 4.0 / 3.0,
            Aspect::SixteenTen => 16.0 / 10.0,
            Aspect::SixteenNine => 16.0 / 9.0,
            Aspect::Original | Aspect::Integer | Aspect::Stretch => 5.0 / 3.0,
        }
    }

    pub fn crop(self) -> f32 {
        if self == Aspect::Crop { 0.1 } else { 0.0 }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Power {
    Saver,
    Balanced,
    Performance,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Speed {
    Slow,
    Normal,
    Fast,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Buttons {
    Nintendo,
    Xbox,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Stick {
    CirclePad,
    Dpad,
    Touch,
    CStick,
    Off,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Dpad {
    Dpad,
    CirclePad,
    Touch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RightStick {
    Cursor,
    CStick,
    CirclePad,
    Dpad,
    Off,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Invert {
    #[default]
    Off,
    X,
    Y,
    Both,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Cursor {
    #[default]
    Auto,
    Shown,
    Hidden,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Rotation {
    Auto,
    Clockwise,
    CounterClockwise,
    UpsideDown,
    Off,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RoomMode {
    #[default]
    Off,
    Join,
    Host,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Renderer {
    #[default]
    Gles,
    Vulkan,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Screens {
    pub layout: Layout,
    pub swapped: bool,
    pub filter: String,
    pub small_corner: Corner,
    pub small_size: u32,
    pub small_solid: u32,
    pub custom_sideways: Option<[Spot; 2]>,
    pub custom_upright: Option<[Spot; 2]>,
}

impl Default for Screens {
    fn default() -> Self {
        Screens { layout: Layout::BigTop, swapped: false, filter: String::new(), small_corner: Corner::default(), small_size: 35, small_solid: 75, custom_sideways: None, custom_upright: None }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Player {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub address: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    #[serde(skip)]
    pub screens: Screens,
    #[serde(rename = "screens")]
    pub default_screens: Option<Screens>,
    pub(crate) layout: Option<Layout>,
    pub(crate) swapped: Option<bool>,
    pub smooth: bool,
    pub stretched: Stretch,
    pub aspect: Aspect,
    pub widescreen: Widescreen,
    #[serde(deserialize_with = "resolution")]
    pub resolution: f32,
    #[serde(default)]
    pub resolution_follows: bool,
    pub interpolation: bool,
    #[serde(skip_serializing)]
    pub interpolate_to: u32,
    pub show_fps: bool,
    pub show_clock: bool,
    pub show_building: bool,
    pub show_saving: bool,
    pub rotation: Rotation,
    #[serde(skip_serializing_if = "is_default_frame_cap")]
    pub frame_cap: u32,
    #[serde(rename = "screen_lock", skip_serializing_if = "Option::is_none")]
    pub follow_screen: Option<bool>,
    #[serde(rename = "follow_screen", skip_serializing)]
    pub(crate) followed_before: bool,
    pub game_threads_first: bool,
    pub power: Power,
    pub fast_forward: u32,
    pub touch_speed: Speed,
    pub cursor: Cursor,
    pub buttons: Buttons,
    pub left_stick: Stick,
    pub dpad: Dpad,
    pub right_stick: RightStick,
    pub reverse_tilt_x: bool,
    pub reverse_tilt_y: bool,
    pub left_invert: Invert,
    pub right_invert: Invert,
    pub left_dead_zone: u32,
    pub right_dead_zone: u32,
    #[serde(deserialize_with = "known_keys")]
    pub mapping: BTreeMap<String, Key>,
    pub shortcuts: BTreeMap<String, Vec<String>>,
    pub touch_controls: bool,
    pub name: String,
    pub local_wireless: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub wireless_peers: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub favorites: Vec<Player>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub blocked: Vec<Player>,
    pub wireless_port: u16,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wireless_mac: Option<String>,
    pub room: RoomMode,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub room_address: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub room_password: String,
    pub play_coins: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub renderer: Option<Renderer>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gpu_driver: Option<String>,
}

fn default_resolution() -> f32 {
    crate::tier::resolution(0.0, true, strong())
}

fn default_frame_cap() -> u32 {
    if strong() { 60 } else { 30 }
}

fn is_default_frame_cap(cap: &u32) -> bool {
    *cap == default_frame_cap()
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            screens: Screens::default(),
            default_screens: None,
            layout: None,
            swapped: None,
            smooth: true,
            stretched: Stretch::Off,
            aspect: Aspect::Original,
            widescreen: Widescreen::Auto,
            resolution: default_resolution(),
            resolution_follows: true,
            interpolation: false,
            interpolate_to: 0,
            show_fps: false,
            show_clock: true,
            show_building: true,
            show_saving: true,
            rotation: Rotation::Auto,
            frame_cap: default_frame_cap(),
            follow_screen: None,
            followed_before: false,
            game_threads_first: false,
            power: Power::Performance,
            fast_forward: 2,
            touch_speed: Speed::Normal,
            cursor: Cursor::Auto,
            buttons: Buttons::Nintendo,
            left_stick: Stick::CirclePad,
            dpad: Dpad::Dpad,
            right_stick: RightStick::Cursor,
            reverse_tilt_x: false,
            reverse_tilt_y: false,
            left_invert: Invert::Off,
            right_invert: Invert::Off,
            left_dead_zone: 11,
            right_dead_zone: 11,
            mapping: BTreeMap::new(),
            shortcuts: BTreeMap::new(),
            touch_controls: cfg!(target_os = "android"),
            name: "Player".into(),
            local_wireless: false,
            wireless_peers: Vec::new(),
            favorites: Vec::new(),
            blocked: Vec::new(),
            wireless_port: zakuro_core::wireless::DEFAULT_PORT,
            wireless_mac: None,
            room: RoomMode::Off,
            room_address: String::new(),
            room_password: String::new(),
            play_coins: None,
            renderer: None,
            gpu_driver: None,
        }
    }
}

pub const UNLIMITED: u32 = 1000;

impl Settings {
    pub fn upgrade(&mut self) {
        self.resolution = crate::tier::resolution(self.resolution, self.resolution_follows, strong());
        if std::mem::take(&mut self.followed_before) {
            self.follow_screen.get_or_insert(true);
        }
        if self.interpolate_to > 0 {
            (self.interpolation, self.frame_cap) = (true, self.frame_cap.max(self.interpolate_to));
            self.interpolate_to = 0;
        }
    }

    pub fn default_screens(&self) -> Screens {
        self.default_screens.clone().unwrap_or_else(|| Screens { layout: self.layout.unwrap_or(Layout::BigTop), swapped: self.swapped.unwrap_or(false), ..Screens::default() })
    }

    pub fn show_screens_of(&mut self, game: &mut GameSettings) {
        if let (None, Some(layout)) = (&game.screens, game.layout) {
            let left = (layout, game.swapped.unwrap_or(false));
            if left != (self.layout.unwrap_or(Layout::BigTop), self.swapped.unwrap_or(false)) {
                game.screens = Some(Screens { layout: left.0, swapped: left.1, ..Screens::default() });
            }
        }
        (game.layout, game.swapped) = (None, None);
        self.screens = game.screens.clone().unwrap_or_else(|| self.default_screens());
    }

    pub fn keep_screens(&self, game: &mut GameSettings) {
        if game.screens.as_ref().map_or_else(|| self.screens != self.default_screens(), |own| *own != self.screens) {
            game.screens = Some(self.screens.clone());
        }
    }

    pub fn renderer(&self, defaults: Defaults) -> Renderer {
        self.renderer.unwrap_or(defaults.renderer)
    }

    pub fn gpu_driver(&self, defaults: Defaults) -> &str {
        self.gpu_driver.as_deref().unwrap_or(defaults.driver)
    }

    pub fn vulkan(&self, defaults: Defaults) -> Option<Option<PathBuf>> {
        self.vulkan_on(cfg!(target_os = "android"), defaults)
    }

    fn vulkan_on(&self, android: bool, defaults: Defaults) -> Option<Option<PathBuf>> {
        if android {
            return None;
        }
        let vulkan = std::env::var_os("ZAKURO_VULKAN").is_some() || self.renderer(defaults) == Renderer::Vulkan;
        let driver = std::env::var("ZAKURO_VULKAN_DRIVER").unwrap_or_else(|_| self.gpu_driver(defaults).to_owned());
        vulkan.then(|| match driver.as_str() {
            "" | "system" => None,
            folder if folder.contains(['/', '\\']) => Some(folder.into()),
            name => Some(driver_folder(name)),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Defaults {
    pub renderer: Renderer,
    pub driver: &'static str,
}

impl Default for Defaults {
    fn default() -> Self {
        Defaults { renderer: Renderer::Gles, driver: "system" }
    }
}

impl Defaults {
    pub fn of(android: bool, gpu: &str, crashed: bool) -> Defaults {
        Defaults::on(android, gpu, crashed, || carried_dir().is_some_and(|dir| dir.join(PANVK).join("meta.json").is_file()))
    }

    fn on(android: bool, gpu: &str, crashed: bool, carried: impl Fn() -> bool) -> Defaults {
        if android {
            return Defaults::default();
        }
        let panvk = gpu.contains("Mali") && carried();
        let mut defaults = Defaults::with_vulkan((panvk && panvk_draws_on(gpu)).then_some(PANVK), crashed);
        if panvk {
            defaults.driver = PANVK;
        }
        defaults
    }

    pub fn with_vulkan(driver: Option<&'static str>, crashed: bool) -> Defaults {
        match driver {
            Some(driver) => Defaults { renderer: if crashed { Renderer::Gles } else { Renderer::Vulkan }, driver },
            None => Defaults::default(),
        }
    }
}

static DEFAULTS: std::sync::OnceLock<Defaults> = std::sync::OnceLock::new();

pub fn defaults() -> Defaults {
    DEFAULTS.get().copied().unwrap_or_default()
}

pub fn set_defaults(defaults: Defaults) {
    let _ = DEFAULTS.set(defaults);
}

pub const PANVK: &str = "panvk";

pub fn panvk_draws_on(gpu: &str) -> bool {
    gpu.contains("Mali-G52") && gpu.contains("(Panfrost)")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Crashed {
    No,
    LastTime,
    Before,
}

pub const CRASHED_NOTE: &str = "Vulkan crashed last time, using OpenGL ES";

pub fn crashed_in(dir: &Path) -> Crashed {
    let crashed = dir.join("vulkan.crashed");
    if std::fs::rename(dir.join("vulkan.starting"), &crashed).is_ok() {
        Crashed::LastTime
    } else if crashed.exists() {
        Crashed::Before
    } else {
        Crashed::No
    }
}

pub fn starting_in(dir: &Path) {
    if let Err(error) = std::fs::create_dir_all(dir).and_then(|()| std::fs::write(dir.join("vulkan.starting"), b"")) {
        log::warn!("could not mark Vulkan starting, {error}");
    }
}

pub fn starting(dir: &Path) -> bool {
    dir.join("vulkan.starting").exists()
}

pub fn started_in(dir: &Path) {
    let _ = std::fs::remove_file(dir.join("vulkan.starting"));
}

pub fn crashed() -> Crashed {
    static CRASHED: std::sync::OnceLock<Crashed> = std::sync::OnceLock::new();
    *CRASHED.get_or_init(|| crashed_in(&config_dir()))
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GameSettings {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub region: Option<u8>,
    #[serde(skip)]
    pub device_language: String,
    #[serde(skip)]
    pub game_region: u8,
    pub options: BTreeMap<String, bool>,
    pub advanced: Option<Advanced>,
    pub screens: Option<Screens>,
    pub(crate) layout: Option<Layout>,
    pub(crate) swapped: Option<bool>,
    pub frame_cap: Option<u32>,
    pub power: Option<Power>,
    #[serde(deserialize_with = "known_keys")]
    pub buttons: BTreeMap<String, Key>,
    pub cheats: BTreeMap<String, bool>,
    pub(crate) flat: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Key {
    A,
    B,
    X,
    Y,
    L,
    R,
    Select,
    Start,
    Off,
    L2,
    R2,
    L3,
    R3,
    Up,
    Down,
    Left,
    Right,
    LeftStickUp,
    LeftStickDown,
    LeftStickLeft,
    LeftStickRight,
    RightStickUp,
    RightStickDown,
    RightStickLeft,
    RightStickRight,
}

fn known_keys<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<BTreeMap<String, Key>, D::Error> {
    use serde::de::IntoDeserializer;
    let names = BTreeMap::<String, String>::deserialize(deserializer)?;
    Ok(names.into_iter().filter_map(|(button, key)| Some((button, Key::deserialize(key.as_str().into_deserializer()).map_err(|_: serde::de::value::Error| ()).ok()?))).collect())
}

impl Default for GameSettings {
    fn default() -> Self {
        GameSettings { language: None, region: None, device_language: String::new(), game_region: REGION_USA, options: BTreeMap::new(), advanced: None, screens: None, layout: None, swapped: None, frame_cap: None, power: None, buttons: BTreeMap::new(), cheats: BTreeMap::new(), flat: None }
    }
}

impl GameSettings {
    pub fn region(&self) -> u8 {
        self.region.unwrap_or(self.game_region)
    }

    pub fn language(&self) -> u8 {
        self.language.unwrap_or_else(|| language_for(&self.device_language, self.region()))
    }

    pub fn follows_screen(&self, settings: &Settings) -> bool {
        settings.follow_screen.unwrap_or_else(|| self.frame_cap(settings) == 30)
    }

    pub fn frame_cap(&self, settings: &Settings) -> u32 {
        self.frame_cap.unwrap_or(settings.frame_cap)
    }

    pub fn power(&self, settings: &Settings) -> Power {
        self.power.unwrap_or(settings.power)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Advanced {
    pub skip_bottom: bool,
    pub skip_right_eye: bool,
    pub frame_skip: u32,
    pub shown_only: bool,
    pub fast: bool,
    pub quick_checks: bool,
    pub half_precision: bool,
    pub plain_math: bool,
    pub tile_copies: bool,
    pub gpu_clears: bool,
    pub gpu_arrays: bool,
    pub trust_meshes: bool,
    pub trust_textures: bool,
    pub small_cache: bool,
    pub cull: bool,
    pub gpu_drawing: bool,
    pub gpu_vertices: bool,
    pub gpu_transfers: bool,
    pub gpu_texture_copies: bool,
    pub in_place: bool,
    pub past_drawing: bool,
    pub etc1: bool,
    pub etc1a4: bool,
    pub generic_shaders: bool,
    pub generic_lighting: bool,
    pub draw_ranges: bool,
    pub gpu_thread: bool,
    pub realtime_gpu: bool,
    pub recompiled: bool,
    pub exact_events: bool,
    pub prewarm: bool,
    pub read_ahead: bool,
    pub background_shaders: bool,
    pub stand_ins: bool,
    pub separable_shaders: bool,
    pub new3ds: bool,
    pub third_core: bool,
    pub second_core: bool,
    pub unlock_frame_rate: bool,
    pub drawn_transfers: bool,
}

impl Default for Advanced {
    fn default() -> Self {
        let small = !strong();
        Advanced {
            skip_bottom: small,
            skip_right_eye: true,
            frame_skip: 3,
            shown_only: false,
            fast: true,
            quick_checks: small,
            half_precision: small,
            plain_math: small,
            tile_copies: true,
            gpu_clears: true,
            gpu_arrays: true,
            trust_meshes: small,
            trust_textures: small,
            small_cache: small,
            cull: true,
            gpu_drawing: true,
            gpu_vertices: true,
            gpu_transfers: true,
            gpu_texture_copies: true,
            in_place: true,
            past_drawing: true,
            etc1: true,
            etc1a4: true,
            generic_shaders: false,
            generic_lighting: false,
            draw_ranges: true,
            gpu_thread: true,
            realtime_gpu: false,
            recompiled: true,
            exact_events: false,
            prewarm: true,
            read_ahead: true,
            background_shaders: true,
            stand_ins: !small,
            separable_shaders: false,
            new3ds: false,
            third_core: false,
            second_core: false,
            unlock_frame_rate: false,
            drawn_transfers: false,
        }
    }
}

impl Advanced {
    pub fn of(game: &GameSettings, profile: &crate::profile::Profile) -> Advanced {
        game.advanced.clone().or_else(|| profile.advanced.clone()).unwrap_or_default()
    }

    pub fn compatible(self) -> Advanced {
        Advanced {
            skip_bottom: false,
            skip_right_eye: false,
            shown_only: false,
            fast: false,
            gpu_texture_copies: false,
            in_place: false,
            past_drawing: false,
            draw_ranges: false,
            exact_events: true,
            background_shaders: false,
            separable_shaders: false,
            third_core: false,
            second_core: false,
            drawn_transfers: false,
            ..self
        }
    }

    pub fn export(&self) {
        let off: Vec<&str> = [
            ("spots", self.quick_checks),
            ("half", self.half_precision),
            ("plain-math", self.plain_math),
            ("tiles", self.tile_copies),
            ("clears", self.gpu_clears),
            ("arrays", self.gpu_arrays),
            ("meshes", self.trust_meshes),
            ("textures", self.trust_textures),
            ("small-cache", self.small_cache),
        ]
        .into_iter()
        .filter(|(_, on)| !on)
        .map(|(name, _)| name)
        .collect();
        std::env::set_var("ZAKURO_FAST_OFF", off.join(","));
        for (variable, on) in [
            ("ZAKURO_FAST", self.fast),
            ("ZAKURO_NO_CULL", !self.cull),
            ("ZAKURO_CPU_SHADERS", !self.gpu_vertices),
            ("ZAKURO_CPU_TRANSFERS", !self.gpu_transfers),
            ("ZAKURO_NO_GPU_TEXTURES", !self.gpu_texture_copies),
            ("ZAKURO_NO_IN_PLACE", !self.in_place),
            ("ZAKURO_NO_PAST_DRAWING", !self.past_drawing),
            ("ZAKURO_NO_ETC1", !self.etc1),
            ("ZAKURO_NO_ETC1A4", !self.etc1a4),
            ("ZAKURO_GENERIC_SHADERS", self.generic_shaders),
            ("ZAKURO_GENERIC_LIGHTING", self.generic_lighting),
            ("ZAKURO_NO_RANGE", !self.draw_ranges),
            ("ZAKURO_SYNC_GPU", !self.gpu_thread),
            ("ZAKURO_GPU_REALTIME", self.realtime_gpu),
            ("ZAKURO_EXACT_EVENTS", self.exact_events),
            ("ZAKURO_SYNC_SHADERS", !self.background_shaders),
            ("ZAKURO_STAND_INS", self.stand_ins),
            ("ZAKURO_SEPARABLE_SHADERS", self.separable_shaders),
            ("ZAKURO_THIRD_CORE", self.third_core),
            ("ZAKURO_SECOND_CORE", self.second_core),
            ("ZAKURO_DRAWN_TRANSFERS", self.drawn_transfers),
        ] {
            if on {
                std::env::set_var(variable, "1");
            } else {
                std::env::remove_var(variable);
            }
        }
        if !self.prewarm {
            log::info!("switch: shader prewarm off");
            std::env::remove_var("ZAKURO_SHADER_MANIFEST");
        }
    }
}

pub fn device_language(app_settings: &str) -> Option<String> {
    serde_json::from_str::<serde_json::Value>(app_settings).ok()?["device_language"].as_str().map(str::to_owned)
}

pub fn asks_to_prepare_from_game(app_settings: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(app_settings).is_ok_and(|settings| settings["prepare_from_game"] == true)
}

pub fn app_touchpad(app_settings: &str) -> crate::touchpad::Mode {
    #[derive(Default, Deserialize)]
    #[serde(default)]
    struct AppSettings {
        dualsense_touchpad: crate::touchpad::Mode,
    }

    serde_json::from_str::<AppSettings>(app_settings).unwrap_or_default().dualsense_touchpad
}

#[cfg(test)]
#[test]
fn app_touchpad_reads_the_same_setting_as_the_normal_engine() {
    use crate::touchpad::Mode;
    assert_eq!(app_touchpad("{}"), Mode::Off);
    assert_eq!(app_touchpad(r#"{"dualsense_touchpad":"not_a_mode"}"#), Mode::Off);
    assert_eq!(app_touchpad(r#"{"dualsense_touchpad":"point_and_press","volume":1.0}"#), Mode::PointAndPress);
    assert_eq!(app_touchpad(r#"{"dualsense_touchpad":"direct"}"#), Mode::Direct);
}

#[derive(Debug, PartialEq)]
enum ShaderLists {
    FromFinishedScan,
    FromUnfinishedScan,
    NotFromScan,
}

impl ShaderLists {
    fn beside(list: &Path) -> ShaderLists {
        match std::fs::read_to_string(list.with_file_name("scan.txt")) {
            Ok(text) if is_finished_scan(&text) => ShaderLists::FromFinishedScan,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => ShaderLists::NotFromScan,
            _ => ShaderLists::FromUnfinishedScan,
        }
    }

    fn prepare(&self, wanted: bool) -> bool {
        wanted && *self == ShaderLists::FromFinishedScan
    }

    fn stay(&self, wanted: bool) -> bool {
        *self == ShaderLists::NotFromScan || self.prepare(wanted)
    }
}

fn is_finished_scan(text: &str) -> bool {
    let mut lines = text.lines();
    lines.next() == Some("zakuro-scan 1") && (0..3).all(|_| lines.next().is_some_and(|line| line.parse::<u64>().is_ok()))
}

pub fn prepare_from_scan() -> bool {
    let wanted = std::env::var("ZAKURO_PREPARE_FROM_GAME").as_deref() == Ok("1");
    let lists = std::env::var_os("ZAKURO_VERTEX_LIST").map_or(ShaderLists::NotFromScan, |list| ShaderLists::beside(Path::new(&list)));
    let prepares = lists.prepare(wanted);
    if wanted {
        log::info!("shaders from the game's files: {}", if prepares { "a finished scan" } else { "no finished scan" });
    }
    if !lists.stay(wanted) {
        std::env::remove_var("ZAKURO_VERTEX_LIST");
    }
    prepares
}

pub fn config_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("POCKET_NATIVE_CONFIG") {
        return dir.into();
    }
    let base = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).or_else(|| std::env::var_os("HOME").map(|home| Path::new(&home).join(".config")));
    base.unwrap_or_else(|| ".".into()).join("pocket-native")
}

fn resolution<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<f32, D::Error> {
    Ok(f32::deserialize(deserializer)?.max(1.0).min(10.0))
}

pub fn drivers_dir() -> PathBuf {
    std::env::var_os("POCKET_NATIVE_DRIVERS").map_or_else(|| config_dir().join("drivers"), PathBuf::from)
}

pub const BUILT_IN: &str = "turnip";
pub const TURNIP: &str = "26.3.2";

pub fn drivers(dir: &Path, built_in: bool) -> Vec<(String, String)> {
    let listed = |dir: &Path| {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| entry.file_name().into_string().ok())
            .filter(|name| driver_name(name) && !(built_in && name == BUILT_IN) && dir.join(name).join("meta.json").is_file())
            .collect();
        names.sort();
        names
    };
    let carried = carried_dir();
    let carried_names = carried.as_deref().map(listed).unwrap_or_default();
    let mut drivers = vec![("system".to_owned(), "System".to_owned())];
    if built_in {
        drivers.push((BUILT_IN.to_owned(), format!("Turnip {TURNIP} (built in)")));
    }
    if let Some(carried) = &carried {
        drivers.extend(carried_names.iter().filter(|name| !dir.join(name).join("meta.json").is_file()).map(|name| (name.clone(), driver_label(&carried.join(name), name, "built in"))));
    }
    drivers.extend(listed(dir).into_iter().map(|name| (name.clone(), driver_label(&dir.join(&name), &name, "added"))));
    drivers
}

pub fn carried_dir() -> Option<PathBuf> {
    if cfg!(target_os = "android") {
        return None;
    }
    std::env::var_os("POCKET_NATIVE_CARRIED_DRIVERS").map(PathBuf::from).or_else(|| std::env::current_exe().ok()?.parent().map(|dir| dir.join("drivers")))
}

fn driver_folder(name: &str) -> PathBuf {
    let added = drivers_dir().join(name);
    match carried_dir().map(|dir| dir.join(name)) {
        Some(carried) if !added.join("meta.json").is_file() && carried.join("meta.json").is_file() => carried,
        _ => added,
    }
}

fn driver_name(name: &str) -> bool {
    !name.is_empty() && name.bytes().enumerate().all(|(at, byte)| byte.is_ascii_alphanumeric() || byte == b'_' || (at > 0 && matches!(byte, b'.' | b'-')))
}

fn driver_label(folder: &Path, name: &str, marked: &str) -> String {
    let meta = std::fs::read(folder.join("meta.json")).ok().filter(|bytes| bytes.len() <= 1 << 16).and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok());
    let label = match meta.filter(serde_json::Value::is_object) {
        Some(meta) => format!("{} {}", meta["name"].as_str().unwrap_or(name), meta["driverVersion"].as_str().unwrap_or("")),
        None => name.to_owned(),
    };
    let label: String = label.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    format!("{} ({marked})", label.trim().chars().take(60).collect::<String>())
}

pub fn load<T: for<'de> Deserialize<'de> + Default>(path: &Path) -> T {
    match std::fs::read_to_string(path) {
        Ok(text) => toml::from_str(&text).unwrap_or_else(|error| {
            log::warn!("{} is not readable, {error}, using the defaults", path.display());
            T::default()
        }),
        Err(_) => T::default(),
    }
}

pub fn region_of_lockout(regions: u32) -> u8 {
    [(2, REGION_USA), (0xC, REGION_EUROPE), (1, REGION_JAPAN), (0x20, 5), (0x10, 4), (0x40, 6)]
        .into_iter()
        .find(|(bits, _)| regions & bits != 0)
        .map_or(REGION_USA, |(_, region)| region)
}

pub fn save<T: Serialize>(path: &Path, value: &T) {
    let written = toml::to_string(value)
        .map_err(|error| error.to_string())
        .and_then(|text| path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| write_safely(path, text.as_bytes())).map_err(|error| error.to_string()));
    if let Err(error) = written {
        log::warn!("could not save {}, {error}", path.display());
    }
}

pub fn write_safely(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let temporary = path.with_extension("new");
    let mut file = std::fs::File::create(&temporary)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    std::fs::rename(&temporary, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unchanged_tier_defaults_are_not_saved_and_changed_ones_win() {
        let saved = toml::to_string(&Settings::default()).unwrap();
        assert!(saved.contains("resolution_follows = true") && !saved.contains("frame_cap"), "{saved}");
        let mut old: Settings = toml::from_str("resolution = 2.0\n").unwrap();
        old.upgrade();
        assert!(!old.resolution_follows && old.resolution == 2.0);
        let changed = Settings { resolution: 3.0, resolution_follows: false, frame_cap: 20, ..Settings::default() };
        assert_eq!(toml::from_str::<Settings>(&toml::to_string(&changed).unwrap()).unwrap(), changed);
    }

    #[test]
    fn language_and_region_follow_the_device_and_the_game_until_chosen() {
        let mut game = GameSettings { device_language: "fr-FR".into(), game_region: region_of_lockout(0xC), ..GameSettings::default() };
        assert_eq!((game.language(), game.region()), (2, REGION_EUROPE));
        let text = toml::to_string(&game).unwrap();
        assert!(!text.contains("language") && !text.contains("region"), "{text}");
        assert_eq!([2, 0x7F, 4, 1, 0x20, 0].map(region_of_lockout), [1, 1, 2, 0, 5, 1]);
        game.language = Some(5);
        assert_eq!((game.language(), game.region()), (5, REGION_EUROPE));
        let old: GameSettings = toml::from_str("language = 1\nregion = 1\n").unwrap();
        assert_eq!((old.language, old.region), (Some(1), Some(1)));
    }

    #[test]
    fn the_screen_is_followed_at_a_30_cap_until_the_player_chooses() {
        let game = GameSettings::default();
        let at = |frame_cap, follow_screen| game.follows_screen(&Settings { frame_cap, follow_screen, ..Settings::default() });
        assert!(at(30, None) && !at(60, None) && !at(20, None) && !at(30, Some(false)) && at(60, Some(true)));
        let mut before: Settings = toml::from_str("follow_screen = false\n").unwrap();
        before.upgrade();
        assert_eq!(before.follow_screen, None);
        let mut before: Settings = toml::from_str("follow_screen = true\n").unwrap();
        before.upgrade();
        assert_eq!(before.follow_screen, Some(true));
        let off = toml::to_string(&Settings { follow_screen: Some(false), ..Settings::default() }).unwrap();
        assert_eq!(toml::from_str::<Settings>(&off).unwrap().follow_screen, Some(false));
    }

    #[test]
    fn layouts_from_before_a_default_stay() {
        let mut settings: Settings = toml::from_str("layout = \"SideBySide\"\nswapped = true\n").unwrap();
        let mut same: GameSettings = toml::from_str("layout = \"SideBySide\"\nswapped = true\n").unwrap();
        let mut other: GameSettings = toml::from_str("layout = \"TopOnly\"\nswapped = false\n").unwrap();
        settings.show_screens_of(&mut same);
        assert!(same.screens.is_none() && settings.screens.layout == Layout::SideBySide && settings.screens.swapped);
        settings.show_screens_of(&mut other);
        assert!(other.screens.is_some() && settings.screens.layout == Layout::TopOnly && !settings.screens.swapped);
        settings.screens.custom_upright = Some([Spot { x: 0.5, y: 0.25, size: 1.0, solid: 100 }; 2]);
        settings.keep_screens(&mut other);
        settings.default_screens = Some(Screens { filter: "crt/a \"b\".slangp".into(), ..Screens::default() });
        let again: Settings = toml::from_str(&toml::to_string(&settings).unwrap()).unwrap();
        assert_eq!(again.default_screens(), settings.default_screens());
        let again: GameSettings = toml::from_str(&toml::to_string(&other).unwrap()).unwrap();
        assert_eq!(again, other);
    }

    #[test]
    fn drivers_are_listed_as_the_app_lists_them() {
        let dir = std::env::temp_dir().join(format!("pn-drivers-{}", std::process::id()));
        let meta = |folder: &str, text: &str| {
            std::fs::create_dir_all(dir.join(folder)).unwrap();
            std::fs::write(dir.join(folder).join("meta.json"), text).unwrap();
        };
        meta("turnip", r#"{"name": "Turnip (Pocket Native)", "driverVersion": "26.3.2"}"#);
        meta("mesa-25", r#"{"name": "Mesa\nTurnip", "driverVersion": "25.1.0", "libraryName": "libvulkan_freedreno.so"}"#);
        meta("broken", "{ not json");
        meta("no-version", r#"{"libraryName": "vulkan.adreno.so"}"#);
        meta(".incoming", r#"{"name": "half"}"#);
        std::fs::create_dir_all(dir.join("empty")).unwrap();
        let listed = |built_in| drivers(&dir, built_in).into_iter().map(|(name, label)| format!("{name}: {label}")).collect::<Vec<_>>();
        assert_eq!(listed(true), ["system: System", "turnip: Turnip 26.3.2 (built in)", "broken: broken (added)", "mesa-25: Mesa Turnip 25.1.0 (added)", "no-version: no-version (added)"]);
        assert_eq!(listed(false)[4], "turnip: Turnip (Pocket Native) 26.3.2 (added)");
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(listed(false), ["system: System"]);
    }

    #[test]
    fn the_renderer_and_driver_are_saved() {
        let path = std::env::temp_dir().join(format!("pn-settings-{}.toml", std::process::id()));
        let settings = Settings { renderer: Some(Renderer::Vulkan), gpu_driver: Some("mesa-25".into()), ..Settings::default() };
        save(&path, &settings);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("renderer = \"vulkan\"") && text.contains("gpu_driver = \"mesa-25\""), "{text}");
        assert_eq!(load::<Settings>(&path), settings);
        save(&path, &Settings::default());
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("renderer") && !text.contains("gpu_driver"), "{text}");
        assert_eq!(load::<Settings>(&path), Settings::default());
        std::fs::remove_file(&path).unwrap();
        let launcher: Settings = toml::from_str("renderer = \"gles\"\ngpu_driver = \"turnip\"\n").unwrap();
        assert_eq!((launcher.renderer, launcher.gpu_driver.as_deref()), (Some(Renderer::Gles), Some("turnip")));
        let old: Settings = toml::from_str("frame_cap = 30\nname = \"Red\"\n").unwrap();
        assert_eq!((old.renderer, old.gpu_driver), (None, None));
    }

    #[test]
    fn the_defaults_go_by_platform_and_gpu() {
        let gles = Defaults::default();
        for gpu in [
            "Adreno (TM) 830 (OpenGL ES 3.2 V@0800.37)",
            "Adreno (TM) 540",
            "Mali-G715-Immortalis MC11 (OpenGL ES 3.2 v1.r48p0)",
            "Mali-G52 r1 (Panfrost)",
            "PowerVR B-Series BXM-8-256",
            "AMD Radeon RX 9070 XT (radeonsi, gfx1201, LLVM 20.1.2, DRM 3.64, 7.0.0-28-generic)",
            "",
        ] {
            for (android, crashed) in [(true, false), (true, true), (false, false)] {
                assert_eq!(Defaults::of(android, gpu, crashed), gles, "{gpu}");
            }
        }
        assert_eq!(Defaults::with_vulkan(Some(BUILT_IN), false), Defaults { renderer: Renderer::Vulkan, driver: BUILT_IN });
        assert_eq!(Defaults::with_vulkan(Some(PANVK), true), Defaults { renderer: Renderer::Gles, driver: PANVK });
        assert!(panvk_draws_on("Mali-G52 r1 (Panfrost)"));
        let (panvk, panvk_gles) = (Defaults { renderer: Renderer::Vulkan, driver: PANVK }, Defaults { renderer: Renderer::Gles, driver: PANVK });
        assert_eq!(Defaults::on(false, "Mali-G52 r1 (Panfrost)", false, || true), panvk);
        assert_eq!(Defaults::on(false, "Mali-G52 r1 (Panfrost)", true, || true), panvk_gles);
        assert_eq!(Defaults::on(false, "Mali-G31", false, || true), panvk_gles);
        assert_eq!(Defaults::on(false, "AMD Radeon RX 9070 XT", false, || true), gles);
        assert_eq!(Defaults::on(true, "Mali-G52", false, || true), gles);
        for gpu in ["Mali-G52", "Mali-G31 (Panfrost)", "Mali-G52 MC2 (OpenGL ES 3.2 v1.r32p1)", "Adreno (TM) 740"] {
            assert!(!panvk_draws_on(gpu), "{gpu}");
        }
    }

    #[test]
    fn chosen_values_go_over_the_defaults() {
        let adreno = Defaults::with_vulkan(Some(BUILT_IN), false);
        let crashed = Defaults::with_vulkan(Some(BUILT_IN), true);
        let turnip = Some(Some(drivers_dir().join(BUILT_IN)));
        let unchosen = Settings::default();
        assert_eq!((unchosen.renderer(adreno), unchosen.gpu_driver(adreno)), (Renderer::Vulkan, BUILT_IN));
        assert_eq!((unchosen.vulkan(adreno), unchosen.vulkan(crashed), unchosen.vulkan(Defaults::default())), (turnip.clone(), None, None));
        let saved: Settings = toml::from_str("renderer = \"gles\"\ngpu_driver = \"system\"\n").unwrap();
        assert_eq!((saved.renderer(adreno), saved.gpu_driver(adreno), saved.vulkan(adreno)), (Renderer::Gles, "system", None));
        let vulkan: Settings = toml::from_str("renderer = \"vulkan\"\n").unwrap();
        assert_eq!((vulkan.vulkan(adreno), vulkan.vulkan(crashed), vulkan.vulkan(Defaults::default())), (turnip.clone(), turnip, Some(None)));
        let system: Settings = toml::from_str("renderer = \"vulkan\"\ngpu_driver = \"system\"\n").unwrap();
        assert_eq!(system.vulkan(adreno), Some(None));
        let added = Settings { gpu_driver: Some("mesa-25".into()), ..Settings::default() };
        assert_eq!((added.vulkan(adreno), added.vulkan(Defaults::default())), (Some(Some(drivers_dir().join("mesa-25"))), None));
    }

    #[test]
    fn android_draws_through_opengl_es_whatever_was_saved() {
        let saved: Settings = toml::from_str("renderer = \"vulkan\"\ngpu_driver = \"mesa-25\"\n").unwrap();
        assert_eq!((saved.renderer, saved.gpu_driver.as_deref()), (Some(Renderer::Vulkan), Some("mesa-25")));
        for settings in [&saved, &Settings::default()] {
            for defaults in [Defaults::of(true, "Adreno (TM) 740", false), Defaults::with_vulkan(Some(BUILT_IN), false)] {
                assert_eq!(settings.vulkan_on(true, defaults), None);
            }
        }
        assert!(saved.vulkan_on(false, Defaults::default()).is_some());
    }

    #[test]
    fn a_crash_with_vulkan_by_default_is_kept() {
        let dir = std::env::temp_dir().join(format!("pn-crashed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(crashed_in(&dir), Crashed::No);
        starting_in(&dir);
        started_in(&dir);
        assert_eq!(crashed_in(&dir), Crashed::No);
        starting_in(&dir);
        assert_eq!(crashed_in(&dir), Crashed::LastTime);
        assert_eq!(Defaults::with_vulkan(Some(BUILT_IN), crashed_in(&dir) != Crashed::No).renderer, Renderer::Gles);
        for _ in 0..2 {
            assert_eq!(crashed_in(&dir), Crashed::Before);
        }
        let chosen = Settings { renderer: Some(Renderer::Vulkan), ..Settings::default() };
        assert!(chosen.vulkan(Defaults::of(true, "Adreno (TM) 830", true)).is_some());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn mappings_saved_before_still_load() {
        let game: GameSettings = toml::from_str("language = 1\n[buttons]\nA = \"Y\"\nStart = \"Off\"\nL = \"R\"\nZL = \"Z9\"\n").unwrap();
        assert_eq!(game.buttons, BTreeMap::from([("A".to_owned(), Key::Y), ("Start".to_owned(), Key::Off), ("L".to_owned(), Key::R)]));
        assert_eq!(game.language(), 1);
        let settings: Settings = toml::from_str("left_stick = \"Touch\"\nright_stick = \"CStick\"\ndpad = \"CirclePad\"\nbuttons = \"Xbox\"\n").unwrap();
        assert_eq!((settings.left_stick, settings.right_stick, settings.dpad, settings.buttons), (Stick::Touch, RightStick::CStick, Dpad::CirclePad, Buttons::Xbox));
        assert!(settings.mapping.is_empty() && settings.shortcuts.is_empty() && settings.left_dead_zone == 11);
        let mut saved = Settings::default();
        saved.mapping.insert("ZR".into(), Key::RightStickUp);
        saved.shortcuts.insert("Swap".into(), vec!["Select+R1".into()]);
        assert_eq!(toml::from_str::<Settings>(&toml::to_string(&saved).unwrap()).unwrap(), saved);
    }

    #[test]
    fn interpolation_and_caps_saved_before_still_load() {
        for (saved, interpolation, cap) in [
            ("interpolate_to = 60\nframe_cap = 30\n", true, 60),
            ("interpolate_to = 30\nframe_cap = 20\n", true, 30),
            ("interpolate_to = 30\nframe_cap = 60\n", true, 60),
            ("interpolate_to = 0\nframe_cap = 20\n", false, 20),
            ("frame_cap = 60\n", false, 60),
        ] {
            let mut settings: Settings = toml::from_str(saved).unwrap();
            settings.upgrade();
            assert_eq!((settings.interpolation, settings.frame_cap, settings.interpolate_to), (interpolation, cap, 0), "{saved}");
            let text = toml::to_string(&settings).unwrap();
            assert!(!text.contains("interpolate_to"));
            assert_eq!(toml::from_str::<Settings>(&text).unwrap(), settings);
        }
        let game: GameSettings = toml::from_str("frame_cap = 20\n").unwrap();
        assert_eq!(game.frame_cap(&Settings::default()), 20);
        assert_eq!(Settings::default().fast_forward, 2);
    }

    #[test]
    fn a_saved_choice_wins_over_the_hidden_frames_default() {
        let profile = crate::profile::Profile::default();
        assert!(!Advanced::of(&GameSettings::default(), &profile).shown_only);
        for saved in [false, true] {
            let game: GameSettings = toml::from_str(&format!("[advanced]\nshown_only = {saved}\n")).unwrap();
            assert_eq!(Advanced::of(&game, &profile).shown_only, saved);
        }
        assert!(!Advanced::default().compatible().shown_only);
    }

    #[test]
    fn display_transfers_are_drawn_only_when_chosen() {
        let profile = crate::profile::Profile::default();
        assert!(!Advanced::of(&GameSettings::default(), &profile).drawn_transfers);
        for saved in [false, true] {
            let game: GameSettings = toml::from_str(&format!("[advanced]\ndrawn_transfers = {saved}\n")).unwrap();
            let advanced = Advanced::of(&game, &profile);
            assert_eq!(advanced.drawn_transfers, saved);
            assert!(!advanced.compatible().drawn_transfers);
        }
    }

    #[test]
    fn game_threads_go_first_only_when_chosen() {
        assert!(!toml::from_str::<Settings>("frame_cap = 30\n").unwrap().game_threads_first);
        let chosen = toml::to_string(&Settings { game_threads_first: true, ..Settings::default() }).unwrap();
        assert!(toml::from_str::<Settings>(&chosen).unwrap().game_threads_first);
    }

    #[test]
    fn the_app_asks_for_the_games_shaders_only_with_a_plain_yes() {
        assert!(asks_to_prepare_from_game(r#"{"volume":1.0,"prepare_from_game":true}"#));
        for other in ["", "{}", "[]", r#"{"prepare_from_game":false}"#, r#"{"prepare_from_game":"true"}"#, r#"{"prepare_from_game":true"#] {
            assert!(!asks_to_prepare_from_game(other), "{other:?}");
        }
    }

    #[test]
    fn only_a_finished_scan_counts_and_lists_of_a_build_are_told_apart() {
        let dir = std::env::temp_dir().join(format!("zakuro-low-scan-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let list = dir.join("vertex.txt");
        assert_eq!(ShaderLists::beside(&list), ShaderLists::NotFromScan);
        for unusable in ["", "zakuro-scan 1", "zakuro-scan 1\n1000\n9", "zakuro-scan 2\n1000\n9\n0\n", "zakuro-scan 1\n1000\nnine\n0\n"] {
            std::fs::write(dir.join("scan.txt"), unusable).unwrap();
            assert_eq!(ShaderLists::beside(&list), ShaderLists::FromUnfinishedScan, "{unusable:?}");
        }
        std::fs::write(dir.join("scan.txt"), "zakuro-scan 1\n1000\n9\n0\n").unwrap();
        assert_eq!(ShaderLists::beside(&list), ShaderLists::FromFinishedScan);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_scan_is_used_only_when_finished_and_asked_for() {
        use ShaderLists::*;
        let lists = [FromFinishedScan, FromUnfinishedScan, NotFromScan];
        assert_eq!(lists.each_ref().map(|lists| lists.prepare(true)), [true, false, false]);
        assert_eq!(lists.each_ref().map(|lists| lists.prepare(false)), [false; 3]);
        assert_eq!(lists.each_ref().map(|lists| lists.stay(true)), [true, false, true]);
        assert_eq!(lists.each_ref().map(|lists| lists.stay(false)), [false, false, true], "lists made with the game's build are used as before");
    }

}
