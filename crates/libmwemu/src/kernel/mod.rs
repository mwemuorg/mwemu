//! Kernel-mode emulation: running pieces of a driver instead of a program.
//!
//! A driver is not a process. There is no libc, no PEB, no dynamic loader and
//! no entry point that "runs" — it is a relocatable object the OS links into
//! its own address space and then calls back into. So this subsystem provides
//! the three things a driver actually needs and a user-mode target does not:
//!
//! 1. **A linker.** `.ko` / `.sys` images are ET_REL / COFF objects; their
//!    sections must be placed and their relocations applied before anything can
//!    execute. ELF parsing stays in `rs-header`; the placement policy is in
//!    [`layout`].
//! 2. **A kernel to call.** Every imported symbol gets a stub address in a
//!    synthetic "kernel text" region. A call landing there is intercepted and
//!    routed to a Rust implementation, the same trick the winapi layer uses.
//! 3. **An allocator with a memory.** Driver bugs are lifetime bugs, so the
//!    slab is modelled explicitly: chunks are tracked, freed chunks go to
//!    quarantine instead of being recycled, and [`guard`] reports what touches
//!    them. That is what makes a use-after-free observable rather than lucky.
//!
//! The per-OS API surfaces live in [`linux`], [`windows`] and [`macos`]; only
//! the symbol tables and the handlers differ, everything above is shared.

pub mod guard;
pub mod heap;
pub mod layout;
pub mod linux;
pub mod macos;
pub mod windows;

use std::collections::HashMap;

use rs_header::elf::relocatable::{RelSection, RelSymbol};

use crate::api::abi::set_integer_return;
use crate::api::abi::unix::UnixApi;
use crate::api::unix;
use crate::api::windows::policy::{self, ApiRoute};
use crate::arch::OperatingSystem;
use crate::arch::x86::regs::Regs64;
use crate::emu::Emu;
use crate::err::MwemuError;
use crate::kernel::guard::Finding;
use crate::kernel::heap::{KernelHeap, Region};
use crate::kernel::layout::{KernelLayout, STUB_SLOT};
use crate::maps::mem64::Permission;

pub type Handler = fn(&mut Emu, &str);

pub struct HandlerRegistry {
    pub names: &'static [&'static str],
    resolve: fn(&str) -> Option<Handler>,
}

impl HandlerRegistry {
    pub fn find(&self, name: &str) -> Option<Handler> {
        (self.resolve)(name)
    }
}

// Keep exact names and guarded partial models in the same declaration as lookup.
macro_rules! kernel_handlers {
    (
        $($($name:literal)|+ => $handler:path,)*
        $(guarded { $($predicate:path => $guarded:path,)* })?
    ) => {
        $crate::kernel::HandlerRegistry {
            names: &[$($($name,)+)*],
            resolve: |name| match name {
                $($($name)|+ => Some($handler),)*
                $($(name if $predicate(name) => Some($guarded),)*)?
                _ => None,
            },
        }
    };
}

pub(crate) use kernel_handlers;

fn return_zero(emu: &mut Emu, _symbol: &str) {
    set_integer_return(emu, 0);
}

fn return_one(emu: &mut Emu, _symbol: &str) {
    set_integer_return(emu, 1);
}

fn ignore_call(_emu: &mut Emu, _symbol: &str) {}

/// Which kernel's API surface a loaded driver targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KernelOs {
    Linux,
    Windows,
    MacOS,
}

impl KernelOs {
    pub fn label(self) -> &'static str {
        match self {
            KernelOs::Linux => "linux",
            KernelOs::Windows => "windows",
            KernelOs::MacOS => "macos",
        }
    }
}

/// A loaded driver image.
#[derive(Debug, Default)]
pub struct ModuleImage {
    pub name: String,
    pub base: u64,
    pub size: u64,
    /// Module entry point (`init_module` / `DriverEntry` / kext start).
    pub init: Option<u64>,
    /// Module teardown (`cleanup_module` / unload routine).
    pub exit: Option<u64>,
    pub sections: Vec<RelSection>,
    pub symbols: Vec<RelSymbol>,
    /// Imports the kernel surface does not implement yet.
    pub unresolved: Vec<String>,
}

impl ModuleImage {
    /// Address of a symbol the module defines — how a caller reaches an ioctl
    /// handler, a file operation, or any other function to drive directly.
    pub fn symbol(&self, name: &str) -> Option<u64> {
        self.symbols
            .iter()
            .filter(|s| s.name == name)
            .max_by_key(|s| s.is_global)
            .map(|s| s.addr)
    }

    /// Is `addr` inside the placed module image at all?
    pub fn contains(&self, addr: u64) -> bool {
        self.size != 0 && addr >= self.base && addr < self.base + self.size
    }

    /// Permission of the section `addr` falls in, if any. Section-based rather
    /// than symbol-based so it works on a stripped module with no local symbols.
    fn section_perm_at(&self, addr: u64) -> Option<rs_header::elf::Perm> {
        self.sections
            .iter()
            .find(|s| s.size != 0 && addr >= s.addr && addr < s.addr + s.size)
            .map(|s| s.perm)
    }

    /// `addr` points into the module's executable text — i.e. it is a plausible
    /// callback (a `.probe`, `.remove`, `.ioctl` function pointer).
    pub fn is_module_text(&self, addr: u64) -> bool {
        self.section_perm_at(addr)
            .map(|p| p.execute)
            .unwrap_or(false)
    }

    /// `addr` points into the module's non-executable data — i.e. a plausible
    /// table pointer (an `id_table`, an ops struct, a string).
    pub fn is_module_data(&self, addr: u64) -> bool {
        self.section_perm_at(addr)
            .map(|p| p.read && !p.execute)
            .unwrap_or(false)
    }

    /// Name of the function symbol that starts exactly at `addr`, if any.
    pub fn func_name_at(&self, addr: u64) -> Option<&str> {
        self.symbols
            .iter()
            .find(|s| s.is_func && s.addr == addr && !s.name.is_empty())
            .map(|s| s.name.as_str())
    }
}

/// A driver ops struct captured at `*_register_driver` time.
///
/// Registering a driver is the moment the module hands the kernel its entry
/// points — `.probe`, its `id_table`, its teardown. `init` almost never does
/// anything else interesting, so capturing the struct here is what makes the
/// *real* `probe` reachable afterwards instead of a name-guessed one.
#[derive(Debug, Clone)]
pub struct RegisteredDriver {
    /// Bus the driver registered on: `usb`, `pci`, `platform`, `i2c`, ...
    pub bus: String,
    /// Driver name, if one could be read from the struct.
    pub name: String,
    /// Pointer to the ops struct the module passed (`struct usb_driver *`, ...).
    pub struct_ptr: u64,
    /// Resolved `.probe` entry point inside the module, or 0 if none was found.
    pub probe: u64,
    /// Symbol name of `probe`, when the module keeps one.
    pub probe_name: String,
    /// Resolved `id_table` pointer inside the module, or 0 if none was found.
    pub id_table: u64,
}

/// A `kmem_cache` created by the driver.
#[derive(Debug, Clone)]
pub struct KmemCache {
    pub handle: u64,
    pub name: String,
    pub obj_size: u64,
}

/// A callback the driver postponed: a work item, a timer, an RCU callback.
///
/// Deferred frees are the shape of most kernel use-after-free bugs, so these
/// are queued rather than run inline — the gap between "queued" and "drained"
/// is the window the bug lives in.
#[derive(Debug, Clone)]
pub struct DeferredCall {
    /// What queued it: `work`, `delayed_work`, `timer`, `rcu`.
    pub kind: String,
    /// Callback address inside the module.
    pub func: u64,
    /// Arguments the callback receives, in calling-convention order.
    pub args: Vec<u64>,
}

/// One privileged operation an emulated driver performed.
///
/// A BYOVD (bring-your-own-vulnerable-driver) hunt is a search for exactly
/// these: an IOCTL that reaches an MSR write, a port write, a physical-memory
/// mapping or a copy from arbitrary physical memory is the primitive. They are
/// logged, not blocked, so one run shows which request reaches which primitive.
#[derive(Debug, Clone)]
pub struct PrivilegedOp {
    /// `rdmsr`, `wrmsr`, `in`, `out`, `map_io_space`, `phys_read`, ...
    pub kind: &'static str,
    /// Instruction that performed it (inside the driver or a kernel stub).
    pub rip: u64,
    /// Emulation step.
    pub pos: u64,
    /// MSR index, port number or physical address.
    pub addr: u64,
    /// Value written, or value returned for a read.
    pub value: u64,
    /// Access width in bytes (0 when not meaningful).
    pub size: u64,
}

impl PrivilegedOp {
    pub fn report(&self) -> String {
        match self.kind {
            "rdmsr" => format!(
                "rdmsr 0x{:x} -> 0x{:x}  at 0x{:x} (step {})",
                self.addr, self.value, self.rip, self.pos
            ),
            "wrmsr" => format!(
                "wrmsr 0x{:x} <- 0x{:x}  at 0x{:x} (step {})",
                self.addr, self.value, self.rip, self.pos
            ),
            "in" => format!(
                "in  port 0x{:x} ({} B) -> 0x{:x}  at 0x{:x} (step {})",
                self.addr, self.size, self.value, self.rip, self.pos
            ),
            "out" => format!(
                "out port 0x{:x} ({} B) <- 0x{:x}  at 0x{:x} (step {})",
                self.addr, self.size, self.value, self.rip, self.pos
            ),
            "pci_read" | "pci_write" => format!(
                "{} bus {} slot 0x{:x} offset 0x{:x} ({} B) value=0x{:x}  at 0x{:x} (step {})",
                self.kind,
                (self.addr >> 24) & 0xff,
                (self.addr >> 8) & 0xffff,
                self.addr & 0xff,
                self.size,
                self.value,
                self.rip,
                self.pos
            ),
            _ => format!(
                "{} phys=0x{:x} size=0x{:x} value=0x{:x}  at 0x{:x} (step {})",
                self.kind, self.addr, self.size, self.value, self.rip, self.pos
            ),
        }
    }
}

/// Everything the emulated kernel owns for one run.
#[derive(Debug)]
pub struct KernelEnv {
    pub os: KernelOs,
    pub layout: KernelLayout,
    pub heap: KernelHeap,
    pub module: ModuleImage,
    pub findings: Vec<Finding>,
    /// Stub address -> imported symbol name.
    pub stub_by_addr: HashMap<u64, String>,
    /// Imported symbol name -> stub address.
    pub stub_by_name: HashMap<String, u64>,
    /// Imported *data* symbol name -> address in the kernel data region.
    pub data_by_name: HashMap<String, u64>,
    /// Lines the driver emitted through printk / DbgPrint / IOLog.
    pub log: Vec<String>,
    /// Caches created through `kmem_cache_create`, keyed by handle.
    pub caches: HashMap<u64, KmemCache>,
    /// Set by `--memory-guard` on a user-mode binary: the env only carries
    /// the allocation ledger and must not take over control flow.
    pub ledger_only: bool,
    /// Imported symbols that were called but have no implementation.
    pub unimplemented: Vec<String>,
    /// Callbacks queued by the driver and not run yet.
    pub deferred: Vec<DeferredCall>,
    /// Driver ops structs captured at `*_register_driver` time.
    pub registered_drivers: Vec<RegisteredDriver>,
    /// Device register file: address -> value. Backs vendor register I/O that
    /// does not go through a mapped MMIO window — chiefly USB control transfers,
    /// where a driver's `read32(addr)` / `write32(addr, val)` are control
    /// messages, not memory accesses. Writes store here and reads return the
    /// stored value (default 0), so a driver's write-then-read-back init
    /// sequences stay coherent; a harness preloads chip-ID / version registers
    /// so device-detection passes.
    pub registers: HashMap<u64, u64>,
    /// Allocations attempted so far (fault-injection counter).
    pub alloc_count: u64,
    /// If set, the allocation whose 0-based index equals this returns NULL,
    /// modelling a kmalloc failure so a driver's error/cleanup path runs.
    pub fail_alloc_index: Option<u64>,
    /// Privileged operations the driver performed (MSR, port I/O, physical
    /// memory), in order. See [`PrivilegedOp`].
    pub privops: Vec<PrivilegedOp>,
    /// Model-specific registers: index -> value. Writes store, reads return
    /// the stored value (default 0), so a driver's write-then-read-back of an
    /// MSR stays coherent.
    pub msrs: HashMap<u32, u64>,
    /// I/O ports: port -> last value written (reads return it, default 0).
    pub ports: HashMap<u16, u64>,
    /// Windows-specific object state (driver object, devices, handles).
    pub win: windows::WinEnv,
    /// Instructions one `kernel_call` may execute before it is abandoned.
    /// A driver polling a device register or an MSR bit that never changes
    /// would otherwise spin forever; 0 disables the budget.
    pub call_budget: u64,
    /// Why the current kernel call ended abnormally (bugcheck, fast-fail,
    /// unhandled exception, raised status). Taken by `kernel_call`, which
    /// turns it into an error instead of a return value.
    pub abort: Option<String>,
    next_stub: u64,
    next_data: u64,
}

impl KernelEnv {
    pub fn new(os: KernelOs) -> KernelEnv {
        let layout = KernelLayout::for_os(os);
        KernelEnv {
            os,
            layout,
            heap: KernelHeap::new(
                layout.heap_base,
                layout.heap_size,
                layout.vmalloc_base,
                layout.vmalloc_size,
            ),
            module: ModuleImage::default(),
            findings: Vec::new(),
            stub_by_addr: HashMap::new(),
            stub_by_name: HashMap::new(),
            data_by_name: HashMap::new(),
            log: Vec::new(),
            caches: HashMap::new(),
            ledger_only: false,
            unimplemented: Vec::new(),
            deferred: Vec::new(),
            registered_drivers: Vec::new(),
            registers: HashMap::new(),
            alloc_count: 0,
            fail_alloc_index: None,
            privops: Vec::new(),
            msrs: HashMap::new(),
            ports: HashMap::new(),
            win: windows::WinEnv::default(),
            call_budget: 5_000_000,
            abort: None,
            next_stub: layout.stub_base,
            next_data: layout.data_base,
        }
    }

    /// Name of the kernel API a stub address stands for.
    pub fn symbol_at(&self, addr: u64) -> Option<&str> {
        self.stub_by_addr.get(&addr).map(|s| s.as_str())
    }
}

impl Emu {
    /// Bring up the emulated kernel address space: stub area, data area and a
    /// kernel stack. Idempotent per emulator instance.
    pub fn kernel_init(&mut self, os: KernelOs) {
        let layout = KernelLayout::for_os(os);

        // Stub area: every slot is a lone `ret`. Calls here are intercepted
        // before a byte executes, but a stub reached some other way (a stale
        // function pointer, say) must still unwind cleanly instead of running
        // into the next symbol's slot.
        if self.maps.get_map_by_name("kernel.stubs").is_none() {
            match self.maps.create_map(
                "kernel.stubs",
                layout.stub_base,
                layout.stub_size,
                Permission::READ_EXECUTE,
            ) {
                Ok(stubs) => {
                    let base = stubs.get_base();
                    let filler = vec![0xc3u8; layout.stub_size as usize];
                    stubs.force_write_bytes(base, &filler);
                }
                Err(e) => {
                    log::error!("cannot create kernel.stubs map: {}", e);
                    return;
                }
            }
        }

        if self.maps.get_map_by_name("kernel.retpad").is_none() {
            match self.maps.create_map(
                "kernel.retpad",
                layout.retpad(),
                0x1000,
                Permission::READ_EXECUTE,
            ) {
                Ok(pad) => {
                    let base = pad.get_base();
                    pad.force_write_bytes(base, &[0xf4u8; 0x1000]);
                }
                Err(e) => {
                    log::error!("cannot create kernel.retpad map: {}", e);
                    return;
                }
            }
        }

        if self.maps.get_map_by_name("kernel.data").is_none()
            && let Err(e) = self.maps.create_map(
                "kernel.data",
                layout.data_base,
                layout.data_size,
                Permission::READ_WRITE,
            )
        {
            log::error!("cannot create kernel.data map: {}", e);
            return;
        }

        if self.maps.get_map_by_name("kernel.stack").is_none()
            && let Err(e) = self.maps.create_map(
                "kernel.stack",
                layout.stack_base,
                layout.stack_size,
                Permission::READ_WRITE,
            )
        {
            log::error!("cannot create kernel.stack map: {}", e);
            return;
        }

        // Start mid-stack: kernel code both pushes and, through our API stubs,
        // occasionally reads a little above the current frame.
        let sp = layout.stack_base + layout.stack_size / 2;
        if self.cfg.arch.is_aarch64() {
            self.regs_aarch64_mut().sp = sp;
        } else {
            self.regs_mut().rsp = sp;
            self.regs_mut().rbp = sp;
        }

        self.kernel = Some(Box::new(KernelEnv::new(os)));
        self.kernel_guard = true;
        self.os = match os {
            KernelOs::Linux => OperatingSystem::Linux,
            KernelOs::Windows => OperatingSystem::Windows,
            KernelOs::MacOS => OperatingSystem::MacOS,
        };
    }

    /// Bring up just the heap ledger for userspace memory-safety analysis.
    ///
    /// Unlike `kernel_init` this does not create a stub area, kernel stack or
    /// module image — those belong to driver emulation. It only creates the
    /// `KernelEnv` with its heap so that `kernel_alloc`/`kernel_free` and the
    /// per-access guard in `operands.rs` work for intercepted `malloc`/`free`.
    pub fn memory_guard_init(&mut self) {
        if self.kernel.is_some() {
            return;
        }
        let os = match self.os {
            OperatingSystem::Linux => KernelOs::Linux,
            OperatingSystem::MacOS => KernelOs::MacOS,
            _ => KernelOs::Windows,
        };
        let mut env = KernelEnv::new(os);
        env.ledger_only = true;
        if !self.cfg.arch.is_64bits() {
            // User-mode guarded allocations must fit in guest pointers.
            env.heap = KernelHeap::new(0x6000_0000, 0x1000_0000, 0x7000_0000, 0x0800_0000);
        }
        self.kernel = Some(Box::new(env));
        self.kernel_guard = true;
    }

    /// Address standing for an imported kernel *function*, allocating a stub
    /// slot the first time the symbol is seen.
    pub fn kernel_stub_for(&mut self, name: &str) -> Option<u64> {
        let kernel = self.kernel.as_mut()?;
        if let Some(addr) = kernel.stub_by_name.get(name) {
            return Some(*addr);
        }
        let addr = kernel.next_stub;
        if addr + STUB_SLOT > kernel.layout.stub_base + kernel.layout.stub_size {
            log::error!("kernel stub area exhausted, cannot import {}", name);
            return None;
        }
        kernel.next_stub += STUB_SLOT;
        kernel.stub_by_name.insert(name.to_string(), addr);
        kernel.stub_by_addr.insert(addr, name.to_string());
        Some(addr)
    }

    /// Address standing for an imported kernel *variable* (`jiffies`,
    /// `kmalloc_caches`, …), backed by zeroed storage in the data region.
    pub fn kernel_data_for(&mut self, name: &str, size: u64) -> Option<u64> {
        let kernel = self.kernel.as_mut()?;
        if let Some(addr) = kernel.data_by_name.get(name) {
            return Some(*addr);
        }
        let addr = kernel.next_data.next_multiple_of(16);
        if addr + size > kernel.layout.data_base + kernel.layout.data_size {
            log::error!("kernel data area exhausted, cannot import {}", name);
            return None;
        }
        kernel.next_data = addr + size;
        kernel.data_by_name.insert(name.to_string(), addr);
        Some(addr)
    }

    /// Resolve one import of a driver image to an address in the emulated
    /// kernel: readable storage for a variable, an interceptable stub for a
    /// function. This is the emulator's `resolve_symbol()`.
    pub fn kernel_resolve_import(&mut self, name: &str) -> Option<u64> {
        let os = self.kernel.as_ref()?.os;
        let data_size = match os {
            KernelOs::Linux => linux::data_symbol_size(name),
            KernelOs::Windows => windows::data_symbol_size(name),
            // The XNU surface imports data through the image's fixups rather
            // than by name, so nothing is classified here yet; a function stub
            // is the safe default.
            KernelOs::MacOS => None,
        };
        match data_size {
            Some(size) => {
                let addr = self.kernel_data_for(name, size)?;
                if os == KernelOs::Windows {
                    windows::init_data_symbol(self, name, addr);
                }
                Some(addr)
            }
            None => self.kernel_stub_for(name),
        }
    }

    /// Queue a callback the driver postponed.
    pub fn kernel_defer(&mut self, call: DeferredCall) {
        if call.func == 0 {
            return;
        }
        log::info!(
            "kernel: queued {} callback 0x{:x}({:x?})",
            call.kind,
            call.func,
            call.args
        );
        if let Some(kernel) = self.kernel.as_mut() {
            kernel.deferred.push(call);
        }
    }

    /// Run every queued callback, in the order they were queued.
    ///
    /// Callbacks may queue more work, so the queue is drained rather than
    /// iterated; the bound stops a driver that re-arms a timer forever.
    /// Arm allocation-failure injection: the allocation at this 0-based index
    /// returns NULL, forcing the driver down its error/cleanup path. None
    /// disables injection.
    pub fn kernel_set_fail_alloc(&mut self, idx: Option<u64>) {
        if let Some(k) = self.kernel.as_mut() {
            k.fail_alloc_index = idx;
        }
    }

    /// How many allocations the driver has attempted (for picking a fail index).
    pub fn kernel_alloc_count(&self) -> u64 {
        self.kernel.as_ref().map(|k| k.alloc_count).unwrap_or(0)
    }

    pub fn kernel_run_deferred(&mut self) -> usize {
        const MAX_ROUNDS: usize = 64;
        let mut ran = 0;
        for _ in 0..MAX_ROUNDS {
            let Some(call) = self.kernel.as_mut().and_then(|k| {
                if k.deferred.is_empty() {
                    None
                } else {
                    Some(k.deferred.remove(0))
                }
            }) else {
                break;
            };
            log::info!(
                "kernel: running {} callback 0x{:x}({:x?})",
                call.kind,
                call.func,
                call.args
            );
            if let Err(e) = self.kernel_call(call.func, &call.args) {
                log::warn!("kernel: {} callback failed: {}", call.kind, e);
            }
            ran += 1;
        }
        ran
    }

    /// Hand out a chunk from an emulated kernel allocator: reserve the address,
    /// map it, optionally zero it, and record its provenance.
    pub fn kernel_alloc(
        &mut self,
        region: Region,
        req_size: u64,
        cache: &str,
        api: &str,
        zeroed: bool,
    ) -> u64 {
        let pos = self.pos;
        let rip = self.pc();
        let Some(kernel) = self.kernel.as_mut() else {
            return 0;
        };
        // Fault injection: model a kmalloc that returns NULL, so the driver's
        // error-handling / cleanup path runs — that is where most driver
        // double-frees and use-after-frees live.
        let this_idx = kernel.alloc_count;
        kernel.alloc_count += 1;
        if kernel.fail_alloc_index == Some(this_idx) {
            log::info!("{}: injected allocation failure at index {}", api, this_idx);
            return 0;
        }
        let Some(chunk) = kernel
            .heap
            .record_alloc(region, req_size, cache, api, pos, rip)
        else {
            log::warn!("{}: {} region exhausted", api, region.label());
            return 0;
        };
        let (addr, size, map_name) = (chunk.addr, chunk.size, chunk.map_name.clone());

        let mem = match self
            .maps
            .create_map(&map_name, addr, size, Permission::READ_WRITE)
        {
            Ok(m) => m,
            Err(e) => {
                log::error!("cannot map kernel allocation: {}", e);
                return 0;
            }
        };
        if zeroed {
            mem.write_bytes(addr, &vec![0u8; size as usize]);
        } else {
            // Uninitialised slab memory is not zero on a real kernel; a
            // recognisable pattern (SLUB's POISON_INUSE) makes a
            // use-before-init obvious in a dump.
            mem.write_bytes(addr, &vec![0x5au8; size as usize]);
        }
        addr
    }

    /// Return a chunk to the emulated allocator: quarantine it, poison it, and
    /// report a double or invalid free.
    ///
    /// The map is deliberately kept. A real slab would recycle the memory
    /// immediately, which is exactly what hides use-after-free; keeping the
    /// chunk mapped and poisoned lets execution continue so the whole misuse
    /// chain shows up in one run.
    pub fn kernel_free(&mut self, ptr: u64, api: &str) -> bool {
        if ptr == 0 {
            return true; // kfree(NULL) is legal, like free(NULL)
        }
        let pos = self.pos;
        let rip = self.pc();

        let Some(kernel) = self.kernel.as_ref() else {
            return false;
        };

        let Some(idx) = kernel.heap.index_of_base(ptr) else {
            // Not the base of any chunk: either an interior pointer (which the
            // real allocator would also reject) or something that never came
            // from us.
            let origin = kernel
                .heap
                .chunk_at(ptr)
                .map(guard::ChunkOrigin::from)
                .unwrap_or_default();
            self.kernel_report(guard::FindingKind::InvalidFree, rip, ptr, 0, origin);
            return false;
        };

        let chunk = kernel.heap.get(idx);
        if chunk.is_freed() {
            let origin = guard::ChunkOrigin::from(chunk);
            self.kernel_report(guard::FindingKind::DoubleFree, rip, ptr, 0, origin);
            return false;
        }
        let (addr, size) = (chunk.addr, chunk.size);

        let Some(kernel) = self.kernel.as_mut() else {
            log::error!("kernel_free: kernel env not present");
            return false;
        };
        kernel.heap.record_free(idx, api, pos, rip);

        // SLUB's POISON_FREE: freed memory reads back as 0x6b6b6b6b, the value
        // that shows up in a real kernel oops when a stale pointer is used.
        if let Some(mem) = self.maps.get_mem_by_addr_mut(addr) {
            mem.force_write_bytes(addr, &vec![0x6bu8; size as usize]);
        }
        true
    }

    /// Handle a control transfer while a driver is loaded.
    ///
    /// Returns true when execution has been redirected (the caller must stop
    /// decoding at the old address). Anything inside the module image is left
    /// alone; only the synthetic kernel text is intercepted.
    pub fn kernel_set_pc(&mut self, addr: u64) -> bool {
        let Some(kernel) = self.kernel.as_ref() else {
            return false;
        };
        if !kernel.layout.is_stub(addr) {
            if !self.maps.is_mapped(addr) {
                // Control flow left the kernel entirely. When every byte of the
                // target is the slab free poison, the pointer was read out of a
                // quarantined object — the payoff of a use-after-free, and worth
                // reporting as one rather than as a generic bad branch.
                if guard::is_free_poison(addr) {
                    let rip = self.pc();
                    self.kernel_report(
                        guard::FindingKind::FreedFunctionPointerCall,
                        rip,
                        addr,
                        0,
                        guard::ChunkOrigin::default(),
                    );
                } else {
                    log::error!(
                        "kernel: branch to unmapped address 0x{:x} from 0x{:x}",
                        addr,
                        self.pc()
                    );
                }
                self.stop();
                self.force_break = true;
                return true;
            }
            // Inside the driver's own image (or its data): ordinary flow.
            if self.cfg.arch.is_aarch64() {
                self.regs_aarch64_mut().pc = addr;
            } else {
                self.regs_mut().rip = addr;
            }
            return true;
        }

        let os = kernel.os;
        let symbol = kernel.symbol_at(addr).unwrap_or("<unknown>").to_string();
        if self.api_stopped() {
            return true;
        }

        // Retpoline thunks are a jump, not a call: they transfer to the
        // register instead of returning, so they must be handled before the
        // return address is consumed.
        if let Some(reg) = symbol.strip_prefix("__x86_indirect_thunk_") {
            return self.kernel_indirect_thunk(reg);
        }

        if self.cfg.verbose >= 1 {
            log::info!(
                "{}** {} kernel API: {} {}",
                self.colors.light_red,
                self.pos,
                symbol,
                self.colors.nc
            );
        }

        let (previous_windows, previous_unix) = if os == KernelOs::Windows {
            let previous = self.api_policy.entry.take();
            policy::begin_call(self, "windows-kernel", &symbol, addr, ApiRoute::Kernel);
            if !policy::consume_return(self) {
                return true;
            }
            (previous, None)
        } else {
            let library = format!("{}-kernel", os.label());
            let previous = unix::begin_call(self, &library, &symbol, addr);
            if !unix::consume_return(self) {
                return true;
            }
            (None, previous)
        };

        let handled = match os {
            KernelOs::Linux => linux::gateway(&symbol, self),
            KernelOs::Windows => windows::gateway(&symbol, self),
            KernelOs::MacOS => macos::gateway(&symbol, self),
        };
        if self.api_stopped() {
            return true;
        }

        if !handled {
            if let Some(kernel) = self.kernel.as_mut()
                && !kernel.unimplemented.iter().any(|s| s == &symbol)
            {
                kernel.unimplemented.push(symbol.clone());
            }
            if os == KernelOs::Windows && !self.cfg.skip_unimplemented {
                policy::unsupported(self, "windows-kernel", &symbol, addr);
            } else if os == KernelOs::Windows {
                log::warn!(
                    "kernel API {} is not implemented — returning 0 and continuing",
                    symbol
                );
                self.regs_mut().rax = 0;
            } else {
                log::warn!(
                    "kernel API {} is not implemented — returning 0 and continuing",
                    symbol
                );
                let call = UnixApi;
                call.set_return(self, 0);
            }
        }
        if os == KernelOs::Windows {
            policy::finish_call(self);
            if !self.api_policy.stopped() {
                self.api_policy.entry = previous_windows;
            }
        } else if !self.unix_api.stopped() {
            unix::end_call(self, previous_unix);
        }

        self.force_break = true;
        true
    }

    /// `__x86_indirect_thunk_<reg>`: a retpoline that jumps to the register.
    fn kernel_indirect_thunk(&mut self, reg: &str) -> bool {
        let target = match reg {
            "rax" => self.regs().rax,
            "rbx" => self.regs().rbx,
            "rcx" => self.regs().rcx,
            "rdx" => self.regs().rdx,
            "rsi" => self.regs().rsi,
            "rdi" => self.regs().rdi,
            "rbp" => self.regs().rbp,
            "r8" => self.regs().r8,
            "r9" => self.regs().r9,
            "r10" => self.regs().r10,
            "r11" => self.regs().r11,
            "r12" => self.regs().r12,
            "r13" => self.regs().r13,
            "r14" => self.regs().r14,
            "r15" => self.regs().r15,
            other => {
                log::warn!("unsupported retpoline thunk register {}", other);
                return false;
            }
        };
        // A call through a freed object's function pointer is the payoff of a
        // use-after-free; attribute it before transferring control.
        self.kernel_check_call_target(target);
        self.regs_mut().rip = target;
        self.force_break = true;
        true
    }

    /// Flag an indirect branch whose target was read out of quarantined memory.
    pub fn kernel_check_call_target(&mut self, target: u64) {
        let rip = self.pc();
        let origin = match self.kernel.as_ref() {
            Some(k) => match k.heap.chunk_at(target) {
                Some(c) if c.is_freed() => guard::ChunkOrigin::from(c),
                _ => return,
            },
            None => return,
        };
        self.kernel_report(
            guard::FindingKind::FreedFunctionPointerCall,
            rip,
            target,
            0,
            origin,
        );
    }

    /// Call into driver code with the kernel's calling convention.
    ///
    /// Linux and XNU kernel code is plain SysV / AAPCS64; a Windows driver uses
    /// the Microsoft x64 convention, the same one user-mode PE code uses.
    pub fn kernel_call(&mut self, addr: u64, args: &[u64]) -> Result<u64, MwemuError> {
        self.check_api_stop()?;
        // Return to the pad so the callee's `ret` lands on a mapped address
        // that ends the run cleanly.
        if let Some(kernel) = self.kernel.as_ref() {
            let retpad = kernel.layout.retpad();
            if self.cfg.arch.is_aarch64() {
                self.regs_aarch64_mut().pc = retpad;
            } else {
                self.regs_mut().rip = retpad;
            }
        }

        // A kernel call is a fresh entry into the driver: an earlier call that
        // ended in a bugcheck or fast-fail must not poison this one.
        self.process_terminated = false;
        if let Some(k) = self.kernel.as_mut() {
            k.abort = None;
        }

        // Per-call instruction budget, on top of whatever the caller set.
        let budget = self.kernel.as_ref().map(|k| k.call_budget).unwrap_or(0);
        let saved_limit = self.cfg.max_instructions;
        let limit = if budget == 0 {
            saved_limit
        } else {
            let mine = self.instruction_count.saturating_add(budget);
            Some(saved_limit.map_or(mine, |l| l.min(mine)))
        };
        self.cfg.max_instructions = limit;

        let result = if self.cfg.arch.is_aarch64() {
            self.aarch64_call64(addr, args)
        } else if matches!(self.kernel.as_ref().map(|k| k.os), Some(KernelOs::Windows)) {
            self.call64(addr, args)
        } else {
            self.linux_call64(addr, args)
        };

        self.cfg.max_instructions = saved_limit;
        if let Some(reason) = self.kernel.as_mut().and_then(|k| k.abort.take()) {
            self.process_terminated = false;
            return Err(MwemuError::new(&format!(
                "kernel call 0x{:x} aborted: {}",
                addr, reason
            )));
        }
        let exhausted = budget != 0
            && saved_limit != limit
            && limit.is_some_and(|l| self.instruction_count >= l);
        if exhausted {
            log::warn!(
                "kernel call 0x{:x} exceeded its budget of {} instructions at 0x{:x} — abandoned (a polling loop?)",
                addr,
                budget,
                self.pc()
            );
            return Err(MwemuError::new(&format!(
                "kernel call exceeded its budget of {} instructions at 0x{:x}",
                budget,
                self.pc()
            )));
        }
        result
    }

    /// End the current kernel call abnormally: a bugcheck, a fast-fail, an
    /// unhandled exception or a raised status. The run stops, the reason is
    /// logged and recorded, and `kernel_call` reports it as an error rather
    /// than returning whatever happened to be in `rax`.
    pub fn kernel_abort(&mut self, reason: String) {
        let pc = self.pc();
        let pos = self.pos;
        log::error!(
            "kernel: {} at 0x{:x} (step {}) — the call is aborted",
            reason,
            pc,
            pos
        );
        self.kernel_log_line(format!("ABORT: {}", reason));
        if let Some(k) = self.kernel.as_mut() {
            k.abort = Some(format!("{} at 0x{:x} (step {})", reason, pc, pos));
        }
        self.stop();
    }

    /// True while a driver (not just the user-mode heap ledger) is loaded.
    pub fn kernel_driver_active(&self) -> bool {
        self.kernel.as_ref().is_some_and(|k| !k.ledger_only)
    }

    /// Set the instruction budget of one `kernel_call` (0 = unlimited).
    pub fn kernel_set_call_budget(&mut self, instructions: u64) {
        if let Some(k) = self.kernel.as_mut() {
            k.call_budget = instructions;
        }
    }

    /// Turn the kernel API call being handled into a call of driver code.
    ///
    /// Some kernel APIs are "run this now on my behalf" (`KeIpiGenericCall`,
    /// `KeExpandKernelStackAndCallout`). Running the callback nested inside the
    /// gateway would need a re-entrant run loop; instead the stub becomes a
    /// tail call: the original return address goes back on the stack, the
    /// arguments go in the convention's registers, and execution continues in
    /// the callback, whose own `ret` returns to the driver with its result as
    /// the API's result. Only meaningful from inside a gateway handler.
    pub fn kernel_tail_call(&mut self, func: u64, args: &[u64]) {
        self.kernel_check_call_target(func);
        let ret = self.gateway_return;
        if self.cfg.arch.is_aarch64() {
            for (i, a) in args.iter().enumerate().take(8) {
                self.regs_aarch64_mut().x[i] = *a;
            }
            self.regs_aarch64_mut().x[30] = ret;
            self.regs_aarch64_mut().pc = func;
            return;
        }
        let windows = matches!(self.kernel.as_ref().map(|k| k.os), Some(KernelOs::Windows));
        let order: &[fn(&mut Regs64, u64)] = if windows {
            &[
                |r, v| r.rcx = v,
                |r, v| r.rdx = v,
                |r, v| r.r8 = v,
                |r, v| r.r9 = v,
            ]
        } else {
            &[
                |r, v| r.rdi = v,
                |r, v| r.rsi = v,
                |r, v| r.rdx = v,
                |r, v| r.rcx = v,
                |r, v| r.r8 = v,
                |r, v| r.r9 = v,
            ]
        };
        for (set, a) in order.iter().zip(args.iter()) {
            set(self.regs_mut(), *a);
        }
        self.stack_push64(ret);
        self.regs_mut().rip = func;
    }

    /// Record a privileged operation (MSR, port, physical memory access).
    pub fn kernel_privop(&mut self, kind: &'static str, addr: u64, value: u64, size: u64) {
        let rip = self.pc();
        let pos = self.pos;
        if self.cfg.verbose >= 1 {
            log::info!(
                "{}** {} privileged: {} addr=0x{:x} value=0x{:x} size={}{}",
                self.colors.light_purple,
                pos,
                kind,
                addr,
                value,
                size,
                self.colors.nc
            );
        }
        if let Some(k) = self.kernel.as_mut() {
            k.privops.push(PrivilegedOp {
                kind,
                rip,
                pos,
                addr,
                value,
                size,
            });
        }
    }

    /// Privileged operations recorded so far, in order.
    pub fn kernel_privops(&self) -> &[PrivilegedOp] {
        match self.kernel.as_ref() {
            Some(k) => &k.privops,
            None => &[],
        }
    }

    /// Model-specific register read (default 0 if never written or preset).
    pub fn kernel_msr_read(&mut self, index: u32) -> u64 {
        let v = self
            .kernel
            .as_ref()
            .and_then(|k| k.msrs.get(&index).copied())
            .unwrap_or(0);
        self.kernel_privop("rdmsr", index as u64, v, 8);
        v
    }

    /// Model-specific register write.
    pub fn kernel_msr_write(&mut self, index: u32, value: u64) {
        self.kernel_privop("wrmsr", index as u64, value, 8);
        if let Some(k) = self.kernel.as_mut() {
            k.msrs.insert(index, value);
        }
    }

    /// Preset an MSR so a driver's capability probe reads what it expects.
    pub fn kernel_set_msr(&mut self, index: u32, value: u64) {
        if let Some(k) = self.kernel.as_mut() {
            k.msrs.insert(index, value);
        }
    }

    /// I/O port read: returns the last value written to that port (default 0).
    pub fn kernel_port_in(&mut self, port: u16, size: u64) -> u64 {
        let mask = if size >= 8 {
            u64::MAX
        } else {
            (1u64 << (size * 8)) - 1
        };
        let v = self
            .kernel
            .as_ref()
            .and_then(|k| k.ports.get(&port).copied())
            .unwrap_or(0)
            & mask;
        self.kernel_privop("in", port as u64, v, size);
        v
    }

    /// I/O port write.
    pub fn kernel_port_out(&mut self, port: u16, value: u64, size: u64) {
        let mask = if size >= 8 {
            u64::MAX
        } else {
            (1u64 << (size * 8)) - 1
        };
        self.kernel_privop("out", port as u64, value & mask, size);
        if let Some(k) = self.kernel.as_mut() {
            k.ports.insert(port, value & mask);
        }
    }

    /// Preset an I/O port so a driver's device probe reads what it expects.
    pub fn kernel_set_port(&mut self, port: u16, value: u64) {
        if let Some(k) = self.kernel.as_mut() {
            k.ports.insert(port, value);
        }
    }

    /// Capture a driver ops struct handed to a `*_register_driver` call.
    ///
    /// `struct_ptr` is the first argument to (almost) every bus registration
    /// helper: `usb_register_driver(struct usb_driver *)`,
    /// `__pci_register_driver(struct pci_driver *, ...)`,
    /// `platform_driver_register(struct platform_driver *)`, and so on. The
    /// field layout differs per bus and per kernel build, so instead of baking
    /// in offsets we walk the struct and classify each qword by where it
    /// points: the first that lands in the module's *text* is the `.probe`
    /// callback, and the first that lands in the module's *data* is the
    /// `id_table`. That is layout-agnostic and survives a stripped module.
    ///
    /// Returns the resolved probe address (0 if none was found) and records the
    /// capture in [`KernelEnv::registered_drivers`].
    pub fn kernel_register_driver(&mut self, bus: &str, struct_ptr: u64) -> u64 {
        // Widest sane driver struct (struct pci_driver is ~0xd0) plus slack.
        const SCAN_BYTES: u64 = 0x120;

        let mut probe = 0u64;
        let mut probe_name = String::new();
        let mut id_table = 0u64;
        let mut name = String::new();

        if struct_ptr != 0 {
            let mut off = 0u64;
            while off < SCAN_BYTES {
                let Some(q) = self.maps.read_qword(struct_ptr + off) else {
                    break;
                };
                if q != 0
                    && let Some(kernel) = self.kernel.as_ref()
                {
                    let m = &kernel.module;
                    if probe == 0 && m.is_module_text(q) {
                        probe = q;
                        probe_name = m.func_name_at(q).unwrap_or("").to_string();
                    } else if id_table == 0 && m.is_module_data(q) {
                        // A data pointer into the module: candidate id_table.
                        // Skip if it is the driver's own name string (best
                        // effort — the name reads as printable ASCII).
                        let s = self.maps.read_string(q);
                        let looks_stringy = !s.is_empty()
                            && s.len() <= 40
                            && s.chars().all(|c| c.is_ascii_graphic() || c == ' ');
                        if looks_stringy && name.is_empty() {
                            name = s;
                        } else {
                            id_table = q;
                        }
                    }
                }
                off += 8;
            }
        }

        if let Some(kernel) = self.kernel.as_mut() {
            kernel.registered_drivers.push(RegisteredDriver {
                bus: bus.to_string(),
                name,
                struct_ptr,
                probe,
                probe_name,
                id_table,
            });
        }
        probe
    }

    /// Preload a device register (address -> value) before driving a probe.
    ///
    /// The generic reachability escape hatch: chip-ID / version registers a
    /// driver reads during device detection can be set here so detection passes,
    /// instead of teaching the harness a driver's internals. Config, not code.
    pub fn kernel_set_register(&mut self, addr: u64, value: u64) {
        if let Some(kernel) = self.kernel.as_mut() {
            kernel.registers.insert(addr, value);
        }
    }

    /// Current value of a device register (0 if never written or preset).
    pub fn kernel_get_register(&self, addr: u64) -> u64 {
        self.kernel
            .as_ref()
            .and_then(|k| k.registers.get(&addr).copied())
            .unwrap_or(0)
    }

    /// Model a vendor register transfer over a USB control message.
    ///
    /// `addr` is the vendor register address (the control message's `value`
    /// field for Realtek-style drivers). An IN transfer fills `buf` with the
    /// stored register (default 0); an OUT transfer stores `buf` back, keeping
    /// write-then-read-back coherent. `size` is clamped to 8 bytes (a register
    /// is 1/2/4/8 wide). Returns the byte count so the caller can pass it as the
    /// success return of `usb_control_msg`.
    pub fn kernel_usb_register_xfer(
        &mut self,
        addr: u64,
        buf: u64,
        size: u64,
        dir_in: bool,
    ) -> u64 {
        let n = size.min(8);
        if buf == 0 || n == 0 {
            return n;
        }
        if dir_in {
            let val = self.kernel_get_register(addr);
            let bytes = val.to_le_bytes();
            self.maps.write_bytes(buf, &bytes[..n as usize]);
            log::debug!("usb reg read  [{:#06x}] -> {:#x} ({} B)", addr, val, n);
        } else {
            let mut bytes = [0u8; 8];
            for (i, b) in bytes.iter_mut().enumerate().take(n as usize) {
                *b = self.maps.read_byte(buf + i as u64).unwrap_or(0);
            }
            let val = u64::from_le_bytes(bytes);
            self.kernel_set_register(addr, val);
            log::debug!("usb reg write [{:#06x}] <- {:#x} ({} B)", addr, val, n);
        }
        n
    }

    /// Driver ops structs captured during `init` (see [`kernel_register_driver`]).
    ///
    /// This is the reachability bridge: after `run_module_init`, a harness reads
    /// the real `.probe` and `id_table` from here and drives probe with a device
    /// whose id the driver will accept, instead of guessing an entry point.
    ///
    /// [`kernel_register_driver`]: Self::kernel_register_driver
    pub fn kernel_registered_drivers(&self) -> Vec<RegisteredDriver> {
        self.kernel
            .as_ref()
            .map(|k| k.registered_drivers.clone())
            .unwrap_or_default()
    }

    /// Append a line to the emulated kernel log (`dmesg`).
    pub fn kernel_log_line(&mut self, line: String) {
        log::info!(
            "{}[kernel] {}{}",
            self.colors.light_cyan,
            line,
            self.colors.nc
        );
        if let Some(kernel) = self.kernel.as_mut() {
            kernel.log.push(line);
        }
    }
}
