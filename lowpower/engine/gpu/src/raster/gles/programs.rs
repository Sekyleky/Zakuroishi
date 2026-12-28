use super::*;

pub(super) const MANIFEST_HEADER: &str = "zakuro-gles 5";

pub(super) fn vertex_path(manifest: &std::path::Path, fingerprint: u64) -> std::path::PathBuf {
    let mut dir = manifest.as_os_str().to_owned();
    dir.push(".vertex");
    std::path::PathBuf::from(dir).join(format!("{fingerprint:016x}.pica"))
}

pub(super) fn manifest_path() -> Option<std::path::PathBuf> {
    if let Some(path) = std::env::var_os("ZAKURO_SHADER_MANIFEST").filter(|value| !value.is_empty()) {
        return Some(path.into());
    }
    Some(cache_dir()?.join("gles").join("programs.txt"))
}

pub(super) const PIPELINES_HEADER: &str = "zakuro-vk-pipelines 1";

pub(super) fn pipelines_path() -> Option<std::path::PathBuf> {
    manifest_path().map(|path| path.with_file_name("pipelines.txt"))
}

pub(super) fn cache_dir() -> Option<std::path::PathBuf> {
    let var = |name: &str| std::env::var_os(name).filter(|value| !value.is_empty()).map(std::path::PathBuf::from);
    let dir = var("XDG_CACHE_HOME").or_else(|| var("HOME").map(|home| home.join(".cache")))?;
    Some(dir.join("zakuro"))
}

pub(super) fn program_cache_path(renderer: &str, vertex: &str, fragment: &str) -> Option<std::path::PathBuf> {
    Some(cache_dir()?.join("gles").join(format!("{:016x}.bin", fnv(&[renderer, vertex, fragment]))))
}

fn saved_program(path: &std::path::Path) -> Option<Vec<u8>> {
    let bytes = std::fs::read(path).ok().filter(|bytes| bytes.len() > 4)?;
    let used = std::fs::metadata(path).and_then(|about| about.modified()).ok();
    if used.and_then(|used| used.elapsed().ok()).is_some_and(|ago| ago.as_secs() > 7 * 24 * 3600) {
        let _ = std::fs::File::options().append(true).open(path).and_then(|file| file.set_modified(std::time::SystemTime::now()));
    }
    Some(bytes)
}

pub(super) fn trim_cache() {
    let Some(dir) = cache_dir().map(|dir| dir.join("gles")) else { return };
    let room = std::ffi::CString::new(dir.as_os_str().as_encoded_bytes()).map_or(u64::MAX, |path| {
        unsafe {
            let mut about: libc::statvfs = std::mem::zeroed();
            if libc::statvfs(path.as_ptr(), &mut about) == 0 { about.f_bavail as u64 * about.f_frsize as u64 } else { u64::MAX }
        }
    });
    trim(&dir, |total| (512 << 20).min(total.saturating_add(room) / 2));
}

fn trim(dir: &std::path::Path, most: impl Fn(u64) -> u64) {
    let mut saved: Vec<_> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.path().extension().is_some_and(|kind| kind == "bin"))
        .filter_map(|entry| entry.metadata().ok().and_then(|about| Some((about.modified().ok()?, about.len(), entry.path()))))
        .collect();
    let mut total = saved.iter().map(|(_, size, _)| size).sum::<u64>();
    let most = most(total);
    if total <= most {
        return;
    }
    let before = total;
    saved.sort();
    for (_, size, path) in saved {
        if total <= most / 4 * 3 {
            break;
        }
        if std::fs::remove_file(path).is_ok() {
            total -= size;
        }
    }
    log::info!("saved programs took {} MB, the ones used longest ago let go to {} MB", before >> 20, total >> 20);
}

pub(crate) const COMPILING: &str = "its program is compiling";

pub(super) static BUILDING: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

pub fn waited_draws() -> [usize; 2] {
    WAITED.each_ref().map(|count| count.load(std::sync::atomic::Ordering::Relaxed))
}

pub(crate) static WAITED: [std::sync::atomic::AtomicUsize; 2] = [const { std::sync::atomic::AtomicUsize::new(0) }; 2];

const BUILT_IN_BACKGROUND: usize = 0;
const WAITS_ON_DRAW: usize = 1;
const WAITED_ON_DRAW_NS: usize = 2;
const STAND_IN_DRAWS: usize = 3;
static COMPILE_WORK: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

pub fn take_compile_work() -> [u64; 4] {
    COMPILE_WORK.each_ref().map(|count| count.swap(0, std::sync::atomic::Ordering::Relaxed))
}

fn count_compile_work(slot: usize, add: u64) {
    COMPILE_WORK[slot].fetch_add(add, std::sync::atomic::Ordering::Relaxed);
}

pub(super) fn count_stand_in_draw() {
    count_compile_work(STAND_IN_DRAWS, 1);
}

pub(super) struct WaitOnDraw(std::time::Instant);

impl WaitOnDraw {
    pub(super) fn start() -> WaitOnDraw {
        WaitOnDraw(std::time::Instant::now())
    }
}

impl Drop for WaitOnDraw {
    fn drop(&mut self) {
        count_compile_work(WAITS_ON_DRAW, 1);
        count_compile_work(WAITED_ON_DRAW_NS, self.0.elapsed().as_nanos() as u64);
    }
}

pub fn compiling() -> usize {
    BUILDING.load(std::sync::atomic::Ordering::Relaxed)
}

pub(super) static PREPARING: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

pub(super) static PRECACHE_LEFT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

pub(super) static PIPELINES_LEFT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

pub fn preparing() -> (usize, usize) {
    let total = PREPARING.load(std::sync::atomic::Ordering::Relaxed);
    let left = BUILDING.load(std::sync::atomic::Ordering::Relaxed) + PRECACHE_LEFT.load(std::sync::atomic::Ordering::Relaxed) + PIPELINES_LEFT.load(std::sync::atomic::Ordering::Relaxed);
    (total, left.min(total))
}

pub(super) const SKIPPED: &str = "skipped at the start";
pub(super) const SAVED: &str = "saved for later";
pub(super) const TRANSLATED: &str = "translated";
pub(super) const REFUSED: &str = "the driver turned this program down before";
pub(super) static SKIP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn skip_preparing() {
    SKIP.store(true, std::sync::atomic::Ordering::Relaxed);
}

pub(super) static BUILDING_STAND_INS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

pub fn compiling_stand_ins() -> (usize, usize) {
    (BUILDING_STAND_INS.load(std::sync::atomic::Ordering::Relaxed), STAND_IN_COUNT)
}

pub(super) const STAND_IN_COUNT: usize = 8;

// driver bug: Mali crashes when two threads compile at once
pub(super) static COMPILER_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub(super) struct AtCompiler {
    pub(super) thread: std::sync::atomic::AtomicI64,
    pub(super) fingerprint: std::sync::atomic::AtomicU64,
    pub(super) sources: [(std::sync::atomic::AtomicPtr<u8>, std::sync::atomic::AtomicUsize); 2],
}

pub(super) static AT_COMPILER: AtCompiler = AtCompiler {
    thread: std::sync::atomic::AtomicI64::new(0),
    fingerprint: std::sync::atomic::AtomicU64::new(0),
    sources: [
        (std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()), std::sync::atomic::AtomicUsize::new(0)),
        (std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()), std::sync::atomic::AtomicUsize::new(0)),
    ],
};

pub(super) static CRASHED_PATH: std::sync::OnceLock<std::ffi::CString> = std::sync::OnceLock::new();

pub(super) fn crashed_path() -> Option<std::path::PathBuf> {
    manifest_path().map(|path| path.with_file_name("shaders-crashed.txt"))
}

pub(super) fn crashed() -> rustc_hash::FxHashSet<u64> {
    let Some(path) = crashed_path() else { return Default::default() };
    if let Ok(path) = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()) {
        let _ = CRASHED_PATH.set(path);
    }
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    text.lines().filter_map(|line| u64::from_str_radix(line.trim(), 16).ok()).collect()
}

pub(super) fn at_compiler(sources: [&str; 2]) {
    use std::sync::atomic::Ordering::Relaxed;
    let present: Vec<&str> = sources.into_iter().filter(|source| !source.is_empty()).collect();
    AT_COMPILER.fingerprint.store(fnv(&present), Relaxed);
    for ((pointer, len), source) in AT_COMPILER.sources.iter().zip(sources) {
        pointer.store(source.as_ptr().cast_mut(), Relaxed);
        len.store(source.len(), Relaxed);
    }
    let thread = if present.is_empty() { 0 } else { unsafe { libc::syscall(libc::SYS_gettid) } };
    AT_COMPILER.thread.store(thread, Relaxed);
}

pub(super) struct Watched;

impl Drop for Watched {
    fn drop(&mut self) {
        at_compiler(["", ""]);
    }
}

static DRAWING: (std::sync::atomic::AtomicU64, std::sync::atomic::AtomicI64) = (std::sync::atomic::AtomicU64::new(0), std::sync::atomic::AtomicI64::new(0));

pub(super) struct Drawing;

impl Drop for Drawing {
    fn drop(&mut self) {
        drawing(0);
    }
}

pub(super) fn drawing(fingerprint: u64) {
    use std::sync::atomic::Ordering::Relaxed;
    thread_local! {
        static THREAD: i64 = unsafe { libc::syscall(libc::SYS_gettid) };
    }
    if fingerprint != 0 {
        DRAWING.1.store(THREAD.with(|thread| *thread), Relaxed);
    }
    DRAWING.0.store(fingerprint, Relaxed);
}

pub unsafe fn note_compiler_crash(log: libc::c_int, pc: u64) {
    use std::sync::atomic::Ordering::Relaxed;
    let write = |file: libc::c_int, bytes: &[u8]| {
        libc::write(file, bytes.as_ptr().cast(), bytes.len());
    };
    let thread = libc::syscall(libc::SYS_gettid);
    let fingerprint = if AT_COMPILER.thread.load(Relaxed) == thread {
        write(log, b"the driver's compiler crashed on this, the next runs draw what needs it in software:\n");
        for (pointer, len) in &AT_COMPILER.sources {
            let pointer = pointer.load(Relaxed);
            if !pointer.is_null() {
                write(log, std::slice::from_raw_parts(pointer, len.load(Relaxed)));
                write(log, b"\n");
            }
        }
        AT_COMPILER.fingerprint.load(Relaxed)
    } else if DRAWING.0.load(Relaxed) != 0 && DRAWING.1.load(Relaxed) == thread && in_compiler(pc) {
        write(log, b"the driver's compiler crashed at a draw, the next runs draw what needs its program in software\n");
        DRAWING.0.load(Relaxed)
    } else {
        return;
    };
    let Some(path) = CRASHED_PATH.get() else { return };
    let file = libc::open(path.as_ptr(), libc::O_WRONLY | libc::O_CREAT | libc::O_APPEND, 0o644);
    if file >= 0 {
        let mut line = [b'\n'; 17];
        for (i, digit) in line[..16].iter_mut().enumerate() {
            *digit = b"0123456789abcdef"[(fingerprint >> (60 - i * 4)) as usize & 15];
        }
        write(file, &line);
        libc::close(file);
    }
}

unsafe fn in_compiler(pc: u64) -> bool {
    let mut found: libc::Dl_info = std::mem::zeroed();
    if libc::dladdr(pc as *const libc::c_void, &mut found) == 0 || found.dli_fname.is_null() {
        return false;
    }
    let name = std::ffi::CStr::from_ptr(found.dli_fname).to_bytes();
    let name = name.rsplit(|&byte| byte == b'/').next().unwrap_or(name);
    [&b"libusc"[..], b"glslcompiler", b"llvm-glnext"].iter().any(|part| name.windows(part.len()).any(|window| window == *part))
}

pub(super) static RENDERER: std::sync::OnceLock<String> = std::sync::OnceLock::new();

pub(super) fn compilers() -> usize {
    static COUNT: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *COUNT.get_or_init(|| {
        let renderer = RENDERER.get().map_or("", String::as_str);
        let bifrost = ["Mali-G31", "Mali-G51", "Mali-G52", "Mali-G57", "Mali-G71", "Mali-G72", "Mali-G76"].iter().any(|mali| renderer.contains(mali));
        let spare = std::thread::available_parallelism().map_or(1, |cores| cores.get()).saturating_sub(2) / 2;
        let default = match () {
            _ if renderer.contains("Adreno") => 1,
            _ if cfg!(target_os = "android") => spare.clamp(3, 4),
            _ if bifrost => 1,
            _ => spare.clamp(1, 4),
        };
        let count = std::env::var("ZAKURO_COMPILERS").ok().and_then(|value| value.parse().ok()).unwrap_or(default).clamp(1, 4);
        if count > 1 {
            log::info!("{count} threads compiling programs, at once (ZAKURO_COMPILERS)");
        }
        count
    })
}

static FEW_IN_PLAY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn few_compilers_in_play(on: bool) {
    FEW_IN_PLAY.store(on, std::sync::atomic::Ordering::Relaxed);
}

fn most_in_play(forced: Option<usize>, few: bool, cores: usize) -> usize {
    forced.map_or(if !few { 4 } else if cores > 4 { 2 } else { 1 }, |count| count.clamp(1, 4))
}

pub(super) fn compiler_lock() -> Option<std::sync::MutexGuard<'static, ()>> {
    (compilers() == 1).then(|| COMPILER_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner()))
}

pub(super) fn link(gl: &glow::Context, vertex: &str, fragment: &str) -> Result<glow::Program, String> {
    let _compiling = compiler_lock();
    let _watched = Watched;
    at_compiler([vertex, fragment]);
    unsafe {
        let program = gl.create_program()?;
        let mut shaders = Vec::new();
        for (stage, source) in [(glow::VERTEX_SHADER, vertex), (glow::FRAGMENT_SHADER, fragment)] {
            let shader = gl.create_shader(stage)?;
            gl.shader_source(shader, source);
            gl.compile_shader(shader);
            if !gl.get_shader_compile_status(shader) {
                let error = format!("could not compile a shader, {}", gl.get_shader_info_log(shader));
                shaders.into_iter().chain([shader]).for_each(|shader| gl.delete_shader(shader));
                gl.delete_program(program);
                return Err(error);
            }
            gl.attach_shader(program, shader);
            shaders.push(shader);
        }
        gl.link_program(program);
        for shader in shaders {
            gl.detach_shader(program, shader);
            gl.delete_shader(shader);
        }
        if !gl.get_program_link_status(program) {
            let error = format!("could not link a program, {}", gl.get_program_info_log(program));
            gl.delete_program(program);
            return Err(error);
        }
        Ok(program)
    }
}

pub(super) const PIPELINE_NAMES: [&str; 8] = ["glProgramParameteri", "glGenProgramPipelines", "glDeleteProgramPipelines", "glUseProgramStages", "glBindProgramPipeline", "glValidateProgramPipeline", "glGetProgramPipelineiv", "glGetProgramPipelineInfoLog"];
pub(super) static PIPELINE_FNS: [std::sync::atomic::AtomicUsize; 8] = [const { std::sync::atomic::AtomicUsize::new(0) }; 8];
pub(super) const PIPELINE_NEEDED: usize = 5;

pub(super) fn pipeline_fn(index: usize) -> usize {
    PIPELINE_FNS[index].load(std::sync::atomic::Ordering::Relaxed)
}

pub(super) fn separable() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let asked = crate::switch("ZAKURO_SEPARABLE_SHADERS", "shader stages built apart and put together when drawn");
        let loaded = (0..PIPELINE_NEEDED).all(|index| pipeline_fn(index) != 0);
        if asked && !loaded {
            log::warn!("the driver has no program pipelines, shader stages stay linked together");
        }
        asked && loaded
    })
}

pub(super) const PROGRAM_SEPARABLE: u32 = 0x8258;
pub(super) const VERTEX_SHADER_BIT: u32 = 0x1;
pub(super) const FRAGMENT_SHADER_BIT: u32 = 0x2;

pub(super) type StagePrograms = rustc_hash::FxHashMap<(usize, u32, u64), glow::Program>;
pub(super) type Separate = rustc_hash::FxHashMap<(usize, glow::Program), (glow::Program, glow::Program)>;

pub(super) static STAGE_PROGRAMS: std::sync::Mutex<Option<StagePrograms>> = std::sync::Mutex::new(None);

pub(super) static SEPARATE: std::sync::Mutex<Option<Separate>> = std::sync::Mutex::new(None);

pub(super) static RENDERER_NAME: std::sync::OnceLock<String> = std::sync::OnceLock::new();

thread_local! {
    pub(super) static SHARE_GROUP: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(super) static PIPELINES: std::cell::RefCell<rustc_hash::FxHashMap<glow::Program, u32>> = std::cell::RefCell::new(Default::default());
}

pub(super) fn stage_program(gl: &glow::Context, stage: u32, source: &str) -> Result<glow::Program, String> {
    let key = (SHARE_GROUP.get(), stage, fnv(&[source]));
    if let Some(&found) = STAGE_PROGRAMS.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).get_or_insert_with(Default::default).get(&key) {
        return Ok(found);
    }
    let _compiling = compiler_lock();
    let _watched = Watched;
    let started = std::time::Instant::now();
    let cached = RENDERER_NAME.get().and_then(|name| program_cache_path(name, if stage == glow::VERTEX_SHADER { "separable vertex" } else { "separable fragment" }, source));
    let program = unsafe {
        let program = gl.create_program()?;
        let parameter: extern "system" fn(u32, u32, i32) = std::mem::transmute(pipeline_fn(0));
        parameter(program.0.get(), PROGRAM_SEPARABLE, 1);
        let loaded = cached.as_deref().and_then(saved_program).is_some_and(|bytes| {
            let format = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
            gl.program_binary(program, &glow::ProgramBinary { buffer: bytes[4..].to_vec(), format });
            gl.get_program_link_status(program)
        });
        if !loaded {
            let (shader, kept) = match compiled_shader(stage, source) {
                Some(shader) => (shader, true),
                None => {
                    let shader = gl.create_shader(stage)?;
                    gl.shader_source(shader, source);
                    at_compiler([source, ""]);
                    gl.compile_shader(shader);
                    (shader, false)
                }
            };
            if !kept && !gl.get_shader_compile_status(shader) {
                let error = format!("could not compile a shader, {}", gl.get_shader_info_log(shader));
                gl.delete_shader(shader);
                gl.delete_program(program);
                return Err(error);
            }
            gl.attach_shader(program, shader);
            gl.program_binary_retrievable_hint(program, true);
            at_compiler([source, ""]);
            gl.link_program(program);
            gl.detach_shader(program, shader);
            if !kept {
                keep_shader(gl, stage, source, shader);
            }
            if !gl.get_program_link_status(program) {
                let error = format!("could not link a shader stage, {}", gl.get_program_info_log(program));
                gl.delete_program(program);
                return Err(error);
            }
            if let (Some(path), Some(binary)) = (cached.as_deref(), gl.get_program_binary(program)) {
                let mut bytes = binary.format.to_le_bytes().to_vec();
                bytes.extend_from_slice(&binary.buffer);
                let _ = path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| std::fs::write(path, bytes));
            }
        }
        if stage == glow::FRAGMENT_SHADER {
            for unit in 0..3 {
                if let Some(location) = gl.get_uniform_location(program, &format!("texture{unit}")) {
                    gl.program_uniform_1_i32(program, Some(&location), unit);
                }
            }
        }
        let took = started.elapsed();
        if !loaded && took >= std::time::Duration::from_millis(100) {
            log::info!("a slow {} stage: {:.0} ms, {} lines", if stage == glow::VERTEX_SHADER { "vertex" } else { "fragment" }, took.as_secs_f64() * 1000.0, source.lines().count());
        }
        program
    };
    let mut stages = STAGE_PROGRAMS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let stages = stages.get_or_insert_with(Default::default);
    if let Some(&found) = stages.get(&key) {
        unsafe { gl.delete_program(program) };
        return Ok(found);
    }
    stages.insert(key, program);
    Ok(program)
}

pub(super) fn build_separable(gl: &glow::Context, vertex: &str, fragment: &str) -> Result<glow::Program, String> {
    let vertex = if fragment.contains("precision mediump float;") {
        vertex.replace("out vec4 out_color;", "out mediump vec4 out_color;").replace("out vec4 out_quaternion;", "out mediump vec4 out_quaternion;")
    } else {
        vertex.to_owned()
    };
    let keys = [(SHARE_GROUP.get(), glow::VERTEX_SHADER, fnv(&[vertex.as_str()])), (SHARE_GROUP.get(), glow::FRAGMENT_SHADER, fnv(&[fragment]))];
    for _ in 0..3 {
        let stages = (stage_program(gl, glow::VERTEX_SHADER, &vertex)?, stage_program(gl, glow::FRAGMENT_SHADER, fragment)?);
        let kept = STAGE_PROGRAMS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if kept.as_ref().is_some_and(|kept| kept.get(&keys[0]) == Some(&stages.0) && kept.get(&keys[1]) == Some(&stages.1)) {
            let token = unsafe { gl.create_program()? };
            SEPARATE.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).get_or_insert_with(Default::default).insert((SHARE_GROUP.get(), token), stages);
            return Ok(token);
        }
    }
    Err("a shader stage kept being let go while its program was put together".to_owned())
}

pub(super) fn bind_program(gl: &glow::Context, program: glow::Program) {
    let stages = if separable() { SEPARATE.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).as_ref().and_then(|separate| separate.get(&(SHARE_GROUP.get(), program)).copied()) } else { None };
    unsafe {
        let Some((vertex, fragment)) = stages else {
            gl.use_program(Some(program));
            return;
        };
        let pipeline = PIPELINES.with(|pipelines| {
            *pipelines.borrow_mut().entry(program).or_insert_with(|| {
                let generate: extern "system" fn(i32, *mut u32) = std::mem::transmute(pipeline_fn(1));
                let stages_of: extern "system" fn(u32, u32, u32) = std::mem::transmute(pipeline_fn(3));
                let mut pipeline = 0u32;
                generate(1, &mut pipeline);
                stages_of(pipeline, VERTEX_SHADER_BIT, vertex.0.get());
                stages_of(pipeline, FRAGMENT_SHADER_BIT, fragment.0.get());
                pipeline
            })
        });
        let bind: extern "system" fn(u32) = std::mem::transmute(pipeline_fn(4));
        gl.use_program(None);
        bind(pipeline);
    }
}

pub(super) fn delete_program(gl: &glow::Context, program: glow::Program) {
    #[cfg(feature = "vulkan")]
    if super::vulkan() {
        return super::vk(|vk| vk.delete_program(program));
    }
    let group = SHARE_GROUP.get();
    let mut gone = Vec::new();
    let separate = {
        let mut stages = STAGE_PROGRAMS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut separate = SEPARATE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let removed = separate.as_mut().and_then(|separate| separate.remove(&(group, program)));
        if let (Some((vertex, fragment)), Some(stages)) = (removed, stages.as_mut()) {
            for stage in [vertex, fragment] {
                let used = separate.as_ref().is_some_and(|separate| separate.iter().any(|(&(at, _), &(v, f))| at == group && (v == stage || f == stage)));
                let before = stages.len();
                stages.retain(|&(at, _, _), &mut kept| used || at != group || kept != stage);
                if stages.len() < before {
                    gone.push(stage);
                }
            }
        }
        removed.is_some()
    };
    unsafe {
        if separate {
            if let Some(pipeline) = PIPELINES.with(|pipelines| pipelines.borrow_mut().remove(&program)) {
                let delete: extern "system" fn(i32, *const u32) = std::mem::transmute(pipeline_fn(2));
                delete(1, &pipeline);
            }
        }
        gl.delete_program(program);
        for stage in gone {
            gl.delete_program(stage);
        }
    }
}

pub(super) fn count_build(vertex: &str, fragment: &str, waited: std::time::Duration, stages: [std::time::Duration; 3]) {
    struct Counts {
        built: u32,
        waited: std::time::Duration,
        stages: [std::time::Duration; 3],
        slowest: std::time::Duration,
        seen: [rustc_hash::FxHashSet<u64>; 2],
        repeated: [u32; 2],
    }
    static COUNTS: std::sync::Mutex<Option<Counts>> = std::sync::Mutex::new(None);
    let mut counts = COUNTS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let counts = counts.get_or_insert_with(|| Counts {
        built: 0,
        waited: std::time::Duration::ZERO,
        stages: [std::time::Duration::ZERO; 3],
        slowest: std::time::Duration::ZERO,
        seen: Default::default(),
        repeated: [0; 2],
    });
    counts.built += 1;
    counts.waited += waited;
    for (total, stage) in counts.stages.iter_mut().zip(stages) {
        *total += stage;
    }
    counts.slowest = counts.slowest.max(stages[1] + stages[2]);
    static SLOW_LOGGED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    if stages[1] + stages[2] >= std::time::Duration::from_millis(100) && SLOW_LOGGED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 20 {
        let form = if vertex.contains("switch (pc)") { "a dispatch loop" } else if vertex.contains("void run()") { "translated" } else { "the generic one" };
        log::info!(
            "a slow program: {:.0} ms compiling, {:.0} ms linking; its vertex shader {} lines, {form}, its fragment shader {} lines{}",
            stages[1].as_secs_f64() * 1000.0,
            stages[2].as_secs_f64() * 1000.0,
            vertex.lines().count(),
            fragment.lines().count(),
            if fragment.contains("const uint DYNAMIC = 1u;") { ", a generic stand-in" } else { "" }
        );
    }
    for (index, source) in [vertex, fragment].into_iter().enumerate() {
        if !counts.seen[index].insert(fnv(&[source])) {
            counts.repeated[index] += 1;
        }
    }
    if counts.built.is_multiple_of(10) {
        let ms = |d: std::time::Duration| d.as_secs_f64() * 1000.0 / counts.built as f64;
        log::info!(
            "programs compiled: {}, on average {:.1} ms before compiling (the lock and looking for a saved copy), {:.1} ms until the vertex shader compiled, {:.1} ms until both had, {:.1} ms linking, slowest {:.0} ms; vertex shaders compiled before {} of {}, fragment shaders {}",
            counts.built,
            ms(counts.waited),
            ms(counts.stages[0]),
            ms(counts.stages[1]),
            ms(counts.stages[2]),
            counts.slowest.as_secs_f64() * 1000.0,
            counts.repeated[0],
            counts.built,
            counts.repeated[1]
        );
    }
}

pub(super) const KEPT_SHADERS: usize = 512;

pub(super) fn low_ram() -> bool {
    static LOW: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *LOW.get_or_init(|| match std::env::var("ZAKURO_LOW_RAM").as_deref() {
        Ok("0") => false,
        Ok(_) => true,
        Err(_) => RENDERER.get().is_some_and(|renderer| renderer.contains("Panfrost")) && super::memory_total_mib().is_some_and(|mib| mib < 2048),
    })
}

pub(super) fn trim_heap() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    if low_ram() {
        unsafe { libc::malloc_trim(0) };
    }
}

thread_local! {
    pub(super) static SHADERS: std::cell::RefCell<rustc_hash::FxHashMap<(u32, u64), glow::Shader>> = std::cell::RefCell::new(Default::default());
}

pub(super) fn compiled_shader(stage: u32, source: &str) -> Option<glow::Shader> {
    static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *OFF.get_or_init(|| crate::switch("ZAKURO_NO_SHADER_REUSE", "every program compiles both its stages")) {
        return None;
    }
    SHADERS.with(|shaders| shaders.borrow().get(&(stage, fnv(&[source]))).copied())
}

pub(super) fn keep_shader(gl: &glow::Context, stage: u32, source: &str, shader: glow::Shader) {
    unsafe {
        if !gl.get_shader_compile_status(shader) || std::env::var_os("ZAKURO_NO_SHADER_REUSE").is_some() {
            gl.delete_shader(shader);
            return;
        }
        SHADERS.with(|shaders| {
            let mut shaders = shaders.borrow_mut();
            if shaders.len() >= if low_ram() { 32 } else { KEPT_SHADERS } {
                for (_, old) in shaders.drain() {
                    gl.delete_shader(old);
                }
            }
            if let Some(old) = shaders.insert((stage, fnv(&[source])), shader) {
                gl.delete_shader(old);
            }
        });
    }
}

pub(super) type ProgramKey = ([u32; FRAGMENT_CONSTANTS], bool, Vec<u32>, u64);

pub(super) static BUILD_MICROS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub(super) fn build_program(gl: &glow::Context, vertex: &str, fragment: &str, cached: Option<&std::path::Path>) -> Result<glow::Program, String> {
    let started = std::time::Instant::now();
    struct Timed(std::time::Instant);
    impl Drop for Timed {
        fn drop(&mut self) {
            BUILD_MICROS.fetch_add(self.0.elapsed().as_micros() as u64, std::sync::atomic::Ordering::Relaxed);
        }
    }
    let _timed = Timed(started);
    if separable() {
        return build_separable(gl, vertex, fragment);
    }
    let refused = cached.map(|path| path.with_extension("refused"));
    if refused.as_deref().and_then(|path| std::fs::read_to_string(path).ok()).is_some_and(|why| !unexplained(&why)) {
        return Err(REFUSED.to_owned());
    }
    let _compiling = compiler_lock();
    let _watched = Watched;
    unsafe {
        let program = gl.create_program()?;
        let loaded = cached.and_then(saved_program).is_some_and(|bytes| {
            let format = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
            gl.program_binary(program, &glow::ProgramBinary { buffer: bytes[4..].to_vec(), format });
            gl.get_program_link_status(program)
        });
        let waited = started.elapsed();
        if !loaded {
            let mut stages = [std::time::Duration::ZERO; 3];
            let sources = [(glow::VERTEX_SHADER, vertex), (glow::FRAGMENT_SHADER, fragment)];
            let began = std::time::Instant::now();
            let mut shaders = Vec::with_capacity(2);
            for (stage, source) in sources {
                shaders.push(match compiled_shader(stage, source) {
                    Some(shader) => (shader, true),
                    None => {
                        let shader = gl.create_shader(stage)?;
                        gl.shader_source(shader, source);
                        at_compiler([source, ""]);
                        gl.compile_shader(shader);
                        (shader, false)
                    }
                });
            }
            for (index, &(shader, kept)) in shaders.iter().enumerate() {
                at_compiler([sources[index].1, ""]);
                if !kept && !gl.get_shader_compile_status(shader) {
                    let error = format!("could not compile a shader, {}", gl.get_shader_info_log(shader));
                    for &(shader, kept) in &shaders {
                        if !kept {
                            gl.delete_shader(shader);
                        }
                    }
                    gl.delete_program(program);
                    refuse(refused.as_deref(), &error);
                    return Err(error);
                }
                stages[index] = began.elapsed();
            }
            for &(shader, _) in &shaders {
                gl.attach_shader(program, shader);
            }
            gl.program_binary_retrievable_hint(program, true);
            at_compiler([vertex, fragment]);
            let began = std::time::Instant::now();
            gl.link_program(program);
            for (&(shader, kept), (stage, source)) in shaders.iter().zip(sources) {
                gl.detach_shader(program, shader);
                if !kept {
                    keep_shader(gl, stage, source, shader);
                }
            }
            let linked = gl.get_program_link_status(program);
            stages[2] = began.elapsed();
            count_build(vertex, fragment, waited, stages);
            if !linked {
                let error = format!("could not link a program, {}", gl.get_program_info_log(program));
                gl.delete_program(program);
                // driver bug: Adreno 735 fails links in bursts with no reason; retry once with new stages
                if unexplained(&error) && (cached.is_some() || shaders.iter().any(|&(_, kept)| kept)) {
                    SHADERS.with(|kept| {
                        for (stage, source) in sources {
                            if let Some(shader) = kept.borrow_mut().remove(&(stage, fnv(&[source]))) {
                                gl.delete_shader(shader);
                            }
                        }
                    });
                    drop(_compiling);
                    let again = build_program(gl, vertex, fragment, None);
                    log::warn!("a program the driver turned down with no reason, from fresh stages: {}, on {}", if again.is_ok() { "linked" } else { "turned down again" }, std::thread::current().name().unwrap_or("?"));
                    if again.is_err() && !RENDERER.get().is_some_and(|renderer| renderer.contains("Mali")) {
                        refuse(refused.as_deref(), "could not link a program, turned down twice with no reason");
                        if crate::raster::first_time("turned down twice") {
                            log::warn!("the first program turned down twice:\n{vertex}\n{fragment}");
                        }
                    }
                    return again;
                }
                refuse(refused.as_deref(), &error);
                return Err(error);
            }
            if let (Some(path), Some(binary)) = (cached, gl.get_program_binary(program)) {
                let mut bytes = binary.format.to_le_bytes().to_vec();
                bytes.extend_from_slice(&binary.buffer);
                let _ = path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| std::fs::write(path, bytes));
            }
        }
        gl.use_program(Some(program));
        for unit in 0..3 {
            if let Some(location) = gl.get_uniform_location(program, &format!("texture{unit}")) {
                gl.uniform_1_i32(Some(&location), unit);
            }
        }
        log::debug!("program {} in {:.1} ms", if loaded { "loaded" } else { "compiled" }, started.elapsed().as_secs_f64() * 1000.0);
        Ok(program)
    }
}

fn refuse(path: Option<&std::path::Path>, error: &str) {
    if let Some(path) = path.filter(|_| !error.to_lowercase().contains("memory") && !unexplained(error)) {
        let _ = path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| std::fs::write(path, error));
    }
}

fn unexplained(error: &str) -> bool {
    error.split_once(", ").is_some_and(|(_, why)| why.trim().is_empty())
}

pub(super) struct Compile {
    pub(super) key: ProgramKey,
    pub(super) vertex: String,
    pub(super) fragment: String,
    pub(super) cached: Option<std::path::PathBuf>,
    pub(super) preload: bool,
    pub(super) saved: bool,
    pub(super) load: bool,
}

fn rank(job: &Compile) -> u8 {
    u8::from(job.preload) + u8::from(job.preload && job.load)
}

pub(super) struct Queue {
    pub(super) jobs: std::sync::Mutex<(std::collections::VecDeque<Compile>, std::collections::VecDeque<Compile>, bool)>,
    pub(super) ready: std::sync::Condvar,
    playing: std::sync::atomic::AtomicBool,
    forced_in_play: Option<usize>,
    cores: usize,
}

impl Queue {
    pub(super) fn new() -> Queue {
        let forced_in_play = std::env::var("ZAKURO_PLAY_COMPILERS").ok().and_then(|value| value.parse().ok());
        let cores = std::thread::available_parallelism().map_or(1, |cores| cores.get());
        Queue { jobs: std::sync::Mutex::new((Default::default(), Default::default(), false)), ready: std::sync::Condvar::new(), playing: Default::default(), forced_in_play, cores }
    }

    fn may_take(&self, compiler: usize, closed: bool) -> bool {
        let few = FEW_IN_PLAY.load(std::sync::atomic::Ordering::Relaxed);
        closed || compiler < most_in_play(self.forced_in_play, few, self.cores) || !self.playing.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub(super) fn send(&self, job: Compile) -> Result<(), ()> {
        let mut jobs = self.jobs.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if jobs.2 {
            return Err(());
        }
        if job.key.0[29] != 0 {
            BUILDING_STAND_INS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        } else if !job.preload {
            self.playing.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        if job.key.0[29] != 0 && !crate::raster::stand_ins() {
            jobs.1.push_back(job);
        } else {
            let at = jobs.0.iter().position(|queued| rank(queued) > rank(&job)).unwrap_or(jobs.0.len());
            jobs.0.insert(at, job);
        }
        self.ready.notify_all();
        Ok(())
    }

    pub(super) fn bump(&self, key: &ProgramKey) {
        let mut guard = self.jobs.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let jobs = &mut *guard;
        let found = jobs.0.iter().position(|job| job.key == *key).and_then(|at| jobs.0.remove(at)).or_else(|| jobs.1.iter().position(|job| job.key == *key).and_then(|at| jobs.1.remove(at)));
        if let Some(mut job) = found {
            job.preload = false;
            jobs.0.push_front(job);
        }
    }

    #[cfg(test)]
    pub(super) fn take(&self) -> Option<Compile> {
        self.take_as(0)
    }

    fn take_as(&self, compiler: usize) -> Option<Compile> {
        let mut jobs = self.jobs.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        loop {
            if self.may_take(compiler, jobs.2) {
                if let Some(job) = jobs.0.pop_front().or_else(|| jobs.1.pop_front()) {
                    return Some(job);
                }
            }
            if jobs.2 {
                return None;
            }
            jobs = self.ready.wait(jobs).unwrap_or_else(|poisoned| poisoned.into_inner());
        }
    }

    pub(super) fn close(&self) {
        self.jobs.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).2 = true;
        self.ready.notify_all();
    }
}

pub(super) struct Jobs(std::sync::Arc<Queue>);

impl Jobs {
    pub(super) fn send(&self, job: Compile) -> Result<(), ()> {
        self.0.send(job)
    }

    pub(super) fn bump(&self, key: &ProgramKey) {
        self.0.bump(key);
    }
}

impl Drop for Jobs {
    fn drop(&mut self) {
        self.0.close();
    }
}

pub(super) struct Compiler {
    pub(super) jobs: Jobs,
    pub(super) thread: thread::JoinHandle<()>,
    pub(super) done: std::sync::mpsc::Receiver<(ProgramKey, Result<glow::Program, String>)>,
    pub(super) pending: rustc_hash::FxHashSet<ProgramKey>,
    pub(super) bumped: rustc_hash::FxHashSet<ProgramKey>,
    pub(super) failed: rustc_hash::FxHashMap<ProgramKey, String>,
}

impl Compiler {
    pub(super) fn start(egl: &'static Egl) -> Option<Compiler> {
        if crate::switch("ZAKURO_SYNC_SHADERS", "shaders compiled when a draw needs them") {
            return None;
        }
        let received = std::sync::Arc::new(Queue::new());
        let jobs = Jobs(received.clone());
        let (finished, done) = std::sync::mpsc::channel();
        let (ready, started) = std::sync::mpsc::channel();
        let mut threads = Vec::new();
        for index in 0..compilers() {
            let (received, finished, ready) = (received.clone(), finished.clone(), ready.clone());
            let spawned = thread::Builder::new()
                .name(if index == 0 { "gles-compiler".into() } else { format!("gles-compiler{index}") })
                .spawn(move || {
                    let Some(gl) = egl.shared_context() else {
                        let _ = ready.send(false);
                        return;
                    };
                    SHARE_GROUP.set(egl as *const Egl as usize);
                    unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, 10) };
                    if gl.supported_extensions().contains("GL_KHR_parallel_shader_compile") {
                        unsafe { gl.max_shader_compiler_threads(if low_ram() { 1 } else { u32::MAX }) };
                        log::info!("the driver compiles this thread's shaders in threads of its own");
                    }
                    let _ = ready.send(true);
                    while let Some(job) = received.take_as(index) {
                        let result = if job.saved && job.load {
                            Err(SAVED.to_owned())
                        } else if job.preload && !job.load && SKIP.load(std::sync::atomic::Ordering::Relaxed) {
                            Err(SKIPPED.to_owned())
                        } else {
                            let result = build_program(&gl, &job.vertex, &job.fragment, job.cached.as_deref());
                            unsafe { gl.finish() };
                            if result.is_ok() && !job.load {
                                count_compile_work(BUILT_IN_BACKGROUND, 1);
                            }
                            match result {
                                Ok(program) if job.saved && job.cached.as_deref().is_some_and(std::path::Path::exists) => {
                                    delete_program(&gl, program);
                                    Err(SAVED.to_owned())
                                }
                                result => result,
                            }
                        };
                        if !job.load {
                            trim_heap();
                            BUILDING.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
                        }
                        if job.key.0[29] != 0 {
                            BUILDING_STAND_INS.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
                        }
                        if finished.send((job.key, result)).is_err() {
                            break;
                        }
                    }
                });
            if let Ok(spawned) = spawned {
                threads.push(spawned);
            }
        }
        drop(ready);
        let mut any = false;
        for _ in 0..threads.len() {
            any |= started.recv().unwrap_or(false);
        }
        let thread = (!threads.is_empty()).then(|| threads.remove(0))?;
        any.then(|| Compiler { jobs, thread, done, pending: Default::default(), bumped: Default::default(), failed: Default::default() })
    }

    #[cfg(feature = "vulkan")]
    pub(super) fn translator() -> Option<Compiler> {
        if crate::switch("ZAKURO_SYNC_SHADERS", "shaders compiled when a draw needs them") {
            return None;
        }
        let received = std::sync::Arc::new(Queue::new());
        let jobs = Jobs(received.clone());
        let (finished, done) = std::sync::mpsc::channel();
        let mut threads = Vec::new();
        for index in 0..compilers() {
            let (received, finished) = (received.clone(), finished.clone());
            let spawned = thread::Builder::new().name(format!("vk-compiler{index}")).spawn(move || {
                unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, 10) };
                while let Some(job) = received.take_as(index) {
                    let result = if job.preload && SKIP.load(std::sync::atomic::Ordering::Relaxed) {
                        Err(SKIPPED.to_owned())
                    } else {
                        super::vk::translate(&job.vertex, &job.fragment).and_then(|()| Err(TRANSLATED.to_owned()))
                    };
                    BUILDING.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
                    if job.key.0[29] != 0 {
                        BUILDING_STAND_INS.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
                    }
                    if finished.send((job.key, result)).is_err() {
                        break;
                    }
                }
            });
            threads.extend(spawned.ok());
        }
        let thread = (!threads.is_empty()).then(|| threads.remove(0))?;
        Some(Compiler { jobs, thread, done, pending: Default::default(), bumped: Default::default(), failed: Default::default() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trim_lets_go_of_the_oldest() {
        let dir = std::env::temp_dir().join(format!("zakuro-trim-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for age in 0..8u64 {
            let path = dir.join(format!("{age}.bin"));
            std::fs::write(&path, [0; 100]).unwrap();
            let used = std::time::SystemTime::now() - std::time::Duration::from_secs(age * 30 * 24 * 3600);
            std::fs::File::options().append(true).open(&path).unwrap().set_modified(used).unwrap();
        }
        std::fs::write(dir.join("programs.txt"), [0; 5000]).unwrap();
        let left = || (0..8u64).filter(|age| dir.join(format!("{age}.bin")).exists()).collect::<Vec<_>>();
        trim(&dir, |_| 800);
        assert_eq!(left().len(), 8);
        assert_eq!(saved_program(&dir.join("7.bin")).unwrap().len(), 100);
        trim(&dir, |_| 400);
        assert_eq!(left(), [0, 1, 7]);
        assert!(dir.join("programs.txt").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn every_compiler_works_in_play_until_fewer_are_asked_for() {
        assert_eq!([4, 8].map(|cores| most_in_play(None, false, cores)), [4, 4]);
        assert_eq!([4, 8].map(|cores| most_in_play(None, true, cores)), [1, 2]);
        assert_eq!([false, true].map(|few| most_in_play(Some(3), few, 8)), [3, 3]);
    }

    #[test]
    fn extra_compilers_stop_taking_once_a_draw_asks_for_a_program() {
        let job = |stand_in: u32, preload| {
            let mut constants = [0; FRAGMENT_CONSTANTS];
            constants[29] = stand_in;
            Compile { key: (constants, false, Vec::new(), 0), vertex: String::new(), fragment: String::new(), cached: None, preload, saved: false, load: false }
        };
        let mut queue = Queue::new();
        queue.forced_in_play = Some(2);
        queue.send(job(0, true)).unwrap();
        queue.send(job(1, false)).unwrap();
        assert!(queue.may_take(3, false));
        assert!(queue.take_as(3).is_some());
        queue.send(job(0, false)).unwrap();
        assert!(queue.may_take(1, false));
        assert!(!queue.may_take(2, false));
        assert!(queue.take().is_some());
        std::thread::scope(|scope| {
            let extra = scope.spawn(|| std::iter::from_fn(|| queue.take_as(3)).count());
            std::thread::sleep(std::time::Duration::from_millis(50));
            assert!(!extra.is_finished());
            queue.close();
            assert!(extra.join().unwrap() > 0);
        });
    }
}
