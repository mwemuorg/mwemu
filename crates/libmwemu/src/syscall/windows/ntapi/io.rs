use super::ksec;
use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch_api;
use crate::api::windows::common::{files, handles, memory as memory_api};
use crate::api::windows::policy::{self, api_try};
use crate::emu::Emu;
use crate::emu::object_handle::NativeObject;
use crate::syscall::windows::syscall64::{memory, next_handle};
use crate::winapi::common::nt_api::NtApi;
use crate::windows::constants::errors::*;
use crate::windows::constants::files::*;
use crate::windows::constants::process::{OBJ_CASE_INSENSITIVE, OBJ_INHERIT, OBJ_OPENIF};
use crate::windows::constants::system::SYSTEM_DIRECTORY;

const KSEC_DEVICE: &str = r"\Device\KsecDD";
const CNG_DEVICE: &str = r"\Device\CNG";

// The guest loader validates KnownDlls against the system directory. A matching
// basename in any other directory must still go through the guest file system.
fn system_dll(emu: &Emu, root: u64, name: &str) -> Option<String> {
    if root != 0 {
        return None;
    }
    let path = name.strip_prefix(r"\??\").unwrap_or(name);
    let (parent, leaf) = path.rsplit_once(['\\', '/'])?;
    let system = emu.cfg.system_directory.trim_end_matches(['\\', '/']);
    if ![system, SYSTEM_DIRECTORY, r"\SystemRoot\System32"]
        .iter()
        .any(|dir| parent.eq_ignore_ascii_case(dir))
    {
        return None;
    }
    let leaf = leaf.to_ascii_lowercase();
    (leaf.ends_with(".dll") && !leaf.contains(':')).then_some(leaf)
}

pub(super) fn query_attributes(emu: &mut Emu, call: WindowsAbi) {
    let [attributes, out] = api_try!(emu, call.args(emu));
    let (root, name) = match memory::file_attributes(emu, attributes) {
        Ok(value) => value,
        Err(status) => return call.set_return(emu, status),
    };
    if system_dll(emu, root, &name).is_none() {
        return dispatch_api!(emu, NtApi::NtQueryAttributesFile.layout(call) => files::native_query_attributes());
    }
    // Real and virtual system DLLs expose the same stable FILE_BASIC_INFORMATION.
    const CACHED_TIME: u64 = 0x01DA_0000_0000_0000;
    const TIMESTAMPS: usize = 4;
    const WORD: usize = size_of::<u64>();
    let mut info = [0; (TIMESTAMPS + 1) * WORD];
    for field in info[..TIMESTAMPS * WORD].chunks_exact_mut(WORD) {
        field.copy_from_slice(&CACHED_TIME.to_le_bytes());
    }
    info[TIMESTAMPS * WORD..].copy_from_slice(&(FILE_ATTRIBUTE_NORMAL as u64).to_le_bytes());
    let status = if emu.maps.validate_write_range(out, info.len() as u64)
        && emu.maps.write_bytes(out, &info)
    {
        STATUS_SUCCESS
    } else {
        STATUS_ACCESS_VIOLATION
    };
    call.set_return(emu, status);
}

pub(super) fn open_file(emu: &mut Emu, call: WindowsAbi, open: bool) {
    let slot = memory_api::pointer_size(emu);
    let [out, access, attributes, iosb] = api_try!(emu, call.args(emu));
    let (root, name) = match memory::file_attributes(emu, attributes) {
        Ok(value) => value,
        Err(status) => return call.set_return(emu, status),
    };
    let api = if open {
        NtApi::NtOpenFile
    } else {
        NtApi::NtCreateFile
    };
    let security_device = [KSEC_DEVICE, CNG_DEVICE]
        .into_iter()
        .find(|device| root == 0 && name.eq_ignore_ascii_case(device));
    let console = emu.handle_management.is_console_device(root)
        || (root == 0
            && name
                .trim_start_matches('\\')
                .split('\\')
                .take(2)
                .map(str::to_ascii_lowercase)
                .eq(["device", "condrv"]));
    let dll = system_dll(emu, root, &name);
    if !console && security_device.is_none() && dll.is_none() {
        if root == 0
            && name.starts_with(r"\Device\")
            && !name.starts_with(SYSTEM_VOLUME_DEVICE)
            && !name.eq_ignore_ascii_case(r"\Device\Null")
        {
            return call.set_return(emu, STATUS_OBJECT_NAME_NOT_FOUND);
        }
        return dispatch_api!(emu, api.layout(call) => files::open_native_file(open));
    }
    if !emu.maps.validate_write_range(out, slot) || !emu.maps.validate_write_range(iosb, 2 * slot) {
        return call.set_return(emu, STATUS_ACCESS_VIOLATION);
    }
    let handle = if let Some(dll) = dll {
        if emu.ensure_maps_dll(&dll).is_none() {
            emu.virtual_system32_dlls.insert(dll.clone());
        }
        let handle = next_handle();
        emu.file_handles.insert(handle, dll);
        handle
    } else {
        let Some(flags) = attributes
            .checked_add(3 * slot)
            .and_then(|at| emu.maps.read_dword(at))
        else {
            return call.set_return(emu, STATUS_ACCESS_VIOLATION);
        };
        if security_device.is_some_and(|device| name != device) && flags & OBJ_CASE_INSENSITIVE == 0
        {
            return call.set_return(emu, STATUS_OBJECT_NAME_NOT_FOUND);
        }
        if flags & !(OBJ_INHERIT | OBJ_CASE_INSENSITIVE | OBJ_OPENIF) != 0 {
            return policy::unsupported_with_abi(emu, "ntdll", api.name(), emu.pc(), call);
        }
        let access = access as u32;
        let attributes = flags & OBJ_INHERIT;
        let device = match security_device {
            Some(KSEC_DEVICE) => NativeObject::KsecDevice { access, attributes },
            Some(_) => NativeObject::CngDevice { access, attributes },
            None => NativeObject::ConsoleDevice { access, attributes },
        };
        emu.handle_management.insert_native_object(device)
    };
    log_orange!(emu, "{} name={name:?} handle={handle:#x}", api.name());
    if !memory_api::write_pointer(emu, out, handle)
        || !memory_api::write_pointer(emu, iosb, STATUS_SUCCESS)
        || !memory_api::write_pointer(emu, iosb + slot, FILE_OPENED)
    {
        handles::close_object(emu, handle);
        return call.set_return(emu, STATUS_ACCESS_VIOLATION);
    }
    call.set_return(emu, STATUS_SUCCESS);
}

pub(super) fn device_io_control_file(emu: &mut Emu, call: WindowsAbi) {
    const IOCTL_KSEC_RNG: u32 = 0x0039_0008;
    const IOCTL_KSEC_CONFIG: u32 = 0x0039_0400;
    let [
        handle,
        event,
        apc,
        context,
        io_status,
        code,
        input,
        size,
        output,
        length,
    ] = api_try!(emu, call.args(emu));
    let code = code as u32;
    let length = length as u32;
    log_orange!(
        emu,
        "NtDeviceIoControlFile handle={handle:#x} code={code:#x} output={output:#x} length={length}"
    );

    let device = emu.handle_management.native_object(handle);
    if matches!(
        device,
        Some(NativeObject::KsecDevice { .. } | NativeObject::CngDevice { .. })
    ) {
        if event != 0 || apc != 0 || context != 0 {
            return call.set_return(emu, STATUS_NOT_IMPLEMENTED);
        }
        let status = match (code, device) {
            (IOCTL_KSEC_CONFIG, Some(NativeObject::KsecDevice { .. })) => {
                ksec::configure(emu, input, size as u32, output, length, io_status)
            }
            (IOCTL_KSEC_RNG, _) if size as u32 == 0 => ksec::random(emu, output, length, io_status),
            _ => STATUS_NOT_IMPLEMENTED,
        };
        return call.set_return(emu, status);
    }

    // ConDrv startup only needs a successful completion with no output bytes.
    let status = if !emu.handle_management.is_console_device(handle) {
        STATUS_NOT_IMPLEMENTED
    } else if io_status != 0
        && !emu.maps.write_bytes(
            io_status,
            &[0; 2 * size_of::<u64>()][..2 * memory_api::pointer_size(emu) as usize],
        )
    {
        STATUS_ACCESS_VIOLATION
    } else {
        STATUS_SUCCESS
    };
    call.set_return(emu, status);
}
