use crate::emu::Emu;
use crate::winapi::common::heap;

pub fn GlobalReAlloc(emu: &mut Emu, _addr: u64) {
    heap::local_realloc_api(emu);
}
