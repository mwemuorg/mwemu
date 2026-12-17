use super::layout;
use super::p_scope_table_entry::PScopeTableEntry;

#[derive(Debug)]
pub struct Eh3ExceptionRegistration {
    next: u32,
    exception_handler: u32,
    scope_table: PScopeTableEntry,
    try_level: u32,
}

impl Eh3ExceptionRegistration {
    const EXCEPTION_HANDLER_OFFSET: u64 = 4;
    const SCOPE_TABLE_OFFSET: u64 = 8;
    const TRY_LEVEL_OFFSET: u64 = Self::SCOPE_TABLE_OFFSET + PScopeTableEntry::size();
}

layout::fields! {
    Eh3ExceptionRegistration {
        next: 0,
        exception_handler: Self::EXCEPTION_HANDLER_OFFSET,
        scope_table: Self::SCOPE_TABLE_OFFSET,
        try_level: Self::TRY_LEVEL_OFFSET,
    }
}
