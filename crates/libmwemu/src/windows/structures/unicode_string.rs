use super::layout;

#[derive(Debug, Default)]
pub struct UnicodeString {
    pub length: u16,
    pub maximum_length: u16,
    pub buffer: u32,
}

impl UnicodeString {
    const MAXIMUM_LENGTH_OFFSET: u64 = 0x02;
    pub(crate) const BUFFER_OFFSET: u64 = 0x04;

    pub fn size() -> u32 {
        8
    }

    pub fn new() -> Self {
        Self::default()
    }
}

layout::fields! {
    UnicodeString {
        length: 0,
        maximum_length: Self::MAXIMUM_LENGTH_OFFSET,
        buffer: Self::BUFFER_OFFSET,
    }
}
