use super::layout;

#[derive(Debug)]
#[repr(C)]
pub(crate) struct MemoryBasicInformation32 {
    pub base_address: u32,
    pub allocation_base: u32,
    pub allocation_protect: u32,
    pub region_size: u32,
    pub state: u32,
    pub protect: u32,
    pub typ: u32,
}

layout::fields! {
    MemoryBasicInformation32 {
        base_address,
        allocation_base,
        allocation_protect,
        region_size,
        state,
        protect,
        typ,
    }
}

#[derive(Debug)]
#[repr(C)]
pub(crate) struct MemoryBasicInformation64 {
    pub base_address: u64,
    pub allocation_base: u64,
    pub allocation_protect: u32,
    pub partition_id: u16,
    pub reserved: u16,
    pub region_size: u64,
    pub state: u32,
    pub protect: u32,
    pub typ: u32,
    pub reserved_tail: u32,
}

layout::fields! {
    MemoryBasicInformation64 {
        base_address,
        allocation_base,
        allocation_protect,
        partition_id,
        reserved,
        region_size,
        state,
        protect,
        typ,
        reserved_tail,
    }
}
