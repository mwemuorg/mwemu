use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::maps::mem64::Permission;

pub(crate) fn probe(
    emu: &mut Emu,
    call: WindowsAbi,
    permission: Permission,
    code: bool,
) -> ApiResult {
    let address = call.arg(emu, 0)?;
    let length = if code { 1 } else { call.arg(emu, 1)? };
    let ok = usize::try_from(length)
        .is_ok_and(|size| emu.maps.can_access_range(address, size, permission));
    log_api!(
        emu,
        "pointer probe address=0x{:x} size={} permission={:?}",
        address,
        length,
        permission
    );
    Ok(ApiExit::Return(u64::from(!ok)))
}
