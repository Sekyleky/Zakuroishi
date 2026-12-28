use std::borrow::Cow;
use std::collections::{BTreeMap, HashSet};
use std::io::Read;
use std::os::fd::AsRawFd;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use zakuro_core::services::hid::PadState;

use crate::settings::{Buttons, Dpad, Invert, Key, RightStick, Settings, Speed, Stick};

pub const A: u16 = 305;
pub const B: u16 = 304;
pub const X: u16 = 307;
pub const Y: u16 = 308;
pub const L1: u16 = 310;
pub const R1: u16 = 311;
pub const L2: u16 = 312;
pub const R2: u16 = 313;
pub const SELECT: u16 = 704;
pub const START: u16 = 705;
pub const L3: u16 = 706;
pub const R3: u16 = 707;
pub const FN: u16 = 708;
pub const UP: u16 = 544;
pub const DOWN: u16 = 545;
pub const LEFT: u16 = 546;
pub const RIGHT: u16 = 547;
pub const LEFT_STICK: [u16; 4] = [0x1000, 0x1001, 0x1002, 0x1003];
pub const RIGHT_STICK: [u16; 4] = [0x1004, 0x1005, 0x1006, 0x1007];
pub const BLOW: u16 = 0x1008;

const KEYS: [(Key, u16); 24] = [
    (Key::A, A),
    (Key::B, B),
    (Key::X, X),
    (Key::Y, Y),
    (Key::L, L1),
    (Key::R, R1),
    (Key::L2, L2),
    (Key::R2, R2),
    (Key::L3, L3),
    (Key::R3, R3),
    (Key::Select, SELECT),
    (Key::Start, START),
    (Key::Up, UP),
    (Key::Down, DOWN),
    (Key::Left, LEFT),
    (Key::Right, RIGHT),
    (Key::LeftStickUp, LEFT_STICK[0]),
    (Key::LeftStickDown, LEFT_STICK[1]),
    (Key::LeftStickLeft, LEFT_STICK[2]),
    (Key::LeftStickRight, LEFT_STICK[3]),
    (Key::RightStickUp, RIGHT_STICK[0]),
    (Key::RightStickDown, RIGHT_STICK[1]),
    (Key::RightStickLeft, RIGHT_STICK[2]),
    (Key::RightStickRight, RIGHT_STICK[3]),
];

const NAMES: [(u16, &str, &str); 25] = [
    (A, "A", "A"),
    (B, "B", "B"),
    (X, "X", "X"),
    (Y, "Y", "Y"),
    (L1, "L1", "L1"),
    (R1, "R1", "R1"),
    (L2, "L2", "L2"),
    (R2, "R2", "R2"),
    (L3, "L3", "L3"),
    (R3, "R3", "R3"),
    (SELECT, "Select", "Select"),
    (START, "Start", "Start"),
    (FN, "FN", "FN"),
    (UP, "Up", "D-pad ↑"),
    (DOWN, "Down", "D-pad ↓"),
    (LEFT, "Left", "D-pad ←"),
    (RIGHT, "Right", "D-pad →"),
    (LEFT_STICK[0], "LeftStickUp", "Left stick ↑"),
    (LEFT_STICK[1], "LeftStickDown", "Left stick ↓"),
    (LEFT_STICK[2], "LeftStickLeft", "Left stick ←"),
    (LEFT_STICK[3], "LeftStickRight", "Left stick →"),
    (RIGHT_STICK[0], "RightStickUp", "Right stick ↑"),
    (RIGHT_STICK[1], "RightStickDown", "Right stick ↓"),
    (RIGHT_STICK[2], "RightStickLeft", "Right stick ←"),
    (RIGHT_STICK[3], "RightStickRight", "Right stick →"),
];

pub fn key_code(key: Key) -> Option<u16> {
    KEYS.iter().find(|(named, _)| *named == key).map(|&(_, code)| code)
}

pub fn key_of(code: u16) -> Option<Key> {
    KEYS.iter().find(|&&(_, named)| named == code).map(|&(key, _)| key)
}

pub fn keys() -> impl Iterator<Item = Key> {
    KEYS.iter().map(|&(key, _)| key)
}

pub fn name(code: u16) -> Option<&'static str> {
    NAMES.iter().find(|&&(named, ..)| named == code).map(|&(.., name)| name)
}

pub fn combo_name(combo: &[u16]) -> String {
    combo.iter().map(|&code| name(code).unwrap_or("?")).collect::<Vec<_>>().join("+")
}

pub fn combo_words(combo: &[u16]) -> String {
    combo.iter().filter_map(|&code| NAMES.iter().find(|&&(named, ..)| named == code)).map(|&(_, word, _)| word).collect::<Vec<_>>().join("+")
}

pub fn parse_combo(words: &str) -> Option<Vec<u16>> {
    let combo: Option<Vec<u16>> = words.split('+').map(|word| NAMES.iter().find(|&&(_, named, _)| named.eq_ignore_ascii_case(word.trim())).map(|&(code, ..)| code)).collect();
    combo.filter(|combo| !combo.is_empty())
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Press {
    Button(PadState),
    Circle(f32, f32),
    CStick(f32, f32),
    Touch,
    Blow,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum By {
    Key(u16),
    Face(u16),
    NotCursor(u16),
    Cursor(u16),
    Dpad(u16),
    Nothing,
}

pub(crate) const MAPPED: [(&str, &str, Press, By); 24] = [
    ("A", "3DS A", Press::Button(PadState::A), By::Face(A)),
    ("B", "3DS B", Press::Button(PadState::B), By::Face(B)),
    ("X", "3DS X", Press::Button(PadState::X), By::Face(X)),
    ("Y", "3DS Y", Press::Button(PadState::Y), By::Face(Y)),
    ("L", "3DS L", Press::Button(PadState::L), By::Key(L1)),
    ("R", "3DS R", Press::Button(PadState::R), By::Key(R1)),
    ("Start", "3DS Start", Press::Button(PadState::START), By::Key(START)),
    ("Select", "3DS Select", Press::Button(PadState::SELECT), By::Key(SELECT)),
    ("ZL", "3DS ZL", Press::Button(PadState::ZL), By::NotCursor(L2)),
    ("ZR", "3DS ZR", Press::Button(PadState::ZR), By::NotCursor(R2)),
    ("Up", "D-pad ↑", Press::Button(PadState::UP), By::Dpad(UP)),
    ("Down", "D-pad ↓", Press::Button(PadState::DOWN), By::Dpad(DOWN)),
    ("Left", "D-pad ←", Press::Button(PadState::LEFT), By::Dpad(LEFT)),
    ("Right", "D-pad →", Press::Button(PadState::RIGHT), By::Dpad(RIGHT)),
    ("CircleUp", "Circle pad ↑", Press::Circle(0.0, 1.0), By::Nothing),
    ("CircleDown", "Circle pad ↓", Press::Circle(0.0, -1.0), By::Nothing),
    ("CircleLeft", "Circle pad ←", Press::Circle(-1.0, 0.0), By::Nothing),
    ("CircleRight", "Circle pad →", Press::Circle(1.0, 0.0), By::Nothing),
    ("CStickUp", "C-stick ↑", Press::CStick(0.0, 1.0), By::Nothing),
    ("CStickDown", "C-stick ↓", Press::CStick(0.0, -1.0), By::Nothing),
    ("CStickLeft", "C-stick ←", Press::CStick(-1.0, 0.0), By::Nothing),
    ("CStickRight", "C-stick →", Press::CStick(1.0, 0.0), By::Nothing),
    ("Touch", "Touch", Press::Touch, By::Cursor(R2)),
    ("Blow", "Blow", Press::Blow, By::Nothing),
];

pub fn default_key(index: usize, settings: &Settings, cursor: bool) -> Option<u16> {
    let xbox = settings.buttons == Buttons::Xbox;
    match MAPPED[index].3 {
        By::Key(key) => Some(key),
        By::Face(key) if xbox => Some(match key {
            A => B,
            B => A,
            X => Y,
            _ => X,
        }),
        By::Face(key) => Some(key),
        By::NotCursor(key) => (!cursor).then_some(key),
        By::Cursor(key) => cursor.then_some(key),
        By::Dpad(key) => (settings.dpad == Dpad::Dpad).then_some(key),
        By::Nothing => None,
    }
}

pub fn bound(index: usize, settings: &Settings, game: &BTreeMap<String, Key>, cursor: bool) -> Option<u16> {
    match game.get(MAPPED[index].0).or_else(|| settings.mapping.get(MAPPED[index].0)) {
        Some(&key) => key_code(key),
        None => default_key(index, settings, cursor),
    }
}

pub fn cursor_mode(settings: &Settings) -> bool {
    settings.right_stick == RightStick::Cursor && !touch_controls_up(settings)
}

fn touch_controls_up(settings: &Settings) -> bool {
    settings.touch_controls && !crate::layout::PAD_USED.load(std::sync::atomic::Ordering::Relaxed)
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Role {
    Circle,
    CStick,
    Dpad,
    Touch,
    Off,
}

fn roles(settings: &Settings) -> [Role; 2] {
    let left = match settings.left_stick {
        Stick::CirclePad => Role::Circle,
        Stick::Dpad => Role::Dpad,
        Stick::Touch => Role::Touch,
        Stick::CStick => Role::CStick,
        Stick::Off => Role::Off,
    };
    let right = match settings.right_stick {
        _ if touch_controls_up(settings) => Role::CStick,
        RightStick::Cursor => Role::Touch,
        RightStick::CStick => Role::CStick,
        RightStick::CirclePad => Role::Circle,
        RightStick::Dpad => Role::Dpad,
        RightStick::Off => Role::Off,
    };
    [left, right]
}

pub const STICK: f32 = 1800.0;

#[derive(Default)]
pub struct Pad {
    pub keys: HashSet<u16>,
    pub let_go: HashSet<u16>,
    pub axes: [i32; 8],
    pub fingers: Vec<(i32, f32, f32)>,
    pub lifted: Vec<(i32, f32, f32)>,
    pub pad_used: bool,
    pub osh_pb: bool,
    pub second_touch: Option<(f32, f32)>,
    pub motion: Option<([f32; 3], [f32; 3])>,
}

static SHARED: std::sync::OnceLock<Arc<Mutex<Pad>>> = std::sync::OnceLock::new();

pub static QUIT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn share() -> Arc<Mutex<Pad>> {
    SHARED.get_or_init(Default::default).clone()
}

pub static PAUSED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn shared() -> Option<Arc<Mutex<Pad>>> {
    SHARED.get().cloned()
}

pub fn gamepad() -> Option<(String, String)> {
    pad_among(&std::fs::read_to_string("/proc/bus/input/devices").ok()?)
}

fn pad_among(devices: &str) -> Option<(String, String)> {
    let mut blocks: Vec<&str> = devices.split("\n\n").collect();
    blocks.sort_by_key(|block| (!block.contains("N: Name=\"muOS-Keys\""), block.lines().any(|line| line.starts_with("N: Name=") && (line.contains("Keyboard") || line.contains("Mouse")))));
    blocks.into_iter().find_map(|block| {
        let name = block.lines().find_map(|line| line.strip_prefix("N: Name="))?.trim_matches('"');
        if !name.contains("Gamepad") && !name.contains("Controller") && !name.contains("Joypad") && !name.contains("joypad") && name != "play_joystick" && !h700_pad(name) && !rk3562_pad(name) && !miyoo_pad(name) && name != "muOS-Keys" {
            return None;
        }
        let handlers = block.lines().find_map(|line| line.strip_prefix("H: Handlers="))?;
        let event = handlers.split_whitespace().find(|handler| handler.starts_with("event"))?;
        Some((format!("/dev/input/{event}"), name.to_owned()))
    })
}

pub fn devices() -> String {
    let devices = std::fs::read_to_string("/proc/bus/input/devices").unwrap_or_default();
    let names: Vec<&str> = devices.lines().filter_map(|line| line.strip_prefix("N: Name=")).collect();
    names.join(", ")
}

fn h700_pad(name: &str) -> bool {
    name == "Deeplay-keys" || name == "ANBERNIC-keys" || (name.starts_with("Anbernic RG") && !name.contains("ARC"))
}

fn rk3562_pad(name: &str) -> bool {
    name.trim_matches('"') == "rk3562-joystick"
}

fn miyoo_pad(name: &str) -> bool {
    let name = name.trim_matches('"');
    name.starts_with("MIYOO Player") || name.starts_with("TRIMUI Player")
}

pub fn osh_pb_pad(name: &str) -> bool {
    name == "OpenSimHardware OSH PB Controller"
}

pub fn read_pad(path: String, name: String, pad: Arc<Mutex<Pad>>) {
    let event = path.rsplit('/').next().unwrap_or_default();
    let vendor = std::fs::read_to_string(format!("/sys/class/input/{event}/device/id/vendor")).unwrap_or_default();
    let muos = name == "muOS-Keys" && vendor.trim() == "756d";
    let h700 = h700_pad(&name) || (name == "muOS-Keys" && !muos);
    let rk3566 = name.starts_with("retrogame_joypad");
    let rk3562 = rk3562_pad(&name);
    let miyoo = miyoo_pad(&name);
    RADIAL.store(miyoo, std::sync::atomic::Ordering::Relaxed);
    let keys = std::fs::read_to_string(format!("/sys/class/input/{event}/device/capabilities/key")).unwrap_or_default();
    let osh_pb = osh_pb_pad(&name);
    let usual = rk3566 || !h700 && !rk3562 && !muos && !miyoo && !osh_pb && usual_numbers(&keys);
    pad.lock().unwrap().osh_pb = osh_pb;
    OSH_PB.store(osh_pb, std::sync::atomic::Ordering::Relaxed);
    let analog_triggers = rk3562 && !keys.is_empty() && !has_bit(&keys, R2);
    log::info!(
        "buttons from {name}{}",
        if h700 {
            ", numbered as on Anbernic's H700 handhelds"
        } else if rk3566 {
            ", numbered as on Anbernic's RK3566 handhelds"
        } else if rk3562 {
            ", numbered as on the RK3562 handhelds"
        } else if osh_pb {
            ", numbered as on the RG351P/M OSH PB controller"
        } else if muos {
            ", numbered as on muOS"
        } else if miyoo {
            ", numbered as on the Miyoo Flip and TrimUI's handhelds"
        } else if usual {
            ", numbered the usual way"
        } else {
            ""
        }
    );
    let sticks = if h700 || osh_pb {
        Some([None, None, Some(0), Some(1), Some(3), Some(4)])
    } else if rk3566 {
        Some([Some(0), Some(1), Some(3), None, None, Some(4)])
    } else if rk3562 || muos || miyoo {
        Some([Some(0), Some(1), None, Some(3), Some(4), None])
    } else {
        None
    };
    std::thread::spawn(move || {
        let Ok(mut device) = std::fs::File::open(&path) else {
            log::error!("could not open {path}");
            return;
        };
        let ranges: [Option<(i32, i32)>; 6] = std::array::from_fn(|axis| axis_range(&device, axis));
        log::info!("the pad's axes, least and most: {ranges:?}");
        let mut furthest = [0i32; 4];
        let mut reach = [0.7f32; 4];
        if sticks.is_none() && ranges.iter().flatten().any(|&(least, _)| least >= 0) {
            log::info!("axes from 0 up, taken about their middle: {ranges:?}");
        }
        let triggers = miyoo || analog_triggers && ranges[2].is_some() && ranges[5].is_some() || usual && ranges[3].is_some() && ranges[4].is_some() && [2, 5].iter().all(|&axis| ranges[axis].is_some_and(|(least, _)| least >= 0));
        if triggers && !miyoo {
            log::info!("L2 and R2 from ABS_Z and ABS_RZ too");
        }
        let sticks = if rk3566 && ranges[2].is_none() && ranges[5].is_none() && ranges[3].is_some() && ranges[4].is_some() {
            log::info!("the right stick on ABS_RX and ABS_RY");
            Some([Some(0), Some(1), None, Some(3), Some(4), None])
        } else {
            sticks
        };
        let sticks = if h700 && ranges[2..].iter().any(Option::is_none) && ranges.iter().flatten().count() >= 2 {
            let ordered = sticks_in_order(ranges.map(|range| range.is_some()));
            log::info!("sticks from the axes it has, {ordered:?}");
            Some(ordered)
        } else if rk3566 && ranges[3].is_some() && ranges[4].is_some() {
            log::info!("RK3566 right stick on ABS_RX and ABS_RY");
            Some([Some(0), Some(1), None, Some(3), Some(4), None])
        } else {
            sticks
        };
        let mut event = [0u8; 24];
        while device.read_exact(&mut event).is_ok() {
            let kind = u16::from_ne_bytes([event[16], event[17]]);
            let code = u16::from_ne_bytes([event[18], event[19]]);
            let value = i32::from_ne_bytes([event[20], event[21], event[22], event[23]]);
            let mut pad = pad.lock().unwrap();
            match (kind, sticks) {
                (1, _) => {
                    let code = if h700 {
                        h700_button(code)
                    } else if usual || miyoo {
                        rk3566_button(code)
                    } else if rk3562 {
                        rk3562_button(code)
                    } else if osh_pb {
                        osh_pb_button(code)
                    } else if muos {
                        muos_button(code)
                    } else {
                        code
                    };
                    if value == 0 {
                        pad.keys.remove(&code);
                    } else {
                        pad.keys.insert(code);
                    }
                }
                (3, _) if triggers && matches!(code, 2 | 5) => {
                    let key = if code == 2 { L2 } else { R2 };
                    let half = match ranges[code as usize] {
                        Some((least, most)) => least + (most - least) / 2,
                        None => 127,
                    };
                    if value > half {
                        pad.keys.insert(key);
                    } else {
                        pad.keys.remove(&key);
                    }
                }
                (3, _) if (h700 || muos || usual || miyoo || osh_pb) && matches!(code, 16 | 17) => {
                    set_hat_dpad(&mut pad.keys, code, value);
                }
                (3, Some(sticks)) => {
                    let mapped = if osh_pb {
                        osh_pb_axis(code)
                    } else {
                        sticks.get(code as usize).copied().flatten().map(|axis| (axis, false))
                    };
                    if let Some((axis, inverted)) = mapped {
                        let value = match ranges[code as usize] {
                            Some((least, most)) => ((2 * value - least - most) as f32 / (most - least) as f32 * STICK) as i32,
                            None => value,
                        };
                        pad.axes[axis] = if inverted { value.saturating_neg() } else { value };
                        if axis < 2 {
                            let side = axis * 2 + usize::from(pad.axes[axis] > 0);
                            if pad.axes[axis].abs() >= furthest[side] + STICK as i32 / 8 {
                                furthest[side] = pad.axes[axis].abs();
                                log::info!("left stick {} as far as {:.0}%", ["left", "right", "up", "down"][side], pad.axes[axis].abs() as f32 / STICK * 100.0);
                            }
                            if !miyoo {
                                pad.axes[axis] = (reached(&mut reach, axis, pad.axes[axis] as f32 / STICK) * STICK) as i32;
                            }
                        }
                    }
                }
                (3, None) if (code as usize) < pad.axes.len() => {
                    pad.axes[code as usize] = match ranges.get(code as usize).copied().flatten() {
                        Some((least, most)) if least >= 0 => {
                            let along = (2 * value - least - most) as f32 / (most - least) as f32;
                            (if code < 2 { reached(&mut reach, code as usize, along) } else { along } * STICK) as i32
                        }
                        _ => value,
                    }
                }
                _ => {}
            }
        }
    });
}

pub fn touchscreens() -> Vec<(String, bool)> {
    let devices = std::fs::read_to_string("/proc/bus/input/devices").unwrap_or_default();
    let bottom = std::env::var("ZAKURO_TOUCH_BOTTOM").or_else(|_| std::env::var("BANANA_TOUCH")).unwrap_or_else(|_| "fe5e0000.i2c".into());
    devices
        .split("\n\n")
        .filter_map(|block| {
            let axes = block.lines().find_map(|line| line.strip_prefix("B: ABS="))?;
            if !has_bit(axes, MT_X) {
                return None;
            }
            let handlers = block.lines().find_map(|line| line.strip_prefix("H: Handlers="))?;
            let event = handlers.split_whitespace().find(|handler| handler.starts_with("event"))?;
            let place = std::fs::canonicalize(format!("/sys/class/input/{event}/device")).unwrap_or_default();
            Some((format!("/dev/input/{event}"), place.to_string_lossy().contains(&bottom)))
        })
        .collect()
}

const MT_SLOT: u16 = 0x2f;
const MT_X: u16 = 0x35;
const MT_Y: u16 = 0x36;
const MT_TRACKING_ID: u16 = 0x39;

fn usual_numbers(keys: &str) -> bool {
    has_bit(keys, 314) && !has_bit(keys, SELECT)
}

fn has_bit(mask: &str, bit: u16) -> bool {
    let bits = 8 * std::mem::size_of::<libc::c_long>();
    let words: Vec<&str> = mask.split_whitespace().rev().collect();
    words.get(bit as usize / bits).and_then(|word| u64::from_str_radix(word, 16).ok()).is_some_and(|word| word >> (bit as usize % bits) & 1 == 1)
}

pub fn read_touch(path: String, bottom: bool, pad: Arc<Mutex<Pad>>) {
    log::info!("touch from {path}{}", if bottom { ", the bottom panel's" } else { "" });
    let flip = std::env::var("ZAKURO_TOUCH_FLIP").unwrap_or_default();
    let (flip_x, flip_y) = (flip.contains('x'), flip.contains('y'));
    std::thread::spawn(move || {
        let Ok(mut device) = std::fs::File::open(&path) else {
            log::error!("could not open {path}");
            return;
        };
        let ranges = [axis_range(&device, MT_X as usize), axis_range(&device, MT_Y as usize)];
        let mut down = [false; 10];
        let mut at = [(0i32, 0i32); 10];
        let mut was = [false; 10];
        let mut slot = 0;
        let base = if bottom { 100 } else { 0 };
        let mut event = [0u8; 24];
        while device.read_exact(&mut event).is_ok() {
            let kind = u16::from_ne_bytes([event[16], event[17]]);
            let code = u16::from_ne_bytes([event[18], event[19]]);
            let value = i32::from_ne_bytes([event[20], event[21], event[22], event[23]]);
            match (kind, code) {
                (3, MT_SLOT) => slot = (value.max(0) as usize).min(down.len() - 1),
                (3, MT_TRACKING_ID) => down[slot] = value >= 0,
                (3, MT_X) => at[slot].0 = value,
                (3, MT_Y) => at[slot].1 = value,
                (0, 0) => {
                    let (width, height) = zakuro_gpu::layout_size();
                    let (top, tall) = match (zakuro_gpu::stacked(), bottom) {
                        (true, true) => (height / 2, height / 2),
                        (true, false) => (0, height / 2),
                        (false, _) => (0, height),
                    };
                    let along = |value: i32, range: Option<(i32, i32)>, size: u32, flip: bool| {
                        let (least, most) = range.unwrap_or((0, size as i32 - 1));
                        let part = ((value - least) as f32 / (most - least + 1) as f32).clamp(0.0, 1.0);
                        (if flip { 1.0 - part } else { part }) * size as f32
                    };
                    let place = |(x, y): (i32, i32)| (along(x, ranges[0], width, flip_x), top as f32 + along(y, ranges[1], tall, flip_y));
                    let mut pad = pad.lock().unwrap();
                    pad.fingers.retain(|&(id, ..)| !(base..base + 100).contains(&id));
                    for finger in 0..down.len() {
                        let (x, y) = place(at[finger]);
                        let id = base + finger as i32;
                        if down[finger] {
                            pad.fingers.push((id, x, y));
                        } else if was[finger] {
                            pad.lifted.push((id, x, y));
                        }
                    }
                    was = down;
                }
                _ => {}
            }
        }
    });
}

fn set_hat_dpad(keys: &mut HashSet<u16>, code: u16, value: i32) {
    let (less, more) = if code == 16 { (LEFT, RIGHT) } else { (UP, DOWN) };
    keys.remove(&less);
    keys.remove(&more);
    if value != 0 {
        keys.insert(if value < 0 { less } else { more });
    }
}

fn h700_button(code: u16) -> u16 {
    match code {
        304 => A,
        305 => B,
        306 => Y,
        308 => L1,
        309 => R1,
        310 => SELECT,
        311 => START,
        312 => FN,
        313 => L3,
        314 => L2,
        315 => R2,
        316 => R3,
        other => other,
    }
}

fn osh_pb_button(code: u16) -> u16 {
    match code {
        304 => A,
        305 => B,
        306 => X,
        307 => Y,
        308 => L1,
        309 => R1,
        310 => START,
        311 => SELECT,
        312 => L3,
        313 => R3,
        314 => L2,
        315 => R2,
        other => other,
    }
}

fn osh_pb_axis(code: u16) -> Option<(usize, bool)> {
    match code {
        2 => Some((0, true)),
        3 => Some((1, true)),
        4 => Some((3, false)),
        5 => Some((4, false)),
        _ => None,
    }
}

fn rk3566_button(code: u16) -> u16 {
    match code {
        314 => SELECT,
        315 => START,
        316 => FN,
        317 => L3,
        318 => R3,
        other => other,
    }
}

fn rk3562_button(code: u16) -> u16 {
    match code {
        314 => SELECT,
        315 => START,
        316 => FN,
        317 => L3,
        318 => R3,
        704 => FN,
        other => other,
    }
}

fn muos_button(code: u16) -> u16 {
    match code {
        304 => A,
        305 => B,
        314 => SELECT,
        315 => START,
        316 => FN,
        317 => L3,
        318 => R3,
        other => other,
    }
}

fn sticks_in_order(has: [bool; 6]) -> [Option<usize>; 6] {
    let mut sticks = [None; 6];
    let mut targets = [0, 1, 3, 4].into_iter();
    for axis in (0..6).filter(|&axis| has[axis]) {
        sticks[axis] = targets.next();
    }
    sticks
}

fn axis_range(device: &std::fs::File, axis: usize) -> Option<(i32, i32)> {
    let mut info = [0i32; 6];
    let read = unsafe { libc::ioctl(device.as_raw_fd(), (0x8018_4540 + axis) as _, info.as_mut_ptr()) };
    (read >= 0 && info[2] > info[1]).then_some((info[1], info[2]))
}

pub fn parse_keys(spec: &str) -> Vec<(u64, HashSet<u16>)> {
    let code = |name: &str| match name {
        "A" => Some(A),
        "B" => Some(B),
        "X" => Some(X),
        "Y" => Some(Y),
        "L1" => Some(L1),
        "R1" => Some(R1),
        "L2" => Some(L2),
        "R2" => Some(R2),
        "L3" => Some(L3),
        "R3" => Some(R3),
        "SELECT" => Some(SELECT),
        "START" => Some(START),
        "FN" => Some(FN),
        "UP" => Some(UP),
        "DOWN" => Some(DOWN),
        "LEFT" => Some(LEFT),
        "RIGHT" => Some(RIGHT),
        _ => None,
    };
    spec.split(',')
        .filter_map(|entry| {
            let (tick, keys) = entry.trim().split_once(':')?;
            Some((tick.parse().ok()?, keys.split('+').filter_map(|name| code(name.trim())).collect()))
        })
        .collect()
}

pub fn to_3ds([x, y, z]: [f32; 3], rotation: u8, portrait: bool) -> [f32; 3] {
    let (across, up) = match rotation % 4 {
        0 => (x, y),
        1 => (y, -x),
        2 => (-x, -y),
        _ => (-y, x),
    };
    if portrait { [-across, z, up] } else { [across, z, -up] }
}

fn reached(reach: &mut [f32; 4], axis: usize, along: f32) -> f32 {
    let side = axis * 2 + usize::from(along > 0.0);
    reach[side] = reach[side].max(along.abs());
    along / reach[side]
}

fn along(value: i32, dead: i32) -> f32 {
    if value.abs() < dead { 0.0 } else { (value as f32 / STICK).clamp(-1.0, 1.0) }
}

fn axes_of(axes: &[i32; 8], settings: &Settings, which: usize) -> ((i32, i32), i32) {
    let (x, y, invert, dead) = if which == 0 { (axes[0], axes[1], settings.left_invert, settings.left_dead_zone) } else { (axes[3], axes[4], settings.right_invert, settings.right_dead_zone) };
    let turned = |value: i32, turn: bool| if turn { value.saturating_neg() } else { value };
    ((turned(x, matches!(invert, Invert::X | Invert::Both)), turned(y, matches!(invert, Invert::Y | Invert::Both))), dead.min(90) as i32 * STICK as i32 / 100)
}

pub fn position(axes: &[i32; 8], settings: &Settings, which: usize) -> (f32, f32) {
    let ((x, y), dead) = axes_of(axes, settings, which);
    (along(x, dead), along(y, dead))
}

pub fn stick_keys(keys: &mut HashSet<u16>, held: &HashSet<u16>, axes: &[i32; 8], settings: &Settings) {
    for (which, codes) in [LEFT_STICK, RIGHT_STICK].into_iter().enumerate() {
        let (x, y) = position(axes, settings, which);
        for (code, along) in codes.into_iter().zip([-y, y, -x, x]) {
            if along > 0.5 || along > 0.4 && held.contains(&code) {
                keys.insert(code);
            }
        }
    }
}

const REACH: f32 = 0.78;

const HOLD_FRAMES: u8 = 8;

const HOLD_FLOOR: f32 = 0.6;

static HELD: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

static RADIAL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn circle(x: i32, y: i32, dead: i32) -> (f32, f32) {
    use std::sync::atomic::Ordering::Relaxed;
    let (x, y) = (x as f32 / STICK, y as f32 / STICK);
    let length = (x * x + y * y).sqrt();
    if length < dead.max(1) as f32 / STICK {
        HELD.store(0, Relaxed);
        return (0.0, 0.0);
    }
    let mut reached = length / REACH;
    if reached >= 1.0 {
        HELD.store(HOLD_FRAMES, Relaxed);
    } else if length >= HOLD_FLOOR && HELD.load(Relaxed) > 0 {
        HELD.fetch_sub(1, Relaxed);
        reached = 1.0;
    } else {
        HELD.store(0, Relaxed);
    }
    let scale = reached.min(1.0) / length;
    (x * scale, y * scale)
}

fn held_inputs<'a>(keys: &'a HashSet<u16>, settings: &'a Settings, mapping: &'a BTreeMap<String, Key>) -> impl Iterator<Item = Press> + 'a {
    let cursor = cursor_mode(settings);
    (0..MAPPED.len()).filter(move |&index| bound(index, settings, mapping, cursor).is_some_and(|key| keys.contains(&key))).map(|index| MAPPED[index].2)
}

pub fn controls(keys: &HashSet<u16>, axes: &[i32; 8], settings: &Settings, mapping: &BTreeMap<String, Key>) -> (PadState, f32, f32) {
    let mut buttons = PadState::empty();
    let mut pushed = (0.0, 0.0);
    for press in held_inputs(keys, settings, mapping) {
        match press {
            Press::Button(button) => buttons |= button,
            Press::Circle(x, y) => pushed = (pushed.0 + x, pushed.1 + y),
            Press::CStick(..) | Press::Touch | Press::Blow => {}
        }
    }
    let mut circled = (0.0, 0.0);
    for (which, role) in roles(settings).into_iter().enumerate() {
        match role {
            Role::Circle => {
                let (x, y) = if which == 0 && RADIAL.load(std::sync::atomic::Ordering::Relaxed) {
                    let ((x, y), dead) = axes_of(axes, settings, 0);
                    circle(x, y, dead)
                } else {
                    position(axes, settings, which)
                };
                circled = (circled.0 + x, circled.1 - y);
            }
            Role::Dpad => {
                let (x, y) = position(axes, settings, which);
                for (pushed, button) in [(x < -0.5, PadState::LEFT), (x > 0.5, PadState::RIGHT), (y < -0.5, PadState::UP), (y > 0.5, PadState::DOWN)] {
                    if pushed {
                        buttons |= button;
                    }
                }
            }
            Role::CStick | Role::Touch | Role::Off => {}
        }
    }
    let (x, y) = match dpad(keys) {
        _ if pushed != (0.0, 0.0) => pushed,
        (across, down) if settings.dpad == Dpad::CirclePad && (across, down) != (0.0, 0.0) => (across, -down),
        _ => circled,
    };
    (buttons, x.clamp(-1.0, 1.0), y.clamp(-1.0, 1.0))
}

pub fn c_stick(keys: &HashSet<u16>, axes: &[i32; 8], settings: &Settings, mapping: &BTreeMap<String, Key>) -> (f32, f32) {
    let mut pushed = (0.0, 0.0);
    for press in held_inputs(keys, settings, mapping) {
        if let Press::CStick(x, y) = press {
            pushed = (pushed.0 + x, pushed.1 + y);
        }
    }
    if pushed == (0.0, 0.0) {
        for (which, role) in roles(settings).into_iter().enumerate() {
            if role == Role::CStick {
                let (x, y) = position(axes, settings, which);
                pushed = (pushed.0 + x, pushed.1 - y);
            }
        }
    }
    (pushed.0.clamp(-1.0, 1.0), pushed.1.clamp(-1.0, 1.0))
}

pub fn touching(keys: &HashSet<u16>, settings: &Settings, mapping: &BTreeMap<String, Key>) -> bool {
    held_inputs(keys, settings, mapping).any(|press| press == Press::Touch)
}

pub fn blowing(keys: &HashSet<u16>, settings: &Settings, mapping: &BTreeMap<String, Key>) -> bool {
    keys.contains(&BLOW) || held_inputs(keys, settings, mapping).any(|press| press == Press::Blow)
}

pub fn cursor_move(keys: &HashSet<u16>, axes: &[i32; 8], settings: &Settings) -> (f32, f32) {
    if cursor_mode(settings) && keys.contains(&L2) {
        return (0.0, 0.0);
    }
    let (mut across, mut down) = if settings.dpad == Dpad::Touch { dpad(keys) } else { (0.0, 0.0) };
    for (which, role) in roles(settings).into_iter().enumerate() {
        if role == Role::Touch {
            let (x, y) = position(axes, settings, which);
            (across, down) = (across + x, down + y);
        }
    }
    (across.clamp(-1.0, 1.0), down.clamp(-1.0, 1.0))
}

pub fn tilt(keys: &HashSet<u16>, axes: &[i32; 8], settings: &Settings) -> (f32, f32) {
    if !cursor_mode(settings) || !keys.contains(&L2) {
        return (0.0, 0.0);
    }
    reverse_tilt(position(axes, settings, 1), settings)
}

pub fn reverse_tilt((x, y): (f32, f32), settings: &Settings) -> (f32, f32) {
    let reversed = |reverse: bool| if reverse { -1.0 } else { 1.0 };
    (x * reversed(settings.reverse_tilt_x), y * reversed(settings.reverse_tilt_y))
}

pub fn dpad(keys: &HashSet<u16>) -> (f32, f32) {
    let axis = |less: u16, more: u16| keys.contains(&more) as i32 as f32 - keys.contains(&less) as i32 as f32;
    (axis(LEFT, RIGHT), axis(UP, DOWN))
}

pub fn cursor_step(speed: Speed) -> f32 {
    match speed {
        Speed::Slow => 2.0,
        Speed::Normal => 4.0,
        Speed::Fast => 7.0,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shortcut {
    Menu,
    Quit,
    Swap,
    OneScreen,
    Layout,
    Dpad,
    RightStick,
    Fps,
    FastForward,
}

impl Shortcut {
    pub const ALL: [Shortcut; 9] = [Shortcut::Menu, Shortcut::Quit, Shortcut::Swap, Shortcut::OneScreen, Shortcut::Layout, Shortcut::Dpad, Shortcut::RightStick, Shortcut::Fps, Shortcut::FastForward];

    pub fn name(self) -> &'static str {
        match self {
            Shortcut::Menu => "Menu",
            Shortcut::Quit => "Quit",
            Shortcut::Swap => "Swap",
            Shortcut::OneScreen => "OneScreen",
            Shortcut::Layout => "Layout",
            Shortcut::Dpad => "Dpad",
            Shortcut::RightStick => "RightStick",
            Shortcut::Fps => "Fps",
            Shortcut::FastForward => "FastForward",
        }
    }

    pub fn defaults(self, osh: bool) -> Vec<Vec<u16>> {
        match self {
            Shortcut::Menu => vec![vec![FN], vec![L3, R2]],
            Shortcut::Quit if osh => vec![vec![FN, START], vec![L3, START], vec![SELECT, START]],
            Shortcut::Quit => vec![vec![FN, START], vec![L3, START]],
            Shortcut::Swap => vec![vec![FN, L1], vec![L3, L1], vec![L2]],
            Shortcut::OneScreen => vec![vec![FN, R1], vec![L3, R1]],
            Shortcut::Dpad => vec![vec![FN, SELECT], vec![L3, SELECT]],
            Shortcut::RightStick => vec![vec![R3]],
            Shortcut::Layout | Shortcut::Fps | Shortcut::FastForward => Vec::new(),
        }
    }
}

pub fn exit_combo(keys: &HashSet<u16>, start_pressed: bool, osh: bool) -> bool {
    start_pressed && Shortcut::Quit.defaults(osh).iter().any(|combo| combo.ends_with(&[START]) && combo[..combo.len() - 1].iter().all(|key| keys.contains(key)))
}

pub static OSH_PB: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn osh_pb() -> bool {
    OSH_PB.load(std::sync::atomic::Ordering::Relaxed)
}

pub fn combos(settings: &Settings, shortcut: Shortcut, osh: bool) -> Vec<Vec<u16>> {
    let single = |combos: Vec<Vec<u16>>| combos.into_iter().filter(|combo| combo.len() == 1).collect::<Vec<_>>();
    if let Some(words) = settings.shortcuts.get(shortcut.name()) {
        let set = single(words.iter().filter_map(|words| parse_combo(words)).collect());
        if !set.is_empty() || words.is_empty() && shortcut != Shortcut::Menu {
            return set;
        }
    }
    single(shortcut.defaults(osh))
}

pub fn set_shortcut(settings: &mut Settings, shortcut: Shortcut, combo: &[u16], osh: bool) -> Result<(), &'static str> {
    if combo.len() != 1 {
        return Err("Button combinations are off. Use one button.");
    }
    let same = |other: &Vec<u16>| other.len() == combo.len() && other.iter().all(|key| combo.contains(key));
    for other in Shortcut::ALL.into_iter().filter(|&other| other != shortcut) {
        let mut theirs = combos(settings, other, osh);
        if theirs.iter().any(same) {
            if other == Shortcut::Menu {
                return Err("Those buttons open the menu.");
            }
            theirs.retain(|other| !same(other));
            settings.shortcuts.insert(other.name().into(), theirs.iter().map(|combo| combo_words(combo)).collect());
        }
    }
    settings.shortcuts.insert(shortcut.name().into(), vec![combo_words(combo)]);
    Ok(())
}

pub fn clear_shortcut(settings: &mut Settings, shortcut: Shortcut) {
    if shortcut == Shortcut::Menu || settings.shortcuts.get(shortcut.name()).is_some_and(Vec::is_empty) {
        settings.shortcuts.remove(shortcut.name());
    } else {
        settings.shortcuts.insert(shortcut.name().into(), Vec::new());
    }
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Combos(Vec<(Shortcut, Vec<u16>)>);

impl Combos {
    pub fn of(settings: &Settings, osh: bool) -> Combos {
        Combos(Shortcut::ALL.into_iter().flat_map(|shortcut| combos(settings, shortcut, osh).into_iter().map(move |combo| (shortcut, combo))).collect())
    }
}

const TAP: Duration = Duration::from_millis(300);
const TOGETHER: Duration = Duration::from_millis(150);

#[derive(Default)]
pub struct Hotkeys {
    last: HashSet<u16>,
    down: Vec<(u16, Instant, bool)>,
    kept: HashSet<u16>,
    holding: bool,
}

impl Hotkeys {
    pub fn update(&mut self, keys: &HashSet<u16>, now: Instant, combos: &Combos, settings: &Settings, mapping: &BTreeMap<String, Key>, tilting: bool) -> Vec<Shortcut> {
        let cursor = cursor_mode(settings);
        let taken = |key: u16| (0..MAPPED.len()).any(|index| bound(index, settings, mapping, cursor) == Some(key));
        let modifier = |key: u16| (key == FN || key == L3) && !taken(key) && combos.0.iter().any(|(_, combo)| combo[..combo.len().saturating_sub(1)].contains(&key));
        let on_tap = |key: u16| key == FN || cursor && key == L2 || combos.0.iter().any(|(_, combo)| combo[..combo.len().saturating_sub(1)].contains(&key));
        let pressed: Vec<u16> = keys.iter().copied().filter(|key| !self.last.contains(key)).collect();
        let mut tapped = Vec::new();
        self.down.retain(|&(key, since, alone)| {
            let held = keys.contains(&key);
            if !held && alone {
                tapped.push((key, now - since));
            }
            held
        });
        let modified = self.down.iter().any(|&(key, ..)| modifier(key));
        if !pressed.is_empty() || tilting {
            for down in &mut self.down {
                down.2 = false;
            }
        }
        for &key in &pressed {
            self.down.push((key, now, pressed.len() == 1 && !modified && !tilting));
        }
        self.kept.retain(|key| keys.contains(key));
        let mut fired = Vec::new();
        let fire = |shortcut: Shortcut, fired: &mut Vec<Shortcut>| {
            if !fired.contains(&shortcut) {
                fired.push(shortcut);
            }
        };
        for (key, held_for) in tapped {
            if key == FN {
                fire(Shortcut::Menu, &mut fired);
            }
            for (shortcut, combo) in &combos.0 {
                if combo == &[key] && key != FN && on_tap(key) && held_for <= TAP && (*shortcut == Shortcut::Menu || !taken(key)) {
                    fire(*shortcut, &mut fired);
                }
            }
        }
        for (shortcut, combo) in &combos.0 {
            let goes = match combo.as_slice() {
                &[key] => key != FN && pressed.contains(&key) && !on_tap(key) && !modified && (*shortcut == Shortcut::Menu || !taken(key)),
                [.., last] => {
                    let since: Option<Vec<Instant>> = combo.iter().map(|key| self.down.iter().find(|down| down.0 == *key).map(|down| down.1)).collect();
                    let together = since.is_some_and(|since| since.iter().max().zip(since.iter().min()).is_some_and(|(newest, oldest)| *newest - *oldest <= TOGETHER));
                    combo.iter().all(|key| keys.contains(key)) && !combo.iter().all(|key| self.last.contains(key)) && (pressed.contains(last) || together)
                }
                [] => false,
            };
            if goes {
                fire(*shortcut, &mut fired);
                self.kept.extend(combo.iter().copied());
            }
        }
        self.holding = keys.iter().any(|&key| modifier(key));
        if !pressed.is_empty() || self.last.len() != keys.len() {
            self.last = keys.clone();
        }
        fired
    }

    pub fn idle(&mut self, keys: &HashSet<u16>) {
        self.down.clear();
        self.last = keys.clone();
        self.kept.retain(|key| keys.contains(key));
    }

    pub fn for_game<'a>(&self, keys: &'a HashSet<u16>) -> Cow<'a, HashSet<u16>> {
        if self.holding {
            Cow::Owned(HashSet::new())
        } else if self.kept.is_empty() {
            Cow::Borrowed(keys)
        } else {
            Cow::Owned(keys.difference(&self.kept).copied().collect())
        }
    }

    pub fn holding(&self) -> bool {
        self.holding
    }
}

#[cfg(test)]
mod tests {
    use super::{exit_combo, osh_pb_axis, osh_pb_button, osh_pb_pad, pad_among, reached, set_hat_dpad, sticks_in_order, A, B, DOWN, FN, L1, L2, L3, LEFT, RIGHT, R1, R2, R3, SELECT, START, UP, X, Y};
    use std::collections::HashSet;

    #[test]
    fn a_trimui_pad_is_found_under_spruceos() {
        let devices = ["sunxi-keyboard", "pwm-vibrator", "axp2202-pek", "audiocodec Headphones", "TRIMUI Player1", "Microsoft X-Box 360 pad"]
            .iter()
            .enumerate()
            .map(|(i, name)| format!("I: Bus=0019 Vendor=0001 Product=0001 Version=0100\nN: Name=\"{name}\"\nH: Handlers=event{i}\n"))
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(pad_among(&devices), Some(("/dev/input/event4".to_owned(), "TRIMUI Player1".to_owned())));
    }

    #[test]
    fn an_r36s_clones_play_joystick_is_found() {
        let devices = ["rk805 pwrkey", "headset-keys", "rockchip-rk817 Headset", "adc-keys", "play_joystick", "zed_keyboard"]
            .iter()
            .enumerate()
            .map(|(i, name)| format!("I: Bus=0019 Vendor=0001 Product=0001 Version=0100\nN: Name=\"{name}\"\nH: Handlers=event{i}\n"))
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(pad_among(&devices), Some(("/dev/input/event4".to_owned(), "play_joystick".to_owned())));
    }

    #[test]
    fn the_osh_pb_pad_wins_over_its_keyboard_and_mouse_halves() {
        let devices = ["rk805 pwrkey", "OpenSimHardware OSH PB Controller Keyboard", "OpenSimHardware OSH PB Controller Mouse", "OpenSimHardware OSH PB Controller", "adc-keys"]
            .iter()
            .enumerate()
            .map(|(i, name)| format!("I: Bus=0003 Vendor=1209 Product=3100 Version=0111\nN: Name=\"{name}\"\nH: Handlers=event{i}\n"))
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(pad_among(&devices), Some(("/dev/input/event3".to_owned(), "OpenSimHardware OSH PB Controller".to_owned())));
    }

    #[test]
    fn exit_combo_keeps_existing_shortcuts_and_adds_osh_pb_select() {
        assert!(exit_combo(&HashSet::from([FN]), true, false));
        assert!(exit_combo(&HashSet::from([L3]), true, false));
        assert!(exit_combo(&HashSet::from([SELECT]), true, true));
        assert!(!exit_combo(&HashSet::from([SELECT]), true, false));
        assert!(!exit_combo(&HashSet::from([SELECT]), false, true));
    }

    #[test]
    fn osh_pb_buttons_match_the_r36s_codes() {
        assert_eq!(
            [304, 305, 306, 307, 308, 309, 310, 311, 312, 313, 314, 315].map(osh_pb_button),
            [A, B, X, Y, L1, R1, START, SELECT, L3, R3, L2, R2]
        );
        assert_eq!(osh_pb_button(316), 316);
    }

    #[test]
    fn osh_pb_axes_match_the_r36s_axes_and_inversion() {
        assert_eq!(osh_pb_axis(2), Some((0, true)));
        assert_eq!(osh_pb_axis(3), Some((1, true)));
        assert_eq!(osh_pb_axis(4), Some((3, false)));
        assert_eq!(osh_pb_axis(5), Some((4, false)));
        assert_eq!(osh_pb_axis(0), None);
    }

    #[test]
    fn recognizes_the_osh_pb_device_name() {
        assert!(osh_pb_pad("OpenSimHardware OSH PB Controller"));
        assert!(!osh_pb_pad("retrogame_joypad"));
    }

    #[test]
    fn hat_dpad_axes_update_and_release_directions() {
        let mut keys = HashSet::new();
        set_hat_dpad(&mut keys, 16, -1);
        assert!(keys.contains(&LEFT));
        set_hat_dpad(&mut keys, 16, 1);
        assert!(!keys.contains(&LEFT));
        assert!(keys.contains(&RIGHT));
        set_hat_dpad(&mut keys, 17, -1);
        assert!(keys.contains(&UP));
        set_hat_dpad(&mut keys, 17, 0);
        assert!(!keys.contains(&UP));
        assert!(!keys.contains(&DOWN));
        assert!(keys.contains(&RIGHT));
    }

    #[test]
    fn sensors_turn_to_the_3ds_axes() {
        use super::to_3ds;
        for rotation in 0..4 {
            assert_eq!(to_3ds([0.0, 0.0, 9.8], rotation, rotation % 2 == 0)[1], 9.8);
        }
        assert_eq!(to_3ds([0.0, 9.8, 0.0], 0, false), [0.0, 0.0, -9.8]);
        assert_eq!(to_3ds([-9.8, 0.0, 0.0], 1, false), [0.0, 0.0, -9.8]);
        assert_eq!(to_3ds([9.8, 0.0, 0.0], 3, false), [0.0, 0.0, -9.8]);
        assert_eq!(to_3ds([1.0, 2.0, 3.0], 0, true), [-1.0, 3.0, 2.0]);
    }

    #[test]
    fn a_stick_short_one_way_reaches_a_full_push_there() {
        let mut reach = [0.7f32; 4];
        assert!((reached(&mut reach, 0, -0.35) + 0.5).abs() < 1e-6);
        assert_eq!(reached(&mut reach, 0, -0.84), -1.0);
        assert!((reached(&mut reach, 0, -0.42) + 0.5).abs() < 1e-6);
        assert_eq!(reached(&mut reach, 0, 1.0), 1.0);
        assert_eq!(reached(&mut reach, 1, 0.0), 0.0);
        assert_eq!(reach, [0.84, 1.0, 0.7, 0.7]);
    }

    #[test]
    fn sticks_follow_the_axes_a_pad_has() {
        assert_eq!(sticks_in_order([false, false, true, true, true, true]), [None, None, Some(0), Some(1), Some(3), Some(4)]);
        assert_eq!(sticks_in_order([false, true, true, false, true, true]), [None, Some(0), Some(1), None, Some(3), Some(4)]);
        assert_eq!(sticks_in_order([false, false, false, true, true, false]), [None, None, None, Some(0), Some(1), None]);
    }

    #[test]
    fn pads_numbering_select_the_usual_way_are_told_apart() {
        let mask = |bits: &[u16]| {
            let mut words = [0u64; 12];
            for &bit in bits {
                words[bit as usize / 64] |= 1 << (bit % 64);
            }
            words.iter().rev().map(|word| format!("{word:x}")).collect::<Vec<_>>().join(" ")
        };
        assert!(super::usual_numbers(&mask(&[304, 305, 314, 315, 316, 544])));
        assert!(!super::usual_numbers(&mask(&[304, 305, 314, 704, 705])));
        assert!(!super::usual_numbers(&mask(&[304, 305, 704, 705])));
    }

    #[test]
    fn touch_screens_are_told_by_their_axes() {
        assert!(super::has_bit("260800000000003", super::MT_X));
        assert!(!super::has_bit("3003b", super::MT_X));
    }

    #[test]
    fn a_games_mapping_moves_its_buttons() {
        use crate::settings::{Buttons, Key, Settings};
        use zakuro_core::services::hid::PadState;
        let settings = Settings { buttons: Buttons::Xbox, ..Settings::default() };
        let mapping = std::collections::BTreeMap::from([("A".to_owned(), Key::Y), ("Start".to_owned(), Key::Off)]);
        let pressed = |keys: &[u16]| super::controls(&keys.iter().copied().collect(), &[0; 8], &settings, &mapping).0;
        assert_eq!(pressed(&[Y]), PadState::A | PadState::X);
        assert_eq!(pressed(&[START]), PadState::empty());
        assert_eq!(pressed(&[A]), PadState::B);
    }

    #[test]
    fn the_dpad_moves_the_circle_pad_with_the_stick_elsewhere() {
        use crate::settings::{Dpad, Settings, Stick};
        use zakuro_core::services::hid::PadState;
        for left_stick in [Stick::CirclePad, Stick::Dpad, Stick::Touch] {
            let settings = Settings { dpad: Dpad::CirclePad, left_stick, ..Settings::default() };
            let (buttons, x, y) = super::controls(&[RIGHT, UP].into_iter().collect(), &[0; 8], &settings, &Default::default());
            assert_eq!((buttons, x, y), (PadState::empty(), 1.0, 1.0), "{left_stick:?}");
        }
    }

    fn shortcuts_over(settings: &crate::settings::Settings, mapping: &std::collections::BTreeMap<String, crate::settings::Key>, steps: &[(u64, &[u16])]) -> Vec<Vec<super::Shortcut>> {
        let (mut hotkeys, combos, start) = (super::Hotkeys::default(), super::Combos::of(settings, false), std::time::Instant::now());
        steps.iter().map(|&(at, keys)| hotkeys.update(&keys.iter().copied().collect(), start + std::time::Duration::from_millis(at), &combos, settings, mapping, false)).collect()
    }

    #[test]
    fn the_hotkeys_there_were_stay() {
        use super::Shortcut::*;
        use crate::settings::{RightStick, Settings};
        let settings = Settings::default();
        let none = Default::default();
        let fired = |steps: &[(u64, &[u16])]| shortcuts_over(&settings, &none, steps).concat();
        assert_eq!(fired(&[(0, &[FN]), (2000, &[])]), [Menu]);
        assert_eq!(fired(&[(0, &[FN]), (10, &[FN, A]), (20, &[])]), []);
        assert_eq!(fired(&[(0, &[R3])]), [RightStick]);
        assert_eq!(fired(&[(0, &[L2]), (200, &[])]), [Swap]);
        assert_eq!(fired(&[(0, &[L2]), (400, &[])]), []);
        let (mut hotkeys, combos, start) = (super::Hotkeys::default(), super::Combos::of(&settings, false), std::time::Instant::now());
        let keys = |held: &[u16]| held.iter().copied().collect();
        hotkeys.update(&keys(&[L2]), start, &combos, &settings, &none, false);
        hotkeys.update(&keys(&[L2]), start + std::time::Duration::from_millis(50), &combos, &settings, &none, true);
        assert_eq!(hotkeys.update(&keys(&[]), start + std::time::Duration::from_millis(100), &combos, &settings, &none, false), []);
        let settings = Settings { right_stick: RightStick::CStick, ..Settings::default() };
        assert_eq!(shortcuts_over(&settings, &none, &[(0, &[L2]), (100, &[])]).concat(), []);
    }

    #[test]
    fn a_stored_combination_does_nothing_and_takes_no_action_away() {
        use super::Shortcut::*;
        use crate::settings::Settings;
        let none = Default::default();
        let mut settings = Settings::default();
        settings.shortcuts.insert("Swap".into(), vec!["Select+R1".into()]);
        settings.shortcuts.insert("FastForward".into(), vec!["FN+R2".into(), "Y".into()]);
        for osh in [false, true] {
            assert!(super::Combos::of(&settings, osh).0.iter().all(|(_, combo)| combo.len() == 1));
        }
        assert_eq!(super::combos(&settings, Swap, false), [vec![L2]]);
        assert_eq!(super::combos(&settings, FastForward, false), [vec![Y]]);
        assert_eq!(super::combos(&settings, Menu, false), [vec![FN]]);
        for held in [[L3, R2], [L3, START], [FN, START], [SELECT, R1], [FN, L1]] {
            assert_eq!(shortcuts_over(&settings, &none, &[(0, &held[..1]), (50, &held)]).concat(), [], "{held:?}");
        }
        let (mut hotkeys, combos) = (super::Hotkeys::default(), super::Combos::of(&settings, false));
        let keys: HashSet<u16> = [L3, A, START].into();
        hotkeys.update(&keys, std::time::Instant::now(), &combos, &settings, &none, false);
        assert!(!hotkeys.holding() && hotkeys.for_game(&keys).len() == 3);
        assert!(super::set_shortcut(&mut settings, Swap, &[SELECT, R1], false).is_err());
        assert_eq!(settings.shortcuts.get("Swap"), Some(&vec!["Select+R1".to_owned()]));
    }

    #[test]
    fn fast_forward_starts_off() {
        use super::Shortcut::*;
        use crate::settings::Settings;
        let mut settings = Settings::default();
        for osh in [false, true] {
            assert!(super::combos(&settings, FastForward, osh).is_empty());
        }
        super::set_shortcut(&mut settings, FastForward, &[R3], false).unwrap();
        assert_eq!(settings.shortcuts.get("FastForward"), Some(&vec!["R3".to_owned()]));
        assert_eq!(shortcuts_over(&settings, &Default::default(), &[(0, &[R3])]).concat(), [FastForward]);
    }

    #[test]
    fn a_shortcut_set_takes_over() {
        use super::Shortcut::*;
        use crate::settings::Settings;
        let mut settings = Settings::default();
        super::set_shortcut(&mut settings, Swap, &[SELECT], false).unwrap();
        assert_eq!(settings.shortcuts.get("Swap"), Some(&vec!["Select".to_owned()]));
        let none = Default::default();
        assert_eq!(shortcuts_over(&settings, &none, &[(0, &[L2]), (100, &[])]).concat(), []);
        super::set_shortcut(&mut settings, Fps, &[SELECT], false).unwrap();
        assert!(super::combos(&settings, Swap, false).is_empty());
        super::clear_shortcut(&mut settings, Swap);
        assert_eq!(super::combos(&settings, Swap, false), [vec![L2]]);
        super::clear_shortcut(&mut settings, Swap);
        assert!(super::combos(&settings, Swap, false).is_empty());
    }

    #[test]
    fn the_menu_stays_in_reach() {
        use super::Shortcut::*;
        use crate::settings::{Key, Settings};
        let mut settings = Settings::default();
        super::clear_shortcut(&mut settings, Menu);
        assert_eq!(super::combos(&settings, Menu, false), [vec![FN]]);
        settings.shortcuts.insert("Menu".into(), Vec::new());
        assert_eq!(super::combos(&settings, Menu, false), [vec![FN]]);
        assert!(super::set_shortcut(&mut settings, Swap, &[FN], false).is_err());
        super::set_shortcut(&mut settings, Menu, &[Y], false).unwrap();
        let none = Default::default();
        assert_eq!(shortcuts_over(&settings, &none, &[(0, &[Y]), (100, &[])]).concat(), [Menu]);
        assert_eq!(shortcuts_over(&settings, &none, &[(0, &[FN]), (100, &[])]).concat(), [Menu]);
        let mapping = std::collections::BTreeMap::from([("ZL".to_owned(), Key::R3)]);
        assert_eq!(shortcuts_over(&settings, &mapping, &[(0, &[R3])]).concat(), []);
    }

    #[test]
    fn every_3ds_input_binds() {
        use crate::settings::{Key, Settings};
        use zakuro_core::services::hid::PadState;
        let settings = Settings { mapping: std::collections::BTreeMap::from([("A".to_owned(), Key::X), ("B".to_owned(), Key::L3)]), ..Settings::default() };
        let game = std::collections::BTreeMap::from([
            ("B".to_owned(), Key::R3),
            ("ZL".to_owned(), Key::LeftStickUp),
            ("CircleLeft".to_owned(), Key::Up),
            ("CStickDown".to_owned(), Key::R),
            ("Touch".to_owned(), Key::L2),
            ("Blow".to_owned(), Key::RightStickUp),
            ("Start".to_owned(), Key::Off),
        ]);
        let keys = |held: &[u16]| held.iter().copied().collect::<HashSet<u16>>();
        let pressed = |held: &[u16]| super::controls(&keys(held), &[0; 8], &settings, &game);
        assert_eq!(pressed(&[X]).0, PadState::A | PadState::X);
        assert_eq!(pressed(&[R3]).0, PadState::B);
        assert_eq!(pressed(&[L3, START]).0, PadState::empty());
        assert_eq!(pressed(&[super::LEFT_STICK[0]]).0, PadState::ZL);
        assert_eq!(pressed(&[UP]), (PadState::UP, -1.0, 0.0));
        assert_eq!(super::c_stick(&keys(&[R1]), &[0; 8], &settings, &game), (0.0, -1.0));
        assert!(super::touching(&keys(&[L2]), &settings, &game) && !super::touching(&keys(&[R2]), &settings, &game));
        assert!(super::blowing(&keys(&[super::RIGHT_STICK[0]]), &settings, &game) && super::blowing(&keys(&[super::BLOW]), &settings, &game) && !super::blowing(&keys(&[L2]), &settings, &game));
    }

    #[test]
    fn zl_zr_and_touching_follow_the_right_stick() {
        use crate::settings::{RightStick, Settings};
        use zakuro_core::services::hid::PadState;
        let keys: HashSet<u16> = [L2, R2].into_iter().collect();
        let none = Default::default();
        let cursor = Settings::default();
        assert_eq!(super::controls(&keys, &[0; 8], &cursor, &none).0, PadState::empty());
        assert!(super::touching(&keys, &cursor, &none));
        let c_stick = Settings { right_stick: RightStick::CStick, ..Settings::default() };
        assert_eq!(super::controls(&keys, &[0; 8], &c_stick, &none).0, PadState::ZL | PadState::ZR);
        assert!(!super::touching(&keys, &c_stick, &none));
        let axes = [0, 0, 0, 1800, -900, 0, 0, 0];
        assert_eq!(super::c_stick(&HashSet::new(), &axes, &c_stick, &none), (1.0, 0.5));
        assert_eq!(super::c_stick(&HashSet::new(), &axes, &cursor, &none), (0.0, 0.0));
        assert_eq!(super::cursor_move(&HashSet::new(), &axes, &cursor), (1.0, -0.5));
        assert_eq!(super::tilt(&keys, &axes, &cursor), (1.0, -0.5));
        assert_eq!(super::tilt(&keys, &axes, &c_stick), (0.0, 0.0));
    }

    #[test]
    fn sticks_go_where_they_are_set() {
        use crate::settings::{Invert, RightStick, Settings, Stick};
        let axes = [900, 150, 0, -1800, 0, 0, 0, 0];
        let swapped = Settings { left_stick: Stick::CStick, right_stick: RightStick::CirclePad, left_invert: Invert::X, ..Settings::default() };
        assert_eq!(super::controls(&HashSet::new(), &axes, &swapped, &Default::default()).1, -1.0);
        assert_eq!(super::c_stick(&HashSet::new(), &axes, &swapped, &Default::default()), (-0.5, 0.0));
        let tight = Settings { left_dead_zone: 0, ..Settings::default() };
        assert_eq!(super::position(&axes, &tight, 0).1, 150.0 / super::STICK);
        assert_eq!(super::position(&axes, &Settings::default(), 0).1, 0.0);
        let mut keys = HashSet::new();
        super::stick_keys(&mut keys, &HashSet::new(), &axes, &Settings::default());
        assert_eq!(keys, [super::RIGHT_STICK[2]].into_iter().collect());
        let axes = [800, 0, 0, 0, 0, 0, 0, 0];
        let mut held = HashSet::new();
        super::stick_keys(&mut held, &HashSet::new(), &axes, &Settings::default());
        assert!(held.is_empty());
        let mut keys = HashSet::new();
        super::stick_keys(&mut keys, &[super::LEFT_STICK[3]].into_iter().collect(), &axes, &Settings::default());
        assert_eq!(keys, [super::LEFT_STICK[3]].into_iter().collect());
    }

    #[test]
    fn combos_read_back_as_written() {
        assert_eq!(super::combo_words(&[FN, L1]), "FN+L1");
        assert_eq!(super::parse_combo("fn+l1"), Some(vec![FN, L1]));
        assert_eq!(super::parse_combo("FN+Z9"), None);
        assert_eq!(super::combo_name(&[SELECT, super::RIGHT_STICK[0]]), "Select+Right stick ↑");
        for key in super::keys() {
            assert_eq!(super::key_code(key).and_then(super::key_of), Some(key));
        }
        assert_eq!(super::key_of(FN), None);
    }
}
