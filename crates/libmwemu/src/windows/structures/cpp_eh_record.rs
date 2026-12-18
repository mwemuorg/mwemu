use super::layout;
use super::p_scope_table_entry::PScopeTableEntry;

#[derive(Debug)]
pub struct CppEhRecord {
    old_esp: u32,
    exc_ptr: u32,
    next: u32, // ptr to _EH3_EXCEPTION_REGISTRATION
    exception_handler: u32,
    scope_table: PScopeTableEntry,
    try_level: u32,
}

impl CppEhRecord {
    const EXC_PTR_OFFSET: u64 = 4;
    const NEXT_OFFSET: u64 = 8;
    const EXCEPTION_HANDLER_OFFSET: u64 = 12;
    const SCOPE_TABLE_OFFSET: u64 = 16;
    const TRY_LEVEL_OFFSET: u64 = Self::SCOPE_TABLE_OFFSET + PScopeTableEntry::size();
}

layout::fields! {
    CppEhRecord {
        old_esp: 0,
        exc_ptr: Self::EXC_PTR_OFFSET,
        next: Self::NEXT_OFFSET,
        exception_handler: Self::EXCEPTION_HANDLER_OFFSET,
        scope_table: Self::SCOPE_TABLE_OFFSET,
        try_level: Self::TRY_LEVEL_OFFSET,
    }
}
