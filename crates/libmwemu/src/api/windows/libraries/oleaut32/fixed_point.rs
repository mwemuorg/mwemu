use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::winapi::common::automation::{self, CURRENCY_UNITS, Decimal, Number};
use crate::windows::constants::errors::{DISP_E_OVERFLOW, HRESULT_E_INVALID_ARG, S_OK};

fn rounded_quotient(value: i128, divisor: i128) -> i128 {
    let quotient = value / divisor;
    let twice = (value % divisor).abs() * 2;
    if twice > divisor || twice == divisor && quotient % 2 != 0 {
        quotient + value.signum()
    } else {
        quotient
    }
}

#[derive(Clone, Copy)]
pub(super) enum CurrencyOp {
    Abs,
    Neg,
    Fix,
    Int,
    Add,
    Sub,
    Mul,
    MulI4,
    MulI8,
    Round,
    Date,
}

impl CurrencyOp {
    fn apply(self, a: i64, b: i64) -> Result<i64, u64> {
        let a = i128::from(a);
        let b = i128::from(b);
        let units = i128::from(CURRENCY_UNITS);
        let value = match self {
            Self::Abs => a.abs(),
            Self::Neg => -a,
            Self::Fix => a / units * units,
            Self::Int => a.div_euclid(units) * units,
            Self::Add => a + b,
            Self::Sub => a - b,
            Self::Mul => rounded_quotient(a * b, units),
            Self::MulI4 | Self::MulI8 => a * b,
            Self::Round if b < 0 => return Err(HRESULT_E_INVALID_ARG),
            Self::Round if b < 4 => {
                let step = 10i128.pow(4 - b as u32);
                rounded_quotient(a, step) * step
            }
            Self::Round | Self::Date => a,
        };
        i64::try_from(value).map_err(|_| DISP_E_OVERFLOW)
    }
}

pub(super) fn currency(emu: &mut Emu, call: WindowsAbi, op: CurrencyOp) -> ApiResult {
    // CY and i64 consume two DWORDs even though each is a single argument.
    let second_words = match op {
        CurrencyOp::MulI4 | CurrencyOp::Round => 1,
        CurrencyOp::Add | CurrencyOp::Sub | CurrencyOp::Mul | CurrencyOp::MulI8 => 2,
        _ => 0,
    };
    let output_slot = 2 + second_words;
    let a = call.arg_i64(emu, 0)?;
    let idx = if emu.cfg.arch.is_64bits() { 1 } else { 2 };
    let b = match second_words {
        0 => 0,
        1 => call.arg_i32(emu, idx)? as i64,
        _ => call.arg_i64(emu, idx)?,
    };
    let output_argument = if second_words == 0 { 1 } else { 2 };
    let out = automation::argument_at(emu, output_argument, output_slot)?;
    let result = match op {
        CurrencyOp::Date => {
            automation::numeric_bytes(a as f64 / f64::from(CURRENCY_UNITS), Number::Date)
                .and_then(|bytes| automation::output(emu, out, &bytes))
        }
        CurrencyOp::MulI8 => {
            let (value, overflow) = a.overflowing_mul(b);
            automation::output(emu, out, &value.to_le_bytes()).and(if overflow {
                Err(DISP_E_OVERFLOW)
            } else {
                Ok(())
            })
        }
        _ => op
            .apply(a, b)
            .and_then(|value| automation::output(emu, out, &value.to_le_bytes())),
    };
    log_api!(emu, "output={out:#x} result={result:?}");
    Ok(ApiExit::Return(result.err().unwrap_or(S_OK)))
}

#[derive(Clone, Copy)]
pub(super) enum DecimalOp {
    Abs,
    Neg,
    Fix,
    Int,
    Round,
}

pub(super) fn decimal(emu: &mut Emu, call: WindowsAbi, op: DecimalOp) -> ApiResult {
    let rounding = matches!(op, DecimalOp::Round);
    let last = 1 + usize::from(rounding);
    let source = call.arg(emu, 0)?;

    let digits = if rounding { call.arg_i32(emu, 1)? } else { 0 };

    let out = call.arg(emu, last)?;
    let result = Decimal::read(emu, source).and_then(|mut value| {
        match op {
            DecimalOp::Abs => value.negative = false,
            DecimalOp::Neg => value.negative = !value.negative,
            _ if digits < 0 => return Err(HRESULT_E_INVALID_ARG),
            _ if digits < i32::from(value.scale) => {
                let power = 10i128.pow(u32::from(value.scale) - digits as u32);
                let absolute = value.magnitude as i128;
                value.magnitude = match op {
                    DecimalOp::Round => rounded_quotient(absolute, power),
                    DecimalOp::Int if value.negative => (absolute + power - 1) / power,
                    _ => absolute / power,
                } as u128;
                value.scale = digits as u8;
            }
            _ => {}
        }
        value.write(emu, out)
    });
    log_api!(emu, "decimal={source:#x} output={out:#x} result={result:?}");
    Ok(ApiExit::Return(result.err().unwrap_or(S_OK)))
}

pub(super) fn write_fixed(
    emu: &mut Emu,
    destination: u64,
    source: Decimal,
    kind: Option<Number>,
) -> Result<(), u64> {
    let Some(number) = kind else {
        return source.write(emu, destination);
    };
    let signed = if source.negative {
        -(source.magnitude as i128)
    } else {
        source.magnitude as i128
    };
    let divisor = 10i128.pow(source.scale.into());
    match number {
        Number::Signed(bits) | Number::Unsigned(bits) => {
            let integer = rounded_quotient(signed, divisor);
            let signed_output = matches!(number, Number::Signed(_));
            let upper = 1i128 << (bits - u32::from(signed_output));
            let lower = if signed_output { -upper } else { 0 };
            if !(lower..upper).contains(&integer) {
                return Err(DISP_E_OVERFLOW);
            }
            automation::output(
                emu,
                destination,
                &integer.to_le_bytes()[..(bits / u8::BITS) as usize],
            )
        }
        Number::Currency => {
            let value = rounded_quotient(signed * i128::from(CURRENCY_UNITS), divisor);
            let currency = i64::try_from(value).map_err(|_| DISP_E_OVERFLOW)?;
            automation::output(emu, destination, &currency.to_le_bytes())
        }
        _ => {
            let bytes = automation::numeric_bytes(signed as f64 / divisor as f64, number)?;
            automation::output(emu, destination, &bytes)
        }
    }
}

pub(super) fn convert_fixed(
    emu: &mut Emu,
    call: WindowsAbi,
    currency: bool,
    kind: Option<Number>,
) -> ApiResult {
    let (source, destination) = if currency {
        let raw = call.arg_i64(emu, 0)?;
        let destination = automation::argument_at(emu, 1, 2)?;
        log_api!(emu, "currency={raw} destination={destination:#x}");
        (
            Ok(Decimal {
                magnitude: u128::from(raw.unsigned_abs()),
                scale: 4,
                negative: raw < 0,
            }),
            destination,
        )
    } else {
        let [decimal, destination] = call.args(emu)?;
        log_api!(emu, "decimal={decimal:#x} destination={destination:#x}");
        (Decimal::read(emu, decimal), destination)
    };
    let result = source.and_then(|source| write_fixed(emu, destination, source, kind));
    Ok(ApiExit::Return(result.err().unwrap_or(S_OK)))
}
