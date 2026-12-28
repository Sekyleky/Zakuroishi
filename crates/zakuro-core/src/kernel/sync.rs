use zakuro_common::VAddr;

use super::thread::ThreadId;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ResetType {
    OneShot,
    Sticky,
    Pulse,
}

impl ResetType {
    pub fn from_raw(value: u32) -> ResetType {
        match value {
            1 => ResetType::Sticky,
            2 => ResetType::Pulse,
            _ => ResetType::OneShot,
        }
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Event {
    pub name: String,
    pub reset_type: ResetType,
    pub signaled: bool,
}

impl Event {
    pub fn new(reset_type: ResetType, name: impl Into<String>) -> Event {
        Event {
            name: name.into(),
            reset_type,
            signaled: false,
        }
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Mutex {
    pub name: String,
    pub owner: Option<ThreadId>,
    pub lock_count: u32,
}

impl Mutex {
    pub fn new(name: impl Into<String>) -> Mutex {
        Mutex {
            name: name.into(),
            owner: None,
            lock_count: 0,
        }
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Semaphore {
    pub name: String,
    pub count: i32,
    pub max_count: i32,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Timer {
    pub name: String,
    pub reset_type: ResetType,
    pub signaled: bool,
    pub fire_at: Option<u64>,
    pub interval: u64,
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct AddressArbiter {
    pub name: String,
    pub waiters: Vec<(ThreadId, VAddr)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArbitrationType {
    Signal,
    WaitIfLessThan,
    DecrementAndWaitIfLessThan,
    WaitIfLessThanWithTimeout,
    DecrementAndWaitIfLessThanWithTimeout,
}

impl ArbitrationType {
    pub fn from_raw(value: u32) -> Option<ArbitrationType> {
        Some(match value {
            0 => ArbitrationType::Signal,
            1 => ArbitrationType::WaitIfLessThan,
            2 => ArbitrationType::DecrementAndWaitIfLessThan,
            3 => ArbitrationType::WaitIfLessThanWithTimeout,
            4 => ArbitrationType::DecrementAndWaitIfLessThanWithTimeout,
            _ => return None,
        })
    }

    pub fn is_wait(self) -> bool {
        !matches!(self, ArbitrationType::Signal)
    }

    pub fn has_timeout(self) -> bool {
        matches!(
            self,
            ArbitrationType::WaitIfLessThanWithTimeout
                | ArbitrationType::DecrementAndWaitIfLessThanWithTimeout
        )
    }

    pub fn decrements(self) -> bool {
        matches!(
            self,
            ArbitrationType::DecrementAndWaitIfLessThan
                | ArbitrationType::DecrementAndWaitIfLessThanWithTimeout
        )
    }
}
