use crate::api::abi::windows::{WindowsAbi, WindowsAbi::WinSyscall};
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::maps::virtual_memory::{ALLOCATION_GRANULARITY, PAGE_SIZE};
use crate::winapi::common::memory::{pointer_size, write_pointer};
use crate::winapi::common::ntdll::read_unicode_string;
use crate::winapi::common::process::current_process_id;
use crate::winapi::policy::{self, api_try};
use crate::windows::constants::errors::*;
use crate::windows::constants::process::SYSTEM_PROCESS_ID;
use crate::windows::constants::syscalls::*;

/// Synthetic kernel image base/size/full path used by `SystemModuleInformation`
/// and `SystemModuleInformationEx`. The values are stable across runs.
const FAKE_KERNEL_BASE: u64 = 0xFFFF_F800_0000_0000;
const FAKE_KERNEL_SIZE: u32 = 0x00A0_0000;
const FAKE_KERNEL_DIR: &[u8] = b"\\SystemRoot\\system32\\";
const FAKE_KERNEL_FULL_PATH: &[u8] = b"\\SystemRoot\\system32\\ntoskrnl.exe";

const SYNTHETIC_HANDLE_COUNT: u32 = 3;
const SYNTHETIC_SESSION_ID: u32 = 1;

/// `SYSTEM_INFORMATION_CLASS` values commonly hit during ntdll bootstrap and
/// the practical Sogen-compatible classes. Numeric assignments are sourced from
/// PHNT `ntexapi.h` (x64 Windows). Local to this module because the numbers
/// reflect the implementation contract.
const SYSTEM_BASIC_INFORMATION: u64 = 0x00;
const SYSTEM_PROCESSOR_INFORMATION: u64 = 0x01;
const SYSTEM_PERFORMANCE_INFORMATION: u64 = 0x02;
const SYSTEM_TIME_OF_DAY_INFORMATION: u64 = 0x03;
const SYSTEM_PROCESS_INFORMATION: u64 = 0x05;
const SYSTEM_DEVICE_INFORMATION: u64 = 0x07;
const SYSTEM_PROCESSOR_PERFORMANCE_INFORMATION: u64 = 0x08;
const SYSTEM_MODULE_INFORMATION: u64 = 0x0B;
const SYSTEM_FILE_CACHE_INFORMATION: u64 = 0x15;
const SYSTEM_EXCEPTION_INFORMATION: u64 = 0x21;
const SYSTEM_KERNEL_DEBUGGER_INFORMATION: u64 = 0x23;
const SYSTEM_FULL_MEMORY_INFORMATION: u64 = 0x19;
const SYSTEM_SUMMARY_MEMORY_INFORMATION: u64 = 0x1D;
const SYSTEM_CURRENT_TIME_ZONE_INFORMATION: u64 = 0x2C;
const SYSTEM_RANGE_START_INFORMATION: u64 = 0x32;
const SYSTEM_NUMA_PROCESSOR_MAP: u64 = 0x37;
const SYSTEM_RECOMMENDED_SHARED_DATA_ALIGNMENT: u64 = 0x3A;
const SYSTEM_NUMA_AVAILABLE_MEMORY: u64 = 0x3C;
const SYSTEM_EXTENDED_HANDLE_INFORMATION: u64 = 0x40;
const SYSTEM_LOGICAL_PROCESSOR_INFORMATION: u64 = 0x49;
const SYSTEM_MODULE_INFORMATION_EX: u64 = 0x4D;
const SYSTEM_MEMORY_LIST_INFORMATION: u64 = 0x50;
const SYSTEM_FILE_CACHE_INFORMATION_EX: u64 = 0x51;
const SYSTEM_BOOT_ENVIRONMENT_INFORMATION: u64 = 0x5A;
const SYSTEM_TIME_ZONE_INFORMATION: u64 = 0x5D;
const SYSTEM_DYNAMIC_TIME_ZONE_INFORMATION: u64 = 0x66;
const SYSTEM_CODE_INTEGRITY_INFORMATION: u64 = 0x67;
const SYSTEM_ERROR_PORT_TIMEOUTS: u64 = 0x73;
const SYSTEM_EMULATION_BASIC_INFORMATION: u64 = 0x3E;
const SYSTEM_KERNEL_DEBUGGER_INFORMATION_EX: u64 = 0x95;
const SYSTEM_CODE_INTEGRITY_POLICY_INFORMATION: u64 = 0xA4;
const SYSTEM_SUPPORTED_PROCESSOR_ARCHITECTURES: u64 = 0xB5;
const SYSTEM_MEMORY_USAGE_INFORMATION: u64 = 0xB6;
const SYSTEM_FLUSH_INFORMATION: u64 = 0xC0;
const SYSTEM_HYPERVISOR_SHARED_PAGE_INFORMATION: u64 = 0xC5;
const SYSTEM_SUPPORTED_PROCESSOR_ARCHITECTURES2: u64 = 0xE6;

/// Fixed payload sizes for the classes we model directly. The values are the
/// authoritative native x64 sizes from PHNT `ntexapi.h`. Callers must accept at
/// least these sizes.
const SYSTEM_BASIC_INFO_SIZE_32: u32 = 44;
const SYSTEM_BASIC_INFO_SIZE_64: u32 = 64;
const SYSTEM_PROCESSOR_INFO_SIZE: u32 = 0x0C;
const SYSTEM_TIME_OF_DAY_INFO_SIZE: u32 = 0x30;
const SYSTEM_PROCESSOR_PERFORMANCE_INFO_SIZE: u32 = 0x30;
const SYSTEM_DEVICE_INFO_SIZE: u32 = 0x18;
const SYSTEM_FILE_CACHE_INFO_SIZE: u32 = 0x3C;
const SYSTEM_EXCEPTION_INFO_SIZE: u32 = 0x10;
const SYSTEM_MODULE_INFO_REQUIRED: u32 = 0x130;
const SYSTEM_MODULE_INFO_EX_REQUIRED: u32 = 0x140;
const SYSTEM_PROCESS_INFO_PREFIX_SIZE: u32 = 0x100;
const SYSTEM_THREAD_INFO_SIZE: u32 = 0x50;
const SYSTEM_CODE_INTEGRITY_INFO_SIZE: u32 = 0x08;
const SYSTEM_KERNEL_DEBUGGER_INFO_SIZE: u32 = 0x02;
const SYSTEM_KERNEL_DEBUGGER_INFO_EX_SIZE: u32 = 0x03;
/// `SYSTEM_NUMA_INFORMATION`: HighestNodeNumber (4) + Reserved (4) + the
/// 64-entry group-affinity/available-memory union (64 * 16).
const SYSTEM_NUMA_INFORMATION_SIZE: u32 = 0x408;
/// `SYSTEM_HYPERVISOR_SHARED_PAGE_INFORMATION`: a single pointer-sized field.
const SYSTEM_HYPERVISOR_SHARED_PAGE_INFO_SIZE: u32 = 0x08;
const SYSTEM_EXTENDED_HANDLE_HEADER_SIZE: u32 = 0x10;
const SYSTEM_MEMORY_LIST_INFO_SIZE: u32 = 0xB0;
const SYSTEM_ERROR_PORT_TIMEOUTS_SIZE: u32 = 0x08;
const SYSTEM_RECOMMENDED_SHARED_DATA_ALIGNMENT_SIZE: u32 = 0x04;
const SYSTEM_CODE_INTEGRITY_POLICY_INFO_SIZE: u32 = 0x20;

/// Win32 `KWAIT_REASON` values used to populate `SYSTEM_THREAD_INFORMATION.WaitReason`.
const KWAIT_REASON_DELAY_EXECUTION: u32 = 4;
const KWAIT_REASON_SUSPENDED: u32 = 5;
const KWAIT_REASON_WR_EXECUTIVE: u32 = 7;

/// Win32 `KTHREAD_STATE` values used to populate `SYSTEM_THREAD_INFORMATION.ThreadState`.
const KTHREAD_STATE_READY: u32 = 1;
const KTHREAD_STATE_RUNNING: u32 = 2;
const KTHREAD_STATE_WAITING: u32 = 5;

/// `SYSTEM_CODEINTEGRITY_INFORMATION.CodeIntegrityOptions` reported to callers.
/// Matches a normal retail configuration (driver signature enforcement on).
const CODE_INTEGRITY_OPTION_ENABLED: u32 = 0x1;

/// Default thread scheduling values used for `SYSTEM_PROCESS_INFORMATION`.
const THREAD_BASE_PRIORITY: u32 = 8;

/// Write the required 4-byte length to a non-null `ReturnLength` pointer.
/// Returns `true` when the write succeeded. Returns `true` for a null pointer
/// (nothing to do). Returns `false` only when the pointer is non-null and the
/// write failed — the dispatcher must propagate that as an error status.
fn write_return_length(emu: &mut Emu, ret_len_ptr: u64, n: u32) -> bool {
    if ret_len_ptr == 0 {
        return true;
    }
    // Validate the full 4-byte destination range, then write.
    if !emu.maps.validate_write_range(ret_len_ptr, 4) {
        return false;
    }
    emu.maps.write_bytes(ret_len_ptr, &n.to_le_bytes())
}

/// Fill `[addr, addr + n)` with zero bytes. Returns `true` on success and
/// `false` if the range cannot be fully written. Callers must propagate the
/// failure.
fn bulk_write_zero(emu: &mut Emu, addr: u64, n: u32) -> bool {
    if n == 0 {
        return true;
    }
    if !emu.maps.validate_write_range(addr, u64::from(n)) {
        return false;
    }
    // `write_bytes` already handles single-map fast path and boundary
    // crossings, and reports whether the bulk write succeeded.
    let amount = match usize::try_from(n) {
        Ok(amount) => amount,
        Err(_) => return false,
    };
    let zeros = vec![0u8; amount];
    emu.maps.write_bytes(addr, &zeros)
}

fn validate_modeled_output_buffer(
    emu: &mut Emu,
    info: u64,
    len: u32,
    ret_len_ptr: u64,
    required: u32,
) -> Result<(), u64> {
    if len < required {
        return Err(if write_return_length(emu, ret_len_ptr, required) {
            STATUS_INFO_LENGTH_MISMATCH
        } else {
            STATUS_ACCESS_VIOLATION
        });
    }
    if info == 0 && required != 0 {
        return Err(STATUS_INVALID_PARAMETER);
    }
    if required != 0 && !emu.maps.validate_write_range(info, required as u64) {
        return Err(STATUS_ACCESS_VIOLATION);
    }
    Ok(())
}

fn fill_system_basic_information(emu: &mut Emu, info: u64, size: u32) -> bool {
    const PAGE_SIZE_OFFSET: u64 = 8;
    const PHYSICAL_PAGE_COUNT_OFFSET: u64 = 12;
    const ALLOCATION_GRANULARITY_OFFSET: u64 = 24;
    const PHYSICAL_PAGE_COUNT: u32 = 0x10_0000;
    const MAX_USER_ADDRESS_32: u32 = 0x7ffe_ffff;
    const MAX_USER_ADDRESS_64: u64 = 0x0000_7fff_fffe_ffff;
    if !bulk_write_zero(emu, info, size)
        || !emu
            .maps
            .write_dword(info + PAGE_SIZE_OFFSET, PAGE_SIZE as u32)
        || !emu
            .maps
            .write_dword(info + PHYSICAL_PAGE_COUNT_OFFSET, PHYSICAL_PAGE_COUNT)
        || !emu.maps.write_dword(
            info + ALLOCATION_GRANULARITY_OFFSET,
            ALLOCATION_GRANULARITY as u32,
        )
    {
        return false;
    }
    // The last three pointer-sized fields are naturally aligned on each ABI.
    let width = pointer_size(emu);
    let minimum = info + size as u64 - 4 * width;
    let maximum = if width == 8 {
        MAX_USER_ADDRESS_64
    } else {
        MAX_USER_ADDRESS_32 as u64
    };
    write_pointer(emu, minimum, ALLOCATION_GRANULARITY)
        && write_pointer(emu, minimum + width, maximum)
        && write_pointer(emu, minimum + 2 * width, 1)
        && emu.maps.write_byte(minimum + 3 * width, 1)
}

/// Fill a 0x0C-byte x64 `SYSTEM_PROCESSOR_INFORMATION`:
///   +0x00  ProcessorArchitecture  USHORT
///   +0x02  ProcessorLevel         USHORT
///   +0x04  ProcessorRevision      USHORT
///   +0x06  MaximumProcessors      USHORT
///   +0x08  ProcessorFeatureBits   ULONG
/// Only the declared 12 bytes are written; nothing beyond the native
/// structure is touched.
fn fill_system_processor_information(emu: &mut Emu, info: u64) -> bool {
    if !bulk_write_zero(emu, info, SYSTEM_PROCESSOR_INFO_SIZE) {
        return false;
    }
    // ProcessorArchitecture = PROCESSOR_ARCHITECTURE_AMD64; all other
    // fields remain zero except MaximumProcessors.
    emu.maps.write_word(info, 0x0009) && emu.maps.write_word(info + 0x06, 1)
}

/// Compute the per-thread state for `SystemProcessInformation`. Precedence:
/// suspended > blocked_on_cs > sleeping > runnable. The current runnable
/// thread is reported as `Running`; all other runnable threads are `Ready`.
fn thread_state_reason(emu: &Emu, thread_idx: usize) -> (u32, u32) {
    let thread = &emu.threads[thread_idx];
    if thread.suspended {
        return (KTHREAD_STATE_WAITING, KWAIT_REASON_SUSPENDED);
    }
    if thread.blocked_on_cs.is_some() {
        return (KTHREAD_STATE_WAITING, KWAIT_REASON_WR_EXECUTIVE);
    }
    if thread.wake_tick > emu.tick {
        return (KTHREAD_STATE_WAITING, KWAIT_REASON_DELAY_EXECUTION);
    }
    if thread_idx == emu.current_thread_id {
        (KTHREAD_STATE_RUNNING, 0)
    } else {
        (KTHREAD_STATE_READY, 0)
    }
}

fn write_system_process_information(emu: &mut Emu, info: u64, thread_count: u32) -> bool {
    const NEXT_ENTRY_OFFSET: u64 = 0;
    const NUMBER_OF_THREADS: u64 = 0x04;
    const BASE_PRIORITY: u64 = 0x48;
    const PROCESS_ID: u64 = 0x50;
    const PARENT_PROCESS_ID: u64 = 0x58;
    const HANDLE_COUNT: u64 = 0x60;
    const SESSION_ID: u64 = 0x64;

    emu.maps.write_dword(info + NEXT_ENTRY_OFFSET, 0)
        && emu.maps.write_dword(info + NUMBER_OF_THREADS, thread_count)
        && emu
            .maps
            .write_dword(info + BASE_PRIORITY, THREAD_BASE_PRIORITY)
        && emu
            .maps
            .write_qword(info + PROCESS_ID, current_process_id(emu))
        && emu
            .maps
            .write_qword(info + PARENT_PROCESS_ID, SYSTEM_PROCESS_ID as u64)
        && emu
            .maps
            .write_dword(info + HANDLE_COUNT, SYNTHETIC_HANDLE_COUNT)
        && emu
            .maps
            .write_dword(info + SESSION_ID, SYNTHETIC_SESSION_ID)
}

fn write_system_thread_information(
    emu: &mut Emu,
    addr: u64,
    tid: u64,
    state: u32,
    wait_reason: u32,
) -> bool {
    const CLIENT_PROCESS_ID: u64 = 0x28;
    const CLIENT_THREAD_ID: u64 = 0x30;
    const PRIORITY: u64 = 0x38;
    const BASE_PRIORITY: u64 = 0x3c;
    const CONTEXT_SWITCHES: u64 = 0x40;
    const THREAD_STATE: u64 = 0x44;
    const WAIT_REASON: u64 = 0x48;

    if !bulk_write_zero(emu, addr, SYSTEM_THREAD_INFO_SIZE) {
        return false;
    }

    emu.maps
        .write_qword(addr + CLIENT_PROCESS_ID, current_process_id(emu))
        && emu.maps.write_qword(addr + CLIENT_THREAD_ID, tid)
        && emu.maps.write_dword(addr + PRIORITY, THREAD_BASE_PRIORITY)
        && emu
            .maps
            .write_dword(addr + BASE_PRIORITY, THREAD_BASE_PRIORITY)
        && emu.maps.write_dword(addr + CONTEXT_SWITCHES, 0)
        && emu.maps.write_dword(addr + THREAD_STATE, state)
        && emu.maps.write_dword(addr + WAIT_REASON, wait_reason)
}

/// Write a single x64 `RTL_PROCESS_MODULE_INFORMATION` (0x128 bytes) at
/// `addr` for the synthetic `ntoskrnl.exe`. Offsets follow the PHNT x64
/// definition:
///   +0x00  Section         HANDLE
///   +0x08  MappedBase      PVOID
///   +0x10  ImageBase       PVOID
///   +0x18  ImageSize       ULONG
///   +0x1C  Flags           ULONG
///   +0x20  LoadCount       USHORT
///   +0x22  OffsetToFileName USHORT
///   +0x24  FullPathName[256]
fn write_rtl_process_module_information(emu: &mut Emu, addr: u64) -> bool {
    const SIZE: u32 = 0x128;
    if !bulk_write_zero(emu, addr, SIZE) {
        return false;
    }
    let Ok(filename_offset) = u16::try_from(FAKE_KERNEL_DIR.len()) else {
        return false;
    };

    // Section and Flags remain zero. FullPathName is NUL-terminated by the
    // structure-wide zero fill.
    emu.maps.write_qword(addr + 0x08, FAKE_KERNEL_BASE)
        && emu.maps.write_qword(addr + 0x10, FAKE_KERNEL_BASE)
        && emu.maps.write_dword(addr + 0x18, FAKE_KERNEL_SIZE)
        && emu.maps.write_word(addr + 0x20, 1)
        && emu.maps.write_word(addr + 0x22, filename_offset)
        && emu.maps.write_bytes(addr + 0x24, FAKE_KERNEL_FULL_PATH)
}

/// Write a 0x20-byte x64 `SYSTEM_CODEINTEGRITYPOLICY_INFORMATION`:
///   +0x00  Options        ULONG
///   +0x04  HVCIOptions    ULONG
///   +0x08  Version        ULONGLONG
///   +0x10  PolicyGuid     GUID (16 bytes)
/// Only the declared 32 bytes are written.
fn fill_system_code_integrity_policy_information(emu: &mut Emu, info: u64) -> bool {
    if !bulk_write_zero(emu, info, SYSTEM_CODE_INTEGRITY_POLICY_INFO_SIZE) {
        return false;
    }
    // The structure-wide zero fill models Options, HVCIOptions, Version, and
    // PolicyGuid as zero.
    true
}

pub(crate) fn query_system_information(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let class = call.arg_u32(emu, 0)? as u64;
    let info = call.arg(emu, 1)?;
    let len = call.arg_u32(emu, 2)?;
    let returned = call.arg(emu, 3)?;
    let status = match write_system_information(emu, class, info, len, returned) {
        Ok(()) => STATUS_SUCCESS,
        Err(status) => status,
    };
    log_orange!(
        emu,
        "NtQuerySystemInformation class={class:#x} buffer={info:#x} length={len} return_length={returned:#x} => {status:#x}"
    );
    Ok(ApiExit::Return(status))
}

fn write_system_information(
    emu: &mut Emu,
    class: u64,
    info: u64,
    len: u32,
    ret_len_ptr: u64,
) -> Result<(), u64> {
    match class {
        SYSTEM_BASIC_INFORMATION | SYSTEM_EMULATION_BASIC_INFORMATION => {
            let size = if emu.cfg.arch.is_64bits() {
                SYSTEM_BASIC_INFO_SIZE_64
            } else {
                SYSTEM_BASIC_INFO_SIZE_32
            };
            validate_modeled_output_buffer(emu, info, len, ret_len_ptr, size)?;
            if !fill_system_basic_information(emu, info, size)
                || !write_return_length(emu, ret_len_ptr, size)
            {
                return Err(STATUS_ACCESS_VIOLATION);
            }
        }
        // Only these additional classes have the same guest layout on x86.
        _ if !emu.cfg.arch.is_64bits()
            && !matches!(
                class,
                SYSTEM_DEVICE_INFORMATION
                    | SYSTEM_TIME_OF_DAY_INFORMATION
                    | SYSTEM_KERNEL_DEBUGGER_INFORMATION
            ) =>
        {
            if !write_return_length(emu, ret_len_ptr, 0) {
                return Err(STATUS_ACCESS_VIOLATION);
            }
            return Err(STATUS_NOT_SUPPORTED);
        }
        SYSTEM_PROCESSOR_INFORMATION => {
            validate_modeled_output_buffer(
                emu,
                info,
                len,
                ret_len_ptr,
                SYSTEM_PROCESSOR_INFO_SIZE,
            )?;
            if !fill_system_processor_information(emu, info)
                || !write_return_length(emu, ret_len_ptr, SYSTEM_PROCESSOR_INFO_SIZE)
            {
                return Err(STATUS_ACCESS_VIOLATION);
            }
        }

        // `SystemPerformanceInformation` is OS-version-dependent and not
        // modeled by this emulator. Unsupported classes do not write the output
        // buffer and report zero through a valid `ReturnLength` pointer.
        SYSTEM_PERFORMANCE_INFORMATION => {
            if !write_return_length(emu, ret_len_ptr, 0) {
                return Err(STATUS_ACCESS_VIOLATION);
            }
            return Err(STATUS_NOT_SUPPORTED);
        }

        SYSTEM_TIME_OF_DAY_INFORMATION => {
            validate_modeled_output_buffer(
                emu,
                info,
                len,
                ret_len_ptr,
                SYSTEM_TIME_OF_DAY_INFO_SIZE,
            )?;
            if !bulk_write_zero(emu, info, SYSTEM_TIME_OF_DAY_INFO_SIZE) {
                return Err(STATUS_ACCESS_VIOLATION);
            }
            // CurrentTime at +0x08, TimeZoneId at +0x18.
            if !emu.maps.write_qword(info + 0x08, 1)
                || !emu.maps.write_dword(info + 0x18, 0x2)
                || !write_return_length(emu, ret_len_ptr, SYSTEM_TIME_OF_DAY_INFO_SIZE)
            {
                return Err(STATUS_ACCESS_VIOLATION);
            }
        }

        SYSTEM_PROCESS_INFORMATION => {
            let thread_count =
                u32::try_from(emu.threads.len()).map_err(|_| STATUS_INVALID_PARAMETER)?;
            let total = thread_count
                .checked_mul(SYSTEM_THREAD_INFO_SIZE)
                .and_then(|bytes| SYSTEM_PROCESS_INFO_PREFIX_SIZE.checked_add(bytes))
                .ok_or(STATUS_INVALID_PARAMETER)?;
            validate_modeled_output_buffer(emu, info, len, ret_len_ptr, total)?;
            if !bulk_write_zero(emu, info, total)
                || !write_system_process_information(emu, info, thread_count)
            {
                return Err(STATUS_ACCESS_VIOLATION);
            }

            let entries: Vec<(u64, u32, u32)> = emu
                .threads
                .iter()
                .enumerate()
                .map(|(i, thread)| {
                    let (state, reason) = thread_state_reason(emu, i);
                    (thread.id, state, reason)
                })
                .collect();
            for (i, (tid, state, reason)) in entries.into_iter().enumerate() {
                // The validated output range includes every thread entry.
                let thread_addr = info
                    + SYSTEM_PROCESS_INFO_PREFIX_SIZE as u64
                    + i as u64 * SYSTEM_THREAD_INFO_SIZE as u64;
                if !write_system_thread_information(emu, thread_addr, tid, state, reason) {
                    return Err(STATUS_ACCESS_VIOLATION);
                }
            }
            if !write_return_length(emu, ret_len_ptr, total) {
                return Err(STATUS_ACCESS_VIOLATION);
            }
        }

        SYSTEM_PROCESSOR_PERFORMANCE_INFORMATION => {
            validate_modeled_output_buffer(
                emu,
                info,
                len,
                ret_len_ptr,
                SYSTEM_PROCESSOR_PERFORMANCE_INFO_SIZE,
            )?;
            if !bulk_write_zero(emu, info, SYSTEM_PROCESSOR_PERFORMANCE_INFO_SIZE) {
                return Err(STATUS_ACCESS_VIOLATION);
            }
            // IdleTime +0x00, KernelTime +0x08; user/dpc/interrupt remain 0.
            let tick = emu.pos;
            if !emu.maps.write_qword(info, tick)
                || !emu.maps.write_qword(info + 0x08, tick)
                || !write_return_length(emu, ret_len_ptr, SYSTEM_PROCESSOR_PERFORMANCE_INFO_SIZE)
            {
                return Err(STATUS_ACCESS_VIOLATION);
            }
        }

        SYSTEM_DEVICE_INFORMATION => {
            validate_modeled_output_buffer(emu, info, len, ret_len_ptr, SYSTEM_DEVICE_INFO_SIZE)?;
            if !bulk_write_zero(emu, info, SYSTEM_DEVICE_INFO_SIZE) {
                return Err(STATUS_ACCESS_VIOLATION);
            }
            // NumberOfDisks at +0x00.
            if !emu.maps.write_dword(info, 1)
                || !write_return_length(emu, ret_len_ptr, SYSTEM_DEVICE_INFO_SIZE)
            {
                return Err(STATUS_ACCESS_VIOLATION);
            }
        }

        SYSTEM_EXCEPTION_INFORMATION => {
            validate_modeled_output_buffer(
                emu,
                info,
                len,
                ret_len_ptr,
                SYSTEM_EXCEPTION_INFO_SIZE,
            )?;
            if !bulk_write_zero(emu, info, SYSTEM_EXCEPTION_INFO_SIZE)
                || !write_return_length(emu, ret_len_ptr, SYSTEM_EXCEPTION_INFO_SIZE)
            {
                return Err(STATUS_ACCESS_VIOLATION);
            }
        }

        SYSTEM_FILE_CACHE_INFORMATION | SYSTEM_FILE_CACHE_INFORMATION_EX => {
            validate_modeled_output_buffer(
                emu,
                info,
                len,
                ret_len_ptr,
                SYSTEM_FILE_CACHE_INFO_SIZE,
            )?;
            if !bulk_write_zero(emu, info, SYSTEM_FILE_CACHE_INFO_SIZE)
                || !write_return_length(emu, ret_len_ptr, SYSTEM_FILE_CACHE_INFO_SIZE)
            {
                return Err(STATUS_ACCESS_VIOLATION);
            }
        }

        SYSTEM_MEMORY_LIST_INFORMATION => {
            validate_modeled_output_buffer(
                emu,
                info,
                len,
                ret_len_ptr,
                SYSTEM_MEMORY_LIST_INFO_SIZE,
            )?;
            if !bulk_write_zero(emu, info, SYSTEM_MEMORY_LIST_INFO_SIZE)
                || !write_return_length(emu, ret_len_ptr, SYSTEM_MEMORY_LIST_INFO_SIZE)
            {
                return Err(STATUS_ACCESS_VIOLATION);
            }
        }

        SYSTEM_MODULE_INFORMATION => {
            validate_modeled_output_buffer(
                emu,
                info,
                len,
                ret_len_ptr,
                SYSTEM_MODULE_INFO_REQUIRED,
            )?;
            if !bulk_write_zero(emu, info, SYSTEM_MODULE_INFO_REQUIRED) {
                return Err(STATUS_ACCESS_VIOLATION);
            }
            // NumberOfModules at +0x00; the module array starts at +0x08.
            if !emu.maps.write_dword(info, 1)
                || !write_rtl_process_module_information(emu, info + 0x08)
                || !write_return_length(emu, ret_len_ptr, SYSTEM_MODULE_INFO_REQUIRED)
            {
                return Err(STATUS_ACCESS_VIOLATION);
            }
        }

        SYSTEM_MODULE_INFORMATION_EX => {
            validate_modeled_output_buffer(
                emu,
                info,
                len,
                ret_len_ptr,
                SYSTEM_MODULE_INFO_EX_REQUIRED,
            )?;
            if !bulk_write_zero(emu, info, SYSTEM_MODULE_INFO_EX_REQUIRED) {
                return Err(STATUS_ACCESS_VIOLATION);
            }
            // Native x64 `RTL_PROCESS_MODULE_INFORMATION_EX` (0x140 bytes):
            //   +0x000  NextOffset     ULONG
            //   +0x004  padding
            //   +0x008  BaseInfo       RTL_PROCESS_MODULE_INFORMATION (0x128)
            //   +0x130  ImageChecksum  ULONG
            //   +0x134  TimeDateStamp  ULONG
            //   +0x138  DefaultBase    PVOID
            // We write only the 0x140-byte native structure.
            if !write_rtl_process_module_information(emu, info + 0x08)
                || !emu.maps.write_dword(info + 0x130, 0) // ImageChecksum
                || !emu.maps.write_dword(info + 0x134, 0) // TimeDateStamp
                || !emu
                    .maps
                    .write_qword(info + 0x138, FAKE_KERNEL_BASE) // DefaultBase
                || !write_return_length(emu, ret_len_ptr, SYSTEM_MODULE_INFO_EX_REQUIRED)
            {
                return Err(STATUS_ACCESS_VIOLATION);
            }
        }

        SYSTEM_EXTENDED_HANDLE_INFORMATION => {
            validate_modeled_output_buffer(
                emu,
                info,
                len,
                ret_len_ptr,
                SYSTEM_EXTENDED_HANDLE_HEADER_SIZE,
            )?;
            // 16-byte header: NumberOfHandles (8) + Reserved (8) = 0 handles.
            if !bulk_write_zero(emu, info, SYSTEM_EXTENDED_HANDLE_HEADER_SIZE)
                || !write_return_length(emu, ret_len_ptr, SYSTEM_EXTENDED_HANDLE_HEADER_SIZE)
            {
                return Err(STATUS_ACCESS_VIOLATION);
            }
        }

        SYSTEM_ERROR_PORT_TIMEOUTS => {
            validate_modeled_output_buffer(
                emu,
                info,
                len,
                ret_len_ptr,
                SYSTEM_ERROR_PORT_TIMEOUTS_SIZE,
            )?;
            if !bulk_write_zero(emu, info, SYSTEM_ERROR_PORT_TIMEOUTS_SIZE)
                || !write_return_length(emu, ret_len_ptr, SYSTEM_ERROR_PORT_TIMEOUTS_SIZE)
            {
                return Err(STATUS_ACCESS_VIOLATION);
            }
        }

        SYSTEM_RECOMMENDED_SHARED_DATA_ALIGNMENT => {
            validate_modeled_output_buffer(
                emu,
                info,
                len,
                ret_len_ptr,
                SYSTEM_RECOMMENDED_SHARED_DATA_ALIGNMENT_SIZE,
            )?;
            if !bulk_write_zero(emu, info, SYSTEM_RECOMMENDED_SHARED_DATA_ALIGNMENT_SIZE) {
                return Err(STATUS_ACCESS_VIOLATION);
            }
            if !emu.maps.write_dword(info, 64)
                || !write_return_length(
                    emu,
                    ret_len_ptr,
                    SYSTEM_RECOMMENDED_SHARED_DATA_ALIGNMENT_SIZE,
                )
            {
                return Err(STATUS_ACCESS_VIOLATION);
            }
        }

        SYSTEM_KERNEL_DEBUGGER_INFORMATION => {
            // SYSTEM_KERNEL_DEBUGGER_INFORMATION: { DebuggerEnabled: BOOLEAN, DebuggerNotPresent: BOOLEAN }
            validate_modeled_output_buffer(
                emu,
                info,
                len,
                ret_len_ptr,
                SYSTEM_KERNEL_DEBUGGER_INFO_SIZE,
            )?;
            if !emu.maps.write_byte(info, 0) // DebuggerEnabled = FALSE
                || !emu.maps.write_byte(info + 1, 1) // DebuggerNotPresent = TRUE
                || !write_return_length(emu, ret_len_ptr, SYSTEM_KERNEL_DEBUGGER_INFO_SIZE)
            {
                return Err(STATUS_ACCESS_VIOLATION);
            }
        }

        SYSTEM_CODE_INTEGRITY_INFORMATION => {
            validate_modeled_output_buffer(
                emu,
                info,
                len,
                ret_len_ptr,
                SYSTEM_CODE_INTEGRITY_INFO_SIZE,
            )?;
            // Length at +0x00, CodeIntegrityOptions at +0x04.
            if !emu.maps.write_dword(info, SYSTEM_CODE_INTEGRITY_INFO_SIZE)
                || !emu
                    .maps
                    .write_dword(info + 0x04, CODE_INTEGRITY_OPTION_ENABLED)
                || !write_return_length(emu, ret_len_ptr, SYSTEM_CODE_INTEGRITY_INFO_SIZE)
            {
                return Err(STATUS_ACCESS_VIOLATION);
            }
        }

        SYSTEM_CODE_INTEGRITY_POLICY_INFORMATION => {
            validate_modeled_output_buffer(
                emu,
                info,
                len,
                ret_len_ptr,
                SYSTEM_CODE_INTEGRITY_POLICY_INFO_SIZE,
            )?;
            if !fill_system_code_integrity_policy_information(emu, info)
                || !write_return_length(emu, ret_len_ptr, SYSTEM_CODE_INTEGRITY_POLICY_INFO_SIZE)
            {
                return Err(STATUS_ACCESS_VIOLATION);
            }
        }

        SYSTEM_KERNEL_DEBUGGER_INFORMATION_EX => {
            // 3-byte response: { DebuggerAllowed, DebuggerEnabled, DebuggerPresent }.
            validate_modeled_output_buffer(
                emu,
                info,
                len,
                ret_len_ptr,
                SYSTEM_KERNEL_DEBUGGER_INFO_EX_SIZE,
            )?;
            if !bulk_write_zero(emu, info, SYSTEM_KERNEL_DEBUGGER_INFO_EX_SIZE)
                || !write_return_length(emu, ret_len_ptr, SYSTEM_KERNEL_DEBUGGER_INFO_EX_SIZE)
            {
                return Err(STATUS_ACCESS_VIOLATION);
            }
        }

        // `LdrInitializeThunk` probes these two during process init and treats a
        // failure status as fatal (it raises STATUS_APP_INIT_FAILURE and calls
        // NtTerminateProcess). Real Windows answers both with STATUS_SUCCESS, so
        // model them as a zero-filled buffer: NUMA reports a single node
        // (HighestNodeNumber == 0) and the hypervisor shared page reports none.
        SYSTEM_NUMA_PROCESSOR_MAP | SYSTEM_HYPERVISOR_SHARED_PAGE_INFORMATION => {
            let required = if class == SYSTEM_NUMA_PROCESSOR_MAP {
                SYSTEM_NUMA_INFORMATION_SIZE
            } else {
                SYSTEM_HYPERVISOR_SHARED_PAGE_INFO_SIZE
            };
            validate_modeled_output_buffer(emu, info, len, ret_len_ptr, required)?;
            if !bulk_write_zero(emu, info, required)
                || !write_return_length(emu, ret_len_ptr, required)
            {
                return Err(STATUS_ACCESS_VIOLATION);
            }
        }

        SYSTEM_FULL_MEMORY_INFORMATION
        | SYSTEM_SUMMARY_MEMORY_INFORMATION
        | SYSTEM_MEMORY_USAGE_INFORMATION
        | SYSTEM_TIME_ZONE_INFORMATION
        | SYSTEM_CURRENT_TIME_ZONE_INFORMATION
        | SYSTEM_DYNAMIC_TIME_ZONE_INFORMATION
        | SYSTEM_RANGE_START_INFORMATION
        | SYSTEM_NUMA_AVAILABLE_MEMORY
        | SYSTEM_LOGICAL_PROCESSOR_INFORMATION
        | SYSTEM_BOOT_ENVIRONMENT_INFORMATION
        | SYSTEM_FLUSH_INFORMATION
        | SYSTEM_SUPPORTED_PROCESSOR_ARCHITECTURES
        | SYSTEM_SUPPORTED_PROCESSOR_ARCHITECTURES2 => {
            log_orange!(
                emu,
                "NtQuerySystemInformation: class 0x{:x} valid but unmodeled, returning STATUS_NOT_SUPPORTED",
                class
            );
            if !write_return_length(emu, ret_len_ptr, 0) {
                return Err(STATUS_ACCESS_VIOLATION);
            }
            return Err(STATUS_NOT_SUPPORTED);
        }

        _ => {
            log_orange!(
                emu,
                "NtQuerySystemInformation: unhandled class 0x{:x}, returning STATUS_INVALID_INFO_CLASS",
                class
            );
            if !write_return_length(emu, ret_len_ptr, 0) {
                return Err(STATUS_ACCESS_VIOLATION);
            }
            return Err(STATUS_INVALID_INFO_CLASS);
        }
    }
    Ok(())
}

/// `NtQueryDebugFilterState(ComponentId, Level)` — returns FALSE (0) to indicate
/// that debug output is suppressed for this component/level (no debugger attached).
pub fn nt_query_debug_filter_state(emu: &mut Emu) {
    let component = emu.regs().rcx;
    let level = emu.regs().rdx;
    log_orange!(
        emu,
        "syscall 0x{:x}: NtQueryDebugFilterState component=0x{:x}, level=0x{:x}",
        WIN64_NTQUERYDEBUGFILTERSTATE,
        component,
        level
    );
    emu.regs_mut().rax = 0; // FALSE — debug output suppressed
}

pub(super) fn query_license_value(emu: &mut Emu) {
    let call = WinSyscall;
    let name = api_try!(emu, call.arg(emu, 0));
    match read_unicode_string(emu, name) {
        Ok(name)
            if name.eq_ignore_ascii_case(
                "TerminalServices-RemoteConnectionManager-AllowAppServerMode",
            ) =>
        {
            log_orange!(
                emu,
                "NtQueryLicenseValue name={name:?} => STATUS_OBJECT_NAME_NOT_FOUND"
            );
            call.set_return(emu, STATUS_OBJECT_NAME_NOT_FOUND);
        }
        Ok(_) => policy::unsupported_with_abi(emu, "ntdll", "NtQueryLicenseValue", emu.pc(), call),
        Err(status) => call.set_return(emu, status),
    }
}
