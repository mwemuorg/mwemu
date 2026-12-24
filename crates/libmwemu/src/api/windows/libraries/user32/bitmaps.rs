//! Load device-dependent bitmap metadata into the guest GDI handle table.

use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::winapi::common::resources::resource_payload;
use crate::winapi::libraries::gdi32::create_display_bitmap;
use crate::windows::constants::controls::*;
use crate::windows::constants::errors::*;

const RT_BITMAP: u32 = 2;

struct Bitmap {
    width: i32,
    height: i32,
    monochrome: bool,
}

// Dimensions of the built-in bitmaps at the modeled desktop's 96 DPI.
fn stock(id: u64) -> Option<Bitmap> {
    const OBM_LFARROWI: u64 = 32734;
    const OBM_UPARROWI: u64 = 32737;
    const OBM_COMBO: u64 = 32738;
    const OBM_MNARROW: u64 = 32739;
    const OBM_LFARROWD: u64 = 32740;
    const OBM_UPARROWD: u64 = 32743;
    const OBM_RESTORED: u64 = 32744;
    const OBM_ZOOMD: u64 = 32745;
    const OBM_REDUCED: u64 = 32746;
    const OBM_RESTORE: u64 = 32747;
    const OBM_ZOOM: u64 = 32748;
    const OBM_REDUCE: u64 = 32749;
    const OBM_LFARROW: u64 = 32750;
    const OBM_UPARROW: u64 = 32753;
    const OBM_CLOSE: u64 = 32754;
    const OBM_BTNCORNERS: u64 = 32758;
    const OBM_CHECKBOXES: u64 = 32759;
    const OBM_CHECK: u64 = 32760;
    const OBM_BTSIZE: u64 = 32761;
    const OBM_SIZE: u64 = 32766;

    let (width, height) = match id {
        OBM_LFARROWI..=OBM_UPARROWI
        | OBM_LFARROWD..=OBM_UPARROWD
        | OBM_LFARROW..=OBM_UPARROW
        | OBM_BTSIZE
        | OBM_SIZE => (17, 17),
        OBM_COMBO | OBM_BTNCORNERS => (13, 13),
        OBM_MNARROW | OBM_CHECK => (15, 15),
        OBM_RESTORED | OBM_REDUCED => (17, 15),
        OBM_ZOOMD | OBM_ZOOM => (20, 18),
        OBM_RESTORE | OBM_REDUCE => (17, 19),
        OBM_CLOSE => (42, 23),
        OBM_CHECKBOXES => (52, 39),
        _ => return None,
    };
    Some(Bitmap {
        width,
        height,
        monochrome: matches!(id, OBM_MNARROW | OBM_CHECK),
    })
}

// GDI stores dimensions and depth for device-dependent bitmaps. Walk the
// compressed commands without allocating a second, expanded pixel buffer.
fn validate_rle(mut stream: &[u8], width: u32, height: u32, depth: u16) -> Result<(), u64> {
    let mut x = 0;
    let mut y = 0;
    while let Some((&[count, value], rest)) = stream.split_first_chunk::<2>() {
        stream = rest;
        match (count, value) {
            (0, 1) => return Ok(()),
            _ if y >= height => return Err(ERROR_INVALID_DATA),
            (0, 0) => {
                x = 0;
                y += 1;
            }
            (0, 2) => {
                let (&[dx, dy], rest) =
                    stream.split_first_chunk::<2>().ok_or(ERROR_INVALID_DATA)?;
                stream = rest;
                x += dx as u32;
                y += dy as u32;
                if y >= height {
                    return Err(ERROR_INVALID_DATA);
                }
            }
            (0, pixels) => {
                let bytes = (pixels as usize * depth as usize).div_ceil(u8::BITS as usize);
                let padded = bytes.next_multiple_of(size_of::<u16>());
                stream = stream.get(padded..).ok_or(ERROR_INVALID_DATA)?;
                x += pixels as u32;
            }
            (pixels, _) => x += pixels as u32,
        }
        if x > width {
            return Err(ERROR_INVALID_DATA);
        }
    }
    Err(ERROR_INVALID_DATA)
}

fn dib(emu: &Emu, address: u64, size: u32) -> Result<Bitmap, u64> {
    const RGB_TRIPLE: u64 = 3;
    const RGB_QUAD: u64 = 4;
    const CHANNEL_MASKS: u64 = 3 * size_of::<u32>() as u64;
    const HEADER_SIZE: u64 = 0;
    const WIDTH: u64 = 4;
    const CORE_HEIGHT: u64 = 6;
    const CORE_PLANES: u64 = 8;
    const CORE_DEPTH: u64 = 10;
    const INFO_HEIGHT: u64 = 8;
    const INFO_PLANES: u64 = 12;
    const INFO_DEPTH: u64 = 14;
    const INFO_COMPRESSION: u64 = 16;
    const INFO_IMAGE_SIZE: u64 = 20;
    const INFO_COLORS_USED: u64 = 32;

    let word = |offset| {
        emu.maps
            .read_word(address + offset)
            .ok_or(ERROR_INVALID_DATA)
    };
    let dword = |offset| {
        emu.maps
            .read_dword(address + offset)
            .ok_or(ERROR_INVALID_DATA)
    };
    if size < BITMAPCOREHEADER {
        return Err(ERROR_INVALID_DATA);
    }
    let header = dword(HEADER_SIZE)?;
    if header > size {
        return Err(ERROR_INVALID_DATA);
    }
    // RT_BITMAP starts with a DIB header, without the on-disk BITMAPFILEHEADER.
    let (width, height, planes, depth, compression, colors, entry_size) = match header {
        BITMAPCOREHEADER => (
            word(WIDTH)? as i32,
            word(CORE_HEIGHT)? as i32,
            word(CORE_PLANES)?,
            word(CORE_DEPTH)?,
            BI_RGB,
            0,
            RGB_TRIPLE,
        ),
        BITMAPINFOHEADER | BITMAPV4HEADER | BITMAPV5HEADER => (
            dword(WIDTH)? as i32,
            dword(INFO_HEIGHT)? as i32,
            word(INFO_PLANES)?,
            word(INFO_DEPTH)?,
            dword(INFO_COMPRESSION)?,
            dword(INFO_COLORS_USED)?,
            RGB_QUAD,
        ),
        _ => return Err(ERROR_INVALID_DATA),
    };
    let top_down = height < 0;
    let height = height.checked_abs().ok_or(ERROR_INVALID_DATA)?;
    if width <= 0 || height == 0 || planes != 1 || !matches!(depth, 1 | 4 | 8 | 16 | 24 | 32) {
        return Err(ERROR_INVALID_DATA);
    }
    let masks = match compression {
        BI_RGB => 0,
        BI_RLE4 | BI_RLE8 => {
            if top_down || !matches!((compression, depth), (BI_RLE4, 4) | (BI_RLE8, 8)) {
                return Err(ERROR_INVALID_DATA);
            }
            0
        }
        BI_BITFIELDS if !matches!(depth, 16 | 32) => return Err(ERROR_INVALID_DATA),
        BI_BITFIELDS if header == BITMAPINFOHEADER => CHANNEL_MASKS,
        BI_BITFIELDS => 0,
        _ => return Err(ERROR_NOT_SUPPORTED),
    };
    let colors = if depth <= 8 && colors == 0 {
        1 << depth
    } else {
        colors
    };
    if depth <= 8 && colors > 1 << depth {
        return Err(ERROR_INVALID_DATA);
    }
    let pixels = header as u64 + masks + colors as u64 * entry_size;
    let available = (size as u64)
        .checked_sub(pixels)
        .ok_or(ERROR_INVALID_DATA)?;
    if matches!(compression, BI_RLE4 | BI_RLE8) {
        let length = dword(INFO_IMAGE_SIZE)?;
        if length == 0 || length as u64 > available {
            return Err(ERROR_INVALID_DATA);
        }
        let stream = emu
            .maps
            .try_read_bytes(address + pixels, length as usize)
            .ok_or(ERROR_INVALID_DATA)?;
        validate_rle(&stream, width as u32, height as u32, depth)?;
    } else {
        let stride =
            (width as u64 * depth as u64).div_ceil(u32::BITS as u64) * size_of::<u32>() as u64;
        if stride > available / height as u64 {
            return Err(ERROR_INVALID_DATA);
        }
    }
    Ok(Bitmap {
        width,
        height,
        monochrome: depth == 1,
    })
}

pub(crate) fn load(emu: &mut Emu, call: WindowsAbi, wide: bool) -> ApiResult {
    let [module, name] = call.args(emu)?;
    let bitmap = if module == 0 {
        stock(name).ok_or(ERROR_RESOURCE_NAME_NOT_FOUND)
    } else {
        resource_payload(emu, module, RT_BITMAP, name, wide)
            .and_then(|(address, size)| dib(emu, address, size))
    };
    let handle = match bitmap {
        Ok(bitmap) => create_display_bitmap(emu, bitmap.width, bitmap.height, bitmap.monochrome),
        Err(ERROR_NOT_SUPPORTED) => return Ok(ApiExit::Unsupported),
        Err(error) => {
            emu.set_last_error(error);
            0
        }
    };
    log_api!(
        emu,
        "instance={module:#x} name={name:#x} bitmap={handle:#x}"
    );
    Ok(ApiExit::Return(handle))
}
