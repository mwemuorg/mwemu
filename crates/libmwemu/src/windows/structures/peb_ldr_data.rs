use super::layout;
use super::list_entry::ListEntry;

#[derive(Debug)]
pub struct PebLdrData {
    pub length: u32,
    pub initializated: u32,
    pub sshandle: u32,
    pub in_load_order_module_list: ListEntry,
    pub in_memory_order_module_list: ListEntry,
    pub in_initialization_order_module_list: ListEntry,
    pub entry_in_progress: u32,
    pub shutdown_in_progress: u8,
    pub shutdown_thread_id: u32,
}

impl Default for PebLdrData {
    fn default() -> Self {
        Self::new()
    }
}

impl PebLdrData {
    pub(crate) const IN_LOAD_ORDER_MODULE_LIST_OFFSET: u64 = 0x0c;
    pub(crate) const IN_MEMORY_ORDER_MODULE_LIST_OFFSET: u64 = 0x14;
    pub(crate) const IN_INITIALIZATION_ORDER_MODULE_LIST_OFFSET: u64 = 0x1c;

    const INITIALIZED_OFFSET: u64 = 0x04;
    const SSHANDLE_OFFSET: u64 = 0x08;
    const ENTRY_IN_PROGRESS_OFFSET: u64 = 0x24;
    pub(crate) const SHUTDOWN_IN_PROGRESS_OFFSET: u64 = 0x28;
    const SHUTDOWN_THREAD_ID_OFFSET: u64 = 0x2c;

    pub fn size() -> usize {
        48
    }

    pub fn new() -> PebLdrData {
        PebLdrData {
            length: Self::size() as u32,
            initializated: 0,
            sshandle: 0,
            in_load_order_module_list: ListEntry::new(),
            in_memory_order_module_list: ListEntry::new(),
            in_initialization_order_module_list: ListEntry::new(),
            entry_in_progress: 0,
            shutdown_in_progress: 0,
            shutdown_thread_id: 0,
        }
    }
}

layout::fields! {
    PebLdrData {
        length: 0,
        initializated: Self::INITIALIZED_OFFSET,
        sshandle: Self::SSHANDLE_OFFSET,
        in_load_order_module_list: Self::IN_LOAD_ORDER_MODULE_LIST_OFFSET,
        in_memory_order_module_list: Self::IN_MEMORY_ORDER_MODULE_LIST_OFFSET,
        in_initialization_order_module_list: Self::IN_INITIALIZATION_ORDER_MODULE_LIST_OFFSET,
        entry_in_progress: Self::ENTRY_IN_PROGRESS_OFFSET,
        shutdown_in_progress: Self::SHUTDOWN_IN_PROGRESS_OFFSET,
        shutdown_thread_id: Self::SHUTDOWN_THREAD_ID_OFFSET,
    }
}
