use crate::api::abi::windows::{
    CallingConvention::{Cdecl, Thiscall},
    WindowsAbi::WinApi,
};
use crate::emu::Emu;
use crate::exception::types::ExceptionType;
use crate::winapi::common::crt::{Runtime, dispatch_runtime};
use crate::winapi::common::memory::{pointer_size, read_guest_bytes};
use crate::winapi::policy::{self, api_try};

mod system;
pub use system::system;

mod _amsg_exit;
pub use _amsg_exit::_amsg_exit;

mod clock;
pub use clock::{_time32, _time64, clock, time};

pub fn __0exception__QAE_ABV0__Z(emu: &mut Emu) {
    let call = WinApi(Thiscall);
    let this = api_try!(emu, call.arg(emu, 0));
    let other = api_try!(emu, call.arg(emu, 1));
    log_red!(
        emu,
        "msvcrt!exception::exception(copy) this={this:#x} other={other:#x}"
    );
    // Copy the vtable and message pointers together, including overlapping objects.
    let length = (2 * pointer_size(emu)) as usize;
    let Some(fields) = read_guest_bytes(emu, other, length) else {
        emu.exception(ExceptionType::BadAddressDereferencing);
        return;
    };
    if !emu.maps.write_bytes(this, &fields) {
        emu.exception(ExceptionType::BadAddressDereferencing);
        return;
    }
    call.set_return(emu, this);
    call.cleanup_args(emu, 1);
}

pub fn __1type_info__UAE_XZ(emu: &mut Emu) {
    let call = WinApi(Thiscall);
    let this = api_try!(emu, call.arg(emu, 0));
    log_red!(emu, "msvcrt!type_info::~type_info this={this:#x}");
}

pub fn signal(emu: &mut Emu) {
    policy::unsupported_with_abi(emu, "msvcrt", "signal", emu.pc(), WinApi(Cdecl));
}

macro_rules! runtime_entry_points {
    ($($name:ident),+ $(,)?) => {$(pub fn $name(emu:&mut Emu) {
        dispatch_runtime(stringify!($name),emu,Runtime::Msvcrt);
    })+};
}

runtime_entry_points!(
    _CxxThrowException,
    _EH_prolog,
    _XcptFilter,
    __CppXcptFilter,
    __set_app_type,
    __setusermatherr,
    _lock,
    _set_app_type,
    _set_error_mode,
    _set_fmode,
    _set_invalid_parameter_handler,
    _set_thread_local_invalid_parameter_handler,
    _unlock,
    ptr,
);

pub fn _EH_prolog3(emu: &mut Emu, api: &str) {
    dispatch_runtime(api, emu, Runtime::Msvcrt);
}

pub fn _except_handler3(emu: &mut Emu, api: &str) {
    dispatch_runtime(api, emu, Runtime::Msvcrt);
}

pub fn _except_handler4(emu: &mut Emu, api: &str) {
    dispatch_runtime(api, emu, Runtime::Msvcrt);
}

pub fn _set_se_translator(emu: &mut Emu, api: &str) {
    dispatch_runtime(api, emu, Runtime::Msvcrt);
}
