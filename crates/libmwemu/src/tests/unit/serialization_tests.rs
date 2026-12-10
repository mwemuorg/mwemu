use minidump::{Minidump, MinidumpModuleList, Module};
use rs_header::pe::pe32::PE32;
use rs_header::pe::pe64::PE64;
use std::io::{self, ErrorKind};
use std::path::PathBuf;
use std::{env, fs, thread};
use tempdir::TempDir;

use crate::api::windows::policy::ApiMode;
use crate::arch::Arch;
use crate::maps::mem64::Permission;
use crate::serialization::Serialization;
use crate::serialization::native::{NativeSnapshotV3, NativeSnapshotV4, NativeSnapshotV5};
use crate::tests::helpers::{self, roundtrip_snapshot};
use crate::{emu_aarch64, emu32, emu64};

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
    Ok(())
}

#[test]
fn snapshots_report_truncated_embedded_pe_headers() {
    let dir = TempDir::new("mwemu_embedded_pe").unwrap();
    let dump = dir.path().join("embedded.dmp");
    let dump = dump.to_str().unwrap();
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

        // Keep the machine field so the minidump reader can select the right PE parser.
        let partial = &raw[..nt_offset as usize + size_of::<u32>() + size_of::<u16>()];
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

        emu.filename = name.into();
        emu.cfg.exe_name = name.into();
        let map = emu
            .maps
            .create_map(
                "embedded.pe",
                0x400000,
                partial.len() as u64,
                Permission::READ,
            )
            .unwrap();
        map.memcpy(partial, partial.len());
        Serialization::dump_to_minidump(&emu, dump).unwrap();
        let error = Serialization::load(dump)
            .err()
            .expect("invalid minidump module");
        assert_eq!(error.kind(), ErrorKind::InvalidData);
        assert!(error.to_string().contains(name), "{error}");
        assert!(error.to_string().contains("COFF header"), "{error}");
    }
}
