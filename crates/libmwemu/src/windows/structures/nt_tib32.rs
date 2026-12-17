use super::layout;

#[derive(Debug)]
pub struct NtTib32 {
    pub exception_list: u32,
    pub stack_base: u32,
    pub stack_limit: u32,
    pub sub_system_tib: u32,
    pub fiber_data: u32,
    pub arbitrary_user_pointer: u32,
    pub self_pointer: u32,
}

impl Default for NtTib32 {
    fn default() -> Self {
        Self::new()
    }
}

impl NtTib32 {
    pub(crate) const STACK_BASE_OFFSET: u64 = 0x04;
    pub(crate) const STACK_LIMIT_OFFSET: u64 = 0x08;

    const SUB_SYSTEM_TIB_OFFSET: u64 = 0x0c;
    const FIBER_DATA_OFFSET: u64 = 0x10;
    const ARBITRARY_USER_POINTER_OFFSET: u64 = 0x14;
    const SELF_POINTER_OFFSET: u64 = 0x18;

    pub fn size() -> usize {
        28
    }

    pub fn new() -> NtTib32 {
        NtTib32 {
            exception_list: 0,
            stack_base: 0,
            stack_limit: 0,
            sub_system_tib: 0,
            fiber_data: 0,
            arbitrary_user_pointer: 0,
            self_pointer: 0,
        }
    }
}

layout::fields! {
    NtTib32 {
        exception_list: 0,
        stack_base: Self::STACK_BASE_OFFSET,
        stack_limit: Self::STACK_LIMIT_OFFSET,
        sub_system_tib: Self::SUB_SYSTEM_TIB_OFFSET,
        fiber_data: Self::FIBER_DATA_OFFSET,
        arbitrary_user_pointer: Self::ARBITRARY_USER_POINTER_OFFSET,
        self_pointer: Self::SELF_POINTER_OFFSET,
    }
}
