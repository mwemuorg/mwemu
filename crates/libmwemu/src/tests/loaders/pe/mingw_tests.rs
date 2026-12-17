use crate::tests::helpers;
use crate::{emu32, emu64};

#[test]
fn mingw32_executes() {
    helpers::setup();

    let mut emu = emu32();
    emu.cfg.maps_folder = helpers::fixture_maps32();

    emu.cfg.skip_unimplemented = true;
    let sample = sample!("exe32win_mingw.bin");
    emu.load_code(&sample).unwrap();
    // Keep this test aligned with the CLI check window where execution reaches ~119.
    emu.run_to(119)
        .expect("mingw32 should reach the early execution window");
    assert!(emu.pos >= 119);
}

#[test]
fn mingw64_executes() {
    helpers::setup();

    let mut emu = emu64();
    emu.cfg.maps_folder = helpers::fixture_maps64();

    let sample = sample!("exe64win_mingw.bin");
    emu.load_code(&sample).unwrap();
    emu.run_to(100).unwrap();
}
