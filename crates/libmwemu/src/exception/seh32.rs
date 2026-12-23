//! Guest arguments and continuation state for x86 stack-chain SEH.

use crate::emu::Emu;
use crate::exception::handlers;
use crate::exception::types::ExceptionRecord;
use crate::maps::mem64::Permission;
use crate::windows::constants::errors::{
    STATUS_INVALID_DISPOSITION, STATUS_NONCONTINUABLE_EXCEPTION,
};
use crate::windows::constants::exceptions::*;

pub(crate) mod unwind;

const FRAME_SIZE: u64 = 0x1000;
const FRAME_MAGIC: u32 = u32::from_le_bytes(*b"SEH3");
const UNWIND_MAGIC: u32 = u32::from_le_bytes(*b"UNW3");
const PREVIOUS_CONTEXT: u64 = 4;
const ESTABLISHER_FRAME: u64 = 8;
const HANDLERS_VISITED: u64 = 12;
const HANDLER_GUARD: u64 = 24;
const HANDLER_RETURN: u64 = 28;
const GUEST_CALLS_HANDLER: u32 = 0;

const GUARD_COOKIE_OFFSET: u64 = 0xf04;
const CALLBACK_HANDLER_OFFSET: u64 = GUARD_COOKIE_OFFSET + size_of::<u32>() as u64;
const MAX_HANDLERS: u32 = 64;
const RECORD_OFFSET: u64 = 0x20;
const DISPATCHER_OFFSET: u64 = 0x80;
const NESTED_FRAME: u64 = DISPATCHER_OFFSET + size_of::<u32>() as u64;
const CONTEXT_OFFSET: u64 = 0x100;
const RETURN_COOKIE_OFFSET: u64 = 0xf00;

const REGISTRATION_HANDLER: u64 = 4;
const DISPATCHER_SECTION: &str = "ntdll.text";
const CALL_HANDLER: &[u8] = &[0x8b, 0x4d, 0x18, 0xff, 0xd1]; // mov ecx,[ebp+18h], call ecx

// The x86 dispatcher calls the handler and restores ESP and the previous
// exception registration from FS:[0]. Resolve the continuation in the guest
// image rather than treating an internal address as stable across builds.
enum Dispatch {
    Handler { return_pc: u32 },
    Guest { call_site: u32 },
}

fn dispatcher(emu: &Emu) -> Option<Dispatch> {
    const RESTORE_CHAIN: &[u8] = &[
        0x64, 0x8b, 0x25, 0, 0, 0, 0, // mov esp, fs:[0]
        0x64, 0x8f, 0x05, 0, 0, 0, 0, // pop fs:[0]
    ];
    let matches = emu
        .maps
        .search_bytes(RESTORE_CHAIN.to_vec(), DISPATCHER_SECTION);
    let [address] = matches.as_slice() else {
        return None;
    };
    let call = address.checked_sub(CALL_HANDLER.len() as u64)?;
    let text = emu.maps.get_map_by_name(DISPATCHER_SECTION)?;
    if call < text.get_base() {
        return None;
    }
    if text.read_code(call, CALL_HANDLER.len()).as_ref() == CALL_HANDLER {
        return Some(Dispatch::Handler {
            return_pc: *address as u32,
        });
    }
    // Guest software can replace the call site while the dispatcher is
    // running. Only enter guest code when both sides identify the same frame.
    const PUSH_ARGUMENTS: &[u8] = &[
        0xff, 0x75, 0x14, 0xff, 0x75, 0x10, 0xff, 0x75, 0x0c, 0xff, 0x75, 0x08,
    ];
    let prefix = call.checked_sub(PUSH_ARGUMENTS.len() as u64)?;
    if prefix < text.get_base()
        || text.read_code(prefix, PUSH_ARGUMENTS.len()).as_ref() != PUSH_ARGUMENTS
    {
        return None;
    }
    Some(Dispatch::Guest {
        call_site: call as u32,
    })
}

fn returns_to_dispatcher(emu: &Emu, address: u64) -> bool {
    if emu.maps.get_addr_name(address) != Some(DISPATCHER_SECTION) {
        return false;
    }
    let Some(Dispatch::Guest { call_site }) = dispatcher(emu) else {
        return false;
    };
    let start = call_site as u64;
    let end = start + CALL_HANDLER.len() as u64;
    address > start && address <= end
}

#[derive(Clone, Copy)]
struct Frame {
    base: u64,
}

impl Frame {
    fn active(emu: &Emu) -> Option<Self> {
        if emu.cfg.is_x64() {
            return None;
        }
        let base = emu.eh_ctx().checked_sub(CONTEXT_OFFSET)?;
        matches!(emu.maps.read_dword(base), Some(FRAME_MAGIC | UNWIND_MAGIC))
            .then_some(Self { base })
    }

    fn context(self) -> u64 {
        self.base + CONTEXT_OFFSET
    }

    fn record(self) -> u64 {
        self.base + RECORD_OFFSET
    }

    fn map_name(self) -> String {
        format!("seh32_{:x}", self.base)
    }

    fn allocate(emu: &mut Emu, record: &ExceptionRecord) -> Option<Self> {
        let base = emu.maps.alloc(FRAME_SIZE)?;
        if base.checked_add(FRAME_SIZE)? > u32::MAX as u64 {
            return None;
        }
        let frame = Self { base };
        emu.maps
            .create_map(&frame.map_name(), base, FRAME_SIZE, Permission::READ_WRITE)
            .ok()?;

        let previous = emu.eh_ctx();
        emu.maps.write_dword(base, FRAME_MAGIC);
        emu.maps
            .write_dword(base + PREVIOUS_CONTEXT, previous as u32);
        emu.maps.write_dword(base + HANDLERS_VISITED, 1);
        record.save(&mut emu.maps, frame.record(), false);
        handlers::save_context(emu, frame.context());
        emu.set_eh_ctx(frame.context());
        Some(frame)
    }

    fn push_arguments(self, emu: &mut Emu, establisher: u32, record: u64) -> Option<u64> {
        emu.maps
            .write_dword(self.base + ESTABLISHER_FRAME, establisher);
        emu.maps.write_dword(self.base + DISPATCHER_OFFSET, 0);
        let sp = emu.sp();
        let previous = emu.seh() as u32;
        let handler = emu
            .maps
            .read_dword(establisher as u64 + REGISTRATION_HANDLER)?;
        // A handler can return through a copy of the dispatcher's epilogue.
        // Its LEAVE and RET 14h must consume the dispatcher frame, not the
        // interrupted function's frame.
        let continuation = (self.base + RETURN_COOKIE_OFFSET) as u32;
        let outer = [
            handler,
            (self.base + DISPATCHER_OFFSET) as u32,
            self.context() as u32,
            establisher,
            record as u32,
            continuation,
            emu.regs().get_ebp() as u32,
        ];
        if !outer.into_iter().all(|value| emu.stack_push32(value)) {
            emu.set_sp(sp);
            return None;
        }
        let dispatcher_bp = emu.sp();
        let (entry, return_pc) = match dispatcher(emu) {
            Some(Dispatch::Handler { return_pc }) => (handler, Some(return_pc)),
            Some(Dispatch::Guest { call_site }) => (call_site, None),
            None => (handler, Some(continuation)),
        };
        emu.maps.write_dword(
            self.base + HANDLER_RETURN,
            return_pc.unwrap_or(GUEST_CALLS_HANDLER),
        );
        if !emu.stack_push32(establisher)
            || !emu.stack_push32((self.base + GUARD_COOKIE_OFFSET) as u32)
            || !emu.stack_push32(previous)
        {
            emu.set_sp(sp);
            return None;
        }
        let guard = emu.sp();
        let pushed = [
            (self.base + DISPATCHER_OFFSET) as u32,
            self.context() as u32,
            establisher,
            record as u32,
        ]
        .into_iter()
        .chain(return_pc)
        .all(|value| emu.stack_push32(value));
        if !pushed {
            emu.set_sp(sp);
            return None;
        }
        emu.maps
            .write_dword(self.base + HANDLER_GUARD, guard as u32);
        emu.set_seh(guard);

        // RtlpExecuteHandler clears the scratch state before calling the
        // routine. The faulting register values are in the saved CONTEXT.
        let regs = emu.regs_mut();
        regs.set_ebp(dispatcher_bp);
        regs.set_eax(0);
        regs.set_ebx(0);
        regs.set_esi(0);
        regs.set_edi(0);
        regs.set_ecx(handler as u64);
        regs.set_edx(self.base + GUARD_COOKIE_OFFSET);
        Some(entry as u64)
    }

    fn restore_context(self, emu: &mut Emu) {
        handlers::restore_context(emu, self.context());
    }

    fn release(self, emu: &mut Emu) {
        let previous = emu
            .maps
            .read_dword(self.base + PREVIOUS_CONTEXT)
            .unwrap_or(0);
        emu.set_eh_ctx(previous as u64);
        emu.maps.free(&self.map_name());
    }

    fn stop(self, emu: &mut Emu, reason: &str) {
        log::error!("x86 SEH: {}", reason);
        self.release(emu);
        emu.stop();
    }

    fn continue_search(self, emu: &mut Emu) {
        let frame = emu
            .maps
            .read_dword(self.base + ESTABLISHER_FRAME)
            .unwrap_or(0);
        let Some(next) = emu
            .maps
            .read_dword(frame as u64)
            .and_then(|head| self.next_registration(emu, head))
        else {
            self.stop(emu, "unreadable registration record");
            return;
        };
        if next == 0 || next == EXCEPTION_CHAIN_END {
            let record = ExceptionRecord::load(&emu.maps, self.record(), false);
            self.release(emu);
            if let Some(record) = record {
                emu.dispatch_unhandled_exception(&record);
            } else {
                log::error!("x86 SEH: invalid exception record");
                emu.stop();
            }
            return;
        }

        let visited = emu
            .maps
            .read_dword(self.base + HANDLERS_VISITED)
            .unwrap_or(MAX_HANDLERS);
        if visited >= MAX_HANDLERS {
            self.stop(emu, "registration chain limit exceeded");
            return;
        }
        let Some(handler) = emu.maps.read_dword(next as u64 + REGISTRATION_HANDLER) else {
            self.stop(emu, "unreadable handler pointer");
            return;
        };
        if !emu.maps.is_mapped(handler as u64) {
            self.stop(emu, "unmapped handler address");
            return;
        }
        emu.maps
            .write_dword(self.base + HANDLERS_VISITED, visited + 1);
        let Some(entry) = self.push_arguments(emu, next, self.record()) else {
            self.restore_context(emu);
            self.stop(emu, "cannot build handler stack");
            return;
        };
        emu.set_eip(entry, false);
    }

    fn set_nested_frame(self, emu: &mut Emu, boundary: u32) -> Option<()> {
        let flags_at = self.record() + ExceptionRecord::FLAGS_OFFSET;
        let flags = emu.maps.read_dword(flags_at)?;
        let updated = if boundary == 0 {
            flags & !EXCEPTION_NESTED_CALL
        } else {
            flags | EXCEPTION_NESTED_CALL
        };
        (emu.maps.write_dword(self.base + NESTED_FRAME, boundary)
            && emu.maps.write_dword(flags_at, updated))
        .then_some(())
    }

    fn next_registration(self, emu: &mut Emu, head: u32) -> Option<u32> {
        let (registration, boundary) = registration_after_guards(emu, head)?;
        if boundary != 0 {
            let outer = emu.maps.read_dword(self.base + NESTED_FRAME)?;
            self.set_nested_frame(emu, outer.max(boundary))?;
        }
        Some(registration)
    }

    fn invalid_disposition(self, emu: &mut Emu, code: u32) {
        let record = ExceptionRecord {
            code,
            flags: EXCEPTION_NONCONTINUABLE,
            address: emu.pc(),
            nested: self.record(),
            information: Vec::new(),
        };
        // A handler returning the same bad disposition on the resulting
        // exception must not allocate an unbounded chain of dispatcher frames.
        if emu.maps.read_dword(self.record()) == Some(code) {
            emu.stop_with_exception(&record);
            return;
        }
        emu.dispatch_vectored_exception(&record, 0);
    }

    fn finish(self, emu: &mut Emu) {
        if let Some(guard) = emu.maps.read_dword(self.base + HANDLER_GUARD)
            && emu.seh() == guard as u64
            && let Some(previous) = emu.maps.read_dword(guard as u64)
        {
            emu.set_seh(previous as u64);
        }
        if emu.maps.read_dword(self.base) == Some(UNWIND_MAGIC) {
            unwind::finish(self, emu);
            return;
        }
        let disposition = emu.regs().get_eax() as u32;
        self.restore_context(emu);
        let Some(current) = emu.maps.read_dword(self.base + ESTABLISHER_FRAME) else {
            return self.stop(emu, "unreadable establisher frame");
        };
        let mut boundary = emu.maps.read_dword(self.base + NESTED_FRAME).unwrap_or(0);
        if current == boundary && boundary != 0 {
            boundary = 0;
            if self.set_nested_frame(emu, 0).is_none() {
                return self.stop(emu, "unwritable exception flags");
            }
        }
        match disposition {
            value if value == ExceptionDisposition::ContinueExecution as u32 => {
                let flags = emu
                    .maps
                    .read_dword(self.record() + ExceptionRecord::FLAGS_OFFSET);
                if flags.is_some_and(|flags| flags & EXCEPTION_NONCONTINUABLE != 0) {
                    self.invalid_disposition(emu, STATUS_NONCONTINUABLE_EXCEPTION);
                } else if emu.continue_handlers.is_empty() {
                    self.release(emu);
                } else if let Some(record) = ExceptionRecord::load(&emu.maps, self.record(), false)
                {
                    self.release(emu);
                    handlers::continue_seh32(emu, &record);
                } else {
                    self.stop(emu, "invalid x86 exception record for continuation");
                }
            }
            value if value == ExceptionDisposition::ContinueSearch as u32 => {
                self.continue_search(emu)
            }
            value if value == ExceptionDisposition::NestedException as u32 => {
                let reported = emu
                    .maps
                    .read_dword(self.base + DISPATCHER_OFFSET)
                    .unwrap_or(0);
                if reported <= current || !emu.maps.is_mapped(reported as u64) {
                    return self.invalid_disposition(emu, STATUS_INVALID_DISPOSITION);
                }
                if self.set_nested_frame(emu, boundary.max(reported)).is_none() {
                    return self.stop(emu, "unwritable nested boundary");
                }
                self.continue_search(emu)
            }
            _ => self.invalid_disposition(emu, STATUS_INVALID_DISPOSITION),
        }
    }
}

/// Internal handler registrations link to the interrupted chain just like the NT dispatcher.
fn guard_owner(emu: &Emu, registration: u32) -> Option<Frame> {
    let callback = emu
        .maps
        .read_dword(registration as u64 + REGISTRATION_HANDLER)? as u64;
    let base = callback.checked_sub(GUARD_COOKIE_OFFSET)?;
    let owner = Frame { base };
    (matches!(emu.maps.read_dword(base), Some(FRAME_MAGIC | UNWIND_MAGIC))
        && emu.maps.read_dword(base + HANDLER_GUARD) == Some(registration))
    .then_some(owner)
}

fn registration_after_guards(emu: &Emu, mut head: u32) -> Option<(u32, u32)> {
    let mut boundary = 0;
    for _ in 0..MAX_HANDLERS {
        if head == 0 || head == EXCEPTION_CHAIN_END {
            return Some((head, boundary));
        }
        let Some(owner) = guard_owner(emu, head) else {
            return Some((head, boundary));
        };
        if emu.maps.read_dword(owner.base) == Some(FRAME_MAGIC) {
            boundary = boundary.max(emu.maps.read_dword(owner.base + ESTABLISHER_FRAME)?);
        }
        head = emu.maps.read_dword(head as u64)?;
    }
    None
}

pub(crate) fn guest_registration(emu: &Emu, head: u32) -> Option<u32> {
    registration_after_guards(emu, head).map(|(registration, _)| registration)
}

/// A host-initiated callback lacks the outer Windows caller's SEH registration.
/// An intercepted dispatcher must still run before the unhandled exception filter.
/// An unmodified dispatcher would simply continue search, so skip that round trip.
pub(crate) fn enter_callback_boundary(emu: &mut Emu, record: &ExceptionRecord) -> Option<u64> {
    if emu.host_call_return.is_none()
        || emu.eh_ctx() != 0
        || !emu.os.is_windows()
        || emu.kernel_driver_active()
        || !matches!(dispatcher(emu), Some(Dispatch::Guest { .. }))
    {
        return None;
    }

    // The guest can forward to the original handler. Its only disposition here
    // is ContinueSearch, which hands the exception to the unhandled filter.
    const CONTINUE_SEARCH: &[u8] = &[
        0xb8,
        ExceptionDisposition::ContinueSearch as u8,
        0,
        0,
        0,    // mov eax, ContinueSearch
        0xc3, // ret
    ];
    let frame = Frame::allocate(emu, record)?;
    let handler = frame.base + CALLBACK_HANDLER_OFFSET;
    if emu.maps.write_bytes(handler, CONTINUE_SEARCH)
        && emu.stack_push32(handler as u32)
        && emu.stack_push32(EXCEPTION_CHAIN_END)
        && let Some(entry) = frame.push_arguments(emu, emu.sp() as u32, frame.record())
    {
        return Some(entry);
    }
    frame.restore_context(emu);
    frame.release(emu);
    None
}

pub(crate) fn enter_record(emu: &mut Emu, record: &ExceptionRecord) -> Option<u64> {
    let Some((registration, boundary)) = registration_after_guards(emu, emu.seh() as u32) else {
        emu.stop();
        return None;
    };
    let Some(frame) = Frame::allocate(emu, record) else {
        log::error!("x86 SEH: cannot allocate exception records");
        emu.stop();
        return None;
    };
    if boundary != 0 && frame.set_nested_frame(emu, boundary).is_none() {
        frame.stop(emu, "unwritable nested boundary");
        return None;
    }
    let entry = frame.push_arguments(emu, registration, frame.record());
    if entry.is_none() {
        frame.restore_context(emu);
        frame.stop(emu, "cannot build handler stack");
    }
    entry
}

pub(crate) fn is_active(emu: &Emu) -> bool {
    Frame::active(emu).is_some()
}

pub(crate) fn handle_return(emu: &mut Emu, return_address: u64) -> bool {
    let Some(frame) = Frame::active(emu) else {
        return false;
    };
    let resume = emu.maps.read_dword(frame.base + HANDLER_RETURN);
    let handler_finished =
        resume.is_some_and(|pc| pc != GUEST_CALLS_HANDLER && pc as u64 == return_address);
    if handler_finished || return_address == frame.base + RETURN_COOKIE_OFFSET {
        frame.finish(emu);
        return true;
    }

    // A guest-issued CALL returns inside ntdll before the outer frame completes.
    if resume != Some(GUEST_CALLS_HANDLER) || !returns_to_dispatcher(emu, return_address) {
        return false;
    }
    emu.call_stack_mut().pop();
    emu.regs_mut().set_eip(return_address);
    emu.force_reload = true;
    true
}

pub(crate) fn exit(emu: &mut Emu) {
    if let Some(frame) = Frame::active(emu) {
        frame.finish(emu);
    }
}

pub(crate) fn active_record(emu: &Emu) -> Option<u64> {
    let frame = Frame::active(emu)?;
    if emu.maps.read_dword(frame.base) == Some(UNWIND_MAGIC) {
        unwind::record_pointer(frame, emu)
    } else {
        Some(frame.record())
    }
}
