use android_activity::AndroidApp;
use jni::{
    objects::{JClass, JObject, JString, JValue},
    JNIEnv, JavaVM,
};
use std::path::PathBuf;

struct AndroidLog;
static LOG: AndroidLog = AndroidLog;
impl log::Log for AndroidLog {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.level() <= log::Level::Warn
            || (metadata.level() <= log::Level::Info && metadata.target().starts_with("zakuro"))
    }
    fn log(&self, record: &log::Record<'_>) {
        if !self.enabled(record.metadata()) {
            return;
        }
        if record.target().starts_with("android_activity::")
            && record.args().as_str()
                == Some("Spurious ALOOPER_POLL_CALLBACK from ALooper_pollOnce() (ignored)")
        {
            return;
        }
        let priority = match record.level() {
            log::Level::Error => 6,
            log::Level::Warn => 5,
            _ => 4,
        };
        if let Ok(message) =
            std::ffi::CString::new(format!("{}: {}", record.target(), record.args()))
        {
            unsafe {
                ndk_sys::__android_log_write(priority, c"Zakuro".as_ptr(), message.as_ptr());
            }
        }
    }
    fn flush(&self) {}
}
pub fn init_log() {
    let _ = log::set_logger(&LOG);
    log::set_max_level(log::LevelFilter::Info);
    std::panic::set_hook(Box::new(|info| {
        log::error!("{info}");
        let _ = LAST_PANIC.try_with(|last| *last.borrow_mut() = info.to_string());
    }));
}

thread_local! {
    static LAST_PANIC: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

pub fn save_crash_report(app: &AndroidApp) {
    let panic = LAST_PANIC.with(|last| last.borrow().clone());
    java_text(app, "saveCrashReport", &panic);
}

fn with_activity<T>(
    app: &AndroidApp,
    f: impl FnOnce(&mut JNIEnv<'_>, &JObject<'_>) -> jni::errors::Result<T>,
) -> Result<T, String> {
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) }.map_err(|e| e.to_string())?;
    let mut env = vm.attach_current_thread().map_err(|e| e.to_string())?;
    let activity = unsafe { JObject::from_raw(app.activity_as_ptr().cast()) };
    let result = env.with_local_frame(32, |env| f(env, &activity));
    if env.exception_check().unwrap_or(false) {
        let _ = env.exception_describe();
        let _ = env.exception_clear();
    }
    result.map_err(|e| e.to_string())
}

pub struct Launch {
    pub game: PathBuf,
    pub code: PathBuf,
    pub data: PathBuf,
    pub texture_packs: bool,
    pub resolution: u32,
    pub resolution_chosen: bool,
    pub advanced: crate::settings::Advanced,
    pub driver: Option<crate::driver::DriverSpec>,
    pub name: String,
    pub addons: Option<(PathBuf, u64)>,
    pub camera: Option<PathBuf>,
    pub console_id: Option<u64>,
    pub rooms: bool,
    pub resume: bool,
    pub app_version: String,
}

static HELPER_PLAN: std::sync::OnceLock<crate::pacing::HelperPlan> = std::sync::OnceLock::new();

pub fn helper_count(lean: bool) -> usize {
    let plan = HELPER_PLAN.get_or_init(|| {
        let listed = (0..libc::CPU_SETSIZE as usize).take_while(|core| std::path::Path::new(&format!("/sys/devices/system/cpu/cpu{core}")).exists()).count();
        let cores = if listed > 0 { listed } else { std::thread::available_parallelism().map_or(0, usize::from) };
        let read = |file: &str| -> Vec<Option<u32>> { (0..cores).map(|core| core_value(core, file)).collect() };
        crate::pacing::helper_plan(lean, &read("cpu_capacity"), &read("cpufreq/cpuinfo_max_freq"))
    });
    log::info!("helpers: {} (lean {}), {} of {} cores fast by {}, kept to cores {:?} (empty: any)",
        plan.helpers, if lean { "on" } else { "off" }, plan.fast, plan.cores, plan.judged_by, plan.helper_cores);
    plan.helpers
}

fn core_value(core: usize, file: &str) -> Option<u32> {
    std::fs::read_to_string(format!("/sys/devices/system/cpu/cpu{core}/{file}")).ok()?.trim().parse().ok()
}

fn core_set(cores: impl Iterator<Item = usize>) -> libc::cpu_set_t {
    let mut set: libc::cpu_set_t = unsafe { std::mem::zeroed() };
    cores.for_each(|core| unsafe { libc::CPU_SET(core, &mut set) });
    set
}

fn run_on(set: &libc::cpu_set_t) -> bool {
    unsafe { libc::sched_setaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), set) == 0 }
}

fn kept_helper_cores() -> Option<libc::cpu_set_t> {
    let cores = &HELPER_PLAN.get()?.helper_cores;
    (!cores.is_empty()).then(|| core_set(cores.iter().copied()))
}

pub fn launch(app: &AndroidApp) -> Result<Launch, String> {
    let save_error = with_activity(app, |env, activity| {
        let value = env.call_method(activity, "prepareSaves", "()Ljava/lang/String;", &[])?.l()?;
        if value.is_null() { Ok(None) } else {
            let message: String = env.get_string(&JString::from(value))?.into();
            Ok(Some(message))
        }
    })?;
    if let Some(error) = save_error { return Err(error); }
    // save lock held: link the saves before the game opens them
    let save_error = with_activity(app, |env, activity| {
        let loader = env.call_method(activity, "getClassLoader", "()Ljava/lang/ClassLoader;", &[])?.l()?;
        let name = env.new_string("io.github.zakuro.android.SaveSafety")?;
        let class = env.call_method(&loader, "loadClass", "(Ljava/lang/String;)Ljava/lang/Class;", &[JValue::Object(&name)])?.l()?;
        let value = env
            .call_static_method(JClass::from(class), "beforeNormalGame", "(Landroid/app/Activity;)Ljava/lang/String;", &[JValue::Object(activity)])?
            .l()?;
        if value.is_null() { Ok(None) } else {
            let message: String = env.get_string(&JString::from(value))?.into();
            Ok(Some(message))
        }
    })
    .unwrap_or_else(|error| {
        log::error!("save protection: {error}");
        Some("Couldn't protect this save, so the game wasn't started.".into())
    });
    if let Some(error) = save_error { return Err(error); }
    let (
        game,
        code,
        data,
        texture_packs,
        resolution,
        resolution_chosen,
        advanced_json,
        driver_dir,
        driver_name,
        hooks,
        name,
        addons,
        camera,
        console_id,
        rooms,
        resume,
        app_version,
    ) = with_activity(app, |env, activity| {
        let intent = env
            .call_method(activity, "getIntent", "()Landroid/content/Intent;", &[])?
            .l()?;
        let mut extra = |name: &str| -> jni::errors::Result<PathBuf> {
            let key = env.new_string(name)?;
            let value = env
                .call_method(
                    &intent,
                    "getStringExtra",
                    "(Ljava/lang/String;)Ljava/lang/String;",
                    &[JValue::Object(&key)],
                )?
                .l()?;
            if value.is_null() {
                return Ok(PathBuf::new());
            }
            let value = JString::from(value);
            let value: String = env.get_string(&value)?.into();
            Ok(PathBuf::from(value))
        };
        let paths = (extra("game")?, extra("code")?, extra("data")?);
        let driver_dir = extra("driver_dir")?;
        let driver_name = extra("driver_name")?;
        let name = extra("game_name")?.to_string_lossy().into_owned();
        let addons = (extra("addons")?, extra("game_id")?);
        let app_version = extra("app_version")?.to_string_lossy().into_owned();
        let camera = extra("camera")?;
        let console_id = u64::from_str_radix(&extra("console_id")?.to_string_lossy(), 16).ok().filter(|id| *id != 0);
        let info = env
            .call_method(
                activity,
                "getApplicationInfo",
                "()Landroid/content/pm/ApplicationInfo;",
                &[],
            )?
            .l()?;
        let hooks = env
            .get_field(info, "nativeLibraryDir", "Ljava/lang/String;")?
            .l()?;
        let hooks: String = env.get_string(&JString::from(hooks))?.into();
        let key = env.new_string("rooms")?;
        let rooms = env
            .call_method(&intent, "getBooleanExtra", "(Ljava/lang/String;Z)Z", &[JValue::Object(&key), JValue::Bool(0)])?
            .z()?;
        let key = env.new_string("resume")?;
        let resume = env
            .call_method(&intent, "getBooleanExtra", "(Ljava/lang/String;Z)Z", &[JValue::Object(&key), JValue::Bool(0)])?
            .z()?;
        let key = env.new_string("texture_packs")?;
        let texture_packs = env
            .call_method(
                &intent,
                "getBooleanExtra",
                "(Ljava/lang/String;Z)Z",
                &[JValue::Object(&key), JValue::Bool(1)],
            )?
            .z()?;
        let key = env.new_string("resolution")?;
        let resolution = env
            .call_method(
                &intent,
                "getIntExtra",
                "(Ljava/lang/String;I)I",
                &[JValue::Object(&key), JValue::Int(1)],
            )?
            .i()?;
        let resolution = crate::settings::resolution(resolution);
        let key = env.new_string("resolution_chosen")?;
        let resolution_chosen = env
            .call_method(&intent, "getBooleanExtra", "(Ljava/lang/String;Z)Z", &[JValue::Object(&key), JValue::Bool(0)])?
            .z()?;
        let key = env.new_string("advanced")?;
        let value = env
            .call_method(
                &intent,
                "getStringExtra",
                "(Ljava/lang/String;)Ljava/lang/String;",
                &[JValue::Object(&key)],
            )?
            .l()?;
        let advanced_json: String = if value.is_null() {
            "{}".into()
        } else {
            env.get_string(&JString::from(value))?.into()
        };
        Ok((
            paths.0,
            paths.1,
            paths.2,
            texture_packs,
            resolution,
            resolution_chosen,
            advanced_json,
            driver_dir,
            driver_name,
            PathBuf::from(hooks),
            name,
            addons,
            camera,
            console_id,
            rooms,
            resume,
            app_version,
        ))
    })?;
    let advanced = crate::settings::Advanced::parse(&advanced_json)?;
    let internal = app.internal_data_path().ok_or("no app internal storage")?;
    let driver = if advanced.custom_driver {
        Some(crate::driver::DriverSpec::validate(
            &driver_dir,
            &driver_name.to_string_lossy(),
            &internal,
            hooks,
        )?)
    } else {
        None
    };
    let mut roots = vec![internal.clone()];
    if let Some(external) = app.external_data_path() {
        roots.push(external);
    }
    let game = crate::transform::owned_path(&game, &roots)?;
    let data = crate::transform::owned_path(&data, &roots)?;
    // Executable imports must stay in private internal storage.
    let code = if advanced.aot {
        crate::transform::owned_path(&code, &[internal])?
    } else {
        code
    };
    if !game.is_dir()
        || !data.is_dir()
        || (advanced.aot && (!code.is_file() || code.extension().is_none_or(|s| s != "so")))
    {
        return Err("game/data must be directories and code must be a .so file".into());
    }
    let addons = u64::from_str_radix(&addons.1.to_string_lossy(), 16)
        .ok()
        .and_then(|id| Some((crate::transform::owned_path(&addons.0, &roots[..1]).ok()?, id)));
    let camera = crate::transform::owned_path(&camera, &roots[..1]).ok().filter(|path| path.is_file());
    let rom = crate::transform::owned_path(&game.join("game.3ds"), &roots)?;
    if !rom.starts_with(&game) || !rom.is_file() {
        return Err("game/game.3ds must be a regular ROM file".into());
    }
    Ok(Launch {
        game: rom,
        code,
        data,
        texture_packs,
        resolution,
        resolution_chosen,
        advanced,
        driver,
        name,
        addons,
        camera,
        console_id,
        rooms,
        resume,
        app_version,
    })
}

pub fn stats(app: &AndroidApp, text: &str) {
    java_text(app, "updateNativeStats", text);
}

pub fn shader_progress(app: &AndroidApp, stage: i32, done: usize, total: usize, bar: usize) {
    let _ = with_activity(app, |env, activity| {
        env.call_method(activity, "shaderProgress", "(IIII)V", &[
            JValue::Int(stage), JValue::Int(done as i32), JValue::Int(total as i32), JValue::Int(bar as i32),
        ]).map(|_| ())
    });
}

pub fn start_shader_scan(app: &AndroidApp, launch: &Launch) -> bool {
    with_activity(app, |env, activity| {
        let rom = env.new_string(launch.game.to_string_lossy())?;
        let data = env.new_string(launch.data.to_string_lossy())?;
        env.call_method(activity, "startShaderScan", "(Ljava/lang/String;Ljava/lang/String;)Z",
            &[JValue::Object(&rom), JValue::Object(&data)])?.z()
    }).unwrap_or(false)
}

pub fn shader_scan_running(app: &AndroidApp) -> bool {
    with_activity(app, |env, activity| env.call_method(activity, "shaderScanRunning", "()Z", &[])?.z()).unwrap_or(false)
}

pub fn stop_shader_scan(app: &AndroidApp) {
    let _ = with_activity(app, |env, activity| env.call_method(activity, "stopShaderScan", "()V", &[]).map(|_| ()));
}
pub fn start_performance_hints(app: &AndroidApp, settings: &crate::settings::Advanced, interval: std::time::Duration, frame_time: std::time::Duration) {
    let target_nanos = crate::pacing::hint_target(interval, frame_time, settings.performance_hints_tight).as_nanos() as i64;
    let result = with_activity(app, |env, activity| {
        let tid = env
            .call_static_method("android/os/Process", "myTid", "()I", &[])?
            .i()?;
        let tids = env.new_int_array(1)?;
        env.set_int_array_region(&tids, 0, &[tid])?;
        env.call_method(
            activity,
            "startPerformanceHints",
            "([IJ)V",
            &[JValue::Object(&tids), JValue::Long(target_nanos)],
        )
        .map(|_| ())
    });
    if let Err(error) = result {
        log::warn!("performance hints: {error}");
    }
}
type Cores = libc::cpu_set_t;

fn split_cores() -> &'static Option<(Vec<usize>, Cores)> {
    static CORES: std::sync::OnceLock<Option<(Vec<usize>, Cores)>> = std::sync::OnceLock::new();
    CORES.get_or_init(|| {
        let capacities: Vec<u32> = (0..libc::CPU_SETSIZE as usize).map_while(|core| core_value(core, "cpu_capacity")).collect();
        let slow = crate::pacing::slow_cores(&capacities);
        let others = core_set((0..capacities.len()).filter(|core| !slow.contains(core)));
        (!slow.is_empty()).then_some((slow, others))
    })
}

pub fn tell_compiler_slow_cores() {
    if let Some((slow, _)) = split_cores() {
        zakuro_gpu::threads::set_compiler_slow_cores(slow);
    }
}

pub fn avoid_slow_cores() {
    const SIZE: usize = std::mem::size_of::<Cores>();
    static PLACED: std::sync::Once = std::sync::Once::new();
    PLACED.call_once(|| {
        if let Some(set) = kept_helper_cores() {
            let moved = rayon::broadcast(move |_| run_on(&set));
            log::info!("helpers keep off the fastest core: {} of {} threads moved", moved.iter().filter(|&&ok| ok).count(), moved.len());
        }
    });
    let Some((slow, others)) = split_cores() else { return };
    let keep_off = move || run_on(others);
    let on_slow = unsafe {
        let mut allowed: Cores = std::mem::zeroed();
        libc::sched_getaffinity(0, SIZE, &mut allowed) >= 0 && slow.iter().any(|&core| libc::CPU_ISSET(core, &allowed))
    };
    if on_slow && keep_off() {
        let helpers = kept_helper_cores().unwrap_or(*others);
        rayon::spawn_broadcast(move |_| _ = run_on(&helpers));
        log::info!("the emulation keeps off the slow cores {slow:?}");
    }
}
pub fn report_frame(app: &AndroidApp, nanos: i64) {
    let _ = with_activity(app, |env, activity| {
        env.call_method(activity, "reportFrame", "(J)V", &[JValue::Long(nanos)])
            .map(|_| ())
    });
}
pub fn pause_menu(app: &AndroidApp) {
    let _ = with_activity(app, |env, activity| {
        env.call_method(activity, "showPauseMenu", "()V", &[])
            .map(|_| ())
    });
}

pub fn capture_touchpad(app: &AndroidApp, playing: bool) {
    let _ = with_activity(app, |env, activity| {
        env.call_method(activity, "captureTouchpad", "(Z)V", &[playing.into()])?;
        Ok(())
    });
}
pub fn hotkey(app: &AndroidApp, name: &str) {
    java_text(app, "runHotkey", name);
}
pub fn close_second_display(app: &AndroidApp) {
    let _ = with_activity(app, |env, activity| {
        env.call_method(activity, "closeSecondDisplay", "()V", &[])
            .map(|_| ())
    });
}
pub fn game_drawn(app: &AndroidApp) {
    let _ = with_activity(app, |env, activity| env.call_method(activity, "gameDrawn", "()V", &[]).map(|_| ()));
}
pub fn state_key(app: &AndroidApp, key: &str) {
    java_text(app, "setModStateKey", key);
}
pub fn state_saved(app: &AndroidApp, slot: u8) {
    let _ = with_activity(app, |env, activity| env.call_method(activity, "stateSaved", "(I)V", &[JValue::Int(slot.into())]).map(|_| ()));
}
pub fn message(app: &AndroidApp, text: &str) {
    log::info!("{text}");
    java_text(app, "showNativeMessage", text);
}
pub fn clip_state(app: &AndroidApp, state: i32) {
    let _ = with_activity(app, |env, activity| env.call_method(activity, "clipState", "(I)V", &[JValue::Int(state)]).map(|_| ()));
}
pub fn video_state(app: &AndroidApp, state: i32, percent: i32, path: &str) {
    let _ = with_activity(app, |env, activity| {
        let path = env.new_string(path)?;
        env.call_method(activity, "videoState", "(IILjava/lang/String;)V", &[JValue::Int(state), JValue::Int(percent), JValue::Object(&path)]).map(|_| ())
    });
}
pub fn screenshot(app: &AndroidApp, pixels: &[u8], width: u32, height: u32) {
    let _ = with_activity(app, |env, activity| {
        let pixels = env.byte_array_from_slice(pixels)?;
        env.call_method(
            activity,
            "storeNativeScreenshot",
            "([BII)V",
            &[JValue::Object(&pixels), JValue::Int(width as i32), JValue::Int(height as i32)],
        )
        .map(|_| ())
    });
}
fn java_text(app: &AndroidApp, method: &str, text: &str) {
    let _ = with_activity(app, |env, activity| {
        let text = env.new_string(text)?;
        env.call_method(
            activity,
            method,
            "(Ljava/lang/String;)V",
            &[JValue::Object(&text)],
        )
        .map(|_| ())
    });
}

pub fn show_keyboard(app: &AndroidApp, request: &zakuro_core::services::keyboard::Request, refused: bool) {
    let _ = with_activity(app, |env, activity| {
        let hint = env.new_string(&request.hint)?;
        let text = env.new_string(&request.text)?;
        let buttons = env.new_string(request.buttons.join("\n"))?;
        env.call_method(
            activity,
            "showKeyboard",
            "(Ljava/lang/String;Ljava/lang/String;ILjava/lang/String;Z)V",
            &[
                JValue::Object(&hint),
                JValue::Object(&text),
                JValue::Int(request.max_length.min(i32::MAX as usize) as i32),
                JValue::Object(&buttons),
                JValue::Bool(refused.into()),
            ],
        )
        .map(|_| ())
    });
}

pub fn report_error(app: &AndroidApp, error: &str) -> bool {
    log::error!("{error}");
    with_activity(app, |env, activity| {
        let message = env.new_string(error)?;
        env.call_method(
            activity,
            "showNativeError",
            "(Ljava/lang/String;)V",
            &[JValue::Object(&message)],
        )
        .map(|_| ())
    })
    .is_ok()
}

pub fn refresh_rates(app: &AndroidApp) -> Vec<f32> {
    with_activity(app, |env, activity| {
        let rates = jni::objects::JFloatArray::from(env.call_method(activity, "refreshRates", "()[F", &[])?.l()?);
        let mut hz = vec![0.0; env.get_array_length(&rates)?.clamp(0, 64) as usize];
        env.get_float_array_region(&rates, 0, &mut hz)?;
        Ok(hz)
    }).unwrap_or_default()
}
pub fn prefer_refresh(app: &AndroidApp, hz: f32) {
    let _ = with_activity(app, |env, activity| env.call_method(activity, "preferRefresh", "(F)V", &[JValue::Float(hz)]).map(|_| ()));
}

pub fn refresh_hz(app: &AndroidApp) -> f32 {
    with_activity(app, |env, activity| {
        let display = env.call_method(activity, "getDisplay", "()Landroid/view/Display;", &[])?.l()?;
        env.call_method(display, "getRefreshRate", "()F", &[])?.f()
    }).ok().filter(|hz| (24.0..=360.0).contains(hz)).unwrap_or(60.0)
}

pub fn rotation(app: &AndroidApp) -> Result<i32, String> {
    with_activity(app, |env, activity| {
        let manager = env
            .call_method(
                activity,
                "getWindowManager",
                "()Landroid/view/WindowManager;",
                &[],
            )?
            .l()?;
        let display = env
            .call_method(
                manager,
                "getDefaultDisplay",
                "()Landroid/view/Display;",
                &[],
            )?
            .l()?;
        env.call_method(display, "getRotation", "()I", &[])?.i()
    })
}

pub fn finish(app: &AndroidApp) {
    if let Err(error) = with_activity(app, |env, activity| {
        env.call_method(activity, "finish", "()V", &[]).map(|_| ())
    }) {
        log::error!("could not finish Game activity: {error}");
    }
}

pub fn wait_for_destroy(app: &AndroidApp) {
    let mut destroyed = false;
    while !destroyed {
        app.poll_events(None, |event| match event {
            android_activity::PollEvent::Main(android_activity::MainEvent::Destroy) => {
                destroyed = true
            }
            android_activity::PollEvent::Main(android_activity::MainEvent::InputAvailable) => {
                if let Ok(mut input) = app.input_events_iter() {
                    while input.next(|_| android_activity::InputStatus::Unhandled) {}
                }
            }
            _ => {}
        });
    }
}
