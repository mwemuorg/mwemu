use super::layout;
use crate::err::MwemuError;
use crate::maps::virtual_memory::{ALLOCATION_GRANULARITY, PAGE_SIZE};
use crate::windows::constants::memory::{USER32_ADDRESS_LIMIT, USER64_ADDRESS_LIMIT};
use crate::windows::constants::system::{
    RELATION_ALL, RELATION_GROUP, RELATION_NUMA_NODE, RELATION_PROCESSOR_CORE,
    RELATION_PROCESSOR_PACKAGE,
};

pub(crate) const PROCESSOR_ARCHITECTURE_INTEL: u16 = 0;
pub(crate) const PROCESSOR_ARCHITECTURE_AMD64: u16 = 9;

const PROCESSOR_INTEL_PENTIUM: u32 = 586;
const PROCESSOR_AMD_X8664: u32 = 8664;

// Match the guest environment's NUMBER_OF_PROCESSORS.
pub(crate) const PROCESSORS: u32 = 4;
pub(crate) const ACTIVE_PROCESSOR_MASK: u32 = (1 << PROCESSORS) - 1;
const PROCESSOR_LEVEL: u16 = 6;

#[derive(Debug)]
#[repr(C)]
pub(crate) struct SystemInfo<Pointer> {
    architecture: u16,
    reserved: u16,
    page_size: u32,
    minimum_address: Pointer,
    maximum_address: Pointer,
    active_processor_mask: Pointer,
    processors: u32,
    processor_type: u32,
    allocation_granularity: u32,
    processor_level: u16,
    processor_revision: u16,
}

impl<Pointer: TryFrom<u64>> SystemInfo<Pointer> {
    // GetNativeSystemInfo can report AMD64 through a 32-bit caller's layout.
    pub fn new(native_amd64: bool) -> Result<Self, MwemuError> {
        let (architecture, processor_type) = if native_amd64 {
            (PROCESSOR_ARCHITECTURE_AMD64, PROCESSOR_AMD_X8664)
        } else {
            (PROCESSOR_ARCHITECTURE_INTEL, PROCESSOR_INTEL_PENTIUM)
        };
        let limit = if size_of::<Pointer>() == size_of::<u64>() {
            USER64_ADDRESS_LIMIT
        } else {
            USER32_ADDRESS_LIMIT
        };
        let pointer = |value| {
            Pointer::try_from(value)
                .map_err(|_| MwemuError::new("SYSTEM_INFO field exceeds guest pointer width"))
        };
        Ok(Self {
            architecture,
            reserved: 0,
            page_size: PAGE_SIZE as u32,
            minimum_address: pointer(ALLOCATION_GRANULARITY)?,
            maximum_address: pointer(limit - ALLOCATION_GRANULARITY - 1)?,
            active_processor_mask: pointer(ACTIVE_PROCESSOR_MASK as u64)?,
            processors: PROCESSORS,
            processor_type,
            allocation_granularity: ALLOCATION_GRANULARITY as u32,
            processor_level: PROCESSOR_LEVEL,
            processor_revision: 0,
        })
    }
}

layout::fields! {
    SystemInfo<Pointer> {
        architecture,
        reserved,
        page_size,
        minimum_address,
        maximum_address,
        active_processor_mask,
        processors,
        processor_type,
        allocation_granularity,
        processor_level,
        processor_revision,
    }
}

// One package and one NUMA node, with one logical processor per core.
pub(crate) fn processor_topology(width: usize, filter: Option<u32>) -> Vec<u8> {
    const RELATION_HEADER: usize = 2 * size_of::<u32>();
    const GROUP_DATA: usize = 24;
    const GROUP_MASK_OFFSET: usize = 40;
    const CLASSIC_UNION: usize = 16;
    let active = ACTIVE_PROCESSOR_MASK as u64;
    let mut result = Vec::new();
    let mut append = |relation: u32, mask: u64| {
        if let Some(request) = filter {
            if request != RELATION_ALL && request != relation {
                return;
            }
            let group = relation == RELATION_GROUP;
            let size =
                RELATION_HEADER + GROUP_DATA + width + if group { GROUP_MASK_OFFSET } else { 8 };
            result.extend(relation.to_le_bytes());
            result.extend((size as u32).to_le_bytes());
            let mut payload = [0u8; GROUP_DATA];
            if group {
                payload[..2].copy_from_slice(&1u16.to_le_bytes());
                payload[2..4].copy_from_slice(&1u16.to_le_bytes());
            } else {
                payload[GROUP_DATA - 2..].copy_from_slice(&1u16.to_le_bytes());
            }
            result.extend(payload);
            if group {
                let mut info = [0u8; GROUP_MASK_OFFSET];
                info[..2].fill(PROCESSORS as u8);
                result.extend(info);
            }
            result.extend_from_slice(&mask.to_le_bytes()[..width]);
            if !group {
                // GROUP_AFFINITY has one group number and three reserved words.
                result.extend([0; 8]);
            }
        } else {
            result.extend_from_slice(&mask.to_le_bytes()[..width]);
            result.extend(relation.to_le_bytes());
            result.resize(
                result.len().next_multiple_of(size_of::<u64>()) + CLASSIC_UNION,
                0,
            );
        }
    };
    for index in 0..PROCESSORS {
        append(RELATION_PROCESSOR_CORE, 1 << index);
    }
    append(RELATION_NUMA_NODE, active);
    append(RELATION_PROCESSOR_PACKAGE, active);
    if filter.is_some() {
        append(RELATION_GROUP, active);
    }
    result
}
