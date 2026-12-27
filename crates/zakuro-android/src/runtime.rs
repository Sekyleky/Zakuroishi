use crate::{
    audio::Audio,
    output::Sound,
    bridge::{self, Command},
    geometry,
    input::Input,
    pacing::{cadence, catch_up_steps, choose_refresh, may_add_pictures, presents_per_tick, FastPanel, SlowWatch, emulation_rates, held_at_60, next_deadline, outruns_60, PACE_WINDOW},
    presentation::cpu_pixels,
    platform,
    sensors::Sensors,
    settings::{Advanced, Binding, RightStick},
    storage::{refusal, Ask},
};
use android_activity::{
    input::{Axis, InputEvent, KeyAction, MotionAction, Source},
    AndroidApp, InputStatus, MainEvent, PollEvent,
};
use ndk::native_window::NativeWindow;
use raw_window_handle::{
    AndroidDisplayHandle, DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle,
    WindowHandle,
};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use zakuro_common::Screen;
use zakuro_core::{Config, FrameOutcome, System};
use zakuro_gpu::{
    backend::{framegen, lateness, vulkan::VulkanPresenter}, GpuScreen, Overlay, OverlayMesh, OverlayTexture,
    OverlayVertex, PresentError, Presenter, ScreenImage, SharedDevice,
};

// Keep a NativeWindow reference until its Vulkan surface has been destroyed.
struct Window(NativeWindow);
/// the main window's settings: its display's, or the on-screen console's while that shows.
fn main_view(settings: &Advanced, second: bool) -> Advanced {
    geometry::console(geometry::display(settings, false, second), bridge::console())
}

/// A fixed 60 Hz source lets a 120 Hz panel hold an even 2-vsync cadence.
fn request_frame_rate(window: &Window, rate: f32) {
    // Exported by libnativewindow, not libandroid; ndk-sys alone leaves it unresolved at dlopen.
    #[link(name = "nativewindow")]
    extern "C" {
        fn ANativeWindow_setFrameRate(window: *mut ndk_sys::ANativeWindow, rate: f32, compatibility: i8) -> i32;
    }
    let result = unsafe { ANativeWindow_setFrameRate(window.0.ptr().as_ptr(), rate, 1) };
    log::info!("ANativeWindow_setFrameRate({rate}, fixed_source) = {result}");
}
impl HasWindowHandle for Window {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        self.0.window_handle()
    }
}
impl HasDisplayHandle for Window {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        Ok(unsafe { DisplayHandle::borrow_raw(AndroidDisplayHandle::new().into()) })
    }
}
struct Surface {
    presenter: VulkanPresenter,
    window: Window,
    /// the frame rate asked of the window.
    rate: f32,
    shared: bool,
    settings: Advanced,
    cursor_texture: bool,
    /// EnlargeScreen is on: configure shows the screens the other way round.
    enlarged: bool,
    cpu_images: [Option<zakuro_core::Screen>; 3],
}
impl Surface {
    /// device is the renderer's, for a second display to show its images too.
    fn new(window: NativeWindow, settings: &Advanced, entry: ash::Entry, device: Option<Arc<SharedDevice>>) -> Result<Self, String> {
        let window = Window(window);
        request_frame_rate(&window, 60.0);
        let size = (
            window.0.width().max(1) as u32,
            window.0.height().max(1) as u32,
        );
        let on_device = device.and_then(|device| {
            VulkanPresenter::with_device(&window, size, device)
                .inspect_err(|e| log::warn!("the second display gets its screens read back, {e}"))
                .ok()
        });
        let presenter = match on_device {
            Some(presenter) => Ok(presenter),
            None => VulkanPresenter::with_entry(&window, size, entry),
        }
        .map_err(|e| {
            format!("Could not start Vulkan. Zakuro needs a Vulkan 1.3 capable driver. {e}")
        })?;
        let mut surface = Self {
            presenter,
            window,
            rate: 60.0,
            shared: false,
            settings: settings.clone(),
            cursor_texture: false,
            enlarged: false,
            cpu_images: [None, None, None],
        };
        surface.configure(settings);
        Ok(surface)
    }
    /// shows the renderer's images straight when this presenter is on its device.
    fn share_with(&mut self, renderer: Option<&Arc<SharedDevice>>) {
        self.shared = renderer.is_some_and(|renderer| {
            self.presenter.shared_device().is_some_and(|own| Arc::ptr_eq(&own, renderer))
        });
    }
    /// Presents to Android's next window on the same Vulkan device, so the renderer's
    /// images stay shared at full resolution after an app switch.
    fn reattach(&mut self, window: NativeWindow) -> Result<(), String> {
        let window = Window(window);
        request_frame_rate(&window, self.rate);
        let size = (window.0.width().max(1) as u32, window.0.height().max(1) as u32);
        self.presenter.attach_surface(&window, size).map_err(|e| e.to_string())?;
        self.window = window;
        Ok(())
    }
    fn set_rate(&mut self, rate: f32) {
        if self.rate != rate {
            self.rate = rate;
            request_frame_rate(&self.window, rate);
        }
    }
    fn configure(&mut self, settings: &Advanced) {
        let settings = &geometry::enlarged(settings, self.enlarged);
        self.settings = settings.clone();
        self.presenter.set_layout(geometry::layout(settings));
        self.presenter.set_orientation(geometry::orientation(settings));
        self.presenter.set_top_width(settings.top_width);
        zakuro_gpu::raster::set_wide(if settings.widen_3d { settings.top_width } else { 400.0 });
        zakuro_gpu::raster::set_field_of_view(settings.field_of_view);
        zakuro_gpu::raster::set_late_screens(settings.late_screens);
        self.presenter
            .set_scaling(geometry::filter(settings), settings.integer_scale);
        self.presenter.set_stereo(geometry::stereo(settings));
        self.presenter
            .set_geometry(settings.stretch, settings.swap_screens, geometry::spacing(settings));
        let (effect, strength) = geometry::effect(settings);
        self.presenter.set_picture_effect(effect, strength);
        self.presenter.set_background(geometry::background(settings));
    }
    /// the Custom picture effect's shader from the app's shaders folder, compiled once per
    /// presenter; on any error the normal picture shows and the message names the file.
    fn load_picture_shader(&mut self, app: &AndroidApp) {
        if self.settings.picture_effect != crate::settings::PictureEffect::Custom {
            return;
        }
        let name = &self.settings.custom_shader;
        let result = match app.external_data_path() {
            _ if name.is_empty() => Err("no Custom shader file is set".to_owned()),
            Some(base) => zakuro_gpu::backend::picture_shader::load(&base.join("shaders"), name)
                .and_then(|spirv| self.presenter.set_custom_shader(Some(&spirv)).map_err(|e| format!("{name}: {e}"))),
            None => Err("the shaders folder is unavailable".to_owned()),
        };
        if let Err(error) = result {
            platform::message(app, &format!("Picture shader not used, {error}"));
        }
    }
    fn resize(&mut self) {
        self.presenter.resize(
            self.window.0.width().max(1) as u32,
            self.window.0.height().max(1) as u32,
        );
    }
    fn touch(&self, x: f32, y: f32) -> Option<(u16, u16)> {
        geometry::touch(
            &self.settings,
            self.window.0.width().max(1) as u32,
            self.window.0.height().max(1) as u32,
            x,
            y,
        )
    }
    fn present(
        &mut self,
        system: &mut System,
        cursor: Option<[f32; 2]>,
    ) -> Result<(), PresentError> {
        let shown = geometry::places(
            &self.settings,
            self.window.0.width().max(1) as u32,
            self.window.0.height().max(1) as u32,
            system.draws_in_3d(),
        );
        let empty = (std::sync::Arc::new(Vec::new()), 0, 0);
        let (top, top_gpu) = if shown
            .iter()
            .any(|(_, s)| matches!(s, zakuro_gpu::Shown::Top | zakuro_gpu::Shown::Both))
        {
            picture(system, Screen::Top, self.shared)
        } else {
            (empty.clone(), None)
        };
        let (bottom, bottom_gpu) = if shown.iter().any(|(_, s)| *s == zakuro_gpu::Shown::Bottom) {
            picture(system, Screen::Bottom, self.shared)
        } else {
            (empty.clone(), None)
        };
        let right = if shown
            .iter()
            .any(|(_, s)| matches!(s, zakuro_gpu::Shown::Right | zakuro_gpu::Shown::Both))
        {
            right_picture(system, self.shared)
        } else {
            None
        };
        let (right, right_gpu) = right
            .as_ref()
            .map(|(image, gpu)| (image, *gpu))
            .unwrap_or((&empty, None));
        let top_pixels = cpu_pixels(&mut self.cpu_images[0], &top, top_gpu.is_some());
        let bottom_pixels = cpu_pixels(&mut self.cpu_images[1], &bottom, bottom_gpu.is_some());
        let right_pixels = cpu_pixels(&mut self.cpu_images[2], right, right_gpu.is_some());
        let mut overlay = Overlay::default();
        if let Some(cursor) = cursor {
            self.cursor(cursor, &mut overlay);
        }
        let result = self.presenter.present(
            ScreenImage {
                pixels: top_pixels,
                width: top.1,
                height: top.2,
                gpu: top_gpu,
            },
            ScreenImage {
                pixels: bottom_pixels,
                width: bottom.1,
                height: bottom.2,
                gpu: bottom_gpu,
            },
            ScreenImage {
                pixels: right_pixels,
                width: right.1,
                height: right.2,
                gpu: right_gpu,
            },
            &overlay,
        );
        if result.is_err() {
            self.cpu_images = [None, None, None];
        }
        result
    }
    fn cursor(&mut self, cursor: [f32; 2], overlay: &mut Overlay) {
        let width = self.window.0.width().max(1) as u32;
        let height = self.window.0.height().max(1) as u32;
        let id = u64::MAX;
        if !self.cursor_texture {
            overlay.textures.push(OverlayTexture {
                id,
                offset: None,
                size: [1, 1],
                pixels: vec![255; 4],
                linear: false,
            });
            self.cursor_texture = true;
        }
        for (v, shown) in geometry::places(&self.settings, width, height, true) {
            if shown != zakuro_gpu::Shown::Bottom {
                continue;
            }
            let (x, y) = geometry::point(&self.settings, v, cursor);
            let mut mesh = OverlayMesh {
                texture: id,
                clip: [
                    v.x.max(0.0) as u32,
                    v.y.max(0.0) as u32,
                    (v.x + v.width).min(width as f32) as u32,
                    (v.y + v.height).min(height as f32) as u32,
                ],
                vertices: Vec::new(),
                indices: Vec::new(),
            };
            for [left, top, right, bottom] in [
                [x - 7.0, y - 1.5, x + 7.0, y + 1.5],
                [x - 1.5, y - 7.0, x + 1.5, y + 7.0],
            ] {
                let base = mesh.vertices.len() as u32;
                for position in [[left, top], [right, top], [right, bottom], [left, bottom]] {
                    mesh.vertices.push(OverlayVertex {
                        position,
                        uv: [0.5; 2],
                        color: [255, 220, 64, 255],
                    });
                }
                mesh.indices
                    .extend([base, base + 1, base + 2, base, base + 2, base + 3]);
            }
            overlay.meshes.push(mesh);
        }
    }
}
fn right_picture(
    system: &mut System,
    shared: bool,
) -> Option<(zakuro_core::Screen, Option<GpuScreen>)> {
    if shared {
        if let Some(gpu) = system.gpu_right_eye() {
            return Some((
                (std::sync::Arc::new(Vec::new()), system.gpu.scaled(400), system.gpu.scaled(240)),
                Some(gpu),
            ));
        }
    }
    system.read_right_eye_scaled().map(|screen| (screen, None))
}
fn picture(
    system: &mut System,
    screen: Screen,
    shared: bool,
) -> (zakuro_core::Screen, Option<GpuScreen>) {
    if shared {
        if let Some(gpu) = system.gpu_screen(screen) {
            return (
                (
                    std::sync::Arc::new(Vec::new()),
                    system.gpu.scaled(screen.width()),
                    system.gpu.scaled(screen.height()),
                ),
                Some(gpu),
            );
        }
    }
    // Counted for the benchmark line: each fallback copies the screen on the CPU at render scale.
    CPU_SCREENS[screen as usize].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    (system.read_screen_scaled(screen), None)
}
static CPU_SCREENS: [std::sync::atomic::AtomicU32; 2] = [std::sync::atomic::AtomicU32::new(0), std::sync::atomic::AtomicU32::new(0)];

impl Input {
    fn read(&mut self, app: &AndroidApp, surface: Option<&Surface>, settings: &Advanced) {
        let Ok(mut events) = app.input_events_iter() else {
            return;
        };
        let (mut menu, mut swiped) = (false, false);
        while events.next(|event| {
            match event {
                InputEvent::KeyEvent(key) => {
                    let code = u32::from(key.key_code()) as i32;
                    if code == 4 {
                        menu |= key.action() == KeyAction::Up;
                        return InputStatus::Handled;
                    }
                    if !crate::input::accepts(settings, code) {
                        return InputStatus::Unhandled;
                    }
                    match key.action() {
                        // a hotkey held through a pause would otherwise fire again on its repeats
                        KeyAction::Down if key.repeat_count() > 0 && (settings.possible_hotkey(code) || settings.binding(code) == Some(Binding::FastForwardToggle)) => {}
                        KeyAction::Down => {
                            self.keys.insert(code);
                            self.latched.insert(code);
                            self.timed(code, true, key.event_time());
                        }
                        KeyAction::Up => {
                            self.keys.remove(&code);
                            self.timed(code, false, key.event_time());
                        }
                        _ => return InputStatus::Unhandled,
                    }
                }
                InputEvent::MotionEvent(motion) => {
                    let source: u32 = motion.source().into();
                    if source & u32::from(Source::Joystick) == u32::from(Source::Joystick) {
                        if motion.pointer_count() == 0 {
                            return InputStatus::Unhandled;
                        }
                        let p = motion.pointer_at_index(0);
                        self.state.circle_x = p.axis_value(Axis::X);
                        self.state.circle_y = -p.axis_value(Axis::Y);
                        self.state.c_stick_x = p.axis_value(Axis::Z);
                        self.state.c_stick_y = -p.axis_value(Axis::Rz);
                        let before = std::mem::take(&mut self.axes);
                        for (pressed, bit) in [
                            (p.axis_value(Axis::HatX) < -0.5, 21),
                            (p.axis_value(Axis::HatX) > 0.5, 22),
                            (p.axis_value(Axis::HatY) < -0.5, 19),
                            (p.axis_value(Axis::HatY) > 0.5, 20),
                            (
                                p.axis_value(Axis::Ltrigger).max(p.axis_value(Axis::Brake)) > 0.5,
                                104,
                            ),
                            (
                                p.axis_value(Axis::Rtrigger).max(p.axis_value(Axis::Gas)) > 0.5,
                                105,
                            ),
                        ] {
                            if pressed {
                                self.axes.insert(bit);
                                self.latched.insert(bit);
                                self.timed(bit, true, motion.event_time());
                            }
                        }
                        for &bit in &before {
                            if !self.axes.contains(&bit) {
                                self.timed(bit, false, motion.event_time());
                            }
                        }
                    } else if source & u32::from(Source::Touchscreen)
                        == u32::from(Source::Touchscreen)
                    {
                        match motion.action() {
                            MotionAction::Cancel | MotionAction::Up => {
                                self.edge.up();
                                self.finger = None;
                                self.state.touch = None;
                            }
                            MotionAction::PointerUp => {
                                if motion.pointer_index() < motion.pointer_count() && self.edge.holds(motion.pointer_at_index(motion.pointer_index()).pointer_id()) {
                                    self.edge.up();
                                }
                                if motion.pointer_index() < motion.pointer_count()
                                    && Some(
                                        motion
                                            .pointer_at_index(motion.pointer_index())
                                            .pointer_id(),
                                    ) == self.finger
                                {
                                    self.finger = None;
                                    self.state.touch = None;
                                }
                            }
                            MotionAction::Down | MotionAction::PointerDown | MotionAction::Move => {
                                if matches!(motion.action(), MotionAction::Down) && motion.pointer_count() > 0 {
                                    let p = motion.pointer_at_index(0);
                                    let on_screen = surface.map_or(true, |s| s.touch(p.x(), p.y()).is_some());
                                    self.edge.down(bridge::edge_swipe(), p.pointer_id(), p.x(), p.y(), on_screen);
                                }
                                for p in motion.pointers() {
                                    swiped |= self.edge.moved(p.pointer_id(), p.x(), p.y());
                                }
                                for p in motion.pointers() {
                                    if self.edge.holds(p.pointer_id()) {
                                        continue;
                                    }
                                    let position = surface.and_then(|s| s.touch(p.x(), p.y()));
                                    if self.finger == Some(p.pointer_id())
                                        || (self.finger.is_none() && position.is_some())
                                    {
                                        self.finger = Some(p.pointer_id());
                                        self.state.touch = position;
                                        self.latched_touch = position.or(self.latched_touch);
                                        break;
                                    }
                                }
                            }
                            _ => return InputStatus::Unhandled,
                        }
                    } else {
                        return InputStatus::Unhandled;
                    }
                }
                _ => return InputStatus::Unhandled,
            }
            InputStatus::Handled
        }) {}
        if menu {
            platform::pause_menu(app);
        }
        if swiped {
            platform::hotkey(app, "quick_swipe");
        }
    }
}

/// the longest the first frame waits for shader warm-up.
const WARM_HOLD_CAP: Duration = Duration::from_secs(30);

/// pictures that went up on the top screen: the game's own that were not replaced first, and generated ones.
fn pictures_shown() -> u64 {
    use std::sync::atomic::Ordering::Relaxed;
    (zakuro_core::DISTINCT_PICTURES.load(Relaxed) + framegen::GENERATED_SHOWN.load(Relaxed)).saturating_sub(framegen::REAL_DROPPED.load(Relaxed))
}

/// gives the game the room, under the player's nickname and this install's console number while
/// in it (two consoles in a room must not share the core's default), and tells the room the game.
fn link_room(system: &mut System, room: &zakuro_core::room::Connection, settings: &crate::settings::Advanced, launch: &platform::Launch) {
    system.room = Some(room.link());
    system.config.username = crate::room::nickname(settings);
    if let Some(id) = launch.console_id {
        system.config.console_id = id;
    }
    room.playing(&launch.name);
}

/// ends the clip being recorded or played and says so; an error when the game did not come back from a playback.
fn stop_clip(app: &AndroidApp, system: &mut System, why: Option<&str>) -> Result<(), String> {
    let playing = system.plays_clip();
    match system.stop_clip() {
        Ok(Some(path)) => {
            let name = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
            let why = why.map(|why| format!(" It ends here: {why}.")).unwrap_or_default();
            platform::message(app, &format!("{name} saved.{why}"));
        }
        Ok(None) if playing => platform::message(app, &format!("{} Back to your game.", why.unwrap_or("Clip stopped."))),
        Ok(None) => {}
        Err(error) if playing => return Err(format!("The game could not go on after the clip: {error}. Your save was not changed.")),
        Err(error) => platform::message(app, &format!("Clip not saved: {error}.")),
    }
    Ok(())
}

/// says how saving a slot ended; Java takes the slot's picture only when it is on the disk.
fn tell_saved(app: &AndroidApp, slot: u8, result: Result<(), String>) {
    let what = if slot == 0 { "Quick state".to_string() } else { format!("Slot {slot}") };
    match result {
        Ok(()) => {
            platform::message(app, &format!("{what} saved"));
            platform::state_saved(app, slot);
        }
        Err(error) => platform::message(app, &format!("{what} not saved: {error}")),
    }
}

/// both screens at about the console's own size, the picture beside a clip.
fn clip_picture(system: &mut System) -> (Vec<u8>, u32, u32) {
    let (top, bottom) = (system.read_screen_scaled(Screen::Top), system.read_screen_scaled(Screen::Bottom));
    crate::clips::smaller(crate::shot::both_screens((&top.0, top.1, top.2), (&bottom.0, bottom.1, bottom.2)), 400)
}

/// a video being made: of the clip that plays, with its length in seconds, or of the game as it is played.
struct Filming {
    recorder: crate::video::Recorder,
    clip: Option<f64>,
}

impl Filming {
    /// what Game is told, and the percent of the clip.
    fn state(&self) -> (i32, i32) {
        self.clip.map_or((1, 0), |clip| (2, ((self.recorder.seconds() / clip * 100.0) as i32).min(100)))
    }

    /// the app is left: a recording is a video up to here, half a clip is not the clip.
    fn leave(&mut self) {
        if self.recorder.runs() {
            self.recorder.end(self.clip.is_none());
        }
    }
}

/// starts files/videos/<name>.mp4 with the phone's encoders.
fn film(files: &std::path::Path, name: &str, waits: bool) -> Result<crate::video::Recorder, String> {
    let folder = files.to_path_buf();
    crate::video::Recorder::start(crate::video::free_name(files, name), waits, move || crate::video::free_space(&folder), crate::video::Phone::open)
}

/// both screens at the resolution they are drawn at, without what is only shown over them. it waits for the GPU.
fn film_pictures(system: &mut System) -> [zakuro_core::Screen; 2] {
    [Screen::Top, Screen::Bottom].map(|screen| match system.upright_screen(screen, false) {
        Some(picture) => picture,
        None => system.read_screen_scaled(screen),
    })
}

/// page faults that had to wait for the storage, this thread's so far.
fn major_faults() -> i64 {
    // linux/resource.h; the libc crate has no name for it on Android
    const RUSAGE_THREAD: libc::c_int = 1;
    // SAFETY: getrusage fills the whole struct, which zeroes are valid for.
    unsafe {
        let mut usage: libc::rusage = std::mem::zeroed();
        libc::getrusage(RUSAGE_THREAD, &mut usage);
        usage.ru_majflt as i64
    }
}

pub fn run(app: &AndroidApp) -> Result<(), String> {
    // Rayon defaults to one worker per core (8 on Snapdragon 8 Gen 2); idle workers spin in the
    // kernel on the cores the emulation thread needs. Three cover the big cores beside it.
    if std::env::var_os("RAYON_NUM_THREADS").is_none() {
        std::env::set_var("RAYON_NUM_THREADS", "3");
    }
    // Android has no XDG_CACHE_HOME or HOME, so the GPU pipeline cache would never persist.
    if std::env::var_os("XDG_CACHE_HOME").is_none() {
        if let Some(files) = app.internal_data_path() {
            let cache = files.join("cache");
            if std::fs::create_dir_all(&cache).is_ok() {
                std::env::set_var("XDG_CACHE_HOME", &cache);
            }
        }
    }
    let mut launch = platform::launch(app)?;
    if option_env!("ZAKURO_QA_OFFLINE").is_some() {
        launch.rooms = false;
    }
    let _session = bridge::Session::start(app);
    let mut settings = launch.advanced.clone();
    if settings.rewind && settings.run_ahead {
        // both note down what memory held before a write; the setting's text says so
        log::info!("Run-ahead is off while Rewind is on.");
        settings.run_ahead = false;
    }
    if settings.run_ahead && (settings.interpolate || settings.frame_generation || settings.dump_textures) {
        platform::message(app, "Run-ahead disabled for interpolation, frame generation or texture dumping.");
        settings.run_ahead = false;
    }
    if !launch.rooms {
        settings.room_mode = crate::settings::RoomMode::Off; // the launcher did not allow rooms: a stored room is ignored
    }
    // The stock Qualcomm driver throws a C++ exception from pipeline creation for
    // translated vertex shaders, which Rust cannot unwind: the process aborts.
    // shortcut: "no custom driver" stands for "stock Qualcomm"; check the device name if other SoCs matter.
    if settings.safe_gpu_shaders && !settings.custom_driver && settings.shader_mode == crate::settings::ShaderMode::Gpu {
        log::warn!("GPU vertex shaders on the system driver: using Auto (safe_gpu_shaders)");
        platform::message(app, "GPU vertex shaders crash the system driver, using Auto. Turn off the guard in Performance settings to test.");
        settings.shader_mode = crate::settings::ShaderMode::Auto;
    }
    // The game runs as if the switch were off, on the renderer's side too.
    if settings.frame_generation && !app.internal_data_path().is_some_and(|files| framegen::shaders_ready(&files.join("lsfg"))) {
        log::warn!("frame generation is on with no imported shaders: off for this run");
        platform::message(app, "Frame generation is off for this game: no Lossless.dll has been imported. Import yours in Performance settings.");
        settings.frame_generation = false;
    }
    // Read by Mesa when the custom driver creates its device, which happens below.
    if settings.custom_driver && settings.turnip_sysmem {
        std::env::set_var("TU_DEBUG", "sysmem");
        log::info!("custom driver: TU_DEBUG=sysmem");
    }
    zakuro_gpu::backend::set_renderer_options(settings.renderer_options());
    zakuro_fs::READ_AHEAD.store(settings.read_ahead, std::sync::atomic::Ordering::Relaxed);
    zakuro_gpu::threads::HELPERS_GIVE_WAY.store(settings.helper_threads_give_way, std::sync::atomic::Ordering::Relaxed);
    zakuro_gpu::raster::set_ambient_occlusion(settings.occlusion_samples(), settings.occlusion_strength as u32);
    // dropped when run returns: the connection first, then the room this device opened
    let (mut _room_server, mut room): (Option<zakuro_core::room::Server>, Option<zakuro_core::room::Connection>) = (None, None);
    // the room settings asked for at start, joined on a thread while the game loads
    let mut joining = crate::room::open_in_background(&settings);
    // the settings the room was joined with, for linking a restarted game
    let mut room_settings = settings.clone();
    let mut room_status_at = Instant::now().checked_sub(Duration::from_secs(1)).unwrap_or_else(Instant::now);
    // Declared before surfaces/core so custom libraries outlive every Vulkan object.
    let driver = crate::driver::Driver::load(launch.driver.as_ref())?;
    let mut paused = false;
    // what Game was told of clips, the step of a playback's speed, and where the clips of all games lie
    let (mut clip_told, mut clip_speed) = (0, 0);
    // the last moments being written, and their seconds
    let mut moment = crate::clips::Moment::default();
    let files = app.internal_data_path().ok_or("the app has no folder of its own")?;
    // the video being made, and what Game was told of it
    let (mut video, mut video_told): (Option<Filming>, _) = (None, (0, 0));
    crate::clips::forget_parts(&files.join("videos"));
    let (mut keyboard_shown, mut keyboard_refused) = (false, false);
    for axis in [
        Axis::Z,
        Axis::Rz,
        Axis::HatX,
        Axis::HatY,
        Axis::Ltrigger,
        Axis::Rtrigger,
        Axis::Brake,
        Axis::Gas,
    ] {
        app.enable_motion_axis(axis);
    }
    let mut surface: Option<Surface> = None;
    let mut second: Option<Surface> = None;
    // Java tries a failed second display again; the player is told of the first failure only, until one draws.
    let mut second_failed = false;
    // The device the renderer draws on, once a game loaded and its screens can be shown from it.
    let mut renderer_device: Option<Arc<SharedDevice>> = None;
    // The main presenter while Android has taken its window away (app switch).
    let mut parked: Option<Surface> = None;
    let mut system: Option<System> = None;
    // resume.state is still to be loaded; GAME_FRAMES when the game started, and whether it has drawn since
    let (mut resume, mut frames_at_start, mut drawn) = (launch.resume, 0u64, false);
    // waits for an open write when dropped, however this function ends
    let mut writer = crate::storage::Writer::default();
    let mut state_key = String::new();
    // what a kept spot of this game is tied to, and the one written that the game may go on past
    let (mut identity, mut kept) = (String::new(), None::<std::path::PathBuf>);
    // the pending resume: its mark, frames since the first picture, refused for a room
    let (mut spot_mark, mut waited, mut held_for_room) = (None::<crate::storage::Mark>, 0u32, false);
    // frames for which a console brought back mid-save, by a spot or the end of a clip, counts as saving still:
    // saving() knows nothing of it
    let mut still_saving = 0u32;
    // Java is leaving: the Resume of its closing menu must not run past the spot just kept
    let mut leaving = false;
    let mut hold: Option<Instant> = None;
    let (mut pace_since, mut pace_frames, mut panel_outruns_60) = (Instant::now(), 0u32, false);
    let mut audio = Sound::<Audio>::new(settings.keep_audio_stream);
    let mut sensors = Sensors::new();
    let mut input = Input::default();
    // held while the Blow binding is: the game's microphone hears noise
    let blowing = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    // the handheld's microphone, closed whenever the game does not run
    let mut microphone = Arc::<std::sync::Mutex<crate::input::Line>>::default();
    let (mut resumed, mut focused, mut destroy) = (false, false, false);
    let mut rotation = platform::rotation(app).unwrap_or(0);
    let mut failure = None;
    let mut frame_time = Duration::from_secs_f64(zakuro_core::CYCLES_PER_FRAME as f64 / 268_111_856.0);
    let mut emulation_interval = settings.emulation_interval(frame_time);
    let mut effective_speed = settings.speed_limit;
    let mut display_paced = effective_speed == 100 && settings.frame_cap == 60;
    let mut present_interval = settings.presentation_interval();
    let mut next_present = Instant::now();
    let mut next_secondary = next_present;
    let mut panel_hz = 60.0;
    // the panel rate the player chose and it offers, and the presents each tick made last
    let (mut chosen_hz, mut per_tick) = (None::<f32>, 1);
    let (mut fast_panel, mut held_by) = (FastPanel::default(), 1);
    let mut doubling = crate::pacing::Doubling::default();
    let mut stats_start = Instant::now();
    let mut stats_frames = 0u32;
    let mut predicted_frames = 0u32;
    let mut qa_prediction_counts = [0u32; 4];
    let mut run_ahead_budget = crate::pacing::RunAheadBudget::default();
    let mut stats_cycles = 0u64;
    // a 120 FPS patch that also runs right at 60, and the slow seconds in a row so far
    let (mut adaptive_120, mut dropped_from_120) = (false, false);
    // a mod runs without its built code: told once, when the interpreter is seen doing the work
    let mut mod_code_missing = false;
    let mut slow_watch = SlowWatch::default();
    // the session's late frames, and the frames that went without added pictures
    let (mut added_pictures, mut late_frames, mut rested_frames) = (crate::pacing::AddedPictures::default(), crate::pacing::LateFrames::default(), 0u32);
    // the frame's sound, trading its room with the console's every frame
    let mut sound = Vec::new();
    let mut window_compiles = (0, 0);
    let mut draw_pipelines = [u64::MAX; 4];
    let mut next_frame = Instant::now();
    let mut benchmark_start = Instant::now();
    let mut benchmark_frames = 0u32;
    let mut benchmark_cycles = 0u64;
    let mut benchmark_presented = 0u32;
    let mut core_time = Duration::ZERO;
    // Averages hide hitches: track the worst frame and frames over budget.
    let (mut worst_core, mut worst_frame, mut slow_frames) = (Duration::ZERO, Duration::ZERO, 0u32);
    let mut present_time = Duration::ZERO;
    let mut last_hitch_log: Option<Instant> = None;
    // The HUD's second: emulation work, worst whole frame, frames over 20 ms (vsync frames are ~16.7 ms).
    let (mut hud_work, mut hud_worst, mut hud_frames, mut hud_slow) = (Duration::ZERO, Duration::ZERO, 0u32, 0u32);
    // Shader compiles (pipelines, vertex programs) at the last hitch line and HUD update.
    let compiles = || {
        let load = |counter: &std::sync::atomic::AtomicU32| counter.load(std::sync::atomic::Ordering::Relaxed);
        (load(&zakuro_gpu::PIPELINES_COMPILED), load(&zakuro_gpu::PROGRAMS_COMPILED))
    };
    let (mut hitch_compiles, mut hud_compiles) = (compiles(), compiles());
    let mut hud_game = zakuro_core::GAME_FRAMES.load(std::sync::atomic::Ordering::Relaxed);
    let mut hud_distinct = pictures_shown();
    let mut told_frame_generation_failed = false;
    let mut frame_generation = app.internal_data_path().map(|files| framegen::FrameGenOptions {
        multiplier: if settings.frame_generation_multiplier >= 4 { 4 } else { 2 },
        flow_percent: settings.frame_generation_flow.clamp(25, 100) as u32,
        dir: files.join("lsfg"),
        rest_at_refresh_rate: settings.frame_generation_rest,
    });
    // Benchmark window baselines: game pictures, distinct pictures, interpolation counts (between, rough, off beat).
    let (mut bench_game, mut bench_distinct, mut bench_counts) = (hud_game, hud_distinct, (0u64, 0u64, 0u64));
    let mut bench_instructions = (0u64, 0u64);
    let mut bench_draws = (0u64, 0u64);
    platform::start_performance_hints(app, &settings, emulation_interval, frame_time);
    if settings.raised_thread_priority {
        platform::raise_thread_priority();
    }
    let mut freeze = crate::freeze::Watch::new();
    loop {
        let filming_now = video.as_ref().is_some_and(|film| film.clip.is_some() && film.recorder.runs());
        freeze.look(resumed && (focused || room.is_some()) && !paused && surface.is_some() && hold.is_none() && !keyboard_shown && !filming_now, system.as_ref(), &settings, launch.resolution);
        let active = resumed && (focused || room.is_some()) && !paused && surface.is_some();
        if !active {
            slow_watch.ignore_until(Instant::now() + Duration::from_secs(5));
        }
        // a clip that plays does not hear the room either
        if let Ok(mut line) = microphone.lock() {
            line.close(!active || system.as_ref().is_some_and(System::plays_clip));
        }
        let timeout = if active {
            // ms-granular wakeup: stop 1 ms short, the tail is spun below.
            next_frame
                .saturating_duration_since(Instant::now())
                .saturating_sub(Duration::from_millis(1))
        } else {
            Duration::from_millis(250)
        };
        app.poll_events(Some(timeout), |event| {
            let PollEvent::Main(event) = event else {
                return;
            };
            match event {
                MainEvent::InitWindow { .. } => {
                    // Back from an app switch: same device, so GPU images stay shared at full resolution.
                    let reattached = match (parked.take(), app.native_window()) {
                        (Some(mut s), Some(window)) => match s.reattach(window) {
                            Ok(()) => {
                                // the second display or the console may have come or gone meanwhile
                                s.configure(&main_view(&settings, second.is_some()));
                                surface = Some(s);
                                next_frame = Instant::now();
                                true
                            }
                            Err(e) => {
                                log::warn!("could not reattach the window ({e}), starting a new presenter");
                                false
                            }
                        },
                        _ => false,
                    };
                    if let (false, Some(window)) = (reattached, app.native_window()) {
                        match Surface::new(window, &main_view(&settings, second.is_some()), driver.entry.clone(), None) {
                            Ok(mut s) => {
                                s.load_picture_shader(app);
                                // Keep the default mailbox path at every speed; the guest timer controls game speed.
                                if system.is_some() {
                                    // Only when reattaching failed: the renderer keeps its device, so screens are read back.
                                    log::warn!("window recreated: presentation now uses GPU readback on the new Vulkan device");
                                }
                                surface = Some(s);
                                next_frame = Instant::now();
                            }
                            Err(e) => failure = Some(e),
                        }
                    }
                }
                MainEvent::TerminateWindow { .. } => {
                    // Keep the presenter's device while a game runs; only the surface goes with the window.
                    if let (Some(mut s), true) = (surface.take(), system.is_some()) {
                        s.presenter.detach_surface();
                        parked = Some(s);
                    }
                    if let Some(film) = &mut video {
                        film.leave();
                    }
                    audio.close();
                    input.let_go_all();
                    bridge::clear_input();
                }
                MainEvent::WindowResized { .. } | MainEvent::ContentRectChanged { .. } => {
                    if let Some(s) = &mut surface {
                        s.resize();
                    }
                    input.state.touch = None;
                    input.finger = None;
                }
                MainEvent::ConfigChanged { .. } => {
                    rotation = platform::rotation(app).unwrap_or(rotation);
                    if let Some(s) = &mut surface {
                        s.resize();
                    }
                }
                MainEvent::Resume { .. } => {
                    resumed = true;
                    if let Some(path) = kept.take().filter(|_| !leaving) {
                        writer.wait();
                        crate::storage::retire_resume(&path);
                    }
                    next_frame = Instant::now();
                }
                MainEvent::GainedFocus => {
                    focused = true;
                    next_frame = Instant::now();
                }
                MainEvent::LostFocus => {
                    focused = false;
                    audio.stop();
                    input.let_go_all();
                    bridge::clear_input();
                }
                MainEvent::Pause | MainEvent::Stop => {
                    resumed = false;
                    if let Some(film) = &mut video {
                        film.leave();
                    }
                    audio.stop();
                    input.let_go_all();
                    bridge::clear_input();
                }
                MainEvent::Destroy => {
                    destroy = true;
                    surface = None;
                    parked = None;
                    audio.close();
                }
                MainEvent::LowMemory => {
                    if let Some(system) = &mut system {
                        log::warn!("low memory, the points to rewind to go");
                        system.forget_points();
                    }
                }
                MainEvent::InputAvailable => input.read(app, surface.as_ref(), &settings),
                MainEvent::RedrawNeeded { .. } => {
                    if let (Some(s), Some(system)) = (&mut surface, &mut system) {
                        if let Err(e) = s.present(system, (settings.right_stick == RightStick::Cursor).then_some(input.cursor)) {
                            if !matches!(e, PresentError::OutOfDate) {
                                failure = Some(e.to_string());
                            }
                        }
                    }
                }
                _ => {}
            }
            if let Some(sensors) = &mut sensors {
                sensors.set_active(resumed && (focused || room.is_some()) && !paused && settings.motion_enabled && surface.is_some());
            }
            if !(resumed && (focused || room.is_some()) && !paused && surface.is_some()) {
                benchmark_frames = 0;
                benchmark_cycles = 0;
                benchmark_presented = 0;
                stats_cycles = 0;
                stats_frames = 0;
                stats_start = Instant::now();
                (hud_work, hud_worst, hud_frames, hud_slow) = (Duration::ZERO, Duration::ZERO, 0, 0);
                core_time = Duration::ZERO;
                present_time = Duration::ZERO;
            }
        });
        if let Some(result) = joining.as_ref().and_then(|joined| joined.try_recv().ok()) {
            joining = None;
            match result {
                Ok((server, connection, said)) => {
                    platform::message(app, &said);
                    if let Some(system) = &mut system {
                        system.discard_prediction()?;
                        link_room(system, &connection, &room_settings, &launch);
                    }
                    (_room_server, room) = (server, Some(connection));
                }
                Err(message) => platform::message(app, &message),
            }
        }
        // once a second is enough for a dialog the player opens by hand
        if room_status_at.elapsed() >= Duration::from_secs(1) {
            room_status_at = Instant::now();
            let members = room.as_ref().map(|room| room.members()).unwrap_or_default();
            bridge::set_room_status(crate::room::status(room.as_ref().map(|room| (room.room(), members.as_slice())), joining.is_some()));
        }
        // as the desktop does: a room that went away is left, said once, and the game plays on alone
        if room.as_ref().is_some_and(|room| !room.open()) {
            // the desktop's leave_room: the room this device hosts goes too, so joining again can reopen its port
            room = None;
            _room_server = None;
            if let Some(system) = &mut system {
                system.room = None;
            }
            platform::message(app, "Left the room: it closed or the connection was lost. The game runs without local wireless.");
        }
        freeze.at(crate::freeze::Stage::Commands);
        for command in bridge::pending() {
            if room.is_some() && matches!(command, Command::Load(_)) {
                platform::message(app, "Leave the room first to load a state.");
                continue;
            }
            // a slot still being written ends first, and is told while its picture is on the screen
            if matches!(command, Command::Save(_) | Command::Load(_) | Command::SaveResume | Command::Restart | Command::Exit) {
                writer.wait();
                writer.saved().into_iter().for_each(|(slot, result)| tell_saved(app, slot, result));
            }
            let mut saving = still_saving > 0;
            if let Some(system) = &mut system {
                system.discard_prediction()?;
                saving |= system.saving();
                if system.plays_clip() {
                    match command {
                        Command::Restart => stop_clip(app, system, None)?,
                        Command::Save(_) | Command::Load(_) | Command::ReloadCheats | Command::JoinRoom | Command::Rewind(_) | Command::Clip(0 | 1 | 4) => {
                            platform::message(app, "Stop the clip first.");
                            continue;
                        }
                        _ => {}
                    }
                } else if system.records_clip() {
                    match command {
                        Command::Restart => stop_clip(app, system, Some("the game restarts"))?,
                        Command::Load(_) if refusal(Ask::Load, resume, saving).is_none() => stop_clip(app, system, Some("a state was loaded"))?,
                        Command::ReloadCheats => stop_clip(app, system, Some("the cheats changed"))?,
                        _ => {}
                    }
                }
            }
            match command {
                Command::Clip(slot) => {
                    let Some(system) = &mut system else {
                        platform::message(app, "Game has not started yet");
                        continue;
                    };
                    match slot {
                        0 if system.records_clip() => stop_clip(app, system, None)?,
                        0 => {
                            let id = system.title.as_ref().map_or(0, |title| title.program_id());
                            let path = crate::clips::free_name(&crate::clips::folder(&files, id), "Clip");
                            let picture = clip_picture(system);
                            let started = match refusal(Ask::Record, resume, saving) {
                                Some(why) => Err(why.to_string()),
                                None => system.record_clip(&path, &state_key),
                            };
                            match started {
                                Ok(()) => {
                                    std::thread::spawn(move || {
                                        if let Err(error) = crate::clips::write_picture(&path, picture) {
                                            log::warn!("clip picture: {error}");
                                        }
                                    });
                                }
                                Err(error) => platform::message(app, &format!("Not recording: {error}.")),
                            }
                        }
                        1 if !settings.rewind => platform::message(app, "Turn on Rewind in this game's settings to save the last moments."),
                        1 if moment.0.is_some() => platform::message(app, "The last moments are still being saved."),
                        1 => {
                            let id = system.title.as_ref().map_or(0, |title| title.program_id());
                            let path = crate::clips::free_name(&crate::clips::folder(&files, id), "Moment");
                            let picture = clip_picture(system);
                            match system.last_moments(&path, &state_key) {
                                Ok((seconds, write)) => {
                                    let write = move || {
                                        let path = write()?;
                                        if let Err(error) = crate::clips::write_picture(&path, picture) {
                                            log::warn!("clip picture: {error}");
                                        }
                                        Ok(path)
                                    };
                                    match std::thread::Builder::new().name("moment".into()).spawn(write) {
                                        Ok(thread) => moment.0 = Some((thread, seconds)),
                                        Err(error) => platform::message(app, &format!("Not saved: {error}.")),
                                    }
                                }
                                Err(error) => platform::message(app, &format!("Not saved: {error}.")),
                            }
                        }
                        4 => {
                            match &mut video {
                                Some(film) if film.clip.is_none() && film.recorder.runs() => film.recorder.end(true),
                                Some(_) => platform::message(app, "Not recording: another video is still being made."),
                                None if system.gpu.draws_on_gpu() && !system.gpu.shows_directly() => {
                                    platform::message(app, "Not recording: the screens cannot be read without slowing the game. Restart the game and try again.");
                                }
                                None => match film(&files, &launch.name, false) {
                                    Ok(recorder) => video = Some(Filming { recorder, clip: None }),
                                    Err(error) => platform::message(app, &format!("Not recording: {error}.")),
                                },
                            }
                            continue;
                        }
                        2 | 5 if system.plays_clip() => stop_clip(app, system, None)?,
                        3 if system.plays_clip() => {
                            clip_speed = (clip_speed + 1) % crate::clips::SPEEDS.len();
                            continue;
                        }
                        _ => continue,
                    }
                    audio.cut(matches!(slot, 2 | 5));
                    input.let_go_all();
                    bridge::clear_input();
                    next_frame = Instant::now();
                    slow_watch.ignore_until(next_frame + Duration::from_secs(5));
                }
                Command::Rewind(_) if !settings.rewind => platform::message(app, "Turn on Rewind in this game's settings."),
                Command::Rewind(seconds) => {
                    let Some(system) = &mut system else {
                        platform::message(app, "Game has not started yet");
                        continue;
                    };
                    let result = match refusal(Ask::Rewind, resume, saving) {
                        Some(why) => Err(why.to_string()),
                        None if seconds == 0 => system.rewind(),
                        None => system.rewind_by(seconds),
                    };
                    match result {
                        Ok(seconds) => platform::message(app, &format!("Back {seconds:.0} s.")),
                        Err(error) => platform::message(app, &format!("Not rewound: {error}.")),
                    }
                    audio.cut(true);
                    input.let_go_all();
                    bridge::clear_input();
                    next_frame = Instant::now();
                    slow_watch.ignore_until(next_frame + Duration::from_secs(5));
                }
                Command::Pause => {
                    // a local wireless room runs on under the menu: pausing would stall the others
                    paused = room.is_none();
                    audio.stop();
                    input.let_go_all();
                    bridge::clear_input();
                }
                Command::Resume if leaving => {}
                Command::Resume => {
                    // a Resume for a game that runs must not take a tap it has yet to see
                    if paused {
                        input.unpaused();
                    }
                    paused = false;
                    next_frame = Instant::now();
                }
                // Java calls finish() right after; leave on its MainEvent::Destroy. Returning
                // here freed this thread's looper while the input queue was still attached,
                // and NativeActivity.onPause then crashed detaching it.
                Command::Exit => (paused, leaving) = (true, true),
                // the connection goes before the room this device opened, as at the end of run
                Command::ReloadCheats => {
                    if let Some(system) = &mut system {
                        if let Some(program_id) = system.title.as_ref().map(|title| title.program_id()) {
                            // the player's cheats from the file, the enhancements as they were
                            let enhancements: Vec<_> = system.cheats.drain(..).filter(|cheat| cheat.builtin).collect();
                            system.cheats = zakuro_core::cheats::load(&zakuro_core::cheats::path(&launch.data, program_id));
                            log::info!("cheats reloaded, {} on", system.cheats.iter().filter(|cheat| cheat.enabled).count());
                            system.cheats.extend(enhancements);
                            // the points were taken with the old ones
                            system.forget_points();
                        }
                    }
                }
                Command::LeaveRoom if joining.is_some() => {
                    // the joining thread finds no one to hand the room to and drops it
                    joining = None;
                    platform::message(app, "Stopped joining the room.");
                }
                Command::LeaveRoom if room.is_some() => {
                    room = None;
                    _room_server = None;
                    if let Some(system) = &mut system {
                        system.room = None;
                    }
                    platform::message(app, "Left the room. The game runs without local wireless.");
                }
                Command::LeaveRoom => platform::message(app, "Not in a room."),
                Command::JoinRoom if room.is_some() => platform::message(app, "Already in a room. Leave it first."),
                Command::JoinRoom if joining.is_some() => platform::message(app, "Already joining a room."),
                Command::JoinRoom if !launch.rooms => platform::message(app, "Local wireless rooms are not available in this build."),
                Command::JoinRoom => {
                    // Off at launch still joins Room address, as the desktop's Join room does
                    let mut asked = settings.clone();
                    if asked.room_mode == crate::settings::RoomMode::Off {
                        asked.room_mode = crate::settings::RoomMode::Join;
                    }
                    joining = crate::room::open_in_background(&asked);
                    room_settings = asked;
                    platform::message(app, "Joining the room…");
                }
                Command::Restart => {
                    if let Some(film) = &mut video {
                        film.leave();
                    }
                    system = None;
                    if let Some(s) = &mut surface {
                        s.cpu_images = [None, None, None];
                    }
                    if let Some(s) = &mut second {
                        s.cpu_images = [None, None, None];
                    }
                    audio.cut(true);
                    input = Input::default();
                    bridge::clear_input();
                    next_frame = Instant::now();
                    platform::message(app, "Restarting game");
                }
                Command::Recalibrate => {
                    if let Some(sensors) = &mut sensors {
                        sensors.recalibrate();
                    }
                    platform::message(app, "Hold the device still briefly to recalibrate motion");
                }
                // each display shows one fixed screen, as geometry::display places them
                Command::CycleLayout if settings.dual_display && second.is_some() => {
                    platform::message(app, "Layout is fixed with two displays")
                }
                Command::Screenshot => match &mut system {
                    Some(system) => {
                        let top = system.read_screen_scaled(Screen::Top);
                        let bottom = system.read_screen_scaled(Screen::Bottom);
                        let (pixels, width, height) = crate::shot::both_screens((&top.0, top.1, top.2), (&bottom.0, bottom.1, bottom.2));
                        platform::screenshot(app, &pixels, width, height);
                    }
                    None => platform::message(app, "Screenshot failed: the game picture is not ready."),
                },
                Command::Swap | Command::CycleLayout => {
                    if matches!(command, Command::Swap) {
                        settings.swap_screens = !settings.swap_screens;
                    } else {
                        settings.layout = settings.layout.next();
                        platform::message(app, settings.layout.label());
                    }
                    if let Some(surface) = &mut surface {
                        surface.configure(&main_view(&settings, second.is_some()));
                    }
                    if let Some(external) = &mut second {
                        external.configure(&geometry::display(&settings, true, true));
                    }
                    input.state.touch = None;
                    input.finger = None;
                    bridge::clear_input();
                }
                Command::SaveResume => {
                    // still waiting to be loaded, the file is where the player left off: it stays
                    // nor does a room take away the spot it kept from loading
                    let held = held_for_room && (room.is_some() || joining.is_some());
                    if let Some(system) = system.as_mut().filter(|_| refusal(Ask::Leave, resume || held, saving).is_none()) {
                        let id = system.title.as_ref().map(|title| title.program_id()).unwrap_or(0);
                        let path = crate::storage::resume_path(&launch.data, id, &state_key);
                        let in_room = room.is_some() || joining.is_some();
                        let keeps = drawn && !launch.app_version.is_empty();
                        kept = (keeps && !in_room).then(|| path.clone());
                        let spot = || {
                            let mid_save = system.resume_saving() || still_saving > 0;
                            let state = system.resume_state()?;
                            let mark = crate::storage::Mark {
                                app: launch.app_version.clone(),
                                code: crate::storage::code_stat(&launch.code),
                                saves: system.save_hash()?,
                                identity: identity.clone(),
                                mid_save,
                            };
                            crate::storage::marked(&mark, &state)
                        };
                        if let Err(error) = crate::storage::save_resume(&mut writer, &path, in_room, keeps, spot) {
                            platform::message(app, &format!("Quick Resume: spot not saved: {error}"));
                            if resumed {
                                crate::storage::take_lost(&path);
                            }
                        }
                        next_frame = Instant::now();
                        slow_watch.ignore_until(next_frame + Duration::from_secs(5));
                    }
                }
                Command::Save(slot) | Command::Load(slot) => {
                    if let Some(system) = &mut system {
                        let id = system
                            .title
                            .as_ref()
                            .map(|title| title.program_id())
                            .unwrap_or(0);
                        let path = crate::storage::state_path(&launch.data, id, slot, &state_key);
                        let ask = if matches!(command, Command::Save(_)) { Ask::Save } else { Ask::Load };
                        let result = match refusal(ask, resume, saving) {
                            Some(why) => Err(why.to_string()),
                            None if ask == Ask::Save && settings.background_state_save => match system.save_state_later() {
                                Ok(pack) => {
                                    // the game was held for a copy only: its sound and held buttons go on
                                    writer.save_slot(slot, path, pack);
                                    next_frame = Instant::now();
                                    slow_watch.ignore_until(next_frame + Duration::from_secs(5));
                                    continue;
                                }
                                Err(error) => Err(error),
                            },
                            None if ask == Ask::Save => system
                                .save_state()
                                .and_then(|bytes| crate::storage::save(&path, &bytes)),
                            None => crate::storage::load(&path).and_then(|bytes| system.load_state(&bytes)),
                        };
                        let what = if slot == 0 { "Quick state".to_string() } else { format!("Slot {slot}") };
                        match result {
                            result if ask == Ask::Save => tell_saved(app, slot, result),
                            Ok(()) => platform::message(app, &format!("{what} loaded")),
                            Err(error) => platform::message(app, &format!("{what} not loaded: {error}")),
                        }
                        audio.cut(ask == Ask::Load);
                        input.let_go_all();
                        bridge::clear_input();
                        next_frame = Instant::now();
                        slow_watch.ignore_until(next_frame + Duration::from_secs(5));
                    } else {
                        platform::message(app, "Game has not started yet");
                    }
                }
            }
        }
        freeze.at(crate::freeze::Stage::Between);
        writer.saved().into_iter().for_each(|(slot, result)| tell_saved(app, slot, result));
        if let Some(error) = writer.error() {
            platform::message(app, &format!("Quick Resume: spot not saved: {error}"));
            // told while the game is on the screen; otherwise the next start tells
            if let Some(system) = system.as_ref().filter(|_| resumed) {
                let id = system.title.as_ref().map_or(0, |title| title.program_id());
                crate::storage::take_lost(&crate::storage::resume_path(&launch.data, id, &state_key));
            }
        }
        if zakuro_core::services::host_archive::storage_full() {
            platform::message(app, "No space left: the game could not save. Free some storage and save again.");
        }
        if let Some((system, path)) = system.as_mut().and_then(|system| Some((system, bridge::amiibo_picked()?))) {
            system.discard_prediction()?;
            use zakuro_core::services::nfc;
            let amiibo = nfc::Amiibo::open(std::path::Path::new(&path));
            if system.plays_clip() {
                platform::message(app, "Stop the clip first.");
            } else if amiibo.is_none() && !path.is_empty() {
                platform::message(app, "That file is not an amiibo dump (532, 540 or 572 bytes).");
            } else {
                nfc::place(system, amiibo);
            }
        }
        if let Some((system, path)) = system.as_mut().and_then(|system| Some((system, bridge::clip_picked()?))) {
            let id = system.title.as_ref().map_or(0, |title| title.program_id());
            // the clip's end brings this console back, with the rest of its save to write
            if !system.plays_clip() && system.saving() {
                still_saving = system.guest_refresh_rate();
            }
            let clip = if let Some(why) = refusal(Ask::Play, resume, false) { Err(why.into()) } else if joining.is_some() { Err("the game is joining a room".into()) } else if video.is_some() { Err("a video is still being made".into()) } else {
                crate::clips::inside(&crate::clips::folder(&files, id), std::path::Path::new(&path)).and_then(|path| zakuro_core::clip::Clip::open(&path))
            };
            let played = clip.and_then(|clip| {
                let complete = clip.complete;
                system.play_clip(clip, &state_key).map(|()| complete)
            });
            match played {
                Ok(true) => {}
                Ok(false) => platform::message(app, "This clip was cut off, it plays up to there."),
                Err(error) => {
                    platform::message(app, &format!("Clip not played: {error}."));
                    platform::clip_state(app, clip_told);
                }
            }
            clip_speed = 0;
            audio.cut(true);
            input.let_go_all();
            bridge::clear_input();
            next_frame = Instant::now();
            slow_watch.ignore_until(next_frame + Duration::from_secs(5));
        }
        if let Some((system, path)) = system.as_mut().and_then(|system| Some((system, bridge::export_picked()?))) {
            let id = system.title.as_ref().map_or(0, |title| title.program_id());
            // the clip's end brings this console back, with the rest of its save to write
            if !system.plays_clip() && system.saving() {
                still_saving = system.guest_refresh_rate();
            }
            let clip = if let Some(why) = refusal(Ask::Play, resume, false) { Err(why.into()) } else if joining.is_some() { Err("the game is joining a room".into()) } else if video.is_some() { Err("another video is still being made".into()) } else {
                crate::clips::inside(&crate::clips::folder(&files, id), std::path::Path::new(&path)).and_then(|path| Ok((zakuro_core::clip::Clip::open(&path)?, path)))
            };
            let started = clip.and_then(|(clip, path)| {
                let seconds = f64::from(clip.length()) / 60.0;
                let name = format!("{} - {}", launch.name, path.file_stem().unwrap_or_default().to_string_lossy());
                system.play_clip(clip, &state_key)?;
                Ok((name, seconds))
            });
            match started {
                Ok((name, clip)) => match film(&files, &name, true) {
                    Ok(recorder) => video = Some(Filming { recorder, clip: Some(clip) }),
                    Err(error) => {
                        platform::message(app, &format!("Clip not saved as a video: {error}."));
                        stop_clip(app, system, None)?;
                    }
                },
                Err(error) => {
                    platform::message(app, &format!("Clip not saved as a video: {error}."));
                    platform::clip_state(app, clip_told);
                }
            }
            // Game hears of it either way
            video_told = (-1, 0);
            audio.cut(true);
            input.let_go_all();
            bridge::clear_input();
            next_frame = Instant::now();
            slow_watch.ignore_until(next_frame + Duration::from_secs(5));
        }
        if let Some(film) = &mut video {
            // stopped from the menu
            if film.clip.is_some() && !system.as_ref().is_some_and(System::plays_clip) {
                film.leave();
            }
            let result = film.recorder.done();
            if let Some(system) = system.as_mut().filter(|system| film.clip.is_some() && system.plays_clip() && (result.is_some() || !film.recorder.runs())) {
                stop_clip(app, system, None)?;
                audio.cut(true);
                input.let_go_all();
                bridge::clear_input();
                next_frame = Instant::now();
                slow_watch.ignore_until(next_frame + Duration::from_secs(5));
            }
            if let Some(result) = result {
                video = None;
                if let Some(system) = &mut system {
                    system.gpu.film_end();
                }
                match result {
                    Ok(Some(done)) => {
                        if let Some(why) = done.why {
                            platform::message(app, &format!("The video ends early: {why}."));
                        }
                        platform::video_state(app, 3, 100, &done.path.to_string_lossy());
                        video_told = (3, 100);
                    }
                    Ok(None) => platform::message(app, "Video not saved."),
                    Err(error) => platform::message(app, &format!("Video not saved: {error}.")),
                }
            }
        }
        let video_now = video.as_ref().map_or((0, 0), Filming::state);
        if video_told != video_now {
            video_told = video_now;
            platform::video_state(app, video_now.0, video_now.1, "");
        }
        if let Some((thread, seconds)) = moment.0.take_if(|(thread, _)| thread.is_finished()) {
            match thread.join().unwrap_or_else(|_| Err("it stopped halfway".into())) {
                Ok(path) => {
                    let name = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
                    platform::message(app, &format!("{name} saved, the last {seconds:.0} s."));
                }
                Err(error) => platform::message(app, &format!("The last moments were not saved: {error}.")),
            }
        }
        let clip_now = system.as_ref().map_or(0, |system| if system.records_clip() { 1 } else if system.plays_clip() { 2 } else { 0 });
        if clip_told != clip_now {
            clip_told = clip_now;
            platform::clip_state(app, clip_now);
        }
        // a title waiting on the software keyboard gets an Android text dialog
        if let Some(system) = &mut system {
            if let Some((text, button)) = bridge::keyboard_answer() {
                system.discard_prediction()?;
                let refused = system.keyboard_request().is_some_and(|request| {
                    button + 1 >= request.buttons.len() && !request.accepts(&text)
                });
                if refused {
                    keyboard_shown = false;
                } else {
                    system.answer_keyboard(&text, button);
                }
                keyboard_refused = refused;
            }
            // a clip brings what was typed
            match system.keyboard_request().filter(|_| !system.plays_clip()) {
                Some(request) if !keyboard_shown => {
                    platform::show_keyboard(app, request, keyboard_refused);
                    keyboard_shown = true;
                }
                None => (keyboard_shown, keyboard_refused) = (false, false),
                _ => {}
            }
        }
        // Left queued until the main surface exists: made before it, the second display gets a
        // Vulkan device of its own and its screens have to be read back.
        if let Some(mut window) = (surface.is_some() || parked.is_some()).then(bridge::second_surface).flatten() {
            // The same window only changed its size or orientation: its presenter stays, a new one
            // costs a swapchain and pipelines on this thread.
            match (&mut second, &window) {
                (Some(external), Some(new)) if settings.dual_display && external.window.0.ptr() == new.ptr() => {
                    external.resize();
                    window = None;
                }
                _ => second = None,
            }
            if settings.dual_display {
                if let Some(window) = window {
                    let device = renderer_device.clone().or_else(|| {
                        surface.as_ref().or(parked.as_ref()).and_then(|main| main.presenter.shared_device())
                    });
                    match Surface::new(
                        window,
                        &geometry::display(&settings, true, true),
                        driver.entry.clone(),
                        device,
                    ) {
                        Ok(mut external) => {
                            external.share_with(renderer_device.as_ref());
                            external.load_picture_shader(app);
                            log::info!("second display shares the renderer's device: {}", external.shared);
                            second = Some(external);
                        }
                        Err(error) => {
                            log::warn!("second display unavailable: {error}");
                            if !std::mem::replace(&mut second_failed, true) {
                                platform::message(app, &format!("Second display unavailable: {error}"));
                            }
                            platform::close_second_display(app);
                        }
                    }
                }
            }
            if let Some(main) = &mut surface {
                main.configure(&main_view(&settings, second.is_some()));
            }
            input.state.touch = None;
            input.finger = None;
            bridge::clear_input();
        }
        if bridge::console_changed() {
            if let Some(main) = &mut surface {
                main.configure(&main_view(&settings, second.is_some()));
            }
        }
        if let Some(sensors) = &mut sensors {
            sensors.set_active(
                resumed && (focused || room.is_some()) && !paused && settings.motion_enabled && surface.is_some(),
            );
        }
        if let Some(error) = failure.take() {
            return Err(error);
        }
        if destroy {
            break;
        }
        if !(resumed && (focused || room.is_some()) && !paused && surface.is_some()) {
            continue;
        }
        let s = surface.as_mut().unwrap();
        if system.is_none() {
            let device = s.presenter.shared_device();
            if settings.custom_driver && settings.hardware_renderer && device.is_none() {
                return Err("The selected custom driver cannot supply the Vulkan device required by this renderer. Choose Software 3D rendering or System driver.".into());
            }
            s.shared = device.is_some() && !settings.gpu_readback;
            renderer_device = device.clone().filter(|_| s.shared);
            if let Some(external) = &mut second {
                let was = external.shared;
                external.share_with(renderer_device.as_ref());
                if external.shared != was {
                    log::info!("second display shares the renderer's device: {}", external.shared);
                }
            }
            let addons = launch.addons.as_ref().map(|(dir, id)| crate::addons::find(dir, *id)).unwrap_or_default();
            if !addons.problems.is_empty() {
                platform::message(app, &format!("Not used: {}.", addons.problems.join("; ")));
            }
            let config = Config {
                update: addons.update,
                dlc: addons.dlc,
                dlp_child: addons.dlp_child,
                recompiled: settings.aot.then(|| launch.code.clone()),
                require_recompiled: settings.aot,
                new3ds: settings.new_3ds,
                // -1, the device's, is set below once the region is known
                language: u8::try_from(settings.language).unwrap_or(zakuro_core::services::cfg::LANGUAGE_ENGLISH),
                slider_3d: settings.slider_3d,
                skip_idle_loops: settings.skip_idle_loops,
                request_wait_idle: settings.request_wait_idle,
                interpolate: settings.interpolate_on_main(second.is_some()) && s.shared,
                data_dir: Some(launch.data.clone()),
                hardware_renderer: settings.hardware_renderer,
                texture_packs: launch.texture_packs,
                resolution: launch.resolution,
                device,
                ..Config::default()
            };
            let mut active = crate::game_mods::Applied::default();
            let mut loaded = zakuro_core::loader::load_with_patch(&launch.game, config, |title, image| {
                if settings.game_mods.is_empty() {
                    return None;
                }
                let assets = app.asset_manager();
                let read = |name: &str| {
                    let mut asset = assets.open(&std::ffi::CString::new(name).ok()?)?;
                    Some(asset.buffer().ok()?.to_vec())
                };
                match crate::game_mods::apply(title.program_id(), image, &settings.game_mods, read) {
                    Ok(applied) => {
                        active = applied;
                        Some(active.bss)
                    }
                    Err(reason) => {
                        platform::message(app, &format!("Built-in mods skipped: {reason}."));
                        None
                    }
                }
            }).map_err(|e| e.to_string())?;
            loaded.forget_clip_saves();
            if let Some(title) = &loaded.title {
                if crate::clips::forget_parts(&crate::clips::folder(&files, title.program_id())) {
                    platform::message(app, "The last moments were not saved: the game was closed too soon.");
                }
            }
            mod_code_missing = settings.aot && settings.native_mods && !active.state_key.is_empty()
                && !loaded.load_native_mods(&launch.code.with_file_name("mods.so"));
            // Snapshots include guest code and timing. Never restore one into another patch set.
            state_key = active.state_key;
            platform::state_key(app, &state_key);
            let id = loaded.title.as_ref().map_or(0, |title| title.program_id());
            if crate::storage::take_lost(&crate::storage::resume_path(&launch.data, id, &state_key)) {
                platform::message(app, "Quick Resume: the spot could not be saved last time.");
            }
            (adaptive_120, dropped_from_120) = (active.high_refresh && active.adaptive_step, false);
            slow_watch = SlowWatch::default();
            if active.high_refresh {
                if settings.run_ahead {
                    platform::message(app, "Run-ahead disabled for 120 FPS game mods.");
                    settings.run_ahead = false;
                }
                loaded.set_guest_refresh_rate(120);
            }
            if active.free_camera {
                settings.right_stick = RightStick::CStick;
            }
            if active.wide {
                settings.top_width = 240.0 * 16.0 / 9.0;
                settings.widen_3d = true;
                s.configure(&main_view(&settings, second.is_some()));
                if let Some(external) = &mut second {
                    external.configure(&geometry::display(&settings, true, true));
                }
            }
            if settings.region >= 0 {
                loaded.config.region = settings.region as u8;
            }
            if settings.language < 0 {
                loaded.config.language = zakuro_core::services::cfg::language_for(&settings.device_language, loaded.config.region);
            }
            if settings.rewind {
                log::info!("rewind on, up to {} s back", settings.rewind_seconds);
                loaded.start_rewind(settings.rewind_seconds as u32)?;
            }
            // dump_textures: each new texture as a PNG in the app's external folder, which a computer
            // reaches over USB (Android/data/<package>/files), else under the game's data folder
            let base = app.external_data_path().unwrap_or_else(|| launch.data.clone());
            let dump = loaded.title.as_ref().filter(|_| settings.dump_textures).map(|title| base.join("dump/textures").join(format!("{:016X}", title.program_id())));
            if let Some(dump) = &dump {
                log::info!("saving textures to {}", dump.display());
            }
            zakuro_gpu::pack::set_dump_folder(dump);
            (frames_at_start, drawn) = (zakuro_core::GAME_FRAMES.load(std::sync::atomic::Ordering::Relaxed), false);
            if let Some(room) = &room {
                link_room(&mut loaded, room, &room_settings, &launch);
            }
            // the handheld's microphone only when chosen; Game asked for RECORD_AUDIO, refused it hears silence
            let listen = (settings.microphone == crate::settings::MicrophoneSource::Device).then_some(crate::audio::listen as crate::input::Listen);
            let blow = crate::input::BlowMicrophone::new(blowing.clone(), listen);
            microphone = blow.line.clone();
            loaded.microphone = Some(Box::new(blow));
            // without a picture the cameras see black, as before
            if let Some(path) = &launch.camera {
                match crate::camera::load(path) {
                    Ok(picture) => {
                        log::info!("the cameras see the chosen picture");
                        loaded.camera = Some(Box::new(picture));
                    }
                    Err(error) => platform::message(app, &format!("Camera picture not used: {error}")),
                }
            }
            // The loader selected only enhancements matching this title/build.
            for cheat in loaded.cheats.iter_mut().filter(|cheat| cheat.builtin) {
                cheat.enabled = settings.enhancements.contains(&cheat.name);
            }
            // the loader's line counts only the core config; these are the ones that run
            let on: Vec<&str> = loaded.cheats.iter().filter(|cheat| cheat.builtin && cheat.enabled).map(|cheat| cheat.name.as_str()).collect();
            if !on.is_empty() {
                log::info!("enhancements on from this game's settings: {}", on.join(", "));
            }
            for name in &settings.enhancements {
                if !loaded
                    .cheats
                    .iter()
                    .any(|cheat| cheat.builtin && &cheat.name == name)
                {
                    platform::message(
                        app,
                        &format!("Enhancement unavailable for this title/build: {name}"),
                    );
                }
            }
            let available: Vec<_> = loaded
                .cheats
                .iter()
                .filter(|cheat| cheat.builtin)
                .take(32)
                .map(
                    |cheat| serde_json::json!({"name": cheat.name, "note": cheat.notes.join("\n")}),
                )
                .collect();
            let metadata = serde_json::to_vec(&available).map_err(|e| e.to_string())?;
            if metadata.len() <= 64 * 1024 {
                if let Err(error) = crate::storage::save(
                    &launch.data.join("available-enhancements.json"),
                    &metadata,
                ) {
                    platform::message(
                        app,
                        &format!("Could not publish available enhancements: {error}"),
                    );
                }
            }
            if settings.interpolate
                && (!settings.interpolate_on_main(second.is_some())
                    || !s.shared
                    || !loaded.gpu.interpolates())
            {
                platform::message(app, "Frame interpolation requires shared GPU presentation");
            }
            if settings.hardware_renderer && !loaded.gpu.draws_on_gpu() {
                return Err("Could not start the Vulkan hardware renderer. Select Software 3D rendering to troubleshoot, or use a compatible Vulkan 1.3 driver.".into());
            }
            if !loaded.gpu.shows_directly() {
                log::warn!("Vulkan renderer is not sharing the presentation device");
            }
            let guest_rate = loaded.guest_refresh_rate();
            frame_time = Duration::from_secs_f64(loaded.guest_frame_cycles() as f64 / 268_111_856.0);
            let mut paced = settings.clone();
            paced.speed_limit = effective_speed;
            emulation_interval = paced.emulation_interval(frame_time);
            // A 60 Hz display must not halve the speed of a 120 Hz guest.
            display_paced = guest_rate == 60 && effective_speed == 100 && settings.frame_cap == 60;
            present_interval = if guest_rate == 120 && settings.frame_cap == 60 {
                Duration::from_secs_f64(1.0 / 120.0)
            } else {
                settings.presentation_interval()
            };
            s.set_rate(guest_rate as f32);
            let offered = platform::refresh_rates(app);
            let needed = if settings.frame_generation && settings.frame_generation_multiplier >= 4 { 120 } else { guest_rate };
            chosen_hz = choose_refresh(&offered, settings.wanted_refresh(), needed);
            if let Some(hz) = chosen_hz {
                platform::prefer_refresh(app, hz);
            }
            log::info!("display: rates offered {offered:?}, asked {:?}, chosen {chosen_hz:?}, now {:.2} Hz", settings.wanted_refresh(), platform::refresh_hz(app));
            platform::start_performance_hints(app, &settings, emulation_interval, frame_time);
            // Built here, not at the first picture: the build takes ~0.5 s on the presenting thread.
            // A top picture of another size rebuilds it there.
            // ponytail: stereo 3D is not known at load time, so a 3D game may still prebuild a graph it never uses.
            if settings.frame_generation && settings.frame_generation_prebuild && display_paced && s.shared && settings.frame_cap == 60 && loaded.gpu.draws_on_gpu() {
                if let Some(options) = &frame_generation {
                    s.presenter.prebuild_frame_generation(options, loaded.gpu.scaled(Screen::Top.width()), loaded.gpu.scaled(Screen::Top.height()));
                }
            }
            identity = loaded.resume_identity(&state_key);
            // before the guest runs: a game that writes its save as it boots must not refuse itself
            if resume {
                let path = crate::storage::resume_path(&launch.data, id, &state_key);
                let code = crate::storage::code_stat(&launch.code);
                waited = 0;
                match crate::storage::check_resume(&path, &launch.app_version, code, &identity, || loaded.save_hash()) {
                    Ok(mark) => spot_mark = Some(mark),
                    Err(message) => {
                        resume = false;
                        platform::message(app, &message);
                    }
                }
            }
            system = Some(loaded);
            next_frame = Instant::now();
            hold = (settings.warm_before_start || settings.ready_fallbacks).then(Instant::now);
            slow_watch.ignore_until(Instant::now() + Duration::from_secs(15));
        }
        // the first frame waits for the launch warm-up (30 s at most), the window staying alive meanwhile
        if let Some(since) = hold {
            use std::sync::atomic::Ordering::Relaxed;
            let left = zakuro_gpu::WARM_LEFT.each_ref().map(|n| n.load(Relaxed));
            // ready_fallbacks alone waits only for what a draw would otherwise compile itself
            let pending = if settings.warm_before_start { left.iter().sum::<usize>() } else { left[2] };
            if pending != 0 && since.elapsed() < WARM_HOLD_CAP {
                platform::stats(app, &format!("Preparing shaders... {} left", pending));
                next_frame = Instant::now() + Duration::from_millis(100);
                continue;
            }
            let queued = zakuro_gpu::WARM_QUEUED.each_ref().map(|n| n.load(Relaxed));
            log::info!("held the first frame {:?} for shader warm-up: programs {}/{} warmed, pipelines {}/{} warmed, fallbacks {}/{} made{}",
                since.elapsed(), queued[0].saturating_sub(left[0]), queued[0], queued[1].saturating_sub(left[1]), queued[1], queued[2].saturating_sub(left[2]), queued[2],
                if pending == 0 { "" } else { " (cap reached)" });
            platform::stats(app, "");
            hold = None;
            next_frame = Instant::now();
            slow_watch.ignore_until(next_frame + Duration::from_secs(15));
        }
        if Instant::now() + Duration::from_millis(2) < next_frame {
            continue;
        }
        // FIFO already waits for vsync; spinning here would only burn the main core.
        if !(s.presenter.waits_for_display() && display_paced) {
            while Instant::now() < next_frame {
                std::thread::yield_now();
            }
        }
        input.read(app, Some(s), &settings);
        let motion = if settings.motion_enabled {
            sensors.as_mut().and_then(|s| s.sample(rotation))
        } else {
            None
        };
        let system = system.as_mut().unwrap();
        let resting = added_pictures.resting(Instant::now());
        let interpolate = !resting && may_add_pictures(system.guest_refresh_rate(), dropped_from_120) && settings.interpolate_on_main(second.is_some())
            && s.shared
            && system.gpu.shows_directly();
        if system.gpu.interpolates() != interpolate {
            system.set_interpolation(interpolate);
        }
        let mut rebound = false;
        for json in bridge::live_settings() {
            if !settings.apply_live(&json) {
                continue;
            }
            rebound = true;
            display_paced = system.guest_refresh_rate() == 60 && effective_speed == 100 && settings.frame_cap == 60;
            present_interval = if system.guest_refresh_rate() == 120 && settings.frame_cap == 60 {
                Duration::from_secs_f64(1.0 / 120.0)
            } else {
                settings.presentation_interval()
            };
            next_present = Instant::now();
            next_secondary = next_present;
            let shader = json.contains("\"picture_effect\"") || json.contains("\"custom_shader\"");
            s.configure(&main_view(&settings, second.is_some()));
            if shader {
                s.load_picture_shader(app);
            }
            if let Some(external) = &mut second {
                external.configure(&geometry::display(&settings, true, true));
                if shader {
                    external.load_picture_shader(app);
                }
            }
            if crate::settings::moves_touch(&json) {
                input.state.touch = None;
                input.finger = None;
            }
        }
        if let Some(bindings) = bridge::touch_bindings() {
            input.set_touch_bindings(&mut settings.touch_bindings, bindings);
            rebound = true;
        }
        if rebound && input.drop_unbound(&settings) {
            platform::message(app, "Fast-forward off");
        }
        let mut virtual_input = bridge::input();
        // Java runs them: quick load confirms first, saving takes the thumbnail.
        for hotkey in input.hotkeys(&settings, &virtual_input) {
            platform::hotkey(app, hotkey);
        }
        // a press during a clip would count after it, unsaid
        if !system.plays_clip() {
            if let Some(on) = input.toggle_fast_forward(&settings, &virtual_input) {
                platform::message(app, if room.is_some() { "Speed stays 100% in a local wireless room." } else if on { "Fast-forward on" } else { "Fast-forward off" });
            }
        }
        // the clip a video is made of plays as fast as it can and without sound
        let filming = video.as_ref().is_some_and(|film| film.clip.is_some() && film.recorder.runs());
        if let Some(speed) = bridge::speed_limit() {
            settings.speed_limit = speed as i32;
        }
        let speed = if filming { 0 } else if system.plays_clip() { crate::clips::SPEEDS[clip_speed] } else if room.is_some() { 100 } else { input.speed(&settings, &virtual_input) };
        if speed != effective_speed {
            effective_speed = speed;
            slow_watch.ignore_until(Instant::now());
            let mut paced = settings.clone();
            paced.speed_limit = speed;
            emulation_interval = paced.emulation_interval(frame_time);
            display_paced = system.guest_refresh_rate() == 60 && speed == 100 && settings.frame_cap == 60;
            next_frame = Instant::now();
            platform::start_performance_hints(app, &settings, emulation_interval, frame_time);
            log::info!("Fast-forward speed changed: {}%", speed);
        }
        // with two displays each shows its screen, nothing to enlarge
        let enlarged = input.enlarge(&settings, &virtual_input, Instant::now()) && second.is_none();
        if s.enlarged != enlarged {
            s.enlarged = enlarged;
            s.configure(&main_view(&settings, second.is_some()));
        }
        let blow = input.held(&settings, &virtual_input, Binding::Blow);
        if blowing.swap(blow, std::sync::atomic::Ordering::Relaxed) != blow {
            system.discard_prediction()?;
        }
        if let (Some(external), Some((x, y, width, height))) = (&second, bridge::second_touch()) {
            virtual_input.over = geometry::touch(&external.settings, width, height, x, y);
        }
        if let Some([x, y]) = virtual_input.screen {
            let (width, height) = (s.window.0.width().max(1) as f32, s.window.0.height().max(1) as f32);
            virtual_input.over = s.touch(x * width, y * height).or(virtual_input.over);
        }
        let configured = input.configured(&settings, &virtual_input, motion);
        if benchmark_frames == 0 {
            predicted_frames = 0;
            if option_env!("ZAKURO_QA_TRACE").is_some() { qa_prediction_counts = [0; 4]; }
            benchmark_start = Instant::now();
            bench_instructions = system.instruction_counts();
            bench_draws = (system.gpu.draw_calls, system.gpu.right_eye_skipped);
        }
        let core_start = Instant::now();
        let faults_before = major_faults();
        // the right eye's draws are left out only with every 3D output off
        system.gpu.skip_unseen_right_eye = settings.skip_unseen_right_eye;
        system.gpu.right_eye_shown = settings.stereo != crate::settings::StereoMode::Off;
        let skipped_before = system.gpu.right_eye_skipped;
        for part in zakuro_gpu::FRAME_NS.iter().chain(&zakuro_gpu::FRAME_WORK) {
            part.store(0, std::sync::atomic::Ordering::Relaxed);
        }
        freeze.at(crate::freeze::Stage::Emulating);
        let (outcome, cycles) = system.advance_frame(configured)?;
        system.swap_audio(&mut sound);
        if let Some(film) = &mut video {
            film.recorder.add(cycles, system.guest_refresh_rate(), &sound, |at| match filming {
                true => Some((at, film_pictures(system))),
                false => system.film(at),
            });
        }
        let prediction_eligible = settings.run_ahead && outcome == FrameOutcome::Completed && speed == 100
            && joining.is_none() && (display_paced || Instant::now() >= next_present);
        let prediction_ready = prediction_eligible && run_ahead_budget.ready();
        if option_env!("ZAKURO_QA_TRACE").is_some() && settings.run_ahead {
            if !prediction_eligible { qa_prediction_counts[2] += 1; }
            else if !prediction_ready { qa_prediction_counts[0] += 1; }
        }
        if prediction_ready {
            // Some games continuously poll a muted microphone. Predict silence
            // without reading host samples or advancing the blow noise source.
            let silent = !blow && settings.microphone != crate::settings::MicrophoneSource::Device;
            let mic = if silent { system.microphone.take() } else { None };
            let prediction = system.predict_frame();
            if silent {
                system.microphone = mic;
            }
            if prediction? {
                predicted_frames += 1;
            } else if option_env!("ZAKURO_QA_TRACE").is_some() {
                qa_prediction_counts[1] += 1;
            }
            run_ahead_budget.record(core_start.elapsed());
            if option_env!("ZAKURO_QA_TRACE").is_some() && run_ahead_budget.backing_off() {
                qa_prediction_counts[3] += 1;
            }
        }
        stats_cycles += cycles;
        benchmark_cycles += cycles;
        let work = core_start.elapsed();
        core_time += work;
        // Emulation work only: under FIFO the present below includes the vsync wait,
        // which would read as a full 16.7 ms frame and over-boost the clocks.
        platform::report_frame(app, &settings, emulation_interval, work.as_nanos() as i64);
        worst_core = worst_core.max(core_start.elapsed());
        let open = || {
            Audio::open(settings.audio_queue_managed, settings.low_latency_audio)
                .inspect_err(|e| log::warn!("AAudio: {e}"))
                .ok()
        };
        if let Some(audio) = audio.running(open) {
            audio.push(&sound, if settings.mute || filming { 0.0 } else { settings.volume }, speed);
        }
        if let Some(why) = system.clip_ended().map(str::to_owned) {
            let playing = system.plays_clip();
            if let Some(film) = video.as_mut().filter(|_| filming) {
                film.recorder.end(true);
            }
            stop_clip(app, system, Some(&why))?;
            if playing {
                audio.cut(true);
                input.let_go_all();
                bridge::clear_input();
                next_frame = Instant::now();
                slow_watch.ignore_until(next_frame + Duration::from_secs(5));
                // how the clip's game ended is not how the player's did
                continue;
            }
        }
        match outcome {
            FrameOutcome::Completed => {}
            FrameOutcome::Exited => break,
            FrameOutcome::Faulted => return Err(format!("game faulted: {}", system.debug_output)),
        }
        // the game's first picture: Java learns that the spot can be kept, and resume.state is
        // loaded as a slot is into a running game
        if !drawn && zakuro_core::GAME_FRAMES.load(std::sync::atomic::Ordering::Relaxed) > frames_at_start {
            drawn = true;
            platform::game_drawn(app);
        }
        if still_saving > 0 && !system.plays_clip() {
            still_saving -= 1;
            if still_saving == 0 {
                // the points since then hold the half-done save too
                system.forget_points();
            }
        }
        // a game that writes its save as it boots keeps the spot waiting, for a while
        if resume && drawn {
            waited += 1;
            let step = crate::storage::pending_resume(waited, system.saving(), room.is_some() || joining.is_some());
            if step != crate::storage::Pending::Wait {
                resume = false;
                let id = system.title.as_ref().map(|title| title.program_id()).unwrap_or(0);
                let path = crate::storage::resume_path(&launch.data, id, &state_key);
                writer.wait();
                match step {
                    crate::storage::Pending::InRoom => {
                        held_for_room = true;
                        platform::message(app, "Leave the room first to load a state.");
                    }
                    crate::storage::Pending::GiveUp => {
                        crate::storage::retire_resume(&path);
                        platform::message(app, "Quick Resume: not loaded, the game kept saving.");
                    }
                    _ => {
                        // taken mid-save, the saves must still be as then. of other spots a change is
                        // let pass: a system save written at boot would make every resume fail
                        let mid_save = spot_mark.as_ref().is_some_and(|mark| mark.mid_save);
                        let still = match mid_save {
                            true => {
                                system.discard_prediction()?;
                                let code = crate::storage::code_stat(&launch.code);
                                crate::storage::check_resume(&path, &launch.app_version, code, &identity, || system.save_hash()).map(drop)
                            }
                            false => Ok(()),
                        };
                        match still {
                            Ok(()) => {
                                match crate::storage::take_resume(&path).and_then(|bytes| system.load_state(&bytes)) {
                                    // the second saving() looks back
                                    Ok(()) => still_saving = if mid_save { system.guest_refresh_rate() } else { 0 },
                                    Err(error) => platform::message(app, &format!("Quick Resume: could not load the kept spot: {error}")),
                                }
                            }
                            Err(message) => {
                                // a spot that no longer fits is gone already
                                if path.exists() {
                                    crate::storage::retire_resume(&path);
                                }
                                platform::message(app, &message);
                            }
                        }
                        next_frame = Instant::now();
                        slow_watch.ignore_until(next_frame + Duration::from_secs(5));
                    }
                }
            }
        }
        let present_start = Instant::now();
        // Under FIFO the display is the cap; a timer gate would drop frames that arrive a hair early.
        // fast-forward and other frame caps go without: the panel paces the generated pictures
        let failed = s.presenter.frame_generation_failed();
        if failed && !told_frame_generation_failed {
            told_frame_generation_failed = true;
            platform::message(app, "Frame generation could not start on this device or driver. The game goes on without it.");
        }
        let generating = settings.frame_generation && !dropped_from_120 && !failed && display_paced && s.shared && settings.frame_cap == 60;
        let generation = frame_generation.as_ref().filter(|_| generating);
        s.presenter.set_frame_generation(generation.filter(|_| !resting));
        fast_panel.look(s.presenter.refresh_hz().unwrap_or(panel_hz), chosen_hz);
        let fast = fast_panel.steady() && doubling.allowed(present_start);
        // two presents a tick are 120 a second: said, so Android does not hold the window to 60 of them.
        // not by per_tick, which fast-forward changes
        let doubles = settings.vsync_pacing && presents_per_tick(fast, system.guest_refresh_rate(), settings.frame_cap == 60, generating) == 2;
        s.set_rate(generation.map_or(system.guest_refresh_rate() as f32, |options| options.per_tick() as f32 * 60.0).max(chosen_hz.unwrap_or(0.0)).max(if doubles { 120.0 } else { 0.0 }));
        s.presenter.set_vsync((settings.vsync_pacing || generating) && display_paced);
        s.presenter.set_short_queue(settings.short_vsync_queue);
        let vsync = s.presenter.waits_for_display() && display_paced;
        // A FIFO-only surface can block until the physical display refreshes.
        // The panel can switch to 120 Hz after the frame-rate request.
        let pace = if system.guest_refresh_rate() == 120 && s.presenter.waits_for_display() {
            present_interval.max(Duration::from_secs_f64(1.0 / panel_hz))
        } else {
            present_interval
        };
        freeze.at(crate::freeze::Stage::Presenting);
        if vsync || present_start >= next_present {
            per_tick = match generation {
                // the panel keeps its rate, so the game's own picture goes up as often
                Some(options) if resting => options.per_tick() as u32,
                _ => presents_per_tick(fast, system.guest_refresh_rate(), vsync, generating),
            };
            // another number of presents: measure the pace anew, the timer a ceiling again
            if vsync && std::mem::replace(&mut held_by, per_tick) != per_tick {
                log::info!("display: {} present(s) a tick, panel {:.2} Hz", per_tick, s.presenter.refresh_hz().unwrap_or(panel_hz));
                (pace_since, pace_frames, panel_outruns_60) = (Instant::now(), 0, false);
            }
            // generated pictures come one, two or four a tick: the panel paces those alone
            let period = (vsync && !generating).then(|| Duration::from_secs_f64(1.0 / 60.0) / per_tick);
            s.presenter.set_period(period);
            for _ in 0..per_tick {
                match s.present(
                    system,
                    (settings.right_stick == RightStick::Cursor).then_some(input.cursor),
                ) {
                    Ok(()) => {
                        let extra = framegen::EXTRA_PRESENTS.swap(0, std::sync::atomic::Ordering::Relaxed) as u32;
                        stats_frames += 1 + extra;
                        benchmark_presented += 1 + extra;
                    },
                    Err(PresentError::OutOfDate) => {}
                    Err(e) => return Err(e.to_string()),
                }
            }
            // A slower touch display must not cap the main screen at 60 Hz.
            let limit_second = system.guest_refresh_rate() == 120
                && second.as_ref().is_some_and(|s| s.presenter.waits_for_display());
            if let Some(external) = second.as_mut().filter(|_| !limit_second || present_start >= next_secondary) {
                if limit_second {
                    next_secondary = (next_secondary + Duration::from_secs_f64(1.0 / 60.0)).max(present_start);
                }
                // on the renderer's device where it can be, else its screens are read back
                let presented = external.present(
                    system,
                    (settings.right_stick == RightStick::Cursor).then_some(input.cursor),
                );
                second_failed &= presented.is_err();
                if let Err(error) = presented {
                    if !matches!(error, PresentError::OutOfDate) {
                        log::warn!("second display disconnected: {error}");
                        if !std::mem::replace(&mut second_failed, true) {
                            platform::message(app, &format!("Second display disconnected: {error}"));
                        }
                        second = None;
                        s.configure(&main_view(&settings, false));
                        bridge::clear_input();
                        platform::close_second_display(app);
                    }
                }
            }
            next_present = (next_present + pace).max(present_start);
        }
        let present = present_start.elapsed();
        present_time += present;
        let frame = core_start.elapsed();
        (hud_work, hud_worst, hud_frames) = (hud_work + work, hud_worst.max(frame), hud_frames + 1);
        hud_slow += u32::from(frame > frame_time.mul_f64(1.2));
        worst_frame = worst_frame.max(frame);
        late_frames.add(work, frame, frame_time);
        rested_frames += u32::from(resting);
        slow_frames += u32::from(frame > frame_time.mul_f64(0.96));
        if frame > frame_time.mul_f64(1.5)
            && last_hitch_log.is_none_or(|last| last.elapsed() >= Duration::from_secs(1))
        {
            last_hitch_log = Some(Instant::now());
            let timestamp_ms = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis();
            // Compiles since the previous hitch line: tells shader work from other stalls.
            let now = compiles();
            let since = (now.0.wrapping_sub(hitch_compiles.0), now.1.wrapping_sub(hitch_compiles.1));
            hitch_compiles = now;
            log::info!("frame hitch timestamp_ms={timestamp_ms} core_ms={:.2} present_ms={:.2} total_ms={:.2} core_over_budget={} present_over_budget={} pipelines_compiled={} programs_compiled={} major_faults={} right_eye_skipped={}",
                work.as_secs_f64() * 1000.0, present.as_secs_f64() * 1000.0, frame.as_secs_f64() * 1000.0,
                work > frame_time, present > frame_time,
                since.0, since.1, major_faults() - faults_before, system.gpu.right_eye_skipped.wrapping_sub(skipped_before));
            log::info!("texture work at hitch {}", zakuro_gpu::texture_work());
            // where this frame's emulation time went (nested: gpu holds decode/vertices/upload/submit)
            let parts: Vec<String> = zakuro_gpu::FRAME_PARTS.iter().zip(&zakuro_gpu::FRAME_NS)
                .map(|(name, ns)| format!("{name}_ms={:.2}", ns.load(std::sync::atomic::Ordering::Relaxed) as f64 / 1e6)).collect();
            // the core it ended on tells a slow one from more work
            let first: Vec<String> = zakuro_gpu::FRAME_WORK_NAMES.iter().zip(&zakuro_gpu::FRAME_WORK)
                .map(|(name, n)| format!("{name}={}", n.load(std::sync::atomic::Ordering::Relaxed))).collect();
            log::info!("frame hitch parts {} {} core={}", parts.join(" "), first.join(" "), unsafe { libc::sched_getcpu() });
        }
        benchmark_frames += 1;
        if stats_start.elapsed() >= Duration::from_secs(1) {
            platform::avoid_slow_cores();
            if system.guest_refresh_rate() == 120 || chosen_hz.is_some() || s.presenter.refresh_hz().is_none() {
                panel_hz = f64::from(platform::refresh_hz(app));
            }
            let (window_start, elapsed) = (stats_start, stats_start.elapsed());
            let compiled = std::mem::replace(&mut window_compiles, compiles()) != compiles();
            // the session so far, when it changed: what draws themselves waited for
            let waited = zakuro_gpu::DRAW_PIPELINES.each_ref().map(|n| n.load(std::sync::atomic::Ordering::Relaxed));
            if std::mem::replace(&mut draw_pipelines, waited) != waited {
                log::info!("draws waited for pipelines: compiled={} compile_ms={:.1} cache_looks={} cache_ms={:.1}",
                    waited[0], waited[1] as f64 / 1e6, waited[2], waited[3] as f64 / 1e6);
            }
            let (fps, speed) = emulation_rates(stats_cycles, elapsed, system.guest_frame_cycles());
            // pictures the game itself drew: Ultra Moon shows 60 refreshes but 30 of these
            let game = zakuro_core::GAME_FRAMES.load(std::sync::atomic::Ordering::Relaxed);
            let game_fps = game.wrapping_sub(hud_game) as f64 / elapsed.as_secs_f64();
            hud_game = game;
            let distinct = pictures_shown();
            let distinct_fps = distinct.wrapping_sub(hud_distinct) as f64 / elapsed.as_secs_f64();
            hud_distinct = distinct;
            let now = compiles();
            let new = now.0.wrapping_sub(hud_compiles.0) + now.1.wrapping_sub(hud_compiles.1);
            hud_compiles = now;
            platform::stats(
                app,
                &format!(
                    "{:.1} FPS ({:.0}%) | {:.0} game | {:.0} distinct | {:.1} shown\nemu {:.1} ms | worst {:.1} ms | {} slow | {} compiles",
                    fps, speed, game_fps, distinct_fps, f64::from(stats_frames) / elapsed.as_secs_f64(),
                    hud_work.as_secs_f64() * 1000.0 / f64::from(hud_frames.max(1)), hud_worst.as_secs_f64() * 1000.0, hud_slow, new
                ),
            );
            (hud_work, hud_worst, hud_frames, hud_slow) = (Duration::ZERO, Duration::ZERO, 0, 0);
            stats_frames = 0;
            stats_cycles = 0;
            stats_start = Instant::now();
            let too_slow = slow_watch.drops_to_60(window_start, elapsed, effective_speed, compiled, speed);
            if settings.rest_added_pictures && added_pictures.window(Instant::now(), interpolate || generating, &slow_watch) {
                log::info!("added pictures rest at speed_percent={speed:.1}");
            }
            // Too slow for 120 means slow motion: show 60 instead until the next start (no flapping).
            if adaptive_120 && !system.plays_clip() && system.guest_refresh_rate() == 120 && too_slow {
                system.set_guest_refresh_rate(60);
                dropped_from_120 = true;
                frame_time = Duration::from_secs_f64(system.guest_frame_cycles() as f64 / 268_111_856.0);
                let mut paced = settings.clone();
                paced.speed_limit = effective_speed;
                emulation_interval = paced.emulation_interval(frame_time);
                display_paced = effective_speed == 100 && settings.frame_cap == 60;
                present_interval = settings.presentation_interval();
                next_frame = Instant::now();
                platform::start_performance_hints(app, &settings, emulation_interval, frame_time);
                platform::message(app, "Running at 60 FPS to keep full speed. 120 FPS returns at the next start.");
                log::info!("120 FPS dropped to 60 at speed_percent={speed:.1}");
            }
        }
        if benchmark_frames == 300 {
            if settings.run_ahead {
                log::info!("Run-ahead predicted {predicted_frames}/300 frames");
                if option_env!("ZAKURO_QA_TRACE").is_some() {
                    log::info!("qa run-ahead predicted={predicted_frames} rejected={} backoff_frames={} ineligible={} backoff_trips={} room_connected={} room_joining={}",
                        qa_prediction_counts[1], qa_prediction_counts[0], qa_prediction_counts[2], qa_prediction_counts[3], room.is_some(), joining.is_some());
                }
            }
            let waits = zakuro_gpu::take_wait_stats();
            let by = zakuro_gpu::take_caller_stats();
            let ms = |i: usize| format!("{}/{:.1}ms", by[i].0, by[i].1.as_secs_f64() * 1000.0);
            let elapsed = benchmark_start.elapsed().as_secs_f64();
            let (audio_ms, underruns) = audio.get().map_or((0.0, 0), Audio::take_stats);
            let short_presses = std::mem::take(&mut input.short_presses);
            let (fps, speed) = emulation_rates(benchmark_cycles, benchmark_start.elapsed(), system.guest_frame_cycles());
            let (game_now, distinct_now) = (
                zakuro_core::GAME_FRAMES.load(std::sync::atomic::Ordering::Relaxed),
                pictures_shown(),
            );
            let bench_game_fps = game_now.wrapping_sub(bench_game) as f64 / elapsed;
            let bench_distinct_fps = distinct_now.wrapping_sub(bench_distinct) as f64 / elapsed;
            let counts = system.interpolation_counts();
            let (shown_at, refresh_ns) = s.presenter.take_present_times();
            let refresh_ms = refresh_ns.map_or(1000.0 / panel_hz, |ns| ns as f64 / 1e6);
            let ticks = frame_time.as_secs_f64() * 1000.0;
            let held = cadence(&shown_at, refresh_ms, ticks * 300.0 / f64::from(benchmark_presented.max(1)));
            let fg = framegen::take_stats();
            let interpreted_pct = zakuro_core::interpreted_percent(bench_instructions, system.instruction_counts());
            if crate::pacing::mod_code_note(mod_code_missing, interpreted_pct) {
                mod_code_missing = false;
                platform::message(app, "This mod runs slowly until its code is built. Exit the game, then: Settings > Mods > Build mod code.");
            }
            log::info!("benchmark frames=300 fps={:.2} speed_percent={:.1} presented_fps={:.2} speed_limit={} core_ms={:.3} present_ms={:.3} worst_core_ms={:.1} worst_frame_ms={:.1} slow={} vsync={} cpu_top={} cpu_bottom={} resolution={} textures={} shared={} gpu_waits={:.2} gpu_wait_ms={:.3} readbacks={:.2} readback_ms={:.3} wb[sync={} fill={} rows={} read={} flush={} pic={} room={}] audio_queue_ms={:.0} audio_underruns={} short_presses={} game_fps={:.2} distinct_fps={:.2} between={} rough={} off_beat={} fg_gpu_ms={:.2} fg_cpu_ms={:.2} fg_passes={} interpreted_pct={:.2} refresh_ms={:.3} held_p50_ms={:.2} held_p95_ms={:.2} held_max_ms={:.2} on_time_pct={:.1} session_shown={} session_late={} session_worst_gap_ms={:.2} draws_per_frame={:.1} right_eye_skipped_per_frame={:.2}",
                fps, speed,
                f64::from(benchmark_presented) / elapsed, effective_speed,
                core_time.as_secs_f64() * 1000.0 / 300.0,
                present_time.as_secs_f64() * 1000.0 / 300.0, worst_core.as_secs_f64() * 1000.0, worst_frame.as_secs_f64() * 1000.0,
                slow_frames, vsync, CPU_SCREENS[0].swap(0, std::sync::atomic::Ordering::Relaxed), CPU_SCREENS[1].swap(0, std::sync::atomic::Ordering::Relaxed), launch.resolution, launch.texture_packs, s.shared,
                waits.0 as f64 / 300.0, waits.1.as_secs_f64() * 1000.0 / 300.0, waits.2 as f64 / 300.0, waits.3.as_secs_f64() * 1000.0 / 300.0,
                ms(0), ms(1), ms(2), ms(3), ms(4), ms(5), ms(6), audio_ms, underruns, short_presses,
                bench_game_fps, bench_distinct_fps, counts.0.saturating_sub(bench_counts.0), counts.1.saturating_sub(bench_counts.1), counts.2.saturating_sub(bench_counts.2), fg.0, fg.1, fg.2, interpreted_pct, refresh_ms, held.0, held.1, held.2, held.3,
                lateness::PACED_SHOWN.load(std::sync::atomic::Ordering::Relaxed), lateness::PACED_LATE.load(std::sync::atomic::Ordering::Relaxed), lateness::PACED_WORST_NS.load(std::sync::atomic::Ordering::Relaxed) as f64 / 1e6,
                system.gpu.draw_calls.saturating_sub(bench_draws.0) as f64 / 300.0, system.gpu.right_eye_skipped.saturating_sub(bench_draws.1) as f64 / 300.0);
            // running totals: a session that is killed has them up to its last window
            log::info!("late frames this session: over_budget={} without_added_pictures={} longest_run={}", late_frames.late, rested_frames, late_frames.longest);
            (bench_game, bench_distinct, bench_counts) = (game_now, distinct_now, counts);
            (worst_core, worst_frame, slow_frames) = (Duration::ZERO, Duration::ZERO, 0);
            benchmark_frames = 0;
            benchmark_cycles = 0;
            benchmark_presented = 0;
            core_time = Duration::ZERO;
            present_time = Duration::ZERO;
        }
        // Keep one step of debt for alternating heavy/cheap guest ticks; lifecycle resets above.
        // With vsync pacing the timer is only a ceiling above a 60 Hz panel. A panel that stays
        // at 120 Hz lets that ceiling set the pace, so it becomes exactly 60 Hz once measured.
        if vsync {
            pace_frames += 1;
            if pace_frames == PACE_WINDOW {
                panel_outruns_60 |= outruns_60(pace_frames, pace_since.elapsed());
                // two presents a tick on a panel that in fact runs at 60 would halve the game: it waits
                // for the display then, where a game too heavy for the device does not
                if per_tick > 1 && !generating && present > work && held_at_60(pace_frames, pace_since.elapsed()) {
                    fast_panel.fail();
                    log::info!("display: the panel does not keep 120 Hz, one present a tick");
                }
                if settings.frame_generation && held_at_60(pace_frames, pace_since.elapsed()) {
                    if let Some(options) = frame_generation.as_mut().filter(|options| options.multiplier == 4) {
                        options.multiplier = 2;
                        platform::message(app, "This screen is set to 60 Hz, so frame generation uses 2× instead of 4×. Allow 120 Hz in the Android display settings for 4×.");
                    }
                }
                (pace_since, pace_frames) = (Instant::now(), 0);
            }
        } else {
            (pace_since, pace_frames, panel_outruns_60) = (Instant::now(), 0, false);
        }
        if let Some((speed, rest)) = doubling.tick(Instant::now(), vsync && per_tick == 2 && !generating && !slow_watch.waits(present_start), cycles, system.guest_frame_cycles()) {
            log::info!("display: speed {speed:.1}% with two presents a tick, one for the next {rest} s");
        }
        // with two presents a tick FIFO paces, the timer stays a ceiling above it
        let step = if !vsync { emulation_interval } else { Duration::from_secs_f64(1.0 / if panel_outruns_60 && per_tick == 1 { 60.0 } else { 61.0 }) };
        next_frame = next_deadline(next_frame, Instant::now(), step, catch_up_steps(settings.refill_vsync_queue, vsync, panel_outruns_60));
    }
    Ok(())
}
