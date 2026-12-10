use std::thread;

use crate::emu64;
use crate::tests::helpers::{self, roundtrip_snapshot};

#[test]
fn should_serialize() {
    helpers::setup();
    thread::Builder::new()
        .stack_size(1024 * 29055)
        .spawn(|| {
            let mut emu = emu64();
            emu.cfg.maps_folder = helpers::fixture_maps64();
            emu.load_code(&sample!("exe64win_msgbox.bin"))
                .expect("load PE fixture");
            emu.regs_mut().rdx = 1;

            let restored = roundtrip_snapshot(&emu);
            assert_eq!(restored.regs().rdx, 1);
        })
        .unwrap()
        .join()
        .unwrap();
}
