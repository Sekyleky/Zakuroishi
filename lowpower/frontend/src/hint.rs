use std::ffi::c_void;
use std::time::Duration;

pub struct Hint {
    session: *mut c_void,
    report: unsafe extern "C" fn(*mut c_void, i64) -> i32,
    aim: Option<unsafe extern "C" fn(*mut c_void, i64) -> i32>,
}

impl Hint {
    pub fn new(frame: Duration) -> Option<Hint> {
        if !cfg!(target_os = "android") {
            return None;
        }
        unsafe {
            let library = libc::dlopen(c"libandroid.so".as_ptr(), libc::RTLD_NOW);
            if library.is_null() {
                return None;
            }
            let find = |name: &std::ffi::CStr| libc::dlsym(library, name.as_ptr());
            let (manager, create, report) =
                (find(c"APerformanceHint_getManager"), find(c"APerformanceHint_createSession"), find(c"APerformanceHint_reportActualWorkDuration"));
            if manager.is_null() || create.is_null() || report.is_null() {
                return None;
            }
            let manager = std::mem::transmute::<*mut c_void, unsafe extern "C" fn() -> *mut c_void>(manager)();
            let create = std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut c_void, *const i32, usize, i64) -> *mut c_void>(create);
            if manager.is_null() {
                return None;
            }
            let mut threads = vec![libc::gettid()];
            if zakuro_core::cores::allowed() {
                threads.extend(zakuro_core::cores::helper_threads());
            }
            let mut session = create(manager, threads.as_ptr(), threads.len(), frame.as_nanos() as i64);
            if session.is_null() && threads.len() > 1 {
                threads.truncate(1);
                session = create(manager, threads.as_ptr(), threads.len(), frame.as_nanos() as i64);
            }
            if session.is_null() {
                return None;
            }
            log::info!("performance hints: {} threads, the game thread's work told to the system each frame, against {:.1} ms", threads.len(), frame.as_secs_f64() * 1000.0);
            let aim = find(c"APerformanceHint_updateTargetWorkDuration");
            let aim = (!aim.is_null()).then(|| std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut c_void, i64) -> i32>(aim));
            Some(Hint { session, report: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut c_void, i64) -> i32>(report), aim })
        }
    }

    pub fn aim(&self, frame: Duration) {
        if let Some(aim) = self.aim {
            unsafe { aim(self.session, frame.as_nanos().max(1) as i64) };
        }
    }

    pub fn report(&self, work: Duration) {
        unsafe { (self.report)(self.session, work.as_nanos().max(1) as i64) };
    }
}
