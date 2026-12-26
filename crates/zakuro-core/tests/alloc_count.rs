//! Heap allocations on the service-request and DMA paths, for measuring by hand:
//! `cargo test -p zakuro-core --test alloc_count -- --ignored --nocapture`

use std::alloc::{GlobalAlloc, Layout, System as Heap};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use zakuro_core::kernel::ipc::{CommandBuffer, Header};
use zakuro_core::kernel::object::{ClientSession, KObject};
use zakuro_core::{Config, System};

struct Counting;

static COUNT: AtomicUsize = AtomicUsize::new(0);
static BYTES: AtomicUsize = AtomicUsize::new(0);

fn count(size: usize) {
    COUNT.fetch_add(1, Relaxed);
    BYTES.fetch_add(size, Relaxed);
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count(layout.size());
        unsafe { Heap.alloc(layout) }
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        count(layout.size());
        unsafe { Heap.alloc_zeroed(layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        count(size);
        unsafe { Heap.realloc(ptr, layout, size) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { Heap.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static HEAP: Counting = Counting;

/// A made-up frame: 100 service requests, then 4 DMAs of 0x300 bytes.
#[test]
#[ignore]
fn allocations_per_frame() {
    let mut system = System::new(Config::default());
    let thread = system.kernel.create_thread("main", 0x0010_0000, 0x1000_0000, 0, 0x30, 0);
    system.map_tls_page(thread);
    system.kernel.current_thread = Some(thread);
    let tls = system.kernel.thread(thread).tls;
    let buffer = CommandBuffer::new(tls);
    let object = system
        .kernel
        .objects
        .insert(KObject::ClientSession(ClientSession { service: "gsp::Gpu".into(), subhandle: 0 }));
    let handle = system.kernel.handles.create(&mut system.kernel.objects, object, "gsp::Gpu");
    let request = |system: &mut System, words: &[u32]| {
        for (i, &word) in words.iter().enumerate() {
            buffer.set(&mut system.memory, i as u32, word);
        }
        system.cpu.regs[0] = handle;
        zakuro_core::kernel::svc::dispatch(system, 0x32);
        assert_eq!(system.cpu.regs[0], 0);
    };
    // FlushDataCache does nothing but reply, so what it costs is the request itself.
    let flush = [Header::new(0x0008, 4, 0).0, 0, 0, 0, 0];
    let dma = [Header::new(0x0007, 3, 0).0, tls + 0x400, tls + 0x800, 0x300];
    let measure = |run: &mut dyn FnMut(&mut System), system: &mut System| {
        for _ in 0..3 {
            run(system); // warm up
        }
        let (count, bytes) = (COUNT.load(Relaxed), BYTES.load(Relaxed));
        run(system);
        (COUNT.load(Relaxed) - count, BYTES.load(Relaxed) - bytes)
    };
    let requests = measure(&mut |s| (0..100).for_each(|_| request(s, &flush)), &mut system);
    let dmas = measure(&mut |s| (0..4).for_each(|_| request(s, &dma)), &mut system);
    println!("100 requests: {} allocations, {} bytes", requests.0, requests.1);
    println!("4 DMAs (with their requests): {} allocations, {} bytes", dmas.0, dmas.1);
}
