use std::collections::VecDeque;
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use zakuro_core::services::hid::{InputState, PadState};

use crate::input::{self, Shortcut, A, B, DOWN, L1, L2, LEFT, R1, R2, RIGHT, SELECT, START, UP, X, Y};
use crate::menu::{self, Action, Menu};
use crate::profile::Profile;
use crate::settings::{GameSettings, Settings};

pub static OPEN_MENU: OnceLock<fn() -> bool> = OnceLock::new();
pub static EVENT: OnceLock<fn(i32, i32, &str)> = OnceLock::new();

pub const PAUSE: i32 = 0;
pub const SAVE: i32 = 1;
pub const LOAD: i32 = 2;
pub const RESTART: i32 = 3;
pub const SWAP: i32 = 5;
pub const RESUME: i32 = 6;
pub const EXIT: i32 = 7;
pub const CYCLELAYOUT: i32 = 11;

pub const ROWS: i32 = 0;
pub const SAVED: i32 = 1;
pub const LOADED: i32 = 2;
pub const SAID: i32 = 3;
pub const STATUS: i32 = 4;
pub const PREPARING: i32 = 5;
pub const SWIPED: i32 = 6;
pub const OWN_MENU: i32 = 7;

const SLOTS: usize = 10;
const LONGEST_SAVE: Duration = Duration::from_secs(4);
const FASTEST: u32 = 400;
const KEYS: [(PadState, u16); 14] = [
    (PadState::A, A),
    (PadState::B, B),
    (PadState::X, X),
    (PadState::Y, Y),
    (PadState::L, L1),
    (PadState::R, R1),
    (PadState::ZL, L2),
    (PadState::ZR, R2),
    (PadState::SELECT, SELECT),
    (PadState::START, START),
    (PadState::UP, UP),
    (PadState::DOWN, DOWN),
    (PadState::LEFT, LEFT),
    (PadState::RIGHT, RIGHT),
];

enum Order {
    Pause,
    Resume,
    Save(usize),
    Load(usize),
    Restart,
    Exit,
    Swap,
    CycleLayout,
    OwnMenu,
    Rows,
    Set(String, i32),
}

struct Swipe {
    finger: i32,
    from: (f32, f32),
    opened: bool,
}

struct Host {
    hosted: bool,
    orders: VecDeque<Order>,
    shortcuts: Vec<Shortcut>,
    holding: bool,
    engine_in_front: bool,
    slot: usize,
    percent: u32,
    muted: bool,
    let_go: bool,
    buttons: PadState,
    tapped: PadState,
    edge: f32,
    drag: f32,
    swipe: Option<Swipe>,
    bottom: Option<[i32; 4]>,
    sticks: [Option<(f32, f32)>; 2],
    screens: Option<[[f32; 3]; 2]>,
}

static HOST: Mutex<Host> = Mutex::new(Host::new());

fn host() -> MutexGuard<'static, Host> {
    HOST.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Host {
    const fn new() -> Host {
        Host {
            hosted: false,
            orders: VecDeque::new(),
            shortcuts: Vec::new(),
            holding: false,
            engine_in_front: false,
            slot: 0,
            percent: 100,
            muted: false,
            let_go: false,
            buttons: PadState::empty(),
            tapped: PadState::empty(),
            edge: 0.0,
            drag: 0.0,
            swipe: None,
            bottom: None,
            sticks: [None; 2],
            screens: None,
        }
    }

    fn command(&mut self, command: i32) {
        let slot = (command >> 4) as usize;
        let order = match command & 15 {
            PAUSE => Order::Pause,
            RESUME => Order::Resume,
            SAVE if slot < SLOTS => Order::Save(slot),
            LOAD if slot < SLOTS => Order::Load(slot),
            RESTART => Order::Restart,
            EXIT => Order::Exit,
            SWAP => Order::Swap,
            CYCLELAYOUT => Order::CycleLayout,
            _ => return,
        };
        self.order(order);
    }

    fn order(&mut self, order: Order) {
        if self.hosted {
            self.orders.push_back(order);
        }
    }

    fn follow(&mut self, order: Order, menu: &mut Menu) -> Action {
        match order {
            Order::Pause => {
                let already = std::mem::replace(&mut self.holding, true);
                menu.open = true;
                self.release();
                if already { Action::None } else { Action::Redraw }
            }
            Order::Resume if !self.holding => Action::None,
            Order::Resume => {
                self.close(menu);
                Action::Resume
            }
            Order::Save(slot) => {
                self.slot = slot;
                Action::SaveState
            }
            Order::Load(slot) => {
                self.slot = slot;
                Action::LoadState
            }
            Order::Restart => Action::Reset,
            Order::Exit => Action::Quit,
            Order::Swap => {
                self.shortcuts.push(Shortcut::Swap);
                Action::None
            }
            Order::CycleLayout => {
                self.shortcuts.push(Shortcut::Layout);
                Action::None
            }
            Order::OwnMenu => {
                self.holding = false;
                menu.show();
                Action::Redraw
            }
            Order::Rows | Order::Set(..) => Action::None,
        }
    }

    fn close(&mut self, menu: &mut Menu) {
        (self.holding, menu.open) = (false, false);
    }

    fn release(&mut self) {
        (self.buttons, self.tapped, self.sticks, self.let_go) = (PadState::empty(), PadState::empty(), [None; 2], true);
    }

    fn speed(&self) -> Option<Option<f64>> {
        match self.percent {
            0 => Some(None),
            1..=100 => None,
            percent => Some(Some(percent.min(FASTEST) as f64 / 100.0)),
        }
    }

    fn areas(&self, (width, height): (u32, u32)) -> Option<[Option<[i32; 4]>; 2]> {
        let screens = self.screens.filter(|_| self.hosted && !self.engine_in_front)?;
        let place = |[left, top, across]: [f32; 3], [wide, high]: [f32; 2]| {
            let shown = across * width as f32;
            (shown >= 1.0).then(|| [left * width as f32, top * height as f32, shown, shown * high / wide].map(|edge| edge.round() as i32))
        };
        Some([place(screens[0], [400.0, 240.0]), place(screens[1], [320.0, 240.0])])
    }

    fn press(&mut self, buttons: PadState) {
        self.buttons = buttons;
        if !self.holding {
            self.tapped |= buttons;
        }
    }

    fn pressed(&mut self) -> PadState {
        self.buttons | std::mem::replace(&mut self.tapped, PadState::empty())
    }

    fn finger_down(&mut self, finger: i32, from: (f32, f32), (x, y): (f32, f32)) {
        let on_bottom = self.bottom.is_some_and(|[left, top, width, height]| {
            (left as f32..(left + width) as f32).contains(&x) && (top as f32..(top + height) as f32).contains(&y)
        });
        let starts = self.hosted && !self.engine_in_front && (0.0..self.edge).contains(&from.0) && !on_bottom;
        self.swipe = starts.then_some(Swipe { finger, from, opened: false });
    }

    fn finger_moved(&mut self, finger: i32, (x, y): (f32, f32)) -> bool {
        let Some(swipe) = self.swipe.as_mut().filter(|swipe| swipe.finger == finger && !swipe.opened) else { return false };
        let (across, down) = (x - swipe.from.0, (y - swipe.from.1).abs());
        swipe.opened = across >= self.drag && across >= 2.0 * down;
        let opened = swipe.opened;
        if !opened && 2.0 * down > across.max(self.drag) {
            self.swipe = None;
        }
        opened
    }

    fn finger_up(&mut self, finger: i32) {
        self.swipe.take_if(|swipe| swipe.finger == finger);
    }

    fn swipes(&self, finger: i32) -> bool {
        self.swipe.as_ref().is_some_and(|swipe| swipe.finger == finger)
    }

    fn merge(&mut self, mut input: InputState) -> InputState {
        input.buttons |= self.pressed();
        if let Some(circle) = self.sticks[0] {
            (input.circle_x, input.circle_y) = circle;
        }
        if let Some(c_stick) = self.sticks[1] {
            (input.c_stick_x, input.c_stick_y) = c_stick;
        }
        input
    }
}

pub fn set_hosted(on: bool) {
    *host() = Host { hosted: on, ..Host::new() };
}

pub fn hosted() -> bool {
    host().hosted
}

pub fn holding() -> bool {
    host().holding
}

pub fn in_front() -> bool {
    let host = host();
    host.hosted && !host.engine_in_front
}

pub fn command(command: i32) {
    host().command(command);
}

pub fn own_menu() {
    host().order(Order::OwnMenu);
}

pub fn ask_rows() {
    host().order(Order::Rows);
}

pub fn set_row(id: String, at: i32) {
    host().order(Order::Set(id, at));
}

pub fn set_speed(percent: i32) {
    host().percent = percent.max(0) as u32;
}

pub fn speed() -> Option<Option<f64>> {
    host().speed()
}

pub fn set_muted(on: bool) {
    host().muted = on;
}

pub fn muted() -> bool {
    host().muted
}

pub fn set_buttons(mask: i32) {
    host().press(PadState::from_bits_truncate(mask as u32));
}

pub fn set_stick(stick: i32, x: f32, y: f32) {
    let pushed = (!x.is_nan() && !y.is_nan()).then(|| (x.clamp(-1.0, 1.0), y.clamp(-1.0, 1.0)));
    match stick {
        0 => host().sticks[0] = pushed,
        1 => host().sticks[1] = pushed,
        _ => {}
    }
}

pub fn set_edge_swipe(edge: f32, drag: f32) {
    let on = edge > 0.0 && drag > 0.0;
    let mut host = host();
    (host.edge, host.drag) = if on { (edge, drag) } else { (0.0, 0.0) };
}

pub fn bottom_at(bottom: Option<[i32; 4]>) {
    host().bottom = bottom;
}

pub fn finger_down(finger: i32, in_window: (f32, f32), in_layout: (f32, f32)) {
    host().finger_down(finger, in_window, in_layout);
}

pub fn finger_moved(finger: i32, in_window: (f32, f32)) {
    let opened = host().finger_moved(finger, in_window);
    if opened {
        event(SWIPED, 0, "");
    }
}

pub fn finger_up(finger: i32) {
    host().finger_up(finger);
}

pub fn swipes(finger: i32) -> bool {
    host().swipes(finger)
}

pub fn set_screens(top: [f32; 3], bottom: [f32; 3]) {
    let both = [top, bottom];
    let usable = both.iter().flatten().all(|share| share.is_finite()) && (top[2] > 0.0 || bottom[2] > 0.0);
    host().screens = usable.then_some(both);
}

pub fn areas(size: (u32, u32)) -> Option<[Option<[i32; 4]>; 2]> {
    host().areas(size)
}

pub fn merge(input: InputState) -> InputState {
    host().merge(input)
}

pub fn keys() -> impl Iterator<Item = u16> {
    let buttons = host().pressed();
    KEYS.into_iter().filter(move |&(button, _)| buttons.contains(button)).map(|(_, key)| key)
}

pub fn let_go() {
    if let Some(pad) = input::shared() {
        let mut pad = pad.lock().unwrap_or_else(PoisonError::into_inner);
        pad.keys.clear();
        pad.let_go.clear();
        pad.fingers.clear();
        pad.lifted.clear();
        (pad.axes, pad.second_touch) = ([0; 8], None);
    }
    host().release();
}

pub fn was_let_go() -> bool {
    std::mem::take(&mut host().let_go)
}

pub fn next(menu: &mut Menu, settings: &mut Settings, game: &mut GameSettings, profile: &Profile) -> Option<Action> {
    let order = host().orders.pop_front()?;
    if matches!(order, Order::Pause) {
        let_go();
    }
    let action = match order {
        Order::Rows => {
            event(ROWS, 0, &menu::host::rows(settings, game, profile));
            Action::None
        }
        Order::Set(id, at) => {
            host().orders.push_front(Order::Rows);
            menu::host::set(&id, at, settings, game, profile)
        }
        order => host().follow(order, menu),
    };
    if matches!(action, Action::Quit | Action::Reset) {
        host().close(menu);
    }
    Some(action)
}

pub fn slot() -> usize {
    host().slot
}

pub fn shortcuts() -> Vec<Shortcut> {
    std::mem::take(&mut host().shortcuts)
}

pub fn asked_to_leave() -> bool {
    host().orders.iter().any(|order| matches!(order, Order::Exit | Order::Restart))
}

pub fn may_leave(saving: bool, waited: Duration) -> bool {
    !saving || waited >= LONGEST_SAVE
}

pub fn takes_menu(open: Option<&fn() -> bool>) -> bool {
    open.is_some_and(|open| open())
}

pub fn event(kind: i32, value: i32, text: &str) {
    if let Some(send) = EVENT.get() {
        send(kind, value, text);
    }
}

pub fn engine_in_front(on: bool) {
    let changed = {
        let mut host = host();
        host.hosted && std::mem::replace(&mut host.engine_in_front, on) != on
    };
    if changed {
        event(OWN_MENU, i32::from(on), "");
    }
}

#[derive(Default)]
pub struct Told {
    said: Option<String>,
    status: Option<[u32; 4]>,
    preparing: Option<String>,
}

impl Told {
    pub fn said(&mut self, said: Option<&str>) {
        if said != self.said.as_deref() {
            self.said = said.map(str::to_owned);
            if let Some(said) = said {
                event(SAID, 0, said);
            }
        }
    }

    pub fn status(&mut self, fps: u32, speed: u32, building: usize, saving: bool) {
        let now = [fps, speed, building as u32, u32::from(saving)];
        if self.status.replace(now) != Some(now) {
            event(STATUS, 0, &now.map(|number| number.to_string()).join(" "));
        }
    }

    pub fn preparing(&mut self, done: usize, total: usize, remaining: Option<Duration>) {
        let seconds = remaining.map_or(-1, |remaining| remaining.as_secs() as i64);
        let now = format!("{done} {total} {seconds}");
        if self.preparing.as_ref() != Some(&now) {
            event(PREPARING, 0, &now);
            self.preparing = Some(now);
        }
    }

    pub fn prepared(&mut self) {
        if self.preparing.take().is_some() {
            event(PREPARING, 0, "0 0 0");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hosted() -> (Host, Menu) {
        (Host { hosted: true, ..Host::new() }, Menu::default())
    }

    fn step(host: &mut Host, menu: &mut Menu) -> Option<Action> {
        let order = host.orders.pop_front()?;
        Some(host.follow(order, menu))
    }

    #[test]
    fn commands_are_followed_in_order_one_at_a_time() {
        let (mut host, mut menu) = hosted();
        for command in [PAUSE, SAVE | 9 << 4, LOAD | 2 << 4, RESUME, EXIT] {
            host.command(command);
        }
        assert!(matches!(step(&mut host, &mut menu), Some(Action::Redraw)));
        assert!(menu.open && host.holding);
        assert!(matches!(step(&mut host, &mut menu), Some(Action::SaveState)));
        assert_eq!(host.slot, 9);
        assert!(matches!(step(&mut host, &mut menu), Some(Action::LoadState)));
        assert_eq!(host.slot, 2);
        assert!(menu.open);
        assert!(matches!(step(&mut host, &mut menu), Some(Action::Resume)));
        assert!(!menu.open && !host.holding);
        assert!(matches!(step(&mut host, &mut menu), Some(Action::Quit)));
        assert!(step(&mut host, &mut menu).is_none());
    }

    #[test]
    fn only_ten_slots_and_known_commands_are_taken() {
        let (mut host, _) = hosted();
        for command in [SAVE | 10 << 4, LOAD | 10 << 4, SAVE | -1 << 4, 4, 15, -1] {
            host.command(command);
        }
        assert!(host.orders.is_empty());
    }

    #[test]
    fn nothing_is_taken_without_our_interface() {
        let mut host = Host::new();
        host.edge = 24.0;
        host.finger_down(1, (5.0, 5.0), (5.0, 5.0));
        assert!(!host.swipes(1));
        host.command(PAUSE);
        host.order(Order::OwnMenu);
        assert!(host.orders.is_empty());
        assert_eq!(host.speed(), None);
        assert_eq!(host.areas((640, 480)), None);
        assert_eq!(host.merge(InputState::default()), InputState::default());
    }

    #[test]
    fn a_second_pause_and_a_lone_resume_change_nothing() {
        let (mut host, mut menu) = hosted();
        assert!(matches!(host.follow(Order::Resume, &mut menu), Action::None));
        assert!(!menu.open);
        assert!(matches!(host.follow(Order::Pause, &mut menu), Action::Redraw));
        assert!(matches!(host.follow(Order::Pause, &mut menu), Action::None));
        assert!(menu.open && host.holding);
        assert!(matches!(host.follow(Order::Resume, &mut menu), Action::Resume));
        assert!(matches!(host.follow(Order::Resume, &mut menu), Action::None));
    }

    #[test]
    fn the_engines_own_menu_takes_over_and_a_pause_takes_it_back() {
        let (mut host, mut menu) = hosted();
        host.follow(Order::Pause, &mut menu);
        assert!(matches!(host.follow(Order::OwnMenu, &mut menu), Action::Redraw));
        assert!(menu.open && !host.holding);
        assert!(matches!(host.follow(Order::Resume, &mut menu), Action::None));
        assert!(menu.open, "only its own way out closes it");
        assert!(matches!(host.follow(Order::Pause, &mut menu), Action::Redraw));
        assert!(menu.open && host.holding);
    }

    #[test]
    fn a_no_or_no_answer_leaves_the_menu_to_the_engine() {
        assert!(!takes_menu(None));
        assert!(!takes_menu(Some(&((|| false) as fn() -> bool))));
        assert!(takes_menu(Some(&((|| true) as fn() -> bool))));
    }

    #[test]
    fn leaving_waits_for_a_save_but_not_for_good() {
        assert!(may_leave(false, Duration::ZERO));
        assert!(!may_leave(true, Duration::ZERO));
        assert!(!may_leave(true, LONGEST_SAVE - Duration::from_millis(1)));
        assert!(may_leave(true, LONGEST_SAVE));
    }

    #[test]
    fn speeds_below_normal_count_as_normal() {
        let (mut host, _) = hosted();
        for (percent, speed) in [(50, None), (100, None), (150, Some(Some(1.5))), (400, Some(Some(4.0))), (900, Some(Some(4.0))), (0, Some(None))] {
            host.percent = percent;
            assert_eq!(host.speed(), speed, "{percent}");
        }
    }

    #[test]
    fn on_screen_controls_join_the_pads_and_a_pause_lets_them_go() {
        let (mut host, mut menu) = hosted();
        let pad = InputState { buttons: PadState::A, circle_x: 0.5, c_stick_y: -0.5, ..Default::default() };
        (host.buttons, host.sticks) = (PadState::B, [Some((-1.0, 0.25)), None]);
        let both = host.merge(pad);
        assert_eq!(both.buttons, PadState::A | PadState::B);
        assert_eq!((both.circle_x, both.circle_y, both.c_stick_y), (-1.0, 0.25, -0.5));
        host.follow(Order::Pause, &mut menu);
        assert_eq!(host.merge(pad), pad);
    }

    #[test]
    fn a_short_press_lasts_one_frame_and_a_pause_drops_it() {
        let (mut host, mut menu) = hosted();
        host.press(PadState::A);
        host.press(PadState::empty());
        assert_eq!(host.merge(InputState::default()).buttons, PadState::A);
        assert_eq!(host.merge(InputState::default()).buttons, PadState::empty());
        host.press(PadState::B);
        host.follow(Order::Pause, &mut menu);
        host.press(PadState::B);
        host.press(PadState::empty());
        host.follow(Order::Resume, &mut menu);
        assert_eq!(host.merge(InputState::default()).buttons, PadState::empty());
    }

    const LEFT_EDGE: (f32, f32) = (5.0, 100.0);

    fn listening(edge: f32) -> Host {
        Host { hosted: true, edge, drag: 48.0, ..Host::new() }
    }

    #[test]
    fn a_swipe_from_the_edge_opens_once_and_ends_with_its_finger() {
        let mut host = listening(24.0);
        host.finger_down(7, LEFT_EDGE, LEFT_EDGE);
        assert!(host.swipes(7) && !host.swipes(8));
        assert!(!host.finger_moved(7, (52.0, 100.0)) && !host.finger_moved(8, (500.0, 100.0)));
        assert!(host.finger_moved(7, (53.0, 124.0)));
        assert!(!host.finger_moved(7, (400.0, 100.0)), "once per swipe");
        host.release();
        assert!(host.swipes(7), "a pause does not hand the rest of the swipe to the game");
        host.finger_up(8);
        assert!(host.swipes(7));
        host.finger_up(7);
        assert!(!host.swipes(7));
        host.finger_down(7, (300.0, 100.0), (300.0, 100.0));
        assert!(!host.swipes(7), "the next touch is the game's");
    }

    #[test]
    fn other_touches_stay_with_the_game() {
        let bottom = Some([0, 50, 320, 240]);
        for (edge, x, bottom, engine_in_front) in [(0.0, 0.0, None, false), (24.0, 24.0, None, false), (24.0, 5.0, bottom, false), (24.0, 5.0, None, true)] {
            let mut host = Host { bottom, engine_in_front, ..listening(edge) };
            host.finger_down(1, (x, 100.0), (x, 100.0));
            assert!(!host.swipes(1) && !host.finger_moved(1, (500.0, 100.0)), "{edge} {x}");
        }
        let mut host = listening(24.0);
        host.finger_down(1, LEFT_EDGE, LEFT_EDGE);
        assert!(!host.finger_moved(1, (10.0, 130.0)) && !host.swipes(1), "a drag down is no swipe");
    }

    #[test]
    fn screens_are_placed_from_shares_of_the_window() {
        let (mut host, _) = hosted();
        assert_eq!(host.areas((1000, 500)), None);
        host.screens = Some([[0.1, 0.2, 0.4], [0.0, 0.0, 0.0]]);
        assert_eq!(host.areas((1000, 500)), Some([Some([100, 100, 400, 240]), None]));
        host.engine_in_front = true;
        assert_eq!(host.areas((1000, 500)), None);
    }
}
