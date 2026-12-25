use super::layout;
use crate::windows::constants::process::PEB_BEING_DEBUGGED_OFFSET;

/// Modeled fields of the 32-bit Windows process environment block.
#[derive(Debug, Default)]
pub struct Peb {
    inherited_address_space: u8,
    read_image_file_exec_options: u8,
    pub being_debugged: u8,
    bit_field: u8,
    mutant: u32,
    pub image_base_addr: u32,
    pub ldr: u32,
    process_parameters: u32,
    subsystem_data: u32,
    process_heap: u32,
    fast_peb_lock: u32,
    atl_thunk_slist_ptr: u32,
    reserved5: u32,
    reserved6: u32,
    reserved7: u32,
    reserved8: u32,
    atl_thunk_slist_ptr32: u32,
    api_set_map: u32,
    post_process_init_routine: u32,
    reserved12: u32,
    session_id: u32,
}

impl Peb {
    pub(crate) const IMAGE_BASE_ADDR_OFFSET: u64 = 0x08;
    pub(crate) const LDR_OFFSET: u64 = 0x0c;
    pub(crate) const PROCESS_HEAP_OFFSET: u64 = 0x18;
    pub(crate) const API_SET_MAP_OFFSET: u64 = 0x38;

    pub(crate) const READ_ONLY_SHARED_MEMORY_BASE_OFFSET: u64 = 0x4c;
    pub(crate) const READ_ONLY_STATIC_SERVER_DATA_OFFSET: u64 = 0x54;
    pub(crate) const CSR_SERVER_READ_ONLY_SHARED_MEMORY_BASE_OFFSET: u64 = 0x248;
    pub(crate) const ANSI_CODE_PAGE_DATA_OFFSET: u64 = 0x58;
    pub(crate) const OEM_CODE_PAGE_DATA_OFFSET: u64 = 0x5c;
    pub(crate) const UNICODE_CASE_TABLE_DATA_OFFSET: u64 = 0x60;
    pub(crate) const GDI_SHARED_HANDLE_TABLE_OFFSET: u64 = 0x94;

    const READ_IMAGE_FILE_EXEC_OPTIONS_OFFSET: u64 = 0x01;
    const BIT_FIELD_OFFSET: u64 = 0x03;
    const MUTANT_OFFSET: u64 = 0x04;
    pub(crate) const PROCESS_PARAMETERS_OFFSET: u64 = 0x10;
    const SUBSYSTEM_DATA_OFFSET: u64 = 0x14;
    const FAST_PEB_LOCK_OFFSET: u64 = 0x1c;
    const ATL_THUNK_SLIST_PTR_OFFSET: u64 = 0x20;
    const RESERVED5_OFFSET: u64 = 0x24;
    const RESERVED6_OFFSET: u64 = 0x28;
    const RESERVED7_OFFSET: u64 = 0x2c;
    const RESERVED8_OFFSET: u64 = 0x30;
    const ATL_THUNK_SLIST_PTR32_OFFSET: u64 = 0x34;
    const POST_PROCESS_INIT_ROUTINE_OFFSET: u64 = 0x14c;
    const RESERVED12_OFFSET: u64 = 0x1d0;
    pub(crate) const SESSION_ID_OFFSET: u64 = 0x1d4;

    // On Windows 11 the WOW64INFO block follows the 32-bit PEB.
    pub(crate) const WOW64_INFO_OFFSET: u64 = 0x488;

    pub fn size() -> usize {
        0x1000
    }

    pub fn new(image_base_addr: u32, ldr: u32, process_parameters: u32, process_heap: u32) -> Self {
        Self {
            image_base_addr,
            ldr,
            process_parameters,
            process_heap,
            ..Self::default()
        }
    }

    pub fn set_image_base(&mut self, image_base: u32) {
        self.image_base_addr = image_base;
    }
}

layout::fields! {
    Peb {
        inherited_address_space: 0,
        read_image_file_exec_options: Self::READ_IMAGE_FILE_EXEC_OPTIONS_OFFSET,
        being_debugged: PEB_BEING_DEBUGGED_OFFSET,
        bit_field: Self::BIT_FIELD_OFFSET,
        mutant: Self::MUTANT_OFFSET,
        image_base_addr: Self::IMAGE_BASE_ADDR_OFFSET,
        ldr: Self::LDR_OFFSET,
        process_parameters: Self::PROCESS_PARAMETERS_OFFSET,
        subsystem_data: Self::SUBSYSTEM_DATA_OFFSET,
        process_heap: Self::PROCESS_HEAP_OFFSET,
        fast_peb_lock: Self::FAST_PEB_LOCK_OFFSET,
        atl_thunk_slist_ptr: Self::ATL_THUNK_SLIST_PTR_OFFSET,
        reserved5: Self::RESERVED5_OFFSET,
        reserved6: Self::RESERVED6_OFFSET,
        reserved7: Self::RESERVED7_OFFSET,
        reserved8: Self::RESERVED8_OFFSET,
        atl_thunk_slist_ptr32: Self::ATL_THUNK_SLIST_PTR32_OFFSET,
        api_set_map: Self::API_SET_MAP_OFFSET,
        post_process_init_routine: Self::POST_PROCESS_INIT_ROUTINE_OFFSET,
        reserved12: Self::RESERVED12_OFFSET,
        session_id: Self::SESSION_ID_OFFSET,
    }
}
