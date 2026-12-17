use crate::emu32;
use crate::tests::helpers;

#[test]
// this tests a windows 32bits executable, that require iat binding of multiple libs.
pub fn exe32win_minecraft() {
    helpers::setup();

    let mut emu = emu32();
    emu.cfg.maps_folder = helpers::fixture_maps32();

    let sample = sample!("exe32win_minecraft.bin");
    emu.load_code(&sample).unwrap();
    assert_eq!(emu.run(Some(0x403740)).unwrap(), 0x403740);

    assert_eq!(emu.regs().get_ebx(), 2);
}
