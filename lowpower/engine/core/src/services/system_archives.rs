use zakuro_fs::romfs_build::{self, BuildFile};

const REGIONS: [&str; 6] = ["CN", "EU", "JP", "KR", "TW", "US"];

const COUNTRIES: [(&str, u8, &str); 6] = [
    ("CN", 160, "China"),
    ("EU", 110, "United Kingdom"),
    ("JP", 1, "Japan"),
    ("KR", 136, "Korea"),
    ("TW", 128, "Taiwan"),
    ("US", 49, "United States"),
];

const NAME_SLOTS: usize = 16;
const NAME_SIZE: usize = 0x80;

pub fn region_manifest() -> Vec<u8> {
    let mut files = Vec::new();

    for region in REGIONS {
        let countries: Vec<(u8, &str)> = COUNTRIES
            .iter()
            .filter(|(r, _, _)| *r == region)
            .map(|(_, id, name)| (*id, *name))
            .collect();

        files.push(BuildFile {
            path: format!("{region}/country_LZ.bin"),
            data: lz11_store(&country_list(&countries)),
        });

        for (id, name) in countries {
            files.push(BuildFile {
                path: format!("{region}/{id}_LZ.bin"),
                data: lz11_store(&division_list(id, name)),
            });
        }
    }

    romfs_build::build(&files)
}

pub fn bad_word_list() -> Vec<u8> {
    let mut files = vec![BuildFile {
        path: "badwordlist_ver.txt".into(),
        data: vec![0u8; 8],
    }];
    let mut words = Vec::new();
    for unit in "\u{FEFF}qzxqzxqzxqzx\n".encode_utf16() {
        words.extend_from_slice(&unit.to_le_bytes());
    }
    for language in 0..16 {
        files.push(BuildFile {
            path: format!("{language}.txt"),
            data: words.clone(),
        });
    }
    romfs_build::build(&files)
}

const MII_RESOURCE_PATHS: &[&str] = &["sysdata/CFL_Res.dat", "CFL_Res.dat"];
const MII_PLACEHOLDER_PATHS: &[&str] = &["sysdata/CFL_Res.placeholder.dat", "CFL_Res.placeholder.dat"];

pub fn mii_data(data_dir: Option<&std::path::Path>) -> Vec<u8> {
    let find = |paths: &[&str]| {
        paths
            .iter()
            .map(std::path::PathBuf::from)
            .chain(paths.iter().filter_map(|path| Some(data_dir?.join(path))))
            .find_map(|path| std::fs::read(path).ok().filter(|data| !data.is_empty()))
    };
    let dumped = find(MII_RESOURCE_PATHS);
    let placeholder = dumped.is_none().then(|| find(MII_PLACEHOLDER_PATHS)).flatten();
    match (&dumped, &placeholder) {
        (Some(data), _) => log::info!("Mii heads (experimental): using the dumped Mii resources ({} KiB)", data.len() / 1024),
        (None, Some(_)) => log::info!("Mii heads (experimental): using the open-source placeholder, heads with no faces"),
        (None, None) => log::info!("no Mii resource file found, Miis will have nothing to be drawn from"),
    }
    let data = dumped.or(placeholder).unwrap_or_else(|| vec![0u8; 0x1000]);
    romfs_build::build(&[BuildFile { path: "CFL_Res.dat".into(), data }])
}

fn country_list(countries: &[(u8, &str)]) -> Vec<u8> {
    let mut out = Vec::new();

    for _section in 0..2 {
        out.extend_from_slice(&(countries.len() as u32).to_le_bytes());
        for (index, (id, name)) in countries.iter().enumerate() {
            out.extend_from_slice(&[0, 0, 0, *id]);
            out.extend_from_slice(&1u32.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            write_names(&mut out, name);
            write_sort(&mut out, index as u8);
            out.extend_from_slice(&[0u8; 0x20]);
        }
    }

    for (index, _) in countries.iter().enumerate() {
        write_sort(&mut out, index as u8);
    }
    write_lock_bitmap(&mut out, countries.len());
    out
}

fn division_list(country: u8, name: &str) -> Vec<u8> {
    let mut out = Vec::new();
    let divisions = 1usize;

    for section in 0..2 {
        let stored = if section == 0 {
            divisions as u32 - 1
        } else {
            divisions as u32
        };
        out.extend_from_slice(&stored.to_le_bytes());
        for division in 0..divisions {
            out.extend_from_slice(&[0, 0, division as u8, country]);
            write_names(&mut out, name);
            write_sort(&mut out, division as u8);
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
        }
    }

    for division in 0..divisions {
        write_sort(&mut out, division as u8);
    }
    write_lock_bitmap(&mut out, divisions);
    out
}

fn write_names(out: &mut Vec<u8>, name: &str) {
    let mut encoded = Vec::with_capacity(NAME_SIZE);
    for unit in name.encode_utf16() {
        encoded.extend_from_slice(&unit.to_le_bytes());
    }
    encoded.resize(NAME_SIZE, 0);

    for _ in 0..NAME_SLOTS {
        out.extend_from_slice(&encoded);
    }
}

fn write_sort(out: &mut Vec<u8>, index: u8) {
    out.extend_from_slice(&[index; NAME_SLOTS]);
}

fn write_lock_bitmap(out: &mut Vec<u8>, entries: usize) {
    for _ in 0..(entries / 32 + 1) {
        out.extend_from_slice(&0u32.to_le_bytes());
    }
}

fn lz11_store(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + data.len() / 8 + 8);
    out.push(0x11);
    let size = data.len() as u32;
    out.extend_from_slice(&size.to_le_bytes()[..3]);

    for chunk in data.chunks(8) {
        out.push(0);
        out.extend_from_slice(chunk);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use zakuro_fs::romfs::RomFs;

    fn lz11_decompress(data: &[u8]) -> Vec<u8> {
        assert_eq!(data[0], 0x11, "not an LZ11 stream");
        let size = u32::from_le_bytes([data[1], data[2], data[3], 0]) as usize;
        let mut out = Vec::with_capacity(size);
        let mut cursor = 4;
        while out.len() < size {
            let flags = data[cursor];
            cursor += 1;
            for bit in 0..8 {
                if out.len() >= size {
                    break;
                }
                assert_eq!(flags >> (7 - bit) & 1, 0, "unexpected back-reference");
                out.push(data[cursor]);
                cursor += 1;
            }
        }
        out
    }

    #[test]
    fn the_mii_data_archive_takes_a_dumped_resource_file() {
        let dir = std::env::temp_dir().join(format!("zakuro-mii-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("sysdata")).unwrap();
        let dumped: Vec<u8> = (0..0x2000u32).map(|i| (i * 7) as u8).collect();
        std::fs::write(dir.join("sysdata/CFL_Res.dat"), &dumped).unwrap();
        let resource = |image: Vec<u8>| {
            let romfs = RomFs::parse_level3(&image, 0).expect("the archive should be a RomFS");
            let entry = romfs.lookup("CFL_Res.dat").expect("the resource file should exist");
            let start = romfs.file_data_offset(&entry) as usize;
            image[start..start + entry.data_size as usize].to_vec()
        };
        assert_eq!(resource(mii_data(Some(&dir))), dumped);
        let placeholder = vec![0x5Au8; 0x800];
        std::fs::write(dir.join("sysdata/CFL_Res.placeholder.dat"), &placeholder).unwrap();
        assert_eq!(resource(mii_data(Some(&dir))), dumped);
        std::fs::remove_file(dir.join("sysdata/CFL_Res.dat")).unwrap();
        assert_eq!(resource(mii_data(Some(&dir))), placeholder);
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(resource(mii_data(Some(&dir))).iter().all(|&byte| byte == 0));
    }

    #[test]
    fn the_region_manifest_is_a_readable_archive() {
        let image = region_manifest();
        let romfs = RomFs::parse_level3(&image, 0).expect("the manifest should be a RomFS");

        let entry = romfs
            .lookup("US/country_LZ.bin")
            .expect("the US country table should exist");
        let start = romfs.file_data_offset(&entry) as usize;
        let raw = &image[start..start + entry.data_size as usize];
        let decompressed = lz11_decompress(raw);

        assert_eq!(u32::from_le_bytes(decompressed[0..4].try_into().unwrap()), 1);
        assert_eq!(decompressed[4..8], [0, 0, 0, 49]);

        romfs
            .lookup("US/49_LZ.bin")
            .expect("the US division table should exist");
    }

    #[test]
    fn entries_are_the_documented_size() {
        let countries = [(49u8, "United States")];
        let list = country_list(&countries);
        assert_eq!(list.len(), 2 * (4 + 0x83C) + 16 + 4);

        let divisions = division_list(49, "United States");
        assert_eq!(divisions.len(), 2 * (4 + 0x818) + 16 + 4);
    }

    #[test]
    fn the_bad_word_list_is_a_readable_archive() {
        let image = bad_word_list();
        RomFs::parse_level3(&image, 0).expect("the word list should be a RomFS");
    }
}
