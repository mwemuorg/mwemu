pub mod constants;
pub mod kuser_shared;
pub mod peb;
pub mod structures;
pub(crate) mod time;

/// X65599 hash over UTF-16 code units, as used by RtlHashUnicodeString.
pub(crate) fn hash_unicode_string(text: &str) -> u32 {
    const MULTIPLIER: u32 = 65_599;
    text.encode_utf16().fold(0, |hash, unit| {
        hash.wrapping_mul(MULTIPLIER).wrapping_add(unit as u32)
    })
}
