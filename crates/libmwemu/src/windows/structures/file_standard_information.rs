use super::layout;

#[derive(Debug, Default)]
#[repr(C)]
pub(crate) struct FileStandardInformation {
    pub allocation_size: u64,
    pub end_of_file: u64,
    pub number_of_links: u32,
    pub delete_pending: u8,
    pub directory: u8,
    pub reserved: [u8; 2],
}

impl FileStandardInformation {
    pub const fn size() -> u32 {
        size_of::<Self>() as u32
    }
}

layout::fields! {
    FileStandardInformation {
        allocation_size,
        end_of_file,
        number_of_links,
        delete_pending,
        directory,
        reserved,
    }
}
