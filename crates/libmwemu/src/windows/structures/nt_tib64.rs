use super::layout;

#[derive(Debug)]
pub struct NtTib64 {
    pub exception_list: u64,
    pub stack_base: u64,
    pub stack_limit: u64,
    pub sub_system_tib: u64,
    pub fiber_data: u64,
    pub arbitrary_user_pointer: u64,
    pub self_pointer: u64,
}

impl Default for NtTib64 {
    fn default() -> Self {
        Self::new()
    }
}

impl NtTib64 {
    pub(crate) const STACK_BASE_OFFSET: u64 = 0x08;
    pub(crate) const STACK_LIMIT_OFFSET: u64 = 0x10;
    const SELF_POINTER_OFFSET: u64 = 0x30;

    const SUB_SYSTEM_TIB_OFFSET: u64 = 0x18;
    const FIBER_DATA_OFFSET: u64 = 0x20;
    const ARBITRARY_USER_POINTER_OFFSET: u64 = 0x28;

    pub fn new() -> NtTib64 {
        NtTib64 {
            exception_list: 0,
            stack_base: 0,
            stack_limit: 0,
            sub_system_tib: 0,
            fiber_data: 0,
            arbitrary_user_pointer: 0,
            self_pointer: 0,
        }
    }

    pub fn size() -> usize {
        56
    }
}

layout::fields! {
    NtTib64 {
        exception_list: 0,
        stack_base: Self::STACK_BASE_OFFSET,
        stack_limit: Self::STACK_LIMIT_OFFSET,
        sub_system_tib: Self::SUB_SYSTEM_TIB_OFFSET,
        fiber_data: Self::FIBER_DATA_OFFSET,
        arbitrary_user_pointer: Self::ARBITRARY_USER_POINTER_OFFSET,
        self_pointer: Self::SELF_POINTER_OFFSET,
    }
}
