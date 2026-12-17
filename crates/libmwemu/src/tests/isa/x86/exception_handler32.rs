use crate::emu32;
use crate::tests::helpers;

#[test]
// context objects for exception recovering
pub fn exception_handler32() {
    helpers::setup();

    let mut emu = emu32();
    emu.cfg.maps_folder = helpers::fixture_maps32();
    emu.load_code(&sample!("exe32win_exception_handler.bin"))
        .unwrap();
}
