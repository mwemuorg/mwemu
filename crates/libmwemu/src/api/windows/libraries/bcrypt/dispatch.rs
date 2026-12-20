use crate::winapi::catalog::windows_exports;
use crate::winapi::libraries::bcrypt::{
    BCryptCloseAlgorithmProvider, BCryptCreateHash, BCryptDeriveKeyPBKDF2, BCryptDestroyHash,
    BCryptDestroyKey, BCryptFinishHash, BCryptGenRandom, BCryptGenerateSymmetricKey,
    BCryptGetProperty, BCryptHash, BCryptHashData, BCryptOpenAlgorithmProvider, ProcessPrng,
};

windows_exports! {
    Bcrypt, EXPORTS, {
        BCryptOpenAlgorithmProvider => BCryptOpenAlgorithmProvider(),
        BCryptGenRandom => BCryptGenRandom(),
        BCryptCloseAlgorithmProvider => BCryptCloseAlgorithmProvider(),
        BCryptCreateHash => BCryptCreateHash(),
        BCryptHashData => BCryptHashData(),
        BCryptFinishHash => BCryptFinishHash(),
        BCryptDestroyHash => BCryptDestroyHash(),
        BCryptGetProperty => BCryptGetProperty(),
        BCryptDeriveKeyPBKDF2 => BCryptDeriveKeyPBKDF2(),
        BCryptGenerateSymmetricKey => BCryptGenerateSymmetricKey(),
        BCryptDestroyKey => BCryptDestroyKey(),
        BCryptHash => BCryptHash(),
        BCryptEncrypt => super::cipher(false),
        BCryptDecrypt => super::cipher(true),
        ProcessPrng => ProcessPrng(),
    } unsupported {
        "BCryptSetProperty",
        "BCryptImportKeyPair",
        "BCryptExportKey",
        "BCryptSignHash",
        "BCryptVerifySignature",
        "BCryptGenerateKeyPair",
        "BCryptFinalizeKeyPair",
    }
}
