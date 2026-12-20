// Handlers report details only. Keep argument expressions lazy when tracing is off.
macro_rules! log_api {
    ($emu:expr $(,)?) => {
        log_api!($emu, "")
    };
    ($emu:expr, $($args:tt)+) => {
        if $emu.cfg.verbose >= 1 && log::log_enabled!(log::Level::Trace) {
            $crate::winapi::common::trace::details($emu, format_args!($($args)+));
        }
    };
}

pub(crate) use log_api;

pub(crate) mod catalog;
pub(crate) mod common;
mod continuation;
pub mod environment_store;
pub mod export_index;
pub mod helper;
pub mod libraries;
pub mod policy;
pub mod profile_store;
pub(crate) mod prologue;
pub mod registry;
pub mod registry_store;
pub(crate) mod signatures;
pub mod winapi32;
pub mod winapi64;
pub mod window_table;

pub(crate) use continuation::Continuation;
