//! Linux stat records for guest nodes and the existing host-backed file adapter.

use std::io::{self, Cursor};

use byteorder::{LE, WriteBytesExt};

use super::Node;
use super::syscalls::put;
use crate::arch::Arch;
use crate::emu::Emu;
use crate::syscall::linux::GUEST_ID;
use crate::syscall::linux::constants::errors::{EFAULT, EOVERFLOW};

const STAT_SIZE_I386: usize = 64;
const STAT64_SIZE_I386: usize = 96;
const STAT_SIZE_AARCH64: usize = 128;
const STAT_SIZE_X86_64: usize = 144;
const STATX_SIZE: usize = 256;
const STATX_BASIC_STATS: u32 = 0x7ff;
const IO_BLOCK_SIZE: u64 = 4096;
const SECTOR_BYTES: u64 = 512;

#[derive(Default)]
pub(super) struct Metadata {
    pub(super) dev: u64,
    pub(super) ino: u64,
    pub(super) nlink: u64,
    pub(super) mode: u32,
    pub(super) size: u64,
    pub(super) blksize: u64,
    pub(super) blocks: u64,
    pub(super) atime: i64,
    pub(super) ctime: i64,
    pub(super) mtime: i64,
    pub(super) rdev: u64,
}

impl Metadata {
    pub(super) fn descriptor(ino: u64, mode: u32, size: u64) -> Self {
        Self {
            dev: 1,
            ino,
            nlink: 1,
            mode,
            size,
            blksize: IO_BLOCK_SIZE,
            blocks: size.div_ceil(SECTOR_BYTES),
            ..Default::default()
        }
    }

    pub(super) fn node(ino: u64, node: &Node) -> Self {
        Self::descriptor(ino, node.mode, node.bytes.len() as u64)
    }

    pub(super) fn write(
        &self,
        emu: &mut Emu,
        arch: Arch,
        output: u64,
        large: bool,
    ) -> Result<u64, u64> {
        let mut bytes = [0; STAT_SIZE_X86_64];
        let mut record = Cursor::new(bytes.as_mut_slice());
        let len = match arch {
            Arch::X86 if large => self.stat64_i386(&mut record),
            Arch::X86 => self.stat_i386(&mut record),
            Arch::X86_64 | Arch::Aarch64 => self.stat_native(&mut record, arch),
        }
        .map_err(|_| EOVERFLOW)?;
        put(emu, output, &bytes[..len]).map(|_| 0)
    }

    fn stat_native(&self, out: &mut Cursor<&mut [u8]>, arch: Arch) -> io::Result<usize> {
        out.write_u64::<LE>(self.dev)?;
        out.write_u64::<LE>(self.ino)?;
        let len = if arch == Arch::X86_64 {
            out.write_u64::<LE>(self.nlink)?;
            out.write_u32::<LE>(self.mode)?;
            STAT_SIZE_X86_64
        } else {
            out.write_u32::<LE>(self.mode)?;
            out.write_u32::<LE>(self.nlink as u32)?;
            STAT_SIZE_AARCH64
        };
        out.write_u32::<LE>(GUEST_ID)?;
        out.write_u32::<LE>(GUEST_ID)?;
        if arch == Arch::X86_64 {
            out.write_u32::<LE>(0)?;
        }
        out.write_u64::<LE>(self.rdev)?;
        if arch == Arch::Aarch64 {
            out.write_u64::<LE>(0)?;
        }
        out.write_u64::<LE>(self.size)?;
        out.write_u64::<LE>(self.blksize)?;
        out.write_u64::<LE>(self.blocks)?;
        for seconds in [self.atime, self.mtime, self.ctime] {
            out.write_i64::<LE>(seconds)?;
            out.write_u64::<LE>(0)?;
        }
        Ok(len)
    }

    fn stat64_i386(&self, out: &mut Cursor<&mut [u8]>) -> io::Result<usize> {
        const INODE_OFFSET: u64 = 88;
        out.write_u64::<LE>(self.dev)?;
        out.write_u32::<LE>(0)?;
        out.write_u32::<LE>(self.ino as u32)?;
        out.write_u32::<LE>(self.mode)?;
        out.write_u32::<LE>(self.nlink as u32)?;
        out.write_u32::<LE>(GUEST_ID)?;
        out.write_u32::<LE>(GUEST_ID)?;
        out.write_u64::<LE>(self.rdev)?;
        out.write_u32::<LE>(0)?;
        out.write_u64::<LE>(self.size)?;
        out.write_u32::<LE>(self.blksize as u32)?;
        out.write_u64::<LE>(self.blocks)?;
        // The large-file ABI repeats the full inode number after the timestamps.
        out.set_position(INODE_OFFSET);
        out.write_u64::<LE>(self.ino)?;
        Ok(STAT64_SIZE_I386)
    }

    fn stat_i386(&self, out: &mut Cursor<&mut [u8]>) -> io::Result<usize> {
        out.write_u32::<LE>(self.dev as u32)?;
        out.write_u32::<LE>(self.ino as u32)?;
        out.write_u16::<LE>(self.mode as u16)?;
        out.write_u16::<LE>(self.nlink as u16)?;
        out.write_u16::<LE>(GUEST_ID as u16)?;
        out.write_u16::<LE>(GUEST_ID as u16)?;
        out.write_u32::<LE>(self.rdev as u32)?;
        out.write_u32::<LE>(self.size as u32)?;
        out.write_u32::<LE>(self.blksize as u32)?;
        out.write_u32::<LE>(self.blocks as u32)?;
        Ok(STAT_SIZE_I386)
    }

    pub(super) fn write_statx(&self, emu: &mut Emu, output: u64) -> Result<u64, u64> {
        let mut bytes = [0; STATX_SIZE];
        self.statx(&mut Cursor::new(bytes.as_mut_slice()))
            .map_err(|_| EFAULT)?;
        put(emu, output, &bytes).map(|_| 0)
    }

    // statx has the same layout on all three ABIs.
    fn statx(&self, out: &mut Cursor<&mut [u8]>) -> io::Result<()> {
        out.write_u32::<LE>(STATX_BASIC_STATS)?;
        out.write_u32::<LE>(self.blksize as u32)?;
        out.write_u64::<LE>(0)?; // attributes
        out.write_u32::<LE>(self.nlink as u32)?;
        out.write_u32::<LE>(GUEST_ID)?;
        out.write_u32::<LE>(GUEST_ID)?;
        out.write_u16::<LE>(self.mode as u16)?;
        out.write_u16::<LE>(0)?;
        out.write_u64::<LE>(self.ino)?;
        out.write_u64::<LE>(self.size)?;
        out.write_u64::<LE>(self.blocks)?;
        out.write_u64::<LE>(0)?; // attributes mask
        for seconds in [self.atime, 0, self.ctime, self.mtime] {
            out.write_i64::<LE>(seconds)?;
            out.write_u64::<LE>(0)?;
        }
        for dev in [self.rdev, self.dev] {
            let major = ((dev >> 8) & 0xfff) | ((dev >> 32) & 0xfffff000);
            let minor = (dev & 0xff) | ((dev >> 12) & 0xffffff00);
            out.write_u32::<LE>(major as u32)?;
            out.write_u32::<LE>(minor as u32)?;
        }
        Ok(())
    }
}
