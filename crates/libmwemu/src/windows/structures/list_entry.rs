use super::layout;

#[derive(Debug, Default)]
pub struct ListEntry {
    pub flink: u32,
    pub blink: u32,
}

impl ListEntry {
    pub(crate) const BLINK_OFFSET: u64 = 0x04;

    pub fn new() -> Self {
        Self::default()
    }
}

layout::fields! {
    ListEntry {
        flink: 0,
        blink: Self::BLINK_OFFSET,
    }
}
