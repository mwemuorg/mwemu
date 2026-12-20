//! Unrounded intermediate for x87 results. It carries a 128-bit significand so a
//! series loses nothing that matters before the single rounding to 64 bits.

use super::f80::{F80, F80_EXP_BIAS, GUARD_BITS, INT_BIT_SHIFT, MANTISSA_BITS, shift_with_sticky};

const TOP_BIT: u32 = u128::BITS - 1;

/// `mantissa / 2^127 * 2^exponent`. The mantissa keeps bit 127 set, or is zero for zero.
/// An inexact operation truncates the magnitude and sets the lowest bit, so the
/// final rounding still sees on which side of a representable value the result lies.
#[derive(Copy, Clone)]
pub(super) struct Wide {
    pub(super) negative: bool,
    pub(super) exponent: i32,
    pub(super) mantissa: u128,
}

impl Wide {
    pub(super) const ZERO: Wide = Wide {
        negative: false,
        exponent: 0,
        mantissa: 0,
    };
    pub(super) const ONE: Wide = Wide {
        negative: false,
        exponent: 0,
        mantissa: 1 << TOP_BIT,
    };

    /// `magnitude * 2^scale`
    pub(super) fn scaled(negative: bool, magnitude: u128, scale: i32) -> Wide {
        if magnitude == 0 {
            return Wide {
                negative,
                ..Wide::ZERO
            };
        }
        let shift = magnitude.leading_zeros();
        Wide {
            negative,
            exponent: (TOP_BIT - shift) as i32 + scale,
            mantissa: magnitude << shift,
        }
    }

    pub(super) fn integer(value: i64) -> Wide {
        Wide::scaled(value < 0, value.unsigned_abs().into(), 0)
    }

    pub(super) fn from_f80(value: F80) -> Wide {
        if value.get_mantissa() == 0 {
            return Wide {
                negative: value.get_sign(),
                ..Wide::ZERO
            };
        }
        let (exponent, significand) = value.normalized_parts();
        let scale = exponent - F80_EXP_BIAS - INT_BIT_SHIFT as i32;
        Wide::scaled(value.get_sign(), significand, scale)
    }

    pub(super) fn round(self, control: u16) -> F80 {
        let mut result = F80::new();
        if self.is_zero() {
            result.set_sign(self.negative);
            return result;
        }
        let sum = shift_with_sticky(self.mantissa, u128::BITS - MANTISSA_BITS - GUARD_BITS);
        result.set_rounded(sum, self.exponent + F80_EXP_BIAS, self.negative, control);
        result
    }

    pub(super) fn is_zero(self) -> bool {
        self.mantissa == 0
    }

    pub(super) fn negated(self) -> Wide {
        Wide {
            negative: !self.negative,
            ..self
        }
    }

    pub(super) fn magnitude(self) -> Wide {
        Wide {
            negative: false,
            ..self
        }
    }

    pub(super) fn times_power_of_two(self, power: i32) -> Wide {
        if self.is_zero() {
            return self;
        }
        Wide {
            exponent: self.exponent + power,
            ..self
        }
    }

    /// Compares magnitudes and ignores the signs.
    pub(super) fn exceeds(self, other: Wide) -> bool {
        !self.is_zero()
            && (other.is_zero()
                || (self.exponent, self.mantissa) > (other.exponent, other.mantissa))
    }

    pub(super) fn add(self, other: Wide) -> Wide {
        if other.is_zero() {
            return self;
        }
        if self.is_zero() {
            return other;
        }
        let (large, small) = if other.exceeds(self) {
            (other, self)
        } else {
            (self, other)
        };
        let gap = (large.exponent - small.exponent) as u32;
        let aligned = small.mantissa.checked_shr(gap).unwrap_or(0);
        let inexact = aligned.checked_shl(gap) != Some(small.mantissa);
        if large.negative != small.negative {
            // The discarded part borrows one unit. The sticky bit marks the rest.
            let difference = large.mantissa - aligned - u128::from(inexact);
            let scale = large.exponent - TOP_BIT as i32;
            let exact = Wide::scaled(large.negative, difference, scale);
            return Wide {
                mantissa: exact.mantissa | u128::from(inexact),
                ..exact
            };
        }
        let (sum, carry) = large.mantissa.overflowing_add(aligned);
        if carry {
            Wide {
                exponent: large.exponent + 1,
                mantissa: (sum >> 1) | (1 << TOP_BIT) | (sum & 1) | u128::from(inexact),
                ..large
            }
        } else {
            Wide {
                mantissa: sum | u128::from(inexact),
                ..large
            }
        }
    }

    pub(super) fn sub(self, other: Wide) -> Wide {
        self.add(other.negated())
    }

    pub(super) fn mul(self, other: Wide) -> Wide {
        let negative = self.negative != other.negative;
        if self.is_zero() || other.is_zero() {
            return Wide {
                negative,
                ..Wide::ZERO
            };
        }
        let (low, high) = self.mantissa.carrying_mul(other.mantissa, 0);
        let exponent = self.exponent + other.exponent;
        if high >> TOP_BIT != 0 {
            Wide {
                negative,
                exponent: exponent + 1,
                mantissa: high | u128::from(low != 0),
            }
        } else {
            Wide {
                negative,
                exponent,
                mantissa: (high << 1) | (low >> TOP_BIT) | u128::from(low << 1 != 0),
            }
        }
    }

    /// Restoring division, one quotient bit per step. The divisor must not be zero.
    pub(super) fn div(self, other: Wide) -> Wide {
        let negative = self.negative != other.negative;
        if self.is_zero() {
            return Wide {
                negative,
                ..Wide::ZERO
            };
        }
        let divisor = other.mantissa;
        let mut remainder = self.mantissa;
        let mut exponent = self.exponent - other.exponent;
        // The remainder is conceptually 129 bits wide. `overflow` holds its top bit.
        let mut overflow = remainder < divisor;
        if overflow {
            remainder <<= 1;
            exponent -= 1;
        }
        let mut quotient = 0u128;
        for _ in 0..u128::BITS {
            let bit = overflow || remainder >= divisor;
            if bit {
                remainder = remainder.wrapping_sub(divisor);
            }
            quotient = (quotient << 1) | u128::from(bit);
            overflow = remainder >> TOP_BIT != 0;
            remainder <<= 1;
        }
        Wide {
            negative,
            exponent,
            mantissa: quotient | u128::from(overflow || remainder != 0),
        }
    }
}
