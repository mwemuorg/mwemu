use super::layout;
use super::{list_entry64::ListEntry64, unicode_string64::UnicodeString64};

#[derive(Debug)]
pub struct LdrDataTableEntry64 {
    pub in_load_order_links: ListEntry64,
    pub in_memory_order_links: ListEntry64,
    pub in_initialization_order_links: ListEntry64,
    pub dll_base: u64,
    pub entry_point: u64,
    pub size_of_image: u32,
    pub full_dll_name: UnicodeString64,
    pub base_dll_name: UnicodeString64,
    pub flags: u32,
    pub load_count: u16,
    pub tls_index: u16,
    pub hash_links: ListEntry64,
    pub time_date_stamp: u32,
}

impl Default for LdrDataTableEntry64 {
    fn default() -> Self {
        Self::new()
    }
}

impl LdrDataTableEntry64 {
    pub(crate) const IN_MEMORY_ORDER_LINKS_OFFSET: u64 = 0x10;
    pub(crate) const IN_INITIALIZATION_ORDER_LINKS_OFFSET: u64 = 0x20;
    pub(crate) const DLL_BASE_OFFSET: u64 = 0x30;
    pub(crate) const FULL_DLL_NAME_OFFSET: u64 = 0x48;
    pub(crate) const BASE_DLL_NAME_OFFSET: u64 = 0x58;
    pub(crate) const HASH_LINKS_OFFSET: u64 = 0x70;
    pub(crate) const DDAG_NODE_OFFSET: u64 = 0x98;
    pub(crate) const BASE_ADDRESS_INDEX_NODE_OFFSET: u64 = 0xc8;

    const ENTRY_POINT_OFFSET: u64 = 0x38;
    const SIZE_OF_IMAGE_OFFSET: u64 = 0x40;
    const FLAGS_OFFSET: u64 = 0x68;
    const LOAD_COUNT_OFFSET: u64 = 0x6c;
    const TLS_INDEX_OFFSET: u64 = 0x6e;
    const TIME_DATE_STAMP_OFFSET: u64 = 0x80;

    pub fn size() -> u64 {
        0x120
    }

    pub fn new() -> LdrDataTableEntry64 {
        LdrDataTableEntry64 {
            in_load_order_links: ListEntry64::new(),
            in_memory_order_links: ListEntry64::new(),
            in_initialization_order_links: ListEntry64::new(),
            dll_base: 0,
            entry_point: 0,
            size_of_image: 0,
            full_dll_name: UnicodeString64::new(),
            base_dll_name: UnicodeString64::new(),
            flags: 0,
            load_count: 0,
            tls_index: 0,
            hash_links: ListEntry64::new(),
            time_date_stamp: 0,
        }
    }
}

layout::fields! {
    LdrDataTableEntry64 {
        in_load_order_links: 0,
        in_memory_order_links: Self::IN_MEMORY_ORDER_LINKS_OFFSET,
        in_initialization_order_links: Self::IN_INITIALIZATION_ORDER_LINKS_OFFSET,
        dll_base: Self::DLL_BASE_OFFSET,
        entry_point: Self::ENTRY_POINT_OFFSET,
        size_of_image: Self::SIZE_OF_IMAGE_OFFSET,
        full_dll_name: Self::FULL_DLL_NAME_OFFSET,
        base_dll_name: Self::BASE_DLL_NAME_OFFSET,
        flags: Self::FLAGS_OFFSET,
        load_count: Self::LOAD_COUNT_OFFSET,
        tls_index: Self::TLS_INDEX_OFFSET,
        hash_links: Self::HASH_LINKS_OFFSET,
        time_date_stamp: Self::TIME_DATE_STAMP_OFFSET,
    }
}
