pub const MODULE_NAME: &str = "version.dll"; // randomize this
pub const EXE_NAME: &str = "loader.exe"; // randomize this
pub const USER_NAME: &str = "bartolo"; // randomize this
pub const HOST_NAME: &str = "medusa"; // randomize this
pub const TEMP_PATH: &str = "C:\\Temp\\"; // randomize this
pub const CWD_PATH: &str = "C:\\cwd"; // randomize this
pub const WINDOWS_DIRECTORY: &str = "C:\\Windows"; // randomize this
pub const SYSTEM_DIRECTORY: &str = "C:\\Windows\\System32"; // randomize this

pub const RELATION_PROCESSOR_CORE: u32 = 0;
pub const RELATION_NUMA_NODE: u32 = 1;
pub const RELATION_PROCESSOR_PACKAGE: u32 = 3;
pub const RELATION_GROUP: u32 = 4;
pub const RELATION_ALL: u32 = 0xffff;

pub const VER_MINORVERSION: u32 = 0x01;
pub const VER_MAJORVERSION: u32 = 0x02;
pub const VER_BUILDNUMBER: u32 = 0x04;
pub const VER_PLATFORMID: u32 = 0x08;
pub const VER_SERVICEPACKMINOR: u32 = 0x10;
pub const VER_SERVICEPACKMAJOR: u32 = 0x20;
pub const VER_SUITENAME: u32 = 0x40;
pub const VER_PRODUCT_TYPE: u32 = 0x80;

pub const VER_EQUAL: u32 = 1;
pub const VER_GREATER: u32 = 2;
pub const VER_GREATER_EQUAL: u32 = 3;
pub const VER_LESS: u32 = 4;
pub const VER_LESS_EQUAL: u32 = 5;
pub const VER_AND: u32 = 6;
pub const VER_OR: u32 = 7;

pub const TRUE: u64 = 1;
pub const FALSE: u64 = 0;

pub const NUM_BYTES_TRACE: usize = 16;
pub const VERSION: u64 = 0x1db10106;

pub const IDOK: u64 = 1;
pub const IDCANCEL: u64 = 2;
pub const IDABORT: u64 = 3;
pub const IDRETRY: u64 = 4;
pub const IDIGNORE: u64 = 5;
pub const IDYES: u64 = 6;
pub const IDNO: u64 = 7;
pub const IDCLOSE: u64 = 8;
pub const IDTRYAGAIN: u64 = 10;
pub const IDCONTINUE: u64 = 11;

pub const MB_TYPEMASK: u32 = 0x0f;
pub const MB_OK: u32 = 0;
pub const MB_OKCANCEL: u32 = 1;
pub const MB_ABORTRETRYIGNORE: u32 = 2;
pub const MB_YESNOCANCEL: u32 = 3;
pub const MB_YESNO: u32 = 4;
pub const MB_RETRYCANCEL: u32 = 5;
pub const MB_CANCELTRYCONTINUE: u32 = 6;

pub const MB_DEFMASK: u32 = 0xf00;
pub const MB_DEFBUTTON3: u32 = 0x200;

pub const SYSTEM_BASIC_INFORMATION: u64 = 0;

pub const COINIT_APARTMENTTHREADED: u32 = 2;

pub const HORZRES: u32 = 8;
pub const SRCCOPY: u32 = 0x00cc_0020;

// processorFeaturePresent
pub const PF_ARM_64BIT_LOADSTORE_ATOMIC: u32 = 25;
pub const PF_ARM_DIVIDE_INSTRUCTION_AVAILABLE: u32 = 24;
pub const PF_ARM_EXTERNAL_CACHE_AVAILABLE: u32 = 26;
pub const PF_ARM_FMAC_INSTRUCTIONS_AVAILABLE: u32 = 27;
pub const PF_ARM_VFP_32_REGISTERS_AVAILABLE: u32 = 18;
pub const PF_3DNOW_INSTRUCTIONS_AVAILABLE: u32 = 7;
pub const PF_CHANNELS_ENABLED: u32 = 16;
pub const PF_COMPARE_EXCHANGE_DOUBLE: u32 = 2;
pub const PF_COMPARE_EXCHANGE128: u32 = 14;
pub const PF_COMPARE64_EXCHANGE128: u32 = 15;
pub const PF_FASTFAIL_AVAILABLE: u32 = 23;
pub const PF_FLOATING_POINT_EMULATED: u32 = 1;
pub const PF_FLOATING_POINT_PRECISION_ERRATA: u32 = 0;
pub const PF_MMX_INSTRUCTIONS_AVAILABLE: u32 = 3;
pub const PF_NX_ENABLED: u32 = 12;
pub const PF_PAE_ENABLED: u32 = 9;
pub const PF_RDTSC_INSTRUCTION_AVAILABLE: u32 = 8;
pub const PF_RDWRFSGSBASE_AVAILABLE: u32 = 22;
pub const PF_SECOND_LEVEL_ADDRESS_TRANSLATION: u32 = 20;
pub const PF_SSE3_INSTRUCTIONS_AVAILABLE: u32 = 13;
pub const PF_SSSE3_INSTRUCTIONS_AVAILABLE: u32 = 36;
pub const PF_SSE4_1_INSTRUCTIONS_AVAILABLE: u32 = 37;
pub const PF_SSE4_2_INSTRUCTIONS_AVAILABLE: u32 = 38;
pub const PF_AVX_INSTRUCTIONS_AVAILABLE: u32 = 39;
pub const PF_AVX2_INSTRUCTIONS_AVAILABLE: u32 = 40;
pub const PF_AVX512F_INSTRUCTIONS_AVAILABLE: u32 = 41;
pub const PF_VIRT_FIRMWARE_ENABLED: u32 = 21;
pub const PF_XMMI_INSTRUCTIONS_AVAILABLE: u32 = 6;
pub const PF_XMMI64_INSTRUCTIONS_AVAILABLE: u32 = 10;
pub const PF_XSAVE_ENABLED: u32 = 17;
pub const PF_ARM_V8_INSTRUCTIONS_AVAILABLE: u32 = 29;
pub const PF_ARM_V8_CRYPTO_INSTRUCTIONS_AVAILABLE: u32 = 30;
pub const PF_ARM_V8_CRC32_INSTRUCTIONS_AVAILABLE: u32 = 31;
pub const PF_ARM_V81_ATOMIC_INSTRUCTIONS_AVAILABLE: u32 = 34;

// FormatMessage flags.
pub const FORMAT_MESSAGE_MAX_WIDTH_MASK: u32 = 0x00ff;
pub const FORMAT_MESSAGE_ALLOCATE_BUFFER: u32 = 0x0100;
pub const FORMAT_MESSAGE_IGNORE_INSERTS: u32 = 0x0200;
pub const FORMAT_MESSAGE_FROM_STRING: u32 = 0x0400;
pub const FORMAT_MESSAGE_FROM_HMODULE: u32 = 0x0800;
pub const FORMAT_MESSAGE_FROM_SYSTEM: u32 = 0x1000;
pub const FORMAT_MESSAGE_ARGUMENT_ARRAY: u32 = 0x2000;

// Keyboard translation modes and supported control keys.
pub const MAPVK_VK_TO_VSC: u32 = 0x00;
pub const MAPVK_VSC_TO_VK: u32 = 0x01;
pub const MAPVK_VK_TO_CHAR: u32 = 0x02;
pub const MAPVK_VSC_TO_VK_EX: u32 = 0x03;
pub const MAPVK_VK_TO_VSC_EX: u32 = 0x04;

pub const VK_BACK: u32 = 0x08;
pub const VK_TAB: u32 = 0x09;
pub const VK_RETURN: u32 = 0x0d;
pub const VK_ESCAPE: u32 = 0x1b;
pub const VK_SPACE: u32 = 0x20;

pub const TIME_ZONE_ID_UNKNOWN: u32 = 0;
pub const TIME_ZONE_ID_STANDARD: u32 = 1;
pub const TIME_ZONE_ID_DAYLIGHT: u32 = 2;
pub const TIME_ZONE_ID_INVALID: u32 = 0xffff_ffff;

pub const MANAGE_HOT_PATCH_QUERY_SINGLE_PATCH: u32 = 8;
pub const MANAGE_HOT_PATCH_CHECK_ENABLED: u32 = 9;
pub const MANAGE_HOT_PATCH_QUERY_VERSION: u32 = 1;

pub const INIT_ONCE_CHECK_ONLY: u32 = 1;
pub const INIT_ONCE_ASYNC: u32 = 2;
pub const INIT_ONCE_INIT_FAILED: u32 = 4;
pub const INIT_ONCE_CTX_RESERVED_BITS: u32 = 2;

pub const LOW_MEMORY_RESOURCE_NOTIFICATION: u32 = 0;
pub const HIGH_MEMORY_RESOURCE_NOTIFICATION: u32 = 1;

pub const CREATE_WAITABLE_TIMER_HIGH_RESOLUTION: u32 = 2;
pub const TIMER_MODIFY_STATE: u32 = 2;
pub const TIMER2_ATTRIBUTE_IR_TIMER: u32 = 0x2;
pub const TIMER2_ATTRIBUTE_HIGH_RESOLUTION: u32 = 0x4;
pub const TIMER2_ATTRIBUTE_NO_WAKE: u32 = 0x8;
pub const TIMER2_ATTRIBUTE_NOTIFICATION: u32 = 0x8000_0000;
pub const TIMER2_ATTRIBUTE_KNOWN_MASK: u32 = TIMER2_ATTRIBUTE_IR_TIMER
    | TIMER2_ATTRIBUTE_HIGH_RESOLUTION
    | TIMER2_ATTRIBUTE_NO_WAKE
    | TIMER2_ATTRIBUTE_NOTIFICATION;

pub const ETW_REGISTER_GUIDS: u32 = 15;
pub const ETW_ADD_NOTIFICATION_EVENT: u32 = 27;
pub const ETW_SET_PROVIDER_TRAITS: u32 = 30;
pub const ETW_NT_FLAGS_TRACE_EVENT_NOREG: u32 = 0x700;
pub const WNF_CMFC_FEATURE_CONFIGURATION_CHANGED: u64 = 0x0280_032e_a3bc_0875;
pub const FEATURE_CONFIGURATION_CHANGE_STAMP: u64 = 1;
pub const WIN11_ETW_WNF_STATE: u64 = 0x4191_1a28_a3bc_10b5;
pub const WIN11_ETW_WNF_EVENT_MASK: u32 = 0x11;

pub const COLOR_SCROLLBAR: u32 = 0;
pub const COLOR_BACKGROUND: u32 = 1;
pub const COLOR_ACTIVECAPTION: u32 = 2;
pub const COLOR_INACTIVECAPTION: u32 = 3;
pub const COLOR_MENU: u32 = 4;
pub const COLOR_WINDOW: u32 = 5;
pub const COLOR_WINDOWFRAME: u32 = 6;
pub const COLOR_MENUTEXT: u32 = 7;
pub const COLOR_WINDOWTEXT: u32 = 8;
pub const COLOR_CAPTIONTEXT: u32 = 9;
pub const COLOR_ACTIVEBORDER: u32 = 10;
pub const COLOR_INACTIVEBORDER: u32 = 11;
pub const COLOR_APPWORKSPACE: u32 = 12;
pub const COLOR_HIGHLIGHT: u32 = 13;
pub const COLOR_HIGHLIGHTTEXT: u32 = 14;
pub const COLOR_BTNFACE: u32 = 15;
pub const COLOR_BTNSHADOW: u32 = 16;
pub const COLOR_GRAYTEXT: u32 = 17;
pub const COLOR_BTNTEXT: u32 = 18;
pub const COLOR_INACTIVECAPTIONTEXT: u32 = 19;
pub const COLOR_BTNHIGHLIGHT: u32 = 20;
pub const COLOR_3DDKSHADOW: u32 = 21;
pub const COLOR_3DLIGHT: u32 = 22;
pub const COLOR_INFOTEXT: u32 = 23;
pub const COLOR_INFOBK: u32 = 24;
pub const COLOR_HOTLIGHT: u32 = 26;
pub const COLOR_GRADIENTACTIVECAPTION: u32 = 27;
pub const COLOR_GRADIENTINACTIVECAPTION: u32 = 28;
pub const COLOR_MENUHILIGHT: u32 = 29;
pub const COLOR_MENUBAR: u32 = 30;
