use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::winapi::common::strings;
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

pub(crate) fn message_box(
    emu: &mut Emu,
    call: WindowsAbi,
    api: &str,
    wide: bool,
    extended: bool,
) -> ApiResult {
    let [hwnd, text, caption, style] = call.args(emu)?;
    let language = if extended { call.arg_u16(emu, 4)? } else { 0 };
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
    log_api!(
        emu,
        "hwnd={hwnd:#x} text={message:?} caption={title:?} style={style:#x} language={language}"
    );
    if emu.cfg.emulate_winapi
        && let (Some(title), Some(message)) = (&title, &message)
    {
        println!("{api}: [{title}] {message}");
    }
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
    Ok(ApiExit::Return(button))
}
