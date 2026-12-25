use crate::api::abi::windows::WindowsAbi;
use crate::api::dispatch::{ApiExit, ApiResult};
use crate::arch::x86::XCR0_ENABLED_MASK;
use crate::emu::Emu;
use crate::maps::mem64::Permission;
use crate::winapi::catalog::windows_exports;
use crate::winapi::catalog::{Kernel32, KernelBase, Library, WindowsApi};
use crate::winapi::common::security::{access_mask, acl};
use crate::winapi::common::toolhelp;
use crate::winapi::common::{
    critical_section, crt_arguments, files, fls, handles, heap, memory as virtual_memory, modules,
    ntdll, process, resources, security, shell_strings, slist, strings, threads, wait,
};
use crate::winapi::environment_store::Encoding;
use crate::winapi::helper::read_tick_count;
use crate::winapi::registry;
use crate::windows::constants::security::{
    APP_POLICY_PROCESS_TERMINATION_METHOD_EXIT_PROCESS, APP_POLICY_THREAD_INITIALIZATION_TYPE_NONE,
};

pub(crate) mod atoms;
pub mod environment;
pub mod library_loader;
pub(crate) mod locale;
pub mod memory;
mod message;
pub mod misc;
pub mod process_thread;
pub(crate) mod profile;
pub mod strings_nls;
pub(crate) mod sync;
pub mod system;

pub(crate) use crate::winapi::common::ntdll::event_enabled as EtwEventEnabled;

pub(crate) mod time_zone;
pub(crate) use time_zone::GetTimeZoneInformation;
pub(crate) mod file_time;
pub(crate) use file_time::{
    CompareFileTime, DosDateTimeToFileTime, FileTimeToDosDateTime, FileTimeToSystemTime,
    SystemTimeToFileTime,
};

fn enabled_xstate(emu: &mut Emu, _call: WindowsAbi) -> ApiResult {
    // The CPU model supplies XCR0 through XGETBV.
    log_api!(emu);
    Ok(ApiExit::Return64(XCR0_ENABLED_MASK))
}

fn tick_count(emu: &mut Emu, _call: WindowsAbi, extended: bool) -> ApiResult {
    let ticks = read_tick_count(emu);
    let result = if extended {
        ApiExit::Return64(ticks)
    } else {
        ApiExit::Return(ticks & u32::MAX as u64)
    };
    log_api!(emu, "ticks={ticks}");
    Ok(result)
}

windows_exports! {
    Kernel32, EXPORTS, |library, api| {
        AppPolicyGetProcessTerminationMethod => security::desktop_policy(APP_POLICY_PROCESS_TERMINATION_METHOD_EXIT_PROCESS),
        AppPolicyGetThreadInitializationType => security::desktop_policy(APP_POLICY_THREAD_INITIALIZATION_TYPE_NONE),
        GetACP => system::GetACP(),
        GetOEMCP => system::GetOEMCP(),
        GetLocalTime => file_time::clock_output(true),
        GetSystemTime => file_time::clock_output(true),
        GetSystemTimeAsFileTime => file_time::clock_output(false),
        GetSystemTimePreciseAsFileTime => file_time::clock_output(false),
        GetTickCount => tick_count(false),
        GetTickCount64 => tick_count(true),
        EtwEventEnabled => self::EtwEventEnabled(),
        EventEnabled => self::EtwEventEnabled(),
        FatalExit => process_thread::FatalExit(),
        GetProcAddress => library_loader::GetProcAddress(),
        FlushInstructionCache => virtual_memory::flush_instruction_cache(),
        CreateToolhelp32Snapshot => toolhelp::CreateToolhelp32Snapshot(),
        Module32First => toolhelp::enumerate(toolhelp::List::Module, true, false),
        Module32FirstW => toolhelp::enumerate(toolhelp::List::Module, true, true),
        Module32Next => toolhelp::enumerate(toolhelp::List::Module, false, false),
        Module32NextW => toolhelp::enumerate(toolhelp::List::Module, false, true),
        Process32First => toolhelp::enumerate(toolhelp::List::Process, true, false),
        Process32FirstW => toolhelp::enumerate(toolhelp::List::Process, true, true),
        Process32Next => toolhelp::enumerate(toolhelp::List::Process, false, false),
        Process32NextW => toolhelp::enumerate(toolhelp::List::Process, false, true),
        Thread32First => toolhelp::enumerate(toolhelp::List::Thread, true, false),
        Thread32Next => toolhelp::enumerate(toolhelp::List::Thread, false, false),
        IsBadCodePtr => memory::pointer_probe::probe(Permission::READ, true),
        IsBadHugeReadPtr => memory::pointer_probe::probe(Permission::READ, false),
        IsBadReadPtr => memory::pointer_probe::probe(Permission::READ, false),
        IsBadHugeWritePtr => memory::pointer_probe::probe(Permission::WRITE, false),
        IsBadWritePtr => memory::pointer_probe::probe(Permission::WRITE, false),
        DecodePointer => ntdll::pointer_round_trip(),
        EncodePointer => ntdll::pointer_round_trip(),
        GlobalHandle => memory::GlobalHandle(),
        LocalHandle => memory::LocalHandle(),
        GetCurrentProcessId => process::GetCurrentProcessId(),
        GetProcessVersion => process::get_process_version(),
        GetNumaHighestNodeNumber => system::GetNumaHighestNodeNumber(),
        GetLogicalProcessorInformation => system::logical_processors(false),
        GetLogicalProcessorInformationEx => system::logical_processors(true),
        GetActiveProcessorGroupCount => system::GetActiveProcessorGroupCount(),
        GetMaximumProcessorGroupCount => system::GetMaximumProcessorGroupCount(),
        RegOpenKeyA => registry::open_key(false, false),
        RegOpenKeyW => registry::open_key(true, false),
        OpenProcessToken => security::open_process_token(false),
        MulDiv => misc::MulDiv(),
        VerifyVersionInfoA => ntdll::verify_version(false),
        VerifyVersionInfoW => ntdll::verify_version(true),
        GetVersionExA => ntdll::version_info(false, false),
        GetVersionExW => ntdll::version_info(true, false),
        VerSetConditionMask => ntdll::version_condition_mask(),
        CompareFileTime => self::CompareFileTime(),
        SystemTimeToFileTime => self::SystemTimeToFileTime(),
        FileTimeToDosDateTime => self::FileTimeToDosDateTime(),
        FileTimeToLocalFileTime => time_zone::convert_file_time(),
        LocalFileTimeToFileTime => time_zone::convert_file_time(),
        FileTimeToSystemTime => self::FileTimeToSystemTime(),
        GetTimeZoneInformation => self::GetTimeZoneInformation(),
        DosDateTimeToFileTime => self::DosDateTimeToFileTime(),
        timeBeginPeriod => system::multimedia_timer::change_period(true),
        timeEndPeriod => system::multimedia_timer::change_period(false),
        timeGetDevCaps => system::timeGetDevCaps(),
        timeGetTime => system::timeGetTime(),
        QueryPerformanceFrequency => file_time::win_performance(true),
        QueryPerformanceCounter => file_time::win_performance(false),
        SetHandleCount => handles::set_handle_count(),
        GetFileAttributesA => files::query_attributes(false, files::FileQuery::Attributes),
        GetFileAttributesW => files::query_attributes(true, files::FileQuery::Attributes),
        GetFileAttributesExA => files::query_attributes(false, files::FileQuery::Extended),
        GetFileAttributesExW => files::query_attributes(true, files::FileQuery::Extended),
        DeleteCriticalSection => critical_section::section(critical_section::Action::Delete, false),
        EnterCriticalSection => critical_section::section(critical_section::Action::Enter, false),
        InitializeCriticalSection => critical_section::section(critical_section::Action::Initialize, false),
        InitializeCriticalSectionAndSpinCount => critical_section::section(critical_section::Action::InitializeSpin, false),
        InitializeCriticalSectionEx => critical_section::section(critical_section::Action::InitializeEx, false),
        LeaveCriticalSection => critical_section::section(critical_section::Action::Leave, false),
        SetCriticalSectionSpinCount => critical_section::section(critical_section::Action::SetSpin, false),
        TryEnterCriticalSection => critical_section::section(critical_section::Action::TryEnter, false),
        DeviceIoControl => files::device_io_control(),
        GetVersion => ntdll::packed_version(),
        SetUnhandledExceptionFilter => process::set_unhandled_exception_filter(),
        UnhandledExceptionFilter => process::unhandled_exception_filter(library.name()),
        GetThreadLocale => locale::thread_locale(true),
        SetThreadLocale => locale::thread_locale(false),
        GetProcessWorkingSetSize => process::working_set(),
        GetExitCodeProcessImplementation => process::exit_code(false),
        SystemTimeToTzSpecificLocalTime => time_zone::convert_system_time(time_zone::Conversion::ToLocal),
        TzSpecificLocalTimeToSystemTime => time_zone::convert_system_time(time_zone::Conversion::ToUtc),
        RaiseException => process::raise_exception(),
        OutputDebugStringA => process::debug_output(Encoding::Ansi),
        OutputDebugStringW => process::debug_output(Encoding::Wide),
        FreeLibrary => modules::free(),
        FreeLibraryAndExitThread => modules::free_and_exit(),
        FormatMessageA => message::format_message(Encoding::Ansi),
        FormatMessageW => message::format_message(Encoding::Wide),
        GetActiveProcessorCount => process::processor_count(false),
        GetCurrentProcessorNumber => process::processor_count(true),
        GetMaximumProcessorCount => process::processor_count(false),
        DebugSetProcessKillOnExit => process::debug_set_process_kill_on_exit(),
        IsDebuggerPresent => process::debugger_present(),
        AcquireSRWLockExclusive => sync::pointer_lock(sync::LockAction::AcquireExclusive),
        AcquireSRWLockShared => sync::pointer_lock(sync::LockAction::AcquireShared),
        InitOnceInitialize => sync::pointer_lock(sync::LockAction::Initialize),
        InitializeSListHead => slist::initialize(),
        QueryDepthSList => slist::access(slist::Action::Depth),
        InterlockedPushEntrySList => slist::access(slist::Action::Push),
        InterlockedPopEntrySList => slist::access(slist::Action::Pop),
        InterlockedFlushSList => slist::access(slist::Action::Flush),
        InitializeConditionVariable => sync::pointer_lock(sync::LockAction::Initialize),
        InitializeSRWLock => sync::pointer_lock(sync::LockAction::Initialize),
        ReleaseSRWLockExclusive => sync::pointer_lock(sync::LockAction::ReleaseExclusive),
        ReleaseSRWLockShared => sync::pointer_lock(sync::LockAction::ReleaseShared),
        TryAcquireSRWLockExclusive => sync::pointer_lock(sync::LockAction::TryExclusive),
        TryAcquireSRWLockShared => sync::pointer_lock(sync::LockAction::TryShared),
        SleepConditionVariableSRW => sync::sleep_condition_srw(),
        WakeAllConditionVariable => sync::pointer_lock(sync::LockAction::WakeAll),
        WakeConditionVariable => sync::pointer_lock(sync::LockAction::Wake),
        GetStartupInfoA => process::startup_info(),
        GetStartupInfoW => process::startup_info(),
        CreateRemoteThread => threads::create_remote(false),
        CreateRemoteThreadEx => threads::create_remote(true),
        GlobalFlags => heap::local_lock(heap::LockAction::Flags),
        GlobalWire => heap::local_lock(heap::LockAction::Lock),
        GlobalUnWire => heap::local_lock(heap::LockAction::GlobalUnlock),
        GlobalLock => heap::local_lock(heap::LockAction::Lock),
        GlobalUnlock => heap::local_lock(heap::LockAction::GlobalUnlock),
        IsProcessorFeaturePresent => process::processor_feature(),
        OpenThreadToken => threads::OpenThreadToken(),
        IsEnclaveTypeSupported => process::hardware_support(),
        IsUserCetAvailableInEnvironment => process::hardware_support(),
        lstrlen => strings::string_length(false),
        lstrlenA => strings::string_length(false),
        lstrlenW => strings::string_length(true),
        lstrcpy => strings::copy_string(false, false),
        lstrcpyA => strings::copy_string(false, false),
        lstrcpyW => strings::copy_string(true, false),
        lstrcpyn => strings::copy_string(false, true),
        lstrcpynA => strings::copy_string(false, true),
        lstrcpynW => strings::copy_string(true, true),
        lstrcat => strings::concatenate(false),
        lstrcatA => strings::concatenate(false),
        lstrcatW => strings::concatenate(true),
        lstrcmp => strings::compare(false, false),
        lstrcmpA => strings::compare(false, false),
        lstrcmpW => strings::compare(true, false),
        lstrcmpi => strings::compare(false, true),
        lstrcmpiA => strings::compare(false, true),
        lstrcmpiW => strings::compare(true, true),
        EnumCalendarInfoA => strings::enumerate_calendar(library.name(), api, false),
        EnumCalendarInfoW => strings::enumerate_calendar(library.name(), api, true),
        GetCalendarInfoA => strings::calendar_info(false),
        GetCalendarInfoW => strings::calendar_info(true),
        WideCharToMultiByte => strings_nls::WideCharToMultiByte(),
        MultiByteToWideChar => locale::multi_byte_to_wide(),
        AllocConsole => handles::console_attachment(handles::ConsoleAction::Allocate),
        AttachConsole => handles::console_attachment(handles::ConsoleAction::Attach),
        FreeConsole => handles::console_attachment(handles::ConsoleAction::Free),
        GetConsoleWindow => handles::console_window(),
        IsThreadAFiber => threads::is_thread_a_fiber(),
        GetConsoleProcessList => handles::console_process_list(),
        GenerateConsoleCtrlEvent => handles::generate_console_ctrl_event(),
        SetConsoleCtrlHandler => handles::set_console_ctrl_handler(),
        GetConsoleCP => handles::console_code_page(false),
        SetConsoleCP => handles::set_console_code_page(false),
        GetConsoleOutputCP => handles::console_code_page(true),
        SetConsoleOutputCP => handles::set_console_code_page(true),
        TerminateProcess => process::terminate(),
        GetNativeSystemInfo => process::system_info(true),
        GetSystemInfo => process::system_info(false),
        GetCommandLineA => crt_arguments::get_command_line(false),
        GetCommandLineW => crt_arguments::get_command_line(true),
        WaitOnAddress => wait::address_wait(wait::AddressAction::Wait),
        WakeByAddressAll => wait::address_wait(wait::AddressAction::WakeAll),
        WakeByAddressSingle => wait::address_wait(wait::AddressAction::WakeOne),
        FindStringOrdinal => shell_strings::find_ordinal(),
        GetLocaleInfoEx => locale::locale_info(true, true),
        GetLocaleInfoA => locale::locale_info(false, false),
        GetLocaleInfoW => locale::locale_info(true, false),
        GetCurrentPackageFamilyName => process::current_package_identity(),
        GetCurrentPackageFullName => process::current_package_identity(),
        GetCurrentPackageId => process::current_package_identity(),
        GetCurrentPackagePath => process::current_package_identity(),
        FlsAlloc => fls::dispatch(library.name(), fls::FlsAction::Allocate),
        FlsFree => fls::dispatch(library.name(), fls::FlsAction::Free),
        FlsGetValue => fls::dispatch(library.name(), fls::FlsAction::Get),
        FlsGetValue2 => fls::dispatch(library.name(), fls::FlsAction::GetWithoutLastError),
        FlsSetValue => fls::dispatch(library.name(), fls::FlsAction::Set),
        WriteConsoleA => handles::write_console(false),
        WriteConsoleW => handles::write_console(true),
        GetTimeZoneInformationForYear => time_zone::year(),
        CreateActCtxW => resources::create_activation_context(),
        HeapSetInformation => heap::set_information() trace("heap class info size", true),
        HeapQueryInformation => heap::query_compatibility(),
        GetThreadUILanguage => system::GetThreadUILanguage(),
        SetThreadUILanguage => system::SetThreadUILanguage(),
        QueryInterruptTime => file_time::interrupt_time(false),
        QueryInterruptTimePrecise => file_time::interrupt_time(false),
        QueryUnbiasedInterruptTime => file_time::interrupt_time(true),
        QueryUnbiasedInterruptTimePrecise => file_time::interrupt_time(false),
        SetConsoleCursorInfo => handles::cursor_info(true),
        GetConsoleCursorInfo => handles::cursor_info(false),
        QueryFullProcessImageNameA => process::process_image(Encoding::Ansi),
        QueryFullProcessImageNameW => process::process_image(Encoding::Wide),
        IsBadStringPtrA => strings::bad_string_pointer(false),
        IsBadStringPtrW => strings::bad_string_pointer(true),
        LocalLock => heap::local_lock(heap::LockAction::Lock),
        LocalUnlock => heap::local_lock(heap::LockAction::LocalUnlock),
        GetNumberOfConsoleInputEvents => handles::input_event_count(),
        LocateXStateFeature => threads::locate_xstate_feature(),
        GetEnabledXStateFeatures => enabled_xstate(),
        GetThreadEnabledXStateFeatures => enabled_xstate(),
        GetProcessPreferredUILanguages => locale::process_languages(),
        SetProcessPreferredUILanguages => locale::set_process_languages(),
        GetSystemPreferredUILanguages => locale::preferred_languages(false),
        GetThreadPreferredUILanguages => locale::preferred_languages(true),
        GetUserPreferredUILanguages => locale::preferred_languages(false),
        GetComputerNameExA => strings::computer_name_ex(false),
        GetComputerNameExW => strings::computer_name_ex(true),
        CreateMemoryResourceNotification => wait::create_memory_notification(),
        QueryMemoryResourceNotification => wait::query_memory_notification(),
        GlobalMemoryStatusEx => virtual_memory::memory_status(false),
        GetPhysicallyInstalledSystemMemory => virtual_memory::memory_status(true),
    }
}

windows_exports! {
    Kernel32, KERNEL_ONLY, {
        CreateActCtxA => resources::create_activation_context(),
    }
}

windows_exports! {
    KernelBase, KERNELBASE, {
        GetAce => acl::get_ace_by_index(acl::ReturnType::Win32),
        GetAclInformation => acl::query_acl_information(acl::ReturnType::Win32),
        InitializeAcl => acl::initialize_acl(acl::ReturnType::Win32),
        MapGenericMask => access_mask::map_generic_mask(),
        AreAllAccessesGranted => access_mask::granted(true),
        AreAnyAccessesGranted => access_mask::granted(false),
        GetTokenInformation => security::GetTokenInformation(),
    } unsupported {
        "__argc",
    }
}

#[allow(non_upper_case_globals)]
impl KernelBase {
    pub(crate) const LoadLibraryA: WindowsApi =
        Kernel32::LoadLibraryA.with_library(Library::KernelBase);
    pub(crate) const GetProcAddress: WindowsApi =
        Kernel32::GetProcAddress.with_library(Library::KernelBase);
}

windows_exports! {
    KernelBase, FOR_CALLER, {
        GetProcAddressForCaller => library_loader::GetProcAddress(),
    }
}

windows_exports! {
    Kernel32, UNSUPPORTED, unsupported {
        "SetLocaleInfoA",
        "SetLocaleInfoW",
        "StringCbCatExW",
        "StringCbCopyExW",
        "StringCchCopyExW",
        "BeginUpdateResourceA",
        "BeginUpdateResourceW",
        "CloseThreadpoolTimer",
        "CloseThreadpoolWait",
        "CreateEnclave",
        "CreateIoRing",
        "EndUpdateResourceA",
        "EndUpdateResourceW",
        "FindActCtxSectionStringA",
        "FindActCtxSectionStringW",
        "GetConsoleInputExeNameA",
        "GetConsoleInputExeNameW",
        "InterlockedPushListSList",
        "InterlockedPushListSListEx",
        "IsThreadpoolTimerSet",
        "LeaveCriticalSectionWhenCallbackReturns",
        "NotifyFeatureToggleUsage",
        "OpenPackageInfoByFullName",
        "OpenState",
        "OpenStateExplicit",
        "ReadConsoleInputExA",
        "ReadConsoleInputExW",
        "ReleaseMutexWhenCallbackReturns",
        "ReleaseSemaphoreWhenCallbackReturns",
        "SetConsoleInputExeNameA",
        "SetConsoleInputExeNameW",
        "SetEventWhenCallbackReturns",
        "SetIoRingCompletionEvent",
        "SetLastConsoleEventActive",
        "SleepConditionVariableCS",
        "UpdateResourceA",
        "UpdateResourceW",
        "WaitForDebugEventEx",
        "WaitForThreadpoolIoCallbacks",
        "WaitForThreadpoolTimerCallbacks",
        "WaitForThreadpoolWaitCallbacks",
        "WaitForThreadpoolWorkCallbacks",
        "GetSystemFirmwareTable",
        "ActivateActCtx",
        "InitOnceExecuteOnce",
        "SetThreadpoolTimer",
        "SetThreadpoolTimerEx",
        "SetThreadpoolWait",
        "SetThreadpoolWaitEx",
    }
}

windows_exports! {
    Kernel32, CDECL, unsupported {
        "__C_specific_handler",
        "__misaligned_access",
        "__wargv",
        "_local_unwind",
    }
}

windows_exports! {
    KernelBase, CDECL_BASE, unsupported {
        "TraceMessage",
        "__wgetmainargs",
        "_amsg_exit",
        "_c_exit",
        "_cexit",
        "_invalid_parameter",
        "_onexit",
        "_purecall",
        "_time64",
        "atexit",
        "time",
        "wprintf",
    }
}
