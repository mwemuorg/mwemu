use std::cell::Cell;
use std::f64::consts::LN_2;
use std::fs;
use std::rc::Rc;

use itertools::iproduct;
use tempfile::tempdir;

use crate::emu::Emu;
use crate::maps::mem64::Permission;
use crate::tests::helpers::{self, roundtrip_snapshot};
use crate::threading::scheduler::ThreadScheduler;
use crate::winapi::common::crt_arguments::init_command_cells;
use crate::winapi::common::memory::{pointer_size, read_pointer, write_pointer};
use crate::winapi::environment_store::Encoding;
use crate::winapi::policy::ApiDisposition;
use crate::windows::constants::crt::*;
use crate::windows::constants::errors::{
    STATUS_ACCESS_VIOLATION, STATUS_BREAKPOINT, STATUS_ILLEGAL_INSTRUCTION,
};
use crate::windows::constants::exceptions::{
    EXCEPTION_CONTINUE_EXECUTION32, EXCEPTION_CONTINUE_SEARCH,
};
use crate::windows::peb::{peb32, peb64};
use crate::{ApiMode, emu_aarch64};

const ERROR_MARKER: u64 = 0x1234;
const CRT_LIBRARIES: [&str; 2] = ["msvcrt.dll", "ucrtbase.dll"];

struct MathCase {
    api: &'static str,
    arguments: &'static [f64],
    expected: f64,
}

#[test]
fn arm64_controlfp_maps_crt_rounding_to_fpcr_and_preserves_status() {
    const OUT: u64 = 0x2100_0000;
    const FLUSH_TO_ZERO: u64 = 1 << 24;
    const ROUNDING_SHIFT: u32 = 22;
    let mut emu = emu_aarch64();
    emu.maps
        .create_map("result", OUT, 4096, Permission::READ_WRITE)
        .unwrap();
    emu.regs_aarch64_mut().fpcr = FLUSH_TO_ZERO;
    emu.regs_aarch64_mut().fpsr = 9;
    for (mode, hardware) in [(_RC_UP, 1), (_RC_DOWN, 2), (_RC_CHOP, 3), (_RC_NEAR, 0)] {
        assert_eq!(
            helpers::call_winapi_export(
                &mut emu,
                "ucrtbase.dll",
                "_controlfp_s",
                &[OUT, mode as u64, _MCW_RC as u64]
            ),
            0
        );
        assert_eq!(emu.maps.read_dword(OUT), Some(_MCW_EM | mode));
        assert_eq!(
            emu.regs_aarch64().fpcr,
            FLUSH_TO_ZERO | (hardware << ROUNDING_SHIFT)
        );
        assert_eq!(emu.regs_aarch64().fpsr, 9);
    }
    assert_eq!(
        helpers::call_winapi_export(
            &mut emu,
            "ucrtbase.dll",
            "_controlfp_s",
            &[0, _RC_NEAR as u64, _MCW_RC as u64]
        ),
        0
    );
}

#[test]
fn arm64_fpreset_clears_control_and_status() {
    let mut emu = emu_aarch64();
    emu.regs_aarch64_mut().fpcr = u32::MAX as u64;
    emu.regs_aarch64_mut().fpsr = u32::MAX as u64;
    helpers::invoke_winapi_export(&mut emu, "ucrtbase.dll", "_fpreset");
    assert!(!emu.api_stopped());
    assert_eq!(emu.regs_aarch64().fpcr, 0);
    assert_eq!(emu.regs_aarch64().fpsr, 0);
}

#[test]
fn crt_integer_conversions_return_both_halves_and_advance_in_input_units() {
    for is64 in [false, true] {
        let (mut emu, data) = helpers::prepare_winapi(is64);
        let end = data + 128;
        for (api, text, expected, wide) in [
            ("_wcstoui64", "0x100000002", 0x1_0000_0002, true),
            ("_strtoui64", "18446744073709551616", u64::MAX, false),
            (
                "_wcstoi64",
                "-4294967297",
                (-4_294_967_297_i64) as u64,
                true,
            ),
            ("_strtoi64", "9223372036854775808", i64::MAX as u64, false),
        ] {
            let input = format!("{text}!");
            let width = if wide {
                emu.maps.write_wide_string(data, &input);
                size_of::<u16>()
            } else {
                emu.maps.write_string(data, &input);
                size_of::<u8>()
            };
            let low = call_crt(&mut emu, "ucrtbase.dll", api, &[data, end, 0]);
            let result = if is64 {
                low
            } else {
                low | (emu.regs().rdx << u32::BITS)
            };
            assert_eq!(result, expected, "{api}");
            assert_eq!(
                read_pointer(&emu, end),
                Some(data + (text.len() * width) as u64)
            );
        }
    }
}

#[test]
fn crt_single_precision_math_preserves_the_return_width() {
    let input = 2.25f32.to_bits();
    let mut arm = emu_aarch64();
    arm.regs_aarch64_mut().v[0] = input as u128;
    helpers::invoke_winapi_export(&mut arm, "ucrtbase.dll", "ceilf");
    assert_eq!(arm.regs_aarch64().v[0], 3.0f32.to_bits() as u128);
    for is64 in [false, true] {
        let (mut emu, _) = helpers::prepare_winapi(is64);
        if is64 {
            emu.regs_mut().xmm0 = input as u128;
        }
        call_crt(&mut emu, "ucrtbase.dll", "ceilf", &[input as u64]);
        if is64 {
            assert_eq!(emu.regs().xmm0, 3.0f32.to_bits() as u128);
        } else {
            assert_eq!(emu.fpu_mut().pop_f64(), 3.0);
        }
    }
}

#[test]
fn x86_precise_math_uses_xmm0_and_leaves_the_x87_stack_alone() {
    for library in CRT_LIBRARIES {
        let (mut emu, _) = helpers::prepare_winapi(false);
        emu.fpu_mut().push_f64(42.0);
        let errno = call_crt(&mut emu, library, "_errno", &[]);
        for (api, input, expected, error) in [
            ("_libm_sse2_log_precise", 2.0_f64, LN_2, 0),
            ("_libm_sse2_log10_precise", 100.0, 2.0, 0),
            ("_libm_sse2_exp_precise", 0.0, 1.0, 0),
            ("_libm_sse2_exp_precise", 1024.0, f64::INFINITY, ERANGE),
            ("_libm_sse2_log_precise", 0.0, f64::NEG_INFINITY, ERANGE),
            ("_libm_sse2_log_precise", -1.0, f64::NAN, EDOM),
        ] {
            emu.regs_mut().xmm0 = input.to_bits() as u128;
            call_crt(&mut emu, library, api, &[]);
            let result = f64::from_bits(emu.regs().xmm0 as u64);
            assert!(result == expected || (expected.is_nan() && result.is_nan()));
            assert_eq!(emu.maps.read_dword(errno), Some(error as u32));
            assert_eq!(emu.fpu_mut().peek_st_logical_f64(0), 42.0);
        }
    }
}

#[test]
fn winapi_crt_math_uses_stack_or_xmm_arguments_and_returns() {
    helpers::setup();
    let cases = [
        MathCase {
            api: "sqrt",
            arguments: &[81.0],
            expected: 9.0,
        },
        MathCase {
            api: "floor",
            arguments: &[2.75],
            expected: 2.0,
        },
        MathCase {
            api: "ceil",
            arguments: &[2.25],
            expected: 3.0,
        },
        MathCase {
            api: "fabs",
            arguments: &[-3.5],
            expected: 3.5,
        },
        MathCase {
            api: "log",
            arguments: &[1.0],
            expected: 0.0,
        },
        MathCase {
            api: "log10",
            arguments: &[100.0],
            expected: 2.0,
        },
        MathCase {
            api: "exp",
            arguments: &[0.0],
            expected: 1.0,
        },
        MathCase {
            api: "sin",
            arguments: &[0.0],
            expected: 0.0,
        },
        MathCase {
            api: "cos",
            arguments: &[0.0],
            expected: 1.0,
        },
        MathCase {
            api: "tan",
            arguments: &[0.0],
            expected: 0.0,
        },
        MathCase {
            api: "atan",
            arguments: &[0.0],
            expected: 0.0,
        },
        MathCase {
            api: "pow",
            arguments: &[2.0, 5.0],
            expected: 32.0,
        },
        MathCase {
            api: "fmod",
            arguments: &[7.5, 2.0],
            expected: 1.5,
        },
        MathCase {
            api: "atan2",
            arguments: &[0.0, 1.0],
            expected: 0.0,
        },
    ];
    for is64 in [false, true] {
        let (mut emu, _) = helpers::prepare_winapi(is64);
        for case in &cases {
            const PREVIOUS_X87: f64 = -17.0;
            const GPR_CANARY: u64 = 0x1234_5678;
            let stack = emu.regs().rsp;
            emu.fpu_mut().push_f64(PREVIOUS_X87);
            if is64 {
                emu.regs_mut().xmm0 = case.arguments[0].to_bits() as u128;
                emu.regs_mut().xmm1 =
                    case.arguments.get(1).copied().unwrap_or(999.0).to_bits() as u128;
                helpers::call_winapi_export(
                    &mut emu,
                    "msvcrt.dll",
                    case.api,
                    &[GPR_CANARY, GPR_CANARY],
                );
                assert_eq!(
                    f64::from_bits(emu.regs().xmm0 as u64),
                    case.expected,
                    "{}",
                    case.api
                );
            } else {
                let words = helpers::x86_f64_words(case.arguments);
                helpers::with_winapi_args(
                    &mut emu,
                    |e| helpers::invoke_winapi_export(e, "msvcrt.dll", case.api),
                    &words,
                );
                assert_eq!(
                    emu.regs().rsp,
                    stack - (words.len() * size_of::<u32>()) as u64,
                    "{} must leave cdecl arguments",
                    case.api
                );
                assert_eq!(emu.fpu_mut().pop_f64(), case.expected, "{}", case.api);
                for _ in &words {
                    emu.stack_pop32(false);
                }
            }
            assert_eq!(
                emu.fpu_mut().pop_f64(),
                PREVIOUS_X87,
                "{} must preserve caller x87 entries",
                case.api
            );
            assert_eq!(emu.regs().rsp, stack);
        }
    }
}

#[test]
fn winapi_crt_cdecl_leaves_arguments_but_thiscall_discards_them() {
    helpers::setup();
    let (mut emu, data) = helpers::prepare_winapi(false);
    emu.maps.write_string(data, "hello");
    let stack = emu.regs().rsp;
    for (library, api, arguments, expected) in [
        ("msvcrt.dll", "abs", vec![(-5i32) as u64], Some(5)),
        ("msvcrt.dll", "labs", vec![(-7i32) as u64], Some(7)),
        ("msvcrt.dll", "strlen", vec![data], Some(5)),
        ("msvcrt.dll", "printf", vec![data, 123], Some(5)),
        ("msvcrt.dll", "_time64", vec![0], None),
        ("kernelbase.dll", "_initterm", vec![data, data], None),
        ("kernelbase.dll", "_initterm_e", vec![data, data], Some(0)),
    ] {
        emu.regs_mut().rdx = u32::MAX as u64;
        let result = helpers::with_winapi_args(
            &mut emu,
            |e| helpers::invoke_winapi_export(e, library, api),
            &arguments,
        );
        if let Some(value) = expected {
            assert_eq!(result, value, "{api}");
        }
        assert_eq!(
            emu.regs().rsp,
            stack - (arguments.len() * size_of::<u32>()) as u64,
            "{api}"
        );
        for (index, &value) in arguments.iter().enumerate() {
            assert_eq!(
                emu.maps
                    .read_dword(emu.regs().rsp + (index * size_of::<u32>()) as u64),
                Some(value as u32)
            );
        }
        if api == "_time64" {
            assert_eq!(emu.regs().get_edx(), 0);
        }
        for _ in &arguments {
            emu.stack_pop32(false);
        }
    }
    let target = data + 0x100;
    emu.maps.write_dword(data, 0x1234_5678);
    emu.regs_mut().rcx = target;
    helpers::call_winapi_export(&mut emu, "msvcrt.dll", "??0exception@@QAE@ABV0@@Z", &[data]);
    assert_eq!(emu.regs().get_eax(), target);
    assert_eq!(emu.maps.read_dword(target), Some(0x1234_5678));
}

#[test]
fn winapi_crt_ftol_consumes_x87_and_returns_the_signed_integer() {
    helpers::setup();
    for (is64, (library, api), import) in iproduct!(
        [false, true],
        [
            ("msvcrt.dll", "_ftol"),
            ("msvcrt.dll", "_ftol2"),
            ("msvcrt.dll", "_ftol2_sse"),
            ("ucrtbase.dll", "_ftol"),
        ],
        [false, true]
    ) {
        if is64 && library == "ucrtbase.dll" {
            continue;
        }
        let (mut emu, _) = helpers::prepare_winapi(is64);
        emu.set_api_mode(ApiMode::Strict);
        for value in [4_294_967_297.75, -4_294_967_297.75, f64::NAN] {
            let stack = emu.regs().rsp;
            emu.fpu_mut().push_f64(123.0);
            emu.fpu_mut().push_f64(value);
            call_crt_route(&mut emu, library, api, &[], import);
            let result = if is64 {
                emu.regs().rax as i64
            } else {
                ((emu.regs().get_edx() << u32::BITS) | emu.regs().get_eax()) as i64
            };
            assert_eq!(
                result,
                if value.is_nan() {
                    i64::MIN
                } else {
                    value as i64
                },
                "{api}"
            );
            assert_eq!(emu.fpu_mut().pop_f64(), 123.0);
            assert_eq!(emu.regs().rsp, stack);
        }
    }
}

#[test]
fn crt_frame_handler_fallback_keeps_the_callers_arguments() {
    for (is64, library, import) in
        iproduct!([false, true], ["ucrtbase.dll", "msvcrt.dll"], [false, true])
    {
        let (mut emu, data) = helpers::prepare_winapi(is64);
        emu.set_api_mode(ApiMode::SimulateFail);
        emu.cfg.skip_unimplemented = false;
        let version_specific = if is64 {
            ("__CxxFrameHandler4", 4)
        } else {
            ("_except_handler4_common", 6)
        };
        for (api, count) in [
            ("__CxxFrameHandler", 4),
            ("__CxxFrameHandler3", 4),
            version_specific,
        ] {
            let arguments = [data; 6];
            emu.maps.write_dword(data, 0x1234);
            call_crt_route(&mut emu, library, api, &arguments[..count], import);
            let outcome = emu.api_policy.last_outcome.as_ref().unwrap();
            assert_eq!(outcome.call.name, api);
            assert_eq!(outcome.disposition, ApiDisposition::SimulatedGeneric);
            assert_eq!(emu.maps.read_dword(data), Some(0x1234));
        }
    }
}

#[test]
fn ntdll_case_insensitive_comparison_preserves_caller_arguments_and_order() {
    for (is64, import) in iproduct!([false, true], [false, true]) {
        let (mut emu, left) = helpers::prepare_winapi(is64);
        let right = left + 32;
        emu.maps.write_string(left, "Alpha");
        for api in ["stricmp", "_stricmp"] {
            for (other, sign) in [("aLPHA", 0), ("Beta", -1), ("aardvark", 1)] {
                emu.maps.write_string(right, other);
                let result = call_crt_route(&mut emu, "ntdll.dll", api, &[left, right], import);
                assert_eq!((result as i32).signum(), sign, "{api} vs {other}");
            }
        }
    }
}

#[test]
fn ntdll_and_libgcc_cdecl_exports_leave_the_caller_arguments() {
    let (mut emu, data) = helpers::prepare_winapi(false);
    let source = data + 0x100;
    let destination = data + 0x200;
    emu.maps.write_string(data, "hello");
    emu.maps.write_string(source, " world");
    emu.maps.write_string(destination, "hello");
    let empty_frame = data + 0x300;
    emu.maps.write_dword(empty_frame, 0);
    let stack = emu.sp();
    for (library, api, arguments) in [
        ("ntdll.dll", "strlen", vec![data]),
        ("ntdll.dll", "stricmp", vec![data, data]),
        ("ntdll.dll", "strcat", vec![destination, source]),
        (
            "libgcc_s_dw2-1.dll",
            "__register_frame_info",
            vec![empty_frame, source],
        ),
        (
            "libgcc_s_dw2-1.dll",
            "__deregister_frame_info",
            vec![empty_frame],
        ),
    ] {
        helpers::with_winapi_args(
            &mut emu,
            |emu| helpers::invoke_winapi_export(emu, library, api),
            &arguments,
        );
        if api == "__deregister_frame_info" {
            assert_eq!(emu.regs().get_eax(), 0);
        }
        if library == "libgcc_s_dw2-1.dll" {
            assert!(!emu.maps.is_mapped(0x0040_E198));
            assert_eq!(emu.maps.read_string(source), " world");
        }
        assert!(!emu.api_policy.stopped(), "{library}!{api}");
        assert_eq!(
            emu.sp(),
            stack - (arguments.len() * size_of::<u32>()) as u64,
            "{api}"
        );
        for &value in &arguments {
            assert_eq!(emu.stack_pop32(false), Some(value as u32), "{api}");
        }
        assert_eq!(emu.sp(), stack);
    }
    assert_eq!(emu.maps.read_string(destination), "hello world");
}

fn call_crt(emu: &mut Emu, library: &str, api: &str, arguments: &[u64]) -> u64 {
    call_crt_route(emu, library, api, arguments, false)
}

fn call_crt_route(emu: &mut Emu, library: &str, api: &str, arguments: &[u64], import: bool) -> u64 {
    let invoke = if import {
        helpers::invoke_winapi_import
    } else {
        helpers::invoke_winapi_export
    };
    let stack = emu.regs().rsp;
    let value = helpers::with_winapi_args(emu, |emu| invoke(emu, library, api), arguments);
    if !emu.cfg.arch.is_64bits() {
        assert_eq!(
            emu.regs().rsp,
            stack - (arguments.len() * size_of::<u32>()) as u64
        );
        emu.set_sp(stack);
    }
    assert_eq!(emu.regs().rsp, stack);
    assert!(
        !emu.api_policy.stopped(),
        "{api}: {:?}",
        emu.api_policy.last_outcome
    );
    value
}

#[test]
fn crt_wide_searches_use_utf16_units_and_return_guest_pointers() {
    for (is64, library) in iproduct!([false, true], ["msvcrt.dll", "ucrtbase.dll"]) {
        let (mut emu, text) = helpers::prepare_winapi(is64);
        let needle = text + 64;
        let other = text + 128;
        emu.maps.write_wide_string(text, "é🍁xé");
        emu.set_last_error(123);
        for (api, unit, offset) in [
            ("wcschr", 0xe9, Some(0)),
            ("wcsrchr", 0xe9, Some(8)),
            ("wcschr", 0xdf41, Some(4)),
            ("wcschr", b'x' as u64, Some(6)),
            ("wcschr", 0, Some(10)),
            ("wcsrchr", 0, Some(10)),
            ("wcsrchr", b'y' as u64, None),
        ] {
            assert_eq!(
                call_crt(&mut emu, library, api, &[text, unit]),
                offset.map_or(0, |n| text + n)
            );
        }
        for (pattern, expected) in [("xé", text + 6), ("", text), ("no", 0)] {
            emu.maps.write_wide_string(needle, pattern);
            assert_eq!(
                call_crt(&mut emu, library, "wcsstr", &[text, needle]),
                expected
            );
        }
        emu.maps.write_wide_string(text, "abababac");
        emu.maps.write_wide_string(needle, "ababac");
        assert_eq!(
            call_crt(&mut emu, library, "wcsstr", &[text, needle]),
            text + 4
        );
        emu.maps.write_wide_string(text, "🍁");
        emu.maps.write_wide_string(other, "🍃");
        for (count, expected) in [(0, 0), (1, 0), (2, -1)] {
            let result = call_crt(&mut emu, library, "wcsncmp", &[text, other, count]) as i32;
            assert_eq!(result.signum(), expected);
        }
        assert_eq!(emu.get_last_error(), 123);
    }
}

#[test]
fn crt_characters_preserve_eof_error_state_and_allocation_ownership() {
    for (is64, library) in iproduct!([false, true], CRT_LIBRARIES) {
        let (mut emu, _) = helpers::prepare_winapi(is64);
        let allocations = emu.maps.buffers.len();
        for (value, lower, upper) in [
            (b'A' as u64, b'a' as u64, b'A' as u64),
            (b'z' as u64, b'z' as u64, b'Z' as u64),
            (0, 0, 0),
            (0xc4, 0xc4, 0xc4),
            (u32::MAX as u64, u32::MAX as u64, u32::MAX as u64),
        ] {
            for (api, expected) in [
                ("tolower", lower),
                ("toupper", upper),
                ("towlower", lower as u16 as u64),
                ("towupper", upper as u16 as u64),
            ] {
                emu.set_last_error(ERROR_MARKER);
                assert_eq!(
                    call_crt(&mut emu, library, api, &[value]),
                    expected,
                    "{api}, is64={is64}"
                );
                assert_eq!(emu.get_last_error(), ERROR_MARKER);
            }
        }
        for (api, yes, no) in [
            ("isalpha", b'A', b'1'),
            ("isdigit", b'7', b'x'),
            ("isspace", b'\x0b', b'x'),
            ("isalnum", b'1', b'!'),
            ("ispunct", b'!', b' '),
            ("isupper", b'A', b'a'),
            ("islower", b'a', b'A'),
            ("isxdigit", b'f', b'g'),
        ] {
            for (value, expected) in [
                (yes as u64, true),
                (no as u64, false),
                (u32::MAX as u64, false),
                (0x80, false),
            ] {
                emu.set_last_error(ERROR_MARKER);
                assert_eq!(
                    call_crt(&mut emu, library, api, &[value]) != 0,
                    expected,
                    "{api}"
                );
                assert_eq!(emu.get_last_error(), ERROR_MARKER);
            }
        }
        assert_eq!(emu.maps.buffers.len(), allocations);
    }
}

#[test]
fn crt_errno_and_random_state_follow_runtime_thread_and_snapshot() {
    for is64 in [false, true] {
        let (mut emu, output) = helpers::prepare_winapi(is64);
        let mut parent_errno = Vec::new();
        for library in CRT_LIBRARIES {
            emu.set_last_error(ERROR_MARKER);
            for api in ["getchar", "_fgetchar"] {
                assert_eq!(call_crt(&mut emu, library, api, &[]), EOF);
                assert_eq!(emu.get_last_error(), ERROR_MARKER);
            }
            let allocations = emu.maps.buffers.len();
            for expected in [41, 18467, 6334, 26500, 19169] {
                assert_eq!(
                    call_crt(&mut emu, library, "rand", &[]),
                    expected,
                    "{library}"
                );
            }
            assert_eq!(emu.maps.buffers.len(), allocations);
            call_crt(&mut emu, library, "srand", &[1]);
            assert_eq!(call_crt(&mut emu, library, "rand", &[]), 41);
            let address = call_crt(&mut emu, library, "_errno", &[]);
            assert_ne!(address, 0);
            assert_eq!(emu.maps.read_dword(address), Some(0));
            assert_eq!(call_crt(&mut emu, library, "_errno", &[]), address);
            assert_eq!(emu.maps.buffers.len(), allocations + 1);
            assert_eq!(
                call_crt(&mut emu, library, "_set_errno", &[(-7i32) as u32 as u64]),
                0
            );
            assert_eq!(emu.maps.read_dword(address), Some((-7i32) as u32));
            assert!(emu.maps.write_dword(address, 73));
            emu.maps.fill_range(output, 0xcc, 8);
            assert_eq!(call_crt(&mut emu, library, "_get_errno", &[output]), 0);
            assert_eq!(emu.maps.read_dword(output), Some(73));
            assert_eq!(emu.maps.read_dword(output + 4), Some(0xcccc_cccc));
            assert_eq!(
                call_crt(&mut emu, library, "_get_errno", &[0]),
                EINVAL as u64
            );
            assert_eq!(
                emu.maps.read_dword(address),
                Some(EINVAL as u32),
                "{library}, is64={is64}"
            );
            assert_eq!(emu.get_last_error(), ERROR_MARKER);
            parent_errno.push(address);
        }
        assert_ne!(parent_errno[0], parent_errno[1]);
        helpers::call_winapi_export(
            &mut emu,
            "kernel32.dll",
            "CreateThread",
            &[0, 0, 0x600000, 0, 0, 0],
        );
        assert_eq!(emu.threads.len(), 2);
        assert!(ThreadScheduler::switch_to_thread(&mut emu, 1));
        let mut child_errno = Vec::new();
        for library in CRT_LIBRARIES {
            assert_eq!(call_crt(&mut emu, library, "rand", &[]), 41);
            let address = call_crt(&mut emu, library, "_errno", &[]);
            assert!(!parent_errno.contains(&address));
            assert_eq!(emu.maps.read_dword(address), Some(0));
            call_crt(&mut emu, library, "_set_errno", &[59]);
            child_errno.push(address);
        }
        emu = roundtrip_snapshot(&emu);
        for (thread, addresses, error) in [(0, parent_errno, EINVAL as u32), (1, child_errno, 59)] {
            assert!(ThreadScheduler::switch_to_thread(&mut emu, thread));
            for (library, address) in CRT_LIBRARIES.into_iter().zip(addresses) {
                assert_eq!(call_crt(&mut emu, library, "_errno", &[]), address);
                assert_eq!(emu.maps.read_dword(address), Some(error));
                assert_eq!(call_crt(&mut emu, library, "rand", &[]), 18467);
            }
        }
    }
}

#[test]
fn crt_named_imports_and_api_sets_share_the_ucrt_model() {
    for is64 in [false, true] {
        let (mut emu, output) = helpers::prepare_winapi(is64);
        call_crt_route(&mut emu, "ucrtbase.dll", "_set_errno", &[73], true);
        for (library, import) in iproduct!(
            [
                "ucrtbase.dll",
                "api-ms-win-crt-runtime-l1-1-0.dll",
                "api-ms-win-crt-string-l1-1-0.dll",
            ],
            [false, true]
        ) {
            assert_eq!(
                call_crt_route(&mut emu, library, "_get_errno", &[output], import),
                0
            );
            assert_eq!(emu.maps.read_dword(output), Some(73));
            assert_eq!(
                call_crt_route(&mut emu, library, "tolower", &[b'A' as u64], import),
                b'a' as u64
            );
        }
        call_crt_route(&mut emu, "msvcrt.dll", "_get_errno", &[output], true);
        assert_eq!(emu.maps.read_dword(output), Some(0));
    }
}

fn seek_crt(emu: &mut Emu, library: &str, file: u64, offset: i64, origin: u64) -> u64 {
    let arguments = if emu.cfg.arch.is_64bits() {
        vec![file, offset as u64, origin]
    } else {
        vec![
            file,
            offset as u32 as u64,
            (offset as u64) >> u32::BITS,
            origin,
        ]
    };
    call_crt(emu, library, "_fseeki64", &arguments)
}

fn tell_crt(emu: &mut Emu, library: &str, file: u64) -> u64 {
    let low = call_crt(emu, library, "_ftelli64", &[file]);
    if emu.cfg.arch.is_64bits() {
        low
    } else {
        (emu.regs().get_edx() << u32::BITS) | low
    }
}

#[test]
fn crt_streams_share_binary_io_seek_widths_and_output_layouts() {
    const FILE_DATA: &[u8] = b"\xff\0A\nrest";
    const FAR_POSITION: i64 = 0x1_0000_0007;
    let sandbox = tempdir().unwrap();
    let host_dir = sandbox.path().join("c/crt-streams");
    fs::create_dir_all(&host_dir).unwrap();
    for (is64, library, wide) in iproduct!([false, true], CRT_LIBRARIES, [false, true]) {
        let filename = format!("stream-{is64}-{library}-{wide}.bin");
        let host = host_dir.join(&filename);
        fs::write(&host, FILE_DATA).unwrap();
        let guest = format!("C:\\crt-streams\\{filename}");
        let (mut emu, data) = helpers::prepare_file_api(is64, sandbox.path());
        let mode = data + 0x180;
        let output = data + 0x200;
        let buffer = data + 0x300;
        if wide {
            emu.maps.write_wide_string(data, &guest);
            emu.maps.write_wide_string(mode, "r+b");
        } else {
            emu.maps.write_string(data, &guest);
            emu.maps.write_string(mode, "r+b");
        }
        emu.set_last_error(ERROR_MARKER);
        emu.maps.fill_range(output, 0xcc, 16);
        let open = if wide { "_wfopen_s" } else { "fopen_s" };
        assert_eq!(
            call_crt(&mut emu, library, open, &[output, data, mode]),
            0,
            "{library}, is64={is64}"
        );
        let file = if is64 {
            emu.maps.read_qword(output).unwrap()
        } else {
            emu.maps.read_dword(output).unwrap() as u64
        };
        assert_ne!(file, 0);
        let pointer_size = if is64 { 8 } else { 4 };
        assert_eq!(
            emu.maps.read_dword(output + pointer_size),
            Some(0xcccc_cccc)
        );
        assert_eq!(call_crt(&mut emu, library, "_fileno", &[file]), 3);
        assert_eq!(
            call_crt(&mut emu, library, "_filelength", &[3]),
            FILE_DATA.len() as u64
        );
        assert_eq!(
            call_crt(&mut emu, library, "_filelengthi64", &[3]),
            FILE_DATA.len() as u64
        );
        if !is64 {
            assert_eq!(emu.regs().get_edx(), 0);
        }
        assert_ne!(
            call_crt(&mut emu, library, "_get_osfhandle", &[3]) as u32,
            u32::MAX
        );
        assert_eq!(
            call_crt(
                &mut emu,
                library,
                "_read",
                &[3, buffer, FILE_DATA.len() as u64]
            ),
            FILE_DATA.len() as u64
        );
        assert_eq!(tell_crt(&mut emu, library, file), FILE_DATA.len() as u64);
        call_crt(&mut emu, library, "rewind", &[file]);
        assert_eq!(
            call_crt(
                &mut emu,
                library,
                "fread",
                &[buffer, 1, FILE_DATA.len() as u64, file]
            ),
            FILE_DATA.len() as u64
        );
        assert_eq!(
            emu.maps.read_bytes(buffer, FILE_DATA.len()).as_ref(),
            FILE_DATA
        );
        assert_eq!(tell_crt(&mut emu, library, file), FILE_DATA.len() as u64);
        assert_eq!(call_crt(&mut emu, library, "fgetc", &[file]), EOF);
        assert_ne!(call_crt(&mut emu, library, "feof", &[file]), 0);
        assert_eq!(seek_crt(&mut emu, library, file, -4, SEEK_END), 0);
        assert_eq!(call_crt(&mut emu, library, "feof", &[file]), 0);
        assert_eq!(call_crt(&mut emu, library, "ftell", &[file]), 4);
        assert_eq!(
            call_crt(&mut emu, library, "fgets", &[buffer, 1, file]),
            buffer
        );
        assert_eq!(emu.maps.read_byte(buffer), Some(0));
        assert_eq!(tell_crt(&mut emu, library, file), 4);
        assert_eq!(seek_crt(&mut emu, library, file, FAR_POSITION, SEEK_SET), 0);
        assert_eq!(tell_crt(&mut emu, library, file), FAR_POSITION as u64);
        assert_eq!(call_crt(&mut emu, library, "ftell", &[file]), EOF);
        call_crt(&mut emu, library, "rewind", &[file]);
        assert_eq!(tell_crt(&mut emu, library, file), 0);
        assert!(emu.maps.write_bytes(buffer, b"Z\0"));
        assert_eq!(
            call_crt(&mut emu, library, "fwrite", &[buffer, 1, 2, file]),
            2
        );
        call_crt(&mut emu, library, "rewind", &[file]);
        assert_eq!(call_crt(&mut emu, library, "_write", &[3, buffer, 2]), 2);
        assert_eq!(call_crt(&mut emu, library, "fflush", &[file]), 0);
        assert_eq!(fs::read(&host).unwrap(), b"Z\0A\nrest");
        for api in ["fread", "fwrite"] {
            assert_eq!(call_crt(&mut emu, library, api, &[0, 0, u64::MAX, 0]), 0);
            assert_eq!(
                call_crt(&mut emu, library, api, &[buffer, u64::MAX, 2, file]),
                0
            );
            assert_eq!(tell_crt(&mut emu, library, file), 2);
        }
        assert_eq!(call_crt(&mut emu, library, "fclose", &[file]), 0);
        assert!(!emu.maps.buffers.contains_key(&file));
        assert_eq!(call_crt(&mut emu, library, "fclose", &[file]), EOF);
        assert_eq!(
            call_crt(&mut emu, library, open, &[output, 0, mode]),
            EINVAL as u64
        );
        assert_eq!(emu.maps.read_dword(output), Some(0));
        assert_eq!(
            emu.maps.read_dword(output + pointer_size),
            Some(0xcccc_cccc)
        );
        assert_eq!(emu.get_last_error(), ERROR_MARKER);
    }
}

#[test]
fn crt_streams_belong_to_the_emulator_and_runtime() {
    let sandbox = tempdir().unwrap();
    for (is64, library) in iproduct!([false, true], CRT_LIBRARIES) {
        let mut emulators = Vec::new();
        for (index, bytes) in [b"first".as_slice(), b"second".as_slice()]
            .into_iter()
            .enumerate()
        {
            let root = sandbox.path().join(index.to_string());
            let host_dir = root.join("c/crt-streams");
            fs::create_dir_all(&host_dir).unwrap();
            fs::write(host_dir.join("owner.bin"), bytes).unwrap();
            let (mut emu, data) = helpers::prepare_file_api(is64, &root);
            emu.cfg.cwd_path = r"C:\crt-streams".into();
            emu.maps.write_string(data, "owner.bin");
            emu.maps.write_string(data + 0x180, "rb");
            let file = call_crt(&mut emu, library, "fopen", &[data, data + 0x180]);
            assert_ne!(file, 0);
            emulators.push((emu, data, file));
        }
        assert_eq!(
            emulators[0].2, emulators[1].2,
            "exercise equal guest addresses in independent emulators"
        );
        let (mut first, _, first_file) = emulators.remove(0);
        let (mut second, data, second_file) = emulators.remove(0);
        assert_eq!(
            call_crt(&mut first, library, "fgetc", &[first_file]),
            b'f' as u64
        );
        assert_eq!(call_crt(&mut first, library, "fclose", &[first_file]), 0);
        assert_eq!(
            call_crt(&mut second, library, "fgetc", &[second_file]),
            b's' as u64
        );
        let other = if library == "msvcrt.dll" {
            "ucrtbase.dll"
        } else {
            "msvcrt.dll"
        };
        assert_eq!(call_crt(&mut second, other, "fclose", &[second_file]), EOF);
        assert_eq!(
            call_crt(&mut second, library, "fgetc", &[second_file]),
            b'e' as u64
        );
        assert!(second.maps.write_byte(data, b'x'));
        assert_eq!(
            call_crt(&mut second, library, "fwrite", &[data, 1, 1, second_file]),
            0
        );
        assert_ne!(call_crt(&mut second, library, "ferror", &[second_file]), 0);
        assert_eq!(call_crt(&mut second, library, "feof", &[second_file]), 0);
        call_crt(&mut second, library, "clearerr", &[second_file]);
        assert_eq!(call_crt(&mut second, library, "ferror", &[second_file]), 0);
        assert_eq!(call_crt(&mut second, library, "fclose", &[second_file]), 0);
    }
}

#[test]
fn crt_environment_initialization_preserves_pointer_layers_and_runtime_copies() {
    for is64 in [false, true] {
        let (mut emu, data) = helpers::prepare_winapi(is64);
        emu.maps.write_string(data, "CRT_INITIAL");
        emu.maps.write_string(data + 0x100, "old");
        helpers::call_winapi_export(
            &mut emu,
            "kernel32.dll",
            "SetEnvironmentVariableA",
            &[data, data + 0x100],
        );
        let mut pointers = Vec::new();
        for library in CRT_LIBRARIES {
            emu.set_last_error(ERROR_MARKER);
            assert_eq!(
                call_crt(&mut emu, library, "_initialize_narrow_environment", &[]),
                0
            );
            let initial = call_crt(&mut emu, library, "_get_initial_narrow_environment", &[]);
            let cell = call_crt(&mut emu, library, "__p__environ", &[]);
            assert_ne!(initial, 0);
            assert_ne!(cell, initial);
            assert_eq!(read_pointer(&emu, cell), Some(initial));
            assert_ne!(read_pointer(&emu, initial), Some(0));
            let count = emu.maps.buffers.len();
            assert_eq!(
                call_crt(&mut emu, library, "_get_initial_narrow_environment", &[]),
                initial
            );
            assert_eq!(call_crt(&mut emu, library, "__p__environ", &[]), cell);
            assert_eq!(emu.maps.buffers.len(), count);
            let value = call_crt(&mut emu, library, "getenv", &[data]);
            assert_eq!(emu.maps.read_string(value), "old");
            assert_eq!(emu.get_last_error(), ERROR_MARKER);
            pointers.push((initial, cell));
        }
        assert_ne!(pointers[0].0, pointers[1].0);
        emu.maps.write_string(data + 0x100, "new");
        assert_eq!(
            call_crt(&mut emu, "msvcrt.dll", "_putenv_s", &[data, data + 0x100]),
            0
        );
        let updated = call_crt(&mut emu, "msvcrt.dll", "getenv", &[data]);
        let separate = call_crt(&mut emu, "ucrtbase.dll", "getenv", &[data]);
        assert_eq!(emu.maps.read_string(updated), "new");
        assert_eq!(emu.maps.read_string(separate), "old");
        assert_ne!(read_pointer(&emu, pointers[0].1), Some(pointers[0].0));
        emu = roundtrip_snapshot(&emu);
        for (library, (initial, cell)) in CRT_LIBRARIES.into_iter().zip(pointers) {
            assert_eq!(
                call_crt(&mut emu, library, "_get_initial_narrow_environment", &[]),
                initial
            );
            assert_eq!(call_crt(&mut emu, library, "__p__environ", &[]), cell);
        }
        let value = call_crt(&mut emu, "msvcrt.dll", "getenv", &[data]);
        assert_eq!(emu.maps.read_string(value), "new");
    }
}

#[test]
fn crt_environment_narrow_wide_mutation_and_invalid_parameters_share_contracts() {
    for (is64, library) in iproduct!([false, true], CRT_LIBRARIES) {
        let (mut emu, data) = helpers::prepare_winapi(is64);
        let value = data + 0x100;
        emu.set_last_error(ERROR_MARKER);
        assert_eq!(
            call_crt(&mut emu, library, "_initialize_wide_environment", &[]),
            0
        );
        let wide_cell = call_crt(&mut emu, library, "__p__wenviron", &[]);
        emu.maps.write_wide_string(data, "UNICODE=café €");
        assert_eq!(call_crt(&mut emu, library, "_wputenv", &[data]), 0);
        emu.maps.write_bytes(data, b"unicode\0");
        let ansi = call_crt(&mut emu, library, "getenv", &[data]);
        assert_eq!(emu.maps.read_bytes(ansi, 7).as_ref(), b"caf\xe9 \x80\0");
        emu.maps.write_wide_string(data, "unicode");
        let wide = call_crt(&mut emu, library, "_wgetenv", &[data]);
        assert_eq!(emu.maps.read_wide_string(wide), "café €");
        assert_ne!(read_pointer(&emu, wide_cell), Some(0));
        emu.maps.write_wide_string(value, "");
        assert_eq!(call_crt(&mut emu, library, "_wputenv_s", &[data, value]), 0);
        assert_eq!(call_crt(&mut emu, library, "_wgetenv", &[data]), 0);
        for (api, arguments, expected) in [
            ("_putenv", vec![0], u32::MAX as u64),
            ("_putenv_s", vec![0, 0], EINVAL as u64),
            ("getenv", vec![0], 0),
        ] {
            assert_eq!(call_crt(&mut emu, library, api, &arguments), expected);
            let error = call_crt(&mut emu, library, "_errno", &[]);
            assert_eq!(emu.maps.read_dword(error), Some(EINVAL as u32));
            assert_eq!(emu.get_last_error(), ERROR_MARKER);
        }
    }
}

#[test]
fn crt_descriptors_share_stream_ownership_and_binary_file_effects() {
    let sandbox = tempdir().unwrap();
    let host_dir = sandbox.path().join("c/crt-descriptors");
    fs::create_dir_all(&host_dir).unwrap();
    for (is64, library, wide) in iproduct!([false, true], CRT_LIBRARIES, [false, true]) {
        let filename = format!("descriptor-{is64}-{library}-{wide}.bin");
        let host = host_dir.join(&filename);
        fs::write(&host, b"old").unwrap();
        let (mut emu, data) = helpers::prepare_file_api(is64, sandbox.path());
        let path = format!("C:\\crt-descriptors\\{filename}");
        if wide {
            emu.maps.write_wide_string(data, &path);
        } else {
            emu.maps.write_string(data, &path);
        }
        let buffer = data + 0x200;
        let open = if wide { "_wopen" } else { "_open" };
        let errno = call_crt(&mut emu, library, "_errno", &[]);
        emu.set_last_error(ERROR_MARKER);
        let flags = _O_WRONLY | _O_CREAT | _O_TRUNC | _O_BINARY;
        let fd = call_crt(
            &mut emu,
            library,
            open,
            &[data, flags as u64, (_S_IREAD | _S_IWRITE) as u64],
        );
        assert_eq!(fd, 3);
        assert!(emu.maps.write_bytes(buffer, b"A\0\xffB"));
        assert_eq!(call_crt(&mut emu, library, "_write", &[fd, buffer, 4]), 4);
        assert_eq!(call_crt(&mut emu, library, "_read", &[fd, buffer, 1]), EOF);
        assert_eq!(emu.maps.read_dword(errno), Some(EBADF as u32));
        assert_eq!(call_crt(&mut emu, library, "_close", &[fd]), 0);
        assert_eq!(call_crt(&mut emu, library, "_close", &[fd]), EOF);
        assert_eq!(fs::read(&host).unwrap(), b"A\0\xffB");
        assert_eq!(
            call_crt(
                &mut emu,
                library,
                open,
                &[
                    data,
                    (_O_WRONLY | _O_CREAT | _O_EXCL | _O_BINARY) as u64,
                    _S_IWRITE as u64
                ]
            ),
            EOF
        );
        assert_eq!(emu.maps.read_dword(errno), Some(EEXIST as u32));
        let fd = call_crt(
            &mut emu,
            library,
            open,
            &[data, (_O_RDONLY | _O_BINARY) as u64],
        );
        assert_eq!(fd, 3);
        assert!(emu.maps.fill_range(buffer, 0xcc, 8));
        assert_eq!(call_crt(&mut emu, library, "_read", &[fd, buffer, 8]), 4);
        assert_eq!(
            emu.maps.read_bytes(buffer, 8).as_ref(),
            b"A\0\xffB\xcc\xcc\xcc\xcc"
        );
        assert_eq!(call_crt(&mut emu, library, "_read", &[fd, buffer, 8]), 0);
        assert_eq!(call_crt(&mut emu, library, "_write", &[fd, buffer, 1]), EOF);
        assert_eq!(emu.maps.read_dword(errno), Some(EBADF as u32));
        assert_eq!(call_crt(&mut emu, library, "_close", &[fd]), 0);
        let fd = call_crt(
            &mut emu,
            library,
            open,
            &[data, (_O_WRONLY | _O_APPEND | _O_BINARY) as u64],
        );
        assert_eq!(call_crt(&mut emu, library, "_write", &[fd, buffer, 1]), 1);
        assert_eq!(call_crt(&mut emu, library, "_close", &[fd]), 0);
        assert_eq!(fs::read(&host).unwrap(), b"A\0\xffBA");
        assert_eq!(call_crt(&mut emu, library, "_write", &[1, buffer, 4]), 4);
        assert_eq!(emu.emulated_stdout, b"A\0\xffB");
        assert_eq!(call_crt(&mut emu, library, "_close", &[1]), 0);
        assert_eq!(call_crt(&mut emu, library, "_write", &[1, buffer, 4]), EOF);
        let fd = call_crt(
            &mut emu,
            library,
            open,
            &[data, (_O_WRONLY | _O_APPEND | _O_BINARY) as u64],
        );
        assert_eq!(fd, 1, "reuse the lowest released descriptor");
        assert_eq!(call_crt(&mut emu, library, "_write", &[fd, buffer, 1]), 1);
        assert_eq!(call_crt(&mut emu, library, "_close", &[fd]), 0);
        assert_eq!(emu.emulated_stdout, b"A\0\xffB");
        assert_eq!(fs::read(&host).unwrap(), b"A\0\xffBAA");
        assert_eq!(emu.get_last_error(), ERROR_MARKER);
    }
}

fn assert_terminator_is_vector_readable(emu: &Emu, terminator: u64) {
    for width in [16, 32] {
        let start = terminator & !(width as u64 - 1);
        let bytes = emu
            .maps
            .try_read_bytes(start, width)
            .expect("read aligned vector containing the terminator");
        assert_eq!(bytes[(terminator - start) as usize], 0);
    }
}

#[test]
fn crt_startup_arguments_keep_native_pointer_layers_and_snapshot_state() {
    for is64 in [false, true] {
        let (mut emu, data) = helpers::prepare_winapi(is64);
        emu.cfg.filename = r"C:\Program Files\fixture.exe".into();
        emu.cfg.arguments = r#""a b" "" c\"d "é""#.into();
        emu.set_last_error(ERROR_MARKER);
        let width = if is64 { 8 } else { 4 };
        let mut saved = Vec::new();
        for library in CRT_LIBRARIES {
            let count = call_crt(&mut emu, library, "__p___argc", &[]);
            assert_eq!(emu.maps.read_dword(count), Some(5));
            for (api, wide) in [("__p___argv", false), ("__p___wargv", true)] {
                let cell = call_crt(&mut emu, library, api, &[]);
                assert_eq!(call_crt(&mut emu, library, api, &[]), cell);
                let table = read_pointer(&emu, cell).unwrap();
                assert_ne!(cell, table);
                for (index, expected) in [r"C:\Program Files\fixture.exe", "a b", "", "c\"d", "é"]
                    .into_iter()
                    .enumerate()
                {
                    let address = read_pointer(&emu, table + index as u64 * width).unwrap();
                    let units: Vec<_> = expected.encode_utf16().collect();
                    let length = Encoding::from_wide(wide).encode(&units).len() as u64;
                    assert_terminator_is_vector_readable(&emu, address + length);
                    if wide {
                        assert_eq!(emu.maps.read_wide_string(address), expected);
                    } else if expected == "é" {
                        assert_eq!(emu.maps.read_bytes(address, 2).as_ref(), b"\xe9\0");
                    } else {
                        assert_eq!(emu.maps.read_string(address), expected);
                    }
                }
                assert_eq!(read_pointer(&emu, table + 5 * width), Some(0));
                emu.maps.fill_range(data, 0xcc, 32);
                let name = if wide {
                    "__wgetmainargs"
                } else {
                    "__getmainargs"
                };
                assert_eq!(
                    call_crt_route(
                        &mut emu,
                        library,
                        name,
                        &[data, data + 8, data + 16, 0, 0],
                        true
                    ),
                    0
                );
                assert_eq!(emu.maps.read_dword(data), Some(5));
                assert_eq!(emu.maps.read_dword(data + 4), Some(0xcccccccc));
                assert_eq!(read_pointer(&emu, data + 8), Some(table));
                let env = read_pointer(&emu, data + 16).unwrap();
                assert_ne!(read_pointer(&emu, env), Some(0));
                saved.push((library, api, cell));
            }
            assert_eq!(
                call_crt(
                    &mut emu,
                    library,
                    "_configure_narrow_argv",
                    &[CRT_ARGV_UNEXPANDED_ARGUMENTS as u64]
                ),
                0
            );
            assert_eq!(
                call_crt(
                    &mut emu,
                    library,
                    "_configure_wide_argv",
                    &[u32::MAX as u64]
                ),
                EINVAL as u64
            );
            assert_eq!(emu.get_last_error(), ERROR_MARKER);
        }
        assert_ne!(saved[0].2, saved[2].2);
        emu = roundtrip_snapshot(&emu);
        for (library, api, cell) in saved {
            assert_eq!(call_crt(&mut emu, library, api, &[]), cell);
        }
    }
}

#[test]
fn crt_argument_parsing_handles_quotes_and_rejects_unmodeled_expansion() {
    for (text, expected) in [
        (r#""a b c" d e"#, vec!["a b c", "d", "e"]),
        (r#"a\\\b d"e f"g h"#, vec![r"a\\\b", "de fg", "h"]),
        (r#"a\\\"b c d"#, vec![r#"a\"b"#, "c", "d"]),
        (r#"a\\\\"b c" d e"#, vec![r"a\\b c", "d", "e"]),
        (r#"a"b"" c d"#, vec!["ab\" c d"]),
    ] {
        let (mut emu, _) = helpers::prepare_winapi(true);
        emu.cfg.arguments = text.into();
        let count = call_crt(&mut emu, "ucrtbase.dll", "__p___argc", &[]);
        assert_eq!(emu.maps.read_dword(count), Some(expected.len() as u32 + 1));
        let cell = call_crt(&mut emu, "ucrtbase.dll", "__p___argv", &[]);
        let table = read_pointer(&emu, cell).unwrap();
        for (index, expected) in expected.into_iter().enumerate() {
            let address = read_pointer(&emu, table + (index as u64 + 1) * 8).unwrap();
            assert_eq!(emu.maps.read_string(address), expected, "{text}");
        }
    }
    let (mut emu, data) = helpers::prepare_winapi(false);
    emu.cfg.arguments = "*.exe".into();
    assert_eq!(
        call_crt(
            &mut emu,
            "ucrtbase.dll",
            "_configure_narrow_argv",
            &[CRT_ARGV_EXPANDED_ARGUMENTS as u64]
        ),
        ENOSYS as u64
    );
    assert!(emu.maps.fill_range(data, 0xcc, 32));
    assert_eq!(
        call_crt(
            &mut emu,
            "msvcrt.dll",
            "__getmainargs",
            &[data, data + 8, data + 16, 1, 0]
        ),
        u32::MAX as u64
    );
    assert_eq!(emu.maps.read_dword(data), Some(0xcccccccc));
}

#[test]
fn standard_streams_share_descriptors_and_reopen_preserves_file_pointer() {
    let sandbox = tempdir().unwrap();
    let dir = sandbox.path().join("c/crt-streams");
    fs::create_dir_all(&dir).unwrap();
    for (is64, library) in iproduct!([false, true], CRT_LIBRARIES) {
        let (mut emu, data) = helpers::prepare_file_api(is64, sandbox.path());
        let stdout = call_crt(&mut emu, library, "__acrt_iob_func", &[1]);
        assert_ne!(stdout, 0);
        assert_eq!(call_crt(&mut emu, library, "_fileno", &[stdout]), 1);
        let unbuffered = [stdout, 0, _IONBF as u64, 0];
        assert_eq!(call_crt(&mut emu, library, "setvbuf", &unbuffered), 0);
        assert_eq!(call_crt(&mut emu, library, "fflush", &[stdout]), 0);
        emu.maps.write_bytes(data, b"msg\xff\0");
        assert_ne!(call_crt(&mut emu, library, "fputs", &[data, stdout]), EOF);
        assert_eq!(emu.emulated_stdout, b"msg\xff");
        let filename = format!("redirect-{is64}-{library}.bin");
        emu.maps
            .write_wide_string(data, &format!("C:\\crt-streams\\{filename}"));
        emu.maps.write_wide_string(data + 256, "wb");
        assert_eq!(
            call_crt(&mut emu, library, "_wfreopen", &[data, data + 256, stdout]),
            stdout
        );
        assert_eq!(call_crt(&mut emu, library, "_fileno", &[stdout]), 1);
        assert_eq!(call_crt(&mut emu, library, "fputc", &[0x1ff, stdout]), 0xff);
        assert_eq!(call_crt(&mut emu, library, "fclose", &[stdout]), 0);
        assert_eq!(call_crt(&mut emu, library, "setvbuf", &unbuffered), EOF);
        assert_eq!(fs::read(dir.join(filename)).unwrap(), [0xff]);
        assert_eq!(call_crt(&mut emu, library, "fputc", &[0, stdout]), EOF);
    }
}

#[test]
fn crt_bounded_strings_respect_capacity_count_and_guest_units() {
    for (is64, library) in iproduct!([false, true], CRT_LIBRARIES) {
        let (mut emu, dest) = helpers::prepare_winapi(is64);
        let src = dest + 64;
        let errno = call_crt(&mut emu, library, "_errno", &[]);
        for (width, raw, copy, counted, append) in [
            (1, 0xe9u16, "strcpy_s", "strncpy_s", "strcat_s"),
            (2, 0xd800u16, "wcscpy_s", "wcsncpy_s", "wcscat_s"),
        ] {
            let unit = &raw.to_le_bytes()[..width];
            let source = [unit, unit, &[0, 0][..width]].concat();
            assert!(emu.maps.write_bytes(src, &source));
            for (name, capacity, input, count, expected, used) in [
                (copy, 3, src, None, 0, 2),
                (copy, 2, src, None, ERANGE, 0),
                (copy, 2, 0, None, EINVAL, 0),
                (counted, 2, src, Some(1), 0, 1),
                (counted, 2, src, Some(2), ERANGE, 0),
                (counted, 2, src, Some(_TRUNCATE), STRUNCATE, 1),
                (counted, 3, src, Some(_TRUNCATE), 0, 2),
                (counted, 1, 0, Some(0), 0, 0),
                (append, 4, src, None, 0, 3),
                (append, 2, src, None, ERANGE, 0),
                (append, 1, src, None, EINVAL, 0),
            ] {
                emu.maps.memset(dest, 0xa5, 16);
                if name == append {
                    emu.maps.write_bytes(dest, unit);
                    if capacity > 1 {
                        emu.maps.write_bytes(dest + width as u64, &[0, 0][..width]);
                    }
                }
                emu.maps.write_dword(errno, 77);
                emu.set_last_error(ERROR_MARKER);
                let mut args = vec![dest, capacity, input];
                args.extend(count);
                assert_eq!(
                    call_crt(&mut emu, library, name, &args),
                    expected as u64,
                    "{library}!{name}"
                );
                assert_eq!(
                    emu.maps.read_bytes(dest, used * width).as_ref(),
                    unit.repeat(used)
                );
                assert_eq!(
                    emu.maps
                        .read_bytes(dest + (used * width) as u64, width)
                        .as_ref(),
                    &[0, 0][..width]
                );
                assert_eq!(
                    emu.maps.read_byte(dest + capacity * width as u64),
                    Some(0xa5)
                );
                assert_eq!(
                    emu.maps.read_dword(errno),
                    Some(if matches!(expected, EINVAL | ERANGE) {
                        expected as u32
                    } else {
                        77
                    })
                );
                assert_eq!(emu.get_last_error(), ERROR_MARKER);
            }
            assert_eq!(call_crt(&mut emu, library, counted, &[0, 0, 0, 0]), 0);
        }
    }
}

#[test]
fn crt_text_floats_use_numeric_prefixes_locales_and_the_float_return_register() {
    for (is64, library) in iproduct!([false, true], CRT_LIBRARIES) {
        let (mut emu, text) = helpers::prepare_winapi(is64);
        let errno = call_crt(&mut emu, library, "_errno", &[]);
        emu.maps.write_dword(errno, 77);
        let locale = text + 128;
        let info = text + 160;
        let convention = text + 512;
        let decimal = text + 544;
        let legacy = library == "msvcrt.dll";
        let offset = match (legacy, is64) {
            (true, true) => 296,
            (true, false) => 188,
            (false, true) => 248,
            (false, false) => 136,
        };
        for (address, pointer) in [
            (locale, info),
            (info + offset, convention),
            (convention, decimal),
        ] {
            assert!(write_pointer(&mut emu, address, pointer));
        }
        emu.maps.write_string(decimal, ",");
        for (name, wide, localized) in [
            ("atof", false, false),
            ("_atof_l", false, true),
            ("_wtof", true, false),
            ("_wtof_l", true, true),
        ] {
            for (token, loc, expected) in [
                (" \u{b}-12.5e1tail", 0, -125.0),
                ("1e+tail", 0, 1.0),
                ("1D2", 0, if legacy { 100.0 } else { 1.0 }),
                ("infinity", 0, if legacy { 0.0 } else { f64::INFINITY }),
                ("0x1.8p2", 0, if legacy { 0.0 } else { 6.0 }),
                ("0x1p-1074", 0, if legacy { 0.0 } else { f64::from_bits(1) }),
                ("-0", 0, -0.0),
                ("1,25xyz", locale, if localized { 1.25 } else { 1.0 }),
            ] {
                if wide {
                    emu.maps.write_wide_string(text, token);
                } else {
                    emu.maps.write_string(text, token);
                }
                let args = [text, loc];
                emu.set_last_error(ERROR_MARKER);
                emu.regs_mut().xmm0 = 42.0f64.to_bits() as u128;
                call_crt(&mut emu, library, name, &args[..1 + usize::from(localized)]);
                let value = if is64 {
                    f64::from_bits(emu.regs().xmm0 as u64)
                } else {
                    emu.fpu_mut().pop_f64()
                };
                assert_eq!(
                    value.to_bits(),
                    expected.to_bits(),
                    "{library}!{name}({token})"
                );
                assert_eq!(emu.get_last_error(), ERROR_MARKER);
                assert_eq!(emu.maps.read_dword(errno), Some(77));
            }
        }
    }
}

#[test]
fn formatted_streams_and_standard_descriptors_use_real_outputs() {
    for (is64, library) in iproduct!([false, true], CRT_LIBRARIES) {
        let (mut emu, data) = helpers::prepare_winapi(is64);
        let output = call_crt(&mut emu, library, "__acrt_iob_func", &[1]);
        let handle = call_crt(&mut emu, library, "_get_osfhandle", &[1]);
        assert_eq!(
            handle,
            helpers::call_winapi_export(&mut emu, "kernel32.dll", "GetStdHandle", &[0xffff_fff5])
        );
        emu.maps.write_bytes(data, b"%d:%s%%:%p\0");
        emu.maps.write_bytes(data + 64, b"x\xff\0");
        let ptr = data + 128;
        let (pointer, expected) = if is64 {
            let pointer = 0x1234_0000_0000_abcd;
            emu.maps.write_qword(ptr, u32::MAX as u64);
            emu.maps.write_qword(ptr + 8, data + 64);
            emu.maps.write_qword(ptr + 16, pointer);
            (pointer, b"-1:x\xff%:123400000000ABCD".as_slice())
        } else {
            let pointer = 0xabcd;
            emu.maps.write_dword(ptr, u32::MAX);
            emu.maps.write_dword(ptr + 4, (data + 64) as u32);
            emu.maps.write_dword(ptr + 8, pointer);
            (u64::from(pointer), b"-1:x\xff%:0000ABCD".as_slice())
        };
        let options =
            _CRT_INTERNAL_PRINTF_LEGACY_WIDE_SPECIFIERS | _CRT_INTERNAL_PRINTF_STANDARD_ROUNDING;
        for api in ["fprintf", "vfprintf", "__stdio_common_vfprintf"] {
            let args = match api {
                "fprintf" => vec![output, data, u32::MAX as u64, data + 64, pointer],
                "vfprintf" => vec![output, data, ptr],
                _ if is64 => vec![options, output, data, 0, ptr],
                _ => vec![options, 0, output, data, 0, ptr],
            };
            emu.emulated_stdout.clear();
            assert_eq!(
                call_crt(&mut emu, library, api, &args),
                expected.len() as u64
            );
            assert_eq!(emu.emulated_stdout, expected);
        }
    }
}

#[test]
fn crt_named_text_functions_share_cdecl_storage_and_return_width() {
    let dll = "msvcrt.dll";
    for (is64, wide) in iproduct!([false, true], [false, true]) {
        let (mut emu, text) = helpers::prepare_winapi(is64);
        let (lower, upper, lower_s, upper_s, dup, decimal) = if wide {
            (
                "_wcslwr",
                "_wcsupr",
                "_wcslwr_s",
                "_wcsupr_s",
                "_wcsdup",
                "_wtoi64",
            )
        } else {
            (
                "_strlwr",
                "_strupr",
                "_strlwr_s",
                "_strupr_s",
                "_strdup",
                "_atoi64",
            )
        };
        let width = if wide { 2 } else { 1 };
        let encode = |s: &str| -> Vec<u8> {
            if wide {
                s.encode_utf16()
                    .chain(Some(0))
                    .flat_map(u16::to_le_bytes)
                    .collect()
            } else {
                s.bytes().chain(Some(0)).collect()
            }
        };
        emu.maps.write_bytes(text, &encode("AbC"));
        emu.set_last_error(123);
        for (api, expected) in [
            (lower, "abc"),
            (upper, "ABC"),
            (lower_s, "abc"),
            (upper_s, "ABC"),
        ] {
            let safe = api.ends_with("_s");
            let args = if safe { vec![text, 4] } else { vec![text] };
            assert_eq!(
                call_crt_route(&mut emu, dll, api, &args, true),
                if safe { 0 } else { text },
                "{api}"
            );
            assert_eq!(
                emu.maps.read_byte(text + 2 * width),
                Some(expected.as_bytes()[2])
            );
        }
        if !wide {
            let bytes = [0x82, 0xa0, 0];
            emu.maps.write_bytes(text, &bytes);
            let mb = call_crt_route(&mut emu, dll, "_mbsdup", &[text], true);
            assert_ne!(mb, 0);
            assert_ne!(mb, text);
            assert_eq!(emu.maps.read_bytes(mb, bytes.len()).as_ref(), bytes);
            call_crt_route(&mut emu, dll, "free", &[mb], true);
            emu.maps.write_bytes(text, &encode("ABC"));
        }
        let copy = call_crt_route(&mut emu, dll, dup, &[text], true);
        assert_ne!(copy, 0);
        assert_ne!(copy, text);
        assert_eq!(emu.maps.read_byte(copy + 2 * width), Some(b'C'));
        call_crt_route(&mut emu, dll, "free", &[copy], true);
        assert_eq!(
            call_crt_route(&mut emu, dll, lower_s, &[text, 2], true),
            EINVAL as u64
        );
        assert_eq!(emu.maps.read_byte(text), Some(0));
        emu.maps.write_bytes(text, &encode(" -4294967297tail"));
        let low = call_crt_route(&mut emu, dll, decimal, &[text], true);
        let result = if is64 {
            low
        } else {
            (emu.regs().rdx << 32) | low
        };
        assert_eq!(result, (-4294967297i64) as u64);
        let message = call_crt_route(&mut emu, dll, "strerror", &[EINVAL as u64], true);
        assert_eq!(emu.maps.read_string(message), "Invalid argument");
        assert_eq!(
            call_crt_route(&mut emu, dll, "strerror", &[ENOENT as u64], true),
            message
        );
        assert_eq!(emu.get_last_error(), 123);
    }
}

#[test]
fn ucrt_imports_and_exports_preserve_crt_widths_state_and_caller_owned_arguments() {
    for (is64, import) in iproduct!([false, true], [false, true]) {
        let (mut emu, data) = helpers::prepare_winapi(is64);
        let invoke = |emu: &mut Emu, api: &str, args: &[u64]| {
            call_crt_route(emu, "ucrtbase.dll", api, args, import)
        };
        emu.maps.write_bytes(data, &[0xa5; 16]);
        let seconds = invoke(&mut emu, "_time32", &[data]);
        assert_eq!(emu.maps.read_dword(data), Some(seconds as u32));
        assert_eq!(emu.maps.read_dword(data + 4), Some(0xa5a5a5a5));
        emu.regs_mut().rdx = u64::MAX;
        assert_eq!(invoke(&mut emu, "_time64", &[data]), seconds);
        assert_eq!(emu.maps.read_qword(data), Some(seconds));
        if !is64 {
            assert_eq!(emu.regs().get_edx(), 0);
        }
        let pointer = invoke(&mut emu, "__p__fmode", &[]);
        assert_ne!(pointer, 0);
        assert_eq!(invoke(&mut emu, "_set_fmode", &[_O_BINARY as _]), 0);
        assert_eq!(invoke(&mut emu, "__p__fmode", &[]), pointer);
        assert_eq!(emu.maps.read_dword(pointer), Some(_O_BINARY as _));
        let decorated = if is64 {
            "?_set_new_handler@@YAP6AH_K@ZP6AH0@Z@Z"
        } else {
            "?_set_new_handler@@YAP6AHI@ZP6AHI@Z@Z"
        };
        let crt = |emu: &mut Emu, name, args: &[u64]| {
            call_crt_route(emu, "msvcrt.dll", name, args, import)
        };
        assert_eq!(crt(&mut emu, decorated, &[data]), 0);
        assert_eq!(crt(&mut emu, "_query_new_handler", &[]), data);
        assert_eq!(crt(&mut emu, "_set_new_handler", &[0]), data);
        assert_eq!(
            invoke(&mut emu, "_set_invalid_parameter_handler", &[data]),
            0
        );
        assert_eq!(
            invoke(&mut emu, "_set_invalid_parameter_handler", &[0]),
            data
        );
        emu.maps.write_bytes(data, b"  -7z\0");
        assert_eq!(
            invoke(&mut emu, "strtol", &[data, data + 32, 10]) as u32,
            (-7i32) as u32
        );
        assert_eq!(read_pointer(&emu, data + 32), Some(data + 4));
        emu.maps.write_bytes(data, &[0x80, 0, 0xff, 0]);
        assert!((invoke(&mut emu, "strcmp", &[data, data + 2]) as i32) < 0);
        let table = data + 64;
        let width = pointer_size(&emu);
        emu.maps.write_bytes(table, &[0xa5; 32]);
        assert_eq!(invoke(&mut emu, "_initialize_onexit_table", &[table]), 0);
        assert_eq!(emu.maps.read_byte(table + width * 3), Some(0xa5));
        assert_eq!(
            invoke(&mut emu, "_register_onexit_function", &[table, data]),
            0
        );
        let first = read_pointer(&emu, table).unwrap();
        assert_eq!(read_pointer(&emu, first), Some(data));
        assert_eq!(read_pointer(&emu, table + width), Some(first + width));
    }
}

#[test]
fn crt_command_data_exports_and_accessors_share_the_same_guest_cell() {
    for (is64, library, (symbol, accessor, wide)) in iproduct!(
        [false, true],
        CRT_LIBRARIES,
        [
            ("_acmdln", "__p__acmdln", false),
            ("_wcmdln", "__p__wcmdln", true)
        ]
    ) {
        let (mut emu, data) = helpers::prepare_winapi(is64);
        emu.cfg.filename = r"C:\tool.exe".into();
        emu.cfg.arguments = "-v".into();
        let exported = helpers::register_single_export(&mut emu, library, data, symbol);
        init_command_cells(&mut emu).unwrap();
        let cell = call_crt_route(&mut emu, library, accessor, &[], true);
        assert_eq!(cell, exported);
        let value = read_pointer(&emu, cell).unwrap();
        assert_ne!(value, 0);
        let units = Encoding::from_wide(wide).read(&emu, value).unwrap();
        assert!(String::from_utf16(&units).unwrap().ends_with(" -v"));
        assert!(write_pointer(&mut emu, cell, data));
        init_command_cells(&mut emu).unwrap();
        assert_eq!(read_pointer(&emu, cell), Some(data));
    }
}

#[test]
fn winmain_command_line_skips_only_the_image_and_leading_space() {
    for (is64, wide, args) in iproduct!(
        [false, true],
        [false, true],
        ["", "  \t\"two words\"  tail"]
    ) {
        let (mut emu, _) = helpers::prepare_winapi(is64);
        emu.cfg.filename = r"C:\program files\tool.exe".into();
        emu.cfg.arguments = args.into();
        let (full, tail) = if wide {
            ("GetCommandLineW", "_o__get_wide_winmain_command_line")
        } else {
            ("GetCommandLineA", "_get_narrow_winmain_command_line")
        };
        let base = helpers::call_winapi_export(&mut emu, "kernel32.dll", full, &[]);
        let pointer = call_crt_route(&mut emu, "ucrtbase.dll", tail, &[], true);
        let encoding = Encoding::from_wide(wide);
        let units = encoding.read(&emu, base).unwrap();
        let suffix = args.trim_start();
        assert_eq!(
            pointer,
            base + ((units.len() - suffix.len()) * encoding.width()) as u64
        );
        assert_eq!(
            encoding.read(&emu, pointer).unwrap(),
            suffix.encode_utf16().collect::<Vec<_>>()
        );
        assert_eq!(call_crt(&mut emu, "msvcrt.dll", "_ismbblead", &[0x81]), 0);
    }
}

#[test]
fn ucrt_optimized_exports_forward_the_callers_cdecl_frame() {
    for is64 in [false, true] {
        let (mut emu, _) = helpers::prepare_winapi(is64);
        emu.set_api_mode(ApiMode::Strict);
        for (api, kind) in [("_o__set_app_type", 2), ("_set_app_type", 1)] {
            call_crt_route(&mut emu, "ucrtbase.dll", api, &[kind], true);
            let state = emu.maps.get_map_by_name("ucrt_app_type").unwrap();
            assert_eq!(emu.maps.read_dword(state.get_base()), Some(kind as u32));
        }
    }
}

#[test]
fn mfc42u_ordinal_returns_per_emulator_x86_module_state() {
    const VERSION_OFFSET: u64 = 0x2040;
    let state = |emu: &mut Emu| helpers::call_winapi_import(emu, "MFC42u.dll", "#1165", &[]);
    let (mut emu, _) = helpers::prepare_winapi(false);
    let first = state(&mut emu);
    assert_ne!(first, 0);
    assert!(emu.maps.write_dword(first + VERSION_OFFSET, 0x600));
    assert_eq!(state(&mut emu), first);
    let mut restored = roundtrip_snapshot(&emu);
    let addr = state(&mut restored);
    assert_eq!(restored.maps.read_dword(addr + VERSION_OFFSET), Some(0x600));
    let (mut other, _) = helpers::prepare_winapi(false);
    let fresh = state(&mut other);
    assert_eq!(other.maps.read_dword(fresh + VERSION_OFFSET), Some(0));
}

#[test]
fn command_line_pointers_agree_across_kernel_dlls_and_crt_accessors() {
    for (is64, initialized) in iproduct!([false, true], [false, true]) {
        let (mut emu, _) = helpers::prepare_winapi(is64);
        emu.cfg.exe_name = "tést tool.exe".into();
        emu.cfg.filename = r"C:\tést tool.exe".into();
        emu.cfg.arguments = "-v".into();
        if initialized {
            if is64 {
                peb64::init_arguments(&mut emu).unwrap();
            } else {
                peb32::init_arguments(&mut emu).unwrap();
            }
        }
        let expected = r#""C:\tést tool.exe" -v"#;
        let units: Vec<_> = expected.encode_utf16().collect();
        for (api, accessor, wide) in [
            ("GetCommandLineW", "__p__wcmdln", true),
            ("GetCommandLineA", "__p__acmdln", false),
        ] {
            let value = helpers::call_winapi_export(&mut emu, "kernel32.dll", api, &[]);
            assert_eq!(
                helpers::call_winapi_export(&mut emu, "kernelbase.dll", api, &[]),
                value
            );
            let cell = call_crt(&mut emu, "ucrtbase.dll", accessor, &[]);
            assert_eq!(read_pointer(&emu, cell), Some(value));
            let encoding = Encoding::from_wide(wide);
            assert_eq!(encoding.read(&emu, value).unwrap(), units);
            let length = encoding.encode(&units).len() as u64;
            assert_terminator_is_vector_readable(&emu, value + length);
        }
    }
}

#[test]
fn crt_integer_base_zero_and_token_state_use_guest_pointer_width() {
    for (is64, library) in iproduct!([false, true], CRT_LIBRARIES) {
        let (mut emu, data) = helpers::prepare_winapi(is64);
        emu.maps.write_bytes(data, &[0xa5; 16]);
        let seconds = call_crt(&mut emu, library, "_time32", &[data]);
        assert_eq!(emu.maps.read_dword(data), Some(seconds as u32));
        assert_eq!(emu.maps.read_byte(data + 4), Some(0xa5));
        assert_eq!(call_crt(&mut emu, library, "_time64", &[data]), seconds);
        assert_eq!(emu.maps.read_qword(data), Some(seconds));
        emu.maps.write_bytes(data, b"0xff!\0");
        for api in ["strtol", "strtoul"] {
            assert_eq!(call_crt(&mut emu, library, api, &[data, data + 32, 0]), 255);
            assert_eq!(read_pointer(&emu, data + 32), Some(data + 4));
        }
        for api in ["strtok", "strtok_s"] {
            emu.maps.write_bytes(data, b",a,,b\0");
            emu.maps.write_bytes(data + 16, b",\0");
            let args = |text| {
                if api == "strtok_s" {
                    vec![text, data + 16, data + 32]
                } else {
                    vec![text, data + 16]
                }
            };
            assert_eq!(call_crt(&mut emu, library, api, &args(data)), data + 1);
            assert_eq!(call_crt(&mut emu, library, api, &args(0)), data + 4);
            assert_eq!(call_crt(&mut emu, library, api, &args(0)), 0);
        }
    }
}

#[test]
fn qsort_calls_the_guest_comparator_on_whole_records() {
    const COMPARE: u64 = 0x2800_0000;
    for (is64, library) in iproduct!([false, true], CRT_LIBRARIES) {
        let (mut emu, data) = helpers::prepare_winapi(is64);
        emu.maps
            .create_map("crt_compare", COMPARE, 4096, Permission::READ_WRITE_EXECUTE)
            .unwrap();
        let mut code = Vec::new();
        if !is64 {
            // x86 cdecl passes both element addresses on the stack.
            code.extend([0x8b, 0x4c, 0x24, 4, 0x8b, 0x54, 0x24, 8]);
        }
        // Return the signed difference of the keys at [ecx] and [edx].
        code.extend([0x8b, 0x01, 0x2b, 0x02, 0xc3]);
        assert!(emu.maps.write_bytes(COMPARE, &code));
        emu.set_pc(COMPARE + 64);
        let width = size_of::<u64>() as u64;
        let values = [5u32, 1, 3, 5, 2, 9];
        for (i, key) in values.iter().enumerate() {
            let item = data + width * i as u64;
            assert!(emu.maps.write_dword(item, *key));
            assert!(emu.maps.write_dword(item + 4, !key));
        }
        for count in [0, 1, values.len()] {
            call_crt(
                &mut emu,
                library,
                "qsort",
                &[data, count as u64, width, COMPARE],
            );
            let mut sorted = values;
            sorted[..count].sort_unstable();
            for (i, key) in sorted.iter().enumerate() {
                let item = data + width * i as u64;
                assert_eq!(emu.maps.read_dword(item), Some(*key));
                assert_eq!(emu.maps.read_dword(item + 4), Some(!key));
            }
        }
    }
}

#[test]
fn crt_termination_runs_callbacks_in_reverse_order_and_keeps_the_runtimes_separate() {
    const CODE: u64 = 0x2800_0000;
    const COUNT: u32 = CODE as u32 + 0x100;
    for is64 in [false, true] {
        let (mut emu, table) = helpers::prepare_winapi(is64);
        emu.maps
            .create_map("crt_callbacks", CODE, 4096, Permission::READ_WRITE_EXECUTE)
            .unwrap();
        for (offset, digit) in [(0, 1u8), (32, 2), (96, 3)] {
            // mov eax, COUNT; shl dword ptr [eax], 4; or byte ptr [eax], digit; ret
            let mut body = vec![0xb8];
            body.extend(COUNT.to_le_bytes());
            body.extend([0xc1, 0x20, 4, 0x80, 0x08, digit]);
            if !is64 && offset == 96 {
                body.extend([0xc2, 12, 0]); // TLS callback, ret 12
            } else {
                body.push(0xc3);
            }
            emu.maps.write_bytes(CODE + offset, &body);
        }
        emu.regs_mut().rip = CODE + 64;
        emu.maps.write_byte(CODE + 64, 0x90);
        for dll in ["ucrtbase.dll", "msvcrt.dll"] {
            assert_eq!(call_crt(&mut emu, dll, "_crt_atexit", &[CODE]), 0);
            assert_eq!(call_crt(&mut emu, dll, "_onexit", &[CODE + 32]), CODE + 32);
        }
        call_crt(
            &mut emu,
            "ucrtbase.dll",
            "_register_thread_local_exe_atexit_callback",
            &[CODE + 96],
        );
        call_crt(&mut emu, "ucrtbase.dll", "_c_exit", &[]);
        assert_eq!(emu.maps.read_dword(COUNT.into()), Some(0));
        call_crt(&mut emu, "ucrtbase.dll", "_cexit", &[]);
        assert_eq!(emu.maps.read_dword(COUNT.into()), Some(0x321));
        call_crt(&mut emu, "ucrtbase.dll", "_cexit", &[]);
        assert_eq!(emu.maps.read_dword(COUNT.into()), Some(0x321));
        call_crt(&mut emu, "msvcrt.dll", "_cexit", &[]);
        assert_eq!(emu.maps.read_dword(COUNT.into()), Some(0x32121));
        assert_eq!(
            call_crt(
                &mut emu,
                "ucrtbase.dll",
                "_initialize_onexit_table",
                &[table]
            ),
            0
        );
        assert_eq!(
            call_crt(
                &mut emu,
                "ucrtbase.dll",
                "_register_onexit_function",
                &[table, CODE]
            ),
            0
        );
        assert_eq!(
            call_crt(&mut emu, "ucrtbase.dll", "_execute_onexit_table", &[table]),
            0
        );
        assert_eq!(emu.maps.read_dword(COUNT.into()), Some(0x321211));
    }
}

#[test]
fn crt_locale_mode_uses_one_argument() {
    for is64 in [false, true] {
        let (mut emu, _) = helpers::prepare_winapi(is64);
        for dll in ["msvcrt.dll", "ucrtbase.dll"] {
            let change = |emu: &mut Emu, mode: i32| {
                call_crt(emu, dll, "_configthreadlocale", &[u64::from(mode as u32)]) as i32
            };
            assert_eq!(change(&mut emu, 0), _DISABLE_PER_THREAD_LOCALE);
            assert_eq!(
                change(&mut emu, _ENABLE_PER_THREAD_LOCALE),
                _DISABLE_PER_THREAD_LOCALE
            );
            assert_eq!(change(&mut emu, 0), _ENABLE_PER_THREAD_LOCALE);
            assert_eq!(change(&mut emu, 9), -1);
            assert_eq!(
                change(&mut emu, _DISABLE_PER_THREAD_LOCALE),
                _ENABLE_PER_THREAD_LOCALE
            );
        }
    }
}

#[test]
fn crt_absolute_value_preserves_last_error() {
    for (is64, library) in iproduct!([false, true], CRT_LIBRARIES) {
        let (mut emu, _) = helpers::prepare_winapi(is64);
        for api in ["abs", "labs"] {
            emu.set_last_error(ERROR_MARKER);
            assert_eq!(call_crt(&mut emu, library, api, &[(-7i32) as u64]), 7);
            assert_eq!(emu.get_last_error(), ERROR_MARKER);
        }
    }
}

#[test]
fn crt_operators_share_the_runtime_allocator() {
    for (is64, import) in iproduct!([false, true], [false, true]) {
        let (mut emu, _) = helpers::prepare_winapi(is64);
        let (new, delete) = if is64 {
            ("??2@YAPEAX_K@Z", "??3@YAXPEAX@Z")
        } else {
            ("??2@YAPAXI@Z", "??3@YAXPAX@Z")
        };
        let mut invoke = |api, value| call_crt_route(&mut emu, "msvcrt.dll", api, &[value], import);
        let address = invoke(new, 17);
        assert_ne!(address, 0);
        assert_eq!(invoke("_msize", address), 17);
        invoke(delete, address);
        assert_eq!(invoke("_msize", address) as i32, -1);
        invoke(delete, 0);
    }
}

#[test]
fn crt_rename_moves_guest_files_and_reports_failures() {
    for (is64, library) in iproduct!([false, true], CRT_LIBRARIES) {
        let root = tempdir().unwrap();
        let dir = root.path().join("c/docs");
        fs::create_dir_all(&dir).unwrap();
        let (mut emu, old) = helpers::prepare_file_api(is64, root.path());
        let new = old + 128;
        emu.maps.write_wide_string(old, r"C:\docs\old.txt");
        emu.maps.write_wide_string(new, r"C:\docs\new.txt");
        let errno = call_crt(&mut emu, library, "_errno", &[]);
        let rename = |emu: &mut Emu| call_crt(emu, library, "_wrename", &[old, new]) as i32;
        assert_eq!(rename(&mut emu), -1);
        assert_eq!(emu.maps.read_dword(errno), Some(ENOENT as u32));
        fs::write(dir.join("old.txt"), b"keep").unwrap();
        fs::write(dir.join("new.txt"), b"existing").unwrap();
        assert_eq!(rename(&mut emu), -1);
        assert_eq!(emu.maps.read_dword(errno), Some(EACCES as u32));
        assert_eq!(fs::read(dir.join("new.txt")).unwrap(), b"existing");
        fs::remove_file(dir.join("new.txt")).unwrap();
        assert_eq!(rename(&mut emu), 0);
        assert!(!dir.join("old.txt").exists());
        assert_eq!(fs::read(dir.join("new.txt")).unwrap(), b"keep");
    }
}

#[test]
fn crt_character_conversion_counts_units_and_respects_capacity() {
    for (is64, library) in iproduct!([false, true], CRT_LIBRARIES) {
        let (mut emu, src) = helpers::prepare_winapi(is64);
        let dst = src + 128;
        for (api, wide) in [("mbstowcs", true), ("wcstombs", false)] {
            if wide {
                emu.maps.write_string(src, "AB");
            } else {
                emu.maps.write_wide_string(src, "AB");
            }
            let width = if wide { 2 } else { 1 };
            emu.set_last_error(ERROR_MARKER);
            assert_eq!(call_crt(&mut emu, library, api, &[0, src, 0]), 2);
            for capacity in [1, 2, 3] {
                emu.maps.memset(dst, 0xa5, 8);
                let count = call_crt(&mut emu, library, api, &[dst, src, capacity]);
                assert_eq!(count, capacity.min(2));
                assert_eq!(emu.maps.read_byte(dst + width * capacity), Some(0xa5));
                let expected: &[u8] = if wide { b"A\0B\0\0\0" } else { b"AB\0" };
                let bytes = (capacity * width) as usize;
                assert_eq!(emu.maps.read_bytes(dst, bytes).as_ref(), &expected[..bytes]);
            }
            assert_eq!(emu.get_last_error(), ERROR_MARKER);
        }
    }
}

#[test]
fn crt_strftime_uses_guest_time_and_bounds_the_output() {
    for (is64, library) in iproduct!([false, true], CRT_LIBRARIES) {
        let (mut emu, tm) = helpers::prepare_winapi(is64);
        let fmt = tm + 64;
        let dst = fmt + 64;
        // struct tm starts with seconds, minutes, hours, day, zero-based month and years since 1900.
        for (i, value) in [8, 7, 6, 29, 1, 124].into_iter().enumerate() {
            assert!(
                emu.maps
                    .write_dword(tm + (i * size_of::<i32>()) as u64, value)
            );
        }
        emu.maps.write_string(fmt, "%Y-%m-%d %H:%M:%S");
        let expected = "2024-02-29 06:07:08";
        let size = expected.len() as u64;
        emu.set_last_error(ERROR_MARKER);
        for capacity in [0, size, size + 1] {
            emu.maps.memset(dst, 0xa5, 32);
            let result = call_crt(&mut emu, library, "strftime", &[dst, capacity, fmt, tm]);
            if capacity > size {
                assert_eq!(result, size);
                assert_eq!(emu.maps.read_string(dst), expected);
            } else {
                assert_eq!(result, 0);
            }
            assert_eq!(emu.maps.read_byte(dst + capacity), Some(0xa5));
        }
        assert_eq!(emu.get_last_error(), ERROR_MARKER);
    }
}

#[test]
fn ucrt_narrow_format_reads_the_va_list_after_the_options_and_locale() {
    let options =
        _CRT_INTERNAL_PRINTF_LEGACY_WIDE_SPECIFIERS | _CRT_INTERNAL_PRINTF_STANDARD_ROUNDING;
    for is64 in [false, true] {
        let (mut emu, fmt) = helpers::prepare_winapi(is64);
        let list = fmt + 128;
        let output = fmt + 256;

        let mut args = vec![options];
        if !is64 {
            args.push(0);
        }
        args.extend([output, 10, fmt, 0, list]);
        for api in ["__stdio_common_vsprintf_s", "__stdio_common_vsprintf"] {
            for (format, value, expected) in [
                ("thread-%d", 42, "thread-42"),
                ("%08x", 42, "0000002a"),
                ("%05d", u32::MAX as u64, "-0001"),
                ("%4X", 42, "  2A"),
                ("%02u", 123, "123"),
            ] {
                emu.maps.write_string(fmt, format);
                assert!(write_pointer(&mut emu, list, value));
                emu.maps.fill_range(output, 0x7f, 11);
                assert_eq!(
                    call_crt(&mut emu, "ucrtbase.dll", api, &args),
                    expected.len() as u64
                );
                assert_eq!(emu.maps.read_string(output), expected);
                assert_eq!(emu.maps.read_byte(output + 10), Some(0x7f));
            }
        }
    }
}

#[test]
fn ucrt_wide_format_counts_utf16_units_and_terminates_short_buffers() {
    let options =
        _CRT_INTERNAL_PRINTF_LEGACY_WIDE_SPECIFIERS | _CRT_INTERNAL_PRINTF_STANDARD_ROUNDING;
    for is64 in [false, true] {
        let (mut emu, fmt) = helpers::prepare_winapi(is64);
        let list = fmt + 128;
        let output = fmt + 256;
        let text = fmt + 384;
        emu.maps.write_wide_string(fmt, "%s %u of %u");
        emu.maps.write_wide_string(text, "Extracting");
        let slot = pointer_size(&emu);
        for (i, value) in [text, 2, 10].into_iter().enumerate() {
            assert!(write_pointer(&mut emu, list + i as u64 * slot, value));
        }
        let print = |emu: &mut Emu, capacity| {
            let mut args = vec![options];
            if !is64 {
                args.push(0);
            }
            args.extend([output, capacity, fmt, 0, list]);
            call_crt(emu, "ucrtbase.dll", "__stdio_common_vswprintf", &args) as i32
        };
        let expected = "Extracting 2 of 10";
        let units = expected.encode_utf16().count();
        assert_eq!(print(&mut emu, units as u64 + 1), units as i32);
        assert_eq!(emu.maps.read_wide_string(output), expected);
        emu.maps.write_wide_string(fmt, r"%ls\%ls");
        assert!(write_pointer(&mut emu, list + slot, text));
        let path = r"Extracting\Extracting";
        assert_eq!(print(&mut emu, 32), path.len() as i32);
        assert_eq!(emu.maps.read_wide_string(output), path);
        emu.maps.write_wide_string(fmt, "\u{1f4c1}%u");
        assert!(write_pointer(&mut emu, list, 5));
        assert_eq!(print(&mut emu, 4), 3);
        assert_eq!(emu.maps.read_wide_string(output), "\u{1f4c1}5");
        emu.maps.write_word(output + 6, 0x1234);
        assert_eq!(print(&mut emu, 3), -2);
        assert_eq!(emu.maps.read_wide_string(output), "\u{1f4c1}");
        assert_eq!(emu.maps.read_word(output + 6), Some(0x1234));
    }
}

#[test]
fn wide_printf_measures_pointer_sized_numbers_without_an_output_buffer() {
    for is64 in [false, true] {
        let (mut emu, fmt) = helpers::prepare_winapi(is64);
        let list = fmt + 128;
        let output = fmt + 256;
        emu.maps.write_wide_string(fmt, "0x%zx");
        let value = if is64 { 0x1_0000_0001 } else { 0xff };
        assert!(write_pointer(&mut emu, list, value));
        let options = _CRT_INTERNAL_PRINTF_LEGACY_WIDE_SPECIFIERS
            | _CRT_INTERNAL_PRINTF_STANDARD_SNPRINTF_BEHAVIOR;
        let mut args = vec![options];
        if !is64 {
            args.push(0);
        }
        let start = args.len();
        args.extend([0, 0, fmt, 0, list]);
        let expected = format!("0x{value:x}");
        let mut print =
            |args: &[u64]| call_crt(&mut emu, "ucrtbase.dll", "__stdio_common_vswprintf", args);
        assert_eq!(print(&args), expected.len() as u64);
        args[start] = output;
        args[start + 1] = 4;
        assert_eq!(print(&args), expected.len() as u64);
        assert_eq!(emu.maps.read_wide_string(output), &expected[..3]);
    }
}

#[test]
fn secure_printf_counts_the_limit_separately_from_capacity() {
    for (is64, wide) in iproduct!([false, true], [false, true]) {
        let (mut emu, fmt) = helpers::prepare_winapi(is64);
        let list = fmt + 128;
        let output = fmt + 256;
        let text = fmt + 384;
        let (api, width) = if wide {
            emu.maps.write_wide_string(fmt, "app_%s");
            emu.maps.write_wide_string(text, "path");
            ("__stdio_common_vsnwprintf_s", size_of::<u16>())
        } else {
            emu.maps.write_string(fmt, "app_%s");
            emu.maps.write_string(text, "path");
            ("__stdio_common_vsnprintf_s", size_of::<u8>())
        };
        assert!(write_pointer(&mut emu, list, text));
        let options =
            _CRT_INTERNAL_PRINTF_LEGACY_WIDE_SPECIFIERS | _CRT_INTERNAL_PRINTF_STANDARD_ROUNDING;
        for (capacity, count, result, expected) in [
            (9, _TRUNCATE, 8, "app_path"),
            (6, _TRUNCATE, -1, "app_p"),
            (9, 3, -1, "app"),
            (9, 8, 8, "app_path"),
        ] {
            let mut args = vec![options];
            if !is64 {
                args.push(0);
            }
            args.extend([output, capacity, count, fmt, 0, list]);
            let guard = output + capacity * width as u64;
            emu.maps.write_word(guard, 0x5555);
            let written = call_crt(&mut emu, "ucrtbase.dll", api, &args);
            assert_eq!(written as i32, result);
            let actual = if wide {
                emu.maps.read_wide_string(output)
            } else {
                emu.maps.read_string(output)
            };
            assert_eq!(actual, expected);
            assert_eq!(emu.maps.read_word(guard), Some(0x5555));
        }
    }
}

#[test]
fn counted_printf_respects_c_and_msvcrt_truncation_rules() {
    for is64 in [false, true] {
        let (mut emu, data) = helpers::prepare_winapi(is64);
        let output = data + 128;
        emu.maps.write_string(data, "%d!");
        for lib in ["msvcrt.dll", "ucrtbase.dll"] {
            for (api, capacity, result, bytes) in [
                ("snprintf", 0, 4, &b""[..]),
                ("snprintf", 3, 4, &b"12\0"[..]),
                ("_snprintf", 3, u32::MAX as u64, &b"123"[..]),
                ("_snprintf", 4, 4, &b"123!"[..]),
                ("_snprintf", 5, 4, &b"123!\0"[..]),
            ] {
                emu.maps.memset(output, 0xa5, 16);
                let args = [output, capacity, data, 123];
                let value = call_crt(&mut emu, lib, api, &args);
                assert_eq!(value as u32, result as u32, "{lib}!{api}");
                assert_eq!(emu.maps.read_bytes(output, bytes.len()).as_ref(), bytes);
                assert_eq!(emu.maps.read_byte(output + bytes.len() as u64), Some(0xa5));
            }
        }
    }
}

#[test]
fn versioned_crt_memory_exports_share_the_cdecl_handlers() {
    for is64 in [false, true] {
        let (mut emu, data) = helpers::prepare_winapi(is64);
        for library in ["vcruntime140.dll", "msvcr110.dll", "ntdll.dll"] {
            for import in [false, true] {
                assert_eq!(
                    call_crt_route(&mut emu, library, "memset", &[data, 0x5a, 4], import),
                    data
                );
                let other = data + 8;
                emu.maps.write_bytes(data, &[0, 0x80]);
                emu.maps.write_bytes(other, &[0, 0x7f]);
                assert_eq!(
                    call_crt_route(&mut emu, library, "memcmp", &[data, other, 1], import),
                    0
                );
                assert!(
                    (call_crt_route(&mut emu, library, "memcmp", &[data, other, 2], import) as i32)
                        > 0
                );
                emu.maps.write_dword(data, 0x5a5a5a5a);
                let string = data + 32;
                emu.maps.write_string(string, "a/b/c");
                for (character, expected) in [(b'/', string + 3), (0, string + 5), (b'x', 0)] {
                    assert_eq!(
                        call_crt_route(
                            &mut emu,
                            library,
                            "strrchr",
                            &[string, character.into()],
                            import
                        ),
                        expected
                    );
                }
                for api in ["memcpy", "memmove"] {
                    let dest = data + 16;
                    emu.maps.write_dword(dest, 0);
                    assert_eq!(
                        call_crt_route(&mut emu, library, api, &[dest, data, 4], import),
                        dest
                    );
                    assert_eq!(emu.maps.read_dword(dest), Some(0x5a5a5a5a));
                }
            }
        }
    }
}

#[test]
fn x86_crt_precision_changes_preserve_the_other_x87_control_bits() {
    let (mut emu, _) = helpers::prepare_winapi(false);
    for dll in ["ucrtbase.dll", "msvcrt.dll"] {
        for (request, expected) in [(_PC_24, 0x0c7f), (_PC_53, 0x0e7f), (_PC_64, 0x0f7f)] {
            emu.fpu_mut().set_ctrl(0x0c7f);
            assert_eq!(
                call_crt(
                    &mut emu,
                    dll,
                    "_controlfp_s",
                    &[0, request.into(), _MCW_PC.into()]
                ),
                0
            );
            assert_eq!(emu.fpu().get_ctrl(), expected);
        }
    }
}

#[test]
fn ucrt_access_violation_filter_observes_the_threads_signal_action() {
    const HANDLER: u64 = 0x0510_0000;
    for is64 in [false, true] {
        let (mut emu, data) = helpers::prepare_winapi(is64);
        emu.maps
            .create_map(
                "signal callback",
                HANDLER,
                0x1000,
                Permission::READ_WRITE_EXECUTE,
            )
            .unwrap();
        emu.maps.write_bytes(HANDLER, &[0xc3]);
        emu.set_pc(HANDLER + 0x100);
        let reg = |emu: &mut Emu, action| {
            call_crt_route(
                emu,
                "ucrtbase.dll",
                "signal",
                &[u64::from(SIGSEGV), action],
                true,
            )
        };
        let run = |emu: &mut Emu| {
            call_crt_route(
                emu,
                "ucrtbase.dll",
                "_seh_filter_exe",
                &[STATUS_ACCESS_VIOLATION, data],
                true,
            ) as u32
        };
        assert_eq!(run(&mut emu), EXCEPTION_CONTINUE_SEARCH);
        assert_eq!(reg(&mut emu, SIG_IGN), SIG_DFL);
        for code in [STATUS_BREAKPOINT, STATUS_ILLEGAL_INSTRUCTION] {
            let result = call_crt_route(
                &mut emu,
                "ucrtbase.dll",
                "_seh_filter_exe",
                &[code as u64, data],
                true,
            );
            assert_eq!(result as u32, EXCEPTION_CONTINUE_SEARCH);
        }
        assert_eq!(run(&mut emu), EXCEPTION_CONTINUE_EXECUTION32);
        assert_eq!(reg(&mut emu, HANDLER), SIG_IGN);
        assert_eq!(reg(&mut emu, SIG_GET), HANDLER);
        let pointers = call_crt_route(&mut emu, "ucrtbase.dll", "__pxcptinfoptrs", &[], true);
        let calls = Rc::new(Cell::new(0));
        let observed = calls.clone();
        emu.set_hook_on_pre_instruction(move |emu, pc, _, _| {
            if pc == HANDLER {
                assert_eq!(read_pointer(emu, pointers), Some(data));
                let signal = if is64 {
                    emu.regs().rcx
                } else {
                    read_pointer(emu, emu.sp() + pointer_size(emu)).unwrap()
                };
                assert_eq!(signal, u64::from(SIGSEGV));
                observed.set(observed.get() + 1);
            }
            true
        });
        assert_eq!(run(&mut emu), EXCEPTION_CONTINUE_EXECUTION32);
        assert_eq!(calls.get(), 1);
        assert_eq!(reg(&mut emu, SIG_GET), SIG_DFL);
        assert_eq!(run(&mut emu), EXCEPTION_CONTINUE_SEARCH);
        assert_eq!(read_pointer(&emu, pointers), Some(0));
    }
}

#[test]
fn crt_float_controls_share_thread_state_and_keep_caller_cleanup() {
    const MXCSR_DEFAULT: u32 = 0x1f80;
    for (is64, dll) in iproduct!([false, true], ["msvcrt.dll", "ucrtbase.dll"]) {
        let (mut emu, out) = helpers::prepare_winapi(is64);
        emu.set_api_mode(ApiMode::Strict);
        assert_eq!(emu.fpu().mxcsr, MXCSR_DEFAULT);
        let initial = if is64 { _MCW_EM } else { _MCW_EM | _PC_53 };
        assert_eq!(
            call_crt(&mut emu, dll, "_controlfp", &[0, 0]),
            initial as u64
        );
        let ctrl = emu.fpu().get_ctrl();
        let mask = if is64 { _MCW_RC } else { _MCW_PC | _MCW_RC };
        let value = (_PC_24 | _RC_DOWN) & mask;
        let result = call_crt_route(
            &mut emu,
            dll,
            "_controlfp",
            &[value as u64, mask as u64],
            true,
        );
        assert_eq!(result as u32, value | _MCW_EM);
        assert_eq!(call_crt(&mut emu, dll, "_controlfp_s", &[out, 0, 0]), 0);
        assert_eq!(emu.maps.read_dword(out), Some(result as u32));
        assert_eq!(emu.fpu().mxcsr, MXCSR_DEFAULT | (1 << 13));
        if is64 {
            assert_eq!(emu.fpu().get_ctrl(), ctrl);
        } else {
            let precision = call_crt(
                &mut emu,
                dll,
                "_controlfp",
                &[_PC_53 as u64, _MCW_PC as u64],
            );
            assert_eq!(precision as u32, _PC_53 | _RC_DOWN | _MCW_EM);
            assert_eq!(emu.fpu().get_ctrl(), ctrl | (1 << 10));
        }
    }
}

#[test]
fn crt_integer_scan_respects_output_width_and_assignment_count() {
    for (is64, library) in iproduct!([false, true], ["ntdll.dll", "msvcrt.dll", "ucrtbase.dll"]) {
        let (mut emu, input) = helpers::prepare_winapi(is64);
        let format = input + 64;
        let output = input + 128;
        for import in [false, true] {
            for (text, count, expected) in [
                (" 12/31/2024", 3, [12, 31, 2024]),
                ("12/x/34", 1, [12, u16::MAX, u16::MAX]),
                ("x", 0, [u16::MAX; 3]),
                ("", u32::MAX, [u16::MAX; 3]),
            ] {
                emu.maps.write_string(input, text);
                emu.maps.write_string(format, "%hu/%hu/%hu");
                assert!(emu.maps.fill_range(output, 0xff, 12));
                let args = [input, format, output, output + 4, output + 8];
                assert_eq!(
                    call_crt_route(&mut emu, library, "sscanf", &args, import) as u32,
                    count
                );
                for (offset, short) in [0, 4, 8].into_iter().zip(expected) {
                    assert_eq!(
                        emu.maps.read_dword(output + offset),
                        Some(0xffff_0000 | short as u32)
                    );
                }
            }
            emu.maps.write_string(input, "100% 0x2a -4294967297");
            emu.maps.write_string(format, "%*3u%% %i %I64d");
            assert_eq!(
                call_crt_route(
                    &mut emu,
                    library,
                    "sscanf",
                    &[input, format, output, output + 8],
                    import
                ),
                2
            );
            assert_eq!(emu.maps.read_dword(output), Some(42));
            assert_eq!(
                emu.maps.read_qword(output + 8),
                Some((-4294967297i64) as u64)
            );
        }
    }
}

#[test]
fn crt_secure_copy_clears_only_the_declared_destination_on_failure() {
    for (is64, library) in iproduct!([false, true], ["msvcrt.dll", "ucrtbase.dll"]) {
        let (mut emu, input) = helpers::prepare_winapi(is64);
        let dest = input + 32;
        emu.maps.write_string(input, "abcd");
        for (src, count, error, expected) in [
            (input, 3, 0, *b"abc!"),
            (input, 4, ERANGE, *b"\0\0\0!"),
            (0, 1, EINVAL, *b"\0\0\0!"),
            (0, 0, 0, *b"!!!!"),
        ] {
            assert!(emu.maps.fill_range(dest, b'!', 4));
            assert_eq!(
                call_crt(&mut emu, library, "memcpy_s", &[dest, 3, src, count]),
                error as u64
            );
            assert_eq!(
                emu.maps.read_dword(dest),
                Some(u32::from_le_bytes(expected))
            );
            if error != 0 {
                let errno = call_crt(&mut emu, library, "_errno", &[]);
                assert_eq!(emu.maps.read_dword(errno), Some(error as u32));
            }
        }
    }
}

#[test]
fn split_path_uses_character_capacities_and_clears_all_outputs_on_range_error() {
    for (is64, library) in iproduct!([false, true], ["msvcrt.dll", "ucrtbase.dll"]) {
        let (mut emu, path) = helpers::prepare_winapi(is64);
        for (api, wide) in [("_splitpath_s", false), ("_wsplitpath_s", true)] {
            let file = r"C:\folder.name\file.ext";
            if wide {
                emu.maps.write_wide_string(path, file);
            } else {
                emu.maps.write_string(path, file);
            }
            let drive = path + 128;
            let name = path + 192;
            let ext = path + 256;
            let mut args = [path, drive, 3, 0, 0, name, 5, ext, 5];
            assert_eq!(call_crt(&mut emu, library, api, &args), 0);
            for (addr, expected) in [(drive, "C:"), (name, "file"), (ext, ".ext")] {
                let value = if wide {
                    emu.maps.read_wide_string(addr)
                } else {
                    emu.maps.read_string(addr)
                };
                assert_eq!(value, expected);
            }
            let make = if wide { "_wmakepath_s" } else { "_makepath_s" };
            let dest = path + 384;
            let dir = path + 320;
            if wide {
                emu.maps.write_wide_string(dir, "dir");
            } else {
                emu.maps.write_string(dir, "dir");
            }
            let expected = r"C:dir\file.ext";
            let capacity = expected.len() as u64;
            let mut compose = [dest, capacity + 1, drive, dir, name, ext];
            assert_eq!(call_crt(&mut emu, library, make, &compose), 0);
            let result = if wide {
                emu.maps.read_wide_string(dest)
            } else {
                emu.maps.read_string(dest)
            };
            assert_eq!(result, expected);
            compose[1] = capacity;
            assert_eq!(call_crt(&mut emu, library, make, &compose), ERANGE as u64);
            assert_eq!(emu.maps.read_byte(dest), Some(0));
            args[6] = 4;
            assert_eq!(call_crt(&mut emu, library, api, &args), ERANGE as u64);
            for addr in [drive, name, ext] {
                assert_eq!(emu.maps.read_byte(addr), Some(0));
            }
            args[4] = 1;
            assert_eq!(call_crt(&mut emu, library, api, &args), EINVAL as u64);
        }
    }
}

#[test]
fn msvcrt_eh_prolog_chains_the_x86_registration_and_saves_ebp() {
    let (mut emu, data) = helpers::prepare_winapi(false);
    let initial = emu.sp();
    let previous = data + 128;
    let handler = data + 256;
    let caller = data + 384;
    emu.set_seh(previous);
    emu.gateway_return = caller;
    emu.regs_mut().set_ebp(initial);
    emu.regs_mut().set_eax(handler);
    helpers::invoke_winapi_export(&mut emu, "msvcrt.dll", "_EH_prolog");
    assert_eq!(emu.sp(), initial - 16);
    assert_eq!(emu.seh(), emu.sp());
    assert_eq!(emu.regs().get_ebp(), initial - 4);
    assert_eq!(emu.regs().get_eax(), caller);
    for (i, value) in [previous, handler, u32::MAX as u64, initial]
        .into_iter()
        .enumerate()
    {
        assert_eq!(
            emu.maps.read_dword(emu.sp() + i as u64 * 4),
            Some(value as u32)
        );
    }
}
