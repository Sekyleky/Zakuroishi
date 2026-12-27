//! The low-performance mode's game on Android: Pocket Native's activity,
//! with Zakuroishi's app around it. LowPowerGame.java starts it in a process
//! of its own and says where everything is in its intent: the ROM in "rom",
//! the game's code in "code", what was imported beside it, sysdata/, mods/
//! and cheats/, in "root", and in "data" the folder this engine keeps its
//! settings, states and log in, whose user/ is the saves both engines share.
//!
//! On a handheld with a second display one of the screens goes there by
//! itself: LowPowerScreen.java shows a Presentation on it, whose surface and
//! touches come back here through JNI. Under GammaOS's DualStack the window
//! is both panels stacked, and the screens go on its halves.

#![cfg(target_os = "android")]

mod generate;
mod keys;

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

use pocket_native::input::{self, Pad, A, B, DOWN, FN, L1, L2, L3, LEFT, R1, R2, R3, RIGHT, SELECT, START, UP, X, Y};

/// how far the frontend's sticks go, as input::stick takes them.
const STICK: f32 = 1800.0;
/// AINPUT_SOURCE_CLASS_JOYSTICK and AINPUT_SOURCE_TOUCHSCREEN's bits.
const JOYSTICK: u32 = 0x0000_0010;
const TOUCHSCREEN: u32 = 0x0000_1002;

#[no_mangle]
fn android_main(app: AndroidApp) {
    let path = |name: &str| extra(&app, name).ok().flatten().map(PathBuf::from);
    let (Some(rom), Some(code), Some(root), Some(data)) = (path("rom"), path("code"), path("root"), path("data")) else {
        // started without a game, from a shortcut to this activity
        std::process::exit(2)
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

    // the screens can only go up once the activity has its window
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
    // a window half again taller than wide is both panels stacked, as
    // GammaOS's DualStack gives it to an app on its list: 640x960 on the RG
    // DS, where the app's own is 640x480. A phone held upright is taller still
    let stacked = window_height * 2 == window_width * 3;
    zakuro_gpu::set_stacked(stacked);
    zakuro_gpu::set_window(window.ptr().as_ptr().cast());
    let refresh = display_refresh(&app);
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
    {
        let pad = pad.clone();
        let _ = std::thread::Builder::new().name("motion".into()).spawn(move || read_motion(&pad));
    }
    let rom = rom.to_string_lossy().into_owned();
    let game = std::thread::Builder::new().name("game".into()).spawn(move || pocket_native::run(vec![rom])).expect("a thread for the game");

    let mut window = Some(window);
    let mut last_size = None;
    // the frame rate the window was asked for, the game's wish
    let mut asked = (0.0, std::ptr::null_mut());
    let mut held = false;
    loop {
        app.poll_events(Some(Duration::from_millis(8)), |event| match event {
            // the app away holds the game still, back it goes on
            PollEvent::Main(MainEvent::Pause) => input::PAUSED.store(true, Ordering::Relaxed),
            PollEvent::Main(MainEvent::Resume { .. }) => input::PAUSED.store(false, Ordering::Relaxed),
            // its window goes while it is away, the renderer letting go of it
            // first, and a new one comes back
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
            // closed for good, which ends the game as quitting from the menu does
            PollEvent::Main(MainEvent::Destroy) => input::QUIT.store(true, Ordering::Relaxed),
            _ => {}
        });
        // the refresh rate the game wants, interpolating above 60, asked
        // of the window, again of a new one
        let wanted = (zakuro_gpu::asked_frame_rate(), window.as_ref().map_or(std::ptr::null_mut(), |window| window.ptr().as_ptr()));
        if wanted != asked && !wanted.1.is_null() {
            if wanted.0 > 0.0 || asked.0 > 0.0 {
                // SAFETY: the activity's window, which it keeps while it is
                // ours; 0 is the default compatibility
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
        // the window's size now, which turns with the phone
        let size = window.as_ref().map(|window| (window.width(), window.height()));
        // which way the device is turned, for the motion sensors' axes
        if let Some((width, height)) = size.filter(|&size| last_size != Some(size)) {
            last_size = size;
            PORTRAIT.store(height > width, Ordering::Relaxed);
            ROTATION.store(display_rotation(&app), Ordering::Relaxed);
        }
        if let (Ok(mut events), Some(size)) = (app.input_events_iter(), size) {
            while events.next(|event| handle(event, &pad, size)) {}
        }
        // run only returns when it panicked, it ends the process otherwise
        if game.is_finished() {
            finish(1);
            std::process::exit(1);
        }
    }
}

struct Places<'a> {
    code: &'a std::path::Path,
    root: &'a std::path::Path,
    data: &'a std::path::Path,
    /// every game's: the menu's settings and the shader cache.
    own: &'a std::path::Path,
}

/// the frontend's places and switches, which it takes from the environment.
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
        // where the game ran code its build missed, for the next build
        ("ZAKURO_HINTS", at.data.join("title.hints")),
        ("ZAKURO_SHADER_MANIFEST", at.data.join("shaders.txt")),
        ("ZAKURO_VERTEX_LIST", at.root.join("vertex").join("vertex.txt")),
        ("POCKET_NATIVE_TITLES", titles),
        ("POCKET_NATIVE_CONFIG", at.own.join("config")),
        ("POCKET_NATIVE_DRIVERS", at.own.join("drivers")),
        // an app may not write the system's temporary directory
        ("TMPDIR", at.data.to_owned()),
        // where the renderer keeps the shaders the GPU's driver compiled: an
        // app has no HOME, without this every run compiled them all again
        ("XDG_CACHE_HOME", at.own.join("cache")),
    ];
    for (name, place) in places {
        std::env::set_var(name, place);
    }
    std::env::set_var("ZAKURO_FAST", "1");
    // the app judged the device too weak (DeviceSpecs): the light defaults,
    // over the engine's own judgement; saved settings still go over them
    if let Ok(Some(_)) = extra(app, "weak") {
        std::env::set_var("ZAKURO_STRONG", "0");
    }
    // Mesa keeps no cache on Android unless told
    std::env::set_var("MESA_SHADER_CACHE_DISABLE", "false");
    // the Vulkan driver chosen in the game's settings, through libadrenotools
    if let Ok(Some(hooks)) = extra(app, "hooks") {
        std::env::set_var("ZAKURO_ADRENOTOOLS_HOOKS", hooks);
    }
    if let Ok(Some(driver)) = extra(app, "driver_dir") {
        std::env::set_var("ZAKURO_VULKAN", "1");
        std::env::set_var("ZAKURO_VULKAN_DRIVER", driver);
    }
}

/// the game's profile and the frame rate patches every game shares, out of
/// the APK each time, so that an update's are the ones read.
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

/// one event into the pad, handled when it was the gamepad's or the touch
/// screen's, so that the system does not take B for back.
fn handle(event: &InputEvent, pad: &std::sync::Mutex<Pad>, size: (i32, i32)) -> InputStatus {
    match event {
        InputEvent::KeyEvent(key) => {
            let Some(code) = button(key.key_code(), key.source().into()) else { return InputStatus::Unhandled };
            let mut pad = pad.lock().unwrap();
            // a phone's own back and menu keys leave the touch controls up
            pad.pad_used |= !matches!(key.key_code(), Keycode::Back | Keycode::Menu);
            // the circle pad's keys push the left stick all the way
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
            let source: u32 = motion.source().into();
            let mut pad = pad.lock().unwrap();
            if source & TOUCHSCREEN == TOUCHSCREEN {
                let at = |index: usize| {
                    let pointer = motion.pointer_at_index(index);
                    let (x, y) = to_layout(pointer.x(), pointer.y(), size);
                    (pointer.pointer_id(), x, y)
                };
                // every finger down but the one going up
                let leaving = match motion.action() {
                    MotionAction::Up | MotionAction::PointerUp => Some(motion.pointer_index()),
                    _ => None,
                };
                pad.fingers = match motion.action() {
                    MotionAction::Cancel => Vec::new(),
                    _ => (0..motion.pointer_count()).filter(|&index| Some(index) != leaving).map(at).collect(),
                };
                if let Some(index) = leaving {
                    pad.lifted.push(at(index));
                }
                pad.pad_used = false;
                InputStatus::Handled
            } else if source & JOYSTICK == JOYSTICK {
                let pointer = motion.pointer_at_index(0);
                let axis = |axis: Axis| pointer.axis_value(axis);
                // the right stick is Z and RZ on most Android pads, RX and RY on some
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
                // triggers and a d-pad that come as axes, as buttons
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

/// set once the d-pad has come as keys, after which the hat's axes no
/// longer let go of keys the d-pad holds.
static HATS_AS_KEYS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// the circle pad's keys held, up, down, left and right's bits.
static KEY_STICK: AtomicU8 = AtomicU8::new(0);

/// a keyboard's keys, keycode and input, read as the game starts.
static KEYBOARD: OnceLock<HashMap<u32, usize>> = OnceLock::new();

/// what each of keys::INPUTS presses.
const PRESSES: [u16; 19] = [A, B, X, Y, L1, R1, L2, R2, START, SELECT, UP, DOWN, LEFT, RIGHT, input::LEFT_STICK[0], input::LEFT_STICK[1], input::LEFT_STICK[2], input::LEFT_STICK[3], FN];

/// AINPUT_SOURCE_KEYBOARD's and AINPUT_SOURCE_GAMEPAD's own bits.
const KEYBOARD_SOURCE: u32 = 0x100;
const GAMEPAD_SOURCE: u32 = 0x400;

/// an Android key as the R36S numbers it, which the frontend goes by: a
/// gamepad's as it is, a keyboard's as the Keyboard keys page has it.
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
        // Back too, which a phone has in place of FN
        Keycode::ButtonMode | Keycode::Menu | Keycode::Back | Keycode::Escape => FN,
        Keycode::DpadUp if !typed => UP,
        Keycode::DpadDown if !typed => DOWN,
        Keycode::DpadLeft if !typed => LEFT,
        Keycode::DpadRight if !typed => RIGHT,
        _ => return KEYBOARD.get_or_init(keys::defaults).get(&u32::from(key)).map(|&input| PRESSES[input]),
    };
    Some(code)
}

/// a place in the window in the layout's size, which the renderer scales to
/// fit the window and centres.
fn to_layout(x: f32, y: f32, (width, height): (i32, i32)) -> (f32, f32) {
    let (layout_width, layout_height) = zakuro_gpu::layout_size();
    let scale = (width as f32 / layout_width as f32).min(height as f32 / layout_height as f32);
    let left = (width as f32 - layout_width as f32 * scale) / 2.0;
    let top = (height as f32 - layout_height as f32 * scale) / 2.0;
    ((x - left) / scale, (y - top) / scale)
}

/// the second display's window, acquired from its surface, null for none.
static SECOND: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

/// the activity and its VM, for finishing it from the game's thread.
static ACTIVITY: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static VM: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

/// finishes the activity with the game's exit code: 3 has the launcher start
/// the game again.
fn finish(code: i32) {
    let (vm, activity) = (VM.load(Ordering::Relaxed), ACTIVITY.load(Ordering::Relaxed));
    if vm.is_null() || activity.is_null() {
        return;
    }
    // SAFETY: the VM and activity android_main was given, which live as long
    // as the app
    let Ok(vm) = (unsafe { JavaVM::from_raw(vm.cast()) }) else { return };
    let Ok(mut env) = vm.attach_current_thread_permanently() else { return };
    let activity = unsafe { JObject::from_raw(activity.cast()) };
    let _ = env.call_method(&activity, "finishWith", "(I)V", &[JValue::Int(code)]);
    if env.exception_check().unwrap_or(false) {
        let _ = env.exception_clear();
    }
}

/// the clipboard's text, for the keyboard's Paste: none where it has none,
/// or the app may not read it.
fn clipboard() -> Option<String> {
    let (vm, activity) = (VM.load(Ordering::Relaxed), ACTIVITY.load(Ordering::Relaxed));
    if vm.is_null() || activity.is_null() {
        return None;
    }
    // SAFETY: the VM and activity android_main was given, which live as long
    // as the app
    let vm = unsafe { JavaVM::from_raw(vm.cast()) }.ok()?;
    let mut env = vm.attach_current_thread_permanently().ok()?;
    let activity = unsafe { JObject::from_raw(activity.cast()) };
    // the references made go with the frame, this thread staying attached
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

/// the display's mode set to refresh so many times a second, 0 for the one
/// the system picks, where a window's frame rate alone leaves it at 60.
fn refresh_at(rate: f32) {
    call_activity("refreshAt", "(F)V", rate.into());
}

/// a method of LowPowerGame with one argument and no result; shrink.ps1 keeps
/// their names.
fn call_activity(method: &str, signature: &str, argument: JValue) {
    let (vm, activity) = (VM.load(Ordering::Relaxed), ACTIVITY.load(Ordering::Relaxed));
    if vm.is_null() || activity.is_null() {
        return;
    }
    // SAFETY: the VM and activity android_main was given, which live as long
    // as the app
    let Ok(vm) = (unsafe { JavaVM::from_raw(vm.cast()) }) else { return };
    let Ok(mut env) = vm.attach_current_thread_permanently() else { return };
    let activity = unsafe { JObject::from_raw(activity.cast()) };
    let _ = env.call_method(&activity, method, signature, &[argument]);
    if env.exception_check().unwrap_or(false) {
        let _ = env.exception_clear();
    }
}

/// one of the intent's extras: see the top of this file.
fn extra(app: &AndroidApp, name: &str) -> Result<Option<String>, String> {
    // SAFETY: the activity's VM and activity, which live as long as the app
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

/// registers LowPowerScreen's native methods and has it show the second
/// screen, false when there is no second display.
fn show_second_screen(app: &AndroidApp) -> Result<bool, String> {
    // SAFETY: the activity's VM and activity, which live as long as the app
    let (vm, activity) = unsafe { (JavaVM::from_raw(app.vm_as_ptr().cast()).map_err(|e| e.to_string())?, JObject::from_raw(app.activity_as_ptr().cast())) };
    let mut env = vm.attach_current_thread_permanently().map_err(|e| e.to_string())?;
    let found = (|| -> jni::errors::Result<bool> {
        // the app's own classes come from the activity's class loader, not the
        // one a thread attached from native code has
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

/// LowPowerScreen's surface, new or changed: its window goes to the renderer.
extern "system" fn surface_ready(env: JNIEnv, _class: JClass, surface: JObject) {
    // SAFETY: the surface the SurfaceView's holder gives, valid in this call;
    // the window comes acquired, and is released once the renderer let it go
    let window = unsafe { android_activity::ndk_sys::ANativeWindow_fromSurface(env.get_raw().cast(), surface.as_raw().cast()) };
    if window.is_null() {
        return;
    }
    let old = SECOND.swap(window.cast(), Ordering::AcqRel);
    if old == window.cast() {
        // the same window again, a size or format change the renderer finds itself
        // SAFETY: the reference fromSurface added
        unsafe { android_activity::ndk_sys::ANativeWindow_release(window) };
        return;
    }
    if !old.is_null() {
        zakuro_gpu::set_second_window(std::ptr::null_mut());
        // SAFETY: the window acquired for it before, which the renderer let go
        unsafe { android_activity::ndk_sys::ANativeWindow_release(old.cast()) };
    }
    zakuro_gpu::set_second_window(window.cast());
}

/// LowPowerScreen's surface going away: the renderer lets go of it first.
extern "system" fn surface_gone(_env: JNIEnv, _class: JClass) {
    let old = SECOND.swap(std::ptr::null_mut(), Ordering::AcqRel);
    zakuro_gpu::set_second_window(std::ptr::null_mut());
    if !old.is_null() {
        // SAFETY: as in surface_ready
        unsafe { android_activity::ndk_sys::ANativeWindow_release(old.cast()) };
    }
    input::share().lock().unwrap().second_touch = None;
}

/// a finger on LowPowerScreen's view, at x and y of its width and height,
/// across and down the screen it shows, fitted into the view as the renderer
/// fits it.
extern "system" fn touched(_env: JNIEnv, _class: JClass, pressed: jboolean, x: jfloat, y: jfloat, width: jint, height: jint) {
    let (width, height) = (width.max(1) as f32, height.max(1) as f32);
    let scale = (width / 320.0).min(height / 240.0);
    let (left, top) = ((width - 320.0 * scale) / 2.0, (height - 240.0 * scale) / 2.0);
    let at = ((x - left) / (320.0 * scale), (y - top) / (240.0 * scale));
    input::share().lock().unwrap().second_touch = (pressed == JNI_TRUE).then_some(at);
}

/// the display's quarter turns from the device's natural orientation, which
/// its sensors' axes keep to, and whether the window is upright.
static ROTATION: AtomicU8 = AtomicU8::new(0);
static PORTRAIT: AtomicBool = AtomicBool::new(false);

/// the display's rotation, Display.getRotation, 0 when it cannot be asked.
fn display_rotation(app: &AndroidApp) -> u8 {
    // SAFETY: the activity's VM and activity, which live as long as the app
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

/// the highest refresh rate the display has at its resolution, 0 when not
/// known: a 120 Hz phone's, which goes there when asked.
fn display_refresh(app: &AndroidApp) -> f32 {
    // SAFETY: the activity's VM and activity, which live as long as the app
    let Ok(vm) = (unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) }) else { return 0.0 };
    let activity = unsafe { JObject::from_raw(app.activity_as_ptr().cast()) };
    let Ok(mut env) = vm.attach_current_thread_permanently() else { return 0.0 };
    let rate = (|| -> jni::errors::Result<f32> {
        let manager = env.call_method(&activity, "getWindowManager", "()Landroid/view/WindowManager;", &[])?.l()?;
        let display = env.call_method(&manager, "getDefaultDisplay", "()Landroid/view/Display;", &[])?.l()?;
        let mode = env.call_method(&display, "getMode", "()Landroid/view/Display$Mode;", &[])?.l()?;
        let size = |env: &mut JNIEnv, mode: &JObject| -> jni::errors::Result<(i32, i32)> {
            Ok((env.call_method(mode, "getPhysicalWidth", "()I", &[])?.i()?, env.call_method(mode, "getPhysicalHeight", "()I", &[])?.i()?))
        };
        let current = size(&mut env, &mode)?;
        let mut most = env.call_method(&mode, "getRefreshRate", "()F", &[])?.f()?;
        let modes = JObjectArray::from(env.call_method(&display, "getSupportedModes", "()[Landroid/view/Display$Mode;", &[])?.l()?);
        for index in 0..env.get_array_length(&modes)? {
            let other = env.get_object_array_element(&modes, index)?;
            if size(&mut env, &other)? == current {
                most = most.max(env.call_method(&other, "getRefreshRate", "()F", &[])?.f()?);
            }
        }
        Ok(most)
    })();
    if env.exception_check().unwrap_or(false) {
        let _ = env.exception_clear();
    }
    rate.unwrap_or(0.0)
}

/// the device's accelerometer and gyroscope into the pad, on the 3DS's axes,
/// as long as the app runs: the game's motion sensors read them in place of
/// tilting with L2 and the right stick. Nothing happens on a device without.
fn read_motion(pad: &std::sync::Mutex<Pad>) {
    use android_activity::ndk_sys as sys;
    // SAFETY: the NDK's sensor calls on a looper of this thread's own, the
    // queue read into an event that outlives each call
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
                    // m/s² to g, the reaction to gravity the other way round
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

// in libnativewindow, which an app has to name: libandroid doesn't carry it
// in the app's namespace, and nothing loaded without it
#[link(name = "nativewindow")]
unsafe extern "C" {
    fn ANativeWindow_setFrameRate(window: *mut android_activity::ndk_sys::ANativeWindow, frame_rate: f32, compatibility: i8) -> i32;
}
