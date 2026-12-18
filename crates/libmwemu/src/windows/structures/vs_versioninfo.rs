use super::layout;
use super::vs_fixedfileinfo::VS_FIXEDFILEINFO;

#[repr(C)]
#[derive(Debug, Clone)]
#[allow(non_camel_case_types)]
pub struct VS_VERSIONINFO {
    pub w_length: u16,
    pub w_value_length: u16,
    pub w_type: u16,
    pub sz_key: [u16; 16], // "VS_VERSION_INFO\0" in UTF-16
    pub padding1: u16,
    pub value: VS_FIXEDFILEINFO,
    pub padding2: u16,
    pub children: u16,
}

impl Default for VS_VERSIONINFO {
    fn default() -> Self {
        Self::new()
    }
}

impl VS_VERSIONINFO {
    pub const KEY: &'static str = "VS_VERSION_INFO";

    pub fn new() -> Self {
        let mut sz_key = [0; 16];
        for (unit, ch) in sz_key.iter_mut().zip(Self::KEY.encode_utf16()) {
            *unit = ch;
        }

        VS_VERSIONINFO {
            w_length: Self::size() as u16,
            w_value_length: VS_FIXEDFILEINFO::size() as u16,
            w_type: 0,
            sz_key,
            padding1: 0,
            value: VS_FIXEDFILEINFO {
                dw_signature: 0xFEEF04BD,
                dw_struc_version: 0x00010000,
                dw_file_version_ms: 0x00060001,
                dw_file_version_ls: 0x00000000,
                dw_product_version_ms: 0x00060001,
                dw_product_version_ls: 0x00000000,
                dw_file_flags_mask: 0x3F,
                dw_file_flags: 0,
                dw_file_os: 0x40004, // VOS_NT_WINDOWS32
                dw_file_type: 0x2,   // VFT_DLL
                dw_file_subtype: 0,
                dw_file_date_ms: 0,
                dw_file_date_ls: 0,
            },
            padding2: 0,
            children: 0,
        }
    }

    pub const fn size() -> usize {
        size_of::<Self>()
    }
}

layout::fields! {
    VS_VERSIONINFO {
        w_length,
        w_value_length,
        w_type,
        sz_key,
        padding1,
        value,
        padding2,
        children,
    }
}
