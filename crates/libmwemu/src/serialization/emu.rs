use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::io;
use std::sync::{Arc, atomic};

use iced_x86::Instruction;
use rand::SeedableRng as _;
use rand_chacha::ChaCha12Rng;
use serde::{Deserialize, Serialize};

use crate::api::banzai::Banzai;
use crate::api::unix::ApiState;
use crate::api::windows::policy::ApiPolicy;
use crate::arch::{Arch, OperatingSystem};
use crate::config::Config;
use crate::debug::breakpoint::Breakpoints;
use crate::eflags::Eflags;
use crate::emu::decoded_instruction::DecodedInstruction;
use crate::emu::object_handle::HandleManagement;
use crate::emu::{Emu, InstructionState, LastOp};
use crate::flags::Flags;
use crate::hooks::Hooks;
use crate::maps::Maps;
use crate::regs_aarch64::RegsAarch64;
use crate::regs64::Regs64;
use crate::serialization::fpu::SerializableFPU;
use crate::serialization::instant::SerializableInstant;
use crate::serialization::maps::SerializableMaps;
use crate::serialization::pe32::SerializablePE32;
use crate::serialization::pe64::SerializablePE64;
use crate::serialization::thread_context::SerializableThreadContext;
use crate::threading::context::{AArch64TraceSnapshot, ArchThreadState, X86TraceSnapshot};
use crate::threading::global_locks::GlobalLocks;
use crate::threading::process::ProcessTable;
use crate::utils::colors::Colors;
use crate::winapi::common::crt_stdio::CrtIoState;
use crate::winapi::common::winsock::sockets::SocketState;
use crate::windows::structures::MemoryOperation;
use crate::{emu_aarch64, emu32, emu64};

#[derive(Serialize, Deserialize)]
pub enum SerializableInstructionState {
    X86 {
        instruction: Option<Instruction>,
        decoder_position: usize,
    },
    AArch64,
}

#[derive(Serialize, Deserialize)]
#[allow(clippy::large_enum_variant)]
pub enum SerializableCurrentThreadState {
    X86 {
        regs: Regs64,
        pre_op_regs: Regs64,
        post_op_regs: Regs64,
        flags: Flags,
        pre_op_flags: Flags,
        post_op_flags: Flags,
        eflags: Eflags,
        fpu: SerializableFPU,
        seh: u64,
        veh: Vec<u64>,
        uef: u64,
        eh_ctx: u64,
        tls32: Vec<u32>,
        tls64: Vec<u64>,
        fls: Vec<u64>,
        fs: BTreeMap<u64, u64>,
        call_stack: Vec<(u64, u64)>,
    },
    AArch64 {
        regs: RegsAarch64,
        pre_op_regs: RegsAarch64,
        post_op_regs: RegsAarch64,
    },
}

#[derive(Serialize, Deserialize)]
pub struct SerializableEmu<M = SerializableMaps> {
    // --- Configuration & display ---
    pub cfg: Config,
    pub colors: Colors,
    pub filename: String,

    // --- Memory & address space ---
    pub maps: M,
    pub base: u64,
    pub heap_addr: u64,
    // NOTE: heap_arenas is not serialized (runtime only)
    pub memory_operations: Vec<MemoryOperation>,

    // --- Instruction decoding & disassembly ---
    // NOTE: formatter, instruction_cache are recreated on deserialize
    pub instruction_state: SerializableInstructionState,
    pub last_instruction_size: usize,
    pub rep: Option<u64>,

    // --- Core execution state ---
    pub pos: u64,
    pub max_pos: Option<u64>,
    pub tick: usize,
    pub is_running: u32, // serialized as plain u32 (not atomic)
    pub now: SerializableInstant,
    pub force_break: bool,
    pub force_reload: bool,
    pub run_until_ret: bool,
    // NOTE: rng is not serialized (recreated on deserialize)

    // --- Platform & loaded binary ---
    pub os: OperatingSystem,
    pub pe64: Option<SerializablePE64>,
    pub pe32: Option<SerializablePE32>,
    // NOTE: elf32, elf64, macho64 not yet serialized
    pub tls_callbacks: Vec<u64>,

    // --- Thread management ---
    pub threads: Vec<SerializableThreadContext>,
    pub current_thread_id: usize,
    pub main_thread_cont: u64,
    pub gateway_return: u64,
    // NOTE: global_locks reset on deserialize

    // --- Flattened thread context (from current thread at serialize time) ---
    pub current_thread: SerializableCurrentThreadState,

    // --- API call interception ---
    // NOTE: hooks cannot be serialized
    pub banzai: Banzai,
    pub skip_apicall: bool,
    pub its_apicall: Option<u64>,
    // NOTE: is_api_run, is_break_on_api are runtime-only

    // --- Debugging & breakpoints ---
    pub bp: Breakpoints,
    pub break_on_alert: bool,
    pub break_on_next_cmp: bool,
    pub break_on_next_return: bool,
    pub enabled_ctrlc: bool,
    pub running_script: bool,
    pub exp: u64,
    // NOTE: definitions, stored_contexts reset on deserialize

    // --- Tracing & statistics ---
    pub entropy: f64,
    pub last_error: u64,
    pub count_read: u32,
    pub count_write: u32,
    pub count_send: u32,
    pub count_recv: u32,
    // NOTE: instruction_count, fault_count not serialized
    // NOTE: handle_management not yet serialized
}

impl<'a> From<&'a Emu> for SerializableEmu {
    fn from(emu: &'a Emu) -> Self {
        let instruction_state = match &emu.instruction_state.instruction {
            Some(DecodedInstruction::X86(ins)) => SerializableInstructionState::X86 {
                instruction: Some(*ins),
                decoder_position: 0,
            },
            _ => SerializableInstructionState::AArch64,
        };
        let current_thread = match &emu.current_thread().arch {
            ArchThreadState::X86 {
                regs,
                flags,
                eflags,
                fpu,
                seh,
                veh,
                eh_ctx,
                tls32,
                tls64,
                fs,
                call_stack,
                x86_trace,
            } => {
                let owned = x86_trace
                    .clone()
                    .unwrap_or_else(|| Box::new(X86TraceSnapshot::new()));
                let snapshot = owned.as_ref();
                SerializableCurrentThreadState::X86 {
                    regs: *regs,
                    pre_op_regs: snapshot.pre_regs,
                    post_op_regs: snapshot.post_regs,
                    flags: *flags,
                    pre_op_flags: snapshot.pre_flags,
                    post_op_flags: snapshot.post_flags,
                    eflags: eflags.clone(),
                    fpu: fpu.clone().into(),
                    seh: *seh,
                    veh: veh.clone(),
                    uef: emu.current_thread().windows.top_level_filter,
                    eh_ctx: *eh_ctx,
                    tls32: tls32.clone(),
                    tls64: tls64.clone(),
                    fls: emu.current_thread().windows.fls.clone(),
                    fs: fs.clone(),
                    call_stack: call_stack.clone(),
                }
            }
            ArchThreadState::AArch64 {
                regs,
                aarch64_trace,
            } => {
                let owned = aarch64_trace
                    .clone()
                    .unwrap_or_else(|| Box::new(AArch64TraceSnapshot::new()));
                let snapshot = owned.as_ref();
                SerializableCurrentThreadState::AArch64 {
                    regs: *regs,
                    pre_op_regs: snapshot.pre_regs,
                    post_op_regs: snapshot.post_regs,
                }
            }
        };

        SerializableEmu {
            // Configuration & display
            cfg: emu.cfg.clone(),
            colors: emu.colors.clone(),
            filename: emu.filename.clone(),
            // Memory & address space
            maps: emu.maps.clone().into(),
            base: emu.base,
            heap_addr: emu.heap_addr,
            memory_operations: emu.memory_operations.clone(),
            // Instruction decoding
            instruction_state,
            last_instruction_size: emu.last_instruction_size,
            rep: emu.rep,
            // Core execution state
            pos: emu.pos,
            max_pos: emu.max_pos,
            tick: emu.tick,
            is_running: emu.is_running.load(atomic::Ordering::Relaxed),
            now: SerializableInstant::from(emu.now),
            force_break: emu.force_break,
            force_reload: emu.force_reload,
            run_until_ret: emu.run_until_ret,
            // Platform & loaded binary
            os: emu.os,
            // rs-header's PE is borrow-based, so the raw bytes live in
            // `emu.pe{32,64}_raw`; pair them with the parsed filename.
            pe64: emu.pe64.as_ref().map(|pe| SerializablePE64 {
                filename: pe.filename.clone(),
                raw: emu.pe64_raw.clone().unwrap_or_default(),
            }),
            pe32: emu.pe32.as_ref().map(|pe| SerializablePE32 {
                filename: pe.filename.clone(),
                raw: emu.pe32_raw.clone().unwrap_or_default(),
            }),
            tls_callbacks: emu.tls_callbacks.clone(),
            // Thread management
            threads: emu.threads.iter().map(|t| t.into()).collect(),
            current_thread_id: emu.current_thread_id,
            main_thread_cont: emu.main_thread_cont,
            gateway_return: emu.gateway_return,
            // Flattened thread context
            current_thread,
            // API call interception
            banzai: emu.banzai.clone(),
            skip_apicall: emu.skip_apicall,
            its_apicall: emu.its_apicall,
            // Debugging & breakpoints
            bp: emu.bp.clone(),
            break_on_alert: emu.break_on_alert,
            break_on_next_cmp: emu.break_on_next_cmp,
            break_on_next_return: emu.break_on_next_return,
            enabled_ctrlc: emu.enabled_ctrlc,
            running_script: emu.running_script,
            exp: emu.exp,
            // Tracing & statistics
            entropy: emu.entropy,
            last_error: emu.get_last_error(),
            count_read: emu.count_read,
            count_write: emu.count_write,
            count_send: emu.count_send,
            count_recv: emu.count_recv,
        }
    }
}

impl<M: Into<Maps>> TryFrom<SerializableEmu<M>> for Emu {
    type Error = io::Error;

    fn try_from(serialized: SerializableEmu<M>) -> io::Result<Self> {
        let SerializableEmu {
            cfg,

            colors,
            filename,
            maps,
            base,
            heap_addr,
            memory_operations,
            instruction_state,
            last_instruction_size,
            rep,
            pos,
            max_pos,
            tick,
            is_running,
            now,
            force_break,
            force_reload,
            run_until_ret,
            os,
            pe64,
            pe32,
            tls_callbacks,
            threads,
            current_thread_id,
            main_thread_cont,
            gateway_return,
            current_thread,
            banzai,
            skip_apicall,
            its_apicall,
            bp,
            break_on_alert,
            break_on_next_cmp,
            break_on_next_return,
            enabled_ctrlc,
            running_script,
            exp,
            entropy,
            last_error,
            count_read,
            count_write,
            count_send,
            count_recv,
        } = serialized;

        let arch_state = match instruction_state {
            SerializableInstructionState::X86 { instruction, .. } => InstructionState {
                instruction: instruction.map(DecodedInstruction::X86),
                ..InstructionState::default()
            },
            SerializableInstructionState::AArch64 => InstructionState::default(),
        };

        // rs-header's PE is borrow-based; keep the raw bytes alongside the
        // re-parsed PE so runtime resource lookups still work after restore.
        let parsed_pe64 = pe64.as_ref().map(SerializablePE64::parse).transpose()?;
        let parsed_pe32 = pe32.as_ref().map(SerializablePE32::parse).transpose()?;

        let mut emu = Emu {
            // Configuration & display
            cfg: cfg.clone(),
            colors,
            filename,
            // Memory & address space
            maps: maps.into(),
            base,
            heap_addr,
            heap_arenas: Vec::new(),
            memory_operations,
            // Instruction decoding (formatter, cache recreated)
            instruction_state: arch_state,
            last_decoded: None,
            last_decoded_addr: 0,
            last_instruction_size,
            rep,
            // Core execution state
            pos,
            max_pos,
            tick,
            is_running: Arc::new(atomic::AtomicU32::new(is_running)),
            submillis_ns: 0,
            ctrlc_console: Arc::new(atomic::AtomicU32::new(0)),
            now: now.to_instant(),
            force_break,
            api_policy: ApiPolicy::default(),
            unix_api: ApiState::default(),
            linux_files: None,
            // Restoring guest state must never grant access to the host filesystem.
            linux_host_files: false,
            crt_io: CrtIoState::default(),
            sockets: SocketState::default(),
            oem_file_names: false,
            dll_search_flags: 0,
            dll_directory: None,
            heap_terminate_on_corruption: false,
            process_error_mode: 0,
            wer_flags: None,
            console_host_process: 0,
            raise_on_invalid_handle_close: false,
            process_execute_flags: None,
            windows_file_system: None,
            windows_child: None,
            ipc: Default::default(),
            priorities: Default::default(),
            last_luid: 0x10000,
            atom_tables: Default::default(),
            profiles: Default::default(),
            console_state: Default::default(),
            windows_tls_slots: Vec::new(),
            windows_fls_slots: Vec::new(),
            fls_cleanup: Default::default(),
            veh_registration_ids: Vec::new(),
            continue_handlers: Vec::new(),
            last_vectored_id: 0,
            app_user_model_id: Vec::new(),
            registry: Default::default(),
            crypto: Default::default(),
            runtime_function_tables: Vec::new(),
            guest_windows: Default::default(),
            user_timers: Default::default(),
            wnf_subscriptions: Default::default(),
            gdi_cookie: 0,
            com_apartments: Default::default(),
            movable_locks: Default::default(),
            com_streams: Default::default(),
            task_allocator_refs: 0,
            keyboard_state: Default::default(),
            environment: None,
            crt_environments: Default::default(),
            process_terminated: false,
            call_depth: 0,
            host_call_return: None,
            ldr_init_done: false,
            force_reload,
            run_until_ret,
            rng: ChaCha12Rng::from_os_rng(),
            rng_seed: None,
            // Platform & loaded binary
            os,
            pe64: parsed_pe64,
            pe32: parsed_pe32,
            pe64_raw: pe64.map(|image| image.raw),
            pe32_raw: pe32.map(|image| image.raw),
            pe32_flat_loaded: false,
            elf64: None,   // TODO: not yet serialized
            elf32: None,   // TODO: not yet serialized
            macho64: None, // TODO: not yet serialized
            kernel: None,  // driver state is rebuilt by load_kernel_module, not dumped
            kernel_guard: false,
            security_cookie_va: 0,
            last_cmp: LastOp::EMPTY,
            last_flag_op: LastOp::EMPTY,
            last_ret: (0, 0),
            tls_callbacks,
            library_loaded: false,
            // Thread management
            threads: threads.into_iter().map(|t| t.into()).collect(),
            current_thread_id,
            main_thread_cont,
            gateway_return,
            global_locks: GlobalLocks::new(),
            processes: ProcessTable::new(),
            // API call interception (hooks cannot be serialized)
            hooks: Hooks::default(),
            skip_apicall,
            its_apicall,
            is_api_run: false,
            ld_bootstrap: false,
            is_break_on_api: false,
            banzai,
            // Debugging & breakpoints
            bp,
            break_on_alert,
            break_on_next_cmp,
            break_on_next_return,
            enabled_ctrlc,
            running_script,
            exp,
            stopped_breakpoint: None,
            memory_breakpoint_hit: false,
            definitions: HashMap::new(),
            stored_contexts: HashMap::new(),
            // Tracing & statistics
            trace_file: None,
            api_call_log: VecDeque::new(),
            instruction_count: 0,
            fault_count: 0,
            last_exception: None,
            entropy,
            last_error,
            count_read,
            count_write,
            count_send,
            count_recv,
            // Win32 resource management
            handle_management: HandleManagement::new(), // TODO: not yet serialized
            section_handles: HashMap::new(),
            file_section_names: HashMap::new(),
            file_handles: HashMap::new(),
            failed_dll_downloads: HashSet::new(),
            virtual_system32_dlls: HashSet::new(),
            section_view_dll: HashMap::new(),
            last_closed_section_dll: None,
            fts_handles: HashMap::new(),
            getopt_char_index: 0,
            emulated_stdout: Vec::new(),
            syscall_number_map: HashMap::new(),
            syscall_name_by_real: HashMap::new(),
            known_dll_dir_handles: HashSet::new(),
            export_indexes: Default::default(),
            guest_dlls: Default::default(),
            symbolic_link_targets: HashMap::new(),
            ssdt_pad_stack: Vec::new(),
        };

        if let Some(thread) = emu.threads.get_mut(current_thread_id) {
            match current_thread {
                SerializableCurrentThreadState::X86 {
                    regs,
                    pre_op_regs,
                    post_op_regs,
                    flags,
                    pre_op_flags,
                    post_op_flags,
                    eflags,
                    fpu,
                    seh,
                    veh,
                    uef,
                    eh_ctx,
                    tls32,
                    tls64,
                    fls,
                    fs,
                    call_stack,
                } => {
                    // V1–V5 stored values per thread and had no process allocation bitmap.
                    if emu.windows_fls_slots.len() < fls.len() {
                        emu.windows_fls_slots.resize(fls.len(), Some(0));
                    }
                    thread.windows.fls = fls;
                    thread.windows.top_level_filter = uef;
                    let snapshot = Box::new(X86TraceSnapshot {
                        pre_regs: pre_op_regs,
                        post_regs: post_op_regs,
                        pre_flags: pre_op_flags,
                        post_flags: post_op_flags,
                    });
                    match &mut thread.arch {
                        ArchThreadState::X86 {
                            regs: thread_regs,
                            flags: thread_flags,
                            eflags: thread_eflags,
                            fpu: thread_fpu,
                            seh: thread_seh,
                            veh: thread_veh,
                            eh_ctx: thread_eh_ctx,
                            tls32: thread_tls32,
                            tls64: thread_tls64,
                            fs: thread_fs,
                            call_stack: thread_call_stack,
                            x86_trace,
                        } => {
                            *thread_regs = regs;
                            *thread_flags = flags;
                            *thread_eflags = eflags;
                            *thread_fpu = fpu.into();
                            *thread_seh = seh;
                            *thread_veh = veh;
                            *thread_eh_ctx = eh_ctx;
                            *thread_tls32 = tls32;
                            *thread_tls64 = tls64;
                            *thread_fs = fs;
                            *thread_call_stack = call_stack;
                            *x86_trace = Some(snapshot);
                        }
                        ArchThreadState::AArch64 { .. } => {
                            thread.arch = ArchThreadState::X86 {
                                regs,
                                flags,
                                eflags,
                                fpu: fpu.into(),
                                seh,
                                veh,
                                eh_ctx,
                                tls32,
                                tls64,
                                fs,
                                call_stack,
                                x86_trace: Some(snapshot),
                            };
                        }
                    }
                }
                SerializableCurrentThreadState::AArch64 {
                    regs,
                    pre_op_regs,
                    post_op_regs,
                } => {
                    let snapshot = Box::new(AArch64TraceSnapshot {
                        pre_regs: pre_op_regs,
                        post_regs: post_op_regs,
                    });
                    match &mut thread.arch {
                        ArchThreadState::AArch64 {
                            regs: thread_regs,
                            aarch64_trace,
                        } => {
                            *thread_regs = regs;
                            *aarch64_trace = Some(snapshot);
                        }
                        ArchThreadState::X86 { .. } => {
                            thread.arch = ArchThreadState::AArch64 {
                                regs,
                                aarch64_trace: Some(snapshot),
                            };
                        }
                    }
                }
            }
        }

        if emu.cfg.arch.is_64bits() {
            emu.maps.is_64bits = true;
        }
        emu.set_last_error(last_error);

        Ok(emu)
    }
}

impl Default for SerializableEmu {
    fn default() -> Self {
        SerializableEmu::from(&Emu::new(Arch::X86))
    }
}

impl SerializableEmu {
    #[expect(
        clippy::unreachable,
        reason = "The serialized register set must match the thread architecture"
    )]
    pub fn set_regs(&mut self, regs: Regs64) {
        match &mut self.current_thread {
            SerializableCurrentThreadState::X86 {
                regs: current_regs, ..
            } => *current_regs = regs,
            SerializableCurrentThreadState::AArch64 { .. } => {
                unreachable!("set_regs called on aarch64 serialized thread state")
            }
        }
    }

    #[expect(
        clippy::unreachable,
        reason = "The serialized register set must match the thread architecture"
    )]
    pub fn set_flags(&mut self, flags: Flags) {
        match &mut self.current_thread {
            SerializableCurrentThreadState::X86 {
                flags: current_flags,
                pre_op_flags,
                post_op_flags,
                ..
            } => {
                *current_flags = flags;
                *pre_op_flags = flags;
                *post_op_flags = flags;
            }
            SerializableCurrentThreadState::AArch64 { .. } => {
                unreachable!("set_flags called on aarch64 serialized thread state")
            }
        }
    }

    pub fn set_maps(&mut self, maps: SerializableMaps) {
        self.maps = maps;
    }

    pub fn set_pe32(&mut self, pe32: Option<SerializablePE32>) {
        self.pe32 = pe32;
    }

    pub fn set_pe64(&mut self, pe64: Option<SerializablePE64>) {
        self.pe64 = pe64;
    }

    #[expect(
        clippy::unreachable,
        reason = "The serialized register set must match the thread architecture"
    )]
    pub fn set_regs_aarch64(&mut self, regs: RegsAarch64) {
        match &mut self.current_thread {
            SerializableCurrentThreadState::AArch64 {
                regs: current_regs,
                pre_op_regs,
                post_op_regs,
            } => {
                *current_regs = regs;
                *pre_op_regs = regs;
                *post_op_regs = regs;
            }
            SerializableCurrentThreadState::X86 { .. } => {
                unreachable!("set_regs_aarch64 called on x86 serialized thread state")
            }
        }
    }

    pub fn default_for_arch(arch: Arch) -> Self {
        let mut emu = match arch {
            Arch::Aarch64 => emu_aarch64(),
            Arch::X86_64 => emu64(),
            Arch::X86 => emu32(),
        };
        emu.init_cpu();
        SerializableEmu::from(&emu)
    }
}
