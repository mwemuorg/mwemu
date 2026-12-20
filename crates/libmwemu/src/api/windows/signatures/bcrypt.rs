use super::{CallingConvention, Contract, Layout, Parameter, ReturnType, Signature};

contracts! {
    Bcrypt prototypes {
        BCryptExportKey => signature!(Stdcall, NtStatus, 7; Pointer(h_key), Pointer(h_export_key), WideString(psz_blob_type), Pointer(pb_output), Dword(cb_output), Pointer(pcb_result), Dword(dw_flags)),
        BCryptFinalizeKeyPair => signature!(Stdcall, NtStatus, 2; Pointer(h_key), Dword(dw_flags)),
        BCryptGenerateKeyPair => signature!(Stdcall, NtStatus, 4; Pointer(h_algorithm), Pointer(ph_key), Dword(dw_length), Dword(dw_flags)),
        BCryptImportKeyPair => signature!(Stdcall, NtStatus, 7; Pointer(h_algorithm), Pointer(h_import_key), WideString(psz_blob_type), Pointer(ph_key), Pointer(pb_input), Dword(cb_input), Dword(dw_flags)),
        BCryptSetProperty => signature!(Stdcall, NtStatus, 5; Pointer(h_object), WideString(psz_property), Pointer(pb_input), Dword(cb_input), Dword(dw_flags)),
        BCryptSignHash => signature!(Stdcall, NtStatus, 8; Pointer(h_key), Pointer(p_padding_info), Pointer(pb_input), Dword(cb_input), Pointer(pb_output), Dword(cb_output), Pointer(pcb_result), Dword(dw_flags)),
        BCryptVerifySignature => signature!(Stdcall, NtStatus, 7; Pointer(h_key), Pointer(p_padding_info), Pointer(pb_hash), Dword(cb_hash), Pointer(pb_signature), Dword(cb_signature), Dword(dw_flags)),
    } frames {
        BCryptDestroyHash | BCryptDestroyKey => Layout::stdcall(1),
        BCryptCloseAlgorithmProvider | ProcessPrng => Layout::stdcall(2),
        BCryptFinishHash | BCryptGenRandom | BCryptHashData | BCryptOpenAlgorithmProvider => Layout::stdcall(4),
        BCryptGetProperty => Layout::stdcall(6),
        BCryptCreateHash | BCryptGenerateSymmetricKey | BCryptHash => Layout::stdcall(7),
        BCryptDecrypt | BCryptDeriveKeyPBKDF2 | BCryptEncrypt => Layout::stdcall(10),
    }
}
