use crate::emu64;
use crate::tests::helpers;

#[test]
// this tests a windows 64bits shellcode, and pointing o sockaddr structure.
// also tests steps.
pub fn sc64win_metasploit() {
    helpers::setup();

    let mut emu = emu64();
    emu.cfg.maps_folder = helpers::fixture_maps64();

    let sample = sample!("sc64win_metasploit.bin");
    emu.load_code(&sample).unwrap();
    //emu.set_verbose(3);
    assert_eq!(emu.run(Some(0x3c00c8)).unwrap(), 0x3c00c8);
    emu.step();
    assert_eq!(emu.run(Some(0x3c00c8)).unwrap(), 0x3c00c8);
    emu.step();
    assert_eq!(emu.run(Some(0x3c00c8)).unwrap(), 0x3c00c8);
    emu.step();
    assert_eq!(emu.run(Some(0x3c00c8)).unwrap(), 0x3c00c8);
    //emu.spawn_console();

    let stack = emu.regs().rsp;
    let sockaddr_ptr = emu.maps.read_qword(stack + 8).unwrap();
    let sockaddr = emu.maps.read_qword(sockaddr_ptr).unwrap();

    assert_eq!(sockaddr, 0x12c190a5c110002);
}
