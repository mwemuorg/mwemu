use std::io;

use serde::{Deserialize, Serialize};

use rs_header::pe::pe64::PE64;

/// On-disk form of a loaded PE64. rs-header's parser is borrow-based and does
/// not keep the file bytes, so the raw image is stored here (owned at runtime by
/// `Emu::pe64_raw`) and re-parsed on restore.
#[derive(Serialize, Deserialize)]
pub struct SerializablePE64 {
    pub filename: String,
    pub raw: Vec<u8>,
}

impl SerializablePE64 {
    pub fn parse(&self) -> io::Result<PE64> {
        PE64::parse(&self.filename, &self.raw)
    }
}
