use crate::arch::OperatingSystem;
use crate::{emu32, emu64};

#[test]
fn bit_counts_use_the_dword_operand_width() {
    const POPCNT: &[u8] = &[0xf3, 0x0f, 0xb8, 0xc1]; // popcnt eax, ecx
    const LZCNT: &[u8] = &[0xf3, 0x0f, 0xbd, 0xc1]; // lzcnt eax, ecx
    const TZCNT: &[u8] = &[0xf3, 0x0f, 0xbc, 0xc1]; // tzcnt eax, ecx
    for (name, code, input, expected) in [
        ("popcnt", POPCNT, 0x000f_000f, 8),
        ("lzcnt", LZCNT, 0x10, 27),
        ("tzcnt", TZCNT, 0x10, 4),
        ("lzcnt", LZCNT, 0, 32),
        ("tzcnt", TZCNT, 0, 32),
    ] {
        for mut emu in [emu32(), emu64()] {
            emu.set_os(OperatingSystem::Linux);
            emu.load_code_bytes(code).unwrap();
            emu.regs_mut().rcx = input;
            emu.regs_mut().rax = u64::MAX;
            assert!(emu.step(), "{name}");
            assert_eq!(emu.regs().get_eax(), expected, "{name} input={input:#x}");
            if emu.cfg.is_x64() {
                assert_eq!(emu.regs().rax, expected, "{name} must zero-extend EAX");
            }
        }
    }
}
