use crate::emu64;
use crate::tests::helpers;

#[test]
// this tests a linux 64bits flags
pub fn elf64lin_flags() {
    helpers::setup();

    let mut emu = emu64();

    let sample = sample!("elf64lin_flags.bin");
    emu.load_code(&sample).unwrap();

    // test instruction add
    assert_eq!(emu.run(Some(0x401014)).unwrap(), 0x401014);
    assert!(emu.flags().f_cf);
    assert!(!emu.flags().f_of);
    assert!(emu.flags().f_zf);
    assert!(!emu.flags().f_sf);
    assert!(emu.flags().f_pf);

    // test instruction sub
    assert_eq!(emu.run(Some(0x40102a)).unwrap(), 0x40102a);
    assert!(!emu.flags().f_cf);
    assert!(!emu.flags().f_of);
    assert!(emu.flags().f_zf);
    assert!(!emu.flags().f_sf);
    assert!(emu.flags().f_pf);

    // test instruction cmp
    assert_eq!(emu.run(Some(0x401040)).unwrap(), 0x401040);
    assert!(emu.flags().f_cf);
    assert!(!emu.flags().f_of);
    assert!(!emu.flags().f_zf);
    assert!(emu.flags().f_sf);
    assert!(!emu.flags().f_pf);

    // test instruction test
    assert_eq!(emu.run(Some(0x401056)).unwrap(), 0x401056);
    assert!(!emu.flags().f_cf);
    assert!(!emu.flags().f_of);
    assert!(emu.flags().f_zf);
    assert!(!emu.flags().f_sf);
    assert!(emu.flags().f_pf);

    // test and
    assert_eq!(emu.run(Some(0x40106c)).unwrap(), 0x40106c);
    assert!(!emu.flags().f_cf);
    assert!(!emu.flags().f_of);
    assert!(emu.flags().f_zf);
    assert!(!emu.flags().f_sf);
    assert!(emu.flags().f_pf);

    // test or with 0x0
    assert_eq!(emu.run(Some(0x401087)).unwrap(), 0x401087);
    assert!(!emu.flags().f_cf);
    assert!(!emu.flags().f_of);
    assert!(!emu.flags().f_zf);
    assert!(emu.flags().f_sf);
    assert!(emu.flags().f_pf);

    // test shl
    assert_eq!(emu.run(Some(0x40109d)).unwrap(), 0x40109d);
    assert!(emu.flags().f_cf);
    assert!(emu.flags().f_of);
    assert!(emu.flags().f_zf);
    assert!(!emu.flags().f_sf);
    assert!(emu.flags().f_pf);

    // test add
    assert_eq!(emu.run(Some(0x4010b8)).unwrap(), 0x4010b8);
    assert!(!emu.flags().f_cf);
    assert!(emu.flags().f_of);
    assert!(!emu.flags().f_zf);
    assert!(emu.flags().f_sf);
    assert!(emu.flags().f_pf);
}
