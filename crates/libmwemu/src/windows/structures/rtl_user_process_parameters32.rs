use super::layout;
use super::unicode_string::UnicodeString;

#[derive(Debug)]
pub struct RtlUserProcessParameters32 {
    pub reserved1: [u8; 16],
    pub reserved2: [u32; 10],
    pub image_path_name: UnicodeString,
    pub command_line: UnicodeString,
}

impl Default for RtlUserProcessParameters32 {
    fn default() -> Self {
        Self::new()
    }
}

impl RtlUserProcessParameters32 {
    pub const ENVIRONMENT_OFFSET: u64 = 0x48;

    const RESERVED2_OFFSET: u64 = 0x10;
    const IMAGE_PATH_NAME_OFFSET: u64 = 0x38;
    const COMMAND_LINE_OFFSET: u64 = 0x40;

    pub fn new() -> Self {
        Self {
            reserved1: [0; 16],
            reserved2: [0; 10],
            image_path_name: UnicodeString::new(),
            command_line: UnicodeString::new(),
        }
    }

    pub fn size() -> usize {
        Self::ENVIRONMENT_OFFSET as usize + size_of::<u32>()
    }
}

layout::fields! {
    RtlUserProcessParameters32 {
        reserved1: 0,
        reserved2: Self::RESERVED2_OFFSET,
        image_path_name: Self::IMAGE_PATH_NAME_OFFSET,
        command_line: Self::COMMAND_LINE_OFFSET,
    }
}
