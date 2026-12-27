//! The sound output between the frames: kept open over a menu, a lost focus, a state and a rewind,
//! opened again only when its device is gone (`keep_audio_stream`).
use std::time::{Duration, Instant};

pub trait Output {
    /// stops its callback, keeping what is queued. false when it cannot.
    fn pause(&self) -> bool;
    /// false when it cannot, as after its device went while it stood.
    fn start(&self) -> bool;
    /// its device is gone.
    fn lost(&self) -> bool;
    /// drops what is queued.
    fn clear(&self);
}

/// how long one that failed to open, or was lost right after, waits.
const RETRY: Duration = Duration::from_secs(2);

pub struct Sound<O> {
    out: Option<O>,
    /// off: closed wherever it would be paused or cleared, and opened anew.
    keep: bool,
    paused: bool,
    retry: Instant,
    opened: Instant,
}
impl<O: Output> Sound<O> {
    pub fn new(keep: bool) -> Self {
        let now = Instant::now();
        Self { out: None, keep, paused: false, retry: now, opened: now }
    }
    pub fn get(&self) -> Option<&O> {
        self.out.as_ref()
    }
    /// Closed: the window goes, or the game does.
    pub fn close(&mut self) {
        (self.out, self.paused) = (None, false);
    }
    /// The game stops for a while, and goes on from there.
    pub fn stop(&mut self) {
        match &self.out {
            Some(out) if self.keep => self.paused |= out.pause(),
            _ => self.close(),
        }
    }
    /// Something came between two frames. stale: what comes next does not follow what is queued.
    pub fn cut(&mut self, stale: bool) {
        match &self.out {
            Some(out) if self.keep => {
                if stale {
                    out.clear();
                }
            }
            _ => self.close(),
        }
    }
    /// The output to push this frame's sound to, opened or started again as needed.
    pub fn running(&mut self, open: impl FnOnce() -> Option<O>) -> Option<&O> {
        if self.out.as_ref().is_some_and(O::lost) {
            self.close();
            // a device that keeps going is not opened over and over
            self.retry = self.opened + RETRY;
        }
        if std::mem::take(&mut self.paused) && !self.out.as_ref().is_some_and(O::start) {
            self.close();
        }
        // only one that failed waits; after a menu, a rewind or a state the sound is back at once
        if self.out.is_none() && Instant::now() >= self.retry {
            self.out = open();
            self.opened = Instant::now();
            if self.out.is_none() {
                self.retry = self.opened + RETRY;
            }
        }
        self.out.as_ref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, rc::Rc};

    #[derive(Default)]
    struct Device {
        opened: Cell<u32>,
        closed: Cell<u32>,
        paused: Cell<bool>,
        lost: Cell<bool>,
        /// it went while it stood, which only the start tells.
        refuses: Cell<bool>,
        cleared: Cell<u32>,
    }
    struct Fake(Rc<Device>);
    impl Output for Fake {
        fn pause(&self) -> bool {
            self.0.paused.set(true);
            true
        }
        fn start(&self) -> bool {
            self.0.paused.set(false);
            !self.0.refuses.get()
        }
        fn lost(&self) -> bool {
            self.0.lost.get()
        }
        fn clear(&self) {
            self.0.cleared.set(self.0.cleared.get() + 1);
        }
    }
    impl Drop for Fake {
        fn drop(&mut self) {
            self.0.closed.set(self.0.closed.get() + 1);
        }
    }
    fn frame(sound: &mut Sound<Fake>, device: &Rc<Device>) -> bool {
        sound
            .running(|| {
                device.opened.set(device.opened.get() + 1);
                (device.lost.set(false), device.refuses.set(false), device.paused.set(false));
                Some(Fake(device.clone()))
            })
            .is_some()
    }
    fn counts(device: &Device) -> (u32, u32, u32) {
        (device.opened.get(), device.closed.get(), device.cleared.get())
    }

    #[test]
    fn a_pause_keeps_the_stream_and_what_is_queued() {
        let device = Rc::<Device>::default();
        let mut sound = Sound::new(true);
        assert!(frame(&mut sound, &device));
        sound.stop();
        sound.stop();
        assert!(device.paused.get());
        assert!(frame(&mut sound, &device) && !device.paused.get());
        assert_eq!(counts(&device), (1, 0, 0));
    }

    #[test]
    fn a_state_load_keeps_the_stream_and_drops_the_sound_and_a_save_keeps_both() {
        let device = Rc::<Device>::default();
        let mut sound = Sound::new(true);
        frame(&mut sound, &device);
        // from the menu
        sound.stop();
        sound.cut(true);
        assert!(device.paused.get(), "cleared as it stands");
        assert!(frame(&mut sound, &device) && !device.paused.get());
        sound.cut(false);
        assert!(frame(&mut sound, &device));
        assert_eq!(counts(&device), (1, 0, 1));
    }

    #[test]
    fn a_device_change_opens_it_again() {
        let device = Rc::<Device>::default();
        let mut sound = Sound::new(true);
        frame(&mut sound, &device);
        // told while it plays: it waits out the 2 s since it was opened
        device.lost.set(true);
        assert!(!frame(&mut sound, &device));
        assert_eq!(counts(&device), (1, 1, 0));
        sound.retry = Instant::now();
        assert!(frame(&mut sound, &device));
        // long open, it is back at once
        sound.opened -= RETRY;
        device.lost.set(true);
        assert!(frame(&mut sound, &device));
        assert_eq!(counts(&device), (3, 2, 0));
        // gone while it stood: the start fails
        sound.stop();
        device.refuses.set(true);
        assert!(frame(&mut sound, &device));
        assert_eq!(counts(&device), (4, 3, 0));
        // the window goes
        sound.close();
        assert!(frame(&mut sound, &device));
        assert_eq!(counts(&device), (5, 4, 0));
    }

    #[test]
    fn switched_off_it_is_closed_and_opened_anew() {
        let device = Rc::<Device>::default();
        let mut sound = Sound::new(false);
        for stop in [Sound::stop, |sound: &mut Sound<Fake>| sound.cut(true), |sound: &mut Sound<Fake>| sound.cut(false)] {
            assert!(frame(&mut sound, &device));
            stop(&mut sound);
            assert!(sound.get().is_none());
        }
        assert_eq!(counts(&device), (3, 3, 0));
    }
}
