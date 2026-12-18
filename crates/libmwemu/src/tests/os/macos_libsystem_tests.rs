//! macOS libSystem handlers called through the guest ABI.

use std::fs;
use std::time::Duration;

use tempfile::tempdir;

use super::unix_api_helpers::{aarch64_env, put_str, ret, set_args, stdout_text, unix_env};
use crate::api::abi::ArgumentFault;
use crate::api::macos;
use crate::api::macos::libsystem::gateway;
use crate::api::unix::ApiStopReason;
use crate::arch::{Arch, OperatingSystem};
use crate::emu::Emu;
use crate::serialization::Serialization;
use crate::threading::process::signal_status;

/// Apple AArch64 ABI: variadic arguments always live on the stack.
fn push_varargs(emu: &mut Emu, args: &[u64]) {
    let sp = emu.regs_aarch64().sp;
    for (i, a) in args.iter().enumerate() {
        emu.maps.write_qword(sp + i as u64 * 8, *a);
    }
}

#[test]
fn printf_reads_varargs_from_stack() {
    let (mut emu, d) = aarch64_env();
    let fmt = put_str(&mut emu, d, "%s:%d:%c");
    let word = put_str(&mut emu, d + 0x100, "pid");
    set_args(&mut emu, &[fmt, 0xbad, 0xbad]); // registers must be ignored
    push_varargs(&mut emu, &[word, 1234, b'R' as u64]);
    gateway("_printf", &mut emu);
    assert_eq!(stdout_text(&emu), "pid:1234:R");
}

#[test]
fn snprintf_truncates_and_reports_full_length() {
    let (mut emu, d) = aarch64_env();
    let buf = d + 0x200;
    let fmt = put_str(&mut emu, d, "%5d|");
    set_args(&mut emu, &[buf, 4, fmt]);
    push_varargs(&mut emu, &[42]);
    gateway("_snprintf", &mut emu);
    assert_eq!(ret(&emu), 6);
    assert_eq!(emu.maps.read_string(buf), "   ");
}

#[test]
fn fmtcheck_returns_the_suspect_format() {
    let (mut emu, d) = aarch64_env();
    let suspect = put_str(&mut emu, d, "%5d");
    let default = put_str(&mut emu, d + 0x100, "%d");
    set_args(&mut emu, &[suspect, default]);
    gateway("_fmtcheck", &mut emu);
    assert_eq!(ret(&emu), suspect);
}

#[test]
fn strvis_copies_printable_text() {
    let (mut emu, d) = aarch64_env();
    let src = put_str(&mut emu, d, "(launchd)");
    let dst = d + 0x100;
    set_args(&mut emu, &[dst, src, 0]);
    gateway("_strvis", &mut emu);
    assert_eq!(ret(&emu), 9);
    assert_eq!(emu.maps.read_string(dst), "(launchd)");
}

#[test]
fn ioctl_reports_terminal_size() {
    let (mut emu, d) = aarch64_env();
    set_args(&mut emu, &[1, 0x40087468]); // TIOCGWINSZ
    let sp = emu.sp();
    emu.maps.write_qword(sp, d);
    gateway("_ioctl", &mut emu);
    assert_eq!(ret(&emu), 0);
    assert_eq!(emu.maps.read_word(d), Some(24));
    assert_eq!(emu.maps.read_word(d + 2), Some(80));

    set_args(&mut emu, &[1, 0x1234, d]);
    gateway("_ioctl", &mut emu);
    assert_eq!(ret(&emu) as i64, -1);
}

#[test]
fn strtod_returns_in_d0() {
    let (mut emu, d) = aarch64_env();
    let s = put_str(&mut emu, d, "2.75xyz");
    let endp = d + 0x100;
    set_args(&mut emu, &[s, endp]);
    gateway("_strtod", &mut emu);
    assert_eq!(f64::from_bits(emu.regs_aarch64().v[0] as u64), 2.75);
    assert_eq!(emu.maps.read_qword(endp), Some(s + 4));
}

#[test]
fn case_insensitive_compare_and_case_mapping() {
    let (mut emu, d) = aarch64_env();
    let a = put_str(&mut emu, d, "HeLLo");
    let b = put_str(&mut emu, d + 0x100, "hello world");
    set_args(&mut emu, &[a, b]);
    gateway("_strcasecmp", &mut emu);
    assert!((ret(&emu) as i64) < 0);
    set_args(&mut emu, &[a, b, 5]);
    gateway("_strncasecmp", &mut emu);
    assert_eq!(ret(&emu), 0);

    set_args(&mut emu, &[b'q' as u64]);
    gateway("_toupper", &mut emu);
    assert_eq!(ret(&emu), b'Q' as u64);
    set_args(&mut emu, &[b'Q' as u64]);
    gateway("_tolower", &mut emu);
    assert_eq!(ret(&emu), b'q' as u64);
}

#[test]
fn strnlen_strndup_and_abs() {
    let (mut emu, d) = aarch64_env();
    let s = put_str(&mut emu, d, "abcdef");
    set_args(&mut emu, &[s, 3]);
    gateway("_strnlen", &mut emu);
    assert_eq!(ret(&emu), 3);

    set_args(&mut emu, &[s, 4]);
    gateway("_strndup", &mut emu);
    assert_eq!(emu.maps.read_string(ret(&emu)), "abcd");

    set_args(&mut emu, &[(-5i32) as u32 as u64]);
    gateway("_abs", &mut emu);
    assert_eq!(ret(&emu), 5);
    set_args(&mut emu, &[(-7i64) as u64]);
    gateway("_labs", &mut emu);
    assert_eq!(ret(&emu), 7);
}

#[test]
fn host_identity_is_faked() {
    let (mut emu, d) = aarch64_env();
    set_args(&mut emu, &[d, 64]);
    gateway("_getcwd", &mut emu);
    assert_eq!(ret(&emu), d);
    assert_eq!(emu.maps.read_string(d), "/");

    set_args(&mut emu, &[d, 64]);
    gateway("_gethostname", &mut emu);
    assert_eq!(emu.maps.read_string(d), "localhost");

    let u = d + 0x1000;
    set_args(&mut emu, &[u]);
    gateway("_uname", &mut emu);
    assert_eq!(emu.maps.read_string(u), "Darwin");
    assert_eq!(emu.maps.read_string(u + 4 * 256), "arm64");
}

#[test]
fn time_queries_fill_structs() {
    let (mut emu, d) = aarch64_env();
    set_args(&mut emu, &[d, 0]);
    gateway("_gettimeofday", &mut emu);
    assert_eq!(ret(&emu), 0);
    assert!(emu.maps.read_qword(d).unwrap() > 1_600_000_000);
    assert!(emu.maps.read_dword(d + 8).unwrap() < 1_000_000);

    let epoch = emu.maps.read_qword(d).unwrap();
    set_args(&mut emu, &[1_234_567]);
    gateway("_usleep", &mut emu);
    for (clock, seconds) in [(0, epoch + 1), (6, 1)] {
        set_args(&mut emu, &[clock, d + 0x100]);
        gateway("_clock_gettime", &mut emu);
        assert_eq!(ret(&emu), 0);
        assert_eq!(emu.maps.read_qword(d + 0x100), Some(seconds));
        assert_eq!(emu.maps.read_qword(d + 0x108), Some(234_567_000));
    }
}

#[test]
fn rand_is_deterministic_per_seed() {
    let (mut emu, _) = aarch64_env();
    let sequence = |emu: &mut Emu| -> Vec<u64> {
        set_args(emu, &[7]);
        gateway("_srand", emu);
        (0..3)
            .map(|_| {
                gateway("_rand", emu);
                ret(emu)
            })
            .collect()
    };
    let first = sequence(&mut emu);
    let second = sequence(&mut emu);
    assert_eq!(first, second);
    assert!(first.iter().all(|&v| v <= 0x7fff_ffff));

    for _ in 0..20 {
        set_args(&mut emu, &[10]);
        gateway("_arc4random_uniform", &mut emu);
        assert!(ret(&emu) < 10);
    }
}

#[test]
fn filesystem_hooks_use_the_guest_root_and_preserve_host_files() {
    let (mut emu, d) = aarch64_env();
    let root = tempdir().unwrap();
    let path = root.path().join("guest.txt");
    fs::write(&path, b"keep me").unwrap();
    let host = put_str(&mut emu, d, path.to_str().unwrap());
    let stat = d + 0x800;
    for (symbol, arg) in [("_stat", stat), ("_lstat", stat), ("_access", 0)] {
        set_args(&mut emu, &[host, arg]);
        gateway(symbol, &mut emu);
        assert_eq!(ret(&emu) as i64, -1, "{symbol} without a guest root");
    }

    emu.cfg.set_rootfs(root.path());
    let p = put_str(&mut emu, d, "/guest.txt");
    for symbol in ["_stat", "_lstat"] {
        set_args(&mut emu, &[p, stat]);
        gateway(symbol, &mut emu);
        assert_eq!(ret(&emu), 0, "{symbol}");
    }

    let paths = d + 0x400;
    assert!(emu.maps.write_qword(paths, p));
    assert!(emu.maps.write_qword(paths + size_of::<u64>() as u64, 0));
    set_args(&mut emu, &[paths, 0, 0]);
    gateway("_fts_open", &mut emu);
    let handle = ret(&emu);
    assert_ne!(handle, 0);
    set_args(&mut emu, &[handle]);
    gateway("_fts_read", &mut emu);
    assert_ne!(ret(&emu), 0);
    set_args(&mut emu, &[handle]);
    gateway("_fts_close", &mut emu);
    assert_eq!(ret(&emu), 0);

    set_args(&mut emu, &[p]);
    gateway("_unlink", &mut emu);
    assert_eq!(ret(&emu), 0, "emulated program sees success");
    assert!(path.exists(), "host file must survive");

    set_args(&mut emu, &[p, 0]);
    gateway("_access", &mut emu);
    assert_eq!(ret(&emu), 0);
    fs::remove_file(&path).unwrap();

    let missing = put_str(&mut emu, d + 0x400, "/nonexistent/mwemu/path");
    set_args(&mut emu, &[missing, 0]);
    gateway("_access", &mut emu);
    assert_eq!(ret(&emu) as i64, -1);

    set_args(&mut emu, &[p, d + 0x500]);
    gateway("_fopen", &mut emu);
    assert_eq!(ret(&emu), 0);
}

#[test]
fn pthread_once_runs_init_exactly_once() {
    let (mut emu, d) = aarch64_env();
    // init: ldr x9,[x10] ; add x9,x9,#1 ; str x9,[x10] ; ret
    let code: [u32; 4] = [0xf9400149, 0x91000529, 0xf9000149, 0xd65f03c0];
    let bytes: Vec<u8> = code.iter().flat_map(|w| w.to_le_bytes()).collect();
    emu.load_code_bytes(&bytes).unwrap();
    let init = emu.cfg.code_base_addr;
    let counter = d + 0x800;
    let once = d + 0x900;

    for _ in 0..3 {
        emu.regs_aarch64_mut().x[10] = counter;
        set_args(&mut emu, &[once, init]);
        gateway("_pthread_once", &mut emu);
        assert_eq!(ret(&emu), 0);
    }
    assert_eq!(emu.maps.read_qword(counter), Some(1));

    set_args(&mut emu, &[d]);
    gateway("_pthread_mutex_lock", &mut emu);
    assert_eq!(ret(&emu), 0);
}

#[test]
fn unknown_symbol_returns_zero_without_panicking() {
    let (mut emu, _) = aarch64_env();
    emu.regs_aarch64_mut().x[0] = 0xdead;
    gateway("_definitely_not_a_libsystem_symbol", &mut emu);
    assert_eq!(ret(&emu), 0);
}

#[test]
fn failed_printf_vararg_preserves_output_buffer_and_result() {
    let (mut emu, data) = aarch64_env();
    let fmt = put_str(&mut emu, data, "prefix %u");
    let buffer = put_str(&mut emu, data + 0x100, "unchanged");
    set_args(&mut emu, &[buffer, 32, fmt]);
    emu.set_sp(u64::MAX);
    macos::gateway(0x400000, "libSystem.B.dylib", "_snprintf", &mut emu);
    assert_eq!(ret(&emu), buffer);
    assert_eq!(emu.maps.read_string(buffer), "unchanged");
    assert!(emu.emulated_stdout.is_empty());
    let fault = emu.unix_api.fault.as_ref().unwrap();
    let ApiStopReason::InvalidArgument(error) = fault.reason else {
        panic!("{fault:?}");
    };
    assert_eq!(error.fault, ArgumentFault::AddressOverflow);
    assert_eq!(error.index, 3);
    assert!(emu.run(None).is_err());
}

#[test]
fn zero_vararg_is_a_value_and_literal_formats_need_no_stack_argument() {
    let (mut emu, data) = aarch64_env();
    let fmt = put_str(&mut emu, data, "%u");
    set_args(&mut emu, &[fmt]);
    push_varargs(&mut emu, &[0]);
    gateway("_printf", &mut emu);
    assert_eq!(stdout_text(&emu), "0");
    assert!(!emu.unix_api.stopped());
    emu.emulated_stdout.clear();
    let literal = put_str(&mut emu, data, "literal %%");
    set_args(&mut emu, &[literal]);
    emu.set_sp(u64::MAX);
    gateway("_printf", &mut emu);
    assert_eq!(stdout_text(&emu), "literal %");
    assert!(!emu.unix_api.stopped());
}

#[test]
fn case_conversion_aliases_preserve_eof_and_non_ascii_bytes() {
    let (mut emu, _) = aarch64_env();
    for name in ["_tolower", "__tolower", "___tolower"] {
        for (value, expected) in [
            (b'A' as u64, b'a' as u64),
            (0x80, 0x80),
            (u32::MAX as u64, u32::MAX as u64),
        ] {
            set_args(&mut emu, &[value]);
            gateway(name, &mut emu);
            assert_eq!(ret(&emu) as u32, expected as u32, "{name}");
        }
    }
}

#[test]
fn invalid_lock_arguments_do_not_park_or_wake_threads() {
    for symbol in [
        "_pthread_mutex_lock",
        "_pthread_mutex_trylock",
        "_os_unfair_lock_trylock",
    ] {
        let (mut emu, _) = aarch64_env();
        let missing = 0x1234;
        set_args(&mut emu, &[missing]);
        gateway(symbol, &mut emu);
        assert!(emu.unix_api.memory_fault.is_some(), "{symbol}");
        assert_eq!(ret(&emu), missing, "{symbol}");
        assert_eq!(emu.current_thread().blocked_on_lock, None);
    }
}

#[test]
fn required_libsystem_inputs_must_be_readable() {
    const MISSING: u64 = 0x1234;
    for (symbol, args) in [
        ("_bsearch", [MISSING, 0, 1, 8, 0]),
        ("_getopt_long", [2, MISSING, 0, 0, 0]),
        ("_mbrtowc", [0, MISSING, 1, 0, 0]),
        ("_sysctl", [MISSING, 2, 0, 0, 0]),
        ("___swbuf", [b'X' as u64, MISSING, 0, 0, 0]),
        ("_fts_open", [MISSING, 0, 0, 0, 0]),
    ] {
        let (mut emu, _) = aarch64_env();
        set_args(&mut emu, &args);
        gateway(symbol, &mut emu);
        assert!(emu.unix_api.memory_fault.is_some(), "{symbol}");
        assert_eq!(ret(&emu), args[0], "{symbol}");
        assert!(emu.emulated_stdout.is_empty());
    }
}

#[test]
fn sysctl_validates_capacity_before_writing_process_data() {
    let (mut emu, name) = aarch64_env();
    let len = name + 16;
    let out = name + 32;
    // CTL_KERN, KERN_PROC
    assert!(emu.maps.write_dword(name, 1));
    assert!(emu.maps.write_dword(name + 4, 14));
    set_args(&mut emu, &[name, 2, 0, len]);
    gateway("_sysctl", &mut emu);
    assert_eq!(ret(&emu), 0);
    assert_eq!(emu.maps.read_qword(len), Some(3 * 648));

    assert!(emu.maps.write_qword(out, u64::MAX));
    set_args(&mut emu, &[name, 2, out, 0x1234]);
    gateway("_sysctl", &mut emu);
    assert!(emu.unix_api.memory_fault.is_some());
    assert_eq!(emu.maps.read_qword(out), Some(u64::MAX));
}

#[test]
fn mbrtowc_distinguishes_empty_input_from_a_nul_byte() {
    let (mut emu, text) = aarch64_env();
    let output = text + 16;
    assert!(emu.maps.write_byte(text, 0));
    assert!(emu.maps.write_dword(output, 99));
    set_args(&mut emu, &[output, text, 0]);
    gateway("_mbrtowc", &mut emu);
    assert_eq!(ret(&emu), (-2i64) as u64);
    assert_eq!(emu.maps.read_dword(output), Some(99));
    set_args(&mut emu, &[output, text, 1]);
    gateway("_mbrtowc", &mut emu);
    assert_eq!(ret(&emu), 0);
    assert_eq!(emu.maps.read_dword(output), Some(0));
}

#[test]
fn vprintf_family_reads_darwin_lists_and_bounds_the_output() {
    const SLOT: u64 = size_of::<u64>() as u64;
    const LAST_GP: u64 = 5 * SLOT;

    for arch in [Arch::X86_64, Arch::Aarch64] {
        let (mut emu, data) = unix_env(arch, OperatingSystem::MacOS);
        let fmt = put_str(&mut emu, data, "%s:%d");
        let text = put_str(&mut emu, data + 0x40, "test");
        let list = data + 0x80;
        let out = data + 0x100;
        if arch.is_aarch64() {
            assert!(emu.maps.write_qword(list, text));
            assert!(emu.maps.write_qword(list + SLOT, 42));
        } else {
            // Consume the last saved integer register, then the first stack argument.
            let registers = data + 0x180;
            let stack = data + 0x200;
            assert!(emu.maps.write_dword(list, LAST_GP as u32));
            assert!(emu.maps.write_qword(list + SLOT, stack));
            assert!(emu.maps.write_qword(list + 2 * SLOT, registers));
            assert!(emu.maps.write_qword(registers + LAST_GP, text));
            assert!(emu.maps.write_qword(stack, 42));
        }

        for (symbol, args, expected) in [
            ("_vprintf", vec![fmt, list], "test:42"),
            ("vfprintf", vec![data, fmt, list], "test:42"),
            ("_vsprintf", vec![out, fmt, list], "test:42"),
            ("_vsnprintf", vec![out, 5, fmt, list], "test"),
        ] {
            emu.emulated_stdout.clear();
            set_args(&mut emu, &args);
            gateway(symbol, &mut emu);
            assert!(!emu.unix_api.stopped(), "{arch:?} {symbol}");
            assert_eq!(ret(&emu), 7);
            if args[0] == out {
                assert_eq!(emu.maps.read_string(out), expected);
                assert!(emu.emulated_stdout.is_empty());
            } else {
                assert_eq!(stdout_text(&emu), expected);
            }
        }
        set_args(&mut emu, &[0, 0, fmt, list]);
        gateway("_vsnprintf", &mut emu);
        assert_eq!(ret(&emu), 7);
        assert!(!emu.unix_api.stopped());

        set_args(&mut emu, &[out, 32, fmt, u64::MAX]);
        gateway("_vsnprintf", &mut emu);
        assert!(emu.unix_api.memory_fault.is_some());
        assert_eq!(emu.maps.read_string(out), "test");
    }
}

fn alarm(emu: &mut Emu, seconds: u64) -> u64 {
    set_args(emu, &[seconds]);
    gateway("_alarm", emu);
    ret(emu)
}

#[test]
fn alarm_follows_guest_time_and_belongs_to_the_calling_process() {
    const SIGALRM: u64 = 14;
    let (mut emu, _) = unix_env(Arch::Aarch64, OperatingSystem::MacOS);
    assert_eq!(alarm(&mut emu, 3), 0);
    emu.advance_guest_time(Duration::from_millis(1200));
    assert_eq!(alarm(&mut emu, 4), 2);
    assert_eq!(alarm(&mut emu, 0), 4);
    assert_eq!(alarm(&mut emu, 2), 0);

    emu.fork_begin().unwrap();
    assert_eq!(alarm(&mut emu, 1), 0);
    emu.advance_guest_time(Duration::from_secs(1));
    assert!(emu.step());
    assert!(!emu.processes.in_child());
    assert_eq!(alarm(&mut emu, 1), 1);

    let snapshot = Serialization::serialize(&emu).unwrap();
    let mut restored = Serialization::deserialize(&snapshot).unwrap();
    restored.advance_guest_time(Duration::from_secs(1));
    assert!(!restored.step());
    assert_eq!(restored.processes.exit_status, Some(signal_status(SIGALRM)));
}
