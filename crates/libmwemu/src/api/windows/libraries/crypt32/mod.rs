pub(crate) mod dispatch;

pub use certificates::{
    CertCloseStore, CertCompareCertificate, CertCompareCertificateName, CertCompareIntegerBlob,
    CertEnumCertificatesInStore, CertFindCertificateInStore, CertFreeCertificateContext,
    CertOpenStore, CertVerifyTimeValidity, CertVerifyValidityNesting,
};
pub(crate) mod data_protection;
pub use crate::winapi::common::crypt32::CryptHashCertificate;

pub(crate) mod certificates;

mod crypt_gen_random;
pub(crate) use crypt_gen_random::CryptGenRandom;

mod crypt_mem_alloc;
pub(crate) use crate::winapi::libraries::advapi32::{
    CryptCreateHash, CryptDeriveKey, CryptGenKey, CryptHashData, CryptReleaseContext,
};
pub use crypt_mem_alloc::{CryptMemAlloc, CryptMemFree, CryptMemRealloc};
