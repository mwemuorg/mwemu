use iced_x86::{Instruction, OpKind, Register};

use crate::emu::Emu;

pub(crate) struct StringRegisters {
    pub source: Register,
    pub destination: Register,
    pub count: Register,
}

impl StringRegisters {
    pub fn decode(ins: &Instruction) -> Option<Self> {
        let (source, destination, count) = ins.op_kinds().find_map(|kind| match kind {
            OpKind::MemorySegSI | OpKind::MemoryESDI => {
                Some((Register::SI, Register::DI, Register::CX))
            }
            OpKind::MemorySegESI | OpKind::MemoryESEDI => {
                Some((Register::ESI, Register::EDI, Register::ECX))
            }
            OpKind::MemorySegRSI | OpKind::MemoryESRDI => {
                Some((Register::RSI, Register::RDI, Register::RCX))
            }
            _ => None,
        })?;
        Some(Self {
            source,
            destination,
            count,
        })
    }
}

pub(crate) fn advance_index(emu: &mut Emu, index: Register, bytes: u64) {
    let old = emu.regs().get_reg(index);
    let next = if emu.flag_df() {
        old.wrapping_sub(bytes)
    } else {
        old.wrapping_add(bytes)
    };
    emu.regs_mut().set_reg(index, next);
}
