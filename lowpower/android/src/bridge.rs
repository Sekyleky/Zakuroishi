use std::sync::atomic::Ordering;
use std::sync::{Mutex, PoisonError};

use jni::objects::{JClass, JObject, JString, JValue};
use jni::sys::{jboolean, jfloat, jint, JNI_TRUE};
use jni::{JNIEnv, JavaVM};
use pocket_native::{host, input};

use crate::{to_layout, ACTIVITY, VM};

const ON_SCREEN_FINGER: i32 = -1;

static WINDOW: Mutex<(i32, i32)> = Mutex::new((1, 1));

pub fn set_window(size: (i32, i32)) {
    *WINDOW.lock().unwrap_or_else(PoisonError::into_inner) = size;
}

fn with_activity<T>(call: impl FnOnce(&mut JNIEnv, &JObject) -> jni::errors::Result<T>) -> Option<T> {
    let (vm, activity) = (VM.load(Ordering::Relaxed), ACTIVITY.load(Ordering::Relaxed));
    if vm.is_null() || activity.is_null() {
        return None;
    }
    let vm = unsafe { JavaVM::from_raw(vm.cast()) }.ok()?;
    let mut env = vm.attach_current_thread_permanently().ok()?;
    let activity = unsafe { JObject::from_raw(activity.cast()) };
    let answer = env.with_local_frame(8, |env| call(env, &activity));
    if env.exception_check().unwrap_or(false) {
        let _ = env.exception_describe();
        let _ = env.exception_clear();
    }
    answer.ok()
}

pub fn open_menu() -> bool {
    with_activity(|env, activity| env.call_method(activity, "openMenu", "()Z", &[])?.z()).unwrap_or(false)
}

pub fn event(kind: i32, value: i32, text: &str) {
    with_activity(|env, activity| {
        let text = env.new_string(text)?;
        env.call_method(activity, "engineEvent", "(IILjava/lang/String;)V", &[JValue::Int(kind), JValue::Int(value), JValue::Object(&text)])?.v()
    });
}

#[no_mangle]
extern "system" fn Java_io_github_zakuro_android_LowPowerBridge_nativeHosted(_env: JNIEnv, _class: JClass, on: jboolean) {
    host::set_hosted(on == JNI_TRUE);
}

#[no_mangle]
extern "system" fn Java_io_github_zakuro_android_LowPowerBridge_nativeCommand(_env: JNIEnv, _class: JClass, command: jint) {
    host::command(command);
}

#[no_mangle]
extern "system" fn Java_io_github_zakuro_android_LowPowerBridge_nativeSpeed(_env: JNIEnv, _class: JClass, percent: jint) {
    host::set_speed(percent);
}

#[no_mangle]
extern "system" fn Java_io_github_zakuro_android_LowPowerBridge_nativeMute(_env: JNIEnv, _class: JClass, on: jboolean) {
    host::set_muted(on == JNI_TRUE);
}

#[no_mangle]
extern "system" fn Java_io_github_zakuro_android_LowPowerBridge_nativeButtons(_env: JNIEnv, _class: JClass, mask: jint) {
    host::set_buttons(mask);
}

#[no_mangle]
extern "system" fn Java_io_github_zakuro_android_LowPowerBridge_nativeStick(_env: JNIEnv, _class: JClass, stick: jint, x: jfloat, y: jfloat) {
    host::set_stick(stick, x, y);
}

#[no_mangle]
extern "system" fn Java_io_github_zakuro_android_LowPowerBridge_nativeTouch(_env: JNIEnv, _class: JClass, x: jfloat, y: jfloat) {
    let window = *WINDOW.lock().unwrap_or_else(PoisonError::into_inner);
    let pad = input::share();
    let mut pad = pad.lock().unwrap_or_else(PoisonError::into_inner);
    if x.is_nan() || y.is_nan() {
        let lifted = std::mem::take(&mut pad.fingers);
        pad.lifted.extend(lifted);
    } else {
        let (x, y) = to_layout(x * window.0 as f32, y * window.1 as f32, window);
        pad.fingers = vec![(ON_SCREEN_FINGER, x, y)];
    }
}

#[no_mangle]
extern "system" fn Java_io_github_zakuro_android_LowPowerBridge_nativeEdgeSwipe(_env: JNIEnv, _class: JClass, edge: jfloat, drag: jfloat) {
    host::set_edge_swipe(edge, drag);
}

#[no_mangle]
extern "system" fn Java_io_github_zakuro_android_LowPowerBridge_nativeScreens(_env: JNIEnv, _class: JClass, top_x: jfloat, top_y: jfloat, top_width: jfloat, bottom_x: jfloat, bottom_y: jfloat, bottom_width: jfloat) {
    host::set_screens([top_x, top_y, top_width], [bottom_x, bottom_y, bottom_width]);
}

#[no_mangle]
extern "system" fn Java_io_github_zakuro_android_LowPowerBridge_nativeRows(_env: JNIEnv, _class: JClass) {
    host::ask_rows();
}

#[no_mangle]
extern "system" fn Java_io_github_zakuro_android_LowPowerBridge_nativeSet(mut env: JNIEnv, _class: JClass, id: JString, at: jint) {
    if let Ok(id) = env.get_string(&id) {
        host::set_row(id.into(), at);
    }
}

#[no_mangle]
extern "system" fn Java_io_github_zakuro_android_LowPowerBridge_nativeOwnMenu(_env: JNIEnv, _class: JClass) {
    host::own_menu();
}
