use super::{vk, POOL_BLOCK};
use std::mem;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

pub(super) const PREFETCH_HEADROOM: u64 = POOL_BLOCK / 4;

#[derive(Default)]
enum Slot {
    #[default]
    Empty,
    Requested(u32),
    Allocating,
    Ready(u32, vk::DeviceMemory),
    RetryAt(Instant),
    Closed,
    Lost,
}

impl Slot {
    fn request(&mut self, kind: u32, now: Instant) -> bool {
        if matches!(self, Self::Empty) || matches!(self, Self::RetryAt(until) if now >= *until) {
            *self = Self::Requested(kind);
            true
        } else {
            false
        }
    }

    fn start(&mut self) -> Option<u32> {
        let Self::Requested(kind) = *self else { return None };
        *self = Self::Allocating;
        Some(kind)
    }

    fn complete(&mut self, kind: u32, made: ash::prelude::VkResult<vk::DeviceMemory>) -> Option<vk::DeviceMemory> {
        if !matches!(self, Self::Allocating) {
            return made.ok();
        }
        *self = match made {
            Ok(memory) => Self::Ready(kind, memory),
            Err(vk::Result::ERROR_DEVICE_LOST) => Self::Lost,
            Err(_) => Self::RetryAt(Instant::now() + Duration::from_secs(1)),
        };
        None
    }

    fn take(&mut self) -> Result<Option<(u32, vk::DeviceMemory)>, vk::Result> {
        match *self {
            Self::Ready(kind, memory) => {
                *self = Self::Empty;
                Ok(Some((kind, memory)))
            }
            Self::Lost => Err(vk::Result::ERROR_DEVICE_LOST),
            _ => Ok(None),
        }
    }

    fn close(&mut self) -> Option<vk::DeviceMemory> {
        let memory = self.take().ok().flatten().map(|(_, memory)| memory);
        if !matches!(self, Self::Lost) {
            *self = Self::Closed;
        }
        memory
    }
}

pub(super) fn allocate_block(device: &ash::Device, kind: u32) -> ash::prelude::VkResult<vk::DeviceMemory> {
    let started = Instant::now();
    let result = unsafe {
        device.allocate_memory(&vk::MemoryAllocateInfo::default().allocation_size(POOL_BLOCK).memory_type_index(kind), None)
    };
    if result.is_ok() {
        crate::tally(7, 1);
    }
    crate::tally(8, started.elapsed().as_micros() as u64);
    result
}

pub(super) struct ImageReserve {
    device: ash::Device,
    shared: Arc<(Mutex<Slot>, Condvar)>,
    worker: Option<thread::JoinHandle<()>>,
}

impl ImageReserve {
    pub(super) fn start(device: &ash::Device) -> Option<Self> {
        let shared = Arc::new((Mutex::new(Slot::Empty), Condvar::new()));
        let (state, worker_device) = (shared.clone(), device.clone());
        let worker = thread::Builder::new().name("image memory".into()).spawn(move || {
            crate::threads::give_way();
            let (slot, changed) = &*state;
            loop {
                let mut next = slot.lock().unwrap_or_else(PoisonError::into_inner);
                let kind = loop {
                    if matches!(*next, Slot::Closed | Slot::Lost) {
                        return;
                    }
                    if let Some(kind) = next.start() {
                        break kind;
                    }
                    next = changed.wait(next).unwrap_or_else(PoisonError::into_inner);
                };
                drop(next);
                let made = allocate_block(&worker_device, kind);
                if let Err(error) = &made {
                    crate::tally(15, 1);
                    log::debug!("image block prefetch failed: {error}");
                }
                let unused = slot.lock().unwrap_or_else(PoisonError::into_inner).complete(kind, made);
                if let Some(memory) = unused {
                    unsafe { worker_device.free_memory(memory, None) };
                    crate::tally(9, 1);
                }
            }
        }).map_err(|error| log::warn!("could not start image memory prefetch: {error}")).ok()?;
        Some(Self { device: device.clone(), shared, worker: Some(worker) })
    }

    pub(super) fn request(&self, kind: u32) {
        if self.shared.0.lock().unwrap_or_else(PoisonError::into_inner).request(kind, Instant::now()) {
            crate::tally(12, 1);
            self.shared.1.notify_one();
        }
    }

    pub(super) fn take(&self, kind: u32) -> ash::prelude::VkResult<Option<vk::DeviceMemory>> {
        let block = self.shared.0.lock().unwrap_or_else(PoisonError::into_inner).take()?;
        match block {
            Some((memory_kind, memory)) if memory_kind == kind => {
                crate::tally(13, 1);
                Ok(Some(memory))
            }
            other => {
                if let Some((_, memory)) = other {
                    self.free(memory);
                }
                crate::tally(14, 1);
                Ok(None)
            }
        }
    }

    fn free(&self, memory: vk::DeviceMemory) {
        unsafe { self.device.free_memory(memory, None) };
        crate::tally(9, 1);
    }

    pub(super) fn close(&self) {
        let unused = self.shared.0.lock().unwrap_or_else(PoisonError::into_inner).close();
        self.shared.1.notify_one();
        if let Some(memory) = unused {
            self.free(memory);
        }
    }
}

impl Drop for ImageReserve {
    fn drop(&mut self) {
        self.close();
        if let Some(worker) = mem::take(&mut self.worker) {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ash::vk::Handle;

    #[test]
    fn only_one_block_can_be_requested_allocating_or_ready() {
        let mut slot = Slot::Empty;
        let now = Instant::now();
        let memory = vk::DeviceMemory::from_raw(1);
        assert!(slot.request(2, now));
        assert!(!slot.request(3, now));
        assert_eq!(slot.start(), Some(2));
        assert_eq!(slot.take(), Ok(None));
        assert!(!slot.request(3, now));
        assert_eq!(slot.complete(2, Ok(memory)), None);
        assert!(!slot.request(3, now));
        assert_eq!(slot.take(), Ok(Some((2, memory))));
        assert!(slot.request(3, now));
    }

    #[test]
    fn close_hands_back_ready_and_late_blocks_and_stops_future_requests() {
        let memory = vk::DeviceMemory::from_raw(1);
        let mut ready = Slot::Ready(0, memory);
        assert_eq!(ready.close(), Some(memory));
        assert_eq!(ready.close(), None);
        let mut allocating = Slot::Allocating;
        assert_eq!(allocating.close(), None);
        assert_eq!(allocating.complete(0, Ok(memory)), Some(memory));
        let mut queued = Slot::Requested(0);
        queued.close();
        assert_eq!(queued.start(), None);
        assert!(!allocating.request(0, Instant::now()));
    }

    #[test]
    fn allocation_errors_back_off_and_device_loss_is_terminal() {
        let mut slot = Slot::Allocating;
        let now = Instant::now();
        assert_eq!(slot.complete(0, Err(vk::Result::ERROR_OUT_OF_DEVICE_MEMORY)), None);
        assert!(!slot.request(0, now));
        assert!(slot.request(0, now + Duration::from_secs(2)));
        assert_eq!(slot.start(), Some(0));
        slot.complete(0, Err(vk::Result::ERROR_DEVICE_LOST));
        assert!(!slot.request(0, now));
        assert_eq!(slot.take(), Err(vk::Result::ERROR_DEVICE_LOST));
    }
}
