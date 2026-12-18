use super::layout;

#[repr(C)]
#[derive(Debug, Clone)]
#[allow(non_camel_case_types)]
pub struct VS_FIXEDFILEINFO {
    pub dw_signature: u32,
    pub dw_struc_version: u32,
    pub dw_file_version_ms: u32,
    pub dw_file_version_ls: u32,
    pub dw_product_version_ms: u32,
    pub dw_product_version_ls: u32,
    pub dw_file_flags_mask: u32,
    pub dw_file_flags: u32,
    pub dw_file_os: u32,
    pub dw_file_type: u32,
    pub dw_file_subtype: u32,
    pub dw_file_date_ms: u32,
    pub dw_file_date_ls: u32,
}

impl VS_FIXEDFILEINFO {
    pub const fn size() -> usize {
        size_of::<Self>()
    }
}

layout::fields! {
    VS_FIXEDFILEINFO {
        dw_signature,
        dw_struc_version,
        dw_file_version_ms,
        dw_file_version_ls,
        dw_product_version_ms,
        dw_product_version_ls,
        dw_file_flags_mask,
        dw_file_flags,
        dw_file_os,
        dw_file_type,
        dw_file_subtype,
        dw_file_date_ms,
        dw_file_date_ls,
    }
}
