//! RDRAND / RDSEED (x86-64). The returned value is random, so these tests
//! assert the deterministic part of the contract: the instruction dispatches
//! (reaching `hlt` via `run().unwrap()` proves it is not the unimplemented
//! fallback) and reports success by setting CF=1.

use crate::emu::Emu;
use crate::emu64;

fn run_code(code: &[u8]) -> Emu {
    let mut emu = emu64();
    emu.load_code_bytes(code).unwrap();
    emu.run(None).unwrap();
    emu
}

#[test]
fn rdrand64_sets_carry() {
    // clc                ; CF = 0
    // rdrand rax         ; must set CF = 1 on success
    // hlt
    let code = [0xf8, 0x48, 0x0f, 0xc7, 0xf0, 0xf4];
    let emu = run_code(&code);
    assert!(emu.flag_cf(), "RDRAND must set CF=1 on success");
}

#[test]
fn rdseed64_sets_carry() {
    // clc                ; CF = 0
    // rdseed rax         ; must set CF = 1 on success
    // hlt
    let code = [0xf8, 0x48, 0x0f, 0xc7, 0xf8, 0xf4];
    let emu = run_code(&code);
    assert!(emu.flag_cf(), "RDSEED must set CF=1 on success");
}

#[test]
fn rdrand32_zero_extends() {
    // mov rax, 0xffffffffffffffff
    // rdrand eax         ; writing a 32-bit reg must zero the upper 32 bits
    // hlt
    let code = [
        0x48, 0xb8, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, // mov rax, -1
        0x0f, 0xc7, 0xf0, // rdrand eax
        0xf4, // hlt
    ];
    let emu = run_code(&code);
    assert_eq!(
        emu.regs().rax >> 32,
        0,
        "RDRAND eax must zero the upper 32 bits of rax"
    );
    assert!(emu.flag_cf(), "RDRAND must set CF=1 on success");
}

/// With a seed the random source is reproducible across emulator instances,
/// whether it is set on the emulator or through the config builder.
#[test]
fn rdrand_is_reproducible_with_a_seed() {
    // rdrand rax ; rdrand rbx ; rdseed rcx ; hlt
    let code = [
        0x48, 0x0f, 0xc7, 0xf0, 0x48, 0x0f, 0xc7, 0xf3, 0x48, 0x0f, 0xc7, 0xf9, 0xf4,
    ];
    let run = |seed: u64, via_cfg: bool| {
        let mut emu = emu64();
        if via_cfg {
            emu.cfg.set_seed(Some(seed));
        } else {
            emu.set_seed(seed);
        }
        emu.load_code_bytes(&code).unwrap();
        emu.run(None).unwrap();
        (emu.regs().rax, emu.regs().rbx, emu.regs().rcx)
    };
    assert_eq!(run(42, false), run(42, false), "same seed, same values");
    assert_eq!(run(42, false), run(42, true), "cfg.seed and set_seed agree");
    assert_ne!(
        run(42, false),
        run(43, false),
        "different seed, different values"
    );
}

#[test]
fn clearing_the_seed_leaves_the_seeded_sequence() {
    let mut seeded = emu64();
    seeded.set_seed(42);
    let mut cleared = emu64();
    cleared.set_seed(42);
    cleared.clear_seed();
    assert_eq!(cleared.cfg.seed, None);
    assert_ne!(cleared.random_u64(), seeded.random_u64());
    // A later run must not bring the old seed back.
    cleared.apply_cfg_seed();
    seeded.set_seed(42);
    assert_ne!(cleared.random_u64(), seeded.random_u64());
}
