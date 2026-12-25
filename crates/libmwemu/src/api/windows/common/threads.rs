//! Windows thread creation and integer/control context operations.

use crate::api::abi::windows::{WindowsAbi, X64_SHADOW_SPACE};
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::api::windows::Continuation;
use crate::arch::x86::{
    XSAVE_AVX, XSAVE_AVX_BYTES, XSAVE_HEADER_BYTES, XSAVE_SSE, XSAVE_X87, XSAVE_XMM_OFFSET,
};
use crate::context::context32::Context32;
use crate::context::context64::Context64;
use crate::emu::Emu;
use crate::exception::handlers::Vectored;
use crate::exception::types::{ExceptionType, MemoryAccess};
use crate::maps::mem64::Permission;
use crate::maps::virtual_memory::{ALLOCATION_GRANULARITY, PAGE_SIZE, align_up};
use crate::threading::context::{ArchThreadState, ThreadContext};
use crate::winapi::catalog::windows_exports;
use crate::winapi::common::{fls, handles, heap, memory, process, strings};
use crate::windows::constants::errors::*;
use crate::windows::constants::exceptions::*;
use crate::windows::constants::memory::*;
use crate::windows::constants::process::*;
use crate::windows::constants::security::{GENERIC_ALL, GENERIC_WRITE, MAXIMUM_ALLOWED};
use crate::windows::constants::system::{
    INIT_ONCE_ASYNC, INIT_ONCE_CHECK_ONLY, INIT_ONCE_CTX_RESERVED_BITS, INIT_ONCE_INIT_FAILED,
};
use crate::windows::peb::init_activation_stack;
use crate::windows::structures::{Structure, TEB, TEB64};

const FIRST_THREAD_ID: u64 = 0x1000;

pub(crate) fn open_thread_token(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [thread, _access, _as_self, _output] = call.args(emu)?;
    // A thread without impersonation has no token of its own.
    Ok(ApiExit::Return(
        if resolve_thread_handle(emu, thread).is_some() {
            STATUS_NO_TOKEN
        } else {
            STATUS_INVALID_HANDLE
        },
    ))
}

pub(super) fn resolve_thread_handle(emu: &Emu, handle: u64) -> Option<(u64, u32)> {
    if handle == NT_CURRENT_THREAD
        || (!emu.cfg.arch.is_64bits() && handle == NT_CURRENT_THREAD as u32 as u64)
    {
        return Some((emu.current_thread().id, THREAD_ALL_ACCESS));
    }
    emu.handle_management.thread_handle(handle)
}

pub(super) fn thread_index(emu: &Emu, handle: u64) -> Option<usize> {
    let (id, _) = resolve_thread_handle(emu, handle)?;
    emu.threads.iter().position(|thread| thread.id == id)
}

fn finish(emu: &mut Emu, result: Result<u64, u64>, failure: u64) -> ApiResult {
    let value = match result {
        Ok(value) => value,
        Err(error) => {
            emu.set_last_error(error);
            failure
        }
    };
    Ok(ApiExit::Return(value))
}

fn stack_size(emu: &Emu, requested: u64, flags: u64) -> Option<u64> {
    let reserve = if emu.cfg.arch.is_64bits() {
        emu.pe64.as_ref().map(|pe| pe.opt.size_of_stack_reserve)
    } else {
        emu.pe32
            .as_ref()
            .map(|pe| pe.opt.size_of_stack_reserve as u64)
    }
    .filter(|size| *size != 0)
    .unwrap_or(DEFAULT_STACK_RESERVE);
    let size = if requested == 0 {
        reserve
    } else if flags & STACK_SIZE_PARAM_IS_A_RESERVATION != 0 {
        requested
    } else {
        reserve.max(requested)
    };
    align_up(size.max(PAGE_SIZE), ALLOCATION_GRANULARITY)
}

// The guest stores an INIT_ONCE in a pointer-sized word. Its low bits encode the state.
const ONCE_MASK: u64 = (1 << INIT_ONCE_CTX_RESERVED_BITS) - 1;
const ONCE_UNINITIALIZED: u64 = 0;
const ONCE_SYNCHRONOUS: u64 = 1;
const ONCE_COMPLETE: u64 = 2;
const ONCE_ASYNCHRONOUS: u64 = 3;

fn init_once_begin(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [address, flags, pending, context] = call.args(emu)?;
    let flags = flags as u32;
    log_api!(
        emu,
        "once={address:#x} flags={flags:#x} pending={pending:#x} context={context:#x}"
    );
    if !matches!(flags, 0 | INIT_ONCE_ASYNC | INIT_ONCE_CHECK_ONLY) {
        return finish(emu, Err(ERROR_INVALID_PARAMETER), 0);
    }
    let Some(word) = memory::read_pointer(emu, address) else {
        return finish(emu, Err(ERROR_NOACCESS), 0);
    };
    let state = word & ONCE_MASK;
    if flags == INIT_ONCE_CHECK_ONLY && state != ONCE_COMPLETE {
        return finish(emu, Err(ERROR_GEN_FAILURE), 0);
    }
    if !emu
        .maps
        .validate_write_range(pending, size_of::<u32>() as u64)
    {
        return finish(emu, Err(ERROR_NOACCESS), 0);
    }
    match state {
        ONCE_COMPLETE => {
            if context != 0 && !memory::write_pointer(emu, context, word & !ONCE_MASK) {
                return finish(emu, Err(ERROR_NOACCESS), 0);
            }
        }
        ONCE_UNINITIALIZED => {
            let mode = if flags == INIT_ONCE_ASYNC {
                ONCE_ASYNCHRONOUS
            } else {
                ONCE_SYNCHRONOUS
            };
            if !memory::write_pointer(emu, address, mode) {
                return finish(emu, Err(ERROR_NOACCESS), 0);
            }
        }
        ONCE_ASYNCHRONOUS if flags == INIT_ONCE_ASYNC => {}
        // A contending synchronous caller must wait for another thread to complete.
        ONCE_SYNCHRONOUS if flags == 0 => return Ok(ApiExit::Unsupported),
        _ => return finish(emu, Err(ERROR_INVALID_PARAMETER), 0),
    }
    emu.maps
        .write_dword(pending, u32::from(state != ONCE_COMPLETE));
    Ok(ApiExit::Return(1))
}

fn init_once_complete(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [address, flags, context] = call.args(emu)?;
    let flags = flags as u32;
    log_api!(
        emu,
        "once={address:#x} flags={flags:#x} context={context:#x}"
    );
    if !matches!(flags, 0 | INIT_ONCE_ASYNC | INIT_ONCE_INIT_FAILED)
        || context & ONCE_MASK != 0
        || (flags == INIT_ONCE_INIT_FAILED && context != 0)
    {
        return finish(emu, Err(ERROR_INVALID_PARAMETER), 0);
    }
    let Some(word) = memory::read_pointer(emu, address) else {
        return finish(emu, Err(ERROR_NOACCESS), 0);
    };
    let expected = if flags == INIT_ONCE_ASYNC {
        ONCE_ASYNCHRONOUS
    } else {
        ONCE_SYNCHRONOUS
    };
    if word & ONCE_MASK != expected {
        return finish(emu, Err(ERROR_GEN_FAILURE), 0);
    }
    let next = if flags == INIT_ONCE_INIT_FAILED {
        ONCE_UNINITIALIZED
    } else {
        context | ONCE_COMPLETE
    };
    if !memory::write_pointer(emu, address, next) {
        return finish(emu, Err(ERROR_NOACCESS), 0);
    }
    Ok(ApiExit::Return(1))
}

fn thread_description_status(status: u64) -> ApiResult {
    Ok(ApiExit::Return(FACILITY_NT_BIT | status))
}

fn set_thread_description(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let handle = call.arg(emu, 0)?;
    let address = call.arg(emu, 1)?;
    let Some(index) = thread_index(emu, handle) else {
        return thread_description_status(STATUS_INVALID_HANDLE);
    };
    // Preserve UTF-16 code units verbatim, including unmatched surrogates.
    let max_units = u16::MAX as usize / size_of::<u16>();
    let Some(description) = strings::string_bytes(emu, address, true, Some(max_units)) else {
        return thread_description_status(STATUS_ACCESS_VIOLATION);
    };
    if description.len() == max_units * size_of::<u16>() {
        return thread_description_status(STATUS_NAME_TOO_LONG);
    }
    log_api!(
        emu,
        "thread={handle:#x} description={:?}",
        strings::decode_wide(&description)
    );
    emu.threads[index].windows.description = description;
    thread_description_status(STATUS_SUCCESS)
}

fn get_thread_description(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let handle = call.arg(emu, 0)?;
    let output = call.arg(emu, 1)?;
    log_api!(emu, "thread={handle:#x} description_out={output:#x}");
    let Some(index) = thread_index(emu, handle) else {
        return thread_description_status(STATUS_INVALID_HANDLE);
    };
    if !memory::writable_pointer(emu, output) {
        return thread_description_status(STATUS_ACCESS_VIOLATION);
    }
    let mut bytes = emu.threads[index].windows.description.clone();
    bytes.extend_from_slice(&0u16.to_le_bytes());
    let Some(copy) = heap::heap_allocate(emu, 0, bytes.len() as u64) else {
        return thread_description_status(STATUS_NO_MEMORY);
    };
    if !emu.maps.write_bytes(copy, &bytes) || !memory::write_pointer(emu, output, copy) {
        heap::heap_free(emu, 0, copy);
        return thread_description_status(STATUS_ACCESS_VIOLATION);
    }
    thread_description_status(STATUS_SUCCESS)
}

fn set_stack_guarantee(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let output = call.arg(emu, 0)?;
    let Some(requested) = emu.maps.read_dword(output) else {
        return finish(emu, Err(ERROR_NOACCESS), 0);
    };
    let previous = emu.current_thread().windows.stack_guarantee;
    log_api!(emu, "requested={requested} previous={previous}");
    if !emu.maps.write_dword(output, previous) {
        return finish(emu, Err(ERROR_NOACCESS), 0);
    }
    if requested <= previous {
        return Ok(ApiExit::Return(1));
    }

    // A PE stack can have a guard page and a small committed tail inside a much larger reservation.
    let reserve = if let Some(allocation) = emu.maps.allocation_at(emu.sp()) {
        Some(allocation.size)
    } else if emu.current_thread().windows_start_address.is_some() {
        emu.maps
            .get_mem_by_addr(emu.sp())
            .map(|map| map.size() as u64)
    } else {
        stack_size(emu, 0, 0)
    };
    let minimum = if emu.cfg.arch.is_64bits() {
        2 * PAGE_SIZE
    } else {
        PAGE_SIZE
    };
    let Some(bytes) = align_up(requested as u64, PAGE_SIZE)
        .map(|size| size.max(minimum))
        .filter(|&size| reserve.is_some_and(|total| size < total))
        .and_then(|size| u32::try_from(size).ok())
    else {
        return finish(emu, Err(ERROR_INVALID_PARAMETER), 0);
    };
    emu.current_thread_mut().windows.stack_guarantee = bytes;
    Ok(ApiExit::Return(1))
}

struct ImageTls {
    source: u64,
    initialized: u64,
    zero_fill: u64,
}

impl ImageTls {
    fn from_image(emu: &Emu) -> Option<Self> {
        if emu.cfg.arch.is_64bits() {
            let image = emu.pe64.as_ref()?;
            let dir = image.get_tls_directory(emu.pe64_raw.as_deref()?)?;
            let offset = dir.tls_data_start.checked_sub(image.opt.image_base)?;
            Some(Self {
                source: emu.base.checked_add(offset)?,
                initialized: dir.tls_data_end.checked_sub(dir.tls_data_start)?,
                zero_fill: dir.zero_fill_size as u64,
            })
        } else {
            let image = emu.pe32.as_ref()?;
            let dir = image.get_tls_directory(emu.pe32_raw.as_deref()?)?;
            let offset = dir.tls_data_start.checked_sub(image.opt.image_base)?;
            Some(Self {
                source: emu.base.checked_add(offset as u64)?,
                initialized: dir.tls_data_end.checked_sub(dir.tls_data_start)? as u64,
                zero_fill: dir.zero_fill_size as u64,
            })
        }
    }

    fn initialize(&self, emu: &mut Emu, vector: u64) -> bool {
        // The PE loader assigns the executable index zero. Newly committed
        // memory already contains the zero-fill tail of its TLS block.
        let data = vector + PAGE_SIZE;
        memory::write_pointer(emu, vector, data)
            && (self.initialized == 0
                || emu
                    .maps
                    .memcpy(data, self.source, self.initialized as usize))
    }
}

fn allocate_teb(emu: &mut Emu, source: Option<u64>, size: u64) -> Result<(u64, Option<u64>), u64> {
    let template = if let Some(address) = source {
        let map = emu.maps.get_mem_by_addr(address).ok_or(ERROR_NOACCESS)?;
        let length = (map.get_bottom() - address).min(size);
        Some(
            emu.maps
                .try_read_bytes(address, length as usize)
                .ok_or(ERROR_NOACCESS)?
                .into_owned(),
        )
    } else {
        None
    };
    // Keep the vector, template and TEB in one allocation with one lifetime.
    let tls = ImageTls::from_image(emu).filter(|tls| tls.initialized != 0 || tls.zero_fill != 0);
    let needs_vector = tls.is_some() || emu.has_dll_tls();
    let allocation = if let Some(image) = &tls {
        size.checked_add(PAGE_SIZE)
            .and_then(|n| n.checked_add(image.initialized))
            .and_then(|n| n.checked_add(image.zero_fill))
            .ok_or(ERROR_NOT_ENOUGH_MEMORY)?
    } else if needs_vector {
        size.checked_add(PAGE_SIZE).ok_or(ERROR_NOT_ENOUGH_MEMORY)?
    } else {
        size
    };
    let (base, _) = memory::allocate(emu, 0, allocation, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE)
        .map_err(|_| ERROR_NOT_ENOUGH_MEMORY)?;
    let vector = base + size;
    if template.is_some_and(|bytes| !emu.maps.write_bytes(base, &bytes))
        || tls
            .as_ref()
            .is_some_and(|image| !image.initialize(emu, vector))
    {
        let _ = emu.maps.release_memory(base);
        return Err(ERROR_NOACCESS);
    }
    let (slots, expansion) = tls_offsets(emu);
    let width = memory::pointer_size(emu);
    emu.maps
        .memset(base + slots, 0, TLS_MINIMUM_AVAILABLE * width as usize);
    memory::write_pointer(emu, base + expansion, 0);
    Ok((base, needs_vector.then_some(vector)))
}

fn create_teb(emu: &mut Emu, id: u64, stack_base: u64, stack_size: u64) -> Result<u64, u64> {
    let source = emu.windows_teb();
    let pid = process::current_process_id(emu);
    let peb = emu
        .maps
        .get_map_by_name("peb")
        .map_or(0, |map| map.get_base());
    // Read the parent before allocating the child. A new map could fill a gap in a short TEB.
    let (base, saved) = if emu.cfg.arch.is_64bits() {
        let mut teb = match source {
            Some(address) => TEB64::load(address, &emu.maps).map_err(|_| ERROR_NOACCESS)?,
            None => TEB64::new(peb),
        };
        let (base, vector) = allocate_teb(emu, source, TEB64::map_size() as u64)?;
        if let Some(address) = vector {
            teb.thread_local_storage_pointer = address;
        }
        teb.process_id = pid;
        teb.thread_id = id;
        teb.last_error_value = 0;
        teb.nt_tib.self_pointer = base;
        teb.nt_tib.stack_base = stack_base + stack_size;
        teb.nt_tib.stack_limit = stack_base;
        teb.nt_tib.exception_list = 0;
        (base, teb.save(base, &mut emu.maps).is_ok())
    } else {
        let mut teb = match source {
            Some(address) => TEB::load(address, &emu.maps).map_err(|_| ERROR_NOACCESS)?,
            None => TEB::new(peb as u32),
        };
        let (base, vector) = allocate_teb(emu, source, TEB::map_size() as u64)?;
        if let Some(address) = vector {
            teb.thread_local_storage_pointer = address as u32;
        }
        teb.process_id = pid as u32;
        teb.thread_id = id as u32;
        teb.last_error_value = 0;
        teb.nt_tib.self_pointer = base as u32;
        teb.nt_tib.stack_base = (stack_base + stack_size) as u32;
        teb.nt_tib.stack_limit = stack_base as u32;
        teb.nt_tib.exception_list = EXCEPTION_CHAIN_END;
        let saved = teb.save(base, &mut emu.maps).is_ok()
            && emu
                .maps
                .write_dword(base + TEB::DEALLOCATION_STACK_OFFSET, stack_base as u32);
        (base, saved)
    };
    if !saved || init_activation_stack(emu, base).is_err() {
        let _ = emu.maps.release_memory(base);
        return Err(ERROR_NOACCESS);
    }
    Ok(base)
}

pub(crate) fn create(
    emu: &mut Emu,
    [requested, start, parameter, flags, id_ptr]: [u64; 5],
) -> Result<u64, u64> {
    if flags & !(CREATE_SUSPENDED | STACK_SIZE_PARAM_IS_A_RESERVATION) != 0 {
        return Err(ERROR_INVALID_PARAMETER);
    }
    if id_ptr != 0 && !emu.maps.validate_write_range(id_ptr, 4) {
        return Err(ERROR_NOACCESS);
    }
    let size = stack_size(emu, requested, flags).ok_or(ERROR_NOT_ENOUGH_MEMORY)?;
    // Commit the usable stack eagerly: secondary-thread guard-page growth is not modelled.
    let (base, length) = memory::allocate(emu, 0, size, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE)
        .map_err(|_| ERROR_NOT_ENOUGH_MEMORY)?;
    let id = emu
        .threads
        .iter()
        .map(|thread| thread.id)
        .max()
        .unwrap_or(FIRST_THREAD_ID)
        .max(FIRST_THREAD_ID)
        + 1;
    let mut thread = ThreadContext::new(id, emu.cfg.arch);
    thread.windows_start_address = Some(start);
    thread.windows.suspend_count = u32::from(flags & CREATE_SUSPENDED != 0);
    thread.suspended = thread.windows.suspend_count != 0;
    thread.windows.teb = match create_teb(emu, id, base, length) {
        Ok(teb) => teb,
        Err(error) => {
            let _ = emu.maps.release_memory(base);
            return Err(error);
        }
    };
    if emu.cfg.is_aarch64() {
        let teb = thread.windows.teb;
        let regs = thread.regs_aarch64_mut();
        regs.pc = start;
        regs.sp = base + length;
        regs.x[0] = parameter;
        regs.x[ARM64_TEB_REGISTER] = teb;
        regs.x[30] = RETURN_THREAD as u64;
    } else {
        let regs = thread.regs_x86_mut();
        regs.rip = start;
        let word_size = memory::pointer_size(emu);
        if emu.cfg.is_x64() {
            regs.rsp = base + length - X64_SHADOW_SPACE - word_size;
            regs.rcx = parameter;
            emu.maps.write_qword(regs.rsp, RETURN_THREAD as u64);
        } else {
            regs.rsp = base + length - 2 * word_size;
            emu.maps.write_dword(regs.rsp, RETURN_THREAD);
            emu.maps.write_dword(regs.rsp + word_size, parameter as u32);
        }
    }
    if id_ptr != 0 && !emu.maps.write_dword(id_ptr, id as u32) {
        let _ = emu.maps.release_memory(base);
        let _ = emu.maps.release_memory(thread.windows.teb);
        return Err(ERROR_NOACCESS);
    }
    if let Err(error) = emu.initialize_thread_dll_tls(thread.windows.teb) {
        let _ = emu.maps.release_memory(base);
        let _ = emu.maps.release_memory(thread.windows.teb);
        return Err(error);
    }
    let handle = emu
        .handle_management
        .insert_thread_handle(id, THREAD_ALL_ACCESS, 0) as u64;
    thread.handle = handle;
    emu.threads.push(thread);
    Ok(handle)
}

pub(crate) fn create_thread(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let arguments = [
        call.arg(emu, 1)?,
        call.arg(emu, 2)?,
        call.arg(emu, 3)?,
        call.arg_u32(emu, 4)? as u64,
        call.arg(emu, 5)?,
    ];
    let result = create(emu, arguments);
    finish(emu, result, 0)
}

fn update_suspend_count(count: &mut u32, suspend: bool) -> Result<u64, u64> {
    let previous = *count;
    if suspend && previous >= MAXIMUM_SUSPEND_COUNT {
        return Err(ERROR_SIGNAL_REFUSED);
    }
    *count = if suspend {
        previous + 1
    } else {
        previous.saturating_sub(1)
    };
    Ok(previous as u64)
}

fn change_suspend_count(emu: &mut Emu, call: WindowsAbi, suspend: bool) -> ApiResult {
    let handle = call.arg(emu, 0)?;
    let result = if let Some((tid, access)) = emu.handle_management.thread_handle(handle)
        && let Some(child) = emu.handle_management.child_thread_mut(tid)
    {
        if access & (THREAD_SUSPEND_RESUME | GENERIC_ALL | MAXIMUM_ALLOWED) == 0 {
            Err(ERROR_ACCESS_DENIED)
        } else if child.exit_code.is_some() {
            Err(ERROR_INVALID_HANDLE)
        } else {
            update_suspend_count(&mut child.suspend_count, suspend)
        }
    } else if let Some(index) = thread_index(emu, handle) {
        let thread = &mut emu.threads[index];
        // Older snapshots and host callers can mark a thread suspended without a count.
        let count = &mut thread.windows.suspend_count;
        *count = (*count).max(u32::from(thread.suspended));
        let result = update_suspend_count(count, suspend);
        thread.suspended = *count != 0;
        result
    } else {
        Err(ERROR_INVALID_HANDLE)
    };
    finish(emu, result, u32::MAX as u64)
}

pub(crate) fn GetCurrentThreadId(emu: &mut Emu, _call: WindowsAbi) -> ApiResult {
    let id = emu.current_thread().id;
    log_api!(emu, "=> {}", id);
    Ok(ApiExit::Return(id))
}

pub(crate) fn GetThreadId(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let handle = call.arg(emu, 0)?;
    let result = emu
        .handle_management
        .child_for_handle(handle, true)
        .map(|child| child.tid as u64)
        .or_else(|| thread_index(emu, handle).map(|index| emu.threads[index].id))
        .ok_or(ERROR_INVALID_HANDLE);
    log_api!(emu, "handle=0x{:x} => {:?}", handle, result);
    finish(emu, result, 0)
}

pub(crate) fn OpenThread(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let access = call.arg_u32(emu, 0)?;
    let inherit = call.arg_u32(emu, 1)?;
    let id = call.arg_u32(emu, 2)? as u64;
    let result = if emu
        .threads
        .iter()
        .any(|thread| thread.id == id && thread.exit_value.is_none())
    {
        let attributes = if inherit != 0 { OBJ_INHERIT } else { 0 };
        Ok(emu
            .handle_management
            .insert_thread_handle(id, access, attributes) as u64)
    } else {
        Err(ERROR_INVALID_PARAMETER)
    };
    log_api!(
        emu,
        "id={} access=0x{:x} inherit={} => {:?}",
        id,
        access,
        inherit,
        result
    );
    finish(emu, result, 0)
}

fn context(emu: &mut Emu, set: bool, handle: u64, address: u64) -> Result<u64, u64> {
    let index = thread_index(emu, handle).ok_or(ERROR_INVALID_HANDLE)?;
    if emu.cfg.is_aarch64() {
        return Err(ERROR_NOT_SUPPORTED);
    }
    let (flags_offset, size, supported) = if emu.cfg.is_x64() {
        (
            Context64::FLAGS_OFFSET,
            Context64::INTEGER_CONTROL_SIZE,
            CONTEXT_CONTROL | CONTEXT_INTEGER,
        )
    } else {
        (
            Context32::FLAGS_OFFSET,
            Context32::INTEGER_CONTROL_SIZE,
            WOW64_CONTEXT_CONTROL | WOW64_CONTEXT_INTEGER | WOW64_CONTEXT_DEBUG_REGISTERS,
        )
    };
    if !emu
        .maps
        .can_access_range(address, size as usize, Permission::READ)
        || (!set && !emu.maps.validate_write_range(address, size))
    {
        return Err(ERROR_NOACCESS);
    }
    let flags = emu
        .maps
        .read_dword(address + flags_offset)
        .ok_or(ERROR_NOACCESS)?;
    if flags & !supported != 0 {
        return Err(ERROR_NOT_SUPPORTED);
    }
    let architecture = if emu.cfg.is_x64() {
        CONTEXT_AMD64
    } else {
        WOW64_CONTEXT_I386
    };
    if flags & architecture != architecture || flags == architecture {
        return Err(ERROR_INVALID_PARAMETER);
    }
    let thread = &mut emu.threads[index];
    let ArchThreadState::X86 {
        regs,
        flags: cpu_flags,
        ..
    } = &mut thread.arch
    else {
        return Err(ERROR_NOT_SUPPORTED);
    };
    let (control, eflags_offset) = if emu.cfg.is_x64() {
        let mut context = Context64::new(regs);
        if set {
            context.load_selected(address, &emu.maps, flags);
            context.sync(regs);
        } else {
            context.save_selected(address, &mut emu.maps, flags, cpu_flags.dump());
        }
        (CONTEXT_CONTROL, Context64::EFLAGS_OFFSET)
    } else {
        let mut context = Context32::new(regs);
        if set {
            context.load_selected(address, &emu.maps, flags);
            context.sync(regs);
        } else {
            context.save_selected(address, &mut emu.maps, flags, cpu_flags.dump());
        }
        (WOW64_CONTEXT_CONTROL, Context32::EFLAGS_OFFSET)
    };
    if set && flags & control == control {
        cpu_flags.load(emu.maps.read_dword(address + eflags_offset).unwrap_or(0));
        if index == emu.current_thread_id {
            emu.force_reload = true;
        }
    }
    Ok(1)
}

pub(crate) fn set_thread_context(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let handle = call.arg(emu, 0)?;
    let address = call.arg(emu, 1)?;
    let result = context(emu, true, handle, address);
    finish(emu, result, 0)
}

pub(crate) fn get_thread_context(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let handle = call.arg(emu, 0)?;
    let address = call.arg(emu, 1)?;
    let result = context(emu, false, handle, address);
    finish(emu, result, 0)
}

pub(crate) fn exit_thread(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let code = call.arg_u32(emu, 0)?;
    Ok(ApiExit::resume(
        Some(code as u64),
        Continuation::ExitThread(code),
    ))
}

pub(crate) fn finish_thread(emu: &mut Emu, code: u32) {
    if fls::detach_current(emu, "ExitThread") {
        terminate_thread(emu, emu.current_thread_id, code);
    }
}

fn terminate_thread(emu: &mut Emu, index: usize, code: u32) {
    let thread = &mut emu.threads[index];
    thread.exit_value = Some(u64::from(code));
    emu.user_timers.remove_thread(thread.id);
    if emu.guest_windows.user.input_blocked_by == Some(thread.id) {
        emu.guest_windows.user.input_blocked_by = None;
    }
    if (index == emu.current_thread_id && !emu.cfg.enable_threading)
        || emu.threads.iter().all(|thread| thread.exit_value.is_some())
    {
        emu.stop();
    }
}

pub(crate) fn nt_terminate_thread(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let handle = call.arg(emu, 0)?;
    let code = call.arg_u32(emu, 1)?;
    log_api!(emu, "handle=0x{:x} code={}", handle, code);
    let thread = if handle == 0 {
        Some(emu.current_thread_id)
    } else {
        thread_index(emu, handle)
    };
    let status = match thread {
        Some(i) => {
            terminate_thread(emu, i, code);
            STATUS_SUCCESS
        }
        None => STATUS_INVALID_HANDLE,
    };
    Ok(ApiExit::Return(status))
}

pub(crate) fn nt_get_context_thread(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [handle, out] = call.args(emu)?;
    log_api!(emu, "handle={handle:#x} context={out:#x}");
    let status = match context(emu, false, handle, out) {
        Ok(_) => STATUS_SUCCESS,
        Err(ERROR_INVALID_HANDLE) => STATUS_INVALID_HANDLE,
        Err(ERROR_NOACCESS) => STATUS_ACCESS_VIOLATION,
        Err(ERROR_NOT_SUPPORTED) => STATUS_NOT_SUPPORTED,
        Err(_) => STATUS_INVALID_PARAMETER,
    };
    Ok(ApiExit::Return(status))
}

pub(crate) fn terminate_process(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let code = call.arg_u32(emu, 0)?;
    log_api!(emu, "code={code}");
    Ok(ApiExit::resume(None, Continuation::ExitProcess(code)))
}

pub(crate) fn exit_with_code(emu: &mut Emu, code: u32) {
    if fls::detach_current(emu, "ExitProcess") {
        process::run_detached_children(emu);
        force_exit_process(emu, code);
    }
}

pub(crate) fn force_exit_process(emu: &mut Emu, code: u32) {
    for thread in &mut emu.threads {
        emu.user_timers.remove_thread(thread.id);
        if thread.exit_value.is_none() {
            thread.exit_value = Some(u64::from(code));
        }
    }
    emu.stop();
}

pub(crate) fn capture_context(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    if emu.cfg.is_aarch64() {
        return Ok(ApiExit::Unsupported);
    }
    let out = call.arg(emu, 0)?;
    let is64 = emu.cfg.is_x64();
    let (size, offset, flags) = if is64 {
        (
            Context64::INTEGER_CONTROL_SIZE,
            Context64::FLAGS_OFFSET,
            CONTEXT_CONTROL | CONTEXT_INTEGER,
        )
    } else {
        (
            Context32::INTEGER_CONTROL_SIZE,
            Context32::FLAGS_OFFSET,
            WOW64_CONTEXT_CONTROL | WOW64_CONTEXT_INTEGER,
        )
    };
    if out == 0 || !emu.maps.validate_write_range(out, size) {
        return Ok(ApiExit::bad_address(emu));
    }
    let mut regs = *emu.regs();
    // API gateways consume the return address before dispatch. On x86 the
    // caller also expects the single stdcall argument to have been removed.
    regs.rip = emu.gateway_return;
    if !is64 {
        regs.rsp = (regs.get_esp() as u32).wrapping_add(size_of::<u32>() as u32) as u64;
    }
    let eflags = emu.flags().dump();
    emu.maps.write_dword(out + offset, flags);
    if is64 {
        Context64::new(&regs).save_selected(out, &mut emu.maps, flags, eflags);
    } else {
        Context32::new(&regs).save_selected(out, &mut emu.maps, flags, eflags);
    }
    log_api!(emu, "context={out:#x}");
    Ok(ApiExit::Void)
}

fn tls_offsets(emu: &Emu) -> (u64, u64) {
    if emu.cfg.arch.is_64bits() {
        (TEB64::TLS_SLOTS_OFFSET, TEB64::TLS_EXPANSION_SLOTS_OFFSET)
    } else {
        (TEB::TLS_SLOTS_OFFSET, TEB::TLS_EXPANSION_SLOTS_OFFSET)
    }
}

fn clear_tls_cell(emu: &mut Emu, slot: usize) {
    if slot >= TLS_MAXIMUM_AVAILABLE {
        return;
    }
    let (slots, expansion) = tls_offsets(emu);
    let width = memory::pointer_size(emu);
    for thread_index in 0..emu.threads.len() {
        let thread = &mut emu.threads[thread_index];
        if thread.exit_value.is_some() {
            continue;
        }
        if width == 8 {
            if let Some(value) = thread.windows.tls64.get_mut(slot) {
                *value = 0;
            }
        } else if let Some(value) = thread.windows.tls32.get_mut(slot) {
            *value = 0;
        }
        let Some(teb) = emu.windows_thread_teb(thread_index) else {
            continue;
        };
        let address = if slot < TLS_MINIMUM_AVAILABLE {
            teb.checked_add(slots + slot as u64 * width)
        } else {
            teb.checked_add(expansion)
                .and_then(|field| memory::read_pointer(emu, field))
                .filter(|table| *table != 0)
                .and_then(|table| table.checked_add((slot - TLS_MINIMUM_AVAILABLE) as u64 * width))
        };
        if let Some(address) = address {
            memory::write_pointer(emu, address, 0);
        }
    }
}

pub(crate) fn set_thread_information(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [handle, class, buffer, length] = call.args(emu)?;
    log_api!(
        emu,
        "thread={handle:#x} class={} buffer={buffer:#x} length={}",
        class as u32,
        length as u32
    );
    if class as u32 != THREAD_ZERO_TLS_CELL {
        return Ok(ApiExit::Unsupported);
    }
    let status = zero_thread_tls_cell(emu, handle, buffer, length as u32);
    Ok(ApiExit::Return(status))
}

fn zero_thread_tls_cell(emu: &mut Emu, handle: u64, buffer: u64, length: u32) -> u64 {
    if length as usize != size_of::<u32>() {
        return STATUS_INFO_LENGTH_MISMATCH;
    }
    if !buffer.is_multiple_of(align_of::<u32>() as u64) {
        return STATUS_DATATYPE_MISALIGNMENT;
    }
    let Some(slot) = emu.maps.read_dword(buffer) else {
        return STATUS_ACCESS_VIOLATION;
    };
    let pseudo = if emu.cfg.arch.is_64bits() {
        NT_CURRENT_THREAD
    } else {
        NT_CURRENT_THREAD as u32 as u64
    };
    if handle != pseudo {
        let Some((id, access)) = emu.handle_management.thread_handle(handle) else {
            return if handles::type_name(emu, handle).is_some()
                || emu.handle_management.contains_handle(handle)
            {
                STATUS_OBJECT_TYPE_MISMATCH
            } else {
                STATUS_INVALID_HANDLE
            };
        };
        if access & (THREAD_SET_INFORMATION | GENERIC_WRITE | GENERIC_ALL | MAXIMUM_ALLOWED) == 0 {
            return STATUS_ACCESS_DENIED;
        }
        if id != emu.current_thread().id {
            return STATUS_INVALID_PARAMETER;
        }
    }
    clear_tls_cell(emu, slot as usize);
    STATUS_SUCCESS
}

fn available_tls_slot(emu: &Emu) -> Option<usize> {
    let slots = &emu.windows_tls_slots;
    // Prefer nonzero keys as in a process with loader-owned TLS. Slot zero is
    // still valid and remains available if all other slots are occupied.
    let index = slots
        .iter()
        .enumerate()
        .skip(1)
        .find_map(|(index, &used)| (!used).then_some(index))
        .unwrap_or(slots.len().max(1));
    if index < TLS_MAXIMUM_AVAILABLE {
        Some(index)
    } else {
        (!slots[0]).then_some(0)
    }
}

fn claim_tls_slot(emu: &mut Emu, index: usize) {
    if index >= emu.windows_tls_slots.len() {
        emu.windows_tls_slots.resize(index + 1, false);
    }
    emu.windows_tls_slots[index] = true;
}

fn allocate_tls(emu: &mut Emu, _call: WindowsAbi) -> ApiResult {
    let Some(index) = available_tls_slot(emu) else {
        emu.set_last_error(ERROR_NO_MORE_ITEMS);
        return Ok(ApiExit::Return(TLS_OUT_OF_INDEXES as u64));
    };
    claim_tls_slot(emu, index);
    log_api!(emu, "slot={index}");
    Ok(ApiExit::Return(index as u64))
}

pub(crate) fn allocate_native_tls(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let output = call.arg(emu, 0)?;
    let Some(index) = available_tls_slot(emu) else {
        return Ok(ApiExit::Return(STATUS_NO_MEMORY));
    };
    if !emu.maps.write_dword(output, index as u32) {
        emu.memory_exception(
            ExceptionType::BadAddressDereferencing,
            output,
            size_of::<u32>(),
            MemoryAccess::Write,
        );
        return Ok(ApiExit::after_exception(emu));
    }
    claim_tls_slot(emu, index);
    log_api!(emu, "output={output:#x} slot={index}");
    Ok(ApiExit::Return(STATUS_SUCCESS))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum TlsAction {
    Free,
    Get,
    GetWithoutLastError,
    Set,
}

pub(crate) fn tls_operation(
    emu: &mut Emu,
    call: WindowsAbi,
    action: TlsAction,
    native: bool,
) -> ApiResult {
    let is64 = emu.cfg.arch.is_64bits();
    let index = call.arg_u32(emu, 0)? as usize;
    let value = if action == TlsAction::Set {
        Some(call.arg(emu, 1)?)
    } else {
        None
    };
    let allocated = emu.windows_tls_slots.get(index) == Some(&true);
    let valid = if native && value.is_some() {
        index < TLS_MAXIMUM_AVAILABLE
    } else {
        allocated
    };
    let success = if native { STATUS_SUCCESS } else { 1 };
    let result = if native && !valid {
        STATUS_INVALID_PARAMETER
    } else if !valid {
        if action != TlsAction::GetWithoutLastError {
            emu.set_last_error(ERROR_INVALID_PARAMETER);
        }
        0
    } else if let Some(value) = value {
        if is64 {
            let slots = emu.tls64_mut();
            if slots.len() <= index {
                slots.resize(index + 1, 0);
            }
            slots[index] = value;
        } else {
            let slots = emu.tls32_mut();
            if slots.len() <= index {
                slots.resize(index + 1, 0);
            }
            slots[index] = value as u32;
        }
        success
    } else if action == TlsAction::Free {
        emu.windows_tls_slots[index] = false;
        clear_tls_cell(emu, index);
        success
    } else {
        if action != TlsAction::GetWithoutLastError {
            emu.set_last_error(ERROR_SUCCESS);
        }
        if is64 {
            emu.tls64().get(index).copied().unwrap_or(0)
        } else {
            emu.tls32().get(index).copied().map_or(0, u64::from)
        }
    };
    log_api!(emu, "slot={index} result={result:#x}");
    Ok(ApiExit::Return(result))
}

fn xstate_area(emu: &Emu, context: u64, feature: u32) -> Option<(u64, u64)> {
    let (flags, mask, size, fx) = if emu.cfg.arch.is_x64() {
        (
            Context64::FLAGS_OFFSET,
            CONTEXT_XSTATE,
            Context64::GUEST_SIZE,
            Context64::FXSAVE_OFFSET,
        )
    } else if emu.cfg.is_aarch64() {
        return None;
    } else {
        (
            Context32::FLAGS_OFFSET,
            WOW64_CONTEXT_XSTATE,
            Context32::GUEST_SIZE,
            Context32::INTEGER_CONTROL_SIZE,
        )
    };
    if emu.maps.read_dword(context.checked_add(flags)?)? & mask != mask {
        return None;
    }
    let extended = context.checked_add(size)?;
    let legacy = context.checked_add(fx)?;
    let (address, length) = match 1u64.checked_shl(feature)? {
        XSAVE_X87 => (legacy, XSAVE_XMM_OFFSET),
        XSAVE_SSE => (
            legacy.checked_add(XSAVE_XMM_OFFSET)?,
            16 * size_of::<u128>() as u64,
        ),
        XSAVE_AVX => {
            // CONTEXT_EX starts with All, Legacy and XState chunks. Offsets are relative to CONTEXT_EX.
            const CHUNK_SIZE: u64 = size_of::<[u32; 2]>() as u64;
            let chunk = extended.checked_add(2 * CHUNK_SIZE)?;
            let offset = emu.maps.read_dword(chunk)? as i32;
            let length = emu
                .maps
                .read_dword(chunk.checked_add(size_of::<u32>() as u64)?)?;
            if (offset as i64) < (3 * CHUNK_SIZE) as i64
                || (length as u64) < XSAVE_HEADER_BYTES + XSAVE_AVX_BYTES
            {
                return None;
            }
            (
                extended
                    .checked_add(offset as u64)?
                    .checked_add(XSAVE_HEADER_BYTES)?,
                XSAVE_AVX_BYTES,
            )
        }
        _ => return None,
    };
    emu.maps
        .can_access_range(address, length as usize, Permission::READ)
        .then_some((address, length))
}

pub(crate) fn locate_xstate_feature(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let context = call.arg(emu, 0)?;
    let feature = call.arg_u32(emu, 1)?;
    let output = call.arg(emu, 2)?;
    log_api!(
        emu,
        "context={context:#x} feature={feature} length={output:#x}"
    );
    let Some((address, length)) = xstate_area(emu, context, feature) else {
        return Ok(ApiExit::Return(0));
    };
    if output != 0 && !emu.maps.write_dword(output, length as u32) {
        return Ok(ApiExit::bad_address(emu));
    }
    Ok(ApiExit::Return(address))
}

pub(crate) fn current_peb(emu: &mut Emu, _call: WindowsAbi) -> ApiResult {
    let offset = if emu.cfg.arch.is_64bits() {
        TEB64::PROCESS_ENVIRONMENT_BLOCK_OFFSET
    } else {
        TEB::PROCESS_ENVIRONMENT_BLOCK_OFFSET
    };
    let Some(peb) = emu
        .windows_teb()
        .and_then(|teb| teb.checked_add(offset))
        .and_then(|field| memory::read_pointer(emu, field))
    else {
        return Ok(ApiExit::bad_address(emu));
    };
    log_api!(emu, "=> {peb:#x}");
    Ok(ApiExit::Return(peb))
}

pub(crate) fn add_vectored(emu: &mut Emu, call: WindowsAbi, kind: Vectored) -> ApiResult {
    let first = call.arg_u32(emu, 0)? != 0;
    let handler = call.arg(emu, 1)?;
    let handle = emu.register_vectored(first, handler, kind);
    log_api!(emu, "first={first} handler={handler:#x} handle={handle:#x}");
    Ok(ApiExit::Return(handle))
}

pub(crate) fn remove_vectored(emu: &mut Emu, call: WindowsAbi, kind: Vectored) -> ApiResult {
    let handle = call.arg(emu, 0)?;
    let removed = match kind {
        Vectored::Exception => emu.unregister_veh(handle),
        Vectored::Continue => emu.unregister_continue_handler(handle),
    };
    log_api!(emu, "handle={handle:#x} removed={removed}");
    Ok(ApiExit::Return(removed as u64))
}

pub(crate) fn OpenThreadToken(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [thread, access, open_as_self, output] = call.args(emu)?;
    log_api!(
        emu,
        "thread={thread:#x} access={access:#x} open_as_self={open_as_self} token_handle={output:#x}"
    );
    // Guest threads have no impersonation token.
    let error = if thread_index(emu, thread).is_none() {
        ERROR_INVALID_HANDLE
    } else {
        ERROR_NO_TOKEN
    };
    emu.set_last_error(error);
    Ok(ApiExit::Return(0))
}

pub(crate) fn create_remote(emu: &mut Emu, call: WindowsAbi, extended: bool) -> ApiResult {
    let process = call.arg(emu, 0)?;
    let attributes = call.arg(emu, 1)?;
    let size = call.arg(emu, 2)?;
    let start = call.arg(emu, 3)?;
    let parameter = call.arg(emu, 4)?;
    let flags = call.arg_u32(emu, 5)?;
    let (attribute_list, thread_id) = if extended {
        (call.arg(emu, 6)?, call.arg(emu, 7)?)
    } else {
        (0, call.arg(emu, 6)?)
    };
    log_api!(
        emu,
        "process={process:#x} stack_size={size} start={start:#x} parameter={parameter:#x} flags={flags:#x} thread_id={thread_id:#x}"
    );
    if attributes != 0 || attribute_list != 0 {
        return Ok(ApiExit::Unsupported);
    }
    let rights = PROCESS_CREATE_THREAD
        | PROCESS_QUERY_INFORMATION
        | PROCESS_VM_OPERATION
        | PROCESS_VM_WRITE
        | PROCESS_VM_READ;
    let result = match process::require_memory_access(emu, process, rights) {
        Ok(()) => create(emu, [size, start, parameter, u64::from(flags), thread_id]),
        Err(STATUS_INVALID_HANDLE) => Err(ERROR_INVALID_HANDLE),
        Err(_) => Err(ERROR_ACCESS_DENIED),
    };
    finish(emu, result, 0)
}

fn set_execution_state(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    const REQUIREMENTS: u32 = ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED | ES_AWAYMODE_REQUIRED;
    let flags = call.arg_u32(emu, 0)?;
    log_api!(emu, "flags={flags:#x}");
    if flags & !(ES_CONTINUOUS | REQUIREMENTS) != 0
        || flags & (ES_CONTINUOUS | ES_AWAYMODE_REQUIRED) == ES_AWAYMODE_REQUIRED
    {
        return finish(emu, Err(ERROR_INVALID_PARAMETER), 0);
    }
    let thread = &mut emu.current_thread_mut().windows;
    let previous = ES_CONTINUOUS | thread.execution_requirements;
    // One-shot idle timer resets leave the thread's persistent requests intact.
    if flags & ES_CONTINUOUS != 0 {
        thread.execution_requirements = flags & REQUIREMENTS;
    }
    Ok(ApiExit::Return(previous as u64))
}

windows_exports! {
    Kernel32, EXPORTS, {
        TlsAlloc => allocate_tls(),
        TlsFree => tls_operation(TlsAction::Free, false),
        TlsGetValue => tls_operation(TlsAction::Get, false),
        TlsGetValue2 => tls_operation(TlsAction::GetWithoutLastError, false),
        TlsSetValue => tls_operation(TlsAction::Set, false),
        AddVectoredExceptionHandler => add_vectored(Vectored::Exception),
        AddVectoredContinueHandler => add_vectored(Vectored::Continue),
        RemoveVectoredExceptionHandler => remove_vectored(Vectored::Exception),
        RemoveVectoredContinueHandler => remove_vectored(Vectored::Continue),
        CreateThread => create_thread() trace("attributes stack_size start parameter flags thread_id", true),
        ResumeThread => change_suspend_count(false) trace("thread", true),
        SuspendThread => change_suspend_count(true) trace("thread", true),
        OpenThread => OpenThread() trace("access inherit thread_id", true),
        GetThreadId => GetThreadId() trace("thread", true),
        GetCurrentThreadId => GetCurrentThreadId() trace("", true),
        InitOnceBeginInitialize => init_once_begin(),
        InitOnceComplete => init_once_complete(),
        SetThreadDescription => set_thread_description(),
        GetThreadDescription => get_thread_description(),
        SetThreadExecutionState => set_execution_state(),
        SetThreadStackGuarantee => set_stack_guarantee(),
        SetThreadContext => set_thread_context() trace("thread context", true),
        GetThreadContext => get_thread_context() trace("thread context", true),
        ExitProcess => terminate_process(),
        RtlExitUserProcess => terminate_process(),
        ExitThread => exit_thread() trace("exit_code", false),
    }
}

windows_exports! {
    KernelBase, CRT_TERMINATION, {
        exit => terminate_process(),
        _exit => terminate_process(),
    }
}

pub(crate) fn is_thread_a_fiber(emu: &mut Emu, _call: WindowsAbi) -> ApiResult {
    // All scheduled threads are ordinary threads until fiber conversion is modeled.
    log_api!(emu, "is_fiber=false");
    Ok(ApiExit::Return(0))
}
