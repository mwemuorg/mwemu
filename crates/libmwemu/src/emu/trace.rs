use std::fs::File;
use std::io::Write as _;
use std::{fmt, io};

use crate::emu::Emu;
use crate::emu::decoded_instruction::DecodedInstruction;
use crate::flags::Flags;
use crate::regs_aarch64::{FlagsNZCV, RegsAarch64};
use crate::regs64::Regs64;
use crate::windows::constants::system::*;

pub(super) struct InstructionTrace {
    position: u64,
    address: u64,
    bytes: Vec<u8>,
}

impl InstructionTrace {
    fn create_file(filename: &str) -> io::Result<File> {
        let mut file = File::create(filename)?;
        writeln!(
            file,
            r#""Index","Address","Bytes","Disassembly","Registers","Memory","Comments""#
        )?;
        Ok(file)
    }

    pub(super) fn capture(emu: &Emu, position: u64, address: u64, size: usize) -> Self {
        let mut bytes = Vec::with_capacity(size);
        let mut cursor = address;
        while bytes.len() < size {
            let Some(map) = emu.maps.get_mem_by_addr(cursor) else {
                break;
            };
            let chunk = map.read_code(cursor, size - bytes.len());
            if chunk.is_empty() {
                break;
            }
            bytes.extend_from_slice(&chunk);
            let Some(next) = cursor.checked_add(chunk.len() as u64) else {
                break;
            };
            cursor = next;
        }
        Self {
            position,
            address,
            bytes,
        }
    }
}

impl Emu {
    /// Open the trace output file specified in `cfg.trace_filename`.
    pub fn open_trace_file(&mut self) {
        if let Err(error) = self.try_open_trace_file() {
            log::error!("{error}");
        }
    }

    /// Create the configured CSV trace and write its header before enabling capture.
    pub fn try_open_trace_file(&mut self) -> io::Result<()> {
        self.trace_file = None;
        if let Some(filename) = &self.cfg.trace_filename {
            self.trace_file = Some(InstructionTrace::create_file(filename).map_err(|error| {
                io::Error::new(
                    error.kind(),
                    format!("cannot open instruction trace '{filename}': {error}"),
                )
            })?);
        }
        Ok(())
    }

    #[inline]
    pub fn capture_pre_op(&mut self) {
        if self.cfg.arch.is_aarch64() {
            let regs = *self.regs_aarch64();
            *self.pre_op_regs_aarch64_mut() = regs;
        } else {
            let regs = *self.regs();
            let flags = *self.flags();
            self.set_pre_op_regs(regs);
            self.set_pre_op_flags(flags);
        }
    }

    pub fn capture_post_op(&mut self) {
        if self.cfg.arch.is_aarch64() {
            let regs = *self.regs_aarch64();
            *self.post_op_regs_aarch64_mut() = regs;
        } else {
            let regs = *self.regs();
            let flags = *self.flags();
            self.set_post_op_regs(regs);
            self.set_post_op_flags(flags);
        }
    }

    /// Write the retained instruction and the caller's register snapshots.
    /// Run loops capture the bytes before execution via `trace_pre_step_state`.
    pub fn write_to_trace_file(&mut self) {
        let decoded = self.last_decoded;
        let address = decoded.map_or(self.pc(), |_| self.last_decoded_addr);
        let size = decoded.map_or(0, |instruction| instruction.size());
        let trace = InstructionTrace::capture(self, self.pos, address, size);
        self.write_instruction_trace(trace, decoded);
    }

    #[inline]
    pub(super) fn trace_post_step_state(
        &mut self,
        trace: Option<InstructionTrace>,
        decoded: Option<DecodedInstruction>,
    ) {
        if let Some(trace) = trace {
            self.capture_post_op();
            self.write_instruction_trace(trace, decoded);
        }
    }

    fn write_instruction_trace(
        &mut self,
        trace: InstructionTrace,
        decoded: Option<DecodedInstruction>,
    ) {
        let index = trace.position;
        let address = trace.address;
        let size = decoded.map_or(0, |instruction| instruction.size());
        let output = decoded.map_or_else(
            || "???".into(),
            |instruction| self.format_instruction(&instruction),
        );
        let bytes = trace
            .bytes
            .iter()
            .take(size)
            .map(|byte| format!("{byte:02x}"))
            .collect::<Vec<_>>()
            .join(" ");

        let mut comments = String::new();

        if self.cfg.arch.is_aarch64() {
            let pre = self.pre_op_regs_aarch64();
            let post = self.post_op_regs_aarch64();
            let registers = RegsAarch64::diff(pre, post);
            let flags = FlagsNZCV::diff(&pre.nzcv, &post.nzcv);

            self.write_trace_row(format_args!(
                r#""{index}","{address:016X}","{bytes}","{output}","{registers}","","{flags}""#
            ));
            if self.cfg.trace_regs && self.cfg.verbose >= 2 && !registers.is_empty() {
                log::trace!("  {}", registers);
            }
            return;
        }

        // x86 register diff
        let pre_op_regs = self.pre_op_regs();
        let post_op_regs = self.post_op_regs();
        let mut registers = String::new();
        // The first row of a trace holds every register. Later rows hold only the changes.
        if index == self.cfg.trace_start || index == 1 {
            registers = format!(
                "{} rax: {:x}-> {:x}",
                registers, pre_op_regs.rax, post_op_regs.rax
            );
            registers = format!(
                "{} rbx: {:x}-> {:x}",
                registers, pre_op_regs.rbx, post_op_regs.rbx
            );
            registers = format!(
                "{} rcx: {:x}-> {:x}",
                registers, pre_op_regs.rcx, post_op_regs.rcx
            );
            registers = format!(
                "{} rdx: {:x}-> {:x}",
                registers, pre_op_regs.rdx, post_op_regs.rdx
            );
            registers = format!(
                "{} rsp: {:x}-> {:x}",
                registers, pre_op_regs.rsp, post_op_regs.rsp
            );
            registers = format!(
                "{} rbp: {:x}-> {:x}",
                registers, pre_op_regs.rbp, post_op_regs.rbp
            );
            registers = format!(
                "{} rsi: {:x}-> {:x}",
                registers, pre_op_regs.rsi, post_op_regs.rsi
            );
            registers = format!(
                "{} rdi: {:x}-> {:x}",
                registers, pre_op_regs.rdi, post_op_regs.rdi
            );
            registers = format!(
                "{} r8: {:x}-> {:x}",
                registers, pre_op_regs.r8, post_op_regs.r8
            );
            registers = format!(
                "{} r9: {:x}-> {:x}",
                registers, pre_op_regs.r9, post_op_regs.r9
            );
            registers = format!(
                "{} r10: {:x}-> {:x}",
                registers, pre_op_regs.r10, post_op_regs.r10
            );
            registers = format!(
                "{} r11: {:x}-> {:x}",
                registers, pre_op_regs.r11, post_op_regs.r11
            );
            registers = format!(
                "{} r12: {:x}-> {:x}",
                registers, pre_op_regs.r12, post_op_regs.r12
            );
            registers = format!(
                "{} r13: {:x}-> {:x}",
                registers, pre_op_regs.r13, post_op_regs.r13
            );
            registers = format!(
                "{} r14: {:x}-> {:x}",
                registers, pre_op_regs.r14, post_op_regs.r14
            );
            registers = format!(
                "{} r15: {:x}-> {:x}",
                registers, pre_op_regs.r15, post_op_regs.r15
            );
        } else {
            registers = Regs64::diff(pre_op_regs, post_op_regs);
        }

        let mut flags = String::new();
        let pre_op_flags = self.pre_op_flags();
        let post_op_flags = self.post_op_flags();
        if index == self.cfg.trace_start || index == 1 {
            flags = format!(
                "rflags: {:x}-> {:x}",
                pre_op_flags.dump(),
                post_op_flags.dump()
            );
        } else if pre_op_flags.dump() != post_op_flags.dump() {
            flags = format!(
                "rflags: {:x}-> {:x}",
                pre_op_flags.dump(),
                post_op_flags.dump()
            );
            comments = format!("{} {}", comments, Flags::diff(pre_op_flags, post_op_flags));
        }

        // dump all write memory operations
        let mut memory = String::new();
        for memory_op in self.memory_operations.iter() {
            if memory_op.op == "read" {
                continue;
            }
            memory = format!(
                "{} {:016X}: {:X}-> {:X}",
                memory, memory_op.address, memory_op.old_value, memory_op.new_value
            );
        }

        let registers = format!("{} {}", registers, flags);

        let row = format_args!(
            r#""{index}","{address:016X}","{bytes}","{output}","{registers}","{memory}","{comments}""#
        );
        if self.cfg.trace_regs {
            log::trace!("trace: {row}");
        }
        self.write_trace_row(row);
    }

    fn write_trace_row(&mut self, row: fmt::Arguments<'_>) {
        if let Some(file) = &mut self.trace_file
            && let Err(error) = writeln!(file, "{row}")
        {
            log::error!("instruction trace stopped: {error}");
            self.trace_file = None;
        }
    }

    /// display specific register.
    pub(crate) fn trace_specific_register(&self, reg: &str) {
        if self.cfg.arch.is_aarch64() {
            let regs = self.regs_aarch64();
            match reg {
                "sp" => log::trace!("\t{} sp: 0x{:x}", self.pos, regs.sp),
                "pc" => log::trace!("\t{} pc: 0x{:x}", self.pos, regs.pc),
                "lr" => log::trace!("\t{} lr: 0x{:x}", self.pos, regs.x[30]),
                "fp" => log::trace!("\t{} fp: 0x{:x}", self.pos, regs.x[29]),
                _ => {
                    if let Some(val) = regs.get_by_name(reg) {
                        log::trace!("\t{} {}: 0x{:x}", self.pos, reg, val);
                    } else {
                        log::warn!("unknown aarch64 register: {}", reg);
                    }
                }
            }
            return;
        }

        match reg {
            "rax" => self.regs().show_rax(&self.maps, self.pos),
            "rbx" => self.regs().show_rbx(&self.maps, self.pos),
            "rcx" => self.regs().show_rcx(&self.maps, self.pos),
            "rdx" => self.regs().show_rdx(&self.maps, self.pos),
            "rsi" => self.regs().show_rsi(&self.maps, self.pos),
            "rdi" => self.regs().show_rdi(&self.maps, self.pos),
            "rbp" => log::trace!("\t{} rbp: 0x{:x}", self.pos, self.regs().rbp),
            "rsp" => log::trace!("\t{} rsp: 0x{:x}", self.pos, self.regs().rsp),
            "rip" => log::trace!("\t{} rip: 0x{:x}", self.pos, self.regs().rip),
            "r8" => self.regs().show_r8(&self.maps, self.pos),
            "r9" => self.regs().show_r9(&self.maps, self.pos),
            "r10" => self.regs().show_r10(&self.maps, self.pos),
            "r10d" => self.regs().show_r10d(&self.maps, self.pos),
            "r11" => self.regs().show_r11(&self.maps, self.pos),
            "r11d" => self.regs().show_r11d(&self.maps, self.pos),
            "r12" => self.regs().show_r12(&self.maps, self.pos),
            "r13" => self.regs().show_r13(&self.maps, self.pos),
            "r14" => self.regs().show_r14(&self.maps, self.pos),
            "r15" => self.regs().show_r15(&self.maps, self.pos),
            "eax" => self.regs().show_eax(&self.maps, self.pos),
            "ebx" => self.regs().show_ebx(&self.maps, self.pos),
            "ecx" => self.regs().show_ecx(&self.maps, self.pos),
            "edx" => self.regs().show_edx(&self.maps, self.pos),
            "esi" => self.regs().show_esi(&self.maps, self.pos),
            "edi" => self.regs().show_edi(&self.maps, self.pos),
            "esp" => log::trace!("\t{} esp: 0x{:x}", self.pos, self.regs().get_esp() as u32),
            "ebp" => log::trace!("\t{} ebp: 0x{:x}", self.pos, self.regs().get_ebp() as u32),
            "eip" => log::trace!("\t{} eip: 0x{:x}", self.pos, self.regs().get_eip() as u32),
            "xmm1" => log::trace!("\t{} xmm1: 0x{:x}", self.pos, self.regs().xmm1),
            _ => log::warn!("unknown register: {}", reg),
        }
    }

    pub(crate) fn trace_string(&mut self) {
        let s = self.maps.read_string(self.cfg.string_addr);

        if s.len() >= 2 && s.len() < 80 {
            log::trace!(
                "\t{} trace string -> 0x{:x}: '{}'",
                self.pos,
                self.cfg.string_addr,
                s
            );
        } else {
            let w = self.maps.read_wide_string_nocrash(self.cfg.string_addr);
            if w.is_empty() {
                return;
            }
            if w.len() < 80 {
                log::trace!(
                    "\t{} trace wide string -> 0x{:x}: '{}'",
                    self.pos,
                    self.cfg.string_addr,
                    w
                );
            }
        }
    }

    /// trace that inspects memory
    pub(crate) fn trace_memory_inspection(&mut self) {
        let addr: u64 = self.memory_operand_to_address(self.cfg.inspect_seq.clone().as_str());
        let bits = self.get_size(self.cfg.inspect_seq.clone().as_str());
        let value = self
            .memory_read(self.cfg.inspect_seq.clone().as_str())
            .unwrap_or(0);

        let mut s = self.maps.read_string(addr);
        self.maps.filter_string(&mut s);
        let bytes = self.maps.read_string_of_bytes(addr, NUM_BYTES_TRACE);
        log::trace!(
            "\tmem_inspect: pc = {:x} (0x{:x}): 0x{:x} {} '{}' {{{}}}",
            self.pc(),
            addr,
            value,
            value,
            s,
            bytes
        );
    }
}

#[cfg(test)]
mod tests {
    use crate::arch::{Arch, OperatingSystem};
    use crate::emu::Emu;
    use crate::maps::mem64::Permission;
    use crate::threading::context::ThreadContext;
    use std::error::Error;

    const ENTRY: u64 = 0x1fff;

    fn setup(arch: Arch, scheduled: bool) -> Emu {
        let mut emu = Emu::new(arch);
        emu.set_os(OperatingSystem::Linux);
        if scheduled {
            let mut thread = ThreadContext::new(0x1001, arch);
            thread.suspended = true;
            emu.threads.push(thread);
            emu.enable_threading(true);
        }
        emu
    }

    fn run_trace(
        emu: &mut Emu,
        start: u64,
        end: Option<u64>,
    ) -> Result<Vec<csv::StringRecord>, Box<dyn Error>> {
        let directory = tempfile::tempdir()?;
        let filename = directory.path().join("trace.csv");
        emu.set_pc(start);
        emu.cfg.trace_filename = Some(filename.to_string_lossy().into_owned());
        emu.try_open_trace_file()?;
        emu.run(end)?;
        emu.trace_file = None;
        Ok(csv::Reader::from_path(filename)?
            .into_records()
            .collect::<Result<_, _>>()?)
    }

    #[test]
    fn instruction_trace_keeps_taken_branch_at_source() -> Result<(), Box<dyn Error>> {
        for scheduled in [false, true] {
            for arch in [Arch::X86, Arch::X86_64] {
                let mut emu = setup(arch, scheduled);
                // The jmp instruction straddles two execute-only maps.
                for (name, address, bytes) in [
                    ("source", ENTRY, &[0xeb][..]),
                    (
                        "target",
                        ENTRY + 1,
                        &[0x02, 0x90, 0x90, 0x31, 0xc0, 0x90][..],
                    ),
                ] {
                    let map = emu.maps.create_map(
                        name,
                        address,
                        bytes.len() as u64,
                        Permission::READ_WRITE_EXECUTE,
                    )?;
                    map.write_bytes(address, bytes);
                    map.set_permission(Permission::EXECUTE);
                }
                let rows = run_trace(&mut emu, ENTRY, Some(ENTRY + 6))?;
                assert_eq!(rows.len(), 2, "{arch:?}, scheduled={scheduled}");
                assert_eq!(rows[0].get(1), Some("0000000000001FFF"));
                assert_eq!(rows[0].get(2), Some("eb 02"));
                assert!(rows[0][3].starts_with("jmp"));
                assert_eq!(rows[1].get(1), Some("0000000000002003"));
                assert_eq!(rows[1].get(2), Some("31 c0"));
            }

            // b +8, nop, mov x0, #0, nop.
            let mut emu = setup(Arch::Aarch64, scheduled);
            let bytes = [
                0x02, 0x00, 0x00, 0x14, 0x1f, 0x20, 0x03, 0xd5, 0x00, 0x00, 0x80, 0xd2, 0x1f, 0x20,
                0x03, 0xd5,
            ];
            emu.maps
                .create_map("code", 0x1000, 16, Permission::READ_WRITE_EXECUTE)?;
            assert!(emu.maps.write_bytes(0x1000, &bytes));
            let rows = run_trace(&mut emu, 0x1000, Some(0x100c))?;
            assert_eq!(rows.len(), 2, "AArch64, scheduled={scheduled}");
            assert_eq!(rows[0].get(1), Some("0000000000001000"));
            assert_eq!(rows[0].get(2), Some("02 00 00 14"));
            assert!(rows[0][3].starts_with("b "));
            assert_eq!(rows[1].get(1), Some("0000000000001008"));
            assert_eq!(rows[1].get(2), Some("00 00 80 d2"));
        }
        Ok(())
    }

    #[test]
    fn instruction_trace_keeps_bytes_before_self_write() -> Result<(), Box<dyn Error>> {
        for scheduled in [false, true] {
            let mut emu = setup(Arch::X86_64, scheduled);
            emu.maps
                .create_map("code", 0x1000, 16, Permission::READ_WRITE_EXECUTE)?;
            // mov byte ptr [rip-7], 0x90 overwrites its own first byte.
            assert!(
                emu.maps
                    .write_bytes(0x1000, &[0xc6, 0x05, 0xf9, 0xff, 0xff, 0xff, 0x90])
            );
            let rows = run_trace(&mut emu, 0x1000, Some(0x1007))?;
            assert_eq!(emu.maps.read_byte(0x1000), Some(0x90));
            assert_eq!(rows.len(), 1, "scheduled={scheduled}");
            assert_eq!(rows[0].get(2), Some("c6 05 f9 ff ff ff 90"));
            assert!(rows[0][3].starts_with("mov"));
        }
        Ok(())
    }

    #[test]
    fn instruction_trace_records_the_terminating_syscall() -> Result<(), Box<dyn Error>> {
        for scheduled in [false, true] {
            let mut emu = setup(Arch::X86_64, scheduled);
            emu.maps
                .create_map("code", 0x1000, 16, Permission::READ_WRITE_EXECUTE)?;
            assert!(emu.maps.write_bytes(0x1000, &[0x31, 0xff, 0x0f, 0x05]));
            emu.regs_mut().rax = 60; // Linux exit.
            emu.cfg.trace_start = 2;
            let rows = run_trace(&mut emu, 0x1000, None)?;
            assert!(emu.process_terminated);
            assert_eq!(rows.len(), 1, "scheduled={scheduled}");
            assert_eq!(rows[0].get(0), Some("2"));
            assert_eq!(rows[0].get(1), Some("0000000000001002"));
            assert_eq!(rows[0].get(2), Some("0f 05"));
            // A trace that starts late still opens with the full register state.
            assert!(rows[0][4].contains("rbx:") && rows[0][4].contains("r15:"));
        }
        Ok(())
    }
}
