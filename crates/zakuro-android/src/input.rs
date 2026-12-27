//! Platform-independent controller mapping and motion/cursor configuration.
use crate::settings::{Advanced, Binding, DpadMode, LeftStick, RightStick, TouchBindings};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use zakuro_core::microphone::{Microphone, Noise};
use zakuro_core::services::hid::{InputState, MotionSample, PadState};

/// Whether a key is the emulator's to take; any other falls back to Android. `binding` is None
/// for a key with a touch spot, so that is asked too.
pub fn accepts(settings: &Advanced, code: i32) -> bool {
    settings.touch_bindings.contains_key(&code) || settings.binding(code).is_some() || settings.uses_chord(code) || settings.tilt_button.keycode() == Some(code)
}

/// With the Turbo key held, A, B, X and Y pulse 2 frames down, 2 up: 15 presses a second at 60 fps.
pub fn turbo(buttons: PadState, held: bool, frame: u32) -> PadState {
    if held && frame % 4 >= 2 { buttons - (PadState::A | PadState::B | PadState::X | PadState::Y) } else { buttons }
}

/// How far behind the handheld's microphone a game may fall, in seconds, before the oldest of what it heard goes, down to KEEP.
const MOST: f64 = 0.25;
const KEEP: f64 = 0.05;

/// EnlargeScreen held shorter than this stays as it switched, longer it goes back on release.
const TAP: Duration = Duration::from_millis(300);

/// How close to the bottom screen's edge a dragged stylus goes before it lifts and starts again.
const EDGE: f32 = 10.0;

/// The finger that may be swiping the quick menu in from the left edge. Only one that came down there, off the
/// bottom screen, is followed; the Java side has the same rule for the on-screen console (QuickMenu.swipe).
#[cfg(any(test, target_os = "android"))]
#[derive(Default)]
pub struct EdgeSwipe {
    /// its pointer id, where it came down, how far it must go, and whether it has opened the menu.
    finger: Option<(i32, f32, f32, f32, bool)>,
}
#[cfg(any(test, target_os = "android"))]
impl EdgeSwipe {
    /// The first finger came down. `edge` is how wide the zone is, 0 turns the swipe off; `on_screen` says the
    /// finger is on the bottom screen, whose touches are always the game's.
    pub fn down(&mut self, (edge, drag): (f32, f32), id: i32, x: f32, y: f32, on_screen: bool) {
        self.finger = (edge > 0.0 && (0.0..edge).contains(&x) && !on_screen).then_some((id, x, y, drag, false));
    }
    /// Whether this move opens the menu. One that goes up or down instead is the game's from here on.
    pub fn moved(&mut self, id: i32, x: f32, y: f32) -> bool {
        let Some((finger, from_x, from_y, drag, opened)) = &mut self.finger else {
            return false;
        };
        if *finger != id || *opened {
            return false;
        }
        let (dx, dy) = (x - *from_x, (y - *from_y).abs());
        *opened = dx >= *drag && dx >= 2.0 * dy;
        let open = *opened;
        if !open && 2.0 * dy > dx.max(*drag) {
            self.finger = None;
        }
        open
    }
    /// Whether the finger is kept from the game: while it may still open the menu, and until it lifts once it has.
    pub fn holds(&self, id: i32) -> bool {
        self.finger.is_some_and(|finger| finger.0 == id)
    }
    pub fn up(&mut self) {
        self.finger = None;
    }
}

/// Who held the stylus down in the last frame.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Pen {
    #[default]
    Up,
    /// a finger.
    Finger,
    /// the ZR tap of the cursor.
    Cursor,
    /// the HoldStylus key.
    Hold,
    /// the right stick, dragging.
    Drag,
    /// a key of touch_bindings.
    Spot(i32),
}
impl Pen {
    /// whether going from this to another lifts the stylus for a frame, so the game sees two
    /// touches and not a drag between them. finger and ZR tap go on as they always did.
    fn lifts(self, next: Pen) -> bool {
        let mine = |pen| !matches!(pen, Pen::Up | Pen::Finger | Pen::Cursor);
        self != Pen::Up && next != Pen::Up && self != next && (mine(self) || mine(next))
    }
}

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

/// The handheld's microphone while it is open, shared with the loop that runs the game, which closes it
/// whenever the game does not run.
#[derive(Default)]
pub struct Line {
    open: Option<Box<dyn Send>>,
    /// the game samples, and the microphone is to be opened at the next read.
    wanted: bool,
    closed: bool,
    /// a helper thread is opening it: an input takes too long to open for the game's thread.
    opening: bool,
    /// goes up when what is being opened is no longer wanted.
    ticket: u64,
}
impl Line {
    /// Closes the microphone, or lets the game's next read open it again.
    #[cfg(any(test, target_os = "android"))]
    pub fn close(&mut self, closed: bool) {
        self.closed = closed;
        if closed && self.let_go() {
            self.wanted = true;
        }
    }
    /// Closes it, on a helper thread too, or drops what is being opened. Whether there was either.
    fn let_go(&mut self) -> bool {
        let had = self.open.is_some() || std::mem::take(&mut self.opening);
        self.ticket += 1;
        if let Some(open) = self.open.take() {
            std::thread::spawn(move || drop(open));
        }
        had
    }
}

/// The game's microphone on Android: the handheld's own while the game samples when listen is given, else silence,
/// and noise over it while the Blow key is held.
pub struct BlowMicrophone {
    blowing: Arc<AtomicBool>,
    noise: Noise,
    listen: Option<Listen>,
    pub line: Arc<Mutex<Line>>,
    heard: Arc<Mutex<Heard>>,
    /// where between the first two samples heard the next one read falls.
    position: f64,
}
impl BlowMicrophone {
    pub fn new(blowing: Arc<AtomicBool>, listen: Option<Listen>) -> Self {
        // a breath on a microphone is about as loud as it gets, as the desktop's
        Self { blowing, noise: Noise::new(zakuro_core::clip::BREATH), listen, line: Arc::default(), heard: Arc::default(), position: 0.0 }
    }
    /// Opens the microphone if the game waits for it and may have it, on nothing heard before. The game hears
    /// silence until it is open.
    fn open(&mut self) {
        let Ok(mut line) = self.line.lock() else { return };
        if line.wanted && !line.closed {
            line.wanted = false;
            let Some(listen) = self.listen else { return };
            // its own, so one dropped meanwhile cannot be heard
            self.heard = Arc::default();
            self.position = 0.0;
            line.opening = true;
            let (ticket, shared, heard) = (line.ticket, self.line.clone(), self.heard.clone());
            std::thread::spawn(move || {
                let open = listen(heard);
                let Ok(mut line) = shared.lock() else { return };
                if line.ticket == ticket {
                    (line.opening, line.open) = (false, open);
                }
            });
        }
    }
}
impl Microphone for BlowMicrophone {
    fn sampling(&mut self, on: bool) {
        if let Ok(mut line) = self.line.lock() {
            if !on {
                line.let_go();
            }
            line.wanted = on && line.open.is_none() && !line.opening;
        }
        if on {
            self.open();
        } else {
            if let Ok(mut heard) = self.heard.lock() {
                *heard = Heard::default();
            }
            self.position = 0.0;
        }
    }
    fn read(&mut self, rate: f64, out: &mut [f32]) {
        self.open();
        // taken while blowing too, so the microphone does not fall behind meanwhile
        match self.heard.lock() {
            Ok(mut heard) => self.position = heard.take(self.position, rate, out),
            Err(_) => out.fill(0.0),
        }
        if self.blowing.load(Ordering::Relaxed) {
            self.noise.read(rate, out);
        }
    }
    fn hears_room(&self) -> bool {
        self.listen.is_some()
    }
    fn blowing(&self) -> bool {
        self.blowing.load(Ordering::Relaxed)
    }
}

#[derive(Clone, Default)]
pub struct VirtualInput {
    pub buttons: u32,
    pub touch: Option<(u16, u16)>,
    /// a finger on a screen of the on-screen console, as a share of the main window.
    pub screen: Option<[f32; 2]>,
    /// where a finger on a screen of the console or the second display is, which wins over every other touch.
    pub over: Option<(u16, u16)>,
    pub sticks: [Option<[f32; 2]>; 2],
    pub keys: BTreeSet<i32>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU32;
    #[test]
    fn the_edge_swipe_opens_only_on_a_clear_drag_from_the_edge_off_the_bottom_screen() {
        const ON: (f32, f32) = (24.0, 48.0);
        let mut swipe = EdgeSwipe::default();
        swipe.down(ON, 7, 5.0, 100.0, false);
        assert!(swipe.holds(7) && !swipe.holds(8));
        assert!(!swipe.moved(7, 5.0, 100.0) && !swipe.moved(7, 52.0, 100.0) && !swipe.moved(8, 500.0, 100.0));
        assert!(swipe.moved(7, 53.0, 124.0), "far enough and flat enough");
        assert!(!swipe.moved(7, 200.0, 100.0), "once per swipe");
        assert!(swipe.holds(7), "the rest of the swipe is no touch");
        swipe.up();
        assert!(!swipe.holds(7));
        // on the bottom screen, off the edge, or turned off: never followed
        for (limits, x, on_screen) in [(ON, 5.0, true), (ON, 24.0, false), ((0.0, 48.0), 0.0, false)] {
            swipe.down(limits, 1, x, 100.0, on_screen);
            assert!(!swipe.holds(1) && !swipe.moved(1, 500.0, 100.0));
        }
        // up or down: let go to the game, and too late to open afterwards
        swipe.down(ON, 1, 5.0, 100.0, false);
        assert!(!swipe.moved(1, 10.0, 130.0) && !swipe.holds(1) && !swipe.moved(1, 500.0, 130.0));
        // a steep diagonal is no swipe either
        swipe.down(ON, 1, 5.0, 100.0, false);
        assert!(!swipe.moved(1, 65.0, 131.0) && !swipe.holds(1));
    }
    #[test]
    fn a_pause_keeps_the_swipe_from_the_game_and_leaves_no_tap_for_the_resume() {
        let settings = Advanced::default();
        assert!(settings.latch_short_presses);
        let mut input = Input::default();
        input.edge.down((24.0, 48.0), 3, 5.0, 100.0, false);
        assert!(input.edge.moved(3, 60.0, 100.0));
        input.keys.insert(96);
        input.latched_touch = Some((1, 1));
        input.let_go_all();
        assert!(input.edge.holds(3) && !input.edge.moved(3, 900.0, 100.0), "still swiping, and it opens nothing more");
        assert!(input.keys.is_empty() && input.latched_touch.is_none());
        input.edge.up();
        assert!(!input.edge.holds(3));
        // another finger tapped under the menu
        input.latched_touch = Some((10, 20));
        input.unpaused();
        assert_eq!(input.configured(&settings, &VirtualInput::default(), None).touch, None);
    }
    #[test]
    fn no_layout_opens_the_menu_from_its_bottom_screen() {
        for layout in ["stacked", "side_by_side", "large_top", "hybrid", "inset", "top_only", "bottom_only"] {
            for swapped in [false, true] {
                let settings = Advanced::parse(&format!(r#"{{"layout":"{layout}","swap_screens":{swapped}}}"#)).unwrap();
                for y in (0..1080).step_by(27) {
                    for x in [0.0, 12.0, 23.0] {
                        let y = y as f32;
                        let on_screen = crate::geometry::touch(&settings, 1920, 1080, x, y).is_some();
                        let mut swipe = EdgeSwipe::default();
                        swipe.down((24.0, 48.0), 0, x, y, on_screen);
                        assert_eq!(swipe.moved(0, x + 60.0, y), !on_screen, "{layout} {swapped} {x} {y}");
                    }
                }
            }
        }
    }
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
    fn what_a_press_switched_on_outlasts_a_pause_and_what_is_held_does_not() {
        let settings = Advanced::parse(r#"{"controller_bindings":{"106":"fast_forward_toggle","107":"fast_forward","99":"enlarge_screen"}}"#).unwrap();
        let none = VirtualInput::default();
        let start = Instant::now();
        let mut input = Input::default();
        input.keys.insert(106);
        assert_eq!(input.toggle_fast_forward(&settings, &none), Some(true));
        // a tap leaves the screen big
        input.keys.insert(99);
        assert!(input.enlarge(&settings, &none, start));
        input.keys.clear();
        assert!(input.enlarge(&settings, &none, start + Duration::from_millis(80)));
        input.let_go_all();
        assert_eq!(input.toggle_fast_forward(&settings, &none), None);
        assert_eq!(input.speed(&settings, &none), settings.fast_forward_speed);
        assert!(input.enlarge(&settings, &none, start + Duration::from_secs(1)));
        // the keys were bound anew under the menu, or given a touch spot
        assert!(!input.drop_unbound(&settings));
        for json in [r#"{}"#, r#"{"controller_bindings":{"106":"fast_forward_toggle","99":"enlarge_screen"},"touch_bindings":{"106":[1,2],"99":[3,4]}}"#] {
            let mut input = Input { toggled: true, enlarged: true, ..Input::default() };
            let settings = Advanced::parse(json).unwrap();
            assert!(input.drop_unbound(&settings) && !input.drop_unbound(&settings));
            assert_eq!(input.speed(&settings, &none), settings.speed_limit);
            assert!(!input.enlarge(&settings, &none, start));
        }
        // held while it pauses: as before the press
        input.keys.insert(99);
        assert!(!input.enlarge(&settings, &none, start + Duration::from_secs(2)));
        input.let_go_all();
        assert!(input.enlarge(&settings, &none, start + Duration::from_secs(3)));
        // and held fast-forward ends with the key
        let mut held = Input::default();
        held.keys.insert(107);
        assert!(held.fast_forward(&settings, &none));
        held.let_go_all();
        assert!(!held.fast_forward(&settings, &none));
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
    fn a_stored_combination_does_nothing_and_takes_no_action_away() {
        let settings = Advanced::parse(r#"{"controller_bindings":{"96+97":"quick_save","1+2":"screenshot"}}"#).unwrap();
        let none = VirtualInput::default();
        let mut input = Input::default();
        assert!(!accepts(&settings, 1));
        input.keys.extend([1, 2, 96, 97]);
        assert!(input.hotkeys(&settings, &none).is_empty());
        assert_eq!(input.configured(&settings, &none, None).buttons, PadState::A | PadState::B);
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
        until(|| microphone.line.lock().unwrap().open.is_some());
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
        assert!(microphone.line.lock().unwrap().open.is_none());
        microphone.read(16000.0, &mut out);
        assert_eq!(out, [0.0; 4], "what was heard goes when sampling stops");
    }

    /// waits for the helper thread.
    fn until(done: impl Fn() -> bool) {
        let since = Instant::now();
        while !done() {
            assert!(since.elapsed() < Duration::from_secs(5), "the helper thread did not get there");
            std::thread::yield_now();
        }
    }

    /// (microphones open now, all there were), and whether opening one may return.
    static OPEN: (AtomicU32, AtomicU32, AtomicBool) = (AtomicU32::new(0), AtomicU32::new(0), AtomicBool::new(true));
    struct Counted;
    impl Drop for Counted {
        fn drop(&mut self) {
            OPEN.0.fetch_sub(1, Ordering::SeqCst);
        }
    }
    fn counted(heard: Arc<Mutex<Heard>>) -> Option<Box<dyn Send>> {
        while !OPEN.2.load(Ordering::SeqCst) {
            std::thread::yield_now();
        }
        heard.lock().unwrap().push(16000.0, &[8192; 4]);
        OPEN.0.fetch_add(1, Ordering::SeqCst);
        OPEN.1.fetch_add(1, Ordering::SeqCst);
        Some(Box::new(Counted))
    }

    #[test]
    fn the_handheld_microphone_is_closed_while_the_game_does_not_run() {
        let mut microphone = BlowMicrophone::new(Arc::default(), Some(counted));
        let line = microphone.line.clone();
        let close = |closed| line.lock().unwrap().close(closed);
        let counts = |open, all| until(|| (OPEN.0.load(Ordering::SeqCst), OPEN.1.load(Ordering::SeqCst)) == (open, all));
        let is_open = || line.lock().unwrap().open.is_some();
        let mut out = [1.0; 2];
        // a game that does not sample never opens it
        close(true);
        close(false);
        microphone.read(16000.0, &mut out);
        assert!(!line.lock().unwrap().opening);
        counts(0, 0);
        microphone.sampling(true);
        until(is_open);
        counts(1, 1);
        close(true);
        assert!(!is_open(), "closed under the menu");
        counts(0, 1);
        // a state loaded there starts the sampling again
        microphone.sampling(true);
        assert!(!is_open() && !line.lock().unwrap().opening, "and stays closed");
        microphone.heard.lock().unwrap().push(16000.0, &[-8192; 4]);
        close(false);
        microphone.read(16000.0, &mut out);
        until(is_open);
        counts(1, 2);
        microphone.read(16000.0, &mut out);
        assert_eq!(out, [0.25; 2], "open again, with nothing from before");
        close(true);
        microphone.sampling(false);
        close(false);
        microphone.read(16000.0, &mut out);
        assert!(!line.lock().unwrap().opening, "the game stopped sampling meanwhile");
        counts(0, 2);
        // the menu comes up while a slow one is still opening: the game's thread does not wait, and it
        // is closed as soon as it is there
        OPEN.2.store(false, Ordering::SeqCst);
        microphone.sampling(true);
        microphone.sampling(true);
        microphone.read(16000.0, &mut out);
        assert_eq!((out, is_open()), ([0.0; 2], false), "silence while it opens");
        close(true);
        OPEN.2.store(true, Ordering::SeqCst);
        counts(0, 3);
        assert!(!is_open());
        // and the game still waits for it
        close(false);
        microphone.read(16000.0, &mut out);
        until(is_open);
        counts(1, 4);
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
    fn a_key_with_a_touch_spot_is_taken_and_one_with_nothing_is_not() {
        // F1 has a spot only, A has a spot and a button, L2 and the hat have spots and arrive as axes too
        let mut settings = Advanced::parse(r#"{"touch_bindings":{"131":[10,20],"96":[30,40],"104":[50,60],"19":[70,80]}}"#).unwrap();
        for code in [131, 96, 104, 19, 97] {
            assert!(accepts(&settings, code), "{code}");
        }
        assert!(!accepts(&settings, 132));
        // a spot sent to the running game counts at once
        Input::default().set_touch_bindings(&mut settings.touch_bindings, [(132, [1, 2])].into());
        assert!(accepts(&settings, 132));
        assert!(!accepts(&settings, 131));
    }

    /// Key events as runtime.rs notes them, then a frame: the bottom screen's share of a 1280x720 window.
    #[test]
    fn enlarging_changes_the_layout_by_the_keys_own_time_however_long_a_frame_takes() {
        use crate::geometry::{enlarged, places};
        for layout in ["inset", "stacked"] {
            let settings = Advanced::parse(&format!(r#"{{"layout":"{layout}","controller_bindings":{{"99":"enlarge_screen"}}}}"#)).unwrap();
            let none = VirtualInput::default();
            let start = Instant::now();
            let mut input = Input::default();
            // one frame a second; events (down, ms) that arrived since the last one
            let mut frame = |second: u64, events: &[(bool, i64)]| {
                for &(down, ms) in events {
                    if down { input.keys.insert(99); input.latched.insert(99); } else { input.keys.remove(&99); }
                    input.timed(99, down, ms * 1_000_000);
                }
                let big = input.enlarge(&settings, &none, start + Duration::from_secs(second));
                input.configured(&settings, &none, None);
                let shown = places(&enlarged(&settings, big), 1280, 720, false);
                shown.iter().find(|(_, shown)| *shown == zakuro_gpu::backend::Shown::Bottom).map(|(v, _)| v.width * v.height).unwrap()
            };
            let small = frame(0, &[]);
            // a tap seen down in one frame and up in the next stays
            assert!(frame(1, &[(true, 1000)]) > small, "{layout}");
            assert!(frame(2, &[(false, 1080)]) > small, "{layout}: a tap");
            // a tap inside one frame takes it back
            assert_eq!(frame(3, &[(true, 3000), (false, 3080)]), small, "{layout}: a tap within a frame");
            // a hold shows while held and goes on release
            assert!(frame(4, &[(true, 4000)]) > small, "{layout}");
            assert!(frame(5, &[]) > small, "{layout}");
            assert_eq!(frame(6, &[(false, 6000)]), small, "{layout}: a hold");
            // a hold over within one frame changes nothing
            assert_eq!(frame(7, &[(true, 6100), (false, 6900)]), small, "{layout}");
        }
    }

    #[test]
    fn enlarge_screen_holds_while_held_and_a_short_press_toggles() {
        let settings = Advanced::parse(r#"{"controller_bindings":{"106":"enlarge_screen"}}"#).unwrap();
        let none = VirtualInput::default();
        let start = Instant::now();
        let mut input = Input::default();
        let at = |input: &mut Input, down: bool, ms: u64| {
            if down { input.keys.insert(106); } else { input.keys.remove(&106); }
            input.enlarge(&settings, &none, start + Duration::from_millis(ms))
        };
        assert!(!at(&mut input, false, 0));
        // held long: big while held, back on release
        assert!(at(&mut input, true, 10));
        assert!(at(&mut input, true, 500));
        assert!(!at(&mut input, false, 510));
        // short press: stays big until the next short press
        assert!(at(&mut input, true, 1000));
        assert!(at(&mut input, false, 1299));
        assert!(!at(&mut input, true, 2000));
        assert!(!at(&mut input, false, 2100));
        // holding it while big shows the normal screens until release
        at(&mut input, true, 3000);
        at(&mut input, false, 3100);
        assert!(!at(&mut input, true, 4000));
        assert!(at(&mut input, false, 5000));
        at(&mut input, true, 6000);
        at(&mut input, false, 6100);
        // a press and release between two frames toggles too
        input.latched.insert(106);
        assert!(at(&mut input, false, 7000));
        assert!(input.configured(&settings, &none, None).buttons.is_empty());
    }

    fn stick(x: f32, y: f32) -> VirtualInput {
        VirtualInput { sticks: [None, Some([x, y])], ..VirtualInput::default() }
    }

    #[test]
    fn stylus_drag_starts_at_the_centre_lifts_at_the_edge_and_a_finger_wins() {
        let settings = Advanced { right_stick: RightStick::StylusDrag, cursor_speed: 5.0, ..Advanced::default() };
        let mut input = Input::default();
        let run = |input: &mut Input, virtual_input: &VirtualInput| input.configured(&settings, virtual_input, None);
        assert_eq!(run(&mut input, &stick(0.0, 0.0)).touch, None);
        // full right, 20 pixels a frame: centre, seven steps, up at the edge, centre again
        let touches: Vec<_> = (0..11).map(|_| run(&mut input, &stick(1.0, 0.0))).map(|s| { assert_eq!(s.c_stick_x, 0.0); s.touch.map(|t| t.0) }).collect();
        assert_eq!(touches, [Some(160), Some(180), Some(200), Some(220), Some(240), Some(260), Some(280), Some(300), None, Some(160), Some(180)]);
        // up on the stick is up on the screen
        assert_eq!(run(&mut input, &stick(0.0, 0.0)).touch, None);
        assert_eq!(run(&mut input, &stick(0.0, 1.0)).touch, Some((160, 120)));
        assert_eq!(run(&mut input, &stick(0.0, 1.0)).touch, Some((160, 100)));
        // a finger takes over at once after a lift, and the stick starts again at the centre after one
        let both = VirtualInput { touch: Some((5, 5)), ..stick(1.0, 0.0) };
        assert_eq!(run(&mut input, &both).touch, None);
        assert_eq!(run(&mut input, &both).touch, Some((5, 5)));
        let over = VirtualInput { over: Some((7, 7)), ..both.clone() };
        assert_eq!(run(&mut input, &over).touch, Some((7, 7)), "a finger moving on");
        assert_eq!(run(&mut input, &stick(1.0, 0.0)).touch, None);
        assert_eq!(run(&mut input, &stick(1.0, 0.0)).touch, Some((160, 120)));
    }

    #[test]
    fn hold_stylus_keeps_the_stylus_down_at_the_cursor_and_a_finger_wins() {
        let settings = Advanced::parse(r#"{"right_stick":"cursor","controller_bindings":{"107":"hold_stylus"}}"#).unwrap();
        let mut input = Input::default();
        input.keys.insert(107);
        assert_eq!(input.configured(&settings, &VirtualInput::default(), None).touch, Some((160, 120)));
        // the cursor moves with the stylus down
        let moved = input.configured(&settings, &stick(1.0, 0.0), None);
        assert_eq!(moved.touch, Some((164, 120)));
        assert!(moved.buttons.is_empty());
        let finger = VirtualInput { over: Some((9, 9)), ..VirtualInput::default() };
        assert_eq!(input.configured(&settings, &finger, None).touch, None);
        assert_eq!(input.configured(&settings, &finger, None).touch, Some((9, 9)));
        assert_eq!(input.configured(&settings, &VirtualInput::default(), None).touch, None);
        assert_eq!(input.configured(&settings, &VirtualInput::default(), None).touch, Some((164, 120)));
        input.keys.clear();
        assert_eq!(input.configured(&settings, &VirtualInput::default(), None).touch, None);
        // only the cursor has somewhere to put it
        input.keys.insert(107);
        let c_stick = Advanced { right_stick: RightStick::CStick, ..settings };
        assert_eq!(input.configured(&c_stick, &VirtualInput::default(), None).touch, None);
    }

    #[test]
    fn touch_bindings_touch_while_held_and_the_last_pressed_wins() {
        let mut settings = Advanced::parse(r#"{"touch_bindings":{"96":[10,20],"97":[30,40]},"controller_bindings":{"96":"quick_save"}}"#).unwrap();
        let none = VirtualInput::default();
        let mut input = Input::default();
        let run = |input: &mut Input, settings: &Advanced| input.configured(settings, &none, None);
        input.keys.insert(97);
        assert!(input.hotkeys(&settings, &none).is_empty());
        let state = run(&mut input, &settings);
        assert_eq!((state.touch, state.buttons), (Some((30, 40)), PadState::empty()));
        // the second takes over after a lift, and gives back when released
        input.keys.insert(96);
        assert!(input.hotkeys(&settings, &none).is_empty(), "a touch key runs no hotkey");
        assert_eq!(run(&mut input, &settings).touch, None);
        assert_eq!(run(&mut input, &settings).touch, Some((10, 20)));
        input.keys.remove(&96);
        assert_eq!(run(&mut input, &settings).touch, None);
        assert_eq!(run(&mut input, &settings).touch, Some((30, 40)));
        // a short press while another holds still arrives
        input.latched.insert(96);
        assert_eq!(run(&mut input, &settings).touch, None);
        assert_eq!(run(&mut input, &settings).touch, Some((10, 20)));
        assert_eq!(run(&mut input, &settings).touch, None);
        assert_eq!(run(&mut input, &settings).touch, Some((30, 40)));
        // a changed or removed spot lets go until the key is pressed again, and presses no button
        let mut bindings = settings.touch_bindings.clone();
        input.set_touch_bindings(&mut bindings, TouchBindings::from([(97, [50, 60])]));
        settings.touch_bindings = bindings;
        assert_eq!(run(&mut input, &settings).touch, None);
        assert_eq!(run(&mut input, &settings).touch, None);
        input.keys.clear();
        run(&mut input, &settings);
        input.keys.insert(97);
        assert_eq!(run(&mut input, &settings).touch, Some((50, 60)));
        let mut bindings = settings.touch_bindings.clone();
        input.set_touch_bindings(&mut bindings, TouchBindings::new());
        settings.touch_bindings = bindings;
        let state = run(&mut input, &settings);
        assert_eq!((state.touch, state.buttons), (None, PadState::empty()));
        // no finger is overridden
        input.keys.clear();
        run(&mut input, &settings);
        settings.touch_bindings.insert(96, [10, 20]);
        input.keys.insert(96);
        let finger = VirtualInput { touch: Some((1, 1)), ..VirtualInput::default() };
        assert_eq!(input.configured(&settings, &finger, None).touch, Some((1, 1)));
    }

    #[test]
    fn slow_motion_runs_while_held_and_fast_forward_wins() {
        let mut settings = Advanced::parse(r#"{"controller_bindings":{"104":"slow_motion","105":"fast_forward"}}"#).unwrap();
        let none = VirtualInput::default();
        let mut input = Input::default();
        assert_eq!(input.speed(&settings, &none), 100);
        input.keys.insert(104);
        assert_eq!(input.speed(&settings, &none), 50);
        assert!(input.configured(&settings, &none, None).buttons.is_empty());
        input.keys.insert(105);
        assert_eq!(input.speed(&settings, &none), 150);
        input.keys.remove(&105);
        settings.speed_limit = 30;
        assert_eq!(input.speed(&settings, &none), 30);
        settings.speed_limit = 0;
        assert_eq!(input.speed(&settings, &none), 50);
        input.keys.clear();
        assert_eq!(input.speed(&settings, &none), 0);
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
    /// Android's time, ns, each key or axis bit went down at, and how long those let go since the last frame were down.
    down_at: BTreeMap<i32, i64>,
    lasted: BTreeMap<i32, Duration>,
    /// Presses that went down and up between two frames, for the benchmark line.
    pub short_presses: u32,
    /// Hotkey binding identities down at the last `hotkeys` call, so holding one does not repeat it.
    held_hotkeys: BTreeSet<String>,
    /// Fast-forward toggle binding identities down at the last `toggle_fast_forward` call.
    held_toggles: BTreeSet<String>,
    /// Fast-forward switched on by the toggle binding.
    toggled: bool,
    /// Complete overlapping chords stay selected until all their keys are released.
    active_chords: BTreeSet<String>,
    pen: Pen,
    /// keys of touch_bindings down, the last pressed at the end.
    spots: Vec<i32>,
    /// keys whose spot changed while down: nothing until released.
    let_go: BTreeSet<i32>,
    /// where the right stick drags the stylus, while it is down.
    drag: Option<[f32; 2]>,
    /// the screens are the other way round, and since when the EnlargeScreen key has been down.
    enlarged: bool,
    enlarge_since: Option<Instant>,
    /// `configured` calls, one an emulation frame, for the turbo pulse.
    frame: u32,
    #[cfg(target_os = "android")]
    pub finger: Option<i32>,
    #[cfg(any(test, target_os = "android"))]
    pub edge: EdgeSwipe,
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
            down_at: BTreeMap::new(),
            lasted: BTreeMap::new(),
            short_presses: 0,
            held_hotkeys: BTreeSet::new(),
            held_toggles: BTreeSet::new(),
            toggled: false,
            active_chords: BTreeSet::new(),
            pen: Pen::Up,
            spots: Vec::new(),
            let_go: BTreeSet::new(),
            drag: None,
            enlarged: false,
            enlarge_since: None,
            frame: 0,
            #[cfg(target_os = "android")]
            finger: None,
            #[cfg(any(test, target_os = "android"))]
            edge: EdgeSwipe::default(),
            cursor: [160.0, 120.0],
        }
    }
}
impl Input {
    /// Everything let go, as when the game pauses. The finger that swiped the menu in stays no touch until it lifts,
    /// and what a press switched on stays on; a screen only held big goes back.
    #[cfg(any(test, target_os = "android"))]
    pub fn let_go_all(&mut self) {
        *self = Self {
            edge: std::mem::take(&mut self.edge),
            toggled: self.toggled,
            enlarged: self.enlarged != self.enlarge_since.is_some(),
            ..Self::default()
        };
    }
    /// What a press switched on goes when no key is left to switch it off, as after new bindings from the menu.
    /// Whether that ended fast-forward.
    #[cfg(any(test, target_os = "android"))]
    pub fn drop_unbound(&mut self, settings: &Advanced) -> bool {
        let bound = |binding| settings.controller_bindings.keys().filter_map(|key| key.parse().ok()).any(|code| settings.binding(code) == Some(binding));
        self.enlarged &= bound(Binding::EnlargeScreen);
        let ended = self.toggled && !bound(Binding::FastForwardToggle);
        self.toggled &= !ended;
        ended
    }
    /// The paused game goes on: a touch made and lifted under the menu was not for it. One from before the
    /// pause is gone already, let_go_all took it.
    #[cfg(any(test, target_os = "android"))]
    pub fn unpaused(&mut self) {
        self.latched_touch = None;
    }
    /// Fast-forward is on while its key is held or after the toggle key was pressed an odd number of times.
    pub fn fast_forward(&mut self, settings: &Advanced, virtual_input: &VirtualInput) -> bool {
        self.toggled || self.held(settings, virtual_input, Binding::FastForward)
    }
    /// The speed to run at, percent, 0 unlimited: fast-forward, else slow motion while its key is held
    /// and never faster than the speed limit, else the speed limit.
    pub fn speed(&mut self, settings: &Advanced, virtual_input: &VirtualInput) -> i32 {
        if self.fast_forward(settings, virtual_input) {
            settings.fast_forward_speed
        } else if !self.held(settings, virtual_input, Binding::SlowMotion) {
            settings.speed_limit
        } else if settings.speed_limit == 0 {
            settings.slow_motion_speed
        } else {
            settings.slow_motion_speed.min(settings.speed_limit)
        }
    }
    /// Flips the fast-forward toggle once per press of its key, however long held; call once a frame
    /// before `configured`. Returns the new state when it changed.
    pub fn toggle_fast_forward(&mut self, settings: &Advanced, virtual_input: &VirtualInput) -> Option<bool> {
        let down: BTreeSet<i32> = self.keys.union(&virtual_input.keys).chain(&self.axes).copied().collect();
        let resolved = settings.resolve_chords(&down, &mut self.active_chords);
        let held: BTreeSet<String> = down.iter().filter(|code| settings.binding_resolved(**code, &resolved) == Some(Binding::FastForwardToggle))
            .filter_map(|code| settings.binding_token(*code, &resolved)).collect();
        let active: BTreeSet<i32> = down.union(&self.latched).copied().collect();
        let resolved = settings.resolve_chords(&active, &mut self.active_chords);
        let pressed = active.iter().any(|code| settings.binding_resolved(*code, &resolved) == Some(Binding::FastForwardToggle)
            && settings.binding_token(*code, &resolved).is_some_and(|token| !self.held_toggles.contains(&token)));
        self.held_toggles = held;
        if pressed { self.toggled = !self.toggled; Some(self.toggled) } else { None }
    }
    /// Whether the small screen shows big: while the EnlargeScreen key is held, and from one short press
    /// to the next; call once a frame before `configured`.
    pub fn enlarge(&mut self, settings: &Advanced, virtual_input: &VirtualInput, now: Instant) -> bool {
        // the key's own time down when Android gave it: a slow frame must not make a tap a hold
        let down: BTreeSet<i32> = self.keys.union(&virtual_input.keys).chain(&self.axes).chain(self.lasted.keys()).chain(&self.latched).copied().collect();
        let resolved = settings.resolve_chords(&down, &mut self.active_chords);
        let lasted = self.lasted.iter().find(|(code, _)| settings.binding_resolved(**code, &resolved) == Some(Binding::EnlargeScreen)).map(|(_, held)| *held);
        if self.held(settings, virtual_input, Binding::EnlargeScreen) {
            if self.enlarge_since.is_none() {
                self.enlarge_since = Some(now);
                self.enlarged = !self.enlarged;
            }
        } else if let Some(since) = self.enlarge_since.take() {
            if lasted.unwrap_or_else(|| now.saturating_duration_since(since)) >= TAP {
                self.enlarged = !self.enlarged;
            }
        } else if self.latched.iter().any(|code| settings.binding_resolved(*code, &resolved) == Some(Binding::EnlargeScreen)) {
            // down and up between two frames; a hold that short of a frame is over already
            if lasted.is_none_or(|held| held < TAP) {
                self.enlarged = !self.enlarged;
            }
        }
        self.enlarged
    }
    /// The dragged stylus this frame: down at the centre, then on by the stick each frame, up at
    /// the edge or with the stick let go. `free` is false while something else holds the stylus.
    fn drag_stylus(&mut self, [x, y]: [f32; 2], speed: f32, free: bool) -> Option<[f32; 2]> {
        self.drag = match self.drag {
            _ if !free || (x == 0.0 && y == 0.0) => None,
            // only after a frame with the stylus up
            None => (self.pen == Pen::Up).then_some([160.0, 120.0]),
            Some([at_x, at_y]) => {
                let next = [at_x + x * speed * 4.0, at_y - y * speed * 4.0];
                ((EDGE..320.0 - EDGE).contains(&next[0]) && (EDGE..240.0 - EDGE).contains(&next[1])).then_some(next)
            }
        };
        self.drag
    }
    /// Replaces touch_bindings in a running game; a key down whose spot changed or went away lets go.
    pub fn set_touch_bindings(&mut self, bindings: &mut TouchBindings, new: TouchBindings) {
        self.let_go.extend(self.spots.iter().copied().filter(|code| new.get(code) != bindings.get(code)));
        self.spots.retain(|code| !self.let_go.contains(code));
        *bindings = new;
    }
    /// Notes a key or axis bit going down or up at Android's event time.
    pub fn timed(&mut self, code: i32, down: bool, ns: i64) {
        if down {
            self.down_at.entry(code).or_insert(ns);
        } else if let Some(at) = self.down_at.remove(&code) {
            self.lasted.insert(code, Duration::from_nanos(ns.saturating_sub(at).max(0) as u64));
        }
    }
    /// Whether a key bound to `binding` is down.
    pub fn held(&mut self, settings: &Advanced, virtual_input: &VirtualInput, binding: Binding) -> bool {
        let down: BTreeSet<i32> = self.keys.union(&virtual_input.keys).chain(&self.axes).copied().collect();
        let resolved = settings.resolve_chords(&down, &mut self.active_chords);
        down.iter().any(|code| settings.binding_resolved(*code, &resolved) == Some(binding))
    }
    /// Hotkeys that went down since the last call, each once per press however long it is held;
    /// call before `configured`, which forgets the presses already released.
    pub fn hotkeys(&mut self, settings: &Advanced, virtual_input: &VirtualInput) -> Vec<&'static str> {
        let down: BTreeSet<i32> = self.keys.union(&virtual_input.keys).chain(&self.axes).copied().collect();
        let resolved = settings.resolve_chords(&down, &mut self.active_chords);
        let held: BTreeSet<String> = down.iter().filter(|code| settings.binding_resolved(**code, &resolved).is_some_and(|b| b.hotkey().is_some()))
            .filter_map(|code| settings.binding_token(*code, &resolved)).collect();
        let active: BTreeSet<i32> = down.union(&self.latched).copied().collect();
        let resolved = settings.resolve_chords(&active, &mut self.active_chords);
        let mut fired = BTreeSet::new();
        for code in active {
            let Some(token) = settings.binding_token(code, &resolved) else { continue };
            if !self.held_hotkeys.contains(&token) {
                if let Some(hotkey) = settings.binding_resolved(code, &resolved).and_then(Binding::hotkey) { fired.insert(hotkey); }
            }
        }
        self.held_hotkeys = held;
        fired.into_iter().collect()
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
        let hold_stylus = self.held(settings, virtual_input, Binding::HoldStylus);
        let short: Vec<i32> = self.latched.iter().filter(|code| !self.keys.contains(code) && !self.axes.contains(code)).copied().collect();
        self.short_presses += short.len() as u32;
        let latched_touch = self.latched_touch.take();
        self.latched.clear();
        self.lasted.clear();
        let short = if settings.latch_short_presses { short } else { Vec::new() };
        input.buttons = PadState::from_bits_truncate(virtual_input.buttons);
        let selected_gate = settings.tilt_button.keycode();
        let gated = settings.stick_motion && settings.stick_motion_gate;
        let mut motion_gate = selected_gate.is_none()
            || (settings.tilt_button.guest_bits() & virtual_input.buttons != 0);
        // keys bound to a stick direction, summed per stick; opposite keys cancel
        let mut pushed = [[0.0f32; 2]; 2];
        let down: BTreeSet<i32> = self.keys.union(&virtual_input.keys).chain(&self.axes).chain(&short).copied().collect();
        let resolved = settings.resolve_chords(&down, &mut self.active_chords);
        self.let_go.retain(|code| down.contains(code));
        self.spots.retain(|code| down.contains(code));
        for code in &down {
            if settings.touch_bindings.contains_key(code) && !self.spots.contains(code) && !self.let_go.contains(code) {
                self.spots.push(*code);
            }
        }
        // the 3DS has one touch point: the last pressed has it
        let spot = self.spots.last().and_then(|code| Some((*code, *settings.touch_bindings.get(code)?)));
        for code in self.keys.union(&virtual_input.keys).chain(&self.axes).chain(&short) {
            if settings.touch_bindings.contains_key(code) || self.let_go.contains(code) {
                continue;
            }
            let binding = settings.binding_resolved(*code, &resolved);
            let gate_key = if settings.uses_chord(*code) {
                binding == Some(Binding::MotionGate)
            } else {
                binding.is_none_or(|b| !matches!(b, Binding::FastForward | Binding::FastForwardToggle | Binding::Turbo | Binding::Blow | Binding::EnlargeScreen | Binding::HoldStylus | Binding::SlowMotion) && b.hotkey().is_none())
                    && (selected_gate == Some(*code) || settings.custom_motion_gate(*code, &down))
            };
            motion_gate |= gate_key;
            if let Some((stick, x, y)) = settings.binding_resolved(*code, &resolved).and_then(Binding::stick_push) {
                pushed[stick][0] += x;
                pushed[stick][1] += y;
            }
            if let Some(binding) = settings.binding_resolved(*code, &resolved) {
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
        let finger = input.touch.is_some() || virtual_input.over.is_some();
        let mut pen = if input.touch.is_some() { Pen::Finger } else { Pen::Up };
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
                pen = Pen::Cursor;
            } else if hold_stylus && !finger {
                input.touch = Some((self.cursor[0] as u16, self.cursor[1] as u16));
                pen = Pen::Hold;
            }
            input.buttons.remove(PadState::ZR);
            input.c_stick_x = 0.0;
            input.c_stick_y = 0.0;
        }
        if !stick_motion && settings.right_stick == RightStick::StylusDrag {
            if let Some([x, y]) = self.drag_stylus([input.c_stick_x, input.c_stick_y], settings.cursor_speed, !finger && spot.is_none()) {
                input.touch = Some((x as u16, y as u16));
                pen = Pen::Drag;
            }
            input.c_stick_x = 0.0;
            input.c_stick_y = 0.0;
        } else {
            self.drag = None;
        }
        if let Some((code, [x, y])) = spot.filter(|_| !finger) {
            input.touch = Some((x, y));
            pen = Pen::Spot(code);
        }
        if let Some(touch) = virtual_input.over {
            input.touch = Some(touch);
            pen = Pen::Finger;
        }
        if self.pen.lifts(pen) {
            // a short press must not be lost to the lift: it touches in the next frame
            if let Pen::Spot(code) = pen {
                if short.contains(&code) {
                    self.latched.insert(code);
                }
            }
            input.touch = None;
            pen = Pen::Up;
        }
        self.pen = pen;
        input
    }
}
