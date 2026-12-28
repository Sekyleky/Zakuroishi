use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

const FLAGS: &[&str] = &["-O2", "-ffp-contract=off", "-fno-math-errno", "-w"];
const UNIX_FLAGS: &[&str] = &["-fPIC", "-fvisibility=hidden", "-fno-stack-protector"];

fn target() -> Option<String> {
    std::env::var("RECOMP_TARGET").ok().filter(|target| !target.is_empty())
}

fn for_windows() -> bool {
    target().map_or(cfg!(windows), |target| target.contains("windows"))
}

fn clang(compiler: &str) -> bool {
    compiler.contains("clang") || zig(compiler)
}

fn zig(compiler: &str) -> bool {
    Path::new(compiler).file_stem().is_some_and(|stem| stem == "zig")
}

pub fn program(tool: impl AsRef<std::ffi::OsStr>) -> Command {
    match std::env::var_os("RECOMP_LOADER").filter(|loader| !loader.is_empty()) {
        Some(loader) => {
            let mut command = Command::new(loader);
            command.arg(tool);
            command
        }
        None => Command::new(tool),
    }
}

fn compiler_command(compiler: &str) -> Command {
    let mut command = program(compiler);
    if zig(compiler) {
        command.args(["cc", "-fno-sanitize=all", "-g0"]);
    }
    if let Some(target) = target().filter(|_| clang(compiler)) {
        command.arg(format!("--target={target}"));
    }
    command
}

pub type Progress<'a> = &'a (dyn Fn(usize, usize) -> bool + Sync);

pub type Say<'a> = &'a (dyn Fn(String) + Sync);

fn runs(program: &str) -> bool {
    self::program(program).arg(if zig(program) { "version" } else { "--version" }).stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success())
}

fn tool(variable: &str, tools: &[&str]) -> String {
    std::env::var(variable)
        .ok()
        .filter(|name| !name.is_empty())
        .or_else(|| tools.iter().find(|tool| runs(tool)).map(|tool| tool.to_string()))
        .unwrap_or_else(|| tools[0].to_owned())
}

fn compiler() -> String {
    let compilers: &[&str] = if cfg!(windows) { &["gcc", "clang", "cc"] } else { &["cc", "gcc", "clang"] };
    tool("CC", compilers)
}

pub fn check() -> Result<(), String> {
    let compiler = compiler();
    if runs(&compiler) {
        return Ok(());
    }
    let suggestion = if cfg!(windows) {
        "install MinGW-w64's gcc, from MSYS2 or WinLibs, or LLVM's clang"
    } else {
        "install one such as gcc or clang"
    };
    Err(format!("there is no C compiler ({compiler}), {suggestion}, or name it in CC"))
}

pub fn compile(dir: &Path, sources: &[String], library: &Path, progress: Progress, say: Say) -> Result<(), String> {
    shared(&objects(dir, sources, progress, say)?, library)
}

fn compiler_kib(compiler: &str) -> usize {
    if clang(compiler) { 512 * 1024 } else { 1280 * 1024 }
}

pub static MOST_AT_ONCE: AtomicUsize = AtomicUsize::new(0);
pub static GAVE_WAY: AtomicUsize = AtomicUsize::new(0);

const SHORT_KIB: usize = 512 * 1024;

#[cfg(not(windows))]
fn available_kib() -> Option<usize> {
    std::fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|info| info.lines().find_map(|line| line.strip_prefix("MemAvailable:"))?.split_whitespace().next()?.parse().ok())
}

#[cfg(windows)]
fn available_kib() -> Option<usize> {
    #[repr(C)]
    struct MemoryStatus {
        length: u32,
        load: u32,
        total: u64,
        available: u64,
        rest: [u64; 5],
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GlobalMemoryStatusEx(status: *mut MemoryStatus) -> i32;
    }
    let mut status = MemoryStatus { length: std::mem::size_of::<MemoryStatus>() as u32, load: 0, total: 0, available: 0, rest: [0; 5] };
    (unsafe { GlobalMemoryStatusEx(&mut status) } != 0).then_some((status.available / 1024) as usize)
}

pub fn jobs() -> usize {
    if let Some(jobs) = std::env::var("RECOMP_JOBS").ok().and_then(|jobs| jobs.parse().ok()).filter(|&jobs: &usize| jobs > 0) {
        return jobs;
    }
    let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
    let per_file = compiler_kib(&compiler());
    available_kib().map_or(cores, |kib| cores.min((kib / per_file).max(1)))
}

fn base_command(compiler: &str, dir: &Path) -> Command {
    let extra = std::env::var("RECOMP_CFLAGS").unwrap_or_default();
    let mut command = compiler_command(compiler);
    command.args(FLAGS).args(if for_windows() { &[][..] } else { UNIX_FLAGS }).args(extra.split_whitespace()).arg("-I").arg(dir);
    if clang(compiler) && target().map_or(cfg!(target_arch = "aarch64"), |target| target.starts_with("aarch64")) {
        command.arg("-mno-outline-atomics");
    }
    command
}

fn steps(compiler: &str, dir: &Path, source: &str) -> Vec<Command> {
    let (path, object) = (dir.join(source), dir.join(source).with_extension("o"));
    let mut command = base_command(compiler, dir);
    if source.ends_with(".S") && std::env::var_os("RECOMP_LD").is_some_and(|ld| !ld.is_empty()) {
        let preprocessed = path.with_extension("pre.s");
        command.arg("-E").arg(&path).arg("-o").arg(&preprocessed);
        let mut assemble = base_command(compiler, dir);
        assemble.arg("-c").arg(&preprocessed).arg("-o").arg(&object);
        return vec![command, assemble];
    }
    command.arg("-c").arg(&path).arg("-o").arg(&object);
    vec![command]
}

pub fn plan(dir: &Path, sources: &[String], library: &Path) -> (Vec<Vec<Command>>, Command) {
    let compiler = compiler();
    let objects: Vec<PathBuf> = sources.iter().map(|source| dir.join(source).with_extension("o")).collect();
    (sources.iter().map(|source| steps(&compiler, dir, source)).collect(), link_command(&objects, library))
}

pub fn objects(dir: &Path, sources: &[String], progress: Progress, say: Say) -> Result<Vec<PathBuf>, String> {
    let compiler = compiler();
    let jobs = jobs();
    let per_file = compiler_kib(&compiler);
    MOST_AT_ONCE.store(0, Ordering::Relaxed);
    GAVE_WAY.store(0, Ordering::Relaxed);
    let queue = Mutex::new((sources.iter().collect::<VecDeque<_>>(), jobs, 0));
    let changed = Condvar::new();
    let done = AtomicUsize::new(0);
    let stopped = AtomicBool::new(false);
    let failures = Mutex::new(Vec::new());
    let started = Mutex::new(std::collections::BTreeSet::new());
    let next = AtomicUsize::new(0);
    let command = || base_command(&compiler, dir);
    let slowest = Mutex::new(Vec::<(Duration, String)>::new());
    let compile = |source: &String, mine: usize| -> Option<bool> {
        let began = Instant::now();
        let mut told = 0;
        let path = dir.join(source);
        let object = path.with_extension("o");
        let said = path.with_extension("err");
        let (mut success, mut stderr) = (false, Vec::new());
        for mut step in steps(&compiler, dir, source) {
            let Ok(mut child) = std::fs::File::create(&said).and_then(|file| step.stdout(Stdio::null()).stderr(file).spawn()) else { return Some(false) };
            success = loop {
                match child.try_wait() {
                    Ok(Some(status)) => break status.success(),
                    Ok(None) => {}
                    Err(_) => break false,
                }
                let newest = {
                    let started = started.lock().unwrap();
                    started.len() > 1 && started.last() == Some(&mine)
                };
                if newest && available_kib().is_some_and(|kib| kib < SHORT_KIB) {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = std::fs::remove_file(&said);
                    return None;
                }
                let minutes = began.elapsed().as_secs() / 60;
                if [5, 15, 30, 60].iter().any(|&at| minutes >= at && told < at) {
                    told = minutes;
                    say(format!("{source} still compiling after {minutes} min"));
                }
                std::thread::sleep(Duration::from_millis(50));
            };
            stderr = std::fs::read(&said).unwrap_or_default();
            if !success {
                break;
            }
        }
        let _ = std::fs::remove_file(&said);
        if success {
            slowest.lock().unwrap().push((began.elapsed(), source.clone()));
            return Some(true);
        }
        let errors = String::from_utf8_lossy(&stderr);
        let assembly = path.with_extension("far.s");
        let to_assembly: &[&str] = if path.extension().is_some_and(|extension| extension == "S") { &["-E", "-P"] } else { &["-S"] };
        if (errors.contains(OUT_OF_RANGE) || errors.contains(OUT_OF_RANGE_LLVM))
            && command().args(to_assembly).arg(&path).arg("-o").arg(&assembly).status().is_ok_and(|s| s.success())
            && assemble_far(&compiler, &assembly, &object)
        {
            return Some(true);
        }
        say(errors.trim_end().to_owned());
        Some(false)
    };
    let headers = headers(dir);
    let kept = AtomicUsize::new(0);
    let compiles = |source: &String, mine: usize| -> Option<bool> {
        let path = dir.join(source);
        let (object, made_from) = (path.with_extension("o"), path.with_extension("key"));
        let key = key(&steps(&compiler, dir, source), &path, headers);
        if key.is_some() && object.is_file() && std::fs::read_to_string(&made_from).ok() == key {
            kept.fetch_add(1, Ordering::Relaxed);
            return Some(true);
        }
        let _ = std::fs::remove_file(&made_from);
        let compiled = compile(source, mine);
        if let (Some(true), Some(key)) = (compiled, &key) {
            let _ = std::fs::write(&made_from, key);
        }
        compiled
    };
    std::thread::scope(|scope| {
        for _ in 0..jobs {
            scope.spawn(|| loop {
                let mut guard = queue.lock().unwrap();
                let source = loop {
                    let (left, limit, running) = &mut *guard;
                    if stopped.load(Ordering::Relaxed) || left.is_empty() && *running == 0 {
                        return;
                    }
                    if !left.is_empty() && *running < *limit && (*running == 0 || available_kib().is_none_or(|kib| kib >= per_file)) {
                        *running += 1;
                        MOST_AT_ONCE.fetch_max(*running, Ordering::Relaxed);
                        break left.pop_front().unwrap();
                    }
                    guard = changed.wait_timeout(guard, Duration::from_millis(250)).unwrap().0;
                };
                drop(guard);
                let mine = next.fetch_add(1, Ordering::Relaxed);
                started.lock().unwrap().insert(mine);
                let compiled = compiles(source, mine);
                started.lock().unwrap().remove(&mine);
                let mut guard = queue.lock().unwrap();
                let (left, limit, running) = &mut *guard;
                if compiled.is_none() {
                    GAVE_WAY.fetch_add(1, Ordering::Relaxed);
                    *limit = (*running - 1).clamp(1, *limit);
                    left.push_back(source);
                    say(format!("{source} gave way, memory ran short: it goes again, {limit} at a time from here"));
                } else if compiled == Some(false) && *running > 1 {
                    GAVE_WAY.fetch_add(1, Ordering::Relaxed);
                    *limit = (*running - 1).min(*limit);
                    left.push_back(source);
                    say(format!("{source} failed beside others, most likely out of memory: it goes again, {limit} at a time from here"));
                } else {
                    let compiled = compiled == Some(true);
                    if !compiled {
                        failures.lock().unwrap().push(source.clone());
                    } else if *limit < jobs && available_kib().is_some_and(|kib| kib >= 2 * per_file) {
                        *limit += 1;
                        say(format!("memory has room again: {limit} at a time from here"));
                    }
                    if !progress(done.fetch_add(1, Ordering::Relaxed) + 1, sources.len()) {
                        stopped.store(true, Ordering::Relaxed);
                    }
                }
                *running -= 1;
                drop(guard);
                changed.notify_all();
            });
        }
    });
    if stopped.into_inner() {
        return Err("stopped".to_owned());
    }
    let mut slowest = slowest.into_inner().unwrap();
    slowest.sort_unstable_by(|a, b| b.0.cmp(&a.0));
    let slowest: Vec<String> = slowest.iter().take(3).filter(|(took, _)| took.as_secs() >= 60).map(|(took, source)| format!("{source} {} s", took.as_secs())).collect();
    let kept = kept.into_inner();
    if kept > 0 {
        say(format!("{kept} of {} files kept from a build cut short", sources.len()));
    }
    if !slowest.is_empty() {
        say(format!("slowest to compile: {}", slowest.join(", ")));
    }
    let failures = failures.into_inner().unwrap();
    if !failures.is_empty() {
        return Err(format!("{} failed to compile, {}", failures.len(), failures.join(" ")));
    }
    Ok(sources.iter().map(|source| dir.join(source).with_extension("o")).collect())
}

fn key(steps: &[Command], source: &Path, headers: u64) -> Option<String> {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::hash::DefaultHasher::new();
    steps.iter().for_each(|step| format!("{step:?}").hash(&mut hasher));
    std::fs::read(source).ok()?.hash(&mut hasher);
    headers.hash(&mut hasher);
    Some(format!("{:016x}\n", hasher.finish()))
}

fn headers(dir: &Path) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut found: Vec<PathBuf> = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|entry| entry.path()).filter(|path| path.extension().is_some_and(|extension| extension == "h")).collect();
    found.sort();
    let mut hasher = std::hash::DefaultHasher::new();
    for header in found {
        (header.file_name(), std::fs::read(&header).ok()).hash(&mut hasher);
    }
    hasher.finish()
}

const OUT_OF_RANGE: &str = "conditional branch out of range";
const OUT_OF_RANGE_LLVM: &str = "fixup value out of range";

fn far(line: &str, over: &str) -> Option<String> {
    const OPPOSITES: [(&str, &str); 10] =
        [("eq", "ne"), ("cs", "cc"), ("hs", "lo"), ("mi", "pl"), ("vs", "vc"), ("hi", "ls"), ("ge", "lt"), ("gt", "le"), ("cbz", "cbnz"), ("tbz", "tbnz")];
    let opposite = |op: &str| OPPOSITES.iter().find_map(|&(a, b)| (op == a).then_some(b).or((op == b).then_some(a)));
    let (op, operands) = line.trim().split_once(char::is_whitespace)?;
    let (kept, target) = operands.trim().rsplit_once(',').map_or(("", operands.trim()), |(kept, target)| (kept, target.trim()));
    let op = match opposite(op) {
        Some(other) => other.to_owned(),
        None => format!("b.{}", opposite(op.strip_prefix("b.").or(op.strip_prefix('b'))?)?),
    };
    let kept = if kept.is_empty() { String::new() } else { format!("{kept}, ") };
    Some(format!("\t{op}\t{kept}{over}\n\tb\t{target}\n{over}:"))
}

fn assemble_far(compiler: &str, assembly: &Path, object: &Path) -> bool {
    for round in 0..8 {
        let Ok(output) = compiler_command(compiler).arg("-c").arg(assembly).arg("-o").arg(object).output() else {
            return false;
        };
        if output.status.success() {
            return true;
        }
        if !far_branches(assembly, &assembly.display().to_string(), &String::from_utf8_lossy(&output.stderr), round) {
            return false;
        }
    }
    false
}

fn unexited(line: &str) -> &str {
    line.strip_prefix('(').and_then(|rest| rest.split_once("): ")).map_or(line, |(_, rest)| rest)
}

pub fn far_branches(assembly: &Path, named: &str, errors: &str, round: usize) -> bool {
    let prefix = format!("{named}:");
    let far_lines: std::collections::BTreeSet<usize> = errors
        .lines()
        .filter(|line| line.ends_with(OUT_OF_RANGE) || line.ends_with(OUT_OF_RANGE_LLVM))
        .filter_map(|line| unexited(line).strip_prefix(&prefix)?.split(':').next()?.parse().ok())
        .collect();
    let Ok(text) = std::fs::read_to_string(assembly) else {
        return false;
    };
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    for (i, number) in far_lines.iter().enumerate() {
        match lines.get(number - 1).and_then(|line| far(line, &format!(".Lpn_far{round}_{i}"))) {
            Some(replaced) => lines[number - 1] = replaced,
            None => return false,
        }
    }
    !far_lines.is_empty() && std::fs::write(assembly, lines.join("\n") + "\n").is_ok()
}

pub fn shared(objects: &[PathBuf], library: &Path) -> Result<(), String> {
    let mut command = link_command(objects, library);
    let first = command.output();
    if first.as_ref().is_ok_and(|output| output.status.success()) {
        return Ok(());
    }
    if !for_windows() && std::env::var_os("RECOMP_LD").is_none() && compiler().contains("gcc") && command.arg("-fuse-ld=gold").status().is_ok_and(|status| status.success()) {
        return Ok(());
    }
    match first {
        Ok(output) => {
            let said = String::from_utf8_lossy(&output.stderr);
            let said = said.trim();
            let from = (said.len().saturating_sub(4000)..=said.len()).find(|&at| said.is_char_boundary(at)).unwrap_or(0);
            Err(format!("linking failed, {}", &said[from..]))
        }
        Err(error) => Err(format!("could not run the linker, {error}")),
    }
}

fn link_command(objects: &[PathBuf], library: &Path) -> Command {
    let objects = &linker_objects(objects, library);
    if let Some(ld) = std::env::var_os("RECOMP_LD").filter(|ld| !ld.is_empty()) {
        let mut command = program(ld);
        command.args(["-shared", "--strip-all", "--eh-frame-hdr", "--no-undefined", "-o"]).arg(library).args(objects);
        return command;
    }
    let compiler = compiler();
    let (windows, clang) = (for_windows(), clang(&compiler));
    let mut command = compiler_command(&compiler);
    if clang {
        command.arg("-fuse-ld=lld");
    }
    if windows && compiler.contains("gcc") {
        command.arg("-static-libgcc");
    }
    if !windows {
        command.arg("-Wl,-s").arg("-nostdlib");
    }
    if compiler.contains("aarch64") || target().is_some_and(|target| target.contains("aarch64")) {
        command.arg("-Wl,--no-undefined");
        command.arg("-Wl,-z,max-page-size=16384");
    }
    command.arg("-shared").arg("-o").arg(library).args(objects);
    if !windows && compiler.contains("gcc") {
        command.arg("-lgcc");
    }
    command
}

fn linker_objects(objects: &[PathBuf], library: &Path) -> Vec<std::ffi::OsString> {
    let length: usize = objects.iter().map(|object| object.as_os_str().len() + 1).sum();
    let list = library.with_extension("objects");
    let quoted = |object: &PathBuf| format!("\"{}\"\n", object.to_string_lossy().replace('\\', if cfg!(windows) { "/" } else { "\\\\" }).replace('"', "\\\""));
    if length > 30_000 && std::fs::write(&list, objects.iter().map(quoted).collect::<String>()).is_ok() {
        let mut at = std::ffi::OsString::from("@");
        at.push(&list);
        return vec![at];
    }
    objects.iter().map(|object| object.clone().into_os_string()).collect()
}

pub fn archive(objects: &[PathBuf], library: &Path) -> Result<(), String> {
    if library.exists() {
        std::fs::remove_file(library).map_err(|e| format!("could not replace {}, {e}", library.display()))?;
    }
    let ar = tool("AR", &["ar", "llvm-ar"]);
    let status = program(&ar).arg("rcs").arg(library).args(objects).status();
    match status {
        Ok(status) if status.success() => Ok(()),
        _ => Err("archiving failed".to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn objects_made_before_are_kept_until_a_header_changes() {
        let dir = std::env::temp_dir().join(format!("pn-compile-kept-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.h"), "#define A 1\n").unwrap();
        std::fs::write(dir.join("x.c"), "#include \"a.h\"\nint x(void) { return A; }\n").unwrap();
        let said = Mutex::new(Vec::new());
        let kept = || {
            said.lock().unwrap().clear();
            objects(&dir, &["x.c".to_owned()], &|_, _| true, &|text| said.lock().unwrap().push(text)).unwrap();
            said.lock().unwrap().iter().any(|text| text.starts_with("1 of 1 files kept"))
        };
        assert!(!kept());
        assert!(kept());
        std::fs::write(dir.join("a.h"), "#define A 2\n").unwrap();
        assert!(!kept());
        assert!(kept());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_branch_out_of_reach_goes_over_a_plain_one() {
        assert_eq!(far("\tbne\t.L5", ".Lo").unwrap(), "\tb.eq\t.Lo\n\tb\t.L5\n.Lo:");
        assert_eq!(far("\tb.ls .L5", ".Lo").unwrap(), "\tb.hi\t.Lo\n\tb\t.L5\n.Lo:");
        assert_eq!(far("\tcbz\tw0, .L7", ".Lo").unwrap(), "\tcbnz\tw0, .Lo\n\tb\t.L7\n.Lo:");
        assert_eq!(far("\ttbnz\tx3, 31, .L9", ".Lo").unwrap(), "\ttbz\tx3, 31, .Lo\n\tb\t.L9\n.Lo:");
        assert!(far("\tb\t.L5", ".Lo").is_none());
        assert!(far("\tbl\tf", ".Lo").is_none());
    }

    #[test]
    fn the_assemblers_errors_name_the_branches_to_move() {
        let assembly = std::env::temp_dir().join(format!("far-errors-{}.s", std::process::id()));
        std::fs::write(&assembly, "f:\n\tcbz\tw1, .L1\n\tret\n").unwrap();
        assert!(!far_branches(&assembly, "0.s", "0.s:2:2: error: unknown directive", 0));
        assert!(far_branches(&assembly, "0.s", "0.s:2:2: error: fixup value out of range\n  cbz w1, .L1", 0));
        assert_eq!(std::fs::read_to_string(&assembly).unwrap(), "f:\n\tcbnz\tw1, .Lpn_far0_0\n\tb\t.L1\n.Lpn_far0_0:\n\tret\n");
        std::fs::remove_file(assembly).unwrap();
        let exited = std::env::temp_dir().join(format!("far-exited-{}.s", std::process::id()));
        std::fs::write(&exited, "a:\n\tcbz\tw1, .L1\n").unwrap();
        assert!(far_branches(&exited, "0.s", "(1): 0.s:2:2: error: fixup value out of range\n  cbz w1, .L1", 0));
        std::fs::remove_file(exited).unwrap();
    }

    #[test]
    #[ignore = "needs aarch64-linux-gnu-gcc, run with --ignored"]
    fn branches_past_reach_assemble() {
        let dir = std::env::temp_dir().join(format!("far-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let assembly = dir.join("far.s");
        std::fs::write(&assembly, "\t.text\nf:\n\ttbz\tx0, 3, .L1\n\tcbz\tw1, .L1\n\tbeq\t.L1\n\t.space 2000000\n.L1:\n\tret\n").unwrap();
        assert!(assemble_far("aarch64-linux-gnu-gcc", &assembly, &dir.join("far.o")));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    #[ignore = "needs aarch64-linux-gnu-gcc, run with --ignored"]
    fn an_assembly_file_with_a_branch_past_reach_still_compiles() {
        let dir = std::env::temp_dir().join(format!("far-asm-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a64_000.S"), "\t.text\n\t.globl f\nf:\n\tcbz w0, 1f\n\t.space 2000000\n1:\n\tret\n").unwrap();
        if std::env::var("CC").is_err() {
            std::env::set_var("CC", "aarch64-linux-gnu-gcc");
        }
        assert!(objects(&dir, &["a64_000.S".to_owned()], &|_, _| true, &|_| {}).is_ok());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    #[ignore = "needs aarch64-linux-gnu-gcc, run with --ignored"]
    fn a_file_gcc_misjudges_still_compiles() {
        let dir = std::env::temp_dir().join(format!("misjudged-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let source = "int g(int);\nint f(int x, int y) {\n    while (y) {\n        if (x & 8) break;\n        if (x > y) goto out;\n        if (!x) goto out;\n        __asm__ volatile(\".space 2000000\");\n        y = g(y);\n    }\n    return y;\nout:\n    return g(x);\n}\n";
        std::fs::write(dir.join("far.c"), source).unwrap();
        if std::env::var("CC").is_err() {
            std::env::set_var("CC", "aarch64-linux-gnu-gcc");
        }
        assert!(objects(&dir, &["far.c".to_owned()], &|_, _| true, &|_| {}).is_ok());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
