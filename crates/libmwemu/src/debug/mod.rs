use crate::maps::Maps;
use crate::windows::structures::{
    CppEhRecord, Eh3ExceptionRegistration, ExceptionPointers, ImageExportDirectory,
    LdrDataTableEntry, LdrDataTableEntry64, ListEntry, ListEntry64, MemoryBasicInformation32,
    MemoryBasicInformation64, Peb, Peb64, PebLdrData, PebLdrData64, Structure, TEB, TEB64,
};

pub mod breakpoint;
pub mod console;
pub mod crashlog;
pub mod definitions;
pub mod gdb;
pub mod radare2;
pub mod script;
pub mod tracing;

/// Keep the console and scripts in sync, including the original script aliases.
fn display_structure(name: &str, addr: u64, maps: &Maps) {
    match name {
        "peb" => log::trace!("{:#x?}", Peb::load_partial(addr, maps)),
        "teb" => log::trace!("{:#x?}", TEB::load_partial(addr, maps)),
        "peb_ldr_data" => log::trace!("{:#x?}", PebLdrData::load_partial(addr, maps)),
        "ldr_data_table_entry" => {
            log::trace!("{:#x?}", LdrDataTableEntry::load_partial(addr, maps))
        }
        "list_entry" => log::trace!("{:#x?}", ListEntry::load_partial(addr, maps)),
        "peb64" => log::trace!("{:#x?}", Peb64::load_partial(addr, maps)),
        "teb64" => log::trace!("{:#x?}", TEB64::load_partial(addr, maps)),
        "peb_ldr_data64" => log::trace!("{:#x?}", PebLdrData64::load_partial(addr, maps)),
        "ldr_data_table_entry64" | "ldrdatatableentry64" => {
            log::trace!("{:#x?}", LdrDataTableEntry64::load_partial(addr, maps))
        }
        "list_entry64" => log::trace!("{:#x?}", ListEntry64::load_partial(addr, maps)),
        "cppeh_record" => log::trace!("{:#x?}", CppEhRecord::load_partial(addr, maps)),
        "eh3_exception_registration" | "eh3_exception_registgration" => {
            log::trace!("{:#x?}", Eh3ExceptionRegistration::load_partial(addr, maps))
        }
        "image_export_directory" => {
            log::trace!("{:#x?}", ImageExportDirectory::load_partial(addr, maps))
        }
        "exception_pointers" | "exception_pointers32" | "exception_pointers64" => {
            display_at_width::<ExceptionPointers<u32>, ExceptionPointers<u64>>(name, addr, maps)
        }
        "memory_basic_information"
        | "memory_basic_information32"
        | "memory_basic_information64" => {
            display_at_width::<MemoryBasicInformation32, MemoryBasicInformation64>(name, addr, maps)
        }
        _ => log::trace!("unrecognized structure."),
    }
}

fn display_at_width<Narrow: Structure, Wide: Structure>(name: &str, addr: u64, maps: &Maps) {
    if name.ends_with("64") || (!name.ends_with("32") && maps.is_64bits) {
        log::trace!("{:#x?}", Wide::load_partial(addr, maps));
    } else {
        log::trace!("{:#x?}", Narrow::load_partial(addr, maps));
    }
}
