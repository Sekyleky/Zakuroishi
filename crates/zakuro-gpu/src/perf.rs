use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

macro_rules! switches {
    ($($name:ident)*) => {
        #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
        pub struct Switches { $(pub $name: bool,)* }

        struct Live { $($name: AtomicBool,)* }
        static LIVE: Live = Live { $($name: AtomicBool::new(false),)* };

        pub fn set(switches: Switches) {
            $(LIVE.$name.store(switches.$name, Relaxed);)*
        }

        $(pub fn $name() -> bool {
            LIVE.$name.load(Relaxed) || forced_in_tests(stringify!($name))
        })*
    };
}

switches! {
    third_frame_in_flight
    pre_rotate
    fit_resolution
    half_step_resolution
    lean_passes
    cull_first
    lean_helpers
}

fn forced_in_tests(name: &str) -> bool {
    cfg!(test) && std::env::var("ZAKURO_PERF").is_ok_and(|names| names.split(',').any(|forced| forced == name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_switch_is_off_by_default() {
        assert_eq!(Switches::default(), Switches {
            third_frame_in_flight: false,
            pre_rotate: false,
            fit_resolution: false,
            half_step_resolution: false,
            lean_passes: false,
            cull_first: false,
            lean_helpers: false,
        });
    }
}
