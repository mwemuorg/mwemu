use super::layout;

#[derive(Debug, Default)]
pub struct UnicodeString64 {
    pub length: u16,
    pub maximum_length: u16,
    pub padding: u32,
    pub buffer: u64,
}

impl UnicodeString64 {
    pub(crate) const MAXIMUM_LENGTH_OFFSET: u64 = 0x02;
    pub(crate) const BUFFER_OFFSET: u64 = 0x08;

    const PADDING_OFFSET: u64 = 0x04;

    pub fn size() -> u64 {
        16
    }

    pub fn new() -> Self {
        Self::default()
    }
}

layout::fields! {
    UnicodeString64 {
        length: 0,
        maximum_length: Self::MAXIMUM_LENGTH_OFFSET,
        padding: Self::PADDING_OFFSET,
        buffer: Self::BUFFER_OFFSET,
    }
}
