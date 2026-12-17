//! Win32 access to the same completion queues as NtSetIoCompletion and NtRemoveIoCompletion.

use super::{EntryFormat, Output, Record, RemoveRequest, create_port, enqueue, verify};
use crate::api::abi::windows::{CallingConvention::Stdcall, WindowsAbi::WinApi};
use crate::emu::Emu;
use crate::emu::object_handle::NativeObject;
use crate::winapi::common::memory::{writable_pointer, write_pointer};
use crate::winapi::common::{guest_files, wait};
use crate::winapi::policy::{self, api_try};
use crate::windows::constants::errors::*;
use crate::windows::constants::process::*;

impl Output {
    pub(super) fn win32_result(&self, emu: &mut Emu, status: u64) -> u64 {
        let error = match status {
            STATUS_SUCCESS => return 1,
            WAIT_TIMEOUT | WAIT_IO_COMPLETION => {
                self.clear_output(emu);
                status
            }
            WAIT_ABANDONED_0 => {
                self.clear_output(emu);
                ERROR_ABANDONED_WAIT_0
            }
            STATUS_CANCELLED => ERROR_OPERATION_ABORTED,
            _ => guest_files::win32_error(status),
        };
        emu.set_last_error(error);
        0
    }

    fn clear_output(&self, emu: &mut Emu) {
        match *self {
            Self::Win32 { overlapped, .. } if writable_pointer(emu, overlapped) => {
                write_pointer(emu, overlapped, 0);
            }
            Self::Batch { count, .. }
                if emu
                    .maps
                    .validate_write_range(count, size_of::<u32>() as u64) =>
            {
                emu.maps.write_dword(count, 0);
            }
            _ => {}
        }
    }
}

fn create(emu: &mut Emu, library: &str, api: &str) {
    let call = WinApi(Stdcall);
    let [file, existing, key, concurrency] = api_try!(emu, call.args(emu));
    let invalid = if emu.cfg.arch.is_64bits() {
        INVALID_HANDLE_VALUE_64
    } else {
        INVALID_HANDLE_VALUE_32
    };
    log_red!(
        emu,
        "{library}!{api} file={file:#x} existing={existing:#x} key={key:#x} concurrency={}",
        concurrency as u32
    );
    if file != invalid {
        return policy::unsupported(emu, library, api, emu.pc());
    }
    let port = if existing == 0 {
        create_port(emu)
    } else {
        emu.set_last_error(ERROR_INVALID_PARAMETER);
        0
    };
    call.set_return(emu, port);
    call.cleanup_args(emu, 4);
}

fn post(emu: &mut Emu, library: &str, api: &str) {
    let call = WinApi(Stdcall);
    let port = api_try!(emu, call.arg(emu, 0));
    let bytes = api_try!(emu, call.arg_u32(emu, 1));
    let key = api_try!(emu, call.arg(emu, 2));
    let overlapped = api_try!(emu, call.arg(emu, 3));
    log_red!(
        emu,
        "{library}!{api} port={port:#x} bytes={bytes} key={key:#x} overlapped={overlapped:#x}"
    );
    let status = enqueue(
        emu,
        port,
        Record {
            key,
            context: overlapped,
            information: bytes as u64,
            status: STATUS_SUCCESS as u32,
            packet: None,
        },
    );
    if status != STATUS_SUCCESS {
        emu.set_last_error(guest_files::win32_error(status));
    }
    call.set_return(emu, (status == STATUS_SUCCESS) as u64);
    call.cleanup_args(emu, 4);
}

fn remove(emu: &mut Emu, library: &str, api: &str, extended: bool) {
    let call = WinApi(Stdcall);
    let (port, output, timeout, alertable) = if extended {
        let [port, entries, capacity, count, timeout, alertable] = api_try!(emu, call.args(emu));
        (
            port,
            Output::Batch {
                entries,
                capacity: capacity as u32,
                format: EntryFormat::Win32,
                count,
            },
            timeout as u32,
            alertable as u32 != 0,
        )
    } else {
        let [port, bytes, key, overlapped, timeout] = api_try!(emu, call.args(emu));
        (
            port,
            Output::Win32 {
                bytes,
                key,
                overlapped,
            },
            timeout as u32,
            false,
        )
    };
    log_red!(
        emu,
        "{library}!{api} port={port:#x} timeout={timeout} alertable={alertable}"
    );
    let status = if matches!(output, Output::Batch { capacity: 0, .. }) {
        Some(STATUS_INVALID_PARAMETER)
    } else if !output.valid(emu) {
        Some(STATUS_ACCESS_VIOLATION)
    } else if verify(emu, port, NativeObject::IoCompletion).is_err() {
        output.clear_output(emu);
        Some(STATUS_INVALID_HANDLE)
    } else {
        let timeout = (timeout != INFINITE).then_some(timeout as u64);
        let request = RemoveRequest { port, output };
        wait::remove_completion(emu, port, timeout, alertable, request)
    };
    if let Some(status) = status {
        let result = output.win32_result(emu, status);
        call.set_return(emu, result);
    }
    call.cleanup_args(emu, if extended { 6 } else { 5 });
}

pub(crate) fn dispatch(library: &str, api: &str, emu: &mut Emu) -> bool {
    match api {
        "CreateIoCompletionPort" => create(emu, library, api),
        "PostQueuedCompletionStatus" => post(emu, library, api),
        "GetQueuedCompletionStatus" => remove(emu, library, api, false),
        "GetQueuedCompletionStatusEx" => remove(emu, library, api, true),
        _ => return false,
    }
    true
}
