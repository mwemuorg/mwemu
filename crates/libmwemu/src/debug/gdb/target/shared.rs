use crate::emu::Emu;
use crate::maps::Maps;
use crate::maps::mem64::Permission;
use crate::threading::context::ArchThreadState;
use crate::threading::scheduler::ThreadScheduler;
use gdbstub::target::TargetError;
use gdbstub::target::ext::monitor_cmd::ConsoleOutput;

use super::MwemuGdbError;

pub(super) fn read_memory(
    maps: &Maps,
    address: u64,
    data: &mut [u8],
) -> Result<usize, TargetError<MwemuGdbError>> {
    address
        .checked_add(data.len() as u64)
        .ok_or(TargetError::NonFatal)?;
    let readable_len = match maps.first_inaccessible_address(address, data.len(), Permission::READ)
    {
        Some(boundary) if boundary == address => return Err(TargetError::NonFatal),
        Some(boundary) => (boundary - address) as usize,
        None => data.len(),
    };
    let bytes = maps
        .try_read_bytes(address, readable_len)
        .ok_or(TargetError::NonFatal)?;
    data[..readable_len].copy_from_slice(&bytes);
    Ok(readable_len)
}

pub(super) fn write_memory(
    maps: &mut Maps,
    address: u64,
    data: &[u8],
) -> Result<(), TargetError<MwemuGdbError>> {
    if maps.write_bytes(address, data) {
        Ok(())
    } else {
        Err(TargetError::NonFatal)
    }
}

pub(crate) fn copy_range(source: &[u8], offset: u64, length: usize, buf: &mut [u8]) -> usize {
    let Ok(offset) = usize::try_from(offset) else {
        return 0;
    };

    if offset >= source.len() {
        return 0;
    }

    let remaining = &source[offset..];
    let to_copy = remaining.len().min(length).min(buf.len());
    buf[..to_copy].copy_from_slice(&remaining[..to_copy]);
    to_copy
}

pub(crate) fn generate_library_list_xml(maps: &Maps) -> String {
    let mut xml = String::from(
        r#"<library-list>
"#,
    );

    for (_, mem) in maps.mem_slab.iter() {
        let name = mem.get_name();
        if name.ends_with(".pe") || name.ends_with(".dll") || name.ends_with(".exe") {
            let base = mem.get_base();
            xml.push_str(&format!(
                r#"  <library name="{}">
    <segment address="0x{:x}"/>
  </library>
"#,
                escape_xml(name),
                base + 0x1000
            ));
        }
    }

    xml.push_str("</library-list>\n");
    xml
}

pub(super) fn generate_memory_map_xml(maps: &Maps) -> String {
    let mut xml = String::from("<memory-map>\n");
    for (_, mem) in maps.mem_slab.iter() {
        if mem.size() == 0 || !mem.can_read() {
            continue;
        }
        let kind = if mem.can_write() { "ram" } else { "rom" };
        xml.push_str(&format!(
            "  <memory type=\"{kind}\" start=\"0x{:x}\" length=\"0x{:x}\"/>\n",
            mem.get_base(),
            mem.size()
        ));
    }
    xml.push_str("</memory-map>\n");
    xml
}

pub(super) fn monitor_command(emu: &mut Emu, cmd: &[u8], mut out: ConsoleOutput<'_>) {
    match cmd.trim_ascii() {
        b"maps" => {
            for (_, mem) in emu.maps.mem_slab.iter() {
                let (read, write, execute) = mem.permission().to_flags();
                gdbstub::outputln!(
                    out,
                    "{:#x}-{:#x} {}{}{} {}",
                    mem.get_base(),
                    mem.get_bottom(),
                    if read { 'r' } else { '-' },
                    if write { 'w' } else { '-' },
                    if execute { 'x' } else { '-' },
                    mem.get_name()
                );
                out.flush();
            }
        }
        b"threads" => {
            for (index, thread) in emu.threads.iter().enumerate() {
                let pc = match &thread.arch {
                    ArchThreadState::X86 { regs, .. } => regs.rip,
                    ArchThreadState::AArch64 { regs, .. } => regs.pc,
                };
                gdbstub::outputln!(
                    out,
                    "{} {:#x} pc={:#x} {}",
                    if index == emu.current_thread_id {
                        '*'
                    } else {
                        ' '
                    },
                    thread.id,
                    pc,
                    ThreadScheduler::get_thread_status_string(emu, index)
                );
                out.flush();
            }
        }
        b"api log" => {
            for entry in &emu.api_call_log {
                gdbstub::outputln!(
                    out,
                    "{} {:#x} -> {:#x} {}",
                    entry.pos,
                    entry.from,
                    entry.to,
                    entry.name
                );
                out.flush();
            }
            gdbstub::outputln!(
                out,
                "API logging: {}",
                if emu.cfg.trace_calls { "on" } else { "off" }
            );
        }
        b"api log on" => emu.cfg.trace_calls = true,
        b"api log off" => emu.cfg.trace_calls = false,
        _ => gdbstub::outputln!(out, "Commands: maps, threads, api log [on|off], help"),
    }
}

fn escape_xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}
