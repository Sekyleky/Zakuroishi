use std::path::PathBuf;

const SLOW_SPEED_PERCENT: f64 = 98.5;
const GPU_BOUND_SHARE: f64 = 0.6;
const CPU_BOUND_SHARE: f64 = 0.85;
const SLOW_WINDOWS: u32 = 12;

#[derive(Clone, Copy)]
pub(crate) struct Window {
    pub speed_percent: f64,
    pub frame_ms: f64,
    pub core_ms: f64,
    pub gpu_wait_ms: f64,
    pub gpu_ms: Option<f64>,
}

impl Window {
    fn slow_for_the_gpu(&self) -> Option<bool> {
        let gpu_ms = self.gpu_ms?;
        Some(self.speed_percent < SLOW_SPEED_PERCENT
            && gpu_ms >= self.frame_ms * GPU_BOUND_SHARE
            && self.core_ms - self.gpu_wait_ms < self.frame_ms * CPU_BOUND_SHARE)
    }
}

pub(crate) struct Fit {
    file: Option<PathBuf>,
    chosen_by_player: u32,
    resolution: u32,
    next: u32,
    slow: u32,
    counted: u32,
}

impl Fit {
    pub(crate) fn start(on: bool, data: &std::path::Path, base: u32, chosen_for_game: bool) -> (Self, Option<String>) {
        let path = data.join("fit-resolution");
        let mut fit = Fit { file: None, chosen_by_player: base, resolution: base, next: base, slow: 0, counted: 0 };
        if !on || chosen_for_game {
            let _ = std::fs::remove_file(path);
            return (fit, None);
        }
        let stored = std::fs::read_to_string(&path).ok().and_then(|text| {
            let mut numbers = text.split_whitespace().map(|n| n.parse::<u32>().ok());
            Some((numbers.next()??, numbers.next()??, numbers.next()??))
        });
        fit.file = Some(path);
        let mut message = None;
        if let Some((_, lowered, told)) = stored.filter(|&(from, to, _)| from == base && (1..base).contains(&to)) {
            (fit.resolution, fit.next) = (lowered, lowered);
            if told != lowered {
                fit.save();
                message = Some(format!("The graphics chip was too slow last time, so this game now runs at {lowered}× instead of {base}×. To undo, turn off \"Lower the resolution after a slow session\" for this game."));
            }
        }
        (fit, message)
    }

    pub(crate) fn resolution(&self) -> u32 {
        self.resolution
    }

    pub(crate) fn window(&mut self, window: Window) {
        if self.file.is_none() || self.resolution <= 1 {
            return;
        }
        let Some(slow) = window.slow_for_the_gpu() else { return };
        self.counted += 1;
        self.slow += u32::from(slow);
        let lower = self.slow >= SLOW_WINDOWS && self.slow * 2 >= self.counted;
        let next = self.resolution - u32::from(lower);
        if next != self.next {
            self.next = next;
            self.save();
            log::info!("fit resolution: next start {next}x, now {}x, {} of {} windows slow for the graphics chip", self.resolution, self.slow, self.counted);
        }
    }

    fn save(&self) {
        let Some(path) = &self.file else { return };
        let text = format!("{} {} {}", self.chosen_by_player, self.next, self.resolution);
        if let Err(error) = std::fs::write(path, text) {
            log::warn!("fit resolution not saved: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GPU_BOUND: Window = Window { speed_percent: 96.8, frame_ms: 16.67, core_ms: 9.65, gpu_wait_ms: 0.0, gpu_ms: Some(11.6) };
    const CPU_BOUND: Window = Window { core_ms: 18.0, ..GPU_BOUND };
    const WAITING_ON_GPU: Window = Window { gpu_wait_ms: 8.0, ..CPU_BOUND };
    const LIGHT_GPU: Window = Window { gpu_ms: Some(8.5), ..GPU_BOUND };
    const FULL_SPEED: Window = Window { speed_percent: 99.6, ..GPU_BOUND };
    const NO_DATA: Window = Window { gpu_ms: None, ..GPU_BOUND };

    fn folder(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("zakuro-fit-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    fn session(data: &std::path::Path, base: u32, windows: &[(Window, u32)]) -> (u32, bool) {
        let (mut fit, message) = Fit::start(true, data, base, false);
        for &(window, times) in windows {
            (0..times).for_each(|_| fit.window(window));
        }
        (fit.resolution(), message.is_some())
    }

    #[test]
    fn a_session_lowers_the_next_start_only_when_the_gpu_held_it_back() {
        let table: &[(&str, u32, &[(Window, u32)], u32)] = &[
            ("gpu bound", 3, &[(GPU_BOUND, 12)], 2),
            ("too short", 3, &[(GPU_BOUND, 11)], 3),
            ("cpu bound", 3, &[(CPU_BOUND, 40)], 3),
            ("core time is gpu waiting", 3, &[(WAITING_ON_GPU, 12)], 2),
            ("light gpu", 3, &[(LIGHT_GPU, 40)], 3),
            ("full speed", 3, &[(FULL_SPEED, 40)], 3),
            ("no gpu timing", 3, &[(NO_DATA, 40)], 3),
            ("mostly fine", 3, &[(GPU_BOUND, 12), (FULL_SPEED, 13)], 3),
            ("half slow", 3, &[(FULL_SPEED, 12), (GPU_BOUND, 12)], 2),
            ("one step a session", 4, &[(GPU_BOUND, 100)], 3),
            ("already 1x", 1, &[(GPU_BOUND, 40)], 1),
            ("half scale", 0, &[(GPU_BOUND, 40)], 0),
        ];
        for &(name, base, windows, expected) in table {
            let data = folder("table");
            assert_eq!(session(&data, base, windows), (base, false), "{name}");
            assert_eq!(session(&data, base, &[]).0, expected, "{name}");
        }
    }

    #[test]
    fn a_lowered_resolution_is_kept_told_once_and_never_goes_below_1x() {
        let data = folder("kept");
        session(&data, 3, &[(GPU_BOUND, 12)]);
        assert_eq!(session(&data, 3, &[(FULL_SPEED, 40)]), (2, true));
        assert_eq!(session(&data, 3, &[(GPU_BOUND, 12)]), (2, false));
        assert_eq!(session(&data, 3, &[(GPU_BOUND, 40)]), (1, true));
        assert_eq!(session(&data, 3, &[]), (1, false));
    }

    #[test]
    fn a_player_choice_or_the_switch_off_wins_and_forgets() {
        for (on, chosen) in [(false, false), (true, true)] {
            let data = folder("forget");
            session(&data, 3, &[(GPU_BOUND, 12)]);
            let (mut fit, message) = Fit::start(on, &data, 3, chosen);
            (0..40).for_each(|_| fit.window(GPU_BOUND));
            assert_eq!((fit.resolution(), message), (3, None));
            assert_eq!(session(&data, 3, &[]), (3, false));
        }
        let data = folder("global");
        session(&data, 3, &[(GPU_BOUND, 12)]);
        assert_eq!(session(&data, 4, &[]), (4, false));
    }
}
