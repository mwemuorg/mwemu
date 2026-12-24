use crate::emu::Emu;
use crate::winapi::catalog::Library;
use crate::winapi::common::trace::Export;

pub(crate) const SYNTHETIC_TEXT: &str = "msvcrt.stub";

const NATIVE_SECTIONS: [&str; 2] = ["msvcrt.text", "msvcrtfothk"];

const LOGGED_FUNCTIONS: [&str; 8] = [
    "__set_app_type",
    "malloc",
    "realloc",
    "_errno",
    "_lock",
    "__dllonexit",
    "_msize",
    "_initterm",
];

pub(crate) fn is_native_section(section_name: &str) -> bool {
    NATIVE_SECTIONS.contains(&section_name)
}

// Only fall back to executing the mapped CRT when no handler owns the export.
// Private calls within guest CRT code need not have export names.
pub(crate) fn use_native(emu: &Emu, section: &str, address: u64) -> bool {
    if !is_native_section(section) {
        return false;
    }
    let crt = Library::Msvcrt;
    emu.export_indexes
        .resolve_address_module(crt.name(), address)
        .and_then(|name| crt.resolve(name, emu.cfg.arch))
        .and_then(|export| export.layout())
        .is_none()
}

pub(crate) fn log_native_call(emu: &mut Emu, addr: u64) {
    let library = Library::Msvcrt.name();
    let Some(fn_name) = emu.export_indexes.resolve_address_module(library, addr) else {
        return;
    };
    if !LOGGED_FUNCTIONS.contains(&fn_name) {
        return;
    }
    log_red!(
        emu,
        "executing {}",
        Export {
            library,
            name: fn_name
        }
    );
}

#[cfg(test)]
mod tests {
    use super::is_native_section;

    #[test]
    fn native_sections_match_exact_loader_names() {
        assert!(is_native_section("msvcrt.text"));
        assert!(is_native_section("msvcrtfothk"));
        assert!(!is_native_section("msvcrt.rdata"));
        assert!(!is_native_section("msvcrt.data"));
        assert!(!is_native_section(""));
        assert!(!is_native_section("MSVCRT.TEXT"));
        assert!(!is_native_section("msvcrt.text "));
        assert!(!is_native_section("kernel32.text"));
    }
}
