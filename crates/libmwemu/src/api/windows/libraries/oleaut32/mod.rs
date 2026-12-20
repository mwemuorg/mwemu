pub(crate) mod dispatch;

pub(crate) use crate::winapi::common::bstr::SysFreeString;

pub(crate) mod error_info;

mod integer_conversions;
pub(crate) use integer_conversions::{
    VarBoolFromI1, VarBoolFromI2, VarBoolFromI4, VarBoolFromI8, VarBoolFromUI1, VarBoolFromUI2,
    VarBoolFromUI4, VarBoolFromUI8, VarCyFromBool, VarCyFromI1, VarCyFromI2, VarCyFromI4,
    VarCyFromI8, VarCyFromUI1, VarCyFromUI2, VarCyFromUI4, VarCyFromUI8, VarDateFromBool,
    VarDateFromI1, VarDateFromI2, VarDateFromI4, VarDateFromI8, VarDateFromUI1, VarDateFromUI2,
    VarDateFromUI4, VarDateFromUI8, VarDecFromBool, VarDecFromI1, VarDecFromI2, VarDecFromI4,
    VarDecFromI8, VarDecFromUI1, VarDecFromUI2, VarDecFromUI4, VarDecFromUI8, VarI1FromBool,
    VarI1FromI2, VarI1FromI4, VarI1FromI8, VarI1FromUI1, VarI1FromUI2, VarI1FromUI4, VarI1FromUI8,
    VarI2FromBool, VarI2FromI1, VarI2FromI4, VarI2FromI8, VarI2FromUI1, VarI2FromUI2, VarI2FromUI4,
    VarI2FromUI8, VarI4FromBool, VarI4FromI1, VarI4FromI2, VarI4FromI8, VarI4FromUI1, VarI4FromUI2,
    VarI4FromUI4, VarI4FromUI8, VarI8FromBool, VarI8FromI1, VarI8FromI2, VarI8FromUI1,
    VarI8FromUI2, VarI8FromUI4, VarI8FromUI8, VarR4FromBool, VarR4FromI1, VarR4FromI2, VarR4FromI4,
    VarR4FromI8, VarR4FromUI1, VarR4FromUI2, VarR4FromUI4, VarR4FromUI8, VarR8FromBool,
    VarR8FromI1, VarR8FromI2, VarR8FromI4, VarR8FromI8, VarR8FromUI1, VarR8FromUI2, VarR8FromUI4,
    VarR8FromUI8, VarUI1FromBool, VarUI1FromI1, VarUI1FromI2, VarUI1FromI4, VarUI1FromI8,
    VarUI1FromUI2, VarUI1FromUI4, VarUI1FromUI8, VarUI2FromBool, VarUI2FromI1, VarUI2FromI2,
    VarUI2FromI4, VarUI2FromI8, VarUI2FromUI1, VarUI2FromUI4, VarUI2FromUI8, VarUI4FromBool,
    VarUI4FromI1, VarUI4FromI2, VarUI4FromI4, VarUI4FromI8, VarUI4FromUI1, VarUI4FromUI2,
    VarUI4FromUI8, VarUI8FromBool, VarUI8FromI1, VarUI8FromI2, VarUI8FromI8, VarUI8FromUI1,
    VarUI8FromUI2, VarUI8FromUI4,
};

mod fixed_point;

pub(crate) mod safe_array;
pub use safe_array::{
    SafeArrayDestroy, SafeArrayGetDim, SafeArrayGetElemsize, SafeArrayGetVartype,
};

mod text_conversions;
pub(crate) use text_conversions::{
    VarBstrFromBool, VarBstrFromCy, VarBstrFromDec, VarBstrFromI1, VarBstrFromI2, VarBstrFromI4,
    VarBstrFromI8, VarBstrFromUI1, VarBstrFromUI2, VarBstrFromUI4, VarBstrFromUI8,
};

pub(crate) mod variant;
pub(crate) use variant::VariantInit;
