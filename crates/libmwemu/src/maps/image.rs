//! Atomic creation of sparse PE images and their complete address-space owner.

use std::mem::offset_of;

use goblin::pe::header::{PE_POINTER_OFFSET, SIZEOF_COFF_HEADER, SIZEOF_PE_MAGIC};
use goblin::pe::optional_header::{SIZEOF_STANDARD_FIELDS_32, WindowsFields32};

use crate::maps::Maps;
use crate::maps::mem64::Permission;
use crate::maps::virtual_memory::{Allocation, MemoryKind, PageState, protection_for};

pub(crate) struct ImageRegion<'a> {
    pub name: String,
    pub offset: u64,
    pub size: u64,
    pub permission: Permission,
    pub data: &'a [u8],
}

// SizeOfImage has the same offset relative to the NT signature in PE32 and PE32+.
const OPTIONAL_HEADER: usize = SIZEOF_PE_MAGIC + SIZEOF_COFF_HEADER;
const IMAGE_SIZE_OFFSET: usize =
    OPTIONAL_HEADER + SIZEOF_STANDARD_FIELDS_32 + offset_of!(WindowsFields32, size_of_image);

impl Maps {
    pub(crate) fn pe_image_size(&self, base: u64) -> Option<u32> {
        let nt_offset = self.read_dword(base.checked_add(PE_POINTER_OFFSET as u64)?)?;
        if nt_offset == 0 {
            return None;
        }
        let nt = base.checked_add(nt_offset as u64)?;
        self.read_dword(nt.checked_add(IMAGE_SIZE_OFFSET as u64)?)
            .filter(|&size| size != 0)
    }

    /// No recursive loader work occurs here: publish ownership only after every
    /// backing region succeeds, before the caller binds imports or runs guest code.
    pub(crate) fn map_image(
        &mut self,
        base: u64,
        size: u64,
        regions: &[ImageRegion<'_>],
    ) -> Result<(), String> {
        if !self.is_range_free(base, size) {
            return Err(format!("image range unavailable: 0x{base:x} + 0x{size:x}"));
        }
        let mut allocation = Allocation::new(
            base,
            size,
            protection_for(Permission::READ_WRITE),
            MemoryKind::Image,
            PageState::reserved(),
        );
        for region in regions {
            if region.size == 0 {
                continue;
            }
            if region
                .offset
                .checked_add(region.size)
                .is_none_or(|end| end > size)
                || region.data.len() as u64 > region.size
            {
                self.unmap_range(base, size);
                return Err(format!("section {} exceeds image range", region.name));
            }
            let address = base + region.offset;
            let map = match self.create_map(&region.name, address, region.size, region.permission) {
                Ok(map) => map,
                Err(error) => {
                    self.unmap_range(base, size);
                    return Err(error);
                }
            };
            map.memcpy(region.data, region.data.len());
            allocation.set_state(
                address,
                region.size,
                PageState::committed(protection_for(region.permission), region.permission),
            );
        }
        self.register_allocation(allocation);
        Ok(())
    }
}
