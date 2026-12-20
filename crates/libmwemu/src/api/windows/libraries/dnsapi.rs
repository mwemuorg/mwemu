use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::emu::Emu;
use crate::winapi::catalog::windows_exports;
use crate::winapi::common::{memory, trace};
use crate::winapi::environment_store::Encoding;
use crate::windows::constants::errors::*;

fn compare(emu: &mut Emu, call: WindowsAbi, encoding: Encoding) -> ApiResult {
    let [first, second] = call.args(emu)?;
    let key = |address| {
        let units = encoding.read(emu, address).ok()?;
        let text = String::from_utf16(&units).ok()?;
        Some(text.trim_end_matches('.').to_lowercase())
    };
    let equal = key(first)
        .zip(key(second))
        .is_some_and(|(first, second)| first == second);
    log_api!(
        emu,
        "name1={name1} name2={name2} equal={equal}",
        name1 = trace::input_string(emu, first, encoding),
        name2 = trace::input_string(emu, second, encoding)
    );
    Ok(ApiExit::Return(u64::from(equal)))
}

fn query(emu: &mut Emu, call: WindowsAbi, encoding: Encoding) -> ApiResult {
    let [name, record_type, options, servers, records, reserved] = call.args(emu)?;
    log_api!(
        emu,
        "name={name} record_type={record_type} options={options:#x} servers={servers:#x} records={records:#x} reserved={reserved:#x}",
        name = trace::input_string(emu, name, encoding),
        record_type = record_type as u16
    );
    let status =
        if records == 0 || !memory::write_pointer(emu, records, 0) || name == 0 || reserved != 0 {
            ERROR_INVALID_PARAMETER
        } else {
            DNS_ERROR_RCODE_SERVER_FAILURE
        };
    Ok(ApiExit::Return(status))
}

fn free(emu: &mut Emu, call: WindowsAbi) -> ApiResult {
    let [data, free_type] = call.args(emu)?;
    if data != 0 {
        return Ok(ApiExit::Unsupported);
    }
    log_api!(emu, "data=NULL free_type={free_type}");
    Ok(ApiExit::Void)
}

windows_exports! {
    DnsApi, EXPORTS, {
        DnsQuery_A => query(Encoding::Ansi),
        DnsQueryA => query(Encoding::Ansi),
        DnsQuery_W => query(Encoding::Wide),
        DnsQueryW => query(Encoding::Wide),
        DnsFree => free(),
        DnsRecordListFree => free(),
        DnsNameCompare_A => compare(Encoding::Ansi),
        DnsNameCompare_W => compare(Encoding::Wide),
    }
}
