//! Platform-independent controller mapping and motion/cursor configuration.
use crate::settings::{Advanced, Binding, DpadMode, LeftStick, RightStick};
use std::collections::{BTreeSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use zakuro_core::microphone::{Microphone, Noise};
use zakuro_core::services::hid::{InputState, MotionSample, PadState};

/// With the Turbo key held, A, B, X and Y pulse 2 frames down, 2 up: 15 presses a second at 60 fps.
pub fn turbo(buttons: PadState, held: bool, frame: u32) -> PadState {
    if held && frame % 4 >= 2 { buttons - (PadState::A | PadState::B | PadState::X | PadState::Y) } else { buttons }
}

/// How far behind the handheld's microphone a game may fall, in seconds, before the oldest of what it heard goes, down to KEEP.
const MOST: f64 = 0.25;
const KEEP: f64 = 0.05;

/// What the handheld's microphone heard and the game has not, one channel at its own rate.
#[derive(Default)]
pub struct Heard {
    samples: VecDeque<f32>,
    /// its samples a second, none until something is heard.
    rate: f64,
}
impl Heard {
    /// Adds 16-bit samples heard at rate a second; past MOST seconds the oldest go, down to KEEP.
    pub fn push(&mut self, rate: f64, samples: &[i16]) {
        self.rate = rate;
        self.samples.extend(samples.iter().map(|&sample| f32::from(sample) / 32768.0));
        if self.samples.len() as f64 > rate * MOST {
            let excess = self.samples.len() - (rate * KEEP) as usize;
            self.samples.drain(..excess);
        }
    }
    /// Fills out at rate samples a second from position between the first two samples, silence where nothing was
    /// heard yet; drops what it used and gives where it got to.
    fn take(&mut self, mut position: f64, rate: f64, out: &mut [f32]) -> f64 {
        if self.rate <= 0.0 || rate <= 0.0 {
            out.fill(0.0);
            return 0.0;
        }
        let step = self.rate / rate;
        for sample in out.iter_mut() {
            let first = position as usize;
            if first + 1 >= self.samples.len() {
                // ran dry, the game is ahead of the microphone
                *sample = 0.0;
                continue;
            }
            let (a, b) = (self.samples[first], self.samples[first + 1]);
            *sample = a + (b - a) * position.fract() as f32;
            position += step;
        }
        let used = (position as usize).min(self.samples.len());
        self.samples.drain(..used);
        position - used as f64
    }
}

/// Opens the handheld's microphone into heard; it stays open until what it gives drops. None when it cannot.
pub type Listen = fn(Arc<Mutex<Heard>>) -> Option<Box<dyn Send>>;

/// The game's microphone on Android: the handheld's own while the game samples when listen is given, else silence,
/// and noise over it while the Blow key is held.
pub struct BlowMicrophone {
    blowing: Arc<AtomicBool>,
    noise: Noise,
    listen: Option<Listen>,
    open: Option<Box<dyn Send>>,
    heard: Arc<Mutex<Heard>>,
    /// where between the first two samples heard the next one read falls.
    position: f64,
}
impl BlowMicrophone {
    pub fn new(blowing: Arc<AtomicBool>, listen: Option<Listen>) -> Self {
        // a breath on a microphone is about as loud as it gets, as the desktop's
        Self { blowing, noise: Noise::new(0.8), listen, open: None, heard: Arc::default(), position: 0.0 }
    }
}
impl Microphone for BlowMicrophone {
    fn sampling(&mut self, on: bool) {
        if !on {
            self.open = None;
            if let Ok(mut heard) = self.heard.lock() {
                *heard = Heard::default();
            }
            self.position = 0.0;
        } else if self.open.is_none() {
            self.open = self.listen.and_then(|listen| listen(self.heard.clone()));
        }
    }
    fn read(&mut self, rate: f64, out: &mut [f32]) {
        // taken while blowing too, so the microphone does not fall behind meanwhile
        match self.heard.lock() {
            Ok(mut heard) => self.position = heard.take(self.position, rate, out),
            Err(_) => out.fill(0.0),
        }
        if self.blowing.load(Ordering::Relaxed) {
            self.noise.read(rate, out);
        }
    }
}

#[derive(Clone, Default)]
pub struct VirtualInput {
    pub buttons: u32,
    pub touch: Option<(u16, u16)>,
    /// a finger on a screen of the on-screen console, as a share of the main window.
    pub screen: Option<[f32; 2]>,
    pub sticks: [Option<[f32; 2]>; 2],
    pub keys: BTreeSet<i32>,
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fast_forward_accepts_all_key_sources_releases_and_never_reaches_guest_or_motion() {
        let settings=Advanced::parse(r#"{"stick_motion":true,"controller_bindings":{"106":"fast_forward"}}"#).unwrap();
        let mut input=Input::default();
        let mut virtual_input=VirtualInput::default();
        assert!(!input.fast_forward(&settings,&virtual_input));
        input.keys.insert(106);
        assert!(input.fast_forward(&settings,&virtual_input));
        input.state.c_stick_x=1.0;
        let guest=input.configured(&settings,&virtual_input,None);
        assert!(guest.buttons.is_empty());
        assert_eq!(guest.tilt,[0.0,0.0]);
        input.keys.clear();
        assert!(!input.fast_forward(&settings,&virtual_input));
        virtual_input.keys.insert(106);
        assert!(input.fast_forward(&settings,&virtual_input));
        input.axes.insert(106);
        virtual_input.keys.clear();
        assert!(input.fast_forward(&settings,&virtual_input));
        input.axes.clear();
        assert!(!input.fast_forward(&settings,&virtual_input));
    }
    #[test]
    fn fast_forward_toggle_flips_on_press_edges_only_and_combines_with_hold() {
        let settings=Advanced::parse(r#"{"controller_bindings":{"106":"fast_forward_toggle","107":"fast_forward"}}"#).unwrap();
        let mut input=Input::default();
        let virtual_input=VirtualInput::default();
        assert_eq!(input.toggle_fast_forward(&settings,&virtual_input),None);
        input.keys.insert(106);
        assert_eq!(input.toggle_fast_forward(&settings,&virtual_input),Some(true));
        for _ in 0..5 { assert_eq!(input.toggle_fast_forward(&settings,&virtual_input),None); }
        assert!(input.fast_forward(&settings,&virtual_input));
        input.keys.clear();
        assert_eq!(input.toggle_fast_forward(&settings,&virtual_input),None);
        assert!(input.fast_forward(&settings,&virtual_input));
        // held fast-forward and the toggle together: off only when both are off
        input.keys.insert(107);
        assert_eq!(input.toggle_fast_forward(&settings,&virtual_input),None);
        input.keys.insert(106);
        assert_eq!(input.toggle_fast_forward(&settings,&virtual_input),Some(false));
        assert!(input.fast_forward(&settings,&virtual_input));
        input.keys.clear();
        assert!(!input.fast_forward(&settings,&virtual_input));
        // the toggle key never reaches the guest
        input.keys.insert(106);
        assert!(input.configured(&settings,&virtual_input,None).buttons.is_empty());
    }
    #[test]
    fn hotkeys_fire_once_per_press_and_never_reach_the_guest() {
        // 106 is also the default tilt gate: a hotkey there must not gate stick motion either
        let settings=Advanced::parse(r#"{"stick_motion":true,"controller_bindings":{"106":"quick_save","104":"pause_menu","99":"screenshot"}}"#).unwrap();
        let mut input=Input::default();
        let none=VirtualInput::default();
        assert!(input.hotkeys(&settings,&none).is_empty());
        input.keys.insert(106); input.latched.insert(106);
        input.state.c_stick_x=1.0;
        assert_eq!(input.hotkeys(&settings,&none),["quick_save"]);
        let guest=input.configured(&settings,&none,None);
        assert!(guest.buttons.is_empty());
        assert_eq!(guest.tilt,[0.0,0.0]);
        assert!(input.hotkeys(&settings,&none).is_empty()); // still held
        input.keys.clear();
        assert!(input.hotkeys(&settings,&none).is_empty());
        input.axes.insert(104); // a trigger axis
        assert_eq!(input.hotkeys(&settings,&none),["pause_menu"]);
        assert!(input.hotkeys(&settings,&none).is_empty());
        input.axes.clear(); input.hotkeys(&settings,&none);
        input.latched.insert(99); // down and up between two frames
        assert_eq!(input.hotkeys(&settings,&none),["screenshot"]);
        assert!(input.configured(&settings,&none,None).buttons.is_empty());
        assert!(input.hotkeys(&settings,&none).is_empty());
    }
    #[test]
    fn a_press_released_before_the_frame_still_counts_for_that_frame() {
        let settings = Advanced::parse(r#"{"controller_bindings":{"96":"a"}}"#).unwrap();
        let mut input = Input::default();
        // down and up between two frames, as Input::read leaves it with latching on
        input.latched.insert(96);
        input.latched_touch = Some((10, 20));
        let first = input.configured(&settings, &VirtualInput::default(), None);
        assert_eq!(first.buttons, PadState::A);
        assert_eq!(first.touch, Some((10, 20)));
        let next = input.configured(&settings, &VirtualInput::default(), None);
        assert!(next.buttons.is_empty());
        assert_eq!(next.touch, None);
        assert_eq!(input.short_presses, 1);
        let off = Advanced::parse(r#"{"controller_bindings":{"96":"a"},"latch_short_presses":false}"#).unwrap();
        input.latched.insert(96);
        assert!(input.configured(&off, &VirtualInput::default(), None).buttons.is_empty());
        assert_eq!(input.short_presses, 2);
    }
    #[test]
    fn all_seven_motion_gates_and_independent_tilt_inversion_work() {
        use crate::settings::TiltButton;
        for gate in [
            TiltButton::Always,
            TiltButton::L1,
            TiltButton::L2,
            TiltButton::R1,
            TiltButton::R2,
            TiltButton::L3,
            TiltButton::R3,
        ] {
            let settings = Advanced {
                stick_motion: true,
                tilt_button: gate,
                reverse_tilt_x: true,
                reverse_tilt_y: true,
                ..Advanced::default()
            };
            let mut input = Input::default();
            input.state.c_stick_x = 1.0;
            input.state.c_stick_y = 1.0;
            if let Some(code) = gate.keycode() {
                assert_eq!(
                    input
                        .configured(&settings, &VirtualInput::default(), None)
                        .tilt,
                    [0.0, 0.0]
                );
                input.keys.insert(code);
            }
            let result = input.configured(&settings, &VirtualInput::default(), None);
            assert_eq!(result.tilt, [-1.0, 1.0]);
            assert_eq!(result.buttons, PadState::empty());
            assert_eq!((result.c_stick_x, result.c_stick_y), (0.0, 0.0));
            if gate.guest_bits() != 0 {
                input.keys.clear();
                let virtual_input = VirtualInput {
                    buttons: gate.guest_bits(),
                    ..VirtualInput::default()
                };
                assert_eq!(
                    input.configured(&settings, &virtual_input, None).tilt,
                    [-1.0, 1.0]
                );
            }
        }
    }

    #[test]
    fn keys_bound_to_stick_directions_push_the_sticks_and_no_button() {
        let settings = Advanced::parse(r#"{"controller_bindings":{"19":"circle_up","21":"circle_left","22":"circle_right","100":"c_down"}}"#).unwrap();
        let mut input = Input::default();
        input.keys.extend([19, 21, 100]);
        let result = input.configured(&settings, &VirtualInput::default(), None);
        assert_eq!((result.circle_x, result.circle_y, result.c_stick_x, result.c_stick_y), (-1.0, 1.0, 0.0, -1.0));
        assert!(result.buttons.is_empty());
        input.keys = [21, 22].into_iter().collect(); // opposite keys cancel to the stick's own position, centred here
        let result = input.configured(&settings, &VirtualInput::default(), None);
        assert_eq!((result.circle_x, result.circle_y), (0.0, 0.0));
        // with the left stick as a D-pad, a Circle Pad key turns into the D-pad direction like the stick would
        let dpad = Advanced::parse(r#"{"left_stick":"dpad","controller_bindings":{"19":"circle_up"}}"#).unwrap();
        input.keys = [19].into_iter().collect();
        let result = input.configured(&dpad, &VirtualInput::default(), None);
        assert!(result.buttons.contains(PadState::UP) && result.circle_y == 0.0);
    }
    #[test]
    fn circle_pad_mode_turns_the_dpad_into_a_full_push_and_leaves_the_stick_otherwise() {
        let settings = Advanced::parse(r#"{"dpad_mode":"circle_pad"}"#).unwrap();
        let mut input = Input::default();
        let dpad = |bits: u32| VirtualInput { buttons: bits, ..VirtualInput::default() };
        let result = input.configured(&settings, &dpad(PadState::UP.bits()), None);
        assert_eq!((result.circle_x, result.circle_y), (0.0, 1.0));
        assert!(!result.buttons.contains(PadState::UP));
        let result = input.configured(&settings, &dpad((PadState::UP | PadState::RIGHT).bits()), None);
        let diagonal = std::f32::consts::FRAC_1_SQRT_2;
        assert!((result.circle_x - diagonal).abs() < 1e-6 && (result.circle_y - diagonal).abs() < 1e-6);
        let result = input.configured(&settings, &dpad(0), None);
        assert_eq!((result.circle_x, result.circle_y), (0.0, 0.0));
        // opposite directions cancel
        let result = input.configured(&settings, &dpad((PadState::LEFT | PadState::RIGHT).bits()), None);
        assert_eq!((result.circle_x, result.circle_y), (0.0, 0.0));
        // the real stick is kept while the D-pad is idle and loses to a held D-pad direction
        let stick = VirtualInput { sticks: [Some([0.5, -0.5]), None], ..VirtualInput::default() };
        let result = input.configured(&settings, &stick, None);
        assert_eq!((result.circle_x, result.circle_y), (settings.axis(0.5), settings.axis(-0.5)));
        let both = VirtualInput { buttons: PadState::LEFT.bits(), ..stick };
        let result = input.configured(&settings, &both, None);
        assert_eq!((result.circle_x, result.circle_y), (-1.0, 0.0));
        // the default mode leaves the D-pad alone
        let result = input.configured(&Advanced::default(), &dpad(PadState::UP.bits()), None);
        assert!(result.buttons.contains(PadState::UP) && result.circle_y == 0.0);
    }
    #[test]
    fn explicit_bindings_override_presets_and_virtual_masks_stay_guest_buttons() {
        let settings = Advanced::parse(
            r#"{"button_mapping":"xbox","controller_bindings":{"96":"x","97":"none","19":"zr"}}"#,
        )
        .unwrap();
        let mut input = Input::default();
        input.keys.extend([96, 97, 99, 19]);
        input.axes.insert(19);
        let virtual_input = VirtualInput {
            buttons: PadState::A.bits(),
            ..VirtualInput::default()
        };
        let result = input.configured(&settings, &virtual_input, None);
        assert_eq!(
            result.buttons,
            PadState::A | PadState::X | PadState::Y | PadState::ZR
        );
        // Two physical inputs bound to one guest button must release independently.
        let settings = Advanced::parse(r#"{"controller_bindings":{"96":"a","97":"a"}}"#).unwrap();
        input.keys = [96, 97].into_iter().collect();
        input.axes.clear();
        input.keys.remove(&96);
        assert_eq!(
            input
                .configured(&settings, &VirtualInput::default(), None)
                .buttons,
            PadState::A
        );
    }

    #[test]
    fn sticks_motion_gate_and_device_gyro_have_distinct_paths() {
        let settings = Advanced::parse(r#"{"left_stick":"dpad","stick_motion":true,"gyro_sensitivity":2,"gyro_invert_y":true,"stick_motion_sensitivity":3}"#).unwrap();
        let mut input = Input::default();
        input.state.circle_x = 1.0;
        input.state.c_stick_y = 1.0;
        let motion = Some(MotionSample {
            acceleration: [0.0, -1.0, 0.0],
            angular_velocity: [1.0, 2.0, 3.0],
        });
        let result = input.configured(&settings, &VirtualInput::default(), motion);
        assert_eq!(result.circle_x, 0.0);
        assert!(result.buttons.contains(PadState::RIGHT));
        assert_eq!(result.motion.unwrap().angular_velocity, [2.0, -4.0, 6.0]);
        assert_eq!(result.c_stick_y, 1.0);
        input.keys.insert(106);
        let result = input.configured(&settings, &VirtualInput::default(), motion);
        assert_eq!(result.motion, None);
        assert_eq!(result.tilt, [0.0, -3.0]);
        assert_eq!(result.c_stick_y, 0.0);
        let settings = Advanced {
            motion_enabled: false,
            ..Advanced::default()
        };
        assert_eq!(
            input
                .configured(&settings, &VirtualInput::default(), motion)
                .motion,
            None
        );
    }

    #[test]
    fn turbo_pulses_held_face_buttons_only_while_turbo_is_held() {
        let held = PadState::A | PadState::Y | PadState::L | PadState::UP;
        let pattern: Vec<PadState> = (0..8).map(|frame| turbo(held, true, frame)).collect();
        let face_down: Vec<bool> = pattern.iter().map(|b| b.contains(PadState::A | PadState::Y)).collect();
        assert_eq!(face_down, [true, true, false, false, true, true, false, false]);
        assert!(pattern.iter().all(|b| b.contains(PadState::L | PadState::UP)), "other buttons stay held");
        assert!((0..8).all(|frame| turbo(held, false, frame) == held), "no turbo, no pulse");
        assert!((0..8).all(|frame| turbo(PadState::L, true, frame) == PadState::L), "turbo alone does nothing");
        // through configured: the frame counter drives it
        let settings = Advanced::parse(r#"{"controller_bindings":{"1":"turbo"}}"#).unwrap();
        let mut input = Input::default();
        input.keys.extend([96, 1]);
        let a: Vec<bool> = (0..4).map(|_| input.configured(&settings, &VirtualInput::default(), None).buttons.contains(PadState::A)).collect();
        assert_eq!(a.iter().filter(|down| **down).count(), 2);
    }

    #[test]
    fn blowing_is_heard_only_while_held() {
        let settings = Advanced::parse(r#"{"controller_bindings":{"2":"blow"}}"#).unwrap();
        let mut input = Input::default();
        let blowing = Arc::new(AtomicBool::new(false));
        let mut microphone = BlowMicrophone::new(blowing.clone(), None);
        let mut out = [1.0; 256];
        microphone.sampling(true);
        microphone.read(16364.0, &mut out);
        assert!(out.iter().all(|sample| *sample == 0.0));
        input.keys.insert(2);
        blowing.store(input.held(&settings, &VirtualInput::default(), Binding::Blow), Ordering::Relaxed);
        microphone.read(16364.0, &mut out);
        assert!(out.iter().any(|sample| *sample != 0.0) && out.iter().all(|sample| sample.abs() <= 0.8));
        assert_eq!(input.configured(&settings, &VirtualInput::default(), None).buttons, PadState::empty(), "blow never reaches the pad");
        input.keys.clear();
        blowing.store(input.held(&settings, &VirtualInput::default(), Binding::Blow), Ordering::Relaxed);
        microphone.read(16364.0, &mut out);
        assert!(out.iter().all(|sample| *sample == 0.0));
    }

    /// a stand-in for the handheld's microphone: hears four samples at 16 kHz when opened.
    fn four_samples(heard: Arc<Mutex<Heard>>) -> Option<Box<dyn Send>> {
        heard.lock().unwrap().push(16000.0, &[16384, -16384, 8192, 0]);
        Some(Box::new(()))
    }

    #[test]
    fn the_handheld_microphone_is_heard_while_sampling_and_blowing_overrides_it() {
        let blowing = Arc::new(AtomicBool::new(false));
        let mut microphone = BlowMicrophone::new(blowing.clone(), Some(four_samples));
        let mut out = [1.0; 4];
        microphone.read(16000.0, &mut out);
        assert_eq!(out, [0.0; 4], "nothing heard before sampling");
        microphone.sampling(true);
        assert!(microphone.open.is_some());
        microphone.read(16000.0, &mut out);
        assert_eq!(out, [0.5, -0.5, 0.25, 0.0], "16-bit samples as -1..1, the last waits for its successor");
        microphone.heard.lock().unwrap().push(16000.0, &[16384, -16384, 8192, 0]);
        let mut half = [1.0; 3];
        microphone.read(8000.0, &mut half);
        assert_eq!(half, [0.0, -0.5, 0.0], "read at half the rate every other sample, then dry");
        microphone.heard.lock().unwrap().push(16000.0, &[16384; 8]);
        blowing.store(true, Ordering::Relaxed);
        let mut blown = [0.0; 4];
        microphone.read(16000.0, &mut blown);
        let mut noise = [0.0; 4];
        Noise::new(0.8).read(16000.0, &mut noise);
        assert_eq!(blown, noise, "Blow replaces what the microphone heard");
        blowing.store(false, Ordering::Relaxed);
        microphone.sampling(false);
        assert!(microphone.open.is_none());
        microphone.read(16000.0, &mut out);
        assert_eq!(out, [0.0; 4], "what was heard goes when sampling stops");
    }

    #[test]
    fn what_was_heard_stays_bounded() {
        let mut heard = Heard::default();
        for _ in 0..100 {
            heard.push(32000.0, &[100; 1000]);
        }
        assert!(heard.samples.len() as f64 <= 32000.0 * MOST, "{} samples kept", heard.samples.len());
        let mut out = [0.0; 4];
        heard.take(0.0, 32000.0, &mut out);
        assert!(out.iter().all(|sample| *sample == 100.0 / 32768.0));
    }

    #[test]
    fn cursor_click_release_and_stick_release_do_not_leave_stale_input() {
        let settings = Advanced {
            right_stick: RightStick::Cursor,
            ..Advanced::default()
        };
        let mut input = Input::default();
        let virtual_input = VirtualInput {
            sticks: [Some([0.0, 0.0]), Some([1.0, 1.0])],
            buttons: PadState::ZR.bits(),
            ..VirtualInput::default()
        };
        let result = input.configured(&settings, &virtual_input, None);
        assert_eq!(result.touch, Some((164, 116)));
        assert!(!result.buttons.contains(PadState::ZR));
        assert_eq!((result.c_stick_x, result.c_stick_y), (0.0, 0.0));
        let result = input.configured(&settings, &VirtualInput::default(), None);
        assert_eq!(result.touch, None);
        assert_eq!(input.cursor, [164.0, 116.0]);
    }
}
pub struct Input {
    pub state: InputState,
    pub keys: BTreeSet<i32>,
    pub axes: BTreeSet<i32>,
    /// Keys/axes that went down, and the touch made, since the last frame: a press and
    /// release between two frames still reaches the game for one (`latch_short_presses`).
    pub latched: BTreeSet<i32>,
    pub latched_touch: Option<(u16, u16)>,
    /// Presses that went down and up between two frames, for the benchmark line.
    pub short_presses: u32,
    /// Hotkeys down at the last `hotkeys` call, so holding one does not repeat it.
    held_hotkeys: BTreeSet<i32>,
    /// Fast-forward toggle keys down at the last `toggle_fast_forward` call.
    held_toggles: BTreeSet<i32>,
    /// Fast-forward switched on by the toggle binding.
    toggled: bool,
    /// `configured` calls, one an emulation frame, for the turbo pulse.
    frame: u32,
    #[cfg(target_os = "android")]
    pub finger: Option<i32>,
    pub cursor: [f32; 2],
}
impl Default for Input {
    fn default() -> Self {
        Self {
            state: InputState::default(),
            keys: BTreeSet::new(),
            axes: BTreeSet::new(),
            latched: BTreeSet::new(),
            latched_touch: None,
            short_presses: 0,
            held_hotkeys: BTreeSet::new(),
            held_toggles: BTreeSet::new(),
            toggled: false,
            frame: 0,
            #[cfg(target_os = "android")]
            finger: None,
            cursor: [160.0, 120.0],
        }
    }
}
impl Input {
    /// Fast-forward is on while its key is held or after the toggle key was pressed an odd number of times.
    pub fn fast_forward(&self, settings: &Advanced, virtual_input: &VirtualInput) -> bool {
        self.toggled || self.held(settings, virtual_input, Binding::FastForward)
    }
    /// Flips the fast-forward toggle once per press of its key, however long held; call once a frame
    /// before `configured`. Returns the new state when it changed.
    pub fn toggle_fast_forward(&mut self, settings: &Advanced, virtual_input: &VirtualInput) -> Option<bool> {
        let held: BTreeSet<i32> = self.keys.union(&virtual_input.keys).chain(&self.axes)
            .filter(|code| settings.binding(**code) == Some(Binding::FastForwardToggle)).copied().collect();
        let pressed = held.iter().chain(&self.latched)
            .any(|code| settings.binding(*code) == Some(Binding::FastForwardToggle) && !self.held_toggles.contains(code));
        self.held_toggles = held;
        if pressed { self.toggled = !self.toggled; Some(self.toggled) } else { None }
    }
    /// Whether a key bound to `binding` is down.
    pub fn held(&self, settings: &Advanced, virtual_input: &VirtualInput, binding: Binding) -> bool {
        self.keys.union(&virtual_input.keys).chain(&self.axes)
            .any(|code| settings.binding(*code) == Some(binding))
    }
    /// Hotkeys that went down since the last call, each once per press however long it is held;
    /// call before `configured`, which forgets the presses already released.
    pub fn hotkeys(&mut self, settings: &Advanced, virtual_input: &VirtualInput) -> Vec<&'static str> {
        let held: BTreeSet<i32> = self.keys.union(&virtual_input.keys).chain(&self.axes)
            .filter(|code| settings.binding(**code).is_some_and(|b| b.hotkey().is_some())).copied().collect();
        let fired = held.iter().chain(&self.latched).filter(|code| !self.held_hotkeys.contains(code))
            .filter_map(|code| settings.binding(*code)?.hotkey()).collect::<BTreeSet<_>>().into_iter().collect();
        self.held_hotkeys = held;
        fired
    }

    pub fn configured(
        &mut self,
        settings: &Advanced,
        virtual_input: &VirtualInput,
        motion: Option<MotionSample>,
    ) -> InputState {
        let mut input = self.state;
        self.frame = self.frame.wrapping_add(1);
        let turbo_held = self.held(settings, virtual_input, Binding::Turbo);
        let short: Vec<i32> = self.latched.iter().filter(|code| !self.keys.contains(code) && !self.axes.contains(code)).copied().collect();
        self.short_presses += short.len() as u32;
        let latched_touch = self.latched_touch.take();
        self.latched.clear();
        let short = if settings.latch_short_presses { short } else { Vec::new() };
        input.buttons = PadState::from_bits_truncate(virtual_input.buttons);
        let selected_gate = settings.tilt_button.keycode();
        let gated = settings.stick_motion && settings.stick_motion_gate;
        let mut motion_gate = selected_gate.is_none()
            || (settings.tilt_button.guest_bits() & virtual_input.buttons != 0);
        // keys bound to a stick direction, summed per stick; opposite keys cancel
        let mut pushed = [[0.0f32; 2]; 2];
        for code in self.keys.union(&virtual_input.keys).chain(&self.axes).chain(&short) {
            let gate_key = settings.binding(*code).is_none_or(|b| !matches!(b, Binding::FastForward | Binding::FastForwardToggle | Binding::Turbo | Binding::Blow) && b.hotkey().is_none())
                && (selected_gate == Some(*code)
                    || settings.controller_bindings.get(code) == Some(&Binding::MotionGate));
            motion_gate |= gate_key;
            if let Some((stick, x, y)) = settings.binding(*code).and_then(Binding::stick_push) {
                pushed[stick][0] += x;
                pushed[stick][1] += y;
            }
            if let Some(binding) = settings.binding(*code) {
                if !(gated && gate_key) {
                    input.buttons |= PadState::from_bits_truncate(binding.bits());
                }
            }
        }
        if gated && motion_gate {
            input.buttons.remove(PadState::from_bits_truncate(
                settings.tilt_button.guest_bits(),
            ));
        }
        let [left_x, left_y] = virtual_input.sticks[0]
            .unwrap_or([input.circle_x, input.circle_y])
            .map(|v| settings.axis(v));
        let [right_x, right_y] = virtual_input.sticks[1]
            .unwrap_or([input.c_stick_x, input.c_stick_y])
            .map(|v| settings.axis(v));
        // a held direction key wins over the stick, like a full push; ponytail: diagonals are not normalised
        let pick = |stick: [f32; 2], push: [f32; 2]| if push == [0.0, 0.0] { stick } else { push.map(|v| v.clamp(-1.0, 1.0)) };
        [input.circle_x, input.circle_y] = pick([left_x, left_y], pushed[0]);
        [input.c_stick_x, input.c_stick_y] = pick([right_x, right_y], pushed[1]);
        if settings.dpad_mode == DpadMode::CirclePad {
            // the physical D-pad is a full push of the Circle Pad, diagonals normalised; like a direction key it wins over the stick
            let held = |bit| if input.buttons.contains(bit) { 1.0f32 } else { 0.0 };
            let push = [held(PadState::RIGHT) - held(PadState::LEFT), held(PadState::UP) - held(PadState::DOWN)];
            input.buttons.remove(PadState::UP | PadState::DOWN | PadState::LEFT | PadState::RIGHT);
            if push != [0.0, 0.0] {
                let length = (push[0] * push[0] + push[1] * push[1]).sqrt();
                [input.circle_x, input.circle_y] = push.map(|v| v / length);
            }
        }
        let [left_x, left_y] = [input.circle_x, input.circle_y];
        if settings.left_stick == LeftStick::Dpad {
            input.buttons |= zakuro_core::services::hid::directions(
                left_x,
                left_y,
                [
                    PadState::RIGHT,
                    PadState::LEFT,
                    PadState::UP,
                    PadState::DOWN,
                ],
            );
            input.circle_x = 0.0;
            input.circle_y = 0.0;
        }
        input.buttons = turbo(input.buttons, turbo_held, self.frame);
        input.touch = virtual_input.touch.or(input.touch).or(latched_touch.filter(|_| settings.latch_short_presses));
        input.motion = motion
            .filter(|_| settings.motion_enabled)
            .map(|mut sample| {
                sample.angular_velocity = settings.gyro(sample.angular_velocity);
                sample
            });
        let stick_motion = settings.stick_motion && (!settings.stick_motion_gate || motion_gate);
        if stick_motion {
            input.motion = None;
            input.tilt = [
                right_x
                    * settings.stick_motion_sensitivity
                    * if settings.reverse_tilt_x { -1.0 } else { 1.0 },
                -right_y
                    * settings.stick_motion_sensitivity
                    * if settings.reverse_tilt_y { -1.0 } else { 1.0 },
            ];
            input.c_stick_x = 0.0;
            input.c_stick_y = 0.0;
        } else if settings.right_stick == RightStick::Cursor {
            self.cursor[0] =
                (self.cursor[0] + right_x * settings.cursor_speed * 4.0).clamp(0.0, 319.0);
            self.cursor[1] =
                (self.cursor[1] - right_y * settings.cursor_speed * 4.0).clamp(0.0, 239.0);
            if input.buttons.contains(PadState::ZR) {
                input.touch = Some((self.cursor[0] as u16, self.cursor[1] as u16));
            }
            input.buttons.remove(PadState::ZR);
            input.c_stick_x = 0.0;
            input.c_stick_y = 0.0;
        }
        input
    }
}
