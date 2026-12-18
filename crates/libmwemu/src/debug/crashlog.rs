//! Post-mortem state and address annotations for radare2.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufWriter, Write};
use std::path::Path;
use std::{fs, io};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};

use crate::arch::Arch;
use crate::emu::decoded_instruction::DecodedInstruction;
use crate::emu::{Emu, emu_context};
use crate::engine::aarch64::decode_instruction;
use crate::exception::types::{ExceptionRecord, MemoryAccess};
use crate::kernel::guard::Finding;
use crate::maps::mem64::Permission;
use crate::threading::context::ArchThreadState;
use crate::threading::scheduler::ThreadScheduler;
use crate::windows::constants::errors::STATUS_ACCESS_VIOLATION;

const RECENT_CALLS: usize = 32;

pub(crate) struct GuestException {
    record: ExceptionRecord,
    step: u64,
    thread: u64,
    unhandled: bool,
}

impl GuestException {
    pub(crate) fn capture(emu: &Emu, record: &ExceptionRecord, unhandled: bool) -> Self {
        Self {
            record: record.clone(),
            step: emu.pos,
            thread: emu.threads[emu.current_thread_id].id,
            unhandled,
        }
    }

    fn memory_access(&self) -> Option<(&'static str, u64)> {
        let [operation, address, ..] = self.record.information.as_slice() else {
            return None;
        };
        if self.record.code != STATUS_ACCESS_VIOLATION as u32 {
            return None;
        }
        let operation = match *operation {
            n if n == MemoryAccess::Read as u64 => "read",
            n if n == MemoryAccess::Write as u64 => "write",
            n if n == MemoryAccess::Execute as u64 => "execute",
            _ => return None,
        };
        Some((operation, *address))
    }
}

/// Reason to save a report when the execution entry point returned normally.
pub fn automatic_reason(emu: &Emu) -> Option<String> {
    if let Err(error) = emu.check_api_stop() {
        return Some(error.message);
    }
    if let Some(exception) = &emu.last_exception
        && exception.unhandled
        && emu.process_terminated
    {
        return Some(format!(
            "Unhandled guest exception {:#x} at {:#x}",
            exception.record.code, exception.record.address
        ));
    }
    if !emu.kernel_findings().is_empty() {
        return Some(format!(
            "{} memory-safety finding(s)",
            emu.kernel_findings().len()
        ));
    }
    None
}

// JSON numbers cannot represent all guest addresses in JavaScript consumers.
fn hex(value: u64) -> String {
    format!("{value:#x}")
}

fn flag_component(value: &str) -> String {
    value
        .chars()
        .take(64)
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .collect()
}

#[derive(Default)]
struct Annotations {
    flags: Vec<(String, u64, u64)>,
    comments: BTreeMap<u64, Vec<String>>,
}

impl Annotations {
    fn flag(&mut self, name: impl Into<String>, address: u64, size: u64) {
        // r2 reserves this value as the invalid offset.
        if address != u64::MAX {
            self.flags.push((name.into(), address, size.max(1)));
        }
    }

    fn comment(&mut self, address: u64, comment: String) {
        if address != u64::MAX {
            self.comments.entry(address).or_default().push(comment);
        }
    }

    fn write(self, mut out: impl Write) -> io::Result<()> {
        writeln!(out, "fs mwemu")?;
        // The explicit address form avoids seeking or evaluating the flag name.
        for (name, address, size) in self.flags {
            writeln!(out, "f {name} {size:#x} {address:#x}")?;
        }
        for (address, comments) in self.comments {
            let escaped: String = comments
                .join(" | ")
                .chars()
                .flat_map(char::escape_debug)
                .collect();
            writeln!(
                out,
                "CCu base64:{} @ {address:#x}",
                STANDARD.encode(escaped)
            )?;
        }
        writeln!(out, "fs *")
    }
}

fn registers(emu: &Emu) -> BTreeMap<String, String> {
    if emu.cfg.arch == Arch::Aarch64 {
        let regs = emu.regs_aarch64();
        let mut values: BTreeMap<_, _> = regs
            .x
            .iter()
            .enumerate()
            .map(|(index, &value)| (format!("x{index}"), hex(value)))
            .collect();
        values.extend([
            ("pc".into(), hex(regs.pc)),
            ("sp".into(), hex(regs.sp)),
            ("nzcv".into(), hex(regs.nzcv.as_u64())),
            ("tpidr_el0".into(), hex(regs.tpidr_el0)),
        ]);
        return values;
    }
    let names: &[&str] = if emu.cfg.arch == Arch::X86 {
        &[
            "eax", "ebx", "ecx", "edx", "esi", "edi", "ebp", "esp", "eip",
        ]
    } else {
        &[
            "rax", "rbx", "rcx", "rdx", "rsi", "rdi", "rbp", "rsp", "rip", "r8", "r9", "r10",
            "r11", "r12", "r13", "r14", "r15",
        ]
    };
    let mut values: BTreeMap<_, _> = names
        .iter()
        .map(|&name| (name.into(), hex(emu.regs().get_by_name(name))))
        .collect();
    values.insert("eflags".into(), hex(emu.flags_snapshot().dump().into()));
    values
}

fn memory_sample(emu: &Emu, start: u64, limit: usize) -> Value {
    let limit = (u64::MAX - start).min(limit as u64) as usize;
    let end = emu
        .maps
        .first_inaccessible_address(start, limit, Permission::READ)
        .unwrap_or(start + limit as u64);
    let bytes = emu.maps.try_read_bytes(start, (end - start) as usize);
    let bytes = bytes.as_deref().unwrap_or_default();
    json!({"address": hex(start), "hex_bytes": hex_bytes(bytes)})
}

fn hex_bytes(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn instruction_at(emu: &Emu, address: u64) -> Option<Value> {
    let map = emu.maps.get_mem_by_addr(address)?;
    let bytes = map.read_code(address, 15);
    let decoded = if emu.cfg.arch.is_aarch64() {
        DecodedInstruction::AArch64(decode_instruction(bytes.get(..4)?).ok()?)
    } else {
        let bits = if emu.cfg.arch.is_x64() { 64 } else { 32 };
        let instruction = iced_x86::Decoder::with_ip(bits, &bytes, address, 0).decode();
        if instruction.is_invalid() {
            return None;
        }
        DecodedInstruction::X86(instruction)
    };
    Some(json!({
        "pc": hex(address), "size": decoded.size(),
        "disassembly": emu_context::format_decoded(&decoded),
        "hex_bytes": hex_bytes(bytes.get(..decoded.size())?),
    }))
}

fn exception_json(exception: &GuestException, annotations: &mut Annotations) -> Value {
    let record = &exception.record;
    let access = exception.memory_access().map(|(operation, address)| {
        annotations.flag("mwemu.exception.address", address, 1);
        annotations.comment(address, format!("Guest exception {operation} address"));
        json!({"operation": operation, "address": hex(address)})
    });
    annotations.flag("mwemu.exception.pc", record.address, 1);
    annotations.comment(
        record.address,
        format!(
            "{}guest exception {:#x}, step {}, thread {}",
            if exception.unhandled {
                "Unhandled "
            } else {
                "Last "
            },
            record.code,
            exception.step,
            exception.thread
        ),
    );
    json!({
        "pc": hex(record.address), "code": hex(record.code.into()),
        "flags": hex(record.flags.into()), "step": exception.step,
        "thread": exception.thread, "unhandled": exception.unhandled,
        "access": access, "information": record.information.iter().copied().map(hex).collect::<Vec<_>>(),
    })
}

fn finding_json(finding: &Finding, index: usize, annotations: &mut Annotations) -> Value {
    let origin = &finding.origin;
    let name = format!("mwemu.finding.{}.{}", finding.kind.tag(), index + 1);
    annotations.flag(format!("{name}.pc"), finding.rip, 1);
    annotations.flag(format!("{name}.address"), finding.addr, finding.size.into());
    let report = finding.report();
    annotations.comment(finding.rip, report.trim().replace('\n', " "));
    let object = (origin.addr != 0).then(|| {
        annotations.flag(format!("{name}.object"), origin.addr, origin.req_size);
        annotations.flag(format!("{name}.alloc"), origin.alloc_rip, 1);
        annotations.comment(
            origin.alloc_rip,
            format!("{name} allocated {:#x} via {} (step {})", origin.addr, origin.alloc_api, origin.alloc_pos),
        );
        let free = (!origin.free_api.is_empty()).then(|| {
            annotations.flag(format!("{name}.free"), origin.free_rip, 1);
            annotations.comment(
                origin.free_rip,
                format!("{name} freed {:#x} via {} (step {})", origin.addr, origin.free_api, origin.free_pos),
            );
            json!({"pc": hex(origin.free_rip), "api": origin.free_api, "step": origin.free_pos})
        });
        json!({
            "address": hex(origin.addr), "requested_size": origin.req_size,
            "bucket_size": origin.size, "cache": origin.cache,
            "allocation": {"pc": hex(origin.alloc_rip), "api": origin.alloc_api, "step": origin.alloc_pos},
            "free": free,
        })
    });
    json!({
        "kind": finding.kind.tag(), "pc": hex(finding.rip), "address": hex(finding.addr),
        "size": finding.size, "step": finding.pos, "hits": finding.hits, "object": object,
        "report": report,
    })
}

fn maps_json(emu: &Emu, annotations: &mut Annotations) -> Vec<Value> {
    let mut maps = Vec::new();
    for &index in emu.maps.maps.values() {
        let mem = &emu.maps.mem_slab[index];
        let name = mem.get_name();
        for (address, size, permission) in mem.permission_runs(mem.get_base(), mem.size() as u64) {
            let (read, write, execute) = permission.to_flags();
            let rwx = format!(
                "{}{}{}",
                if read { 'r' } else { '-' },
                if write { 'w' } else { '-' },
                if execute { 'x' } else { '-' }
            );
            annotations.flag(
                format!("mwemu.map.{}.{address:x}", flag_component(name)),
                address,
                size,
            );
            annotations.comment(address, format!("{rwx} {name} ({size:#x} bytes)"));
            maps.push(
                json!({"name": name, "start": hex(address), "size": size, "permissions": rwx}),
            );
        }
    }
    maps
}

fn threads_json(emu: &Emu, annotations: &mut Annotations) -> Vec<Value> {
    emu.threads
        .iter()
        .enumerate()
        .map(|(index, thread)| {
            let (pc, sp) = match &thread.arch {
                ArchThreadState::AArch64 { regs, .. } => (regs.pc, regs.sp),
                ArchThreadState::X86 { regs, .. } => (regs.rip, regs.rsp),
            };
            let teb = (thread.windows.teb != 0).then(|| {
                annotations.flag(
                    format!("mwemu.thread.{}.teb", thread.id),
                    thread.windows.teb,
                    1,
                );
                hex(thread.windows.teb)
            });
            let status = ThreadScheduler::get_thread_status_string(emu, index);
            json!({"id": thread.id, "pc": hex(pc), "sp": hex(sp), "status": status,
               "selected": index == emu.current_thread_id, "teb": teb})
        })
        .collect()
}

fn calls_json(emu: &Emu, annotations: &mut Annotations) -> Vec<Value> {
    let mut edges = BTreeSet::new();
    let start = emu.api_call_log.len().saturating_sub(RECENT_CALLS);
    emu.api_call_log
        .iter()
        .skip(start)
        .map(|call| {
            if edges.insert((call.from, call.to, call.name.as_str())) {
                annotations.flag(
                    format!("mwemu.api.{}.{:x}", flag_component(&call.name), call.to),
                    call.to,
                    1,
                );
                annotations.comment(
                    call.from,
                    format!("Observed call to {} at {:#x}", call.name, call.to),
                );
            }
            json!({"step": call.pos, "from": hex(call.from), "to": hex(call.to), "name": call.name})
        })
        .collect()
}

fn capture(emu: &Emu, reason: &str) -> (Value, Annotations) {
    let pc = emu.pc();
    let sp = emu.sp();
    let image_base = if emu.base == 0 {
        emu.maps
            .get_map_by_name("code")
            .map_or(0, |map| map.get_base())
    } else {
        emu.base
    };
    let mut annotations = Annotations::default();
    annotations.flag("mwemu.stop.pc", pc, 1);
    annotations.flag("mwemu.stop.sp", sp, 1);
    // a live session has no stop reason worth a label, only its position
    let stop = if reason.is_empty() {
        format!("step {}", emu.pos)
    } else {
        format!("{reason} (step {})", emu.pos)
    };
    annotations.comment(pc, stop);
    if emu.maps.get_mem_by_addr(image_base).is_some() {
        annotations.flag("mwemu.image.base", image_base, 1);
    }
    if let Some(kernel) = &emu.kernel {
        let module = &kernel.module;
        if let Some(init) = module.init {
            annotations.flag("mwemu.module.init", init, 1);
        }
        if let Some(exit) = module.exit {
            annotations.flag("mwemu.module.exit", exit, 1);
        }
    }

    let exception = emu
        .last_exception
        .as_ref()
        .map(|e| exception_json(e, &mut annotations));
    let api_memory_fault = emu.unix_api.memory_fault.as_ref().map(|fault| {
        annotations.flag("mwemu.api.fault.pc", fault.call.pc, 1);
        annotations.flag("mwemu.api.fault.address", fault.error.address, fault.error.size);
        annotations.comment(fault.call.pc, format!("Unix API memory fault in {}!{}: {:?}",
            fault.call.library, fault.call.name, fault.error));
        json!({"pc": hex(fault.call.pc), "library": fault.call.library, "api": fault.call.name,
               "address": hex(fault.error.address), "size": fault.error.size, "access": fault.error.access})
    });
    let last_decoded = emu.last_decoded.as_ref().map(|decoded| {
        json!({
            "pc": hex(emu.last_decoded_addr), "size": decoded.size(),
            "disassembly": emu_context::format_decoded(decoded),
        })
    });
    let call_stack = if emu.cfg.arch.is_x86() {
        emu.call_stack()
            .iter()
            .rev()
            .take(32)
            .map(|&(from, to)| json!({"from": hex(from), "to": hex(to)}))
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    let findings: Vec<_> = emu
        .kernel_findings()
        .iter()
        .enumerate()
        .map(|(i, f)| finding_json(f, i, &mut annotations))
        .collect();
    let report = json!({
        "version": 1, "reason": reason,
        "guest": {"input": emu.filename, "arch": emu.cfg.arch.to_string(),
                  "os": emu.os.to_string(), "image_base": hex(image_base), "pid": emu.processes.pid},
        "stop": {"pc": hex(pc), "sp": hex(sp), "step": emu.pos, "tick": emu.tick,
                 "instructions": emu.instruction_count, "faults": emu.fault_count,
                 "process_terminated": emu.process_terminated},
        "registers": registers(emu), "last_decoded": last_decoded,
        "last_exception": exception, "api_memory_fault": api_memory_fault,
        "instruction_at_stop": instruction_at(emu, pc), "code_sample": memory_sample(emu, pc, 16),
        "stack_sample": memory_sample(emu, sp, 64),
        "maps": maps_json(emu, &mut annotations), "threads": threads_json(emu, &mut annotations),
        "call_stack": call_stack, "recent_api_calls": calls_json(emu, &mut annotations),
        "findings": findings,
    });
    (report, annotations)
}

pub(super) fn write_live_annotations(emu: &Emu, out: impl Write) -> io::Result<()> {
    let reason = automatic_reason(emu).unwrap_or_default();
    capture(emu, &reason).1.write(out)
}

/// Save the current guest state and an r2 script in a new directory.
pub fn write(emu: &Emu, directory: &Path, reason: &str, diagnostics: &[String]) -> io::Result<()> {
    let (mut report, mut annotations) = capture(emu, reason);
    report["recent_diagnostics"] = json!(diagnostics);
    if let Some(diagnostic) = diagnostics.last() {
        annotations.comment(emu.pc(), format!("Recent diagnostic: {diagnostic}"));
    }
    fs::create_dir(directory)?;
    let result = write_files(directory, report, annotations);
    if result.is_err() {
        let _ = fs::remove_dir(directory);
    }
    result
}

fn write_files(directory: &Path, report: Value, annotations: Annotations) -> io::Result<()> {
    let mut report_file = tempfile::NamedTempFile::new_in(directory)?;
    let mut script_file = tempfile::NamedTempFile::new_in(directory)?;
    {
        let mut json = BufWriter::new(report_file.as_file_mut());
        serde_json::to_writer_pretty(&mut json, &report)?;
        writeln!(json)?;
        json.flush()?;

        let mut script = BufWriter::new(script_file.as_file_mut());
        annotations.write(&mut script)?;
        script.flush()?;
    }
    let script_path = directory.join("annotations.r2");
    script_file.persist_noclobber(&script_path)?;
    if let Err(error) = report_file.persist_noclobber(directory.join("report.json")) {
        let _ = fs::remove_file(script_path);
        return Err(error.error);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{automatic_reason, capture, write};
    use crate::emu::ApiCallLogEntry;
    use crate::exception::types::ExceptionType;
    use crate::exception::types::MemoryAccess;
    use crate::kernel::{
        KernelOs,
        guard::{ChunkOrigin, FindingKind},
    };
    use crate::maps::mem64::Permission;
    use crate::{emu_aarch64, emu64};
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use serde_json::Value;
    use std::{fs, io};

    #[test]
    fn exports_finding_provenance_and_aggregates_comments() -> Result<(), Box<dyn std::error::Error>>
    {
        let mut emu = emu64();
        emu.kernel_init(KernelOs::Linux);
        emu.set_pc(0x1000);
        let map =
            emu.maps
                .create_map("name;\nq!", 0x1000, 0x100, Permission::READ_WRITE_EXECUTE)?;
        map.write_bytes(0x1000, &[0x90]);
        assert!(map.set_permission_range(0x1080, 0x80, Permission::READ));
        let address = 0xffff_ffff_c001_0020;
        let origin = ChunkOrigin {
            addr: address,
            size: 32,
            req_size: 17,
            cache: "test cache".into(),
            alloc_api: "kmalloc".into(),
            alloc_pos: 3,
            alloc_rip: 0x1010,
            free_api: "kfree".into(),
            free_pos: 4,
            free_rip: 0x1020,
        };
        for _ in 0..2 {
            emu.kernel_report(
                FindingKind::UseAfterFree,
                0x1000,
                address + 4,
                4,
                origin.clone(),
            );
        }
        emu.api_call_log.push_back(ApiCallLogEntry {
            pos: 5,
            from: 0x1000,
            to: 0x1030,
            name: "library!call".into(),
        });

        let root = tempfile::tempdir()?;
        let directory = root.path().join("Report");
        write(&emu, &directory, "Test stop", &["WARN fault detail".into()])?;
        let json: Value = serde_json::from_reader(fs::File::open(directory.join("report.json"))?)?;
        assert_eq!(json["stop"]["pc"], "0x1000");
        assert_eq!(json["instruction_at_stop"]["disassembly"], "nop");
        assert_eq!(
            json["findings"][0]["object"]["address"],
            "0xffffffffc0010020"
        );
        assert_eq!(json["findings"][0]["hits"], 2);
        assert_eq!(json["recent_diagnostics"][0], "WARN fault detail");
        assert!(json["maps"].as_array().is_some_and(|maps| {
            maps.iter()
                .any(|map| map["start"] == "0x1080" && map["permissions"] == "r--")
        }));

        let script = fs::read_to_string(directory.join("annotations.r2"))?;
        assert!(
            script.contains("f mwemu.finding.use_after_free_read.1.object 0x11 0xffffffffc0010020")
        );
        assert!(script.contains("f mwemu.finding.use_after_free_read.1.alloc 0x1 0x1010"));
        assert!(script.contains("f mwemu.finding.use_after_free_read.1.free 0x1 0x1020"));
        assert!(script.contains("f mwemu.api.library_call.1030 0x1 0x1030"));
        assert!(!script.contains("q!"));
        let comments: Vec<_> = script
            .lines()
            .filter_map(|line| line.strip_prefix("CCu base64:")?.strip_suffix(" @ 0x1000"))
            .collect();
        assert_eq!(comments.len(), 1);
        let comment = String::from_utf8(STANDARD.decode(comments[0])?)?;
        assert!(comment.contains("Test stop") && comment.contains("seen 2 times"));
        assert!(comment.contains("Observed call to library!call"));
        assert!(comment.contains("WARN fault detail"));
        assert!(!comment.contains('\n'));

        let err = write(&emu, &directory, "Later stop", &[])
            .err()
            .map(|e| e.kind());
        assert_eq!(err, Some(io::ErrorKind::AlreadyExists));
        assert_eq!(
            fs::read_to_string(directory.join("annotations.r2"))?,
            script
        );
        Ok(())
    }

    #[test]
    fn captures_an_unhandled_aarch64_memory_exception() {
        let mut emu = emu_aarch64();
        emu.set_pc(0x3000);
        emu.set_sp(0x4000);
        emu.regs_aarch64_mut().x[30] = 0x5000;
        assert!(automatic_reason(&emu).is_none());
        emu.access_violation(ExceptionType::QWordDereferencing, 0, MemoryAccess::Read);

        assert!(automatic_reason(&emu).is_some());
        let (json, _) = capture(&emu, "Guest fault");
        assert_eq!(json["registers"]["x30"], "0x5000");
        assert_eq!(json["last_exception"]["pc"], "0x3000");
        assert_eq!(json["last_exception"]["access"]["address"], "0x0");
        assert_eq!(json["last_exception"]["access"]["operation"], "read");
        assert_eq!(json["stack_sample"]["hex_bytes"], "");
    }
}
