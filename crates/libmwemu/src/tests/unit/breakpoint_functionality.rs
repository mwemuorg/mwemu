use std::fs;

use crate::arch::{Arch, OperatingSystem};
use crate::debug::breakpoint::Breakpoint;
use crate::debug::script::Script;
use crate::emu::Emu;
use crate::maps::mem64::Permission;
use crate::threading::context::ThreadContext;
use crate::windows::structures::{ExceptionPointers, Structure};

const ENTRY: u64 = 0x1000;

#[test]
fn replacing_or_clearing_breakpoints_removes_all_previous_triggers() {
    let mut bp = Breakpoint::new();
    bp.set_instruction(3);
    bp.set_mem_read(ENTRY);
    assert_eq!(bp.get_instruction(), 0);
    bp.set_mem_write(ENTRY);
    assert_eq!(bp.get_mem_read(), 0);
    bp.set_bp(ENTRY);
    assert_eq!(bp.get_mem_write(), 0);
    bp.clear_bp();
    assert_eq!(bp.get_bp(), 0);

    let mut emu = Emu::new(Arch::X86);
    emu.bp.add_bp(ENTRY);
    emu.bp.add_bp_instruction(3);
    emu.bp.add_bp_mem_read(ENTRY);
    emu.bp.add_bp_mem_write(ENTRY);
    emu.clear_breakpoints();
    assert!(!emu.bp.is_bp(ENTRY));
    assert!(!emu.bp.is_bp_instruction(3));
    assert!(!emu.bp.is_bp_mem_read(ENTRY));
    assert!(!emu.bp.is_bp_mem_write_addr(ENTRY));
    assert_eq!(emu.exp, u64::MAX);
}

#[test]
fn debugger_reads_both_exception_pointers_at_guest_width() {
    fn check<P: Copy + Into<u64>>(arch: Arch, record: P, context: P)
    where
        ExceptionPointers<P>: Structure,
    {
        let mut emu = Emu::new(arch);
        let width = size_of::<P>() as u64;
        emu.maps
            .create_map("pointers", ENTRY, 2 * width, Permission::READ_WRITE)
            .unwrap();
        for (addr, pointer) in [(ENTRY, record), (ENTRY + width, context)] {
            assert!(
                emu.maps
                    .write_bytes(addr, &pointer.into().to_le_bytes()[..width as usize])
            );
        }
        let pointers = ExceptionPointers::<P>::load(ENTRY, &emu.maps).unwrap();
        assert_eq!(pointers.exception_record.into(), record.into());
        assert_eq!(pointers.context_record.into(), context.into());
        let last = ENTRY + width;
        assert!(ExceptionPointers::<P>::load(last, &emu.maps).is_err());
        let partial = format!(
            "{:?}",
            ExceptionPointers::<P>::load_partial(last, &emu.maps)
        );
        assert!(partial.contains(&format!("exception_record: {}", context.into())));
        assert!(partial.contains("context_record: <unreadable>"));
    }

    check(Arch::X86, 0x10u32, 0x20);
    check(Arch::X86_64, 0x1_0000_0010u64, 0x2_0000_0020);
}

fn guest(arch: Arch, code: &[u8]) -> Emu {
    let mut emu = Emu::new(arch);
    emu.set_os(OperatingSystem::Linux);
    emu.maps
        .create_map(
            "code",
            ENTRY,
            code.len() as u64,
            Permission::READ_WRITE_EXECUTE,
        )
        .unwrap();
    assert!(emu.maps.write_bytes(ENTRY, code));
    emu.set_pc(ENTRY);
    emu
}

#[test]
fn script_call_reports_invalid_arguments_and_unwritable_stack() {
    const STACK: u64 = 0x3000;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("call.mwemu");
    for arch in [Arch::X86, Arch::X86_64] {
        for (args, writable_stack) in [("invalid 7", true), ("7", false)] {
            let mut emu = guest(arch, &[0x90, 0xc3]); // nop; ret
            emu.set_sp(STACK);
            emu.running_script = false;
            let permissions = if writable_stack {
                Permission::READ_WRITE
            } else {
                Permission::READ
            };
            emu.maps
                .create_map("stack", STACK - 0x1000, 0x1000, permissions)
                .unwrap();
            fs::write(
                &path,
                format!("; check the line number\ncall {:#x} {args}\n", ENTRY + 1),
            )
            .unwrap();
            let mut script = Script::new();
            script.load(path.to_str().unwrap()).unwrap();
            let error = script.run(&mut emu).unwrap_err();
            assert!(error.contains("line 2"), "{error}");
            assert_eq!(emu.sp(), STACK);
            assert_eq!(emu.pc(), ENTRY);
            assert!(!emu.running_script);
        }
    }
}

#[test]
fn script_call_reports_guest_execution_errors() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("invalid-target.mwemu");
    fs::write(&path, "call 0x9000\n").unwrap();
    let mut emu = guest(Arch::X86_64, &[0x90]);
    emu.maps
        .create_map("stack", 0x2000, 0x1000, Permission::READ_WRITE)
        .unwrap();
    emu.set_sp(0x3000);
    emu.running_script = false;
    let mut script = Script::new();
    script.load(path.to_str().unwrap()).unwrap();
    let error = script.run(&mut emu).unwrap_err();
    assert!(error.contains("line 1"), "{error}");
    assert!(!emu.running_script);
}

#[test]
fn script_memory_breakpoints_pause_after_the_access_and_resume_once() {
    const DATA: u64 = 0x2000;
    const STACK: u64 = 0x3000;
    const RETURN: u64 = ENTRY + 8;
    // mov [rbx],eax; mov eax,[rbx]; mov [rbx+4],eax; ret
    let code = [0x89, 0x03, 0x8b, 0x03, 0x89, 0x43, 0x04, 0xc3, 0x90];
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("memory.mwemu");
    fs::write(
        &path,
        format!("bmw {DATA:#x}\nbmr {DATA:#x}\ncall {ENTRY:#x}\n"),
    )
    .unwrap();

    for arch in [Arch::X86, Arch::X86_64] {
        for scheduled in [false, true] {
            let mut emu = guest(arch, &code);
            emu.maps
                .create_map("data", DATA, STACK - DATA, Permission::READ_WRITE)
                .unwrap();
            emu.set_sp(STACK);
            emu.set_pc(RETURN);
            emu.regs_mut().rbx = DATA;
            emu.regs_mut().rax = 42;
            if scheduled {
                let mut other = ThreadContext::new(2, arch);
                other.suspended = true;
                emu.threads.push(other);
                emu.enable_threading(true);
            }

            let mut script = Script::new();
            script.load(path.to_str().unwrap()).unwrap();
            script.run(&mut emu).unwrap();
            assert_eq!(emu.pc(), ENTRY + 2, "{arch:?} scheduled={scheduled}");
            assert_eq!(emu.maps.read_dword(DATA), Some(42));
            assert_eq!(emu.maps.read_dword(DATA + 4), Some(0));

            emu.running_script = true;
            emu.regs_mut().rax = 0;
            assert_eq!(emu.run(Some(RETURN)).unwrap(), ENTRY + 4);
            assert_eq!(emu.regs().rax, 42);
            assert_eq!(emu.maps.read_dword(DATA + 4), Some(0));
            assert_eq!(emu.run(Some(RETURN)).unwrap(), RETURN);
            assert_eq!(emu.maps.read_dword(DATA + 4), Some(42));
        }
    }
}

#[test]
fn continue_stops_before_execution_and_rearms_on_the_next_visit() {
    for arch in [Arch::X86, Arch::X86_64, Arch::Aarch64] {
        let (code, width): (&[u8], u64) = if arch == Arch::Aarch64 {
            // nop; nop; b #-8
            (
                &[
                    0x1f, 0x20, 0x03, 0xd5, 0x1f, 0x20, 0x03, 0xd5, 0xfe, 0xff, 0xff, 0x17,
                ],
                4,
            )
        } else {
            // nop; nop; jmp back to the first nop
            (&[0x90, 0x90, 0xeb, 0xfc], 1)
        };
        for scheduled in [false, true] {
            let mut emu = guest(arch, code);
            if scheduled {
                let mut other = ThreadContext::new(2, arch);
                other.suspended = true;
                emu.threads.push(other);
                emu.enable_threading(true);
            }
            emu.bp.add_bp(ENTRY);
            emu.bp.add_bp_instruction(2);
            for (pc, executed) in [(ENTRY, 0), (ENTRY + width, 1), (ENTRY, 3)] {
                assert_eq!(
                    emu.run(None).unwrap(),
                    pc,
                    "{arch:?}, scheduled={scheduled}"
                );
                assert_eq!((emu.pos, emu.instruction_count), (executed, executed));
            }
            emu.clear_breakpoints();
            emu.bp.add_bp(ENTRY);
            assert_eq!(emu.run(None).unwrap(), ENTRY);
            assert_eq!(emu.pos, 3);
            // Editing PC at a stop must honour a breakpoint at the new location.
            emu.set_pc(ENTRY + width);
            emu.bp.add_bp(ENTRY + width);
            assert_eq!(emu.run(None).unwrap(), ENTRY + width);
            assert_eq!(emu.pos, 3);
        }
    }
}

#[test]
fn console_continue_preserves_the_instruction_count() {
    for scheduled in [false, true] {
        let mut emu = guest(Arch::X86_64, &[0x90; 3]);
        if scheduled {
            let mut other = ThreadContext::new(2, Arch::X86_64);
            other.suspended = true;
            emu.threads.push(other);
            emu.enable_threading(true);
        }
        emu.running_script = false;
        emu.cfg.command = Some("c".into());
        emu.spawn_console_at_addr(ENTRY + 1);
        assert_eq!(emu.run(Some(ENTRY + 2)).unwrap(), ENTRY + 2);
        assert_eq!((emu.pos, emu.instruction_count), (2, 2));
    }
}

#[test]
fn a_stopped_thread_keeps_its_turn_until_its_instruction_runs() {
    let mut emu = guest(Arch::X86_64, &[0x90, 0x90]);
    let mut other = ThreadContext::new(2, Arch::X86_64);
    other.regs_x86_mut().rip = ENTRY;
    emu.threads.push(other);
    emu.enable_threading(true);
    emu.bp.add_bp(ENTRY);

    assert_eq!(emu.run(None).unwrap(), ENTRY);
    let stopped = emu.current_thread_id;
    assert_eq!(emu.run(None).unwrap(), ENTRY);
    assert_ne!(emu.current_thread_id, stopped);
    assert_eq!(emu.threads[stopped].regs_x86().rip, ENTRY + 1);
    assert_eq!(emu.pos, 1);
}

#[test]
fn last_rep_element_remains_visible_to_instruction_breakpoints() {
    const DEST: u64 = 0x2000;
    const COUNT: u64 = 32;
    // rep stosb; nop
    let mut emu = guest(Arch::X86_64, &[0xf3, 0xaa, 0x90]);
    emu.maps
        .create_map("dest", DEST, COUNT, Permission::READ_WRITE)
        .unwrap();
    emu.regs_mut().rdi = DEST;
    emu.regs_mut().rcx = COUNT;
    emu.regs_mut().rax = 0xab;
    emu.bp.add_bp_instruction(COUNT);
    assert_eq!(emu.run(Some(ENTRY + 2)).unwrap(), ENTRY);
    assert_eq!(emu.pos, COUNT - 1);
    assert_eq!(emu.regs().rcx, 1);
    assert_eq!(emu.maps.read_byte(DEST + COUNT - 1), Some(0));
    assert_eq!(emu.run(Some(ENTRY + 2)).unwrap(), ENTRY + 2);
    assert_eq!(emu.maps.read_byte(DEST + COUNT - 1), Some(0xab));
}

#[cfg(feature = "asset-tests")]
#[test]
fn pe_startup_stops_at_address_and_instruction_breakpoints() {
    use crate::{emu64, tests::helpers};

    let mut emu = emu64();
    emu.cfg.maps_folder = helpers::fixture_maps64();
    emu.load_code(&sample!("exe64win_msgbox.bin")).unwrap();
    const STARTUP_BREAKPOINT_RVA: u64 = 0x11d6;
    let startup = emu.base + STARTUP_BREAKPOINT_RVA;
    emu.bp.add_bp(startup);
    assert_eq!(emu.run(None).unwrap(), startup);
    assert_eq!(emu.pos, 3);
    emu.clear_breakpoints();
    emu.bp.add_bp_instruction(100);
    emu.run(None).unwrap();
    assert_eq!(emu.pos, 99);
    assert!(!emu.maps.is_allocated(0));
}
