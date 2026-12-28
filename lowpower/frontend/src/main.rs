fn main() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    unsafe { libc::mallopt(libc::M_ARENA_MAX, 2) };
    pocket_native::run(std::env::args().skip(1).collect());
}
