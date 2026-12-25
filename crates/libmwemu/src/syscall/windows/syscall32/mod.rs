use super::{ntapi, win32k};
use crate::api::abi::windows::{WindowsAbi, WindowsAbi::WinInterrupt};
use crate::api::dispatch::{ApiExit, ApiResult, Handler};
use crate::api::windows::common::process;
use crate::api::windows::policy;
use crate::context::context32::Context32;
use crate::emu::Emu;
use crate::exception::handlers::restore_context;
use crate::maps::mem64::Permission;
use crate::syscall::windows;
use crate::winapi::common::nt_api::NtApi;
use crate::windows::constants::errors::*;
use crate::windows::constants::exceptions::WOW64_CONTEXT_CONTROL;
use crate::windows::structures::Peb;

pub fn gateway(emu: &mut Emu) {
    dispatch_service(emu, emu.regs().get_eax(), WinInterrupt);
}

pub(crate) fn dispatch_service(emu: &mut Emu, number: u64, call: WindowsAbi) {
    // The WoW64 thunk may encode argument metadata above the low service word.
    const WOW64_USER_CONNECT: u64 = 0x2000;
    if call != WinInterrupt {
        if win32k::is_gui_service(number) {
            return win32k::gateway(emu, number, call);
        }
        // user32 invokes this WoW64 service directly, without an Nt export.
        if number == WOW64_USER_CONNECT && emu.maps.get_map_by_name("wow64_teb").is_some() {
            return windows::dispatch(emu, "user32", number, "Wow64UserConnect", |emu| {
                Handler::windows(call, 4, user_connect).invoke(emu)
            });
        }
    }
    // The INT 0x80 compatibility path has no established parameter layout.
    let name = if call == WinInterrupt {
        None
    } else {
        emu.syscall_name_by_real.get(&number).cloned()
    }
    .unwrap_or_else(|| format!("syscall 0x{number:x}"));
    windows::dispatch(emu, "ntdll", number, &name, |emu| {
        // The guest stub owns cleanup for this version-dependent prototype.
        if call != WinInterrupt && name == "NtInitializeNlsFiles" {
            return ntapi::nls::nt_initialize_nls_files(emu, call);
        }
        // This WoW64 call returns BOOLEAN, so NTSTATUS simulation does not apply.
        if call != WinInterrupt && name == "NtWow64IsProcessorFeaturePresent" {
            return Handler::windows(call, 1, process::processor_feature).invoke(emu);
        }
        if call != WinInterrupt
            && let Some(service) = NtApi::resolve(&name)
        {
            if ntapi::dispatch(service, emu, call) {
                return;
            }
            let handler: fn(&mut Emu, WindowsAbi) -> ApiResult = match service {
                NtApi::NtContinue => nt_continue,
                NtApi::NtWow64CsrClientConnectToServer => csr_connect,
                NtApi::NtWow64GetNativeSystemInformation => {
                    ntapi::system::native_system_information
                }
                _ if service.invoke(emu, call) => return,
                _ => return policy::unsupported_with_abi(emu, "ntdll", &name, emu.pc(), call),
            };
            service.layout(call).invoke(emu, handler);
            return;
        }
        policy::unsupported_with_abi(emu, "ntdll", &name, emu.pc(), call);
    });
}

fn nt_continue(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let context = call.arg(emu, 0)?;
    if context == 0
        || !emu.maps.can_access_range(
            context,
            Context32::INTEGER_CONTROL_SIZE as usize,
            Permission::READ,
        )
    {
        return Ok(ApiExit::Return(STATUS_ACCESS_VIOLATION));
    }
    let Some(parts) = emu.maps.read_dword(context + Context32::FLAGS_OFFSET) else {
        return Ok(ApiExit::Return(STATUS_ACCESS_VIOLATION));
    };
    if parts & WOW64_CONTEXT_CONTROL != WOW64_CONTEXT_CONTROL {
        return Ok(ApiExit::Return(STATUS_INVALID_PARAMETER));
    }
    if !restore_context(emu, context) {
        return Ok(ApiExit::Return(STATUS_ACCESS_VIOLATION));
    }
    Ok(ApiExit::ControlTransferred)
}

fn csr_connect(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    const BASE_SERVER: u64 = 1;
    const BASE_CONNECT_SIZE: u64 = 8;
    let [directory, server, data, size, server_process] = call.args(emu)?;
    if server != BASE_SERVER || size != BASE_CONNECT_SIZE {
        return Ok(ApiExit::Unsupported);
    }
    connect_server(emu, directory, data, size, server_process, false)
}

fn user_connect(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [directory, data, size, server_process] = call.args(emu)?;
    if size != win32k::USERCONNECT_SIZE {
        return Ok(ApiExit::Return(STATUS_INFO_LENGTH_MISMATCH));
    }
    connect_server(emu, directory, data, size, server_process, true)
}

fn connect_server(
    emu: &mut Emu,
    directory: u64,
    data: u64,
    size: u64,
    server_process: u64,
    user: bool,
) -> ApiResult {
    let Some(peb) = emu.maps.get_map_by_name("peb") else {
        return Ok(ApiExit::Return(STATUS_INVALID_PARAMETER));
    };
    let Some(session) = emu.maps.read_dword(peb.get_base() + Peb::SESSION_ID_OFFSET) else {
        return Ok(ApiExit::Return(STATUS_ACCESS_VIOLATION));
    };
    let expected = if session == 0 {
        r"\Windows".to_owned()
    } else {
        format!(r"\Sessions\{session}\Windows")
    };
    if !emu.maps.can_access_range(
        directory,
        (expected.len() + 1) * size_of::<u16>(),
        Permission::READ,
    ) || !emu
        .maps
        .can_access_range(data, size as usize, Permission::READ_WRITE)
    {
        return Ok(ApiExit::Return(STATUS_ACCESS_VIOLATION));
    }
    if !emu
        .maps
        .read_wide_string(directory)
        .eq_ignore_ascii_case(&expected)
    {
        return Ok(ApiExit::Return(STATUS_OBJECT_NAME_NOT_FOUND));
    }
    if server_process != 0 && !emu.maps.validate_write_range(server_process, 1) {
        return Ok(ApiExit::Return(STATUS_ACCESS_VIOLATION));
    }
    if user && let Err(status) = win32k::write_user_connect(emu, data) {
        return Ok(ApiExit::Return(status));
    }
    if server_process != 0 && !emu.maps.write_byte(server_process, 0) {
        return Ok(ApiExit::Return(STATUS_ACCESS_VIOLATION));
    }
    Ok(ApiExit::Return(STATUS_SUCCESS))
}
