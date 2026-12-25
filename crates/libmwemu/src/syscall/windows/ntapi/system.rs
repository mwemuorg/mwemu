use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::maps::virtual_memory::{ALLOCATION_GRANULARITY, PAGE_SIZE};
use crate::winapi::common::memory::{pointer_size, read_pointer, write_pointer};
use crate::winapi::common::ntdll::read_unicode_string;
use crate::winapi::common::process::{current_process_id, query_current_process};
use crate::winapi::policy::{self, api_try};
use crate::windows::constants::errors::*;
use crate::windows::constants::process::SYSTEM_PROCESS_ID;
use crate::windows::constants::system::{RELATION_GROUP, TIME_ZONE_ID_UNKNOWN};
use crate::windows::structures::{
    ACTIVE_PROCESSOR_MASK, PROCESSOR_ARCHITECTURE_AMD64, PROCESSOR_ARCHITECTURE_INTEL, PROCESSORS,
    processor_topology,
};
use crate::windows::time::{guest_file_time, performance_count};
use rs_header::pe::{IMAGE_FILE_MACHINE_AMD64, IMAGE_FILE_MACHINE_I386};

/// Synthetic kernel image base/size/full path used by `SystemModuleInformation`
/// and `SystemModuleInformationEx`. The values are stable across runs.
const FAKE_KERNEL_BASE: u64 = 0xFFFF_F800_0000_0000;
const FAKE_KERNEL_SIZE: u32 = 0x00A0_0000;
const FAKE_KERNEL_DIR: &[u8] = b"\\SystemRoot\\system32\\";
const FAKE_KERNEL_FULL_PATH: &[u8] = b"\\SystemRoot\\system32\\ntoskrnl.exe";

const SYNTHETIC_HANDLE_COUNT: u32 = 3;
const SYNTHETIC_SESSION_ID: u32 = 1;

// SYSTEM_INFORMATION_CLASS values from PHNT ntexapi.h.
const SYSTEM_BASIC_INFORMATION: u64 = 0x00;
const SYSTEM_PROCESSOR_INFORMATION: u64 = 0x01;
const SYSTEM_PERFORMANCE_INFORMATION: u64 = 0x02;
const SYSTEM_TIME_OF_DAY_INFORMATION: u64 = 0x03;
const SYSTEM_PROCESS_INFORMATION: u64 = 0x05;
const SYSTEM_DEVICE_INFORMATION: u64 = 0x07;
const SYSTEM_PROCESSOR_PERFORMANCE_INFORMATION: u64 = 0x08;
const SYSTEM_MODULE_INFORMATION: u64 = 0x0B;
const SYSTEM_FILE_CACHE_INFORMATION: u64 = 0x15;
const SYSTEM_FULL_MEMORY_INFORMATION: u64 = 0x19;
const SYSTEM_SUMMARY_MEMORY_INFORMATION: u64 = 0x1D;
const SYSTEM_EXCEPTION_INFORMATION: u64 = 0x21;
const SYSTEM_KERNEL_DEBUGGER_INFORMATION: u64 = 0x23;
const SYSTEM_CURRENT_TIME_ZONE_INFORMATION: u64 = 0x2C;
const SYSTEM_RANGE_START_INFORMATION: u64 = 0x32;
const SYSTEM_NUMA_PROCESSOR_MAP: u64 = 0x37;
const SYSTEM_RECOMMENDED_SHARED_DATA_ALIGNMENT: u64 = 0x3A;
const SYSTEM_NUMA_AVAILABLE_MEMORY: u64 = 0x3C;
const SYSTEM_EMULATION_BASIC_INFORMATION: u64 = 0x3E;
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
const SYSTEM_KERNEL_DEBUGGER_INFORMATION_EX: u64 = 0x95;
const SYSTEM_CODE_INTEGRITY_POLICY_INFORMATION: u64 = 0xA4;
const SYSTEM_SUPPORTED_PROCESSOR_ARCHITECTURES: u64 = 0xB5;
const SYSTEM_MEMORY_USAGE_INFORMATION: u64 = 0xB6;
const SYSTEM_FLUSH_INFORMATION: u64 = 0xC0;
const SYSTEM_HYPERVISOR_SHARED_PAGE_INFORMATION: u64 = 0xC5;
const SYSTEM_SUPPORTED_PROCESSOR_ARCHITECTURES2: u64 = 0xE6;

const SYSTEM_BASIC_INFO_SIZE_32: u32 = 44;
const SYSTEM_BASIC_INFO_SIZE_64: u32 = 64;
const SYSTEM_PROCESSOR_INFO_SIZE: u32 = 0x0C;
const SYSTEM_TIME_OF_DAY_INFO_SIZE: u32 = 0x30;
const PROCESSOR_PERFORMANCE_ENTRY_SIZE: u32 = 0x30;
const SYSTEM_PROCESSOR_PERFORMANCE_INFO_SIZE: u32 = PROCESSOR_PERFORMANCE_ENTRY_SIZE * PROCESSORS;
const SYSTEM_DEVICE_INFO_SIZE: u32 = 0x18;
const SYSTEM_FILE_CACHE_INFO_SIZE: u32 = 0x40;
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

fn write_return_length(emu: &mut Emu, pointer: u64, length: u32) -> bool {
    pointer == 0
        || (emu
            .maps
            .validate_write_range(pointer, size_of::<u32>() as u64)
            && emu.maps.write_dword(pointer, length))
}

fn bulk_write_zero(emu: &mut Emu, addr: u64, n: u32) -> bool {
    emu.maps.validate_write_range(addr, n as u64)
        && emu.maps.write_bytes(addr, &vec![0; n as usize])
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
        && write_pointer(emu, minimum + 2 * width, ACTIVE_PROCESSOR_MASK as u64)
        && emu.maps.write_byte(minimum + 3 * width, PROCESSORS as u8)
}

fn fill_system_processor_information(emu: &mut Emu, info: u64, native: bool) -> bool {
    const MAXIMUM_PROCESSORS: u64 = 6;
    let architecture = if native || emu.cfg.arch.is_64bits() {
        PROCESSOR_ARCHITECTURE_AMD64
    } else {
        PROCESSOR_ARCHITECTURE_INTEL
    };
    bulk_write_zero(emu, info, SYSTEM_PROCESSOR_INFO_SIZE)
        && emu.maps.write_word(info, architecture)
        && emu
            .maps
            .write_word(info + MAXIMUM_PROCESSORS, PROCESSORS as u16)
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

// Both x64 classes put RTL_PROCESS_MODULE_INFORMATION after an eight-byte header.
// LoadOrderIndex and InitOrderIndex precede LoadCount and stay zero for the first image.
fn write_module_information(emu: &mut Emu, info: u64, extended: bool) -> bool {
    const MODULE: u64 = 8;
    const MAPPED_BASE: u64 = 0x08;
    const IMAGE_BASE: u64 = 0x10;
    const IMAGE_SIZE: u64 = 0x18;
    const LOAD_COUNT: u64 = 0x24;
    const FILENAME_OFFSET: u64 = 0x26;
    const FULL_PATH: u64 = 0x28;
    const DEFAULT_BASE: u64 = 0x138;

    let module = info + MODULE;
    let header = if extended {
        emu.maps.write_qword(info + DEFAULT_BASE, FAKE_KERNEL_BASE)
    } else {
        emu.maps.write_dword(info, 1)
    };
    header
        && emu.maps.write_qword(module + MAPPED_BASE, FAKE_KERNEL_BASE)
        && emu.maps.write_qword(module + IMAGE_BASE, FAKE_KERNEL_BASE)
        && emu.maps.write_dword(module + IMAGE_SIZE, FAKE_KERNEL_SIZE)
        && emu.maps.write_word(module + LOAD_COUNT, 1)
        && emu
            .maps
            .write_word(module + FILENAME_OFFSET, FAKE_KERNEL_DIR.len() as u16)
        && emu
            .maps
            .write_bytes(module + FULL_PATH, FAKE_KERNEL_FULL_PATH)
}

pub(crate) fn native_system_information(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let class = call.arg_u32(emu, 0)? as u64;
    let output = call.arg(emu, 1)?;
    let length = call.arg_u32(emu, 2)?;
    let returned = call.arg(emu, 3)?;
    if class == SYSTEM_BASIC_INFORMATION {
        return query_system_information(emu, call);
    }
    if class != SYSTEM_PROCESSOR_INFORMATION {
        return Ok(ApiExit::Unsupported);
    }
    let status = match validate_modeled_output_buffer(
        emu,
        output,
        length,
        returned,
        SYSTEM_PROCESSOR_INFO_SIZE,
    ) {
        Err(status) => status,
        Ok(())
            if fill_system_processor_information(emu, output, true)
                && write_return_length(emu, returned, SYSTEM_PROCESSOR_INFO_SIZE) =>
        {
            STATUS_SUCCESS
        }
        Ok(()) => STATUS_ACCESS_VIOLATION,
    };
    Ok(ApiExit::Return(status))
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
                SYSTEM_PROCESSOR_INFORMATION
                    | SYSTEM_DEVICE_INFORMATION
                    | SYSTEM_NUMA_PROCESSOR_MAP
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
            if !fill_system_processor_information(emu, info, false)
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
            const CURRENT_TIME: u64 = 8;
            const TIME_ZONE_ID: u64 = 24;
            let now = guest_file_time(emu);
            let boot = now.saturating_sub(performance_count(emu));
            if !emu.maps.write_qword(info, boot)
                || !emu.maps.write_qword(info + CURRENT_TIME, now)
                || !emu
                    .maps
                    .write_dword(info + TIME_ZONE_ID, TIME_ZONE_ID_UNKNOWN)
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
            const KERNEL_TIME: u64 = 8;
            let ticks = performance_count(emu);
            for cpu in 0..PROCESSORS {
                let entry = info + (cpu * PROCESSOR_PERFORMANCE_ENTRY_SIZE) as u64;
                if !emu.maps.write_qword(entry, ticks)
                    || !emu.maps.write_qword(entry + KERNEL_TIME, ticks)
                {
                    return Err(STATUS_ACCESS_VIOLATION);
                }
            }
            if !write_return_length(emu, ret_len_ptr, SYSTEM_PROCESSOR_PERFORMANCE_INFO_SIZE) {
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

        SYSTEM_MODULE_INFORMATION | SYSTEM_MODULE_INFORMATION_EX => {
            let extended = class == SYSTEM_MODULE_INFORMATION_EX;
            let size = if extended {
                SYSTEM_MODULE_INFO_EX_REQUIRED
            } else {
                SYSTEM_MODULE_INFO_REQUIRED
            };
            validate_modeled_output_buffer(emu, info, len, ret_len_ptr, size)?;
            if !bulk_write_zero(emu, info, size)
                || !write_module_information(emu, info, extended)
                || !write_return_length(emu, ret_len_ptr, size)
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
            const CODE_INTEGRITY_OPTIONS: u64 = 4;
            if !emu.maps.write_dword(info, SYSTEM_CODE_INTEGRITY_INFO_SIZE)
                || !emu
                    .maps
                    .write_dword(info + CODE_INTEGRITY_OPTIONS, CODE_INTEGRITY_OPTION_ENABLED)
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
            if !bulk_write_zero(emu, info, SYSTEM_CODE_INTEGRITY_POLICY_INFO_SIZE)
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
            const FIRST_PROCESSOR_MASK: u64 = 8;
            if !bulk_write_zero(emu, info, required)
                || (class == SYSTEM_NUMA_PROCESSOR_MAP
                    && !emu
                        .maps
                        .write_dword(info + FIRST_PROCESSOR_MASK, ACTIVE_PROCESSOR_MASK))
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

pub(crate) fn nt_query_debug_filter_state(emu: &mut Emu, call: WindowsAbi) {
    let component = api_try!(emu, call.arg_u32(emu, 0));
    let level = api_try!(emu, call.arg_u32(emu, 1));
    log_orange!(
        emu,
        "NtQueryDebugFilterState component={component:#x} level={level:#x}"
    );
    call.set_return(emu, STATUS_SUCCESS);
}

pub(crate) fn query_license_value(emu: &mut Emu, call: WindowsAbi) {
    let name = api_try!(emu, call.arg(emu, 0));
    match read_unicode_string(emu, name) {
        Ok(name)
            if name.eq_ignore_ascii_case(
                "TerminalServices-RemoteConnectionManager-AllowAppServerMode",
            ) || [
                "WindowsExcludedProcs",
                "Kernel-MUI-Number-Allowed",
                "Kernel-MUI-Language-Allowed",
                "Kernel-MUI-Language-Disallowed",
                "Kernel-MUI-Language-SKU",
            ]
            .iter()
            .any(|key| name.eq_ignore_ascii_case(key)) =>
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

pub(crate) fn query_system_information_ex(emu: &mut Emu, call: WindowsAbi) {
    const SYSTEM_LOGICAL_PROCESSOR_AND_GROUP_INFORMATION: u32 = 0x6b;
    let class = api_try!(emu, call.arg_u32(emu, 0));
    let input = api_try!(emu, call.arg(emu, 1));
    let input_length = api_try!(emu, call.arg_u32(emu, 2));
    let output = api_try!(emu, call.arg(emu, 3));
    let length = api_try!(emu, call.arg_u32(emu, 4));
    let returned = api_try!(emu, call.arg(emu, 5));
    log_orange!(
        emu,
        "NtQuerySystemInformationEx class={class:#x} input={input:#x} output={output:#x} length={length}"
    );
    if matches!(
        class as u64,
        SYSTEM_SUPPORTED_PROCESSOR_ARCHITECTURES | SYSTEM_SUPPORTED_PROCESSOR_ARCHITECTURES2
    ) {
        let status = supported_architectures(emu, input, input_length, output, length, returned);
        return call.set_return(emu, status);
    }
    let group = if class == SYSTEM_LOGICAL_PROCESSOR_AND_GROUP_INFORMATION {
        if input_length != size_of::<u32>() as u32 {
            return call.set_return(emu, STATUS_INFO_LENGTH_MISMATCH);
        }
        let Some(relationship) = emu.maps.read_dword(input) else {
            call.set_return(emu, STATUS_ACCESS_VIOLATION);
            return;
        };
        relationship == RELATION_GROUP
    } else {
        false
    };
    let info = if group {
        processor_topology(pointer_size(emu) as usize, Some(RELATION_GROUP))
    } else {
        Vec::new()
    };
    let required = info.len() as u32;
    if returned != 0 && !emu.maps.write_dword(returned, required) {
        call.set_return(emu, STATUS_ACCESS_VIOLATION);
        return;
    }
    if !group {
        if !emu.cfg.arch.is_64bits() {
            return call.set_return(emu, STATUS_INVALID_INFO_CLASS);
        }
        // Other loader probes expect an empty answer. Leave the caller's buffer intact.
        call.set_return(emu, STATUS_SUCCESS);
        return;
    }
    if output == 0 || length < required {
        call.set_return(emu, STATUS_INFO_LENGTH_MISMATCH);
        return;
    }

    let status = if emu.maps.write_bytes(output, &info) {
        STATUS_SUCCESS
    } else {
        STATUS_ACCESS_VIOLATION
    };
    call.set_return(emu, status);
}

/// SYSTEM_SUPPORTED_PROCESSOR_ARCHITECTURES_INFORMATION ends with an empty record.
fn supported_architectures(
    emu: &mut Emu,
    input: u64,
    input_length: u32,
    output: u64,
    length: u32,
    returned: u64,
) -> u64 {
    const KERNEL_MODE: u32 = 1 << 16;
    const USER_MODE: u32 = 1 << 17;
    const NATIVE: u32 = 1 << 18;
    const PROCESS: u32 = 1 << 19;
    const SIZE: u32 = size_of::<[u32; 3]>() as u32;
    let process = if input == 0 && input_length == 0 {
        false
    } else {
        if input_length as u64 != pointer_size(emu) {
            return STATUS_INFO_LENGTH_MISMATCH;
        }
        let Some(handle) = read_pointer(emu, input) else {
            return STATUS_ACCESS_VIOLATION;
        };
        if handle != 0 && !query_current_process(emu, handle) {
            return STATUS_INVALID_HANDLE;
        }
        handle != 0
    };
    if !write_return_length(emu, returned, SIZE) {
        return STATUS_ACCESS_VIOLATION;
    }
    if length < SIZE {
        return STATUS_BUFFER_TOO_SMALL;
    }
    if output == 0 || !emu.maps.validate_write_range(output, SIZE as u64) {
        return STATUS_ACCESS_VIOLATION;
    }
    let mut entries = [
        IMAGE_FILE_MACHINE_AMD64 as u32 | KERNEL_MODE | USER_MODE | NATIVE,
        IMAGE_FILE_MACHINE_I386 as u32 | USER_MODE,
        0,
    ];
    if process {
        let index = if emu.cfg.arch.is_64bits() { 0 } else { 1 };
        entries[index] |= PROCESS;
    }
    for (index, value) in entries.into_iter().enumerate() {
        if !emu
            .maps
            .write_dword(output + (index * size_of::<u32>()) as u64, value)
        {
            return STATUS_ACCESS_VIOLATION;
        }
    }
    STATUS_SUCCESS
}
