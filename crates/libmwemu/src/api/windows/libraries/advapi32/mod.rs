pub(crate) mod access_mask;
pub(crate) mod account_queries;
pub(crate) mod accounts;
pub(crate) mod acl;
pub(crate) mod crypto;
pub(crate) mod event_log;
mod lsa_nt_status_to_win_error;
pub(crate) mod provider_crypto;
pub(crate) mod provider_keys;
pub(crate) mod registry_api;
pub(crate) mod security;
pub(crate) mod service_control;
pub(crate) mod services;
pub(crate) mod system;
mod system_function036;
pub(crate) mod tokens;
pub(crate) mod tracing;

pub(crate) use crate::winapi::common::ntdll::event_enabled as EventEnabled;
pub(crate) use crate::winapi::common::security::{AdjustTokenPrivileges, GetTokenInformation};
pub(crate) use crate::winapi::common::threads::OpenThreadToken;

pub(crate) use crate::winapi::libraries::crypt32::CryptGenRandom;

pub use crate::winapi::registry::{
    BaseRegCloseKey, BaseRegDeleteKeyEx, BaseRegDeleteValue, BaseRegFlushKey, BaseRegOpenKey,
};
pub(crate) use access_mask::MapGenericMask;

pub use acl::{DeleteAce, FindFirstFreeAce, IsValidAcl};
pub use lsa_nt_status_to_win_error::LsaNtStatusToWinError;
pub use service_control::CloseServiceHandle;

pub(crate) use event_log::{
    EventProviderEnabled, GetEventLogInformation, GetNumberOfEventLogRecords, GetTraceLoggerHandle,
};
pub(crate) use provider_crypto::{CryptCreateHash, CryptHashData, CryptReleaseContext};
pub(crate) use provider_keys::{
    CryptDeriveKey, CryptExportKey, CryptGenKey, CryptGetProvParam, CryptImportKey,
};
