use super::layout;
use super::nt_tib64::NtTib64;

#[derive(Debug)]
pub struct TEB64 {
    pub nt_tib: NtTib64,
    pub environment_pointer: u64,
    pub process_id: u64,
    pub thread_id: u64,
    pub active_rpc_handle: u64,
    pub thread_local_storage_pointer: u64,
    pub process_environment_block: u64,
    pub last_error_value: u32,
    pub count_of_owned_critical_sections: u32,
    pub csr_client_thread: u64,
    pub win32_thread_info: u64,
    pub user32_reserved: [u32; 26],
    pub user_reserved: [u32; 5],
    pub wow32_reserved: u64,
    pub current_locale: u32,
    pub fp_software_status_register: u32,
    pub exception_code: u32,
    pub activation_context_stack_pointer: u64,
}

impl TEB64 {
    pub const NT_TIB_OFFSET: u64 = 0x00;
    pub const NT_TIB_STACK_BASE_OFFSET: u64 = Self::NT_TIB_OFFSET + NtTib64::STACK_BASE_OFFSET;
    pub const NT_TIB_STACK_LIMIT_OFFSET: u64 = Self::NT_TIB_OFFSET + NtTib64::STACK_LIMIT_OFFSET;
    pub const ENVIRONMENT_POINTER_OFFSET: u64 = 0x38;
    pub const CLIENT_ID_OFFSET: u64 = 0x40;
    pub const CLIENT_ID_PROCESS_ID_OFFSET: u64 = 0x40;
    pub const CLIENT_ID_THREAD_ID_OFFSET: u64 = 0x48;
    pub const ACTIVE_RPC_HANDLE_OFFSET: u64 = 0x50;
    pub const THREAD_LOCAL_STORAGE_POINTER_OFFSET: u64 = 0x58;
    pub const PROCESS_ENVIRONMENT_BLOCK_OFFSET: u64 = 0x60;
    pub const LAST_ERROR_VALUE_OFFSET: u64 = 0x68;
    pub const COUNT_OF_OWNED_CRITICAL_SECTIONS_OFFSET: u64 = 0x6c;
    pub const CSR_CLIENT_THREAD_OFFSET: u64 = 0x70;
    pub const WIN32_THREAD_INFO_OFFSET: u64 = 0x78;
    pub const USER32_RESERVED_OFFSET: u64 = 0x80;
    pub const USER_RESERVED_OFFSET: u64 = 0xe8;
    pub const WOW32_RESERVED_OFFSET: u64 = 0x100;
    pub const CURRENT_LOCALE_OFFSET: u64 = 0x108;
    pub const FP_SOFTWARE_STATUS_REGISTER_OFFSET: u64 = 0x10c;
    pub const ACTIVATION_STACK_OFFSET: u64 = 0x290;
    pub const EXCEPTION_CODE_OFFSET: u64 = 0x2c0;
    pub const ACTIVATION_CONTEXT_STACK_POINTER_OFFSET: u64 = 0x2c8;
    pub const LAST_STATUS_VALUE_OFFSET: u64 = 0x1250;
    pub const TLS_SLOTS_OFFSET: u64 = 0x1480;
    pub const TLS_EXPANSION_SLOTS_OFFSET: u64 = 0x1780;
    pub(crate) const WOW_TEB_OFFSET: u64 = 0x180c;

    pub fn new(peb_addr: u64) -> TEB64 {
        TEB64 {
            nt_tib: NtTib64::new(),
            environment_pointer: 0,
            process_id: 1,
            thread_id: 1,
            active_rpc_handle: 0,
            thread_local_storage_pointer: 0,
            process_environment_block: peb_addr,
            last_error_value: 0,
            count_of_owned_critical_sections: 0,
            csr_client_thread: 0,
            win32_thread_info: 0,
            user32_reserved: [0; 26],
            user_reserved: [0; 5],
            wow32_reserved: 0,
            current_locale: 0x409,
            fp_software_status_register: 0,
            exception_code: 0,
            activation_context_stack_pointer: 0,
        }
    }

    pub fn size() -> usize {
        0x1878
    }

    pub fn map_size() -> usize {
        0x2000
    }

    pub fn set_last_error(&mut self, err: u32) {
        self.last_error_value = err;
    }
}

layout::fields! {
    TEB64 {
        nt_tib: Self::NT_TIB_OFFSET,
        environment_pointer: Self::ENVIRONMENT_POINTER_OFFSET,
        process_id: Self::CLIENT_ID_PROCESS_ID_OFFSET,
        thread_id: Self::CLIENT_ID_THREAD_ID_OFFSET,
        active_rpc_handle: Self::ACTIVE_RPC_HANDLE_OFFSET,
        thread_local_storage_pointer: Self::THREAD_LOCAL_STORAGE_POINTER_OFFSET,
        process_environment_block: Self::PROCESS_ENVIRONMENT_BLOCK_OFFSET,
        last_error_value: Self::LAST_ERROR_VALUE_OFFSET,
        count_of_owned_critical_sections: Self::COUNT_OF_OWNED_CRITICAL_SECTIONS_OFFSET,
        csr_client_thread: Self::CSR_CLIENT_THREAD_OFFSET,
        win32_thread_info: Self::WIN32_THREAD_INFO_OFFSET,
        user32_reserved: Self::USER32_RESERVED_OFFSET,
        user_reserved: Self::USER_RESERVED_OFFSET,
        wow32_reserved: Self::WOW32_RESERVED_OFFSET,
        current_locale: Self::CURRENT_LOCALE_OFFSET,
        fp_software_status_register: Self::FP_SOFTWARE_STATUS_REGISTER_OFFSET,
        exception_code: Self::EXCEPTION_CODE_OFFSET,
        activation_context_stack_pointer: Self::ACTIVATION_CONTEXT_STACK_POINTER_OFFSET,
    }
}
