use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use jni::objects::{JClass, JObject, JString};
use jni::sys::{jlong, jstring};
use jni::JNIEnv;
use recomp3ds::shaders::{scan, Limits};

const BETWEEN_LOOKS: Duration = Duration::from_millis(20);

#[no_mangle]
pub extern "system" fn Java_io_github_zakuro_android_ShaderScan_scan<'l>(mut env: JNIEnv<'l>, _: JClass<'l>, rom: JString<'l>, lists: JString<'l>, out: JString<'l>, largest: jlong) -> jstring {
    let summary = scan_for(&mut env, [&rom, &lists, &out], largest).and_then(|summary| env.new_string(summary).map_err(|error| error.to_string()));
    match summary {
        Ok(summary) => summary.into_raw(),
        Err(message) => {
            let _ = env.throw_new("java/io/IOException", message);
            std::ptr::null_mut()
        }
    }
}

fn scan_for(env: &mut JNIEnv, paths: [&JString; 3], largest: jlong) -> Result<String, String> {
    let mut path = |value: &JString| env.get_string(value).map(|text| PathBuf::from(String::from(text))).map_err(|error| error.to_string());
    let (rom, lists, out) = (path(paths[0])?, path(paths[1])?, path(paths[2])?);
    let thread = env.call_static_method("java/lang/Thread", "currentThread", "()Ljava/lang/Thread;", &[]).and_then(|thread| thread.l()).map_err(|error| error.to_string())?;
    let env = RefCell::new(env);
    let (interrupted, looked) = (Cell::new(false), Cell::new(None::<Instant>));
    let stopped = || {
        if !interrupted.get() && looked.get().is_none_or(|at| at.elapsed() >= BETWEEN_LOOKS) {
            looked.set(Some(Instant::now()));
            interrupted.set(is_interrupted(&mut env.borrow_mut(), &thread));
        }
        interrupted.get()
    };
    scan(&rom, &lists, &out, &Limits::on_a_device(largest.max(0) as u64, &stopped)).map(|scan| scan.to_string())
}

fn is_interrupted(env: &mut JNIEnv, thread: &JObject) -> bool {
    env.call_method(thread, "isInterrupted", "()Z", &[]).and_then(|answer| answer.z()).unwrap_or(true)
}
