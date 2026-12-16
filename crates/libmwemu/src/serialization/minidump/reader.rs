use ahash::AHashMap;
use minidump::format::{MemoryProtection, MemoryState, MemoryType};
use minidump::system_info::{Cpu, Os};
use minidump::{
    Minidump, MinidumpMemoryInfoList, MinidumpMiscInfo, MinidumpModule, MinidumpModuleList,
    MinidumpRawContext, MinidumpSystemInfo, MinidumpThreadList, Module, UnifiedMemoryList,
};
use rs_header::pe::pe32::PE32;
use rs_header::pe::pe64::PE64;
use rs_header::pe::{
    IMAGE_FILE_MACHINE_AMD64, IMAGE_FILE_MACHINE_ARM64, IMAGE_FILE_MACHINE_I386, pe_machine_type,
};
use slab::Slab;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::error::Error;
use std::ops::Deref;

use crate::arch::aarch64::regs::RegsAarch64;
use crate::arch::{Arch, OperatingSystem};
use crate::emu::Emu;
use crate::flags::Flags;
use crate::maps::Maps;
use crate::maps::mem64::{Mem64, Permission};
use crate::maps::tlb::TLB;
use crate::maps::virtual_memory::{Allocation, MemoryKind, PageState};
use crate::regs64::Regs64;
use crate::serialization::emu::SerializableEmu;
use crate::serialization::maps::SerializableMaps;

#[allow(clippy::large_enum_variant)]
enum ExtractedContext {
    X86 { regs: Regs64, flags: Flags },
    AArch64 { regs: RegsAarch64 },
}

pub struct MinidumpReader;

impl MinidumpReader {
    fn restore_main_module(emu: &mut Emu, module: &MinidumpModule, memory: &UnifiedMemoryList<'_>) {
        emu.filename = module.name.to_string();
        emu.base = module.base_address();

        // Minidumps may omit part or all of a module's headers. Only a parsed
        // main image can supply process metadata, even if a DLL is complete.
        let Some(region) = memory.memory_at_address(emu.base) else {
            return;
        };
        let Ok(offset) = usize::try_from(emu.base - region.base_address()) else {
            return;
        };
        let Some(bytes) = region.bytes().get(offset..) else {
            return;
        };
        let raw = &bytes[..bytes.len().min(module.size() as usize)];
        let parsed = match pe_machine_type(raw) {
            Some(IMAGE_FILE_MACHINE_I386) => PE32::parse(&emu.filename, raw).map(|pe| {
                emu.pe32 = Some(pe);
                emu.pe32_raw = Some(raw.to_vec());
            }),
            Some(IMAGE_FILE_MACHINE_AMD64 | IMAGE_FILE_MACHINE_ARM64) => {
                PE64::parse(&emu.filename, raw).map(|pe| {
                    emu.pe64 = Some(pe);
                    emu.pe64_raw = Some(raw.to_vec());
                })
            }
            _ => return,
        };
        if let Err(error) = parsed {
            log::debug!("Skipping PE metadata in minidump: {error}");
        }
    }

    fn extract_memory_maps(
        memory: &UnifiedMemoryList<'_>,
        memory_info: Option<&MinidumpMemoryInfoList<'_>>,
        modules: &MinidumpModuleList,
        is_64bits: bool,
    ) -> Result<SerializableMaps, Box<dyn Error>> {
        let mut mem_slab = Slab::new();
        let mut maps = BTreeMap::new();
        let mut name_map = AHashMap::new();
        let mut allocations: BTreeMap<u64, Allocation> = BTreeMap::new();

        let mut map_bytes = |base: u64, bytes: &[u8], permission| -> Result<(), &'static str> {
            if bytes.is_empty() {
                return Ok(());
            }
            let end = base
                .checked_add(bytes.len() as u64)
                .ok_or("memory range overflow")?;
            let entry = Mem64::new(
                format!("mem_0x{base:016x}"),
                base,
                end,
                bytes.to_vec(),
                permission,
            );
            maps.insert(base, mem_slab.insert(entry));
            Ok(())
        };

        if let Some(memory_info) = memory_info {
            let mut captured = memory.by_addr().peekable();
            for info in memory_info.by_addr() {
                let base_addr = info.raw.base_address;
                if info.raw.region_size == 0
                    || (info.raw.state != MemoryState::MEM_COMMIT.bits()
                        && info.raw.state != MemoryState::MEM_RESERVE.bits())
                {
                    continue;
                }

                let permission = match info.protection.bits() & MemoryProtection::ACCESS_MASK.bits()
                {
                    x if x == MemoryProtection::PAGE_NOACCESS.bits() => Permission::NONE,
                    x if x == MemoryProtection::PAGE_READONLY.bits() => Permission::READ,
                    x if x == MemoryProtection::PAGE_READWRITE.bits() => Permission::READ_WRITE,
                    x if x == MemoryProtection::PAGE_EXECUTE.bits() => Permission::EXECUTE,
                    x if x == MemoryProtection::PAGE_EXECUTE_READ.bits() => {
                        Permission::READ_EXECUTE
                    }
                    x if x == MemoryProtection::PAGE_EXECUTE_READWRITE.bits() => {
                        Permission::READ_WRITE_EXECUTE
                    }
                    x if x == MemoryProtection::PAGE_WRITECOPY.bits() => Permission::READ_WRITE,
                    x if x == MemoryProtection::PAGE_EXECUTE_WRITECOPY.bits() => {
                        Permission::READ_WRITE_EXECUTE
                    }
                    _ => Permission::NONE,
                };

                let committed = info.raw.state == MemoryState::MEM_COMMIT.bits();
                let state = if committed {
                    PageState::committed(info.raw.protection, permission)
                } else {
                    PageState::reserved()
                };
                let end = base_addr
                    .checked_add(info.raw.region_size)
                    .ok_or("memory range overflow")?;
                let allocation_base = info.raw.allocation_base;
                if allocation_base <= base_addr {
                    let kind = match info.raw._type {
                        x if x == MemoryType::MEM_IMAGE.bits() => MemoryKind::Image,
                        x if x == MemoryType::MEM_MAPPED.bits() => MemoryKind::Mapped,
                        _ => MemoryKind::Private,
                    };
                    let allocation = allocations.entry(allocation_base).or_insert_with(|| {
                        Allocation::new(
                            allocation_base,
                            end - allocation_base,
                            info.raw.allocation_protection,
                            kind,
                            PageState::reserved(),
                        )
                    });
                    allocation.size = allocation.size.max(end - allocation_base);
                    allocation.set_state(base_addr, info.raw.region_size, state);
                }

                // MemoryInfoList describes virtual ranges. The captured bytes can
                // start inside a range or span several ranges with different rights.
                while let Some(region) = captured.peek() {
                    let start = region.base_address();
                    if start >= end {
                        break;
                    }
                    let limit = start
                        .checked_add(region.bytes().len() as u64)
                        .ok_or("memory range overflow")?;
                    let first = base_addr.max(start);
                    let last = end.min(limit);
                    if first < last {
                        let bytes =
                            &region.bytes()[(first - start) as usize..(last - start) as usize];
                        map_bytes(first, bytes, state.permission)?;
                    }
                    if limit > end {
                        break;
                    }
                    captured.next();
                }
            }
        } else {
            for region in memory.by_addr() {
                map_bytes(
                    region.base_address(),
                    region.bytes(),
                    Permission::READ_WRITE_EXECUTE,
                )?;
            }
        }

        for module in modules.iter() {
            let base = module.base_address();
            if let Some((_, &key)) = maps.range(..=base).next_back()
                && base < mem_slab[key].get_bottom()
            {
                name_map.insert(module.name.to_string(), key);
            }
        }

        let banzai = false;
        let tlb = RefCell::new(TLB::new());

        let mut memory = Maps::new(mem_slab, maps, name_map, is_64bits, banzai, tlb);
        for allocation in allocations.into_values() {
            memory.register_allocation(allocation);
        }
        Ok(SerializableMaps::new(memory))
    }

    fn extract_thread_context<T: Deref<Target = [u8]>>(
        dump: &Minidump<'static, T>,
        system_info: &MinidumpSystemInfo,
    ) -> Result<ExtractedContext, Box<dyn Error>> {
        let threads = dump.get_stream::<MinidumpThreadList>()?;
        let thread = threads
            .threads
            .first()
            .ok_or("No threads found in minidump")?;
        let misc = dump.get_stream::<MinidumpMiscInfo>().ok();
        let context = thread
            .context(system_info, misc.as_ref())
            .ok_or("No thread context found in minidump")?;

        match &context.raw {
            MinidumpRawContext::X86(raw) => {
                let mut regs = Regs64::default();
                let mut flags = Flags::new();
                regs.dr0 = raw.dr0 as u64;
                regs.dr1 = raw.dr1 as u64;
                regs.dr2 = raw.dr2 as u64;
                regs.dr3 = raw.dr3 as u64;
                regs.dr6 = raw.dr6 as u64;
                regs.dr7 = raw.dr7 as u64;
                regs.set_eax(raw.eax as u64);
                regs.set_ebx(raw.ebx as u64);
                regs.set_ecx(raw.ecx as u64);
                regs.set_edx(raw.edx as u64);
                regs.set_esi(raw.esi as u64);
                regs.set_edi(raw.edi as u64);
                regs.set_ebp(raw.ebp as u64);
                regs.set_esp(raw.esp as u64);
                regs.set_eip(raw.eip as u64);
                regs.fs = raw.fs as u64;
                regs.gs = raw.gs as u64;
                flags.load(raw.eflags);
                Ok(ExtractedContext::X86 { regs, flags })
            }
            MinidumpRawContext::Amd64(raw) => {
                let mut regs = Regs64::default();
                let mut flags = Flags::new();
                regs.dr0 = raw.dr0;
                regs.dr1 = raw.dr1;
                regs.dr2 = raw.dr2;
                regs.dr3 = raw.dr3;
                regs.dr6 = raw.dr6;
                regs.dr7 = raw.dr7;
                regs.rax = raw.rax;
                regs.rbx = raw.rbx;
                regs.rcx = raw.rcx;
                regs.rdx = raw.rdx;
                regs.rsi = raw.rsi;
                regs.rdi = raw.rdi;
                regs.rbp = raw.rbp;
                regs.rsp = raw.rsp;
                regs.rip = raw.rip;
                regs.r8 = raw.r8;
                regs.r9 = raw.r9;
                regs.r10 = raw.r10;
                regs.r11 = raw.r11;
                regs.r12 = raw.r12;
                regs.r13 = raw.r13;
                regs.r14 = raw.r14;
                regs.r15 = raw.r15;
                regs.fs = raw.fs as u64;
                regs.gs = raw.gs as u64;
                flags.load(raw.eflags);
                Ok(ExtractedContext::X86 { regs, flags })
            }
            MinidumpRawContext::Arm64(raw) => {
                let mut regs = RegsAarch64::new();
                for i in 0..31 {
                    regs.x[i] = raw.iregs[i];
                }
                regs.sp = raw.sp;
                regs.pc = raw.pc;
                regs.nzcv.from_u64(raw.cpsr as u64);
                regs.fpcr = raw.fpcr as u64;
                regs.fpsr = raw.fpsr as u64;
                for i in 0..32 {
                    regs.v[i] = raw.float_regs[i];
                }
                Ok(ExtractedContext::AArch64 { regs })
            }
            MinidumpRawContext::OldArm64(raw) => {
                let mut regs = RegsAarch64::new();
                for i in 0..31 {
                    regs.x[i] = raw.iregs[i];
                }
                regs.sp = raw.sp;
                regs.pc = raw.pc;
                regs.nzcv.from_u64(raw.cpsr as u64);
                regs.fpcr = raw.fpcr as u64;
                regs.fpsr = raw.fpsr as u64;
                for i in 0..32 {
                    regs.v[i] = raw.float_regs[i];
                }
                Ok(ExtractedContext::AArch64 { regs })
            }
            _ => Err("Unsupported minidump CPU context".into()),
        }
    }

    pub fn from_minidump_file(path: &str) -> Result<Emu, Box<dyn Error>> {
        let dump = Minidump::read_path(path)?;

        let system_info = dump.get_stream::<MinidumpSystemInfo>()?;

        let arch = match system_info.cpu {
            Cpu::X86 => Arch::X86,
            Cpu::X86_64 => Arch::X86_64,
            Cpu::Arm64 => Arch::Aarch64,
            _ => Arch::X86,
        };

        let extracted = Self::extract_thread_context(&dump, &system_info)?;
        let modules = dump.get_stream::<MinidumpModuleList>().unwrap_or_default();
        let memory = dump.get_memory().unwrap_or_default();
        let memory_info = dump.get_stream::<MinidumpMemoryInfoList>().ok();
        let maps =
            Self::extract_memory_maps(&memory, memory_info.as_ref(), &modules, arch.is_64bits())?;

        let mut serializable_emu = SerializableEmu::default_for_arch(arch);
        serializable_emu.set_maps(maps);
        serializable_emu.cfg.arch = arch;

        match extracted {
            ExtractedContext::X86 { regs, flags } => {
                serializable_emu.set_regs(regs);
                serializable_emu.set_flags(flags);
            }
            ExtractedContext::AArch64 { regs } => {
                serializable_emu.set_regs_aarch64(regs);
            }
        }

        serializable_emu.os = match system_info.os {
            Os::Windows => OperatingSystem::Windows,
            Os::Linux => OperatingSystem::Linux,
            Os::MacOs => OperatingSystem::MacOS,
            _ => OperatingSystem::Windows,
        };

        let mut emu = serializable_emu.try_into()?;
        if let Some(module) = modules.main_module() {
            Self::restore_main_module(&mut emu, module, &memory);
        }
        Ok(emu)
    }
}
