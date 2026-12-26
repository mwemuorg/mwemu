pub const TDCBF_OK_BUTTON: u32 = 0x0001;
pub const TDCBF_YES_BUTTON: u32 = 0x0002;
pub const TDCBF_NO_BUTTON: u32 = 0x0004;
pub const TDCBF_CANCEL_BUTTON: u32 = 0x0008;
pub const TDCBF_RETRY_BUTTON: u32 = 0x0010;
pub const TDCBF_CLOSE_BUTTON: u32 = 0x0020;

pub const ICC_LISTVIEW_CLASSES: u32 = 0x0001;
pub const ICC_TREEVIEW_CLASSES: u32 = 0x0002;
pub const ICC_BAR_CLASSES: u32 = 0x0004;
pub const ICC_TAB_CLASSES: u32 = 0x0008;
pub const ICC_UPDOWN_CLASS: u32 = 0x0010;
pub const ICC_PROGRESS_CLASS: u32 = 0x0020;
pub const ICC_HOTKEY_CLASS: u32 = 0x0040;
pub const ICC_ANIMATE_CLASS: u32 = 0x0080;
pub const ICC_WIN95_CLASSES: u32 = 0x00ff;
pub const ICC_DATE_CLASSES: u32 = 0x0100;
pub const ICC_USEREX_CLASSES: u32 = 0x0200;
pub const ICC_COOL_CLASSES: u32 = 0x0400;
pub const ICC_INTERNET_CLASSES: u32 = 0x0800;
pub const ICC_PAGESCROLLER_CLASS: u32 = 0x1000;
pub const ICC_NATIVEFNTCTL_CLASS: u32 = 0x2000;
pub const ICC_STANDARD_CLASSES: u32 = 0x4000;
pub const ICC_LINK_CLASS: u32 = 0x8000;

pub const STAP_ALLOW_NONCLIENT: u32 = 0x1;
pub const STAP_ALLOW_CONTROLS: u32 = 0x2;
pub const STAP_ALLOW_WEBCONTENT: u32 = 0x4;

pub const DESKTOP_WINDOW: u64 = 0x0001_0000;

pub const GW_HWNDFIRST: u32 = 0;
pub const GW_HWNDLAST: u32 = 1;
pub const GW_HWNDNEXT: u32 = 2;
pub const GW_HWNDPREV: u32 = 3;
pub const GW_OWNER: u32 = 4;
pub const GW_CHILD: u32 = 5;
pub const GW_ENABLEDPOPUP: u32 = 6;
pub const GA_PARENT: u32 = 1;
pub const GA_ROOT: u32 = 2;
pub const GA_ROOTOWNER: u32 = 3;

pub const HWND_TOP: u64 = 0;
pub const HWND_BOTTOM: u64 = 1;

pub const WS_POPUP: u32 = 0x8000_0000;
pub const WS_CHILD: u32 = 0x4000_0000;
pub const WS_MINIMIZE: u32 = 0x2000_0000;
pub const WS_VISIBLE: u32 = 0x1000_0000;
pub const WS_DISABLED: u32 = 0x0800_0000;
pub const WS_CLIPCHILDREN: u32 = 0x0200_0000;
pub const WS_BORDER: u32 = 0x0080_0000;
pub const WS_DLGFRAME: u32 = 0x0040_0000;
pub const WS_SYSMENU: u32 = 0x0008_0000;
pub const WS_THICKFRAME: u32 = 0x0004_0000;
pub const WS_TABSTOP: u32 = 0x0001_0000;

pub const SW_HIDE: u32 = 0;
pub const SW_SHOWNORMAL: u32 = 1;
pub const SW_SHOWMINIMIZED: u32 = 2;
pub const SW_SHOWMAXIMIZED: u32 = 3;
pub const SW_SHOWNOACTIVATE: u32 = 4;
pub const SW_SHOW: u32 = 5;
pub const SW_MINIMIZE: u32 = 6;
pub const SW_SHOWMINNOACTIVE: u32 = 7;
pub const SW_SHOWNA: u32 = 8;
pub const SW_RESTORE: u32 = 9;
pub const SW_SHOWDEFAULT: u32 = 10;
pub const SW_FORCEMINIMIZE: u32 = 11;

pub const STM_SETICON: u32 = 0x0170;
pub const STM_GETICON: u32 = 0x0171;
pub const STM_SETIMAGE: u32 = 0x0172;
pub const STM_GETIMAGE: u32 = 0x0173;

pub const BM_SETSTYLE: u32 = 0x00f4;
pub const BS_PUSHBUTTON: u32 = 0;
pub const BS_DEFPUSHBUTTON: u32 = 1;
pub const BS_TYPEMASK: u32 = 0x000f;
pub const BS_MULTILINE: u32 = 0x2000;
pub const BS_FLAT: u32 = 0x4000;

pub const LVS_REPORT: u32 = 1;
pub const LVS_OWNERDATA: u32 = 0x1000;
pub const LVS_EX_GRIDLINES: u32 = 1;
pub const LVS_EX_FULLROWSELECT: u32 = 0x20;

pub const CLR_DEFAULT: u32 = 0xff00_0000;

pub const LVM_FIRST: u32 = 0x1000;
pub const LVM_GETBKCOLOR: u32 = LVM_FIRST;
pub const LVM_SETBKCOLOR: u32 = LVM_FIRST + 1;
pub const LVM_GETITEMCOUNT: u32 = LVM_FIRST + 4;
pub const LVM_GETCOLUMNA: u32 = LVM_FIRST + 25;
pub const LVM_INSERTCOLUMNA: u32 = LVM_FIRST + 27;
pub const LVM_DELETECOLUMN: u32 = LVM_FIRST + 28;
pub const LVM_GETCOLUMNWIDTH: u32 = LVM_FIRST + 29;
pub const LVM_GETTEXTCOLOR: u32 = LVM_FIRST + 35;
pub const LVM_SETTEXTCOLOR: u32 = LVM_FIRST + 36;
pub const LVM_GETTEXTBKCOLOR: u32 = LVM_FIRST + 37;
pub const LVM_SETTEXTBKCOLOR: u32 = LVM_FIRST + 38;
pub const LVM_SETITEMCOUNT: u32 = LVM_FIRST + 47;
pub const LVM_SETEXTENDEDLISTVIEWSTYLE: u32 = LVM_FIRST + 54;
pub const LVM_GETEXTENDEDLISTVIEWSTYLE: u32 = LVM_FIRST + 55;
pub const LVM_GETCOLUMNW: u32 = LVM_FIRST + 95;
pub const LVM_INSERTCOLUMNW: u32 = LVM_FIRST + 97;

pub const LVCF_FMT: u32 = 1;
pub const LVCF_WIDTH: u32 = 2;
pub const LVCF_TEXT: u32 = 4;
pub const LVCF_SUBITEM: u32 = 8;
pub const LVCFMT_JUSTIFYMASK: u32 = 3;
pub const HDF_STRING: u32 = 0x4000;

pub const MF_ENABLED: u32 = 0;
pub const MF_GRAYED: u32 = 1;
pub const MF_DISABLED: u32 = 2;
pub const MF_BYPOSITION: u32 = 0x0400;

pub const SC_SIZE: u32 = 0xf000;
pub const SC_MOVE: u32 = 0xf010;
pub const SC_MINIMIZE: u32 = 0xf020;
pub const SC_MAXIMIZE: u32 = 0xf030;
pub const SC_CLOSE: u32 = 0xf060;
pub const SC_RESTORE: u32 = 0xf120;

pub const WS_EX_WINDOWEDGE: u32 = 0x0100;
pub const WS_EX_CLIENTEDGE: u32 = 0x0200;
pub const WS_EX_NOACTIVATE: u32 = 0x0800_0000;

pub const GCL_MENUNAME: i32 = -8;
pub const GCL_HBRBACKGROUND: i32 = -10;
pub const GCL_HCURSOR: i32 = -12;
pub const GCL_HICON: i32 = -14;
pub const GCL_HMODULE: i32 = -16;
pub const GCL_CBWNDEXTRA: i32 = -18;
pub const GCL_CBCLSEXTRA: i32 = -20;
pub const GCL_WNDPROC: i32 = -24;
pub const GCL_STYLE: i32 = -26;
pub const GCW_ATOM: i32 = -32;
pub const GCL_HICONSM: i32 = -34;

pub const DWLP_MSGRESULT: i32 = 0;

pub const GWL_STYLE: i32 = -16;
pub const GWL_EXSTYLE: i32 = -20;
pub const GWLP_WNDPROC: i32 = -4;
pub const GWLP_HINSTANCE: i32 = -6;
pub const GWLP_HWNDPARENT: i32 = -8;
pub const GWLP_ID: i32 = -12;
pub const GWLP_USERDATA: i32 = -21;

pub const RDW_INVALIDATE: u32 = 0x0001;
pub const RDW_INTERNALPAINT: u32 = 0x0002;
pub const RDW_ERASE: u32 = 0x0004;
pub const RDW_VALIDATE: u32 = 0x0008;
pub const RDW_NOINTERNALPAINT: u32 = 0x0010;
pub const RDW_NOERASE: u32 = 0x0020;
pub const RDW_NOCHILDREN: u32 = 0x0040;
pub const RDW_ALLCHILDREN: u32 = 0x0080;
pub const RDW_UPDATENOW: u32 = 0x0100;
pub const RDW_ERASENOW: u32 = 0x0200;
pub const RDW_FRAME: u32 = 0x0400;
pub const RDW_NOFRAME: u32 = 0x0800;

pub const UOI_TIMERPROC_EXCEPTION_SUPPRESSION: u32 = 7;

pub const WM_PAINT: u32 = 0x000f;
pub const WM_QUIT: u32 = 0x0012;
pub const WM_ERASEBKGND: u32 = 0x0014;
pub const WM_NEXTDLGCTL: u32 = 0x0028;
pub const WM_SETFONT: u32 = 0x0030;
pub const WM_GETFONT: u32 = 0x0031;
pub const WM_GETICON: u32 = 0x007f;
pub const WM_SETICON: u32 = 0x0080;
pub const WM_NCPAINT: u32 = 0x0085;
pub const WM_KEYFIRST: u32 = 0x0100;
pub const WM_KEYLAST: u32 = 0x0109;
pub const WM_INITDIALOG: u32 = 0x0110;
pub const WM_COMMAND: u32 = 0x0111;
pub const WM_TIMER: u32 = 0x0113;
pub const WM_USER: u32 = 0x0400;
pub const WM_APP: u32 = 0x8000;

pub const DT_WORDBREAK: u32 = 0x0010;
pub const DT_SINGLELINE: u32 = 0x0020;
pub const DT_EXPANDTABS: u32 = 0x0040;
pub const DT_CALCRECT: u32 = 0x0400;
pub const DT_NOPREFIX: u32 = 0x0800;

pub const ETO_OPAQUE: u32 = 0x02;
pub const ETO_CLIPPED: u32 = 0x04;

pub const BDR_OUTER: u32 = 0x03;
pub const BDR_INNER: u32 = 0x0c;
pub const EDGE_RAISED: u32 = 0x05;
pub const BF_LEFT: u32 = 0x0001;
pub const BF_TOP: u32 = 0x0002;
pub const BF_RIGHT: u32 = 0x0004;
pub const BF_BOTTOM: u32 = 0x0008;
pub const BF_RECT: u32 = BF_LEFT | BF_TOP | BF_RIGHT | BF_BOTTOM;
pub const BF_MIDDLE: u32 = 0x0800;
pub const BF_SOFT: u32 = 0x1000;
pub const BF_ADJUST: u32 = 0x2000;
pub const BF_FLAT: u32 = 0x4000;
pub const BF_MONO: u32 = 0x8000;

pub const ES_MULTILINE: u32 = 0x0004;

pub const EM_GETSEL: u32 = 0x00b0;
pub const EM_SETSEL: u32 = 0x00b1;
pub const EM_REPLACESEL: u32 = 0x00c2;
pub const EM_SETLIMITTEXT: u32 = 0x00c5;
pub const EM_GETLIMITTEXT: u32 = 0x00d5;
pub const EM_GETCHARFORMAT: u32 = WM_USER + 58;
pub const EM_SETCHARFORMAT: u32 = WM_USER + 68;
pub const SCF_SELECTION: u64 = 1;
pub const CFM_BOLD: u32 = 1;
pub const CFE_BOLD: u32 = 1;
pub const CFM_COLOR: u32 = 0x4000_0000;
pub const CFM_SIZE: u32 = 0x8000_0000;
pub const CFE_AUTOCOLOR: u32 = 0x4000_0000;

pub const EM_EXLIMITTEXT: u32 = WM_USER + 53;
pub const EM_SETBKGNDCOLOR: u32 = WM_USER + 67;

pub const PBM_SETRANGE: u32 = WM_USER + 1;
pub const PBM_SETPOS: u32 = WM_USER + 2;
pub const PBM_DELTAPOS: u32 = WM_USER + 3;
pub const PBM_SETSTEP: u32 = WM_USER + 4;
pub const PBM_STEPIT: u32 = WM_USER + 5;
pub const PBM_SETRANGE32: u32 = WM_USER + 6;
pub const PBM_GETRANGE: u32 = WM_USER + 7;
pub const PBM_GETPOS: u32 = WM_USER + 8;
pub const PBM_SETBARCOLOR: u32 = WM_USER + 9;
pub const PBM_GETSTEP: u32 = WM_USER + 13;
pub const PBM_GETBKCOLOR: u32 = WM_USER + 14;
pub const PBM_GETBARCOLOR: u32 = WM_USER + 15;

pub const CCM_FIRST: u32 = 0x2000;
pub const CCM_SETBKCOLOR: u32 = CCM_FIRST + 1;
pub const PBM_SETBKCOLOR: u32 = CCM_SETBKCOLOR;

pub const DM_GETDEFID: u32 = WM_USER;
pub const DM_SETDEFID: u32 = WM_USER + 1;
pub const DM_REPOSITION: u32 = WM_USER + 2;
pub const DC_HASDEFID: u16 = 0x534b;

pub const ICON_SMALL: u64 = 0;
pub const ICON_BIG: u64 = 1;
pub const ICON_SMALL2: u64 = 2;

pub const PM_REMOVE: u32 = 1;
pub const QS_POSTMESSAGE: u32 = 0x0008;
pub const QS_TIMER: u32 = 0x0010;
pub const QS_PAINT: u32 = 0x0020;
pub const QS_ALLPOSTMESSAGE: u32 = 0x0100;

pub const USER_TIMER_MINIMUM: u32 = 10;
pub const USER_TIMER_MAXIMUM: u32 = 0x7fff_ffff;

pub const BITMAPCOREHEADER: u32 = 12;
pub const BITMAPINFOHEADER: u32 = 40;
pub const BITMAPV4HEADER: u32 = 108;
pub const BITMAPV5HEADER: u32 = 124;

pub const BI_RGB: u32 = 0;
pub const BI_RLE8: u32 = 1;
pub const BI_RLE4: u32 = 2;
pub const BI_BITFIELDS: u32 = 3;
pub const DIB_RGB_COLORS: u32 = 0;
