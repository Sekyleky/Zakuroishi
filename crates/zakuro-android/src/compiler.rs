use std::fs;
use std::path::Path;

fn generate(rom: &Path, work: &Path) -> Result<Vec<String>, String> {
    let generated =
        recomp3ds::build::generate(rom, |_| work.to_owned(), None, Default::default(), &|_| {})?;
    let sources = generated.sources;
    drop(generated.title);
    headers(work)?;
    Ok(sources)
}

fn headers(work: &Path) -> Result<(), String> {
    // The freestanding LLVM kit has no libc headers. The pinned ABI uses
    // only these intrinsics, all lowered to instructions on AArch64.
    fs::write(work.join("math.h"), "#define sqrt __builtin_sqrt\n#define sqrtf __builtin_sqrtf\n#define fabs __builtin_fabs\n#define fabsf __builtin_fabsf\n")
        .and_then(|_| fs::write(work.join("string.h"), "#define memcpy __builtin_memcpy\n"))
        .map_err(|e| e.to_string())
}

// Only the SHA-256 pinned, uncompressed ustar members from the APK are accepted.
fn unpack(reader: impl std::io::Read, work: &Path) -> std::io::Result<()> {
    use std::io::{self, Read};
    let mut tar = ruzstd::decoding::StreamingDecoder::new(reader)
        .map_err(|e| io::Error::other(e.to_string()))?;
    fs::create_dir(work.join("bin"))?;
    fs::create_dir(work.join("include"))?;
    loop {
        let mut header = [0; 512];
        tar.read_exact(&mut header)?;
        if header == [0; 512] {
            return Ok(());
        }
        let field = |bytes: &[u8]| {
            String::from_utf8_lossy(bytes)
                .trim_end_matches(['\0', ' '])
                .to_string()
        };
        let name = field(&header[..100]);
        let size = u64::from_str_radix(&field(&header[124..136]), 8).map_err(io::Error::other)?;
        let mut entry = (&mut tar).take(size);
        let include = name
            .strip_prefix("./include/")
            .is_some_and(|s| !s.contains('/') && s.ends_with(".h"));
        if header[156] == b'0' && (name == "./bin/llvm" || include) {
            let path = work.join(&name);
            let mut file = fs::File::create_new(&path)?;
            io::copy(&mut entry, &mut file)?;
            let mut mode = file.metadata()?.permissions();
            mode.set_readonly(true);
            file.set_permissions(mode)?;
        }
        io::copy(&mut entry, &mut io::sink())?;
        if entry.limit() != 0 {
            return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
        }
        tar.read_exact(&mut header[..((512 - size % 512) % 512) as usize])?;
    }
}

#[cfg(target_os = "android")]
mod android {
    use super::*;
    use jni::{
        objects::{JClass, JObject, JString},
        sys::jobjectArray,
        JNIEnv,
    };
    use std::{io::BufReader, os::unix::fs::symlink, path::PathBuf};

    /// Unpacks the bundled LLVM into work, for either engine's build.
    #[no_mangle]
    pub extern "system" fn Java_io_github_zakuro_android_DeviceCompiler_unpack(
        mut env: JNIEnv,
        _: JClass,
        work: JString,
    ) {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(
            || -> Result<(), String> {
                let work = PathBuf::from(String::from(
                    env.get_string(&work).map_err(|e| e.to_string())?,
                ));
                let archive = work.join("llvm.tar.zst");
                unpack(
                    BufReader::new(fs::File::open(&archive).map_err(|e| e.to_string())?),
                    &work,
                )
                .map_err(|e| format!("Unpacking LLVM: {e}"))?;
                fs::remove_file(archive).map_err(|e| e.to_string())?;
                for alias in ["clang", "ld.lld"] {
                    symlink("llvm", work.join("bin").join(alias)).map_err(|e| e.to_string())?;
                }
                Ok(())
            },
        ))
        .unwrap_or_else(|_| Err("Unpacking LLVM failed.".into()));
        if let Err(message) = result {
            let _ = env.throw_new("java/io/IOException", message);
        }
    }

    #[no_mangle]
    pub extern "system" fn Java_io_github_zakuro_android_DeviceCompiler_generate(
        env: JNIEnv,
        _: JClass,
        rom: JString,
        work: JString,
    ) -> jobjectArray {
        translate(env, rom, work, None)
    }

    #[no_mangle]
    pub extern "system" fn Java_io_github_zakuro_android_DeviceCompiler_generateMods(
        env: JNIEnv,
        _: JClass,
        rom: JString,
        work: JString,
        selected: JString,
        assets: JObject,
    ) -> jobjectArray {
        translate(env, rom, work, Some((selected, assets)))
    }

    fn generate_mods(rom: &Path, work: &Path, selected: &str, assets: &ndk::asset::AssetManager) -> Result<Vec<String>, String> {
        let title = recomp3ds::rom::Title::load(rom).map_err(|e| e.to_string())?;
        let original = title.code().map_err(|e| e.to_string())?;
        let mut patched = original.clone();
        crate::game_mods::apply(title.program_id(), &mut patched, selected, |name| {
            let mut asset = assets.open(&std::ffi::CString::new(name).ok()?)?;
            Some(asset.buffer().ok()?.to_vec())
        })?;
        let mut sources = Vec::new();
        for (name, contents) in crate::mod_code::sources(&title.exheader, &original, patched) {
            fs::write(work.join(&name), contents).map_err(|e| e.to_string())?;
            if name.ends_with(".c") {
                sources.push(name);
            }
        }
        headers(work)?;
        Ok(sources)
    }

    fn translate(
        mut env: JNIEnv,
        rom: JString,
        work: JString,
        mods: Option<(JString, JObject)>,
    ) -> jobjectArray {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(
            || -> Result<jobjectArray, String> {
                let mut path = |s: &JString| {
                    env.get_string(s)
                        .map(|v| PathBuf::from(String::from(v)))
                        .map_err(|e| e.to_string())
                };
                let (rom, work) = (path(&rom)?, path(&work)?);
                let sources = if let Some((selected, assets)) = mods {
                    let selected = String::from(env.get_string(&selected).map_err(|e| e.to_string())?);
                    // SAFETY: Java passes its AssetManager as a local reference,
                    // kept alive until this synchronous JNI call returns.
                    let assets = unsafe {
                        let ptr = ndk_sys::AAssetManager_fromJava(env.get_native_interface(), assets.as_raw());
                        ndk::asset::AssetManager::from_ptr(std::ptr::NonNull::new(ptr).ok_or("Missing app assets")?)
                    };
                    generate_mods(&rom, &work, &selected, &assets)?
                } else {
                    generate(&rom, &work)?
                };
                let array = env
                    .new_object_array(
                        sources.len() as i32,
                        "java/lang/String",
                        jni::objects::JObject::null(),
                    )
                    .map_err(|e| e.to_string())?;
                for (index, source) in sources.iter().enumerate() {
                    let name = env.new_string(source).map_err(|e| e.to_string())?;
                    env.set_object_array_element(&array, index as i32, &name)
                        .map_err(|e| e.to_string())?;
                    env.delete_local_ref(name).map_err(|e| e.to_string())?;
                }
                Ok(array.into_raw())
            },
        ))
        .unwrap_or_else(|_| Err("Game translation failed.".into()));
        match result {
            Ok(array) => array,
            Err(message) => {
                let _ = env.throw_new("java/io/IOException", message);
                std::ptr::null_mut()
            }
        }
    }
}
