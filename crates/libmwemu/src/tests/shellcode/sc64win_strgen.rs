use crate::emu64;
use crate::tests::helpers;

#[test]
// build string: cargo run --release -- -6 -f test/sc64lin_strgen.bin -vv -c 232 -s 0x329ec8
pub fn sc64win_strgen() {
    helpers::setup();

    let mut emu = emu64();
    emu.set_verbose(3);
    emu.cfg.maps_folder = helpers::fixture_maps64();
    emu.load_code(&sample!("sc64win_strgen.bin")).unwrap();
    emu.run_to(231).unwrap();
    let s = emu.maps.read_string(0x329ec8);
    assert_eq!(s, "http://something.com/");
}
