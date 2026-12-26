use crate::api::macos::libsystem;
use crate::api::unix::UnixExport;
use std::hint::cold_path;

use crate::api::abi::windows::X64_SHADOW_SPACE;
use crate::api::linux::libc;
use crate::api::unix;
use crate::api::windows::policy::{self, ApiCall, ApiRoute};
use crate::api::windows::prologue;
use crate::maps::mem64::Permission;
use crate::utils::helpers::unlikely;
use crate::winapi::common::threads;
use crate::windows::constants::memory::*;
use crate::windows::constants::process::*;
use crate::{linuxapi, macosapi};

use crate::{
    emu::Emu,
    exception::types::{ExceptionType, MemoryAccess},
    winapi::winapi32,
    winapi::winapi64,
};

fn is_linux_guest_mapping(name: &str) -> bool {
    name == "code" || name.starts_with("mmap_") || name.starts_with("elf64.")
}

impl Emu {
    fn resolve_unix_symbol(&self, addr: u64) -> String {
        let symbol = if self.os.is_macos() {
            self.macho_symbols().get(&addr).cloned()
        } else if self.os.is_linux() {
            self.elf64
                .as_ref()
                .and_then(|elf| elf.addr_to_symbol.get(&addr).cloned())
                .or_else(|| {
                    self.elf64
                        .as_ref()
                        .map(|elf| elf.sym_get_name_from_addr(addr))
                        .filter(|name| !name.is_empty())
                })
        } else {
            None
        };

        symbol.unwrap_or_else(|| format!("unknown_0x{:x}", addr))
    }

    fn intercept_linux_libc(&mut self, addr: u64) -> bool {
        let Some(map) = self.maps.get_mem_by_addr(addr) else {
            return false;
        };
        let Some(export) = libc::export_at(addr - map.get_base()) else {
            return false;
        };
        self.intercept_unix_api_call(addr, libc::HOOK_MAP, export.name, Some(export))
    }

    fn intercept_unix_x64_api_call(&mut self, addr: u64, section_name: &str) -> bool {
        let symbol = self.resolve_unix_symbol(addr);
        let export = self.macos_export(addr, section_name, &symbol);
        self.intercept_unix_api_call(addr, section_name, &symbol, export)
    }

    fn macos_export(&self, addr: u64, section: &str, symbol: &str) -> Option<UnixExport> {
        if section != libsystem::HOOK_MAP {
            return None;
        }
        let base = self.maps.get_mem_by_addr(addr)?.get_base();
        let export = libsystem::export_at(addr - base)?;
        // A real dylib or an older snapshot can override a synthetic slot.
        (symbol.strip_prefix('_') == Some(export.name)).then_some(export)
    }

    fn intercept_unix_api_call(
        &mut self,
        addr: u64,
        section_name: &str,
        symbol: &str,
        export: Option<UnixExport>,
    ) -> bool {
        if self.skip_apicall {
            self.its_apicall = Some(addr);
            return false;
        }

        log::info!(
            "{}** {} API call: {} (in {}) at 0x{:x} {}",
            self.colors.light_red,
            self.pos,
            symbol,
            section_name,
            addr,
            self.colors.nc
        );

        let previous = unix::begin_call(self, section_name, symbol, addr);
        // The dyld sentinel is reached by RET, which has already popped the frame.
        let returned_to_dyld = self.os.is_macos() && section_name == macosapi::SENTINEL_MAP;
        if returned_to_dyld || unix::consume_return(self) {
            if let Some(export) = export {
                if self.os.is_linux() {
                    libc::invoke(export, self);
                } else {
                    export.invoke(self);
                }
            } else if self.os.is_macos() {
                macosapi::gateway(addr, section_name, symbol, self);
            } else if self.os.is_linux() {
                linuxapi::gateway(addr, section_name, symbol, self);
            }
        }
        unix::end_call(self, previous);

        self.force_break = true;
        true
    }

    #[inline]
    pub fn set_rip_without_check(&mut self, addr: u64) {
        /*
        This function is make so that the rip is forcing to set instead of going through a long range of checking
        This is to make the switching rip faster and also forcing the rip without
         */
        self.regs_mut().rip = addr;
    }

    ///TODO: reimplement set_eip and set_rip
    /// Redirect execution flow on 64bits.
    /// If the target address is a winapi, triggers it's implementation.
    pub fn set_rip_with_check(&mut self, addr: u64, is_branch: bool) -> bool {
        if self.api_stopped() {
            return false;
        }
        self.force_reload = true;

        // A driver lives entirely above the user-mode library range, so the
        // usual `addr < LIBS64_MIN` fast path cannot tell its own code from a
        // call into the kernel. Kernel mode answers that question first.
        if unlikely(self.kernel.as_ref().is_some_and(|k| !k.ledger_only)) {
            return self.kernel_set_pc(addr);
        }

        if unlikely(addr == RETURN_THREAD as u64) {
            let code = self.regs().get_eax() as u32;
            threads::finish_thread(self, code);
            return true;
        }

        let name = match self.maps.get_addr_name(addr) {
            Some(n) => n, //DON'T EVER MODIFY THIS AND ADD to_string IT MAKE THE COMPILER SO SO MUCH SLOWER
            None => {
                if self.os.is_linux() {
                    return false;
                }
                let import = self
                    .pe64
                    .as_ref()
                    .map(|pe| pe.import_addr_to_dll_and_name(addr))
                    .unwrap_or_default();
                return if !import.is_empty() {
                    let (dll, api) = import.split_once('!').unwrap_or(("", ""));

                    // The target is an unresolved import: its IAT slot still holds
                    // the on-disk thunk (an `.idata` RVA), which is not executable.
                    // This happens most often with api-set CRT imports (their stub
                    // DLLs are virtual name-forwarders we don't map).
                    //
                    if dll.trim().eq_ignore_ascii_case("msvcrt.dll") {
                        let resolved =
                            winapi64::kernel32::resolve_api_name_in_module(self, dll, api);
                        if self.maps.get_addr_name(resolved).is_some_and(|section| {
                            winapi64::msvcrt::use_native(self, section, resolved)
                        }) {
                            // this `set_rip_with_check`; leave the stack intact and let
                            // the msvcrt gadget `ret` itself. ret.rs will pop the matching
                            // call-stack frame.
                            winapi64::msvcrt::log_native_call(self, resolved);
                            self.set_rip_without_check(resolved);
                            self.force_break = true;
                            return true;
                        }
                    }
                    policy::begin_call(self, dll, api, addr, ApiRoute::Import);
                    if !policy::consume_return(self) {
                        return true;
                    }
                    winapi64::gateway_by_import(self, dll, api, addr);
                    self.force_break = true;
                    self.is_api_run = true;
                    true
                } else if addr == 0 {
                    log::trace!(
                        "entry point returned to address 0x0 — treating as ExitProcess(rax=0x{:x})",
                        self.regs().rax,
                    );
                    self.stop();
                    true
                } else {
                    log::error!(
                        "/!\\ set_rip setting rip to non mapped addr 0x{:x} {}",
                        addr,
                        self.filename
                    );
                    self.regs_mut().rip = addr;
                    self.memory_exception(
                        ExceptionType::SettingRipToNonMappedAddr,
                        addr,
                        1,
                        MemoryAccess::Execute,
                    );
                    false
                };
            }
        };

        let map_name = self.filename.as_str();

        /*
        if addr < constants::LIBS64_MIN
            || name == "code"
            || (!map_name.is_empty() && name.starts_with(&map_name))
            || name == "loader.text"*/
        // Non-syscall mode: ntdll is mapped at its original base (below
        // LIBS64_MIN), but cross-module calls into it should be intercepted
        // just like high-address libraries.
        let is_ntdll_cross_call = addr < LIBS64_MIN
            && !self.cfg.emulate_winapi
            && self.os.is_windows()
            && name.starts_with("ntdll")
            && {
                let caller_name = self.maps.get_addr_name(self.regs().rip).unwrap_or("??");
                !caller_name.starts_with("ntdll")
            };

        let linux_guest_code = self.os.is_linux() && is_linux_guest_mapping(name);
        if (addr < LIBS64_MIN && !is_ntdll_cross_call)
            || self.is_guest_dll_address(addr)
            || linux_guest_code
        {
            // This is the normal case, no linux syscall or winapi to handle
            if self.cfg.verbose > 1 {
                let rip = self.regs().rip;
                let prev = self.maps.get_addr_name(rip).unwrap_or("??");
                if unlikely(prev != name) {
                    log::trace!("{}:0x{:x} map change  {} -> {}", self.pos, rip, prev, name);
                }
            }

            self.regs_mut().rip = addr;
            true
        } else if self.os.is_linux() && name == libc::HOOK_MAP {
            self.intercept_linux_libc(addr)
        } else if self.os.is_linux() && (self.ld_bootstrap || self.can_load_host_libs()) {
            // Real-libc mode: execute the actual mapped libc/ld machine code.
            // Only `__libc_start_main` is still bootstrapped in Rust so we can
            // drive `main` without running glibc's full CSU init; everything
            // else (including libc->libc internal calls) runs for real and
            // reaches the `syscall` instruction, handled by the syscall layer.
            // When the real ld.so drives the bootstrap, nothing is hooked: the
            // real libc (including __libc_start_main) executes for real. Only in
            // the lighter "no ld.so" mode do we still bootstrap main in Rust.
            if !self.ld_bootstrap {
                let symbol = self.resolve_unix_symbol(addr);
                if symbol == "__libc_start_main" {
                    let section_name = name.to_string();
                    return self.intercept_unix_x64_api_call(addr, &section_name);
                }
            }
            self.regs_mut().rip = addr;
            true
        } else if self.os.is_linux() || self.os.is_macos() {
            let section_name = name.to_string();
            self.intercept_unix_x64_api_call(addr, &section_name)
        } else {
            // Here we hit the winapi case

            cold_path();
            if self.cfg.verbose >= 2 && !self.cfg.emulate_winapi {
                log::trace!("/!\\ changing RIP to {} ", name);
            }

            // In SSDT mode, leave unsupported conversions and incomplete inputs
            // to the guest DLL. A shortcut must be able to complete the entire call.
            if unlikely(self.cfg.emulate_winapi) {
                let api_name = winapi64::kernel32::guess_api_name(self, addr);
                if !api_name.is_empty() && self.cfg.verbose >= 1 {
                    log_red!(self, "emulating {}", api_name);
                }
                if !api_name.is_empty() && ssdt_fast_path(self, &api_name) {
                    return true;
                }
                self.regs_mut().rip = addr;
                return true;
            }

            // Anti-hook trampolines run an API's first instructions themselves
            // and jump to API+N. Undo that prologue and serve the export with
            // its winapi stub; library code is never executed for real here.
            let library = policy::library_from_map(name);
            let direct = self
                .export_indexes
                .resolve_address_module(library, addr)
                .map(|symbol| self.api_policy.take_names(library, symbol));
            // Once inside the mapped CRT, branches to private code have no export to dispatch.
            if direct.is_none()
                && winapi64::msvcrt::is_native_section(name)
                && self
                    .maps
                    .get_addr_name(self.regs().rip)
                    .is_some_and(winapi64::msvcrt::is_native_section)
            {
                self.set_rip_without_check(addr);
                return true;
            }
            let addr = if name.ends_with(".text")
                && direct.is_none()
                && winapi64::kernel32::guess_api_name(self, addr).is_empty()
            {
                match winapi64::stolen_prologue::unwind(self, addr) {
                    Some(entry) => {
                        log::trace!(
                            "jump to 0x{:x} skips the prologue of the API at 0x{:x}",
                            addr,
                            entry
                        );
                        entry
                    }
                    None => {
                        let library = self
                            .maps
                            .get_addr_name(addr)
                            .map(policy::library_from_map)
                            .unwrap_or("unknown")
                            .to_string();
                        policy::begin_call(
                            self,
                            &library,
                            "<unresolved export>",
                            addr,
                            ApiRoute::Address,
                        );
                        policy::unsupported(self, &library, "<unresolved export>", addr);
                        return true;
                    }
                }
            } else {
                addr
            };

            if self.skip_apicall {
                self.its_apicall = Some(addr);
                return false;
            }

            let entry = if let Some((library, name)) = direct {
                ApiCall::new(self, library, name, addr, ApiRoute::Address)
            } else {
                ApiCall::at_address(self, addr)
            };
            self.api_policy.begin(entry);
            if !policy::consume_return(self) {
                return true;
            }

            let handle_winapi: bool =
                if let Some(mut hook_fn) = self.hooks.hook_on_winapi_call.take() {
                    let rip = self.regs().rip;
                    let result = hook_fn(self, rip, addr);
                    self.hooks.hook_on_winapi_call = Some(hook_fn);
                    result
                } else {
                    true
                };

            if unlikely(handle_winapi) {
                let section_name = match self.maps.get_addr_name(addr) {
                    Some(name) => name,
                    None => {
                        log::error!("changing RIP to non mapped addr 0x{:x}", addr);
                        return false;
                    }
                };
                if winapi64::msvcrt::use_native(self, section_name, addr) {
                    // Native execution: the legacy msvcrt gadget owns its own
                    // `ret`. The gateway model above popped the caller's
                    // architectural return address; restore it so native `ret`
                    // consumes the right value. The matching native `ret`
                    // (ret.rs) will pop the call-stack frame we leave here.
                    let _ = self.stack_push64(self.gateway_return);
                    winapi64::msvcrt::log_native_call(self, addr);
                    self.set_rip_without_check(addr);
                } else {
                    winapi64::gateway(addr, section_name.to_string().as_str(), self);
                }
            }
            self.api_policy.entry = None;
            self.force_break = true;
            true
        }
    }

    /// Redirect execution flow for AArch64 branches.
    /// If the target address is in a loaded library (dylib/so), intercept and
    /// dispatch to the appropriate API handler. Mirrors set_rip() for Windows.
    pub fn set_pc_aarch64(&mut self, addr: u64) -> bool {
        if self.api_stopped() {
            return false;
        }
        if unlikely(self.kernel.as_ref().is_some_and(|k| !k.ledger_only)) {
            return self.kernel_set_pc(addr);
        }

        if unlikely(addr == RETURN_THREAD as u64) && self.os.is_windows() {
            let code = self.regs_aarch64().x[0] as u32;
            threads::finish_thread(self, code);
            return true;
        }

        // An unresolved PE thunk can be a low name RVA or a high ordinal.
        // Mapped code always takes precedence over an import with the same value.
        if self.os.is_windows()
            && let Some(import) = self.pe64.as_ref().and_then(|pe| pe.iat_names.get(&addr))
            && self.maps.get_addr_name(addr).is_none()
            && let Some((library, api)) = import.clone().split_once('!')
        {
            return self.arm64_windows_call(addr, library, Some(api));
        }

        // A guest DLL can occupy the same address range as intercepted system libraries.
        if addr < LIBS64_MIN || (self.os.is_windows() && self.is_guest_dll_address(addr)) {
            self.regs_aarch64_mut().pc = addr;
            return true;
        }

        let name = match self.maps.get_addr_name(addr) {
            Some(libc::HOOK_MAP) if self.os.is_linux() => return self.intercept_linux_libc(addr),
            Some(name) if self.os.is_linux() && is_linux_guest_mapping(name) => {
                self.regs_aarch64_mut().pc = addr;
                return true;
            }
            Some(name) => name.to_string(),
            None => {
                log::error!("set_pc_aarch64: addr 0x{:x} not in any mapped region", addr);
                self.regs_aarch64_mut().pc = addr;
                return false;
            }
        };

        let symbol = self.resolve_unix_symbol(addr);

        log::info!(
            "{}** {} API call: {} (in {}) at 0x{:x} {}",
            self.colors.light_red,
            self.pos,
            symbol,
            name,
            addr,
            self.colors.nc
        );

        // Dispatch to appropriate platform API handler
        if self.os.is_macos() || self.os.is_linux() {
            let previous = unix::begin_call(self, &name, &symbol, addr);
            if unix::consume_return(self) {
                if self.os.is_macos() {
                    if let Some(export) = self.macos_export(addr, &name, &symbol) {
                        export.invoke(self);
                    } else {
                        macosapi::gateway(addr, &name, &symbol, self);
                    }
                } else {
                    linuxapi::gateway(addr, &name, &symbol, self);
                }
            }
            unix::end_call(self, previous);
        } else if self.os.is_windows() {
            // emulate winapi mode
            if self.cfg.emulate_winapi {
                let api_name = winapi64::kernel32::guess_api_name(self, addr);
                if !api_name.is_empty() && self.cfg.verbose >= 1 {
                    log_red!(self, "emulating {}", api_name);
                }
                self.regs_aarch64_mut().pc = addr;
                return true;
            }

            return self.arm64_windows_call(addr, &name, None);
        }

        self.force_break = true;
        true
    }

    fn arm64_windows_call(&mut self, addr: u64, module: &str, import: Option<&str>) -> bool {
        if self.skip_apicall {
            self.its_apicall = Some(addr);
            return false;
        }
        if let Some(api) = import {
            policy::begin_call(self, module, api, addr, ApiRoute::Import);
        } else {
            policy::begin_call(
                self,
                policy::library_from_map(module),
                "",
                addr,
                ApiRoute::Address,
            );
        }
        if !policy::consume_return(self) {
            return true;
        }
        let dispatch = if let Some(mut hook) = self.hooks.hook_on_winapi_call.take() {
            let result = hook(self, self.pc(), addr);
            self.hooks.hook_on_winapi_call = Some(hook);
            result
        } else {
            true
        };
        if dispatch {
            if let Some(api) = import {
                winapi64::gateway_by_import(self, module, api, addr);
            } else {
                winapi64::gateway(addr, module, self);
            }
        }
        self.api_policy.entry = None;
        self.force_break = true;
        true
    }

    /// Redirect execution flow on 32bits.
    /// If the target address is a winapi, triggers it's implementation.
    pub fn set_eip(&mut self, addr: u64, is_branch: bool) -> bool {
        if self.api_stopped() {
            return false;
        }
        self.force_reload = true;

        if self.os.is_linux() {
            let Some(map) = self.maps.get_mem_by_addr(addr) else {
                return false;
            };
            if map.get_name() == libc::HOOK_MAP {
                return self.intercept_linux_libc(addr);
            }
            self.regs_mut().set_eip(addr);
            return true;
        }

        if addr == RETURN_THREAD as u64 {
            let code = self.regs().get_eax() as u32;
            threads::finish_thread(self, code);
            return true;
        }

        let name = match self.maps.get_addr_name(addr) {
            Some(n) => n,
            None => {
                if self.os.is_linux() {
                    return false;
                }
                let api_name = self
                    .pe32
                    .as_ref()
                    .map(|pe| pe.import_addr_to_dll_and_name(addr as u32))
                    .unwrap_or_default();
                return if !api_name.is_empty() {
                    let (dll, api) = api_name.split_once('!').unwrap_or(("unknown", &api_name));
                    policy::begin_call(self, dll, api, addr, ApiRoute::Import);
                    if !policy::consume_return(self) {
                        return true;
                    }
                    winapi32::gateway_by_import(self, dll, api, addr as u32);
                    self.force_break = true;
                    self.is_api_run = true;
                    true
                } else if addr == 0 {
                    log::trace!(
                        "entry point returned to address 0x0 — treating as ExitProcess(eax=0x{:x})",
                        self.regs().get_eax(),
                    );
                    self.stop();
                    true
                } else {
                    log::error!("/!\\ setting eip to non mapped addr 0x{:x}", addr);
                    self.regs_mut().rip = addr;
                    self.memory_exception(
                        ExceptionType::SettingRipToNonMappedAddr,
                        addr,
                        1,
                        MemoryAccess::Execute,
                    );
                    false
                };
            }
        };

        let map_name = self.filename_to_mapname(&self.filename);

        // Non-syscall mode: ntdll is mapped at its original base (below
        // LIBS32_MIN), but cross-module calls into it should be intercepted
        // just like high-address libraries. Mirrors the 64-bit logic in set_rip.
        let is_ntdll_cross_call = addr < LIBS32_MIN
            && !self.cfg.emulate_winapi
            && self.os.is_windows()
            && name.starts_with("ntdll")
            && {
                let caller_name = self
                    .maps
                    .get_addr_name(self.regs().get_eip())
                    .unwrap_or("??");
                !caller_name.starts_with("ntdll")
            };

        if (addr < LIBS32_MIN && !is_ntdll_cross_call) || self.is_guest_dll_address(addr) {
            if self.cfg.verbose > 1 {
                let eip = self.regs().get_eip();
                let prev = self.maps.get_addr_name(eip).unwrap_or("??");
                if prev != name {
                    log::trace!("{}:0x{:x} map change  {} -> {}", self.pos, eip, prev, name);
                }
            }

            self.regs_mut().set_eip(addr);
        } else {
            if self.cfg.verbose >= 1 && !self.cfg.emulate_winapi {
                log::trace!("/!\\ changing EIP to {} 0x{:x}", name, addr);
            }

            // winapi emulation case
            if self.cfg.emulate_winapi {
                let api_name = winapi32::kernel32::guess_api_name(self, addr as u32);
                if !api_name.is_empty() && self.cfg.verbose >= 1 {
                    log_red!(self, "emulating {}", api_name);
                }
                self.regs_mut().set_eip(addr);
                return true;
            }

            if self.skip_apicall {
                self.its_apicall = Some(addr);
                return false;
            }

            let in_code_section = self.os.is_windows() && name.ends_with(".text");
            let addr = if in_code_section {
                prologue::unwind_x86(self, addr).unwrap_or(addr)
            } else {
                addr
            };
            let entry = ApiCall::at_address(self, addr);
            self.api_policy.begin(entry);
            if !policy::consume_return(self) {
                return true;
            }

            let handle_winapi: bool =
                if let Some(mut hook_fn) = self.hooks.hook_on_winapi_call.take() {
                    let rip = self.regs().rip;
                    let result = hook_fn(self, rip, addr);
                    self.hooks.hook_on_winapi_call = Some(hook_fn);
                    result
                } else {
                    true
                };

            if handle_winapi {
                let name = match self.maps.get_addr_name(addr) {
                    Some(n) => n,
                    None => {
                        log::error!("changing EIP to non mapped addr 0x{:x}", addr);
                        return false;
                    }
                };
                winapi32::gateway(to32!(addr), name.to_string().as_str(), self);
            }
            self.api_policy.entry = None;
            self.force_break = true;
        }

        true
    }
}

/// The return address is still on the stack at this point.
fn ssdt_fast_path(emu: &mut Emu, api_name: &str) -> bool {
    let handler = match api_name {
        "ntdll!RtlAnsiCharToUnicodeChar" => ssdt_ansi_char,
        "ntdll!RtlUnicodeToMultiByteN" => ssdt_unicode_to_multibyte,
        "ntdll!RtlMultiByteToUnicodeN" => ssdt_multibyte_to_unicode,
        "ntdll!RtlEqualUnicodeString" => ssdt_equal_unicode,
        _ => return false,
    };
    let sp = emu.regs().rsp;
    if sp.checked_add(size_of::<u64>() as u64).is_none() || emu.maps.read_qword(sp).is_none() {
        return false;
    }
    let Some(value) = handler(emu) else {
        return false;
    };
    let Some(address) = emu.stack_pop64(false) else {
        return false;
    };
    let regs = emu.regs_mut();
    regs.rax = value;
    regs.rip = address;
    true
}

fn ssdt_ansi_char(emu: &mut Emu) -> Option<u64> {
    let pointer = emu.regs().rcx;
    let input = emu.maps.read_qword(pointer)?;
    let size = match emu.maps.read_byte(input)? {
        0..=0x7f => 1,
        0xc2..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf4 => 4,
        _ => return None,
    };
    let bytes = emu.maps.try_read_bytes(input, size)?;
    let ch = str::from_utf8(&bytes).ok()?.chars().next()?;
    let value = if ch.len_utf16() == 1 {
        ch
    } else {
        char::REPLACEMENT_CHARACTER
    };
    let next = input.checked_add(size as u64)?;
    emu.maps.write_qword(pointer, next).then_some(value as u64)
}

fn ssdt_source_length(emu: &Emu) -> Option<usize> {
    // The fifth argument follows the return address and four register homes.
    let slot = emu
        .regs()
        .rsp
        .checked_add(size_of::<u64>() as u64 + X64_SHADOW_SPACE)?;
    const MAX_INLINE_STRING: usize = u16::MAX as usize;
    let size = emu.maps.read_dword(slot)? as usize;
    (size <= MAX_INLINE_STRING).then_some(size)
}

fn ssdt_write_conversion(emu: &mut Emu, data: &[u8]) -> Option<u64> {
    let written = emu.regs().r8;
    if written != 0
        && !emu
            .maps
            .can_access_range(written, size_of::<u32>(), Permission::WRITE)
    {
        return None;
    }
    if !data.is_empty() && !emu.maps.write_bytes(emu.regs().rcx, data) {
        return None;
    }
    if written != 0 && !emu.maps.write_dword(written, data.len() as u32) {
        return None;
    }
    Some(0)
}

fn ssdt_unicode_to_multibyte(emu: &mut Emu) -> Option<u64> {
    let count = (ssdt_source_length(emu)? / 2).min(emu.regs().get_edx() as usize);
    let bytes = emu.maps.try_read_bytes(emu.regs().r9, count * 2)?;
    let data: Vec<u8> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| if pair[1] == 0 { pair[0] } else { b'?' })
        .collect();
    ssdt_write_conversion(emu, &data)
}

fn ssdt_multibyte_to_unicode(emu: &mut Emu) -> Option<u64> {
    let max_chars = emu.regs().get_edx() as usize / 2;
    let bytes = emu
        .maps
        .try_read_bytes(emu.regs().r9, ssdt_source_length(emu)?)?;
    let text = str::from_utf8(&bytes).ok()?;
    let data: Vec<u8> = text
        .encode_utf16()
        .take(max_chars)
        .flat_map(u16::to_le_bytes)
        .collect();
    ssdt_write_conversion(emu, &data)
}

fn read_unicode_string(emu: &Emu, address: u64) -> Option<String> {
    let length = emu.maps.read_word(address)? as usize;
    if length == 0 {
        return Some(String::new());
    }
    if !length.is_multiple_of(2) {
        return None;
    }
    let buffer = emu
        .maps
        .read_qword(address.checked_add(size_of::<u64>() as u64)?)?;
    let bytes = emu.maps.try_read_bytes(buffer, length)?;
    let units = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes(*pair));
    char::decode_utf16(units)
        .collect::<Result<String, _>>()
        .ok()
}

fn ssdt_equal_unicode(emu: &mut Emu) -> Option<u64> {
    let left = read_unicode_string(emu, emu.regs().rcx)?;
    let right = read_unicode_string(emu, emu.regs().rdx)?;
    let ignore_case = emu.regs().r8 as u8 != 0;
    let equal = if ignore_case {
        left.eq_ignore_ascii_case(&right)
    } else {
        left == right
    };
    if emu.cfg.verbose >= 1 {
        log_red!(
            emu,
            "RtlEqualUnicodeString left={left:?} right={right:?} ignore_case={ignore_case} equal={equal}"
        );
    }
    Some(equal as u64)
}
