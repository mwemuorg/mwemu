mod conversion;
pub(crate) use conversion::convert;

pub(crate) mod bounded;

pub(crate) mod floating;

pub(crate) mod character;

mod str;
pub(crate) use str::str;

pub(crate) mod wide_search;

pub(crate) mod text;

pub(crate) mod units;

pub(crate) mod integer;

pub(crate) mod tokens;

pub(crate) use units::{StringOp, compare_canonical, string_operation};
