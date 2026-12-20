#[cfg(feature = "asset-tests")]
mod allocator32_test;
mod basic_test_code_bytes_shld_shrd;
mod bit_manipulation_tests;
mod call32;
mod cmpxchg_tests;
#[cfg(feature = "asset-tests")]
mod exception_handler32;
mod flag_calculations;
mod fpu_conversions;
mod fpu_f80_emulation;
mod fpu_f80_reference;
mod fpu_stack_operations;
mod fpu_x87_instructions;
mod logic_test;
mod shellcode_x86;
mod shl2p8_bug_trigger;
mod shl2p8_edge_cases_should_not_panic;
mod sse_avx_tests;
mod stack32_test;
mod stress_sar2p_all;
mod stress_shl1p_all;
mod stress_shl2p_all;
mod stress_shl2p_trigger;
mod stress_shr2p_all;
mod string_ops_tests;
