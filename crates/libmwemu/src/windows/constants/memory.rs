pub const CFG_DEFAULT_BASE: u64 = 0x3c0000;

// Exclusive upper bounds of the emulated user address spaces.
pub const USER32_ADDRESS_LIMIT: u64 = 0x1_0000_0000;
pub const USER64_ADDRESS_LIMIT: u64 = 0x8000_0000_0000;
pub const DEFAULT_STACK_RESERVE: u64 = 1024 * 1024;
pub const BLOCK_LEN: usize = 0x300;

pub const ALLOC32_MIN: u64 = 0x6_000_000;
pub const ALLOC32_MAX: u64 = 0x6F_FFF_FFF;
pub const LIBS32_MIN: u64 = 0x70_000_000;
pub const LIBS32_MAX: u64 = 0x7F_FE0_000; // we don't want it to reach beyond the KUSER_SHARED_DATA
pub const ALLOC64_MIN: u64 = 0x710_000_000_000;
pub const ALLOC64_MAX: u64 = 0x7fe_fff_fff_fff;
pub const LIBS64_MIN: u64 = 0x7FF_000_000_000;
pub const LIBS64_MAX: u64 = 0x7FF_FFF_FFF_FFF;

// macOS dylib address range (reuses same range — never coexists with Windows libs)
pub const DYLIBS_MACOS_MIN: u64 = 0x7FF000000000;
pub const DYLIBS_MACOS_MAX: u64 = 0x7FFFFFFFFFFF;

pub const GMEM_FIXED: u32 = 0x0000;
pub const GMEM_MOVEABLE: u32 = 0x0002;
pub const GMEM_ZEROINIT: u32 = 0x0040;
pub const GPTR: u32 = GMEM_FIXED | GMEM_ZEROINIT;
pub const GMEM_INVALID_HANDLE: u64 = 0x8000;

pub const SECTION_MAP_READ: u32 = 0x0004;
pub const SECTION_ALL_ACCESS: u32 = 0x000f_001f;

pub const SEC_NO_CHANGE: u32 = 0x0040_0000;
pub const SEC_IMAGE: u32 = 0x0100_0000;
pub const SEC_RESERVE: u32 = 0x0400_0000;
pub const SEC_COMMIT: u32 = 0x0800_0000;
pub const SEC_IMAGE_NO_EXECUTE: u32 = 0x1100_0000;

pub const VIEW_SHARE: u32 = 1;
pub const VIEW_UNMAP: u32 = 2;

pub const LIBS_BARRIER: u64 = 0x60000000;
pub const LIBS_BARRIER64: u64 = 0x60000000;

pub const PAGE_NOACCESS: u32 = 0x01;
pub const PAGE_READONLY: u32 = 0x02;
pub const PAGE_READWRITE: u32 = 0x04;
pub const PAGE_WRITECOPY: u32 = 0x08;
pub const PAGE_EXECUTE: u32 = 0x10;
pub const PAGE_EXECUTE_READ: u32 = 0x20;
pub const PAGE_EXECUTE_READWRITE: u32 = 0x40;
pub const PAGE_EXECUTE_WRITECOPY: u32 = 0x80;
pub const PAGE_GUARD: u32 = 0x100;
pub const PAGE_NOCACHE: u32 = 0x200;
pub const PAGE_WRITECOMBINE: u32 = 0x400;

pub const MEM_COMMIT: u32 = 0x1000;
pub const MEM_RESERVE: u32 = 0x2000;
pub const MEM_DECOMMIT: u32 = 0x4000;
pub const MEM_RELEASE: u32 = 0x8000;
pub const MEM_FREE: u32 = 0x10000;
pub const MEM_PRIVATE: u32 = 0x20000;
pub const MEM_MAPPED: u32 = 0x40000;
pub const MEM_TOP_DOWN: u32 = 0x100000;
pub const MEM_IMAGE: u32 = 0x1000000;

pub const MEM_EXTENDED_PARAMETER_ADDRESS_REQUIREMENTS: u64 = 1;

/// `_MEMORY_INFORMATION_CLASS` for `NtQueryVirtualMemory` (see Windows SDK).
pub const MEMORY_INFORMATION_CLASS_MEMORY_BASIC_INFORMATION: u64 = 0;
pub const MEMORY_INFORMATION_CLASS_MEMORY_MAPPED_FILENAME_INFORMATION: u64 = 2;
pub const MEMORY_INFORMATION_CLASS_MEMORY_REGION_INFORMATION: u64 = 3;
pub const MEMORY_INFORMATION_CLASS_MEMORY_WORKING_SET_EX_INFORMATION: u64 = 4;
pub const MEMORY_INFORMATION_CLASS_MEMORY_IMAGE_INFORMATION: u64 = 6;
pub const MEMORY_INFORMATION_CLASS_MEMORY_REGION_INFORMATION_EX: u64 = 7;
pub const MEMORY_INFORMATION_CLASS_MEMORY_PRIVILEGED_BASIC_INFORMATION: u64 = 8;
pub const MEMORY_INFORMATION_CLASS_MEMORY_IMAGE_EXTENSION_INFORMATION: u64 = 0xe;

// MEMORY_REGION_INFORMATION.RegionType
pub(crate) const MEMORY_REGION_PRIVATE: u32 = 1;
pub(crate) const MEMORY_REGION_MAPPED_DATA_FILE: u32 = 1 << 1;
pub(crate) const MEMORY_REGION_MAPPED_IMAGE: u32 = 1 << 2;

pub const HEAP_COMPATIBILITY_INFORMATION: u32 = 0;
pub const HEAP_ENABLE_TERMINATION_ON_CORRUPTION: u32 = 1;

pub const HEAP_NO_SERIALIZE: u64 = 0x00000001;
pub const HEAP_GROWABLE: u32 = 0x00000002;
pub const HEAP_GENERATE_EXCEPTIONS: u64 = 0x00000004;
pub const HEAP_ZERO_MEMORY: u64 = 0x00000008;
pub const HEAP_REALLOC_IN_PLACE_ONLY: u64 = 0x00000010;
pub const HEAP_CREATE_ENABLE_EXECUTE: u32 = 0x00040000;

// Defaults for the emulated NT heap header.
pub(crate) const HEAP_SEGMENT_SIGNATURE: u32 = 0xddee_ddee;
pub(crate) const HEAP_SIGNATURE: u32 = 0xeeff_eeff;
pub(crate) const HEAP_ENTRY_ENCODED: u32 = 0x0010_0000;
pub(crate) const HEAP_VIRTUAL_MEMORY_THRESHOLD: u32 = 0xfe00;
pub(crate) const HEAP_LOW_FRAGMENTATION: u8 = 2;
pub(crate) const HEAP_BUCKET_COUNT: u8 = 0x80;
pub(crate) const HEAP_ENTRY_KEY: [u8; 16] = [
    0xa3, 0x7b, 0x4f, 0x1d, 0xe8, 0x56, 0x92, 0xc0, 0x3e, 0xd7, 0x85, 0x6a, 0xf1, 0x2c, 0x49, 0xb8,
];
