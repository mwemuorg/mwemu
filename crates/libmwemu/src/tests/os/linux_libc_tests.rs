//! Linux libc contracts after the emulator consumes the return address.

use rs_header::elf::elf64::Elf64;

use super::unix_api_helpers::{
    LINUX_ARCHES, aarch64_env, linux_env, put_str, ret, scratch, set_args, stdout_text,
};
use crate::api::abi::ArgumentFault;
use crate::api::linux::libc::gateway;
use crate::api::unix::ApiStopReason;
use crate::api::{linux, unix};
use crate::arch::{Arch, OperatingSystem};
use crate::emu::Emu;
use crate::maps::mem64::Permission;
use crate::maps::virtual_memory::PAGE_SIZE;
use crate::syscall::linux::constants::errors::{EINVAL, ENOMEM, ENOSYS, EOVERFLOW, ERANGE};
use crate::syscall::linux::constants::syscalls::{NR32_GETPID, NR64_GETPID, NRA64_GETPID};
use crate::tests::helpers::{roundtrip_snapshot, setup};
use crate::threading::process::exit_status;
use crate::windows::constants::memory::LIBS64_MIN;
use crate::{emu_aarch64, emu32, emu64};

const MAP_PRIVATE: u64 = 2;
const MAP_ANONYMOUS: u64 = 0x20;
const READ_WRITE: u64 = Permission::READ_WRITE.bits() as u64;

fn invoke(emu: &mut Emu, name: &str, args: &[u64]) -> u64 {
    set_args(emu, args);
    gateway(name, emu);
    assert!(!emu.api_stopped(), "{name} on {:?}", emu.cfg.arch);
    ret(emu)
}

fn assert_errno(emu: &mut Emu, error: u64) {
    let address = invoke(emu, "__errno_location", &[]);
    assert_eq!(
        emu.maps.read_dword(address),
        Some(error.wrapping_neg() as u32)
    );
}

#[test]
fn integer_varargs_follow_guest_widths_and_default_promotions() {
    const WIDE: u64 = 0x1234_5678_89ab_cdef;
    for arch in LINUX_ARCHES {
        let (mut emu, fmt) = linux_env(arch);
        put_str(&mut emu, fmt, "%lld %d %zu %ld %hhd %*d %05d");
        let mut words = vec![fmt, WIDE];
        if arch == Arch::X86 {
            words.push(WIDE >> u32::BITS);
        }
        words.extend([
            u32::MAX as u64,
            42,
            (-3i64) as u64,
            255,
            (-4i32) as u64,
            5,
            (-2i32) as u64,
        ]);
        let result = invoke(&mut emu, "printf", &words);
        let expected = format!("{WIDE} -1 42 -3 -1 5    -0002");
        assert_eq!(stdout_text(&emu), expected, "{arch:?}");
        assert_eq!(result, expected.len() as u64);
    }
}

#[test]
fn time_and_integer_conversions_write_guest_words_and_return_wide_values() {
    const CANARY: u32 = 0x1234_5678;
    const WIDE: u64 = 4_294_967_297;
    for arch in LINUX_ARCHES {
        let (mut emu, source) = linux_env(arch);
        let out = source + 0x100;
        let width = if arch == Arch::X86 { 4 } else { 8 };
        let read_word = |emu: &Emu| {
            if arch == Arch::X86 {
                emu.maps.read_dword(out).map(u64::from)
            } else {
                emu.maps.read_qword(out)
            }
        };
        assert!(emu.maps.write_dword(out + width, CANARY));
        let now = invoke(&mut emu, "time", &[out]);
        assert_eq!(read_word(&emu), Some(now));
        assert_eq!(emu.maps.read_dword(out + width), Some(CANARY));
        put_str(&mut emu, source, "4294967297!");
        let args = [source, out, 10];
        let value = invoke(&mut emu, "strtol", &args);
        if arch == Arch::X86 {
            assert_eq!(value, i32::MAX as u64);
            assert_errno(&mut emu, ERANGE);
            assert_eq!(invoke(&mut emu, "strtoul", &args), u32::MAX as u64);
        } else {
            assert_eq!(value, WIDE);
        }
        assert_eq!(read_word(&emu), Some(source + 10));
        assert_eq!(emu.maps.read_dword(out + width), Some(CANARY));
        let mut result = invoke(&mut emu, "strtoll", &args);
        if arch == Arch::X86 {
            result |= emu.regs().get_edx() << u32::BITS;
        }
        assert_eq!(result, WIDE);
        assert_eq!(emu.maps.read_dword(out + width), Some(CANARY));
    }
}

#[test]
fn mmap64_reads_the_entire_offset() {
    for arch in LINUX_ARCHES {
        let (mut emu, _) = linux_env(arch);
        let mut args = vec![
            0,
            PAGE_SIZE,
            READ_WRITE,
            MAP_PRIVATE | MAP_ANONYMOUS,
            u64::MAX,
        ];
        if arch == Arch::X86 {
            args.extend([0, u32::MAX as u64]);
        } else {
            args.push((-1i64 << u32::BITS) as u64);
        }
        let failed = invoke(&mut emu, "mmap64", &args);
        assert_eq!(
            failed,
            if arch == Arch::X86 {
                u32::MAX as u64
            } else {
                u64::MAX
            }
        );
        assert_errno(&mut emu, EINVAL);
    }
}

#[test]
fn printf_family_uses_register_varargs() {
    let (mut emu, d) = aarch64_env();
    let fmt = put_str(&mut emu, d, "%d-%s-%x");
    let word = put_str(&mut emu, d + 0x100, "hi");
    set_args(&mut emu, &[fmt, 42, word, 255]);
    gateway("printf", &mut emu);
    assert_eq!(stdout_text(&emu), "42-hi-ff");
    assert_eq!(ret(&emu), 8);

    let buf = d + 0x200;
    let fmt2 = put_str(&mut emu, d + 0x300, "value=%05d");
    set_args(&mut emu, &[buf, 6, fmt2, 7]);
    gateway("snprintf", &mut emu);
    assert_eq!(ret(&emu), 11, "returns the untruncated length");
    assert_eq!(emu.maps.read_string(buf), "value");
}

#[test]
fn printf_spills_ninth_argument_to_stack() {
    let (mut emu, d) = aarch64_env();
    let fmt = put_str(&mut emu, d, "%d %d %d %d %d %d %d %d");
    set_args(&mut emu, &[fmt, 1, 2, 3, 4, 5, 6, 7]);
    let sp = emu.regs_aarch64().sp;
    emu.maps.write_qword(sp, 8);
    gateway("printf", &mut emu);
    assert_eq!(stdout_text(&emu), "1 2 3 4 5 6 7 8");
}

#[test]
fn stdio_preserves_guest_bytes_and_rejects_overflow_before_output() {
    for arch in LINUX_ARCHES {
        let (mut emu, data) = linux_env(arch);
        let bytes = b"\xff!\0";
        assert!(emu.maps.write_bytes(data, bytes));
        assert_eq!(invoke(&mut emu, "fwrite", &[data, 0, 3, 0]), 0);
        assert_eq!(invoke(&mut emu, "fwrite", &[data, u64::MAX, 2, 0]), 0);
        assert_errno(&mut emu, EOVERFLOW);
        assert!(emu.emulated_stdout.is_empty());
        assert_eq!(invoke(&mut emu, "fwrite", &[data, 1, 2, 0]), 2);
        invoke(&mut emu, "puts", &[data]);
        assert_eq!(emu.emulated_stdout, b"\xff!\xff!\n");
    }
}

#[test]
fn puts_and_write_reach_stdout() {
    let (mut emu, d) = aarch64_env();
    let s = put_str(&mut emu, d, "line");
    set_args(&mut emu, &[s]);
    gateway("puts", &mut emu);
    set_args(&mut emu, &[1, s, 2]);
    gateway("write", &mut emu);
    assert_eq!(ret(&emu), 2);
    set_args(&mut emu, &[7, s, 4]);
    gateway("write", &mut emu); // not stdout/stderr
    assert_eq!(stdout_text(&emu), "line\nli");
}

#[test]
fn heap_allocation_round_trip() {
    const MARKER: u64 = 0x1122_3344;
    for arch in LINUX_ARCHES {
        let (mut emu, _) = linux_env(arch);
        let p = invoke(&mut emu, "calloc", &[4, 8]);
        assert_ne!(p, 0);
        assert_eq!(emu.maps.read_qword(p + 24), Some(0));
        assert!(emu.maps.write_qword(p, MARKER));

        assert_eq!(invoke(&mut emu, "realloc", &[p, u64::MAX]), 0);
        assert_errno(&mut emu, ENOMEM);
        assert_eq!(emu.maps.read_qword(p), Some(MARKER));
        let q = invoke(&mut emu, "realloc", &[p, 64]);
        assert_eq!(emu.maps.read_qword(q), Some(MARKER));
        assert!(!emu.maps.is_mapped(p));
        assert_eq!(invoke(&mut emu, "realloc", &[q, 0]), 0);
        assert!(!emu.maps.is_mapped(q));

        assert_eq!(invoke(&mut emu, "calloc", &[u64::MAX, 2]), 0);
        assert_errno(&mut emu, ENOMEM);
        let empty = invoke(&mut emu, "malloc", &[0]);
        assert_ne!(empty, 0);
        invoke(&mut emu, "free", &[empty]);
        assert!(!emu.maps.is_mapped(empty));
    }
}

#[test]
fn mmap_and_munmap() {
    for arch in LINUX_ARCHES {
        let (mut emu, _) = linux_env(arch);
        let len = 2 * PAGE_SIZE;
        let args = [0, len, READ_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, u64::MAX, 0];
        let address = invoke(&mut emu, "mmap", &args);
        assert!(emu.maps.is_mapped(address));
        assert!(
            emu.maps
                .write_qword(address + len - size_of::<u64>() as u64, 5)
        );
        assert_eq!(
            invoke(
                &mut emu,
                "mprotect",
                &[address, PAGE_SIZE, Permission::READ.bits() as u64]
            ),
            0
        );
        assert!(!emu.maps.validate_write_range(address, 1));
        assert!(emu.maps.validate_write_range(address + PAGE_SIZE, 1));
        assert_eq!(invoke(&mut emu, "munmap", &[address, len]), 0);
        assert!(!emu.maps.is_mapped(address));
    }
}

#[test]
fn process_and_terminal_queries() {
    let (mut emu, d) = aarch64_env();
    let name = put_str(&mut emu, d, "HOME");
    set_args(&mut emu, &[name]);
    gateway("getenv", &mut emu);
    assert_eq!(ret(&emu), 0);

    gateway("getpid", &mut emu);
    assert_eq!(ret(&emu), 1234);

    set_args(&mut emu, &[1]);
    gateway("isatty", &mut emu);
    assert_eq!(ret(&emu), 1);

    let ws = d + 0x100;
    set_args(&mut emu, &[1, 0x5413, ws]);
    gateway("ioctl", &mut emu);
    assert_eq!(ret(&emu), 0);
    assert_eq!(emu.maps.read_word(ws), Some(24));
    assert_eq!(emu.maps.read_word(ws + 2), Some(80));

    let tloc = d + 0x200;
    set_args(&mut emu, &[tloc]);
    gateway("time", &mut emu);
    assert!(ret(&emu) > 1_600_000_000);
    assert_eq!(emu.maps.read_qword(tloc), Some(ret(&emu)));
}

#[test]
fn unknown_symbol_returns_zero_without_panicking() {
    let (mut emu, _) = aarch64_env();
    emu.regs_aarch64_mut().x[0] = 0xdead;
    gateway("definitely_not_a_libc_symbol", &mut emu);
    assert_eq!(ret(&emu), 0);
}

#[test]
fn x86_64_sysv_arguments() {
    setup();
    let mut emu = emu64();
    let d = scratch(&mut emu, "api_data", 0x1000);
    let fmt = put_str(&mut emu, d, "%s=%d");
    let key = put_str(&mut emu, d + 0x100, "k");
    emu.regs_mut().rdi = fmt;
    emu.regs_mut().rsi = key;
    emu.regs_mut().rdx = 9;
    gateway("printf", &mut emu);
    assert_eq!(stdout_text(&emu), "k=9");
    assert_eq!(emu.regs().rax, 3);
}

const ELF64_HELLO: &[u8] = include_bytes!("../fixtures/elf64_x86_64_linux_hello.bin");
const CODE: u64 = 0x400000;
const STACK: u64 = 0x500000;
const DATA: u64 = 0x600000;
const RETURN_MARKER: u64 = 0x12345678;
const QWORD_BYTES: u64 = size_of::<u64>() as u64;

#[test]
fn invalid_vararg_stops_execution_without_printing_or_returning() {
    for aarch64 in [false, true] {
        for execution in ["step", "run", "threaded"] {
            let mut emu = if aarch64 { emu_aarch64() } else { emu64() };
            emu.os = OperatingSystem::Linux;
            emu.cfg.linux_real_libc = false;
            emu.cfg.console_enabled = false;
            emu.running_script = true;
            emu.cfg.enable_threading = execution == "threaded";
            let mut elf = Elf64::parse(ELF64_HELLO).unwrap();
            elf.addr_to_symbol.insert(LIBS64_MIN, "printf".into());
            emu.elf64 = Some(elf.into());
            for (name, base, size) in [
                ("code", CODE, 0x100),
                ("stack", STACK, QWORD_BYTES),
                ("data", DATA, 0x100),
                ("libc.so.6.text", LIBS64_MIN, 0x100),
            ] {
                emu.maps
                    .create_map(name, base, size, Permission::READ_WRITE_EXECUTE)
                    .unwrap();
            }
            emu.set_sp(STACK + QWORD_BYTES);
            emu.set_pc(CODE);
            let end = if aarch64 {
                put_str(&mut emu, DATA, "%u%u%u%u%u%u%u%u");
                emu.regs_aarch64_mut().x[0] = DATA;
                emu.regs_aarch64_mut().x[9] = LIBS64_MIN;
                emu.regs_aarch64_mut().x[19] = RETURN_MARKER;
                // blr x9; mov x19, #0; nop
                assert!(emu.maps.write_bytes(
                    CODE,
                    &[
                        0x20, 0x01, 0x3f, 0xd6, 0x13, 0, 0x80, 0xd2, 0x1f, 0x20, 0x03, 0xd5
                    ]
                ));
                CODE + 8
            } else {
                put_str(&mut emu, DATA, "%u%u%u%u%u%u");
                emu.regs_mut().rdi = DATA;
                emu.regs_mut().r11 = LIBS64_MIN;
                emu.regs_mut().rax = RETURN_MARKER;
                emu.regs_mut().rbx = RETURN_MARKER;
                // call r11; xor ebx, ebx; nop
                assert!(
                    emu.maps
                        .write_bytes(CODE, &[0x41, 0xff, 0xd3, 0x31, 0xdb, 0x90])
                );
                CODE + 5
            };
            gateway("__errno_location", &mut emu);
            let errno = if aarch64 {
                emu.regs_aarch64().x[0]
            } else {
                emu.regs().rax
            };
            assert!(emu.maps.write_dword(errno, RETURN_MARKER as u32));
            if aarch64 {
                emu.regs_aarch64_mut().x[0] = DATA;
            } else {
                emu.regs_mut().rax = RETURN_MARKER;
            }
            emu.set_last_error(RETURN_MARKER);
            if execution == "step" {
                assert!(!emu.step(), "aarch64={aarch64}");
            } else {
                let error = emu.run(Some(end)).unwrap_err();
                assert!(error.to_string().contains("Unix API call stopped"));
            }
            let fault = emu.unix_api.fault.as_ref().unwrap();
            assert_eq!(fault.call.name, "printf");
            let ApiStopReason::InvalidArgument(error) = fault.reason else {
                panic!("{fault:?}");
            };
            assert_eq!(error.fault, ArgumentFault::Unreadable);
            assert_eq!(error.index, if aarch64 { 8 } else { 6 });
            assert_eq!(error.address, Some(STACK + QWORD_BYTES));
            assert_eq!(emu.pc(), fault.call.pc);
            assert_eq!(emu.sp(), fault.call.stack_pointer);
            assert!(emu.emulated_stdout.is_empty());
            assert_eq!(emu.maps.read_dword(errno), Some(RETURN_MARKER as u32));
            assert_eq!(emu.get_last_error(), RETURN_MARKER);
            assert!(emu.api_policy.last_outcome.is_none());
            if aarch64 {
                assert_eq!(emu.regs_aarch64().x[0], DATA);
                assert_eq!(emu.regs_aarch64().x[19], RETURN_MARKER);
            } else {
                assert_eq!(emu.regs().rax, RETURN_MARKER);
                assert_eq!(emu.regs().rbx, RETURN_MARKER);
            }
            assert!(!emu.step());
            assert!(emu.run(None).is_err());
            let mut restored = roundtrip_snapshot(&emu);
            assert_eq!(restored.unix_api.fault, emu.unix_api.fault);
            assert!(restored.run(None).is_err());
        }
    }
}

#[test]
fn i386_exit_consumes_only_the_return_slot() {
    const SLOT: u64 = size_of::<u32>() as u64;
    const CODE_ARG: u32 = 7;

    let mut emu = emu32();
    emu.os = OperatingSystem::Linux;
    emu.maps
        .create_map("stack", STACK, 2 * SLOT, Permission::READ_WRITE)
        .unwrap();
    emu.set_sp(STACK);
    assert!(emu.maps.write_dword(STACK, RETURN_MARKER as u32));
    assert!(emu.maps.write_dword(STACK + SLOT, CODE_ARG));

    assert!(unix::consume_return(&mut emu));
    gateway("exit", &mut emu);
    assert_eq!(emu.pc(), RETURN_MARKER);
    assert_eq!(emu.sp(), STACK + SLOT);
    assert_eq!(
        emu.processes.exit_status,
        Some(exit_status(CODE_ARG as u64))
    );
}

#[test]
fn invalid_return_address_does_not_dispatch_the_unix_handler() {
    let mut emu = emu64();
    emu.os = OperatingSystem::Linux;
    emu.cfg.linux_real_libc = false;
    emu.set_sp(STACK);
    emu.set_pc(CODE);
    emu.regs_mut().rax = RETURN_MARKER;
    emu.maps
        .create_map(
            "libc.so.6.text",
            LIBS64_MIN,
            0x100,
            Permission::READ_EXECUTE,
        )
        .unwrap();
    let mut elf = Elf64::parse(ELF64_HELLO).unwrap();
    elf.addr_to_symbol.insert(LIBS64_MIN, "getpid".into());
    emu.elf64 = Some(elf.into());
    assert!(emu.set_rip_with_check(LIBS64_MIN, true));
    assert_eq!(
        emu.unix_api.fault.as_ref().unwrap().reason,
        ApiStopReason::InvalidReturnAddress
    );
    assert_eq!(emu.regs().rax, RETURN_MARKER);
    assert_eq!(emu.pc(), CODE);
    assert_eq!(emu.sp(), STACK);
}

#[test]
fn nested_unix_argument_fault_keeps_the_inner_call_context() {
    let (mut emu, data) = aarch64_env();
    emu.os = OperatingSystem::Linux;
    emu.cfg.linux_real_libc = false;
    let previous = unix::begin_call(&mut emu, "libc.so.6", "outer", CODE);
    let outer = unix::begin_call(&mut emu, "libc.so.6", "printf", CODE + 4);
    put_str(&mut emu, data, "%u%u%u%u%u%u%u%u");
    set_args(&mut emu, &[data]);
    emu.set_sp(u64::MAX);
    linux::gateway(CODE + 4, "libc.so.6", "printf", &mut emu);
    unix::end_call(&mut emu, outer);
    unix::end_call(&mut emu, previous);
    assert_eq!(emu.unix_api.fault.as_ref().unwrap().call.name, "printf");
    assert!(emu.run(None).is_err());
}

#[test]
fn libc_syscall_uses_kernel_return_and_sets_errno_on_failure() {
    for (arch, getpid) in [
        (Arch::X86, NR32_GETPID),
        (Arch::X86_64, NR64_GETPID),
        (Arch::Aarch64, NRA64_GETPID),
    ] {
        let (mut emu, _) = linux_env(arch);
        assert_eq!(
            invoke(&mut emu, "syscall", &[getpid]),
            emu.process_table().pid
        );
        let failure = invoke(&mut emu, "syscall", &[u64::MAX]);
        assert_eq!(
            failure,
            if arch == Arch::X86 {
                u32::MAX as u64
            } else {
                u64::MAX
            }
        );
        assert_errno(&mut emu, ENOSYS);
    }
}

#[test]
fn libc_syscall_publishes_all_six_arguments_and_preserves_callee_saved_registers() {
    const NUMBER: u64 = 1_000_000;
    const ARGS: [u64; 6] = [11, 22, 33, 44, 55, 66];
    const SAVED: [u64; 4] = [7, 8, 9, 10];
    const RESULT: u64 = 0xb000_0000;
    for arch in LINUX_ARCHES {
        let (mut emu, _) = linux_env(arch);
        if arch == Arch::X86 {
            let regs = emu.regs_mut();
            [regs.rbx, regs.rsi, regs.rdi, regs.rbp] = SAVED;
        }
        emu.hooks.on_syscall(|emu, nr| {
            assert_eq!(nr, NUMBER);
            match emu.cfg.arch {
                Arch::X86 => {
                    let r = emu.regs_mut();
                    assert_eq!([r.rbx, r.rcx, r.rdx, r.rsi, r.rdi, r.rbp], ARGS);
                    r.set_eax(RESULT);
                }
                Arch::X86_64 => {
                    let r = emu.regs_mut();
                    assert_eq!([r.rdi, r.rsi, r.rdx, r.r10, r.r8, r.r9], ARGS);
                    r.rax = RESULT;
                }
                Arch::Aarch64 => {
                    let r = emu.regs_aarch64_mut();
                    assert_eq!(r.x[..6], ARGS);
                    r.x[0] = RESULT;
                }
            }
            false
        });
        let value = invoke(&mut emu, "syscall", &[NUMBER, 11, 22, 33, 44, 55, 66]);
        assert_eq!(value, RESULT);
        if arch == Arch::X86 {
            let r = emu.regs();
            assert_eq!([r.rbx, r.rsi, r.rdi, r.rbp], SAVED);
        }
    }
}
