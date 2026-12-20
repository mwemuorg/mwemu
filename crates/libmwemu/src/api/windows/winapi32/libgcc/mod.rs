use crate::winapi::catalog::windows_exports;

mod frame_info;
use frame_info::frame_info;

windows_exports! {
    Libgcc, EXPORTS, {
        __register_frame_info => frame_info(true),
        __deregister_frame_info => frame_info(false),
    }
}
