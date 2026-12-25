use super::{CallingConvention, Contract, KernelBase, Layout, Parameter, ReturnType, Signature};

contracts! {
    Kernel32 prototypes {
        CreateJobObjectA => signature!(Stdcall, Handle, 2; Pointer(attributes), AnsiString(name)),
        CreateJobObjectW => signature!(Stdcall, Handle, 2; Pointer(attributes), WideString(name)),
        AssignProcessToJobObject => signature!(Stdcall, Win32Bool, 2; Pointer(job), Pointer(process)),
        SetInformationJobObject => signature!(Stdcall, Win32Bool, 4; Pointer(job), Dword(class), Pointer(information), Dword(length)),
        IsProcessInJob => signature!(Stdcall, Win32Bool, 3; Pointer(process), Pointer(job), Pointer(result)),
        QueryInformationJobObject => signature!(Stdcall, Generic, 5; Pointer(h_job), Dword(job_object_information_class), Pointer(lp_job_object_information), Dword(cb_job_object_information_length), Pointer(lp_return_length)),
        WinExec => signature!(Stdcall, WinExec, 2; AnsiString(command_line), Dword(show_command)),
        DebugSetProcessKillOnExit => signature!(Stdcall, Win32Bool, 1; Dword(kill_on_exit)),
        DeviceIoControl => signature!(Stdcall, Win32Bool, 8; Pointer(h_device), Dword(dw_io_control_code), Pointer(lp_in_buffer), Dword(n_in_buffer_size), Pointer(lp_out_buffer), Dword(n_out_buffer_size), Pointer(lp_bytes_returned), Pointer(lp_overlapped)),
        UnregisterTraceGuids => KernelBase::UnregisterTraceGuids.contract(),
        SetThreadAffinityMask => signature!(Stdcall, Generic, 2; Pointer(thread), Pointer(affinity_mask)),
        GetProcessPreferredUILanguages => signature!(Stdcall, Win32Bool, 4; Dword(flags), Pointer(count), Pointer(languages), Pointer(size)),
        SetProcessPreferredUILanguages => signature!(Stdcall, Win32Bool, 3; Dword(flags), Pointer(languages), Pointer(count)),
        SetProcessWorkingSetSize => KernelBase::SetProcessWorkingSetSize.contract(),
        SetProcessAffinityMask => signature!(Stdcall, Win32Bool, 2; Pointer(process), Pointer(affinity_mask)),
        CloseState => signature!(Stdcall, Void, 1; Pointer(state)),
        WakeConditionVariable => signature!(Stdcall, Void, 1; Pointer(condition_variable)),
        WakeAllConditionVariable => signature!(Stdcall, Void, 1; Pointer(condition_variable)),
        TryAcquireSRWLockShared => signature!(Stdcall, Generic, 1; Pointer(srw_lock)),
        TryAcquireSRWLockExclusive => signature!(Stdcall, Generic, 1; Pointer(srw_lock)),
        SleepEx => KernelBase::SleepEx.contract(),
        LockFileEx => signature!(Stdcall, Win32Bool, 6; Pointer(file), Dword(flags), Dword(reserved), Dword(length_low), Dword(length_high), Pointer(overlapped)),
        UnlockFileEx => signature!(Stdcall, Win32Bool, 5; Pointer(file), Dword(reserved), Dword(length_low), Dword(length_high), Pointer(overlapped)),
        SwitchToThread => signature!(Stdcall, Win32Bool, 0),
        timeBeginPeriod | timeEndPeriod => signature!(Stdcall, TimerStatus, 1; Dword(period)),
        Sleep => signature!(Stdcall, Void, 1; Dword(milliseconds)),
        ReleaseSRWLockShared => signature!(Stdcall, Void, 1; Pointer(srw_lock)),
        ReleaseSRWLockExclusive => signature!(Stdcall, Void, 1; Pointer(srw_lock)),
        LoadLibraryExW => signature!(Stdcall, Handle, 3; WideString(file_name), Pointer(file), Dword(flags)),
        LoadLibraryExA => signature!(Stdcall, Handle, 3; AnsiString(file_name), Pointer(file), Dword(flags)),
        IsProcessCritical => KernelBase::IsProcessCritical.contract(),
        InitializeSRWLock => signature!(Stdcall, Void, 1; Pointer(srw_lock)),
        InitializeConditionVariable => signature!(Stdcall, Void, 1; Pointer(condition_variable)),
        InitOnceInitialize => signature!(Stdcall, Void, 1; Pointer(init_once)),
        CreateRemoteThreadEx => signature!(Stdcall, Handle, 8; Pointer(process), Pointer(attributes), Pointer(stack_size), Pointer(start_address), Pointer(parameter), Dword(creation_flags), Pointer(attribute_list), Pointer(thread_id)),
        CreateRemoteThread => KernelBase::CreateRemoteThread.contract(),
        AcquireSRWLockShared => signature!(Stdcall, Void, 1; Pointer(srw_lock)),
        AcquireSRWLockExclusive => signature!(Stdcall, Void, 1; Pointer(srw_lock)),
        _local_unwind => signature!(Cdecl, Void, 2; Pointer(target_frame), Pointer(target_ip)),
        __C_specific_handler => signature!(Cdecl, Generic, 4; Pointer(exception_record), Pointer(establisher_frame), Pointer(context_record), Pointer(dispatcher_context)),
        WaitForThreadpoolWorkCallbacks => KernelBase::WaitForThreadpoolWorkCallbacks.contract(),
        WaitForThreadpoolWaitCallbacks => KernelBase::WaitForThreadpoolWaitCallbacks.contract(),
        WaitForThreadpoolTimerCallbacks => KernelBase::WaitForThreadpoolTimerCallbacks.contract(),
        WaitForThreadpoolIoCallbacks => KernelBase::WaitForThreadpoolIoCallbacks.contract(),
        WaitForDebugEventEx => KernelBase::WaitForDebugEventEx.contract(),
        UpdateResourceW => signature!(Stdcall, Win32Bool, 6; Pointer(update), Pointer(resource_type), Pointer(resource_name), Word(language), Pointer(data), Dword(size)),
        UpdateResourceA => signature!(Stdcall, Win32Bool, 6; Pointer(update), Pointer(resource_type), Pointer(resource_name), Word(language), Pointer(data), Dword(size)),
        SleepConditionVariableSRW => KernelBase::SleepConditionVariableSRW.contract(),
        SleepConditionVariableCS => KernelBase::SleepConditionVariableCS.contract(),
        SetIoRingCompletionEvent => KernelBase::SetIoRingCompletionEvent.contract(),
        SetEventWhenCallbackReturns => KernelBase::SetEventWhenCallbackReturns.contract(),
        SetConsoleInputExeNameW => signature!(Stdcall, Win32Bool, 1; WideString(name)),
        SetConsoleInputExeNameA => signature!(Stdcall, Win32Bool, 1; AnsiString(name)),
        ReadConsoleInputExW => signature!(Stdcall, Win32Bool, 5; Pointer(console_input), Pointer(buffer), Dword(length), Pointer(events_read), Word(flags)),
        ReadConsoleInputExA => signature!(Stdcall, Win32Bool, 5; Pointer(console_input), Pointer(buffer), Dword(length), Pointer(events_read), Word(flags)),
        LeaveCriticalSectionWhenCallbackReturns => KernelBase::LeaveCriticalSectionWhenCallbackReturns.contract(),
        IsThreadpoolTimerSet => signature!(Stdcall, Generic, 1; Pointer(timer)),
        InterlockedPushListSListEx => KernelBase::InterlockedPushListSListEx.contract(),
        InterlockedPushListSList => signature!(Stdcall, Generic, 4; Pointer(list_head), Pointer(list), Pointer(list_end), Dword(count)),
        InterlockedPushEntrySList => KernelBase::InterlockedPushEntrySList.contract(),
        InterlockedPopEntrySList => signature!(Stdcall, Generic, 1; Pointer(list_head)),
        InterlockedFlushSList => signature!(Stdcall, Generic, 1; Pointer(list_head)),
        GetConsoleInputExeNameW => signature!(Stdcall, Generic, 2; Dword(buffer_length), Pointer(buffer)),
        GetConsoleInputExeNameA => signature!(Stdcall, Generic, 2; Dword(buffer_length), Pointer(buffer)),
        FindActCtxSectionStringW => KernelBase::FindActCtxSectionStringW.contract(),
        FindActCtxSectionStringA => signature!(Stdcall, Win32Bool, 5; Dword(flags), Pointer(extension_guid), Dword(section_id), AnsiString(key), Pointer(returned_data)),
        EndUpdateResourceW => signature!(Stdcall, Win32Bool, 2; Pointer(update), Dword(discard)),
        EndUpdateResourceA => signature!(Stdcall, Win32Bool, 2; Pointer(update), Dword(discard)),
        GetHandleInformation => signature!(Stdcall, Win32Bool, 2; Pointer(handle), Pointer(flags)),
        SetHandleInformation => signature!(Stdcall, Win32Bool, 3; Pointer(handle), Dword(mask), Dword(flags)),
        DuplicateHandle => signature!(Stdcall, Win32Bool, 7; Pointer(source_process), Pointer(source_handle), Pointer(target_process), Pointer(target_handle), Dword(access), Dword(inherit), Dword(options)),
        CreateProcessW => signature!(Stdcall, Win32Bool, 10; WideString(application), WideString(command_line), Pointer(process_attributes), Pointer(thread_attributes), Dword(inherit_handles), Dword(creation_flags), Pointer(environment), WideString(current_directory), Pointer(startup_info), Pointer(process_information)),
        CreateProcessA => signature!(Stdcall, Win32Bool, 10; AnsiString(application), AnsiString(command_line), Pointer(process_attributes), Pointer(thread_attributes), Dword(inherit_handles), Dword(creation_flags), Pointer(environment), AnsiString(current_directory), Pointer(startup_info), Pointer(process_information)),
        CreateIoRing => signature!(Stdcall, Hresult, 5, words = 6; Dword(version), Qword(flags), Dword(submission_queue_size), Dword(completion_queue_size), Pointer(ring)),
        CreateEnclave => signature!(Stdcall, Handle, 8; Pointer(process), Pointer(address), Pointer(size), Pointer(initial_commitment), Dword(enclave_type), Pointer(enclave_information), Dword(info_length), Pointer(enclave_error)),
        CloseThreadpoolWait => signature!(Stdcall, Void, 1; Pointer(wait)),
        CloseThreadpoolTimer => signature!(Stdcall, Void, 1; Pointer(timer)),
        BeginUpdateResourceW => signature!(Stdcall, Handle, 2; WideString(filename), Dword(delete_existing)),
        BeginUpdateResourceA => signature!(Stdcall, Handle, 2; AnsiString(filename), Dword(delete_existing)),
        HeapSetInformation => signature!(Stdcall, Win32Bool, 4; Pointer(heap_handle), Dword(heap_information_class), Pointer(heap_information), Pointer(heap_information_length)),
        MultiByteToWideChar => signature!(Stdcall, Generic, 6; Dword(code_page), Dword(flags), Pointer(source), Dword(length), Pointer(output), Dword(capacity)),
        SetThreadpoolTimer => KernelBase::SetThreadpoolTimer.contract(),
        SetThreadpoolTimerEx => KernelBase::SetThreadpoolTimerEx.contract(),
        SetThreadpoolWait => KernelBase::SetThreadpoolWait.contract(),
        SetThreadpoolWaitEx => KernelBase::SetThreadpoolWaitEx.contract(),
        FlsAlloc => signature!(Stdcall, Generic, 1; Pointer(lp_callback)),
        CreateActCtxA | CreateActCtxW => signature!(Stdcall, Generic, 1; Pointer(act_ctx)),
        ActivateActCtx => signature!(Stdcall, Generic, 2; Pointer(h_act_ctx), Pointer(lp_cookie)),
        AddDllDirectory => signature!(Stdcall, Generic, 1; WideString(new_directory)),
        AddVectoredContinueHandler => signature!(Stdcall, Generic, 2; Dword(first), Pointer(handler)),
        AppPolicyGetClrCompat | AppPolicyGetCreateFileAccess | AppPolicyGetLifecycleManagement
        | AppPolicyGetMediaFoundationCodecLoading | AppPolicyGetProcessTerminationMethod
        | AppPolicyGetShowDeveloperDiagnostic | AppPolicyGetThreadInitializationType
        | AppPolicyGetWindowingModel => signature!(Stdcall, Win32Status, 2; Pointer(process_token), Pointer(policy)),
        Beep => signature!(Stdcall, Generic, 2; Dword(dw_freq), Dword(dw_duration)),
        BuildIoRingCancelRequest => signature!(Stdcall, Hresult, 4, words = 5),
        BuildIoRingFlushFile => signature!(Stdcall, Hresult, 5, words = 6),
        BuildIoRingReadFile => signature!(Stdcall, Hresult, 7, words = 11),
        BuildIoRingRegisterBuffers => signature!(Stdcall, Hresult, 4; Pointer(io_ring), Dword(count), Pointer(buffers), Pointer(user_data)),
        BuildIoRingRegisterFileHandles => signature!(Stdcall, Hresult, 4; Pointer(io_ring), Dword(count), Pointer(handles), Pointer(user_data)),
        BuildIoRingWriteFile => signature!(Stdcall, Hresult, 8, words = 12),
        CancelThreadpoolIo | CloseThreadpoolIo | StartThreadpoolIo => signature!(Stdcall, Void, 1; Pointer(pio)),
        CeipIsOptedIn | GetCurrentProcessorNumber => signature!(Stdcall, Generic, 0; ),
        CheckRemoteDebuggerPresent => signature!(Stdcall, Generic, 2; Pointer(h_process), Pointer(pb_debugger_present)),
        CloseIoRing => signature!(Stdcall, Hresult, 1; Pointer(io_ring)),
        ClosePackageInfo => signature!(Stdcall, Win32Status, 1; Pointer(package_info_reference)),
        CloseThreadpool => signature!(Stdcall, Void, 1; Pointer(ptpp)),
        CloseThreadpoolCleanupGroup => signature!(Stdcall, Void, 1; Pointer(ptpcg)),
        CloseThreadpoolCleanupGroupMembers => signature!(Stdcall, Void, 3; Pointer(ptpcg), Dword(f_cancel_pending_callbacks), Pointer(pv_cleanup_context)),
        CloseThreadpoolWork | SubmitThreadpoolWork => signature!(Stdcall, Void, 1; Pointer(pwk)),
        CompareStringA | CompareStringW => signature!(Stdcall, Generic, 6; Dword(locale), Dword(dw_cmp_flags), Pointer(lp_string1), Dword(cch_count1), Pointer(lp_string2), Dword(cch_count2)),
        CompareStringOrdinal => signature!(Stdcall, Generic, 5; Pointer(lp_string1), Dword(cch_count1), Pointer(lp_string2), Dword(cch_count2), Dword(b_ignore_case)),
        DecodeSystemPointer | EncodeSystemPointer => signature!(Stdcall, Generic, 1; Pointer(ptr)),
        DeleteProcThreadAttributeList => signature!(Stdcall, Void, 1; Pointer(lp_attribute_list)),
        DisassociateCurrentThreadFromCallback => signature!(Stdcall, Void, 1; Pointer(pci)),
        DiscardVirtualMemory | ReclaimVirtualMemory => signature!(Stdcall, Generic, 2; Pointer(virtual_address), Pointer(size)),
        FindPackagesByPackageFamily => signature!(Stdcall, Win32Status, 7; WideString(package_family_name), Dword(package_filters), Pointer(count), Pointer(package_full_names), Pointer(buffer_length), Pointer(buffer), Pointer(package_properties)),
        FlsFree => signature!(Stdcall, Generic, 1; Dword(dw_fls_index)),
        FlushProcessWriteBuffers => signature!(Stdcall, Void, 0; ),
        FormatApplicationUserModelId => signature!(Stdcall, Win32Status, 4; WideString(package_family_name), WideString(package_relative_application_id), Pointer(application_user_model_id_length), Pointer(application_user_model_id)),
        FreeLibraryAndExitThread => signature!(Stdcall, Void, 2; Pointer(module), Dword(exit_code)),
        FreeLibraryWhenCallbackReturns => signature!(Stdcall, Void, 2; Pointer(pci), Pointer(mod)),
        GetApplicationUserModelId => signature!(Stdcall, Win32Status, 3; Pointer(h_process), Pointer(application_user_model_id_length), Pointer(application_user_model_id)),
        GetCurrentApplicationUserModelId => signature!(Stdcall, Win32Status, 2; Pointer(application_user_model_id_length), Pointer(application_user_model_id)),
        GetCurrentPackageFamilyName => signature!(Stdcall, Win32Status, 2; Pointer(package_family_name_length), Pointer(package_family_name)),
        GetProcessTimes => signature!(Stdcall, Win32Bool, 5; Pointer(process), Pointer(creation_time), Pointer(exit_time), Pointer(kernel_time), Pointer(user_time)),
        GetCurrentPackageFullName => signature!(Stdcall, Win32Status, 2; Pointer(package_full_name_length), Pointer(package_full_name)),
        GetCurrentPackageId => signature!(Stdcall, Win32Status, 2; Pointer(buffer_length), Pointer(buffer)),
        GetCurrentPackageInfo => signature!(Stdcall, Win32Status, 4; Dword(flags), Pointer(buffer_length), Pointer(buffer), Pointer(count)),
        GetCurrentPackagePath => signature!(Stdcall, Win32Status, 2; Pointer(path_length), Pointer(path)),
        GetCurrentProcessorNumberEx => signature!(Stdcall, Void, 1; Pointer(proc_number)),
        GetCurrentThreadStackLimits => signature!(Stdcall, Void, 2; Pointer(low_limit), Pointer(high_limit)),
        GetIoRingInfo => signature!(Stdcall, Hresult, 2; Pointer(io_ring), Pointer(info)),
        EnumCalendarInfoA | EnumCalendarInfoW => signature!(Stdcall, Win32Bool, 4; Pointer(callback), Dword(locale), Dword(calendar), Dword(kind)),
        IsValidLocale => signature!(Stdcall, Win32Bool, 2; Dword(locale), Dword(flags)),
        GetLocaleInfoA | GetLocaleInfoW => signature!(Stdcall, Generic, 4; Dword(locale), Dword(lc_type), Pointer(lp_lc_data), Dword(cch_data)),
        GetLocaleInfoEx => signature!(Stdcall, Generic, 4; WideString(lp_locale_name), Dword(lc_type), Pointer(lp_lc_data), Dword(cch_data)),
        GetLogicalProcessorInformation => signature!(Stdcall, Win32Bool, 2; Pointer(buffer), Pointer(returned_length)),
        GetLogicalProcessorInformationEx => signature!(Stdcall, Generic, 3; Dword(relationship_type), Pointer(buffer), Pointer(returned_length)),
        GetMachineTypeAttributes => signature!(Stdcall, Hresult, 2; Word(machine), Pointer(machine_type_attributes)),
        GetNumaHighestNodeNumber => signature!(Stdcall, Generic, 1; Pointer(highest_node_number)),
        GetNumaNodeProcessorMask2 => signature!(Stdcall, Generic, 4; Word(node_number), Pointer(processor_masks), Word(processor_mask_count), Pointer(required_mask_count)),
        GetPackageApplicationIds => signature!(Stdcall, Win32Status, 4; Pointer(package_info_reference), Pointer(buffer_length), Pointer(buffer), Pointer(count)),
        GetPackageFamilyName => signature!(Stdcall, Win32Status, 3; Pointer(h_process), Pointer(package_family_name_length), Pointer(package_family_name)),
        GetPackageFullName => signature!(Stdcall, Win32Status, 3; Pointer(h_process), Pointer(package_full_name_length), Pointer(package_full_name)),
        GetPackageId => signature!(Stdcall, Win32Status, 3; Pointer(h_process), Pointer(buffer_length), Pointer(buffer)),
        GetPackageInfo => signature!(Stdcall, Win32Status, 5; Pointer(package_info_reference), Dword(flags), Pointer(buffer_length), Pointer(buffer), Pointer(count)),
        GetPackagePath => signature!(Stdcall, Win32Status, 4; Pointer(package_id), Dword(reserved), Pointer(path_length), Pointer(path)),
        GetPackagePathByFullName | GetStagedPackagePathByFullName => signature!(Stdcall, Win32Status, 3; WideString(package_full_name), Pointer(path_length), Pointer(path)),
        GetPackagesByPackageFamily => signature!(Stdcall, Win32Status, 5; WideString(package_family_name), Pointer(count), Pointer(package_full_names), Pointer(buffer_length), Pointer(buffer)),
        GetProcessDefaultCpuSetMasks => signature!(Stdcall, Generic, 4; Pointer(process), Pointer(cpu_set_masks), Word(cpu_set_mask_count), Pointer(required_mask_count)),
        GetProcessDefaultCpuSets => signature!(Stdcall, Generic, 4; Pointer(process), Pointer(cpu_set_ids), Dword(cpu_set_id_count), Pointer(required_id_count)),
        GetProcessMitigationPolicy => signature!(Stdcall, Generic, 4; Pointer(h_process), Dword(mitigation_policy), Pointer(lp_buffer), Pointer(dw_length)),
        GetProcessorSystemCycleTime => signature!(Stdcall, Generic, 3; Word(group), Pointer(buffer), Pointer(returned_length)),
        GetStringTypeW => signature!(Stdcall, Generic, 4; Dword(dw_info_type), Pointer(lp_src_str), Dword(cch_src), Pointer(lp_char_type)),
        GetStringTypeA | GetStringTypeExA | GetStringTypeExW => signature!(Stdcall, Generic, 5; Dword(locale), Dword(dw_info_type), Pointer(lp_src_str), Dword(cch_src), Pointer(lp_char_type)),
        GetSystemCpuSetInformation => signature!(Stdcall, Generic, 5; Pointer(information), Dword(buffer_length), Pointer(returned_length), Pointer(process), Dword(flags)),
        GetSystemFirmwareTable => signature!(Stdcall, Generic, 4; Dword(firmware_table_provider_signature), Dword(firmware_table_id), Pointer(p_firmware_table_buffer), Dword(buffer_size)),
        GetThreadDescription => signature!(Stdcall, Hresult, 2; Pointer(h_thread), Pointer(ppsz_thread_description)),
        GetThreadSelectedCpuSetMasks => signature!(Stdcall, Generic, 4; Pointer(thread), Pointer(cpu_set_masks), Word(cpu_set_mask_count), Pointer(required_mask_count)),
        GetThreadSelectedCpuSets => signature!(Stdcall, Generic, 4; Pointer(thread), Pointer(cpu_set_ids), Dword(cpu_set_id_count), Pointer(required_id_count)),
        GetTimeZoneInformationForYear => signature!(Stdcall, Generic, 3; Word(w_year), Pointer(pdtzi), Pointer(ptzi)),
        InitOnceBeginInitialize => signature!(Stdcall, Generic, 4; Pointer(lp_init_once), Dword(dw_flags), Pointer(f_pending), Pointer(lp_context)),
        InitOnceComplete => signature!(Stdcall, Generic, 3; Pointer(lp_init_once), Dword(dw_flags), Pointer(lp_context)),
        InitOnceExecuteOnce => signature!(Stdcall, Generic, 4; Pointer(init_once), Pointer(init_fn), Pointer(parameter), Pointer(context)),
        InitializeEnclave => signature!(Stdcall, Generic, 5; Pointer(h_process), Pointer(lp_address), Pointer(lp_enclave_information), Dword(dw_info_length), Pointer(lp_enclave_error)),
        InitializeProcThreadAttributeList => signature!(Stdcall, Generic, 4; Pointer(lp_attribute_list), Dword(dw_attribute_count), Dword(dw_flags), Pointer(lp_size)),
        InitializeSListHead => signature!(Stdcall, Void, 1; Pointer(list_head)),
        InstallELAMCertificateInfo => signature!(Stdcall, Generic, 1; Pointer(elam_file)),
        IsEnclaveTypeSupported => signature!(Stdcall, Generic, 1; Dword(fl_enclave_type)),
        IsIoRingOpSupported => signature!(Stdcall, Generic, 2; Pointer(io_ring), Dword(op)),
        IsUserCetAvailableInEnvironment => signature!(Stdcall, Generic, 1; Dword(user_cet_environment)),
        IsWow64GuestMachineSupported => signature!(Stdcall, Hresult, 2; Word(wow_guest_machine), Pointer(machine_is_supported)),
        IsWow64Process2 => signature!(Stdcall, Generic, 3; Pointer(h_process), Pointer(p_process_machine), Pointer(p_native_machine)),
        LCMapStringA | LCMapStringW => signature!(Stdcall, Generic, 6; Dword(locale), Dword(dw_map_flags), Pointer(lp_src_str), Dword(cch_src), Pointer(lp_dest_str), Dword(cch_dest)),
        LoadEnclaveData => signature!(Stdcall, Generic, 9; Pointer(h_process), Pointer(lp_address), Pointer(lp_buffer), Pointer(n_size), Dword(fl_protect), Pointer(lp_page_information), Dword(dw_info_length), Pointer(lp_number_of_bytes_written), Pointer(lp_enclave_error)),
        LocalFileTimeToLocalSystemTime => signature!(Stdcall, Generic, 3; Pointer(time_zone_information), Pointer(local_file_time), Pointer(local_system_time)),
        LocalReAlloc => signature!(Stdcall, Generic, 3; Pointer(h_mem), Pointer(u_bytes), Dword(u_flags)),
        LocalSystemTimeToLocalFileTime => signature!(Stdcall, Generic, 3; Pointer(time_zone_information), Pointer(local_system_time), Pointer(local_file_time)),
        MapViewOfFileEx => signature!(Stdcall, Generic, 6; Pointer(h_file_mapping_object), Dword(dw_desired_access), Dword(dw_file_offset_high), Dword(dw_file_offset_low), Pointer(dw_number_of_bytes_to_map), Pointer(lp_base_address)),
        OfferVirtualMemory => signature!(Stdcall, Generic, 3; Pointer(virtual_address), Pointer(size), Dword(priority)),
        OpenPackageInfoByFullName => signature!(Stdcall, Win32Status, 3; WideString(package_full_name), Dword(reserved), Pointer(package_info_reference)),
        PackageFamilyNameFromFullName => signature!(Stdcall, Win32Status, 3; WideString(package_full_name), Pointer(package_family_name_length), Pointer(package_family_name)),
        PackageFamilyNameFromId => signature!(Stdcall, Win32Status, 3; Pointer(package_id), Pointer(package_family_name_length), Pointer(package_family_name)),
        PackageFullNameFromId => signature!(Stdcall, Win32Status, 3; Pointer(package_id), Pointer(package_full_name_length), Pointer(package_full_name)),
        PackageIdFromFullName => signature!(Stdcall, Win32Status, 4; WideString(package_full_name), Dword(flags), Pointer(buffer_length), Pointer(buffer)),
        PackageNameAndPublisherIdFromFamilyName => signature!(Stdcall, Win32Status, 5; WideString(package_family_name), Pointer(package_name_length), Pointer(package_name), Pointer(package_publisher_id_length), Pointer(package_publisher_id)),
        ParseApplicationUserModelId => signature!(Stdcall, Win32Status, 5; WideString(application_user_model_id), Pointer(package_family_name_length), Pointer(package_family_name), Pointer(package_relative_application_id_length), Pointer(package_relative_application_id)),
        PopIoRingCompletion => signature!(Stdcall, Hresult, 2; Pointer(io_ring), Pointer(cqe)),
        PrefetchVirtualMemory => signature!(Stdcall, Generic, 4; Pointer(h_process), Pointer(number_of_entries), Pointer(virtual_addresses), Dword(flags)),
        QueryDepthSList => signature!(Stdcall, Generic, 1; Pointer(list_head)),
        QueryIoRingCapabilities => signature!(Stdcall, Hresult, 1; Pointer(capabilities)),
        QueryProtectedPolicy => signature!(Stdcall, Generic, 2; Pointer(policy_guid), Pointer(policy_value)),
        QueueUserAPC2 => signature!(Stdcall, Generic, 4; Pointer(apc_routine), Pointer(thread), Pointer(data), Dword(flags)),
        RaiseFailFastException => signature!(Stdcall, Void, 3; Pointer(p_exception_record), Pointer(p_context_record), Dword(dw_flags)),
        RemoveDllDirectory => signature!(Stdcall, Generic, 1; Pointer(cookie)),
        RemoveVectoredContinueHandler => signature!(Stdcall, Generic, 1; Pointer(handle)),
        RtlCaptureStackBackTrace => signature!(Stdcall, Generic, 4; Dword(frames_to_skip), Dword(frames_to_capture), Pointer(back_trace), Pointer(back_trace_hash)),
        RtlLookupFunctionEntry => signature!(Stdcall, Generic, 3; Pointer(control_pc), Pointer(image_base), Pointer(history_table)),
        DisableThreadLibraryCalls => signature!(Stdcall, Generic, 1; Pointer(module)),
        RtlPcToFileHeader => signature!(Stdcall, Generic, 2; Pointer(pc), Pointer(base_of_image)),
        RtlVirtualUnwind => signature!(Stdcall, Generic, 8; Dword(handler_type), Pointer(image_base), Pointer(control_pc), Pointer(function_entry), Pointer(context_record), Pointer(handler_data), Pointer(establisher_frame), Pointer(context_pointers)),
        SetDllDirectoryA => signature!(Stdcall, Win32Bool, 1; AnsiString(path)),
        SetDllDirectoryW => signature!(Stdcall, Win32Bool, 1; WideString(path)),
        GetDllDirectoryA => signature!(Stdcall, Generic, 2; Dword(capacity), Pointer(buffer)),
        GetDllDirectoryW => signature!(Stdcall, Generic, 2; Dword(capacity), Pointer(buffer)),
        GetProcessVersion => signature!(Stdcall, Generic, 1; Dword(process_id)),
        SetDefaultDllDirectories => signature!(Stdcall, Win32Bool, 1; Dword(directory_flags)),
        SetLocaleInfoW => signature!(Stdcall, Generic, 3; Dword(locale), Dword(lc_type), WideString(lp_lc_data)),
        SetProcessDefaultCpuSetMasks => signature!(Stdcall, Generic, 3; Pointer(process), Pointer(cpu_set_masks), Word(cpu_set_mask_count)),
        SetProcessDefaultCpuSets => signature!(Stdcall, Generic, 3; Pointer(process), Pointer(cpu_set_ids), Dword(cpu_set_id_count)),
        SetProcessDynamicEHContinuationTargets => signature!(Stdcall, Generic, 3; Pointer(process), Word(number_of_targets), Pointer(targets)),
        SetProcessDynamicEnforcedCetCompatibleRanges => signature!(Stdcall, Generic, 3; Pointer(process), Word(number_of_ranges), Pointer(ranges)),
        SetProcessMitigationPolicy => signature!(Stdcall, Generic, 3; Dword(mitigation_policy), Pointer(lp_buffer), Pointer(dw_length)),
        SetProtectedPolicy => signature!(Stdcall, Generic, 3; Pointer(policy_guid), Pointer(policy_value), Pointer(old_policy_value)),
        AllocConsole | FreeConsole => signature!(Stdcall, Win32Bool, 0),
        AttachConsole => signature!(Stdcall, Win32Bool, 1; Dword(process_id)),
        IsThreadAFiber => signature!(Stdcall, Generic, 0),
        VerifyVersionInfoA | VerifyVersionInfoW => signature!(Stdcall, Win32Bool, 3, words = 4; Pointer(version), Dword(type_mask), Qword(conditions)),
        GetConsoleWindow => signature!(Stdcall, Handle, 0),
        GetConsoleProcessList => signature!(Stdcall, Generic, 2; Pointer(process_list), Dword(capacity)),
        GetProcessPriorityBoost => signature!(Stdcall, Win32Bool, 2; Pointer(process), Pointer(disabled)),
        SetProcessPriorityBoost => signature!(Stdcall, Win32Bool, 2; Pointer(process), Dword(disable)),
        GenerateConsoleCtrlEvent => signature!(Stdcall, Win32Bool, 2; Dword(event), Dword(group)),
        SetConsoleCtrlHandler => signature!(Stdcall, Win32Bool, 2; Pointer(handler), Dword(add)),
        SetConsoleCP | SetConsoleOutputCP => signature!(Stdcall, Win32Bool, 1; Dword(code_page)),
        WerRegisterRuntimeExceptionModule | WerUnregisterRuntimeExceptionModule => signature!(Stdcall, Hresult, 2; WideString(callback_dll), Pointer(context)),
        WerGetFlags => signature!(Stdcall, Hresult, 2; Pointer(process), Pointer(flags)),
        WerSetFlags => signature!(Stdcall, Hresult, 1; Dword(flags)),
        SetThreadDescription => signature!(Stdcall, Hresult, 2; Pointer(h_thread), WideString(lp_thread_description)),
        SetThreadSelectedCpuSetMasks => signature!(Stdcall, Generic, 3; Pointer(thread), Pointer(cpu_set_masks), Word(cpu_set_mask_count)),
        SetThreadSelectedCpuSets => signature!(Stdcall, Generic, 3; Pointer(thread), Pointer(cpu_set_ids), Dword(cpu_set_id_count)),
        SetThreadExecutionState => signature!(Stdcall, Generic, 1; Dword(flags)),
        SetThreadStackGuarantee => signature!(Stdcall, Generic, 1; Pointer(stack_size_in_bytes)),
        SetThreadToken => signature!(Stdcall, Generic, 2; Pointer(thread), Pointer(token)),
        SetThreadpoolThreadMaximum => signature!(Stdcall, Void, 2; Pointer(ptpp), Dword(cthrd_most)),
        SubmitIoRing => signature!(Stdcall, Hresult, 4; Pointer(io_ring), Dword(wait_operations), Dword(milliseconds), Pointer(submitted_entries)),
        SystemTimeToTzSpecificLocalTimeEx => signature!(Stdcall, Generic, 3; Pointer(lp_time_zone_information), Pointer(lp_universal_time), Pointer(lp_local_time)),
        TzSpecificLocalTimeToSystemTimeEx => signature!(Stdcall, Generic, 3; Pointer(lp_time_zone_information), Pointer(lp_local_time), Pointer(lp_universal_time)),
        UnmapViewOfFileEx => signature!(Stdcall, Generic, 2),
        UpdateProcThreadAttribute => signature!(Stdcall, Generic, 7; Pointer(lp_attribute_list), Dword(dw_flags), Pointer(attribute), Pointer(lp_value), Pointer(cb_size), Pointer(lp_previous_value), Pointer(lp_return_size)),
        VirtualFreeEx => signature!(Stdcall, Generic, 4; Pointer(h_process), Pointer(lp_address), Pointer(dw_size), Dword(dw_free_type)),
        VirtualLock => signature!(Stdcall, Generic, 2; Pointer(lp_address), Pointer(dw_size)),
        WriteConsoleA => signature!(Stdcall, Generic, 5; Pointer(h_console_output), Pointer(lp_buffer), Dword(n_number_of_chars_to_write), Pointer(lp_number_of_chars_written), Pointer(lp_reserved)),
    } frames {
        AreFileApiIsAnsi | AreFileApisANSI | GetACP | GetActiveProcessorGroupCount
        | GetCommandLineA | GetCommandLineW | GetCurrentProcess | GetCurrentProcessId
        | GetCurrentThread | GetCurrentThreadId | GetEnabledXStateFeatures
        | GetEnvironmentStrings | GetEnvironmentStringsA | GetEnvironmentStringsW | GetErrorMode
        | GetLastError | GetLogicalDrives | GetMaximumProcessorGroupCount | GetOEMCP
        | GetProcessHeap | GetSystemDEPPolicy | GetSystemDefaultLCID | GetSystemDefaultLangID
        | GetSystemDefaultUILanguage | GetThreadEnabledXStateFeatures | GetThreadErrorMode
        | GetThreadLocale | GetThreadUILanguage | GetTickCount | GetTickCount64
        | GetUserDefaultLCID | IsDebuggerPresent | SetFileApisToANSI | SetFileApisToOEM
        | TlsAlloc | timeGetTime => Layout::stdcall(0),
        AddAtomA | AddAtomW | CancelWaitableTimer | CharLowerA | CharLowerW | CharUpperA
        | CharUpperW | CloseHandle | DecodePointer | DeleteAtom | DeleteCriticalSection
        | DeleteFileA | DeleteFileFromAppW | DeleteFileW | DisconnectNamedPipe | EncodePointer
        | EnterCriticalSection | ExitProcess | ExitThread | FatalExit | FindAtomA | FindAtomW
        | FindClose | FlsGetValue2 | FlushFileBuffers | FreeEnvironmentStringsA
        | FreeEnvironmentStringsW | FreeLibrary | FreeResource | GetActiveProcessorCount
        | GetDriveTypeA | GetDriveTypeW | GetFileAttributesA | GetFileAttributesW | GetFileType
        | GetLocalTime | GetMaximumProcessorCount | GetModuleHandleA | GetModuleHandleW
        | CreateMemoryResourceNotification
        | GetPhysicallyInstalledSystemMemory | GetPriorityClass | GetProcessId
        | GetProcessIdOfThread | GetStartupInfoA | GetStartupInfoW | GetStdHandle | GetSystemTime
        | GetSystemTimeAsFileTime | GetSystemTimePreciseAsFileTime | GetThreadId
        | GetThreadPriority | GetTimeZoneInformation | GetVersionExA | GetVersionExW
        | GlobalAddAtomA | GlobalAddAtomW | GlobalDeleteAtom | GlobalFindAtomA | GlobalFindAtomW
        | GlobalFlags | GlobalFree | GlobalHandle | GlobalLock | GlobalMemoryStatusEx
        | GlobalSize | GlobalUnlock | GlobalUnWire | GlobalWire | HeapDestroy | InitializeCriticalSection
        | InterlockedDecrement | InterlockedIncrement | IsBadCodePtr | IsDBCSLeadByte
        | IsProcessorFeaturePresent | IsValidCodePage | IsValidLocaleName | LeaveCriticalSection
        | LoadLibraryA | LoadLibraryW | LocalFree | LocalHandle | LocalLock | LocalSize
        | LocalUnlock | LockResource | NeedCurrentDirectoryForExePathA
        | NeedCurrentDirectoryForExePathW | PathFileExistsA | PathFileExistsW
        | QueryInterruptTime | QueryInterruptTimePrecise | QueryPerformanceCounter
        | QueryPerformanceFrequency | QueryUnbiasedInterruptTime
        | QueryUnbiasedInterruptTimePrecise | ReleaseMutex | RemoveDirectoryA
        | RemoveDirectoryFromAppW | RemoveDirectoryW | RemoveVectoredExceptionHandler
        | ResetEvent | RestoreLastError | ResumeThread | RtlDestroyHeap | RtlExitUserProcess
        | SetCurrentDirectoryA | SetCurrentDirectoryW | SetEndOfFile | SetEnvironmentStringsW
        | SetErrorMode | SetEvent | SetLastError | SetProcessDEPPolicy | SetThreadUILanguage
        | SetUnhandledExceptionFilter | SuspendThread | TlsFree | TlsGetValue | TlsGetValue2
        | TryEnterCriticalSection | UnmapViewOfFile | WakeByAddressAll | WakeByAddressSingle
        | _lclose | lstrlen | lstrlenA | lstrlenW => Layout::stdcall(1),
        AddVectoredExceptionHandler | CharLowerBuffA | CharLowerBuffW | CharUpperBuffA
        | CharUpperBuffW | CompareFileTime | ConnectNamedPipe | CreateDirectoryA
        | CreateDirectoryFromAppW | CreateDirectoryW | CreateToolhelp32Snapshot
        | FileTimeToLocalFileTime | FileTimeToSystemTime | FindFirstFileA | FindFirstFileW
        | FindNextFileA | FindNextFileW | GetBinaryType | GetBinaryTypeA | GetBinaryTypeW
        | GetCPInfo | GetCompressedFileSizeA | GetCompressedFileSizeW | GetComputerNameA
        | GetComputerNameW | GetConsoleCursorInfo | GetConsoleMode | GetCurrentDirectoryA
        | GetCurrentDirectoryW | GetExitCodeProcess | GetExitCodeProcessImplementation
        | GetExitCodeThread | GetFileInformationByHandle | GetFileSize | GetFileSizeEx
        | GetLogicalDriveStringsA | GetLogicalDriveStringsW | GetNumberOfConsoleInputEvents
        | GetProcAddress | GetProcessHeaps | GetSystemDefaultLocaleName | GetSystemDirectoryA
        | GetSystemDirectoryW | GetSystemWindowsDirectoryA | GetSystemWindowsDirectoryW
        | GetSystemWow64DirectoryA | GetSystemWow64DirectoryW | GetTempPath2A | GetTempPath2W
        | GetTempPathA | GetTempPathW | GetThreadContext | GetUserDefaultLocaleName
        | GetWindowsDirectoryA | GetWindowsDirectoryW | GlobalAddAtomExA | GlobalAddAtomExW
        | GlobalAlloc | InterlockedExchange | InterlockedExchangeAdd | IsBadHugeReadPtr
        | IsBadHugeWritePtr | IsBadReadPtr | IsBadStringPtrA | IsBadStringPtrW | IsBadWritePtr
        | IsDBCSLeadByteEx | IsWow64Process | LoadResource | LocalAlloc | LocalFileTimeToFileTime
        | LocaleNameToLCID | Module32First | Module32FirstW | Module32Next | Module32NextW
        | MoveFileA | MoveFileFromAppW | MoveFileW | Process32First | Process32FirstW
        | Process32Next | Process32NextW | QueryMemoryResourceNotification | SetConsoleCursorInfo | SetConsoleMode
        | SetEnvironmentVariableA | SetEnvironmentVariableW | SetFileAttributesA
        | SetFileAttributesFromAppW | SetFileAttributesW | SetMailslotInfo | SetPriorityClass
        | SetThreadContext | SetThreadErrorMode | SetThreadPriority | SizeofResource | StrCSpnA
        | StrCSpnIA | StrCSpnIW | StrCSpnW | StrChrA | StrChrIA | StrChrIW | StrChrW | StrPBrkA
        | StrPBrkW | StrSpnA | StrSpnW | StrStrA | StrStrIA | StrStrIW | StrStrW | StrTrimA
        | StrTrimW | SystemTimeToFileTime | Thread32First | Thread32Next | TlsSetValue
        | WaitForSingleObject | _lcreat | _lopen | lstrcat | lstrcatA | lstrcatW | lstrcmp
        | lstrcmpA | lstrcmpW | lstrcmpi | lstrcmpiA | lstrcmpiW | lstrcpy | lstrcpyA | lstrcpyW
        | timeGetDevCaps => Layout::stdcall(2),
        CopyFileA | CopyFileFromAppW | CopyFileW | CreateMutexA | CreateMutexW
        | CreateWaitableTimerA | CreateWaitableTimerW | DosDateTimeToFileTime | EtwEventEnabled
        | EventEnabled | ExpandEnvironmentStringsA | ExpandEnvironmentStringsW
        | FileTimeToDosDateTime | FindResourceA | FindResourceW | FlushInstructionCache
        | GetAtomNameA | GetAtomNameW | GetComputerNameExA | GetComputerNameExW
        | GetEnvironmentVariableA | GetEnvironmentVariableW | GetFileAttributesExA
        | GetFileAttributesExFromAppW | GetFileAttributesExW | GetLongPathNameA
        | GetLongPathNameW | LocateXStateFeature | GetModuleFileNameA | GetModuleFileNameW | GetModuleHandleExA
        | GetModuleHandleExW | GetProcessAffinityMask | GetProcessGroupAffinity | GetProcessDEPPolicy
        | GetProcessWorkingSetSize | GetProfileIntA | GetProfileIntW | GetShortPathNameA
        | GetShortPathNameW | GetSystemWow64Directory2A | GetSystemWow64Directory2W
        | GetVolumePathNameA | GetVolumePathNameW | GlobalGetAtomNameA | GlobalGetAtomNameW
        | GlobalReAlloc | HeapAlloc | HeapCreate | HeapFree | HeapSize
        | InitializeCriticalSectionEx | InterlockedCompareExchange | MoveFileExA | MoveFileExW
        | MulDiv | OpenEventA | OpenEventW | OpenFileMappingA | OpenFileMappingFromApp
        | OpenFileMappingW | OpenMutexA | OpenMutexW | OpenProcess | OpenProcessToken
        | OpenSemaphoreA | OpenSemaphoreW | OpenThread | OpenWaitableTimerA | OpenWaitableTimerW
        | QueryDosDeviceA | QueryDosDeviceW | QueueUserAPC | RegOpenKeyA | RegOpenKeyW
        | ReleaseSemaphore | RtlAllocateHeap | RtlFreeHeap | RtlSizeHeap | StrCmpNA | StrCmpNIA
        | StrCmpNIW | StrCmpNW | StrRChrA | StrRChrIA | StrRChrIW | StrRChrW | StrRStrIA
        | StrRStrIW | StringCbCopyW | StringCchCatW | StringCchCopyW | StringCchLengthW
        | UnmapViewOfFile2 | VirtualFree | VirtualQuery | WaitForSingleObjectEx
        | WriteProfileStringA | WriteProfileStringW | _hread | _hwrite | _llseek | _lread
        | _lwrite | lstrcpyn | lstrcpynA | lstrcpynW => Layout::stdcall(3),
        CreateEventA | CreateEventExA | CreateEventExW | CreateEventW | CreateIoCompletionPort
        | CreateMailslotA | CreateMailslotW | CreateMutexExA | CreateMutexExW | CreatePipe
        | CreateSemaphoreA | CreateSemaphoreW | CreateWaitableTimerExA | CreateWaitableTimerExW
        | FindResourceExA | FindResourceExW | GetDiskFreeSpaceExA | GetDiskFreeSpaceExW
        | GetFileInformationByHandleEx | GetFileTime | GetFinalPathNameByHandleA
        | GetFinalPathNameByHandleW | GetFullPathNameA | GetFullPathNameW | GetPrivateProfileIntA
        | GetPrivateProfileIntW | GetSystemPreferredUILanguages | GetTempFileNameA
        | GetTempFileNameW | GetThreadPreferredUILanguages | GetUserPreferredUILanguages
        | HeapReAlloc | LCIDToLocaleName | LoadStringW | OpenThreadToken
        | PostQueuedCompletionStatus | QueryFullProcessImageNameA | QueryFullProcessImageNameW
        | RtlReAllocateHeap | SetFileInformationByHandle | SetFilePointer | SetFileTime
        | StringCchCopyNW | VerSetConditionMask | VirtualAlloc | VirtualAllocFromApp
        | VirtualProtect | VirtualProtectFromApp | VirtualQueryEx | WaitForMultipleObjects
        | WaitOnAddress | WritePrivateProfileStringA | WritePrivateProfileStringW => Layout::stdcall(4),
        CreateFile2 | CreateFile2FromAppW | GetDiskFreeSpaceA | GetDiskFreeSpaceW
        | GetMailslotInfo | GetProfileStringA | GetProfileStringW | GetQueuedCompletionStatus
        | HeapQueryInformation | InterlockedCompareExchange64 | MapViewOfFile
        | MapViewOfFileFromApp | ReadFile | ReadProcessMemory | SetFilePointerEx | VirtualAllocEx
        | VirtualProtectEx | WaitForMultipleObjectsEx | WriteFile | WriteProcessMemory => Layout::stdcall(5),
        CopyFileExA | CopyFileExW | CreateFileMappingA | CreateFileMappingFromApp
        | CreateFileMappingW | CreateSemaphoreExA | CreateSemaphoreExW | CreateThread
        | FindFirstFileExA | FindFirstFileExFromAppW | FindFirstFileExW | FindStringOrdinal
        | GetCalendarInfoA | GetCalendarInfoW | GetDateFormatA | GetDateFormatW
        | GetPrivateProfileStringA | GetPrivateProfileStringW | GetQueuedCompletionStatusEx
        | GetTimeFormatA | GetTimeFormatEx | GetTimeFormatW | PeekNamedPipe | SearchPathA
        | SearchPathW | SetWaitableTimer | VirtualAllocExNuma => Layout::stdcall(6),
        CreateFileA | CreateFileFromAppW | CreateFileW | FormatMessageA | FormatMessageW
        | GetDateFormatEx | SetWaitableTimerEx => Layout::stdcall(7),
        CreateNamedPipeA | CreateNamedPipeW | GetVolumeInformationA
        | GetVolumeInformationByHandleW | GetVolumeInformationW | WideCharToMultiByte => Layout::stdcall(8),
        LCMapStringEx => Layout::stdcall(9),
        FlsGetValue => KernelBase::FlsGetValue.layout(),
        FlsSetValue => KernelBase::FlsSetValue.layout(),
        GetConsoleCP => KernelBase::GetConsoleCP.layout(),
        GetConsoleOutputCP => KernelBase::GetConsoleOutputCP.layout(),
        GetNativeSystemInfo => KernelBase::GetNativeSystemInfo.layout(),
        GetSystemInfo => KernelBase::GetSystemInfo.layout(),
        GetUserDefaultLangID => KernelBase::GetUserDefaultLangID.layout(),
        GetUserDefaultUILanguage => KernelBase::GetUserDefaultUILanguage.layout(),
        GetVersion => KernelBase::GetVersion.layout(),
        InitializeCriticalSectionAndSpinCount => KernelBase::InitializeCriticalSectionAndSpinCount.layout(),
        LoadStringA => KernelBase::LoadStringA.layout(),
        OutputDebugStringA => KernelBase::OutputDebugStringA.layout(),
        OutputDebugStringW => KernelBase::OutputDebugStringW.layout(),
        RaiseException => KernelBase::RaiseException.layout(),
        SetCriticalSectionSpinCount => KernelBase::SetCriticalSectionSpinCount.layout(),
        SetHandleCount => KernelBase::SetHandleCount.layout(),
        SetThreadLocale => KernelBase::SetThreadLocale.layout(),
        TzSpecificLocalTimeToSystemTime => KernelBase::TzSpecificLocalTimeToSystemTime.layout(),
        SystemTimeToTzSpecificLocalTime => KernelBase::SystemTimeToTzSpecificLocalTime.layout(),
        TerminateProcess => KernelBase::TerminateProcess.layout(),
        UnhandledExceptionFilter => KernelBase::UnhandledExceptionFilter.layout(),
        WriteConsoleW => KernelBase::WriteConsoleW.layout(),
    }
}
