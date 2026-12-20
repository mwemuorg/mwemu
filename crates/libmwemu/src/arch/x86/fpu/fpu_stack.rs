use crate::fpu::F80;
use log::info;
use serde::{Deserialize, Serialize};

#[derive(Copy, Clone, Serialize, Deserialize)]
pub struct FPUStack {
    regs: [F80; 8],
    top: u8,
    depth: u8,
    log: bool,
    invalid_flag: u8,
}

impl Default for FPUStack {
    fn default() -> Self {
        Self::new()
    }
}

impl FPUStack {
    pub fn new() -> Self {
        Self {
            regs: [F80::new(); 8],
            top: 0,
            depth: 0,
            log: false,
            invalid_flag: 0,
        }
    }

    pub fn len(&self) -> usize {
        8
    }

    pub fn is_empty(&self) -> bool {
        false
    }

    pub fn print(&self) {
        info!("top: {}", self.top);
        info!("depth: {}", self.depth);
        for i in (0..8).rev() {
            info!(
                "ST({}) 0x{:x} {}",
                i,
                self.regs[i].get(),
                self.regs[i].get_f64()
            );
        }
        info!("invalid_flag: {:b}", self.invalid_flag);
    }

    pub fn get_top(&self) -> u8 {
        self.top
    }

    pub fn inc_top(&mut self) {
        self.top = (self.top + 1) & 7;
    }

    pub fn dec_top(&mut self) {
        self.top = (self.top.wrapping_sub(1)) & 7;
    }

    #[allow(
        clippy::disallowed_macros,
        reason = "The caller supplies an x87 stack index in 0..8"
    )]
    pub fn set_invalid(&mut self, idx: usize) {
        assert!(idx < 8);
        self.invalid_flag |= 1 << idx;
    }

    #[allow(
        clippy::disallowed_macros,
        reason = "The caller supplies an x87 stack index in 0..8"
    )]
    pub fn clear_invalid(&mut self, idx: usize) {
        assert!(idx < 8);
        self.invalid_flag &= !(1 << idx);
    }

    #[allow(
        clippy::disallowed_macros,
        reason = "The caller supplies an x87 stack index in 0..8"
    )]
    pub fn is_invalid(&self, idx: usize) -> bool {
        assert!(idx < 8);
        (self.invalid_flag & (1 << idx)) != 0
    }

    pub fn push_f64(&mut self, value: f64) {
        if self.depth >= 8 {
            {
                log::warn!("FPU stack overflow");
                return;
            }
            // in linux: terminated by signal SIGFPE (Floating point exception)
        }
        self.top = (self.top.wrapping_sub(1)) & 7;
        self.regs[self.top as usize].set_f64(value);
        self.depth += 1;
        self.clear_invalid(self.top.into());
    }

    pub fn push_f80(&mut self, value: F80) {
        if self.depth >= 8 {
            {
                log::warn!("FPU stack overflow");
                return;
            }
            // in linux: terminated by signal SIGFPE (Floating point exception)
        }
        self.top = (self.top.wrapping_sub(1)) & 7;
        self.regs[self.top as usize].set(value.get());
        self.depth += 1;
        self.clear_invalid(self.top.into());
    }

    pub fn pop(&mut self) -> Option<F80> {
        if self.depth == 0 {
            return None;
        }
        let val = self.regs[self.top as usize];
        self.top = (self.top.wrapping_add(1)) & 7;
        self.depth -= 1;
        //println!("depth decremented to {}", self.depth);
        Some(val)
    }

    // only for tests.rs, this acces directly to index, it's not using self.top
    pub fn peek(&self, n: usize) -> F80 {
        self.regs[n]
    }

    pub fn get(&mut self, n: usize) -> F80 {
        let idx = (self.top as usize + n) % 8;

        if self.depth == 0 || n >= self.depth as usize {
            self.set_invalid(idx);
        }
        self.regs[idx]
    }

    pub fn get_ref(&mut self, n: usize) -> &F80 {
        let idx = (self.top as usize + n) % 8;

        if self.depth == 0 || n >= self.depth as usize {
            self.set_invalid(idx);
        }
        &self.regs[idx]
    }

    pub fn get_mut(&mut self, n: usize) -> Option<&mut F80> {
        let idx = (self.top as usize + n) % 8;

        if self.depth == 0 || n >= self.depth as usize {
            self.set_invalid(idx);
        }

        if self.is_invalid(idx) {
            self.regs[idx].set_real_indefinite();
            None
        } else {
            Some(&mut self.regs[idx])
        }
    }

    /*
    pub fn st0(&self) -> &F80 {
        &self.regs[self.top as usize]
    }*/

    pub(crate) fn abridged_tag(&self) -> u8 {
        let mut tag = 0;
        for logical in 0..self.depth as usize {
            let physical = self.physical_index(logical);
            if !self.is_invalid(physical) {
                tag |= 1 << physical;
            }
        }
        tag
    }

    /// The two-bit class of an occupied register: valid, zero or special.
    fn class(reg: &F80) -> u16 {
        if reg.is_zero() {
            1
        } else if matches!(reg.get_exponent(), 0 | 0x7fff) || reg.get_integer_bit() == 0 {
            2
        } else {
            0
        }
    }

    /// The full tag word, two bits per physical register. Three marks an empty one.
    pub(crate) fn tag_word(&self) -> u16 {
        let occupied = self.abridged_tag();
        self.regs.iter().enumerate().fold(0, |tags, (index, reg)| {
            let tag = if occupied & (1 << index) == 0 {
                3
            } else {
                Self::class(reg)
            };
            tags | tag << (2 * index)
        })
    }

    pub(crate) fn restore_image(&mut self, top: u8, occupied: u8, values: [u128; 8]) -> u16 {
        self.top = top;
        self.invalid_flag = !occupied;
        self.depth = 0;
        let mut tags = 0;
        for (logical, bits) in values.into_iter().enumerate() {
            let index = self.physical_index(logical);
            let reg = &mut self.regs[index];
            reg.set(bits);
            let tag = if occupied & (1 << index) == 0 {
                3
            } else {
                self.depth = logical as u8 + 1;
                Self::class(reg)
            };
            tags |= tag << (2 * index);
        }
        tags
    }

    pub fn get_depth(&self) -> u8 {
        self.depth
    }

    pub fn physical_index(&self, n: usize) -> usize {
        (self.top as usize + n) % 8
    }

    pub fn swap(&mut self, a: usize, b: usize) {
        let a = self.top as usize + a;
        let b = (self.top as usize + b) % 8;
        self.regs.swap(a, b);
    }
}
