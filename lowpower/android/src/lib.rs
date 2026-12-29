#![cfg(target_os = "android")]

mod bridge;
mod generate;
mod keys;
mod shader_scan;
mod touchpad;

use std::collections::HashMap;
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU8, Ordering};
use std::sync::OnceLock;
use std::time::Duration;

use android_activity::input::{Axis, InputEvent, KeyAction, Keycode, MotionAction};
use android_activity::{AndroidApp, InputStatus, MainEvent, PollEvent};
use jni::objects::{JClass, JObject, JObjectArray, JString, JValue};
use jni::sys::{jboolean, jfloat, jint, JNI_TRUE};
use jni::{JNIEnv, JavaVM, NativeMethod};

use pocket_native::host;
use pocket_native::touchpad as touchpad_state;
use pocket_native::input::{self, Pad, A, B, DOWN, FN, L1, L2, L3, LEFT, R1, R2, R3, RIGHT, SELECT, START, UP, X, Y};

const STICK: f32 = 1800.0;
const JOYSTICK: u32 = 0x0000_0010;
const TOUCHSCREEN: u32 = 0x0000_1002;

#[no_mangle]
fn android_main(app: AndroidApp) {
    let path = |name: &str| extra(&app, name).ok().flatten().map(PathBuf::from);
    let (Some(rom), Some(code), Some(root), Some(data)) = (path("rom"), path("code"), path("root"), path("data")) else {
        pocket_native::exit_without_destructors(2)
    };
    let own = data.parent().unwrap_or(&data).to_owned();
    let _ = std::fs::create_dir_all(own.join("config"));
    let _ = KEYBOARD.set(keys::read(&own.join("config").join("keyboard.txt")));
    set_up(&app, &Places { code: &code, root: &root, data: &data, own: &own });
    let panicked = data.join("panic.txt");
    std::panic::set_hook(Box::new(move |info| {
        log::error!("{info}");
        let _ = std::fs::write(&panicked, info.to_string());
    }));

    let mut window = None;
    while window.is_none() {
        app.poll_events(Some(Duration::from_millis(100)), |event| {
            if let PollEvent::Main(MainEvent::InitWindow { .. }) = event {
                window = app.native_window();
            }
        });
    }
    let window = window.unwrap();
    let (window_width, window_height) = (window.width(), window.height());
    let stacked = window_height * 2 == window_width * 3;
    zakuro_gpu::set_stacked(stacked);
    zakuro_gpu::set_window(window.ptr().as_ptr().cast());
    let offered = offered_refresh_rates(&app);
    let refresh = offered.iter().copied().fold(0.0, f32::max);
    let _ = pocket_native::OFFERED_REFRESH_RATES.set(offered);
    if refresh > 0.0 {
        log::info!("the display refreshes up to {refresh:.0} Hz");
        zakuro_gpu::set_refresh_rate(refresh as f64);
    }
    for axis in [Axis::Z, Axis::Rz, Axis::Rx, Axis::Ry, Axis::HatX, Axis::HatY, Axis::Ltrigger, Axis::Rtrigger, Axis::Gas, Axis::Brake] {
        app.enable_motion_axis(axis);
    }

    let pad = input::share();
    if stacked {
        log::info!("a {window_width}x{window_height} window, both panels stacked by GammaOS's DualStack");
    } else if !own.join("config").join("one-screen").exists() {
        match show_second_screen(&app) {
            Ok(true) => log::info!("asked for the second screen"),
            Ok(false) => log::info!("no second display, both screens on this one"),
            Err(error) => log::warn!("could not show the second screen, {error}"),
        }
    }
    ACTIVITY.store(app.activity_as_ptr(), Ordering::Relaxed);
    VM.store(app.vm_as_ptr(), Ordering::Relaxed);
    let _ = pocket_native::BEFORE_EXIT.set(finish);
    let _ = pocket_native::CLIPBOARD.set(clipboard);
    let _ = pocket_native::host::OPEN_MENU.set(bridge::open_menu);
    let _ = pocket_native::host::EVENT.set(bridge::event);
    {
        let pad = pad.clone();
        let _ = std::thread::Builder::new().name("motion".into()).spawn(move || read_motion(&pad));
    }
    let rom = rom.to_string_lossy().into_owned();
    let touchpad_mode = extra(&app, "advanced").ok().flatten().map_or_else(touchpad_state::Mode::default, |settings| pocket_native::app_touchpad(&settings));
    let game = std::thread::Builder::new().name("game".into()).spawn(move || {
        pocket_native::run_with_touchpad(vec![rom], touchpad_mode, |playing| {
            call_activity("captureTouchpad", "(Z)V", playing.into());
        });
    }).expect("a thread for the game");

    let mut window = Some(window);
    let mut last_size = None;
    let mut asked = (0.0, std::ptr::null_mut());
    let mut held = false;
    loop {
        app.poll_events(Some(Duration::from_millis(8)), |event| match event {
            PollEvent::Main(MainEvent::Pause) => input::PAUSED.store(true, Ordering::Relaxed),
            PollEvent::Main(MainEvent::Resume { .. }) => input::PAUSED.store(false, Ordering::Relaxed),
            PollEvent::Main(MainEvent::LostFocus) if pocket_native::host::hosted() => {
                KEY_STICK.store(0, Ordering::Relaxed);
                pocket_native::host::let_go();
            }
            PollEvent::Main(MainEvent::TerminateWindow { .. }) => {
                zakuro_gpu::set_window(std::ptr::null_mut());
                window = None;
            }
            PollEvent::Main(MainEvent::InitWindow { .. }) => {
                window = app.native_window();
                if let Some(window) = &window {
                    zakuro_gpu::set_window(window.ptr().as_ptr().cast());
                }
            }
            PollEvent::Main(MainEvent::Destroy) => input::QUIT.store(true, Ordering::Relaxed),
            _ => {}
        });
        let wanted = (zakuro_gpu::asked_frame_rate(), window.as_ref().map_or(std::ptr::null_mut(), |window| window.ptr().as_ptr()));
        if wanted != asked && !wanted.1.is_null() {
            if wanted.0 > 0.0 || asked.0 > 0.0 {
                let result = unsafe { ANativeWindow_setFrameRate(wanted.1, wanted.0 as f32, 0) };
                log::info!("asked the display for {} fps, {result}", wanted.0);
                refresh_at(wanted.0 as f32);
            }
            asked = wanted;
        }
        let holds = pocket_native::MENU_HOLDS.load(Ordering::Relaxed);
        if holds != held {
            held = holds;
            call_activity("keepScreenOn", "(Z)V", JValue::Bool(u8::from(!held)));
        }
        let size = window.as_ref().map(|window| (window.width(), window.height()));
        if let Some((width, height)) = size.filter(|&size| last_size != Some(size)) {
            last_size = size;
            bridge::set_window((width, height));
            PORTRAIT.store(height > width, Ordering::Relaxed);
            ROTATION.store(display_rotation(&app), Ordering::Relaxed);
        }
        if let (Ok(mut events), Some(size)) = (app.input_events_iter(), size) {
            while events.next(|event| handle(event, &pad, size)) {}
        }
        if game.is_finished() {
            finish(1);
            pocket_native::exit_without_destructors(1);
        }
    }
}

struct Places<'a> {
    code: &'a std::path::Path,
    root: &'a std::path::Path,
    data: &'a std::path::Path,
    own: &'a std::path::Path,
}

fn set_up(app: &AndroidApp, at: &Places) {
    let _ = std::env::set_current_dir(at.root);
    let id = at.data.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let titles = at.own.join("titles");
    unpack_title(app, &titles, &id);
    let places = [
        ("POCKET_NATIVE_LOG", at.data.join("log.txt")),
        ("ZAKURO_ROOT", at.root.to_owned()),
        ("ZAKURO_DATA", at.data.to_owned()),
        ("ZAKURO_RECOMPILED", at.code.to_owned()),
        ("ZAKURO_HINTS", at.data.join("title.hints")),
        ("ZAKURO_SHADER_MANIFEST", at.data.join("shaders.txt")),
        ("ZAKURO_VERTEX_LIST", at.root.join("vertex").join("vertex.txt")),
        ("POCKET_NATIVE_TITLES", titles),
        ("POCKET_NATIVE_CONFIG", at.own.join("config")),
        ("POCKET_NATIVE_DRIVERS", at.own.join("drivers")),
        ("TMPDIR", at.data.to_owned()),
        ("XDG_CACHE_HOME", at.own.join("cache")),
    ];
    for (name, place) in places {
        std::env::set_var(name, place);
    }
    std::env::set_var("ZAKURO_FAST", "1");
    let app_settings = extra(app, "advanced").ok().flatten().unwrap_or_default();
    if pocket_native::asks_to_prepare_from_game(&app_settings) {
        std::env::set_var("ZAKURO_PREPARE_FROM_GAME", "1");
    }
    if let Some(language) = pocket_native::device_language(&app_settings) {
        std::env::set_var("ZAKURO_DEVICE_LANGUAGE", language);
    }
    if let Ok(Some(_)) = extra(app, "weak") {
        std::env::set_var("ZAKURO_STRONG", "0");
    }
    std::env::set_var("MESA_SHADER_CACHE_DISABLE", "false");
    if let Ok(Some(hooks)) = extra(app, "hooks") {
        std::env::set_var("ZAKURO_ADRENOTOOLS_HOOKS", hooks);
    }
    if let Ok(Some(driver)) = extra(app, "driver_dir") {
        std::env::set_var("ZAKURO_VULKAN", "1");
        std::env::set_var("ZAKURO_VULKAN_DRIVER", driver);
    }
}

fn unpack_title(app: &AndroidApp, titles: &std::path::Path, id: &str) {
    use std::io::Read;
    let folder = titles.join(id);
    let _ = std::fs::create_dir_all(&folder);
    let assets = app.asset_manager();
    for name in ["patches.txt".to_owned(), format!("{id}/profile.toml"), format!("{id}/patches.txt"), format!("{id}/shaders.txt")] {
        let mut bytes = Vec::new();
        let found = std::ffi::CString::new(format!("titles/{name}")).ok().and_then(|path| assets.open(&path));
        match found.map(|mut asset| asset.read_to_end(&mut bytes)) {
            Some(Ok(_)) => _ = std::fs::write(titles.join(&name), bytes),
            _ => _ = std::fs::remove_file(titles.join(&name)),
        }
    }
}

fn handle(event: &InputEvent, pad: &std::sync::Mutex<Pad>, size: (i32, i32)) -> InputStatus {
    match event {
        InputEvent::KeyEvent(key) => {
            let Some(code) = button(key.key_code(), key.source().into()) else { return InputStatus::Unhandled };
            let mut pad = pad.lock().unwrap();
            pad.pad_used |= !matches!(key.key_code(), Keycode::Back | Keycode::Menu);
            if let Some(way) = input::LEFT_STICK.iter().position(|&stick| stick == code) {
                let bit = 1 << way;
                let held = match key.action() {
                    KeyAction::Down => KEY_STICK.fetch_or(bit, Ordering::Relaxed) | bit,
                    KeyAction::Up => KEY_STICK.fetch_and(!bit, Ordering::Relaxed) & !bit,
                    _ => KEY_STICK.load(Ordering::Relaxed),
                };
                let push = |less: u8, more: u8| (i32::from(held & more != 0) - i32::from(held & less != 0)) * STICK as i32;
                pad.axes[0] = push(4, 8);
                pad.axes[1] = push(1, 2);
                return InputStatus::Handled;
            }
            match key.action() {
                KeyAction::Down => {
                    pad.keys.insert(code);
                }
                KeyAction::Up => {
                    pad.keys.remove(&code);
                    pad.let_go.insert(code);
                }
                _ => {}
            }
            InputStatus::Handled
        }
        InputEvent::MotionEvent(motion) => {
            if let Some(status) = touchpad::motion(motion) {
                return status;
            }
            let source: u32 = motion.source().into();
            let mut pad = pad.lock().unwrap();
            if source & TOUCHSCREEN == TOUCHSCREEN {
                let at = |index: usize| {
                    let pointer = motion.pointer_at_index(index);
                    let (x, y) = to_layout(pointer.x(), pointer.y(), size);
                    (pointer.pointer_id(), x, y)
                };
                let leaving = match motion.action() {
                    MotionAction::Up | MotionAction::PointerUp => Some(motion.pointer_index()),
                    _ => None,
                };
                let fingers = motion.pointers().map(|pointer| (pointer.pointer_id(), (pointer.x(), pointer.y())));
                match motion.action() {
                    MotionAction::Down => {
                        let (finger, x, y) = at(0);
                        let first = motion.pointer_at_index(0);
                        host::finger_down(finger, (first.x(), first.y()), (x, y));
                    }
                    MotionAction::Move => fingers.for_each(|(finger, place)| host::finger_moved(finger, place)),
                    _ => {}
                }
                pad.fingers = match motion.action() {
                    MotionAction::Cancel => Vec::new(),
                    _ => (0..motion.pointer_count()).filter(|&index| Some(index) != leaving).map(at).filter(|&(finger, ..)| !host::swipes(finger)).collect(),
                };
                if let Some(lifted) = leaving.map(at).filter(|&(finger, ..)| !host::swipes(finger)) {
                    pad.lifted.push(lifted);
                }
                match (motion.action(), leaving) {
                    (MotionAction::Cancel, _) => motion.pointers().for_each(|pointer| host::finger_up(pointer.pointer_id())),
                    (_, Some(index)) => host::finger_up(at(index).0),
                    _ => {}
                }
                pad.pad_used = false;
                InputStatus::Handled
            } else if source & JOYSTICK == JOYSTICK {
                let pointer = motion.pointer_at_index(0);
                let axis = |axis: Axis| pointer.axis_value(axis);
                let (right_x, right_y) = if axis(Axis::Z) == 0.0 && axis(Axis::Rz) == 0.0 {
                    (axis(Axis::Rx), axis(Axis::Ry))
                } else {
                    (axis(Axis::Z), axis(Axis::Rz))
                };
                pad.pad_used |= [Axis::X, Axis::Y, Axis::HatX, Axis::HatY].iter().any(|&moved| axis(moved).abs() > 0.5);
                if KEY_STICK.load(Ordering::Relaxed) == 0 {
                    pad.axes[0] = (axis(Axis::X) * STICK) as i32;
                    pad.axes[1] = (axis(Axis::Y) * STICK) as i32;
                }
                pad.axes[3] = (right_x * STICK) as i32;
                pad.axes[4] = (right_y * STICK) as i32;
                let held = [
                    (L2, axis(Axis::Ltrigger).max(axis(Axis::Brake)) > 0.5),
                    (R2, axis(Axis::Rtrigger).max(axis(Axis::Gas)) > 0.5),
                    (LEFT, axis(Axis::HatX) < -0.5),
                    (RIGHT, axis(Axis::HatX) > 0.5),
                    (UP, axis(Axis::HatY) < -0.5),
                    (DOWN, axis(Axis::HatY) > 0.5),
                ];
                for (code, down) in held {
                    if down {
                        pad.keys.insert(code);
                    } else if !HATS_AS_KEYS.load(Ordering::Relaxed) {
                        pad.keys.remove(&code);
                    }
                }
                InputStatus::Handled
            } else {
                InputStatus::Unhandled
            }
        }
        _ => InputStatus::Unhandled,
    }
}

#[no_mangle]
extern "system" fn Java_io_github_zakuro_android_LowPowerGame_nativeTouchpadDevice(
    _: JNIEnv<'_>,
    _: JObject<'_>,
    id: jint,
    min_x: jfloat,
    max_x: jfloat,
    min_y: jfloat,
    max_y: jfloat,
) {
    touchpad::set_device(id, min_x, max_x, min_y, max_y);
}

static HATS_AS_KEYS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

static KEY_STICK: AtomicU8 = AtomicU8::new(0);

static KEYBOARD: OnceLock<HashMap<u32, usize>> = OnceLock::new();

const PRESSES: [u16; 19] = [A, B, X, Y, L1, R1, L2, R2, START, SELECT, UP, DOWN, LEFT, RIGHT, input::LEFT_STICK[0], input::LEFT_STICK[1], input::LEFT_STICK[2], input::LEFT_STICK[3], FN];

const KEYBOARD_SOURCE: u32 = 0x100;
const GAMEPAD_SOURCE: u32 = 0x400;

fn button(key: Keycode, source: u32) -> Option<u16> {
    let typed = source & KEYBOARD_SOURCE != 0 && source & GAMEPAD_SOURCE == 0;
    if matches!(key, Keycode::DpadUp | Keycode::DpadDown | Keycode::DpadLeft | Keycode::DpadRight) {
        HATS_AS_KEYS.store(true, Ordering::Relaxed);
    }
    let code = match key {
        Keycode::ButtonA => A,
        Keycode::ButtonB => B,
        Keycode::ButtonX => X,
        Keycode::ButtonY => Y,
        Keycode::ButtonL1 => L1,
        Keycode::ButtonR1 => R1,
        Keycode::ButtonL2 => L2,
        Keycode::ButtonR2 => R2,
        Keycode::ButtonThumbl => L3,
        Keycode::ButtonThumbr => R3,
        Keycode::ButtonSelect => SELECT,
        Keycode::ButtonStart => START,
        Keycode::ButtonMode | Keycode::Menu | Keycode::Back | Keycode::Escape => FN,
        Keycode::DpadUp if !typed => UP,
        Keycode::DpadDown if !typed => DOWN,
        Keycode::DpadLeft if !typed => LEFT,
        Keycode::DpadRight if !typed => RIGHT,
        _ => return KEYBOARD.get_or_init(keys::defaults).get(&u32::from(key)).map(|&input| PRESSES[input]),
    };
    Some(code)
}

fn to_layout(x: f32, y: f32, (width, height): (i32, i32)) -> (f32, f32) {
    let (layout_width, layout_height) = zakuro_gpu::layout_size();
    let scale = (width as f32 / layout_width as f32).min(height as f32 / layout_height as f32);
    let left = (width as f32 - layout_width as f32 * scale) / 2.0;
    let top = (height as f32 - layout_height as f32 * scale) / 2.0;
    ((x - left) / scale, (y - top) / scale)
}

static SECOND: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

static ACTIVITY: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static VM: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

fn finish(code: i32) {
    let (vm, activity) = (VM.load(Ordering::Relaxed), ACTIVITY.load(Ordering::Relaxed));
    if vm.is_null() || activity.is_null() {
        return;
    }
    let Ok(vm) = (unsafe { JavaVM::from_raw(vm.cast()) }) else { return };
    let Ok(mut env) = vm.attach_current_thread_permanently() else { return };
    let activity = unsafe { JObject::from_raw(activity.cast()) };
    let _ = env.call_method(&activity, "finishWith", "(I)V", &[JValue::Int(code)]);
    if env.exception_check().unwrap_or(false) {
        let _ = env.exception_clear();
    }
}

fn clipboard() -> Option<String> {
    let (vm, activity) = (VM.load(Ordering::Relaxed), ACTIVITY.load(Ordering::Relaxed));
    if vm.is_null() || activity.is_null() {
        return None;
    }
    let vm = unsafe { JavaVM::from_raw(vm.cast()) }.ok()?;
    let mut env = vm.attach_current_thread_permanently().ok()?;
    let activity = unsafe { JObject::from_raw(activity.cast()) };
    let text = env.with_local_frame(16, |env| -> jni::errors::Result<Option<String>> {
        let name = env.new_string("clipboard")?;
        let manager = env.call_method(&activity, "getSystemService", "(Ljava/lang/String;)Ljava/lang/Object;", &[JValue::Object(&name)])?.l()?;
        if manager.is_null() {
            return Ok(None);
        }
        let clip = env.call_method(&manager, "getPrimaryClip", "()Landroid/content/ClipData;", &[])?.l()?;
        if clip.is_null() || env.call_method(&clip, "getItemCount", "()I", &[])?.i()? < 1 {
            return Ok(None);
        }
        let item = env.call_method(&clip, "getItemAt", "(I)Landroid/content/ClipData$Item;", &[JValue::Int(0)])?.l()?;
        let text = env.call_method(&item, "coerceToText", "(Landroid/content/Context;)Ljava/lang/CharSequence;", &[JValue::Object(&activity)])?.l()?;
        if text.is_null() {
            return Ok(None);
        }
        let text = env.call_method(&text, "toString", "()Ljava/lang/String;", &[])?.l()?;
        Ok(Some(env.get_string(&text.into())?.into()))
    });
    if env.exception_check().unwrap_or(false) {
        let _ = env.exception_clear();
    }
    text.ok().flatten()
}

fn refresh_at(rate: f32) {
    call_activity("refreshAt", "(F)V", rate.into());
}

fn call_activity(method: &str, signature: &str, argument: JValue) {
    let (vm, activity) = (VM.load(Ordering::Relaxed), ACTIVITY.load(Ordering::Relaxed));
    if vm.is_null() || activity.is_null() {
        return;
    }
    let Ok(vm) = (unsafe { JavaVM::from_raw(vm.cast()) }) else { return };
    let Ok(mut env) = vm.attach_current_thread_permanently() else { return };
    let activity = unsafe { JObject::from_raw(activity.cast()) };
    let _ = env.call_method(&activity, method, signature, &[argument]);
    if env.exception_check().unwrap_or(false) {
        let _ = env.exception_clear();
    }
}

fn extra(app: &AndroidApp, name: &str) -> Result<Option<String>, String> {
    let (vm, activity) = unsafe { (JavaVM::from_raw(app.vm_as_ptr().cast()).map_err(|e| e.to_string())?, JObject::from_raw(app.activity_as_ptr().cast())) };
    let mut env = vm.attach_current_thread_permanently().map_err(|e| e.to_string())?;
    let extra = (|| -> jni::errors::Result<Option<String>> {
        let intent = env.call_method(&activity, "getIntent", "()Landroid/content/Intent;", &[])?.l()?;
        let key = env.new_string(name)?;
        let value = env.call_method(&intent, "getStringExtra", "(Ljava/lang/String;)Ljava/lang/String;", &[JValue::Object(&key)])?.l()?;
        if value.is_null() {
            return Ok(None);
        }
        Ok(Some(env.get_string(&value.into())?.into()))
    })();
    if env.exception_check().unwrap_or(false) {
        let _ = env.exception_describe();
        let _ = env.exception_clear();
    }
    extra.map_err(|e| e.to_string())
}

fn show_second_screen(app: &AndroidApp) -> Result<bool, String> {
    let (vm, activity) = unsafe { (JavaVM::from_raw(app.vm_as_ptr().cast()).map_err(|e| e.to_string())?, JObject::from_raw(app.activity_as_ptr().cast())) };
    let mut env = vm.attach_current_thread_permanently().map_err(|e| e.to_string())?;
    let found = (|| -> jni::errors::Result<bool> {
        let loader = env.call_method(&activity, "getClassLoader", "()Ljava/lang/ClassLoader;", &[])?.l()?;
        let name = env.new_string("io.github.zakuro.android.LowPowerScreen")?;
        let class: JClass = env.call_method(&loader, "loadClass", "(Ljava/lang/String;)Ljava/lang/Class;", &[JValue::Object(&name)])?.l()?.into();
        let methods = [
            NativeMethod { name: "surfaceReady".into(), sig: "(Landroid/view/Surface;)V".into(), fn_ptr: surface_ready as *mut c_void },
            NativeMethod { name: "surfaceGone".into(), sig: "()V".into(), fn_ptr: surface_gone as *mut c_void },
            NativeMethod { name: "touched".into(), sig: "(ZFFII)V".into(), fn_ptr: touched as *mut c_void },
        ];
        env.register_native_methods(&class, &methods)?;
        env.call_static_method(&class, "show", "(Landroid/app/Activity;)Z", &[JValue::Object(&activity)])?.z()
    })();
    if env.exception_check().unwrap_or(false) {
        let _ = env.exception_describe();
        let _ = env.exception_clear();
    }
    found.map_err(|e| e.to_string())
}

extern "system" fn surface_ready(env: JNIEnv, _class: JClass, surface: JObject) {
    let window = unsafe { android_activity::ndk_sys::ANativeWindow_fromSurface(env.get_raw().cast(), surface.as_raw().cast()) };
    if window.is_null() {
        return;
    }
    let old = SECOND.swap(window.cast(), Ordering::AcqRel);
    if old == window.cast() {
        unsafe { android_activity::ndk_sys::ANativeWindow_release(window) };
        return;
    }
    if !old.is_null() {
        zakuro_gpu::set_second_window(std::ptr::null_mut());
        unsafe { android_activity::ndk_sys::ANativeWindow_release(old.cast()) };
    }
    zakuro_gpu::set_second_window(window.cast());
}

extern "system" fn surface_gone(_env: JNIEnv, _class: JClass) {
    let old = SECOND.swap(std::ptr::null_mut(), Ordering::AcqRel);
    zakuro_gpu::set_second_window(std::ptr::null_mut());
    if !old.is_null() {
        unsafe { android_activity::ndk_sys::ANativeWindow_release(old.cast()) };
    }
    input::share().lock().unwrap().second_touch = None;
}

extern "system" fn touched(_env: JNIEnv, _class: JClass, pressed: jboolean, x: jfloat, y: jfloat, width: jint, height: jint) {
    let (width, height) = (width.max(1) as f32, height.max(1) as f32);
    let scale = (width / 320.0).min(height / 240.0);
    let (left, top) = ((width - 320.0 * scale) / 2.0, (height - 240.0 * scale) / 2.0);
    let at = ((x - left) / (320.0 * scale), (y - top) / (240.0 * scale));
    input::share().lock().unwrap().second_touch = (pressed == JNI_TRUE).then_some(at);
}

static ROTATION: AtomicU8 = AtomicU8::new(0);
static PORTRAIT: AtomicBool = AtomicBool::new(false);

fn display_rotation(app: &AndroidApp) -> u8 {
    let Ok(vm) = (unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) }) else { return 0 };
    let activity = unsafe { JObject::from_raw(app.activity_as_ptr().cast()) };
    let Ok(mut env) = vm.attach_current_thread_permanently() else { return 0 };
    let rotation = (|| -> jni::errors::Result<i32> {
        let manager = env.call_method(&activity, "getWindowManager", "()Landroid/view/WindowManager;", &[])?.l()?;
        let display = env.call_method(&manager, "getDefaultDisplay", "()Landroid/view/Display;", &[])?.l()?;
        env.call_method(&display, "getRotation", "()I", &[])?.i()
    })();
    if env.exception_check().unwrap_or(false) {
        let _ = env.exception_clear();
    }
    rotation.unwrap_or(0) as u8
}

fn offered_refresh_rates(app: &AndroidApp) -> Vec<f32> {
    let Ok(vm) = (unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) }) else { return Vec::new() };
    let activity = unsafe { JObject::from_raw(app.activity_as_ptr().cast()) };
    let Ok(mut env) = vm.attach_current_thread_permanently() else { return Vec::new() };
    let rates = (|| -> jni::errors::Result<Vec<f32>> {
        let manager = env.call_method(&activity, "getWindowManager", "()Landroid/view/WindowManager;", &[])?.l()?;
        let display = env.call_method(&manager, "getDefaultDisplay", "()Landroid/view/Display;", &[])?.l()?;
        let mode = env.call_method(&display, "getMode", "()Landroid/view/Display$Mode;", &[])?.l()?;
        let size = |env: &mut JNIEnv, mode: &JObject| -> jni::errors::Result<(i32, i32)> {
            Ok((env.call_method(mode, "getPhysicalWidth", "()I", &[])?.i()?, env.call_method(mode, "getPhysicalHeight", "()I", &[])?.i()?))
        };
        let current = size(&mut env, &mode)?;
        let mut offered = vec![env.call_method(&mode, "getRefreshRate", "()F", &[])?.f()?];
        let modes = JObjectArray::from(env.call_method(&display, "getSupportedModes", "()[Landroid/view/Display$Mode;", &[])?.l()?);
        for index in 0..env.get_array_length(&modes)? {
            let other = env.get_object_array_element(&modes, index)?;
            if size(&mut env, &other)? == current {
                offered.push(env.call_method(&other, "getRefreshRate", "()F", &[])?.f()?);
            }
        }
        Ok(offered)
    })();
    if env.exception_check().unwrap_or(false) {
        let _ = env.exception_clear();
    }
    rates.unwrap_or_default()
}

fn read_motion(pad: &std::sync::Mutex<Pad>) {
    use android_activity::ndk_sys as sys;
    unsafe {
        #[allow(deprecated)]
        let manager = sys::ASensorManager_getInstance();
        let looper = sys::ALooper_prepare(sys::ALOOPER_PREPARE_ALLOW_NON_CALLBACKS as i32);
        if manager.is_null() || looper.is_null() {
            return;
        }
        let queue = sys::ASensorManager_createEventQueue(manager, looper, 0, None, std::ptr::null_mut());
        if queue.is_null() {
            return;
        }
        let mut found = 0;
        for kind in [sys::ASENSOR_TYPE_ACCELEROMETER, sys::ASENSOR_TYPE_GYROSCOPE] {
            let sensor = sys::ASensorManager_getDefaultSensor(manager, kind as i32);
            if !sensor.is_null() && sys::ASensorEventQueue_registerSensor(queue, sensor, sys::ASensor_getMinDelay(sensor).max(10_000), 0) >= 0 {
                found += 1;
            }
        }
        log::info!("motion sensors: {found} of the accelerometer and gyroscope");
        if found == 0 {
            return;
        }
        let (mut acceleration, mut rotation) = ([0.0, -1.0, 0.0], [0.0; 3]);
        let mut event: sys::ASensorEvent = std::mem::zeroed();
        loop {
            sys::ALooper_pollOnce(100, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut());
            let (turned, portrait) = (ROTATION.load(Ordering::Relaxed), PORTRAIT.load(Ordering::Relaxed));
            let mut changed = false;
            while sys::ASensorEventQueue_getEvents(queue, &mut event, 1) > 0 {
                let [x, y, z, ..] = event.__bindgen_anon_1.__bindgen_anon_1.data;
                let axes = input::to_3ds([x, y, z], turned, portrait);
                if event.type_ == sys::ASENSOR_TYPE_ACCELEROMETER as i32 {
                    acceleration = axes.map(|c| c / -sys::ASENSOR_STANDARD_GRAVITY as f32);
                    changed = true;
                } else if event.type_ == sys::ASENSOR_TYPE_GYROSCOPE as i32 {
                    rotation = axes.map(f32::to_degrees);
                    changed = true;
                }
            }
            if changed {
                pad.lock().unwrap().motion = Some((acceleration, rotation));
            }
        }
    }
}

#[link(name = "nativewindow")]
unsafe extern "C" {
    fn ANativeWindow_setFrameRate(window: *mut android_activity::ndk_sys::ANativeWindow, frame_rate: f32, compatibility: i8) -> i32;
}
