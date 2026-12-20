use crate::winapi::catalog::windows_exports;
use crate::winapi::libraries::shell32::filesystem::folder_paths;

windows_exports! {
    Shfolder, EXPORTS, {
        SHGetFolderPathA => folder_paths::get_folder_path(false),
        SHGetFolderPathW => folder_paths::get_folder_path(true),
    }
}
