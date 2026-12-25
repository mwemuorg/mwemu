use crate::winapi::catalog::windows_exports;
use crate::winapi::common::{process, security};

mod dll_can_unload_now;
pub(crate) use dll_can_unload_now::DllCanUnloadNow;

mod dll_get_activation_factory;
pub use dll_get_activation_factory::DllGetActivationFactory;

mod app_user_model_id;
pub use app_user_model_id::{
    GetCurrentProcessExplicitAppUserModelID, SetCurrentProcessExplicitAppUserModelID,
};

mod command_line;
pub use command_line::CommandLineToArgvW;

windows_exports! {
    Shell32, EXPORTS, {
        ShellExecuteA => process::shell_open(false),
        ShellExecuteW => process::shell_open(true),
        ShellExecuteEx => process::shell_execute(false),
        ShellExecuteExA => process::shell_execute(false),
        ShellExecuteExW => process::shell_execute(true),
        IsUserAnAdmin => security::is_user_an_admin(),
        CommandLineToArgvW => CommandLineToArgvW(),
        DllGetActivationFactory => DllGetActivationFactory(),
        GetCurrentProcessExplicitAppUserModelID => GetCurrentProcessExplicitAppUserModelID(),
        SetCurrentProcessExplicitAppUserModelID => SetCurrentProcessExplicitAppUserModelID(),
        DllCanUnloadNow => self::DllCanUnloadNow(),
    } unsupported {
        "CreateStorageItemFromShellItem_FullTrustCaller_ForPackage_WithProcessHandle",
        "AppCompat_RunDLLW",
        "AssocCreateForClasses",
        "AssocElemCreateForKey",
        "Control_RunDLL",
        "Control_RunDLLA",
        "Control_RunDLLAsUserW",
        "Control_RunDLLW",
        "DllGetClassObject",
        "DllGetVersion",
        "DllInstall",
        "DllRegisterServer",
        "DllUnregisterServer",
        "DoEnvironmentSubstA",
        "DoEnvironmentSubstW",
        "FindExecutableA",
        "FindExecutableW",
        "IsDesktopExplorerProcess",
        "IsProcessAnExplorer",
        "LaunchMSHelp_RunDLLW",
        "OpenAs_RunDLL",
        "OpenAs_RunDLLA",
        "OpenAs_RunDLLW",
        "Options_RunDLL",
        "Options_RunDLLA",
        "Options_RunDLLW",
        "PrepareDiscForBurnRunDllW",
        "PrintersGetCommand_RunDLL",
        "PrintersGetCommand_RunDLLA",
        "PrintersGetCommand_RunDLLW",
        "RealShellExecuteA",
        "RealShellExecuteExA",
        "RealShellExecuteExW",
        "RealShellExecuteW",
        "RegenerateUserEnvironment",
        "RunAsNewUser_RunDLLW",
        "SHAssocEnumHandlers",
        "SHAssocEnumHandlersForProtocolByApplication",
        "SHCreateAssociationRegistration",
        "SHCreateLocalServerRunDll",
        "SHCreateProcessAsUserW",
        "SHCreateQueryCancelAutoPlayMoniker",
        "SHELL32_CMountPoint_DoAutorun",
        "SHELL32_CMountPoint_DoAutorunPrompt",
        "SHELL32_CMountPoint_IsAutoRunDriveAndEnabledByPolicy",
        "SHELL32_CMountPoint_ProcessAutoRunFile",
        "SHELL32_CloseAutoplayPrompt",
        "SHELL32_CommandLineFromMsiDescriptor",
        "SHELL32_GenerateAppID",
        "SHELL32_GetAppIDRoot",
        "SHELL32_VerifySaferTrust",
        "SHEnumerateUnreadMailAccountsW",
        "SHExecuteErrorMessageBox",
        "SHHelpShortcuts_RunDLL",
        "SHHelpShortcuts_RunDLLA",
        "SHHelpShortcuts_RunDLLW",
        "SHRestricted",
        "SHSetUnreadMailCountW",
        "ShellExec_RunDLL",
        "ShellExec_RunDLLA",
        "ShellExec_RunDLLW",
        "ShellHookProc",
        "WOWShellExecute",
        "WaitForExplorerRestartW",
    }
}
