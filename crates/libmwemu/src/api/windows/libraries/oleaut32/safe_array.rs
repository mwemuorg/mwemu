use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::maps::buffers::BufferKind;
use crate::winapi::common::{buffers, memory};
use crate::windows::constants::errors::{
    DISP_E_ARRAYISLOCKED, DISP_E_BADINDEX, HRESULT_E_INVALID_ARG, S_OK,
};

const FADF_HAVEVARTYPE: u16 = 0x80;
const ELEMENT_BYTES: u64 = 4;
const LOCK_COUNT: u64 = 8;
const TYPE_PREFIX: u64 = 4;
const BOUND_BYTES: u64 = 8;

fn element_size(vartype: u16) -> Option<u32> {
    const VT_I1: u16 = 16;
    const VT_UI1: u16 = 17;
    const VT_I2: u16 = 2;
    const VT_UI2: u16 = 18;
    const VT_BOOL: u16 = 11;
    const VT_I4: u16 = 3;
    const VT_R4: u16 = 4;
    const VT_ERROR: u16 = 10;
    const VT_UI4: u16 = 19;
    const VT_INT: u16 = 22;
    const VT_UINT: u16 = 23;
    const VT_R8: u16 = 5;
    const VT_CY: u16 = 6;
    const VT_DATE: u16 = 7;
    const VT_I8: u16 = 20;
    const VT_UI8: u16 = 21;
    const VT_DECIMAL: u16 = 14;
    match vartype {
        VT_I1 | VT_UI1 => Some(1),
        VT_I2 | VT_UI2 | VT_BOOL => Some(2),
        VT_I4 | VT_UI4 | VT_INT | VT_UINT | VT_ERROR | VT_R4 => Some(4),
        VT_I8 | VT_UI8 | VT_R8 | VT_DATE | VT_CY => Some(8),
        VT_DECIMAL => Some(16),
        _ => None,
    }
}

fn data_offset(emu: &Emu) -> u64 {
    if emu.cfg.arch.is_64bits() { 16 } else { 12 }
}

fn bounds_offset(emu: &Emu) -> u64 {
    data_offset(emu) + memory::pointer_size(emu)
}

fn allocate(emu: &mut Emu, vartype: u16, lower: i32, count: u32) -> Option<u64> {
    let width = element_size(vartype)?;
    let bounds = bounds_offset(emu);
    let header = bounds + BOUND_BYTES;
    let size = header + u64::from(count) * u64::from(width);
    let array = buffers::allocate(emu, size, 8, TYPE_PREFIX, BufferKind::SafeArray)?;
    let ok = emu.maps.fill_range(array, 0, size as usize)
        && emu
            .maps
            .write_dword(array - TYPE_PREFIX, u32::from(vartype))
        && emu.maps.write_word(array, 1)
        && emu.maps.write_word(array + 2, FADF_HAVEVARTYPE)
        && emu.maps.write_dword(array + ELEMENT_BYTES, width)
        && memory::write_pointer(emu, array + data_offset(emu), array + header)
        && emu.maps.write_dword(array + bounds, count)
        && emu.maps.write_dword(array + bounds + 4, lower as u32);
    if ok {
        Some(array)
    } else {
        buffers::free(emu, array, BufferKind::SafeArray);
        None
    }
}

pub(crate) fn create(emu: &mut Emu, call: WindowsAbi, vector: bool, extended: bool) -> ApiResult {
    let vartype = call.arg_u16(emu, 0)?;
    let bounds = if vector {
        let lower = call.arg_i32(emu, 1)?;
        let count = call.arg_u32(emu, 2)?;
        Some((lower, count))
    } else {
        let dimensions = call.arg_u32(emu, 1)?;
        let address = call.arg(emu, 2)?;
        (dimensions == 1)
            .then(|| memory::read_array::<8>(emu, address))
            .flatten()
            .map(|raw| {
                let [a, b, c, d, e, f, g, h] = raw;
                (
                    i32::from_le_bytes([e, f, g, h]),
                    u32::from_le_bytes([a, b, c, d]),
                )
            })
    };
    if extended {
        call.arg(emu, 3)?;
    }
    let array = bounds
        .and_then(|(lower, count)| allocate(emu, vartype, lower, count))
        .unwrap_or(0);
    log_api!(emu, "vartype={vartype} bounds={bounds:?} array={array:#x}");
    Ok(ApiExit::Return(array))
}

struct ScalarArray {
    data: u64,
    width: u32,
    lower: i32,
    count: u32,
    vartype: u16,
    locks: u32,
}

impl ScalarArray {
    fn read(emu: &Emu, pointer: u64) -> Option<Self> {
        let allocation = buffers::size(emu, pointer, BufferKind::SafeArray);
        if !(TYPE_PREFIX..=u64::MAX - (bounds_offset(emu) + BOUND_BYTES)).contains(&pointer) {
            return None;
        }
        let bounds = bounds_offset(emu);
        if emu.maps.read_word(pointer)? != 1 || emu.maps.read_word(pointer + 2)? != FADF_HAVEVARTYPE
        {
            return None;
        }
        let vartype = emu.maps.read_word(pointer - TYPE_PREFIX)?;
        let width = element_size(vartype)?;
        let count = emu.maps.read_dword(pointer + bounds)?;
        let data = memory::read_pointer(emu, pointer + data_offset(emu))?;
        let header = bounds + BOUND_BYTES;
        if width != emu.maps.read_dword(pointer + ELEMENT_BYTES)?
            || allocation.is_some_and(|size| {
                data != pointer + header || header + u64::from(width) * u64::from(count) > size
            })
            || data
                .checked_add(u64::from(width) * u64::from(count))
                .is_none()
        {
            return None;
        }
        Some(Self {
            data,
            width,
            lower: emu.maps.read_dword(pointer + bounds + 4)? as i32,
            count,
            vartype,
            locks: emu.maps.read_dword(pointer + LOCK_COUNT)?,
        })
    }
}

pub fn SafeArrayGetDim(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let array = call.arg(emu, 0)?;
    let dimensions = emu.maps.read_word(array).unwrap_or(0);
    log_api!(emu, "array={array:#x} dimensions={dimensions}");
    Ok(ApiExit::Return(u64::from(dimensions)))
}

pub fn SafeArrayGetElemsize(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let array = call.arg(emu, 0)?;
    let width = array
        .checked_add(ELEMENT_BYTES)
        .and_then(|p| emu.maps.read_dword(p))
        .unwrap_or(0);
    log_api!(emu, "array={array:#x} size={width}");
    Ok(ApiExit::Return(u64::from(width)))
}

pub(crate) fn bound(emu: &mut Emu, call: WindowsAbi, upper: bool) -> ApiResult {
    let [array, dimension, output] = call.args(emu)?;
    let result = if let Some(model) = ScalarArray::read(emu, array) {
        if dimension as u32 != 1 {
            DISP_E_BADINDEX
        } else {
            let n = if upper {
                (model.lower as u32)
                    .wrapping_add(model.count)
                    .wrapping_sub(1)
            } else {
                model.lower as u32
            };
            if output != 0 && emu.maps.write_dword(output, n) {
                S_OK
            } else {
                HRESULT_E_INVALID_ARG
            }
        }
    } else {
        HRESULT_E_INVALID_ARG
    };
    log_api!(
        emu,
        "array={array:#x} dimension={dimension} output={output:#x}"
    );
    Ok(ApiExit::Return(result))
}

pub(crate) enum ElementAccess {
    Read,
    Write,
    Pointer,
}

pub(crate) fn element(emu: &mut Emu, call: WindowsAbi, access: ElementAccess) -> ApiResult {
    let [array, indices, value] = call.args(emu)?;
    let result = match (ScalarArray::read(emu, array), emu.maps.read_dword(indices)) {
        (Some(model), Some(index)) if value != 0 => {
            let offset = i64::from(index as i32) - i64::from(model.lower);
            if offset < 0 || offset >= i64::from(model.count) {
                DISP_E_BADINDEX
            } else {
                let at = model.data + (offset as u64) * u64::from(model.width);
                let copied = match access {
                    ElementAccess::Pointer => memory::write_pointer(emu, value, at),
                    ElementAccess::Read => emu.maps.copy_range(value, at, model.width as usize),
                    ElementAccess::Write => emu.maps.copy_range(at, value, model.width as usize),
                };
                if copied { S_OK } else { HRESULT_E_INVALID_ARG }
            }
        }
        _ => HRESULT_E_INVALID_ARG,
    };
    log_api!(
        emu,
        "array={array:#x} indices={indices:#x} value={value:#x}"
    );
    Ok(ApiExit::Return(result))
}

pub fn SafeArrayGetVartype(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [array, output] = call.args(emu)?;
    let ok = output != 0
        && ScalarArray::read(emu, array)
            .is_some_and(|model| emu.maps.write_word(output, model.vartype));
    log_api!(emu, "array={array:#x} output={output:#x}");
    Ok(ApiExit::Return(if ok {
        S_OK
    } else {
        HRESULT_E_INVALID_ARG
    }))
}

pub(crate) fn lock(emu: &mut Emu, call: WindowsAbi, acquire: bool, return_data: bool) -> ApiResult {
    let array = call.arg(emu, 0)?;
    let output = if return_data {
        Some(call.arg(emu, 1)?)
    } else {
        None
    };
    let ok = ScalarArray::read(emu, array).is_some_and(|model| {
        let count = if acquire {
            model.locks.checked_add(1)
        } else {
            model.locks.checked_sub(1)
        };
        let Some(count) = count else { return false };
        if !emu.maps.validate_write_range(array + LOCK_COUNT, 4) {
            return false;
        }
        if output.is_some_and(|p| p == 0 || !memory::write_pointer(emu, p, model.data)) {
            return false;
        }
        emu.maps.write_dword(array + LOCK_COUNT, count)
    });
    log_api!(emu, "array={array:#x}");
    Ok(ApiExit::Return(if ok {
        S_OK
    } else {
        HRESULT_E_INVALID_ARG
    }))
}

pub fn SafeArrayDestroy(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let array = call.arg(emu, 0)?;
    let status = if array == 0 {
        S_OK
    } else if let Some(model) = ScalarArray::read(emu, array) {
        if model.locks != 0 {
            DISP_E_ARRAYISLOCKED
        } else if buffers::free(emu, array, BufferKind::SafeArray) {
            S_OK
        } else {
            HRESULT_E_INVALID_ARG
        }
    } else {
        HRESULT_E_INVALID_ARG
    };
    log_api!(emu, "array={array:#x}");
    Ok(ApiExit::Return(status))
}
