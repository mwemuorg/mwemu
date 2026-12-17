use crate::api::abi::windows::{CallingConvention::Stdcall, WindowsAbi::WinApi};
use crate::emu::Emu;
use crate::winapi::common::strings;
use crate::winapi::policy::api_try;
use crate::windows::constants::errors::{ERROR_INVALID_PARAMETER, ERROR_NOACCESS};
use crate::windows::constants::system::*;

impl Emu {
    /// Queue a guest button ID for the next message box that offers it.
    /// Other dialogs keep their default button and leave the queue untouched.
    pub fn queue_message_box_response(&mut self, button: u64) {
        self.guest_windows
            .user
            .message_box_responses
            .push_back(button);
    }
}

fn message_box(emu: &mut Emu, api: &str, wide: bool, extended: bool) {
    let call = WinApi(Stdcall);
    let [hwnd, text, caption, style] = api_try!(emu, call.args(emu));
    let (language, arguments) = if extended {
        (api_try!(emu, call.arg_u16(emu, 4)), 5)
    } else {
        (0, 4)
    };
    let message = if text == 0 {
        Some(String::new())
    } else {
        strings::read_text_checked(emu, text, wide)
    };
    let title = if caption == 0 {
        Some("Error".to_string())
    } else {
        strings::read_text_checked(emu, caption, wide)
    };
    let style = style as u32;
    log_red!(
        emu,
        "user32!{api} hwnd={hwnd:#x} text={message:?} caption={title:?} style={style:#x} language={language}"
    );
    let buttons: &[u64] = match style & MB_TYPEMASK {
        MB_OK => &[IDOK],
        MB_OKCANCEL => &[IDOK, IDCANCEL],
        MB_ABORTRETRYIGNORE => &[IDABORT, IDRETRY, IDIGNORE],
        MB_YESNOCANCEL => &[IDYES, IDNO, IDCANCEL],
        MB_YESNO => &[IDYES, IDNO],
        MB_RETRYCANCEL => &[IDRETRY, IDCANCEL],
        MB_CANCELTRYCONTINUE => &[IDCANCEL, IDTRYAGAIN, IDCONTINUE],
        _ => &[],
    };
    let button = if title.is_none() || message.is_none() {
        emu.set_last_error(ERROR_NOACCESS);
        0
    } else if buttons.is_empty() {
        emu.set_last_error(ERROR_INVALID_PARAMETER);
        0
    } else {
        let responses = &mut emu.guest_windows.user.message_box_responses;
        if let Some(button) = responses.front().copied().filter(|id| buttons.contains(id)) {
            responses.pop_front();
            button
        } else {
            let default = (style & MB_DEFMASK) >> MB_DEFMASK.trailing_zeros();
            buttons.get(default as usize).copied().unwrap_or(buttons[0])
        }
    };
    call.set_return(emu, button);
    call.cleanup_args(emu, arguments);
}

pub fn MessageBoxA(emu: &mut Emu) {
    message_box(emu, "MessageBoxA", false, false);
}

pub fn MessageBoxW(emu: &mut Emu) {
    message_box(emu, "MessageBoxW", true, false);
}

pub fn MessageBoxExA(emu: &mut Emu) {
    message_box(emu, "MessageBoxExA", false, true);
}

pub fn MessageBoxExW(emu: &mut Emu) {
    message_box(emu, "MessageBoxExW", true, true);
}
