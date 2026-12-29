use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    Off,
    PointAndPress,
    Direct,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Range {
    left: f32,
    top: f32,
    width: f32,
    height: f32,
}

impl Range {
    pub fn new(min_x: f32, max_x: f32, min_y: f32, max_y: f32) -> Option<Self> {
        let (width, height) = (max_x - min_x, max_y - min_y);
        if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
            return None;
        }
        let (width, height) = (width + 1.0, height + 1.0);
        let cropped_width = width.min(height * 4.0 / 3.0);
        let cropped_height = height.min(width * 3.0 / 4.0);
        Some(Self {
            left: min_x + (width - cropped_width) / 2.0,
            top: min_y + (height - cropped_height) / 2.0,
            width: cropped_width,
            height: cropped_height,
        })
    }

    fn map(self, [x, y]: [f32; 2]) -> [f32; 2] {
        [
            ((x - self.left) / self.width * 320.0).clamp(0.0, 319.0),
            ((y - self.top) / self.height * 240.0).clamp(0.0, 239.0),
        ]
    }
}

#[derive(Clone, Copy)]
pub struct Sample {
    position: Option<[f32; 2]>,
    pressed: bool,
    pub show_cursor: bool,
}

impl Sample {
    pub fn apply(self, screen_finger: bool, cursor: &mut [f32; 2]) -> Option<(u16, u16)> {
        if screen_finger {
            return None;
        }
        if let Some(position) = self.position {
            *cursor = position;
        }
        self.pressed.then(|| (cursor[0] as u16, cursor[1] as u16))
    }
}

pub struct Capture {
    mode: Mode,
    device: Option<(i32, Range)>,
    finger: Option<i32>,
    position: Option<[f32; 2]>,
    moved: bool,
    pressed: bool,
    tapped: bool,
    logged: bool,
}

impl Capture {
    const fn new() -> Self {
        Self {
            mode: Mode::Off,
            device: None,
            finger: None,
            position: None,
            moved: false,
            pressed: false,
            tapped: false,
            logged: false,
        }
    }

    fn set_mode(&mut self, mode: Mode) {
        if self.mode != mode {
            self.cancel();
            self.mode = mode;
            if mode == Mode::Off {
                self.device = None;
            }
        }
    }

    pub fn set_device(&mut self, device: Option<(i32, Range)>) {
        if self.device != device {
            self.cancel();
            self.device = device;
        }
    }

    pub fn range(&self, id: i32) -> Option<Range> {
        self.device.filter(|&(device, _)| device == id && self.mode != Mode::Off).map(|(_, range)| range)
    }

    pub fn log_native_queue(&mut self) {
        if !std::mem::replace(&mut self.logged, true) {
            log::info!("DualSense touchpad events reached the NativeActivity input queue");
        }
    }

    pub fn contacts(
        &mut self,
        range: Range,
        first: Option<i32>,
        lifted: Option<i32>,
        click: bool,
        mut points: impl Iterator<Item = (i32, [f32; 2])>,
    ) {
        if let Some(id) = first {
            self.finger = Some(id);
        }
        let Some(finger) = self.finger else { return };
        let Some((_, position)) = points.find(|&(id, _)| id == finger) else {
            self.cancel();
            return;
        };
        let lifted = lifted == Some(finger);
        if position.iter().all(|v| v.is_finite()) {
            self.position = Some(range.map(position));
            self.moved = true;
        }
        let pressed = self.position.is_some() && !lifted && match self.mode {
            Mode::Off => false,
            Mode::PointAndPress => click,
            Mode::Direct => true,
        };
        self.tapped |= pressed && !self.pressed;
        self.pressed = pressed;
        if lifted {
            self.finger = None;
        }
    }

    pub fn cancel(&mut self) {
        self.finger = None;
        self.position = None;
        self.moved = false;
        self.pressed = false;
        self.tapped = false;
    }

    pub fn sample(&mut self) -> Option<Sample> {
        if self.mode == Mode::Off {
            return None;
        }
        let pressed = self.pressed | std::mem::take(&mut self.tapped);
        let moved = std::mem::take(&mut self.moved);
        Some(Sample {
            position: self.position.filter(|_| pressed || self.finger.is_some() || moved),
            pressed,
            show_cursor: self.mode == Mode::PointAndPress && self.position.is_some(),
        })
    }
}

pub static CAPTURE: std::sync::Mutex<Capture> = std::sync::Mutex::new(Capture::new());

pub struct Session<F: Fn(bool)> {
    mode: Mode,
    notify: F,
}

impl<F: Fn(bool)> Session<F> {
    pub fn new(notify: F) -> Self {
        *CAPTURE.lock().unwrap() = Capture::new();
        Self { mode: Mode::Off, notify }
    }

    pub fn set(&mut self, mode: Mode) {
        if mode == self.mode {
            return;
        }
        CAPTURE.lock().unwrap().set_mode(mode);
        let previous = std::mem::replace(&mut self.mode, mode);
        if (previous == Mode::Off) != (mode == Mode::Off) {
            (self.notify)(mode != Mode::Off);
        }
    }

    pub fn sample(&self) -> Option<Sample> {
        if self.mode == Mode::Off {
            return None;
        }
        CAPTURE.lock().unwrap().sample()
    }
}

impl<F: Fn(bool)> Drop for Session<F> {
    fn drop(&mut self) {
        self.set(Mode::Off);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn range() -> Range {
        Range::new(10.0, 1929.0, 20.0, 1099.0).unwrap()
    }

    fn point(pad: &mut Capture, first: bool, click: bool, lifted: bool) {
        pad.contacts(range(), first.then_some(7), lifted.then_some(7), click, [(7, [970.0, 560.0])].into_iter());
    }

    fn sample(pad: &mut Capture, finger: bool, cursor: &mut [f32; 2]) -> Option<(u16, u16)> {
        pad.sample().and_then(|sample| sample.apply(finger, cursor))
    }

    #[test]
    fn maps_the_middle_four_by_three_of_the_device_range() {
        let range = range();
        assert_eq!(range.map([970.0, 560.0]), [160.0, 120.0]);
        assert_eq!(range.map([250.0, 20.0]), [0.0, 0.0]);
        assert_eq!(range.map([10.0, 20.0]), [0.0, 0.0]);
        assert_eq!(range.map([1690.0, 1099.0]), [319.0, 239.0]);
        assert_eq!(range.map([1929.0, 1099.0]), [319.0, 239.0]);
        assert!(Range::new(5.0, 5.0, 0.0, 1.0).is_none());
    }

    #[test]
    fn click_holds_and_release_lifts_even_before_the_finger_lifts() {
        let mut pad = Capture::new();
        let mut cursor = [0.0; 2];
        pad.set_mode(Mode::PointAndPress);
        point(&mut pad, true, false, false);
        assert_eq!(sample(&mut pad, false, &mut cursor), None);
        assert_eq!(cursor, [160.0, 120.0]);
        point(&mut pad, false, true, false);
        assert_eq!(sample(&mut pad, false, &mut cursor), Some((160, 120)));
        assert_eq!(sample(&mut pad, false, &mut cursor), Some((160, 120)));
        point(&mut pad, false, false, false);
        assert_eq!(sample(&mut pad, false, &mut cursor), None);
    }

    #[test]
    fn direct_uses_one_finger_and_keeps_a_short_tap() {
        let mut pad = Capture::new();
        let mut cursor = [0.0; 2];
        pad.set_mode(Mode::Direct);
        point(&mut pad, true, false, false);
        let both = [(8, [250.0, 20.0]), (7, [970.0, 560.0])];
        pad.contacts(range(), None, None, false, both.into_iter());
        pad.contacts(range(), None, Some(7), false, both.into_iter());
        pad.contacts(range(), None, None, false, [(8, [250.0, 20.0])].into_iter());
        assert_eq!(sample(&mut pad, false, &mut cursor), Some((160, 120)));
        assert_eq!(sample(&mut pad, false, &mut cursor), None);
    }

    #[test]
    fn screen_finger_wins_without_moving_the_cursor_or_replaying_a_tap() {
        let mut pad = Capture::new();
        let mut cursor = [35.0, 64.0];
        pad.set_mode(Mode::Direct);
        point(&mut pad, true, false, false);
        assert_eq!(sample(&mut pad, true, &mut cursor), None);
        assert_eq!(cursor, [35.0, 64.0]);
        assert_eq!(sample(&mut pad, false, &mut cursor), Some((160, 120)));
        point(&mut pad, false, false, true);
        point(&mut pad, true, false, false);
        point(&mut pad, false, false, true);
        assert_eq!(sample(&mut pad, true, &mut cursor), None);
        assert_eq!(sample(&mut pad, false, &mut cursor), None);
    }

    #[test]
    fn cancel_disconnect_and_off_drop_held_and_queued_touches() {
        let mut pad = Capture::new();
        let mut cursor = [0.0; 2];
        let ways_to_cancel: [fn(&mut Capture); 3] = [
            Capture::cancel,
            |pad| pad.set_device(None),
            |pad| { pad.set_mode(Mode::Off); },
        ];
        for cancel in ways_to_cancel {
            pad.set_mode(Mode::Direct);
            pad.set_device(Some((4, range())));
            assert!(pad.range(4).is_some());
            assert!(pad.range(5).is_none());
            point(&mut pad, true, false, false);
            cancel(&mut pad);
            assert_eq!(sample(&mut pad, false, &mut cursor), None);
            assert_eq!(cursor, [0.0; 2]);
            assert_eq!(pad.finger, None);
        }
    }
}
