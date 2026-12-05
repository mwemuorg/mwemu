use std::ops::Range;

use memchr::memchr_iter;

use super::Maps;
#[cfg(feature = "log_mem_read")]
use crate::emu::emu_context;
use crate::maps::mem64::Mem64;

const ALL_BYTES_SEARCH_END: u64 = 0x7000_0000;
const ALL_STRINGS_MAP_BASE_END: u64 = 0x0700_0000;

enum Matches<'a> {
    First,
    Last,
    All(&'a mut Vec<u64>),
}

impl Matches<'_> {
    fn select(&mut self, mut addresses: impl DoubleEndedIterator<Item = u64>) -> Option<u64> {
        match self {
            Self::First => addresses.next(),
            Self::Last => addresses.next_back(),
            Self::All(found) => {
                found.extend(addresses);
                None
            }
        }
    }

    fn search(&mut self, map: &Mem64, starts: Range<u64>, pattern: &[u8]) -> Option<u64> {
        let (&first, tail) = pattern.split_first()?;
        if starts.is_empty() {
            return None;
        }
        #[cfg(feature = "log_mem_read")]
        if emu_context::mem_trace_enabled() {
            return self.select(starts.filter(|&addr| {
                map.can_read_range(addr, pattern.len())
                    && pattern
                        .iter()
                        .enumerate()
                        .all(|(i, b)| map.read_byte(addr + i as u64) == *b)
            }));
        }

        // The last candidate may extend past the last permitted start address.
        let end = starts
            .end
            .saturating_add(tail.len() as u64)
            .min(map.get_bottom());
        let runs = map.permission_runs(starts.start, end - starts.start);
        map.with_backing(|backing| {
            let readable = runs
                .chunk_by(|a, b| a.2.can_read() == b.2.can_read())
                .filter(|run| run[0].2.can_read());
            self.select(readable.flat_map(|run| {
                let base = run[0].0;
                let (last, len, _) = run[run.len() - 1];
                let offset = (base - map.get_base()) as usize;
                let bytes = &backing[offset..offset + (last + len - base) as usize];
                let candidates = &bytes[..bytes.len().saturating_sub(tail.len())];
                memchr_iter(first, candidates)
                    .filter(move |&i| bytes[i + 1..i + pattern.len()] == *tail)
                    .map(move |i| base + i as u64)
            }))
        })
    }
}

impl Maps {
    pub fn search_string(&self, kw: &str, map_name: &str) -> Option<Vec<u64>> {
        let matches = self.search_map(kw.as_bytes(), map_name);
        (!matches.is_empty()).then_some(matches)
    }

    pub fn write_spaced_bytes(&mut self, addr: u64, sbs: &str) -> bool {
        let bytes = self.spaced_bytes_to_bytes(sbs);
        !bytes.is_empty() && self.write_bytes(addr, &bytes)
    }

    pub fn spaced_bytes_to_bytes(&self, sbs: &str) -> Vec<u8> {
        sbs.split_whitespace()
            .map(|byte| u8::from_str_radix(byte, 16))
            .collect::<Result<Vec<_>, _>>()
            .unwrap_or_default()
    }

    pub fn search_spaced_bytes_from(&self, sbs: &str, start: u64) -> u64 {
        let pattern = self.spaced_bytes_to_bytes(sbs);
        let Some(map) = self.get_mem_by_addr(start) else {
            return 0;
        };
        Matches::First
            .search(map, start..map.get_bottom(), &pattern)
            .unwrap_or(0)
    }

    pub fn search_spaced_bytes_from_bw(&self, sbs: &str, start: u64) -> u64 {
        let pattern = self.spaced_bytes_to_bytes(sbs);
        let Some(map) = self.get_mem_by_addr(start) else {
            return 0;
        };
        Matches::Last
            .search(map, map.get_base()..start + 1, &pattern)
            .unwrap_or(0)
    }

    pub fn search_spaced_bytes(&self, sbs: &str, map_name: &str) -> Vec<u64> {
        let bytes = self.spaced_bytes_to_bytes(sbs);
        self.search_bytes(bytes, map_name)
    }

    pub fn search_spaced_bytes_in_all(&self, sbs: &str) -> Vec<u64> {
        let bytes = self.spaced_bytes_to_bytes(sbs);
        let mut found = Vec::new();
        if bytes.is_empty() {
            return found;
        }
        for (_, mem) in self.mem_slab.iter() {
            let end = mem.get_bottom().min(ALL_BYTES_SEARCH_END);
            Matches::All(&mut found).search(mem, mem.get_base()..end, &bytes);
        }
        found
    }

    //TODO: return a list with matches.
    pub fn search_string_in_all(&self, kw: String) {
        let mut found = false;
        for (_, mem) in self.mem_slab.iter() {
            if mem.get_base() >= ALL_STRINGS_MAP_BASE_END {
                continue;
            }

            let results = match self.search_string(&kw, mem.get_name()) {
                Some(v) => v,
                None => {
                    continue;
                }
            };

            for addr in results.iter() {
                if self.is_64bits {
                    log::trace!("found at 0x{:x} '{}'", addr, self.read_string(*addr));
                } else {
                    log::trace!(
                        "found at 0x{:x} '{}'",
                        *addr as u32,
                        self.read_string(*addr)
                    );
                }
                found = true;
            }
        }

        if !found {
            log::trace!("not found.");
        }
    }

    pub fn search_bytes(&self, bkw: Vec<u8>, map_name: &str) -> Vec<u64> {
        self.search_map(&bkw, map_name)
    }

    fn search_map(&self, pattern: &[u8], name: &str) -> Vec<u64> {
        let mut found = Vec::new();
        if let Some(map) = self.get_map_by_name(name) {
            Matches::All(&mut found).search(map, map.get_base()..map.get_bottom(), pattern);
        }
        found
    }
}
