use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

struct Log {
    writes: Vec<(u32, u32)>,
    start: u64,
    pages: Vec<u64>,
    bulk: Vec<(u64, u32, u32)>,
}

static LOG: Mutex<Log> = Mutex::new(Log { writes: Vec::new(), start: 0, pages: Vec::new(), bulk: Vec::new() });

const PAGE: u32 = 1 << 14;

static NOW: AtomicU64 = AtomicU64::new(0);

const KEPT: usize = 1 << 14;

pub const BULK: u32 = 16 << 20;

pub fn note(addr: u32, len: u32) {
    if len == 0 {
        return;
    }
    let mut log = LOG.lock().unwrap();
    if log.writes.last() == Some(&(addr, len)) {
        return;
    }
    if log.writes.len() == KEPT {
        log.start += KEPT as u64;
        log.writes.clear();
        log.bulk.clear();
    }
    log.writes.push((addr, len));
    let now = log.start + log.writes.len() as u64;
    if len < BULK {
        if log.pages.is_empty() {
            log.pages = vec![0; (u32::MAX / PAGE) as usize + 1];
        }
        let last = addr.saturating_add(len - 1) / PAGE;
        log.pages[(addr / PAGE) as usize..=last as usize].fill(now);
    } else {
        log.bulk.push((now, addr, addr.saturating_add(len)));
    }
    NOW.store(now, Ordering::Release);
}

pub fn forget() {
    let mut log = LOG.lock().unwrap();
    log.start += log.writes.len() as u64 + 1;
    log.writes.clear();
    log.bulk.clear();
    NOW.store(log.start, Ordering::Release);
}

pub fn now() -> u64 {
    NOW.load(Ordering::Acquire)
}

pub fn written_since(stamp: u64, addr: u32, len: u32) -> (Written, u64) {
    if NOW.load(Ordering::Acquire) == stamp {
        return (Written::Nothing, stamp);
    }
    let log = LOG.lock().unwrap();
    let now = log.start + log.writes.len() as u64;
    if stamp < log.start {
        return (Written::Something, now);
    }
    let end = addr.saturating_add(len);
    let pages = (addr / PAGE) as usize..=(end.saturating_sub(1) / PAGE) as usize;
    if len > 0 && log.pages.get(pages).is_none_or(|pages| pages.iter().all(|&page| page <= stamp)) {
        let bulk = log.bulk.iter().rev().take_while(|&&(at, ..)| at > stamp).any(|&(_, from, to)| from < end && addr < to);
        return (if bulk { Written::Everything } else { Written::Nothing }, now);
    }
    let mut written = Written::Nothing;
    for &(at, size) in &log.writes[(stamp - log.start) as usize..] {
        if at < end && addr < at.saturating_add(size) {
            if size < BULK {
                return (Written::Something, now);
            }
            written = Written::Everything;
        }
    }
    (written, now)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Written {
    Nothing,
    Everything,
    Something,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_over_a_range_since_a_stamp() {
        let stamp = now();
        assert_eq!(written_since(stamp, 0x7000_0000, 0x100).0, Written::Nothing);
        note(0x7000_0080, 4);
        let (written, later) = written_since(stamp, 0x7000_0000, 0x100);
        assert_eq!(written, Written::Something);
        assert_eq!(written_since(later, 0x7000_0000, 0x100).0, Written::Nothing);
        note(0x7000_0100, 4);
        assert_eq!(written_since(later, 0x7000_0000, 0x100).0, Written::Nothing, "just past it");
        note(0x6F00_0000, BULK + 0x0100_0000);
        assert_eq!(written_since(later, 0x7000_0000, 0x100).0, Written::Everything);
        let later = now();
        note(0x7100_0000, 4);
        assert_eq!(written_since(later, 0x7100_0100, 0x100).0, Written::Nothing, "the same page, not the range");
        assert_eq!(written_since(later, 0x7100_4000, 0x100).0, Written::Nothing, "another page");
        note(0x7100_4080, 0x10);
        assert_eq!(written_since(later, 0x70FF_F000, 0x8000).0, Written::Something, "over two pages");
    }
}
