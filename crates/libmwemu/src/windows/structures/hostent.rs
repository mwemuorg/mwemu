use super::layout;

#[derive(Debug)]
pub(crate) struct Hostent<Pointer> {
    pub hname: Pointer,
    pub alias_list: Pointer,
    pub addr_type: u16,
    pub length: u16,
    pub addr_list: Pointer,
}

impl<Pointer> Hostent<Pointer> {
    const WIDTH: u64 = size_of::<Pointer>() as u64;
    const ADDRESS_TYPE: u64 = 2 * Self::WIDTH;
    const LENGTH: u64 = Self::ADDRESS_TYPE + size_of::<u16>() as u64;
    // The address list is pointer-aligned, including on 32-bit hosts running x64 guests.
    const ADDRESS_LIST: u64 = 3 * Self::WIDTH;
    pub const SIZE: u64 = Self::ADDRESS_LIST + Self::WIDTH;
}

layout::fields! {
    Hostent<Pointer> {
        hname: 0,
        alias_list: Self::WIDTH,
        addr_type: Self::ADDRESS_TYPE,
        length: Self::LENGTH,
        addr_list: Self::ADDRESS_LIST,
    }
}
