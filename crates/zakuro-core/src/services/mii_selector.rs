use crate::memory::config::MAC_ADDRESS;
use crate::services::cfg::CONSOLE_HASH;

pub const APPLET_IDS: [u32; 2] = [0x202, 0x402];

const STORE_DATA_SIZE: usize = 0x60;
const CHECKSUM: usize = 0x5E;

const GUEST_MII_INDEX: usize = 0x08;
const MII: usize = 0x0C;
const RESULT_SIZE: usize = 0x84;

pub fn result(name: &str) -> Vec<u8> {
    let mut result = vec![0; RESULT_SIZE];
    result[GUEST_MII_INDEX..GUEST_MII_INDEX + 4].copy_from_slice(&u32::MAX.to_le_bytes());
    result[MII..MII + STORE_DATA_SIZE].copy_from_slice(&console_mii(name));
    result
}

pub fn database(name: &str) -> Vec<u8> {
    const MIIS: usize = 0x8;
    const MII_SIZE: usize = 0x5C;
    const HEARD: usize = 0x23F8;
    const NODES: usize = 0x2400;
    const NODE_SIZE: usize = 0xE;
    const FIRST_CHECKSUM: usize = 0xC81E;
    const INVITED: usize = 0xC820;
    const SECOND_CHECKSUM: usize = 0xE4BE;
    const SIZE: usize = 0x4BD20;
    let mut db = vec![0u8; SIZE];
    db[..4].copy_from_slice(b"CFOG");
    db[4..8].copy_from_slice(&0x100u32.to_le_bytes());
    db[MIIS..MIIS + MII_SIZE].copy_from_slice(&console_mii(name)[..MII_SIZE]);
    db[HEARD..HEARD + 4].copy_from_slice(b"CFHE");
    db[HEARD + 4..NODES].fill(0xFF);
    for node in db[NODES..NODES + 3000 * NODE_SIZE].chunks_mut(NODE_SIZE) {
        node[10..].copy_from_slice(&[0xFF, 0x7F, 0xFF, 0x7F]);
    }
    let checksum = crc16(&db[..FIRST_CHECKSUM]);
    db[FIRST_CHECKSUM..INVITED].copy_from_slice(&checksum.to_be_bytes());
    db[INVITED..INVITED + 4].copy_from_slice(b"CFRA");
    let checksum = crc16(&db[INVITED..SECOND_CHECKSUM]);
    db[SECOND_CHECKSUM..SECOND_CHECKSUM + 2].copy_from_slice(&checksum.to_be_bytes());
    db
}

const MII_ID: u32 = 0x9000_0000 | (421 * 86_400 / 2);

pub(crate) fn console_mii(name: &str) -> [u8; STORE_DATA_SIZE] {
    let mut mii = [0u8; STORE_DATA_SIZE];
    mii[0x00] = 3;
    mii[0x03] = 3 << 4;
    mii[0x04..0x0C].copy_from_slice(&CONSOLE_HASH.to_le_bytes());
    mii[0x0C..0x10].copy_from_slice(&MII_ID.to_be_bytes());
    mii[0x10..0x16].copy_from_slice(&MAC_ADDRESS);
    put_name(&mut mii[0x1A..0x2E], name);
    mii[0x2E] = 64;
    mii[0x2F] = 64;
    mii[0x32] = 33;
    mii[0x33] = 1;
    let eyes = pack(&[(2, 6), (0, 3), (4, 4), (3, 3), (4, 5), (2, 4), (12, 5)]);
    mii[0x34..0x38].copy_from_slice(&eyes.to_le_bytes());
    let eyebrows = pack(&[(6, 5), (1, 3), (4, 4), (3, 3), (0, 1), (6, 5), (2, 4), (10, 5)]);
    mii[0x38..0x3C].copy_from_slice(&eyebrows.to_le_bytes());
    let halfwords = [
        pack(&[(1, 5), (4, 4), (9, 5)]),
        pack(&[(23, 6), (0, 3), (4, 4), (3, 3)]),
        pack(&[(13, 5), (0, 3)]),
        pack(&[(0, 3), (0, 3), (4, 4), (10, 5)]),
        pack(&[(0, 4), (0, 3), (4, 4), (10, 5)]),
        pack(&[(0, 1), (4, 4), (2, 5), (20, 5)]),
    ];
    for (i, halfword) in halfwords.into_iter().enumerate() {
        mii[0x3C + i * 2..0x3E + i * 2].copy_from_slice(&(halfword as u16).to_le_bytes());
    }
    put_name(&mut mii[0x48..0x5C], name);
    let checksum = crc16(&mii[..CHECKSUM]);
    mii[CHECKSUM..].copy_from_slice(&checksum.to_be_bytes());
    mii
}

fn pack(fields: &[(u32, u32)]) -> u32 {
    fields.iter().rev().fold(0, |packed, &(value, bits)| packed << bits | value)
}

fn put_name(out: &mut [u8], name: &str) {
    for (i, unit) in name.encode_utf16().take(out.len() / 2).enumerate() {
        out[i * 2..i * 2 + 2].copy_from_slice(&unit.to_le_bytes());
    }
}

fn crc16(bytes: &[u8]) -> u16 {
    bytes.iter().fold(0, |crc, &byte| {
        (0..8).fold(crc ^ (byte as u16) << 8, |crc, _| {
            if crc & 0x8000 != 0 { crc << 1 ^ 0x1021 } else { crc << 1 }
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_database_holds_the_consoles_mii() {
        let db = database("Zakuro");
        assert_eq!(db.len(), 0x4BD20);
        assert_eq!(&db[..4], b"CFOG");
        assert_eq!(db[0x8..0x8 + 0x5C], console_mii("Zakuro")[..0x5C]);
        assert!(db[0x8 + 0x5C..0x23F8].iter().all(|&b| b == 0), "one Mii");
        assert_eq!(u16::from_be_bytes([db[0xC81E], db[0xC81F]]), crc16(&db[..0xC81E]));
        assert_eq!(&db[0xC820..0xC824], b"CFRA");
        assert_eq!(u16::from_be_bytes([db[0xE4BE], db[0xE4BF]]), crc16(&db[0xC820..0xE4BE]));
    }


    #[test]
    fn the_checksum_is_crc16_xmodem() {
        assert_eq!(crc16(b"123456789"), 0x31C3);
    }

    #[test]
    fn fields_pack_from_the_lowest_bits() {
        assert_eq!(pack(&[(1, 5), (4, 4), (9, 5)]), 1 | 4 << 5 | 9 << 9);
    }

    #[test]
    fn the_selector_answers_with_the_consoles_mii() {
        let result = result("Zakuro");
        assert_eq!(result.len(), RESULT_SIZE);
        assert_eq!(result[..8], [0; 8], "a Mii was picked, not a guest");
        let mii = &result[MII..MII + STORE_DATA_SIZE];
        assert_eq!(mii[0], 3);
        assert_eq!(u16::from_be_bytes([mii[CHECKSUM], mii[CHECKSUM + 1]]), crc16(&mii[..CHECKSUM]));
        let name: Vec<u16> = mii[0x1A..0x2E].as_chunks::<2>().0.iter().map(|&u| u16::from_le_bytes(u)).collect();
        assert_eq!(String::from_utf16_lossy(&name).trim_end_matches('\0'), "Zakuro");
        assert_eq!(u32::from_le_bytes(mii[0x34..0x38].try_into().unwrap()) >> 25 & 0x1F, 12);
        assert_eq!(mii[0x04..0x0C], CONSOLE_HASH.to_le_bytes());
    }
}
