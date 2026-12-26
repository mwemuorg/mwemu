use super::{
    DecodedInstruction, Decoder, DecoderOptions, INSTRUCTION_ARRAY_SIZE, InstructionCache,
};

const ENTRY: u64 = 0x1000;

#[test]
fn arm64_cache_retains_the_block_that_triggers_a_flush() {
    const NOP: u32 = 0xd503_201f;
    const RET: u32 = 0xd65f_03c0;
    let mut cache = InstructionCache::new();
    cache.next_instruction_slot = INSTRUCTION_ARRAY_SIZE - 1;
    let block = [NOP.to_le_bytes(), RET.to_le_bytes()].concat();
    cache.insert_aarch64_from_block(&block, ENTRY);
    assert!(cache.can_decode());
    assert_eq!(cache.current_instruction_slot, 0);
    assert!(!cache.decode_out().is_return());
    assert!(cache.decode_out().is_return());
    assert!(!cache.can_decode());
}

#[test]
fn flushed_entries_point_to_the_new_slots() {
    let mut cache = InstructionCache::new();
    cache.next_instruction_slot = INSTRUCTION_ARRAY_SIZE;
    cache.insert_single(ENTRY, 42u32);
    assert!(cache.lookup_entry(ENTRY, 0));
    assert_eq!(cache.current_instruction_slot, 0);
    assert_eq!(cache.decode_out(), 42);

    let mut cache = InstructionCache::<DecodedInstruction>::new();
    cache.next_instruction_slot = INSTRUCTION_ARRAY_SIZE;
    let mut decoder = Decoder::with_ip(64, &[0x90], ENTRY, DecoderOptions::NONE);
    cache.insert_x86_from_decoder(&mut decoder, 1, ENTRY);
    assert_eq!(cache.current_instruction_slot, 0);
    assert_eq!(cache.decode_out().address(), ENTRY);
}
