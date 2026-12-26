//! Parent-side Windows process creation. Image lookup stays in the guest filesystem.

use std::io::ErrorKind;

use goblin::pe::characteristic::{IMAGE_FILE_DLL, IMAGE_FILE_EXECUTABLE_IMAGE};
use goblin::pe::header::Header;

use super::{attributes, current_process_id};
use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::emu::object_handle::ChildProcess;
use crate::winapi::common::crt_arguments::MAX_COMMAND_LINE_UNITS;
use crate::winapi::common::memory::{pointer_size, read_guest_bytes, read_pointer, write_pointer};
use crate::winapi::common::{file_names, files, guest_files};
use crate::winapi::environment_store::{self, Encoding, Environment};
use crate::windows::constants::errors::*;
use crate::windows::constants::files::MAX_PATH;
use crate::windows::constants::process::*;
use crate::windows::constants::shell::SE_ERR_NOASSOC;
use crate::windows::time::guest_file_time;

const STARTUPINFO32_SIZE: usize = 68;
const STARTUPINFO64_SIZE: usize = 104;
const STARTUPINFO32_FLAGS: u64 = 44;
const STARTUPINFO64_FLAGS: u64 = 60;
// Queued images occupy host memory before the child maps them into its address space.
const MAX_PENDING_IMAGE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_CHILDREN: u32 = 256;
const FIRST_CHILD_ID: u32 = 0x10000;

pub(super) fn startup_size(emu: &Emu) -> usize {
    if emu.cfg.arch.is_64bits() {
        STARTUPINFO64_SIZE
    } else {
        STARTUPINFO32_SIZE
    }
}

fn executable(emu: &Emu, name: &str) -> Result<(String, Vec<u8>), u64> {
    let path = file_names::absolute_text(emu, name)?;
    let remaining =
        MAX_PENDING_IMAGE_BYTES.saturating_sub(emu.handle_management.pending_image_bytes());
    let bytes = guest_files::read_mapped_image(emu, &path, remaining).map_err(|error| {
        if error.kind() == ErrorKind::FileTooLarge {
            ERROR_NOT_ENOUGH_MEMORY
        } else {
            files::io_error(&error, ERROR_ACCESS_DENIED)
        }
    })?;
    let header = Header::parse(&bytes).map_err(|_| ERROR_BAD_EXE_FORMAT)?;
    let optional = header.optional_header.ok_or(ERROR_BAD_EXE_FORMAT)?;
    if header.coff_header.characteristics & (IMAGE_FILE_EXECUTABLE_IMAGE | IMAGE_FILE_DLL)
        != IMAGE_FILE_EXECUTABLE_IMAGE
        || header.coff_header.number_of_sections == 0
        || optional.windows_fields.size_of_headers as usize > bytes.len()
    {
        return Err(ERROR_BAD_EXE_FORMAT);
    }
    Ok((path, bytes))
}

fn command_image(emu: &Emu, command: &str) -> Result<(String, Vec<u8>), u64> {
    let command = command.trim_start();
    if let Some(quoted) = command.strip_prefix('"') {
        let name = quoted.split_once('"').map_or(quoted, |(name, _)| name);
        return executable(emu, name);
    }
    // With no explicit application name, Windows tries successively longer prefixes.
    for (end, _) in command
        .match_indices([' ', '\t'])
        .chain([(command.len(), "")])
    {
        let name = &command[..end];
        if name.encode_utf16().count() > MAX_PATH {
            break;
        }
        let result = if name.contains(['\\', '/', '.']) {
            executable(emu, name)
        } else {
            executable(emu, &format!("{name}.exe"))
        };
        match result {
            Err(ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND) => continue,
            other => return other,
        }
    }
    Err(ERROR_FILE_NOT_FOUND)
}

fn prepare(
    emu: &Emu,
    wide: bool,
    app: u64,
    cmd: u64,
    cwd: u64,
    environment: u64,
    flags: u32,
) -> Result<ChildProcess, u64> {
    let mut command_line = if cmd == 0 {
        String::new()
    } else {
        file_names::read_path(emu, cmd, wide)?
    };
    if command_line.encode_utf16().count() >= MAX_COMMAND_LINE_UNITS {
        return Err(ERROR_INVALID_PARAMETER);
    }
    let (image, bytes) = if app != 0 {
        let name = file_names::read_path(emu, app, wide)?;
        if command_line.is_empty() {
            command_line.clone_from(&name);
        }
        executable(emu, &name)?
    } else if command_line.is_empty() {
        return Err(ERROR_INVALID_PARAMETER);
    } else {
        command_image(emu, &command_line)?
    };
    let cwd = (cwd != 0)
        .then(|| file_names::read_path(emu, cwd, wide))
        .transpose()?;
    let directory = working_directory(emu, cwd.as_deref())?;
    let environment = if environment == 0 {
        emu.environment
            .clone()
            .unwrap_or_else(|| Environment::from_config(&emu.cfg))
    } else {
        let encoding = Encoding::from_wide(flags & CREATE_UNICODE_ENVIRONMENT != 0);
        Environment::read_block(emu, environment, encoding)?
    };
    build_child(emu, image, bytes, command_line, directory, environment)
}

fn working_directory(emu: &Emu, cwd: Option<&str>) -> Result<String, u64> {
    let Some(cwd) = cwd else {
        return Ok(emu.cfg.cwd_path.clone());
    };
    let path = file_names::absolute_text(emu, cwd)?;
    if !emu.guest_file_metadata(&path).is_ok_and(|m| m.is_dir()) {
        return Err(ERROR_DIRECTORY);
    }
    Ok(path)
}

// Shell and managed callers already have strings without a STARTUPINFO structure.
pub(crate) fn prepare_child(
    emu: &Emu,
    name: &str,
    command_line: String,
    cwd: Option<&str>,
) -> Result<ChildProcess, u64> {
    if command_line.encode_utf16().count() >= MAX_COMMAND_LINE_UNITS {
        return Err(ERROR_INVALID_PARAMETER);
    }
    let (image, bytes) = executable(emu, name)?;
    let directory = working_directory(emu, cwd)?;
    let environment = emu
        .environment
        .clone()
        .unwrap_or_else(|| Environment::from_config(&emu.cfg));
    build_child(emu, image, bytes, command_line, directory, environment)
}

fn build_child(
    emu: &Emu,
    image: String,
    bytes: Vec<u8>,
    command_line: String,
    directory: String,
    environment: Environment,
) -> Result<ChildProcess, u64> {
    let parent = current_process_id(emu);
    let depth = emu
        .windows_child
        .as_ref()
        .map_or(1, |child| child.depth + 1);
    let first_pid = FIRST_CHILD_ID + (depth as u32 - 1) * 2 * MAX_CHILDREN;
    let pid = (0..MAX_CHILDREN)
        .map(|n| first_pid + 2 * n)
        .find(|&pid| {
            emu.handle_management.child(pid).is_none()
                && ![pid as u64, pid as u64 + 1]
                    .iter()
                    .any(|id| *id == parent || emu.threads.iter().any(|thread| thread.id == *id))
        })
        .ok_or(ERROR_NOT_ENOUGH_MEMORY)?;
    Ok(ChildProcess {
        pid,
        tid: pid + 1,
        image,
        pending_image: Some(bytes),
        suspend_count: 0,
        new_process_group: false,
        ignore_ctrl_c: emu.console_state.ignore_ctrl_c,
        depth,
        command_line,
        directory,
        environment,
        standard_handles: None,
        inherited: Default::default(),
        created_at: guest_file_time(emu),
        exited_at: 0,
        user_ticks: 0,
        exit_code: None,
    })
}

fn inherit_handles(
    emu: &Emu,
    child: &mut ChildProcess,
    startup: u64,
    inherit: bool,
    options: u32,
    selected: Option<&[u64]>,
) -> bool {
    if inherit {
        let Some(handles) = emu.handle_management.inherited_handles(selected) else {
            return false;
        };
        child.inherited = handles;
    }
    if options & STARTF_USESTDHANDLES != 0 {
        let mut streams = [0; 3];
        let width = pointer_size(emu);
        let first = startup + startup_size(emu) as u64 - streams.len() as u64 * width;
        for (index, slot) in streams.iter_mut().enumerate() {
            let Some(handle) = read_pointer(emu, first + index as u64 * width) else {
                return false;
            };
            if handle != 0 && !child.inherited.contains_key(&handle) {
                return false;
            }
            *slot = handle;
        }
        child.standard_handles = Some(streams);
    }
    true
}

pub(super) fn create(emu: &mut Emu, call: WindowsAbi, wide: bool) -> ApiResult {
    let [
        app,
        cmd,
        process_security,
        thread_security,
        inherit,
        flags,
        environment,
        cwd,
        startup,
        info,
    ] = call.args(emu)?;
    let fail = |emu: &mut Emu, error| {
        emu.set_last_error(error);
        Ok(ApiExit::Return(0))
    };
    if process_security != 0
        || thread_security != 0
        || flags as u32
            & !(NORMAL_PRIORITY_CLASS
                | CREATE_SUSPENDED as u32
                | CREATE_NEW_PROCESS_GROUP
                | CREATE_DEFAULT_ERROR_MODE
                | CREATE_UNICODE_ENVIRONMENT
                | EXTENDED_STARTUPINFO_PRESENT)
            != 0
    {
        return Ok(ApiExit::Unsupported);
    }
    let width = pointer_size(emu);
    let size = startup_size(emu);
    let id_bytes = size_of::<u32>() as u64;
    if startup == 0
        || read_guest_bytes(emu, startup, size).is_none()
        || info == 0
        || !emu
            .maps
            .validate_write_range(info, 2 * width + 2 * id_bytes)
    {
        return fail(emu, ERROR_NOACCESS);
    }
    let selected = if flags as u32 & EXTENDED_STARTUPINFO_PRESENT != 0 {
        if emu.maps.read_dword(startup) != Some(size as u32 + width as u32) {
            return fail(emu, ERROR_INVALID_PARAMETER);
        }
        let Some(list) = read_pointer(emu, startup + size as u64) else {
            return fail(emu, ERROR_NOACCESS);
        };
        match attributes::handles(emu, list) {
            Ok(selection) => selection,
            Err(ERROR_NOT_SUPPORTED) => return Ok(ApiExit::Unsupported),
            Err(error) => return fail(emu, error),
        }
    } else {
        None
    };
    if let Some(handles) = &selected {
        if inherit as u32 == 0 {
            return fail(emu, ERROR_INVALID_PARAMETER);
        }
        if handles.iter().any(|&handle| {
            emu.handle_management
                .handle_attributes(handle)
                .is_none_or(|attributes| attributes & OBJ_INHERIT == 0)
        }) {
            return fail(emu, ERROR_INVALID_HANDLE);
        }
    }
    // Ordinary STARTUPINFO consumers read the fixed layout even if cb is zero.
    let offset = if emu.cfg.arch.is_64bits() {
        STARTUPINFO64_FLAGS
    } else {
        STARTUPINFO32_FLAGS
    };
    let Some(options) = emu.maps.read_dword(startup + offset) else {
        return fail(emu, ERROR_NOACCESS);
    };
    if options & !(STARTF_USESHOWWINDOW | STARTF_USESTDHANDLES) != 0 {
        return Ok(ApiExit::Unsupported);
    }
    let mut child = match prepare(emu, wide, app, cmd, cwd, environment, flags as u32) {
        Ok(child) => child,
        Err(error) => return fail(emu, error),
    };
    child.suspend_count = u32::from(flags & CREATE_SUSPENDED != 0);
    child.new_process_group = flags as u32 & CREATE_NEW_PROCESS_GROUP != 0;
    child.ignore_ctrl_c |= child.new_process_group;
    if !inherit_handles(
        emu,
        &mut child,
        startup,
        inherit as u32 != 0,
        options,
        selected.as_deref(),
    ) {
        return Ok(ApiExit::Unsupported);
    }
    let process = emu
        .handle_management
        .insert_process_handle(child.pid, PROCESS_ALL_ACCESS, 0) as u64;
    let thread = emu
        .handle_management
        .insert_thread_handle(child.tid as u64, THREAD_ALL_ACCESS, 0) as u64;
    let ids = info + 2 * width;
    if !write_pointer(emu, info, process)
        || !write_pointer(emu, info + width, thread)
        || !emu.maps.write_dword(ids, child.pid)
        || !emu.maps.write_dword(ids + id_bytes, child.tid)
    {
        emu.handle_management.close_handle(process);
        emu.handle_management.close_handle(thread);
        return fail(emu, ERROR_NOACCESS);
    }
    log_api!(
        emu,
        "image={:?} pid={} tid={} process={process:#x} thread={thread:#x}",
        child.image,
        child.pid,
        child.tid
    );
    emu.handle_management.register_child(child);
    Ok(ApiExit::Return(1))
}

pub(crate) fn shell_open(emu: &mut Emu, call: WindowsAbi, wide: bool) -> ApiResult {
    let [window, verb, file, parameters, directory, show] = call.args(emu)?;
    let Ok(target) = file_names::read_path(emu, file, wide) else {
        return Ok(ApiExit::bad_address(emu));
    };
    log_api!(
        emu,
        "window={window:#x} verb={verb:#x} target={target:?} parameters={parameters:#x} directory={directory:#x} show={show}"
    );
    if verb != 0 {
        let Ok(action) = file_names::read_path(emu, verb, wide) else {
            return Ok(ApiExit::bad_address(emu));
        };
        if !action.is_empty() && !action.eq_ignore_ascii_case("open") {
            return Ok(ApiExit::Unsupported);
        }
    }
    // The guest has no default browser. Never consult the host's URL associations.
    if target.split_once("://").is_some_and(|(scheme, rest)| {
        !rest.is_empty()
            && (scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
    }) {
        emu.set_last_error(ERROR_NO_ASSOCIATION);
        return Ok(ApiExit::Return(SE_ERR_NOASSOC));
    }
    Ok(ApiExit::Unsupported)
}

pub(crate) fn shell_execute(emu: &mut Emu, call: WindowsAbi, wide: bool) -> ApiResult {
    const SHELL_EXECUTE_INFO32_SIZE: u32 = 60;
    const SHELL_EXECUTE_INFO64_SIZE: u32 = 112;
    const FLAGS_OFFSET: u64 = 4;
    const FIRST_HANDLE: u64 = 8;
    const SUCCESS_INSTANCE: u64 = 33;

    let info = call.arg(emu, 0)?;
    let width = pointer_size(emu);
    let size = if width == 8 {
        SHELL_EXECUTE_INFO64_SIZE
    } else {
        SHELL_EXECUTE_INFO32_SIZE
    };
    log_api!(emu, "execute_info={info:#x}");
    let fail = |emu: &mut Emu, error| {
        emu.set_last_error(error);
        Ok(ApiExit::Return(0))
    };
    if info == 0 || emu.maps.read_dword(info) != Some(size) {
        return fail(emu, ERROR_INVALID_PARAMETER);
    }
    if !emu.maps.validate_write_range(info, size as u64) {
        return fail(emu, ERROR_NOACCESS);
    }
    let Some(flags) = emu.maps.read_dword(info + FLAGS_OFFSET) else {
        return fail(emu, ERROR_NOACCESS);
    };
    // Only the waitable path has a place to schedule guest execution.
    if flags & SEE_MASK_NOCLOSEPROCESS == 0
        || flags
            & !(SEE_MASK_NOCLOSEPROCESS
                | SEE_MASK_FLAG_NO_UI
                | SEE_MASK_CONNECTNETDRV
                | SEE_MASK_NOASYNC
                | SEE_MASK_DOENVSUBST)
            != 0
    {
        return Ok(ApiExit::Unsupported);
    }
    // SHELLEXECUTEINFO begins with cbSize and fMask, followed by pointer-sized slots.
    const VERB: u64 = 1;
    const FILE: u64 = 2;
    const PARAMETERS: u64 = 3;
    const DIRECTORY: u64 = 4;
    const INSTANCE: u64 = 6;
    let field = |index: u64| info + FIRST_HANDLE + index * width;
    let read = |index| -> Result<String, u64> {
        match read_pointer(emu, field(index)) {
            Some(0) => Ok(String::new()),
            Some(pointer) => file_names::read_path(emu, pointer, wide),
            None => Err(ERROR_NOACCESS),
        }
    };
    let (verb, name, parameters, directory) = match (|| {
        Ok((
            read(VERB)?,
            read(FILE)?,
            read(PARAMETERS)?,
            read(DIRECTORY)?,
        ))
    })() {
        Ok(fields) => fields,
        Err(error) => return fail(emu, error),
    };
    let (name, directory) = if flags & SEE_MASK_DOENVSUBST != 0 {
        let environment = environment_store::process(emu);
        let expand = |text: &str| {
            let path = text.encode_utf16().collect::<Vec<_>>();
            let expanded = environment
                .expand(&path, MAX_COMMAND_LINE_UNITS - 1)
                .ok_or(ERROR_FILENAME_EXCED_RANGE)?;
            String::from_utf16(&expanded).map_err(|_| ERROR_NO_UNICODE_TRANSLATION)
        };
        match (expand(&name), expand(&directory)) {
            (Ok(name), Ok(directory)) => (name, directory),
            (Err(error), _) | (_, Err(error)) => return fail(emu, error),
        }
    } else {
        (name, directory)
    };
    // Local guest EXEs need no network reconnection or asynchronous shell work.
    if name.starts_with(r"\\")
        || name.starts_with("//")
        || (!verb.is_empty() && !verb.eq_ignore_ascii_case("open"))
        || !name
            .rsplit_once('.')
            .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("exe"))
    {
        return Ok(ApiExit::Unsupported);
    }
    let cwd = (!directory.is_empty()).then_some(directory.as_str());
    let name = match working_directory(emu, cwd)
        .and_then(|base| file_names::absolute_text_from(&base, &name))
    {
        Ok(path) => path,
        Err(error) => return fail(emu, error),
    };
    let instance = field(INSTANCE);
    let process = info + size as u64 - width;
    let mut command = format!("\"{name}\"");
    if !parameters.is_empty() {
        command.push(' ');
        command.push_str(&parameters);
    }
    let child = match prepare_child(emu, &name, command, cwd) {
        Ok(child) => child,
        Err(error) => {
            write_pointer(emu, process, 0);
            let legacy = match error {
                ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND | ERROR_NOT_ENOUGH_MEMORY => error,
                ERROR_BAD_EXE_FORMAT => ERROR_BAD_FORMAT,
                _ => ERROR_ACCESS_DENIED,
            };
            write_pointer(emu, instance, legacy);
            return fail(emu, error);
        }
    };
    let handle = emu
        .handle_management
        .insert_process_handle(child.pid, PROCESS_ALL_ACCESS, 0) as u64;
    if !write_pointer(emu, instance, SUCCESS_INSTANCE) || !write_pointer(emu, process, handle) {
        emu.handle_management.close_handle(handle);
        return fail(emu, ERROR_NOACCESS);
    }
    emu.handle_management.register_child(child);
    Ok(ApiExit::Return(1))
}
