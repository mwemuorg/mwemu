//! Windows PE process images: PE32 (x86), PE32+ (x86_64) and PE32+ (ARM64).
//!
//! These are the loaders for a PE that runs as a user-mode process or DLL.
//! They set up the Windows environment, map the image, and hand control to
//! the entry point the way the Windows loader would — including the
//! `DllMain` calling convention and the `ntdll!LdrInitializeThunk`
//! bootstrap.

use rs_header::pe::{IMAGE_FILE_MACHINE_AMD64, IMAGE_FILE_MACHINE_ARM64, IMAGE_FILE_MACHINE_I386};

use crate::arch::{Arch, OperatingSystem};
use crate::clr::{clr_header, supports_clr64};
use crate::emu::Emu;
use crate::err::MwemuError;
use crate::maps::mem64::Permission;
use crate::maps::virtual_memory::PAGE_SIZE;
use crate::winapi::common::crt_arguments::init_command_cells;
use crate::winapi::winapi64::kernel32::load_library;
use crate::windows::constants::memory::CFG_DEFAULT_BASE;
use crate::windows::constants::process::DLL_PROCESS_ATTACH;

use super::format::{FormatLoader, LoadInput, apply_entry_point_override, set_windows_maps_folder};

/// Loader for a Windows PE32 (x86) process image or DLL.
pub(crate) struct Pe32;

impl FormatLoader for Pe32 {
    fn load(&self, emu: &mut Emu, input: &LoadInput<'_>) -> Result<(), MwemuError> {
        log::trace!(
            "PE32 header detected (Machine=0x{:04x}).",
            IMAGE_FILE_MACHINE_I386
        );
        // The PE32 import thunk is x86 code. For AnyCPU on a 64-bit guest
        // enter the CLR through the same x64 thunk as a managed PE32+ EXE.
        if emu.cfg.arch == Arch::X86_64
            && !emu.cfg.emulate_winapi
            && emu.cfg.entry_point == CFG_DEFAULT_BASE
            && supports_clr64(input.bytes)
        {
            log::trace!("Starting AnyCPU executable on the x64 CLR.");
            emu.os = OperatingSystem::Windows;
            set_windows_maps_folder(emu, "x86_64");
            let options = input.pe_options;
            emu.init_windows_environment(options.clear_registers, options.clear_flags)?;
            emu.load_any_cpu_pe64(input.path, input.bytes)?;
            init_command_cells(emu)?;
            return emu.check_guest_memory_limit();
        }
        emu.cfg.arch = Arch::X86;
        emu.os = OperatingSystem::Windows;
        set_windows_maps_folder(emu, "x86");

        let options = input.pe_options;
        emu.init_windows_environment(options.clear_registers, options.clear_flags)?;
        // Claim the image before the PEB, loader lists and command line choose addresses.
        let mapped = emu.map_main_pe32(input.path, input.bytes)?;
        let bootstrap = emu.prepare_loader32(mapped.is_executable())?;
        emu.check_guest_memory_limit()?;
        let base = emu
            .bind_main_pe32(input.path, mapped, bootstrap.is_some())?
            .base as u32;
        let image = emu
            .pe32
            .as_ref()
            .ok_or_else(|| MwemuError::new("missing PE32 process image"))?;
        let is_dll = image.is_dll();
        let (reserve, commit) = if is_dll {
            (0, 0)
        } else {
            (
                image.opt.size_of_stack_reserve as u64,
                image.opt.size_of_stack_commit as u64,
            )
        };
        let supplied_stack = emu.maps.exists_mapname("stack");
        emu.init_pe_stack32(reserve, commit)?;
        let ep = emu.regs().rip;
        init_command_cells(emu)?;
        if bootstrap.is_none() {
            emu.run_tls_callbacks(base as u64)?;
        }

        if !is_dll {
            let peb = emu
                .maps
                .get_map_by_name("peb")
                .ok_or_else(|| MwemuError::new("missing PEB at x86 process entry"))?
                .get_base();
            emu.regs_mut().set_ebx(peb);
            if !supplied_stack && bootstrap.is_none() {
                emu.install_pe32_entry_return()?;
            }
        }
        emu.regs_mut().rip = pe32_entry_point(emu, base, ep);
        apply_entry_point_override(emu);
        if let Some(thunk) = bootstrap {
            emu.bootstrap_loader_init32(thunk)?;
            if !supplied_stack {
                emu.install_pe32_entry_return()?;
            }
        }
        Ok(())
    }
}

impl Emu {
    pub(crate) fn install_pe32_entry_return(&mut self) -> Result<(), MwemuError> {
        // The guest may use its caller's address to locate the system DLL.
        // Model the return to the startup thunk without depending on its build-specific code.
        let target = self
            .export_indexes
            .resolve_name_in_module("kernel32", "BaseThreadInitThunk");
        if target == 0 || !self.maps.is_mapped(target) {
            return Ok(());
        }
        let slot = self.sp();
        if !self.maps.write_dword(slot, target as u32) {
            return Err(MwemuError::new("cannot initialize the PE32 entry frame"));
        }
        self.current_thread_mut().windows.entry_return = Some((slot, target));
        Ok(())
    }
}

/// The address a PE32 image starts at, and the stack it expects.
///
/// For a DLL the OS calls `DllMain` with stdcall:
///   `BOOL __stdcall DllMain(HINSTANCE hinstDLL, DWORD fdwReason, LPVOID lpvReserved);`
/// so the stack must contain a return address followed by the three
/// arguments. We push the arguments in *reverse* order (caller-convention
/// right-to-left) so the callee sees them at the expected offsets after it
/// pops the return address with `ret 12`.
///
/// Reflective-loader payloads (Cobalt Strike beacons, Meterpreter, …) ship
/// with an encrypted body and a cleartext `ReflectiveLoader` export. The PE
/// entry point lands inside the still-encrypted body, so we must start at
/// that export instead: it resolves its own imports, maps/decrypts the image
/// and finally calls the real `DllMain`. Its signature is stdcall
/// `ReflectiveLoader(LPVOID)`.
fn pe32_entry_point(emu: &mut Emu, base: u32, entry: u64) -> u64 {
    let reflective = emu.export_indexes.resolve_reflective_loader();

    // Read what the fix-up needs from the parsed image first: its borrow has
    // to end before the stack is written.
    let (is_dll, flat_start) = match emu.pe32.as_ref() {
        Some(pe32) => {
            let flat_start = match (reflective.as_ref(), emu.pe32_flat_loaded) {
                (Some((_, addr)), true) => {
                    let rva = (*addr - base as u64) as u32;
                    let foff = pe32
                        .sect_hdr
                        .iter()
                        .find(|s| {
                            rva >= s.virtual_address && rva < s.virtual_address + s.virtual_size
                        })
                        .map(|s| rva - s.virtual_address + s.pointer_to_raw_data)
                        .unwrap_or(rva);
                    Some(base as u64 + foff as u64)
                }
                _ => None,
            };
            (pe32.is_dll(), flat_start)
        }
        None => {
            log::error!("No Pe32 found inside self");
            return entry;
        }
    };

    if let Some((module, rl_addr)) = reflective {
        emu.cfg.soft_exception_recovery = true;
        let rl_ep = flat_start.unwrap_or(rl_addr);
        log::trace!(
            "emulating ReflectiveLoader of {} at 0x{:x} (base=0x{:x})",
            module,
            rl_ep,
            base
        );
        emu.stack_push32(0); // lpParameter
        emu.stack_push32(base); // fake return address
        return rl_ep;
    }

    if is_dll {
        log::trace!("emulating DllMain x86 base=0x{:x}", base);
        emu.stack_push32(0); // lpvReserved
        emu.stack_push32(DLL_PROCESS_ATTACH);
        emu.stack_push32(base); // hinstDLL
        // fake return address so the entry's `ret` doesn't crash
        // before DllMain executes its prolog (base is mapped RW).
        emu.stack_push32(base);
    }
    entry
}

/// Loader for a Windows PE32+ (x86_64) process image or DLL.
pub(crate) struct Pe64X64;

impl FormatLoader for Pe64X64 {
    fn load(&self, emu: &mut Emu, input: &LoadInput<'_>) -> Result<(), MwemuError> {
        log::trace!(
            "PE64 x86_64 header detected (Machine=0x{:04x}).",
            IMAGE_FILE_MACHINE_AMD64
        );
        emu.cfg.arch = Arch::X86_64;
        emu.os = OperatingSystem::Windows;
        set_windows_maps_folder(emu, "x86_64");

        let options = input.pe_options;
        emu.init_windows_environment(options.clear_registers, options.clear_flags)?;
        let base = emu.load_main_pe64(input.path, input.bytes)?.base;
        let ep = emu.regs().rip;

        let is_dll = emu
            .pe64
            .as_ref()
            .ok_or_else(|| MwemuError::new("missing PE64 process image"))?
            .is_dll();

        // Optional loader bootstrap: call ntdll!LdrInitializeThunk to perform
        // the loader init a real Windows process gets.
        if emu.cfg.emulate_winapi {
            emu.bootstrap_loader_init(ep)?;
        } else {
            init_command_cells(emu)?;
        }
        emu.run_tls_callbacks(base)?;

        if emu.process_terminated {
            return Ok(());
        }
        if is_dll {
            // Use the same return sentinel as PE32 after TLS callbacks have finished.
            emu.prepare_call64(ep, &[base, DLL_PROCESS_ATTACH as u64, 0], base)?;
        } else if ep == base
            && emu.cfg.entry_point == CFG_DEFAULT_BASE
            && !emu.cfg.emulate_winapi
            && clr_header(emu).is_some()
        {
            emu.install_managed_entry64()?;
        } else {
            emu.regs_mut().rip = ep;
        }

        apply_entry_point_override(emu);
        Ok(())
    }
}

impl Emu {
    // A managed PE32+ executable may omit both the native entry point and the
    // mscoree import. Enter through the usual API hook when the guest runs.
    pub(crate) fn install_managed_entry64(&mut self) -> Result<(), MwemuError> {
        const LIBRARY: &str = "mscoree.dll";
        const ENTRY: &str = "_CorExeMain";
        const JMP_RIP_INDIRECT: [u8; 6] = [0xff, 0x25, 0, 0, 0, 0];

        if self.export_indexes.get_by_name(LIBRARY).is_none() {
            load_library(self, LIBRARY);
            self.check_guest_memory_limit()?;
        }
        let target = self.export_indexes.resolve_name_in_module(LIBRARY, ENTRY);
        if target == 0 || !self.maps.is_mapped(target) {
            return Err(MwemuError::new("cannot resolve mscoree!_CorExeMain"));
        }

        let address = self
            .maps
            .alloc(PAGE_SIZE)
            .ok_or_else(|| MwemuError::new("cannot allocate managed entry point"))?;
        let thunk = self
            .maps
            .create_map("clr_entry", address, PAGE_SIZE, Permission::READ_EXECUTE)
            .map_err(|error| MwemuError::new(&error))?;
        let code = [JMP_RIP_INDIRECT.as_slice(), &target.to_le_bytes()].concat();
        thunk.memcpy(&code, code.len());
        self.prepare_call64(address, &[], self.base)?;
        self.current_thread_mut().windows_start_address = Some(address);
        Ok(())
    }
}

/// Loader for a Windows PE32+ (ARM64) process image or DLL.
pub(crate) struct Pe64Arm64;

impl FormatLoader for Pe64Arm64 {
    fn load(&self, emu: &mut Emu, input: &LoadInput<'_>) -> Result<(), MwemuError> {
        log::trace!(
            "PE64 ARM64 header detected (Machine=0x{:04x}). Windows AArch64 PE recognized.",
            IMAGE_FILE_MACHINE_ARM64
        );
        emu.cfg.arch = Arch::Aarch64;
        emu.os = OperatingSystem::Windows;
        emu.maps.is_64bits = true;
        set_windows_maps_folder(emu, "aarch64");

        emu.init_win32(false, false)?;
        let base = emu.load_main_pe64(input.path, input.bytes)?.base;
        let ep = emu.pc();
        init_command_cells(emu)?;

        let image = emu
            .pe64
            .as_ref()
            .ok_or_else(|| MwemuError::new("missing ARM64 process image"))?;
        if image.is_dll() {
            // The image base is the return sentinel on all three Windows ABIs.
            emu.prepare_aarch64_call(ep, &[base, DLL_PROCESS_ATTACH as u64, 0], base);
        } else {
            emu.set_pc(ep);
        }
        apply_entry_point_override(emu);
        Ok(())
    }
}
