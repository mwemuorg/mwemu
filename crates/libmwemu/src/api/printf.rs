use crate::api::abi::unix::SYSTEM_V_REGISTER_ARGS;
use crate::api::abi::unix::{UnixApi, VariadicConvention};
use crate::api::unix::{ApiError, MemoryAccess, MemoryError, memory};
use crate::emu::Emu;

const MAX_FORMAT_BYTES: usize = 1 << 20;

fn bounds(address: u64, size: usize) -> MemoryError {
    MemoryError {
        address,
        size: size as u64,
        access: MemoryAccess::ObjectBounds,
    }
}

fn string(emu: &Emu, address: u64, precision: Option<usize>) -> Result<String, MemoryError> {
    let limit = precision.unwrap_or(usize::MAX).min(MAX_FORMAT_BYTES + 1);
    let len = memory::length(emu, address, limit as u64)? as usize;
    if len > MAX_FORMAT_BYTES {
        return Err(bounds(address, len));
    }
    Ok(String::from_utf8_lossy(&memory::bytes(&emu.maps, address, len as u64)?).into_owned())
}

/// Format integer and pointer arguments according to the guest C ABI.
pub(crate) fn format(
    emu: &Emu,
    address: u64,
    first: usize,
    convention: VariadicConvention,
) -> Result<String, ApiError> {
    let call = UnixApi;
    let mut slot = 0;
    render(emu, address, |wide| {
        Ok(call.next_vararg(emu, first, &mut slot, convention, wide)?)
    })
}

/// Darwin arm64 passes a pointer to consecutive stack slots. On x86-64 the
/// System V va_list points to both the register save area and overflow slots.
pub(crate) fn format_darwin_list(emu: &Emu, address: u64, list: u64) -> Result<String, ApiError> {
    const SLOT: u64 = size_of::<u64>() as u64;
    const GP_OFFSET: u64 = 0;
    const OVERFLOW_ARG_AREA: u64 = SLOT;
    const REG_SAVE_AREA: u64 = 2 * SLOT;
    const GP_LIMIT: u64 = SYSTEM_V_REGISTER_ARGS as u64 * SLOT;

    let mut stack_offset = 0;
    if emu.cfg.arch.is_aarch64() {
        return render(emu, address, |_| {
            let value = memory::read_u64(emu, list, stack_offset)?;
            stack_offset += SLOT;
            Ok(value)
        });
    }

    let mut gp = memory::read_u32(emu, list, GP_OFFSET)? as u64;
    render(emu, address, |_| {
        if gp < GP_LIMIT {
            let regs = memory::read_u64(emu, list, REG_SAVE_AREA)?;
            let value = memory::read_u64(emu, regs, gp)?;
            gp += SLOT;
            Ok(value)
        } else {
            let stack = memory::read_u64(emu, list, OVERFLOW_ARG_AREA)?;
            let value = memory::read_u64(emu, stack, stack_offset)?;
            stack_offset += SLOT;
            Ok(value)
        }
    })
}

fn render(
    emu: &Emu,
    address: u64,
    mut next: impl FnMut(bool) -> Result<u64, ApiError>,
) -> Result<String, ApiError> {
    let call = UnixApi;
    let fmt = string(emu, address, None)?;
    let mut out = String::new();
    let chars: Vec<char> = fmt.chars().collect();
    let mut i = 0;

    while i < chars.len() {
        if chars[i] != '%' {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        i += 1;
        if i >= chars.len() {
            break;
        }
        if chars[i] == '%' {
            out.push('%');
            i += 1;
            continue;
        }

        // Parse flags
        let mut left_align = false;
        let mut zero_pad = false;
        let mut plus_sign = false;
        let mut space_sign = false;
        loop {
            if i >= chars.len() {
                break;
            }
            match chars[i] {
                '-' => left_align = true,
                '0' => zero_pad = true,
                '+' => plus_sign = true,
                ' ' => space_sign = true,
                '#' => {}
                _ => break,
            }
            i += 1;
        }

        // Parse width
        let mut width: Option<usize> = None;
        if i < chars.len() && chars[i] == '*' {
            let value = next(false)? as i32;
            left_align |= value < 0;
            width = Some(value.unsigned_abs() as usize);
            i += 1;
        } else {
            let start = i;
            while i < chars.len() && chars[i].is_ascii_digit() {
                i += 1;
            }
            if i > start {
                width = chars[start..i]
                    .iter()
                    .collect::<String>()
                    .parse::<usize>()
                    .ok();
            }
        }

        // Parse precision
        let mut precision: Option<usize> = None;
        if i < chars.len() && chars[i] == '.' {
            i += 1;
            if i < chars.len() && chars[i] == '*' {
                precision = usize::try_from(next(false)? as i32).ok();
                i += 1;
            } else {
                let start = i;
                while i < chars.len() && chars[i].is_ascii_digit() {
                    i += 1;
                }
                if i > start {
                    precision = chars[start..i]
                        .iter()
                        .collect::<String>()
                        .parse::<usize>()
                        .ok();
                } else {
                    precision = Some(0);
                }
            }
        }

        let start = i;
        while i < chars.len() && matches!(chars[i], 'l' | 'h' | 'j' | 'z' | 't' | 'q') {
            i += 1;
        }
        if i >= chars.len() {
            break;
        }
        let modifier = &chars[start..i];
        let wide = matches!(modifier, ['l', 'l'] | ['j'] | ['q']);
        let bits = match modifier {
            ['h', 'h'] => u8::BITS,
            ['h'] => u16::BITS,
            ['l'] | ['z'] | ['t'] => call.word_bits(emu),
            _ if wide => u64::BITS,
            _ => u32::BITS,
        };
        let w = width.unwrap_or(0);
        if w > MAX_FORMAT_BYTES.saturating_sub(out.len()) {
            return Err(bounds(address, w).into());
        }
        let raw = next(wide)?;
        let shift = u64::BITS - bits;
        let val = raw & (u64::MAX >> shift);
        let formatted = match chars[i] {
            'd' | 'i' => {
                let v = ((val << shift) as i64) >> shift;
                let s = if plus_sign && v >= 0 {
                    format!("+{}", v)
                } else if space_sign && v >= 0 {
                    format!(" {}", v)
                } else {
                    format!("{}", v)
                };
                pad_string(&s, w, left_align, zero_pad)
            }
            'u' => pad_string(&format!("{}", val), w, left_align, zero_pad),
            'x' => pad_string(&format!("{:x}", val), w, left_align, zero_pad),
            'X' => pad_string(&format!("{:X}", val), w, left_align, zero_pad),
            'o' => pad_string(&format!("{:o}", val), w, left_align, zero_pad),
            's' => {
                let s = if raw != 0 {
                    string(emu, raw, precision)?
                } else {
                    "(null)".to_string()
                };
                pad_string(&s, w, left_align, false)
            }
            'c' => {
                let ch = if val > 0 && val < 128 {
                    (val as u8) as char
                } else {
                    '?'
                };
                pad_string(&ch.to_string(), w, left_align, false)
            }
            'p' => pad_string(&format!("0x{:x}", raw), w, left_align, false),
            _ => {
                format!("%{}", chars[i])
            }
        };
        if formatted.len() > MAX_FORMAT_BYTES.saturating_sub(out.len()) {
            return Err(bounds(address, formatted.len()).into());
        }
        out.push_str(&formatted);
        i += 1;
    }
    if out.len() > MAX_FORMAT_BYTES {
        return Err(bounds(address, out.len()).into());
    }
    Ok(out)
}

fn pad_string(s: &str, width: usize, left_align: bool, zero_pad: bool) -> String {
    if width == 0 || s.len() >= width {
        return s.to_string();
    }
    let pad_char = if zero_pad && !left_align { '0' } else { ' ' };
    let padding = width - s.len();
    if zero_pad && !left_align && s.starts_with(['-', '+', ' ']) {
        return format!("{}{}{}", &s[..1], "0".repeat(padding), &s[1..]);
    }
    if left_align {
        format!("{}{}", s, " ".repeat(padding))
    } else {
        format!(
            "{}{}",
            std::iter::repeat_n(pad_char, padding).collect::<String>(),
            s
        )
    }
}
