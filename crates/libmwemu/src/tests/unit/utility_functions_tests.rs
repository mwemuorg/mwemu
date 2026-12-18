use crate::utils::helpers::{color_enabled, disable_color, enable_color, likely, unlikely};

#[test]
fn color_toggle_is_idempotent() {
    // All calls share a process-wide flag, so keep its transitions in one test.
    assert!(color_enabled());
    for _ in 0..2 {
        disable_color();
        assert!(!color_enabled());
    }
    for _ in 0..2 {
        enable_color();
        assert!(color_enabled());
    }
}

#[test]
fn branch_hints_preserve_the_condition() {
    for condition in [true, false] {
        assert_eq!(likely(condition), condition);
        assert_eq!(unlikely(condition), condition);
    }
}
