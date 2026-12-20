mod loader;
mod resolver;

pub use loader::load_library;
pub(crate) use resolver::resolve_forwarded_export_string_depth;
pub use resolver::{
    dump_module_iat, guess_api_name, resolve_api_addr_to_name, resolve_api_name,
    resolve_api_name_in_module, search_api_name,
};
