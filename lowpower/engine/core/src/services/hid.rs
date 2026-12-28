use serde::{Deserialize, Serialize};


use crate::kernel::ipc::{CommandBuffer, Descriptor, Header};
use crate::kernel::object::{KObject, SharedMemory};
use crate::kernel::sync::ResetType;
use crate::System;

pub const SHARED_MEMORY_SIZE: u32 = 0x2B0;

const PAD_BASE: u32 = 0x00;
const TOUCH_BASE: u32 = 0xA8;
const ACCELEROMETER_BASE: u32 = 0x108;
const GYROSCOPE_BASE: u32 = 0x158;

const MOTION_ENTRIES: u32 = 0x20;
const ACCELEROMETER_SAMPLES: u32 = 8;
const GYROSCOPE_SAMPLES: u32 = 32;
const ONE_G: f32 = 512.0;
const ONE_DPS: f32 = 14.375;
const MOST_TILT: f32 = std::f32::consts::FRAC_PI_3;

bitflags::bitflags! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
    pub struct PadState: u32 {
        const A = 1 << 0;
        const B = 1 << 1;
        const SELECT = 1 << 2;
        const START = 1 << 3;
        const RIGHT = 1 << 4;
        const LEFT = 1 << 5;
        const UP = 1 << 6;
        const DOWN = 1 << 7;
        const R = 1 << 8;
        const L = 1 << 9;
        const X = 1 << 10;
        const Y = 1 << 11;
        const ZL = 1 << 14;
        const ZR = 1 << 15;
        const C_STICK_RIGHT = 1 << 24;
        const C_STICK_LEFT = 1 << 25;
        const C_STICK_UP = 1 << 26;
        const C_STICK_DOWN = 1 << 27;
        const CIRCLE_RIGHT = 1 << 28;
        const CIRCLE_LEFT = 1 << 29;
        const CIRCLE_UP = 1 << 30;
        const CIRCLE_DOWN = 1 << 31;
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct InputState {
    #[serde(with = "zakuro_common::serial::flags")]
    pub buttons: PadState,
    pub circle_x: f32,
    pub circle_y: f32,
    pub c_stick_x: f32,
    pub c_stick_y: f32,
    pub touch: Option<(u16, u16)>,
    pub tilt: (f32, f32),
    pub motion: Option<([f32; 3], [f32; 3])>,
    pub blow: bool,
}

#[derive(Default, Serialize, Deserialize)]
pub struct HidState {
    pub shared_memory: Option<crate::kernel::object::ObjectId>,
    pub shared_memory_address: u32,
    pub shared_memory_paddr: u32,
    pub event_objects: Vec<crate::kernel::object::ObjectId>,
    #[serde(with = "zakuro_common::serial::flags")]
    pub previous: PadState,
    pub pad_index: u32,
    pub touch_index: u32,
    pub accelerometer_users: u32,
    pub gyroscope_users: u32,
    pub accelerometer_index: u32,
    pub gyroscope_index: u32,
    pub reset_ticks: [(u64, u64); 4],
    pub turn: [f32; 3],
    pub input: InputState,
}

pub fn handle(system: &mut System, buffer: &CommandBuffer, header: Header) -> bool {
    match header.command_id() {
        0x000A => {
            ensure_resources(system);
            let kernel = &mut system.kernel;
            let handle = system.services.hid.shared_memory.map_or(0, |block| kernel.handles.create(&mut kernel.objects, block, "HID shared memory"));
            let events: Vec<u32> = system.services.hid.event_objects.iter().map(|&event| kernel.handles.create(&mut kernel.objects, event, "HID event")).collect();

            buffer.set(&mut system.memory, 0, Header::new(0x000A, 1, 7).0);
            buffer.set(&mut system.memory, 1, 0);
            buffer.set(&mut system.memory, 2, Descriptor::handles(6));
            buffer.set(&mut system.memory, 3, handle);
            for (i, event) in events.iter().enumerate() {
                buffer.set(&mut system.memory, 4 + i as u32, *event);
            }
            true
        }
        0x0011..=0x0014 => {
            let hid = &mut system.services.hid;
            match header.command_id() {
                0x0011 => hid.accelerometer_users += 1,
                0x0012 => hid.accelerometer_users = hid.accelerometer_users.saturating_sub(1),
                0x0013 => hid.gyroscope_users += 1,
                _ => hid.gyroscope_users = hid.gyroscope_users.saturating_sub(1),
            }
            buffer.reply(&mut system.memory, header.command_id(), &[]);
            true
        }
        0x0015 => {
            buffer.reply(&mut system.memory, 0x0015, &[ONE_DPS.to_bits()]);
            true
        }
        0x0016 => {
            let [zero, full, back] = [0u32, 6700, (-6700i16) as u16 as u32];
            buffer.reply(&mut system.memory, 0x0016, &[zero | full << 16, back | zero << 16, full | back << 16, zero | full << 16, back]);
            true
        }
        0x0017 => {
            buffer.reply(&mut system.memory, 0x0017, &[0x3F]);
            true
        }
        _ => false,
    }
}

fn ensure_resources(system: &mut System) {
    if system.services.hid.shared_memory.is_some() {
        return;
    }

    let block = system
        .memory
        .phys
        .allocate(crate::memory::MemoryRegion::Base, SHARED_MEMORY_SIZE)
        .expect("HID shared memory");
    let object = system
        .kernel
        .objects
        .insert(KObject::SharedMemory(SharedMemory {
            name: "HID".into(),
            address: 0,
            size: SHARED_MEMORY_SIZE,
            paddr: block.addr,
            mapped_at: None,
        }));
    system.kernel.objects.add_ref(object);
    system.services.hid.shared_memory = Some(object);

    for name in [
        "HID:PadOrTouch1",
        "HID:PadOrTouch2",
        "HID:Accelerometer",
        "HID:Gyroscope",
        "HID:DebugPad",
    ] {
        let object = system.kernel.objects.insert(KObject::Event(crate::kernel::sync::Event::new(ResetType::OneShot, name)));
        system.kernel.objects.add_ref(object);
        system.services.hid.event_objects.push(object);
    }
}

pub const C_STICK: PadState = PadState::C_STICK_RIGHT
    .union(PadState::C_STICK_LEFT)
    .union(PadState::C_STICK_UP)
    .union(PadState::C_STICK_DOWN);

pub fn directions(x: f32, y: f32, [right, left, up, down]: [PadState; 4]) -> PadState {
    const THRESHOLD: f32 = 0.5;
    let mut bits = PadState::empty();
    bits.set(right, x > THRESHOLD);
    bits.set(left, x < -THRESHOLD);
    bits.set(up, y > THRESHOLD);
    bits.set(down, y < -THRESHOLD);
    bits
}

const SECTION_ENTRIES: u32 = 0x28;

fn put32(system: &mut System, paddr: u32, value: u32) {
    system.memory.write_physical(paddr, &value.to_le_bytes());
}

fn put16(system: &mut System, paddr: u32, value: u16) {
    system.memory.write_physical(paddr, &value.to_le_bytes());
}

const PAD: usize = 0;
const TOUCH: usize = 1;
const ACCELEROMETER: usize = 2;
const GYROSCOPE: usize = 3;

fn write_section_header(system: &mut System, section: u32, which: usize, index: u32, tick: u64) {
    let ticks = &mut system.services.hid.reset_ticks[which];
    if index == 0 {
        *ticks = (tick & 0x7FFF_FFFF_FFFF_FFFF, ticks.0);
    }
    let (latest, previous) = *ticks;
    put32(system, section, latest as u32);
    put32(system, section + 4, (latest >> 32) as u32);
    put32(system, section + 8, previous as u32);
    put32(system, section + 12, (previous >> 32) as u32);
    put32(system, section + 0x10, index);
}

pub fn update(system: &mut System, input: InputState) {
    let base = system.services.hid.shared_memory_paddr;
    if base == 0 {
        return;
    }

    let mut buttons = input.buttons & !(PadState::ZL | PadState::ZR | C_STICK);
    buttons |= directions(input.circle_x, input.circle_y, [
        PadState::CIRCLE_RIGHT,
        PadState::CIRCLE_LEFT,
        PadState::CIRCLE_UP,
        PadState::CIRCLE_DOWN,
    ]);

    let previous = system.services.hid.previous;
    let additions = buttons.bits() & !previous.bits();
    let removals = !buttons.bits() & previous.bits();
    system.services.hid.previous = buttons;

    let index = system.services.hid.pad_index;
    let next = (index + 1) % 8;
    system.services.hid.pad_index = next;

    let tick = system.cpu.cycles;
    write_section_header(system, base + PAD_BASE, PAD, next, tick);
    put32(system, base + PAD_BASE + 0x1C, buttons.bits());

    let circle_x = (input.circle_x.clamp(-1.0, 1.0) * 150.0) as i16;
    let circle_y = (input.circle_y.clamp(-1.0, 1.0) * 150.0) as i16;

    let entry = base + PAD_BASE + SECTION_ENTRIES + next * 0x10;
    put32(system, entry, buttons.bits());
    put32(system, entry + 4, additions);
    put32(system, entry + 8, removals);
    put16(system, entry + 12, circle_x as u16);
    put16(system, entry + 14, circle_y as u16);

    let touch_index = system.services.hid.touch_index;
    let touch_next = (touch_index + 1) % 8;
    system.services.hid.touch_index = touch_next;
    write_section_header(system, base + TOUCH_BASE, TOUCH, touch_next, tick);
    let touch_entry = base + TOUCH_BASE + 0x20 + touch_next * 8;
    match input.touch {
        Some((x, y)) => {
            put16(system, touch_entry, x);
            put16(system, touch_entry + 2, y);
            put32(system, touch_entry + 4, 1);
        }
        None => {
            put16(system, touch_entry, 0);
            put16(system, touch_entry + 2, 0);
            put32(system, touch_entry + 4, 0);
        }
    }

    let objects = system.services.hid.event_objects.clone();
    for object in objects.iter().take(2) {
        system.kernel.signal_event(*object);
    }

    let (x, y) = input.tilt;
    let length = x.hypot(y).max(1.0);
    let turn = [-y / length * MOST_TILT, 0.0, x / length * MOST_TILT];
    let before = std::mem::replace(&mut system.services.hid.turn, turn);
    let back = turn.map(|c| -c);
    let (gravity, rate) = match input.motion {
        Some((acceleration, rotation)) => (acceleration.map(|c| (c * ONE_G) as i16), rotation.map(|c| (c * ONE_DPS) as i16)),
        None => (
            turned([0.0, -ONE_G, 0.0], back).map(|c| c as i16),
            turned(std::array::from_fn(|i| (turn[i] - before[i]).to_degrees() * 60.0 * ONE_DPS), back).map(|c| c as i16),
        ),
    };
    let hid = &system.services.hid;
    if hid.accelerometer_users > 0 {
        let index = (hid.accelerometer_index + 1) % ACCELEROMETER_SAMPLES;
        system.services.hid.accelerometer_index = index;
        let [x, y, z] = gravity;
        let raw = [-2 * x, -2 * z, 2 * y];
        motion_sample(system, base + ACCELEROMETER_BASE, ACCELEROMETER, index, tick, raw, gravity);
        if let Some(&event) = objects.get(2) {
            system.kernel.signal_event(event);
        }
    }
    let hid = &system.services.hid;
    if hid.gyroscope_users > 0 {
        let index = (hid.gyroscope_index + 1) % GYROSCOPE_SAMPLES;
        system.services.hid.gyroscope_index = index;
        motion_sample(system, base + GYROSCOPE_BASE, GYROSCOPE, index, tick, rate, rate);
        if let Some(&event) = objects.get(3) {
            system.kernel.signal_event(event);
        }
    }
}

fn motion_sample(system: &mut System, section: u32, which: usize, index: u32, tick: u64, raw: [i16; 3], sample: [i16; 3]) {
    write_section_header(system, section, which, index, tick);
    for (at, sample) in [(section + 0x18, raw), (section + MOTION_ENTRIES + index * 6, sample)] {
        for (i, value) in sample.iter().enumerate() {
            put16(system, at + i as u32 * 2, *value as u16);
        }
    }
}

fn turned(v: [f32; 3], by: [f32; 3]) -> [f32; 3] {
    let angle = by.iter().map(|c| c * c).sum::<f32>().sqrt();
    if angle == 0.0 {
        return v;
    }
    let k = by.map(|c| c / angle);
    let (sin, cos) = angle.sin_cos();
    let along = k[0] * v[0] + k[1] * v[1] + k[2] * v[2];
    let cross = [k[1] * v[2] - k[2] * v[1], k[2] * v[0] - k[0] * v[2], k[0] * v[1] - k[1] * v[0]];
    std::array::from_fn(|i| v[i] * cos + cross[i] * sin + k[i] * along * (1.0 - cos))
}

pub fn parse_input_script(spec: &str) -> Vec<(u64, PadState, Option<(u16, u16)>)> {
    let mut script: Vec<_> = spec
        .split(',')
        .filter_map(|entry| {
            let (frame, buttons) = entry.trim().split_once(':')?;
            let mut touch = None;
            let buttons = buttons.split('+').try_fold(PadState::empty(), |held, name| {
                if let Some((x, y)) = name.trim().strip_prefix('@').and_then(|at| at.split_once('x')) {
                    touch = Some((x.parse().ok()?, y.parse().ok()?));
                    return Some(held);
                }
                let button = match name.trim().to_ascii_uppercase().as_str() {
                    "A" => PadState::A,
                    "B" => PadState::B,
                    "X" => PadState::X,
                    "Y" => PadState::Y,
                    "L" => PadState::L,
                    "R" => PadState::R,
                    "START" => PadState::START,
                    "SELECT" => PadState::SELECT,
                    "UP" => PadState::UP,
                    "DOWN" => PadState::DOWN,
                    "LEFT" => PadState::LEFT,
                    "RIGHT" => PadState::RIGHT,
                    "CUP" => PadState::CIRCLE_UP,
                    "CDOWN" => PadState::CIRCLE_DOWN,
                    "CLEFT" => PadState::CIRCLE_LEFT,
                    "CRIGHT" => PadState::CIRCLE_RIGHT,
                    other => {
                        eprintln!("unknown button '{other}' in ZAKURO_INPUT");
                        return None;
                    }
                };
                Some(held | button)
            })?;
            Some((frame.trim().parse().ok()?, buttons, touch))
        })
        .collect();
    script.sort_by_key(|entry| entry.0);
    script
}

pub fn scripted_input(script: &[(u64, PadState, Option<(u16, u16)>)], frame: u64) -> InputState {
    let held = || script[script.partition_point(|(start, ..)| start + 6 <= frame)..script.partition_point(|(start, ..)| *start <= frame)].iter();
    let buttons = held().fold(PadState::empty(), |held, (_, buttons, _)| held | *buttons);
    let touch = held().find_map(|(.., touch)| *touch);
    let axis = |plus: PadState, minus: PadState| buttons.contains(plus) as i8 as f32 - buttons.contains(minus) as i8 as f32;
    InputState {
        buttons,
        touch,
        circle_x: axis(PadState::CIRCLE_RIGHT, PadState::CIRCLE_LEFT),
        circle_y: axis(PadState::CIRCLE_UP, PadState::CIRCLE_DOWN),
        ..Default::default()
    }
}
