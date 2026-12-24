use std::fs::File;
use std::io::{self, BufRead, BufReader};

use crate::debug::console::Console;
use crate::debug::display_structure;
use crate::emu::Emu;
use crate::maps::mem64::Permission;
use crate::winapi::{winapi32, winapi64};
use crate::windows::peb::{peb32, peb64};

pub struct Script {
    code: Vec<String>,
    result: u64,
    skip: bool,
    looped: u64,
    trace: bool,
}

impl Default for Script {
    fn default() -> Self {
        Self::new()
    }
}

impl Script {
    pub fn new() -> Script {
        Script {
            code: Vec::new(),
            result: 0,
            skip: false,
            looped: 0,
            trace: false,
        }
    }

    pub fn load(&mut self, filename: &str) -> io::Result<()> {
        let file = File::open(filename)?;
        let lines = BufReader::new(file)
            .lines()
            .collect::<io::Result<Vec<_>>>()?;
        self.code.extend(lines);
        Ok(())
    }

    pub fn resolve(&self, arg: &str, i: usize, emu: &mut Emu) -> u64 {
        self.address(arg, emu, i).unwrap_or_else(|error| {
            log::warn!("{error}");
            0
        })
    }

    fn address(&self, arg: &str, emu: &Emu, line: usize) -> Result<u64, String> {
        let value = if arg == "result" {
            Some(self.result)
        } else if arg.starts_with("0x") || arg.starts_with("0X") {
            self.to_hex(arg)
        } else if let Ok(value) = arg.parse::<u64>() {
            Some(value)
        } else if emu.cfg.arch.is_aarch64() {
            emu.regs_aarch64().get_by_name(arg)
        } else if emu.regs().is_reg(arg) {
            Some(emu.regs().get_by_name(arg))
        } else {
            None
        };
        value.ok_or_else(|| format!("line {line}: invalid address or register {arg}"))
    }

    pub fn to_int(&self, s: &str) -> Option<u64> {
        match s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
            Some(hex) => u64::from_str_radix(hex, 16).ok(),
            None => s.parse().ok(),
        }
    }

    pub fn to_hex(&self, s: &str) -> Option<u64> {
        let digits = s
            .strip_prefix("0x")
            .or_else(|| s.strip_prefix("0X"))
            .unwrap_or(s);
        u64::from_str_radix(digits.strip_suffix('h').unwrap_or(digits), 16).ok()
    }

    /// The operand parser indexes the text between the brackets.
    fn memory_operand(operand: &str, line: usize) -> Result<&str, String> {
        match (operand.find('['), operand.rfind(']')) {
            (Some(open), Some(close)) if open < close => Ok(operand),
            _ => Err(format!(
                "line {line}: expected a memory operand like dword ptr [eax + 4]"
            )),
        }
    }

    pub fn run(&mut self, emu: &mut Emu) -> Result<(), String> {
        let previous = emu.running_script;
        emu.running_script = true;
        let result = self.execute_lines(emu);
        emu.running_script = previous;
        result
    }

    fn push(emu: &mut Emu, value: u64, line: usize) -> Result<(), String> {
        let sp = emu.sp();
        let written = if emu.cfg.arch.is_64bits() {
            emu.stack_push64(value)
        } else {
            emu.stack_push32(value as u32)
        };
        if !written {
            emu.set_sp(sp);
            return Err(format!("line {line}: stack write failed at SP {sp:#x}"));
        }
        Ok(())
    }

    fn call(&self, emu: &mut Emu, args: &[&str], line: usize) -> Result<(), String> {
        let Some((target, operands)) = args.split_first() else {
            return Err(format!("line {line}: call with no address"));
        };
        let address = self.address(target, emu, line)?;
        // Resolve every operand against the original registers, including SP.
        let values = operands
            .iter()
            .map(|arg| self.address(arg, emu, line))
            .collect::<Result<Vec<_>, _>>()?;
        let original_sp = emu.sp();
        let return_address = emu.pc();
        for value in values.into_iter().rev().chain([return_address]) {
            if let Err(error) = Self::push(emu, value, line) {
                emu.set_sp(original_sp);
                return Err(error);
            }
        }
        emu.set_pc(address);
        // A breakpoint can return control to the script before the callee returns.
        emu.run(Some(return_address))
            .map_err(|error| format!("line {line}: {error}"))?;
        Ok(())
    }

    fn execute_lines(&mut self, emu: &mut Emu) -> Result<(), String> {
        let mut i = 0;

        loop {
            i += 1;

            if i > self.code.len() {
                break;
            }
            let line = self.code[i - 1].trim();
            if line.is_empty() || line.starts_with(";") {
                continue;
            }
            let args: Vec<&str> = line.split_whitespace().collect();

            if self.trace {
                log::trace!("==> {} {}", i, line);
            }

            if line == "endif" {
                self.skip = false;
                continue;
            }

            if self.skip {
                continue;
            }

            match args[0] {
                "pr" => {
                    log::trace!("result: 0x{:x}", self.result);
                }
                "p" => {
                    if args.len() < 2 {
                        return Err(format!(
                            "line {i}: `p` command needs a message to be printed"
                        ));
                    }
                    let msg = args
                        .iter()
                        .skip(1)
                        .map(|s| s.to_owned())
                        .collect::<Vec<_>>()
                        .join(" ");

                    log::trace!("{}", msg);
                }
                "q" => {
                    emu.process_terminated = true;
                    return Ok(());
                }
                "r" => {
                    if args.len() == 1 {
                        if emu.cfg.arch.is_aarch64() {
                            emu.featured_regs_aarch64();
                        } else if emu.cfg.is_x64() {
                            emu.featured_regs64();
                        } else {
                            emu.featured_regs32();
                        }
                    } else if emu.cfg.arch.is_aarch64() {
                        match emu.regs_aarch64().get_by_name(args[1]) {
                            Some(val) => {
                                self.result = val;
                                log::trace!("\t{}: 0x{:016x}", args[1], val);
                            }
                            None => {
                                log::trace!("unknown aarch64 register: {} in line {}", args[1], i)
                            }
                        }
                    } else {
                        self.result = emu.regs().get_by_name(args[1]);

                        match args[1] {
                            "rax" => emu.regs().show_rax(&emu.maps, 0),
                            "rbx" => emu.regs().show_rbx(&emu.maps, 0),
                            "rcx" => emu.regs().show_rcx(&emu.maps, 0),
                            "rdx" => emu.regs().show_rdx(&emu.maps, 0),
                            "rsi" => emu.regs().show_rsi(&emu.maps, 0),
                            "rdi" => emu.regs().show_rdi(&emu.maps, 0),
                            "rbp" => log::trace!("\trbp: 0x{:x}", emu.regs().rbp),
                            "rsp" => log::trace!("\trsp: 0x{:x}", emu.regs().rsp),
                            "rip" => log::trace!("\trip: 0x{:x}", emu.regs().rip),
                            "eax" => emu.regs().show_eax(&emu.maps, 0),
                            "ebx" => emu.regs().show_ebx(&emu.maps, 0),
                            "ecx" => emu.regs().show_ecx(&emu.maps, 0),
                            "edx" => emu.regs().show_edx(&emu.maps, 0),
                            "esi" => emu.regs().show_esi(&emu.maps, 0),
                            "edi" => emu.regs().show_edi(&emu.maps, 0),
                            "esp" => log::trace!("\tesp: 0x{:x}", emu.regs().get_esp() as u32),
                            "ebp" => log::trace!("\tebp: 0x{:x}", emu.regs().get_ebp() as u32),
                            "eip" => log::trace!("\teip: 0x{:x}", emu.regs().get_eip() as u32),
                            "r8" => emu.regs().show_r8(&emu.maps, 0),
                            "r9" => emu.regs().show_r9(&emu.maps, 0),
                            "r10" => emu.regs().show_r10(&emu.maps, 0),
                            "r11" => emu.regs().show_r11(&emu.maps, 0),
                            "r12" => emu.regs().show_r12(&emu.maps, 0),
                            "r13" => emu.regs().show_r13(&emu.maps, 0),
                            "r14" => emu.regs().show_r14(&emu.maps, 0),
                            "r15" => emu.regs().show_r15(&emu.maps, 0),
                            "r8d" => emu.regs().show_r8d(&emu.maps, 0),
                            "r9d" => emu.regs().show_r9d(&emu.maps, 0),
                            "r10d" => emu.regs().show_r10d(&emu.maps, 0),
                            "r11d" => emu.regs().show_r11d(&emu.maps, 0),
                            "r12d" => emu.regs().show_r12d(&emu.maps, 0),
                            "r13d" => emu.regs().show_r13d(&emu.maps, 0),
                            "r14d" => emu.regs().show_r14d(&emu.maps, 0),
                            "r15d" => emu.regs().show_r15d(&emu.maps, 0),
                            "r8w" => emu.regs().show_r8w(&emu.maps, 0),
                            "r9w" => emu.regs().show_r9w(&emu.maps, 0),
                            "r10w" => emu.regs().show_r10w(&emu.maps, 0),
                            "r11w" => emu.regs().show_r11w(&emu.maps, 0),
                            "r12w" => emu.regs().show_r12w(&emu.maps, 0),
                            "r13w" => emu.regs().show_r13w(&emu.maps, 0),
                            "r14w" => emu.regs().show_r14w(&emu.maps, 0),
                            "r15w" => emu.regs().show_r15w(&emu.maps, 0),
                            "r8l" => emu.regs().show_r8l(&emu.maps, 0),
                            "r9l" => emu.regs().show_r9l(&emu.maps, 0),
                            "r10l" => emu.regs().show_r10l(&emu.maps, 0),
                            "r11l" => emu.regs().show_r11l(&emu.maps, 0),
                            "r12l" => emu.regs().show_r12l(&emu.maps, 0),
                            "r13l" => emu.regs().show_r13l(&emu.maps, 0),
                            "r14l" => emu.regs().show_r14l(&emu.maps, 0),
                            "r15l" => emu.regs().show_r15l(&emu.maps, 0),
                            "xmm0" => log::trace!("\txmm0: 0x{:x}", emu.regs().xmm0),
                            "xmm1" => log::trace!("\txmm1: 0x{:x}", emu.regs().xmm1),
                            "xmm2" => log::trace!("\txmm2: 0x{:x}", emu.regs().xmm2),
                            "xmm3" => log::trace!("\txmm3: 0x{:x}", emu.regs().xmm3),
                            "xmm4" => log::trace!("\txmm4: 0x{:x}", emu.regs().xmm4),
                            "xmm5" => log::trace!("\txmm5: 0x{:x}", emu.regs().xmm5),
                            "xmm6" => log::trace!("\txmm6: 0x{:x}", emu.regs().xmm6),
                            "xmm7" => log::trace!("\txmm7: 0x{:x}", emu.regs().xmm7),
                            "xmm8" => log::trace!("\txmm8: 0x{:x}", emu.regs().xmm8),
                            "xmm9" => log::trace!("\txmm9: 0x{:x}", emu.regs().xmm9),
                            "xmm10" => log::trace!("\txmm10: 0x{:x}", emu.regs().xmm10),
                            "xmm11" => log::trace!("\txmm11: 0x{:x}", emu.regs().xmm11),
                            "xmm12" => log::trace!("\txmm12: 0x{:x}", emu.regs().xmm12),
                            "xmm13" => log::trace!("\txmm13: 0x{:x}", emu.regs().xmm13),
                            "xmm14" => log::trace!("\txmm14: 0x{:x}", emu.regs().xmm14),
                            "xmm15" => log::trace!("\txmm15: 0x{:x}", emu.regs().xmm15),
                            _ => log::trace!("unknown register r `{}` in line {}", args[1], i),
                        }
                    }
                }
                "rc" => {
                    if args.len() != 3 {
                        log::trace!("expected: rc <register> <value>");
                    } else {
                        let value: u64 = self.address(args[2], emu, i)?;
                        if emu.cfg.arch.is_aarch64() {
                            if !emu.regs_aarch64_mut().set_by_name(args[1], value) {
                                log::trace!(
                                    "error in line {}, unknown aarch64 register: {}",
                                    i,
                                    args[1]
                                );
                            }
                        } else {
                            emu.regs_mut().set_by_name(args[1], value);
                        }
                    }
                }
                "mr" | "rm" => {
                    if args.len() < 2 {
                        return Err(format!("line {i}: command `mr` without arguments"));
                    }

                    let ins = args
                        .iter()
                        .skip(1)
                        .map(|s| s.to_owned())
                        .collect::<Vec<_>>()
                        .join(" ");

                    let ins = Self::memory_operand(&ins, i)?;
                    let value = match emu.memory_read(ins) {
                        Some(v) => v,
                        None => {
                            return Err(format!("line {i}: bad address."));
                        }
                    };
                    self.result = value;
                    log::trace!("0x{:x}", value);
                }
                "mw" | "wm" => {
                    // mw 0x11223344 dword ptr [eax + 3]

                    if args.len() < 3 {
                        return Err(format!("line {i}: command `mw` without arguments"));
                    }

                    let ins = args
                        .iter()
                        .skip(2)
                        .map(|s| s.to_owned())
                        .collect::<Vec<_>>()
                        .join(" ");

                    let value = self.address(args[1], emu, i)?;
                    let ins = Self::memory_operand(&ins, i)?;

                    if !emu.memory_write(ins, value) {
                        return Err(format!("line {i}: cannot write on `{}`", args[1]));
                    }
                }
                "mwb" => {
                    let ["mwb", address, bytes @ ..] = args.as_slice() else {
                        return Err(format!("line {i}: expected mwb <address> <hex bytes>"));
                    };
                    if bytes.is_empty() {
                        return Err(format!("line {i}: expected at least one hex byte"));
                    }
                    let addr = self.address(address, emu, i)?;
                    if !emu.maps.write_spaced_bytes(addr, &bytes.join(" ")) {
                        return Err(format!(
                            "line {i}: invalid bytes or unwritable range at {addr:#x}"
                        ));
                    }
                }
                "b" => {
                    emu.bp.show();
                }
                "ba" => {
                    if args.len() < 2 {
                        return Err(format!("line {i}: address is missing"));
                    }
                    let addr = self.address(args[1], emu, i)?;
                    emu.bp.add_bp(addr);
                }
                "bmr" => {
                    if args.len() < 2 {
                        return Err(format!("line {i}: address is missing"));
                    }
                    let addr = self.address(args[1], emu, i)?;

                    emu.bp.add_bp_mem_read(addr);
                }
                "bmw" => {
                    if args.len() < 2 {
                        return Err(format!("line {i}: address is missing"));
                    }
                    let addr = self.address(args[1], emu, i)?;
                    emu.bp.add_bp_mem_write(addr);
                }
                "bi" => {
                    if args.len() < 2 {
                        return Err(format!("line {i}: number is missing"));
                    }
                    let num = match self.to_int(args[1]) {
                        Some(v) => v,
                        None => {
                            return Err(format!("line {i}: bad number"));
                        }
                    };
                    emu.bp.add_bp_instruction(num);
                    emu.exp = num;
                }
                "bc" => {
                    emu.clear_breakpoints();
                }
                "bcmp" => {
                    emu.break_on_next_cmp = true;
                }
                "cls" => {
                    log::trace!("{}", emu.colors.clear_screen);
                }
                "s" => {
                    if emu.cfg.arch.is_aarch64() {
                        emu.maps.dump_qwords(emu.sp(), 10);
                    } else if emu.cfg.is_x64() {
                        emu.maps.dump_qwords(emu.regs().rsp, 10);
                    } else {
                        emu.maps.dump_dwords(emu.regs().get_esp(), 10);
                    }
                }
                "v" => {
                    if emu.cfg.arch.is_aarch64() {
                        emu.maps.dump_qwords(emu.sp().wrapping_sub(0x100), 100);
                    } else if emu.cfg.is_x64() {
                        emu.maps.dump_qwords(emu.regs().rbp - 0x100, 100);
                    } else {
                        emu.maps.dump_dwords(emu.regs().get_ebp() - 0x100, 100);
                        emu.maps.get_mem("stack").print_dwords_from_to(
                            emu.regs().get_ebp(),
                            emu.regs().get_ebp() + 0x100,
                        );
                    }
                }
                "sv" => {
                    if args.len() < 2 {
                        return Err(format!("line {i}: number is missing"));
                    }
                    let num = match self.to_int(args[1]) {
                        Some(v) => v,
                        None => {
                            return Err(format!("line {i}: bad number"));
                        }
                    };
                    emu.cfg.verbose = num as u32;
                }
                "tr" => {
                    if args.len() < 2 {
                        return Err(format!("line {i}: register is missing"));
                    }
                    emu.cfg.trace_reg = true;
                    emu.cfg.reg_names.push(args[1].to_string());
                }
                "trc" => {
                    emu.cfg.trace_reg = false;
                    emu.cfg.reg_names.clear();
                }
                "pos" => {
                    log::trace!("pos = 0x{:x}", emu.pos);
                }
                "c" => {
                    emu.run(None)
                        .map_err(|error| format!("line {i}: {error}"))?;
                }
                "cr" => {
                    emu.run_until_ret()
                        .map_err(|error| format!("line {i}: {error}"))?;
                }
                "f" => {
                    if emu.cfg.arch.is_aarch64() {
                        let nzcv = &emu.regs_aarch64().nzcv;
                        log::trace!("NZCV: N={} Z={} C={} V={}", nzcv.n, nzcv.z, nzcv.c, nzcv.v);
                    } else {
                        emu.flags().print();
                    }
                }
                "fc" => {
                    if emu.cfg.arch.is_aarch64() {
                        let nzcv = &mut emu.regs_aarch64_mut().nzcv;
                        nzcv.n = false;
                        nzcv.z = false;
                        nzcv.c = false;
                        nzcv.v = false;
                    } else {
                        emu.flags_mut().clear();
                    }
                }
                "fz" => {
                    if emu.cfg.arch.is_aarch64() {
                        let nzcv = &mut emu.regs_aarch64_mut().nzcv;
                        nzcv.z = !nzcv.z;
                    } else {
                        emu.flags_mut().f_zf = !emu.flag_zf();
                    }
                }
                "fs" => {
                    if emu.cfg.arch.is_aarch64() {
                        let nzcv = &mut emu.regs_aarch64_mut().nzcv;
                        nzcv.n = !nzcv.n;
                    } else {
                        emu.flags_mut().f_sf = !emu.flag_sf();
                    }
                }
                "mc" | "mca" => {
                    let (name, addr, size) = match args.as_slice() {
                        ["mc", name, size] => (*name, None, *size),
                        ["mca", name, addr, size] => {
                            (*name, Some(self.address(addr, emu, i)?), *size)
                        }
                        _ => {
                            return Err(format!(
                                "line {i}: expected mc <map> <size> or mca <map> <address> <size>"
                            ));
                        }
                    };
                    let size = self
                        .to_int(size)
                        .ok_or_else(|| format!("line {i}: invalid map size {size}"))?;
                    let base = match addr {
                        Some(addr) => addr,
                        None => emu
                            .maps
                            .alloc(size)
                            .ok_or_else(|| format!("line {i}: no space for map {name}"))?,
                    };
                    emu.maps
                        .create_map(name, base, size, Permission::READ_WRITE_EXECUTE)
                        .map_err(|error| {
                            format!("line {i}: cannot create map {name} at {base:#x}: {error}")
                        })?;
                    if addr.is_none() {
                        self.result = base;
                    }
                    log::trace!("allocated {name} at {base:#x}, size {size}");
                }
                "ml" => {
                    let (name, file, offset) = match args.as_slice() {
                        ["ml", name, file] => (*name, *file, 0),
                        ["ml", name, file, offset] => (
                            *name,
                            *file,
                            self.to_int(offset)
                                .ok_or_else(|| format!("line {i}: invalid offset {offset}"))?,
                        ),
                        _ => return Err(format!("line {i}: expected ml <map> <file> [offset]")),
                    };
                    emu.maps
                        .load_file_into_map(name, file, offset)
                        .map_err(|error| {
                            format!("line {i}: cannot load {file} into {name}: {error}")
                        })?;
                }
                "mn" => {
                    // mn <address>
                    if args.len() != 2 {
                        return Err(format!("line {i}: `mn` needs an address"));
                    }

                    let addr = self.address(args[1], emu, i)?;

                    let name = match emu.maps.get_addr_name(addr) {
                        Some(n) => n,
                        None => {
                            return Err(format!("line {i}: address not found on any map"));
                        }
                    };

                    let Some(mem) = emu.maps.get_mem_by_addr(addr) else {
                        return Err(format!("line {i}: address not found on any map"));
                    };
                    if emu.cfg.is_x64() {
                        log::trace!(
                            "map: {} 0x{:x}-0x{:x} ({})",
                            name,
                            mem.get_base(),
                            mem.get_bottom(),
                            mem.size()
                        );
                    } else {
                        log::trace!(
                            "map: {} 0x{:x}-0x{:x} ({})",
                            name,
                            mem.get_base() as u32,
                            mem.get_bottom() as u32,
                            mem.size()
                        );
                    }
                }
                "ma" => {
                    emu.maps.show_allocs();
                }
                "md" => {
                    // md <addr>
                    if args.len() != 2 {
                        return Err(format!("line {i}: address missing"));
                    }

                    let addr = self.address(args[1], emu, i)?;

                    emu.maps.dump(addr);
                }
                "mrd" => {
                    // mrd <addr> <n>
                    if args.len() != 3 {
                        return Err(format!("line {i}: address or number of dwords missing"));
                    }

                    let addr = self.address(args[1], emu, i)?;

                    let num = match self.to_int(args[2]) {
                        Some(v) => v,
                        None => {
                            return Err(format!("line {i}: bad number"));
                        }
                    };

                    emu.maps.dump_dwords(addr, num);
                }
                "mrq" => {
                    // mrq <addr> <n>
                    if args.len() != 3 {
                        return Err(format!("line {i}: address or number of qwords missing"));
                    }

                    let addr = self.address(args[1], emu, i)?;

                    let num = match self.to_int(args[2]) {
                        Some(v) => v,
                        None => {
                            return Err(format!("line {i}: bad number"));
                        }
                    };

                    emu.maps.dump_qwords(addr, num);
                }
                "mds" => {
                    // mds <addr>
                    if args.len() != 2 {
                        return Err(format!("line {i}: address is missing"));
                    }

                    let addr = self.address(args[1], emu, i)?;

                    if emu.cfg.is_x64() {
                        log::trace!("0x{:x}: '{}'", addr, emu.maps.read_string(addr));
                    } else {
                        log::trace!("0x{:x}: '{}'", addr as u32, emu.maps.read_string(addr));
                    }
                }
                "mdw" => {
                    // mdw <addr>
                    if args.len() != 2 {
                        return Err(format!("line {i}: address is missing"));
                    }

                    let addr = self.address(args[1], emu, i)?;

                    if emu.cfg.is_x64() {
                        log::trace!("0x{:x}: '{}'", addr, emu.maps.read_wide_string(addr));
                    } else {
                        log::trace!("0x{:x}: '{}'", addr as u32, emu.maps.read_wide_string(addr));
                    }
                }
                "mdd" => {
                    // mdd <addr> <sz> <filename>
                    if args.len() != 4 {
                        return Err(format!("line {i}: address, size or filename is missing"));
                    }

                    let addr = self.address(args[1], emu, i)?;

                    let sz = match self.to_int(args[2]) {
                        Some(v) => v,
                        None => {
                            return Err(format!("line {i}: bad size"));
                        }
                    };

                    if sz == 0 {
                        return Err(format!("line {i}: bad size"));
                    }
                    emu.maps.save(addr, sz, args[3].to_string());
                }
                "mdda" => {
                    // mdda <folder>
                    if args.len() != 2 {
                        return Err(format!("line {i}: folder is required"));
                    }
                    emu.maps.save_all_allocs(args[1].to_string());
                }
                "mt" => {
                    if emu.maps.mem_test() {
                        log::trace!("mem tests passed ok.");
                    } else {
                        log::trace!("memory errors.");
                    }
                }
                "pc" => {
                    if args.len() != 2 {
                        return Err(format!("line {i}: address is missing"));
                    }
                    let addr = self.address(args[1], emu, i)?;
                    emu.set_pc(addr);
                }
                "eip" => {
                    // eip <addr>
                    if args.len() != 2 {
                        return Err(format!("line {i}: address is missing"));
                    }

                    let addr = self.address(args[1], emu, i)?;

                    emu.set_eip(addr, false);
                }
                "rip" => {
                    // rip <addr>
                    if args.len() != 2 {
                        return Err(format!("line {i}: address is missing"));
                    }

                    let addr = self.address(args[1], emu, i)?;

                    emu.set_rip_with_check(addr, false);
                }
                "push" => {
                    // push <hexvalue>
                    if args.len() != 2 {
                        return Err(format!("line {i}: hex value is missing"));
                    }

                    let value = self.address(args[1], emu, i)?;

                    Self::push(emu, value, i)?;
                }
                "pop" => {
                    // pop
                    if args.len() != 1 {
                        return Err(format!("line {i}: no args required."));
                    }

                    self.result = if emu.cfg.arch.is_64bits() {
                        emu.stack_pop64(false)
                    } else {
                        emu.stack_pop32(false).map(u64::from)
                    }
                    .ok_or_else(|| format!("line {i}: pop failed"))?;
                    log::trace!("popped value {:#x}", self.result);
                }
                "fpu" => emu.fpu_mut().print(),
                "md5" => {
                    // md5 <mapname>
                    if args.len() != 2 {
                        return Err(format!("line {i}: expected md5 <map>"));
                    }

                    let mem = emu
                        .maps
                        .get_map_by_name(args[1])
                        .ok_or_else(|| format!("line {i}: unknown map {}", args[1]))?;
                    let md5 = mem.md5();
                    log::trace!("md5sum: {:x}", md5);
                }
                "ss" => {
                    // ss <mapname> <string>
                    if args.len() < 3 {
                        return Err(format!("line {i}: need map name and string"));
                    }

                    let kw = args[2..].join(" ");

                    let result = match emu.maps.search_string(&kw, args[1]) {
                        Some(v) => v,
                        None => {
                            log::trace!("string not found");
                            continue;
                        }
                    };

                    for addr in result.iter() {
                        if emu.cfg.is_x64() {
                            log::trace!("found 0x{:x} '{}'", *addr, emu.maps.read_string(*addr));
                        } else {
                            log::trace!(
                                "found 0x{:x} '{}'",
                                *addr as u32,
                                emu.maps.read_string(*addr)
                            );
                        }
                    }
                }
                "sb" => {
                    // sb <map> <spaced bytes>
                    if args.len() < 3 {
                        return Err(format!("line {i}: need map name and spaced bytes"));
                    }

                    let hits = emu.maps.search_spaced_bytes(&args[2..].join(" "), args[1]);
                    if hits.is_empty() {
                        log::trace!("bytes not found.");
                    }
                    for addr in hits {
                        log::trace!("found at {addr:#x}");
                    }
                }
                "sba" => {
                    // sba <spaced bytes>

                    if args.len() < 2 {
                        return Err(format!("line {i}: expected sba <hex bytes>"));
                    }
                    let results = emu.maps.search_spaced_bytes_in_all(&args[1..].join(" "));
                    for addr in results.iter() {
                        log::trace!("found at 0x{:x}", addr);
                        self.result = *addr;
                    }
                }
                "ssa" => {
                    // ssa <string>

                    let s = args
                        .iter()
                        .skip(1)
                        .map(|s| s.to_owned())
                        .collect::<Vec<_>>()
                        .join(" ");

                    emu.maps.search_string_in_all(s);
                }
                "seh" => {
                    log::trace!("0x{:x}", emu.seh());
                }
                "veh" => {
                    let list = emu.veh_list();
                    if list.is_empty() {
                        log::trace!("no VEH handlers");
                    } else {
                        for (i, h) in list.iter().enumerate() {
                            log::trace!("  [{}] 0x{:x}", i, h);
                        }
                    }
                }
                "ll" => {
                    if args.len() != 2 {
                        return Err(format!("line {i}: expected ll <address>"));
                    }
                    let addr = self.address(args[1], emu, i)?;
                    let mut ptr = addr;
                    loop {
                        log::trace!("- 0x{:x}", ptr);
                        ptr = match emu.maps.read_dword(ptr) {
                            Some(v) => v.into(),
                            None => break,
                        };
                        if ptr == 0 || ptr == addr {
                            break;
                        }
                    }
                }
                "n" => {
                    emu.step();
                }
                "m" => {
                    emu.maps.print_maps();
                }
                "ms" => {
                    // ms <keyword>
                    if args.len() != 2 {
                        return Err(format!("line {i}: `ms` command needs a keyword"));
                    }
                    emu.maps.print_maps_keyword(args[1]);
                }
                "d" => {
                    // d <addr> <sz>
                    if args.len() != 3 {
                        return Err(format!(
                            "line {i}: `d` command needs an address to disassemble and amount of bytes"
                        ));
                    }

                    let addr = self.address(args[1], emu, i)?;

                    let sz = match self.to_int(args[2]) {
                        Some(v) => v,
                        None => {
                            return Err(format!("line {i}: bad size"));
                        }
                    };

                    emu.disassemble(addr, sz as u32);
                }
                "ldr" => {
                    // ldr
                    if emu.cfg.is_x64() {
                        peb64::show_linked_modules(emu);
                    } else {
                        peb32::show_linked_modules(emu);
                    }
                }
                "iat" => {
                    // iat <keyword>
                    if args.len() != 2 {
                        return Err(format!("line {i}: keyword expected"));
                    }

                    let addr: u64;
                    let lib: String;
                    let name: String;
                    if emu.cfg.is_x64() {
                        (addr, lib, name) = winapi64::kernel32::search_api_name(emu, args[1]);
                    } else {
                        (addr, lib, name) = winapi32::kernel32::search_api_name(emu, args[1]);
                    }

                    if addr == 0 {
                        log::trace!("api not found on iat.");
                    } else {
                        log::trace!("found: 0x{:x} {}!{}", addr, lib, name);
                    }
                }
                "iatx" => {
                    // iatx <api>
                    //TODO: implement this well
                    if args.len() != 2 {
                        return Err(format!("line {i}: api expected"));
                    }

                    let addr: u64;
                    let lib: String;
                    let name: String;
                    if emu.cfg.is_x64() {
                        (addr, lib, name) = winapi64::kernel32::search_api_name(emu, args[1]);
                    } else {
                        (addr, lib, name) = winapi32::kernel32::search_api_name(emu, args[1]);
                    }

                    if addr == 0 {
                        log::trace!("api not found on iat.");
                    } else {
                        log::trace!("found: 0x{:x} {}!{}", addr, lib, name);
                    }
                }
                "iatd" => {
                    // iatd <module>
                    if args.len() != 2 {
                        return Err(format!("line {i}: module expected"));
                    }
                    if emu.cfg.is_x64() {
                        winapi64::kernel32::dump_module_iat(emu, args[1]);
                    } else {
                        winapi32::kernel32::dump_module_iat(emu, args[1]);
                    }
                }
                "dt" => {
                    // dt <structure> <address>
                    if args.len() != 3 {
                        return Err(format!("line {i}: structure and address expected"));
                    }

                    let addr = self.address(args[2], emu, i)?;

                    display_structure(args[1], addr, &emu.maps);
                }
                "if" => {
                    // if result == rax
                    // if rbx > 0x123

                    if args.len() != 4 {
                        return Err(format!("line {i}: incomplete `if`"));
                    }

                    let a: u64 = self.address(args[1], emu, i)?;
                    let b: u64 = self.address(args[3], emu, i)?;

                    if args[2] == "==" {
                        if a != b {
                            self.skip = true;
                        }
                    } else if args[2] == "!=" {
                        if a == b {
                            self.skip = true;
                        }
                    } else if args[2] == ">" {
                        if a <= b {
                            self.skip = true;
                        }
                    } else if args[2] == "<" {
                        if a >= b {
                            self.skip = true;
                        }
                    } else if args[2] == ">=" {
                        if a < b {
                            self.skip = true;
                        }
                    } else if args[2] == "<=" {
                        if a > b {
                            self.skip = true;
                        }
                    } else {
                        return Err(format!("line {i}: unknown comparison operator"));
                    }
                }
                "console" => {
                    Console::spawn_console(emu);
                }
                "call" => self.call(emu, &args[1..], i)?,
                "set" => {
                    //set <hexnum>
                    if args.len() < 2 {
                        {
                            return Err(format!("line {i}: call with no value"));
                        }
                    }

                    let value = self.address(args[1], emu, i)?;

                    self.result = value;
                }
                "loop" => {
                    self.looped = i as u64;
                }
                "endloop" => {
                    if self.result <= 1 {
                        self.looped = 0;
                        continue;
                    }

                    self.result -= 1;
                    i = self.looped as usize;
                    continue;
                }
                "trace" => {
                    self.trace = true;
                }

                _ => {
                    return Err(format!("line {i}: unknown command {}", args[0]));
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::Script;
    use crate::arch::{Arch, OperatingSystem};
    use crate::emu::Emu;
    use crate::maps::mem64::Permission;

    const STACK_TOP: u64 = 0x9000;

    fn script(lines: &str) -> Script {
        Script {
            code: lines.lines().map(str::to_owned).collect(),
            ..Script::new()
        }
    }

    fn guest(arch: Arch) -> Emu {
        let mut emu = Emu::new(arch);
        emu.set_os(OperatingSystem::Linux);
        emu.maps
            .create_map("stack", 0x8000, 0x2000, Permission::READ_WRITE)
            .expect("stack map");
        emu.set_sp(STACK_TOP);
        emu.running_script = false;
        emu
    }

    #[test]
    fn numbers_accept_decimal_and_prefixed_hexadecimal() {
        let script = Script::new();
        for (text, int, hex) in [
            ("0x10", Some(16), Some(16)),
            ("0X1f", Some(31), Some(31)),
            ("16", Some(16), Some(0x16)),
            ("1f", None, Some(0x1f)),
            ("1fh", None, Some(0x1f)),
            ("0x1Fh", None, Some(0x1f)),
            ("ffffffffffffffff", None, Some(u64::MAX)),
            ("0x10000000000000000", None, None),
            ("-1", None, None),
            ("0x", None, None),
            ("h", None, None),
            ("", None, None),
            ("zz", None, None),
        ] {
            assert_eq!(script.to_int(text), int, "to_int({text:?})");
            assert_eq!(script.to_hex(text), hex, "to_hex({text:?})");
        }
    }

    #[test]
    fn operands_resolve_numbers_registers_and_the_last_result() {
        let mut emu = guest(Arch::X86_64);
        emu.regs_mut().rbx = 0x1122_3344_5566_7788;
        let mut script = Script::new();
        script.result = 0x42;
        for (operand, value) in [
            ("result", 0x42),
            ("0x20", 0x20),
            ("0X20", 0x20),
            ("20", 20),
            ("rbx", 0x1122_3344_5566_7788),
            ("ebx", 0x5566_7788),
            ("bl", 0x88),
        ] {
            assert_eq!(script.address(operand, &emu, 1), Ok(value), "{operand}");
        }
        for operand in ["", "0x", "0xzz", "-1", "x0", "Result", "20h"] {
            let error = script.address(operand, &emu, 4).expect_err(operand);
            assert_eq!(
                error,
                format!("line 4: invalid address or register {operand}")
            );
            assert_eq!(script.resolve(operand, 4, &mut emu), 0);
        }

        let mut emu = guest(Arch::Aarch64);
        emu.regs_aarch64_mut().x[3] = 0x77;
        assert_eq!(script.address("x3", &emu, 1), Ok(0x77));
        assert!(script.address("rbx", &emu, 1).is_err());
    }

    #[test]
    fn conditions_skip_the_block_until_endif() {
        for (operator, left, right, taken) in [
            ("==", 5, 5, true),
            ("==", 5, 6, false),
            ("!=", 5, 6, true),
            ("!=", 5, 5, false),
            (">", 6, 5, true),
            (">", 5, 5, false),
            ("<", 5, 6, true),
            ("<", 5, 5, false),
            (">=", 5, 5, true),
            (">=", 4, 5, false),
            ("<=", 5, 5, true),
            ("<=", 6, 5, false),
        ] {
            let mut emu = guest(Arch::X86_64);
            // A skipped block is not parsed, so its invalid command is harmless.
            let invalid = if taken { "; taken" } else { "bogus" };
            let lines = format!(
                "set {left}\n  ; comment\n\nif result {operator} {right}\nrc rax 1\n{invalid}\nendif\nrc rbx 2\n"
            );
            script(&lines).run(&mut emu).expect(operator);
            let case = format!("{left} {operator} {right}");
            assert_eq!(emu.regs().rax, u64::from(taken), "{case}");
            assert_eq!(emu.regs().rbx, 2, "{case}");
        }
    }

    #[test]
    fn loop_repeats_the_body_result_times() {
        for count in [0, 1, 3] {
            let mut emu = guest(Arch::X86_64);
            let mut looped = script(&format!("set {count}\nloop\npush result\nendloop\n"));
            looped.run(&mut emu).expect("loop");
            // The body always runs once, like a do-while.
            let passes = count.max(1);
            assert_eq!(emu.sp(), STACK_TOP - 8 * passes, "count {count}");
            assert_eq!(emu.maps.read_qword(emu.sp()), Some(count.min(1)));
            assert_eq!(emu.maps.read_qword(STACK_TOP - 8), Some(count));
        }
    }

    #[test]
    fn push_and_pop_use_the_guest_word_size() {
        for (arch, width) in [(Arch::X86, 4), (Arch::X86_64, 8), (Arch::Aarch64, 8)] {
            let mut emu = guest(arch);
            let mut stack = script("push 0x1122334455667788\npush 7\npop\n");
            stack.run(&mut emu).expect("push and pop");
            assert_eq!(stack.result, 7, "{arch:?}");
            assert_eq!(emu.sp(), STACK_TOP - width, "{arch:?}");
            let pushed = if width == 4 {
                0x5566_7788
            } else {
                0x1122_3344_5566_7788
            };
            let mut pop = script("pop\n");
            pop.run(&mut emu).expect("pop");
            assert_eq!(pop.result, pushed, "{arch:?}");
            assert_eq!(emu.sp(), STACK_TOP, "{arch:?}");
        }
    }

    #[test]
    fn commands_update_the_debugger_state() {
        let mut emu = guest(Arch::X86_64);
        let mut state = script(
            "rc rax 0x1234\nr rax\nba 0x1000\nbmr 0x2000\nbmw 0x3000\nbi 5\nbcmp\nsv 3\n\
             tr rax\ntr rbx\npc 0x4000\nfz\nfs\n",
        );
        state.run(&mut emu).expect("state commands");
        assert_eq!(state.result, 0x1234);
        assert_eq!(emu.regs().rax, 0x1234);
        assert!(emu.bp.is_bp(0x1000));
        assert!(emu.bp.is_bp_mem_read(0x2000));
        assert!(emu.bp.is_bp_mem_write_addr(0x3000));
        assert!(emu.bp.is_bp_instruction(5));
        assert_eq!(emu.exp, 5);
        assert!(emu.break_on_next_cmp);
        assert_eq!(emu.cfg.verbose, 3);
        assert!(emu.cfg.trace_reg);
        assert_eq!(emu.cfg.reg_names, ["rax", "rbx"]);
        assert_eq!(emu.pc(), 0x4000);
        assert!(emu.flag_zf() && emu.flag_sf());
        assert!(!emu.process_terminated);
        assert!(!emu.running_script);

        // `q` ends the script, so the register write after it never runs.
        script("fz\nbc\ntrc\nq\nrc rax 9\n")
            .run(&mut emu)
            .expect("quit");
        assert!(!emu.flag_zf() && emu.flag_sf());
        assert!(!emu.bp.is_bp(0x1000) && !emu.bp.is_bp_instruction(5));
        assert!(!emu.cfg.trace_reg && emu.cfg.reg_names.is_empty());
        assert!(emu.process_terminated);
        assert_eq!(emu.regs().rax, 0x1234);

        script("fc\n").run(&mut emu).expect("clear flags");
        assert!(!emu.flag_sf());
    }

    #[test]
    fn aarch64_commands_use_its_registers_and_flags() {
        let mut emu = guest(Arch::Aarch64);
        let mut state = script("rc x5 0x55\nr x5\nrc nope 1\nr nope\nfz\nfs\npc 0x4000\n");
        state.run(&mut emu).expect("aarch64 commands");
        assert_eq!(state.result, 0x55);
        let regs = emu.regs_aarch64();
        assert_eq!(regs.x[5], 0x55);
        assert_eq!(regs.pc, 0x4000);
        assert!(regs.nzcv.z && regs.nzcv.n && !regs.nzcv.c && !regs.nzcv.v);

        script("fc\n").run(&mut emu).expect("clear flags");
        let nzcv = &emu.regs_aarch64().nzcv;
        assert!(!nzcv.z && !nzcv.n);
    }

    #[test]
    fn a_failed_search_does_not_end_the_script() {
        let mut emu = guest(Arch::X86_64);
        let mut search = script(
            "mca data 0x20000 0x10\nmwb 0x20004 68 69 00\nss data absent\nss missing hi\n\
             sb data ff ee\nsba 68 69 00\nrc rax result\n",
        );
        search.run(&mut emu).expect("search commands");
        assert_eq!(emu.regs().rax, 0x20004);
    }

    #[test]
    fn malformed_commands_report_their_line_and_stop_the_script() {
        for command in [
            "bogus",
            "p",
            "mr",
            "mr eax",
            "mr dword ptr ]eax[",
            "mr dword ptr [0x999999]",
            "mw 1",
            "mw nope dword ptr [0x8000]",
            "mw 1 eax",
            "mw 1 dword ptr [0x999999]",
            "ba",
            "ba nope",
            "bmr",
            "bmw",
            "bi",
            "bi zz",
            "sv",
            "sv zz",
            "tr",
            "mc data",
            "mca data 0x20000",
            "mc data zz",
            "ml data",
            "mn",
            "mn 0x999999",
            "md",
            "mrd 0x8000",
            "mrd 0x8000 zz",
            "mrq 0x8000",
            "mrq 0x8000 zz",
            "mds",
            "mdw",
            "mdd 0x8000 8",
            "mdd 0x8000 zz out.bin",
            "mdd 0x8000 0 out.bin",
            "mdda",
            "pc",
            "pc nope",
            "eip",
            "rip",
            "push",
            "push nope",
            "pop 1",
            "md5",
            "md5 missing",
            "ss data",
            "sb data",
            "sba",
            "ll",
            "ms",
            "d 0x8000",
            "d 0x8000 zz",
            "iat",
            "iatx",
            "iatd",
            "dt PEB",
            "if result ==",
            "if result ~ 1",
            "if nope == 1",
            "set",
            "set nope",
            "call",
            "call nope",
        ] {
            let mut emu = guest(Arch::X86_64);
            let lines = format!("; header\nrc rax 1\n{command}\nrc rax 2\n");
            let error = script(&lines).run(&mut emu).expect_err(command);
            assert!(error.starts_with("line 3: "), "{command}: {error}");
            assert_eq!(emu.regs().rax, 1, "{command}");
            assert!(!emu.running_script, "{command}");
            assert_eq!(emu.sp(), STACK_TOP, "{command}");
        }
    }

    #[test]
    fn stack_commands_fail_without_usable_stack_memory() {
        for arch in [Arch::X86, Arch::X86_64] {
            for (command, mapped) in [("push 1", true), ("pop", false)] {
                let mut emu = Emu::new(arch);
                if mapped {
                    emu.maps
                        .create_map("stack", 0x6000, 0x1000, Permission::READ)
                        .expect("read-only stack");
                }
                emu.set_sp(0x7000);
                let error = script(command).run(&mut emu).expect_err(command);
                assert!(error.starts_with("line 1: "), "{command}: {error}");
                assert_eq!(emu.sp(), 0x7000, "{arch:?} {command}");
            }
        }
    }
}
