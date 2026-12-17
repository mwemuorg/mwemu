//! Self-modifying code must execute the bytes that are in memory, not a stale
//! decoded copy. Real x86 keeps the instruction stream coherent with stores
//! (the SDM calls it "self-modifying code" handling), and packers rely on it:
//! they decrypt a buffer with `rep movs`/`movdqu`/an API call and jump into it.
//! Every store path that can land in executable memory is covered here.

use std::iter::repeat_n;

use iced_x86::{Decoder, DecoderOptions};
use itertools::iproduct;

use crate::arch::OperatingSystem;
use crate::emu::Emu;
use crate::emu64;
use crate::maps::mem64::Permission;
use crate::maps::virtual_memory::PAGE_SIZE;
use crate::maps::writes::WriteOrigin;
use crate::tests::helpers::{call_winapi_export as call, prepare_winapi as prepare};
use crate::windows::constants::process::PROCESS_QUERY_INFORMATION;

fn run_code(code: &[u8]) -> Emu {
    let mut emu = emu64();
    emu.load_code_bytes(code).unwrap();
    emu.run(None).unwrap();
    emu
}

/// 16-byte stub: `mov eax, imm32 ; nop x10 ; ret`.
fn stub(imm: u8) -> [u8; 16] {
    let mut s = [0x90u8; 16];
    s[0] = 0xb8;
    s[1] = imm;
    s[2] = 0;
    s[3] = 0;
    s[4] = 0;
    s[15] = 0xc3;
    s
}

/// A store to the instruction right after the current one must be observed:
/// `mov byte [rip+1], 2` patches the immediate of the following `mov eax, 1`.
#[test]
fn store_to_next_instruction_is_executed() {
    let mut code = vec![
        0xc6, 0x05, 0x01, 0x00, 0x00, 0x00, 0x02, // mov byte ptr [rip+1], 2
        0xb8, 0x01, 0x00, 0x00, 0x00, // mov eax, 1   (imm byte at offset 8)
        0xf4, // hlt
    ];
    // The block decoder stops 16 bytes before the end of the map; pad so the
    // three instructions above land in one cached block.
    code.extend(repeat_n(0x90u8, 0x400));
    // Exercise the readable-only fetch path on a guest without Windows x64 DEP.
    for (os, permission) in [
        (OperatingSystem::Windows, Permission::READ_WRITE_EXECUTE),
        (OperatingSystem::Linux, Permission::READ_WRITE),
    ] {
        let mut emu = emu64();
        emu.set_os(os);
        emu.load_code_bytes(&code).unwrap();
        let pc = emu.pc();
        emu.maps
            .get_mem_by_addr_mut(pc)
            .unwrap()
            .set_permission(permission);
        emu.run(None).unwrap();
        assert_eq!(
            emu.regs().get_eax(),
            2,
            "stale instruction in {permission:?}"
        );
    }
}

/// Layout shared by the `rep movsb` tests: call stub, copy `count` bytes of a
/// new stub over it, call it again.
fn rep_movsb_program(count: u8) -> Vec<u8> {
    let mut code = vec![
        0xe8, 0x1b, 0x00, 0x00, 0x00, // call target (0x20)
        0x48, 0x8d, 0x35, 0x24, 0x00, 0x00, 0x00, // lea rsi, [rip+0x24] -> newbytes (0x30)
        0x48, 0x8d, 0x3d, 0x0d, 0x00, 0x00, 0x00, // lea rdi, [rip+0x0d] -> target (0x20)
        0xb9, count, 0x00, 0x00, 0x00, // mov ecx, count
        0xf3, 0xa4, // rep movsb
        0xe8, 0x01, 0x00, 0x00, 0x00, // call target
        0xf4, // hlt
    ];
    assert_eq!(code.len(), 0x20);
    code.extend_from_slice(&stub(1)); // 0x20: target
    code.extend_from_slice(&stub(2)); // 0x30: newbytes
    code
}

/// `rep movsb` with >= 16 elements takes the bulk fast path, which writes the
/// destination map directly.
#[test]
fn rep_movsb_bulk_overwrite_is_executed() {
    let emu = run_code(&rep_movsb_program(16));
    assert_eq!(emu.regs().get_eax(), 2, "bulk rep movsb rewrote the stub");
}

/// Short `rep movsb` goes through the per-element `movsb` handler.
#[test]
fn rep_movsb_per_element_overwrite_is_executed() {
    let emu = run_code(&rep_movsb_program(6));
    assert_eq!(
        emu.regs().get_eax(),
        2,
        "per-element rep movsb rewrote the stub"
    );
}

/// A 128-bit vector store (`movdqu [mem], xmm`) over already-executed code.
#[test]
fn movdqu_overwrite_is_executed() {
    let mut code = vec![
        0xe8, 0x1b, 0x00, 0x00, 0x00, // call target (0x20)
        0xf3, 0x0f, 0x6f, 0x05, 0x23, 0x00, 0x00, 0x00, // movdqu xmm0, [rip+0x23] (newbytes)
        0xf3, 0x0f, 0x7f, 0x05, 0x0b, 0x00, 0x00, 0x00, // movdqu [rip+0x0b], xmm0 (target)
        0xe8, 0x06, 0x00, 0x00, 0x00, // call target
        0xf4, // hlt
        0x90, 0x90, 0x90, 0x90, 0x90, // pad to 0x20
    ];
    assert_eq!(code.len(), 0x20);
    code.extend_from_slice(&stub(1));
    code.extend_from_slice(&stub(2));
    let emu = run_code(&code);
    assert_eq!(emu.regs().get_eax(), 2, "movdqu store rewrote the stub");
}

/// Host-side writes (what an API stub such as ReadFile/WriteProcessMemory does)
/// land through `Maps::write_bytes` while the run loop is active. Simulate one
/// from a pre-instruction hook right before the second call.
#[test]
fn host_write_from_hook_is_executed() {
    let mut code = vec![
        0xe8, 0x0b, 0x00, 0x00, 0x00, // call target (0x10)
        0xe8, 0x06, 0x00, 0x00, 0x00, // call target
        0xf4, // hlt
        0x90, 0x90, 0x90, 0x90, 0x90, // pad to 0x10
    ];
    assert_eq!(code.len(), 0x10);
    code.extend_from_slice(&stub(1));

    let mut emu = emu64();
    emu.load_code_bytes(&code).unwrap();
    let base = emu.pc();
    emu.set_hook_on_pre_instruction(move |emu, pc, _ins, _sz| {
        if pc == base + 5 {
            emu.maps.write_bytes(base + 0x10, &stub(2));
        }
        true
    });
    emu.run(None).unwrap();
    assert_eq!(emu.regs().get_eax(), 2, "host write rewrote the stub");
}

#[test]
fn observing_a_write_through_an_alias_keeps_the_executable_view_coherent() {
    const EXEC: u64 = 0x4000_0000;
    const WRITER: u64 = 0x5000_0000;
    let mut emu = emu64();
    emu.load_code_bytes(&[0xff, 0xd3, 0xff, 0xd3, 0xf4])
        .unwrap(); // call rbx twice, then hlt
    let second_call = emu.pc() + 2;
    let store = emu
        .maps
        .create_shared_storage(vec![0; PAGE_SIZE as usize])
        .unwrap();
    emu.maps
        .create_shared_view("exec", EXEC, PAGE_SIZE, store, 0, Permission::READ_EXECUTE)
        .unwrap();
    emu.maps
        .create_shared_view(
            "writer",
            WRITER,
            PAGE_SIZE,
            store,
            0,
            Permission::READ_WRITE,
        )
        .unwrap();
    emu.maps.write_bytes(WRITER, &stub(1));
    emu.regs_mut().rbx = EXEC;
    let mut cursor = emu.maps.observe_writes();
    emu.set_hook_on_pre_instruction(move |emu, pc, _, _| {
        if pc == second_call {
            assert_eq!(emu.regs().get_eax(), 1);
            cursor.read();
            assert!(emu.maps.write_byte(WRITER + 1, 2));
            let writes = cursor.read().writes;
            assert_eq!(writes.len(), 1);
            assert_eq!(writes[0].origin, WriteOrigin::Mapped(WRITER + 1));
            let instruction = cursor.location(&emu.maps, EXEC).unwrap();
            assert!(writes[0].overlaps(instruction, 5)); // mov eax, imm32
            let next_instruction = cursor.location(&emu.maps, EXEC + 5).unwrap();
            assert!(!writes[0].overlaps(next_instruction, 1));
        }
        true
    });
    emu.run(None).unwrap();
    assert_eq!(emu.regs().get_eax(), 2);
}

/// Two blocks in a page whose index ends in 0xffff used to probe past the end
/// of the cache-entry table (index out of bounds panic).
#[test]
fn instruction_cache_high_page_index_does_not_panic() {
    let code = [
        0xeb, 0x02, // jmp +2   (ends block 1)
        0x90, 0x90, // nop nop
        0xb8, 0x01, 0x00, 0x00, 0x00, // mov eax, 1  (block 2, same page)
        0xf4, // hlt
    ];
    let mut emu = emu64();
    emu.cfg.code_base_addr = 0x0fff_f000;
    emu.load_code_bytes(&code).unwrap();
    emu.run(None).unwrap();
    assert_eq!(emu.regs().get_eax(), 1);
}

/// The cache allocates its tables on the first insertion, so an emulator that
/// has not executed anything holds an empty one. Probing and invalidating it
/// must still work: API handlers do both on emulators that never ran.
#[test]
fn unused_instruction_cache_can_be_probed_and_invalidated() {
    let mut emu = emu64();
    let cache = emu.instruction_cache();
    assert!(!cache.lookup_entry(0x1000, 0));
    cache.invalidate_range(0x1000, 0x2000, 16);
    cache.invalidate_range(0, u64::MAX, 16);
    cache.invalidate_all();
    cache.flush_cache_line(0);
    assert!(!cache.can_decode());

    // The first block that runs allocates it and is cached as usual.
    emu.load_code_bytes(&[0x90, 0xf4]).unwrap(); // nop ; hlt
    let base = emu.pc();
    let _ = emu.run(None);
    assert!(emu.instruction_cache().lookup_entry(base, 0));
}

#[test]
fn flushing_instruction_cache_preserves_handles_and_invalidates_decoded_code() {
    for (is64, library, all) in iproduct!(
        [false, true],
        ["kernel32.dll", "kernelbase.dll"],
        [false, true]
    ) {
        let (mut emu, data) = prepare(is64);
        let pid = call(&mut emu, library, "GetCurrentProcessId", &[]);
        let process = call(
            &mut emu,
            library,
            "OpenProcess",
            &[PROCESS_QUERY_INFORMATION as u64, 0, pid],
        );
        let mut decoder = Decoder::with_ip(
            if is64 { 64 } else { 32 },
            &[0x90],
            data,
            DecoderOptions::NONE,
        );
        emu.instruction_cache()
            .insert_x86_from_decoder(&mut decoder, 1, data);
        assert!(emu.instruction_cache().lookup_entry(data, 0));
        assert_eq!(
            call(
                &mut emu,
                library,
                "FlushInstructionCache",
                &[process, if all { 0 } else { data }, 1]
            ),
            1
        );
        assert_eq!(
            emu.handle_management.process_handle_id(process),
            Some(pid as u32)
        );
        assert!(!emu.instruction_cache().lookup_entry(data, 0));
        assert_eq!(call(&mut emu, library, "CloseHandle", &[process]), 1);
        assert_eq!(
            call(&mut emu, library, "FlushInstructionCache", &[process, 0, 0]),
            0
        );
    }
}
