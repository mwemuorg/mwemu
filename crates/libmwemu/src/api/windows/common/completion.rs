//! Native I/O completion queues and one-shot wait packet associations.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use serde::{Deserialize, Serialize};

use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::api::dispatch_api;
use crate::emu::Emu;
use crate::emu::object_handle::NativeObject;
use crate::winapi::common::nt_api::NtApi;
use crate::winapi::common::{memory, wait};
use crate::windows::constants::errors::*;
use crate::windows::constants::process::{
    JOB_OBJECT_MSG_ACTIVE_PROCESS_ZERO, JOB_OBJECT_MSG_EXIT_PROCESS, JOB_OBJECT_MSG_NEW_PROCESS,
};

pub(crate) mod win32;

#[derive(Clone, Copy, Serialize, Deserialize)]
struct Record {
    key: u64,
    context: u64,
    status: u32,
    information: u64,
    packet: Option<u64>,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
struct Association {
    port: u64,
    target: u64,
    record: Record,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub(crate) struct Job {
    pub(super) members: BTreeSet<u32>,
    pub(super) port: Option<(u64, u64)>,
    pub(super) kill_on_close: bool,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub(crate) struct CompletionState {
    pub(crate) jobs: BTreeMap<u64, Job>,
    queues: BTreeMap<u64, VecDeque<Record>>,
    pending: BTreeMap<u64, Association>,
}

impl CompletionState {
    fn notify(&mut self, job: u64, message: u32, pid: u32) {
        if let Some((port, key)) = self.jobs[&job].port
            && let Some(queue) = self.queues.get_mut(&port)
        {
            queue.push_back(Record {
                key,
                context: pid as u64,
                information: message as u64,
                status: STATUS_SUCCESS as u32,
                packet: None,
            });
        }
    }

    pub(super) fn child_added(&mut self, job: u64, pid: u32) {
        self.notify(job, JOB_OBJECT_MSG_NEW_PROCESS, pid);
    }

    pub(crate) fn child_exited(&mut self, pid: u32) {
        if let Some((id, last)) = self.jobs.iter_mut().find_map(|(&id, job)| {
            job.members
                .remove(&pid)
                .then_some((id, job.members.is_empty()))
        }) {
            self.notify(id, JOB_OBJECT_MSG_EXIT_PROCESS, pid);
            if last {
                self.notify(id, JOB_OBJECT_MSG_ACTIVE_PROCESS_ZERO, 0);
            }
        }
    }

    pub(super) fn members(&self, port: u64) -> impl Iterator<Item = u32> + '_ {
        self.jobs
            .values()
            .filter(move |job| job.port.is_some_and(|(handle, _)| handle == port))
            .flat_map(|job| job.members.iter().copied())
    }

    pub(crate) fn references(&self, id: u64) -> bool {
        self.pending.values().any(|entry| entry.target == id)
    }

    fn queued(&self, packet: u64) -> bool {
        self.queues
            .values()
            .flatten()
            .any(|record| record.packet == Some(packet))
    }

    pub(crate) fn close(&mut self, handle: u64) -> Vec<u64> {
        if self.queues.remove(&handle).is_some() {
            for job in self.jobs.values_mut() {
                if job.port.is_some_and(|(port, _)| port == handle) {
                    job.port = None;
                }
            }
        }
        // Detach records already delivered to a port from the reusable handle value.
        for record in self.queues.values_mut().flatten() {
            if record.packet == Some(handle) {
                record.packet = None;
            }
        }
        let mut released = Vec::new();
        self.pending.retain(|&packet, entry| {
            if packet == handle || entry.port == handle {
                released.push(entry.target);
                return false;
            }
            true
        });
        released
    }
}

pub(super) fn ready(emu: &Emu, port: u64) -> bool {
    emu.handle_management
        .completions
        .queues
        .get(&port)
        .is_some_and(|queue| !queue.is_empty())
}

pub(super) fn next_deadline(emu: &Emu) -> Option<u64> {
    emu.handle_management
        .completions
        .pending
        .values()
        .filter_map(|entry| wait::deadline(emu, entry.target))
        .min()
}

pub(super) fn poll(emu: &mut Emu) {
    if emu.handle_management.completions.pending.is_empty() {
        return;
    }
    let packets: Vec<_> = emu
        .handle_management
        .completions
        .pending
        .keys()
        .copied()
        .collect();
    for packet in packets {
        let Some(entry) = emu.handle_management.completions.pending.remove(&packet) else {
            continue;
        };
        let signal = wait::take_signal(emu, entry.target);
        let state = &mut emu.handle_management.completions;
        match signal {
            Ok(true) => {
                if let Some(queue) = state.queues.get_mut(&entry.port) {
                    queue.push_back(entry.record);
                }
            }
            Ok(false) => {
                state.pending.insert(packet, entry);
                continue;
            }
            Err(_) => {}
        }
        emu.handle_management
            .release_unreferenced_waitable(entry.target);
    }
}

fn verify(emu: &Emu, handle: u64, expected: NativeObject) -> Result<(), u64> {
    match emu.handle_management.native_object(handle) {
        Some(object) if object == expected => Ok(()),
        Some(_) => Err(STATUS_OBJECT_TYPE_MISMATCH),
        None => Err(STATUS_INVALID_HANDLE),
    }
}

fn create_port(emu: &mut Emu) -> u64 {
    let port = emu
        .handle_management
        .insert_native_object(NativeObject::IoCompletion);
    emu.handle_management
        .completions
        .queues
        .entry(port)
        .or_default();
    port
}

fn enqueue(emu: &mut Emu, port: u64, record: Record) -> u64 {
    let Some(queue) = emu.handle_management.completions.queues.get_mut(&port) else {
        return STATUS_INVALID_HANDLE;
    };
    queue.push_back(record);
    STATUS_SUCCESS
}

fn create(emu: &mut Emu, call: WindowsAbi, port: bool) -> ApiResult {
    let output = call.arg(emu, 0)?;
    let attributes = call.arg(emu, 2)?;
    if attributes != 0 {
        return Ok(ApiExit::Unsupported);
    }
    let status = if memory::writable_pointer(emu, output) {
        let handle = if port {
            create_port(emu)
        } else {
            emu.handle_management
                .insert_native_object(NativeObject::WaitCompletionPacket)
        };
        memory::write_pointer(emu, output, handle);
        STATUS_SUCCESS
    } else {
        STATUS_ACCESS_VIOLATION
    };
    log_api!(emu, "output={output:#x} => {status:#x}");
    Ok(ApiExit::Return(status))
}

fn associate(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [
        packet,
        port,
        target,
        key,
        context,
        status,
        information,
        signaled,
    ] = call.args(emu)?;
    let result = (|| {
        verify(emu, packet, NativeObject::WaitCompletionPacket)?;
        verify(emu, port, NativeObject::IoCompletion)?;
        if signaled != 0 && !emu.maps.validate_write_range(signaled, 1) {
            return Err(STATUS_ACCESS_VIOLATION);
        }
        let state = &emu.handle_management.completions;
        if state.pending.contains_key(&packet) || state.queued(packet) {
            return Err(STATUS_INVALID_PARAMETER_1);
        }
        let id = emu
            .handle_management
            .waitable_id(target)
            .ok_or(STATUS_INVALID_HANDLE)?;
        let ready = wait::take_signal(emu, id)?;
        let record = Record {
            key,
            context,
            status: status as u32,
            information,
            packet: Some(packet),
        };
        let state = &mut emu.handle_management.completions;
        if ready {
            state
                .queues
                .get_mut(&port)
                .ok_or(STATUS_INVALID_HANDLE)?
                .push_back(record);
        } else {
            state.pending.insert(
                packet,
                Association {
                    port,
                    target: id,
                    record,
                },
            );
        }
        if signaled != 0 {
            emu.maps.write_byte(signaled, ready as u8);
        }
        Ok(STATUS_SUCCESS)
    })()
    .unwrap_or_else(|status| status);
    log_api!(
        emu,
        "packet={packet:#x} port={port:#x} target={target:#x} => {result:#x}"
    );
    Ok(ApiExit::Return(result))
}

fn cancel(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let packet = call.arg(emu, 0)?;
    let remove = call.arg_u8(emu, 1)? != 0;
    let status = if let Err(status) = verify(emu, packet, NativeObject::WaitCompletionPacket) {
        status
    } else if let Some(entry) = emu.handle_management.completions.pending.remove(&packet) {
        emu.handle_management
            .release_unreferenced_waitable(entry.target);
        STATUS_SUCCESS
    } else {
        let state = &mut emu.handle_management.completions;
        if !state.queued(packet) {
            STATUS_CANCELLED
        } else if remove {
            for queue in state.queues.values_mut() {
                queue.retain(|record| record.packet != Some(packet));
            }
            STATUS_SUCCESS
        } else {
            STATUS_PENDING
        }
    };
    log_api!(emu, "packet={packet:#x} remove={remove} => {status:#x}");
    Ok(ApiExit::Return(status))
}

fn post(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [port, key, context, status, information] = call.args(emu)?;
    let result = enqueue(
        emu,
        port,
        Record {
            key,
            context,
            status: status as u32,
            information,
            packet: None,
        },
    );
    log_api!(
        emu,
        "port={port:#x} key={key:#x} context={context:#x} => {result:#x}"
    );
    Ok(ApiExit::Return(result))
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct RemoveRequest {
    port: u64,
    output: Output,
}

impl RemoveRequest {
    pub(crate) fn result(&self, emu: &mut Emu, status: u64) -> u64 {
        match self.output {
            Output::Win32 { .. }
            | Output::Batch {
                format: EntryFormat::Win32,
                ..
            } => self.output.win32_result(emu, status),
            _ => status,
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
enum EntryFormat {
    Nt,
    Win32,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
enum Output {
    Nt {
        key: u64,
        context: u64,
        iosb: u64,
    },
    Win32 {
        bytes: u64,
        key: u64,
        overlapped: u64,
    },
    Batch {
        entries: u64,
        capacity: u32,
        count: u64,
        format: EntryFormat,
    },
}

const ENTRY_WORDS: u64 = 4;
const STATUS_WORDS: u64 = 2;

impl Output {
    fn valid(&self, emu: &Emu) -> bool {
        let word = memory::pointer_size(emu);
        let dword = size_of::<u32>() as u64;
        match *self {
            Self::Nt { key, context, iosb } => {
                memory::writable_pointer(emu, key)
                    && memory::writable_pointer(emu, context)
                    && emu.maps.validate_write_range(iosb, STATUS_WORDS * word)
            }
            Self::Win32 {
                bytes,
                key,
                overlapped,
            } => {
                emu.maps.validate_write_range(bytes, dword)
                    && memory::writable_pointer(emu, key)
                    && memory::writable_pointer(emu, overlapped)
            }
            Self::Batch {
                entries,
                capacity,
                count,
                ..
            } => {
                capacity != 0
                    && emu.maps.validate_write_range(count, dword)
                    && emu
                        .maps
                        .validate_write_range(entries, capacity as u64 * ENTRY_WORDS * word)
            }
        }
    }

    fn write_record(&self, emu: &mut Emu, index: usize, record: Record) -> bool {
        let word = memory::pointer_size(emu);
        let (key, context, iosb, format) = match *self {
            Self::Nt { key, context, iosb } => (key, context, iosb, EntryFormat::Nt),
            Self::Win32 {
                bytes,
                key,
                overlapped,
            } => {
                return emu.maps.write_dword(bytes, record.information as u32)
                    && memory::write_pointer(emu, key, record.key)
                    && memory::write_pointer(emu, overlapped, record.context);
            }
            Self::Batch {
                entries, format, ..
            } => {
                let base = entries + index as u64 * ENTRY_WORDS * word;
                (base, base + word, base + 2 * word, format)
            }
        };
        memory::write_pointer(emu, key, record.key)
            && memory::write_pointer(emu, context, record.context)
            && memory::write_pointer(emu, iosb, record.status as u64)
            && match format {
                EntryFormat::Nt => memory::write_pointer(emu, iosb + word, record.information),
                // OVERLAPPED_ENTRY ends with a DWORD, including on x64.
                EntryFormat::Win32 => emu.maps.write_dword(iosb + word, record.information as u32),
            }
    }
}

pub(super) fn finish_remove(emu: &mut Emu, request: &RemoveRequest) -> u64 {
    // Another guest thread can unmap the caller's buffers while it sleeps.
    let output = request.output;
    if !output.valid(emu) {
        return STATUS_ACCESS_VIOLATION;
    }
    let Some(queue) = emu.handle_management.completions.queues.get(&request.port) else {
        return STATUS_INVALID_HANDLE;
    };
    if queue.is_empty() {
        return STATUS_TIMEOUT;
    }
    let removed = match output {
        Output::Batch { capacity, .. } => queue.len().min(capacity as usize),
        _ => 1,
    };
    let mut status = STATUS_SUCCESS;
    // Keep ownership of the records until all guest writes have succeeded.
    for index in 0..removed {
        let Some(&record) = emu
            .handle_management
            .completions
            .queues
            .get(&request.port)
            .and_then(|queue| queue.get(index))
        else {
            return STATUS_INVALID_HANDLE;
        };
        if !output.write_record(emu, index, record) {
            return STATUS_ACCESS_VIOLATION;
        }
        // A failed operation still supplies the key and OVERLAPPED pointer.
        if matches!(output, Output::Win32 { .. }) && (record.status as i32) < 0 {
            status = record.status as u64;
        }
    }
    if let Output::Batch { count, .. } = output
        && !emu.maps.write_dword(count, removed as u32)
    {
        return STATUS_ACCESS_VIOLATION;
    }
    let Some(queue) = emu
        .handle_management
        .completions
        .queues
        .get_mut(&request.port)
    else {
        return STATUS_INVALID_HANDLE;
    };
    queue.drain(..removed);
    status
}

fn remove(emu: &mut Emu, call: WindowsAbi, extended: bool) -> ApiResult {
    let (port, output, timeout, alertable) = if extended {
        let [port, entries, capacity, count, timeout, alertable] = call.args(emu)?;
        (
            port,
            Output::Batch {
                entries,
                capacity: capacity as u32,
                count,
                format: EntryFormat::Nt,
            },
            timeout,
            alertable as u8 != 0,
        )
    } else {
        let [port, key, context, iosb, timeout] = call.args(emu)?;
        (port, Output::Nt { key, context, iosb }, timeout, false)
    };
    log_api!(
        emu,
        "port={port:#x} timeout={timeout:#x} alertable={alertable}"
    );
    let result = if matches!(output, Output::Batch { capacity: 0, .. }) {
        Some(STATUS_INVALID_PARAMETER)
    } else if let Err(status) = verify(emu, port, NativeObject::IoCompletion) {
        Some(status)
    } else if !output.valid(emu) {
        Some(STATUS_ACCESS_VIOLATION)
    } else {
        let interval = if timeout == 0 {
            Ok(None)
        } else {
            emu.maps
                .read_qword(timeout)
                .map(|v| Some(wait::timeout_ms(emu, v as i64)))
                .ok_or(STATUS_ACCESS_VIOLATION)
        };
        match interval {
            Ok(ms) => {
                poll(emu);
                wait::remove_completion(emu, port, ms, alertable, RemoveRequest { port, output })
            }
            Err(status) => Some(status),
        }
    };
    if result == Some(STATUS_NOT_IMPLEMENTED) {
        return Ok(ApiExit::Unsupported);
    }
    if let Some(status) = result {
        return Ok(ApiExit::Return(status));
    }
    Ok(ApiExit::Void)
}

pub(super) fn dispatch(emu: &mut Emu, service: NtApi, call: WindowsAbi) -> bool {
    match service {
        NtApi::NtCreateIoCompletion => {
            dispatch_api!(emu, NtApi::NtCreateIoCompletion.layout(call) => create(true))
        }
        NtApi::NtCreateWaitCompletionPacket => {
            dispatch_api!(emu, NtApi::NtCreateWaitCompletionPacket.layout(call) => create(false))
        }
        NtApi::NtAssociateWaitCompletionPacket => {
            dispatch_api!(emu, NtApi::NtAssociateWaitCompletionPacket.layout(call) => associate())
        }
        NtApi::NtCancelWaitCompletionPacket => {
            dispatch_api!(emu, NtApi::NtCancelWaitCompletionPacket.layout(call) => cancel())
        }
        NtApi::NtSetIoCompletion => {
            dispatch_api!(emu, NtApi::NtSetIoCompletion.layout(call) => post())
        }
        NtApi::NtRemoveIoCompletion => {
            dispatch_api!(emu, NtApi::NtRemoveIoCompletion.layout(call) => remove(false))
        }
        NtApi::NtRemoveIoCompletionEx => {
            dispatch_api!(emu, NtApi::NtRemoveIoCompletionEx.layout(call) => remove(true))
        }
        _ => return false,
    }
    true
}
