use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Cp15 {
    pub thread_id_rw: u32,
    pub thread_id_ro: u32,
    pub thread_id_priv: u32,
    pub control: u32,

    pub icache_invalidated: bool,
    pub invalidate_ranges: Vec<(u32, u32)>,
}

impl Cp15 {
    pub fn new() -> Cp15 {
        Cp15 {
            control: 0x0005_2078,
            ..Default::default()
        }
    }

    pub fn read(&self, opc1: u32, crn: u32, crm: u32, opc2: u32) -> u32 {
        match (opc1, crn, crm, opc2) {
            (0, 0, 0, 0) => 0x410F_B024,
            (0, 0, 0, 1) => 0x0F0D_2112,
            (0, 1, 0, 0) => self.control,
            (0, 13, 0, 2) => self.thread_id_rw,
            (0, 13, 0, 3) => self.thread_id_ro,
            (0, 13, 0, 4) => self.thread_id_priv,
            _ => {
                log::debug!("CP15 read of unimplemented c{crn},c{crm},{opc1},{opc2}");
                0
            }
        }
    }

    pub fn write(&mut self, opc1: u32, crn: u32, crm: u32, opc2: u32, value: u32) {
        match (opc1, crn, crm, opc2) {
            (0, 1, 0, 0) => self.control = value,
            (0, 13, 0, 2) => self.thread_id_rw = value,
            (0, 13, 0, 3) => self.thread_id_ro = value,
            (0, 13, 0, 4) => self.thread_id_priv = value,

            (0, 7, 5, 0) | (0, 7, 5, 4) | (0, 7, 7, 0) => self.icache_invalidated = true,
            (0, 7, 5, 1) | (0, 7, 13, 1) => {
                self.invalidate_ranges.push((value & !31, 32));
            }
            (0, 7, ..) => {}

            _ => log::debug!(
                "CP15 write of unimplemented c{crn},c{crm},{opc1},{opc2} = 0x{value:08X}"
            ),
        }
    }

    pub fn take_invalidations(&mut self) -> (bool, Vec<(u32, u32)>) {
        let all = std::mem::take(&mut self.icache_invalidated);
        let ranges = std::mem::take(&mut self.invalidate_ranges);
        (all, ranges)
    }
}
