use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

macro_rules! switches {
    ($($name:ident = $default:literal),* $(,)?) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub struct Switches { $(pub $name: bool,)* }

        impl Default for Switches {
            fn default() -> Self {
                Self { $($name: $default,)* }
            }
        }

        struct Live { $($name: AtomicBool,)* }
        static LIVE: Live = Live { $($name: AtomicBool::new($default),)* };

        pub fn set(switches: Switches) {
            $(LIVE.$name.store(switches.$name, Relaxed);)*
        }

        $(pub fn $name() -> bool {
            LIVE.$name.load(Relaxed) || forced_in_tests(stringify!($name))
        })*
    };
}

switches! {
    pre_rotate = false,
    fit_resolution = false,
    half_step_resolution = false,
    lean_passes = false,
    lean_helpers = false,
    force_blending = false,
    image_block_prefetch = false,
    compiler_background = false,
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
            pre_rotate: false,
            fit_resolution: false,
            half_step_resolution: false,
            lean_passes: false,
            lean_helpers: false,
            force_blending: false,
            image_block_prefetch: false,
            compiler_background: false,
        });
    }
}
