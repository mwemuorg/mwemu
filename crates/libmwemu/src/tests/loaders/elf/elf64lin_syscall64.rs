use crate::emu64;
use crate::tests::helpers;

#[test]
fn elf64lin_syscall64() {
    helpers::setup();

    let mut emu = emu64();
    emu.load_code(&sample!("elf64lin_syscall64.bin")).unwrap();
    const STOP_POSITION: u64 = 80_000;
    emu.cfg.max_instructions = Some(STOP_POSITION * 2);
    emu.run_to(STOP_POSITION).unwrap();
    assert_eq!(emu.pos, STOP_POSITION);
    assert_eq!(emu.regs().r12, 549);
}
