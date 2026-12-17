use std::ffi::CStr;

use goblin::elf::{Elf, program_header::PT_INTERP};
use iced_x86::{Decoder, DecoderOptions};

use crate::api::abi::unix::LinuxSyscall;
use crate::arch::Arch;
use crate::emu::Emu;
use crate::maps::mem64::Permission;
use crate::syscall::linux::constants::errors::{
    E2BIG, EAGAIN, ECHILD, EFAULT, EINVAL, ENOEXEC, ENOMEM, ENOSYS, ESRCH,
};
use crate::syscall::linux::constants::system::*;
use crate::syscall::linux::files::MAX_PATH;
use crate::syscall::linux::thread::{self, VFORK_WAIT_KEY};
use crate::syscall::linux::tls32::{self, Tls32};
use crate::syscall::linux::{GUEST_ID, io};
use crate::threading::context::ThreadContext;
use crate::threading::process::exit_status;

const MAX_SAVED_BYTES: usize = 128 << 20;
const MAX_INSTRUCTION_BYTES: usize = 15;

fn can_save_process(emu: &Emu) -> bool {
    MAX_SAVED_BYTES
        .checked_sub(emu.maps.size())
        .is_some_and(|left| emu.processes.can_fork_within(left))
}

#[derive(Default)]
struct ForkArgs {
    flags: u64,
    stack: u64,
    parent_tid: u64,
    child_tid: u64,
    tls: u64,
}

impl ForkArgs {
    fn from_clone(arch: Arch, args: [u64; 6]) -> Result<Self, u64> {
        let [flags, stack, parent_tid, fourth, fifth, ..] = args;
        // The last two arguments change places on i386 and AArch64.
        let (child_tid, tls) = match arch {
            Arch::X86_64 => (fourth, fifth),
            Arch::X86 | Arch::Aarch64 => (fifth, fourth),
        };
        let signal = flags & CSIGNAL;
        if signal != SIGCHLD && signal != 0 {
            return Err(ENOSYS);
        }
        Ok(Self {
            flags: flags & !CSIGNAL,
            stack,
            parent_tid,
            child_tid,
            tls,
        })
    }

    fn from_clone3(emu: &Emu, arch: Arch, args: [u64; 6]) -> Result<Self, u64> {
        const V0_SIZE: u64 = 64;
        const MAX_ARGS: u64 = 4096;
        let [address, size, ..] = args;
        if size < V0_SIZE {
            return Err(EINVAL);
        }
        if size > MAX_ARGS {
            return Err(E2BIG);
        }
        let raw = io::read_bytes(emu, arch, address, size as usize)?;
        // v0 contains eight u64s even for a 32-bit caller. Later fields
        // (set_tid, set_tid_size and cgroup) have no model yet.
        let (base, extra) = raw.split_at(V0_SIZE as usize);
        if extra.iter().any(|&byte| byte != 0) {
            return Err(E2BIG);
        }
        let mut words = [0; 8];
        let (chunks, _) = base.as_chunks::<{ size_of::<u64>() }>();
        for (word, bytes) in words.iter_mut().zip(chunks) {
            *word = u64::from_le_bytes(*bytes);
        }
        let [
            flags,
            _,
            child_tid,
            parent_tid,
            signal,
            stack,
            stack_size,
            tls,
        ] = words;
        if flags & CSIGNAL != 0 || signal > 64 || (stack == 0) != (stack_size == 0) {
            return Err(EINVAL);
        }
        if signal != SIGCHLD && signal != 0 {
            return Err(ENOSYS);
        }
        let stack = stack.checked_add(stack_size).ok_or(EINVAL)?;
        if arch == Arch::X86 && stack > u32::MAX as u64 {
            return Err(EINVAL);
        }
        Ok(Self {
            flags,
            stack,
            parent_tid,
            child_tid,
            tls,
        })
    }

    fn validate(&self, emu: &Emu, call: LinuxSyscall) -> Result<(), u64> {
        const PROCESS_FLAGS: u64 =
            CLONE_CHILD_SETTID | CLONE_CHILD_CLEARTID | CLONE_PARENT_SETTID | CLONE_SETTLS;
        const SHARED_FLAGS: u64 = CLONE_VM
            | CLONE_FS
            | CLONE_FILES
            | CLONE_SIGHAND
            | CLONE_VFORK
            | CLONE_THREAD
            | CLONE_SYSVSEM;
        let shared = self.flags & CLONE_VM != 0;
        let supported = if shared {
            PROCESS_FLAGS | SHARED_FLAGS
        } else {
            PROCESS_FLAGS
        };
        if self.flags & !supported != 0 {
            return Err(ENOSYS);
        }
        if self.flags & CLONE_THREAD != 0
            && (self.flags & CLONE_SIGHAND == 0 || self.flags & CLONE_VFORK != 0)
        {
            return Err(EINVAL);
        }
        for (flag, address) in [
            (CLONE_PARENT_SETTID, self.parent_tid),
            (CLONE_CHILD_SETTID, self.child_tid),
        ] {
            if self.flags & flag != 0
                && !call.accessible(emu, address, size_of::<u32>(), Permission::WRITE)
            {
                return Err(EFAULT);
            }
        }
        Ok(())
    }
}

pub(super) fn clone_process(emu: &mut Emu, call: LinuxSyscall) {
    let args = ForkArgs::from_clone(call.arch, call.args(emu));
    start_child(emu, call, args);
}

pub(super) fn clone3(emu: &mut Emu, call: LinuxSyscall) {
    let args = ForkArgs::from_clone3(emu, call.arch, call.args(emu));
    start_child(emu, call, args);
}

pub(super) fn fork(emu: &mut Emu, call: LinuxSyscall) {
    start_child(emu, call, Ok(ForkArgs::default()));
}

fn start_child(emu: &mut Emu, call: LinuxSyscall, request: Result<ForkArgs, u64>) {
    // A long-mode int 0x80 has i386 arguments but resumes both tasks in long mode.
    if emu.cfg.arch != call.arch && !(emu.cfg.arch == Arch::X86_64 && call.arch == Arch::X86) {
        call.set_return(emu, ENOSYS);
        return;
    }
    let args = match request.and_then(|args| {
        args.validate(emu, call)?;
        Ok(args)
    }) {
        Ok(args) => args,
        Err(errno) => {
            call.set_return(emu, errno);
            return;
        }
    };
    let tls32 = if call.arch == Arch::X86 && args.flags & CLONE_SETTLS != 0 {
        match tls32::clone_tls(emu, args.tls) {
            Ok(tls) => Some(tls),
            Err(errno) => {
                call.set_return(emu, errno);
                return;
            }
        }
    } else {
        None
    };
    if args.flags & CLONE_VM != 0 {
        spawn_thread(emu, call, args, tls32);
        return;
    }
    if !can_save_process(emu) {
        call.set_return(emu, EAGAIN);
        return;
    }
    let Some(next_pc) = next_instruction(emu) else {
        call.set_return(emu, EFAULT);
        return;
    };
    let child = emu.fork_with_parent_continuation(|parent, parent_maps, child_pid| {
        parent.set_pc(next_pc);
        call.set_return(parent, child_pid);
        if args.flags & CLONE_PARENT_SETTID != 0 {
            parent_maps.write_dword(args.parent_tid, child_pid as u32);
        }
    });
    // Preserve the entire syscall frame on a memory limit stop so it can be retried.
    let Ok(pid) = child else {
        return;
    };
    if args.flags & CLONE_CHILD_SETTID != 0 {
        emu.maps.write_dword(args.child_tid, pid as u32);
    }
    args.configure_child(&mut emu.threads[0], call.arch, tls32);
    if args.stack != 0 {
        emu.set_sp(args.stack);
    }
    call.set_return(emu, 0);
}

impl ForkArgs {
    fn configure_child(&self, child: &mut ThreadContext, arch: Arch, tls32: Option<Tls32>) {
        child.linux.robust_list = 0;
        child.linux.futex_mask = 0;
        child.clear_child_tid = if self.flags & CLONE_CHILD_CLEARTID != 0 {
            self.child_tid
        } else {
            0
        };
        if self.flags & CLONE_SETTLS != 0 {
            match arch {
                Arch::Aarch64 => child.regs_aarch64_mut().tpidr_el0 = self.tls,
                Arch::X86_64 => child.regs_x86_mut().fs = self.tls,
                Arch::X86 => {
                    if let Some(tls) = tls32 {
                        child.linux_tls32 = tls;
                    }
                }
            }
        }
    }
}

fn spawn_thread(emu: &mut Emu, call: LinuxSyscall, args: ForkArgs, tls32: Option<Tls32>) {
    const FIRST_THREAD_ID: u64 = 0x1000;
    let tid = FIRST_THREAD_ID + emu.threads.len() as u64;
    let mut child = emu.current_thread().clone();
    child.id = tid;
    child.suspended = false;
    child.wake_tick = 0;
    child.blocked_on_cs = None;
    child.handle = 0;
    if args.flags & CLONE_VFORK == 0 {
        child.signal_stack = Default::default();
    }
    // Direct gateway calls may have no mapped trap. Decode prefixes when code is available.
    let Some(pc) = next_instruction(emu).or_else(|| emu.pc().checked_add(call.trap_size())) else {
        call.set_return(emu, EFAULT);
        return;
    };
    call.resume_child(&mut child, pc, args.stack);
    args.configure_child(&mut child, call.arch, tls32);
    for (flag, addr) in [
        (CLONE_PARENT_SETTID, args.parent_tid),
        (CLONE_CHILD_SETTID, args.child_tid),
    ] {
        if args.flags & flag != 0 {
            emu.maps.write_dword(addr, tid as u32);
        }
    }
    if args.flags & CLONE_FILES == 0 {
        emu.copy_linux_descriptors(tid);
        child.linux.files = tid;
    }
    emu.threads.push(child);
    if args.flags & CLONE_VFORK != 0 {
        emu.current_thread_mut().blocked_on_cs = Some(VFORK_WAIT_KEY | tid);
    }
    emu.cfg.enable_threading = true;
    log_red!(
        emu,
        "linux clone flags={:#x} stack={:#x} tid={tid}",
        args.flags,
        args.stack
    );
    call.set_return(emu, tid);
}

pub(super) fn vfork(emu: &mut Emu, call: LinuxSyscall) {
    start_child(
        emu,
        call,
        Ok(ForkArgs {
            flags: CLONE_VM | CLONE_VFORK,
            ..Default::default()
        }),
    );
}

pub(super) fn prlimit64(emu: &mut Emu, call: LinuxSyscall) {
    const RLIMIT_STACK: u64 = 3;
    const RLIMIT_CORE: u64 = 4;
    const RLIMIT_NOFILE: u64 = 7;
    const RLIM_INFINITY: u64 = u64::MAX;
    let [pid, resource, new_limit, old_limit, ..] = call.args(emu);
    let limits = match resource {
        RLIMIT_STACK => [8 << 20, RLIM_INFINITY],
        RLIMIT_CORE => [0, RLIM_INFINITY],
        RLIMIT_NOFILE => [1024, 1 << 20],
        _ => {
            call.set_return(emu, EINVAL);
            return;
        }
    };
    let result = if pid != 0 && pid != emu.processes.pid {
        ESRCH
    } else if new_limit != 0 {
        ENOSYS
    } else if old_limit != 0
        && (!call.accessible(emu, old_limit, size_of_val(&limits), Permission::WRITE)
            || !emu.maps.write_qword(old_limit, limits[0])
            || !emu
                .maps
                .write_qword(old_limit + size_of::<u64>() as u64, limits[1]))
    {
        EFAULT
    } else {
        0
    };
    call.set_return(emu, result);
}

pub(super) fn exit(emu: &mut Emu, call: LinuxSyscall) {
    let [code, ..] = call.args(emu);
    log_red!(emu, "linux exit status={code}");
    let clear = emu.threads[emu.current_thread_id].clear_child_tid;
    if clear != 0 {
        emu.maps.write_dword(clear, 0);
    }
    if emu.process_exit(exit_status(code)).is_some() {
        emu.force_reload = true;
    }
}

pub(super) fn next_instruction(emu: &Emu) -> Option<u64> {
    let pc = emu.pc();
    if emu.cfg.arch == Arch::Aarch64 {
        return pc.checked_add(size_of::<u32>() as u64);
    }
    let bytes = emu
        .maps
        .get_mem_by_addr(pc)?
        .read_code(pc, MAX_INSTRUCTION_BYTES);
    let bitness = if emu.cfg.is_x64() { 64 } else { 32 };
    let ins = Decoder::with_ip(bitness, bytes.as_ref(), pc, DecoderOptions::NONE).decode();
    (!ins.is_invalid()).then(|| ins.next_ip())
}

#[derive(Clone, Copy)]
pub(super) enum Wait {
    Pid,
    Wait4,
    Id,
}

const SIGINFO_SIZE: usize = 128;
const RUSAGE64_SIZE: usize = 144;
const RUSAGE32_SIZE: usize = 72;

fn write_child_info(emu: &mut Emu, arch: Arch, address: u64, pid: u64, status: u64) {
    const CLD_EXITED: u32 = 1;
    const CLD_KILLED: u32 = 2;
    const SIGNAL_MASK: u64 = 0x7f;
    const SIGINFO_CODE: u64 = 8;
    const CHILD_UID: u64 = 4;
    const CHILD_STATUS: u64 = 8;
    // The siginfo union follows three ints, with an alignment pad on 64-bit ABIs.
    let fields = address + if arch.is_64bits() { 16 } else { 12 };
    let signal = status & SIGNAL_MASK;
    let (code, value) = if signal == 0 {
        (CLD_EXITED, status >> 8)
    } else {
        (CLD_KILLED, signal)
    };
    emu.maps.write_bytes(address, &[0; SIGINFO_SIZE]);
    emu.maps.write_dword(address, SIGCHLD as u32);
    emu.maps.write_dword(address + SIGINFO_CODE, code);
    emu.maps.write_dword(fields, pid as u32);
    emu.maps.write_dword(fields + CHILD_UID, GUEST_ID);
    emu.maps.write_dword(fields + CHILD_STATUS, value as u32);
}

pub(super) fn wait_child(emu: &mut Emu, call: LinuxSyscall, kind: Wait) {
    let [first, second, third, fourth, fifth, ..] = call.args(emu);
    let (pid, address, options, usage) = match kind {
        Wait::Pid => (first as i32, second, third, 0),
        Wait::Wait4 => (first as i32, second, third, fourth),
        Wait::Id => {
            let pid = match first {
                P_ALL => -1,
                P_PID if second as i32 > 0 => second as i32,
                _ => {
                    call.set_return(emu, EINVAL);
                    return;
                }
            };
            (pid, third, fourth, fifth)
        }
    };
    let waitid = matches!(kind, Wait::Id);
    let invalid_options = if waitid {
        options & WEXITED == 0 || options & !(WEXITED | WNOHANG | WNOWAIT) != 0
    } else {
        options & !WNOHANG != 0
    };
    let size = if waitid {
        SIGINFO_SIZE
    } else {
        size_of::<u32>()
    };
    let usage_size = if call.arch.is_64bits() {
        RUSAGE64_SIZE
    } else {
        RUSAGE32_SIZE
    };
    let result = if invalid_options || pid == 0 || pid < -1 {
        EINVAL
    } else if (address != 0 && !emu.maps.validate_write_range(address, size as u64))
        || (usage != 0 && !emu.maps.validate_write_range(usage, usage_size as u64))
    {
        EFAULT
    } else if let Some((pid, status)) = emu
        .processes
        .wait_status(pid as i64, options & WNOWAIT == 0)
    {
        if address != 0 {
            if waitid {
                write_child_info(emu, call.arch, address, pid, status);
            } else {
                emu.maps.write_dword(address, status as u32);
            }
        }
        if usage != 0 {
            emu.maps
                .write_bytes(usage, &[0; RUSAGE64_SIZE][..usage_size]);
        }
        log_red!(emu, "linux wait pid={pid} status={status:#x}");
        if waitid { 0 } else { pid }
    } else if let Some(index) = emu.processes.sleeping_child(pid) {
        if options & WNOHANG == 0 {
            emu.resume_sleeping_process(index);
            return;
        }
        if waitid && address != 0 {
            emu.maps.write_bytes(address, &[0; SIGINFO_SIZE]);
        }
        0
    } else {
        ECHILD
    };
    call.set_return(emu, result);
}

fn interpreter_path<'a>(elf: &Elf<'_>, bytes: &'a [u8]) -> Result<Option<&'a str>, u64> {
    let mut headers = elf.program_headers.iter().filter(|p| p.p_type == PT_INTERP);
    let Some(ph) = headers.next() else {
        return Ok(None);
    };
    if headers.next().is_some() || !(2..=MAX_PATH as u64).contains(&ph.p_filesz) {
        return Err(ENOEXEC);
    }
    let start = usize::try_from(ph.p_offset).map_err(|_| ENOEXEC)?;
    let end = start.checked_add(ph.p_filesz as usize).ok_or(ENOEXEC)?;
    let field = bytes.get(start..end).ok_or(ENOEXEC)?;
    if field.last() != Some(&0) {
        return Err(ENOEXEC);
    }
    // PT_INTERP can reserve more space than the current NUL-terminated path.
    let path = CStr::from_bytes_until_nul(field)
        .map_err(|_| ENOEXEC)?
        .to_str()
        .map_err(|_| ENOEXEC)?;
    Ok(Some(path))
}

/// Keep the running engine, its observation hooks and its cumulative limits across exec.
pub(super) fn exec_image(emu: &mut Emu) -> Result<(), u64> {
    let parent = thread::vfork_parent(emu);
    if parent.is_some() && !can_save_process(emu) {
        return Err(EAGAIN);
    }
    let files = emu.linux_files.as_ref().ok_or(ENOEXEC)?;
    let (path, bytes, argv, envp) = files.exec_request().ok_or(ENOEXEC)?;
    let elf = Elf::parse(bytes).map_err(|_| ENOEXEC)?;
    let interpreter = interpreter_path(&elf, bytes)?
        .map(|name| files.executable_bytes(name))
        .transpose()?;
    let arch = if emu.cfg.arch == Arch::Aarch64 {
        Arch::Aarch64
    } else if elf.is_64 {
        Arch::X86_64
    } else {
        Arch::X86
    };
    let mut next = Emu::new(arch);
    next.maps.budget = emu.maps.budget.clone();
    next.cfg.exe_name = argv.first().cloned().unwrap_or_default();
    next.set_linux_files(Vec::new(), Vec::new());
    if let Some(fs) = &mut next.linux_files {
        fs.args.extend(argv.iter().skip(1).cloned());
        fs.env.extend_from_slice(envp);
    }
    let loaded = if elf.is_64 {
        next.load_guest_elf64(path, bytes, &elf, interpreter)
    } else {
        next.load_guest_elf32(path, bytes, &elf, interpreter)
    };
    next.check_guest_memory_limit().map_err(|_| ENOMEM)?;
    loaded?;
    emu.sync_linux_files();
    next.threads[0].linux.signal_mask = emu.current_thread().linux.signal_mask;
    emu.enter_linux_exec(parent)?;
    // exec preserves ignored signals and resets caught dispositions.
    const SIG_IGN: u64 = 1;
    emu.processes.linux.program_break = 0;
    emu.processes
        .linux
        .signal_actions
        .retain(|_, action| action.handler == SIG_IGN);
    let files = emu.linux_files.as_mut().ok_or(ENOEXEC)?;
    if let Some(fresh) = &next.linux_files {
        files.copy_process_auxv(fresh);
    }
    emu.cfg.arch = arch;
    next.maps.follow_write_observers(&emu.maps);
    emu.maps = next.maps;
    emu.threads = next.threads;
    emu.current_thread_id = 0;
    emu.heap_addr = next.heap_addr;
    emu.heap_arenas = next.heap_arenas;
    emu.elf32 = next.elf32;
    emu.elf64 = next.elf64;
    emu.ld_bootstrap = next.ld_bootstrap;
    emu.reset_active_instruction_cache();
    emu.force_reload = true;
    Ok(())
}
