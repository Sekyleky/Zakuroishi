use std::cell::RefCell;
use std::time::{Duration, Instant};

macro_rules! parts {
    ($($part:ident => $name:literal),+ $(,)?) => {
        #[derive(Clone, Copy)]
        pub(crate) enum Part { $($part),+ }
        const NAMES: &[&str] = &[$($name),+];
    };
}

parts! {
    Allocate => "alloc",
    BlockAllocate => "image_block_alloc",
    Image => "image_create",
    Buffer => "buffer_create",
    Mapping => "map",
    Release => "resource_release",
    Pipeline => "pipeline",
    General => "general_pipeline",
    Probe => "pipeline_probe",
    CompilerWait => "compiler_wait",
    ShaderModule => "shader_module",
    Cache => "cache_io",
    RasterFence => "raster_fence",
    PresentFence => "present_fence",
    Acquire => "present_image",
    PresentSubmit => "present_submit",
    Present => "queue_present",
    Swapchain => "swapchain",
    SurfaceUpload => "surface_upload",
    ScreenUpload => "screen_upload",
    Framegen => "framegen",
    DriverObjects => "driver_objects",
}

thread_local! {
    static TIMES: RefCell<Option<[Duration; NAMES.len()]>> = const { RefCell::new(None) };
}

pub fn begin() {
    TIMES.with(|times| *times.borrow_mut() = Some([Duration::ZERO; NAMES.len()]));
}

pub fn finish() -> HitchParts {
    HitchParts(TIMES.take().unwrap_or([Duration::ZERO; NAMES.len()]))
}

pub struct HitchParts([Duration; NAMES.len()]);

impl std::fmt::Display for HitchParts {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for (name, time) in NAMES.iter().zip(self.0).filter(|(_, time)| !time.is_zero()) {
            write!(out, " {name}_ms={:.2}", time.as_secs_f64() * 1000.0)?;
        }
        Ok(())
    }
}

pub(crate) struct Timed(Part, Option<Instant>);

pub(crate) fn time(part: Part) -> Timed {
    Timed(part, TIMES.with(|times| times.borrow().is_some()).then(Instant::now))
}

pub(crate) fn measure<T>(part: Part, work: impl FnOnce() -> T) -> T {
    let _time = time(part);
    work()
}

pub(crate) fn record(part: Part, duration: Duration) {
    TIMES.with(|times| {
        if let Some(values) = times.borrow_mut().as_mut() {
            values[part as usize] += duration;
        }
    });
}

impl Drop for Timed {
    fn drop(&mut self) {
        if let Some(started) = self.1 {
            record(self.0, started.elapsed());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hitch_details_only_include_this_frames_thread_and_work() {
        begin();
        record(Part::Image, Duration::from_millis(2));
        std::thread::spawn(|| record(Part::Image, Duration::from_secs(2))).join().unwrap();
        assert_eq!(finish().to_string(), " image_create_ms=2.00");
        record(Part::Image, Duration::from_secs(1));
        begin();
        assert!(finish().to_string().is_empty());
    }
}
