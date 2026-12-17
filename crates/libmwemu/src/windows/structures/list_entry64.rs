use super::layout;

#[derive(Debug, Default)]
pub struct ListEntry64 {
    pub flink: u64,
    pub blink: u64,
}

impl ListEntry64 {
    pub(crate) const SIZE: u64 = 2 * size_of::<u64>() as u64;
    pub(crate) const BLINK_OFFSET: u64 = 0x08;

    pub fn new() -> Self {
        Self::default()
    }
}

layout::fields! {
    ListEntry64 {
        flink: 0,
        blink: Self::BLINK_OFFSET,
    }
}
