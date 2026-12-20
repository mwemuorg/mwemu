//! The runtime library: counted strings, security descriptors, version
//! queries, registry helpers, bitmaps and image helpers.
//!
//! The security-descriptor group matters more than it looks: `wdmsec.lib`'s
//! `IoCreateDeviceSecure` is statically linked into most vendor drivers and
//! builds a DACL from `SeExports` SIDs through exactly these calls before it
//! reaches `IoCreateDevice`. If they returned garbage, DriverEntry would fail
//! before the device the exploit talks to ever existed.

use crate::winapi::catalog::Library;
use std::cmp;
use std::str::from_utf8;

use goblin::pe::header::{
    DOS_MAGIC, PE_MAGIC, PE_POINTER_OFFSET, SIZEOF_COFF_HEADER, SIZEOF_PE_MAGIC,
};
use goblin::pe::optional_header::{
    MAGIC_32, MAGIC_64, SIZEOF_STANDARD_FIELDS_32, SIZEOF_STANDARD_FIELDS_64,
    SIZEOF_WINDOWS_FIELDS_32, SIZEOF_WINDOWS_FIELDS_64,
};

use super::structs::*;
use super::{
    alloc_wide, counted_bytes, crt, memory_fault, memory_try, try_read_ansi_string,
    try_read_unicode_string, write_out_dword, write_out_qword, write_unicode_header,
};
use crate::api::abi::windows::CallingConvention::Stdcall;
use crate::api::abi::windows::WindowsAbi::WinApi;
use crate::api::dispatch_api;
use crate::api::windows::common::memory_ops;
use crate::api::windows::policy::api_try;
use crate::emu::Emu;
use crate::exception::types::ExceptionType;
use crate::kernel::heap::Region;
use crate::kernel::{DeferredCall, HandlerRegistry, kernel_handlers, return_one, return_zero};
use crate::maps::mem64::Permission;
use crate::windows::constants::errors::*;
use crate::windows::constants::system::FEATURE_CONFIGURATION_CHANGE_STAMP;
use crate::windows::structures::{Structure, UnicodeString64};
use crate::windows::time::guest_file_time;

fn write_counted(emu: &mut Emu, dst: u64, bytes: &[u8], append: bool, unit: usize) -> u64 {
    let Ok(header) = UnicodeString64::load(dst, &emu.maps) else {
        return STATUS_ACCESS_VIOLATION;
    };
    let start = if append { header.length as usize } else { 0 };
    let length = start + bytes.len();
    let capacity = header.maximum_length as usize;
    if length > capacity {
        return STATUS_BUFFER_TOO_SMALL;
    }
    let Some(address) = header.buffer.checked_add(start as u64) else {
        return STATUS_ACCESS_VIOLATION;
    };
    let terminate = length + unit <= capacity;
    let extent = bytes.len() + if terminate { unit } else { 0 };
    if !emu.maps.validate_write_range(dst, size_of::<u16>() as u64)
        || !emu.maps.validate_write_range(address, extent as u64)
    {
        return STATUS_ACCESS_VIOLATION;
    }
    emu.kernel_guard_access(emu.pc(), address, bytes.len() as u32, true);
    if !bytes.is_empty() && !emu.maps.write_bytes(address, bytes) {
        return STATUS_ACCESS_VIOLATION;
    }
    if terminate {
        let end = address + bytes.len() as u64;
        let written = if unit == size_of::<u16>() {
            emu.maps.write_word(end, 0)
        } else {
            emu.maps.write_byte(end, 0)
        };
        if !written {
            return STATUS_ACCESS_VIOLATION;
        }
    }
    if !emu.maps.write_word(dst, length as u16) {
        return STATUS_ACCESS_VIOLATION;
    }
    STATUS_SUCCESS
}

fn utf16_bytes(s: &str) -> Vec<u8> {
    s.encode_utf16().flat_map(|c| c.to_le_bytes()).collect()
}

fn compare_strings(a: &str, b: &str, case_insensitive: bool) -> i64 {
    let (x, y) = if case_insensitive {
        (a.to_lowercase(), b.to_lowercase())
    } else {
        (a.to_string(), b.to_string())
    };
    match x.cmp(&y) {
        cmp::Ordering::Less => -1,
        cmp::Ordering::Equal => 0,
        cmp::Ordering::Greater => 1,
    }
}

/// `RtlLengthSid`: `8 + 4 * SubAuthorityCount`.
const SID_HEADER_SIZE: u64 = 8;
const SID_SUBAUTHORITY_COUNT: u64 = 1;
const ACE_SIZE_OFFSET: u64 = 2;

fn sid_length(emu: &Emu, sid: u64) -> Option<u64> {
    let count = emu
        .maps
        .read_byte(sid.checked_add(SID_SUBAUTHORITY_COUNT)?)?;
    let length = SID_HEADER_SIZE + size_of::<u32>() as u64 * count as u64;
    emu.maps
        .can_access_range(sid, length as usize, Permission::READ)
        .then_some(length)
}

fn acl_length(emu: &Emu, acl: u64) -> Option<u64> {
    let len = emu.maps.read_word(acl.checked_add(ACL_SIZE)?)? as u64;
    (len >= ACL_HEADER_SIZE
        && emu
            .maps
            .can_access_range(acl, len as usize, Permission::READ))
    .then_some(len)
}

fn ace_offset(emu: &Emu, acl: u64, size: u64, index: u16) -> Option<u64> {
    let mut offset = ACL_HEADER_SIZE;
    for _ in 0..index {
        if offset + ACE_HEADER_SIZE > size {
            return None;
        }
        let length = emu.maps.read_word(acl + offset + ACE_SIZE_OFFSET)? as u64;
        if length < ACE_HEADER_SIZE || offset + length > size {
            return None;
        }
        offset += length;
    }
    Some(offset)
}

fn add_ace(emu: &mut Emu, acl: u64, ace_type: u8, mask: u32, sid: u64) -> u64 {
    let Some(size) = acl_length(emu, acl) else {
        return STATUS_ACCESS_VIOLATION;
    };
    let Some(count) = emu.maps.read_word(acl + ACL_ACE_COUNT) else {
        return STATUS_ACCESS_VIOLATION;
    };
    let Some(sid_len) = sid_length(emu, sid) else {
        return STATUS_ACCESS_VIOLATION;
    };
    let Some(offset) = ace_offset(emu, acl, size, count) else {
        return STATUS_INVALID_PARAMETER;
    };
    let ace_size = ACE_HEADER_SIZE + sid_len;
    if offset + ace_size > size {
        return STATUS_BUFFER_TOO_SMALL;
    }
    let ace = acl + offset;
    if !emu.maps.validate_write_range(ace, ace_size)
        || !emu
            .maps
            .validate_write_range(acl + ACL_ACE_COUNT, size_of::<u16>() as u64)
    {
        return STATUS_ACCESS_VIOLATION;
    }
    emu.maps.write_byte(ace, ace_type);
    emu.maps.write_byte(ace + 1, 0);
    emu.maps.write_word(ace + ACE_SIZE_OFFSET, ace_size as u16);
    emu.maps.write_dword(ace + 4, mask);
    emu.maps
        .memcpy(ace + ACE_HEADER_SIZE, sid, sid_len as usize);
    emu.maps.write_word(acl + ACL_ACE_COUNT, count + 1);
    STATUS_SUCCESS
}

fn sd_self_relative_size(emu: &Emu, sd: u64) -> Option<u64> {
    let mut total = SD_ABSOLUTE_SIZE;
    for field in [SD_OWNER, SD_GROUP, SD_SACL, SD_DACL] {
        let address = emu.maps.read_qword(sd.checked_add(field)?)?;
        if address != 0 {
            total += if matches!(field, SD_OWNER | SD_GROUP) {
                sid_length(emu, address)?
            } else {
                acl_length(emu, address)?
            };
        }
    }
    Some(total)
}

/// RTL_OSVERSIONINFOW / EXW: Windows 10 22H2 workstation.
fn fill_version_info(emu: &mut Emu, info: u64) -> u64 {
    const BASE_SIZE: u32 = 0x114;
    const EXTENDED_SIZE: u32 = 0x11c;
    let Some(size) = emu.maps.read_dword(info) else {
        return STATUS_ACCESS_VIOLATION;
    };
    if size < BASE_SIZE {
        return STATUS_INVALID_PARAMETER;
    }
    let required = if size >= EXTENDED_SIZE {
        EXTENDED_SIZE
    } else {
        BASE_SIZE
    };
    if !emu.maps.validate_write_range(info, required as u64) {
        return STATUS_ACCESS_VIOLATION;
    }
    emu.maps.write_dword(info + 4, OS_MAJOR);
    emu.maps.write_dword(info + 8, OS_MINOR);
    emu.maps.write_dword(info + 0xc, NT_BUILD_NUMBER as u32);
    emu.maps.write_dword(info + 0x10, 2); // VER_PLATFORM_WIN32_NT
    emu.maps.write_word(info + 0x14, 0); // szCSDVersion = L""
    if size >= EXTENDED_SIZE {
        emu.maps.write_word(info + 0x114, 0); // wServicePackMajor
        emu.maps.write_word(info + 0x116, 0);
        emu.maps.write_word(info + 0x118, 0x100); // wSuiteMask: VER_SUITE_SINGLEUSERTS
        emu.maps.write_byte(info + 0x11a, 1); // VER_NT_WORKSTATION
    }
    STATUS_SUCCESS
}

pub fn dispatch(symbol: &str, emu: &mut Emu) -> bool {
    dispatch_api!(symbol, emu, registry handlers(),
        handled(()) => true,
        fallback => false,
    )
}

pub const fn handlers() -> HandlerRegistry {
    kernel_handlers! {
        // --- memory helpers (guarded) ------------------------------------------
        "RtlCopyMemory" | "RtlMoveMemory" | "RtlCopyMemoryNonTemporal" => RtlCopyMemory,
        "RtlZeroMemory" | "RtlSecureZeroMemory" => RtlZeroMemory,
        "RtlFillMemory" => RtlFillMemory,
        "RtlCompareMemory" => RtlCompareMemory,
        "RtlEqualMemory" => RtlEqualMemory,

        // --- counted strings ------------------------------------------------------
        "RtlInitUnicodeString" | "RtlInitUnicodeStringEx" => initialize_counted_string,
        "RtlInitAnsiString" | "RtlInitString" | "RtlInitAnsiStringEx" | "RtlInitUTF8String" => initialize_counted_string,
        "RtlCopyUnicodeString" => RtlCopyUnicodeString(false),
        "RtlCopyString" => RtlCopyUnicodeString(true),
        "RtlAppendUnicodeStringToString" => RtlAppendUnicodeStringToString,
        "RtlAppendUnicodeToString" => RtlAppendUnicodeToString,
        "RtlAppendStringToString" => RtlAppendStringToString,
        "RtlCompareUnicodeString" => RtlCompareUnicodeString(false),
        "RtlCompareString" => RtlCompareUnicodeString(true),
        "RtlEqualUnicodeString" => RtlEqualUnicodeString(false),
        "RtlEqualString" => RtlEqualUnicodeString(true),
        "RtlPrefixUnicodeString" => RtlPrefixUnicodeString(false),
        "RtlPrefixString" => RtlPrefixUnicodeString(true),
        "RtlUpcaseUnicodeString" => RtlUpcaseUnicodeString(true),
        "RtlDowncaseUnicodeString" => RtlUpcaseUnicodeString(false),
        "RtlUpcaseUnicodeChar" => RtlUpcaseUnicodeChar(true),
        "RtlDowncaseUnicodeChar" => RtlUpcaseUnicodeChar(false),
        "RtlAnsiCharToUnicodeChar" => RtlAnsiCharToUnicodeChar,
        // RtlAnsiStringToUnicodeString(Dest, Source, AllocateDestinationString)
        "RtlAnsiStringToUnicodeString" | "RtlUTF8StringToUnicodeString" => RtlAnsiStringToUnicodeString,
        "RtlUnicodeStringToAnsiString" | "RtlUnicodeStringToUTF8String" => RtlUnicodeStringToAnsiString,
        "RtlFreeUnicodeString" | "RtlFreeAnsiString" | "RtlFreeUTF8String" | "RtlFreeOemString" => RtlFreeUnicodeString,
        "RtlUnicodeStringToInteger" => RtlUnicodeStringToInteger(false),
        "RtlCharToInteger" => RtlUnicodeStringToInteger(true),
        "RtlIntegerToUnicodeString" => RtlIntegerToUnicodeString(true),
        "RtlInt64ToUnicodeString" => RtlIntegerToUnicodeString(false),
        "RtlUnicodeToMultiByteN" => RtlUnicodeToMultiByteN(false),
        "RtlUpcaseUnicodeToMultiByteN" => RtlUnicodeToMultiByteN(true),
        "RtlUnicodeToOemN" | "RtlUnicodeToUTF8N" => RtlUnicodeToMultiByteN(false),
        "RtlMultiByteToUnicodeN" | "RtlOemToUnicodeN" | "RtlUTF8ToUnicodeN" => RtlMultiByteToUnicodeN,
        "RtlUnicodeToMultiByteSize" => RtlUnicodeToMultiByteSize(SizeConversion::UnicodeToBytes),
        "RtlxUnicodeStringToAnsiSize" => RtlUnicodeToMultiByteSize(SizeConversion::UnicodeString),
        "RtlMultiByteToUnicodeSize" => RtlUnicodeToMultiByteSize(SizeConversion::BytesToUnicode),
        "RtlxAnsiStringToUnicodeSize" => RtlUnicodeToMultiByteSize(SizeConversion::AnsiString),
        "RtlHashUnicodeString" => RtlHashUnicodeString,
        "RtlStringFromGUID" => RtlStringFromGUID,
        "RtlGUIDFromString" => RtlGUIDFromString,

        // --- version ------------------------------------------------------------------
        "RtlGetVersion" => RtlGetVersion,
        "RtlVerifyVersionInfo" => return_zero,
        "RtlIsNtDdiVersionAvailable" | "RtlIsServicePackVersionInstalled" => return_one,
        "RtlGetNtVersionNumbers" => RtlGetNtVersionNumbers,
        "RtlGetNtProductType" => RtlGetNtProductType,

        // --- registry helpers ---------------------------------------------------------
        // Nothing is stored under the emulated registry, so queries report the
        // value as absent and the driver falls back to its defaults.
        "RtlQueryRegistryValues" | "RtlQueryRegistryValuesEx" => registry_query_stub,
        "RtlWriteRegistryValue"
        | "RtlCreateRegistryKey"
        | "RtlDeleteRegistryValue"
        | "RtlCheckRegistryKey" => registry_update_stub,
        "RtlFormatCurrentUserKeyPath" => RtlFormatCurrentUserKeyPath,

        // --- security descriptors -----------------------------------------------------
        "RtlCreateSecurityDescriptor" => RtlCreateSecurityDescriptor,
        "RtlSetDaclSecurityDescriptor" => RtlSetDaclSecurityDescriptor(true),
        "RtlSetSaclSecurityDescriptor" => RtlSetDaclSecurityDescriptor(false),
        "RtlSetOwnerSecurityDescriptor" => RtlSetOwnerSecurityDescriptor(true),
        "RtlSetGroupSecurityDescriptor" => RtlSetOwnerSecurityDescriptor(false),
        "RtlGetDaclSecurityDescriptor" => RtlGetDaclSecurityDescriptor(true),
        "RtlGetSaclSecurityDescriptor" => RtlGetDaclSecurityDescriptor(false),
        "RtlGetOwnerSecurityDescriptor" => RtlGetOwnerSecurityDescriptor(true),
        "RtlGetGroupSecurityDescriptor" => RtlGetOwnerSecurityDescriptor(false),
        "RtlLengthSecurityDescriptor" => RtlLengthSecurityDescriptor,
        "RtlValidSecurityDescriptor"
        | "RtlValidRelativeSecurityDescriptor"
        | "RtlValidSid"
        | "RtlValidAcl" => return_one,
        // RtlAbsoluteToSelfRelativeSD(Absolute, SelfRelative, *BufferLength)
        "RtlAbsoluteToSelfRelativeSD" | "RtlMakeSelfRelativeSD" => RtlAbsoluteToSelfRelativeSD,
        "RtlSelfRelativeToAbsoluteSD" | "RtlSelfRelativeToAbsoluteSD2" => return_not_supported,
        "RtlCreateAcl" => RtlCreateAcl,
        // RtlAddAccessAllowedAce(Acl, AceRevision, AccessMask, Sid)
        "RtlAddAccessAllowedAce" => RtlAddAccessAllowedAce(AceKind::Allowed, false),
        "RtlAddAccessAllowedAceEx" => RtlAddAccessAllowedAce(AceKind::Allowed, true),
        "RtlAddAccessDeniedAce" => RtlAddAccessAllowedAce(AceKind::Denied, false),
        "RtlAddAccessDeniedAceEx" => RtlAddAccessAllowedAce(AceKind::Denied, true),
        "RtlAddMandatoryAce" => RtlAddAccessAllowedAce(AceKind::Mandatory, true),
        "RtlGetAce" => RtlGetAce,
        "RtlLengthSid" => RtlLengthSid,
        "RtlLengthRequiredSid" => RtlLengthRequiredSid,
        "RtlInitializeSid" | "RtlInitializeSidEx" => RtlInitializeSid,
        "RtlSubAuthoritySid" => RtlSubAuthoritySid,
        "RtlSubAuthorityCountSid" => RtlSubAuthorityCountSid,
        "RtlCopySid" => RtlCopySid,
        "RtlEqualSid" | "RtlEqualPrefixSid" => RtlEqualSid,
        "RtlConvertSidToUnicodeString" => RtlConvertSidToUnicodeString,

        // --- image helpers -------------------------------------------------------------
        "RtlImageNtHeader" => RtlImageNtHeader(true),
        "RtlImageNtHeaderEx" => RtlImageNtHeader(false),
        // RtlImageDirectoryEntryToData(Base, MappedAsImage, Directory, *Size)
        "RtlImageDirectoryEntryToData" => RtlImageDirectoryEntryToData,
        "RtlLookupFunctionEntry" | "RtlLookupFunctionTable" => image_lookup_stub(false),
        "RtlPcToFileHeader" => image_lookup_stub(true),
        "RtlVirtualUnwind"
        | "RtlWalkFrameChain"
        | "RtlCaptureStackBackTrace"
        | "RtlCaptureContext"
        | "RtlRestoreContext"
        | "RtlAddFunctionTable"
        | "RtlDeleteFunctionTable"
        | "RtlInstallFunctionTableCallback"
        | "RtlUnwind" => return_zero,
        "RtlUnwindEx" | "RtlRaiseException" => exception_abort(false),
        "RtlRaiseStatus" => exception_abort(true),
        "RtlAssert" => RtlAssert,

        // --- bitmaps --------------------------------------------------------------------
        "RtlInitializeBitMap" => RtlInitializeBitMap,
        "RtlClearAllBits" => RtlClearAllBits(false),
        "RtlSetAllBits" => RtlClearAllBits(true),
        "RtlSetBit" => RtlSetBit(BitOperation::Set),
        "RtlClearBit" => RtlSetBit(BitOperation::Clear),
        "RtlTestBit" | "RtlCheckBit" => RtlSetBit(BitOperation::Test),
        "RtlSetBits" => RtlSetBits(true),
        "RtlClearBits" => RtlSetBits(false),
        "RtlFindClearBits" => find_bits(BitSearch::Clear),
        "RtlFindClearBitsAndSet" => find_bits(BitSearch::ClearAndSet),
        "RtlFindSetBits" => find_bits(BitSearch::Set),
        "RtlFindSetBitsAndClear" => find_bits(BitSearch::SetAndClear),
        "RtlFindNextForwardRunClear" => find_clear_run(RunSearch::Next),
        "RtlFindFirstRunClear" => find_clear_run(RunSearch::First),
        "RtlFindLongestRunClear" => find_clear_run(RunSearch::Longest),
        "RtlNumberOfSetBits" => RtlNumberOfSetBits(true),
        "RtlNumberOfClearBits" => RtlNumberOfSetBits(false),

        // --- time, random, misc -----------------------------------------------------------
        "RtlTimeToTimeFields" => RtlTimeToTimeFields,
        "RtlTimeFieldsToTime" => RtlTimeFieldsToTime,
        "RtlRandom" | "RtlRandomEx" => RtlRandom,
        "RtlQueryFeatureConfiguration" => feature_configuration_stub(FeatureQuery::Configuration),
        "RtlQueryFeatureConfigurationChangeStamp" => feature_configuration_stub(FeatureQuery::ChangeStamp),
        "RtlRegisterFeatureConfigurationChangeNotification"
        | "RtlUnregisterFeatureConfigurationChangeNotification" | "RtlNotifyFeatureUsage"
        | "RtlRecordFeatureUsage" | "RtlRegisterFeatureUsageProvider"
        | "RtlArmFeatureUsageProviderFlushNotification" => feature_configuration_stub(FeatureQuery::Other),
        "RtlComputeCrc32" => RtlComputeCrc32,
        "RtlCreateUnicodeString" => RtlCreateUnicodeString,
        "RtlGetNtSystemRoot" => RtlGetNtSystemRoot,
        "RtlGetPersistedStateLocation" => RtlGetPersistedStateLocation,
        "RtlCheckTokenMembership" | "RtlCheckTokenMembershipEx" => RtlCheckTokenMembership,
        "RtlRunOnceExecuteOnce" => RtlRunOnceExecuteOnce,
        "RtlIsGenericTableEmptyAvl" | "RtlIsGenericTableEmpty" => return_one,
        "RtlInitializeGenericTableAvl" | "RtlInitializeGenericTable" => table_initialize_stub,
        // RtlInsertElementGenericTableAvl(Table, Buffer, BufferSize, *NewElement)
        "RtlInsertElementGenericTableAvl" | "RtlInsertElementGenericTable" => table_insert_stub,
        "RtlLookupElementGenericTableAvl"
        | "RtlLookupElementGenericTable"
        | "RtlEnumerateGenericTableAvl"
        | "RtlEnumerateGenericTable"
        | "RtlEnumerateGenericTableWithoutSplayingAvl"
        | "RtlGetElementGenericTableAvl"
        | "RtlLookupFirstMatchingElementGenericTableAvl" => return_zero,
        "RtlDeleteElementGenericTableAvl" | "RtlDeleteElementGenericTable" => return_one,
        "RtlNumberGenericTableElementsAvl" | "RtlNumberGenericTableElements" => table_count_stub,
        "RtlIsNameLegalDOS8Dot3" => return_one,
        "RtlSetBitMapEx" | "RtlCopyLuid" => return_zero,

        // --- FsRtl --------------------------------------------------------------------
        // FsRtlIsNameInExpression(Expression, Name, IgnoreCase, UpcaseTable)
        "FsRtlIsNameInExpression" | "FsRtlIsNameInExpressionPrivate" => FsRtlIsNameInExpression,
        "FsRtlIsDbcsInExpression" => FsRtlIsDbcsInExpression,
        "FsRtlNotifyVolumeEvent"
        | "FsRtlNotifyVolumeEventEx"
        | "FsRtlNotifyCleanup"
        | "FsRtlNotifyCleanupAll"
        | "FsRtlNotifyFilterChangeDirectory"
        | "FsRtlNotifyFilterReportChange"
        | "FsRtlNotifyFullChangeDirectory"
        | "FsRtlNotifyFullReportChange"
        | "FsRtlNotifyInitializeSync"
        | "FsRtlNotifyUninitializeSync"
        | "FsRtlRegisterFileSystemFilterCallbacks"
        | "FsRtlRegisterUncProvider"
        | "FsRtlRegisterUncProviderEx"
        | "FsRtlDeregisterUncProvider"
        | "FsRtlCancellableWaitForSingleObject"
        | "FsRtlCancellableWaitForMultipleObjects"
        | "FsRtlFreeExtraCreateParameter"
        | "FsRtlFreeExtraCreateParameterList"
        | "FsRtlTeardownPerStreamContexts"
        | "FsRtlTeardownPerFileContexts"
        | "FsRtlRemovePerStreamContext"
        | "FsRtlInsertPerStreamContext"
        | "FsRtlAcquireFileExclusive"
        | "FsRtlReleaseFile"
        | "FsRtlPostPagingFileStackOverflow"
        | "FsRtlPostStackOverflow"
        | "FsRtlMdlReadDev"
        | "FsRtlMdlReadCompleteDev"
        | "FsRtlPrepareMdlWriteDev"
        | "FsRtlMdlWriteCompleteDev" => return_zero,
        "FsRtlAllocateExtraCreateParameterList" | "FsRtlAllocateExtraCreateParameter"
        | "FsRtlAllocateExtraCreateParameterFromLookasideList" => filesystem_allocation_stub(AllocationKind::Fixed),
        "FsRtlAllocatePoolWithTag" => filesystem_allocation_stub(AllocationKind::Pool),
        "FsRtlAllocateResource" => filesystem_allocation_stub(AllocationKind::Fixed),
        "FsRtlIsNtstatusExpected" => return_one,
        "FsRtlIsPagingFile" | "FsRtlIsSystemPagingFile" => return_zero,
        "FsRtlAreNamesEqual" => FsRtlAreNamesEqual,
    }
}

pub const SURFACE: &[&str] = handlers().names;

pub fn has_handler(symbol: &str) -> bool {
    handlers().find(symbol).is_some()
}

fn RtlCopyMemory(emu: &mut Emu, _symbol: &str) {
    let call = WinApi(Stdcall);
    let dst = api_try!(emu, call.arg(emu, 0));
    let src = api_try!(emu, call.arg(emu, 1));
    let len = api_try!(emu, call.arg(emu, 2));
    crt::checked_copy(emu, dst, src, len);
    call.set_return(emu, dst);
}

fn RtlZeroMemory(emu: &mut Emu, _symbol: &str) {
    let call = WinApi(Stdcall);
    let dst = api_try!(emu, call.arg(emu, 0));
    let len = api_try!(emu, call.arg(emu, 1));
    crt::checked_fill(emu, dst, 0, len);
    call.set_return(emu, dst);
}

fn RtlFillMemory(emu: &mut Emu, _symbol: &str) {
    let call = WinApi(Stdcall);
    let dst = api_try!(emu, call.arg(emu, 0));
    let len = api_try!(emu, call.arg(emu, 1));
    let byte = api_try!(emu, call.arg_u8(emu, 2));
    crt::checked_fill(emu, dst, byte, len);
    call.set_return(emu, dst);
}

fn compare_memory(emu: &mut Emu, equality: bool) {
    let call = WinApi(Stdcall);
    let a = api_try!(emu, call.arg(emu, 0));
    let b = api_try!(emu, call.arg(emu, 1));
    let len = api_try!(emu, call.arg(emu, 2));
    if len != 0 {
        let rip = emu.pc();
        for address in [a, b] {
            emu.kernel_guard_range(rip, address, len, false);
            emu.kernel_guard_access(rip, address, len.min(u32::MAX as u64) as u32, false);
        }
    }
    match memory_ops::matching_prefix(emu, a, b, len) {
        Some(matched) => call.set_return(
            emu,
            if equality {
                (matched == len) as u64
            } else {
                matched
            },
        ),
        None => emu.exception(ExceptionType::BadAddressDereferencing),
    }
}

fn RtlCompareMemory(emu: &mut Emu, _symbol: &str) {
    compare_memory(emu, false);
}

fn RtlEqualMemory(emu: &mut Emu, _symbol: &str) {
    compare_memory(emu, true);
}

fn RtlCopyUnicodeString(emu: &mut Emu, _symbol: &str, narrow: bool) {
    let call = WinApi(Stdcall);
    let dst = api_try!(emu, call.arg(emu, 0));
    let src = api_try!(emu, call.arg(emu, 1));
    if src == 0 {
        if !emu.maps.write_word(dst, 0) {
            return memory_fault(emu);
        }
    } else {
        let header = memory_try!(emu, UnicodeString64::load(dst, &emu.maps).ok());
        let source = memory_try!(emu, UnicodeString64::load(src, &emu.maps).ok());
        let length = source.length.min(header.maximum_length) as usize;
        emu.kernel_guard_range(emu.pc(), source.buffer, length as u64, false);
        emu.kernel_guard_access(emu.pc(), source.buffer, length as u32, false);
        let bytes = memory_try!(emu, emu.maps.try_read_bytes(source.buffer, length)).into_owned();
        let unit = if narrow { 1 } else { 2 };
        if write_counted(emu, dst, &bytes, false, unit) != STATUS_SUCCESS {
            return memory_fault(emu);
        }
    }
    call.set_return(emu, 0);
}

fn RtlAppendUnicodeStringToString(emu: &mut Emu, _symbol: &str) {
    let call = WinApi(Stdcall);
    let dst = api_try!(emu, call.arg(emu, 0));
    let src = api_try!(emu, call.arg(emu, 1));
    let bytes = memory_try!(emu, counted_bytes(emu, src));
    let st = write_counted(emu, dst, &bytes, true, 2);
    call.set_return(emu, st);
}

fn RtlAppendUnicodeToString(emu: &mut Emu, _symbol: &str) {
    let call = WinApi(Stdcall);
    let dst = api_try!(emu, call.arg(emu, 0));
    let src = api_try!(emu, call.arg(emu, 1));
    let s = if src == 0 {
        String::new()
    } else {
        emu.maps.read_wide_string(src)
    };
    let st = write_counted(emu, dst, &utf16_bytes(&s), true, 2);
    call.set_return(emu, st);
}

fn RtlAppendStringToString(emu: &mut Emu, _symbol: &str) {
    let call = WinApi(Stdcall);
    let dst = api_try!(emu, call.arg(emu, 0));
    let src = api_try!(emu, call.arg(emu, 1));
    let bytes = memory_try!(emu, counted_bytes(emu, src));
    let st = write_counted(emu, dst, &bytes, true, 1);
    call.set_return(emu, st);
}

fn RtlCompareUnicodeString(emu: &mut Emu, _symbol: &str, narrow: bool) {
    let call = WinApi(Stdcall);
    let ci = api_try!(emu, call.arg(emu, 2)) != 0;
    let (a, b) = if narrow {
        (
            memory_try!(
                emu,
                try_read_ansi_string(emu, api_try!(emu, call.arg(emu, 0)))
            ),
            memory_try!(
                emu,
                try_read_ansi_string(emu, api_try!(emu, call.arg(emu, 1)))
            ),
        )
    } else {
        (
            memory_try!(
                emu,
                try_read_unicode_string(emu, api_try!(emu, call.arg(emu, 0)))
            ),
            memory_try!(
                emu,
                try_read_unicode_string(emu, api_try!(emu, call.arg(emu, 1)))
            ),
        )
    };
    call.set_return(emu, compare_strings(&a, &b, ci) as u64);
}

fn RtlEqualUnicodeString(emu: &mut Emu, _symbol: &str, narrow: bool) {
    let call = WinApi(Stdcall);
    let ci = api_try!(emu, call.arg(emu, 2)) != 0;
    let (a, b) = if narrow {
        (
            memory_try!(
                emu,
                try_read_ansi_string(emu, api_try!(emu, call.arg(emu, 0)))
            ),
            memory_try!(
                emu,
                try_read_ansi_string(emu, api_try!(emu, call.arg(emu, 1)))
            ),
        )
    } else {
        (
            memory_try!(
                emu,
                try_read_unicode_string(emu, api_try!(emu, call.arg(emu, 0)))
            ),
            memory_try!(
                emu,
                try_read_unicode_string(emu, api_try!(emu, call.arg(emu, 1)))
            ),
        )
    };
    call.set_return(emu, (compare_strings(&a, &b, ci) == 0) as u64);
}

fn RtlPrefixUnicodeString(emu: &mut Emu, _symbol: &str, narrow: bool) {
    let call = WinApi(Stdcall);
    let ci = api_try!(emu, call.arg(emu, 2)) != 0;
    let (p, s) = if narrow {
        (
            memory_try!(
                emu,
                try_read_ansi_string(emu, api_try!(emu, call.arg(emu, 0)))
            ),
            memory_try!(
                emu,
                try_read_ansi_string(emu, api_try!(emu, call.arg(emu, 1)))
            ),
        )
    } else {
        (
            memory_try!(
                emu,
                try_read_unicode_string(emu, api_try!(emu, call.arg(emu, 0)))
            ),
            memory_try!(
                emu,
                try_read_unicode_string(emu, api_try!(emu, call.arg(emu, 1)))
            ),
        )
    };
    let ok = if ci {
        s.to_lowercase().starts_with(&p.to_lowercase())
    } else {
        s.starts_with(&p)
    };
    call.set_return(emu, ok as u64);
}

fn RtlUpcaseUnicodeString(emu: &mut Emu, symbol: &str, uppercase: bool) {
    let call = WinApi(Stdcall);
    let dst = api_try!(emu, call.arg(emu, 0));
    let src = api_try!(emu, call.arg(emu, 1));
    let alloc = api_try!(emu, call.arg(emu, 2)) != 0;
    let s = memory_try!(emu, try_read_unicode_string(emu, src));
    let s = if uppercase {
        s.to_uppercase()
    } else {
        s.to_lowercase()
    };
    if alloc {
        let (buf, len) = alloc_wide(emu, &s, symbol);
        write_unicode_header(emu, dst, buf, len, len + 2);
    } else {
        let bytes = utf16_bytes(&s);
        let status = write_counted(emu, dst, &bytes, false, 2);
        return call.set_return(emu, status);
    }
    call.set_return(emu, 0);
}

fn RtlUpcaseUnicodeChar(emu: &mut Emu, _symbol: &str, uppercase: bool) {
    let call = WinApi(Stdcall);
    let c = api_try!(emu, call.arg_u16(emu, 0));
    let Some(ch) = char::from_u32(c as u32) else {
        call.set_return(emu, c as u64);
        return;
    };
    let r = if uppercase {
        ch.to_uppercase().next().unwrap_or(ch)
    } else {
        ch.to_lowercase().next().unwrap_or(ch)
    };
    call.set_return(emu, r as u64);
}

fn RtlAnsiCharToUnicodeChar(emu: &mut Emu, _symbol: &str) {
    let call = WinApi(Stdcall);
    let pp = api_try!(emu, call.arg(emu, 0));
    let p = memory_try!(emu, emu.maps.read_qword(pp));
    let c = memory_try!(emu, emu.maps.read_byte(p));
    if !emu.maps.write_qword(pp, memory_try!(emu, p.checked_add(1))) {
        return memory_fault(emu);
    }
    call.set_return(emu, c as u64);
}

fn RtlAnsiStringToUnicodeString(emu: &mut Emu, symbol: &str) {
    let call = WinApi(Stdcall);
    let dst = api_try!(emu, call.arg(emu, 0));
    let src = api_try!(emu, call.arg(emu, 1));
    let alloc = api_try!(emu, call.arg(emu, 2)) != 0;
    let s = memory_try!(emu, try_read_ansi_string(emu, src));
    if alloc {
        let (buf, len) = alloc_wide(emu, &s, symbol);
        write_unicode_header(emu, dst, buf, len, len + 2);
        call.set_return(emu, if buf != 0 { 0 } else { STATUS_NO_MEMORY });
    } else {
        let st = write_counted(emu, dst, &utf16_bytes(&s), false, 2);
        call.set_return(emu, st);
    }
}

fn RtlUnicodeStringToAnsiString(emu: &mut Emu, symbol: &str) {
    let call = WinApi(Stdcall);
    let dst = api_try!(emu, call.arg(emu, 0));
    let src = api_try!(emu, call.arg(emu, 1));
    let alloc = api_try!(emu, call.arg(emu, 2)) != 0;
    let s = memory_try!(emu, try_read_unicode_string(emu, src));
    if alloc {
        let buf = emu.kernel_alloc(
            Region::Slab,
            s.len() as u64 + 1,
            "ansi-string",
            symbol,
            true,
        );
        if buf != 0 {
            emu.maps.write_string(buf, &s);
        }
        write_unicode_header(emu, dst, buf, s.len() as u64, s.len() as u64 + 1);
        call.set_return(emu, if buf != 0 { 0 } else { STATUS_NO_MEMORY });
    } else {
        let st = write_counted(emu, dst, s.as_bytes(), false, 1);
        call.set_return(emu, st);
    }
}

fn RtlFreeUnicodeString(emu: &mut Emu, symbol: &str) {
    let call = WinApi(Stdcall);
    let us = api_try!(emu, call.arg(emu, 0));
    let buf = memory_try!(emu, read_qword, us, UnicodeString64::BUFFER_OFFSET);
    if buf != 0 {
        emu.kernel_free(buf, symbol);
        write_unicode_header(emu, us, 0, 0, 0);
    }
    call.set_return(emu, 0);
}

fn rtl_integer(input: &str, base: u32) -> Option<u32> {
    let text = input.trim_start();
    let negative = text.starts_with('-');
    let digits = text.strip_prefix(['+', '-']).unwrap_or(text);
    let (digits, radix) = match base {
        0 => match digits.as_bytes() {
            [b'0', b'x' | b'X', ..] => (&digits[2..], 16),
            [b'0', b'o' | b'O', ..] => (&digits[2..], 8),
            [b'0', b'b' | b'B', ..] => (&digits[2..], 2),
            _ => (digits, 10),
        },
        2 | 8 | 10 | 16 => (digits, base),
        _ => return None,
    };
    let mut value = 0u32;
    for ch in digits.chars() {
        let Some(digit) = ch.to_digit(radix) else {
            break;
        };
        value = value.wrapping_mul(radix).wrapping_add(digit);
    }
    Some(if negative {
        value.wrapping_neg()
    } else {
        value
    })
}

fn RtlUnicodeStringToInteger(emu: &mut Emu, _symbol: &str, narrow: bool) {
    let call = WinApi(Stdcall);
    let input = api_try!(emu, call.arg(emu, 0));
    let base = api_try!(emu, call.arg_u32(emu, 1));
    let out = api_try!(emu, call.arg(emu, 2));
    let text = if narrow {
        let Some(units) = crt::string_units(emu, input, u64::MAX, false) else {
            return;
        };
        String::from_utf16_lossy(&units)
    } else {
        let text = memory_try!(emu, try_read_unicode_string(emu, input));
        if text.is_empty() {
            call.set_return(emu, STATUS_INVALID_PARAMETER);
            return;
        }
        text
    };
    let Some(value) = rtl_integer(&text, base) else {
        call.set_return(emu, STATUS_INVALID_PARAMETER);
        return;
    };
    if !emu.maps.write_dword(out, value) {
        return memory_fault(emu);
    }
    call.set_return(emu, STATUS_SUCCESS);
}

fn RtlIntegerToUnicodeString(emu: &mut Emu, _symbol: &str, narrow: bool) {
    let call = WinApi(Stdcall);
    let v = if narrow {
        api_try!(emu, call.arg_u32(emu, 0)) as u64
    } else {
        api_try!(emu, call.arg(emu, 0))
    };
    let base = api_try!(emu, call.arg_u32(emu, 1));
    let dst = api_try!(emu, call.arg(emu, 2));
    let s = match base {
        16 => format!("{:x}", v),
        8 => format!("{:o}", v),
        2 => format!("{:b}", v),
        _ => v.to_string(),
    };
    let st = write_counted(emu, dst, &utf16_bytes(&s), false, 2);
    call.set_return(emu, st);
}

fn RtlUnicodeToMultiByteN(emu: &mut Emu, _symbol: &str, upcase: bool) {
    let call = WinApi(Stdcall);
    // (MultiByteString, MaxBytes, *BytesInMultiByte, UnicodeString, BytesInUnicode)
    let dst = api_try!(emu, call.arg(emu, 0));
    let max = api_try!(emu, call.arg(emu, 1));
    let out = api_try!(emu, call.arg(emu, 2));
    let src = api_try!(emu, call.arg(emu, 3));
    let n = (api_try!(emu, call.arg_u32(emu, 4)) as u64) / 2;
    let bytes = memory_try!(
        emu,
        emu.maps.try_read_bytes(src, n as usize * size_of::<u16>())
    );
    let units: Vec<_> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|p| u16::from_le_bytes(*p))
        .collect();
    let s = String::from_utf16_lossy(&units);
    let s = if upcase { s.to_uppercase() } else { s };
    let bytes = s.as_bytes();
    let n = (bytes.len() as u64).min(max);
    emu.maps.write_bytes(dst, &bytes[..n as usize]);
    write_out_dword(emu, out, n as u32);
    call.set_return(emu, 0);
}

fn RtlMultiByteToUnicodeN(emu: &mut Emu, _symbol: &str) {
    let call = WinApi(Stdcall);
    // (UnicodeString, MaxBytes, *BytesInUnicode, MultiByteString, BytesInMultiByte)
    let dst = api_try!(emu, call.arg(emu, 0));
    let max = api_try!(emu, call.arg(emu, 1));
    let out = api_try!(emu, call.arg(emu, 2));
    let src = api_try!(emu, call.arg(emu, 3));
    let n = api_try!(emu, call.arg_u32(emu, 4)) as u64;
    let bytes = memory_try!(emu, emu.maps.try_read_bytes(src, n as usize));
    let s = String::from_utf8_lossy(&bytes).to_string();
    let wide = utf16_bytes(&s);
    let n = (wide.len() as u64).min(max);
    emu.maps.write_bytes(dst, &wide[..n as usize]);
    write_out_dword(emu, out, n as u32);
    call.set_return(emu, 0);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SizeConversion {
    UnicodeToBytes,
    BytesToUnicode,
    UnicodeString,
    AnsiString,
}

fn RtlUnicodeToMultiByteSize(emu: &mut Emu, _symbol: &str, kind: SizeConversion) {
    let call = WinApi(Stdcall);
    let v = match kind {
        SizeConversion::UnicodeToBytes => {
            let out = api_try!(emu, call.arg(emu, 0));
            let n = api_try!(emu, call.arg(emu, 2)) / 2;
            write_out_dword(emu, out, n as u32);
            0
        }
        SizeConversion::BytesToUnicode => {
            let out = api_try!(emu, call.arg(emu, 0));
            let n = api_try!(emu, call.arg(emu, 2)) * 2;
            write_out_dword(emu, out, n as u32);
            0
        }
        SizeConversion::UnicodeString => {
            memory_try!(emu, emu.maps.read_word(api_try!(emu, call.arg(emu, 0)))) as u64 / 2 + 1
        }
        _ => memory_try!(emu, emu.maps.read_word(api_try!(emu, call.arg(emu, 0)))) as u64 * 2 + 2,
    };
    call.set_return(emu, v);
}

fn RtlHashUnicodeString(emu: &mut Emu, _symbol: &str) {
    let call = WinApi(Stdcall);
    let s = memory_try!(
        emu,
        try_read_unicode_string(emu, api_try!(emu, call.arg(emu, 0)))
    );
    let ci = api_try!(emu, call.arg(emu, 1)) != 0;
    let out = api_try!(emu, call.arg(emu, 3));
    let s = if ci { s.to_uppercase() } else { s };
    let mut h: u32 = 0;
    for c in s.encode_utf16() {
        h = h.wrapping_mul(65599).wrapping_add(c as u32);
    }
    write_out_dword(emu, out, h);
    call.set_return(emu, 0);
}

fn RtlStringFromGUID(emu: &mut Emu, symbol: &str) {
    let call = WinApi(Stdcall);
    let guid = api_try!(emu, call.arg(emu, 0));
    let dst = api_try!(emu, call.arg(emu, 1));
    let d1 = memory_try!(emu, emu.maps.read_dword(guid));
    let d2 = memory_try!(emu, read_word, guid, 4);
    let d3 = memory_try!(emu, read_word, guid, 6);
    let tail = memory_try!(emu, guid.checked_add(8));
    let b = memory_try!(emu, emu.maps.try_read_bytes(tail, 8));
    let s = format!(
        "{{{:08X}-{:04X}-{:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}}}",
        d1, d2, d3, b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]
    );
    let (buf, len) = alloc_wide(emu, &s, symbol);
    write_unicode_header(emu, dst, buf, len, len + 2);
    call.set_return(emu, 0);
}

fn guid_bytes(text: &str) -> Option<[u8; 16]> {
    let mut fields = text.strip_prefix('{')?.strip_suffix('}')?.split('-');
    let mut bytes = [0; 16];
    let mut output = bytes.iter_mut();
    for width in [8, 4, 4, 4, 12] {
        let field = fields.next()?;
        if field.len() != width || !field.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        for pair in field.as_bytes().as_chunks::<2>().0 {
            *output.next()? = u8::from_str_radix(from_utf8(pair).ok()?, 16).ok()?;
        }
    }
    if fields.next().is_some() {
        return None;
    }
    // The first three GUID fields are little-endian integers.
    bytes[..4].reverse();
    bytes[4..6].reverse();
    bytes[6..8].reverse();
    Some(bytes)
}

fn RtlGUIDFromString(emu: &mut Emu, _symbol: &str) {
    let call = WinApi(Stdcall);
    let s = memory_try!(
        emu,
        try_read_unicode_string(emu, api_try!(emu, call.arg(emu, 0)))
    );
    let out = api_try!(emu, call.arg(emu, 1));
    let Some(bytes) = guid_bytes(&s) else {
        call.set_return(emu, STATUS_INVALID_PARAMETER);
        return;
    };
    if !emu.maps.validate_write_range(out, bytes.len() as u64) || !emu.maps.write_bytes(out, &bytes)
    {
        return memory_fault(emu);
    }
    call.set_return(emu, STATUS_SUCCESS);
}

fn RtlGetVersion(emu: &mut Emu, _symbol: &str) {
    let call = WinApi(Stdcall);
    let info = api_try!(emu, call.arg(emu, 0));
    let status = fill_version_info(emu, info);
    call.set_return(emu, status);
}

fn RtlGetNtVersionNumbers(emu: &mut Emu, _symbol: &str) {
    let call = WinApi(Stdcall);
    let (a, b, c) = (
        api_try!(emu, call.arg(emu, 0)),
        api_try!(emu, call.arg(emu, 1)),
        api_try!(emu, call.arg(emu, 2)),
    );
    write_out_dword(emu, a, OS_MAJOR);
    write_out_dword(emu, b, OS_MINOR);
    write_out_dword(emu, c, NT_BUILD_NUMBER as u32 | 0xF000_0000);
    call.set_return(emu, 0);
}

fn RtlGetNtProductType(emu: &mut Emu, _symbol: &str) {
    let call = WinApi(Stdcall);
    let out = api_try!(emu, call.arg(emu, 0));
    write_out_dword(emu, out, 1);
    call.set_return(emu, 1);
}

fn registry_query_stub(emu: &mut Emu, symbol: &str) {
    let call = WinApi(Stdcall);
    let path = api_try!(emu, call.arg(emu, 1));
    let name = if path != 0 {
        emu.maps.read_wide_string(path)
    } else {
        String::new()
    };
    log::info!("{}: '{}'", symbol, name);
    call.set_return(emu, STATUS_OBJECT_NAME_NOT_FOUND);
}

fn registry_update_stub(emu: &mut Emu, symbol: &str) {
    let call = WinApi(Stdcall);
    let path = api_try!(emu, call.arg(emu, 1));
    let name = if path != 0 {
        emu.maps.read_wide_string(path)
    } else {
        String::new()
    };
    log::info!("{}: '{}'", symbol, name);
    call.set_return(emu, 0);
}

fn RtlFormatCurrentUserKeyPath(emu: &mut Emu, symbol: &str) {
    let call = WinApi(Stdcall);
    let dst = api_try!(emu, call.arg(emu, 0));
    let (buf, len) = alloc_wide(emu, "\\Registry\\User\\.DEFAULT", symbol);
    write_unicode_header(emu, dst, buf, len, len + 2);
    call.set_return(emu, 0);
}

fn RtlCreateSecurityDescriptor(emu: &mut Emu, _symbol: &str) {
    let call = WinApi(Stdcall);
    let sd = api_try!(emu, call.arg(emu, 0));
    let rev = api_try!(emu, call.arg_u8(emu, 1));
    emu.maps.write_bytes(sd, &[0u8; SD_ABSOLUTE_SIZE as usize]);
    emu.maps.write_byte(sd + SD_REVISION, rev);
    call.set_return(emu, 0);
}

fn RtlSetDaclSecurityDescriptor(emu: &mut Emu, _symbol: &str, dacl: bool) {
    let call = WinApi(Stdcall);
    let sd = api_try!(emu, call.arg(emu, 0));
    let present = api_try!(emu, call.arg(emu, 1)) != 0;
    let acl = api_try!(emu, call.arg(emu, 2));
    let defaulted = api_try!(emu, call.arg(emu, 3)) != 0;
    let (off, present_bit, def_bit) = if dacl {
        (SD_DACL, SE_DACL_PRESENT, SE_DACL_DEFAULTED)
    } else {
        (SD_SACL, SE_SACL_PRESENT, 0x20)
    };
    let mut ctl = memory_try!(emu, read_word, sd, SD_CONTROL) & !(present_bit | def_bit);
    if present {
        ctl |= present_bit;
        emu.maps.write_qword(sd + off, acl);
        if defaulted {
            ctl |= def_bit;
        }
    } else {
        emu.maps.write_qword(sd + off, 0);
    }
    emu.maps.write_word(sd + SD_CONTROL, ctl);
    call.set_return(emu, 0);
}

fn RtlSetOwnerSecurityDescriptor(emu: &mut Emu, _symbol: &str, owner: bool) {
    let call = WinApi(Stdcall);
    let sd = api_try!(emu, call.arg(emu, 0));
    let sid = api_try!(emu, call.arg(emu, 1));
    let off = if owner { SD_OWNER } else { SD_GROUP };
    emu.maps.write_qword(sd + off, sid);
    call.set_return(emu, 0);
}

fn RtlGetDaclSecurityDescriptor(emu: &mut Emu, _symbol: &str, dacl: bool) {
    let call = WinApi(Stdcall);
    // (SD, *Present, *Acl, *Defaulted)
    let sd = api_try!(emu, call.arg(emu, 0));
    let present_out = api_try!(emu, call.arg(emu, 1));
    let acl_out = api_try!(emu, call.arg(emu, 2));
    let def_out = api_try!(emu, call.arg(emu, 3));
    let (off, bit) = if dacl {
        (SD_DACL, SE_DACL_PRESENT)
    } else {
        (SD_SACL, SE_SACL_PRESENT)
    };
    let ctl = memory_try!(emu, read_word, sd, SD_CONTROL);
    let present = ctl & bit != 0;
    let acl = if present {
        memory_try!(emu, read_qword, sd, off)
    } else {
        0
    };
    if present_out != 0 {
        emu.maps.write_byte(present_out, present as u8);
    }
    write_out_qword(emu, acl_out, acl);
    if def_out != 0 {
        emu.maps.write_byte(def_out, 0);
    }
    call.set_return(emu, 0);
}

fn RtlGetOwnerSecurityDescriptor(emu: &mut Emu, _symbol: &str, owner: bool) {
    let call = WinApi(Stdcall);
    let sd = api_try!(emu, call.arg(emu, 0));
    let sid_out = api_try!(emu, call.arg(emu, 1));
    let def_out = api_try!(emu, call.arg(emu, 2));
    let off = if owner { SD_OWNER } else { SD_GROUP };
    let sid = memory_try!(emu, read_qword, sd, off);
    write_out_qword(emu, sid_out, sid);
    if def_out != 0 {
        emu.maps.write_byte(def_out, 0);
    }
    call.set_return(emu, 0);
}

fn RtlLengthSecurityDescriptor(emu: &mut Emu, _symbol: &str) {
    let call = WinApi(Stdcall);
    let sd = api_try!(emu, call.arg(emu, 0));
    let n = memory_try!(emu, sd_self_relative_size(emu, sd));
    call.set_return(emu, n);
}

fn RtlAbsoluteToSelfRelativeSD(emu: &mut Emu, _symbol: &str) {
    let call = WinApi(Stdcall);
    let abs = api_try!(emu, call.arg(emu, 0));
    let rel = api_try!(emu, call.arg(emu, 1));
    let len_ptr = api_try!(emu, call.arg(emu, 2));
    let need = memory_try!(emu, sd_self_relative_size(emu, abs));
    let have = memory_try!(emu, emu.maps.read_dword(len_ptr)) as u64;
    if have < need || rel == 0 {
        write_out_dword(emu, len_ptr, need as u32);
        call.set_return(emu, STATUS_BUFFER_TOO_SMALL);
        return;
    }
    // Self-relative header is 0x14 bytes: Revision, Sbz1, Control,
    // then four u32 offsets (Owner, Group, Sacl, Dacl).
    let revision = memory_try!(emu, read_byte, abs, SD_REVISION);
    let ctl = memory_try!(emu, read_word, abs, SD_CONTROL) | SE_SELF_RELATIVE;
    if !emu.maps.validate_write_range(rel, need)
        || !emu
            .maps
            .validate_write_range(len_ptr, size_of::<u32>() as u64)
    {
        return call.set_return(emu, STATUS_ACCESS_VIOLATION);
    }
    emu.maps.fill_range(rel, 0, need as usize);
    emu.maps.write_byte(rel, revision);
    emu.maps.write_word(rel + 2, ctl);
    let mut cursor = 0x14u64;
    for (i, part) in [SD_OWNER, SD_GROUP, SD_SACL, SD_DACL].iter().enumerate() {
        let p = memory_try!(emu, read_qword, abs, *part);
        if p == 0 || !emu.maps.is_mapped(p) {
            continue;
        }
        let n = if i < 2 {
            memory_try!(emu, sid_length(emu, p))
        } else {
            memory_try!(emu, read_word, p, ACL_SIZE) as u64
        };
        emu.maps.memcpy(rel + cursor, p, n as usize);
        emu.maps.write_dword(rel + 4 + i as u64 * 4, cursor as u32);
        cursor += n;
    }
    write_out_dword(emu, len_ptr, need as u32);
    call.set_return(emu, 0);
}

fn return_not_supported(emu: &mut Emu, _symbol: &str) {
    let call = WinApi(Stdcall);
    call.set_return(emu, STATUS_NOT_SUPPORTED);
}

fn RtlCreateAcl(emu: &mut Emu, _symbol: &str) {
    let call = WinApi(Stdcall);
    let acl = api_try!(emu, call.arg(emu, 0));
    let len = api_try!(emu, call.arg(emu, 1));
    let rev = api_try!(emu, call.arg_u8(emu, 2));
    emu.maps
        .write_bytes(acl, &vec![0u8; len.min(0x10000) as usize]);
    emu.maps.write_byte(acl, rev);
    emu.maps.write_word(acl + ACL_SIZE, len as u16);
    emu.maps.write_word(acl + ACL_ACE_COUNT, 0);
    call.set_return(emu, 0);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AceKind {
    Allowed,
    Denied,
    Mandatory,
}

fn RtlAddAccessAllowedAce(emu: &mut Emu, _symbol: &str, kind: AceKind, ex: bool) {
    let call = WinApi(Stdcall);
    let acl = api_try!(emu, call.arg(emu, 0));
    let (mask, sid) = if ex {
        (
            api_try!(emu, call.arg_u32(emu, 3)),
            api_try!(emu, call.arg(emu, 4)),
        )
    } else {
        (
            api_try!(emu, call.arg_u32(emu, 2)),
            api_try!(emu, call.arg(emu, 3)),
        )
    };
    let ace_type = if kind == AceKind::Denied {
        1
    } else if kind == AceKind::Mandatory {
        0x11
    } else {
        0
    };
    let st = add_ace(emu, acl, ace_type, mask, sid);
    call.set_return(emu, st);
}

fn RtlGetAce(emu: &mut Emu, _symbol: &str) {
    let call = WinApi(Stdcall);
    let acl = api_try!(emu, call.arg(emu, 0));
    let idx = api_try!(emu, call.arg(emu, 1));
    let out = api_try!(emu, call.arg(emu, 2));
    let count = memory_try!(emu, read_word, acl, ACL_ACE_COUNT) as u64;
    if idx >= count {
        call.set_return(emu, STATUS_INVALID_PARAMETER);
        return;
    }
    let size = memory_try!(emu, acl_length(emu, acl));
    let Some(offset) = ace_offset(emu, acl, size, idx as u16) else {
        return call.set_return(emu, STATUS_INVALID_PARAMETER);
    };
    if offset + ACE_HEADER_SIZE > size {
        return call.set_return(emu, STATUS_INVALID_PARAMETER);
    }
    if !emu.maps.write_qword(out, acl + offset) {
        return call.set_return(emu, STATUS_ACCESS_VIOLATION);
    }
    call.set_return(emu, 0);
}

fn RtlLengthSid(emu: &mut Emu, _symbol: &str) {
    let call = WinApi(Stdcall);
    let sid = api_try!(emu, call.arg(emu, 0));
    let n = memory_try!(emu, sid_length(emu, sid));
    call.set_return(emu, n);
}

fn RtlLengthRequiredSid(emu: &mut Emu, _symbol: &str) {
    let call = WinApi(Stdcall);
    let n = api_try!(emu, call.arg(emu, 0));
    call.set_return(emu, 8 + 4 * n);
}

fn RtlInitializeSid(emu: &mut Emu, _symbol: &str) {
    let call = WinApi(Stdcall);
    let sid = api_try!(emu, call.arg(emu, 0));
    let auth = api_try!(emu, call.arg(emu, 1));
    let count = api_try!(emu, call.arg_u8(emu, 2));
    emu.maps.write_byte(sid, 1);
    emu.maps.write_byte(sid + 1, count);
    if auth != 0 {
        emu.maps.memcpy(sid + 2, auth, 6);
    }
    call.set_return(emu, 0);
}

fn RtlSubAuthoritySid(emu: &mut Emu, _symbol: &str) {
    let call = WinApi(Stdcall);
    let sid = api_try!(emu, call.arg(emu, 0));
    let i = api_try!(emu, call.arg(emu, 1));
    call.set_return(emu, sid + 8 + 4 * i);
}

fn RtlSubAuthorityCountSid(emu: &mut Emu, _symbol: &str) {
    let call = WinApi(Stdcall);
    let sid = api_try!(emu, call.arg(emu, 0));
    call.set_return(emu, sid + 1);
}

fn RtlCopySid(emu: &mut Emu, _symbol: &str) {
    let call = WinApi(Stdcall);
    let len = api_try!(emu, call.arg(emu, 0));
    let dst = api_try!(emu, call.arg(emu, 1));
    let src = api_try!(emu, call.arg(emu, 2));
    let n = memory_try!(emu, sid_length(emu, src));
    if n > len {
        call.set_return(emu, STATUS_BUFFER_TOO_SMALL);
    } else {
        emu.maps.memcpy(dst, src, n as usize);
        call.set_return(emu, 0);
    }
}

fn RtlEqualSid(emu: &mut Emu, _symbol: &str) {
    let call = WinApi(Stdcall);
    let a = api_try!(emu, call.arg(emu, 0));
    let b = api_try!(emu, call.arg(emu, 1));
    let n = memory_try!(emu, sid_length(emu, a));
    let eq = n == memory_try!(emu, sid_length(emu, b))
        && (0..n).all(|i| emu.maps.read_byte(a + i) == emu.maps.read_byte(b + i));
    call.set_return(emu, eq as u64);
}

fn RtlConvertSidToUnicodeString(emu: &mut Emu, symbol: &str) {
    let call = WinApi(Stdcall);
    let dst = api_try!(emu, call.arg(emu, 0));
    let sid = api_try!(emu, call.arg(emu, 1));
    let alloc = api_try!(emu, call.arg(emu, 2)) != 0;
    let count = memory_try!(emu, read_byte, sid, 1) as u64;
    let auth = memory_try!(emu, read_byte, sid, 7);
    let mut s = format!("S-1-{}", auth);
    for i in 0..count {
        s.push_str(&format!(
            "-{}",
            memory_try!(emu, read_dword, sid, 8 + 4 * i)
        ));
    }
    if alloc {
        let (buf, len) = alloc_wide(emu, &s, symbol);
        write_unicode_header(emu, dst, buf, len, len + 2);
    } else {
        let status = write_counted(emu, dst, &utf16_bytes(&s), false, 2);
        return call.set_return(emu, status);
    }
    call.set_return(emu, 0);
}

fn nt_header(emu: &Emu, base: u64) -> Option<u64> {
    if emu.maps.read_word(base)? != DOS_MAGIC {
        return None;
    }
    let offset = emu
        .maps
        .read_dword(base.checked_add(PE_POINTER_OFFSET as u64)?)?;
    let header = base.checked_add(offset as u64)?;
    (emu.maps.read_dword(header)? == PE_MAGIC).then_some(header)
}

fn RtlImageNtHeader(emu: &mut Emu, _symbol: &str, simple: bool) {
    let call = WinApi(Stdcall);
    let base = if simple {
        api_try!(emu, call.arg(emu, 0))
    } else {
        api_try!(emu, call.arg(emu, 1))
    };
    let out = api_try!(emu, call.arg(emu, 3));
    let nt = nt_header(emu, base).unwrap_or(0);
    if simple {
        call.set_return(emu, nt);
    } else {
        write_out_qword(emu, out, nt);
        call.set_return(
            emu,
            if nt != 0 {
                STATUS_SUCCESS
            } else {
                STATUS_INVALID_IMAGE_FORMAT
            },
        );
    }
}

fn image_directory(emu: &Emu, base: u64, nt: u64, index: u64) -> Option<(u64, u32)> {
    let optional = nt.checked_add((SIZEOF_PE_MAGIC + SIZEOF_COFF_HEADER) as u64)?;
    let offset = match emu.maps.read_word(optional)? {
        MAGIC_32 => SIZEOF_STANDARD_FIELDS_32 + SIZEOF_WINDOWS_FIELDS_32,
        MAGIC_64 => SIZEOF_STANDARD_FIELDS_64 + SIZEOF_WINDOWS_FIELDS_64,
        _ => return None,
    };
    let slot = optional
        .checked_add(offset as u64)?
        .checked_add(index * size_of::<u64>() as u64)?;
    let rva = emu.maps.read_dword(slot)?;
    let size = emu
        .maps
        .read_dword(slot.checked_add(size_of::<u32>() as u64)?)?;
    (rva != 0).then_some((base.checked_add(rva as u64)?, size))
}

fn RtlImageDirectoryEntryToData(emu: &mut Emu, _symbol: &str) {
    let call = WinApi(Stdcall);
    let base = api_try!(emu, call.arg(emu, 0));
    let dir = api_try!(emu, call.arg_u16(emu, 2)) as u64;
    let size_out = api_try!(emu, call.arg(emu, 3));
    let Some(header) = nt_header(emu, base) else {
        return call.set_return(emu, 0);
    };
    let Some((result, size)) = image_directory(emu, base, header, dir) else {
        return call.set_return(emu, 0);
    };
    write_out_dword(emu, size_out, size);
    call.set_return(emu, result);
}

fn image_lookup_stub(emu: &mut Emu, _symbol: &str, pc_to_header: bool) {
    let call = WinApi(Stdcall);
    if pc_to_header {
        let out = api_try!(emu, call.arg(emu, 1));
        let base = emu.kernel.as_ref().map(|k| k.module.base).unwrap_or(0);
        write_out_qword(emu, out, base);
        call.set_return(emu, base);
    } else {
        call.set_return(emu, 0);
    }
}

fn exception_abort(emu: &mut Emu, symbol: &str, status: bool) {
    let call = WinApi(Stdcall);
    let what = if status {
        format!("status 0x{:x}", api_try!(emu, call.arg(emu, 0)))
    } else {
        "exception record".to_string()
    };
    emu.kernel_abort(format!(
        "{} ({}) — no SEH dispatch in kernel mode",
        symbol, what
    ));
}

fn RtlAssert(emu: &mut Emu, _symbol: &str) {
    let call = WinApi(Stdcall);
    let msg = emu.maps.read_string(api_try!(emu, call.arg(emu, 0)));
    let file = emu.maps.read_string(api_try!(emu, call.arg(emu, 1)));
    let line = api_try!(emu, call.arg(emu, 2));
    emu.kernel_log_line(format!("ASSERT {} at {}:{}", msg, file, line));
    call.set_return(emu, 0);
}

fn RtlInitializeBitMap(emu: &mut Emu, _symbol: &str) {
    let call = WinApi(Stdcall);
    let bm = api_try!(emu, call.arg(emu, 0));
    let buf = api_try!(emu, call.arg(emu, 1));
    let bits = api_try!(emu, call.arg_u32(emu, 2));
    emu.maps.write_dword(bm, bits);
    emu.maps.write_qword(bm + Bitmap::BUFFER_OFFSET, buf);
    call.set_return(emu, 0);
}

struct Bitmap {
    bits: u64,
    buffer: u64,
}

impl Bitmap {
    const BUFFER_OFFSET: u64 = 8;

    fn load(emu: &Emu, address: u64) -> Option<Self> {
        Some(Self {
            bits: emu.maps.read_dword(address)? as u64,
            buffer: emu
                .maps
                .read_qword(address.checked_add(Self::BUFFER_OFFSET)?)?,
        })
    }

    fn bit(&self, emu: &Emu, index: u64) -> Option<bool> {
        let address = self.buffer.checked_add(index / 8)?;
        let byte = emu.maps.read_byte(address)?;
        Some(byte & (1 << (index % 8)) != 0)
    }

    fn update(&self, emu: &mut Emu, start: u64, count: u64, set: bool) -> Option<()> {
        if count == 0 {
            return Some(());
        }
        let end = start.checked_add(count)?;
        let address = self.buffer.checked_add(start / 8)?;
        let length = end.div_ceil(8) - start / 8;
        emu.maps
            .validate_write_range(address, length)
            .then_some(())?;
        let mut bytes = emu
            .maps
            .try_read_bytes(address, length as usize)?
            .into_owned();
        for (i, byte) in bytes.iter_mut().enumerate() {
            let first = (start / 8 + i as u64) * 8;
            let low = start.saturating_sub(first);
            let high = (end - first).min(8);
            let mask = (u8::MAX << low) & (u8::MAX >> (8 - high));
            if set {
                *byte |= mask;
            } else {
                *byte &= !mask;
            }
        }
        emu.maps.write_bytes(address, &bytes).then_some(())
    }
}

fn RtlClearAllBits(emu: &mut Emu, _symbol: &str, set: bool) {
    let call = WinApi(Stdcall);
    let bm = api_try!(emu, call.arg(emu, 0));
    let bitmap = memory_try!(emu, Bitmap::load(emu, bm));
    let value = if set { u8::MAX } else { 0 };
    let length = bitmap.bits.div_ceil(8);
    if length != 0
        && (!emu.maps.validate_write_range(bitmap.buffer, length)
            || !emu.maps.fill_range(bitmap.buffer, value, length as usize))
    {
        return memory_fault(emu);
    }
    call.set_return(emu, 0);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BitOperation {
    Set,
    Clear,
    Test,
}

fn RtlSetBit(emu: &mut Emu, _symbol: &str, kind: BitOperation) {
    let call = WinApi(Stdcall);
    let bm = api_try!(emu, call.arg(emu, 0));
    let bit = api_try!(emu, call.arg_u32(emu, 1)) as u64;
    let bitmap = memory_try!(emu, Bitmap::load(emu, bm));
    if kind != BitOperation::Test {
        memory_try!(emu, bitmap.update(emu, bit, 1, kind == BitOperation::Set));
        call.set_return(emu, 0);
    } else {
        let set = memory_try!(emu, bitmap.bit(emu, bit));
        call.set_return(emu, set as u64);
    }
}

fn RtlSetBits(emu: &mut Emu, _symbol: &str, set: bool) {
    let call = WinApi(Stdcall);
    let bm = api_try!(emu, call.arg(emu, 0));
    let start = api_try!(emu, call.arg_u32(emu, 1)) as u64;
    let count = api_try!(emu, call.arg_u32(emu, 2)) as u64;
    let bitmap = memory_try!(emu, Bitmap::load(emu, bm));
    memory_try!(emu, bitmap.update(emu, start, count, set));
    call.set_return(emu, 0);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RunSearch {
    First,
    Next,
    Longest,
}

fn find_clear_run(emu: &mut Emu, _symbol: &str, search: RunSearch) {
    let call = WinApi(Stdcall);
    let address = api_try!(emu, call.arg(emu, 0));
    let (from, output) = if search == RunSearch::Next {
        (
            api_try!(emu, call.arg_u32(emu, 1)) as u64,
            api_try!(emu, call.arg(emu, 2)),
        )
    } else {
        (0, api_try!(emu, call.arg(emu, 1)))
    };
    let bitmap = memory_try!(emu, Bitmap::load(emu, address));
    let mut best = 0;
    let mut start = from;
    let mut length = 0;
    for bit in from..bitmap.bits {
        if memory_try!(emu, bitmap.bit(emu, bit)) {
            if best != 0 && search != RunSearch::Longest {
                break;
            }
            length = 0;
        } else {
            length += 1;
            if length > best {
                best = length;
                start = bit + 1 - length;
            }
        }
    }
    if best != 0 && !emu.maps.write_dword(output, start as u32) {
        return memory_fault(emu);
    }
    call.set_return(emu, best);
}

#[derive(Clone, Copy)]
enum BitSearch {
    Clear,
    Set,
    ClearAndSet,
    SetAndClear,
}

fn find_bits(emu: &mut Emu, _symbol: &str, search: BitSearch) {
    let call = WinApi(Stdcall);
    let address = api_try!(emu, call.arg(emu, 0));
    let count = api_try!(emu, call.arg_u32(emu, 1)) as u64;
    let hint = api_try!(emu, call.arg_u32(emu, 2)) as u64;
    let bitmap = memory_try!(emu, Bitmap::load(emu, address));
    let set = matches!(search, BitSearch::Set | BitSearch::SetAndClear);
    let hint = if hint < bitmap.bits { hint } else { 0 };
    if count == 0 {
        return call.set_return(emu, hint - hint % u8::BITS as u64);
    }
    if count <= bitmap.bits {
        // The second pass may extend past the hint, but never past the bitmap.
        let wrap_end = if hint == 0 {
            0
        } else {
            (hint + count - 1).min(bitmap.bits)
        };
        for range in [hint..bitmap.bits, 0..wrap_end] {
            let mut run = 0;
            for bit in range {
                if memory_try!(emu, bitmap.bit(emu, bit)) != set {
                    run = 0;
                    continue;
                }
                run += 1;
                if run == count {
                    let index = bit + 1 - count;
                    if matches!(search, BitSearch::ClearAndSet | BitSearch::SetAndClear) {
                        memory_try!(emu, bitmap.update(emu, index, count, !set));
                    }
                    return call.set_return(emu, index);
                }
            }
        }
    }
    call.set_return(emu, u32::MAX as u64);
}

fn RtlNumberOfSetBits(emu: &mut Emu, _symbol: &str, count_set: bool) {
    let call = WinApi(Stdcall);
    let bm = api_try!(emu, call.arg(emu, 0));
    let bitmap = memory_try!(emu, Bitmap::load(emu, bm));
    let bytes = memory_try!(
        emu,
        emu.maps
            .try_read_bytes(bitmap.buffer, bitmap.bits.div_ceil(8) as usize)
    );
    let mut set = 0u64;
    for (i, byte) in bytes.iter().enumerate() {
        let valid = (bitmap.bits - i as u64 * 8).min(8);
        set += (byte & (u8::MAX >> (8 - valid))).count_ones() as u64;
    }
    call.set_return(emu, if count_set { set } else { bitmap.bits - set });
}

fn RtlTimeToTimeFields(emu: &mut Emu, _symbol: &str) {
    let call = WinApi(Stdcall);
    let input = api_try!(emu, call.arg(emu, 0));
    let t = memory_try!(emu, emu.maps.read_qword(input));
    let out = api_try!(emu, call.arg(emu, 1));
    // Only the fields a log line needs: seconds since 1601 split up.
    let secs = t / 10_000_000;
    let days = secs / 86400;
    let (y, m, d) = civil_from_days(days as i64 - 134774); // 1601 -> 1970 offset
    emu.maps.write_word(out, y as u16);
    emu.maps.write_word(out + 2, m as u16);
    emu.maps.write_word(out + 4, d as u16);
    emu.maps.write_word(out + 6, ((secs / 3600) % 24) as u16);
    emu.maps.write_word(out + 8, ((secs / 60) % 60) as u16);
    emu.maps.write_word(out + 10, (secs % 60) as u16);
    emu.maps.write_word(out + 12, ((t / 10_000) % 1000) as u16);
    emu.maps.write_word(out + 14, ((days + 1) % 7) as u16);
    call.set_return(emu, 0);
}

fn RtlTimeFieldsToTime(emu: &mut Emu, _symbol: &str) {
    let call = WinApi(Stdcall);
    let out = api_try!(emu, call.arg(emu, 1));
    emu.maps.write_qword(out, guest_file_time(emu));
    call.set_return(emu, 1);
}

fn RtlRandom(emu: &mut Emu, _symbol: &str) {
    let call = WinApi(Stdcall);
    let seed_ptr = api_try!(emu, call.arg(emu, 0));
    let seed = memory_try!(emu, emu.maps.read_dword(seed_ptr));
    let next = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
    if !emu.maps.write_dword(seed_ptr, next) {
        return memory_fault(emu);
    }
    call.set_return(emu, (next >> 1) as u64);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FeatureQuery {
    Configuration,
    ChangeStamp,
    Other,
}

fn feature_configuration_stub(emu: &mut Emu, _symbol: &str, kind: FeatureQuery) {
    let call = WinApi(Stdcall);
    call.set_return(
        emu,
        match kind {
            FeatureQuery::Configuration => STATUS_NOT_FOUND,
            FeatureQuery::ChangeStamp => FEATURE_CONFIGURATION_CHANGE_STAMP,
            _ => 0,
        },
    );
}

fn table_initialize_stub(emu: &mut Emu, _symbol: &str) {
    let call = WinApi(Stdcall);
    let t = api_try!(emu, call.arg(emu, 0));
    emu.maps.write_bytes(t, &[0u8; 0x40]);
    call.set_return(emu, 0);
}

fn table_insert_stub(emu: &mut Emu, symbol: &str) {
    let call = WinApi(Stdcall);
    let buf = api_try!(emu, call.arg(emu, 1));
    let size = api_try!(emu, call.arg(emu, 2));
    let new_out = api_try!(emu, call.arg(emu, 3));
    let e = emu.kernel_alloc(Region::Slab, size.max(1), "generic-table", symbol, true);
    if e != 0 {
        emu.maps.memcpy(e, buf, size as usize);
    }
    if new_out != 0 {
        emu.maps.write_byte(new_out, 1);
    }
    call.set_return(emu, e);
}

fn table_count_stub(emu: &mut Emu, _symbol: &str) {
    let call = WinApi(Stdcall);
    call.set_return(emu, 0);
}

fn FsRtlIsNameInExpression(emu: &mut Emu, _symbol: &str) {
    let call = WinApi(Stdcall);
    let expr_us = api_try!(emu, call.arg(emu, 0));
    let name_us = api_try!(emu, call.arg(emu, 1));
    let ignore_case = api_try!(emu, call.arg(emu, 2)) != 0;
    let expr = memory_try!(emu, try_read_unicode_string(emu, expr_us));
    let name = memory_try!(emu, try_read_unicode_string(emu, name_us));
    let result = fsrtl_name_match(&expr, &name, ignore_case);
    log::info!(
        "FsRtlIsNameInExpression: '{}' vs '{}' case_insensitive={} -> {}",
        expr,
        name,
        ignore_case,
        result
    );
    call.set_return(emu, result as u64);
}

fn FsRtlIsDbcsInExpression(emu: &mut Emu, _symbol: &str) {
    let call = WinApi(Stdcall);
    let expr = memory_try!(
        emu,
        try_read_ansi_string(emu, api_try!(emu, call.arg(emu, 0)))
    );
    let name = memory_try!(
        emu,
        try_read_ansi_string(emu, api_try!(emu, call.arg(emu, 1)))
    );
    let result = fsrtl_name_match(&expr, &name, false);
    call.set_return(emu, result as u64);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AllocationKind {
    Pool,
    Fixed,
}

fn filesystem_allocation_stub(emu: &mut Emu, symbol: &str, kind: AllocationKind) {
    let call = WinApi(Stdcall);
    let size = match kind {
        AllocationKind::Pool => api_try!(emu, call.arg(emu, 1)).max(1),
        _ => 0x100,
    };
    let p = emu.kernel_alloc(Region::Slab, size, "fsrtl", symbol, true);
    call.set_return(emu, p);
}

fn FsRtlAreNamesEqual(emu: &mut Emu, _symbol: &str) {
    let call = WinApi(Stdcall);
    let a = memory_try!(
        emu,
        try_read_unicode_string(emu, api_try!(emu, call.arg(emu, 0)))
    );
    let b = memory_try!(
        emu,
        try_read_unicode_string(emu, api_try!(emu, call.arg(emu, 1)))
    );
    let ignore_case = api_try!(emu, call.arg(emu, 2)) != 0;
    let eq = if ignore_case {
        a.eq_ignore_ascii_case(&b)
    } else {
        a == b
    };
    call.set_return(emu, eq as u64);
}

/// NTFS/FsRtl wildcard matching: `*` matches any sequence, `?` matches
/// exactly one character, `"` matches any single character including `.`,
/// and the DOS_DOT (`"`) / DOS_STAR (`<`) / DOS_QM (`>`) semantics from
/// the Windows kernel.
fn fsrtl_name_match(expression: &str, name: &str, ignore_case: bool) -> bool {
    let expr: Vec<char> = expression.chars().collect();
    let name: Vec<char> = if ignore_case {
        name.to_uppercase().chars().collect()
    } else {
        name.chars().collect()
    };
    let expr: Vec<char> = if ignore_case {
        expression.to_uppercase().chars().collect()
    } else {
        expr
    };
    fsrtl_match_recursive(&expr, &name, 0, 0)
}

fn fsrtl_match_recursive(expr: &[char], name: &[char], mut ei: usize, mut ni: usize) -> bool {
    while ei < expr.len() {
        match expr[ei] {
            '*' => {
                ei += 1;
                if ei == expr.len() {
                    return true;
                }
                for ni2 in ni..=name.len() {
                    if fsrtl_match_recursive(expr, name, ei, ni2) {
                        return true;
                    }
                }
                return false;
            }
            '?' => {
                if ni >= name.len() {
                    return false;
                }
                ei += 1;
                ni += 1;
            }
            // DOS_DOT: matches `.` or the end-of-name when the name has no
            // trailing dot.
            '"' => {
                if ni < name.len() && name[ni] == '.' {
                    ni += 1;
                }
                ei += 1;
            }
            // DOS_STAR `<`: matches zero or more characters until the last `.`.
            '<' => {
                ei += 1;
                if let Some(last_dot) = name[ni..].iter().rposition(|c| *c == '.') {
                    ni += last_dot;
                } else {
                    ni = name.len();
                }
            }
            // DOS_QM `>`: matches any single character, or nothing at end.
            '>' => {
                if ni < name.len() && name[ni] != '.' {
                    ni += 1;
                }
                ei += 1;
            }
            c => {
                if ni >= name.len() || name[ni] != c {
                    return false;
                }
                ei += 1;
                ni += 1;
            }
        }
    }
    ni == name.len()
}

/// Howard Hinnant's days-to-civil, for `RtlTimeToTimeFields`.
fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn initialize_counted_string(emu: &mut Emu, symbol: &str) {
    if let Some(export) = Library::Ntoskrnl.resolve(symbol, emu.cfg.arch) {
        export.invoke(emu);
    }
}

fn RtlComputeCrc32(emu: &mut Emu, _symbol: &str) {
    let call = WinApi(Stdcall);
    let mut crc = api_try!(emu, call.arg(emu, 0)) as u32;
    let buf = api_try!(emu, call.arg(emu, 1));
    let len = api_try!(emu, call.arg_u32(emu, 2)) as usize;
    if len > 0 {
        let data = memory_try!(emu, emu.maps.try_read_bytes(buf, len));
        for &b in data.as_ref() {
            crc ^= b as u32;
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xedb8_8320
                } else {
                    crc >> 1
                };
            }
        }
    }
    call.set_return(emu, crc as u64);
}

fn RtlCreateUnicodeString(emu: &mut Emu, _symbol: &str) {
    let call = WinApi(Stdcall);
    let dest = api_try!(emu, call.arg(emu, 0));
    let src = api_try!(emu, call.arg(emu, 1));
    let s = emu.maps.read_wide_string(src);
    let byte_len = (s.encode_utf16().count() + 1) * 2;
    let buf = emu.kernel_alloc(
        Region::Slab,
        byte_len as u64,
        "unicode-string",
        "RtlCreateUnicodeString",
        true,
    );
    if buf == 0 {
        call.set_return(emu, 0);
        return;
    }
    emu.maps.write_wide_string(buf, &s);
    let data_len = byte_len - 2;
    emu.maps.write_word(dest, data_len as u16);
    emu.maps.write_word(dest + 2, byte_len as u16);
    emu.maps.write_qword(dest + 8, buf);
    call.set_return(emu, 1);
}

fn RtlGetNtSystemRoot(emu: &mut Emu, _symbol: &str) {
    let call = WinApi(Stdcall);
    let root = r"C:\Windows";
    let buf = emu.kernel_alloc(Region::Slab, 128, "system-root", "RtlGetNtSystemRoot", true);
    emu.maps.write_wide_string(buf, root);
    call.set_return(emu, buf);
}

fn RtlGetPersistedStateLocation(emu: &mut Emu, _symbol: &str) {
    let call = WinApi(Stdcall);
    call.set_return(emu, STATUS_NOT_FOUND);
}

fn RtlCheckTokenMembership(emu: &mut Emu, _symbol: &str) {
    let call = WinApi(Stdcall);
    let result_ptr = api_try!(emu, call.arg(emu, 2));
    if result_ptr != 0 {
        emu.maps.write_byte(result_ptr, 1);
    }
    call.set_return(emu, STATUS_SUCCESS);
}

fn RtlRunOnceExecuteOnce(emu: &mut Emu, _symbol: &str) {
    let call = WinApi(Stdcall);
    let run_once = api_try!(emu, call.arg(emu, 0));
    let init_fn = api_try!(emu, call.arg(emu, 1));
    let val = memory_try!(emu, emu.maps.read_qword(run_once));
    if val & 1 != 0 {
        call.set_return(emu, STATUS_SUCCESS);
        return;
    }
    emu.maps.write_qword(run_once, 1);
    if init_fn != 0 {
        let param = api_try!(emu, call.arg(emu, 2));
        let ctx = api_try!(emu, call.arg(emu, 3));
        emu.kernel_defer(DeferredCall {
            kind: "run_once".to_string(),
            func: init_fn,
            args: vec![run_once, param, ctx],
        });
    }
    call.set_return(emu, STATUS_SUCCESS);
}
