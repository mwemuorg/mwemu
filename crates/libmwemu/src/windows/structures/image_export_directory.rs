use super::layout;

#[derive(Debug)]
pub struct ImageExportDirectory {
    characteristics: u32,
    time_date_stamp: u32,
    major_version: u16,
    minor_version: u16,
    name: u32,
    base: u32,
    number_of_functions: u32,
    number_of_names: u32,
    address_of_functions: u32,
    address_of_names: u32,
    address_of_ordinals: u32,
}

impl ImageExportDirectory {
    pub(crate) const NUMBER_OF_FUNCTIONS_OFFSET: u64 = 0x14;
    pub(crate) const NUMBER_OF_NAMES_OFFSET: u64 = 0x18;
    pub(crate) const ADDRESS_OF_FUNCTIONS_OFFSET: u64 = 0x1c;
    pub(crate) const ADDRESS_OF_NAMES_OFFSET: u64 = 0x20;
    pub(crate) const ADDRESS_OF_ORDINALS_OFFSET: u64 = 0x24;

    const TIME_DATE_STAMP_OFFSET: u64 = 0x04;
    const MAJOR_VERSION_OFFSET: u64 = 0x08;
    const MINOR_VERSION_OFFSET: u64 = 0x0a;
    const NAME_OFFSET: u64 = 0x0c;
    const BASE_OFFSET: u64 = 0x10;
}

layout::fields! {
    ImageExportDirectory {
        characteristics: 0,
        time_date_stamp: Self::TIME_DATE_STAMP_OFFSET,
        major_version: Self::MAJOR_VERSION_OFFSET,
        minor_version: Self::MINOR_VERSION_OFFSET,
        name: Self::NAME_OFFSET,
        base: Self::BASE_OFFSET,
        number_of_functions: Self::NUMBER_OF_FUNCTIONS_OFFSET,
        number_of_names: Self::NUMBER_OF_NAMES_OFFSET,
        address_of_functions: Self::ADDRESS_OF_FUNCTIONS_OFFSET,
        address_of_names: Self::ADDRESS_OF_NAMES_OFFSET,
        address_of_ordinals: Self::ADDRESS_OF_ORDINALS_OFFSET,
    }
}
