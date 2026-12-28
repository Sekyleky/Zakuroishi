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
const GYROSCOPE_PER_DPS: f32 = 14.375;
const SAMPLE_RATE: f32 = 60.0;

bitflags::bitflags! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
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

#[derive(Debug, Clone, Copy, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct InputState {
    pub buttons: PadState,
    pub circle_x: f32,
    pub circle_y: f32,
    pub c_stick_x: f32,
    pub c_stick_y: f32,
    pub touch: Option<(u16, u16)>,
    pub tilt: [f32; 2],
    #[serde(skip)]
    pub motion: Option<MotionSample>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct MotionSample {
    pub acceleration: [f32; 3],
    pub angular_velocity: [f32; 3],
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
pub struct HidState {
    pub shared_memory_handle: Option<u32>,
    pub shared_memory_address: u32,
    pub shared_memory_paddr: u32,
    pub events: Vec<u32>,
    pub event_objects: Vec<crate::kernel::object::ObjectId>,
    pub previous: PadState,
    pub pad_index: u32,
    pub touch_index: u32,
    pub accelerometer_users: u32,
    pub gyroscope_users: u32,
    pub accelerometer_index: u32,
    pub gyroscope_index: u32,
    pub reset_ticks: [(u64, u64); 4],
    pub orientation: Option<Quaternion>,
    pub input: InputState,
}

pub fn handle(system: &mut System, buffer: &CommandBuffer, header: Header) -> bool {
    match header.command_id() {
        0x000A => {
            ensure_resources(system);
            let handle = system.services.hid.shared_memory_handle.unwrap_or(0);
            let events = system.services.hid.events.clone();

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
            buffer.reply(&mut system.memory, 0x0015, &[(14.375f32).to_bits()]);
            true
        }
        0x0016 => {
            log::info!("hid: gyroscope calibration asked for");
            buffer.reply(&mut system.memory, 0x0016, &[0x1A2C_0000, 0x0000_E5D4, 0xE5D4_1A2C, 0x1A2C_0000, 0x0000_E5D4]);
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
    if system.services.hid.shared_memory_handle.is_some() {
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
    let handle = system
        .kernel
        .handles
        .create(&mut system.kernel.objects, object, "HID shared memory");
    system.services.hid.shared_memory_handle = Some(handle);

    for name in [
        "HID:PadOrTouch1",
        "HID:PadOrTouch2",
        "HID:Accelerometer",
        "HID:Gyroscope",
        "HID:DebugPad",
    ] {
        let (object, handle) = system.kernel.create_event(ResetType::OneShot, name);
        system.kernel.objects.add_ref(object);
        system.services.hid.events.push(handle);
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

    let (gravity, rate) = sensor_values(&mut system.services.hid, input);
    let accelerometer = gravity.map(|g| (g * ONE_G).round().clamp(-32768.0, 32767.0) as i16);
    let gyroscope = rate.map(|r| (r * GYROSCOPE_PER_DPS).round().clamp(-32768.0, 32767.0) as i16);
    let hid = &system.services.hid;
    if hid.accelerometer_users > 0 {
        let index = (hid.accelerometer_index + 1) % ACCELEROMETER_SAMPLES;
        system.services.hid.accelerometer_index = index;
        motion_sample(system, base + ACCELEROMETER_BASE, ACCELEROMETER, index, tick, accelerometer);
        if let Some(&event) = objects.get(2) {
            system.kernel.signal_event(event);
        }
    }
    let hid = &system.services.hid;
    if hid.gyroscope_users > 0 {
        let index = (hid.gyroscope_index + 1) % GYROSCOPE_SAMPLES;
        system.services.hid.gyroscope_index = index;
        motion_sample(system, base + GYROSCOPE_BASE, GYROSCOPE, index, tick, gyroscope);
        if let Some(&event) = objects.get(3) {
            system.kernel.signal_event(event);
        }
    }
}

pub type Quaternion = [f32; 4];

fn sensor_values(hid: &mut HidState, input: InputState) -> ([f32; 3], [f32; 3]) {
    if let Some(sample) = input.motion.filter(|sample| {
        sample.acceleration.iter().chain(&sample.angular_velocity).all(|value| value.is_finite())
    }) {
        hid.orientation = None;
        (sample.acceleration, sample.angular_velocity)
    } else {
        motion(hid, input.tilt)
    }
}

fn multiply([aw, ax, ay, az]: Quaternion, [bw, bx, by, bz]: Quaternion) -> Quaternion {
    [
        aw * bw - ax * bx - ay * by - az * bz,
        aw * bx + ax * bw + ay * bz - az * by,
        aw * by - ax * bz + ay * bw + az * bx,
        aw * bz + ax * by - ay * bx + az * bw,
    ]
}

fn inverse([w, x, y, z]: Quaternion) -> Quaternion {
    [w, -x, -y, -z]
}

fn rotate(q: Quaternion, [x, y, z]: [f32; 3]) -> [f32; 3] {
    let [_, x, y, z] = multiply(multiply(q, [0.0, x, y, z]), inverse(q));
    [x, y, z]
}

fn motion(hid: &mut HidState, [x, y]: [f32; 2]) -> ([f32; 3], [f32; 3]) {
    let angle = x.hypot(y);
    let q = if angle > 0.0 {
        let (sin, cos) = (angle / 2.0).sin_cos();
        [cos, -y / angle * sin, 0.0, x / angle * sin]
    } else {
        [1.0, 0.0, 0.0, 0.0]
    };
    let previous = hid.orientation.replace(q).unwrap_or(q);
    let inverse = inverse(q);
    let gravity = rotate(inverse, [0.0, -1.0, 0.0]);
    let change = [q[0] - previous[0], q[1] - previous[1], q[2] - previous[2], q[3] - previous[3]];
    let [_, rx, ry, rz] = multiply(change, inverse);
    let degrees = 2.0 * SAMPLE_RATE * 180.0 / std::f32::consts::PI;
    let rate = rotate(inverse, [rx * degrees, ry * degrees, rz * degrees]);
    (gravity, rate)
}

fn motion_sample(system: &mut System, section: u32, which: usize, index: u32, tick: u64, sample: [i16; 3]) {
    write_section_header(system, section, which, index, tick);
    for at in [section + 0x18, section + MOTION_ENTRIES + index * 6] {
        for (i, value) in sample.iter().enumerate() {
            put16(system, at + i as u32 * 2, *value as u16);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_motion_preserves_yaw_and_invalid_samples_fall_back() {
        let mut hid = HidState::default();
        let mut input = InputState {
            motion: Some(MotionSample { acceleration: [0.0, -1.0, 0.25], angular_velocity: [0.0, 30.0, -10.0] }),
            ..InputState::default()
        };
        assert_eq!(sensor_values(&mut hid, input), ([0.0, -1.0, 0.25], [0.0, 30.0, -10.0]));
        input.motion.as_mut().unwrap().acceleration[0] = f32::NAN;
        assert_eq!(sensor_values(&mut hid, input), ([0.0, -1.0, 0.0], [0.0; 3]));
    }

    #[test]
    fn saved_inputs_do_not_restore_stale_device_motion() {
        let input = InputState { motion: Some(MotionSample::default()), ..InputState::default() };
        let bytes = postcard::to_stdvec(&input).unwrap();
        assert_eq!(bytes, postcard::to_stdvec(&InputState::default()).unwrap());
        let restored: InputState = postcard::from_bytes(&bytes).unwrap();
        assert_eq!(restored.motion, None);
    }

    fn close(a: [f32; 3], b: [f32; 3]) -> bool {
        a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1e-3)
    }

    #[test]
    fn untilted_the_console_reads_upright_and_still() {
        let mut hid = HidState::default();
        let (gravity, rate) = motion(&mut hid, [0.0, 0.0]);
        assert!(close(gravity, [0.0, -1.0, 0.0]));
        assert!(close(rate, [0.0, 0.0, 0.0]));
    }

    #[test]
    fn a_tilt_moves_gravity_and_holding_it_stops_the_turning() {
        let quarter = std::f32::consts::FRAC_PI_2;
        let mut hid = HidState::default();
        motion(&mut hid, [quarter, 0.0]);
        let (gravity, rate) = motion(&mut hid, [quarter, 0.0]);
        assert!(close(gravity, [-1.0, 0.0, 0.0]) || close(gravity, [1.0, 0.0, 0.0]), "{gravity:?}");
        assert!(close(rate, [0.0, 0.0, 0.0]));
        let mut hid = HidState::default();
        motion(&mut hid, [0.0, quarter]);
        let (gravity, _) = motion(&mut hid, [0.0, quarter]);
        assert!(close(gravity, [0.0, 0.0, -1.0]) || close(gravity, [0.0, 0.0, 1.0]), "{gravity:?}");
    }

    #[test]
    fn tilting_turns_as_fast_as_the_tilt_changes() {
        let mut hid = HidState::default();
        motion(&mut hid, [0.0, 0.0]);
        let step = 0.01f32;
        let (_, rate) = motion(&mut hid, [step, 0.0]);
        let expected = step.to_degrees() * SAMPLE_RATE;
        let speed = rate.iter().map(|r| r * r).sum::<f32>().sqrt();
        assert!((speed - expected).abs() < expected * 0.01, "{speed} against {expected}");
        assert!(rate[0].abs() < 1e-3 && rate[1].abs() < 1e-3, "{rate:?}");
    }
}
