//! The translation step of the app's low-performance build, run in the launcher process:
//! DeviceCompiler.java compiles what this writes with the bundled LLVM.

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use jni::objects::{JClass, JObject, JString};
use jni::sys::{jboolean, jint, jobjectArray};
use jni::JNIEnv;

/// writes the game at rom into work as C and AArch64 assembly, as
/// tools/build-low-title.ps1 does, and names the files to compile.
fn sources(rom: PathBuf, work: PathBuf) -> Result<Vec<String>, String> {
    recomp3ds::codegen::A64.store(true, Ordering::Relaxed);
    // discovery and codegen go deeper than a Java thread's stack is sure to
    std::thread::Builder::new()
        .stack_size(16 << 20)
        .spawn(move || recomp3ds::build::generate(&rom, |_| work, None, None, None, &|_| {}).map(|generated| generated.sources))
        .map_err(|error| error.to_string())?
        .join()
        .map_err(|_| "Game translation failed.".to_owned())?
}

#[no_mangle]
pub extern "system" fn Java_io_github_zakuro_android_DeviceCompiler_generateLow<'l>(mut env: JNIEnv<'l>, _: JClass<'l>, rom: JString<'l>, work: JString<'l>) -> jobjectArray {
    let result = (|env: &mut JNIEnv<'l>| -> Result<jobjectArray, String> {
        let text = |env: &mut JNIEnv<'l>, value: &JString<'l>| env.get_string(value).map(|s| PathBuf::from(String::from(s))).map_err(|e| e.to_string());
        let (rom, work) = (text(env, &rom)?, text(env, &work)?);
        let sources = sources(rom, work)?;
        let array = env.new_object_array(sources.len() as i32, "java/lang/String", JObject::null()).map_err(|e| e.to_string())?;
        for (index, source) in sources.iter().enumerate() {
            let name = env.new_string(source).map_err(|e| e.to_string())?;
            env.set_object_array_element(&array, index as i32, &name).map_err(|e| e.to_string())?;
            env.delete_local_ref(name).map_err(|e| e.to_string())?;
        }
        Ok(array.into_raw())
    })(&mut env);
    result.unwrap_or_else(|message| {
        let _ = env.throw_new("java/io/IOException", message);
        std::ptr::null_mut()
    })
}

/// after the assembler found branches of an assembly file out of reach: puts
/// them over plain ones, false when there is nothing it can fix.
#[no_mangle]
pub extern "system" fn Java_io_github_zakuro_android_DeviceCompiler_farBranches<'l>(mut env: JNIEnv<'l>, _: JClass<'l>, assembly: JString<'l>, named: JString<'l>, errors: JString<'l>, round: jint) -> jboolean {
    let mut text = |value: &JString<'l>| env.get_string(value).map(String::from).unwrap_or_default();
    let (assembly, named, errors) = (text(&assembly), text(&named), text(&errors));
    recomp3ds::compile::far_branches(Path::new(&assembly), &named, &errors, round as usize) as jboolean
}
