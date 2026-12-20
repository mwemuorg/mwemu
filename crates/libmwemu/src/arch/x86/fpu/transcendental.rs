//! x87 transcendental instructions. Each result is evaluated with a 128-bit
//! significand and rounded once, so it stays within one unit in the last place
//! as the hardware does. The hardware's own last bit is not specified.

use super::f80::{
    EXTENDED_NEAREST, F80, F80_EXP_BIAS, INFINITY, INT_BIT_SHIFT, ONE, REAL_INDEFINITE,
};
use super::wide::Wide;

pub(super) const PI: Wide = constant(1, 0xC90F_DAA2_2168_C234_C4C6_628B_80DC_1CD1);
pub(super) const LN_2: Wide = constant(-1, 0xB172_17F7_D1CF_79AB_C9E3_B398_03F2_F6AF);
pub(super) const LOG2_E: Wide = constant(0, 0xB8AA_3B29_5C17_F0BB_BE87_FED0_691D_3E88);
pub(super) const LOG2_10: Wide = constant(1, 0xD49A_784B_CD1B_8AFE_492B_F6FF_4DAF_DB4C);
pub(super) const LOG10_2: Wide = constant(-2, 0x9A20_9A84_FBCF_F798_8F89_59AC_0B7C_9178);

// FSIN, FCOS, FSINCOS and FPTAN reduce with the 66-bit π that Intel documents,
// 0.C90FDAA22168C234C * 2^2. This is that π/2 in units of 2^-67. Reducing with
// an exact π would differ from the processor near multiples of π/2.
const REDUCTION_HALF_PI: u128 = 0xC_90FD_AA22_168C_234C;
const REDUCTION_SCALE: i32 = -67;
// The operands of the reduction stay below 2^126.
const REDUCTION_STEP: u32 = 56;
// Operands of 2^63 and above are left for the guest to reduce with FPREM.
const TRIG_EXPONENT_LIMIT: u16 = F80_EXP_BIAS as u16 + INT_BIT_SHIFT as u16;

// A term this far below the sum cannot change the rounded result.
const NEGLIGIBLE_BITS: i32 = 130;
// The slowest series, the arctangent at tan(π/8), needs about fifty terms.
const MAX_TERMS: i64 = 128;
// 53/128 is just below tan(π/8), where both arctangent forms converge equally.
const ARCTANGENT_FOLD: Wide = constant(-2, 53 << 122);
// Below this exponent the next tangent term, 2x^5/15, is under the working precision.
const SMALL_TANGENT_EXPONENT: i32 = -40;
// 2^x overflows the extended range well before this exponent.
const POWER_EXPONENT_LIMIT: i32 = 15;
// Above this magnitude 1 + x is formed first. The series handles the rest.
const LOG_SERIES_EXPONENT: i32 = -2;
// Significands at or above this value are closer to 2 than to 1 on a log scale.
const SQRT_2_TOP_BYTE: u128 = 0xB5;

const fn constant(exponent: i32, mantissa: u128) -> Wide {
    Wide {
        negative: false,
        exponent,
        mantissa,
    }
}

fn indefinite() -> F80 {
    F80 {
        st: REAL_INDEFINITE,
    }
}

fn signed(mut value: F80, negative: bool) -> F80 {
    value.set_sign(negative);
    value
}

fn infinity(negative: bool) -> F80 {
    signed(F80 { st: INFINITY }, negative)
}

/// Quiets a NaN operand, or reports an unsupported encoding as the indefinite.
fn nan(mut value: F80, other: F80) -> Option<F80> {
    value.propagate_nan(other).then_some(value)
}

/// Adds `term(1), term(2), …` to `first` until a term no longer matters. The
/// last term is still added: it decides the side of an otherwise exact sum.
fn sum_until_negligible(first: Wide, mut term: impl FnMut(i64) -> Wide) -> Wide {
    let mut sum = first;
    for index in 1..MAX_TERMS {
        let next = term(index);
        sum = sum.add(next);
        if next.is_zero() || next.exponent < sum.exponent - NEGLIGIBLE_BITS {
            break;
        }
    }
    sum
}

/// `x + x*ratio/3 + x*ratio^2/5 + …`: the arctangent for `ratio = -x^2` and
/// the inverse hyperbolic tangent for `ratio = x^2`.
fn odd_power_series(x: Wide, ratio: Wide) -> Wide {
    let mut power = x;
    sum_until_negligible(x, |index| {
        power = power.mul(ratio);
        power.div(Wide::integer(2 * index + 1))
    })
}

/// Sine and cosine of a remainder no larger than π/4.
fn sine_cosine_series(r: Wide) -> (Wide, Wide) {
    let step = r.mul(r).negated();
    let mut term = r;
    let sine = sum_until_negligible(r, |index| {
        term = term
            .mul(step)
            .div(Wide::integer(2 * index * (2 * index + 1)));
        term
    });
    let mut term = Wide::ONE;
    let cosine = sum_until_negligible(Wide::ONE, |index| {
        term = term
            .mul(step)
            .div(Wide::integer((2 * index - 1) * 2 * index));
        term
    });
    (sine, cosine)
}

/// Splits a finite magnitude below 2^63 into a remainder within π/4 and its quadrant.
fn reduce(x: F80) -> (Wide, u8) {
    let (exponent, significand) = x.normalized_parts();
    let shift = exponent - F80_EXP_BIAS - INT_BIT_SHIFT as i32 - REDUCTION_SCALE;
    if shift < 0 {
        // Below 2^-4 the operand is its own remainder.
        return (Wide::from_f80(x).magnitude(), 0);
    }
    let period = REDUCTION_HALF_PI * 4;
    let mut units = significand % period;
    let mut left = shift as u32;
    while left > 0 {
        let step = left.min(REDUCTION_STEP);
        units = (units << step) % period;
        left -= step;
    }
    let quadrant = (units / REDUCTION_HALF_PI) as u8;
    let rest = units % REDUCTION_HALF_PI;
    if rest * 2 > REDUCTION_HALF_PI {
        let rest = REDUCTION_HALF_PI - rest;
        (
            Wide::scaled(true, rest, REDUCTION_SCALE),
            (quadrant + 1) & 3,
        )
    } else {
        (Wide::scaled(false, rest, REDUCTION_SCALE), quadrant)
    }
}

fn sine_cosine(x: F80) -> (Wide, Wide) {
    let (remainder, quadrant) = reduce(x);
    let (sine, cosine) = sine_cosine_series(remainder);
    let (sine, cosine) = match quadrant {
        0 => (sine, cosine),
        1 => (cosine, sine.negated()),
        2 => (sine.negated(), cosine.negated()),
        _ => (cosine.negated(), sine),
    };
    if x.get_sign() {
        (sine.negated(), cosine)
    } else {
        (sine, cosine)
    }
}

/// x + x^3/3. The quotient of a rounded sine and cosine cannot tell on which
/// side of x the tangent lies once x^2 falls below the working precision.
fn small_tangent(x: Wide) -> Wide {
    x.add(x.mul(x).mul(x).div(Wide::integer(3)))
}

pub(super) struct Trig {
    pub(super) sine: F80,
    pub(super) cosine: F80,
    pub(super) tangent: F80,
}

/// `None` reports an operand outside the reduction range (C2 set, stack unchanged).
pub(super) fn trig(x: F80, control: u16) -> Option<Trig> {
    let all = |value: F80| Trig {
        sine: value,
        cosine: value,
        tangent: value,
    };
    if let Some(nan) = nan(x, x) {
        return Some(all(nan));
    }
    if x.is_infinite() {
        return Some(all(indefinite()));
    }
    if x.is_zero() {
        return Some(Trig {
            sine: x,
            cosine: F80 { st: ONE },
            tangent: x,
        });
    }
    if x.get_exponent() >= TRIG_EXPONENT_LIMIT {
        return None;
    }
    let (sine, cosine) = sine_cosine(x);
    let tangent = if Wide::from_f80(x).exponent < SMALL_TANGENT_EXPONENT {
        small_tangent(Wide::from_f80(x))
    } else {
        sine.div(cosine)
    };
    Some(Trig {
        sine: sine.round(control),
        cosine: cosine.round(control),
        tangent: tangent.round(control),
    })
}

/// Arctangent of a ratio in [0, 1].
fn arctangent_unit(ratio: Wide) -> Wide {
    if !ratio.exceeds(ARCTANGENT_FOLD) {
        return odd_power_series(ratio, ratio.mul(ratio).negated());
    }
    // atan(z) = π/4 - atan((1 - z) / (1 + z)) keeps the series operand below tan(π/8).
    let folded = Wide::ONE.sub(ratio).div(Wide::ONE.add(ratio));
    let angle = odd_power_series(folded, folded.mul(folded).negated());
    PI.times_power_of_two(-2).sub(angle)
}

/// The angle of a finite, nonzero point, in (0, π).
fn angle_of(y: Wide, x: Wide) -> Wide {
    let (rise, run) = (y.magnitude(), x.magnitude());
    let half_pi = PI.times_power_of_two(-1);
    let angle = if rise.exceeds(run) {
        half_pi.sub(arctangent_unit(run.div(rise)))
    } else {
        arctangent_unit(rise.div(run))
    };
    if x.negative { PI.sub(angle) } else { angle }
}

/// FPATAN: the angle of the point (x, y), with the sign of `y`.
pub(super) fn arctangent(y: F80, x: F80, control: u16) -> F80 {
    if let Some(nan) = nan(y, x) {
        return nan;
    }
    let half_pi = PI.times_power_of_two(-1);
    let behind = if x.get_sign() { PI } else { Wide::ZERO };
    let angle = if y.is_zero() {
        behind
    } else if x.is_zero() {
        half_pi
    } else if y.is_infinite() && x.is_infinite() {
        let quarter_pi = PI.times_power_of_two(-2);
        if x.get_sign() {
            PI.sub(quarter_pi)
        } else {
            quarter_pi
        }
    } else if y.is_infinite() {
        half_pi
    } else if x.is_infinite() {
        behind
    } else {
        angle_of(Wide::from_f80(y), Wide::from_f80(x))
    };
    let angle = if y.get_sign() { angle.negated() } else { angle };
    angle.round(control)
}

/// log2(1 + u) through 2 * atanh(u / (2 + u)), without forming 1 + u.
fn log2_one_plus(u: Wide) -> Wide {
    let s = u.div(u.add(Wide::integer(2)));
    let half_ln = odd_power_series(s, s.mul(s));
    half_ln.mul(LOG2_E).times_power_of_two(1)
}

/// Base-2 logarithm of a positive finite value.
fn log2(x: Wide) -> Wide {
    // Split x into 2^power * fraction with the fraction near one.
    let near_two = x.mantissa >> (u128::BITS - u8::BITS) >= SQRT_2_TOP_BYTE;
    let power = x.exponent + i32::from(near_two);
    let fraction = Wide {
        exponent: -i32::from(near_two),
        ..x
    };
    Wide::integer(power.into()).add(log2_one_plus(fraction.sub(Wide::ONE)))
}

/// `y * log`, where `log` is finite and nonzero.
fn times_logarithm(y: F80, log: Wide, control: u16) -> F80 {
    if y.is_zero() || y.is_infinite() {
        signed(y, y.get_sign() != log.negative)
    } else {
        Wide::from_f80(y).mul(log).round(control)
    }
}

/// FYL2X: `y * log2(x)`
pub(super) fn y_log2_x(y: F80, x: F80, control: u16) -> F80 {
    if let Some(nan) = nan(y, x) {
        return nan;
    }
    if x.is_zero() {
        return if y.is_zero() {
            indefinite()
        } else {
            infinity(!y.get_sign())
        };
    }
    if x.get_sign() {
        return indefinite();
    }
    if x.is_infinite() {
        return if y.is_zero() {
            indefinite()
        } else {
            infinity(y.get_sign())
        };
    }
    let log = log2(Wide::from_f80(x));
    if !log.is_zero() {
        times_logarithm(y, log, control)
    } else if y.is_infinite() {
        indefinite()
    } else {
        signed(F80::new(), y.get_sign())
    }
}

/// FYL2XP1: `y * log2(x + 1)`. Intel defines it only for small `x`.
pub(super) fn y_log2_x_plus_one(y: F80, x: F80, control: u16) -> F80 {
    if let Some(nan) = nan(y, x) {
        return nan;
    }
    if x.is_zero() {
        return if y.is_infinite() {
            indefinite()
        } else {
            signed(F80::new(), y.get_sign() != x.get_sign())
        };
    }
    let wide = Wide::from_f80(x);
    if !x.is_infinite() && wide.exponent < LOG_SERIES_EXPONENT {
        return times_logarithm(y, log2_one_plus(wide), control);
    }
    let shifted = Wide::ONE.add(wide);
    if x.is_infinite() || shifted.negative {
        // An infinite or negative 1 + x has the sign of x. FYL2X owns those cases.
        y_log2_x(y, x, control)
    } else if shifted.is_zero() {
        y_log2_x(y, F80::new(), control)
    } else {
        times_logarithm(y, log2(shifted), control)
    }
}

/// e^t - 1 for |t| below one.
fn exp_minus_one(t: Wide) -> Wide {
    let mut term = t;
    sum_until_negligible(t, |index| {
        term = term.mul(t).div(Wide::integer(index + 1));
        term
    })
}

/// F2XM1: `2^x - 1`. Intel defines it only for -1 <= x <= 1.
pub(super) fn exp2_minus_one(x: F80, control: u16) -> F80 {
    if let Some(nan) = nan(x, x) {
        return nan;
    }
    if x.is_zero() {
        return x;
    }
    let wide = Wide::from_f80(x);
    if x.is_infinite() || wide.exponent >= POWER_EXPONENT_LIMIT {
        return if x.get_sign() {
            signed(F80 { st: ONE }, true)
        } else {
            infinity(false)
        };
    }
    // 2^x = 2^whole * 2^fraction, with the fraction within one half.
    let whole = x.signed_integer(i32::BITS, EXTENDED_NEAREST).unwrap_or(0);
    let fraction = wide.sub(Wide::integer(whole));
    let power = exp_minus_one(fraction.mul(LN_2));
    if whole == 0 {
        return power.round(control);
    }
    power
        .add(Wide::ONE)
        .times_power_of_two(whole as i32)
        .sub(Wide::ONE)
        .round(control)
}
