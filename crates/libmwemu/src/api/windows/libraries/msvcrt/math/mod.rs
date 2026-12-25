use crate::winapi::catalog::windows_exports;
use crate::winapi::common::crt::{self, PreciseMath, Runtime};

mod abs;
use abs::abs;

windows_exports! {
    Msvcrt, EXPORTS, |library| {
        abs => abs(),
        labs => abs(),
        ceilf => crt::math_unary_f32(f32::ceil),
        floorf => crt::math_unary_f32(f32::floor),
        ceil => crt::math_unary(f64::ceil),
        floor => crt::math_unary(f64::floor),
        sqrt => crt::math_unary(f64::sqrt),
        pow => crt::math_binary(f64::powf),
        log => crt::math_unary(f64::ln),
        log10 => crt::math_unary(f64::log10),
        _libm_sse2_log_precise => crt::precise_math(Runtime::from(library), PreciseMath::Log),
        _libm_sse2_log10_precise => crt::precise_math(Runtime::from(library), PreciseMath::Log10),
        _libm_sse2_exp_precise => crt::precise_math(Runtime::from(library), PreciseMath::Exp),
        exp => crt::math_unary(f64::exp),
        sin => crt::math_unary(f64::sin),
        cos => crt::math_unary(f64::cos),
        tan => crt::math_unary(f64::tan),
        atan => crt::math_unary(f64::atan),
        atan2 => crt::math_binary(f64::atan2),
        fabs => crt::math_unary(f64::abs),
        fmod => crt::math_binary(|left, right| left % right),
    }
}
