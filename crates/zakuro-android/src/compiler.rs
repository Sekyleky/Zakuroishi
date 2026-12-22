use std::fs;
use std::path::Path;
use std::process::Command;

fn tool(work: &Path, name: &str) -> Command {
    let path = work.join("bin").join(name);
    #[cfg(target_os = "android")]
    let mut command = {
        let mut loader = Command::new("/system/bin/linker64");
        loader.arg(path);
        loader
    };
    #[cfg(not(target_os = "android"))]
    let mut command = Command::new(path);
    command.current_dir(work).env("TMPDIR", work);
    command
}

fn run(command: &mut Command, stage: &str) -> Result<(), String> {
    let result = command.output().map_err(|e| format!("{stage}: {e}"))?;
    if !result.status.success() {
        let reason = String::from_utf8_lossy(&result.stderr);
        return Err(format!(
            "{stage} failed ({}): {}",
            result.status,
            reason.chars().take(400).collect::<String>()
        ));
    }
    Ok(())
}

pub fn compile(
    rom: &Path,
    work: &Path,
    output: &Path,
    mut progress: impl FnMut(String),
) -> Result<(), String> {
    progress("Translating game code…".into());
    let generated =
        recomp3ds::build::generate(rom, |_| work.to_owned(), None, Default::default(), &|_| {})?;
    let sources = generated.sources;
    drop(generated.title);
    // The freestanding LLVM kit has no libc headers. The pinned ABI uses
    // only these intrinsics, all lowered to instructions on AArch64.
    fs::write(work.join("math.h"), "#define sqrt __builtin_sqrt\n#define sqrtf __builtin_sqrtf\n#define fabs __builtin_fabs\n#define fabsf __builtin_fabsf\n")
        .and_then(|_| fs::write(work.join("string.h"), "#define memcpy __builtin_memcpy\n"))
        .map_err(|e| e.to_string())?;
    let mut objects = String::new();
    // One clang at a time bounds peak memory on handhelds.
    for (i, source) in sources.iter().enumerate() {
        progress(format!(
            "Compiling game code · {} of {}",
            i + 1,
            sources.len()
        ));
        let object = format!("{i}.o");
        run(
            tool(work, "clang").args([
                "--target=aarch64-linux-gnu",
                "-O2",
                "-ffp-contract=off",
                "-fno-math-errno",
                "-ffreestanding",
                "-nostdlibinc",
                "-isystem",
                "include",
                "-I.",
                "-fPIC",
                "-fvisibility=hidden",
                "-w",
                "-c",
                source,
                "-o",
                &object,
            ]),
            "Compiling game code",
        )?;
        objects.push_str(&object);
        objects.push('\n');
        fs::remove_file(work.join(source)).map_err(|e| e.to_string())?;
    }
    progress("Linking native code…".into());
    fs::write(work.join("objects.rsp"), objects).map_err(|e| e.to_string())?;
    run(
        tool(work, "ld.lld")
            .args([
                "-shared",
                "--no-undefined",
                "--eh-frame-hdr",
                "-z",
                "max-page-size=16384",
                "@objects.rsp",
                "-o",
            ])
            .arg(output),
        "Linking game code",
    )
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
        objects::{JClass, JObject, JString, JValue},
        JNIEnv,
    };
    use std::{io::BufReader, os::unix::fs::symlink, path::PathBuf};

    #[no_mangle]
    pub extern "system" fn Java_io_github_zakuro_android_DeviceCompiler_compile(
        mut env: JNIEnv,
        _: JClass,
        rom: JString,
        work: JString,
        output: JString,
        progress: JObject,
    ) {
        let result =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Result<(), String> {
                let mut path = |s: &JString| {
                    env.get_string(s)
                        .map(|v| PathBuf::from(String::from(v)))
                        .map_err(|e| e.to_string())
                };
                let (rom, work, output) = (path(&rom)?, path(&work)?, path(&output)?);
                let archive =
                    fs::File::open(work.join("llvm.tar.zst")).map_err(|e| e.to_string())?;
                unpack(BufReader::new(archive), &work)
                    .map_err(|e| format!("Unpacking LLVM: {e}"))?;
                for alias in ["clang", "ld.lld"] {
                    symlink("llvm", work.join("bin").join(alias)).map_err(|e| e.to_string())?;
                }
                compile(&rom, &work, &output, |message| {
                    let _ = env.with_local_frame(2, |env| {
                        let text = env.new_string(message)?;
                        env.call_method(
                            &progress,
                            "accept",
                            "(Ljava/lang/Object;)V",
                            &[JValue::Object(&text)],
                        )?;
                        Ok::<_, jni::errors::Error>(())
                    });
                })
            }))
            .unwrap_or_else(|_| Err("Game translation failed.".into()));
        if let Err(message) = result {
            let _ = env.throw_new("java/io/IOException", message);
        }
    }
}
