use iced_x86::{Instruction, Mnemonic, OpKind, Register};

use crate::arch::x86::regs::U256;
use crate::color;
use crate::emu::Emu;
use crate::emu::decoded_instruction::DecodedInstruction;
use crate::exception::types::{ExceptionType, MemoryAccess};
use crate::maps::mem64::Permission;

pub fn execute(emu: &mut Emu, ins: &Instruction, _size: usize, _rep: bool) -> bool {
    emu.show_instruction(color!("Green"), &DecodedInstruction::X86(*ins));

    let store = ins.op_kind(0) == OpKind::Memory;
    let (memory, data) = if store { (0, 2) } else { (2, 0) };
    let width = ins.op_register(1).size();
    let lane = match ins.mnemonic() {
        Mnemonic::Vpmaskmovd | Mnemonic::Vmaskmovps => size_of::<u32>(),
        _ => size_of::<u64>(),
    };
    // VEX.128 loads clear the upper half of the corresponding YMM register.
    let register = |operand| Register::YMM0 + ins.op_register(operand).number() as u32;
    let mask = emu.regs().get_ymm_reg(register(1)).to_little_endian();
    let mut bytes = if store {
        emu.regs().get_ymm_reg(register(data)).to_little_endian()
    } else {
        [0; 32]
    };
    let mut addresses = [None; 8];
    // Masked-off lanes must never touch a page or invoke a memory hook. Validate all
    // selected destinations before committing the first store.
    for offset in (0..width).step_by(lane) {
        if mask[offset + lane - 1] & 0x80 == 0 {
            continue;
        }
        let Some(address) = emu.vector_lane_address(ins, memory, store, offset, lane) else {
            emu.exception(if store {
                ExceptionType::SettingXmmOperand
            } else {
                ExceptionType::ReadingXmmOperand
            });
            return false;
        };
        if store {
            if !emu.maps.can_access_range(address, lane, Permission::WRITE) {
                emu.memory_exception(
                    ExceptionType::SettingXmmOperand,
                    address,
                    lane,
                    MemoryAccess::Write,
                );
                return false;
            }
            addresses[offset / lane] = Some(address);
        } else {
            let Some(value) =
                emu.read_instruction_bytes::<8>(address, lane, ExceptionType::ReadingXmmOperand)
            else {
                return false;
            };
            bytes[offset..offset + lane].copy_from_slice(&value[..lane]);
        }
    }
    if store {
        for (index, address) in addresses.into_iter().enumerate() {
            if let Some(address) = address
                && !emu
                    .write_instruction_bytes(address, &mut bytes[index * lane..(index + 1) * lane])
            {
                return false;
            }
        }
    } else {
        emu.regs_mut()
            .set_ymm_reg(register(data), U256::from_little_endian(&bytes));
    }
    true
}
