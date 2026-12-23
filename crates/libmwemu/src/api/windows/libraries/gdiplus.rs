use std::io::Cursor;

use png::{ColorType, Decoder, DecodingError, Limits, Transformations};

use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::maps::mem64::Permission;
use crate::winapi::catalog::windows_exports;
use crate::winapi::common::memory::{pointer_size, writable_pointer, write_pointer};
use crate::winapi::common::{heap, trace};
use crate::winapi::libraries::gdi32::{self, dib};
use crate::winapi::libraries::ole32::runtime::stream;
use crate::winapi::window_table::GdiPlusImage;

const OK: u64 = 0;
const INVALID_PARAMETER: u64 = 2;
const OUT_OF_MEMORY: u64 = 3;
const UNSUPPORTED_GDIPLUS_VERSION: u64 = 17;
const GDIPLUS_NOT_INITIALIZED: u64 = 18;

const PIXEL_FORMAT_24BPP_RGB: u32 = 0x0002_1808;
const PIXEL_FORMAT_32BPP_ARGB: u32 = 0x0026_200a;
const BYTES_PER_PIXEL: usize = size_of::<u32>();

// Bound temporary host buffers independently of the guest heap limit.
const MAX_IMAGE_BYTES: usize = 64 * 1024 * 1024;
const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";

fn startup(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [token, input, output] = call.args(emu)?;
    log_api!(emu, "token={token:#x} input={input:#x} output={output:#x}");
    let word = pointer_size(emu);
    let suppress_thread = 2 * word;
    let input_size = suppress_thread + 2 * size_of::<u32>() as u64;
    if input == 0
        || !emu.maps.validate_write_range(token, word)
        || !emu
            .maps
            .can_access_range(input, input_size as usize, Permission::READ)
    {
        return Ok(ApiExit::Return(INVALID_PARAMETER));
    }
    let Some(version) = emu.maps.read_dword(input) else {
        return Ok(ApiExit::Return(INVALID_PARAMETER));
    };
    if !matches!(version, 1 | 2) {
        return Ok(ApiExit::Return(UNSUPPORTED_GDIPLUS_VERSION));
    }
    if emu.maps.read_dword(input + suppress_thread) != Some(0) {
        // A caller-managed message loop requires callable notification hooks.
        return Ok(if output == 0 {
            ApiExit::Return(INVALID_PARAMETER)
        } else {
            ApiExit::Unsupported
        });
    }
    let Some(id) = emu.guest_windows.user.allocate() else {
        return Ok(ApiExit::Return(OUT_OF_MEMORY));
    };
    if !write_pointer(emu, token, id) {
        return Ok(ApiExit::Return(INVALID_PARAMETER));
    }
    emu.guest_windows.user.gdiplus_tokens.insert(id);
    Ok(ApiExit::Return(OK))
}

fn shutdown(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let token = call.arg(emu, 0)?;
    log_api!(emu, "token={token:#x}");
    emu.guest_windows.user.gdiplus_tokens.remove(&token);
    Ok(ApiExit::Void)
}

fn GdipAlloc(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let size = call.arg(emu, 0)?;
    let address = heap::heap_allocate(emu, 0, size).unwrap_or(0);
    log_api!(emu, "size={size} => {address:#x}");
    Ok(ApiExit::Return(address))
}

fn GdipFree(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let address = call.arg(emu, 0)?;
    log_api!(emu, "address={address:#x}");
    if address != 0 && !heap::heap_free(emu, 0, address) {
        trace::warning(emu, format_args!("unknown allocation {address:#x}"));
    }
    Ok(ApiExit::Void)
}

struct DecodedBitmap {
    width: u32,
    height: u32,
    format: u32,
    pixels: Vec<u8>,
}

fn decode_error(error: DecodingError) -> ApiExit {
    match error {
        DecodingError::LimitsExceeded => ApiExit::Return(OUT_OF_MEMORY),
        _ => ApiExit::Return(INVALID_PARAMETER),
    }
}

fn decode_png(data: &[u8], limit: usize) -> Result<DecodedBitmap, ApiExit> {
    let mut decoder = Decoder::new_with_limits(
        Cursor::new(data),
        Limits {
            bytes: MAX_IMAGE_BYTES,
        },
    );
    decoder.set_ignore_text_chunk(true);
    decoder.set_ignore_iccp_chunk(true);
    decoder.set_transformations(Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().map_err(decode_error)?;
    let info = reader.info();
    if info.animation_control.is_some() {
        return Err(ApiExit::Unsupported);
    }
    let (width, height) = (info.width, info.height);
    let len = (width as usize)
        .checked_mul(height as usize)
        .and_then(|area| area.checked_mul(BYTES_PER_PIXEL))
        .filter(|&size| size <= limit)
        .ok_or(ApiExit::Return(OUT_OF_MEMORY))?;
    let mut pixels = Vec::new();
    pixels
        .try_reserve_exact(len)
        .map_err(|_| ApiExit::Return(OUT_OF_MEMORY))?;
    pixels.resize(len, 0);
    let frame = reader.next_frame(&mut pixels).map_err(decode_error)?;
    reader.finish().map_err(decode_error)?;

    // Expand backwards in place. Guest ARGB DWORDs are stored as BGRA bytes.
    let channels = frame.color_type.samples();
    for index in (0..len / BYTES_PER_PIXEL).rev() {
        let start = index * channels;
        let bgra = match pixels[start..start + channels] {
            [gray] => [gray, gray, gray, 255],
            [gray, alpha] => [gray, gray, gray, alpha],
            [r, g, b] => [b, g, r, 255],
            [r, g, b, alpha] => [b, g, r, alpha],
            _ => return Err(ApiExit::Unsupported),
        };
        let dest = index * BYTES_PER_PIXEL;
        pixels[dest..dest + BYTES_PER_PIXEL].copy_from_slice(&bgra);
    }
    let format = if frame.color_type == ColorType::Rgb {
        PIXEL_FORMAT_24BPP_RGB
    } else {
        PIXEL_FORMAT_32BPP_ARGB
    };
    Ok(DecodedBitmap {
        width,
        height,
        format,
        pixels,
    })
}

fn decode_stream(emu: &Emu, source: u64) -> Result<DecodedBitmap, ApiExit> {
    let stream = emu.com_streams.get(&source).ok_or(ApiExit::Unsupported)?;
    let (address, size) = stream.buffer();
    if size > MAX_IMAGE_BYTES as u64 {
        return Err(ApiExit::Return(OUT_OF_MEMORY));
    }
    let data = emu
        .maps
        .try_read_bytes(address, size as usize)
        .ok_or(ApiExit::Return(INVALID_PARAMETER))?;
    if !data.starts_with(PNG_SIGNATURE) {
        return Err(if data.is_empty() || PNG_SIGNATURE.starts_with(&data) {
            ApiExit::Return(INVALID_PARAMETER)
        } else {
            ApiExit::Unsupported
        });
    }
    let limit = emu.maps.max_alloc_size.min(MAX_IMAGE_BYTES as u64) as usize;
    decode_png(&data, limit)
}

fn from_stream(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [source, output] = call.args(emu)?;
    log_api!(emu, "stream={source:#x} output={output:#x}");
    if emu.guest_windows.user.gdiplus_tokens.is_empty() {
        return Ok(ApiExit::Return(GDIPLUS_NOT_INITIALIZED));
    }
    if source == 0 || output == 0 || !writable_pointer(emu, output) {
        return Ok(ApiExit::Return(INVALID_PARAMETER));
    }
    let bitmap = match decode_stream(emu, source) {
        Ok(bitmap) => bitmap,
        Err(status) => {
            if matches!(status, ApiExit::Return(_)) && !write_pointer(emu, output, 0) {
                return Ok(ApiExit::Return(INVALID_PARAMETER));
            }
            return Ok(status);
        }
    };
    if !write_pointer(emu, output, 0) {
        return Ok(ApiExit::Return(INVALID_PARAMETER));
    }
    let Some(image) = emu.guest_windows.user.allocate() else {
        return Ok(ApiExit::Return(OUT_OF_MEMORY));
    };
    let Some(pixels) = heap::heap_allocate(emu, 0, bitmap.pixels.len() as u64) else {
        return Ok(ApiExit::Return(OUT_OF_MEMORY));
    };
    if !emu.maps.write_bytes(pixels, &bitmap.pixels) || !write_pointer(emu, output, image) {
        heap::heap_free(emu, 0, pixels);
        return Ok(ApiExit::Return(INVALID_PARAMETER));
    }
    if let Some(stream) = emu.com_streams.get_mut(&source) {
        // The PNG decoder reads from the beginning even if the caller moved the cursor.
        stream.seek_to_end();
        stream.retain();
    }
    emu.guest_windows.user.images.insert(
        image,
        GdiPlusImage {
            width: bitmap.width,
            height: bitmap.height,
            format: bitmap.format,
            pixels,
            stream: source,
        },
    );
    Ok(ApiExit::Return(OK))
}

fn to_hbitmap(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let image = call.arg(emu, 0)?;
    let output = call.arg(emu, 1)?;
    let background = call.arg_u32(emu, 2)?;
    log_api!(
        emu,
        "image={image:#x} output={output:#x} background={background:#x}"
    );
    let Some(&bitmap) = emu.guest_windows.user.images.get(&image) else {
        return Ok(ApiExit::Return(INVALID_PARAMETER));
    };
    if output == 0 || !writable_pointer(emu, output) {
        return Ok(ApiExit::Return(INVALID_PARAMETER));
    }
    let Some(data) = composite(emu, bitmap, background) else {
        return Ok(ApiExit::Return(OUT_OF_MEMORY));
    };
    let Some((handle, _)) = dib::create(
        emu,
        bitmap.width as i32,
        bitmap.height as i32,
        32,
        Some(&data),
    ) else {
        return Ok(ApiExit::Return(OUT_OF_MEMORY));
    };
    if !write_pointer(emu, output, handle) {
        gdi32::delete(emu, handle);
        return Ok(ApiExit::Return(INVALID_PARAMETER));
    }
    Ok(ApiExit::Return(OK))
}

fn composite(emu: &Emu, bitmap: GdiPlusImage, background: u32) -> Option<Vec<u8>> {
    let stride = (bitmap.width as usize).checked_mul(BYTES_PER_PIXEL)?;
    let len = stride.checked_mul(bitmap.height as usize)?;
    if stride == 0 || len > MAX_IMAGE_BYTES {
        return None;
    }
    let source = emu.maps.try_read_bytes(bitmap.pixels, len)?;
    let mut data = Vec::new();
    data.try_reserve_exact(len).ok()?;
    // The DIB is bottom-up. Blend the color channels and keep the original alpha.
    for row in source.rchunks_exact(stride) {
        for &[blue, green, red, alpha] in row.as_chunks::<BYTES_PER_PIXEL>().0 {
            let weight = alpha as u32;
            for (fg, bg) in [blue, green, red].into_iter().zip(background.to_le_bytes()) {
                let mixed = fg as u32 * weight + bg as u32 * (255 - weight);
                data.push(((mixed + 127) / 255) as u8);
            }
            data.push(alpha);
        }
    }
    Some(data)
}

fn dispose(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let image = call.arg(emu, 0)?;
    log_api!(emu, "image={image:#x}");
    let Some(bitmap) = emu.guest_windows.user.images.remove(&image) else {
        return Ok(ApiExit::Return(INVALID_PARAMETER));
    };
    heap::heap_free(emu, 0, bitmap.pixels);
    stream::release_reference(emu, bitmap.stream);
    Ok(ApiExit::Return(OK))
}

enum Property {
    Width,
    Height,
    PixelFormat,
}

fn image_property(emu: &mut Emu, call: WindowsAbi, property: Property) -> ApiResult {
    let [image, output] = call.args(emu)?;
    log_api!(emu, "image={image:#x} output={output:#x}");
    let Some(bitmap) = emu.guest_windows.user.images.get(&image) else {
        return Ok(ApiExit::Return(INVALID_PARAMETER));
    };
    let value = match property {
        Property::Width => bitmap.width,
        Property::Height => bitmap.height,
        Property::PixelFormat => bitmap.format,
    };
    write_value(emu, output, value)
}

fn write_value(emu: &mut Emu, output: u64, value: u32) -> ApiResult {
    Ok(ApiExit::Return(
        if output != 0 && emu.maps.write_dword(output, value) {
            OK
        } else {
            INVALID_PARAMETER
        },
    ))
}

fn get_pixel(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let image = call.arg(emu, 0)?;
    let x = call.arg_u32(emu, 1)?;
    let y = call.arg_u32(emu, 2)?;
    let output = call.arg(emu, 3)?;
    log_api!(emu, "image={image:#x} x={x} y={y} color={output:#x}");
    let Some(bitmap) = emu.guest_windows.user.images.get(&image) else {
        return Ok(ApiExit::Return(INVALID_PARAMETER));
    };
    if x >= bitmap.width || y >= bitmap.height {
        return Ok(ApiExit::Return(INVALID_PARAMETER));
    }
    let index = y as u64 * bitmap.width as u64 + x as u64;
    let Some(pixel) = index
        .checked_mul(BYTES_PER_PIXEL as u64)
        .and_then(|offset| bitmap.pixels.checked_add(offset))
        .and_then(|address| emu.maps.read_dword(address))
    else {
        return Ok(ApiExit::Return(INVALID_PARAMETER));
    };
    write_value(emu, output, pixel)
}

windows_exports! {
    GdiPlus, EXPORTS, {
        GdiplusStartup => startup(),
        GdiplusShutdown => shutdown(),
        GdipCreateBitmapFromStream => from_stream(),
        GdipLoadImageFromStream => from_stream(),
        GdipGetImageWidth => image_property(Property::Width),
        GdipGetImageHeight => image_property(Property::Height),
        GdipGetImagePixelFormat => image_property(Property::PixelFormat),
        GdipBitmapGetPixel => get_pixel(),
        GdipCreateHBITMAPFromBitmap => to_hbitmap(),
        GdipDisposeImage => dispose(),
        GdipAlloc => GdipAlloc(),
        GdipFree => GdipFree(),
    }
}
