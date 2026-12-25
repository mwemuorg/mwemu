use std::array;

use crate::emu::{self, Emu};
use crate::maps::mem64::Permission;
use crate::tests::helpers::{self, call_winapi_export as call, prepare_winapi, roundtrip_snapshot};
use crate::winapi::catalog::{ComCtl32, Gdi32, User32};
use crate::winapi::common::memory::{pointer_size, read_pointer, write_pointer};
use crate::winapi::libraries::gdi32::TA_UPDATECP;
use crate::winapi::policy::{ApiDisposition, ApiMode, ApiStopReason};
use crate::winapi::window_table::Window;
use crate::windows::constants::controls::*;
use crate::windows::constants::errors::*;
use crate::windows::constants::process::{
    NT_CURRENT_PROCESS, WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use crate::windows::constants::shell::*;
use crate::windows::constants::system::*;
use crate::{emu32, emu64};

// ─── GDI32 64-bit ───

#[test]
fn gdi32_64_create_compatible_dc() {
    helpers::setup();
    let mut emu = emu64();
    let ret = helpers::call_winapi(&mut emu, Gdi32::CreateCompatibleDC, &[0]);
    assert_ne!(ret, 0, "CreateCompatibleDC should return non-zero handle");
}

#[test]
fn gdi32_64_create_compatible_bitmap() {
    helpers::setup();
    let mut emu = emu64();
    let hdc = helpers::call_winapi(&mut emu, Gdi32::CreateCompatibleDC, &[0]);
    let ret = helpers::call_winapi(&mut emu, Gdi32::CreateCompatibleBitmap, &[hdc, 800, 600]);
    assert_ne!(
        ret, 0,
        "CreateCompatibleBitmap should return non-zero handle"
    );
}

#[test]
fn gdi32_64_select_delete_object() {
    helpers::setup();
    let mut emu = emu64();
    let hdc = helpers::call_winapi(&mut emu, Gdi32::CreateCompatibleDC, &[0]);
    let brush = helpers::call_winapi(&mut emu, Gdi32::CreateSolidBrush, &[0xFF0000]);
    let old = helpers::call_winapi(&mut emu, Gdi32::SelectObject, &[hdc, brush]);
    assert_ne!(
        old, 0,
        "SelectObject returns non-zero previous object handle"
    );

    helpers::call_winapi(&mut emu, Gdi32::SelectObject, &[hdc, old]);
    let ret = helpers::call_winapi(&mut emu, Gdi32::DeleteObject, &[brush]);
    assert_eq!(ret, 1, "DeleteObject returns TRUE");
}

#[test]
fn gdi32_64_delete_dc() {
    helpers::setup();
    let mut emu = emu64();
    let ret = helpers::call_winapi(&mut emu, Gdi32::DeleteDC, &[0x1337_dc01]);
    assert_eq!(ret, 0, "DeleteDC rejects an unknown handle");
}

#[test]
fn bitblt_rejects_an_unknown_destination_and_reports_unmodeled_pixels() {
    for is64 in [false, true] {
        let (mut emu, _) = prepare_winapi(is64);
        let mut args = [0, 0, 0, 800, 600, 0, 0, 0, SRCCOPY.into()];
        assert_eq!(call(&mut emu, "gdi32.dll", "BitBlt", &args), 0);
        assert_eq!(emu.get_last_error(), ERROR_INVALID_HANDLE);
        let dc = call(&mut emu, "user32.dll", "GetDC", &[0]);
        args[0] = dc;
        args[5] = dc;
        emu.set_api_mode(ApiMode::SimulateFail);
        assert_eq!(call(&mut emu, "gdi32.dll", "BitBlt", &args), 0);
        assert_eq!(emu.get_last_error(), ERROR_CALL_NOT_IMPLEMENTED);
    }
}

#[test]
fn gdi32_64_create_font_a() {
    helpers::setup();
    let mut emu = emu64();
    let ret = helpers::call_winapi(
        &mut emu,
        Gdi32::CreateFontA,
        &[16, 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 0, 0, 0],
    );
    assert_ne!(ret, 0, "CreateFontA should return a non-zero handle");
}

#[test]
fn dc_attributes_follow_the_handle_and_saved_level() {
    for is64 in [false, true] {
        let (mut emu, _) = helpers::prepare_winapi(is64);
        let mut gdi =
            |api: &str, args: &[u64]| helpers::call_winapi_export(&mut emu, "gdi32.dll", api, args);
        let h = gdi("CreateCompatibleDC", &[0]);
        assert_ne!(h, 0);
        assert_eq!(gdi("GetBkColor", &[h]), 0x00ff_ffff);
        assert_eq!(gdi("SaveDC", &[h]), 1);
        assert_eq!(gdi("SetBkColor", &[h, 0x123456]), 0x00ff_ffff);
        assert_eq!(gdi("GetBkColor", &[h]), 0x123456);
        assert_eq!(gdi("SetTextColor", &[h, 0x99]), 0);
        assert_eq!(gdi("SetBkMode", &[h, 1]), 2);
        assert_eq!(gdi("RestoreDC", &[h, u64::MAX]), 1);
        assert_eq!(gdi("GetBkColor", &[h]), 0x00ff_ffff);
        assert_eq!(gdi("GetTextColor", &[h]), 0);
        assert_eq!(gdi("DeleteDC", &[h]), 1);
        assert_eq!(gdi("GetBkColor", &[h]), u32::MAX as u64);
    }
}

#[test]
fn gdi32_64_stock_object() {
    helpers::setup();
    let mut emu = emu64();
    let ret = helpers::call_winapi(&mut emu, Gdi32::GetStockObject, &[13]);
    assert_ne!(ret, 0, "GetStockObject returns non-zero handle");
}

#[test]
fn gdi32_64_create_brush_pen() {
    helpers::setup();
    let mut emu = emu64();

    let brush = helpers::call_winapi(&mut emu, Gdi32::CreateSolidBrush, &[0xFF0000]);
    assert_ne!(brush, 0, "CreateSolidBrush returns non-zero handle");

    let pen = helpers::call_winapi(&mut emu, Gdi32::CreatePen, &[0, 1, 0x00FF00]);
    assert_ne!(pen, 0, "CreatePen returns non-zero handle");
}

#[test]
fn dc_position_and_modes_round_trip_through_save_restore() {
    for is64 in [false, true] {
        let (mut emu, data) = prepare_winapi(is64);
        let lib = "gdi32.dll";
        let dc = call(&mut emu, lib, "CreateCompatibleDC", &[0]);
        assert_ne!(dc, 0);
        assert_eq!(call(&mut emu, lib, "MoveToEx", &[0, 10, 20, data]), 0);
        assert_eq!(call(&mut emu, lib, "MoveToEx", &[dc, 10, 20, data]), 1);
        assert_eq!(emu.maps.read_qword(data), Some(0));
        assert_eq!(call(&mut emu, lib, "SaveDC", &[dc]), 1);
        assert_eq!(call(&mut emu, lib, "MoveToEx", &[dc, 15, 30, data]), 1);
        assert_eq!(emu.maps.read_dword(data), Some(10));
        assert_eq!(emu.maps.read_dword(data + 4), Some(20));
        assert_eq!(call(&mut emu, lib, "SetMapMode", &[dc, 8]), 1);
        assert_eq!(call(&mut emu, lib, "GetMapMode", &[dc]), 8);
        assert_eq!(call(&mut emu, lib, "SetMapMode", &[dc, 0]), 0);
        assert_eq!(call(&mut emu, lib, "RestoreDC", &[dc, 1]), 1);
        assert_eq!(call(&mut emu, lib, "GetMapMode", &[dc]), 1);
        assert_eq!(call(&mut emu, lib, "MoveToEx", &[dc, 1, 2, data]), 1);
        assert_eq!(emu.maps.read_dword(data), Some(10));
    }
}

#[test]
fn drawing_with_an_invalid_dc_returns_the_export_specific_error() {
    for is64 in [false, true] {
        let (mut emu, data) = helpers::prepare_winapi(is64);
        for (api, args, result) in [
            ("TextOutA", vec![0, 0, 0, data, 1], 0),
            ("TextOutW", vec![0, 0, 0, data, 1], 0),
            ("GetPixel", vec![0, 0, 0], u32::MAX as u64),
            ("SetPixel", vec![0, 0, 0, 0], u32::MAX as u64),
        ] {
            assert_eq!(
                helpers::call_winapi_export(&mut emu, "gdi32.dll", api, &args),
                result,
                "{api}"
            );
        }
    }
}

#[test]
fn gdi32_64_save_restore_dc() {
    helpers::setup();
    let mut emu = emu64();

    let hdc = helpers::call_winapi(&mut emu, Gdi32::CreateCompatibleDC, &[0]);
    assert_ne!(hdc, 0, "CreateCompatibleDC returns non-zero handle");

    let ret = helpers::call_winapi(&mut emu, Gdi32::SaveDC, &[hdc]);
    assert_eq!(ret, 1, "SaveDC returns 1");

    let ret = helpers::call_winapi(&mut emu, Gdi32::RestoreDC, &[hdc, 1]);
    assert_eq!(ret, 1, "RestoreDC returns TRUE");
}

// ─── GDI32 32-bit ───

#[test]
fn gdi32_32_create_compatible_dc() {
    helpers::setup();
    let mut emu = emu32();
    let ret = helpers::call_winapi(&mut emu, Gdi32::CreateCompatibleDC, &[0]);
    assert_ne!(ret, 0, "32-bit CreateCompatibleDC returns non-zero handle");
}

#[test]
fn gdi32_32_create_compatible_bitmap() {
    helpers::setup();
    let mut emu = emu32();
    let hdc = helpers::call_winapi(&mut emu, Gdi32::CreateCompatibleDC, &[0]);
    let ret = helpers::call_winapi(&mut emu, Gdi32::CreateCompatibleBitmap, &[hdc, 640, 480]);
    assert_ne!(
        ret, 0,
        "32-bit CreateCompatibleBitmap returns non-zero handle"
    );
}

#[test]
fn gdi32_32_select_delete_object() {
    helpers::setup();
    let mut emu = emu32();
    let hdc = helpers::call_winapi(&mut emu, Gdi32::CreateCompatibleDC, &[0]);
    let brush = helpers::call_winapi(&mut emu, Gdi32::CreateSolidBrush, &[0xFF0000]);
    let old = helpers::call_winapi(&mut emu, Gdi32::SelectObject, &[hdc, brush]);
    assert_ne!(
        old, 0,
        "32-bit SelectObject returns non-zero previous object"
    );

    helpers::call_winapi(&mut emu, Gdi32::SelectObject, &[hdc, old]);
    let ret = helpers::call_winapi(&mut emu, Gdi32::DeleteObject, &[brush]);
    assert_eq!(ret, 1, "32-bit DeleteObject returns TRUE");
}

#[test]
fn window_and_display_dcs_keep_their_matching_release_operations() {
    for wide in [false, true] {
        let (mut emu, data) = helpers::prepare_winapi(wide);
        const UNKNOWN_DC: u64 = 0x1234_0001;
        const LAST_SAVED_DC: u64 = (-1_i32) as u64;
        assert_eq!(
            helpers::call_winapi_export(
                &mut emu,
                "gdi32.dll",
                "RestoreDC",
                &[UNKNOWN_DC, LAST_SAVED_DC]
            ),
            0
        );
        let hwnd = create_test_window(&mut emu, "paint test");
        for (name, args) in [
            ("GetDC", vec![hwnd]),
            ("GetWindowDC", vec![hwnd]),
            ("GetDCEx", vec![hwnd, 0, 0]),
        ] {
            let dc = helpers::call_winapi_export(&mut emu, "user32.dll", name, &args);
            assert_ne!(dc, 0, "{name}");
            assert_eq!(
                helpers::call_winapi_export(&mut emu, "gdi32.dll", "SaveDC", &[dc]),
                1
            );
            for expected in [1, 0] {
                assert_eq!(
                    helpers::call_winapi_export(
                        &mut emu,
                        "gdi32.dll",
                        "RestoreDC",
                        &[dc, LAST_SAVED_DC]
                    ),
                    expected
                );
            }
            assert_eq!(
                helpers::call_winapi_export(&mut emu, "gdi32.dll", "DeleteDC", &[dc]),
                0
            );
            assert_eq!(
                helpers::call_winapi_export(&mut emu, "user32.dll", "ReleaseDC", &[hwnd, dc]),
                1
            );
        }
        let dc = helpers::call_winapi_export(&mut emu, "user32.dll", "BeginPaint", &[hwnd, data]);
        assert_ne!(dc, 0);
        assert_eq!(emu.maps.read_dword(data), Some(dc as u32));
        assert_eq!(
            helpers::call_winapi_export(&mut emu, "user32.dll", "EndPaint", &[hwnd, data]),
            1
        );
        assert_eq!(
            helpers::call_winapi_export(&mut emu, "gdi32.dll", "SaveDC", &[dc]),
            0
        );
        emu.guest_windows.destroy(hwnd);
    }
}

#[test]
fn gdi32_32_create_font_a() {
    helpers::setup();
    let mut emu = emu32();
    let ret = helpers::call_winapi(
        &mut emu,
        Gdi32::CreateFontA,
        &[16, 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 0, 0, 0],
    );
    assert_ne!(ret, 0, "32-bit CreateFontA should return a non-zero handle");
}

// ─── Shell32 64-bit ───

// ─── Shell32 32-bit ───

// ─── GDI32 full pipeline (create, draw, cleanup) ───

#[test]
fn display_objects_and_saved_dc_can_be_released() {
    helpers::setup();
    let mut emu = emu64();

    let hdc = helpers::call_winapi(&mut emu, Gdi32::CreateCompatibleDC, &[0]);
    assert_ne!(hdc, 0);

    let hbmp = helpers::call_winapi(&mut emu, Gdi32::CreateCompatibleBitmap, &[hdc, 1024, 768]);
    assert_ne!(hbmp, 0);

    let old_obj = helpers::call_winapi(&mut emu, Gdi32::SelectObject, &[hdc, hbmp]);
    assert_ne!(old_obj, 0, "SelectObject returns non-zero previous object");

    helpers::call_winapi(&mut emu, Gdi32::SaveDC, &[hdc]);

    let brush = helpers::call_winapi(&mut emu, Gdi32::CreateSolidBrush, &[0xFF0000]);
    assert_ne!(brush, 0);

    let pen = helpers::call_winapi(&mut emu, Gdi32::CreatePen, &[0, 2, 0x00FF00]);
    assert_ne!(pen, 0);

    helpers::call_winapi(&mut emu, Gdi32::MoveToEx, &[hdc, 0, 0, 0]);
    helpers::call_winapi(&mut emu, Gdi32::RestoreDC, &[hdc, 1]);

    let del_brush = helpers::call_winapi(&mut emu, Gdi32::DeleteObject, &[brush]);
    assert_eq!(del_brush, 1);

    let del_pen = helpers::call_winapi(&mut emu, Gdi32::DeleteObject, &[pen]);
    assert_eq!(del_pen, 1);

    helpers::call_winapi(&mut emu, Gdi32::SelectObject, &[hdc, old_obj]);
    let del_bmp = helpers::call_winapi(&mut emu, Gdi32::DeleteObject, &[hbmp]);
    assert_eq!(del_bmp, 1);

    let del_dc = helpers::call_winapi(&mut emu, Gdi32::DeleteDC, &[hdc]);
    assert_eq!(del_dc, 1);
}

#[test]
fn message_box_consumes_only_available_guest_buttons_once() {
    let prompt = (MB_YESNOCANCEL | MB_DEFBUTTON3) as u64;
    for is64 in [false, true] {
        let (mut emu, _) = helpers::prepare_winapi(is64);
        let show = |emu: &mut Emu, api, style| {
            helpers::call_winapi_export(emu, "user32.dll", api, &[0, 0, 0, style])
        };
        emu.queue_message_box_response(IDYES);
        emu.queue_message_box_response(IDNO);
        assert_eq!(show(&mut emu, "MessageBoxW", MB_OK as u64), IDOK);
        assert_eq!(show(&mut emu, "MessageBoxA", prompt), IDYES);
        assert_eq!(show(&mut emu, "MessageBoxW", prompt), IDNO);
        assert_eq!(show(&mut emu, "MessageBoxW", prompt), IDCANCEL);
    }
}

#[test]
fn task_dialog_uses_only_offered_buttons_and_writes_one_int() {
    for is64 in [false, true] {
        let (mut emu, data) = prepare_winapi(is64);
        let title = data + 32;
        emu.maps.write_wide_string(title, "Question");
        let show = |emu: &mut Emu, flags: u32, output| {
            helpers::call_winapi(
                emu,
                ComCtl32::TaskDialog,
                &[0, 0, title, 0, 0, flags as u64, 0, output],
            )
        };
        let buttons = TDCBF_OK_BUTTON | TDCBF_CANCEL_BUTTON;
        emu.queue_message_box_response(IDCANCEL);
        emu.set_last_error(ERROR_ACCESS_DENIED);
        assert!(emu.maps.write_qword(data, u64::MAX));
        assert_eq!(show(&mut emu, 0, data), S_OK);
        assert_eq!(emu.maps.read_dword(data), Some(IDOK as u32));
        assert_eq!(emu.maps.read_dword(data + 4), Some(u32::MAX));
        assert_eq!(show(&mut emu, buttons, 1), HRESULT_E_INVALID_ARG);
        assert_eq!(show(&mut emu, buttons, data), S_OK);
        assert_eq!(emu.maps.read_dword(data), Some(IDCANCEL as u32));
        assert_eq!(show(&mut emu, buttons, data), S_OK);
        assert_eq!(emu.maps.read_dword(data), Some(IDOK as u32));
        assert_eq!(show(&mut emu, TDCBF_CLOSE_BUTTON, 0), S_OK);
        assert_eq!(emu.get_last_error(), ERROR_ACCESS_DENIED);
        for (flags, button) in [
            (TDCBF_YES_BUTTON, IDYES),
            (TDCBF_NO_BUTTON, IDNO),
            (TDCBF_RETRY_BUTTON, IDRETRY),
            (TDCBF_CLOSE_BUTTON, IDCLOSE),
        ] {
            assert_eq!(show(&mut emu, flags, data), S_OK);
            assert_eq!(emu.maps.read_dword(data), Some(button as u32));
        }
    }
}

#[test]
fn message_box_w_64() {
    helpers::setup();
    let mut emu = emu64();

    let text_addr = 0x100000u64;
    let caption_addr = 0x100100u64;
    emu.maps
        .create_map("msgbox_io", 0x100000, 0x1000, Permission::READ_WRITE)
        .unwrap();

    // Write L"Alert" as caption
    let caption: [u8; 12] = [b'A', 0, b'l', 0, b'e', 0, b'r', 0, b't', 0, 0, 0];
    for (i, &b) in caption.iter().enumerate() {
        emu.maps.write_byte(caption_addr + i as u64, b);
    }
    // Write L"OK" as text
    let text: [u8; 6] = [b'O', 0, b'K', 0, 0, 0];
    for (i, &b) in text.iter().enumerate() {
        emu.maps.write_byte(text_addr + i as u64, b);
    }

    let ret = helpers::call_winapi(
        &mut emu,
        User32::MessageBoxW,
        &[0, text_addr, caption_addr, 0],
    );
    assert_eq!(ret, 1, "MessageBoxW must return IDOK (1)");
}

#[test]
fn find_window_a_64() {
    helpers::setup();
    let mut emu = emu64();

    let class_addr = 0x100000u64;
    emu.maps
        .create_map("fw_io", 0x100000, 0x1000, Permission::READ_WRITE)
        .unwrap();
    emu.maps.write_string(class_addr, "Notepad");

    let ret = helpers::call_winapi(&mut emu, User32::FindWindowA, &[class_addr, 0]);
    assert_eq!(ret, 0, "FindWindowA must return NULL (window not found)");
}

#[test]
fn get_key_state_64() {
    helpers::setup();
    let mut emu = emu64();

    let ret = helpers::call_winapi(&mut emu, User32::GetKeyState, &[b'A' as u64]);
    assert_eq!(ret, 0, "GetKeyState must return 0 (not pressed)");

    let ret = helpers::call_winapi(&mut emu, User32::GetAsyncKeyState, &[0x41]);
    assert_eq!(ret, 0, "GetAsyncKeyState must return 0");
}

#[test]
fn input_idle_distinguishes_invalid_and_non_gui_processes() {
    for is64 in [false, true] {
        let (mut emu, _) = helpers::prepare_winapi(is64);
        for (process, error) in [
            (0, ERROR_INVALID_HANDLE),
            (NT_CURRENT_PROCESS, ERROR_NOT_GUI_PROCESS),
        ] {
            let result = helpers::call_winapi_export(
                &mut emu,
                "user32.dll",
                "WaitForInputIdle",
                &[process, 0],
            );
            assert_eq!(result, WAIT_FAILED);
            assert_eq!(emu.get_last_error(), error);
        }
    }
}

#[test]
fn input_blocking_belongs_to_the_guest_thread_until_release_or_exit() {
    for is64 in [false, true] {
        let (mut emu, _) = helpers::prepare_winapi(is64);
        let mut peer = emu.current_thread().clone();
        peer.id += 1;
        emu.threads.push(peer);
        emu.cfg.enable_threading = true;
        let block = |emu: &mut Emu, value| {
            helpers::call_winapi_export(emu, "user32.dll", "BlockInput", &[value])
        };
        assert_eq!(block(&mut emu, 1), 1);
        assert_eq!(block(&mut emu, 1), 0);
        emu.current_thread_id = 1;
        assert_eq!(block(&mut emu, 0), 0);
        assert_eq!(emu.get_last_error(), ERROR_ACCESS_DENIED);
        emu.current_thread_id = 0;
        assert_eq!(block(&mut emu, 0), 1);
        assert_eq!(block(&mut emu, 1), 1);
        helpers::call_winapi_export(&mut emu, "kernel32.dll", "ExitThread", &[0]);
        emu.current_thread_id = 1;
        assert_eq!(block(&mut emu, 1), 1);
    }
}

#[test]
fn keyboard_state_updates_only_the_guest_thread_buffer() {
    for is64 in [false, true] {
        let (mut emu, data) = helpers::prepare_winapi(is64);
        let lib = "user32.dll";
        emu.maps.fill_range(data, 0, 256);
        emu.maps.write_byte(data + 65, 0x81);
        assert_eq!(
            helpers::call_winapi_export(&mut emu, lib, "SetKeyboardState", &[data]),
            1
        );
        assert_eq!(
            helpers::call_winapi_export(&mut emu, lib, "GetKeyState", &[65]),
            0x8001
        );
        emu.maps.fill_range(data, 0xee, 257);
        assert_eq!(
            helpers::call_winapi_export(&mut emu, lib, "GetKeyboardState", &[data]),
            1
        );
        assert_eq!(emu.maps.read_byte(data + 65), Some(0x81));
        assert_eq!(emu.maps.read_byte(data + 256), Some(0xee));
    }
}

#[test]
fn virtual_key_variants_share_the_us_keyboard_profile() {
    const LAST_ERROR: u64 = 0xcccc;
    // B and Z catch the old linear A-Z scan-code approximation.
    let cases = [
        (b'B' as u32, MAPVK_VK_TO_VSC, 0x30),
        (b'Z' as u32, MAPVK_VK_TO_VSC_EX, 0x2c),
        (0x30, MAPVK_VSC_TO_VK, b'B' as u32),
        (0x2c, MAPVK_VSC_TO_VK_EX, b'Z' as u32),
        (b'A' as u32, MAPVK_VK_TO_CHAR, b'A' as u32),
        (VK_RETURN, MAPVK_VK_TO_VSC, 0x1c),
        (u32::MAX, MAPVK_VK_TO_VSC, 0),
        (b'A' as u32, u32::MAX, 0),
    ];
    for is64 in [false, true] {
        let (mut emu, _) = helpers::prepare_winapi(is64);
        for (api, extended) in [
            ("MapVirtualKeyA", false),
            ("MapVirtualKeyW", false),
            ("MapVirtualKeyExA", true),
            ("MapVirtualKeyExW", true),
        ] {
            for (code, kind, expected) in cases {
                let args = [code as u64, kind as u64, 0];
                emu.set_last_error(LAST_ERROR);
                assert_eq!(
                    helpers::call_winapi_export(
                        &mut emu,
                        "user32.dll",
                        api,
                        &args[..if extended { 3 } else { 2 }]
                    ),
                    expected as u64,
                    "{api}: {code:#x}, {kind}"
                );
                assert_eq!(emu.get_last_error(), LAST_ERROR);
            }
        }
    }
}

#[test]
fn shared_libraries_dispatch_named_imports_and_mapped_exports() {
    for is64 in [false, true] {
        for by_import in [true, false] {
            let (mut emu, data) = helpers::prepare_winapi(is64);
            let invoke = if by_import {
                helpers::call_winapi_import
            } else {
                helpers::call_winapi_export
            };
            // A fresh emulator has no entry in the export index on the named-import pass.
            let desktop = invoke(&mut emu, "user32.dll", "GetDesktopWindow", &[]);
            assert_ne!(desktop, 0);
            assert_eq!(invoke(&mut emu, "user32.dll", "IsWindow", &[desktop]), 1);
            let dc = invoke(&mut emu, "user32.dll", "GetDC", &[desktop]);
            assert_ne!(dc, 0);
            assert_eq!(
                invoke(&mut emu, "user32.dll", "ReleaseDC", &[desktop, dc]),
                1
            );
            assert_eq!(
                invoke(&mut emu, "ole32.dll", "CoTestCancel", &[]),
                RPC_E_CALL_COMPLETE
            );
            let bstr = invoke(&mut emu, "oleaut32.dll", "SysAllocStringLen", &[0, 3]);
            assert_ne!(bstr, 0);
            assert_eq!(
                invoke(&mut emu, "oleaut32.dll", "SysStringByteLen", &[bstr]),
                6
            );
            invoke(&mut emu, "oleaut32.dll", "SysFreeString", &[bstr]);
            assert_eq!(
                invoke(&mut emu, "crypt32.dll", "CertFreeCertificateContext", &[0]),
                1
            );
            assert_eq!(
                invoke(&mut emu, "bcrypt.dll", "BCryptGenRandom", &[0, data, 8, 0]),
                STATUS_INVALID_HANDLE
            );
            for (dll, api) in [
                ("cryptbase.dll", "SystemFunction036"),
                ("bcryptprimitives.dll", "ProcessPrng"),
            ] {
                assert_eq!(invoke(&mut emu, dll, api, &[data, 8]), 1);
                assert_eq!(invoke(&mut emu, dll, api, &[0, 8]), 0);
            }
            emu.maps.write_qword(data, u64::MAX);
            assert_eq!(
                invoke(&mut emu, "winmm.dll", "timeGetDevCaps", &[data, 8]),
                0
            );
            assert_eq!(emu.maps.read_dword(data), Some(1));
            assert_eq!(emu.maps.read_dword(data + 4), Some(1_000_000));
            assert_eq!(
                invoke(
                    &mut emu,
                    "advapi32.dll",
                    "AreAllAccessesGranted",
                    &[0x10, 0x20]
                ),
                0
            );
            assert_eq!(
                invoke(
                    &mut emu,
                    "advapi32.dll",
                    "AreAllAccessesGranted",
                    &[0x30, 0x20]
                ),
                1
            );
            emu.maps.write_string(data, "127.0.0.1");
            assert_eq!(
                invoke(&mut emu, "ws2_32.dll", "inet_addr", &[data]),
                0x0100_007f
            );
            emu.maps.write_wide_string(data, "folder");
            assert_eq!(
                invoke(&mut emu, "shlwapi.dll", "PathIsRelativeW", &[data]),
                1
            );
            assert_eq!(
                invoke(&mut emu, "dnsapi.dll", "DnsNameCompare_W", &[data, data]),
                1
            );
            let dc = invoke(&mut emu, "gdi32.dll", "CreateCompatibleDC", &[0]);
            assert_ne!(dc, 0);
            assert_eq!(invoke(&mut emu, "gdi32.dll", "GetDeviceCaps", &[dc, 14]), 1);
            assert_eq!(invoke(&mut emu, "gdi32.dll", "DeleteDC", &[dc]), 1);
            assert_eq!(invoke(&mut emu, "shell32.dll", "DllCanUnloadNow", &[]), 1);
            assert_eq!(
                invoke(&mut emu, "iphlpapi.dll", "GetIfTable", &[0, 0, 0]),
                ERROR_INVALID_PARAMETER
            );
            for (dll, open, close) in [
                ("wininet.dll", "InternetOpenW", "InternetCloseHandle"),
                ("winhttp.dll", "WinHttpOpen", "WinHttpCloseHandle"),
            ] {
                let session = invoke(&mut emu, dll, open, &[0, 0, 0, 0, 0]);
                assert_ne!(session, 0);
                assert_eq!(invoke(&mut emu, dll, close, &[session]), 1);
            }
            emu.set_api_mode(ApiMode::SimulateFail);
            assert_eq!(
                invoke(&mut emu, "urlmon.dll", "URLDownloadToFileW", &[0; 5]),
                E_NOTIMPL
            );
            emu.set_last_error(ERROR_ACCESS_DENIED);
            invoke(&mut emu, "comctl32.dll", "InitCommonControls", &[]);
            for (size, flags, expected) in [
                (8, ICC_WIN95_CLASSES, 1),
                (8, ICC_DATE_CLASSES | ICC_LINK_CLASS, 1),
                (7, ICC_WIN95_CLASSES, 0),
                (8, u32::MAX, 0),
            ] {
                assert!(emu.maps.write_dword(data, size));
                assert!(emu.maps.write_dword(data + 4, flags));
                assert_eq!(
                    invoke(&mut emu, "comctl32.dll", "InitCommonControlsEx", &[data]),
                    expected
                );
            }
            assert_eq!(
                invoke(&mut emu, "comctl32.dll", "InitCommonControlsEx", &[0]),
                0
            );
            for (name, result) in [
                ("IsAppThemed", 1),
                ("IsThemeActive", 1),
                ("GetThemeAppProperties", STAP_ALLOW_NONCLIENT as u64),
            ] {
                assert_eq!(invoke(&mut emu, "uxtheme.dll", name, &[]), result);
            }
            assert_eq!(emu.get_last_error(), ERROR_ACCESS_DENIED);
            let address = invoke(&mut emu, "gdiplus.dll", "GdipAlloc", &[16]);
            assert_ne!(address, 0);
            invoke(&mut emu, "gdiplus.dll", "GdipFree", &[address]);
        }
    }
}

#[test]
fn rectangle_geometry_uses_signed_coordinates_and_caller_buffers() {
    for is64 in [false, true] {
        let (mut emu, first) = helpers::prepare_winapi(is64);
        let second = first + 32;
        let output = second + 32;
        let mut call = |name: &str, args: &[u64]| {
            helpers::call_winapi_export(&mut emu, "user32.dll", name, args)
        };
        assert_eq!(
            call("SetRect", &[first, (-6_i32) as u64, (-4_i32) as u64, 4, 6]),
            1
        );
        assert_eq!(call("IsRectEmpty", &[first]), 0);
        for (x, y, inside) in [
            (-6_i32, -4_i32, 1),
            (0, 5, 1),
            (4, 0, 0),
            (0, 6, 0),
            (-7, 0, 0),
        ] {
            let point = (u64::from(y as u32) << i32::BITS) | u64::from(x as u32);
            let args = if is64 {
                vec![first, point]
            } else {
                vec![first, x as u64, y as u64]
            };
            assert_eq!(call("PtInRect", &args), inside);
        }
        assert_eq!(call("CopyRect", &[output, first]), 1);
        assert_eq!(call("EqualRect", &[first, output]), 1);
        assert_eq!(call("OffsetRect", &[output, 2, 3]), 1);
        assert_eq!(call("InflateRect", &[output, 2, 3]), 1);
        assert_eq!(
            call(
                "SetRect",
                &[second, (-6_i32) as u64, (-4_i32) as u64, 8, 12]
            ),
            1
        );
        assert_eq!(call("EqualRect", &[second, output]), 1);
        assert_eq!(call("SetRect", &[second, 0, (-4_i32) as u64, 4, 6]), 1);
        assert_eq!(call("IntersectRect", &[output, first, second]), 1);
        assert_eq!(call("EqualRect", &[second, output]), 1);
        assert_eq!(call("UnionRect", &[output, first, second]), 1);
        assert_eq!(call("EqualRect", &[first, output]), 1);
        assert_eq!(call("SubtractRect", &[output, output, second]), 1);
        assert_eq!(
            call("SetRect", &[second, (-6_i32) as u64, (-4_i32) as u64, 0, 6]),
            1
        );
        assert_eq!(call("EqualRect", &[second, output]), 1);
        assert_eq!(call("SubtractRect", &[output, output, first]), 0);
        assert_eq!(call("SetRectEmpty", &[first]), 1);
        assert_eq!(call("EqualRect", &[first, output]), 1);
    }
}

#[test]
fn title_queries_use_the_window_and_respect_guest_capacity() {
    for is64 in [false, true] {
        let (mut emu, data) = prepare_winapi(is64);
        let hwnd = create_test_window(&mut emu, "Initial");
        let dll = "user32.dll";
        let buffer = data + 64;
        emu.maps.write_wide_string(data, "café");
        assert_eq!(call(&mut emu, dll, "SetWindowTextW", &[hwnd, data]), 1);
        assert!(emu.maps.write_dword(buffer, u32::MAX));
        // An x64 caller may leave live values in unused argument registers.
        let args = if is64 {
            vec![hwnd, buffer, 4]
        } else {
            vec![hwnd]
        };
        assert_eq!(call(&mut emu, dll, "GetWindowTextLengthA", &args), 4);
        assert_eq!(emu.maps.read_dword(buffer), Some(u32::MAX));
        assert_eq!(call(&mut emu, dll, "GetWindowTextA", &[hwnd, buffer, 3]), 2);
        assert_eq!(&*emu.maps.read_bytes(buffer, 4), b"ca\0\xff");
        assert_eq!(call(&mut emu, dll, "GetWindowTextW", &[hwnd, buffer, 5]), 4);
        assert_eq!(emu.maps.read_wide_string(buffer), "café");
        assert!(emu.guest_windows.destroy(hwnd));
        assert_eq!(call(&mut emu, dll, "GetWindowTextLengthW", &[hwnd]), 0);
        assert_eq!(emu.get_last_error(), ERROR_INVALID_WINDOW_HANDLE);
    }
}

#[test]
fn shell_item_ids_traverse_and_clone_guest_records() {
    for is64 in [false, true] {
        let (mut emu, data) = prepare_winapi(is64);
        let lib = "shell32.dll";
        let list = [3, 0, 0x41, 4, 0, 0x42, 0x43, 0, 0];
        assert!(emu.maps.write_bytes(data, &list));
        assert_eq!(call(&mut emu, lib, "ILGetSize", &[data]), 9);
        assert_eq!(call(&mut emu, lib, "ILGetNext", &[data]), data + 3);
        assert_eq!(call(&mut emu, lib, "ILGetNext", &[data + 7]), 0);
        assert_eq!(call(&mut emu, lib, "ILFindLastID", &[data]), data + 3);
        let first = call(&mut emu, lib, "ILCloneFirst", &[data]);
        assert_ne!(first, 0);
        assert_eq!(call(&mut emu, lib, "ILFindChild", &[first, data]), data + 3);
        let copy = call(&mut emu, lib, "ILCombine", &[first, data + 3]);
        assert_ne!(copy, 0);
        assert_eq!(emu.maps.read_bytes(copy, list.len()).as_ref(), &list);
        assert_eq!(call(&mut emu, lib, "ILRemoveLastID", &[copy]), 1);
        assert_eq!(call(&mut emu, lib, "ILGetSize", &[copy]), 5);
        assert_eq!(call(&mut emu, lib, "ILGetSize", &[data]), 9);
        call(&mut emu, lib, "ILFree", &[first]);
        call(&mut emu, lib, "SHFree", &[copy]);
        assert!(emu.maps.write_word(data, 1));
        assert_eq!(call(&mut emu, lib, "ILGetSize", &[data]), 0);
    }
}

fn create_test_window(emu: &mut Emu, title: &str) -> u64 {
    emu.guest_windows
        .insert(Window {
            style: 0,
            extended_style: 0,
            instance: 0,
            user_data: 0,
            window_procedure: None,
            dialog: None,
            parent: 0,
            owner: 0,
            class: "STATIC".into(),
            title: title.into(),
            thread: emu.current_thread().id,
            process: 1,
            control_id: 0,
            enabled: true,
            wide: true,
            bounds: [0; 4],
            menu: 0,
        })
        .unwrap()
}

#[test]
fn owned_windows_stay_top_level_until_the_owner_is_destroyed() {
    let invoke = helpers::call_winapi;
    for is64 in [false, true] {
        let (mut emu, name) = prepare_winapi(is64);
        emu.set_api_mode(ApiMode::Strict);
        let owner = create_test_window(&mut emu, "owner");
        emu.maps.write_string(name, "Static");
        let create = |emu: &mut Emu, style: u32, parent| {
            invoke(
                emu,
                User32::CreateWindowExA,
                &[0, name, 0, style as u64, 0, 0, 20, 20, parent, 0, 0, 0],
            )
        };
        let child = create(&mut emu, WS_CHILD, owner);
        let owned = create(&mut emu, 0, child);
        let popup = create(&mut emu, WS_POPUP, owned);
        let nested = create(&mut emu, WS_CHILD, popup);
        assert!([child, owned, popup, nested].into_iter().all(|h| h != 0));
        let query = if is64 {
            User32::GetWindowLongPtrW
        } else {
            User32::GetWindowLongW
        };
        for (hwnd, parent, relation, expected_owner) in [
            (child, owner, owner, 0),
            (owned, 0, owner, owner),
            (popup, owned, owned, owned),
            (nested, popup, popup, 0),
        ] {
            assert_eq!(invoke(&mut emu, User32::GetParent, &[hwnd]), parent);
            assert_eq!(
                invoke(&mut emu, query, &[hwnd, GWLP_HWNDPARENT as u64]),
                relation
            );
            assert_eq!(
                invoke(&mut emu, User32::GetWindow, &[hwnd, GW_OWNER as u64]),
                expected_owner
            );
        }
        assert_eq!(invoke(&mut emu, User32::IsChild, &[owner, owned]), 0);
        assert_eq!(emu.guest_windows.enumerate(owner), [child]);
        assert_eq!(emu.guest_windows.enumerate(0), [owner, owned, popup]);
        assert_eq!(
            invoke(&mut emu, User32::GetAncestor, &[nested, GA_ROOT as u64]),
            popup
        );
        assert_eq!(
            invoke(
                &mut emu,
                User32::GetAncestor,
                &[nested, GA_ROOTOWNER as u64]
            ),
            owned
        );
        assert_eq!(
            invoke(&mut emu, User32::GetAncestor, &[owned, GA_PARENT as u64]),
            DESKTOP_WINDOW
        );
        assert_eq!(invoke(&mut emu, User32::SetParent, &[owner, nested]), 0);
        assert_eq!(emu.get_last_error(), ERROR_INVALID_PARAMETER);
        let mut emu = roundtrip_snapshot(&emu);
        assert_eq!(invoke(&mut emu, User32::DestroyWindow, &[child]), 1);
        assert_eq!(invoke(&mut emu, User32::IsWindow, &[owned]), 1);
        assert_eq!(invoke(&mut emu, User32::DestroyWindow, &[owner]), 1);
        for hwnd in [owned, popup, nested] {
            assert_eq!(invoke(&mut emu, User32::IsWindow, &[hwnd]), 0);
        }
        assert_eq!(create(&mut emu, 0, owner), 0);
        assert_eq!(emu.get_last_error(), ERROR_INVALID_WINDOW_HANDLE);
    }
}

#[test]
fn button_setstyle_changes_only_the_button_type_for_both_encodings() {
    let invoke = helpers::call_winapi;
    for is64 in [false, true] {
        let (mut emu, name) = prepare_winapi(is64);
        emu.set_api_mode(ApiMode::Strict);
        let parent = create_test_window(&mut emu, "parent");
        emu.maps.write_wide_string(name, "bUtToN");
        let flags = WS_CHILD | WS_TABSTOP | BS_FLAT;
        let style = flags | BS_DEFPUSHBUTTON;
        let button = invoke(
            &mut emu,
            User32::CreateWindowExW,
            &[0, name, 0, style as u64, 0, 0, 30, 30, parent, 1, 0, 0],
        );
        assert_ne!(button, 0);
        for (send, kind, redraw) in [
            (User32::SendMessageW, BS_PUSHBUTTON, 1),
            (User32::SendMessageA, BS_DEFPUSHBUTTON, 0),
        ] {
            let style = kind | WS_DISABLED | BS_MULTILINE;
            assert_eq!(
                invoke(
                    &mut emu,
                    send,
                    &[button, BM_SETSTYLE as u64, style as u64, redraw]
                ),
                0
            );
            assert_eq!(
                invoke(
                    &mut emu,
                    User32::GetWindowLongW,
                    &[button, GWL_STYLE as u64]
                ),
                (flags | kind) as u64
            );
        }
        assert_eq!(
            invoke(
                &mut emu,
                User32::SendMessageA,
                &[0, BM_SETSTYLE as u64, 0, 1]
            ),
            0
        );
        assert_eq!(emu.get_last_error(), ERROR_INVALID_WINDOW_HANDLE);
        let msg = name + 128;
        assert_eq!(
            invoke(
                &mut emu,
                User32::PostMessageA,
                &[button, BM_SETSTYLE as u64, BS_PUSHBUTTON as u64, 0]
            ),
            1
        );
        assert_eq!(
            invoke(
                &mut emu,
                User32::PeekMessageW,
                &[msg, button, 0, 0, PM_REMOVE as u64]
            ),
            1
        );
        assert_eq!(invoke(&mut emu, User32::DispatchMessageW, &[msg]), 0);
        assert_eq!(
            invoke(
                &mut emu,
                User32::GetWindowLongW,
                &[button, GWL_STYLE as u64]
            ),
            flags as u64
        );
        helpers::with_winapi_args(
            &mut emu,
            |emu| User32::SendMessageW.invoke(emu),
            &[parent, BM_SETSTYLE as u64, BS_DEFPUSHBUTTON as u64, 0],
        );
        assert!(emu.api_policy.stopped());
        assert_eq!(emu.guest_windows.get(parent).unwrap().style, 0);
    }
}

#[test]
fn dialog_focus_follows_explicit_and_relative_navigation() {
    const BUTTON: u16 = 0x80;
    const EDIT: u16 = 0x81;
    const DEFAULT_ID: u16 = 1;
    const OTHER_ID: u16 = 2;
    const DISABLED_ID: u16 = 3;
    const EDIT_ID: u16 = 4;
    let controls = [
        (DEFAULT_ID, BUTTON, BS_DEFPUSHBUTTON),
        (OTHER_ID, BUTTON, BS_PUSHBUTTON),
        (DISABLED_ID, BUTTON, WS_DISABLED),
        (EDIT_ID, EDIT, 0),
    ];
    let mut template = Vec::from(WS_POPUP.to_le_bytes());
    template.extend(0u32.to_le_bytes());
    template.extend(
        [controls.len() as u16, 0, 0, 100, 60, 0, 0, 0]
            .into_iter()
            .flat_map(u16::to_le_bytes),
    );
    for (id, class, flags) in controls {
        template.resize(template.len().next_multiple_of(4), 0);
        template.extend((WS_VISIBLE | WS_CHILD | WS_TABSTOP | flags).to_le_bytes());
        template.extend(0u32.to_le_bytes());
        template.extend(
            [0, 0, 10, 10, id, u16::MAX, class, 0, 0]
                .into_iter()
                .flat_map(u16::to_le_bytes),
        );
    }
    let invoke = helpers::call_winapi;
    for is64 in [false, true] {
        let (mut emu, data) = prepare_winapi(is64);
        emu.set_api_mode(ApiMode::Strict);
        let owner = create_test_window(&mut emu, "owner");
        assert!(emu.maps.write_bytes(data, &template));
        let dialog = invoke(
            &mut emu,
            User32::CreateDialogIndirectParamW,
            &[0, data, owner, 0, 0],
        );
        assert_ne!(dialog, 0);
        assert_eq!(invoke(&mut emu, User32::GetParent, &[dialog]), owner);
        let [first, second, _, edit] =
            controls.map(|(id, _, _)| invoke(&mut emu, User32::GetDlgItem, &[dialog, id as u64]));
        assert_eq!(
            invoke(&mut emu, User32::GetNextDlgTabItem, &[dialog, second, 0]),
            edit
        );
        assert_eq!(
            invoke(&mut emu, User32::GetNextDlgTabItem, &[dialog, first, 1]),
            edit
        );
        for (send, wparam, lparam, focus, highlighted) in [
            (User32::SendMessageW, second, 1, second, second),
            (User32::SendMessageA, 0, 0, edit, first),
            (User32::SendMessageW, 0, 0, first, first),
            (User32::SendMessageA, 1, 0, edit, first),
        ] {
            assert_eq!(
                invoke(
                    &mut emu,
                    send,
                    &[dialog, WM_NEXTDLGCTL as u64, wparam, lparam]
                ),
                1
            );
            assert_eq!(invoke(&mut emu, User32::GetFocus, &[]), focus);
            for hwnd in [first, second] {
                let style = invoke(&mut emu, User32::GetWindowLongW, &[hwnd, GWL_STYLE as u64]);
                let kind = if hwnd == highlighted {
                    BS_DEFPUSHBUTTON
                } else {
                    BS_PUSHBUTTON
                };
                assert_eq!(style as u32 & BS_TYPEMASK, kind);
            }
            assert_eq!(
                invoke(&mut emu, send, &[dialog, DM_GETDEFID as u64, 0, 0]),
                (DC_HASDEFID as u64) << 16 | DEFAULT_ID as u64
            );
        }
        assert_eq!(
            invoke(
                &mut emu,
                User32::SendMessageW,
                &[dialog, DM_SETDEFID as u64, OTHER_ID as u64, 0]
            ),
            1
        );
        assert_eq!(
            invoke(
                &mut emu,
                User32::SendMessageA,
                &[dialog, DM_GETDEFID as u64, 0, 0]
            ),
            (DC_HASDEFID as u64) << u16::BITS | OTHER_ID as u64
        );
        assert_eq!(invoke(&mut emu, User32::GetFocus, &[]), edit);
        for (hwnd, kind) in [(first, BS_PUSHBUTTON), (second, BS_DEFPUSHBUTTON)] {
            let style = invoke(&mut emu, User32::GetWindowLongW, &[hwnd, GWL_STYLE as u64]);
            assert_eq!(style as u32 & BS_TYPEMASK, kind);
        }
        assert_eq!(invoke(&mut emu, User32::DestroyWindow, &[owner]), 1);
        assert_eq!(invoke(&mut emu, User32::GetFocus, &[]), 0);
        assert!(!emu.guest_windows.contains(dialog));
    }
}

#[test]
fn list_view_messages_share_columns_between_ansi_and_unicode() {
    let invoke = helpers::call_winapi;
    for is64 in [false, true] {
        let (mut emu, data) = prepare_winapi(is64);
        emu.set_api_mode(ApiMode::Strict);
        let parent = create_test_window(&mut emu, "parent");
        emu.maps.write_string(data, "SysListView32");
        let create_list = |emu: &mut Emu, id: u64, style: u32| {
            invoke(
                emu,
                User32::CreateWindowExA,
                &[
                    0,
                    data,
                    0,
                    (WS_CHILD | LVS_REPORT | style) as u64,
                    0,
                    0,
                    100,
                    40,
                    parent,
                    id,
                    0,
                    0,
                ],
            )
        };
        let list = create_list(&mut emu, 1, 0);
        let virtual_list = create_list(&mut emu, 2, LVS_OWNERDATA);
        assert_ne!(list, virtual_list);
        let column = data + 128;
        let text = data + 256;
        let width = column + 8;
        let pointer = column + if is64 { 16 } else { 12 };
        let capacity = pointer + pointer_size(&emu);
        let subitem = capacity + 4;
        let send = |emu: &mut Emu, message: u32, index, value| {
            invoke(
                emu,
                User32::SendMessageW,
                &[list, message as u64, index, value],
            )
        };
        assert_eq!(send(&mut emu, LVM_GETITEMCOUNT, 0, 0), 0);
        // Preallocation is only a hint for ordinary list views.
        assert_eq!(send(&mut emu, LVM_SETITEMCOUNT, 123, 0), 1);
        assert_eq!(send(&mut emu, LVM_GETITEMCOUNT, 0, 0), 0);
        let owner_data = |emu: &mut Emu, message: u32, count| {
            invoke(
                emu,
                User32::SendMessageA,
                &[virtual_list, message as u64, count, 0],
            )
        };
        assert_eq!(owner_data(&mut emu, LVM_SETITEMCOUNT, 123), 1);
        assert_eq!(owner_data(&mut emu, LVM_SETITEMCOUNT, u32::MAX as u64), 0);
        assert_eq!(owner_data(&mut emu, LVM_GETITEMCOUNT, 0), 123);
        assert_eq!(send(&mut emu, LVM_GETITEMCOUNT, 0, 0), 0);
        assert!(
            emu.maps
                .write_dword(column, LVCF_TEXT | LVCF_WIDTH | LVCF_SUBITEM)
        );
        assert!(emu.maps.write_dword(width, 120));
        assert!(emu.maps.write_dword(subitem, 3));
        assert!(write_pointer(&mut emu, pointer, text));
        emu.maps.write_string(text, "Name");
        assert_eq!(send(&mut emu, LVM_INSERTCOLUMNA, 0, column), 0);
        emu.maps.write_wide_string(text, "Value");
        emu.maps.write_dword(width, 70);
        assert_eq!(
            invoke(
                &mut emu,
                User32::SendMessageA,
                &[list, LVM_INSERTCOLUMNW as u64, 4, column]
            ),
            1
        );
        let failure = if is64 { u64::MAX } else { u32::MAX as u64 };
        assert_eq!(send(&mut emu, LVM_INSERTCOLUMNA, u64::MAX, column), failure);
        assert!(write_pointer(&mut emu, pointer, u64::MAX));
        assert_eq!(send(&mut emu, LVM_INSERTCOLUMNA, 0, column), failure);
        assert_eq!(send(&mut emu, LVM_GETCOLUMNWIDTH, 0, 0), 120);
        let colors = [
            (LVM_SETBKCOLOR, LVM_GETBKCOLOR, 0x00ff_ffff, 0),
            (LVM_SETTEXTCOLOR, LVM_GETTEXTCOLOR, CLR_DEFAULT, 0xff00),
            (LVM_SETTEXTBKCOLOR, LVM_GETTEXTBKCOLOR, CLR_DEFAULT, 0xff),
        ];
        for (set, get, initial, color) in colors {
            assert_eq!(send(&mut emu, get, 0, 0), initial as u64);
            assert_eq!(send(&mut emu, set, 0, color), 1);
        }
        let mut emu = roundtrip_snapshot(&emu);
        assert!(write_pointer(&mut emu, pointer, text));
        emu.maps.write_dword(capacity, 4);
        emu.maps.write_dword(subitem, 0);
        emu.maps.write_dword(text + 8, u32::MAX);
        for (_, get, _, color) in colors {
            assert_eq!(send(&mut emu, get, 0, 0), color);
        }
        assert_eq!(send(&mut emu, LVM_GETCOLUMNW, 0, column), 1);
        assert_eq!(emu.maps.read_wide_string(text), "Nam");
        assert_eq!(emu.maps.read_dword(text + 8), Some(u32::MAX));
        assert_eq!(emu.maps.read_dword(subitem), Some(3));
        emu.maps
            .write_dword(column, LVCF_TEXT | LVCF_WIDTH | LVCF_SUBITEM);
        emu.maps.write_dword(width, u32::MAX);
        write_pointer(&mut emu, pointer, u64::MAX);
        assert_eq!(send(&mut emu, LVM_GETCOLUMNA, 0, column), 0);
        assert_eq!(emu.maps.read_dword(width), Some(u32::MAX));
        write_pointer(&mut emu, pointer, text);
        assert_eq!(send(&mut emu, LVM_DELETECOLUMN, 0, 0), 1);
        emu.maps.write_dword(capacity, 8);
        assert_eq!(send(&mut emu, LVM_GETCOLUMNA, 0, column), 1);
        assert_eq!(emu.maps.read_string(text), "Value");
        assert_eq!(emu.maps.read_dword(width), Some(70));
        assert_eq!(send(&mut emu, LVM_GETCOLUMNA, 1, column), 0);
        assert_eq!(
            send(
                &mut emu,
                LVM_SETEXTENDEDLISTVIEWSTYLE,
                0,
                LVS_EX_FULLROWSELECT as u64
            ),
            0
        );
        assert_eq!(
            send(
                &mut emu,
                LVM_SETEXTENDEDLISTVIEWSTYLE,
                LVS_EX_GRIDLINES as u64,
                LVS_EX_GRIDLINES as u64
            ),
            LVS_EX_FULLROWSELECT as u64
        );
        assert_eq!(
            send(&mut emu, LVM_GETEXTENDEDLISTVIEWSTYLE, 0, 0),
            (LVS_EX_GRIDLINES | LVS_EX_FULLROWSELECT) as u64
        );
        assert_eq!(invoke(&mut emu, User32::DestroyWindow, &[parent]), 1);
    }
}

#[test]
fn progress_messages_share_a_bounded_range_and_position() {
    const RANGE_MAX: u64 = 30_000;
    const MIN: u64 = 10;
    const MAX: u64 = 100;
    for is64 in [false, true] {
        let (mut emu, data) = prepare_winapi(is64);
        emu.set_api_mode(ApiMode::Strict);
        let parent = create_test_window(&mut emu, "parent");
        emu.maps.write_string(data, "msctls_progress32");
        let bar = helpers::call_winapi(
            &mut emu,
            User32::CreateWindowExA,
            &[0, data, 0, WS_CHILD as u64, 0, 0, 100, 8, parent, 1, 0, 0],
        );
        let send = |emu: &mut Emu, message: u32, wparam, lparam| {
            helpers::call_winapi(
                emu,
                User32::SendMessageW,
                &[bar, message as u64, wparam, lparam],
            )
        };
        assert_eq!(send(&mut emu, PBM_SETRANGE, 0, RANGE_MAX << 16), MAX << 16);
        assert_eq!(send(&mut emu, PBM_SETRANGE32, MIN, MAX), RANGE_MAX << 16);
        assert_eq!(send(&mut emu, PBM_GETRANGE, 1, data), MIN);
        assert_eq!(emu.maps.read_dword(data), Some(MIN as u32));
        assert_eq!(emu.maps.read_dword(data + 4), Some(MAX as u32));
        assert_eq!(send(&mut emu, PBM_SETPOS, 99, 0), MIN);
        assert_eq!(send(&mut emu, PBM_STEPIT, 0, 0), 99);
        assert_eq!(send(&mut emu, PBM_DELTAPOS, -20i64 as u64, 0), 19);
        assert_eq!(send(&mut emu, PBM_SETSTEP, -2i64 as u64, 0), 10);
        assert_eq!(send(&mut emu, PBM_STEPIT, 0, 0), MIN);
        assert_eq!(send(&mut emu, PBM_GETPOS, 0, 0), 98);
        let step = if is64 {
            -2i64 as u64
        } else {
            (u32::MAX - 1) as u64
        };
        assert_eq!(send(&mut emu, PBM_GETSTEP, 0, 0), step);
        assert_eq!(send(&mut emu, PBM_SETPOS, MAX + 1, 0), 98);
        assert_eq!(send(&mut emu, PBM_GETPOS, 0, 0), MAX);
        for (set, get, color) in [
            (PBM_SETBARCOLOR, PBM_GETBARCOLOR, 0xff00),
            (PBM_SETBKCOLOR, PBM_GETBKCOLOR, 0xff),
        ] {
            assert_eq!(send(&mut emu, set, 0, color), CLR_DEFAULT as u64);
            assert_eq!(send(&mut emu, get, 0, 0), color);
            assert_eq!(send(&mut emu, set, 0, CLR_DEFAULT as u64), color);
        }
        assert_eq!(
            helpers::call_winapi(&mut emu, User32::DestroyWindow, &[parent]),
            1
        );
        assert!(!emu.guest_windows.contains(bar));
    }
}

#[test]
fn oem_and_window_handles_keep_guest_data_isolated() {
    let lib = "user32.dll";
    for is64 in [false, true] {
        let (mut emu, data) = prepare_winapi(is64);
        let out = data + 64;
        emu.maps.write_wide_string(data, "é");
        emu.maps.write_dword(out, u32::MAX);
        assert_eq!(call(&mut emu, lib, "CharToOemW", &[data, out]), 1);
        assert_eq!(emu.maps.read_bytes(out, 3).as_ref(), &[0x82, 0, 0xff]);
        assert_eq!(call(&mut emu, lib, "OemToCharBuffW", &[out, data, 1]), 1);
        assert_eq!(emu.maps.read_word(data), Some('é' as u16));

        let parent = create_test_window(&mut emu, "parent");
        emu.maps.write_wide_string(data, "STATIC");
        let child = call(
            &mut emu,
            lib,
            "CreateWindowExW",
            &[0, data, 0, WS_CHILD.into(), 0, 0, 0, 0, parent, 17, 0, 0],
        );
        assert_ne!(child, 0);
        assert_eq!(call(&mut emu, lib, "GetParent", &[child]), parent);
        assert_eq!(call(&mut emu, lib, "SetParent", &[parent, child]), 0);
        assert_eq!(call(&mut emu, lib, "IsChild", &[parent, child]), 1);
        assert_eq!(call(&mut emu, lib, "GetDlgItem", &[parent, 17]), child);
        assert_eq!(call(&mut emu, lib, "EnableWindow", &[child, 0]), 0);
        assert_eq!(call(&mut emu, lib, "IsWindowEnabled", &[child]), 0);
        assert_eq!(call(&mut emu, lib, "EnableWindow", &[child, 1]), 1);
        emu.maps.write_qword(out, u64::MAX);
        call(&mut emu, lib, "GetWindowThreadProcessId", &[child, out]);
        assert_ne!(emu.maps.read_dword(out), Some(u32::MAX));
        assert_eq!(emu.maps.read_dword(out + 4), Some(u32::MAX));
        let (mut other, _) = prepare_winapi(is64);
        assert_eq!(call(&mut other, lib, "IsWindow", &[child]), 0);
        assert_eq!(call(&mut emu, lib, "DestroyWindow", &[parent]), 1);
        assert_eq!(call(&mut emu, lib, "IsWindow", &[child]), 0);
    }
}

#[test]
fn web_links_without_a_guest_browser_report_no_association() {
    for is64 in [false, true] {
        let (mut emu, path) = prepare_winapi(is64);
        for (api, url) in [
            ("ShellExecuteA", "http://example.invalid/"),
            ("ShellExecuteW", "HTTPS://example.invalid/"),
        ] {
            if api.ends_with('W') {
                emu.maps.write_wide_string(path, url);
            } else {
                emu.maps.write_string(path, url);
            }
            assert_eq!(
                call(&mut emu, "shell32.dll", api, &[0, 0, path, 0, 0, 1]),
                SE_ERR_NOASSOC
            );
            assert_eq!(emu.get_last_error(), ERROR_NO_ASSOCIATION);
        }
    }
}

#[test]
fn unsupported_shell_launch_does_not_report_a_started_process() {
    for is64 in [false, true] {
        let (mut emu, path) = prepare_winapi(is64);
        emu.maps.write_wide_string(path, "notepad.exe");
        emu.set_api_mode(ApiMode::SimulateFail);
        let result = call(
            &mut emu,
            "shell32.dll",
            "ShellExecuteW",
            &[0, 0, path, 0, 0, 1],
        );
        assert!(result <= 32);
    }
}

#[test]
fn shell_folder_queries_share_paths_and_respect_the_output_contract() {
    for is64 in [false, true] {
        let (mut emu, id) = prepare_winapi(is64);
        let (output, pointer) = (id + 32, id + 512);
        emu.maps
            .write_bytes(id, &FOLDER_ID_LOCAL_APP_DATA.to_le_bytes());
        let dll = "shell32.dll";
        for (index, root) in [(2, r"C:\"), (25, r"Z:\")] {
            emu.maps.write_wide_string(output, root);
            let expected = call(&mut emu, "kernel32.dll", "GetDriveTypeW", &[output]);
            assert_eq!(call(&mut emu, dll, "DriveType", &[index]), expected);
            assert_eq!(call(&mut emu, dll, "RealDriveType", &[index, 0]), expected);
        }

        assert_eq!(
            call(&mut emu, dll, "SHGetKnownFolderPath", &[id, 0, 0, pointer]),
            S_OK
        );
        let allocated = read_pointer(&emu, pointer).unwrap();
        let path = emu.maps.read_wide_string(allocated);
        assert!(path.ends_with(r"\AppData\Local"));
        emu.maps.write_word(output, 0xabcd);
        assert_eq!(
            call(&mut emu, dll, "SHGetFolderPathEx", &[id, 0, 0, output, 1]),
            HRESULT_INSUFFICIENT_BUFFER
        );
        assert_eq!(emu.maps.read_word(output), Some(0xabcd));
        assert_eq!(
            call(&mut emu, dll, "SHGetFolderPathEx", &[id, 0, 0, output, 128]),
            S_OK
        );
        assert_eq!(emu.maps.read_wide_string(output), path);
        call(&mut emu, "ole32.dll", "CoTaskMemFree", &[allocated]);
    }
}

#[test]
fn shell_argument_array_uses_guest_pointers_and_local_free() {
    for is64 in [false, true] {
        let (mut emu, line) = prepare_winapi(is64);
        let count = line + 512;
        emu.maps
            .write_wide_string(line, r#""a b.exe" "two words" "" tail"#);
        let array = call(
            &mut emu,
            "shell32.dll",
            "CommandLineToArgvW",
            &[line, count],
        );
        assert_ne!(array, 0);
        assert_eq!(emu.maps.read_dword(count), Some(4));
        let width = pointer_size(&emu);
        for (index, expected) in ["a b.exe", "two words", "", "tail"].iter().enumerate() {
            let pointer = read_pointer(&emu, array + index as u64 * width).unwrap();
            assert_eq!(&emu.maps.read_wide_string(pointer), expected);
        }
        assert_eq!(read_pointer(&emu, array + 4 * width), Some(0));
        assert_eq!(call(&mut emu, "kernel32.dll", "LocalFree", &[array]), 0);
    }
}

#[test]
fn failed_enumeration_callbacks_do_not_return_false_to_the_guest() {
    const CALLBACK: u64 = 0x2800_0000;
    for is64 in [false, true] {
        for (export, args) in [
            (User32::EnumWindows, &[CALLBACK, 0][..]),
            (User32::EnumChildWindows, &[0, CALLBACK, 0]),
            (User32::EnumDisplayMonitors, &[0, 0, CALLBACK, 0]),
        ] {
            let (mut emu, _) = prepare_winapi(is64);
            create_test_window(&mut emu, "Callback test");
            // Refuse the nested call before any callback instruction runs.
            emu.call_depth = u32::MAX;
            helpers::with_winapi_args(&mut emu, |emu| export.invoke(emu), args);
            let outcome = emu.api_policy.last_outcome.as_ref().unwrap();
            assert_eq!(outcome.call.name, export.name);
            assert_eq!(
                outcome.disposition,
                ApiDisposition::Stopped(ApiStopReason::CallbackFailed)
            );
            assert_eq!(emu.sp(), outcome.call.stack_pointer);
            assert!(!emu.process_terminated);
        }
    }
}

#[test]
fn display_enumeration_calls_back_with_the_primary_monitor_and_clip() {
    const CALLBACK: u64 = 0x2800_0000;
    const SCREEN: [i32; 4] = [0, 0, 1920, 1080];
    for is64 in [true, false] {
        let (mut emu, data) = prepare_winapi(is64);
        emu.set_api_mode(ApiMode::SimulateSuccess);
        emu.maps
            .create_map(
                "monitor_callback",
                CALLBACK,
                0x1000,
                Permission::READ_WRITE_EXECUTE,
            )
            .unwrap();
        // MONITORENUMPROC returns with RET on x64 and RET 16 on x86.
        let ret: &[u8] = if is64 { &[0xc3] } else { &[0xc2, 16, 0] };
        emu.maps.write_bytes(CALLBACK, ret);
        emu.set_pc(CALLBACK + 0x80);
        let point_args: &[u64] = if is64 { &[0, 0] } else { &[0, 0, 0] };
        let monitor =
            helpers::call_winapi_export(&mut emu, "user32.dll", "MonitorFromPoint", point_args);
        assert_ne!(monitor, 0);

        for (clip, expected, more) in [
            (None, Some(SCREEN), true),
            (Some([-5, 2, 9, 7]), Some([0, 2, 9, 7]), true),
            (Some([-5, 0, 0, 7]), None, true),
            (None, Some(SCREEN), false),
        ] {
            let clip_ptr = clip.map_or(0, |edges: [i32; 4]| {
                let addr = data + 16;
                assert!(
                    emu.maps
                        .write_bytes(addr, edges.map(i32::to_le_bytes).as_flattened())
                );
                addr
            });
            emu.maps.write_dword(data, 0);
            emu.set_hook_on_pre_instruction(move |emu, pc, _, _| {
                if pc == CALLBACK {
                    let [handle, dc, rect, context] = if is64 {
                        let r = emu.regs();
                        [r.rcx, r.rdx, r.r8, r.r9]
                    } else {
                        [4, 8, 12, 16].map(|offset| {
                            emu.maps
                                .read_dword(emu.sp() + offset)
                                .map(u64::from)
                                .unwrap()
                        })
                    };
                    assert_eq!((handle, dc, context), (monitor, 0, data));
                    let edges = [0, 4, 8, 12]
                        .map(|offset| emu.maps.read_dword(rect + offset).unwrap() as i32);
                    assert_eq!(Some(edges), expected);
                    let count = emu.maps.read_dword(context).unwrap();
                    emu.maps.write_dword(context, count + 1);
                    emu.regs_mut().rax = u64::from(more);
                }
                true
            });
            let result = helpers::call_winapi_export(
                &mut emu,
                "user32.dll",
                "EnumDisplayMonitors",
                &[0, clip_ptr, CALLBACK, data],
            );
            assert_eq!(
                emu.maps.read_dword(data),
                Some(u32::from(expected.is_some())),
                "callback count"
            );
            assert_eq!(result != 0, more);
        }
    }
}

#[test]
fn gdi_objects_keep_their_type_selection_guest_layout_and_display_profile() {
    for is64 in [false, true] {
        let (mut emu, data) = prepare_winapi(is64);
        let call = |emu: &mut emu::Emu, api, args: &[u64]| {
            helpers::call_winapi_export(emu, "gdi32.dll", api, args)
        };
        let dc = call(&mut emu, "CreateCompatibleDC", &[0]);
        for (index, value) in [(2, 1), (8, 1920), (10, 1080), (12, 32), (14, 1), (88, 96)] {
            assert_eq!(call(&mut emu, "GetDeviceCaps", &[dc, index]), value);
        }
        assert_eq!(call(&mut emu, "GetDeviceCaps", &[0, 8]), 0);
        let bitmap = call(&mut emu, "CreateCompatibleBitmap", &[dc, 37, 9]);
        let saved = call(&mut emu, "GetCurrentObject", &[dc, 7]);
        assert_eq!(call(&mut emu, "SelectObject", &[dc, bitmap]), saved);
        assert_eq!(call(&mut emu, "GetObjectType", &[bitmap]), 7);
        assert_eq!(call(&mut emu, "GetObjectType", &[dc]), 10);
        let size = if is64 { 32 } else { 24 };
        assert_eq!(call(&mut emu, "GetObjectW", &[bitmap, 0, 0]), size);
        assert_eq!(call(&mut emu, "GetObjectA", &[bitmap, size - 1, data]), 0);
        assert_eq!(call(&mut emu, "GetObjectA", &[bitmap, size, data]), size);
        assert_eq!(emu.maps.read_dword(data + 4), Some(37));
        assert_eq!(emu.maps.read_dword(data + 12), Some(6));
        assert_eq!(emu.maps.read_word(data + 18), Some(1));
        let brush = call(&mut emu, "CreateSolidBrush", &[0x123456]);
        assert_eq!(
            call(&mut emu, "GetObjectW", &[brush, 32, data]),
            if is64 { 16 } else { 12 }
        );
        assert_eq!(emu.maps.read_dword(data + 4), Some(0x123456));
        assert_eq!(call(&mut emu, "DeleteObject", &[dc]), 0);
        assert_eq!(call(&mut emu, "SelectObject", &[dc, saved]), bitmap);
        assert_eq!(call(&mut emu, "DeleteObject", &[bitmap]), 1);
        assert_eq!(call(&mut emu, "GetObjectType", &[bitmap]), 0);
        assert_eq!(call(&mut emu, "SaveDC", &[dc]), 1);
        assert_eq!(call(&mut emu, "SetDCBrushColor", &[dc, 0x123456]), 0xffffff);
        assert_eq!(call(&mut emu, "GetDCBrushColor", &[dc]), 0x123456);
        assert_eq!(call(&mut emu, "SetViewportOrgEx", &[dc, 7, 9, 0]), 1);
        assert_eq!(call(&mut emu, "SetViewportOrgEx", &[dc, 2, 3, data]), 1);
        assert_eq!(emu.maps.read_dword(data), Some(7));
        assert_eq!(emu.maps.read_dword(data + 4), Some(9));
        assert_eq!(call(&mut emu, "RestoreDC", &[dc, 1]), 1);
        assert_eq!(call(&mut emu, "GetDCBrushColor", &[dc]), 0xffffff);
    }
}

#[test]
fn message_waits_respect_the_wake_mask_and_leave_input_for_peek() {
    const DLL: &str = "user32.dll";
    for is64 in [false, true] {
        for api in ["MsgWaitForMultipleObjects", "MsgWaitForMultipleObjectsEx"] {
            let (mut emu, data) = prepare_winapi(is64);
            let wait = |emu: &mut Emu, timeout: u64, mask: u32| {
                let args = if api.ends_with("Ex") {
                    [0, 0, timeout, mask as u64, 0]
                } else {
                    [0, 0, 0, timeout, mask as u64]
                };
                call(emu, DLL, api, &args)
            };
            let peek = [data, 0, 0, 0, PM_REMOVE as u64];
            let message_id = data + pointer_size(&emu);
            assert_eq!(wait(&mut emu, 0, QS_TIMER), WAIT_TIMEOUT);
            assert_eq!(
                call(&mut emu, DLL, "PostMessageW", &[0, WM_APP as u64, 0, 0]),
                1
            );
            assert_eq!(wait(&mut emu, 0, QS_TIMER), WAIT_TIMEOUT);
            assert_eq!(wait(&mut emu, 0, QS_POSTMESSAGE), WAIT_OBJECT_0);
            assert_eq!(call(&mut emu, DLL, "PeekMessageW", &peek), 1);
            assert_eq!(emu.maps.read_dword(message_id), Some(WM_APP));

            let period = USER_TIMER_MINIMUM as u64;
            assert_ne!(call(&mut emu, DLL, "SetTimer", &[0, 0, period, 0]), 0);
            let start = emu.tick;
            assert_eq!(wait(&mut emu, period - 1, QS_TIMER), WAIT_TIMEOUT);
            assert_eq!(emu.tick - start, period as usize - 1);
            assert_eq!(wait(&mut emu, 1, QS_TIMER), WAIT_OBJECT_0);
            assert_eq!(emu.tick - start, period as usize);
            assert_eq!(call(&mut emu, DLL, "PeekMessageW", &peek), 1);
            assert_eq!(emu.maps.read_dword(message_id), Some(WM_TIMER));
            assert_eq!(call(&mut emu, DLL, "PeekMessageW", &peek), 0);
        }
    }
}

#[test]
fn queued_messages_use_the_guest_msg_layout_and_only_quit_returns_zero() {
    for is64 in [false, true] {
        let (mut emu, data) = helpers::prepare_winapi(is64);
        let dll = "user32.dll";
        let size = if is64 { 48 } else { 32 };
        assert!(emu.maps.write_bytes(data, &[0xa5; 56]));
        assert_eq!(call(&mut emu, dll, "PeekMessageA", &[data, 0, 0, 0, 0]), 0);
        assert_eq!(emu.maps.read_byte(data), Some(0xa5));
        for mode in [ApiMode::SimulateFail, ApiMode::SimulateSuccess] {
            emu.set_api_mode(mode);
            assert_eq!(
                call(&mut emu, dll, "GetMessageW", &[data, 0, 0, 0]),
                u32::MAX as u64
            );
            let outcome = emu
                .api_policy
                .last_outcome
                .as_ref()
                .expect("policy outcome");
            assert_eq!(outcome.disposition, ApiDisposition::SimulatedFailure);
            assert_eq!(outcome.result, Some(u32::MAX as u64));
            assert_eq!(outcome.last_error, Some(ERROR_CALL_NOT_IMPLEMENTED));
            assert_eq!(emu.maps.read_byte(data), Some(0xa5));
        }
        let hwnd = create_test_window(&mut emu, "test");
        assert_eq!(
            call(
                &mut emu,
                dll,
                "PostMessageW",
                &[hwnd, WM_APP as u64, 123, 456]
            ),
            1
        );
        let mut emu = roundtrip_snapshot(&emu);
        assert_eq!(
            call(
                &mut emu,
                dll,
                "PeekMessageW",
                &[data, hwnd, WM_APP as u64, WM_APP as u64, 0]
            ),
            1
        );
        assert_eq!(
            call(
                &mut emu,
                dll,
                "GetMessageA",
                &[data, hwnd, WM_APP as u64, WM_APP as u64]
            ),
            1
        );
        let (message, wparam, lparam) = if is64 { (8, 16, 24) } else { (4, 8, 12) };
        assert_eq!(emu.maps.read_dword(data + message), Some(WM_APP));
        assert_eq!(emu.maps.read_dword(data + wparam), Some(123));
        assert_eq!(emu.maps.read_dword(data + lparam), Some(456));
        assert_eq!(emu.maps.read_byte(data + size), Some(0xa5));
        call(&mut emu, dll, "PostQuitMessage", &[42]);
        assert_eq!(
            call(
                &mut emu,
                dll,
                "GetMessageW",
                &[data, 0, WM_APP as u64, WM_APP as u64]
            ),
            0
        );
        assert_eq!(emu.maps.read_dword(data + message), Some(WM_QUIT));
        assert_eq!(emu.maps.read_dword(data + wparam), Some(42));
    }
}

#[test]
fn shared_window_geometry_resources_and_station_lifetimes() {
    const UOI_NAME: u64 = 2;
    const IDC_ARROW: u64 = 32512;
    const SWP_NOZORDER: u64 = 4;
    for is64 in [false, true] {
        let (mut emu, data) = helpers::prepare_winapi(is64);
        let dll = "user32.dll";
        let hwnd = create_test_window(&mut emu, "sample");
        assert_eq!(
            call(
                &mut emu,
                dll,
                "SetWindowPos",
                &[hwnd, 0, 10, 20, 150, 75, SWP_NOZORDER]
            ),
            1
        );
        assert_eq!(call(&mut emu, dll, "GetWindowRect", &[hwnd, data]), 1);
        assert_eq!(emu.maps.read_dword(data), Some(10));
        assert_eq!(emu.maps.read_dword(data + 12), Some(95));
        assert_eq!(call(&mut emu, dll, "GetClientRect", &[hwnd, data]), 1);
        assert_eq!(emu.maps.read_dword(data), Some(0));
        assert_eq!(emu.maps.read_dword(data + 12), Some(75));
        assert_eq!(call(&mut emu, dll, "GetClientRect", &[0, data]), 0);
        let station = call(&mut emu, dll, "GetProcessWindowStation", &[]);
        for (name, unit_bytes) in [
            ("GetUserObjectInformationA", 1),
            ("GetUserObjectInformationW", 2),
        ] {
            let capacity = ("WinSta0\0".len() * unit_bytes) as u32;
            assert_eq!(
                call(
                    &mut emu,
                    dll,
                    name,
                    &[station, UOI_NAME, data, 1, data + 32]
                ),
                0
            );
            assert_eq!(emu.maps.read_dword(data + 32), Some(capacity));
            assert_eq!(
                call(
                    &mut emu,
                    dll,
                    name,
                    &[station, UOI_NAME, data, u64::from(capacity), data + 32]
                ),
                1
            );
        }
        let cursor = call(&mut emu, dll, "LoadCursorA", &[0, IDC_ARROW]);
        assert_ne!(cursor, 0);
        assert_eq!(call(&mut emu, dll, "LoadCursorW", &[0, IDC_ARROW]), cursor);
        assert_eq!(call(&mut emu, dll, "SetCursor", &[cursor]), 0);
        assert_eq!(call(&mut emu, dll, "GetCursor", &[]), cursor);
        assert_eq!(call(&mut emu, dll, "LoadCursorW", &[0, 7]), 0);
        assert_eq!(call(&mut emu, dll, "SetCursorPos", &[123, 456]), 1);
        assert_eq!(call(&mut emu, dll, "GetCursorPos", &[data]), 1);
        assert_eq!(emu.maps.read_dword(data + 4), Some(456));
        let menu = call(&mut emu, dll, "CreateMenu", &[]);
        assert_ne!(menu, 0);
        assert_eq!(call(&mut emu, dll, "GetMenuItemCount", &[menu]), 0);
        assert_eq!(call(&mut emu, dll, "DeleteMenu", &[menu, 0, 0]), 0);
        assert_eq!(call(&mut emu, dll, "DestroyMenu", &[menu]), 1);
        assert_eq!(call(&mut emu, dll, "DestroyMenu", &[menu]), 0);
    }
}

#[test]
fn shell_runtime_exports_follow_their_hresult_and_output_contracts() {
    for is64 in [false, true] {
        let (mut emu, data) = prepare_winapi(is64);
        emu.set_last_error(ERROR_ACCESS_DENIED);
        assert_eq!(
            helpers::call_winapi_export(&mut emu, "shell32.dll", "DllCanUnloadNow", &[]),
            S_FALSE
        );
        for (class_id, status) in [(0, HRESULT_E_INVALID_ARG), (data + 32, REGDB_E_CLASSNOTREG)] {
            write_pointer(&mut emu, data, u32::MAX.into());
            assert_eq!(
                helpers::call_winapi_export(
                    &mut emu,
                    "shell32.dll",
                    "DllGetActivationFactory",
                    &[class_id, data]
                ),
                status
            );
            assert_eq!(read_pointer(&emu, data), Some(0));
        }
        assert_eq!(emu.get_last_error(), ERROR_ACCESS_DENIED);
    }
}

#[test]
fn user_timers_deliver_coalesced_messages_and_dispatch_live_guest_callbacks() {
    const DLL: &str = "user32.dll";
    const CALLBACK: u64 = 0x2800_0000;
    let timer = u64::from(WM_TIMER);
    for is64 in [false, true] {
        let (mut emu, msg) = prepare_winapi(is64);
        let word = if is64 { 8 } else { 4 };
        let hwnd = create_test_window(&mut emu, "timer");
        emu.maps
            .create_map(
                "timer_callback",
                CALLBACK,
                0x1000,
                Permission::READ_WRITE_EXECUTE,
            )
            .unwrap();
        let ret: &[u8] = if is64 { &[0xc3] } else { &[0xc2, 16, 0] };
        emu.maps.write_bytes(CALLBACK, ret);
        emu.set_pc(CALLBACK + 0x80);
        let id = call(&mut emu, DLL, "SetTimer", &[0, 0xbeef, 1, CALLBACK]);
        assert_ne!(id, 0);
        assert_ne!(id, 0xbeef);
        assert_eq!(call(&mut emu, DLL, "PeekMessageW", &[msg, 0, 0, 0, 0]), 0);
        assert_ne!(call(&mut emu, DLL, "SetTimer", &[hwnd, 0, 100, 0]), 0);
        emu.tick += USER_TIMER_MINIMUM as usize;
        call(&mut emu, DLL, "PostMessageW", &[hwnd, WM_APP as u64, 0, 0]);
        assert_eq!(call(&mut emu, DLL, "GetMessageA", &[msg, 0, 0, 0]), 1);
        assert_eq!(emu.maps.read_dword(msg + word), Some(WM_APP));
        assert_eq!(
            call(&mut emu, DLL, "PeekMessageW", &[msg, 0, timer, timer, 0]),
            1
        );
        let mut emu = roundtrip_snapshot(&emu);
        let generated_at = emu.tick as u32;
        assert_eq!(
            call(&mut emu, DLL, "GetMessageA", &[msg, u64::MAX, timer, timer]),
            1
        );
        assert_eq!(emu.maps.read_dword(msg + 2 * word), Some(id as u32));
        assert_eq!(emu.maps.read_dword(msg + 4 * word), Some(generated_at));
        emu.tick += 125;
        let callback_time = emu.tick as u32;
        emu.set_hook_on_pre_instruction(move |emu, pc, _, _| {
            if pc == CALLBACK {
                let args = if is64 {
                    let r = emu.regs();
                    [r.rcx, r.rdx, r.r8, r.r9]
                } else {
                    [4, 8, 12, 16]
                        .map(|offset| u64::from(emu.maps.read_dword(emu.sp() + offset).unwrap()))
                };
                assert_eq!(args, [0, timer, id, u64::from(callback_time)]);
                emu.regs_mut().rax = 0x1234_5678;
            }
            true
        });
        assert_eq!(call(&mut emu, DLL, "DispatchMessageW", &[msg]), 0x1234_5678);
        // A timer that expired repeatedly produces one message when the queue is inspected.
        assert_eq!(
            call(
                &mut emu,
                DLL,
                "PeekMessageA",
                &[msg, u64::MAX, timer, timer, 1]
            ),
            1
        );
        assert_eq!(
            call(
                &mut emu,
                DLL,
                "PeekMessageA",
                &[msg, u64::MAX, timer, timer, 1]
            ),
            0
        );
        assert_eq!(call(&mut emu, DLL, "KillTimer", &[0, id]), 1);
        // The old MSG still exists. Its callback runs only while registered somewhere in the process.
        assert_eq!(call(&mut emu, DLL, "DispatchMessageA", &[msg]), 0);
        let mut peer = emu.current_thread().clone();
        peer.id += 1;
        emu.threads.push(peer);
        emu.current_thread_id = 1;
        let other = call(&mut emu, DLL, "SetTimer", &[0, 0, 500, CALLBACK]);
        emu.current_thread_id = 0;
        assert_ne!(other, id);
        assert_eq!(call(&mut emu, DLL, "DispatchMessageA", &[msg]), 0x1234_5678);
        assert_eq!(call(&mut emu, DLL, "KillTimer", &[0, other]), 1);
        assert_eq!(
            call(&mut emu, DLL, "GetMessageW", &[msg, hwnd, timer, timer]),
            1
        );
        assert_eq!(emu.maps.read_dword(msg + 2 * word), Some(0));
        assert_eq!(call(&mut emu, DLL, "DispatchMessageW", &[msg]), 0);
        assert_eq!(call(&mut emu, DLL, "KillTimer", &[hwnd, 0]), 1);
        emu.set_last_error(123);
        assert_eq!(call(&mut emu, DLL, "KillTimer", &[hwnd, 0]), 0);
        assert_eq!(emu.get_last_error(), 123);
    }
}

#[test]
fn timer_replacement_resets_the_deadline_and_leaves_materialized_messages_in_the_queue() {
    const DLL: &str = "user32.dll";
    let timer = u64::from(WM_TIMER);
    for is64 in [false, true] {
        let (mut emu, msg) = prepare_winapi(is64);
        let word = if is64 { 8 } else { 4 };
        let hwnd = create_test_window(&mut emu, "owner");
        let id = call(&mut emu, DLL, "SetTimer", &[0, 0, 100, 0]);
        emu.tick += 90;
        let start = emu.tick;
        let mut peer = emu.current_thread().clone();
        peer.id += 1;
        emu.threads.push(peer);
        emu.current_thread_id = 1;
        assert_eq!(call(&mut emu, DLL, "SetTimer", &[0, id, 50, 0]), id);
        emu.tick += 10;
        assert_eq!(
            call(&mut emu, DLL, "PeekMessageA", &[msg, 0, timer, timer, 0]),
            0
        );
        assert_eq!(
            call(&mut emu, DLL, "GetMessageW", &[msg, 0, timer, timer]),
            1
        );
        assert_eq!(emu.tick, start + 50);
        emu.tick += 50;
        assert_eq!(
            call(&mut emu, DLL, "PeekMessageA", &[msg, 0, timer, timer, 0]),
            1
        );
        // Replacing a windowless timer transfers delivery to this thread. The old thread can still cancel its ID.
        emu.current_thread_id = 0;
        assert_eq!(
            call(&mut emu, DLL, "PeekMessageA", &[msg, 0, timer, timer, 1]),
            0
        );
        assert_eq!(call(&mut emu, DLL, "KillTimer", &[0, id]), 1);
        emu.current_thread_id = 1;
        assert_eq!(
            call(&mut emu, DLL, "GetMessageW", &[msg, 0, timer, timer]),
            1
        );
        assert_eq!(emu.maps.read_dword(msg + 2 * word), Some(id as u32));
        emu.current_thread_id = 0;
        let mut child = emu.guest_windows.get(hwnd).unwrap().clone();
        child.parent = hwnd;
        let child = emu.guest_windows.insert(child).unwrap();
        for window in [hwnd, child] {
            assert_ne!(call(&mut emu, DLL, "SetTimer", &[window, 33, 10, 0]), 0);
        }
        assert_eq!(call(&mut emu, DLL, "DestroyWindow", &[hwnd]), 1);
        emu.tick += 10;
        assert_eq!(
            call(&mut emu, DLL, "PeekMessageW", &[msg, 0, timer, timer, 1]),
            0
        );
        assert_eq!(call(&mut emu, DLL, "SetTimer", &[hwnd, 33, 10, 0]), 0);
        assert_eq!(emu.get_last_error(), ERROR_INVALID_WINDOW_HANDLE);
    }
}

#[test]
fn logical_palette_checks_entries_and_owns_its_object_after_creation() {
    const OBJ_PAL: u64 = 5;
    const VERSION: u16 = 0x0300;
    const COUNT: u16 = 2;
    for is64 in [false, true] {
        let (mut emu, data) = prepare_winapi(is64);
        emu.set_api_mode(ApiMode::Strict);
        let create = |emu: &mut Emu, source| {
            helpers::call_winapi_import(emu, "gdi32.dll", "CreatePalette", &[source])
        };
        let count = data + size_of::<u16>() as u64;
        emu.maps.write_word(count, COUNT);
        assert_eq!(create(&mut emu, data), 0);
        emu.maps.write_word(data, VERSION);
        emu.maps.write_word(count, 0);
        assert_eq!(create(&mut emu, data), 0);
        let end = emu.maps.get_mem_by_addr(data).unwrap().get_bottom();
        let short = end - size_of::<[u16; 2]>() as u64;
        emu.maps.write_word(short, VERSION);
        emu.maps.write_word(short + size_of::<u16>() as u64, COUNT);
        assert_eq!(create(&mut emu, short), 0);

        emu.maps.write_word(count, COUNT);
        let palette = create(&mut emu, data);
        assert_ne!(palette, 0);
        emu.maps.write_dword(data, 0);
        assert_eq!(
            helpers::call_winapi(&mut emu, Gdi32::GetObjectType, &[palette]),
            OBJ_PAL
        );
        let size = size_of::<u16>() as u64;
        assert_eq!(
            helpers::call_winapi(&mut emu, Gdi32::GetObjectW, &[palette, size, data]),
            size
        );
        assert_eq!(emu.maps.read_word(data), Some(COUNT));
        assert_eq!(
            helpers::call_winapi(&mut emu, Gdi32::DeleteObject, &[palette]),
            1
        );
        assert_eq!(
            helpers::call_winapi(&mut emu, Gdi32::GetObjectType, &[palette]),
            0
        );
    }
}

#[test]
fn shell_wow64_query_agrees_with_the_guest_architecture() {
    for is64 in [false, true] {
        let (mut emu, _) = prepare_winapi(is64);
        let wow64 = call(&mut emu, "shlwapi.dll", "IsOS", &[OS_WOW6432 as u64]);
        assert_eq!(wow64, (!is64) as u64);
    }
}

#[test]
fn shell_decimal_conversion_stops_at_non_digits_without_skipping_space() {
    for is64 in [false, true] {
        let (mut emu, data) = prepare_winapi(is64);
        for (text, expected) in [
            ("-123x", -123),
            (" 5", 0),
            ("+7", 0),
            ("012", 12),
            ("0x20", 0),
            ("4294967297", 1),
        ] {
            emu.maps.write_string(data, text);
            emu.maps.write_wide_string(data + 64, text);
            for (api, address) in [("StrToIntA", data), ("StrToIntW", data + 64)] {
                assert_eq!(
                    call(&mut emu, "shlwapi.dll", api, &[address]) as i32,
                    expected
                );
            }
        }
    }
}

#[test]
fn system_font_provides_float_spacing_and_rejects_truetype_only_queries() {
    for is64 in [false, true] {
        let (mut emu, data) = prepare_winapi(is64);
        let dc = call(&mut emu, "user32.dll", "GetDC", &[0]);
        for api in ["GetCharABCWidthsFloatA", "GetCharABCWidthsFloatW"] {
            assert!(emu.maps.fill_range(data, 0xff, 28));
            assert_eq!(call(&mut emu, "gdi32.dll", api, &[dc, 65, 66, data]), 1);
            for at in [data, data + 12] {
                assert_eq!(emu.maps.read_dword(at), Some(0));
                assert_eq!(emu.maps.read_dword(at + 4), Some(8f32.to_bits()));
                assert_eq!(emu.maps.read_dword(at + 8), Some(0));
            }
            assert_eq!(emu.maps.read_dword(data + 24), Some(u32::MAX));
        }
        assert_eq!(
            call(&mut emu, "gdi32.dll", "GetCharWidthI", &[dc, 5, 1, 0, data]),
            1
        );
        assert_eq!(
            call(
                &mut emu,
                "gdi32.dll",
                "GetCharABCWidthsI",
                &[dc, 5, 1, 0, data]
            ),
            0
        );
        assert_eq!(emu.maps.read_dword(data), Some(8));
    }
}

#[test]
fn registered_classes_survive_reused_buffers_and_convert_between_class_layouts() {
    for is64 in [false, true] {
        let (mut emu, data) = prepare_winapi(is64);
        let name = data + 256;
        let other = name + 128;
        let pointer = pointer_size(&emu);
        let ex_size = if is64 { 80 } else { 48 };
        let name_offset = if is64 { 64 } else { 40 };
        let instance_offset = name_offset - 5 * pointer;
        let small_icon = name_offset + pointer;
        let instance = 0x400000;
        let proc = instance + 0x1000;
        emu.maps.write_string(name, "ClassA");
        emu.maps.write_wide_string(other, "classa");
        emu.maps.write_dword(data, ex_size);
        emu.maps.write_dword(data + 4, 3);
        assert!(write_pointer(&mut emu, data + 8, proc));
        assert!(write_pointer(&mut emu, data + instance_offset, instance));
        assert!(write_pointer(&mut emu, data + name_offset, name));
        assert!(write_pointer(&mut emu, data + small_icon, 99));
        let atom = call(&mut emu, "user32.dll", "RegisterClassExA", &[data]);
        assert_ne!(atom, 0);
        let mut emu = roundtrip_snapshot(&emu);
        assert!(emu.maps.fill_range(data, 0xff, ex_size as usize));
        assert_eq!(
            call(
                &mut emu,
                "user32.dll",
                "GetClassInfoW",
                &[instance, other, data]
            ),
            1
        );
        assert_eq!(emu.maps.read_dword(data), Some(3));
        assert_eq!(read_pointer(&emu, data + pointer), Some(proc));
        assert_eq!(
            read_pointer(&emu, data + if is64 { 64 } else { 36 }),
            Some(other)
        );
        assert_eq!(emu.maps.read_dword(data + small_icon), Some(u32::MAX));
        emu.maps.write_dword(data, ex_size);
        assert_eq!(
            call(
                &mut emu,
                "user32.dll",
                "GetClassInfoExA",
                &[instance, atom, data]
            ),
            1
        );
        assert_eq!(read_pointer(&emu, data + small_icon), Some(99));
        assert_eq!(
            call(
                &mut emu,
                "user32.dll",
                "UnregisterClassA",
                &[atom, instance]
            ),
            1
        );
        assert_eq!(
            call(
                &mut emu,
                "user32.dll",
                "GetClassInfoA",
                &[instance, name, data]
            ),
            0
        );
        assert_eq!(emu.get_last_error(), ERROR_CLASS_DOES_NOT_EXIST);
    }
}

#[test]
fn message_reads_preserve_the_callers_saved_frame_after_msg() {
    const SAVED_FRAME: u32 = 0x002f_fc10;
    for is64 in [false, true] {
        let (mut emu, data) = prepare_winapi(is64);
        let size = if is64 { 48 } else { 28 };
        let saved_frame = data + size;
        for (api, peek) in [
            ("PeekMessageA", true),
            ("PeekMessageW", true),
            ("GetMessageA", false),
            ("GetMessageW", false),
        ] {
            assert!(emu.maps.write_dword(saved_frame, SAVED_FRAME));
            assert_eq!(
                call(
                    &mut emu,
                    "user32.dll",
                    "PostMessageW",
                    &[0, WM_APP as u64, 1, 2]
                ),
                1
            );
            let args = [data, 0, 0, 0, PM_REMOVE as u64];
            let count = if peek { 5 } else { 4 };
            assert_eq!(call(&mut emu, "user32.dll", api, &args[..count]), 1);
            assert_eq!(emu.maps.read_dword(data + pointer_size(&emu)), Some(WM_APP));
            assert_eq!(
                emu.maps.read_dword(saved_frame),
                Some(SAVED_FRAME),
                "{api} x64={is64}"
            );
        }
    }
}

#[test]
fn subclassing_changes_only_one_window_and_keeps_the_original_procedure_callable() {
    const DLL: &str = "user32.dll";
    const INDEX: u64 = GWLP_WNDPROC as u32 as u64;
    let message = WM_APP as u64;
    for is64 in [false, true] {
        let (mut emu, data) = prepare_winapi(is64);
        let (get, set) = if is64 {
            ("GetWindowLongPtrW", "SetWindowLongPtrW")
        } else {
            ("GetWindowLongA", "SetWindowLongA")
        };
        let original = if is64 { 0x1_2800_0000 } else { 0x2800_0000 };
        let replacement = original + 0x40;
        emu.maps
            .create_map(
                "window_procedures",
                original,
                0x1000,
                Permission::READ_WRITE_EXECUTE,
            )
            .unwrap();
        for (addr, value) in [(original, 11), (replacement, 22)] {
            // mov eax, value; ret (stdcall pops the four message arguments on x86)
            emu.maps.write_bytes(addr, &[0xb8, value, 0, 0, 0]);
            let ret: &[u8] = if is64 { &[0xc3] } else { &[0xc2, 16, 0] };
            emu.maps.write_bytes(addr + 5, ret);
        }
        emu.set_pc(original + 0x80);
        let class_name = data + 256;
        let msg = data + 512;
        let word = pointer_size(&emu);
        let name_offset = if is64 { 64 } else { 36 };
        emu.maps.write_string(class_name, "SubclassTest");
        assert!(write_pointer(&mut emu, data + word, original));
        assert!(write_pointer(&mut emu, data + name_offset, class_name));
        let class = call(&mut emu, DLL, "RegisterClassA", &[data]);
        assert_ne!(class, 0);
        let args = [0, class, 0, 0, 0, 0, 100, 100, 0, 0, 0, 0];
        let first = call(&mut emu, DLL, "CreateWindowExA", &args);
        let second = call(&mut emu, DLL, "CreateWindowExA", &args);
        assert_ne!(first, second);
        let old = call(&mut emu, DLL, set, &[first, INDEX, replacement]);
        assert_eq!(old, original);
        let mut emu = roundtrip_snapshot(&emu);
        assert_eq!(call(&mut emu, DLL, get, &[first, INDEX]), replacement);
        assert_eq!(call(&mut emu, DLL, get, &[second, INDEX]), original);
        assert_eq!(
            call(&mut emu, DLL, "SendMessageA", &[first, message, 0, 0]),
            22
        );
        assert_eq!(
            call(
                &mut emu,
                DLL,
                "CallWindowProcA",
                &[old, first, message, 0, 0]
            ),
            11
        );
        assert_eq!(
            call(&mut emu, DLL, "PostMessageA", &[first, message, 0, 0]),
            1
        );
        assert_eq!(call(&mut emu, DLL, "GetMessageA", &[msg, 0, 0, 0]), 1);
        assert_eq!(call(&mut emu, DLL, "DispatchMessageA", &[msg]), 22);
    }
}

#[test]
fn message_read_accepts_an_exact_size_x86_buffer_at_a_map_boundary() {
    const MSG_SIZE: u64 = 28;
    let (mut emu, _) = prepare_winapi(false);
    let out = 0x2800_0000;
    emu.maps
        .create_map("msg", out, MSG_SIZE, Permission::READ_WRITE)
        .unwrap();
    let message = WM_APP as u64;
    assert_eq!(
        call(&mut emu, "user32.dll", "PostMessageA", &[0, message, 0, 0]),
        1
    );
    assert_eq!(
        call(&mut emu, "user32.dll", "GetMessageA", &[out, 0, 0, 0]),
        1
    );
    assert_eq!(emu.maps.read_dword(out + pointer_size(&emu)), Some(WM_APP));
}

#[test]
fn gdiplus_startup_issues_independent_pointer_sized_tokens() {
    const DLL: &str = "gdiplus.dll";
    const UNSUPPORTED_VERSION: u64 = 17;
    const INVALID_PARAMETER: u64 = 2;
    for is64 in [false, true] {
        let (mut emu, data) = prepare_winapi(is64);
        let token = data + 64;
        let word = pointer_size(&emu);
        let args = [token, data, 0];
        emu.maps.write_dword(token, 123);
        emu.maps.write_dword(token + word, 456);
        assert_eq!(
            call(&mut emu, DLL, "GdiplusStartup", &args),
            UNSUPPORTED_VERSION
        );
        assert_eq!(emu.maps.read_dword(token), Some(123));
        emu.maps.write_dword(data, 1);
        emu.maps.write_dword(data + 2 * word, 1);
        assert_eq!(
            call(&mut emu, DLL, "GdiplusStartup", &args),
            INVALID_PARAMETER
        );
        emu.maps.write_dword(data + 2 * word, 0);
        let [first, second] = [1, 2].map(|version| {
            emu.maps.write_dword(data, version);
            assert_eq!(call(&mut emu, DLL, "GdiplusStartup", &args), 0);
            let id = read_pointer(&emu, token).unwrap();
            assert_ne!(id, 0);
            assert_eq!(emu.maps.read_dword(token + word), Some(456));
            id
        });
        assert_ne!(first, second);
        let mut emu = roundtrip_snapshot(&emu);
        call(&mut emu, DLL, "GdiplusShutdown", &[first]);
        assert!(!emu.guest_windows.user.gdiplus_tokens.contains(&first));
        assert!(emu.guest_windows.user.gdiplus_tokens.contains(&second));
        call(&mut emu, DLL, "GdiplusShutdown", &[second]);
        assert!(emu.guest_windows.user.gdiplus_tokens.is_empty());
    }
}

#[test]
fn controls_keep_their_own_font_across_ansi_and_unicode_calls() {
    for is64 in [false, true] {
        let (mut emu, _) = prepare_winapi(is64);
        emu.set_api_mode(ApiMode::Strict);
        let hwnd = create_test_window(&mut emu, "first");
        let other = create_test_window(&mut emu, "second");
        let font = if is64 { 0x1_0000_1234 } else { 0x1234 };
        let get = |emu: &mut Emu, window| {
            helpers::call_winapi(
                emu,
                User32::SendMessageW,
                &[window, WM_GETFONT as u64, 0, 0],
            )
        };
        assert_eq!(get(&mut emu, hwnd), 0);
        assert_eq!(
            call(
                &mut emu,
                "ntdll.dll",
                "NtdllDefWindowProc_A",
                &[hwnd, WM_SETFONT as u64, font, 1]
            ),
            0
        );
        assert_eq!(get(&mut emu, hwnd), 0);
        helpers::call_winapi(
            &mut emu,
            User32::SendMessageA,
            &[hwnd, WM_SETFONT as u64, font, 1],
        );
        let mut emu = roundtrip_snapshot(&emu);
        assert_eq!(get(&mut emu, hwnd), font);
        assert_eq!(get(&mut emu, other), 0);
        helpers::call_winapi(
            &mut emu,
            User32::SendMessageW,
            &[hwnd, WM_SETFONT as u64, 0, 0],
        );
        assert_eq!(get(&mut emu, hwnd), 0);
    }
}

#[test]
fn timer_exception_policy_requires_a_process_and_a_bool() {
    for is64 in [false, true] {
        let (mut emu, data) = prepare_winapi(is64);
        emu.set_api_mode(ApiMode::Strict);
        let set = |emu: &mut Emu, handle, size| {
            call(
                emu,
                "user32.dll",
                "SetUserObjectInformationW",
                &[
                    handle,
                    UOI_TIMERPROC_EXCEPTION_SUPPRESSION as u64,
                    data,
                    size,
                ],
            )
        };
        emu.maps.write_dword(data, 0);
        assert_eq!(set(&mut emu, NT_CURRENT_PROCESS, 4), 1);
        assert_eq!(set(&mut emu, NT_CURRENT_PROCESS, 3), 0);
        assert_eq!(emu.get_last_error(), ERROR_INVALID_PARAMETER);
        assert_eq!(set(&mut emu, 0, 4), 0);
        assert_eq!(emu.get_last_error(), ERROR_INVALID_PARAMETER);
        assert_eq!(
            call(
                &mut emu,
                "user32.dll",
                "SetUserObjectInformationA",
                &[
                    NT_CURRENT_PROCESS,
                    UOI_TIMERPROC_EXCEPTION_SUPPRESSION as u64,
                    data,
                    4
                ]
            ),
            1
        );
    }
}

#[test]
fn default_window_procedures_share_icons_between_user32_and_ntdll() {
    for is64 in [false, true] {
        let (mut emu, _) = prepare_winapi(is64);
        let hwnd = create_test_window(&mut emu, "icon");
        let icon = if is64 { 0x1_0000_1234 } else { 0x1234 };
        let set = WM_SETICON as u64;
        let get = WM_GETICON as u64;
        assert_eq!(
            call(
                &mut emu,
                "ntdll.dll",
                "NtdllDefWindowProc_A",
                &[hwnd, set, ICON_BIG, icon]
            ),
            0
        );
        assert_eq!(
            call(
                &mut emu,
                "user32.dll",
                "DefWindowProcW",
                &[hwnd, get, ICON_BIG, 0]
            ),
            icon
        );
        assert_eq!(
            call(
                &mut emu,
                "ntdll.dll",
                "NtdllDefWindowProc_W",
                &[hwnd, get, ICON_SMALL, 0]
            ),
            0
        );
        assert_eq!(
            call(
                &mut emu,
                "user32.dll",
                "DefWindowProcA",
                &[hwnd, set, ICON_BIG, 0]
            ),
            icon
        );
        assert_eq!(
            call(
                &mut emu,
                "ntdll.dll",
                "NtdllDefWindowProc_A",
                &[hwnd, get, ICON_BIG, 0]
            ),
            0
        );
    }
}

#[test]
fn window_class_values_are_shared_by_class_and_keep_their_guest_width() {
    for is64 in [false, true] {
        let (mut emu, data) = prepare_winapi(is64);
        let first = create_test_window(&mut emu, "first");
        let second = create_test_window(&mut emu, "second");
        let other = create_test_window(&mut emu, "other");
        emu.guest_windows.get_mut(other).unwrap().class = "BUTTON".into();
        let icon = GCL_HICON as u64;
        let handle = if is64 { 0x1_0000_0012 } else { 0x12 };
        let (set, get) = if is64 {
            (User32::SetClassLongPtrA, User32::GetClassLongPtrW)
        } else {
            (User32::SetClassLongA, User32::GetClassLongW)
        };
        let invoke = helpers::call_winapi;
        assert_eq!(invoke(&mut emu, set, &[first, icon, handle]), 0);
        assert_eq!(invoke(&mut emu, get, &[second, icon]), handle);
        assert_eq!(invoke(&mut emu, get, &[other, icon]), 0);
        let mut emu = roundtrip_snapshot(&emu);
        assert_eq!(invoke(&mut emu, set, &[second, icon, 0]), handle);
        assert_eq!(invoke(&mut emu, get, &[first, icon]), 0);
        assert_eq!(invoke(&mut emu, set, &[0, icon, data]), 0);
        assert_eq!(emu.get_last_error(), ERROR_INVALID_WINDOW_HANDLE);
    }
}

#[test]
fn active_windows_follow_the_thread_and_top_level_parent() {
    for is64 in [false, true] {
        let (mut emu, _) = prepare_winapi(is64);
        let parent = create_test_window(&mut emu, "parent");
        let child = create_test_window(&mut emu, "child");
        emu.guest_windows.get_mut(child).unwrap().parent = parent;
        let other = create_test_window(&mut emu, "other");
        let active = |emu: &mut Emu| helpers::call_winapi(emu, User32::GetActiveWindow, &[]);
        assert_eq!(active(&mut emu), 0);
        helpers::call_winapi(&mut emu, User32::SetFocus, &[child]);
        assert_eq!(active(&mut emu), parent);
        assert_eq!(
            helpers::call_winapi(&mut emu, User32::SetActiveWindow, &[other]),
            parent
        );
        assert_eq!(active(&mut emu), other);
        let alien = create_test_window(&mut emu, "another thread");
        emu.guest_windows.get_mut(alien).unwrap().thread += 1;
        assert_eq!(
            helpers::call_winapi(&mut emu, User32::SetActiveWindow, &[alien]),
            0
        );
        assert_eq!(active(&mut emu), other);
        assert_eq!(
            helpers::call_winapi(&mut emu, User32::GetForegroundWindow, &[]),
            0
        );
        helpers::call_winapi(&mut emu, User32::DestroyWindow, &[other]);
        assert_eq!(active(&mut emu), 0);
    }
}

#[test]
fn registered_class_fields_and_extra_bytes_have_distinct_storage() {
    for is64 in [false, true] {
        let (mut emu, data) = prepare_winapi(is64);
        let word = pointer_size(&emu);
        let name = data + 256;
        let output = data + 512;
        let name_offset = if is64 { 64 } else { 40 };
        let size = name_offset + 2 * word;
        let class_extra = 8 + word;
        let original = 0x401000;
        let new_proc = data + 1024;
        let call = helpers::call_winapi;
        emu.maps.write_string(name, "ClassLong");
        assert!(emu.maps.write_dword(data, size as u32));
        assert!(write_pointer(&mut emu, data + 8, original));
        assert!(emu.maps.write_dword(data + class_extra, word as u32));
        assert!(write_pointer(&mut emu, data + name_offset, name));
        let atom = call(&mut emu, User32::RegisterClassExA, &[data]);
        assert_ne!(atom, 0);
        let args = [0, atom, 0, 0, 0, 0, 30, 30, 0, 0, 0, 0];
        let first = call(&mut emu, User32::CreateWindowExA, &args);
        let set = if is64 {
            User32::SetClassLongPtrW
        } else {
            User32::SetClassLongW
        };
        let get = if is64 {
            User32::GetClassLongPtrA
        } else {
            User32::GetClassLongA
        };
        assert_eq!(call(&mut emu, get, &[first, GCW_ATOM as u64]), atom);
        assert_eq!(
            call(&mut emu, set, &[first, GCL_WNDPROC as u64, new_proc]),
            original
        );
        let second = call(&mut emu, User32::CreateWindowExA, &args);
        assert_eq!(
            emu.guest_windows.get(first).unwrap().window_procedure,
            Some(original)
        );
        assert_eq!(
            emu.guest_windows.get(second).unwrap().window_procedure,
            Some(new_proc)
        );
        assert_eq!(call(&mut emu, set, &[first, 0, data]), 0);
        assert_eq!(call(&mut emu, get, &[second, 0]), data);
        assert_eq!(call(&mut emu, set, &[first, 1, 0]), 0);
        assert_eq!(emu.get_last_error(), ERROR_INVALID_INDEX);
        assert_eq!(call(&mut emu, get, &[second, 0]), data);
        assert_eq!(
            call(
                &mut emu,
                User32::SetClassLongW,
                &[first, GCL_STYLE as u64, 3]
            ),
            0
        );
        assert!(emu.maps.write_dword(output, size as u32));
        assert_eq!(
            call(&mut emu, User32::GetClassInfoExA, &[0, atom, output]),
            1
        );
        assert_eq!(emu.maps.read_dword(output + 4), Some(3));
        assert_eq!(read_pointer(&emu, output + 8), Some(new_proc));
    }
}

#[test]
fn system_menus_follow_their_window_across_reset_and_destruction() {
    const DLL: &str = "user32.dll";
    for is64 in [false, true] {
        let (mut emu, _) = prepare_winapi(is64);
        let first = create_test_window(&mut emu, "First");
        let second = create_test_window(&mut emu, "Second");
        let system = |emu: &mut Emu, hwnd| call(emu, DLL, "GetSystemMenu", &[hwnd, 0]);
        assert_eq!(system(&mut emu, 0), 0);
        assert_eq!(emu.get_last_error(), ERROR_INVALID_WINDOW_HANDLE);
        assert_eq!(system(&mut emu, first), 0);
        for hwnd in [first, second] {
            emu.guest_windows.get_mut(hwnd).unwrap().style |= WS_SYSMENU;
        }
        let menu = system(&mut emu, first);
        let other = system(&mut emu, second);
        assert_ne!(menu, 0);
        assert_ne!(menu, other);
        assert_eq!(call(&mut emu, DLL, "GetMenu", &[first]), 0);
        let count = call(&mut emu, DLL, "GetMenuItemCount", &[menu]);
        assert_eq!(count, 7);
        assert_eq!(
            call(&mut emu, DLL, "GetMenuItemID", &[menu, count - 1]),
            SC_CLOSE as u64
        );
        assert_eq!(
            call(&mut emu, DLL, "DeleteMenu", &[menu, SC_CLOSE as u64, 0]),
            1
        );
        assert_eq!(
            call(&mut emu, DLL, "DeleteMenu", &[menu, SC_CLOSE as u64, 0]),
            0
        );
        assert_eq!(
            call(
                &mut emu,
                DLL,
                "DeleteMenu",
                &[menu, 0, MF_BYPOSITION as u64]
            ),
            1
        );
        let mut emu = roundtrip_snapshot(&emu);
        assert_eq!(system(&mut emu, first), menu);
        assert_eq!(call(&mut emu, DLL, "GetMenuItemCount", &[menu]), count - 2);
        assert_eq!(call(&mut emu, DLL, "GetMenuItemCount", &[other]), count);
        assert_eq!(call(&mut emu, DLL, "GetSystemMenu", &[first, 1]), 0);
        assert_eq!(call(&mut emu, DLL, "IsMenu", &[menu]), 0);
        let reset = system(&mut emu, first);
        assert_ne!(reset, menu);
        assert_eq!(call(&mut emu, DLL, "GetMenuItemCount", &[reset]), count);
        assert_eq!(call(&mut emu, DLL, "DestroyWindow", &[first]), 1);
        assert_eq!(call(&mut emu, DLL, "IsMenu", &[reset]), 0);
        assert_eq!(call(&mut emu, DLL, "IsMenu", &[other]), 1);
    }
}

#[test]
fn enable_menu_item_returns_the_previous_state_by_command_or_position() {
    const DLL: &str = "user32.dll";
    for is64 in [false, true] {
        let (mut emu, _) = prepare_winapi(is64);
        let hwnd = create_test_window(&mut emu, "Menu");
        emu.guest_windows.get_mut(hwnd).unwrap().style |= WS_SYSMENU;
        let menu = call(&mut emu, DLL, "GetSystemMenu", &[hwnd, 0]);
        let close = SC_CLOSE as u64;
        let last = call(&mut emu, DLL, "GetMenuItemCount", &[menu]) - 1;
        let set = |emu: &mut Emu, id, flags| call(emu, DLL, "EnableMenuItem", &[menu, id, flags]);
        assert_eq!(set(&mut emu, close, MF_GRAYED as u64), 0);
        let mut emu = roundtrip_snapshot(&emu);
        assert_eq!(
            set(&mut emu, last, MF_BYPOSITION as u64 | MF_DISABLED as u64),
            MF_GRAYED as u64
        );
        assert_eq!(set(&mut emu, close, 0), MF_DISABLED as u64);
        assert_eq!(call(&mut emu, DLL, "DeleteMenu", &[menu, close, 0]), 1);
        assert_eq!(set(&mut emu, close, MF_GRAYED as u64) as u32, u32::MAX);
        assert_eq!(emu.get_last_error(), ERROR_MENU_ITEM_NOT_FOUND);
        assert_eq!(call(&mut emu, DLL, "GetSystemMenu", &[hwnd, 1]), 0);
        assert_eq!(set(&mut emu, close, 0) as u32, u32::MAX);
        assert_eq!(emu.get_last_error(), ERROR_INVALID_MENU_HANDLE);
    }
}

#[test]
fn keyboard_layout_list_counts_and_writes_only_the_available_guest_layouts() {
    for is64 in [false, true] {
        let (mut emu, data) = prepare_winapi(is64);
        let width = pointer_size(&emu);
        let layout = helpers::call_winapi(&mut emu, User32::GetKeyboardLayout, &[0]);
        let list = |emu: &mut Emu, count, ptr| {
            call(emu, "user32.dll", "GetKeyboardLayoutList", &[count, ptr])
        };
        assert_eq!(list(&mut emu, 0, 0), 1);
        assert_eq!(list(&mut emu, 2, 0), 1);
        assert!(emu.maps.fill_range(data, 0xa5, 16));
        assert_eq!(list(&mut emu, 0, data), 1);
        assert_eq!(emu.maps.read_byte(data), Some(0xa5));
        assert_eq!(list(&mut emu, 4, data), 1);
        assert_eq!(read_pointer(&emu, data), Some(layout));
        assert_eq!(emu.maps.read_byte(data + width), Some(0xa5));
        assert_eq!(list(&mut emu, u32::MAX as u64, data), 0);
        assert_eq!(emu.get_last_error(), ERROR_NOACCESS);
        let end = emu.maps.get_mem_by_addr(data).unwrap().get_bottom();
        assert_eq!(list(&mut emu, 1, end - width + 1), 0);
        assert_eq!(emu.get_last_error(), ERROR_NOACCESS);
    }
}

#[test]
fn dib_section_exposes_aligned_rows_and_only_releases_unselected_storage() {
    const GDI: &str = "gdi32.dll";
    for is64 in [false, true] {
        let (mut emu, info) = prepare_winapi(is64);
        let output = info + 48;
        let object = info + 64;
        let (bitmap_size, section_size) = if is64 { (32, 104) } else { (24, 84) };
        let pointer_offset = bitmap_size - pointer_size(&emu);
        let invoke = |emu: &mut Emu, name, args: &[u64]| call(emu, GDI, name, args);
        let dc = invoke(&mut emu, "CreateCompatibleDC", &[0]);
        for height in [2i32, -2] {
            emu.maps.write_dword(info, BITMAPINFOHEADER);
            emu.maps.write_dword(info + 4, 3);
            emu.maps.write_dword(info + 8, height as u32);
            emu.maps.write_word(info + 12, 1);
            emu.maps.write_word(info + 14, 24);
            let bitmap = invoke(&mut emu, "CreateDIBSection", &[dc, info, 0, output, 0, 0]);
            assert_ne!(bitmap, 0);
            let bits = read_pointer(&emu, output).unwrap();
            assert_ne!(bits, 0);
            assert!(emu.maps.write_dword(bits + 20, 42));
            assert_eq!(invoke(&mut emu, "GetObjectW", &[bitmap, 0, 0]), bitmap_size);
            assert_eq!(
                invoke(&mut emu, "GetObjectA", &[bitmap, bitmap_size, object]),
                bitmap_size
            );
            assert_eq!(read_pointer(&emu, object + pointer_offset), Some(bits));
            assert_eq!(emu.maps.read_dword(object + 12), Some(12));
            assert_eq!(
                invoke(&mut emu, "GetObjectW", &[bitmap, section_size, object]),
                section_size
            );
            let header = object + bitmap_size;
            assert_eq!(emu.maps.read_dword(header), Some(BITMAPINFOHEADER));
            assert_eq!(emu.maps.read_dword(header + 8), Some(2));
            assert_eq!(emu.maps.read_dword(header + 20), Some(24));
            let original = invoke(&mut emu, "SelectObject", &[dc, bitmap]);
            assert_eq!(
                invoke(&mut emu, "GetDIBColorTable", &[dc, 0, 256, object]),
                0
            );
            assert_eq!(read_pointer(&emu, object + pointer_offset), Some(bits));
            let top = if height < 0 { bits } else { bits + 12 };
            let color = 0x0012_3456;
            assert_eq!(invoke(&mut emu, "SetPixel", &[dc, 1, 0, color]), color);
            assert_eq!(
                emu.maps.read_bytes(top + 3, 3).as_ref(),
                &[0x12, 0x34, 0x56]
            );
            assert_eq!(invoke(&mut emu, "GetPixel", &[dc, 1, 0]), color);
            assert_eq!(invoke(&mut emu, "GetPixel", &[dc, 3, 0]), u32::MAX as u64);
            assert_eq!(
                invoke(&mut emu, "SetPixel", &[dc, 0, 2, color]),
                u32::MAX as u64
            );
            assert_eq!(invoke(&mut emu, "DeleteObject", &[bitmap]), 0);
            assert_eq!(emu.maps.read_dword(bits + 20), Some(42));
            assert_eq!(invoke(&mut emu, "SelectObject", &[dc, original]), bitmap);
            assert_eq!(invoke(&mut emu, "DeleteObject", &[bitmap]), 1);
            assert_eq!(invoke(&mut emu, "GetObjectW", &[bitmap, 0, 0]), 0);
        }
        emu.maps.write_dword(info + 8, i32::MIN as u32);
        assert_eq!(
            invoke(&mut emu, "CreateDIBSection", &[dc, info, 0, output, 0, 0]),
            0
        );
    }
}

#[test]
fn dib_section_file_mapping_uses_the_selected_fallback_policy() {
    const DLL: &str = "gdi32.dll";
    const API: &str = "CreateDIBSection";
    for is64 in [false, true] {
        for mode in [
            ApiMode::Strict,
            ApiMode::SimulateFail,
            ApiMode::SimulateSuccess,
        ] {
            let (mut emu, info) = prepare_winapi(is64);
            emu.set_api_mode(mode);
            emu.cfg.skip_unimplemented = false;
            let output = info + 48;
            emu.maps.write_dword(info, BITMAPINFOHEADER);
            emu.maps.write_dword(info + 4, 1);
            emu.maps.write_dword(info + 8, 1);
            emu.maps.write_word(info + 12, 1);
            emu.maps.write_word(info + 14, 32);
            write_pointer(&mut emu, output, 0x1234);
            let args = [0, info, 0, output, 1, 0];
            if mode == ApiMode::Strict {
                helpers::with_winapi_args(
                    &mut emu,
                    |emu| helpers::invoke_winapi_export(emu, DLL, API),
                    &args,
                );
                assert!(emu.api_policy.stopped());
            } else {
                assert_eq!(call(&mut emu, DLL, API, &args), 0);
                assert_eq!(
                    emu.api_policy.last_outcome.as_ref().unwrap().disposition,
                    ApiDisposition::SimulatedGeneric
                );
            }
            assert_eq!(read_pointer(&emu, output), Some(0x1234));
        }
    }
}

fn read_coordinates<const N: usize>(emu: &Emu, addr: u64) -> [i32; N] {
    array::from_fn(|i| emu.maps.read_dword(addr + i as u64 * 4).unwrap() as i32)
}

#[test]
fn client_coordinates_follow_parent_clients_but_not_owners() {
    let invoke = helpers::call_winapi;
    for is64 in [false, true] {
        let (mut emu, point) = prepare_winapi(is64);
        emu.set_api_mode(ApiMode::Strict);
        let owner = create_test_window(&mut emu, "owner");
        emu.guest_windows.get_mut(owner).unwrap().bounds = [500, 300, 40, 40];
        let popup = create_test_window(&mut emu, "popup");
        let parent = emu.guest_windows.get_mut(popup).unwrap();
        parent.owner = owner;
        parent.style = WS_POPUP;
        parent.bounds = [-87, 51, 110, 86];
        let child = create_test_window(&mut emu, "child");
        let window = emu.guest_windows.get_mut(child).unwrap();
        window.parent = popup;
        window.style = WS_CHILD;
        window.bounds = [13, 22, 25, 24];

        emu.maps.write_dword(point, -12i32 as u32);
        emu.maps.write_dword(point + 4, 9);
        let args = [child, point];
        assert_eq!(invoke(&mut emu, User32::ClientToScreen, &args), 1);
        assert_eq!(read_coordinates(&emu, point), [-86, 82]);
        assert_eq!(invoke(&mut emu, User32::ScreenToClient, &args), 1);
        assert_eq!(read_coordinates(&emu, point), [-12, 9]);
        assert_eq!(invoke(&mut emu, User32::ScreenToClient, &[0, point]), 0);
        assert_eq!(emu.get_last_error(), ERROR_INVALID_WINDOW_HANDLE);
        assert_eq!(read_coordinates(&emu, point), [-12, 9]);
        assert_eq!(
            invoke(&mut emu, User32::ClientToScreen, &[DESKTOP_WINDOW, point]),
            1
        );
        assert_eq!(read_coordinates(&emu, point), [-12, 9]);

        emu.guest_windows.get_mut(popup).unwrap().style |= WS_BORDER | WS_DLGFRAME;
        assert_eq!(invoke(&mut emu, User32::GetClientRect, &[popup, point]), 1);
        assert_eq!(read_coordinates(&emu, point), [0, 0, 104, 57]);
        assert_eq!(invoke(&mut emu, User32::GetWindowRect, &args), 1);
        assert_eq!(read_coordinates(&emu, point), [-71, 99, -46, 123]);
        assert_eq!(invoke(&mut emu, User32::ScreenToClient, &args), 1);
        assert_eq!(read_coordinates(&emu, point), [0, 0, -46, 123]);

        let short = 0x2800_0000;
        emu.maps
            .create_map("short_point", short, 4, Permission::READ_WRITE)
            .unwrap();
        emu.maps.write_dword(short, 42);
        assert_eq!(invoke(&mut emu, User32::ClientToScreen, &[child, short]), 0);
        assert_eq!(emu.get_last_error(), ERROR_NOACCESS);
        assert_eq!(emu.maps.read_dword(short), Some(42));
    }
}

#[test]
fn redraw_tracks_visible_clients_and_validates_on_paint() {
    let invoke = helpers::call_winapi;
    for is64 in [false, true] {
        let (mut emu, rect) = prepare_winapi(is64);
        emu.set_api_mode(ApiMode::Strict);
        let hwnd = create_test_window(&mut emu, "popup");
        emu.guest_windows.get_mut(hwnd).unwrap().bounds = [0, 0, 110, 86];
        let flags = (RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN | RDW_FRAME) as u64;
        assert_eq!(
            invoke(&mut emu, User32::RedrawWindow, &[hwnd, 0, 0, flags]),
            1
        );
        assert_eq!(invoke(&mut emu, User32::GetUpdateRect, &[hwnd, rect, 0]), 0);
        assert_eq!(read_coordinates(&emu, rect), [0; 4]);
        assert_eq!(
            invoke(&mut emu, User32::RedrawWindow, &[0xdead, 0, 0, flags]),
            0
        );
        assert_eq!(emu.get_last_error(), ERROR_INVALID_WINDOW_HANDLE);

        emu.guest_windows.get_mut(hwnd).unwrap().style = WS_VISIBLE;
        let child = create_test_window(&mut emu, "child");
        let window = emu.guest_windows.get_mut(child).unwrap();
        window.parent = hwnd;
        window.style = WS_CHILD | WS_VISIBLE;
        window.bounds = [13, 22, 25, 24];

        let clip = rect + 32;
        let msg = rect + 64;
        let paint = rect + 128;
        let word = pointer_size(&emu);
        assert_eq!(
            invoke(&mut emu, User32::SetRect, &[rect, -4i32 as u64, 9, 23, 39]),
            1
        );
        let parent_only = (RDW_INVALIDATE | RDW_NOCHILDREN) as u64;
        assert_eq!(
            invoke(
                &mut emu,
                User32::RedrawWindow,
                &[hwnd, rect, 0, parent_only]
            ),
            1
        );
        assert_eq!(
            invoke(&mut emu, User32::GetUpdateRect, &[child, clip, 0]),
            0
        );
        assert_eq!(
            invoke(&mut emu, User32::RedrawWindow, &[hwnd, rect, 0, flags]),
            1
        );
        let mut emu = roundtrip_snapshot(&emu);
        assert_eq!(
            invoke(&mut emu, User32::GetUpdateRect, &[child, clip, 0]),
            1
        );
        assert_eq!(read_coordinates(&emu, clip), [0, 0, 10, 17]);
        assert_eq!(invoke(&mut emu, User32::UpdateWindow, &[child]), 1);
        assert_eq!(invoke(&mut emu, User32::GetUpdateRect, &[child, 0, 0]), 0);

        let peek = [msg, 0, 0, 0, PM_REMOVE as u64];
        assert_eq!(
            invoke(&mut emu, User32::PostMessageA, &[hwnd, WM_APP as u64, 0, 0]),
            1
        );
        for id in [WM_APP, WM_PAINT, WM_PAINT] {
            assert_eq!(invoke(&mut emu, User32::PeekMessageW, &peek), 1);
            assert_eq!(emu.maps.read_dword(msg + word), Some(id));
            assert_eq!(read_pointer(&emu, msg), Some(hwnd));
        }
        assert_eq!(invoke(&mut emu, User32::BeginPaint, &[hwnd, 0]), 0);
        assert_eq!(invoke(&mut emu, User32::GetUpdateRect, &[hwnd, clip, 0]), 1);
        assert_eq!(read_coordinates(&emu, clip), [0, 9, 23, 39]);
        let dc = invoke(&mut emu, User32::BeginPaint, &[hwnd, paint]);
        assert_ne!(dc, 0);
        assert_eq!(read_pointer(&emu, paint), Some(dc));
        assert_eq!(read_coordinates(&emu, paint + word + 4), [0, 9, 23, 39]);
        assert_ne!(invoke(&mut emu, Gdi32::GetClipBox, &[dc, clip]), 0);
        assert_eq!(read_coordinates(&emu, clip), [0, 9, 23, 39]);
        assert_eq!(invoke(&mut emu, User32::EndPaint, &[hwnd, paint]), 1);
        assert_eq!(invoke(&mut emu, User32::PeekMessageW, &peek), 0);
    }
}

#[test]
fn redraw_distinguishes_internal_paint_from_dirty_regions() {
    let invoke = helpers::call_winapi;
    for is64 in [false, true] {
        let (mut emu, data) = prepare_winapi(is64);
        emu.set_api_mode(ApiMode::Strict);
        let hwnd = create_test_window(&mut emu, "visible");
        let window = emu.guest_windows.get_mut(hwnd).unwrap();
        window.style = WS_VISIBLE;
        window.bounds = [0, 0, 80, 60];
        let peek = [data, hwnd, 0, 0, PM_REMOVE as u64];
        assert_eq!(
            invoke(
                &mut emu,
                User32::RedrawWindow,
                &[hwnd, 0, 0, RDW_INTERNALPAINT as u64]
            ),
            1
        );
        assert_eq!(invoke(&mut emu, User32::GetUpdateRect, &[hwnd, data, 0]), 0);
        assert_eq!(
            invoke(
                &mut emu,
                User32::PeekMessageA,
                &[data, hwnd, 0, 0, (QS_TIMER << 16) as u64]
            ),
            0
        );
        assert_eq!(
            invoke(&mut emu, User32::PeekMessageA, &[data, hwnd, 0, 0, 0]),
            1
        );
        assert_eq!(invoke(&mut emu, User32::PeekMessageA, &peek), 1);
        assert_eq!(invoke(&mut emu, User32::PeekMessageA, &peek), 0);

        assert_eq!(invoke(&mut emu, User32::InvalidateRect, &[hwnd, 0, 0]), 1);
        for (left, right) in [(20, 40), (0, 20)] {
            invoke(&mut emu, User32::SetRect, &[data, left, 0, right, 60]);
            assert_eq!(invoke(&mut emu, User32::ValidateRect, &[hwnd, data]), 1);
        }
        assert_eq!(invoke(&mut emu, User32::GetUpdateRect, &[hwnd, data, 0]), 1);
        assert_eq!(read_coordinates(&emu, data), [40, 0, 80, 60]);
        let now = (RDW_INVALIDATE | RDW_UPDATENOW) as u64;
        assert_eq!(
            invoke(&mut emu, User32::RedrawWindow, &[hwnd, 0, 0, now]),
            1
        );
        assert_eq!(invoke(&mut emu, User32::PeekMessageA, &peek), 0);
        assert_eq!(invoke(&mut emu, User32::InvalidateRect, &[hwnd, 0, 0]), 1);
        assert_eq!(invoke(&mut emu, User32::DestroyWindow, &[hwnd]), 1);
        assert!(emu.guest_windows.user.paints.is_empty());
    }
}

#[test]
fn redraw_now_calls_the_window_procedure_with_a_live_update_region() {
    const CALLBACK: u64 = 0x2800_0000;
    let invoke = helpers::call_winapi;
    for is64 in [false, true] {
        let (mut emu, data) = prepare_winapi(is64);
        emu.set_api_mode(ApiMode::Strict);
        let hwnd = create_test_window(&mut emu, "paint callback");
        let window = emu.guest_windows.get_mut(hwnd).unwrap();
        window.style = WS_VISIBLE;
        window.bounds = [0, 0, 100, 90];
        window.window_procedure = Some(CALLBACK);
        emu.maps
            .create_map(
                "paint_callback",
                CALLBACK,
                0x1000,
                Permission::READ_WRITE_EXECUTE,
            )
            .unwrap();
        // Return without validating the update region.
        let ret: &[u8] = if is64 { &[0xc3] } else { &[0xc2, 16, 0] };
        emu.maps.write_bytes(CALLBACK, ret);
        emu.set_pc(CALLBACK + 0x80);
        let observed = data + 32;
        emu.maps.write_dword(observed, 0);
        emu.set_hook_on_pre_instruction(move |emu, pc, _, _| {
            if pc == CALLBACK {
                let (window, message) = if is64 {
                    (emu.regs().rcx, emu.regs().rdx as u32)
                } else {
                    let sp = emu.sp();
                    (
                        emu.maps.read_dword(sp + 4).unwrap() as u64,
                        emu.maps.read_dword(sp + 8).unwrap(),
                    )
                };
                assert_eq!((window, message), (hwnd, WM_PAINT));
                assert!(emu.guest_windows.user.paints.contains_key(&window));
                emu.maps.write_dword(observed, message);
                emu.regs_mut().rax = 0;
            }
            true
        });
        let region = invoke(&mut emu, Gdi32::CreateRectRgn, &[4, 5, 120, 45]);
        assert_ne!(region, 0);
        let now = (RDW_INVALIDATE | RDW_UPDATENOW) as u64;
        assert_eq!(
            invoke(&mut emu, User32::RedrawWindow, &[hwnd, 0, region, now]),
            1
        );
        assert_eq!(emu.maps.read_dword(observed), Some(WM_PAINT));
        assert_eq!(invoke(&mut emu, Gdi32::DeleteObject, &[region]), 1);
        assert_eq!(invoke(&mut emu, User32::GetUpdateRect, &[hwnd, data, 0]), 1);
        assert_eq!(read_coordinates(&emu, data), [4, 5, 100, 45]);
        assert_eq!(
            invoke(
                &mut emu,
                User32::DefWindowProcW,
                &[hwnd, WM_PAINT as u64, 0, 0]
            ),
            0
        );
        assert_eq!(invoke(&mut emu, User32::GetUpdateRect, &[hwnd, data, 0]), 0);
    }
}

#[test]
fn iconic_state_survives_visibility_changes_until_restore() {
    let invoke = helpers::call_winapi;
    for is64 in [false, true] {
        let (mut emu, _) = prepare_winapi(is64);
        emu.set_api_mode(ApiMode::Strict);
        let hwnd = create_test_window(&mut emu, "popup");
        let iconic = |emu: &mut Emu, hwnd| invoke(emu, User32::IsIconic, &[hwnd]);
        emu.set_last_error(ERROR_INVALID_DATA);
        assert_eq!(iconic(&mut emu, DESKTOP_WINDOW), 0);
        assert_eq!(iconic(&mut emu, hwnd), 0);
        assert_eq!(emu.get_last_error(), ERROR_INVALID_DATA);
        assert_eq!(invoke(&mut emu, User32::CloseWindow, &[hwnd]), 1);
        assert_eq!(iconic(&mut emu, hwnd), 1);
        for (command, expected) in [(SW_HIDE, 1), (SW_SHOWNA, 1), (SW_SHOW, 1), (SW_RESTORE, 0)] {
            invoke(&mut emu, User32::ShowWindow, &[hwnd, command as u64]);
            assert_eq!(iconic(&mut emu, hwnd), expected);
        }
        assert_eq!(invoke(&mut emu, User32::DestroyWindow, &[hwnd]), 1);
        for invalid in [0, hwnd] {
            emu.set_last_error(0);
            assert_eq!(iconic(&mut emu, invalid), 0);
            assert_eq!(emu.get_last_error(), ERROR_INVALID_WINDOW_HANDLE);
        }
    }
}

#[test]
fn private_dialog_messages_return_the_message_result_instead_of_the_callback_flag() {
    const CALLBACK: u64 = 0x2800_0000;
    const PRIVATE: u32 = WM_USER + 5;
    const RESULT_SLOT: u64 = DWLP_MSGRESULT as u64;
    let invoke = helpers::call_winapi;
    for is64 in [false, true] {
        let (mut emu, data) = prepare_winapi(is64);
        emu.set_api_mode(ApiMode::Strict);
        let (get, set) = if is64 {
            (User32::GetWindowLongPtrW, User32::SetWindowLongPtrA)
        } else {
            (User32::GetWindowLongW, User32::SetWindowLongA)
        };
        let result = if is64 { 0x123_4567_89ab } else { 0x8765_4321 };
        let parent = create_test_window(&mut emu, "parent");
        let mut template = Vec::from(WS_CHILD.to_le_bytes());
        template.extend(0u32.to_le_bytes());
        template.extend(
            [0u16, 0, 0, 80, 60, 0, 0, 0]
                .into_iter()
                .flat_map(u16::to_le_bytes),
        );
        assert!(emu.maps.write_bytes(data, &template));
        emu.maps
            .create_map(
                "dialog_result",
                CALLBACK,
                0x1000,
                Permission::READ_WRITE_EXECUTE,
            )
            .unwrap();
        let ret: &[u8] = if is64 { &[0xc3] } else { &[0xc2, 16, 0] };
        emu.maps.write_bytes(CALLBACK, ret);
        emu.set_pc(CALLBACK + 0x80);
        let observed = data + 128;
        emu.set_hook_on_pre_instruction(move |emu, pc, _, _| {
            if pc != CALLBACK {
                return true;
            }
            let [hwnd, msg, wparam, lparam] = if is64 {
                let regs = emu.regs();
                [regs.rcx, regs.rdx, regs.r8, regs.r9]
            } else {
                [4, 8, 12, 16].map(|offset| emu.maps.read_dword(emu.sp() + offset).unwrap() as u64)
            };
            emu.maps.write_dword(observed, msg as u32);
            if msg as u32 == PRIVATE {
                assert_eq!(lparam, result);
                assert_eq!(invoke(emu, get, &[hwnd, RESULT_SLOT]), 0);
                if wparam != 2 {
                    assert_eq!(invoke(emu, set, &[hwnd, RESULT_SLOT, lparam]), 0);
                }
                emu.regs_mut().rax = wparam;
            } else {
                emu.regs_mut().rax = 0;
            }
            true
        });
        let dialog = invoke(
            &mut emu,
            User32::CreateDialogIndirectParamW,
            &[0, data, parent, CALLBACK, 0],
        );
        assert_ne!(dialog, 0);
        for (send, handled, expected) in [
            (User32::SendMessageA, 1, result),
            (User32::SendMessageW, 2, 0),
            (User32::SendMessageW, 0, 0),
        ] {
            emu.maps.write_dword(observed, 0);
            assert_eq!(
                invoke(&mut emu, send, &[dialog, PRIVATE as u64, handled, result]),
                expected
            );
            assert_eq!(emu.maps.read_dword(observed), Some(PRIVATE));
        }
        assert_eq!(invoke(&mut emu, get, &[dialog, RESULT_SLOT]), result);
        assert_eq!(
            invoke(
                &mut emu,
                User32::PostMessageW,
                &[dialog, PRIVATE as u64, 1, result]
            ),
            1
        );
        assert_eq!(
            invoke(&mut emu, User32::GetMessageA, &[data, dialog, 0, 0]),
            1
        );
        assert_eq!(invoke(&mut emu, User32::DispatchMessageA, &[data]), result);
    }
}

#[test]
fn display_text_advances_the_current_position_only_when_requested() {
    for is64 in [false, true] {
        let (mut emu, data) = prepare_winapi(is64);
        let dc = call(&mut emu, "user32.dll", "GetDC", &[0]);
        let lib = "gdi32.dll";
        let previous = data + 64;
        emu.maps.write_string(data, "abc");
        call(&mut emu, lib, "MoveToEx", &[dc, 10, 20, 0]);
        assert_eq!(call(&mut emu, lib, "TextOutA", &[dc, 5, 6, data, 3]), 1);
        assert_eq!(
            call(&mut emu, lib, "SetTextAlign", &[dc, TA_UPDATECP as u64]),
            0
        );
        emu.maps.write_wide_string(data, "xyz");
        assert_eq!(call(&mut emu, lib, "TextOutW", &[dc, 5, 6, data, 3]), 1);
        let clipped_opaque = (ETO_OPAQUE | ETO_CLIPPED) as u64;
        assert_eq!(
            call(
                &mut emu,
                lib,
                "ExtTextOutW",
                &[dc, 5, 6, clipped_opaque, previous, data, 3, 0]
            ),
            1
        );
        assert_eq!(
            call(
                &mut emu,
                lib,
                "ExtTextOutA",
                &[dc, 5, 6, clipped_opaque, 0, data, 3, 0]
            ),
            0
        );
        assert_eq!(call(&mut emu, lib, "TextOutA", &[dc, 5, 6, 0, 3]), 0);
        call(&mut emu, lib, "MoveToEx", &[dc, 0, 0, previous]);
        assert_eq!(emu.maps.read_dword(previous), Some(10 + 6 * 8));
        assert_eq!(emu.maps.read_dword(previous + 4), Some(20));
    }
}

#[test]
fn selected_font_dimensions_drive_metrics_widths_and_text_extents() {
    for is64 in [false, true] {
        let (mut emu, data) = prepare_winapi(is64);
        let invoke = helpers::call_winapi;
        let dc = invoke(&mut emu, Gdi32::CreateCompatibleDC, &[0]);
        emu.maps.write_string(data, "Arial");
        let font = invoke(
            &mut emu,
            Gdi32::CreateFontA,
            &[18, 7, 0, 0, 400, 0, 0, 0, 0, 0, 0, 0, 0, data],
        );
        invoke(&mut emu, Gdi32::SelectObject, &[dc, font]);
        let out = data + 96;
        for (api, wide) in [
            (Gdi32::GetTextExtentPoint32A, false),
            (Gdi32::GetTextExtentPoint32W, true),
        ] {
            if wide {
                emu.maps.write_wide_string(data, "abc");
            }
            assert_eq!(invoke(&mut emu, api, &[dc, data, 3, out]), 1);
            assert_eq!(emu.maps.read_dword(out), Some(21));
            assert_eq!(emu.maps.read_dword(out + 4), Some(18));
        }
        let flags = DT_CALCRECT | DT_WORDBREAK | DT_NOPREFIX | DT_EXPANDTABS;
        for (api, wide, text, w, h) in [
            (User32::DrawTextW, true, "", 0, 0),
            (User32::DrawTextA, false, "abc", 21, 18),
            (User32::DrawTextW, true, "ab cd", 14, 36),
            (User32::DrawTextW, true, "abcd", 28, 18),
        ] {
            if wide {
                emu.maps.write_wide_string(data, text);
            } else {
                emu.maps.write_string(data, text);
            }
            invoke(&mut emu, User32::SetRect, &[out, 1, 2, 22, 2]);
            let result = invoke(
                &mut emu,
                api,
                &[dc, data, u32::MAX as u64, out, flags as u64],
            );
            assert_eq!(result, h.max(1) as u64);
            assert_eq!(emu.maps.read_dword(out + 8), Some(1 + w));
            assert_eq!(emu.maps.read_dword(out + 12), Some(2 + h));
        }
        assert_eq!(invoke(&mut emu, Gdi32::GetTextMetricsA, &[dc, out]), 1);
        assert_eq!(emu.maps.read_dword(out), Some(18));
        assert_eq!(emu.maps.read_dword(out + 20), Some(7));
        assert_eq!(
            invoke(&mut emu, Gdi32::GetCharWidth32W, &[dc, 65, 66, out]),
            1
        );
        assert_eq!(emu.maps.read_dword(out + 4), Some(7));
    }
}

#[test]
fn window_position_changes_sibling_order_without_resizing() {
    for is64 in [false, true] {
        let (mut emu, _) = prepare_winapi(is64);
        let first = create_test_window(&mut emu, "first");
        let second = create_test_window(&mut emu, "second");
        let original = emu.guest_windows.get(second).unwrap().bounds;
        let invoke = helpers::call_winapi;
        assert_eq!(
            invoke(
                &mut emu,
                User32::SetWindowPos,
                &[second, 0, 12, 25, 0, 0, 1]
            ),
            1
        );
        assert_eq!(
            emu.guest_windows.get(second).unwrap().bounds,
            [12, 25, original[2], original[3]]
        );
        for (hwnd, relation, expected) in [
            (first, GW_HWNDFIRST, second),
            (second, GW_HWNDNEXT, first),
            (first, GW_HWNDPREV, second),
        ] {
            assert_eq!(
                invoke(&mut emu, User32::GetWindow, &[hwnd, relation as u64]),
                expected
            );
        }
        let bounds = emu.guest_windows.get(first).unwrap().bounds;
        assert_eq!(invoke(&mut emu, User32::BringWindowToTop, &[first]), 1);
        assert_eq!(invoke(&mut emu, User32::GetActiveWindow, &[]), first);
        assert_eq!(
            invoke(&mut emu, User32::GetWindow, &[second, GW_HWNDFIRST as u64]),
            first
        );
        assert_eq!(emu.guest_windows.get(first).unwrap().bounds, bounds);
        assert_eq!(invoke(&mut emu, User32::BringWindowToTop, &[0]), 0);
        assert_eq!(emu.get_last_error(), ERROR_INVALID_WINDOW_HANDLE);
    }
}

#[test]
fn edit_selection_round_trips_and_collapses_in_both_directions() {
    for is64 in [false, true] {
        let (mut emu, data) = prepare_winapi(is64);
        let edit = create_test_window(&mut emu, "abcde");
        let control = emu.guest_windows.get_mut(edit).unwrap();
        control.class = "Edit".into();
        control.title = "abcde".into();
        for (start, end, lo, hi) in [
            (0, u32::MAX, 0, 5),
            (4, 1, 1, 4),
            (u32::MAX, 0, 1, 1),
            (3, 99, 3, 5),
        ] {
            helpers::call_winapi(
                &mut emu,
                User32::SendMessageW,
                &[edit, EM_SETSEL as u64, start as u64, end as u64],
            );
            let result = helpers::call_winapi(
                &mut emu,
                User32::SendMessageA,
                &[edit, EM_GETSEL as u64, data, data + 4],
            );
            assert_eq!(result, ((hi << 16) | lo) as u64);
            assert_eq!(emu.maps.read_dword(data), Some(lo));
            assert_eq!(emu.maps.read_dword(data + 4), Some(hi));
        }
        emu.maps.write_wide_string(data, "XY");
        helpers::call_winapi(
            &mut emu,
            User32::SendMessageW,
            &[edit, EM_REPLACESEL as u64, 0, data],
        );
        assert_eq!(emu.guest_windows.get(edit).unwrap().title, "abcXY");
        emu.maps.write_string(data, "!");
        helpers::call_winapi(
            &mut emu,
            User32::SendMessageA,
            &[edit, EM_REPLACESEL as u64, 0, data],
        );
        assert_eq!(emu.guest_windows.get(edit).unwrap().title, "abcXY!");
    }
}

#[test]
fn get_window_walks_direct_siblings_and_distinguishes_owners() {
    for is64 in [false, true] {
        let (mut emu, _) = prepare_winapi(is64);
        let root = create_test_window(&mut emu, "root");
        let first = create_test_window(&mut emu, "first");
        let nested = create_test_window(&mut emu, "nested");
        let popup = create_test_window(&mut emu, "owned");
        let last = create_test_window(&mut emu, "last");
        for (child, parent) in [(first, root), (nested, first), (last, root)] {
            let window = emu.guest_windows.get_mut(child).unwrap();
            window.parent = parent;
            window.style = WS_CHILD;
        }
        emu.guest_windows.get_mut(popup).unwrap().owner = root;
        for (hwnd, command, expected) in [
            (DESKTOP_WINDOW, GW_CHILD, root),
            (root, GW_CHILD, first),
            (first, GW_CHILD, nested),
            (nested, GW_CHILD, 0),
            (first, GW_HWNDNEXT, last),
            (last, GW_HWNDPREV, first),
            (first, GW_HWNDPREV, 0),
            (last, GW_HWNDNEXT, 0),
            (last, GW_HWNDFIRST, first),
            (first, GW_HWNDLAST, last),
            (first, GW_OWNER, 0),
            (popup, GW_OWNER, root),
            (root, GW_ENABLEDPOPUP, popup),
            (first, GW_ENABLEDPOPUP, first),
        ] {
            assert_eq!(
                helpers::call_winapi(&mut emu, User32::GetWindow, &[hwnd, command as u64]),
                expected
            );
        }
        assert_eq!(
            helpers::call_winapi(&mut emu, User32::GetWindow, &[0, GW_CHILD as u64]),
            0
        );
        assert_eq!(emu.get_last_error(), ERROR_INVALID_WINDOW_HANDLE);
    }
}

#[test]
fn send_dialog_item_message_resolves_a_direct_control_and_returns_the_previous_image() {
    for is64 in [false, true] {
        let (mut emu, _) = prepare_winapi(is64);
        let dialog = create_test_window(&mut emu, "dialog");
        let control = create_test_window(&mut emu, "picture");
        let child = emu.guest_windows.get_mut(control).unwrap();
        child.parent = dialog;
        child.style = WS_CHILD;
        child.control_id = 108;
        let send = |emu: &mut Emu, api, id, message, value| {
            call(
                emu,
                "user32.dll",
                api,
                &[dialog, id, message as u64, 0, value],
            )
        };
        let wide = "SendDlgItemMessageW";
        let ansi = "SendDlgItemMessageA";
        assert_eq!(send(&mut emu, wide, 108, STM_SETIMAGE, 2), 0);
        assert_eq!(send(&mut emu, ansi, 108, STM_GETIMAGE, 0), 2);
        assert_eq!(send(&mut emu, wide, 108, STM_SETIMAGE, 3), 2);
        assert_eq!(
            helpers::call_winapi(
                &mut emu,
                User32::SendMessageW,
                &[control, STM_GETIMAGE as u64, 0, 0]
            ),
            3
        );
        assert_eq!(send(&mut emu, ansi, 108, STM_SETIMAGE, 0), 3);
        assert_eq!(send(&mut emu, wide, 109, STM_GETIMAGE, 0), 0);
        assert_eq!(emu.get_last_error(), ERROR_CONTROL_ID_NOT_FOUND);
    }
}

#[test]
fn edit_limits_and_backgrounds_respect_the_control_class_across_ansi_and_unicode_calls() {
    for is64 in [false, true] {
        let (mut emu, data) = prepare_winapi(is64);
        emu.set_api_mode(ApiMode::Strict);
        let parent = create_test_window(&mut emu, "parent");
        emu.maps.write_string(data, "RichEdit20W");
        let control = |emu: &mut Emu, id| {
            helpers::call_winapi(
                emu,
                User32::CreateWindowExA,
                &[0, data, 0, WS_CHILD as u64, 0, 0, 100, 8, parent, id, 0, 0],
            )
        };
        let first = control(&mut emu, 104);
        let other = control(&mut emu, 105);
        let limit = |emu: &mut Emu, hwnd| {
            helpers::call_winapi(
                emu,
                User32::SendMessageA,
                &[hwnd, EM_GETLIMITTEXT as u64, 0, 0],
            )
        };
        let large_limit = 4 * 1024 * 1024;
        helpers::call_winapi(
            &mut emu,
            User32::SendMessageW,
            &[first, EM_EXLIMITTEXT as u64, 0, large_limit],
        );
        assert_eq!(limit(&mut emu, first), large_limit);
        for (export, size) in [(User32::SendMessageW, 92u32), (User32::SendMessageA, 84)] {
            emu.maps.write_dword(data, size);
            emu.maps.write_dword(data + size as u64, u32::MAX);
            let mask =
                helpers::call_winapi(&mut emu, export, &[first, EM_GETCHARFORMAT as u64, 0, data]);
            const DEFAULT_HEIGHT_TWIPS: u32 = 200;
            assert_eq!(mask, (CFM_SIZE | CFM_COLOR | CFM_BOLD) as u64);
            assert_eq!(emu.maps.read_dword(data), Some(size));
            assert_eq!(emu.maps.read_dword(data + 4), Some(mask as u32));
            assert_eq!(emu.maps.read_dword(data + 8), Some(CFE_AUTOCOLOR));
            assert_eq!(emu.maps.read_dword(data + 12), Some(DEFAULT_HEIGHT_TWIPS));
            assert_eq!(emu.maps.read_dword(data + size as u64), Some(u32::MAX));
        }
        emu.maps.write_dword(data, 92);
        emu.maps.write_dword(data + 4, CFM_BOLD);
        emu.maps.write_dword(data + 8, CFE_BOLD);
        assert_eq!(
            helpers::call_winapi(
                &mut emu,
                User32::SendMessageW,
                &[first, EM_SETCHARFORMAT as u64, SCF_SELECTION, data]
            ),
            1
        );
        for (hwnd, which, bold) in [
            (first, SCF_SELECTION, CFE_BOLD),
            (first, 0, 0),
            (other, SCF_SELECTION, 0),
        ] {
            helpers::call_winapi(
                &mut emu,
                User32::SendMessageW,
                &[hwnd, EM_GETCHARFORMAT as u64, which, data],
            );
            assert_eq!(emu.maps.read_dword(data + 8).unwrap() & CFE_BOLD, bold);
        }
        assert_eq!(limit(&mut emu, other), 32_767);
        helpers::call_winapi(
            &mut emu,
            User32::SendMessageA,
            &[first, EM_SETLIMITTEXT as u64, 25, 0],
        );
        assert_eq!(limit(&mut emu, first), 25);
        helpers::call_winapi(
            &mut emu,
            User32::SendMessageW,
            &[first, EM_EXLIMITTEXT as u64, 0, 0],
        );
        assert_eq!(limit(&mut emu, first), 64 * 1024);
        emu.maps.write_string(data, "Edit");
        let plain = control(&mut emu, 101);
        assert_eq!(limit(&mut emu, plain), 30_000);
        let send = |emu: &mut Emu, message: u32, wp, lp| {
            helpers::call_winapi(emu, User32::SendMessageW, &[plain, message as u64, wp, lp])
        };
        const BACKGROUND: u64 = 0x30_30_30;
        const SYSTEM_WINDOW: u64 = 0xff_ff_ff;
        assert_eq!(send(&mut emu, EM_SETBKGNDCOLOR, 0, BACKGROUND), 0);
        let background = |emu: &mut Emu, hwnd, system| {
            helpers::call_winapi(
                emu,
                User32::SendMessageW,
                &[hwnd, EM_SETBKGNDCOLOR as u64, system, BACKGROUND],
            )
        };
        assert_eq!(background(&mut emu, first, 0), SYSTEM_WINDOW);
        assert_eq!(background(&mut emu, other, 1), SYSTEM_WINDOW);
        assert_eq!(background(&mut emu, first, 1), BACKGROUND);
        assert_eq!(background(&mut emu, first, 0), SYSTEM_WINDOW);
        assert_eq!(send(&mut emu, EM_SETLIMITTEXT, 25, 0), 1);
        assert_eq!(send(&mut emu, EM_EXLIMITTEXT, 0, 64 * 1024), 0);
        assert_eq!(limit(&mut emu, plain), 25);
        assert_eq!(send(&mut emu, EM_SETLIMITTEXT, 0, 0), 1);
        assert_eq!(limit(&mut emu, plain), i32::MAX as u64 - 1);
        assert!(!emu.api_policy.stopped());
        helpers::call_winapi(&mut emu, User32::DestroyWindow, &[parent]);
    }
}

#[test]
fn system_colors_distinguish_gray_text_and_return_zero_for_unknown_indices() {
    for is64 in [false, true] {
        let (mut emu, _) = prepare_winapi(is64);
        emu.set_api_mode(ApiMode::Strict);
        let mut color =
            |index: u32| helpers::call_winapi(&mut emu, User32::GetSysColor, &[index as u64]);
        assert_ne!(color(COLOR_GRAYTEXT), color(COLOR_WINDOWTEXT));
        assert_ne!(color(COLOR_GRAYTEXT), color(COLOR_BTNFACE));
        assert_eq!(color(COLOR_WINDOW), 0xffffff);
        assert_eq!(color(u32::MAX), 0);
        assert!(!emu.api_policy.stopped());
    }
}

#[test]
fn draw_edge_adjusts_only_requested_sides_of_the_display_rect() {
    const ADJUST_LEFT_BOTTOM: u32 = BF_ADJUST | BF_LEFT | BF_BOTTOM;
    for is64 in [false, true] {
        let (mut emu, data) = prepare_winapi(is64);
        let dc = call(&mut emu, "user32.dll", "GetDC", &[0]);
        for (i, n) in [10, 20, 40, 60].into_iter().enumerate() {
            assert!(emu.maps.write_dword(data + 4 * i as u64, n));
        }
        for (flags, rect) in [
            (BF_RECT, [10, 20, 40, 60]),
            (ADJUST_LEFT_BOTTOM, [12, 20, 40, 58]),
        ] {
            assert_eq!(
                call(
                    &mut emu,
                    "user32.dll",
                    "DrawEdge",
                    &[dc, data, EDGE_RAISED as u64, flags as u64]
                ),
                1
            );
            for (i, n) in rect.into_iter().enumerate() {
                assert_eq!(emu.maps.read_dword(data + 4 * i as u64), Some(n));
            }
        }
    }
}
