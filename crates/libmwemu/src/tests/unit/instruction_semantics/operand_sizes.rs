use itertools::iproduct;

use super::{DATA, PAGE, prepare};
use crate::maps::mem64::Permission;

#[test]
fn effective_address_wraps_before_load_store_and_lea() {
    const LOW: u64 = 0x4000;
    for x64 in [false, true] {
        let (base, index, high) = if x64 {
            (0xffff_f000, 0x5000, (1 << 32) + LOW)
        } else {
            (0xf100, 0x4f00, (1 << 16) + LOW)
        };
        // MOV AX,[BX+SI]; MOV [BX+SI],DX; LEA EAX,[BX+SI].
        // In long mode the same checks use [EBX+ESI] and LEA into RAX.
        let code: &[u8] = if x64 {
            &[
                0x67, 0x66, 0x8b, 0x04, 0x33, 0x67, 0x66, 0x89, 0x14, 0x33, 0x67, 0x48, 0x8d, 0x04,
                0x33,
            ]
        } else {
            &[
                0x67, 0x66, 0x8b, 0x00, 0x67, 0x66, 0x89, 0x10, 0x67, 0x8d, 0x00,
            ]
        };
        let mut emu = prepare(x64, code);
        for (name, addr, value) in [("wrapped", LOW, 0x1234), ("unwrapped", high, 0xabcd)] {
            emu.maps
                .create_map(name, addr, PAGE, Permission::READ_WRITE)
                .unwrap();
            assert!(emu.maps.write_word(addr, value));
        }
        emu.regs_mut().rbx = base;
        emu.regs_mut().rsi = index;
        emu.regs_mut().set_dx(0x5678);
        assert!(emu.step());
        assert_eq!(emu.regs().get_ax(), 0x1234);
        assert!(emu.step());
        assert_eq!(emu.maps.read_word(LOW), Some(0x5678));
        assert_eq!(emu.maps.read_word(high), Some(0xabcd));
        assert!(emu.step());
        assert_eq!(emu.regs().rax, LOW);
    }
}

#[test]
fn word_string_instructions_use_decoded_indices() {
    const LOW: u64 = 0xf000;
    const SOURCE: u64 = 0xfffc;
    const DEST: u64 = 0xfffe;
    for (x64, backwards, (name, opcode)) in iproduct!(
        [false, true],
        [false, true],
        [
            ("MOVSW", 0xa5),
            ("STOSW", 0xab),
            ("LODSW", 0xad),
            ("CMPSW", 0xa7),
            ("SCASW", 0xaf)
        ]
    ) {
        let mut emu = prepare(x64, &[0x67, 0x66, opcode]);
        let high = if x64 { 1 << 32 } else { 1 << 16 };
        for (map, base) in [("low", LOW), ("high", high + LOW)] {
            emu.maps
                .create_map(map, base, PAGE, Permission::READ_WRITE)
                .unwrap();
        }
        let compares = matches!(name, "CMPSW" | "SCASW");
        assert!(emu.maps.write_word(SOURCE, 0x8123));
        assert!(emu.maps.write_word(DEST, if compares { 0x8123 } else { 0 }));
        assert!(emu.maps.write_word(high + SOURCE, 0x1111));
        assert!(emu.maps.write_word(high + DEST, 0x2222));
        emu.regs_mut().rsi = high + SOURCE;
        emu.regs_mut().rdi = high + DEST;
        emu.regs_mut().rax = if name == "LODSW" {
            0xaaaa_0000
        } else {
            0xaaaa_8123
        };
        emu.flags_mut().f_df = backwards;
        emu.flags_mut().f_zf = false;

        assert!(emu.step(), "{name}");
        let advance = |addr: u64| {
            let next = if backwards { addr - 2 } else { addr + 2 };
            if x64 {
                next
            } else {
                high | (next & u16::MAX as u64)
            }
        };
        let uses_src = matches!(name, "MOVSW" | "LODSW" | "CMPSW");
        let uses_dst = name != "LODSW";
        assert_eq!(
            emu.regs().rsi,
            if uses_src {
                advance(SOURCE)
            } else {
                high + SOURCE
            },
            "{name}"
        );
        assert_eq!(
            emu.regs().rdi,
            if uses_dst { advance(DEST) } else { high + DEST },
            "{name}"
        );
        assert_eq!(emu.maps.read_word(high + DEST), Some(0x2222), "{name}");
        if matches!(name, "MOVSW" | "STOSW") {
            assert_eq!(emu.maps.read_word(DEST), Some(0x8123), "{name}");
        }
        if compares {
            assert!(emu.flag_zf(), "{name}");
        }
        if name == "LODSW" {
            assert_eq!(emu.regs().rax, 0xaaaa_8123);
        }
    }
}

#[test]
fn movsq_with_32_bit_addresses_copies_one_element_in_one_step() {
    let mut emu = prepare(true, &[0x67, 0x48, 0xa5]); // MOVSQ [EDI],[ESI]
    let source = DATA + 16;
    let value = 0xdead_beef_0123_4567;
    emu.regs_mut().rsi = (1 << 32) + source;
    emu.regs_mut().rdi = (1 << 32) + DATA;
    assert!(emu.maps.write_qword(source, value));
    let before = emu.pos;
    assert!(emu.step());
    assert_eq!(emu.pos, before + 1);
    assert_eq!(emu.maps.read_qword(DATA), Some(value));
    assert_eq!(emu.regs().rsi, source + 8);
    assert_eq!(emu.regs().rdi, DATA + 8);
}

#[test]
fn rep_uses_the_effective_count_in_step_and_run() {
    const LOW: u64 = 0x4000;
    for (x64, run, empty) in iproduct!([false, true], [false, true], [false, true]) {
        // Zero-count REPE SCASW preserves flags. REP STOSW exceeds the bulk threshold.
        let op = if empty { 0xaf } else { 0xab };
        let code = [0x67, 0xf3, 0x66, op];
        let mut emu = prepare(x64, &code);
        let high = if x64 { 1 << 32 } else { 1 << 16 };
        emu.maps
            .create_map("low", LOW, PAGE, Permission::READ_WRITE)
            .unwrap();
        emu.maps
            .create_map("high", high + LOW, PAGE, Permission::READ_WRITE)
            .unwrap();
        let count = if empty { 0 } else { 17 };
        emu.regs_mut().rdi = high + LOW;
        emu.regs_mut().rcx = high + count;
        emu.regs_mut().set_ax(0xabcd);
        emu.flags_mut().f_zf = true;
        let end = emu.pc() + code.len() as u64;
        if run {
            emu.run(Some(end)).unwrap();
        } else {
            assert!(emu.step());
        }
        assert_eq!(emu.pc(), end);
        assert!(emu.flag_zf());
        if empty {
            assert_eq!(emu.regs().get_cx(), 0);
            assert_eq!(emu.regs().get_di(), LOW);
            if !x64 {
                assert_eq!(emu.regs().get_ecx(), high);
                assert_eq!(emu.regs().get_edi(), high + LOW);
            }
        } else {
            assert_eq!(emu.regs().rcx, if x64 { 0 } else { high });
            assert_eq!(
                emu.regs().rdi,
                if x64 {
                    LOW + 2 * count
                } else {
                    high + LOW + 2 * count
                }
            );
            for i in 0..count {
                assert_eq!(emu.maps.read_word(LOW + 2 * i), Some(0xabcd));
            }
            assert_eq!(emu.maps.read_word(LOW + 2 * count), Some(0));
            assert_eq!(emu.maps.read_word(high + LOW), Some(0));
        }
    }
}

#[test]
fn near_word_calls_push_the_return_offset_and_ret_consumes_it() {
    const PC: u64 = 0x4000;
    const TARGET: u64 = PC + 0x40;
    const ADDRESS_SPACE: u64 = 1 << u32::BITS;
    for ((name, call), top) in iproduct!(
        [
            ("relative", &[0x66, 0xe8, 0x3c, 0x00][..]),
            ("register", &[0x66, 0xff, 0xd0][..]),
            ("memory", &[0x66, 0xff, 0x17][..]),
        ],
        [DATA + 0x100, 0]
    ) {
        let mut emu = prepare(false, call);
        if top == 0 {
            emu.maps
                .create_map(
                    "top page",
                    ADDRESS_SPACE - PAGE,
                    PAGE,
                    Permission::READ_WRITE,
                )
                .unwrap();
        }
        let slot = (top as u32).wrapping_sub(2) as u64;
        let guard = slot - 2;
        emu.maps
            .create_map("callee", PC, PAGE, Permission::READ_WRITE_EXECUTE)
            .unwrap();
        assert!(emu.maps.write_bytes(PC, call));
        assert!(emu.maps.write_bytes(TARGET, &[0x66, 0xc3])); // RETW
        assert!(emu.maps.write_word(DATA, TARGET as u16));
        assert!(emu.maps.write_dword(guard, u32::MAX));
        emu.regs_mut().set_ax(TARGET);
        emu.regs_mut().set_edi(DATA);
        emu.set_sp(top);
        emu.set_pc(PC);
        let ret = PC + call.len() as u64;
        assert!(emu.step(), "{name}");
        assert_eq!(emu.pc(), TARGET);
        assert_eq!(emu.sp(), slot);
        assert_eq!(emu.maps.read_word(slot), Some(ret as u16));
        assert_eq!(emu.maps.read_word(guard), Some(u16::MAX));
        assert!(emu.step());
        assert_eq!(emu.pc(), ret);
        assert_eq!(emu.sp(), top);
    }
}

#[test]
fn word_frames_preserve_the_stack_address_and_copy_word_ancestors() {
    const TOP: u64 = DATA + 0x400;
    const PARENT: u64 = DATA + 0x200;
    const LOCALS: u8 = 8;
    for (x64, level) in iproduct!([false, true], [0u8, 1, 2, 0x22]) {
        let mut emu = prepare(x64, &[0x66, 0xc8, LOCALS, 0, level, 0x66, 0xc9]);
        emu.set_sp(TOP);
        emu.regs_mut().rbp = PARENT;
        assert!(emu.maps.write_word(PARENT - 2, 0xabcd));
        assert!(emu.maps.write_bytes(TOP - 8, &[0xff; 8]));
        assert!(emu.step());
        let depth = (level & 31) as u64;
        let frame = TOP - 2;
        assert_eq!(emu.regs().rbp, frame);
        assert_eq!(emu.sp(), frame - depth * 2 - LOCALS as u64);
        assert_eq!(emu.maps.read_word(frame), Some(PARENT as u16));
        if depth >= 2 {
            assert_eq!(emu.maps.read_word(frame - 2), Some(0xabcd));
        }
        if depth >= 1 {
            assert_eq!(emu.maps.read_word(frame - depth * 2), Some(frame as u16));
        }
        assert_eq!(emu.maps.read_word(frame - depth * 2 - 2), Some(u16::MAX));
        assert!(emu.step());
        assert_eq!(emu.regs().rbp, PARENT);
        assert_eq!(emu.sp(), TOP);
    }
}

#[test]
fn word_frame_read_failure_preserves_sp_and_bp() {
    for (x64, code) in iproduct!(
        [false, true],
        [&[0x66, 0xc8, 0, 0, 2][..], &[0x66, 0xc9][..]]
    ) {
        let mut emu = prepare(x64, code);
        let original_sp = DATA + 128;
        let unavailable = DATA + PAGE + 16;
        emu.set_sp(original_sp);
        emu.regs_mut().rbp = unavailable;
        let pc = emu.pc();
        assert!(!emu.step());
        assert_eq!(emu.sp(), original_sp);
        assert_eq!(emu.regs().rbp, unavailable);
        assert_eq!(emu.pc(), pc);
    }
}
