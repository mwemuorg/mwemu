use super::{
    CallingConvention, Contract, Layout, Parameter, ReturnType, Signature, Thiscall, WinApi,
};

contracts! {
    Msvcrt prototypes {
        qsort => signature!(Cdecl, Void, 4; Pointer(base), Pointer(count), Pointer(width), Pointer(compare)),
        _strtoi64 | _strtoui64 => signature!(Cdecl, Generic, 3; AnsiString(text), Pointer(end), Dword(base)),
        _wcstoi64 | _wcstoui64 => signature!(Cdecl, Generic, 3; WideString(text), Pointer(end), Dword(base)),
        _lock | _unlock => signature!(Cdecl, Void, 1; Dword(lock_number)),
        set_unexpected => signature!(Cdecl, Generic, 1; Pointer(handler)),
        set_terminate => signature!(Cdecl, Generic, 1; Pointer(handler)),
        _set_new_mode => signature!(Cdecl, Generic, 1; Dword(mode)),
        SetNewHandler32 | SetNewHandler64 | _set_new_handler => signature!(Cdecl, Generic, 1; Pointer(handler)),
        __setusermatherr => signature!(Cdecl, Void, 1; Pointer(handler)),
        _set_se_translator => signature!(Cdecl, Generic, 1; Pointer(translator)),
        _set_thread_local_invalid_parameter_handler => signature!(Cdecl, Generic, 1; Pointer(handler)),
        _set_invalid_parameter_handler => signature!(Cdecl, Generic, 1; Pointer(handler)),
        _set_fmode => signature!(Cdecl, Generic, 1; Dword(mode)),
        _set_error_mode => signature!(Cdecl, Generic, 1; Dword(mode)),
        __set_app_type => signature!(Cdecl, Void, 1; Dword(app_type)),
        _set_app_type => signature!(Cdecl, Void, 1; Dword(app_type)),
        __CppXcptFilter => signature!(Cdecl, Generic, 2; Dword(exception_code), Pointer(exception_pointers)),
        _XcptFilter => signature!(Cdecl, Generic, 2; Dword(exception_code), Pointer(exception_pointers)),
        _except_handler4_common => signature!(Cdecl, Generic, 6; Pointer(cookie), Pointer(check_cookie), Pointer(exception_record), Pointer(frame), Pointer(context), Pointer(dispatcher)),
        _except_handler3 | _except_handler4 | __CxxFrameHandler | __CxxFrameHandler3
        | __CxxFrameHandler4 => signature!(Cdecl, Generic, 4; Pointer(exception_record), Pointer(frame), Pointer(context), Pointer(dispatcher)),
        _CxxThrowException => signature!(Cdecl, Void, 2; Pointer(exception_object), Pointer(throw_info)),
        signal => signature!(Cdecl, Generic, 2; Dword(signal), Pointer(handler)),
        sprintf => signature!(Cdecl, Generic, 2; Pointer(buffer), AnsiString(format)),
        swprintf => signature!(Cdecl, Generic, 2; Pointer(buffer), WideString(format)),
        snprintf | _snprintf | sprintf_s | _sprintf_p => signature!(Cdecl, Generic, 3; Pointer(buffer), Pointer(capacity), AnsiString(format)),
        _snprintf_s => signature!(Cdecl, Generic, 4; Pointer(buffer), Pointer(capacity), Pointer(max_count), AnsiString(format)),
        _makepath_s => signature!(Cdecl, Generic, 6; Pointer(path), Pointer(capacity), AnsiString(drive), AnsiString(directory), AnsiString(name), AnsiString(extension)),
        _wmakepath_s => signature!(Cdecl, Generic, 6; Pointer(path), Pointer(capacity), WideString(drive), WideString(directory), WideString(name), WideString(extension)),
        _splitpath_s => signature!(Cdecl, Generic, 9; AnsiString(path), Pointer(drive), Pointer(drive_size), Pointer(directory), Pointer(directory_size), Pointer(name), Pointer(name_size), Pointer(extension), Pointer(extension_size)),
        _wsplitpath_s => signature!(Cdecl, Generic, 9; WideString(path), Pointer(drive), Pointer(drive_size), Pointer(directory), Pointer(directory_size), Pointer(name), Pointer(name_size), Pointer(extension), Pointer(extension_size)),
        memcpy_s => signature!(Cdecl, Generic, 4; Pointer(destination), Pointer(capacity), Pointer(source), Pointer(count)),
        sscanf | sscanf_s => signature!(Cdecl, Generic, 2; AnsiString(input), AnsiString(format)),
        _sscanf_s_l => signature!(Cdecl, Generic, 3; AnsiString(input), AnsiString(format), Pointer(locale)),
        vsprintf => signature!(Cdecl, Generic, 3; Pointer(buffer), AnsiString(format), Pointer(arguments)),
        vsnprintf | _vsnprintf => signature!(Cdecl, Generic, 4; Pointer(buffer), Pointer(capacity), AnsiString(format), Pointer(arguments)),
        _sprintf_l => signature!(Cdecl, Generic, 3; Pointer(buffer), AnsiString(format), Pointer(locale)),
        vwprintf => signature!(Cdecl, Generic, 2; WideString(format), Pointer(arguments)),
        wprintf => signature!(Cdecl, Generic, 1; WideString(format)),
        __stdio_common_vsnprintf_s => signature!(Cdecl, Generic, 7, words = 8; Qword(options), Pointer(buffer), Pointer(capacity), Pointer(count), AnsiString(format), Pointer(locale), Pointer(arguments)),
        __stdio_common_vsnwprintf_s => signature!(Cdecl, Generic, 7, words = 8; Qword(options), Pointer(buffer), Pointer(capacity), Pointer(count), WideString(format), Pointer(locale), Pointer(arguments)),
        _register_thread_local_exe_atexit_callback => signature!(Cdecl, Void, 1; Pointer(callback)),
        __stdio_common_vswprintf => signature!(Cdecl, Generic, 6, words = 7; Qword(options), Pointer(buffer), Pointer(capacity), WideString(format), Pointer(locale), Pointer(arguments)),
        __stdio_common_vsprintf | __stdio_common_vsprintf_s => signature!(Cdecl, Generic, 6, words = 7; Qword(options), Pointer(buffer), Pointer(capacity), AnsiString(format), Pointer(locale), Pointer(arguments)),
        __stdio_common_vsscanf => signature!(Cdecl, Generic, 6, words = 7; Qword(options), Pointer(input), Pointer(input_length), AnsiString(format), Pointer(locale), Pointer(arguments)),
        setvbuf => signature!(Cdecl, Generic, 4; Pointer(stream), Pointer(buffer), Dword(mode), Pointer(size)),
        _setmode => signature!(Cdecl, Generic, 2; Dword(fd), Dword(mode)),
        _localtime64 | localtime => signature!(Cdecl, Generic, 1; Pointer(time)),
        wcsftime => signature!(Cdecl, Generic, 4; Pointer(buffer), Pointer(capacity), WideString(format), Pointer(time)),
        _wsystem => signature!(Cdecl, Generic, 1; WideString(command)),
    } frames {
        _EH_prolog => Layout::CRT,
        StrCmpCA => Layout::stdcall(2),
        OperatorDelete32 | OperatorDelete64 | OperatorNew32 | OperatorNew64 | _Exit
        | __acrt_iob_func | __dllonexit | __getmainargs | __iob_func | __p___argc | __p___argv
        | __p___wargv | __p__acmdln | __p__commode | __p__environ | __p__fmode | __p__wcmdln
        | __p__wenviron | __pxcptinfoptrs | __stdio_common_vfprintf | __wgetmainargs
        | _aligned_free | _aligned_malloc | _amsg_exit | _atof_l | _atoi64 | _beginthread
        | _beginthreadex | _c_exit | _cexit | _close | _configthreadlocale
        | _configure_narrow_argv | _configure_wide_argv | _controlfp | _controlfp_s | _crt_atexit | _endthread
        | _endthreadex | _errno | _execute_onexit_table | _exit | _fgetchar | _filelength
        | _filelengthi64 | _fileno | _fpreset | _fseeki64 | _fsopen | _ftelli64 | _ftol | _ftol2
        | _ftol2_sse | _get_errno | _get_initial_narrow_environment
        | _get_initial_wide_environment | _get_invalid_parameter_handler | _get_narrow_winmain_command_line
        | _get_osfhandle | _libm_sse2_exp_precise | _libm_sse2_log_precise | _libm_sse2_log10_precise
        | _get_thread_local_invalid_parameter_handler | _get_wide_winmain_command_line
        | _initialize_narrow_environment
        | _initialize_onexit_table | _initialize_wide_environment | _initterm | _initterm_e
        | _ismbblead | _itoa | _itow | _mbstowcs_l | _msize | _onexit | _open | _putch | _putenv | _putenv_s
        | _query_new_handler | _query_new_mode | _read | _register_onexit_function | _seh_filter_exe | _set_errno
        | _mbsdup | _strcmpi | _strdup | _stricmp | _strlwr | _strlwr_s | _strnicmp | _strupr | _strupr_s
        | _time32 | _time64 | _wcsdup | _wcsicmp | _wcslwr | _wcslwr_s | _wcsnicmp | _wcstombs_l
        | _wcsupr | _wcsupr_s | _wfopen | _wfopen_s | _wfreopen | _wfsopen | _wgetenv | _wopen
        | _wputenv | _wputenv_s | _wrename | _write | _wtof | _wtof_l | _wtoi | _wtoi64 | _wtol
        | abort | abs | atan | atan2 | atexit | atof | atoi | atol | calloc | ceil | ceilf | floorf | clearerr
        | clock | cos | exit | exp | fabs | fclose | feof | ferror | fflush | fgetc | fgets
        | floor | fmod | fopen | fopen_s | fprintf | fputc | fputs | fread | free | freopen
        | fseek | ftell | fwrite | getc | getchar | getenv | isalnum | isalpha | isdigit
        | islower | ispunct | isspace | isupper | isxdigit | labs | log | log10 | malloc
        | mbstowcs | memchr | memcmp | memcpy | memmove | memset | pow | printf | putc | putchar
        | puts | rand | realloc | rewind | sin | sqrt | srand | str | strcat | strcat_s | strchr
        | strcmp | strcpy | strcpy_s | strdup | strerror | strftime | strlen | strncat | strncmp
        | strncpy | strncpy_s | strrchr | strstr | strtok | strtok_s | strtol | strtoul | system
        | tan | time | tolower | toupper | towlower | towupper | vfprintf | vprintf | wcscat
        | wcscat_s | wcschr | wcscmp | wcscpy | wcscpy_s | wcslen | wcsncat | wcsncmp | wcsncpy
        | wcsncpy_s | wcsrchr | wcsstr | wcstol | wcstombs | wcstoul => Layout::CRT,
        DestroyTypeInfo => Layout::native(WinApi(Thiscall), 0),
        CopyException => Layout::native(WinApi(Thiscall), 1),
    }
}
