use super::layout;
use super::{list_entry::ListEntry, unicode_string::UnicodeString};

#[derive(Debug)]
pub struct LdrDataTableEntry {
    pub in_load_order_links: ListEntry,
    pub in_memory_order_links: ListEntry,
    pub in_initialization_order_links: ListEntry,
    pub dll_base: u32,
    pub entry_point: u32,
    pub size_of_image: u32,
    pub full_dll_name: UnicodeString,
    pub base_dll_name: UnicodeString,
    pub flags: u32,
    pub load_count: u16,
    pub tls_index: u16,
    pub hash_links: ListEntry,
    pub time_date_stamp: u32,
}

impl Default for LdrDataTableEntry {
    fn default() -> Self {
        Self::new()
    }
}

impl LdrDataTableEntry {
    pub(crate) const IN_MEMORY_ORDER_LINKS_OFFSET: u64 = 0x08;
    pub(crate) const IN_INITIALIZATION_ORDER_LINKS_OFFSET: u64 = 0x10;
    pub(crate) const DLL_BASE_OFFSET: u64 = 0x18;
    pub(crate) const HASH_LINKS_OFFSET: u64 = 0x3c;

    const ENTRY_POINT_OFFSET: u64 = 0x1c;
    const SIZE_OF_IMAGE_OFFSET: u64 = 0x20;
    const FULL_DLL_NAME_OFFSET: u64 = 0x24;
    const BASE_DLL_NAME_OFFSET: u64 = 0x2c;
    const FLAGS_OFFSET: u64 = 0x34;
    const LOAD_COUNT_OFFSET: u64 = 0x38;
    const TLS_INDEX_OFFSET: u64 = 0x3a;
    const TIME_DATE_STAMP_OFFSET: u64 = 0x44;

    pub fn size() -> usize {
        72
    }

    pub fn new() -> LdrDataTableEntry {
        LdrDataTableEntry {
            in_load_order_links: ListEntry::new(),
            in_memory_order_links: ListEntry::new(),
            in_initialization_order_links: ListEntry::new(),
            dll_base: 0,
            entry_point: 0,
            size_of_image: 0,
            full_dll_name: UnicodeString::new(),
            base_dll_name: UnicodeString::new(),
            flags: 0,
            load_count: 0,
            tls_index: 0,
            hash_links: ListEntry::new(),
            time_date_stamp: 0,
        }
    }
}

layout::fields! {
    LdrDataTableEntry {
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
