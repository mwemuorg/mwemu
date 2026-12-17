use super::layout;

/*
typedef struct _SCOPETABLE_ENTRY {
 DWORD EnclosingLevel;
 PVOID FilterFunc;
 PVOID HandlerFunc;
} SCOPETABLE_ENTRY, *PSCOPETABLE_ENTRY;
*/

#[derive(Debug)]
pub struct PScopeTableEntry {
    enclosing_level: u32,
    filter_func: u32,
    handler_func: u32,
}

impl PScopeTableEntry {
    const FILTER_FUNC_OFFSET: u64 = 4;
    const HANDLER_FUNC_OFFSET: u64 = 8;

    pub const fn size() -> u64 {
        12
    }
}

layout::fields! {
    PScopeTableEntry {
        enclosing_level: 0,
        filter_func: Self::FILTER_FUNC_OFFSET,
        handler_func: Self::HANDLER_FUNC_OFFSET,
    }
}
