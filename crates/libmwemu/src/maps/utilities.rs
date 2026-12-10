use super::Maps;
use crate::maps::mem64::Permission;
use std::borrow::Cow;
use std::fs::File;
use std::io::{self, Read};
use std::sync::LazyLock;

// Shared zero buffer for failed reads in [`Maps::read_bytes`]. The previous
// implementation `Box::leak`-ed a fresh allocation on every failure, which
// turned a noisy AArch64 PLT walk (decode fails against unmapped stubs in a
// loop) into unbounded allocator pressure and stalled the suite for 60s+.
// One file-static `Vec` sliced down with `&buf[..sz]` is enough: the largest
// known call site requests `BLOCK_LEN` bytes (see
// `windows/constants.rs::BLOCK_LEN`); coupling `maps/` to `windows/` for the
// symbolic constant is undesirable, so the literal is duplicated here. If a
// caller ever requests more than `MAX_READ_BYTES` zero bytes, that is a bug
// and we panic — it must not leak or silently truncate.
const MAX_READ_BYTES: usize = 0x300; // matches constants::BLOCK_LEN
static ZERO_BUF: LazyLock<Vec<u8>> = LazyLock::new(|| vec![0u8; MAX_READ_BYTES]);

fn zero_slice(sz: usize) -> &'static [u8] {
    if sz == 0 {
        return &[];
    }
    assert!(
        sz <= MAX_READ_BYTES,
        "read_bytes failure path: requested {sz} > MAX_READ_BYTES ({MAX_READ_BYTES}); \
         oversized failed reads must be added to the shared buffer, not leaked"
    );
    &ZERO_BUF[..sz]
}

impl Maps {
    pub(crate) fn load_file_into_map(
        &mut self,
        name: &str,
        path: &str,
        offset: u64,
    ) -> io::Result<()> {
        let map = self
            .get_map_by_name(name)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "unknown map"))?;
        let mut file = File::open(path)?;
        let len = file.metadata()?.len();
        if offset
            .checked_add(len)
            .is_none_or(|end| end > map.size() as u64)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "file exceeds map bounds: {len:#x} bytes at map-relative offset {offset:#x}, map size {:#x}",
                    map.size()
                ),
            ));
        }
        let addr = map.get_base() + offset;
        let len = len as usize;
        if !self.can_access_range(addr, len, Permission::WRITE) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "map range is read-only",
            ));
        }
        let mut bytes = bytemuck::try_zeroed_vec(len).map_err(|_| io::ErrorKind::OutOfMemory)?;
        file.read_exact(&mut bytes)?;
        if !self.write_bytes(addr, &bytes) {
            return Err(io::Error::other("could not write map range"));
        }
        Ok(())
    }

    #[inline(always)]
    pub fn memset(&mut self, addr: u64, byte: u8, amount: usize) {
        if !self.fill_range(addr, byte, amount) {
            log::warn!("memset: inaccessible range at 0x{addr:x}, length 0x{amount:x}");
        }
    }

    pub fn memcpy(&mut self, to: u64, from: u64, size: usize) -> bool {
        self.copy_range(to, from, size)
    }

    /// Copy a complete range, including adjacent maps, without partial writes on failure.
    pub fn copy_range(&mut self, to: u64, from: u64, size: usize) -> bool {
        if !self.can_access_range(from, size, Permission::READ)
            || !self.can_access_range(to, size, Permission::WRITE)
        {
            return false;
        }
        let mut bytes = Vec::new();
        if bytes.try_reserve_exact(size).is_err() {
            return false;
        }
        let mut cursor = from;
        while bytes.len() < size {
            let Some(mem) = self.get_mem_by_addr(cursor) else {
                return false;
            };
            let count = (size - bytes.len()).min((mem.get_bottom() - cursor) as usize);
            bytes.extend_from_slice(&mem.read_bytes(cursor, count));
            cursor += count as u64;
        }
        self.write_bytes(to, &bytes)
    }

    pub fn fill_range(&mut self, address: u64, value: u8, size: usize) -> bool {
        if !self.can_access_range(address, size, Permission::WRITE) {
            return false;
        }
        let mut done = 0;
        while done < size {
            let at = address + done as u64;
            let Some(mem) = self.get_mem_by_addr_mut(at) else {
                return false;
            };
            let count = (size - done).min((mem.get_bottom() - at) as usize);
            mem.fill_backing(at, value, count);
            done += count;
        }
        self.note_code_write(address, size as u64);
        true
    }

    pub fn sizeof_wide(&self, unicode_str_ptr: u64) -> usize {
        const MAX_STR_LEN: usize = 1_000_000;
        for (counter, i) in (0..MAX_STR_LEN).step_by(2).enumerate() {
            let b = match self.read_word(unicode_str_ptr + i as u64) {
                Some(w) => w,
                None => return counter,
            };
            if b == 0 {
                return counter;
            }
        }

        0
    }

    pub fn write_string(&mut self, to: u64, from: &str) {
        //log::debug!("write_string 0x{:x}: `{}`", to, from);
        let bs: Vec<u8> = from.bytes().collect();

        self.write_bytes(to, &bs);
        self.write_byte(to + bs.len() as u64, 0x00);
    }

    pub fn write_wide_string(&mut self, to: u64, from: &str) {
        let Some(mem) = self.get_mem_by_addr_mut(to) else {
            log::warn!("Cannot write wide string: no map at 0x{:x}", to);
            return;
        };
        if !mem.can_write_range(to, (from.encode_utf16().count() + 1) * 2) {
            log::warn!("Cannot write wide string: non-writable at 0x{:x}", to);
            return;
        }
        mem.write_wide_string(to, from);
        let exec = mem.has_permission(Permission::EXECUTE);
        if exec {
            self.note_code_write(to, (from.len() * 2 + 2) as u64);
        }
    }

    #[inline(always)]
    pub fn write_buffer(&mut self, to: u64, from: &[u8]) {
        self.write_bytes_slice(to, from);
    }

    pub fn read_bytes_buff(&self, buff: &mut [u8], addr: u64) {
        let len = buff.len();
        buff.copy_from_slice(&self.read_bytes(addr, len));
    }

    #[inline(always)]
    pub fn read_buffer(&mut self, from: u64, sz: usize) -> Vec<u8> {
        self.read_bytes(from, sz).to_vec()
    }

    /// Returns `None` if the range is not fully mapped or not readable.
    pub fn try_read_bytes(&self, addr: u64, sz: usize) -> Option<Cow<'_, [u8]>> {
        if sz == 0 {
            return Some(Cow::Borrowed(&[]));
        }
        let end_addr = addr.checked_add(sz as u64 - 1)?;
        let mem = self.get_mem_by_addr(addr)?;
        if mem.inside(end_addr) {
            return mem
                .can_read_range(addr, sz)
                .then(|| mem.read_bytes(addr, sz));
        }
        if !self.can_access_range(addr, sz, Permission::READ) {
            return None;
        }
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(sz).ok()?;
        while bytes.len() < sz {
            let cursor = addr + bytes.len() as u64;
            let region = self.get_mem_by_addr(cursor)?;
            let length = (region.get_bottom() - cursor).min((sz - bytes.len()) as u64) as usize;
            bytes.extend_from_slice(&region.read_bytes(cursor, length));
        }
        Some(Cow::Owned(bytes))
    }

    /// Reads `sz` bytes from mapped readable memory. Length is always `sz` (for `sz > 0`), so
    /// callers can use `.try_into()` into fixed arrays like before.
    ///
    /// If the range is not readable, logs a warning and returns `sz` zeroed bytes from a
    /// shared static buffer (`ZERO_BUF`). The buffer is sized to
    /// `constants::BLOCK_LEN`, which is the largest known call site; requests larger than
    /// that panic rather than leak. This used to `Box::leak` a fresh allocation on every
    /// failed read, which turned unmapped-but-targeted AArch64 PLT walks into an
    /// unbounded allocator pressure that stalled the test suite for 60s+.
    pub fn read_bytes(&self, addr: u64, sz: usize) -> Cow<'_, [u8]> {
        match self.try_read_bytes(addr, sz) {
            Some(s) => s,
            None => Cow::Borrowed(zero_slice(sz)),
        }
    }

    #[inline(always)]
    pub fn read_bytes_option(&self, addr: u64, sz: usize) -> Option<Cow<'_, [u8]>> {
        self.try_read_bytes(addr, sz)
    }

    /// Like [`read_bytes`], but copies into a fixed-size array; uses zeros if the read fails.
    pub fn read_bytes_array<const N: usize>(&self, addr: u64) -> [u8; N] {
        match self.try_read_bytes(addr, N) {
            Some(slice) if slice.len() == N => {
                let mut out = [0u8; N];
                out.copy_from_slice(&slice);
                out
            }
            _ => [0u8; N],
        }
    }

    pub fn read_string_of_bytes(&mut self, addr: u64, sz: usize) -> String {
        let mut svec: Vec<String> = Vec::new();
        let bytes = match self.try_read_bytes(addr, sz) {
            Some(b) => b,
            None => return String::new(),
        };
        for bs in bytes.iter() {
            svec.push(format!("{:02x} ", bs));
        }
        let s: String = svec.into_iter().collect();
        s
    }

    pub fn read_string(&self, addr: u64) -> String {
        if addr == 0 {
            return String::new();
        }
        // One map lookup, then scan that map's backing slice for the NUL — vs.
        // the old per-char `read_byte` (a full `get_mem_by_addr` TLB lookup
        // each). This is a top CPU hot path (export/registry name reads).
        match self.get_mem_by_addr(addr) {
            Some(mem) if mem.can_read_range(addr, 1) => mem.read_string(addr),
            _ => String::new(),
        }
    }

    pub fn read_wide_string_nocrash(&self, addr: u64) -> String {
        if addr == 0 {
            return "".to_string();
        }
        let mem = match self.get_mem_by_addr(addr) {
            Some(m) => m,
            None => {
                return "".to_string();
            }
        };
        mem.read_wide_string(addr)
    }

    pub fn read_wide_string(&self, addr: u64) -> String {
        if addr == 0 {
            return "".to_string();
        }
        let Some(mem) = self.get_mem_by_addr(addr) else {
            log::warn!("read_wide_string: no map at 0x{:x}", addr);
            return String::new();
        };
        if !mem.can_read_range(addr, 2) {
            log::warn!("read_wide_string: non-readable map at 0x{:x}", addr);
            return String::new();
        }
        mem.read_wide_string(addr)
    }

    pub fn read_wide_string_n(&self, addr: u64, max_chars: usize) -> String {
        if addr == 0 {
            return "".to_string();
        }

        let Some(mem) = self.get_mem_by_addr(addr) else {
            log::warn!("read_wide_string_n: no map at 0x{:x}", addr);
            return String::new();
        };
        if !mem.can_read_range(addr, 2) {
            log::warn!("read_wide_string_n: non-readable map at 0x{:x}", addr);
            return String::new();
        }
        mem.read_wide_string_n(addr, max_chars)
    }

    pub fn filter_string(&self, s: &mut String) {
        let valid = " 0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ!\"#$%&'()*+,-./:;<=>?@[\\]^_`{|}~ \t\x00".as_bytes();
        s.retain(|c| valid.contains(&(c as u8)));
    }

    pub fn filter_replace_bytes(&self, s: &[u8]) -> Vec<u8> {
        let mut sanitized: Vec<u8> = Vec::new();
        let valid =
            "0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ!\"#$%&'()*+,-./:;<=>?@[\\]^_`{|}~".as_bytes();
        let mut p;

        for si in s.iter() {
            p = false;
            for validj in valid.iter() {
                if validj == si {
                    sanitized.push(*si);
                    p = true;
                    break;
                }
            }
            if !p {
                sanitized.push(b'.');
            }
        }

        sanitized
    }

    pub fn filter_replace_string(&self, s: &str) -> String {
        let valid =
            "0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ!\"#$%&'()*+,-./:;<=>?@[\\]^_`{|}~".as_bytes();
        let sb = s.as_bytes();
        let mut p;
        let mut dst: Vec<char> = Vec::new();

        for item in sb.iter().take(s.len()) {
            p = false;
            for v in valid {
                if *item == *v {
                    dst.push(*item as char);
                    p = true;
                    break;
                }
            }
            if !p {
                dst.push('.');
            }
        }

        let sdst: String = dst.into_iter().collect();
        sdst
    }
}
