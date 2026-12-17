use crate::api::windows::policy::{ApiDisposition, ApiMode, ApiStopReason};
use crate::emu32;
use crate::tests::helpers;

#[test]
fn sc32win_peb_ldr_rot() {
    const HEADER_ADDRESS: u64 = 0x3c01b8;

    helpers::setup();
    let mut emu = emu32();
    emu.set_api_mode(ApiMode::Strict);
    emu.cfg.maps_folder = helpers::fixture_maps32();
    emu.load_code(&sample!("sc32win_peb_ldr_rot.bin")).unwrap();

    // The guest prepares the header before its first unsupported WinINet call.
    emu.run(None)
        .expect_err("strict mode should stop at InternetSetOptionA");
    let outcome = emu.api_policy.last_outcome.as_ref().unwrap();
    assert_eq!(outcome.call.name, "InternetSetOptionA");
    assert_eq!(
        outcome.disposition,
        ApiDisposition::Stopped(ApiStopReason::StrictPolicy)
    );

    let header = emu.regs().get_ebx();
    assert_eq!(header, HEADER_ADDRESS);
    assert!(emu.maps.read_string(header).starts_with("Host: msn.com"));
}
