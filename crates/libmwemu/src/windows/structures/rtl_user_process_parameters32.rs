use super::layout;
use super::rtl_user_process_parameters64::RTL_USER_PROCESS_PARAMETERS_NORMALIZED;
use super::unicode_string::UnicodeString;

#[derive(Debug)]
pub struct RtlUserProcessParameters32 {
    pub maximum_length: u32,
    pub length: u32,
    pub flags: u32,
    pub debug_flags: u32,
    pub console_handle: u32,
    pub console_flags: u32,
    pub standard_input: u32,
    pub standard_output: u32,
    pub standard_error: u32,
    pub current_directory: UnicodeString,
    pub current_directory_handle: u32,
    pub dll_path: UnicodeString,
    pub image_path_name: UnicodeString,
    pub command_line: UnicodeString,
}

impl Default for RtlUserProcessParameters32 {
    fn default() -> Self {
        Self::new()
    }
}

impl RtlUserProcessParameters32 {
    pub(crate) const CONSOLE_HANDLE_OFFSET: u64 = 0x10;
    pub(crate) const STANDARD_INPUT_OFFSET: u64 = 0x18;
    pub(crate) const WINDOW_FLAGS_OFFSET: u64 = 0x68;
    pub const ENVIRONMENT_OFFSET: u64 = 0x48;

    const CONSOLE_FLAGS_OFFSET: u64 = 0x14;
    const STANDARD_OUTPUT_OFFSET: u64 = 0x1c;
    const STANDARD_ERROR_OFFSET: u64 = 0x20;
    const CURRENT_DIRECTORY_OFFSET: u64 = 0x24;
    const CURRENT_DIRECTORY_HANDLE_OFFSET: u64 = 0x2c;
    const DLL_PATH_OFFSET: u64 = 0x30;
    const IMAGE_PATH_NAME_OFFSET: u64 = 0x38;
    pub(crate) const COMMAND_LINE_OFFSET: u64 = 0x40;

    pub fn new() -> Self {
        Self {
            maximum_length: Self::size() as u32,
            length: Self::size() as u32,
            flags: RTL_USER_PROCESS_PARAMETERS_NORMALIZED,
            debug_flags: 0,
            console_handle: 0,
            console_flags: 0,
            standard_input: 0,
            standard_output: 0,
            standard_error: 0,
            current_directory: UnicodeString::default(),
            current_directory_handle: 0,
            dll_path: UnicodeString::default(),
            image_path_name: UnicodeString::new(),
            command_line: UnicodeString::new(),
        }
    }

    pub fn size() -> usize {
        // Include the drive table and the optional fields read by modern x86 ntdll.
        0x300
    }
}

layout::fields! {
    RtlUserProcessParameters32 {
        maximum_length: 0,
        length: 0x04,
        flags: 0x08,
        debug_flags: 0x0c,
        console_handle: Self::CONSOLE_HANDLE_OFFSET,
        console_flags: Self::CONSOLE_FLAGS_OFFSET,
        standard_input: Self::STANDARD_INPUT_OFFSET,
        standard_output: Self::STANDARD_OUTPUT_OFFSET,
        standard_error: Self::STANDARD_ERROR_OFFSET,
        current_directory: Self::CURRENT_DIRECTORY_OFFSET,
        current_directory_handle: Self::CURRENT_DIRECTORY_HANDLE_OFFSET,
        dll_path: Self::DLL_PATH_OFFSET,
        image_path_name: Self::IMAGE_PATH_NAME_OFFSET,
        command_line: Self::COMMAND_LINE_OFFSET,
    }
}
