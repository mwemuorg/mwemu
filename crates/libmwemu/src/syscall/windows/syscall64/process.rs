use crate::api::abi::windows::{WindowsAbi, WindowsAbi::WinSyscall};
use crate::api::windows::common::memory::{pointer_size, read_pointer, write_pointer};
use crate::api::windows::common::{process, threads};
use crate::arch::x86::context::context64::Context64;
use crate::emu::Emu;
use crate::maps::mem64::Permission;
use crate::winapi::policy::{self, api_try};
use crate::windows::constants::errors::*;
use crate::windows::constants::exceptions::{CONTEXT_CONTROL, CONTEXT_INTEGER};
use crate::windows::constants::process::{
    NT_CURRENT_PROCESS, PROCESS_SCHEDULER_SHARED_DATA, PROCESS_TLS_INFORMATION,
};
use crate::windows::constants::syscalls::*;
use crate::windows::structures::{TEB, TEB64};

pub fn nt_query_information_thread(emu: &mut Emu) {
    process::query_information_thread(emu, WinSyscall);
}

pub(crate) fn nt_terminate_process(emu: &mut Emu, call: WindowsAbi) {
    let process_handle = api_try!(emu, call.arg(emu, 0));
    let exit_status = api_try!(emu, call.arg_u32(emu, 1));
    log_orange!(
        emu,
        "NtTerminateProcess handle={process_handle:#x} status={exit_status:#x}"
    );
    if process_handle != 0 && !process::query_current_process(emu, process_handle) {
        return call.set_return(emu, STATUS_ACCESS_DENIED);
    }
    // A failed loader can terminate inside a nested guest call before the entry point.
    threads::force_exit_process(emu, exit_status);
    call.set_return(emu, STATUS_SUCCESS);
}

/// Resume the supplied context after an exception. Kernel redispatch is not modeled.
pub fn nt_raise_exception(emu: &mut Emu) {
    let call = WinSyscall;
    let [record, address, first_chance] = api_try!(emu, call.args(emu));
    let Some(code) = emu.maps.read_dword(record) else {
        call.set_return(emu, STATUS_ACCESS_VIOLATION);
        return;
    };
    log_orange!(
        emu,
        "syscall {WIN64_NTRAISEEXCEPTION:#x}: NtRaiseException record={record:#x} context={address:#x} first_chance={first_chance} code={code:#x}"
    );
    restore_context(emu, address);
}

fn restore_context(emu: &mut Emu, address: u64) {
    if !emu.maps.can_access_range(
        address,
        Context64::INTEGER_CONTROL_SIZE as usize,
        Permission::READ,
    ) {
        let call = WinSyscall;
        call.set_return(emu, STATUS_ACCESS_VIOLATION);
        return;
    }

    let mut context = Context64::new(emu.regs());
    context.load_selected(address, &emu.maps, CONTEXT_CONTROL | CONTEXT_INTEGER);
    context.sync(emu.regs_mut());
    // The restored RAX and RIP take the place of a normal syscall return.
    emu.force_reload = true;
}

/// Return an empty TOKEN_SECURITY_ATTRIBUTES_INFORMATION for the loader probe.
pub fn nt_query_security_attributes_token(emu: &mut Emu, call: WindowsAbi) {
    const VERSION: u16 = 1;
    const HEADER: usize = 8;
    let size = HEADER + pointer_size(emu) as usize;
    let [token, _attributes, count, buffer] = api_try!(emu, call.args(emu));
    let length = api_try!(emu, call.arg_u32(emu, 4));
    let return_length = api_try!(emu, call.arg(emu, 5));
    log_orange!(
        emu,
        "syscall {WIN64_NTQUERYSECURITYATTRIBUTESTOKEN:#x}: NtQuerySecurityAttributesToken handle={token:#x} count={count} buffer={buffer:#x} length={length}"
    );

    let mut info = [0; HEADER + size_of::<u64>()];
    info[..size_of::<u16>()].copy_from_slice(&VERSION.to_le_bytes());
    let status = if return_length != 0 && !emu.maps.write_dword(return_length, size as u32) {
        STATUS_ACCESS_VIOLATION
    } else if buffer == 0 || length < size as u32 {
        STATUS_BUFFER_TOO_SMALL
    } else if !emu.maps.write_bytes(buffer, &info[..size]) {
        STATUS_ACCESS_VIOLATION
    } else {
        STATUS_SUCCESS
    };
    call.set_return(emu, status);
}

pub fn nt_continue(emu: &mut Emu) {
    let call = WinSyscall;
    let address = api_try!(emu, call.arg(emu, 0));
    log_orange!(
        emu,
        "syscall {WIN64_NTCONTINUE:#x}: NtContinue context={address:#x}"
    );
    if address == 0 || !emu.maps.is_mapped(address) {
        call.set_return(emu, STATUS_INVALID_PARAMETER);
        return;
    }
    restore_context(emu, address);
}

/// `NtCreateProfileEx` — x64 syscall 0xc3.
///
/// Creates a profiling object. Stub: returns STATUS_NOT_SUPPORTED.
/// Callers check the return but don't fatal-fail on this error.
pub fn nt_create_profile_ex(emu: &mut Emu) {
    let profile_handle = emu.regs().rcx;

    log_orange!(
        emu,
        "syscall 0x{:x}: NtCreateProfileEx out=0x{:x}",
        WIN64_NTCREATEPROFILEEX,
        profile_handle,
    );

    emu.regs_mut().rax = STATUS_NOT_SUPPORTED;
}

pub fn nt_query_information_process(emu: &mut Emu) {
    process::query_information_process(emu, WinSyscall);
}

pub(crate) fn set_information_process(emu: &mut Emu, call: WindowsAbi) {
    let current = if emu.cfg.arch.is_64bits() {
        NT_CURRENT_PROCESS
    } else {
        NT_CURRENT_PROCESS as u32 as u64
    };
    if process::dispatch_set_information(emu, call) {
        return;
    }
    let [process, class, buffer, size] = api_try!(emu, call.args(emu));
    if class as u32 == PROCESS_TLS_INFORMATION
        && process == current
        && let Some(status) = replace_process_tls(emu, buffer, size as u32)
    {
        log_orange!(
            emu,
            "NtSetInformationProcess ProcessTlsInformation => {status:#x}"
        );
        return call.set_return(emu, status);
    }
    if class as u32 != PROCESS_SCHEDULER_SHARED_DATA || process != current {
        return policy::unsupported_with_abi(
            emu,
            "ntdll",
            "NtSetInformationProcess",
            emu.pc(),
            call,
        );
    }
    // The loader can run without the optional shared scheduler page.
    let status = if size as u32 != pointer_size(emu) as u32 {
        STATUS_INFO_LENGTH_MISMATCH
    } else if read_pointer(emu, buffer).is_none() {
        STATUS_ACCESS_VIOLATION
    } else {
        STATUS_NOT_SUPPORTED
    };
    log_orange!(
        emu,
        "NtSetInformationProcess ProcessSchedulerSharedData => {status:#x}"
    );
    call.set_return(emu, status);
}

// Each thread record contains flags, a TLS pointer and a pointer-sized thread ID.
// The DWORD at +12 is the index for ReplaceIndex and the old slot count for ReplaceVector.
fn replace_process_tls(emu: &mut Emu, buffer: u64, size: u32) -> Option<u64> {
    const HEADER: u32 = 16;
    let width = pointer_size(emu);
    let record_size = 3 * width as u32;
    const REPLACE_INDEX: u32 = 0;
    const REPLACE_VECTOR: u32 = 1;
    const THREAD_UPDATED: u32 = 2;

    if size < HEADER {
        return Some(STATUS_INFO_LENGTH_MISMATCH);
    }
    if !emu
        .maps
        .can_access_range(buffer, HEADER as usize, Permission::READ)
    {
        return Some(STATUS_ACCESS_VIOLATION);
    }
    let flags = emu.maps.read_dword(buffer)?;
    let operation = emu.maps.read_dword(buffer + 4)?;
    let count = emu.maps.read_dword(buffer + 8)?;
    let index_or_count = emu.maps.read_dword(buffer + 12)? as u64;
    if count
        .checked_mul(record_size)
        .and_then(|bytes| bytes.checked_add(HEADER))
        != Some(size)
    {
        return Some(STATUS_INFO_LENGTH_MISMATCH);
    }
    // Startup operates on one live thread. Other thread enumeration contracts follow API policy.
    if flags != 0
        || !matches!(operation, REPLACE_INDEX | REPLACE_VECTOR)
        || count != 1
        || emu
            .threads
            .iter()
            .filter(|thread| thread.exit_value.is_none())
            .count()
            != 1
    {
        return None;
    }
    if !emu
        .maps
        .can_access_range(buffer, size as usize, Permission::READ_WRITE)
    {
        return Some(STATUS_ACCESS_VIOLATION);
    }
    let entry = buffer + HEADER as u64;
    let data = entry + width;
    let thread_id = data + width;
    if emu.maps.read_dword(entry)? != 0 {
        return None;
    }
    let offset = if emu.cfg.arch.is_64bits() {
        TEB64::THREAD_LOCAL_STORAGE_POINTER_OFFSET
    } else {
        TEB::THREAD_LOCAL_STORAGE_POINTER_OFFSET
    };
    let Some(teb_slot) = emu.windows_teb().and_then(|teb| teb.checked_add(offset)) else {
        return Some(STATUS_ACCESS_VIOLATION);
    };
    let Some(vector) = read_pointer(emu, teb_slot) else {
        return Some(STATUS_ACCESS_VIOLATION);
    };
    let replacement = read_pointer(emu, data)?;
    let bytes = index_or_count * width;
    let slot = if operation == REPLACE_VECTOR {
        teb_slot
    } else if vector != 0
        && let Some(slot) = vector.checked_add(bytes)
    {
        slot
    } else {
        return Some(STATUS_ACCESS_VIOLATION);
    };
    let Some(previous) = read_pointer(emu, slot) else {
        return Some(STATUS_ACCESS_VIOLATION);
    };
    if !emu.maps.validate_write_range(slot, width) {
        return Some(STATUS_ACCESS_VIOLATION);
    }
    if operation == REPLACE_VECTOR
        && (replacement == 0
            || !emu.maps.validate_write_range(replacement, bytes.max(width))
            || (vector != 0
                && bytes != 0
                && !emu.maps.copy_range(replacement, vector, bytes as usize)))
    {
        return Some(STATUS_ACCESS_VIOLATION);
    }
    write_pointer(emu, slot, replacement);
    write_pointer(emu, data, previous);
    write_pointer(emu, thread_id, emu.current_thread().id);
    emu.maps.write_dword(entry, THREAD_UPDATED);
    Some(STATUS_SUCCESS)
}

/// `NtRaiseHardError(NTSTATUS ErrorStatus, ULONG NumberOfParameters,
///   ULONG UnicodeStringParameterMask, PULONG_PTR Parameters,
///   ULONG ValidResponseOptions, PULONG Response)`
pub fn nt_raise_hard_error(emu: &mut Emu) {
    const RESPONSE_NOT_HANDLED: u32 = 1;
    let call = WinSyscall;
    let error_status = api_try!(emu, call.arg_u32(emu, 0));
    let num_params = api_try!(emu, call.arg_u32(emu, 1));
    let unicode_mask = api_try!(emu, call.arg_u32(emu, 2));
    let parameters = api_try!(emu, call.arg(emu, 3));
    let response_option = api_try!(emu, call.arg_u32(emu, 4));
    let response_ptr = api_try!(emu, call.arg(emu, 5));

    // Read Unicode string parameters to identify the failing resource.
    // Each parameter marked in unicode_mask points to a UNICODE_STRING:
    //   { Length: u16, MaxLength: u16, Padding: u32, Buffer: *u16 }
    let mut param_strings = Vec::new();
    if parameters != 0 && num_params > 0 {
        for i in 0..num_params.min(4) {
            if let Some(slot) = parameters.checked_add(i as u64 * size_of::<u64>() as u64)
                && let Some(ptr) = emu.maps.read_qword(slot)
                && unicode_mask & (1 << i) != 0
                && ptr != 0
                && let Some(field) = ptr.checked_add(size_of::<u64>() as u64)
                && let Some(buf_ptr) = emu.maps.read_qword(field)
                && buf_ptr != 0
            {
                let s = emu.maps.read_wide_string(buf_ptr);
                if !s.is_empty() {
                    param_strings.push(s);
                }
            }
        }
    }

    log_orange!(
        emu,
        "syscall 0x{:x}: NtRaiseHardError status=0x{:x} option={} response_ptr=0x{:x} params={:?}",
        WIN64_NTRAISEHARDERROR,
        error_status,
        response_option,
        response_ptr,
        param_strings
    );

    let status = if response_ptr != 0 && !emu.maps.write_dword(response_ptr, RESPONSE_NOT_HANDLED) {
        STATUS_ACCESS_VIOLATION
    } else {
        STATUS_SUCCESS
    };
    call.set_return(emu, status);
}
