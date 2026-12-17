use minidump::format::MINIDUMP_STREAM_TYPE;
use minidump::{Minidump, MinidumpModuleList, Module};
use rs_header::pe::pe32::PE32;
use rs_header::pe::pe64::PE64;
use std::io::{self, ErrorKind};
use std::path::PathBuf;
use std::{env, fs, thread};
use tempdir::TempDir;

use crate::api::windows::policy::ApiMode;
use crate::arch::Arch;
use crate::emu::Emu;
use crate::maps::mem64::Permission;
use crate::serialization::Serialization;
use crate::serialization::native::{NativeSnapshotV3, NativeSnapshotV4, NativeSnapshotV5};
use crate::tests::helpers::{self, roundtrip_snapshot};
use crate::{emu_aarch64, emu32, emu64};

const IMAGE_BASE: u64 = 0x0040_0000;
const SIGNATURE_AND_MACHINE: usize = size_of::<u32>() + size_of::<u16>();
const ELF64_AARCH64_ADD: &[u8] = include_bytes!("../fixtures/elf64_aarch64_add.bin");

fn write_tmp(name: &str, bytes: &[u8]) -> PathBuf {
    let path = env::temp_dir().join(name);
    fs::write(&path, bytes).unwrap();
    path
}

#[test]
fn test_x86_64_native_serialization_roundtrip() {
    let handle = thread::Builder::new()
        .stack_size(1024 * 29055)
        .spawn(|| {
            helpers::setup();

            let mut emu = emu64();
            emu.regs_mut().rax = 0x1122_3344_5566_7788;
            emu.regs_mut().rbx = 0xAABB_CCDD_EEFF_0011;
            emu.regs_mut().rsp = 0x200800;
            emu.regs_mut().rip = 0x401000;
            emu.flags_mut().load(0x246);

            let stack_map = emu
                .maps
                .create_map("stack", 0x200000, 0x2000, Permission::READ_WRITE)
                .unwrap();
            stack_map.memcpy(&vec![0x41; 0x200], 0x200);

            let serialized = Serialization::serialize(&emu).expect("serialize test snapshot");
            let loaded = Serialization::deserialize(&serialized).expect("restore test snapshot");

            assert!(loaded.cfg.is_x64());
            assert_eq!(loaded.regs().rax, 0x1122_3344_5566_7788);
            assert_eq!(loaded.regs().rbx, 0xAABB_CCDD_EEFF_0011);
            assert_eq!(loaded.regs().rsp, 0x200800);
            assert_eq!(loaded.regs().rip, 0x401000);
            assert_eq!(loaded.flags_snapshot().dump(), 0x246);
            assert_eq!(loaded.maps.read_byte(0x200010), Some(0x41));
        })
        .unwrap();
    handle.join().unwrap();
}

#[test]
fn test_emu_config_preserved() {
    let mut emu = emu64();

    emu.cfg.verbose = 3;
    emu.cfg.arch = Arch::X86_64;

    // Verify config can be set
    assert_eq!(emu.cfg.verbose, 3);
    assert!(emu.cfg.is_x64());
}

#[test]
fn test_emu_registers_basic() {
    let mut emu = emu64();

    // Set up some state
    emu.regs_mut().rax = 0x123456789ABCDEF0;
    emu.regs_mut().rbx = 0xFEDCBA9876543210;
    emu.regs_mut().rip = 0x400000;

    // Verify state
    assert_eq!(emu.regs().rax, 0x123456789ABCDEF0);
    assert_eq!(emu.regs().rbx, 0xFEDCBA9876543210);
    assert_eq!(emu.regs().rip, 0x400000);
}

#[test]
fn test_emu_32bit_registers() {
    let mut emu = emu32();

    emu.regs_mut().set_eax(0x12345678);
    emu.regs_mut().set_ebx(0xABCDEF00);

    assert_eq!(emu.regs().get_eax(), 0x12345678);
    assert_eq!(emu.regs().get_ebx(), 0xABCDEF00);
}

#[test]
fn test_x64_minidump_roundtrip() {
    let temp_dir = TempDir::new("mwemu_minidump_x64").unwrap();
    let dump_path = temp_dir.path().join("sample64.dmp");

    let mut emu = emu64();
    emu.filename = "sample.exe".to_string();
    emu.cfg.exe_name = "sample.exe".to_string();

    let header = PE64::parse("sample.exe", helpers::LOADER64)
        .unwrap()
        .headers(helpers::LOADER64);
    let pe_map = emu
        .maps
        .create_map("sample.pe", 0x400000, 0x1000, Permission::READ_WRITE)
        .unwrap();
    pe_map.memcpy(header, header.len());

    let text_map = emu
        .maps
        .create_map("sample.text", 0x401000, 0x1000, Permission::READ_EXECUTE)
        .unwrap();
    text_map.memcpy(&vec![0x90; 0x100], 0x100);

    let stack_map = emu
        .maps
        .create_map("stack", 0x200000, 0x2000, Permission::READ_WRITE)
        .unwrap();
    stack_map.memcpy(&vec![0x41; 0x200], 0x200);

    emu.regs_mut().rax = 0x1122_3344_5566_7788;
    emu.regs_mut().rbp = 0x200900;
    emu.regs_mut().rsp = 0x200800;
    emu.regs_mut().rip = 0x401020;
    emu.flags_mut().load(0x246);

    Serialization::dump_to_minidump(&emu, dump_path.to_str().unwrap()).unwrap();

    let dump = Minidump::read_path(&dump_path).unwrap();
    let modules = dump.get_stream::<MinidumpModuleList>().unwrap();
    assert_eq!(modules.iter().count(), 1);
    let module = modules.iter().next().unwrap();
    assert_eq!(module.base_address(), 0x400000);
    assert_eq!(module.name.to_string(), "sample.exe");

    let loaded = Serialization::load_from_minidump(dump_path.to_str().unwrap())
        .expect("restore test snapshot");
    assert!(loaded.cfg.is_x64());
    assert_eq!(loaded.regs().rax, 0x1122_3344_5566_7788);
    assert_eq!(loaded.regs().rbp, 0x200900);
    assert_eq!(loaded.regs().rsp, 0x200800);
    assert_eq!(loaded.regs().rip, 0x401020);
    assert_eq!(loaded.flags_snapshot().dump(), 0x246);
    assert_eq!(loaded.maps.read_byte(0x200010), Some(0x41));
    assert!(loaded.pe64.is_some());
}

#[test]
fn test_x86_minidump_roundtrip() {
    let temp_dir = TempDir::new("mwemu_minidump_x86").unwrap();
    let dump_path = temp_dir.path().join("sample32.dmp");

    let mut emu = emu32();
    emu.filename = "sample32.exe".to_string();
    emu.cfg.exe_name = "sample32.exe".to_string();

    let header = PE32::parse("sample.exe", helpers::LOADER32)
        .unwrap()
        .headers(helpers::LOADER32);
    let pe_map = emu
        .maps
        .create_map("sample32.pe", 0x0040_0000, 0x1000, Permission::READ_WRITE)
        .unwrap();
    pe_map.memcpy(header, header.len());

    let stack_map = emu
        .maps
        .create_map("stack", 0x0010_0000, 0x2000, Permission::READ_WRITE)
        .unwrap();
    stack_map.memcpy(&vec![0x24; 0x200], 0x200);

    emu.regs_mut().set_eax(0x1234_5678);
    emu.regs_mut().set_ebp(0x0010_0900);
    emu.regs_mut().set_esp(0x0010_0800);
    emu.regs_mut().set_eip(0x0040_1020);
    emu.flags_mut().load(0x202);

    Serialization::dump_to_minidump(&emu, dump_path.to_str().unwrap()).unwrap();

    let loaded = Serialization::load_from_minidump(dump_path.to_str().unwrap())
        .expect("restore test snapshot");
    assert!(!loaded.cfg.is_x64());
    assert_eq!(loaded.regs().get_eax(), 0x1234_5678);
    assert_eq!(loaded.regs().get_ebp(), 0x0010_0900);
    assert_eq!(loaded.regs().get_esp(), 0x0010_0800);
    assert_eq!(loaded.regs().get_eip(), 0x0040_1020);
    assert_eq!(loaded.flags_snapshot().dump(), 0x202);
    assert_eq!(loaded.maps.read_byte(0x0010_0010), Some(0x24));
    assert!(loaded.pe32.is_some());
}

#[test]
fn test_aarch64_minidump_roundtrip() {
    let temp_dir = TempDir::new("mwemu_minidump_aarch64_rt").unwrap();
    let dump_path = temp_dir.path().join("sample_aarch64.dmp");

    let mut emu = emu_aarch64();
    emu.init_cpu();
    emu.filename = "sample_aarch64.exe".to_string();

    emu.regs_aarch64_mut().x[0] = 0x1122_3344_5566_7788;
    emu.regs_aarch64_mut().x[1] = 0xAABB_CCDD_EEFF_0011;
    emu.regs_aarch64_mut().x[29] = 0x200900; // fp
    emu.regs_aarch64_mut().x[30] = 0x401004; // lr
    emu.regs_aarch64_mut().sp = 0x200800;
    emu.regs_aarch64_mut().pc = 0x401000;
    emu.regs_aarch64_mut().nzcv.n = true;
    emu.regs_aarch64_mut().nzcv.z = false;
    emu.regs_aarch64_mut().nzcv.c = true;
    emu.regs_aarch64_mut().nzcv.v = false;
    emu.regs_aarch64_mut().v[0] = 0x0011_2233_4455_6677_8899_AABB_CCDD_EEFF;

    let stack_map = emu
        .maps
        .create_map("test_stack", 0x200000, 0x2000, Permission::READ_WRITE)
        .unwrap();
    stack_map.memcpy(&vec![0x55; 0x200], 0x200);

    Serialization::dump_to_minidump(&emu, dump_path.to_str().unwrap()).unwrap();

    // Validate dump is parseable by the minidump crate
    let dump = Minidump::read_path(&dump_path).unwrap();
    let sys_info = dump.get_stream::<minidump::MinidumpSystemInfo>().unwrap();
    assert!(matches!(sys_info.cpu, minidump::system_info::Cpu::Arm64));

    // Import back and verify register state
    let loaded = Serialization::load_from_minidump(dump_path.to_str().unwrap())
        .expect("restore test snapshot");
    assert!(loaded.cfg.arch.is_aarch64());
    assert_eq!(loaded.regs_aarch64().x[0], 0x1122_3344_5566_7788);
    assert_eq!(loaded.regs_aarch64().x[1], 0xAABB_CCDD_EEFF_0011);
    assert_eq!(loaded.regs_aarch64().x[29], 0x200900);
    assert_eq!(loaded.regs_aarch64().x[30], 0x401004);
    assert_eq!(loaded.regs_aarch64().sp, 0x200800);
    assert_eq!(loaded.regs_aarch64().pc, 0x401000);
    assert!(loaded.regs_aarch64().nzcv.n);
    assert!(!loaded.regs_aarch64().nzcv.z);
    assert!(loaded.regs_aarch64().nzcv.c);
    assert!(!loaded.regs_aarch64().nzcv.v);
    assert_eq!(
        loaded.regs_aarch64().v[0],
        0x0011_2233_4455_6677_8899_AABB_CCDD_EEFF
    );
    assert_eq!(loaded.maps.read_byte(0x200010), Some(0x55));
}

#[test]
fn test_aarch64_native_serialization_fixture_roundtrip() {
    let handle = thread::Builder::new()
        .stack_size(1024 * 29055)
        .spawn(|| {
            helpers::setup();

            let path = write_tmp(
                "mwemu_test_serialize_elf64_aarch64_add.bin",
                ELF64_AARCH64_ADD,
            );

            let mut emu = emu_aarch64();
            emu.load_code(path.to_str().unwrap());

            emu.step();
            emu.step();
            emu.step();
            assert_eq!(emu.regs_aarch64().x[2], 2);

            let serialized = Serialization::serialize(&emu).expect("serialize test snapshot");
            let loaded = Serialization::deserialize(&serialized).expect("restore test snapshot");

            assert!(loaded.cfg.arch.is_aarch64());
            assert_eq!(loaded.regs_aarch64().x[2], 2);
            assert_eq!(loaded.regs_aarch64().pc, emu.regs_aarch64().pc);
        })
        .unwrap();
    handle.join().unwrap();
}

#[test]
fn test_aarch64_minidump_fixture_roundtrip() {
    let handle = thread::Builder::new()
        .stack_size(1024 * 29055)
        .spawn(|| {
            helpers::setup();

            let sample_path = write_tmp(
                "mwemu_test_minidump_elf64_aarch64_add.bin",
                ELF64_AARCH64_ADD,
            );
            let temp_dir = TempDir::new("mwemu_minidump_aarch64_future").unwrap();
            let dump_path = temp_dir.path().join("elf64_aarch64_add.dmp");

            let mut emu = emu_aarch64();
            emu.load_code(sample_path.to_str().unwrap());

            emu.step();
            emu.step();
            emu.step();
            assert_eq!(emu.regs_aarch64().x[2], 2);

            Serialization::dump_to_minidump(&emu, dump_path.to_str().unwrap()).unwrap();
            let loaded = Serialization::load_from_minidump(dump_path.to_str().unwrap())
                .expect("restore test snapshot");

            assert!(loaded.cfg.arch.is_aarch64());
            assert_eq!(loaded.regs_aarch64().x[2], 2);
            assert_eq!(loaded.regs_aarch64().pc, emu.regs_aarch64().pc);
        })
        .unwrap();
    handle.join().unwrap();
}

#[test]
fn native_v3_snapshot_preserves_banzai_without_selecting_api_mode() {
    for skip in [false, true] {
        let mut emu = emu64();
        emu.cfg.skip_unimplemented = skip;
        emu.regs_mut().rax = 42;
        let mut bytes = b"MWEMU\0\x03\0".to_vec();
        bytes.extend(bitcode::serialize(&NativeSnapshotV3::from(&emu)).unwrap());
        let restored = Serialization::deserialize(&bytes).expect("restore test snapshot");
        assert_eq!(restored.regs().rax, 42);
        assert_eq!(restored.api_mode(), ApiMode::Strict);
        assert!(restored.api_policy.last_outcome.is_none());
    }
}

#[test]
fn native_v4_snapshot_loads_without_unix_fault_state() {
    let mut emu = emu64();
    emu.set_api_mode(ApiMode::SimulateFail);
    emu.regs_mut().rax = 42;
    let mut bytes = b"MWEMU\0\x04\0".to_vec();
    bytes.extend(bitcode::serialize(&NativeSnapshotV4::from(&emu)).unwrap());
    let restored = Serialization::deserialize(&bytes).expect("restore test snapshot");
    assert_eq!(restored.regs().rax, 42);
    assert_eq!(restored.api_mode(), ApiMode::SimulateFail);
    assert!(restored.unix_api.fault.is_none());
}

#[test]
fn experimental_native_snapshot_versions_are_rejected() {
    for version in 6..=12 {
        let mut header = *b"MWEMU\0\0\0";
        header[6] = version;
        let error = Serialization::deserialize(&header).err().unwrap();
        assert_eq!(error.kind(), ErrorKind::InvalidData);
        assert!(
            error
                .to_string()
                .contains("unsupported native snapshot version")
        );
    }
}

#[test]
fn native_snapshot_resumes_the_random_stream() {
    for seed in [None, Some(42)] {
        let mut emu = emu64();
        if let Some(seed) = seed {
            emu.set_seed(seed);
        }
        for _ in 0..33 {
            emu.random_u64();
        }
        let mut restored = roundtrip_snapshot(&emu);
        restored.apply_cfg_seed();
        for _ in 0..67 {
            assert_eq!(restored.random_u64(), emu.random_u64());
        }
    }
}

#[test]
fn unstable_snapshot_identifies_its_layout_and_restores_fls_callbacks() {
    let mut emu = emu64();
    let callback = 0x1_0000_1000;
    emu.windows_fls_slots = vec![None, Some(0), None, Some(callback)];
    *emu.fls_mut() = vec![0, 11, 0, 33];
    let bytes = Serialization::serialize(&emu).expect("serialize test snapshot");
    assert!(bytes.starts_with(b"MWEMU\0UNSTABLE\0"));
    let restored = Serialization::deserialize(&bytes).expect("restore test snapshot");
    assert_eq!(restored.windows_fls_slots, emu.windows_fls_slots);
    assert_eq!(restored.fls(), emu.fls());
}

#[test]
fn snapshot_readers_report_io_and_format_errors() -> io::Result<()> {
    let dir = TempDir::new("mwemu_snapshot_read")?;
    let path = dir.path().join("guest.bin");
    let filename = path.to_str().unwrap();
    let missing = Serialization::load(filename).err().expect("missing file");
    assert_eq!(missing.kind(), ErrorKind::NotFound);

    fs::write(&path, [])?;
    let invalid = Serialization::load(filename).err().expect("empty snapshot");
    assert_eq!(invalid.kind(), ErrorKind::InvalidData);

    let bytes = Serialization::serialize(&emu64())?;
    fs::write(&path, bytes)?;
    assert!(Serialization::load(filename)?.cfg.is_x64());
    let wrong_format = Serialization::load_from_minidump(filename)
        .err()
        .expect("native snapshot");
    assert_eq!(wrong_format.kind(), ErrorKind::InvalidData);

    fs::write(&path, b"MDMP")?;
    let truncated = Serialization::load(filename).err().expect("truncated dump");
    assert_eq!(truncated.kind(), ErrorKind::InvalidData);
    Ok(())
}

#[test]
fn native_snapshots_report_truncated_embedded_pe_headers() {
    let name = "embedded.exe";
    for (is64, raw) in [(false, helpers::LOADER32), (true, helpers::LOADER64)] {
        let mut emu = if is64 { emu64() } else { emu32() };
        let nt_offset = if is64 {
            let pe = PE64::parse(name, raw).unwrap();
            let offset = pe.dos.e_lfanew;
            emu.pe64 = Some(pe);
            emu.pe64_raw = Some(raw.to_vec());
            offset
        } else {
            let pe = PE32::parse(name, raw).unwrap();
            let offset = pe.dos.e_lfanew;
            emu.pe32 = Some(pe);
            emu.pe32_raw = Some(raw.to_vec());
            offset
        };
        let valid = Serialization::serialize(&emu).unwrap();
        let restored = Serialization::deserialize(&valid).unwrap();
        assert_eq!(
            restored.pe32_raw.or(restored.pe64_raw).as_deref(),
            Some(raw)
        );

        let partial = &raw[..nt_offset as usize + SIGNATURE_AND_MACHINE];
        if is64 {
            emu.pe64_raw = Some(partial.to_vec());
        } else {
            emu.pe32_raw = Some(partial.to_vec());
        }
        let current = Serialization::serialize(&emu).unwrap();
        let mut v5 = b"MWEMU\0\x05\0".to_vec();
        v5.extend(bitcode::serialize(&NativeSnapshotV5::from(&emu)).unwrap());
        for bytes in [current, v5] {
            let error = Serialization::deserialize(&bytes)
                .err()
                .expect("invalid embedded PE");
            assert_eq!(error.kind(), ErrorKind::InvalidData);
            assert!(error.to_string().contains(name), "{error}");
            assert!(error.to_string().contains("COFF header"), "{error}");
        }
    }
}

fn map_dump_module(emu: &mut Emu, name: &str, base: u64, bytes: &[u8]) {
    let map = emu
        .maps
        .create_map(name, base, bytes.len() as u64, Permission::READ_EXECUTE)
        .unwrap();
    map.memcpy(bytes, bytes.len());
}

#[test]
fn minidump_keeps_captured_memory_and_context_without_complete_pe_headers() {
    const IMAGE_NAME: &str = "embedded.exe";

    let dir = TempDir::new("mwemu_partial_module").unwrap();
    let path = dir.path().join("partial.dmp");
    let path = path.to_str().unwrap();
    for (is64, raw) in [(false, helpers::LOADER32), (true, helpers::LOADER64)] {
        let nt_offset = if is64 {
            PE64::parse(IMAGE_NAME, raw).unwrap().dos.e_lfanew
        } else {
            PE32::parse(IMAGE_NAME, raw).unwrap().dos.e_lfanew
        };
        let through_machine = nt_offset as usize + SIGNATURE_AND_MACHINE;
        for partial in [&raw[..b"MZ".len()], &raw[..through_machine]] {
            let mut emu = if is64 { emu64() } else { emu32() };
            emu.filename = IMAGE_NAME.into();
            emu.regs_mut().rip = IMAGE_BASE;
            map_dump_module(&mut emu, "embedded.pe", IMAGE_BASE, partial);
            Serialization::dump_to_minidump(&emu, path).unwrap();

            let restored = Serialization::load(path).unwrap();
            assert_eq!(restored.cfg.is_x64(), is64);
            assert_eq!(restored.pc(), IMAGE_BASE);
            assert_eq!(restored.filename, IMAGE_NAME);
            assert_eq!(restored.maps.read_bytes(IMAGE_BASE, partial.len()), partial);
            assert!(restored.maps.get_map_by_name(IMAGE_NAME).is_some());
            assert!(restored.pe32.is_none() && restored.pe64.is_none());
            assert!(restored.pe32_raw.is_none() && restored.pe64_raw.is_none());
        }
    }
}

#[test]
fn minidump_keeps_the_main_image_separate_from_partial_or_complete_dlls() {
    const DLL_BASE: u64 = 0x0020_0000;

    let dir = TempDir::new("mwemu_module_list").unwrap();
    let path = dir.path().join("modules.dmp");
    let path = path.to_str().unwrap();
    let full = helpers::LOADER64;
    let partial = &full[..b"MZ".len()];
    for (image, dll) in [(full, partial), (partial, full), (full, full)] {
        let mut emu = emu64();
        emu.filename = "app.exe".into();
        map_dump_module(&mut emu, "app.pe", IMAGE_BASE, image);
        map_dump_module(&mut emu, "helper.pe", DLL_BASE, dll);
        Serialization::dump_to_minidump(&emu, path).unwrap();
        let restored = Serialization::load_from_minidump(path).unwrap();
        assert_eq!(restored.filename, "app.exe");
        assert_eq!(restored.base, IMAGE_BASE);
        assert_eq!(restored.pe64.is_some(), image == full);
        assert_eq!(
            restored.pe64_raw.as_deref(),
            (image == full).then_some(image)
        );
        assert_eq!(restored.maps.read_bytes(DLL_BASE, dll.len()), dll);
        assert!(restored.maps.get_map_by_name("helper.dll").is_some());
    }
}

#[test]
fn minidump_restores_only_the_captured_part_of_a_larger_region() {
    const IMAGE_NAME: &str = "partial.exe";
    const CAPTURE_SIZE: u32 = b"MZ".len() as u32;

    let dir = TempDir::new("mwemu_sparse_region").unwrap();
    let path = dir.path().join("partial.dmp");
    let path = path.to_str().unwrap();
    let mut emu = emu64();
    emu.filename = IMAGE_NAME.into();
    map_dump_module(&mut emu, "partial.pe", IMAGE_BASE, helpers::LOADER64);
    Serialization::dump_to_minidump(&emu, path).unwrap();

    // Keep the full virtual range in MemoryInfoList, but capture only a fragment
    // in the first MemoryList descriptor (address, byte count, data RVA).
    let mut bytes = fs::read(path).unwrap();
    let dump = Minidump::read(bytes.as_slice()).unwrap();
    let list = dump
        .all_streams()
        .find(|entry| entry.stream_type == MINIDUMP_STREAM_TYPE::MemoryListStream as u32)
        .unwrap();
    let descriptor = list.location.rva as usize + size_of::<u32>();
    let size = descriptor + size_of::<u64>();
    let rva = size + size_of::<u32>();
    let data = u32::from_le_bytes(bytes[rva..rva + size_of::<u32>()].try_into().unwrap());
    bytes[size..rva].copy_from_slice(&CAPTURE_SIZE.to_le_bytes());
    for offset in [0, CAPTURE_SIZE] {
        let start = IMAGE_BASE + offset as u64;
        bytes[descriptor..size].copy_from_slice(&start.to_le_bytes());
        bytes[rva..rva + size_of::<u32>()].copy_from_slice(&(data + offset).to_le_bytes());
        fs::write(path, &bytes).unwrap();

        let restored = Serialization::load(path).unwrap();
        let fragment = restored
            .maps
            .get_mem_by_addr(start)
            .expect("captured memory");
        assert_eq!(fragment.get_base(), start);
        assert_eq!(fragment.get_bottom(), start + CAPTURE_SIZE as u64);
        assert_eq!(fragment.permission(), Permission::READ_EXECUTE);
        assert_eq!(restored.maps.read_word(start), emu.maps.read_word(start));
        assert!(
            restored
                .maps
                .read_byte(start + CAPTURE_SIZE as u64)
                .is_none()
        );
        assert!(restored.pe64.is_none());
    }
}
