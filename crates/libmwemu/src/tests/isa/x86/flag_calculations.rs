use crate::flags::Flags;

#[test]
fn parity_flag_uses_only_the_low_byte() {
    let mut flags = Flags::new();
    for value in u8::MIN..=u8::MAX {
        flags.calc_flags(0x0100 | value as u64, u16::BITS);
        let even = value.count_ones().is_multiple_of(2);
        assert_eq!(flags.pf(), even, "lazy PF for {value:#04x}");
        flags.materialize_lazy();
        assert_eq!(flags.f_pf, even, "materialized PF for {value:#04x}");
    }
}
