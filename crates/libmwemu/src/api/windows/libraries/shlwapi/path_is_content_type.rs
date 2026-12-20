use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::winapi::common::strings;
use crate::winapi::registry_store::{self, HKEY_CLASSES_ROOT, REG_SZ};

pub(crate) fn invoke(emu: &mut Emu, call: WindowsAbi, wide: bool) -> ApiResult {
    let path = strings::read_text(emu, call.arg(emu, 0)?, wide);
    let expected = strings::read_text(emu, call.arg(emu, 1)?, wide);
    log_api!(emu, "path={path:?} content_type={expected:?}");
    let matched = path
        .rsplit_once('.')
        .filter(|(_, extension)| !extension.contains(['\\', '/']))
        .and_then(|(_, extension)| {
            let root = registry_store::predefined_path(HKEY_CLASSES_ROOT)?;
            emu.registry.get_value(
                &registry_store::join(root, &format!(".{extension}")),
                "Content Type",
            )
        })
        .filter(|value| value.kind == REG_SZ)
        .is_some_and(|value| {
            #[allow(unknown_lints, clippy::chunks_exact_to_as_chunks)]
            let words: Vec<u16> = value
                .data
                .chunks_exact(size_of::<u16>())
                .map(|b| u16::from_le_bytes([b[0], b[1]]))
                .take_while(|c| *c != 0)
                .collect();
            String::from_utf16_lossy(&words).eq_ignore_ascii_case(&expected)
        });
    Ok(ApiExit::Return(matched as u64))
}
