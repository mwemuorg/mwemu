use std::fs;

use crate::debug::script::Script;
use crate::emu64;
use crate::maps::mem64::Permission;
use tempfile::tempdir;

// Tests for maps operations
// Note: Direct alloc operations require complex initialization

#[test]
fn test_filename_to_mapname() {
    let emu = emu64();

    let mapname = emu.filename_to_mapname("test.exe");
    assert!(!mapname.is_empty());
}

#[test]
fn test_filename_to_mapname_with_path() {
    let emu = emu64();

    let mapname = emu.filename_to_mapname("/path/to/binary.exe");
    assert!(!mapname.is_empty());
}

#[test]
fn test_get_base_addr_initially_none() {
    let emu = emu64();

    // Base address might be None initially
    let base = emu.get_base_addr();
    // Just verify it doesn't crash
}

#[test]
fn test_maps_structure_exists() {
    let emu = emu64();

    // Verify maps structure exists
    let _maps = &emu.maps;
}

#[test]
fn debugger_writes_and_searches_complete_byte_patterns() {
    let mut emu = emu64();
    let dir = tempdir().unwrap();
    let path = dir.path().join("commands");
    fs::write(
        &path,
        "  ; allocate\n  \nmca probe 0x20000 0x10\nmwb 0x20002 a1 b2 c3\nmwb 0x20008 a1 b2\nset 42\nif result == 0x2a\nmw 10 byte ptr [0x2000e]\nendif\n",
    )
    .unwrap();
    let mut script = Script::new();
    script.load(path.to_str().unwrap()).unwrap();
    script.run(&mut emu).unwrap();
    let maps = &mut emu.maps;
    assert_eq!(maps.read_dword(0x20002), Some(0x00c3_b2a1));
    assert_eq!(maps.search_spaced_bytes_from("a1 b2", 0x20004), 0x20008);
    assert_eq!(maps.search_spaced_bytes_from_bw("a1 b2", 0x20004), 0x20002);
    for invalid in ["", "a1 zz"] {
        assert!(maps.search_spaced_bytes(invalid, "probe").is_empty());
        assert!(maps.search_spaced_bytes_in_all(invalid).is_empty());
        assert!(!maps.write_spaced_bytes(0x20000, invalid));
    }
    assert_eq!(maps.read_word(0x20000), Some(0));
    assert_eq!(maps.read_byte(0x2000e), Some(10));
    assert!(!maps.write_spaced_bytes(0x2000f, "ff ff"));
    assert_eq!(maps.read_byte(0x2000f), Some(0));
}

#[test]
fn map_search_matches_byte_reads_across_protection_and_vector_boundaries() {
    const BASE: u64 = 0x20000;
    let mut emu = emu64();
    let maps = &mut emu.maps;
    let mut bytes = [b'a'; 128];
    bytes[63] = 0;
    let storage = maps
        .create_shared_storage([b"prefix".as_slice(), &bytes, b"suffix"].concat())
        .unwrap();
    maps.create_shared_view(
        "view",
        BASE,
        bytes.len() as u64,
        storage,
        b"prefix".len() as u64,
        Permission::READ_WRITE,
    )
    .unwrap();
    let map = maps.get_map_by_name_mut("view").unwrap();
    assert!(map.set_permission_range(BASE + 32, 32, Permission::READ));
    assert!(map.set_permission_range(BASE + 66, 4, Permission::EXECUTE));

    for pattern in [
        b"a".as_slice(),
        b"aaa",
        b"aa\0aa",
        &[b'a'; 33],
        &[b'a'; 130],
        b"suffix",
    ] {
        let map = maps.get_map_by_name("view").unwrap();
        let expected: Vec<_> = (BASE..map.get_bottom())
            .filter(|&addr| {
                map.can_read_range(addr, pattern.len())
                    && pattern
                        .iter()
                        .enumerate()
                        .all(|(i, b)| map.read_byte(addr + i as u64) == *b)
            })
            .collect();
        let hex = pattern
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<Vec<_>>()
            .join(" ");
        assert_eq!(maps.search_bytes(pattern.to_vec(), "view"), expected);
        for start in BASE..map.get_bottom() {
            assert_eq!(
                maps.search_spaced_bytes_from(&hex, start),
                expected.iter().copied().find(|&a| a >= start).unwrap_or(0)
            );
            assert_eq!(
                maps.search_spaced_bytes_from_bw(&hex, start),
                expected
                    .iter()
                    .rev()
                    .copied()
                    .find(|&a| a <= start)
                    .unwrap_or(0)
            );
        }
    }
}

#[test]
fn all_map_search_limits_candidate_starts_and_preserves_overlaps() {
    const LIMIT: u64 = 0x7000_0000;
    let mut emu = emu64();
    let maps = &mut emu.maps;
    maps.create_map("edge", LIMIT - 2, 5, Permission::READ_WRITE)
        .unwrap();
    assert!(maps.write_bytes(LIMIT - 2, b"aaaaa"));
    assert_eq!(
        maps.search_spaced_bytes_in_all("61 61 61"),
        [LIMIT - 2, LIMIT - 1]
    );
    assert_eq!(
        maps.search_string("aaa", "edge"),
        Some(vec![LIMIT - 2, LIMIT - 1, LIMIT])
    );
}

#[test]
fn script_map_commands_report_errors_and_keep_existing_memory() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("script");
    let mut emu = emu64();
    emu.running_script = false;
    emu.maps
        .create_map("existing", 0x20000, 8, Permission::READ_WRITE)
        .unwrap();
    for command in [
        "mca overlap 0x20004 16",
        "mc existing 8",
        "ml missing missing.bin",
        "md5 missing",
        "mwb",
        "mwb 0x20000",
        "mwb unknown ff",
    ] {
        fs::write(&path, format!("; test\n{command}\nmwb 0x20000 ff\n")).unwrap();
        let mut script = Script::new();
        script.load(path.to_str().unwrap()).unwrap();
        assert!(
            script.run(&mut emu).unwrap_err().starts_with("line 2:"),
            "{command}"
        );
        assert!(!emu.running_script);
        assert_eq!(emu.maps.read_byte(0x20000), Some(0));
    }
    assert!(emu.maps.get_map_by_name("overlap").is_none());
    assert!(
        Script::new()
            .load(dir.path().join("missing").to_str().unwrap())
            .is_err()
    );
}

#[test]
fn debugger_file_load_preserves_map_extent_and_checks_permissions() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("MiXeD.bin");
    fs::write(&path, b"abc").unwrap();
    let filename = path.to_str().unwrap();
    let mut emu = emu64();
    let maps = &mut emu.maps;
    maps.create_map("buffer", 0x20000, 8, Permission::READ_WRITE)
        .unwrap();
    maps.create_map("next", 0x20008, 8, Permission::READ)
        .unwrap();
    assert!(maps.fill_range(0x20000, 0xff, 8));
    maps.load_file_into_map("buffer", filename, 2).unwrap();
    assert!(maps.load_file_into_map("buffer", filename, 6).is_err());
    assert!(maps.load_file_into_map("next", filename, 0).is_err());
    assert_eq!(
        maps.read_bytes(0x20000, 8).as_ref(),
        b"\xff\xffabc\xff\xff\xff"
    );
    assert_eq!(maps.get_map_by_name("buffer").unwrap().size(), 8);
}
