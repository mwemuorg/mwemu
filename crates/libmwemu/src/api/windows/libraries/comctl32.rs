use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::winapi::catalog::windows_exports;
use crate::winapi::common::memory::read_guest_bytes;
use crate::winapi::common::{resources, strings};
use crate::windows::constants::controls::*;
use crate::windows::constants::errors::{HRESULT_E_INVALID_ARG, S_OK};
use crate::windows::constants::system::{IDCANCEL, IDCLOSE, IDNO, IDOK, IDRETRY, IDYES};

const INITCOMMONCONTROLSEX_SIZE: u32 = 2 * size_of::<u32>() as u32;
const SUPPORTED_CLASSES: u32 = ICC_WIN95_CLASSES
    | ICC_DATE_CLASSES
    | ICC_USEREX_CLASSES
    | ICC_COOL_CLASSES
    | ICC_INTERNET_CLASSES
    | ICC_PAGESCROLLER_CLASS
    | ICC_NATIVEFNTCTL_CLASS
    | ICC_STANDARD_CLASSES
    | ICC_LINK_CLASS;

fn InitCommonControls(emu: &mut Emu, _call: WindowsAbi) -> ApiResult {
    // The bounded UI model makes its control classes available without registration.
    log_api!(emu);
    Ok(ApiExit::Void)
}

fn InitCommonControlsEx(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let input = call.arg(emu, 0)?;
    let size = emu.maps.read_dword(input);
    let flags = input
        .checked_add(size_of::<u32>() as u64)
        .and_then(|address| emu.maps.read_dword(address));
    let valid = size == Some(INITCOMMONCONTROLSEX_SIZE)
        && flags.is_some_and(|flags| flags & !SUPPORTED_CLASSES == 0);
    log_api!(emu, "input={input:#x} flags={flags:?} => {valid}");
    Ok(ApiExit::Return(valid as u64))
}

fn dialog_text(emu: &Emu, module: u64, value: u64) -> Option<String> {
    if value == 0 {
        return Some(String::new());
    }
    if let Ok(id) = u16::try_from(value) {
        let (at, len) = resources::string_entry(emu, module, id as u32).ok()?;
        let bytes = read_guest_bytes(emu, at, len as usize * size_of::<u16>())?;
        return Some(strings::decode_wide(&bytes));
    }
    strings::read_text_checked(emu, value, true)
}

fn TaskDialog(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    const BUTTONS: [(u32, u64); 6] = [
        (TDCBF_OK_BUTTON, IDOK),
        (TDCBF_YES_BUTTON, IDYES),
        (TDCBF_NO_BUTTON, IDNO),
        (TDCBF_CANCEL_BUTTON, IDCANCEL),
        (TDCBF_RETRY_BUTTON, IDRETRY),
        (TDCBF_CLOSE_BUTTON, IDCLOSE),
    ];
    let [
        owner,
        module,
        title,
        instruction,
        content,
        flags,
        icon,
        output,
    ] = call.args(emu)?;
    let flags = flags as u32;
    let title = dialog_text(emu, module, title);
    let instruction = dialog_text(emu, module, instruction);
    let content = dialog_text(emu, module, content);
    log_api!(
        emu,
        "owner={owner:#x} module={module:#x} title={title:?} instruction={instruction:?} content={content:?} buttons={flags:#x} icon={icon:#x} output={output:#x}"
    );
    if output != 0
        && !emu
            .maps
            .validate_write_range(output, size_of::<i32>() as u64)
    {
        return Ok(ApiExit::Return(HRESULT_E_INVALID_ARG));
    }
    let mut remaining = flags;
    let mut buttons = [IDOK; BUTTONS.len()];
    let mut count = 0;
    for (flag, id) in BUTTONS {
        if flags & flag != 0 {
            buttons[count] = id;
            count += 1;
            remaining &= !flag;
        }
    }
    if remaining != 0 {
        return Ok(ApiExit::Unsupported);
    }
    let valid = title.is_some() && instruction.is_some() && content.is_some();
    let button = if valid {
        emu.dialog_response(&buttons[..count.max(1)], buttons[0])
    } else {
        0
    };
    if (output != 0 && !emu.maps.write_dword(output, button as u32)) || !valid {
        return Ok(ApiExit::Return(HRESULT_E_INVALID_ARG));
    }
    Ok(ApiExit::Return(S_OK))
}

windows_exports! {
    ComCtl32, EXPORTS, {
        InitCommonControlsEx => InitCommonControlsEx(),
        InitCommonControls => InitCommonControls(),
        TaskDialog => TaskDialog(),
    }
}
