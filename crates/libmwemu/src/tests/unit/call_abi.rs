use crate::api::abi::unix::UnixApi;
use crate::api::abi::unix::VariadicConvention;
use crate::api::abi::windows::{
    CallingConvention::{Cdecl, Stdcall, Thiscall},
    WindowsAbi::{self, WinApi, WinInterrupt, WinSyscall, WinSysenter},
};
use crate::api::abi::{ArgumentError, ArgumentFault};
use crate::api::dispatch::{ApiExit, Handler};
use crate::arch::Arch;
use crate::emu::Emu;
use crate::maps::mem64::Permission;
use crate::tests::helpers::with_winapi_args;
use crate::winapi::catalog::{Kernel32, Libgcc, Library, Msvcrt, Ntdll, User32};
use crate::winapi::policy::{self, ApiRoute};
use crate::{emu_aarch64, emu32, emu64};
use std::array;

const STACK: u64 = 0x500003;
const DWORD_BYTES: u64 = size_of::<u32>() as u64;
const QWORD_BYTES: u64 = size_of::<u64>() as u64;
const SHADOW_SPACE: u64 = 4 * QWORD_BYTES;
const VALUE: u64 = 0x1234_5678_90ab_cdef;

// Run the full handler so these tests also check how the dispatcher applies
// `ApiExit` to the guest's return registers and stack.
fn invoke_stdcall(emu: &mut Emu, x86_words: usize, exit: ApiExit) {
    Handler::stdcall(x86_words, |_, _| Ok(exit)).invoke(emu);
}

fn invoke_windows_void(emu: &mut Emu, call: WindowsAbi, x86_words: usize) {
    Handler::windows(call, x86_words, |_, _| Ok(ApiExit::Void)).invoke(emu);
}

fn invoke_unix(emu: &mut Emu, exit: ApiExit) {
    Handler::unix(|_, _| Ok(exit)).invoke(emu);
}

fn map_bytes(emu: &mut Emu, address: u64, bytes: &[u8], separate: bool) {
    if separate {
        for (index, byte) in bytes.iter().enumerate() {
            let address = address + index as u64;
            emu.maps
                .create_map(
                    &format!("byte_{address:x}"),
                    address,
                    1,
                    Permission::READ_WRITE,
                )
                .unwrap();
            assert!(emu.maps.write_byte(address, *byte));
        }
    } else {
        emu.maps
            .create_map(
                &format!("arguments_{address:x}"),
                address,
                bytes.len() as u64,
                Permission::READ_WRITE,
            )
            .unwrap();
        assert!(emu.maps.write_bytes(address, bytes));
    }
}

#[test]
fn zero_is_a_readable_argument() {
    for is64 in [false, true] {
        let mut emu = if is64 { emu64() } else { emu32() };
        emu.set_sp(STACK);
        let (index, offset, bytes) = if is64 {
            (4, SHADOW_SPACE, QWORD_BYTES)
        } else {
            (0, 0, DWORD_BYTES)
        };
        assert_eq!(
            WinApi(Stdcall).arg(&emu, index).unwrap_err().fault,
            ArgumentFault::Unreadable
        );
        if !is64 {
            assert_eq!(
                UnixApi.arg(&emu, index).unwrap_err().fault,
                ArgumentFault::Unreadable
            );
        }
        map_bytes(&mut emu, STACK + offset, &vec![0; bytes as usize], false);
        assert_eq!(WinApi(Stdcall).arg(&emu, index), Ok(0));
        if !is64 {
            assert_eq!(UnixApi.arg(&emu, index), Ok(0));
        }
    }
}

#[test]
fn arguments_can_span_many_adjacent_maps() {
    for separate in [false, true] {
        let mut x86 = emu32();
        x86.set_sp(STACK);
        map_bytes(&mut x86, STACK, &VALUE.to_le_bytes(), separate);
        assert_eq!(WinApi(Stdcall).arg(&x86, 0), Ok(VALUE as u32 as u64));
        assert_eq!(WinApi(Stdcall).arg_u64(&x86, 0), Ok(VALUE));
        assert_eq!(
            WinApi(Stdcall).arg_f64(&x86, 0, 0).unwrap().to_bits(),
            VALUE
        );
        assert_eq!(
            WinApi(Stdcall).arg_f32(&x86, 0, 0).unwrap().to_bits(),
            VALUE as u32
        );

        let mut x64 = emu64();
        x64.set_sp(STACK);
        map_bytes(
            &mut x64,
            STACK + SHADOW_SPACE,
            &VALUE.to_le_bytes(),
            separate,
        );
        assert_eq!(WinApi(Stdcall).arg(&x64, 4), Ok(VALUE));
    }
}

#[test]
fn incomplete_and_unreadable_arguments_are_errors() {
    for deny in [false, true] {
        let mut emu = emu32();
        emu.set_sp(STACK);
        map_bytes(&mut emu, STACK, &VALUE.to_le_bytes()[..3], false);
        if deny {
            emu.maps
                .create_map(
                    "unreadable",
                    STACK + 3,
                    5,
                    Permission::from_flags(false, true, false),
                )
                .unwrap();
        }
        for result in [
            WinApi(Stdcall).arg(&emu, 0),
            WinApi(Stdcall).arg_u64(&emu, 0),
        ] {
            let error = result.unwrap_err();
            assert_eq!(error.fault, ArgumentFault::Unreadable);
            assert_eq!(error.address, Some(STACK + 3));
        }
    }
}

#[test]
fn argument_addresses_obey_guest_width_and_checked_arithmetic() {
    let mut x86 = emu32();
    x86.set_sp(u32::MAX as u64 - 1);
    assert_eq!(
        WinApi(Stdcall).arg(&x86, 0).unwrap_err().fault,
        ArgumentFault::AddressOverflow
    );
    x86.set_sp(u32::MAX as u64 - 5);
    assert_eq!(
        WinApi(Stdcall).arg_u64(&x86, 0).unwrap_err().fault,
        ArgumentFault::AddressOverflow
    );
    x86.set_sp(STACK);
    assert_eq!(
        WinApi(Stdcall).arg_u64(&x86, usize::MAX).unwrap_err().fault,
        ArgumentFault::AddressOverflow
    );

    let mut x64 = emu64();
    x64.set_sp(u64::MAX - 16);
    assert_eq!(
        WinApi(Stdcall).arg(&x64, 4).unwrap_err().fault,
        ArgumentFault::AddressOverflow
    );
    x64.set_sp(STACK);
    assert_eq!(
        WinApi(Stdcall).arg(&x64, usize::MAX).unwrap_err().fault,
        ArgumentFault::AddressOverflow
    );
}

#[test]
fn api_and_syscall_keep_distinct_x64_stack_layouts() {
    let mut emu = emu64();
    emu.set_sp(STACK);
    emu.regs_mut().rcx = VALUE;
    emu.regs_mut().rdx = VALUE + 1;
    emu.regs_mut().r8 = VALUE + 2;
    emu.regs_mut().r9 = VALUE + 3;
    let bytes: Vec<_> = [VALUE + 4, VALUE + 5]
        .into_iter()
        .flat_map(u64::to_le_bytes)
        .collect();
    map_bytes(&mut emu, STACK + SHADOW_SPACE, &bytes, false);
    for index in 0..4 {
        assert_eq!(WinApi(Stdcall).arg(&emu, index), Ok(VALUE + index as u64));
        assert_eq!(WinSyscall.arg(&emu, index), Ok(VALUE + index as u64));
    }
    assert_eq!(WinApi(Stdcall).arg(&emu, 4), Ok(VALUE + 4));
    assert_eq!(WinSyscall.arg(&emu, 4), Ok(VALUE + 5));
    assert_eq!(emu.sp(), STACK);
}

#[test]
fn floating_arguments_use_their_type_width_and_register_class() {
    let mut emu = emu64();
    emu.set_sp(STACK);
    emu.regs_mut().rcx = VALUE;
    emu.regs_mut().xmm0 = 1.25f64.to_bits() as u128;
    emu.regs_mut().xmm1 = 2.5f32.to_bits() as u128;
    assert_eq!(WinApi(Stdcall).arg_f64(&emu, 0, 0), Ok(1.25));
    assert_eq!(WinApi(Stdcall).arg_f32(&emu, 1, 2), Ok(2.5));
    assert_eq!(WinApi(Stdcall).arg(&emu, 0), Ok(VALUE));
    map_bytes(
        &mut emu,
        STACK + SHADOW_SPACE,
        &3.75f32.to_bits().to_le_bytes(),
        false,
    );
    assert_eq!(WinApi(Stdcall).arg_f32(&emu, 4, 0), Ok(3.75));
    assert_eq!(WinApi(Stdcall).arg_u32(&emu, 4), Ok(3.75f32.to_bits()));
    assert_eq!(
        WinApi(Stdcall).arg_f64(&emu, 4, 0).unwrap_err().fault,
        ArgumentFault::Unreadable
    );
}

#[test]
fn winapi_test_frame_passes_integer_slots_across_the_register_boundary() {
    let args: [u64; 10] = array::from_fn(|i| VALUE + i as u64);
    for mut emu in [emu32(), emu64(), emu_aarch64()] {
        let mask = if emu.cfg.arch.is_64bits() {
            u64::MAX
        } else {
            u32::MAX as u64
        };
        let result = with_winapi_args(
            &mut emu,
            |emu| {
                let call = WinApi(Stdcall);
                for (index, &value) in args.iter().enumerate() {
                    assert_eq!(
                        call.arg(emu, index),
                        Ok(value & mask),
                        "{:?} slot {index}",
                        emu.cfg.arch
                    );
                }
                call.set_return(emu, VALUE + 10);
            },
            &args,
        );
        assert_eq!(result, (VALUE + 10) & mask);
    }
}

#[test]
fn arm64_integer_arguments_do_not_use_x64_shadow_space() {
    let mut emu = emu_aarch64();
    emu.set_sp(STACK);
    emu.regs_aarch64_mut().x[7] = VALUE;
    assert_eq!(WinApi(Stdcall).arg_u8(&emu, 7), Ok(VALUE as u8));
    assert_eq!(UnixApi.arg_i16(&emu, 7), Ok(VALUE as i16));
    map_bytes(&mut emu, STACK, &(VALUE + 1).to_le_bytes(), false);
    assert_eq!(WinApi(Stdcall).arg(&emu, 7), Ok(VALUE));
    assert_eq!(WinApi(Stdcall).arg(&emu, 8), Ok(VALUE + 1));
    emu.regs_aarch64_mut().v[0] = 2.5f64.to_bits() as u128;
    assert_eq!(WinApi(Stdcall).arg_f64(&emu, 0, 0), Ok(2.5));
    assert_eq!(
        WinApi(Stdcall).arg_f64(&emu, 1, 2).unwrap_err().fault,
        ArgumentFault::UnsupportedConvention
    );
}

#[test]
fn unix_and_windows_hooks_keep_distinct_register_and_stack_layouts() {
    let mut emu = emu64();
    emu.set_sp(STACK);
    emu.regs_mut().rdi = VALUE;
    emu.regs_mut().rsi = VALUE + 1;
    emu.regs_mut().rdx = VALUE + 2;
    emu.regs_mut().rcx = VALUE + 3;
    emu.regs_mut().r8 = VALUE + 4;
    emu.regs_mut().r9 = VALUE + 5;
    map_bytes(&mut emu, STACK, &(VALUE + 6).to_le_bytes(), false);
    for index in 0..7 {
        assert_eq!(UnixApi.arg(&emu, index), Ok(VALUE + index as u64));
    }
    assert_eq!(WinApi(Stdcall).arg(&emu, 0), Ok(VALUE + 3));
    assert_eq!(
        WinApi(Stdcall).arg(&emu, 4).unwrap_err().fault,
        ArgumentFault::Unreadable
    );
    assert_eq!(
        UnixApi.arg(&emu, usize::MAX).unwrap_err().fault,
        ArgumentFault::AddressOverflow
    );
    assert_eq!(emu.sp(), STACK);
}

#[test]
fn unsupported_conventions_do_not_guess_another_layout() {
    let mut arm = emu_aarch64();
    arm.regs_aarch64_mut().x[7] = VALUE;
    assert_eq!(UnixApi.arg(&arm, 7), Ok(VALUE));
    for result in [
        UnixApi.arg(&arm, 8).map_err(|e| e.fault),
        WinSyscall.arg(&arm, 0).map_err(|e| e.fault),
    ] {
        assert_eq!(result.unwrap_err(), ArgumentFault::UnsupportedConvention);
    }
    assert_eq!(
        WinSyscall.arg(&emu32(), 0).unwrap_err().fault,
        ArgumentFault::UnsupportedConvention,
    );
}

#[test]
fn typed_returns_preserve_other_registers_and_the_caller_stack() {
    let mut x86 = emu32();
    x86.set_sp(STACK);
    x86.regs_mut().rbx = VALUE;
    invoke_stdcall(&mut x86, 0, ApiExit::Return64(VALUE));
    assert_eq!(x86.regs().rax, VALUE as u32 as u64);
    assert_eq!(x86.regs().rdx, VALUE >> u32::BITS);
    invoke_stdcall(&mut x86, 0, ApiExit::Float(1.25));
    assert_eq!(x86.fpu_mut().peek_st_logical_f64(0), 1.25);
    assert_eq!(x86.regs().rbx, VALUE);
    assert_eq!(x86.sp(), STACK);

    let mut x64 = emu64();
    x64.set_sp(STACK);
    x64.regs_mut().rdx = VALUE + 1;
    invoke_stdcall(&mut x64, 0, ApiExit::Return64(VALUE));
    assert_eq!(x64.regs().rax, VALUE);
    assert_eq!(x64.regs().rdx, VALUE + 1);
    invoke_stdcall(&mut x64, 0, ApiExit::Float(2.5));
    assert_eq!(x64.regs().xmm0, 2.5f64.to_bits() as u128);
    assert_eq!(x64.sp(), STACK);

    let mut arm = emu_aarch64();
    UnixApi.set_return(&mut arm, VALUE);
    invoke_stdcall(&mut arm, 0, ApiExit::Float(3.75));
    assert_eq!(arm.regs_aarch64().x[0], VALUE);
    assert_eq!(arm.regs_aarch64().v[0], 3.75f64.to_bits() as u128);
}

#[test]
fn unsupported_unix_hooks_preserve_the_callers_stack() {
    for mut emu in [emu32(), emu64(), emu_aarch64()] {
        emu.set_sp(STACK);
        UnixApi.set_return(&mut emu, VALUE);
        invoke_unix(&mut emu, ApiExit::Unsupported);
        let result = match emu.cfg.arch {
            Arch::X86 => emu.regs().get_eax(),
            Arch::X86_64 => emu.regs().rax,
            Arch::Aarch64 => emu.regs_aarch64().x[0],
        };
        assert_eq!(result, 0);
        assert_eq!(emu.sp(), STACK);
    }
}

#[test]
fn narrow_arguments_keep_the_abi_slot_stride_and_signedness() {
    const NEGATIVE: u64 = 0x7654_3210_ffff_ff80;
    let mut x86 = emu32();
    x86.set_sp(STACK);
    map_bytes(&mut x86, STACK + DWORD_BYTES, &NEGATIVE.to_le_bytes(), true);
    assert_eq!(WinApi(Stdcall).arg_u8(&x86, 1), Ok(128));
    assert_eq!(WinApi(Stdcall).arg_i8(&x86, 1), Ok(-128));
    assert_eq!(WinApi(Stdcall).arg_u16(&x86, 1), Ok(65408));
    assert_eq!(WinApi(Stdcall).arg_i16(&x86, 1), Ok(-128));
    assert_eq!(WinApi(Cdecl).arg_i32(&x86, 1), Ok(-128));
    assert_eq!(WinApi(Cdecl).arg_i64(&x86, 1), Ok(NEGATIVE as i64));
    assert_eq!(x86.sp(), STACK);

    let mut x64 = emu64();
    x64.set_sp(STACK);
    x64.regs_mut().rcx = NEGATIVE;
    x64.regs_mut().rdi = NEGATIVE;
    assert_eq!(WinApi(Stdcall).arg_i8(&x64, 0), Ok(-128));
    assert_eq!(WinApi(Stdcall).arg_i16(&x64, 0), Ok(-128));
    assert_eq!(WinApi(Stdcall).arg_i32(&x64, 0), Ok(-128));
    assert_eq!(UnixApi.arg_i8(&x64, 0), Ok(-128));
    assert_eq!(UnixApi.arg_i16(&x64, 0), Ok(-128));
    assert_eq!(UnixApi.arg_i32(&x64, 0), Ok(-128));
    assert_eq!(UnixApi.arg_i64(&x64, 0), Ok(NEGATIVE as i64));
    map_bytes(&mut x64, STACK, &NEGATIVE.to_le_bytes(), false);
    map_bytes(&mut x64, STACK + 5 * QWORD_BYTES, &[128], false);
    assert_eq!(WinApi(Stdcall).arg_u8(&x64, 5), Ok(128));
    assert_eq!(UnixApi.arg_u8(&x64, 11), Ok(128));
    assert_eq!(UnixApi.arg_u16(&x64, 6), Ok(65408));
    assert_eq!(UnixApi.arg_u32(&x64, 6), Ok(NEGATIVE as u32));
    assert_eq!(UnixApi.arg_u64(&x64, 6), Ok(NEGATIVE));
    assert_eq!(
        WinApi(Stdcall).arg_u16(&x64, 5).unwrap_err().fault,
        ArgumentFault::Unreadable
    );
    assert_eq!(
        UnixApi.arg_u16(&x64, 11).unwrap_err().fault,
        ArgumentFault::Unreadable
    );
    assert_eq!(x64.sp(), STACK);
}

#[test]
fn x86_narrow_arguments_require_the_promoted_dword() {
    let mut emu = emu32();
    emu.set_sp(STACK);
    map_bytes(&mut emu, STACK, &[128, 255], false);
    fn check<A>(fault: ArgumentError<A>) {
        assert_eq!(fault.address, Some(STACK + 2));
        assert_eq!(fault.fault, ArgumentFault::Unreadable);
        assert_eq!(fault.size, DWORD_BYTES as usize);
    }

    check(WinApi(Stdcall).arg_u8(&emu, 0).unwrap_err());
    check(WinApi(Cdecl).arg_i16(&emu, 0).unwrap_err());
    check(UnixApi.arg_i16(&emu, 0).unwrap_err());
}

#[test]
fn completion_obeys_convention_and_does_not_read_discarded_slots() {
    let mut x86 = emu32();
    x86.cfg.trace_mem = true;
    for (call, delta) in [
        (WinApi(Stdcall), 2 * DWORD_BYTES),
        (WinApi(Thiscall), 2 * DWORD_BYTES),
        (WinApi(Cdecl), 0),
    ] {
        x86.set_sp(STACK);
        x86.regs_mut().rax = VALUE;
        invoke_windows_void(&mut x86, call, 2);
        assert_eq!(x86.sp(), STACK + delta, "{call:?}");
        assert_eq!(x86.regs().rax, VALUE);
    }
    x86.set_sp(u32::MAX as u64 - 3);
    invoke_stdcall(&mut x86, 2, ApiExit::Void);
    assert_eq!(x86.sp(), DWORD_BYTES);

    for mut emu in [emu64(), emu_aarch64()] {
        emu.set_sp(STACK);
        for call in [WinApi(Stdcall), WinApi(Cdecl), WinApi(Thiscall), WinSyscall] {
            invoke_windows_void(&mut emu, call, 10);
            assert_eq!(emu.sp(), STACK, "{call:?}");
        }
    }
}

#[test]
fn thiscall_keeps_the_implicit_object_out_of_x86_stack_slots() {
    let mut x86 = emu32();
    x86.set_sp(STACK);
    x86.regs_mut().rcx = VALUE;
    map_bytes(&mut x86, STACK, &(-2i64).to_le_bytes(), false);
    assert_eq!(WinApi(Thiscall).arg(&x86, 0), Ok(VALUE as u32 as u64));
    assert_eq!(WinApi(Thiscall).arg_i64(&x86, 1), Ok(-2));
    assert_eq!(
        WinApi(Thiscall).arg_u64(&x86, 0).unwrap_err().fault,
        ArgumentFault::UnsupportedConvention
    );
    assert_eq!(
        WinApi(Thiscall).arg_f64(&x86, 0, 0).unwrap_err().fault,
        ArgumentFault::UnsupportedConvention
    );
    invoke_windows_void(&mut x86, WinApi(Thiscall), 2);
    assert_eq!(x86.sp(), STACK + QWORD_BYTES);

    let mut x64 = emu64();
    x64.regs_mut().rcx = VALUE;
    x64.regs_mut().rdx = (-2i64) as u64;
    assert_eq!(WinApi(Thiscall).arg(&x64, 0), Ok(VALUE));
    assert_eq!(WinApi(Thiscall).arg_i64(&x64, 1), Ok(-2));
}

#[test]
fn unix_integer_varargs_follow_platform_register_and_stack_layouts() {
    let call = UnixApi;
    let mut arm = emu_aarch64();
    arm.set_sp(STACK);
    arm.regs_aarch64_mut().x[1] = VALUE;
    map_bytes(&mut arm, STACK, &0u64.to_le_bytes(), true);
    assert_eq!(
        call.integer_vararg(&arm, 1, 0, VariadicConvention::SystemV)
            .unwrap(),
        VALUE
    );
    assert_eq!(
        call.integer_vararg(&arm, 1, 7, VariadicConvention::SystemV)
            .unwrap(),
        0
    );
    assert_eq!(
        call.integer_vararg(&arm, 1, 0, VariadicConvention::Darwin)
            .unwrap(),
        0
    );
    for convention in [VariadicConvention::SystemV, VariadicConvention::Darwin] {
        let error = call
            .integer_vararg(&arm, usize::MAX, 1, convention)
            .unwrap_err();
        assert_eq!(error.fault, ArgumentFault::AddressOverflow);
        let mut x64 = emu64();
        x64.set_sp(STACK);
        x64.regs_mut().r9 = VALUE;
        map_bytes(&mut x64, STACK, &0u64.to_le_bytes(), true);
        assert_eq!(call.integer_vararg(&x64, 1, 4, convention).unwrap(), VALUE);
        assert_eq!(call.integer_vararg(&x64, 1, 5, convention).unwrap(), 0);
        let error = call.integer_vararg(&x64, 1, 6, convention).unwrap_err();
        assert_eq!(error.fault, ArgumentFault::Unreadable);
        assert_eq!(error.index, 7);
    }
}

#[test]
fn sysenter_arguments_use_edx_and_leave_both_return_addresses() {
    let mut emu = emu32();
    let call = WinSysenter;
    emu.set_sp(STACK + 0x1000);
    emu.regs_mut().rdx = STACK;
    map_bytes(&mut emu, STACK, &[0xcc; 2 * DWORD_BYTES as usize], false);
    map_bytes(
        &mut emu,
        STACK + 2 * DWORD_BYTES,
        &VALUE.to_le_bytes(),
        true,
    );
    assert_eq!(call.arg_u32(&emu, 0), Ok(VALUE as u32));
    assert_eq!(call.arg_u64(&emu, 0), Ok(VALUE));
    let stack = emu.sp();
    invoke_windows_void(&mut emu, call, 2);
    assert_eq!(emu.sp(), stack);
    assert_eq!(emu.maps.read_dword(STACK), Some(0xcccccccc));
    emu.regs_mut().rdx = u32::MAX as u64;
    assert_eq!(
        call.arg(&emu, 0).unwrap_err().fault,
        ArgumentFault::AddressOverflow
    );
    assert_eq!(
        WinInterrupt.arg(&emu, 0).unwrap_err().fault,
        ArgumentFault::UnsupportedConvention
    );
    assert_eq!(
        call.arg(&emu64(), 0).unwrap_err().fault,
        ArgumentFault::UnsupportedConvention
    );
}

#[test]
#[should_panic(expected = "user32!MsgWaitForMultipleObjects: expected 5 x86 words, registered 4")]
fn a_bad_stdcall_declaration_fails_on_a_64_bit_guest() {
    let mut emu = emu64();
    policy::enter_gateway(
        &mut emu,
        "user32",
        "MsgWaitForMultipleObjects",
        0,
        ApiRoute::Import,
    );
    invoke_stdcall(&mut emu, 4, ApiExit::Void);
}

#[test]
#[should_panic(expected = "user32!MsgWaitForMultipleObjects: no registered handler")]
fn a_forwarder_cannot_silently_drop_a_known_frame() {
    let mut emu = emu32();
    policy::enter_gateway(
        &mut emu,
        "user32",
        "MsgWaitForMultipleObjects",
        0,
        ApiRoute::Import,
    );
    policy::finish_call(&mut emu);
}

#[test]
fn runtime_registration_returns_without_transferring_control() {
    for (export, args) in [
        (Msvcrt::_initterm, &[0, 0][..]),
        (Msvcrt::_cexit, &[]),
        (Msvcrt::_c_exit, &[]),
        (Libgcc::__register_frame_info, &[0, 0]),
    ] {
        let mut emu = emu32();
        with_winapi_args(
            &mut emu,
            |emu| {
                assert_eq!(
                    export.model_exit(emu).unwrap(),
                    ApiExit::Void,
                    "{}",
                    export.name
                );
            },
            args,
        );
        assert!(!emu.process_terminated);
    }
}

#[test]
fn normal_returns_faults_and_transfers_have_distinct_frame_ownership() {
    let mut emu = emu32();
    emu.set_sp(STACK);
    emu.regs_mut().rax = VALUE;
    let handler_sp = STACK + QWORD_BYTES;
    Handler::stdcall(2, |emu, _| {
        emu.set_sp(handler_sp);
        Ok(ApiExit::ControlTransferred)
    })
    .invoke(&mut emu);
    assert_eq!((emu.sp(), emu.regs().rax), (handler_sp, VALUE));
    emu.set_sp(STACK);

    invoke_stdcall(&mut emu, 2, ApiExit::Return(0));
    assert_eq!((emu.sp(), emu.regs().rax), (STACK + QWORD_BYTES, 0));

    emu.set_sp(STACK);
    emu.regs_mut().rax = VALUE;
    policy::enter_gateway(
        &mut emu,
        "user32",
        "MsgWaitForMultipleObjects",
        0,
        ApiRoute::Import,
    );
    Handler::stdcall(5, |emu, call| Ok(ApiExit::Return(call.arg(emu, 0)?))).invoke(&mut emu);
    assert!(emu.api_stopped());
    assert_eq!((emu.sp(), emu.regs().rax), (STACK, VALUE));
}

#[test]
fn unix_library_returns_keep_the_callers_stack_on_all_architectures() {
    for mut emu in [emu32(), emu64(), emu_aarch64()] {
        emu.set_sp(STACK);
        invoke_unix(&mut emu, ApiExit::Return(VALUE));
        if emu.cfg.arch.is_x86() && !emu.cfg.arch.is_64bits() {
            assert_eq!(emu.regs().rax, VALUE as u32 as u64);
        }
        invoke_unix(&mut emu, ApiExit::Return64(VALUE));
        assert_eq!(emu.sp(), STACK);
        let value = if emu.cfg.arch.is_aarch64() {
            emu.regs_aarch64().x[0]
        } else if emu.cfg.arch.is_x64() {
            emu.regs().rax
        } else {
            emu.regs().get_eax() | emu.regs().get_edx() << u32::BITS
        };
        assert_eq!(value, VALUE);
    }
}

#[test]
fn export_layout_selects_the_callee_owned_x86_words() {
    for (arch, export, convention, words) in [
        (Arch::X86, Kernel32::GetThreadLocale, Stdcall, 0),
        (Arch::X86, Kernel32::SetThreadLocale, Stdcall, 1),
        (Arch::X86, User32::MonitorFromPoint, Stdcall, 3),
        (Arch::X86, User32::wsprintfW, Cdecl, 0),
        (Arch::X86, Msvcrt::CopyException, Thiscall, 1),
        (Arch::X86, Ntdll::NtQuerySystemInformation, Stdcall, 4),
        (Arch::X86, Ntdll::RtlUnwind32, Stdcall, 4),
        (Arch::X86_64, Ntdll::RtlUnwindEx, Stdcall, 6),
    ] {
        let direct = export.layout().unwrap();
        assert_eq!(
            (direct.abi, direct.words),
            (WinApi(convention), words),
            "{}",
            export.name
        );
        let resolved = export.library.resolve(export.name, arch).unwrap();
        assert_eq!(resolved.layout(), Some(direct), "{}", export.name);
    }
    assert!(
        Library::Kernel32
            .resolve("UnknownExport", Arch::X86)
            .is_none()
    );
}
