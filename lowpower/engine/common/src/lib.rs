pub mod bits;
#[path = "../../../../crates/zakuro-common/src/display_lock.rs"]
pub mod display_lock;
pub mod memory_map;
pub mod result;
pub mod serial;

pub use result::{ResultCode, ResultValue};

pub type VAddr = u32;
pub type PAddr = u32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Screen {
    Top,
    Bottom,
}

impl Screen {
    pub const fn width(self) -> u32 {
        match self {
            Screen::Top => 400,
            Screen::Bottom => 320,
        }
    }

    pub const fn height(self) -> u32 {
        240
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ConsoleModel {
    #[default]
    Old3ds,
    New3ds,
}

impl ConsoleModel {
    pub const fn is_new3ds(self) -> bool {
        matches!(self, ConsoleModel::New3ds)
    }
}
