use zakuro_common::memory_map::{CONFIG_MEM_SIZE, SHARED_PAGE_SIZE};
use zakuro_common::ConsoleModel;

use crate::kernel::thread::{CPU_CLOCK_HZ, ticks_to_nanos};

const EPOCH_OFFSET_SECONDS: u64 = 2_208_988_800;

pub const MAC_ADDRESS: [u8; 6] = [0x40, 0xF4, 0x07, 0x00, 0x00, 0x01];

fn write_u32(page: &mut [u8], offset: usize, value: u32) {
    page[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn write_u64(page: &mut [u8], offset: usize, value: u64) {
    page[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
}

pub fn init_config_mem(
    page: &mut [u8],
    model: ConsoleModel,
    app_mem_type: u32,
    app: u32,
    sys: u32,
    base: u32,
) {
    assert_eq!(page.len(), CONFIG_MEM_SIZE as usize);
    page.fill(0);

    page[0x00] = 0x00;
    page[0x01] = 0x34;
    page[0x02] = 0x02;
    write_u32(page, 0x04, 0);
    write_u64(page, 0x08, 0);
    write_u32(page, 0x10, 0x0000_0002);
    page[0x14] = 0x01;
    page[0x15] = 0x01;
    page[0x16] = 0x00;
    write_u32(page, 0x18, 0x0000_F297);

    write_u32(page, 0x30, app_mem_type);
    write_u32(page, 0x40, app);
    write_u32(page, 0x44, sys);
    write_u32(page, 0x48, base);

    page[0x60] = 0x00;
    page[0x61] = 0x34;
    page[0x62] = 0x02;
    write_u32(page, 0x64, 0x0000_0002);
    write_u32(page, 0x68, 0x0000_F297);

    let _ = model;
}

pub fn init_shared_page(page: &mut [u8], model: ConsoleModel, slider_3d: f32, clock: u64) {
    assert_eq!(page.len(), SHARED_PAGE_SIZE as usize);
    page.fill(0);

    write_u32(page, 0x00, 0);
    page[0x04] = 1;
    page[0x05] = if model.is_new3ds() { 2 } else { 1 };

    update_datetime(page, clock, 0);

    page[0x60..0x66].copy_from_slice(&MAC_ADDRESS);
    page[0x66] = 3;
    page[0x67] = 2;

    set_slider_3d(page, slider_3d);
    page[0x85] = 1 | 5 << 2;
    page[0x86] = 1;
    page[0xC0] = 0;
}

pub fn host_clock() -> u64 {
    let unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let local = chrono::Local::now().offset().local_minus_utc() as i64 * 1000;
    (unix as i64 + local) as u64 + EPOCH_OFFSET_SECONDS * 1000
}

pub fn update_datetime(page: &mut [u8], boot_clock: u64, tick: u64) {
    let date_time = boot_clock + ticks_to_nanos(tick) / 1_000_000;

    for slot in [0x20usize, 0x40] {
        write_u64(page, slot, date_time);
        write_u64(page, slot + 0x08, tick);
        write_u32(page, slot + 0x10, CPU_CLOCK_HZ as u32);
        write_u32(page, slot + 0x14, 0);
        write_u64(page, slot + 0x18, 0);
    }
}

pub fn set_slider_3d(page: &mut [u8], value: f32) {
    page[0x80..0x84].copy_from_slice(&value.clamp(0.0, 1.0).to_le_bytes());
    page[0x84] = 0;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sdk_time(page: &[u8], tick: u64) -> u64 {
        let slot = 0x20;
        let read = |at: usize, size: usize| page[at..at + size].iter().rev().fold(0u64, |v, b| v << 8 | *b as u64);
        let (date_time, updated, rate) = (read(slot, 8), read(slot + 8, 8), read(slot + 0x10, 4) as i32 as i64);
        let per_tick = (1000i64 << 32) / rate;
        date_time + (((tick - updated) as i128 * per_tick as i128) >> 32) as u64
    }

    #[test]
    fn the_shared_page_says_it_is_ready() {
        for model in [ConsoleModel::Old3ds, ConsoleModel::New3ds] {
            let mut page = vec![0u8; SHARED_PAGE_SIZE as usize];
            init_shared_page(&mut page, model, 0.0, 3_900_000_000_000);
            assert_eq!(page[0x86], 1, "{model:?}");
            set_slider_3d(&mut page, 1.0);
            assert_eq!(page[0x86], 1, "{model:?} after the slider moved");
        }
    }

    #[test]
    fn the_clock_titles_read_runs_at_the_ticks_pace() {
        let mut page = vec![0u8; SHARED_PAGE_SIZE as usize];
        let boot = 3_900_000_000_000;
        let frame = crate::CYCLES_PER_FRAME;
        update_datetime(&mut page, boot, 0);
        let mut last = sdk_time(&page, 0);
        for step in 1..=600u64 {
            let tick = step * frame / 4;
            if step % 4 == 0 {
                update_datetime(&mut page, boot, tick);
            }
            let now = sdk_time(&page, tick);
            assert!(now >= last, "the clock went back from {last} to {now}");
            last = now;
        }
        let elapsed = last - boot;
        assert!((2500..=2510).contains(&elapsed), "{elapsed} ms");
    }

    #[test]
    fn the_clock_is_local() {
        let utc = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
        let offset = chrono::Local::now().offset().local_minus_utc() as i64 * 1000;
        let clock = host_clock() as i64 - EPOCH_OFFSET_SECONDS as i64 * 1000;
        assert!((clock - utc - offset).abs() < 1000);
    }
}
