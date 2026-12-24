//! Cooperatively execute a queued Windows image when the parent waits for it.

use std::path::Path;

use rs_header::pe::{IMAGE_FILE_MACHINE_AMD64, IMAGE_FILE_MACHINE_I386, pe_machine_type};

use crate::arch::Arch;
use crate::emu::Emu;
use crate::emu::object_handle::ChildProcess;
use crate::windows::constants::memory::CFG_DEFAULT_BASE;
use crate::windows::peb::module_basename;

// Waiting runs a child on the caller's stack. Bound that stack even with unlimited guest time.
const MAX_CHILD_DEPTH: u8 = 2;

fn child_maps(folder: &str, arch: Arch) -> String {
    let path = Path::new(folder);
    let sibling = match (path.file_name().and_then(|s| s.to_str()), arch) {
        (Some("x86"), Arch::X86_64) => ["x86_64", "amd64"],
        (Some("amd64" | "x86_64"), Arch::X86) => ["x86", "i386"],
        _ => return folder.to_owned(),
    };
    sibling
        .iter()
        .map(|name| path.with_file_name(name))
        .find(|dir| dir.is_dir())
        .map_or_else(String::new, |dir| dir.to_string_lossy().into_owned())
}

fn prepare(parent: &Emu, child: ChildProcess, arch: Arch, name: &str) -> Emu {
    let mut cfg = parent.cfg.clone();
    cfg.arch = arch;
    cfg.maps_folder = child_maps(&cfg.maps_folder, arch);
    cfg.filename.clear();
    cfg.exe_name = name.to_owned();
    cfg.arguments.clear();
    cfg.cwd_path.clone_from(&child.directory);
    cfg.shellcode = false;
    cfg.entry_point = CFG_DEFAULT_BASE;
    cfg.code_base_addr = CFG_DEFAULT_BASE;
    cfg.stack_addr = 0;
    cfg.winver_downloads = false;
    cfg.endpoint = false;
    cfg.console_enabled = false;
    cfg.console = false;
    cfg.dump_on_exit = false;
    cfg.dump_filename = None;
    cfg.trace_filename = None;

    let mut guest = Emu::new(arch);
    guest.disable_ctrlc();
    guest.set_config(cfg);
    guest.set_api_mode(parent.api_mode());
    guest.running_script = parent.running_script;
    guest.now = parent.now;
    guest.max_pos = parent.max_pos.map(|limit| limit.saturating_sub(parent.pos));
    guest.instruction_count = parent.instruction_count;
    guest.fault_count = parent.fault_count;
    guest.maps.budget = parent.maps.budget.clone();
    guest.advance_guest_time(parent.guest_elapsed());
    guest.current_thread_mut().id = child.tid as u64;
    guest.environment = Some(child.environment.clone());
    guest.handle_management.inherit_consoles(&child);
    guest.windows_child = Some(Box::new(child));
    guest
}

pub(crate) fn run_child(parent: &mut Emu, pid: u32) -> bool {
    if parent
        .windows_child
        .as_ref()
        .is_some_and(|child| child.depth >= MAX_CHILD_DEPTH)
    {
        log::warn!("child {pid} exceeds the nested Windows process limit");
        return false;
    }
    let Some((child, bytes)) = parent.handle_management.take_child_image(pid) else {
        return false;
    };
    let arch = match pe_machine_type(&bytes) {
        Some(IMAGE_FILE_MACHINE_I386) => Arch::X86,
        Some(IMAGE_FILE_MACHINE_AMD64) => Arch::X86_64,
        _ => return false,
    };
    let name = module_basename(&child.image).to_owned();
    let mut guest = prepare(parent, child, arch, &name);
    if guest.check_runtime_limits(guest.pc()).is_some() || guest.max_pos == Some(0) {
        return false;
    }
    guest.windows_file_system = parent.windows_file_system.take();
    let result = guest
        .load_child_pe(&name, &bytes)
        .and_then(|()| guest.run(None));
    parent.windows_file_system = guest.windows_file_system.take();
    parent.pos = parent.pos.saturating_add(guest.pos);
    parent.instruction_count = guest.instruction_count;
    parent.fault_count = guest.fault_count;
    parent.advance_guest_time(guest.guest_elapsed().saturating_sub(parent.guest_elapsed()));
    parent.emulated_stdout.append(&mut guest.emulated_stdout);

    // A runtime limit, loader error or unsupported API is not a guest exit.
    if let Err(error) = result {
        log::warn!("child {pid} ({name}) stopped: {error}");
        return false;
    }
    let Some(code) = guest.current_thread().exit_value else {
        log::warn!("child {pid} ({name}) stopped without an exit code");
        return false;
    };
    log::debug!(
        "child {pid} ({name}) returned {code} at instruction {}",
        guest.instruction_count
    );
    guest.process_terminated
        && !guest.api_policy.stopped()
        && parent.handle_management.terminate_child(pid, code as u32)
}
