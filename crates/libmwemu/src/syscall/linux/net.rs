//! Decode direct socket calls and the legacy i386 socketcall array into the
//! same operations. Endpoints and addresses exist only in the guest.

use crate::api::abi::unix::LinuxSyscall;
use crate::emu::Emu;
use crate::maps::mem64::Permission;
use crate::syscall::linux::constants::errors::{
    EAGAIN, EFAULT, EINVAL, ENOSYS, ENOTCONN, ENOTSOCK,
};
use crate::syscall::linux::constants::syscalls::*;
use crate::syscall::linux::files::Resource;
use crate::syscall::linux::io;

const SOCKADDR_STORAGE: usize = 128;

pub(super) fn socketcall(emu: &mut Emu, call: LinuxSyscall) {
    let [op, address, ..] = call.args(emu);
    let result = socketcall_args(emu, op as u32, address as u32)
        .and_then(|args| socket_op(emu, call, op as u32, args.map(u64::from)));
    call.set_result(emu, result);
}

pub(super) fn invoke(emu: &mut Emu, call: LinuxSyscall, operation: u32) {
    let args = call.args(emu);
    let result = socket_op(emu, call, operation, args);
    call.set_result(emu, result);
}

fn socketcall_args(emu: &Emu, call: u32, address: u32) -> Result<[u32; 6], u64> {
    let count = match call {
        SYS_LISTEN | SYS_SHUTDOWN => 2,
        SYS_SOCKET | SYS_BIND | SYS_CONNECT | SYS_ACCEPT | SYS_GETSOCKNAME | SYS_GETPEERNAME
        | SYS_SENDMSG | SYS_RECVMSG => 3,
        SYS_SOCKETPAIR | SYS_SEND | SYS_RECV | SYS_ACCEPT4 | SYS_SENDMMSG => 4,
        SYS_SETSOCKOPT | SYS_GETSOCKOPT | SYS_RECVMMSG => 5,
        SYS_SENDTO | SYS_RECVFROM => 6,
        _ => return Err(EINVAL),
    };
    let size = count * size_of::<u32>();
    if address.checked_add((size - 1) as u32).is_none()
        || !emu
            .maps
            .can_access_range(address as u64, size, Permission::READ)
    {
        return Err(EFAULT);
    }
    let mut args = [0; 6];
    for (i, arg) in args[..count].iter_mut().enumerate() {
        *arg = emu
            .maps
            .read_dword(address as u64 + (i * size_of::<u32>()) as u64)
            .ok_or(EFAULT)?;
    }
    Ok(args)
}

fn socket_op(
    emu: &mut Emu,
    call: LinuxSyscall,
    operation: u32,
    args: [u64; 6],
) -> Result<u64, u64> {
    let [first, second, third, _, ..] = args;
    if operation == SYS_SOCKET {
        log_red!(
            emu,
            "linux socket domain={first} type={second} protocol={third}"
        );
        return Ok(emu.linux_fds_mut().open_socket(second as u32));
    }
    if operation == SYS_SOCKETPAIR {
        return Err(ENOSYS);
    }
    let fd = first as u32;
    emu.linux_fds().socket(fd)?;
    match operation {
        SYS_BIND | SYS_CONNECT => {
            if !(size_of::<u16>()..=SOCKADDR_STORAGE).contains(&(third as usize)) {
                return Err(EINVAL);
            }
            let address = io::read_bytes(emu, call.arch, second, third as usize)?.to_vec();
            let name = if operation == SYS_BIND {
                "bind"
            } else {
                "connect"
            };
            log_red!(emu, "linux {name} fd={fd} sockaddr={address:02x?}");
            let Some(Resource::Socket { local, peer }) = emu.linux_fds_mut().resource_mut(fd)
            else {
                return Err(ENOTSOCK);
            };
            if operation == SYS_BIND {
                *local = address;
            } else {
                *peer = address;
            }
            Ok(0)
        }
        SYS_GETSOCKNAME | SYS_GETPEERNAME => {
            let Some(Resource::Socket { local, peer }) = emu.linux_fds().resource(fd) else {
                return Err(ENOTSOCK);
            };
            let address = if operation == SYS_GETSOCKNAME {
                local
            } else {
                peer
            };
            if address.is_empty() {
                return Err(ENOTCONN);
            }
            let capacity = emu.maps.read_dword(third).ok_or(EFAULT)? as usize;
            let len = address.len();
            let bytes = address[..capacity.min(len)].to_vec();
            if !call.accessible(emu, second, bytes.len(), Permission::WRITE)
                || !call.accessible(emu, third, size_of::<u32>(), Permission::WRITE)
                || (!bytes.is_empty() && !emu.maps.write_bytes(second, &bytes))
                || !emu.maps.write_dword(third, len as u32)
            {
                return Err(EFAULT);
            }
            Ok(0)
        }
        SYS_LISTEN | SYS_SHUTDOWN => Ok(0),
        SYS_ACCEPT | SYS_ACCEPT4 => Err(EAGAIN),
        SYS_SEND | SYS_SENDTO | SYS_RECV | SYS_RECVFROM => {
            let send = matches!(operation, SYS_SEND | SYS_SENDTO);
            let access = if send {
                Permission::READ
            } else {
                Permission::WRITE
            };
            if !call.accessible(emu, second, third as usize, access) {
                return Err(EFAULT);
            }
            if send || third == 0 {
                Ok(third)
            } else {
                Err(EAGAIN)
            }
        }
        _ => Err(ENOSYS),
    }
}
