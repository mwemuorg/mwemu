use super::layout;
use super::nt_tib32::NtTib32;

#[derive(Debug)]
#[allow(clippy::upper_case_acronyms)]
pub struct TEB {
    pub nt_tib: NtTib32,
    pub environment_pointer: u32,
    pub process_id: u32,
    pub thread_id: u32,
    pub active_rpc_handle: u32,
    pub thread_local_storage_pointer: u32,
    pub process_environment_block: u32,
    pub last_error_value: u32,
    pub count_of_owned_critical_sections: u32,
    pub csr_client_thread: u32,
    pub win32_thread_info: u32,
    pub user32_reserved: [u32; 26],
    pub user_reserved: [u32; 5],
    pub wow32_reserved: u32,
    pub current_locale: u32,
    pub fp_software_status_register: u32,
    pub exception_code: u32,
    pub activation_context_stack_pointer: u32,
}

impl TEB {
    pub const NT_TIB_OFFSET: u64 = 0x00;
    pub const NT_TIB_STACK_BASE_OFFSET: u64 = Self::NT_TIB_OFFSET + NtTib32::STACK_BASE_OFFSET;
    pub const NT_TIB_STACK_LIMIT_OFFSET: u64 = Self::NT_TIB_OFFSET + NtTib32::STACK_LIMIT_OFFSET;
    pub const ENVIRONMENT_POINTER_OFFSET: u64 = 0x1c;
    pub const CLIENT_ID_OFFSET: u64 = 0x20;
    pub const CLIENT_ID_PROCESS_ID_OFFSET: u64 = 0x20;
    pub const CLIENT_ID_THREAD_ID_OFFSET: u64 = 0x24;
    pub const ACTIVE_RPC_HANDLE_OFFSET: u64 = 0x28;
    pub const THREAD_LOCAL_STORAGE_POINTER_OFFSET: u64 = 0x2c;
    pub const PROCESS_ENVIRONMENT_BLOCK_OFFSET: u64 = 0x30;
    pub const LAST_ERROR_VALUE_OFFSET: u64 = 0x34;
    pub const COUNT_OF_OWNED_CRITICAL_SECTIONS_OFFSET: u64 = 0x38;
    pub const CSR_CLIENT_THREAD_OFFSET: u64 = 0x3c;
    pub const WIN32_THREAD_INFO_OFFSET: u64 = 0x40;
    pub const USER32_RESERVED_OFFSET: u64 = 0x44;
    pub const USER_RESERVED_OFFSET: u64 = 0xac;
    pub const WOW32_RESERVED_OFFSET: u64 = 0xc0;
    pub const CURRENT_LOCALE_OFFSET: u64 = 0xc4;
    pub const FP_SOFTWARE_STATUS_REGISTER_OFFSET: u64 = 0xc8;
    pub const ACTIVATION_STACK_OFFSET: u64 = 0x184;
    pub const EXCEPTION_CODE_OFFSET: u64 = 0x1a4;
    pub const ACTIVATION_CONTEXT_STACK_POINTER_OFFSET: u64 = 0x1a8;
    pub const LAST_STATUS_VALUE_OFFSET: u64 = 0xbf4;
    pub const DEALLOCATION_STACK_OFFSET: u64 = 0xe0c;
    pub const TLS_SLOTS_OFFSET: u64 = 0xe10;
    pub const TLS_EXPANSION_SLOTS_OFFSET: u64 = 0xf94;
    pub(crate) const WOW_TEB_OFFSET: u64 = 0xfdc;

    pub fn size() -> usize {
        0x1038
    }

    pub fn map_size() -> usize {
        0x2000
    }

    pub fn new(peb_addr: u32) -> TEB {
        TEB {
            nt_tib: NtTib32::new(),
            environment_pointer: 0,
            process_id: 3240,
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
            current_locale: 0,
            fp_software_status_register: 0,
            exception_code: 0,
            activation_context_stack_pointer: 0,
        }
    }

    pub fn set_last_error(&mut self, err: u32) {
        self.last_error_value = err;
    }
}

layout::fields! {
    TEB {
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
