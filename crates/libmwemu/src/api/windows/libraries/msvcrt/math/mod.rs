use crate::winapi::catalog::windows_exports;
use crate::winapi::common::crt;

mod abs;
use abs::abs;

windows_exports! {
    Msvcrt, EXPORTS, {
        abs => abs(),
        labs => abs(),
        ceil => crt::math_unary(f64::ceil),
        floor => crt::math_unary(f64::floor),
        sqrt => crt::math_unary(f64::sqrt),
        pow => crt::math_binary(f64::powf),
        log => crt::math_unary(f64::ln),
        log10 => crt::math_unary(f64::log10),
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
