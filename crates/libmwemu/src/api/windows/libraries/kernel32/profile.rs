use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::winapi::catalog::windows_exports;
use crate::winapi::common::file_names::absolute_path;
use crate::winapi::environment_store::Encoding;
use crate::winapi::profile_store::WIN_INI;
use crate::windows::constants::errors::*;
use crate::windows::constants::system::WINDOWS_DIRECTORY;

#[derive(Clone, Copy)]
enum ProfileOperation {
    Write,
    ReadInteger,
    ReadString,
}

impl ProfileOperation {
    fn file_index(self) -> usize {
        match self {
            Self::Write | Self::ReadInteger => 3,
            Self::ReadString => 5,
        }
    }
}

fn profile_operation(
    emu: &mut Emu,
    call: WindowsAbi,
    codec: Encoding,
    private: bool,
    operation: ProfileOperation,
) -> ApiResult {
    let string_output = matches!(operation, ProfileOperation::ReadString);

    let section = call.arg(emu, 0)?;
    let key = call.arg(emu, 1)?;
    let value = call.arg(emu, 2)?;

    let output = if string_output { call.arg(emu, 3)? } else { 0 };
    let capacity = if string_output {
        call.arg_u32(emu, 4)? as usize
    } else {
        0
    };

    let file = if private {
        call.arg(emu, operation.file_index())?
    } else {
        0
    };
    let result = (|| {
        let section = optional_string(emu, codec, section)?;
        let key = optional_string(emu, codec, key)?;
        let path = if file == 0 {
            WIN_INI.encode_utf16().collect()
        } else {
            codec.read(emu, file)?
        };
        let file = String::from_utf16(&absolute_path(WINDOWS_DIRECTORY, path)?)
            .map_err(|_| ERROR_INVALID_PARAMETER)?;
        log_api!(emu, "file={file:?} section={section:?} key={key:?}");
        if matches!(operation, ProfileOperation::Write) {
            let value = optional_string(emu, codec, value)?;
            if let Some(section) = section {
                emu.profiles
                    .write(&file, &section, key.as_deref(), value.as_deref());
                return Ok(1);
            }
            return Ok(0); // A cache flush returns zero.
        }
        let entry = section
            .as_ref()
            .zip(key.as_ref())
            .and_then(|(s, k)| emu.profiles.read(&file, s, k));
        if matches!(operation, ProfileOperation::ReadInteger) {
            return Ok(u64::from(entry.map_or(value as u32, profile_integer)));
        }
        if capacity == 0 {
            return Ok(0);
        }
        if section.is_none() || key.is_none() {
            let names = emu.profiles.names(&file, section.as_deref());
            let mut units = Vec::new();
            for name in names {
                units.extend(name.encode_utf16());
                units.push(0);
            }
            return copy_profile(emu, codec, output, capacity, &units, true);
        }
        let text = match entry {
            Some(s) => {
                let bytes = s.as_bytes();
                if bytes.len() >= 2
                    && matches!(bytes[0], b'\'' | b'"')
                    && bytes.first() == bytes.last()
                {
                    s[1..s.len() - 1].to_owned()
                } else {
                    s.to_owned()
                }
            }
            None => optional_string(emu, codec, value)?
                .unwrap_or_default()
                .trim_end_matches(' ')
                .to_owned(),
        };
        copy_profile(
            emu,
            codec,
            output,
            capacity,
            &text.encode_utf16().collect::<Vec<_>>(),
            false,
        )
    })();
    let result = result.unwrap_or_else(|err| {
        emu.set_last_error(err);
        0
    });
    Ok(ApiExit::Return(result))
}

fn optional_string(emu: &Emu, codec: Encoding, ptr: u64) -> Result<Option<String>, u64> {
    if ptr == 0 {
        return Ok(None);
    }
    String::from_utf16(&codec.read(emu, ptr)?)
        .map(Some)
        .map_err(|_| ERROR_INVALID_PARAMETER)
}

fn copy_profile(
    emu: &mut Emu,
    codec: Encoding,
    output: u64,
    capacity: usize,
    units: &[u16],
    list: bool,
) -> Result<u64, u64> {
    let width = codec.width();
    let mut bytes = codec.encode(units);
    let count = bytes.len() / width;
    let truncated_list = list && count >= capacity;
    let copied = if truncated_list {
        capacity.saturating_sub(2)
    } else {
        count.min(capacity - 1)
    };
    let terminators = if truncated_list || (list && count == 0) {
        2.min(capacity)
    } else {
        1
    };
    bytes.truncate(copied * width);
    bytes.resize((copied + terminators) * width, 0);
    if output == 0
        || !emu.maps.validate_write_range(output, bytes.len() as u64)
        || !emu.maps.write_bytes(output, &bytes)
    {
        return Err(ERROR_NOACCESS);
    }
    Ok(copied as u64)
}

fn profile_integer(text: &str) -> u32 {
    let value = text.trim_start();
    let negative = value.starts_with('-');
    let value = value.trim_start_matches(['+', '-']);
    let (base, digits) = value
        .strip_prefix("0x")
        .or_else(|| value.strip_prefix("0X"))
        .map_or((10, value), |rest| (16, rest));
    let parsed = digits
        .chars()
        .map_while(|ch| ch.to_digit(base))
        .fold(0u32, |n, digit| n.wrapping_mul(base).wrapping_add(digit));
    if negative {
        parsed.wrapping_neg()
    } else {
        parsed
    }
}

windows_exports! {
    Kernel32, SYSTEM, {
        GetPrivateProfileIntA => profile_operation(Encoding::Ansi, true, ProfileOperation::ReadInteger),
        GetPrivateProfileIntW => profile_operation(Encoding::Wide, true, ProfileOperation::ReadInteger),
        GetPrivateProfileStringA => profile_operation(Encoding::Ansi, true, ProfileOperation::ReadString),
        GetPrivateProfileStringW => profile_operation(Encoding::Wide, true, ProfileOperation::ReadString),
        GetProfileIntA => profile_operation(Encoding::Ansi, false, ProfileOperation::ReadInteger),
        GetProfileIntW => profile_operation(Encoding::Wide, false, ProfileOperation::ReadInteger),
        GetProfileStringA => profile_operation(Encoding::Ansi, false, ProfileOperation::ReadString),
        GetProfileStringW => profile_operation(Encoding::Wide, false, ProfileOperation::ReadString),
        WritePrivateProfileStringA => profile_operation(Encoding::Ansi, true, ProfileOperation::Write),
        WritePrivateProfileStringW => profile_operation(Encoding::Wide, true, ProfileOperation::Write),
        WriteProfileStringA => profile_operation(Encoding::Ansi, false, ProfileOperation::Write),
        WriteProfileStringW => profile_operation(Encoding::Wide, false, ProfileOperation::Write),
    }
}
