//! PE static TLS for modules loaded after process startup.

use goblin::pe::PE;
use serde::{Deserialize, Serialize};

use super::PeLoadError;
use crate::emu::Emu;
use crate::maps::mem64::Permission;
use crate::maps::virtual_memory::PAGE_SIZE;
use crate::winapi::common::memory::{allocate, pointer_size, read_pointer, write_pointer};
use crate::winapi::policy::invoke_callback;
use crate::windows::constants::errors::*;
use crate::windows::constants::memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE};
use crate::windows::structures::{TEB, TEB64};

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct DllTls {
    slot: u32,
    index_rva: u64,
    template_rva: u64,
    initialized: u64,
    size: u64,
    callbacks: Vec<u64>,
    blocks: Vec<TlsBlock>,
}

#[derive(Clone, Serialize, Deserialize)]
struct TlsBlock {
    entry: u64,
    address: u64,
}

fn invalid_tls() -> PeLoadError {
    PeLoadError::new(ERROR_BAD_EXE_FORMAT, "invalid static TLS directory")
}

impl DllTls {
    pub(super) fn parse(pe: &PE<'_>, span: u64) -> Result<Option<Self>, PeLoadError> {
        let Some(tls) = &pe.tls_data else {
            return Ok(None);
        };
        let dir = &tls.image_tls_directory;
        let rva = |va: u64, length: u64| {
            va.checked_sub(pe.image_base as u64)
                .filter(|&offset| offset.checked_add(length).is_some_and(|end| end <= span))
                .ok_or_else(invalid_tls)
        };
        let initialized = dir
            .end_address_of_raw_data
            .checked_sub(dir.start_address_of_raw_data)
            .ok_or_else(invalid_tls)?;
        let size = initialized
            .checked_add(dir.size_of_zero_fill as u64)
            .ok_or_else(invalid_tls)?;
        Ok(Some(Self {
            slot: 0,
            index_rva: rva(dir.address_of_index, size_of::<u32>() as u64)?,
            template_rva: if initialized == 0 {
                0
            } else {
                rva(dir.start_address_of_raw_data, initialized)?
            },
            initialized,
            size,
            callbacks: tls
                .callbacks
                .iter()
                .map(|&va| rva(va, 1))
                .collect::<Result<_, _>>()?,
            blocks: Vec::new(),
        }))
    }
}

fn vector_field(emu: &Emu, teb: u64) -> u64 {
    teb + if emu.cfg.arch.is_64bits() {
        TEB64::THREAD_LOCAL_STORAGE_POINTER_OFFSET
    } else {
        TEB::THREAD_LOCAL_STORAGE_POINTER_OFFSET
    }
}

fn storage(emu: &mut Emu, size: u64) -> Result<u64, u64> {
    allocate(emu, 0, size, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE)
        .map(|(base, _)| base)
        .map_err(|_| ERROR_NOT_ENOUGH_MEMORY)
}

impl Emu {
    pub(super) fn initialize_module_tls(&mut self, base: u64) -> Result<(), PeLoadError> {
        let Some(tls) = self.guest_dlls.get(&base).and_then(|dll| dll.tls.as_ref()) else {
            return Ok(());
        };
        if tls.size > self.maps.max_alloc_size
            || tls.callbacks.iter().any(|offset| {
                !self
                    .maps
                    .can_access_range(base + offset, 1, Permission::EXECUTE)
            })
        {
            return Err(invalid_tls());
        }
        // Index zero belongs to the main image. Its vector has one page of pointers.
        let capacity = PAGE_SIZE / pointer_size(self);
        let slot = (1..capacity as u32)
            .find(|&slot| {
                !self
                    .guest_dlls
                    .values()
                    .any(|dll| dll.tls.as_ref().is_some_and(|data| data.slot == slot))
            })
            .ok_or_else(|| PeLoadError::new(ERROR_NOT_ENOUGH_MEMORY, "no free DLL TLS index"))?;
        if !self.maps.write_dword(base + tls.index_rva, slot) {
            return Err(invalid_tls());
        }
        self.guest_dlls
            .get_mut(&base)
            .and_then(|dll| dll.tls.as_mut())
            .ok_or_else(invalid_tls)?
            .slot = slot;
        for i in 0..self.threads.len() {
            if self.threads[i].exit_value.is_some() {
                continue;
            }
            let teb = self.windows_thread_teb(i).ok_or_else(invalid_tls)?;
            self.install_tls_block(base, teb)
                .map_err(|e| PeLoadError::new(e, "cannot initialize DLL TLS"))?;
        }
        Ok(())
    }

    fn install_tls_block(&mut self, base: u64, teb: u64) -> Result<(), u64> {
        let field = vector_field(self, teb);
        let mut vector = read_pointer(self, field).ok_or(ERROR_NOACCESS)?;
        if vector == 0 {
            vector = storage(self, PAGE_SIZE)?;
            if !write_pointer(self, field, vector) {
                let _ = self.maps.release_memory(vector);
                return Err(ERROR_NOACCESS);
            }
        }
        let tls = self
            .guest_dlls
            .get(&base)
            .and_then(|dll| dll.tls.as_ref())
            .ok_or(ERROR_INVALID_DATA)?;
        let entry = vector
            .checked_add(tls.slot as u64 * pointer_size(self))
            .ok_or(ERROR_NOACCESS)?;
        if read_pointer(self, entry) != Some(0) {
            return Err(ERROR_NOACCESS);
        }
        let (size, source, initialized) = (tls.size, base + tls.template_rva, tls.initialized);
        let address = storage(self, size.max(1))?;
        if (initialized != 0 && !self.maps.memcpy(address, source, initialized as usize))
            || !write_pointer(self, entry, address)
        {
            let _ = self.maps.release_memory(address);
            return Err(ERROR_NOACCESS);
        }
        self.guest_dlls
            .get_mut(&base)
            .and_then(|dll| dll.tls.as_mut())
            .ok_or(ERROR_INVALID_DATA)?
            .blocks
            .push(TlsBlock { entry, address });
        Ok(())
    }

    pub(crate) fn initialize_thread_dll_tls(&mut self, teb: u64) -> Result<(), u64> {
        let images: Vec<_> = self
            .guest_dlls
            .iter()
            .filter_map(|(&base, dll)| dll.tls.as_ref().map(|_| base))
            .collect();
        for (i, &base) in images.iter().enumerate() {
            if let Err(error) = self.install_tls_block(base, teb) {
                for loaded in &images[..i] {
                    if let Some(block) = self
                        .guest_dlls
                        .get_mut(loaded)
                        .and_then(|dll| dll.tls.as_mut())
                        .and_then(|tls| tls.blocks.pop())
                    {
                        self.release_tls_block(block);
                    }
                }
                return Err(error);
            }
        }
        Ok(())
    }

    pub(super) fn notify_module_tls(&mut self, base: u64, reason: u32) -> bool {
        let Some(tls) = self.guest_dlls.get(&base).and_then(|dll| dll.tls.as_ref()) else {
            return true;
        };
        tls.callbacks.clone().into_iter().all(|offset| {
            invoke_callback(
                self,
                "loader",
                "TlsCallback",
                base + offset,
                [base, reason as u64, 0],
            )
            .is_some()
        })
    }

    fn release_tls_block(&mut self, block: TlsBlock) {
        if read_pointer(self, block.entry) == Some(block.address) {
            write_pointer(self, block.entry, 0);
        }
        let _ = self.maps.release_memory(block.address);
    }

    pub(super) fn release_module_tls(&mut self, tls: DllTls) {
        for block in tls.blocks {
            self.release_tls_block(block);
        }
    }
}
