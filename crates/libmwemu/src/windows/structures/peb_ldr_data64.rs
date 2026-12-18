use super::layout;
use super::list_entry64::ListEntry64;

#[derive(Debug)]
pub struct PebLdrData64 {
    pub length: u32,
    pub initializated: u32,
    pub sshandle: u64,
    pub in_load_order_module_list: ListEntry64,
    pub in_memory_order_module_list: ListEntry64,
    pub in_initialization_order_module_list: ListEntry64,
    pub entry_in_progress: ListEntry64,
}

impl Default for PebLdrData64 {
    fn default() -> Self {
        Self::new()
    }
}

impl PebLdrData64 {
    pub(crate) const INITIALIZED_OFFSET: u64 = 0x04;
    pub(crate) const IN_LOAD_ORDER_MODULE_LIST_OFFSET: u64 = 0x10;
    pub(crate) const IN_MEMORY_ORDER_MODULE_LIST_OFFSET: u64 = 0x20;
    pub(crate) const IN_INITIALIZATION_ORDER_MODULE_LIST_OFFSET: u64 = 0x30;

    const SSHANDLE_OFFSET: u64 = 0x08;
    const ENTRY_IN_PROGRESS_OFFSET: u64 = 0x40;

    pub fn size() -> usize {
        80
    }

    pub fn new() -> PebLdrData64 {
        PebLdrData64 {
            length: Self::size() as u32,
            initializated: 0,
            sshandle: 0,
            in_load_order_module_list: ListEntry64::new(),
            in_memory_order_module_list: ListEntry64::new(),
            in_initialization_order_module_list: ListEntry64::new(),
            entry_in_progress: ListEntry64::new(),
        }
    }
}

layout::fields! {
    PebLdrData64 {
        length: 0,
        initializated: Self::INITIALIZED_OFFSET,
        sshandle: Self::SSHANDLE_OFFSET,
        in_load_order_module_list: Self::IN_LOAD_ORDER_MODULE_LIST_OFFSET,
        in_memory_order_module_list: Self::IN_MEMORY_ORDER_MODULE_LIST_OFFSET,
        in_initialization_order_module_list: Self::IN_INITIALIZATION_ORDER_MODULE_LIST_OFFSET,
        entry_in_progress: Self::ENTRY_IN_PROGRESS_OFFSET,
    }
}
