use crate::api::windows::common::crypto_state::CryptoStore;
use crate::api::windows::common::ntdll as ntdll_common;
use crate::emu::Emu;
use crate::maps::mem64::Permission;
use crate::winapi::catalog::{Advapi32, Ntdll};
use crate::{emu32, emu64};

use crate::tests::helpers::{self, call_winapi_export as call, prepare_winapi, roundtrip_snapshot};
use crate::winapi::common::heap::heap_allocation_size;
use crate::winapi::common::memory::{pointer_size, read_pointer, write_pointer};
use crate::winapi::common::{memory, strings};
use crate::winapi::policy::ApiMode;
use crate::windows::constants::crypto::*;
use crate::windows::constants::errors::{
    ERROR_BAD_COMPRESSION_BUFFER, ERROR_INSUFFICIENT_BUFFER, ERROR_INVALID_HANDLE, ERROR_MORE_DATA,
    ERROR_NO_MORE_ITEMS, NTE_BAD_HASH, NTE_BAD_KEY, NTE_BAD_KEY_STATE, STATUS_ACCESS_VIOLATION,
    STATUS_INVALID_HANDLE, STATUS_INVALID_PARAMETER, STATUS_NOT_SUPPORTED, STATUS_SUCCESS,
};
use crate::windows::constants::memory::*;

// ═══════════════════════════════════════════════════════════════════════
//  crypto_state: hash lifecycle
// ═══════════════════════════════════════════════════════════════════════

#[test]
fn crypto_state_md5_empty() {
    let mut store = CryptoStore::default();
    let h = store.open("test://md5_empty");
    assert!(store.create_hash(h, CALG_MD5));

    let digest = store.get_hash_param(h, HP_HASHVAL).unwrap();
    // MD5("") = d41d8cd98f00b204e9800998ecf8427e
    assert_eq!(digest.len(), 16);
    assert_eq!(digest[0], 0xd4);
    assert_eq!(digest[1], 0x1d);
    assert_eq!(digest[15], 0x7e);

    assert!(store.destroy_hash(h));
}

#[test]
fn crypto_state_md5_hello() {
    let mut store = CryptoStore::default();
    let h = store.open("test://md5_hello");
    assert!(store.create_hash(h, CALG_MD5));
    assert!(store.hash_data(h, b"Hello"));

    let digest = store.get_hash_param(h, HP_HASHVAL).unwrap();
    // MD5("Hello") = 8b1a9953c4611296a827abf8c47804d7
    assert_eq!(digest.len(), 16);
    assert_eq!(digest[0], 0x8b);
    assert_eq!(digest[1], 0x1a);
    assert_eq!(digest[15], 0xd7);

    assert!(store.destroy_hash(h));
}

#[test]
fn crypto_state_md5_incremental() {
    let mut store = CryptoStore::default();
    let h = store.open("test://md5_incr");
    assert!(store.create_hash(h, CALG_MD5));
    assert!(store.hash_data(h, b"Hel"));
    assert!(store.hash_data(h, b"lo"));

    let digest = store.get_hash_param(h, HP_HASHVAL).unwrap();
    // same as MD5("Hello")
    assert_eq!(digest[0], 0x8b);
    assert_eq!(digest[15], 0xd7);

    assert!(store.destroy_hash(h));
}

#[test]
fn crypto_state_sha1_empty() {
    let mut store = CryptoStore::default();
    let h = store.open("test://sha1_empty");
    assert!(store.create_hash(h, CALG_SHA1));

    let digest = store.get_hash_param(h, HP_HASHVAL).unwrap();
    // SHA1("") = da39a3ee5e6b4b0d3255bfef95601890afd80709
    assert_eq!(digest.len(), 20);
    assert_eq!(digest[0], 0xda);
    assert_eq!(digest[19], 0x09);

    assert!(store.destroy_hash(h));
}

#[test]
fn crypto_state_sha1_abc() {
    let mut store = CryptoStore::default();
    let h = store.open("test://sha1_abc");
    assert!(store.create_hash(h, CALG_SHA1));
    assert!(store.hash_data(h, b"abc"));

    let digest = store.get_hash_param(h, HP_HASHVAL).unwrap();
    // SHA1("abc") = a9993e364706816aba3e25717850c26c9cd0d89d
    assert_eq!(digest.len(), 20);
    assert_eq!(digest[0], 0xa9);
    assert_eq!(digest[1], 0x99);
    assert_eq!(digest[19], 0x9d);

    assert!(store.destroy_hash(h));
}

#[test]
fn crypto_state_sha256_empty() {
    let mut store = CryptoStore::default();
    let h = store.open("test://sha256_empty");
    assert!(store.create_hash(h, CALG_SHA_256));

    let digest = store.get_hash_param(h, HP_HASHVAL).unwrap();
    // SHA256("") = e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855
    assert_eq!(digest.len(), 32);
    assert_eq!(digest[0], 0xe3);
    assert_eq!(digest[1], 0xb0);
    assert_eq!(digest[31], 0x55);

    assert!(store.destroy_hash(h));
}

#[test]
fn crypto_state_sha256_hello_world() {
    let mut store = CryptoStore::default();
    let h = store.open("test://sha256_hw");
    assert!(store.create_hash(h, CALG_SHA_256));
    assert!(store.hash_data(h, b"hello world"));

    let digest = store.get_hash_param(h, HP_HASHVAL).unwrap();
    // SHA256("hello world") = b94d27b9934d3e08a52e52d7da7dabfac484efe37a5380ee9088f7ace2efcde9
    assert_eq!(digest.len(), 32);
    assert_eq!(digest[0], 0xb9);
    assert_eq!(digest[1], 0x4d);
    assert_eq!(digest[31], 0xe9);

    assert!(store.destroy_hash(h));
}

#[test]
fn crypto_state_sha256_incremental() {
    let mut store = CryptoStore::default();
    let h = store.open("test://sha256_incr");
    assert!(store.create_hash(h, CALG_SHA_256));
    assert!(store.hash_data(h, b"hello "));
    assert!(store.hash_data(h, b"world"));

    let digest = store.get_hash_param(h, HP_HASHVAL).unwrap();
    assert_eq!(digest[0], 0xb9);
    assert_eq!(digest[31], 0xe9);

    assert!(store.destroy_hash(h));
}

#[test]
fn crypto_state_hash_param_size() {
    let mut store = CryptoStore::default();
    let h = store.open("test://hp_size");
    assert!(store.create_hash(h, CALG_SHA_256));

    let size = store.get_hash_param(h, HP_HASHSIZE).unwrap();
    let size_val = u32::from_le_bytes([size[0], size[1], size[2], size[3]]);
    assert_eq!(size_val, 32);

    assert!(store.destroy_hash(h));
}

#[test]
fn crypto_state_hash_param_algid() {
    let mut store = CryptoStore::default();
    let h = store.open("test://hp_algid");
    assert!(store.create_hash(h, CALG_MD5));

    let algid = store.get_hash_param(h, HP_ALGID).unwrap();
    let algid_val = u32::from_le_bytes([algid[0], algid[1], algid[2], algid[3]]);
    assert_eq!(algid_val, CALG_MD5);

    assert!(store.destroy_hash(h));
}

#[test]
fn crypto_state_invalid_algo() {
    let mut store = CryptoStore::default();
    let h = store.open("test://invalid_algo");
    assert!(!store.create_hash(h, 0xDEAD));
}

#[test]
fn crypto_state_hash_data_after_finalize_fails() {
    let mut store = CryptoStore::default();
    let h = store.open("test://finalize_then_data");
    assert!(store.create_hash(h, CALG_MD5));
    assert!(store.hash_data(h, b"test"));

    let _ = store.get_hash_param(h, HP_HASHVAL).unwrap();

    // after finalization, hash_data should fail
    assert!(!store.hash_data(h, b"more"));

    assert!(store.destroy_hash(h));
}

#[test]
fn crypto_state_destroy_nonexistent() {
    let mut store = CryptoStore::default();
    assert!(!store.destroy_hash(0xDEAD_BEEF));
}

#[test]
fn crypto_state_hash_data_nonexistent() {
    let mut store = CryptoStore::default();
    assert!(!store.hash_data(0xDEAD_BEEF, b"data"));
}

#[test]
fn crypto_state_get_param_nonexistent() {
    let mut store = CryptoStore::default();
    assert!(store.get_hash_param(0xDEAD_BEEF, HP_HASHVAL).is_none());
}

#[test]
fn crypto_state_get_param_invalid_param() {
    let mut store = CryptoStore::default();
    let h = store.open("test://invalid_param");
    assert!(store.create_hash(h, CALG_MD5));

    assert!(store.get_hash_param(h, 0xFF).is_none());

    assert!(store.destroy_hash(h));
}

// ═══════════════════════════════════════════════════════════════════════
//  crypto_state: key lifecycle + encrypt/decrypt
// ═══════════════════════════════════════════════════════════════════════

#[test]
fn crypto_state_create_key_rc4() {
    let mut store = CryptoStore::default();
    let h = store.open("test://key_rc4");
    assert!(store.create_key(h, CALG_RC4, 128));

    let kp = store.get_key_param(h, KP_KEYLEN).unwrap();
    let bits = u32::from_le_bytes([kp[0], kp[1], kp[2], kp[3]]);
    assert_eq!(bits, 128);

    assert!(store.destroy_key(h));
}

#[test]
fn crypto_state_create_key_aes128() {
    let mut store = CryptoStore::default();
    let h = store.open("test://key_aes128");
    assert!(store.create_key(h, CALG_AES_128, 128));

    let kp_algid = store.get_key_param(h, KP_ALGID).unwrap();
    let algid = u32::from_le_bytes([kp_algid[0], kp_algid[1], kp_algid[2], kp_algid[3]]);
    assert_eq!(algid, CALG_AES_128);

    let kp_block = store.get_key_param(h, KP_BLOCKLEN).unwrap();
    let block_bits = u32::from_le_bytes([kp_block[0], kp_block[1], kp_block[2], kp_block[3]]);
    assert_eq!(block_bits, 128);

    assert!(store.destroy_key(h));
}

#[test]
fn crypto_state_create_key_aes256() {
    let mut store = CryptoStore::default();
    let h = store.open("test://key_aes256");
    assert!(store.create_key(h, CALG_AES_256, 256));

    let kp = store.get_key_param(h, KP_KEYLEN).unwrap();
    let bits = u32::from_le_bytes([kp[0], kp[1], kp[2], kp[3]]);
    assert_eq!(bits, 256);

    assert!(store.destroy_key(h));
}

#[test]
fn crypto_state_create_key_default_size() {
    let mut store = CryptoStore::default();
    let h = store.open("test://key_default");
    assert!(store.create_key(h, CALG_RC4, 0));

    let kp = store.get_key_param(h, KP_KEYLEN).unwrap();
    let bits = u32::from_le_bytes([kp[0], kp[1], kp[2], kp[3]]);
    assert_eq!(bits, 128); // default for RC4

    assert!(store.destroy_key(h));
}

#[test]
fn crypto_state_encrypt_decrypt_roundtrip() {
    let mut store = CryptoStore::default();
    let h = store.open("test://key_enc_dec");
    assert!(store.create_key(h, CALG_RC4, 128));

    let original = b"Hello, CryptoAPI!".to_vec();
    let mut data = original.clone();

    assert!(store.encrypt_data(h, &mut data));
    assert_ne!(&data, &original, "encrypted should differ from original");

    assert!(store.decrypt_data(h, &mut data));
    assert_eq!(&data, &original, "decrypted should match original");

    assert!(store.destroy_key(h));
}

#[test]
fn crypto_state_encrypt_empty() {
    let mut store = CryptoStore::default();
    let h = store.open("test://key_enc_empty");
    assert!(store.create_key(h, CALG_RC4, 128));

    let mut data = vec![];
    assert!(store.encrypt_data(h, &mut data));
    assert!(data.is_empty());

    assert!(store.destroy_key(h));
}

#[test]
fn crypto_state_encrypt_nonexistent_key() {
    let store = CryptoStore::default();
    let mut data = b"test".to_vec();
    assert!(!store.encrypt_data(0xDEADBEEF, &mut data));
    assert_eq!(&data, b"test", "data unchanged on failure");
}

#[test]
fn crypto_state_destroy_key_nonexistent() {
    let mut store = CryptoStore::default();
    assert!(!store.destroy_key(0xDEADBEEF));
}

#[test]
fn crypto_state_get_key_param_nonexistent() {
    let store = CryptoStore::default();
    assert!(store.get_key_param(0xDEADBEEF, KP_KEYLEN).is_none());
}

#[test]
fn crypto_state_get_key_param_invalid() {
    let mut store = CryptoStore::default();
    let h = store.open("test://key_invalid_param");
    assert!(store.create_key(h, CALG_RC4, 128));
    assert!(store.get_key_param(h, 0xFF).is_none());
    assert!(store.destroy_key(h));
}

#[test]
fn crypto_state_rc4_blocklen_zero() {
    let mut store = CryptoStore::default();
    let h = store.open("test://rc4_block");
    assert!(store.create_key(h, CALG_RC4, 128));

    let kp = store.get_key_param(h, KP_BLOCKLEN).unwrap();
    let block = u32::from_le_bytes([kp[0], kp[1], kp[2], kp[3]]);
    assert_eq!(block, 0, "RC4 is a stream cipher, block length should be 0");

    assert!(store.destroy_key(h));
}

// ═══════════════════════════════════════════════════════════════════════
//  crypto_state: RC4 known-answer test
// ═══════════════════════════════════════════════════════════════════════

#[test]
fn crypto_state_rc4_known_vector() {
    let mut store = CryptoStore::default();
    // RC4 with key = [0x01, 0x02, 0x03, 0x04, 0x05] encrypting [0x00; 8]
    // Known output: 0xb2 0x39 0x63 0x05 0xf0 0x3d 0xc0 0x27
    let h = store.open("test://rc4_known");
    assert!(store.create_key(h, CALG_RC4, 40));
    store.set_key_data(h, &[0x01, 0x02, 0x03, 0x04, 0x05]);

    let mut data = vec![0u8; 8];
    assert!(store.encrypt_data(h, &mut data));
    assert_eq!(data[0], 0xb2, "RC4 known-answer byte 0");
    assert_eq!(data[1], 0x39, "RC4 known-answer byte 1");
    assert_eq!(data[2], 0x63, "RC4 known-answer byte 2");
    assert_eq!(data[3], 0x05, "RC4 known-answer byte 3");
    assert_eq!(data[4], 0xf0, "RC4 known-answer byte 4");
    assert_eq!(data[5], 0x3d, "RC4 known-answer byte 5");
    assert_eq!(data[6], 0xc0, "RC4 known-answer byte 6");
    assert_eq!(data[7], 0x27, "RC4 known-answer byte 7");

    assert!(store.destroy_key(h));
}

#[test]
fn crypto_state_rc4_roundtrip_long() {
    let mut store = CryptoStore::default();
    let h = store.open("test://rc4_long");
    assert!(store.create_key(h, CALG_RC4, 128));
    store.set_key_data(h, b"SecretKey1234567");

    let original: Vec<u8> = (0..256).map(|i| i as u8).collect();
    let mut data = original.clone();

    assert!(store.encrypt_data(h, &mut data));
    assert_ne!(&data, &original);

    // RC4 is symmetric — create a fresh key with same data for decryption
    assert!(store.destroy_key(h));
    let h2 = store.open("test://rc4_long_dec");
    assert!(store.create_key(h2, CALG_RC4, 128));
    store.set_key_data(h2, b"SecretKey1234567");

    assert!(store.decrypt_data(h2, &mut data));
    assert_eq!(&data, &original, "RC4 roundtrip must recover original");

    assert!(store.destroy_key(h2));
}

// ═══════════════════════════════════════════════════════════════════════
//  crypto_state: AES encrypt/decrypt
// ═══════════════════════════════════════════════════════════════════════

#[test]
fn crypto_state_aes128_roundtrip() {
    let mut store = CryptoStore::default();
    let h = store.open("test://aes128_rt");
    assert!(store.create_key(h, CALG_AES_128, 128));
    store.set_key_data(
        h,
        &[
            0x2b, 0x7e, 0x15, 0x16, 0x28, 0xae, 0xd2, 0xa6, 0xab, 0xf7, 0x15, 0x88, 0x09, 0xcf,
            0x4f, 0x3c,
        ],
    );

    let original = [
        0x32, 0x43, 0xf6, 0xa8, 0x88, 0x5a, 0x30, 0x8d, 0x31, 0x31, 0x98, 0xa2, 0xe0, 0x37, 0x07,
        0x34,
    ];
    let mut data = original.to_vec();

    assert!(store.encrypt_data(h, &mut data));
    assert_ne!(&data[..], &original[..], "AES encrypted data must differ");
    assert_eq!(data.len(), 16, "AES-128 ECB preserves block size");

    assert!(store.decrypt_data(h, &mut data));
    assert_eq!(
        &data[..],
        &original[..],
        "AES-128 roundtrip must recover original"
    );

    assert!(store.destroy_key(h));
}

#[test]
fn crypto_state_aes128_known_vector() {
    let mut store = CryptoStore::default();
    // NIST FIPS-197 Appendix B test vector
    let h = store.open("test://aes128_nist");
    assert!(store.create_key(h, CALG_AES_128, 128));
    store.set_key_data(
        h,
        &[
            0x2b, 0x7e, 0x15, 0x16, 0x28, 0xae, 0xd2, 0xa6, 0xab, 0xf7, 0x15, 0x88, 0x09, 0xcf,
            0x4f, 0x3c,
        ],
    );

    let mut data = vec![
        0x32, 0x43, 0xf6, 0xa8, 0x88, 0x5a, 0x30, 0x8d, 0x31, 0x31, 0x98, 0xa2, 0xe0, 0x37, 0x07,
        0x34,
    ];

    assert!(store.encrypt_data(h, &mut data));
    // Expected: 3925841d02dc09fbdc118597196a0b32
    assert_eq!(data[0], 0x39, "AES-128 NIST byte 0");
    assert_eq!(data[1], 0x25, "AES-128 NIST byte 1");
    assert_eq!(data[2], 0x84, "AES-128 NIST byte 2");
    assert_eq!(data[15], 0x32, "AES-128 NIST byte 15");

    assert!(store.destroy_key(h));
}

#[test]
fn crypto_state_aes256_roundtrip() {
    let mut store = CryptoStore::default();
    let h = store.open("test://aes256_rt");
    assert!(store.create_key(h, CALG_AES_256, 256));
    store.set_key_data(
        h,
        &[
            0x60, 0x3d, 0xeb, 0x10, 0x15, 0xca, 0x71, 0xbe, 0x2b, 0x73, 0xae, 0xf0, 0x85, 0x7d,
            0x77, 0x81, 0x1f, 0x35, 0x2c, 0x07, 0x3b, 0x61, 0x08, 0xd7, 0x2d, 0x98, 0x10, 0xa3,
            0x09, 0x14, 0xdf, 0xf4,
        ],
    );

    let original = [
        0x6b, 0xc1, 0xbe, 0xe2, 0x2e, 0x40, 0x9f, 0x96, 0xe9, 0x3d, 0x7e, 0x11, 0x73, 0x93, 0x17,
        0x2a,
    ];
    let mut data = original.to_vec();

    assert!(store.encrypt_data(h, &mut data));
    assert_ne!(&data[..], &original[..]);

    assert!(store.decrypt_data(h, &mut data));
    assert_eq!(
        &data[..],
        &original[..],
        "AES-256 roundtrip must recover original"
    );

    assert!(store.destroy_key(h));
}

#[test]
fn crypto_state_aes256_known_vector() {
    let mut store = CryptoStore::default();
    // NIST FIPS-197 AES-256 test vector
    let h = store.open("test://aes256_nist");
    assert!(store.create_key(h, CALG_AES_256, 256));
    store.set_key_data(
        h,
        &[
            0x60, 0x3d, 0xeb, 0x10, 0x15, 0xca, 0x71, 0xbe, 0x2b, 0x73, 0xae, 0xf0, 0x85, 0x7d,
            0x77, 0x81, 0x1f, 0x35, 0x2c, 0x07, 0x3b, 0x61, 0x08, 0xd7, 0x2d, 0x98, 0x10, 0xa3,
            0x09, 0x14, 0xdf, 0xf4,
        ],
    );

    let mut data = vec![
        0x6b, 0xc1, 0xbe, 0xe2, 0x2e, 0x40, 0x9f, 0x96, 0xe9, 0x3d, 0x7e, 0x11, 0x73, 0x93, 0x17,
        0x2a,
    ];

    assert!(store.encrypt_data(h, &mut data));
    // Expected: f3eed1bdb5d2a03c064b5a7e3db181f8
    assert_eq!(data[0], 0xf3, "AES-256 NIST byte 0");
    assert_eq!(data[1], 0xee, "AES-256 NIST byte 1");
    assert_eq!(data[15], 0xf8, "AES-256 NIST byte 15");

    assert!(store.destroy_key(h));
}

#[test]
fn crypto_state_derive_key_from_hash() {
    let mut store = CryptoStore::default();
    let hh = store.open("test://derive_hash");
    assert!(store.create_hash(hh, CALG_MD5));
    assert!(store.hash_data(hh, b"password"));

    let hk = store.open("test://derive_key");
    assert!(store.derive_key_from_hash(hk, hh, CALG_AES_128));

    // Key should be the first 16 bytes of MD5("password") = 5f4dcc3b5aa765d61d8327deb882cf99
    let kp = store.get_key_param(hk, KP_KEYLEN).unwrap();
    let bits = u32::from_le_bytes([kp[0], kp[1], kp[2], kp[3]]);
    assert_eq!(bits, 128);

    // Verify the derived key works for encrypt/decrypt
    let original = [0u8; 16];
    let mut data = original.to_vec();
    assert!(store.encrypt_data(hk, &mut data));
    assert_ne!(&data[..], &original[..]);
    assert!(store.decrypt_data(hk, &mut data));
    assert_eq!(&data[..], &original[..]);

    assert!(store.destroy_hash(hh));
    assert!(store.destroy_key(hk));
}

// ═══════════════════════════════════════════════════════════════════════
//  crypto_state: multiple concurrent hashes
// ═══════════════════════════════════════════════════════════════════════

#[test]
fn crypto_state_concurrent_hashes() {
    let mut store = CryptoStore::default();
    let h_md5 = store.open("test://concurrent_md5");
    let h_sha1 = store.open("test://concurrent_sha1");
    let h_sha256 = store.open("test://concurrent_sha256");

    assert!(store.create_hash(h_md5, CALG_MD5));
    assert!(store.create_hash(h_sha1, CALG_SHA1));
    assert!(store.create_hash(h_sha256, CALG_SHA_256));

    assert!(store.hash_data(h_md5, b"test"));
    assert!(store.hash_data(h_sha1, b"test"));
    assert!(store.hash_data(h_sha256, b"test"));

    let d_md5 = store.get_hash_param(h_md5, HP_HASHVAL).unwrap();
    let d_sha1 = store.get_hash_param(h_sha1, HP_HASHVAL).unwrap();
    let d_sha256 = store.get_hash_param(h_sha256, HP_HASHVAL).unwrap();

    assert_eq!(d_md5.len(), 16);
    assert_eq!(d_sha1.len(), 20);
    assert_eq!(d_sha256.len(), 32);

    // MD5("test") = 098f6bcd4621d373cade4e832627b4f6
    assert_eq!(d_md5[0], 0x09);
    // SHA1("test") = a94a8fe5ccb19ba61c4c0873d391e987982fbbd3
    assert_eq!(d_sha1[0], 0xa9);
    // SHA256("test") = 9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08
    assert_eq!(d_sha256[0], 0x9f);

    assert!(store.destroy_hash(h_md5));
    assert!(store.destroy_hash(h_sha1));
    assert!(store.destroy_hash(h_sha256));
}

// ═══════════════════════════════════════════════════════════════════════
//  Compression: LZNT1 pure function tests
// ═══════════════════════════════════════════════════════════════════════

#[test]
fn lznt1_empty_stream() {
    // two zero bytes = terminator
    let input = [0x00u8, 0x00];
    let result = ntdll_common::lznt1_decompress(&input, 4096);
    assert!(result.is_some());
    assert!(result.unwrap().is_empty());
}

#[test]
fn lznt1_uncompressed_chunk() {
    // header = 0x0004 (uncompressed, 5 bytes: 5-1=4)
    // payload = "Hello"
    // terminator = 0x0000
    let input = [0x04, 0x00, b'H', b'e', b'l', b'l', b'o', 0x00, 0x00];
    let result = ntdll_common::lznt1_decompress(&input, 4096).unwrap();
    assert_eq!(&result, b"Hello");
}

#[test]
fn lznt1_uncompressed_chunk_single_byte() {
    // header = 0x0000 means 1 byte (0+1=1)... wait, 0x0000 is terminator
    // header = 0x0001 => uncompressed, 2 bytes
    // But for 1 byte: header = 0x0000 is the terminator. Let's use 2 bytes instead.
    let input = [0x01, 0x00, b'A', b'B', 0x00, 0x00];
    let result = ntdll_common::lznt1_decompress(&input, 4096).unwrap();
    assert_eq!(&result, b"AB");
}

#[test]
fn lznt1_compressed_all_literals() {
    // chunk header: 0x8008 (compressed, 9 bytes: 9-1=8)
    // flag byte: 0x00 (all 8 bits = literal)
    // 8 literal bytes
    let input = [
        0x08, 0x80, // compressed chunk, 9 bytes payload
        0x00, // flags: all literals
        b'A', b'B', b'C', b'D', b'E', b'F', b'G', b'H', 0x00, 0x00, // terminator
    ];
    let result = ntdll_common::lznt1_decompress(&input, 4096).unwrap();
    assert_eq!(&result, b"ABCDEFGH");
}

#[test]
fn lznt1_compressed_with_backreference() {
    // Produce "AAAA": 1 literal 'A' + backreference(offset=1, length=3)
    // At output pos=1 within chunk, shift=12 (cur_pos <= 0x10)
    // tag: offset_field=(1-1)=0 << 12 = 0, length_field=(3-3)=0 → tag=0x0000
    // flag byte: 0x02 (bit0=literal, bit1=backref)
    // payload = flag(1) + literal(1) + tag(2) = 4 bytes
    // chunk header: 0x8003 (compressed, 4 bytes: 4-1=3)
    let input = [
        0x03, 0x80, // compressed chunk header
        0x02, // flags: bit0=literal, bit1=backreference
        b'A', // literal
        0x00, 0x00, // backreference tag
        0x00, 0x00, // terminator
    ];
    let result = ntdll_common::lznt1_decompress(&input, 4096).unwrap();
    assert_eq!(&result, b"AAAA");
}

#[test]
fn lznt1_two_uncompressed_chunks() {
    // First chunk: "AB" (header=0x0001)
    // Second chunk: "CD" (header=0x0001)
    // Terminator: 0x0000
    let input = [
        0x01, 0x00, b'A', b'B', // chunk 1
        0x01, 0x00, b'C', b'D', // chunk 2
        0x00, 0x00, // terminator
    ];
    let result = ntdll_common::lznt1_decompress(&input, 4096).unwrap();
    assert_eq!(&result, b"ABCD");
}

#[test]
fn lznt1_max_output_limit() {
    // Uncompressed chunk with 5 bytes, but limit to 3
    let input = [0x04, 0x00, b'H', b'e', b'l', b'l', b'o', 0x00, 0x00];
    let result = ntdll_common::lznt1_decompress(&input, 3);
    // Should fail because uncompressed chunk exceeds max_output
    assert!(result.is_none());
}

#[test]
fn lznt1_empty_input() {
    let result = ntdll_common::lznt1_decompress(&[], 4096);
    assert!(result.is_none());
}

#[test]
fn lznt1_truncated_header() {
    // Only 1 byte — can't read 2-byte header
    let result = ntdll_common::lznt1_decompress(&[0x01], 4096);
    // The loop condition is pos+2 <= len, so with 1 byte it exits cleanly
    assert!(result.is_some());
    assert!(result.unwrap().is_empty());
}

// ═══════════════════════════════════════════════════════════════════════
//  Compression: XPRESS plain pure function tests
// ═══════════════════════════════════════════════════════════════════════

#[test]
fn xpress_all_literals() {
    // indicator = 0x00000000 (all 32 bits = literal)
    // 4 literal bytes
    let input = [0x00, 0x00, 0x00, 0x00, b'A', b'B', b'C', b'D'];
    let result = ntdll_common::xpress_decompress(&input, 4096).unwrap();
    assert_eq!(&result, b"ABCD");
}

#[test]
fn xpress_with_backreference() {
    // indicator = 0x00000002 (bit1 = match, bit0 = literal)
    // literal: 'A'
    // match hint: offset_field = (1-1)=0, shifted<<3 = 0; length_field = (3-3)=0
    // hint = 0x0000
    // Result: 'A' + copy(offset=1, len=3) = "AAAA"
    let input = [0x02, 0x00, 0x00, 0x00, b'A', 0x00, 0x00];
    let result = ntdll_common::xpress_decompress(&input, 4096).unwrap();
    assert_eq!(&result, b"AAAA");
}

#[test]
fn xpress_32_literals() {
    // indicator = 0x00000000
    // Exactly 32 literal bytes
    let mut input = vec![0x00, 0x00, 0x00, 0x00];
    input.extend_from_slice(&[b'X'; 32]);
    let result = ntdll_common::xpress_decompress(&input, 4096).unwrap();
    assert_eq!(result.len(), 32);
    assert!(result.iter().all(|&b| b == b'X'));
}

#[test]
fn xpress_short_input() {
    // Less than 4 bytes = can't even read the indicator
    let result = ntdll_common::xpress_decompress(&[0x00, 0x00], 4096);
    assert!(result.is_none());
}

#[test]
fn xpress_empty_input() {
    let result = ntdll_common::xpress_decompress(&[], 4096);
    assert!(result.is_none());
}

#[test]
fn xpress_max_output_limit() {
    // 32 literals but limit output to 4
    let mut input = vec![0x00, 0x00, 0x00, 0x00];
    input.extend_from_slice(&[b'Z'; 32]);
    let result = ntdll_common::xpress_decompress(&input, 4).unwrap();
    assert_eq!(result.len(), 4);
    assert!(result.iter().all(|&b| b == b'Z'));
}

#[test]
fn xpress_match_with_extra_length_byte() {
    // indicator: bit0=literal, bit1=match
    // literal: 'B'
    // match hint: length_field=7 (triggers extra byte read)
    //   offset_field = (1-1)=0, hint = (0<<3)|7 = 0x0007
    //   extra byte = 3 → total length = 3 + 7 + 3 = 13
    // Result: 'B' + 13 copies = 14 'B's
    let input = [
        0x02, 0x00, 0x00, 0x00, // indicator: bit1=match
        b'B', // literal
        0x07, 0x00, // match hint: len=7, offset=1
        3,    // extra length byte
    ];
    let result = ntdll_common::xpress_decompress(&input, 4096).unwrap();
    assert_eq!(result.len(), 14);
    assert!(result.iter().all(|&b| b == b'B'));
}

// ═══════════════════════════════════════════════════════════════════════
//  Compression: XPRESS+Huffman pure function tests
// ═══════════════════════════════════════════════════════════════════════

#[test]
fn xpress_huff_empty_input() {
    let result = ntdll_common::xpress_huff_decompress(&[], 4096);
    assert!(result.is_none());
}

#[test]
fn xpress_huff_short_table() {
    // Less than 256 bytes = can't read the Huffman table
    let input = [0u8; 100];
    let result = ntdll_common::xpress_huff_decompress(&input, 4096);
    assert!(result.is_none());
}

#[test]
fn xpress_huff_all_zero_table() {
    // 256-byte table of zeros = all symbols have length 0 → no valid codes
    // + some data bytes
    let input = vec![0u8; 256 + 16];
    let result = ntdll_common::xpress_huff_decompress(&input, 4096);
    // With all zero lengths, the decode table has nbits=0 everywhere, causing immediate break
    // returns None because output is empty
    assert!(result.is_none());
}

// Windows Compress(COMPRESS_ALGORITHM_XPRESS_HUFF) on b"ABC".repeat(120).
fn xpress_abc() -> Vec<u8> {
    let mut input = vec![0; 256];
    input[32] = 0x30;
    input[33] = 0x23;
    input[128] = 0x02;
    input[143] = 0x20;
    input.extend_from_slice(&[0xa8, 0xdc, 0, 0, 0xff, 0x62, 1]);
    input
}

#[test]
fn cabinet_buffer_mode_reports_size_and_checks_the_stream_and_handle() {
    const DLL: &str = "cabinet.dll";
    let mut buffer = vec![
        0x0a, 0x51, 0xe5, 0xc0, 0x18, 0, 0x82, 4, 0x68, 1, 0, 0, 0, 0, 0, 0, 0x68, 1, 0, 0, 0, 0,
        0, 0, 7, 1, 0, 0,
    ];
    buffer.extend(xpress_abc());
    let expected = b"ABC".repeat(120);
    for is64 in [false, true] {
        let (mut emu, data) = prepare_winapi(is64);
        let [create, decompress, close] = if is64 {
            ["#40", "#43", "#45"]
        } else {
            ["CreateDecompressor", "Decompress", "CloseDecompressor"]
        };
        let source = data + 0x100;
        let output = data + 0x400;
        let written = data + 0x20;
        assert!(emu.maps.write_bytes(source, &buffer));
        assert_eq!(
            helpers::call_winapi_import(&mut emu, DLL, create, &[4, 0, data]),
            1
        );
        let handle = read_pointer(&emu, data).unwrap();
        let decode = |emu: &mut Emu, to, limit| {
            helpers::call_winapi_import(
                emu,
                DLL,
                decompress,
                &[handle, source, buffer.len() as u64, to, limit, written],
            )
        };
        assert_eq!(decode(&mut emu, 0, 0), 0);
        assert_eq!(emu.get_last_error(), ERROR_INSUFFICIENT_BUFFER);
        let size = read_pointer(&emu, written).unwrap();
        assert_eq!(size, expected.len() as u64);
        assert_eq!(decode(&mut emu, output, size), 1);
        assert_eq!(emu.maps.read_bytes(output, expected.len()), expected);
        emu.maps.write_byte(source + 6, 0);
        assert_eq!(decode(&mut emu, output, size), 0);
        assert_eq!(emu.get_last_error(), ERROR_BAD_COMPRESSION_BUFFER);
        assert_eq!(
            helpers::call_winapi_import(&mut emu, DLL, close, &[handle]),
            1
        );
        assert_eq!(decode(&mut emu, output, size), 0);
        assert_eq!(emu.get_last_error(), ERROR_INVALID_HANDLE);
    }
}

#[test]
fn xpress_huff_decodes_literals_and_overlapping_matches() {
    let mut repeated = vec![0; 264];
    repeated[32] = 0x10;
    assert_eq!(
        ntdll_common::xpress_huff_decompress(&repeated, 10).unwrap(),
        b"AAAAAAAAAA"
    );
    let bytes = xpress_abc();
    assert_eq!(
        ntdll_common::xpress_huff_decompress(&bytes, 360).unwrap(),
        b"ABC".repeat(120)
    );
    assert!(ntdll_common::xpress_huff_decompress(&bytes[..bytes.len() - 1], 360).is_none());
    assert!(ntdll_common::xpress_huff_decompress(&bytes, 359).is_none());
}

// ═══════════════════════════════════════════════════════════════════════
//  Compression: protect_to_rwx
// ═══════════════════════════════════════════════════════════════════════

#[test]
fn protect_to_rwx_readonly() {
    let (r, w, x) = ntdll_common::protect_to_rwx(PAGE_READONLY);
    assert!(r);
    assert!(!w);
    assert!(!x);
}

#[test]
fn protect_to_rwx_readwrite() {
    let (r, w, x) = ntdll_common::protect_to_rwx(PAGE_READWRITE);
    assert!(r);
    assert!(w);
    assert!(!x);
}

#[test]
fn protect_to_rwx_execute_read() {
    let (r, w, x) = ntdll_common::protect_to_rwx(PAGE_EXECUTE_READ);
    assert!(r);
    assert!(!w);
    assert!(x);
}

#[test]
fn protect_to_rwx_execute_readwrite() {
    let (r, w, x) = ntdll_common::protect_to_rwx(PAGE_EXECUTE_READWRITE);
    assert!(r);
    assert!(w);
    assert!(x);
}

#[test]
fn protect_to_rwx_execute_only() {
    let (r, w, x) = ntdll_common::protect_to_rwx(PAGE_EXECUTE);
    assert!(!r);
    assert!(!w);
    assert!(x);
}

#[test]
fn protect_to_rwx_none() {
    let (r, w, x) = ntdll_common::protect_to_rwx(0x00);
    assert!(!r);
    assert!(!w);
    assert!(!x);
}

#[test]
fn protect_to_rwx_writecopy() {
    let (r, w, x) = ntdll_common::protect_to_rwx(PAGE_WRITECOPY);
    assert!(r);
    assert!(w);
    assert!(!x);
}

#[test]
fn protect_to_rwx_execute_writecopy() {
    let (r, w, x) = ntdll_common::protect_to_rwx(PAGE_EXECUTE_WRITECOPY);
    assert!(r);
    assert!(w);
    assert!(x);
}

#[test]
fn crypt_lifecycle_64() {
    helpers::setup();
    let mut emu = emu64();

    let prov_addr = 0x100000u64;
    let buf_addr = 0x100100u64;
    emu.maps
        .create_map("crypt_io", 0x100000, 0x1000, Permission::READ_WRITE)
        .unwrap();

    let ret = helpers::call_winapi(
        &mut emu,
        Advapi32::CryptAcquireContextA,
        &[
            prov_addr,
            0,
            0,
            PROV_RSA_FULL.into(),
            CRYPT_VERIFYCONTEXT.into(),
        ],
    );
    assert_eq!(ret, 1, "CryptAcquireContextA must return TRUE");
    let hprov = emu.maps.read_qword(prov_addr).unwrap();
    assert_ne!(hprov, 0, "hProv must be non-zero");

    // CryptGenRandom(hProv, dwLen, pbBuffer)
    for i in 0..16u64 {
        emu.maps.write_byte(buf_addr + i, 0);
    }
    let ret = helpers::call_winapi(&mut emu, Advapi32::CryptGenRandom, &[hprov, 16, buf_addr]);
    assert_eq!(ret, 1, "CryptGenRandom must return TRUE");

    // CryptReleaseContext(hProv, dwFlags)
    let ret = helpers::call_winapi(&mut emu, Advapi32::CryptReleaseContext, &[hprov, 0]);
    assert_eq!(ret, 1, "CryptReleaseContext must return TRUE");
}

#[test]
fn crypt_hash_64() {
    helpers::setup();
    let mut emu = emu64();

    let prov_addr = 0x100000u64;
    let hash_addr = 0x100010u64;
    let data_addr = 0x100100u64;
    emu.maps
        .create_map("hash_io", 0x100000, 0x1000, Permission::READ_WRITE)
        .unwrap();

    let ret = helpers::call_winapi(
        &mut emu,
        Advapi32::CryptAcquireContextA,
        &[
            prov_addr,
            0,
            0,
            PROV_RSA_FULL.into(),
            CRYPT_VERIFYCONTEXT.into(),
        ],
    );
    assert_eq!(ret, 1);
    let hprov = emu.maps.read_qword(prov_addr).unwrap();

    let ret = helpers::call_winapi(
        &mut emu,
        Advapi32::CryptCreateHash,
        &[hprov, CALG_MD5 as u64, 0, 0, hash_addr],
    );
    assert_eq!(ret, 1, "CryptCreateHash must return TRUE");
    let hhash = emu.maps.read_qword(hash_addr).unwrap();
    assert_ne!(hhash, 0, "hHash must be non-zero");

    // CryptHashData(hHash, pbData, dwDataLen, dwFlags)
    emu.maps.write_string(data_addr, "hello world");
    let ret = helpers::call_winapi(
        &mut emu,
        Advapi32::CryptHashData,
        &[hhash, data_addr, 11, 0],
    );
    assert_eq!(ret, 1, "CryptHashData must return TRUE");
}

#[test]
fn rtl_decompress_buffer_rejects_null_buffers() {
    helpers::setup();
    for mut emu in [emu32(), emu64()] {
        let status = helpers::call_winapi(
            &mut emu,
            Ntdll::RtlDecompressBuffer,
            &[COMPRESSION_FORMAT_LZNT1 as u64, 0, 0, 0, 0, 0],
        );
        assert_eq!(status, STATUS_ACCESS_VIOLATION);
    }
}

#[test]
fn crypt_acquire_release_context() {
    helpers::setup();
    let mut emu = emu64();

    let out_addr = 0x100000u64;
    emu.maps
        .create_map("crypt", out_addr, 0x1000, Permission::READ_WRITE)
        .unwrap();

    let ret = helpers::call_winapi(
        &mut emu,
        Advapi32::CryptAcquireContextA,
        &[
            out_addr,
            0,
            0,
            PROV_RSA_FULL.into(),
            CRYPT_VERIFYCONTEXT.into(),
        ],
    );
    assert_eq!(ret, 1, "CryptAcquireContextA should return TRUE");

    let handle = emu.maps.read_qword(out_addr).unwrap();
    assert_ne!(handle, 0, "crypto handle should be non-zero");

    let ret = helpers::call_winapi(&mut emu, Advapi32::CryptReleaseContext, &[handle, 0]);
    assert_eq!(ret, 1, "CryptReleaseContext should return TRUE");
}

#[test]
fn invalid_random_provider_preserves_the_buffer() {
    for is64 in [false, true] {
        let (mut emu, buf) = prepare_winapi(is64);
        emu.maps.write_dword(buf, 0xa5a5a5a5);
        assert_eq!(
            call(
                &mut emu,
                "advapi32.dll",
                "CryptGenRandom",
                &[0x1234, 4, buf]
            ),
            0
        );
        assert_eq!(emu.maps.read_dword(buf), Some(0xa5a5a5a5));
    }
}

#[test]
fn crypt_gen_key() {
    helpers::setup();
    let mut emu = emu64();

    let key_out = 0x100000u64;
    emu.maps
        .create_map("genkey", key_out, 0x1000, Permission::READ_WRITE)
        .unwrap();

    // CryptGenKey(hProv, ALG_ID, flags, phKey)
    // phKey is r9 (4th arg)
    let provider_out = key_out + 16;
    assert_eq!(
        helpers::call_winapi(
            &mut emu,
            Advapi32::CryptAcquireContextW,
            &[provider_out, 0, 0, 1, 0]
        ),
        1
    );
    let provider = emu.maps.read_qword(provider_out).unwrap();
    let ret = helpers::call_winapi(
        &mut emu,
        Advapi32::CryptGenKey,
        &[provider, CALG_RC4 as u64, 0, key_out],
    );
    assert_eq!(ret, 1, "CryptGenKey should return TRUE");

    let key_handle = emu.maps.read_qword(key_out).unwrap();
    assert_ne!(key_handle, 0, "key handle should be non-zero");
}

#[test]
fn invalid_csp_handles_preserve_outputs_on_both_guest_widths() {
    for is64 in [false, true] {
        let (mut emu, data) = prepare_winapi(is64);
        let lib = "advapi32.dll";
        emu.maps.write_qword(data, u64::MAX);
        assert_eq!(
            call(
                &mut emu,
                lib,
                "CryptCreateHash",
                &[0, CALG_MD5.into(), 0, 0, data]
            ),
            0
        );
        assert_eq!(emu.maps.read_qword(data), Some(u64::MAX));
        let length = data + 8;
        emu.maps.write_dword(length, 4);
        assert_eq!(
            call(
                &mut emu,
                lib,
                "CryptEncrypt",
                &[0, 0, 1, 0, data, length, 4]
            ),
            0
        );
        assert_eq!(
            call(&mut emu, lib, "CryptDecrypt", &[0, 0, 1, 0, data, length]),
            0
        );
        assert_eq!(emu.maps.read_qword(data), Some(u64::MAX));
        assert_eq!(emu.maps.read_dword(length), Some(4));
    }
}

#[test]
fn random_providers_validate_handle_width_and_fill_only_the_guest_buffer() {
    let mut sequences = Vec::new();
    for is64 in [false, true] {
        let (mut emu, data) = prepare_winapi(is64);
        emu.set_seed(101);
        let handle = data + 96;
        let buffer = data + 128;
        emu.maps.write_wide_string(data, "RNG");
        assert_eq!(
            call(
                &mut emu,
                "bcrypt.dll",
                "BCryptOpenAlgorithmProvider",
                &[handle, data, 0, 0]
            ),
            STATUS_SUCCESS
        );
        let rng = read_pointer(&emu, handle).unwrap();
        assert_ne!(rng, 0);
        emu.maps.fill_range(buffer, 0xa5, 24);
        let mut outputs = Vec::new();
        for (provider, flags) in [
            (rng, 0),
            (0, BCRYPT_USE_SYSTEM_PREFERRED_RNG),
            (BCRYPT_RNG_ALG_HANDLE, 0),
        ] {
            // The size and flags are ULONG even in a 64-bit register.
            let size = if is64 { 1 << 32 | 13 } else { 13 };
            assert_eq!(
                call(
                    &mut emu,
                    "bcrypt.dll",
                    "BCryptGenRandom",
                    &[provider, buffer, size, flags.into()]
                ),
                STATUS_SUCCESS
            );
            outputs.push(emu.maps.read_bytes(buffer, 13).into_owned());
            assert_eq!(emu.maps.read_byte(buffer + 13), Some(0xa5));
        }
        assert_eq!(
            call(
                &mut emu,
                "bcryptprimitives.dll",
                "ProcessPrng",
                &[buffer, 13]
            ),
            1
        );
        outputs.push(emu.maps.read_bytes(buffer, 13).into_owned());
        let length = if is64 { (1 << 32) | 13 } else { 13 };
        for provider in ["advapi32.dll", "cryptbase.dll"] {
            assert_eq!(
                call(&mut emu, provider, "SystemFunction036", &[buffer, length]),
                1
            );
            outputs.push(emu.maps.read_bytes(buffer, 13).into_owned());
            assert_eq!(emu.maps.read_byte(buffer + 13), Some(0xa5));
            assert_eq!(call(&mut emu, provider, "SystemFunction036", &[0, 13]), 0);
        }
        assert!(outputs.windows(2).all(|pair| pair[0] != pair[1]));
        assert_eq!(
            call(
                &mut emu,
                "bcrypt.dll",
                "BCryptCloseAlgorithmProvider",
                &[rng, 0]
            ),
            STATUS_SUCCESS
        );
        assert_eq!(
            call(
                &mut emu,
                "bcrypt.dll",
                "BCryptGenRandom",
                &[rng, buffer, 13, 0]
            ),
            STATUS_INVALID_HANDLE
        );
        assert_eq!(
            call(
                &mut emu,
                "bcrypt.dll",
                "BCryptGenRandom",
                &[0, 0, 13, BCRYPT_USE_SYSTEM_PREFERRED_RNG.into()]
            ),
            STATUS_INVALID_PARAMETER
        );
        assert_eq!(
            emu.maps.read_bytes(buffer, 13).as_ref(),
            outputs.last().unwrap()
        );
        sequences.push(outputs);
    }
    assert_eq!(sequences[0], sequences[1]);
}

#[test]
fn crypt_memory_realloc_preserves_bytes_and_free_releases_the_allocation() {
    let dll = "crypt32.dll";
    for is64 in [false, true] {
        let (mut emu, _) = prepare_winapi(is64);
        let buffer = call(&mut emu, dll, "CryptMemAlloc", &[8]);
        assert_ne!(buffer, 0);
        assert!(emu.maps.write_bytes(buffer, b"contents"));
        let resized = call(&mut emu, dll, "CryptMemRealloc", &[buffer, 32]);
        assert_ne!(resized, 0);
        assert_eq!(&*emu.maps.read_bytes(resized, 8), b"contents");
        assert_eq!(
            call(
                &mut emu,
                dll,
                "CryptMemRealloc",
                &[resized, u32::MAX.into()]
            ),
            0
        );
        assert_eq!(&*emu.maps.read_bytes(resized, 8), b"contents");
        call(&mut emu, dll, "CryptMemFree", &[resized]);
        assert_eq!(heap_allocation_size(&emu, resized), None);
    }
}

#[test]
fn unsupported_digest_calls_preserve_context_and_have_no_return_value() {
    for is64 in [false, true] {
        let (mut emu, context) = prepare_winapi(is64);
        for mode in [ApiMode::SimulateFail, ApiMode::SimulateSuccess] {
            emu.set_api_mode(mode);
            assert!(emu.maps.write_bytes(context, &[0xa5; 32]));
            for dll in ["advapi32.dll", "ntdll.dll"] {
                for (api, args) in [
                    ("MD4Init", &[context][..]),
                    ("MD5Update", &[context, context + 16, 8][..]),
                ] {
                    emu.regs_mut().rax = 123;
                    call(&mut emu, dll, api, args);
                    assert_eq!(emu.api_policy.last_outcome.as_ref().unwrap().result, None);
                    assert_eq!(emu.regs().rax, 123);
                    assert_eq!(&*emu.maps.read_bytes(context, 32), &[0xa5; 32]);
                }
            }
        }
    }
}

#[test]
fn bcrypt_provider_accepts_cbc_and_rejects_an_unmodeled_mode() {
    let (mut emu, data) = prepare_winapi(true);
    let name = data + 0x40;
    let value = data + 0x80;
    emu.maps.write_wide_string(name, "AES");
    assert_eq!(
        call(
            &mut emu,
            "bcrypt.dll",
            "BCryptOpenAlgorithmProvider",
            &[data, name, 0, 0]
        ),
        STATUS_SUCCESS
    );
    let provider = memory::read_pointer(&emu, data).unwrap();
    emu.maps.write_wide_string(name, "ChainingMode");
    for (mode, expected) in [
        ("ChainingModeGCM", STATUS_NOT_SUPPORTED),
        ("ChainingModeCBC", STATUS_SUCCESS),
    ] {
        emu.maps.write_wide_string(value, mode);
        let bytes = 2 * (mode.len() as u64 + 1);
        assert_eq!(
            call(
                &mut emu,
                "bcrypt.dll",
                "BCryptSetProperty",
                &[provider, name, value, bytes, 0]
            ),
            expected
        );
    }
}

#[test]
fn bcrypt_hmac_stream_and_single_call_match_rfc4231() {
    // RFC 4231, test case 1.
    let expected = [
        0xb0, 0x34, 0x4c, 0x61, 0xd8, 0xdb, 0x38, 0x53, 0x5c, 0xa8, 0xaf, 0xce, 0xaf, 0x0b, 0xf1,
        0x2b, 0x88, 0x1d, 0xc2, 0x00, 0xc9, 0x83, 0x3d, 0xa7, 0x26, 0xe9, 0x37, 0x6c, 0x2e, 0x32,
        0xcf, 0xf7,
    ];
    for is64 in [false, true] {
        let (mut emu, data) = prepare_winapi(is64);
        let key = data + 0x40;
        let message = data + 0x80;
        let output = data + 0xc0;
        emu.maps.fill_range(key, 0x0b, 20);
        emu.maps.write_bytes(message, b"Hi There");
        emu.maps.write_wide_string(data + 0x100, "SHA256");
        let bcrypt = |emu: &mut _, api: &str, args: &[u64]| call(emu, "bcrypt.dll", api, args);
        assert_eq!(
            bcrypt(
                &mut emu,
                "BCryptOpenAlgorithmProvider",
                &[data, data + 0x100, 0, BCRYPT_ALG_HANDLE_HMAC_FLAG as u64]
            ),
            STATUS_SUCCESS
        );
        let provider = memory::read_pointer(&emu, data).unwrap();
        assert_eq!(
            bcrypt(
                &mut emu,
                "BCryptCreateHash",
                &[provider, data, 0, 0, 0, 20, 0]
            ),
            STATUS_INVALID_PARAMETER
        );
        assert_eq!(memory::read_pointer(&emu, data), Some(provider));
        assert_eq!(
            bcrypt(
                &mut emu,
                "BCryptCreateHash",
                &[provider, data, 0, 0, key, 20, 0]
            ),
            STATUS_SUCCESS
        );
        let hash = memory::read_pointer(&emu, data).unwrap();
        assert_eq!(
            bcrypt(&mut emu, "BCryptHashData", &[hash, message, 3, 0]),
            STATUS_SUCCESS
        );
        let mut restored = roundtrip_snapshot(&emu);
        assert_eq!(
            bcrypt(&mut restored, "BCryptHashData", &[hash, message + 3, 5, 0]),
            STATUS_SUCCESS
        );
        assert_eq!(
            bcrypt(&mut restored, "BCryptFinishHash", &[hash, output, 32, 0]),
            STATUS_SUCCESS
        );
        assert_eq!(restored.maps.read_bytes(output, 32).as_ref(), expected);
        assert_eq!(
            bcrypt(
                &mut emu,
                "BCryptHash",
                &[
                    BCRYPT_HMAC_SHA256_ALG_HANDLE,
                    key,
                    20,
                    message,
                    8,
                    output,
                    32
                ]
            ),
            STATUS_SUCCESS
        );
        assert_eq!(emu.maps.read_bytes(output, 32).as_ref(), expected);
    }
}

#[test]
fn bcrypt_hashes_validate_outputs_and_preserve_state_for_retry() {
    let call = |emu: &mut _, api: &str, args: &[u64]| {
        helpers::call_winapi_export(emu, "bcrypt.dll", api, args)
    };
    let empty_md5 = [
        0xd4, 0x1d, 0x8c, 0xd9, 0x8f, 0x00, 0xb2, 0x04, 0xe9, 0x80, 0x09, 0x98, 0xec, 0xf8, 0x42,
        0x7e,
    ];
    for is64 in [false, true] {
        let (mut emu, data) = prepare_winapi(is64);
        let output = data + 0x40;
        assert_eq!(
            call(
                &mut emu,
                "BCryptCreateHash",
                &[BCRYPT_MD5_ALG_HANDLE, data, 0, 0, 0, 0, 0]
            ),
            STATUS_SUCCESS
        );
        let handle = memory::read_pointer(&emu, data).unwrap();
        assert_eq!(
            call(&mut emu, "BCryptHashData", &[handle, 0, 1, 0]),
            STATUS_INVALID_PARAMETER
        );
        emu.maps.fill_range(output, 0xab, 17);
        assert_eq!(
            call(&mut emu, "BCryptFinishHash", &[handle, output, 15, 0]),
            STATUS_INVALID_PARAMETER
        );
        assert_eq!(emu.maps.read_byte(output), Some(0xab));
        assert_eq!(
            call(&mut emu, "BCryptFinishHash", &[handle, output, 16, 0]),
            STATUS_SUCCESS
        );
        assert_eq!(emu.maps.read_bytes(output, 16).as_ref(), empty_md5);
        assert_eq!(emu.maps.read_byte(output + 16), Some(0xab));
        assert_eq!(
            call(&mut emu, "BCryptHashData", &[handle, 0, 0, 0]),
            STATUS_INVALID_HANDLE
        );
        assert_eq!(
            call(&mut emu, "BCryptDestroyHash", &[handle]),
            STATUS_SUCCESS
        );
        assert_eq!(
            call(&mut emu, "BCryptDestroyHash", &[handle]),
            STATUS_INVALID_HANDLE
        );
        emu.maps.fill_range(output, 0xab, 16);
        assert_eq!(
            call(
                &mut emu,
                "BCryptHash",
                &[BCRYPT_MD5_ALG_HANDLE, 0, 0, 0, 0, output, 16]
            ),
            STATUS_SUCCESS
        );
        assert_eq!(emu.maps.read_bytes(output, 16).as_ref(), empty_md5);
    }
}

#[test]
fn cng_derivation_and_cipher_use_guest_buffers_and_x86_slots() {
    let call = |emu: &mut _, api: &str, args: &[u64]| {
        helpers::call_winapi_export(emu, "bcrypt.dll", api, args)
    };
    for is64 in [false, true] {
        let (mut emu, data) = prepare_winapi(is64);
        let key_out = data + 32;
        let output = data + 96;
        let size_out = output + 48;
        emu.maps.write_bytes(data, b"passwordsalt");
        let mut args = vec![BCRYPT_HMAC_SHA1_ALG_HANDLE, data, 8, data + 8, 4, 1];
        if !is64 {
            args.push(0);
        }
        args.extend([output, 20, 0]);
        assert_eq!(
            call(&mut emu, "BCryptDeriveKeyPBKDF2", &args),
            STATUS_SUCCESS
        );
        assert_eq!(
            emu.maps.read_bytes(output, 20).as_ref(),
            [
                0x0c, 0x60, 0xc8, 0x0f, 0x96, 0x1f, 0x0e, 0x71, 0xf3, 0xa9, 0xb5, 0x24, 0xaf, 0x60,
                0x12, 0x06, 0x2f, 0xe0, 0x37, 0xa6
            ]
        );
        emu.maps.fill_range(data, 0, 16);
        assert_eq!(
            call(
                &mut emu,
                "BCryptGenerateSymmetricKey",
                &[BCRYPT_AES_CBC_ALG_HANDLE, key_out, 0, 0, data, 16, 0]
            ),
            STATUS_SUCCESS
        );
        let key = memory::read_pointer(&emu, key_out).unwrap();
        assert_eq!(
            call(
                &mut emu,
                "BCryptEncrypt",
                &[key, data, 16, 0, 0, 0, output, 16, size_out, 0]
            ),
            STATUS_SUCCESS
        );
        assert_eq!(
            emu.maps.read_bytes(output, 16).as_ref(),
            [
                0x66, 0xe9, 0x4b, 0xd4, 0xef, 0x8a, 0x2c, 0x3b, 0x88, 0x4c, 0xfa, 0x59, 0xca, 0x34,
                0x2b, 0x2e
            ]
        );
        assert_eq!(call(&mut emu, "BCryptDestroyKey", &[key]), STATUS_SUCCESS);
    }
}

#[test]
fn data_protection_roundtrip_uses_local_allocations_and_rejects_truncated_input() {
    let call = |emu: &mut _, api: &str, args: &[u64]| {
        helpers::call_winapi_export(emu, "crypt32.dll", api, args)
    };
    for is64 in [false, true] {
        let (mut emu, input) = prepare_winapi(is64);
        let width = pointer_size(&emu);
        let protected = input + 32;
        let output = input + 64;
        let text = input + 96;
        emu.maps.write_bytes(text, b"data");
        emu.maps.write_dword(input, 4);
        write_pointer(&mut emu, input + width, text);
        assert_eq!(
            call(
                &mut emu,
                "CryptProtectData",
                &[input, 0, 0, 0, 0, 0, protected]
            ),
            1
        );
        assert_eq!(
            call(
                &mut emu,
                "CryptUnprotectData",
                &[protected, 0, 0, 0, 0, 0, output]
            ),
            1
        );
        let recovered = read_pointer(&emu, output + width).unwrap();
        assert_eq!(emu.maps.read_bytes(recovered, 4).as_ref(), b"data");
        assert_eq!(
            helpers::call_winapi_export(&mut emu, "kernel32.dll", "LocalFree", &[recovered]),
            0
        );
        let envelope = read_pointer(&emu, protected + width).unwrap();
        emu.maps.write_byte(envelope, 0);
        assert_eq!(
            call(
                &mut emu,
                "CryptUnprotectData",
                &[protected, 0, 0, 0, 0, 0, output]
            ),
            0
        );
        assert_eq!(
            helpers::call_winapi_export(&mut emu, "kernel32.dll", "LocalFree", &[envelope]),
            0
        );
    }
}

#[test]
fn csp_enumeration_distinguishes_providers_from_types() {
    const RSA_FULL: &str = "RSA Full (Signature and Key Exchange)";
    const UNTOUCHED: u32 = u32::MAX;

    for is64 in [false, true] {
        let (mut emu, kind) = prepare_winapi(is64);
        let size = kind + size_of::<u32>() as u64;
        let output = size + size_of::<u32>() as u64;
        for (api, names) in [
            ("CryptEnumProviderTypesA", &[RSA_FULL][..]),
            ("CryptEnumProviderTypesW", &[RSA_FULL][..]),
            ("CryptEnumProvidersA", &[MS_DEF_PROV, MS_STRONG_PROV][..]),
            ("CryptEnumProvidersW", &[MS_DEF_PROV, MS_STRONG_PROV][..]),
        ] {
            let wide = api.ends_with('W');
            for (index, &name) in names.iter().enumerate() {
                let mut args = [index as u64, 0, 0, kind, 0, size];
                assert_eq!(call(&mut emu, "advapi32.dll", api, &args), 1, "{api}");
                let bytes = (name.len() + 1) * if wide { 2 } else { 1 };
                assert_eq!(emu.maps.read_dword(size), Some(bytes as u32));
                assert_eq!(emu.maps.read_dword(kind), Some(PROV_RSA_FULL));
                args[4] = output;
                assert_eq!(call(&mut emu, "advapi32.dll", api, &args), 1, "{api}");
                assert_eq!(strings::read_text(&emu, output, wide), name);
            }

            emu.maps.write_dword(kind, UNTOUCHED);
            emu.maps.write_dword(size, UNTOUCHED);
            let end = [names.len() as u64, 0, 0, kind, output, size];
            assert_eq!(call(&mut emu, "advapi32.dll", api, &end), 0, "{api}");
            assert_eq!(emu.get_last_error(), ERROR_NO_MORE_ITEMS);
            assert_eq!(emu.maps.read_dword(kind), Some(UNTOUCHED));
            assert_eq!(emu.maps.read_dword(size), Some(UNTOUCHED));
        }

        for api in ["CryptGetDefaultProviderA", "CryptGetDefaultProviderW"] {
            let mut args = [PROV_RSA_FULL as u64, 0, 0, 0, size];
            assert_eq!(call(&mut emu, "advapi32.dll", api, &args), 1);
            args[3] = output;
            assert_eq!(call(&mut emu, "advapi32.dll", api, &args), 1);
            assert_eq!(
                strings::read_text(&emu, output, api.ends_with('W')),
                MS_STRONG_PROV
            );
        }
    }
}

#[test]
fn csp_rc4_continues_nonfinal_calls_and_resets_after_final() {
    // Windows CryptoAPI, PROV_RSA_FULL, MD5("abc"), 16 zero bytes.
    const BASE: [u8; 16] = [
        0x7c, 0xd2, 0xe8, 0xeb, 0x6b, 0x58, 0xc5, 0xd6, 0x2a, 0xe7, 0x73, 0xa0, 0xe2, 0x8b, 0x58,
        0x55,
    ];
    const DEFAULT: [u8; 16] = [
        0x2b, 0xe4, 0xe9, 0xc0, 0x30, 0x84, 0x82, 0xea, 0x75, 0xae, 0x55, 0x12, 0x93, 0xfb, 0xbd,
        0xad,
    ];
    for is64 in [false, true] {
        let (mut emu, out) = prepare_winapi(is64);
        let size = out + 16;
        let data = out + 32;
        let name = out + 128;
        emu.maps.write_string(name, MS_DEF_PROV);
        let invoke = |emu: &mut Emu, api, args: &[u64]| {
            assert_eq!(
                call(emu, "advapi32.dll", api, args),
                1,
                "{api} on is64={is64}"
            );
        };
        for (provider_name, expected) in [(0, DEFAULT), (name, BASE)] {
            invoke(
                &mut emu,
                "CryptAcquireContextA",
                &[
                    out,
                    0,
                    provider_name,
                    PROV_RSA_FULL as u64,
                    CRYPT_VERIFYCONTEXT as u64,
                ],
            );
            let provider = read_pointer(&emu, out).unwrap();
            invoke(
                &mut emu,
                "CryptCreateHash",
                &[provider, CALG_MD5 as u64, 0, 0, out],
            );
            let hash = read_pointer(&emu, out).unwrap();
            assert!(emu.maps.write_bytes(data, b"abc"));
            invoke(&mut emu, "CryptHashData", &[hash, data, 3, 0]);
            invoke(
                &mut emu,
                "CryptDeriveKey",
                &[provider, CALG_RC4 as u64, hash, 0, out],
            );
            let key = read_pointer(&emu, out).unwrap();
            invoke(&mut emu, "CryptDestroyHash", &[hash]);
            assert!(emu.maps.write_bytes(data, &[0; 16]));
            assert!(emu.maps.write_dword(size, 4));
            invoke(&mut emu, "CryptEncrypt", &[key, 0, 0, 0, data, size, 4]);
            emu = roundtrip_snapshot(&emu);
            assert!(emu.maps.write_dword(size, 12));
            invoke(
                &mut emu,
                "CryptEncrypt",
                &[key, 0, 1, 0, data + 4, size, 12],
            );
            assert_eq!(emu.maps.read_bytes(data, 16).as_ref(), expected);
            assert!(emu.maps.write_dword(size, 16));
            invoke(&mut emu, "CryptDecrypt", &[key, 0, 1, 0, data, size]);
            assert_eq!(emu.maps.read_bytes(data, 16).as_ref(), [0; 16]);
        }
    }
}

#[test]
fn csp_operations_reject_cng_hashes_and_keys() {
    for is64 in [false, true] {
        let (mut emu, buffer) = prepare_winapi(is64);
        let handle_out = buffer + 32;
        let size = buffer + 48;
        emu.maps.write_bytes(buffer, b"hello");
        assert_eq!(
            call(
                &mut emu,
                "bcrypt.dll",
                "BCryptCreateHash",
                &[BCRYPT_MD5_ALG_HANDLE, handle_out, 0, 0, 0, 0, 0]
            ),
            STATUS_SUCCESS
        );
        let hash = read_pointer(&emu, handle_out).unwrap();
        assert_eq!(
            call(
                &mut emu,
                "bcrypt.dll",
                "BCryptGenerateSymmetricKey",
                &[BCRYPT_RC4_ALG_HANDLE, handle_out, 0, 0, buffer, 5, 0]
            ),
            STATUS_SUCCESS
        );
        let key = read_pointer(&emu, handle_out).unwrap();

        for dll in ["advapi32.dll", "crypt32.dll"] {
            assert_eq!(
                call(&mut emu, dll, "CryptHashData", &[hash, buffer, 5, 0]),
                0
            );
            assert_eq!(emu.get_last_error(), NTE_BAD_HASH);
            emu.maps.write_dword(size, 5);
            let args = [key, 0, 1, 0, buffer, size, 5];
            for (api, args) in [
                ("CryptEncrypt", args.as_slice()),
                ("CryptDecrypt", &args[..6]),
            ] {
                assert_eq!(call(&mut emu, dll, api, args), 0);
                assert_eq!(emu.get_last_error(), NTE_BAD_KEY);
                assert_eq!(emu.maps.read_bytes(buffer, 5).as_ref(), b"hello");
                assert_eq!(emu.maps.read_dword(size), Some(5));
            }
        }

        assert_eq!(
            call(
                &mut emu,
                "bcrypt.dll",
                "BCryptFinishHash",
                &[hash, buffer, 16, 0]
            ),
            STATUS_SUCCESS
        );
        assert_eq!(
            emu.maps.read_bytes(buffer, 16).as_ref(),
            &md5::compute([]).0
        );
        assert_eq!(
            call(&mut emu, "bcrypt.dll", "BCryptDestroyHash", &[hash]),
            STATUS_SUCCESS
        );
        assert_eq!(
            call(&mut emu, "bcrypt.dll", "BCryptDestroyKey", &[key]),
            STATUS_SUCCESS
        );
    }
}

#[test]
fn historical_crypt32_hash_aliases_share_provider_state_with_advapi32() {
    for is64 in [false, true] {
        let (mut emu, data) = prepare_winapi(is64);
        assert_eq!(
            call(
                &mut emu,
                "advapi32.dll",
                "CryptAcquireContextA",
                &[data, 0, 0, PROV_RSA_FULL as u64, CRYPT_VERIFYCONTEXT as u64]
            ),
            1
        );
        let provider = memory::read_pointer(&emu, data).unwrap();
        assert_eq!(
            call(
                &mut emu,
                "crypt32.dll",
                "CryptCreateHash",
                &[provider, u64::from(CALG_MD5), 0, 0, data]
            ),
            1
        );
        let hash = memory::read_pointer(&emu, data).unwrap();
        emu.maps.write_bytes(data, b"a");
        assert_eq!(
            call(
                &mut emu,
                "advapi32.dll",
                "CryptHashData",
                &[hash, data, 1, 0]
            ),
            1
        );
        emu.maps.write_dword(data, 16);
        assert_eq!(
            call(
                &mut emu,
                "crypt32.dll",
                "CryptGetHashParam",
                &[hash, u64::from(HP_HASHVAL), data + 16, data, 0]
            ),
            1
        );
        assert_eq!(
            emu.maps.read_bytes(data + 16, 16).as_ref(),
            &md5::compute(b"a").0
        );
        assert_eq!(
            call(&mut emu, "crypt32.dll", "CryptDestroyHash", &[hash]),
            1
        );
        assert_eq!(
            call(
                &mut emu,
                "advapi32.dll",
                "CryptReleaseContext",
                &[provider, 0]
            ),
            1
        );
    }
}

#[test]
fn csp_plaintext_blob_and_duplicated_key_preserve_material_on_both_guests() {
    let dll = "advapi32.dll";
    for is64 in [false, true] {
        let (mut emu, base) = prepare_winapi(is64);
        let output = base + 64;
        let size = base + 80;
        let copy_out = base + 96;
        assert_eq!(
            call(
                &mut emu,
                dll,
                "CryptAcquireContextW",
                &[
                    output,
                    0,
                    0,
                    u64::from(PROV_RSA_FULL),
                    u64::from(CRYPT_VERIFYCONTEXT)
                ]
            ),
            1
        );
        let provider = read_pointer(&emu, output).unwrap();
        let key_bytes = b"abcde";
        let mut blob = vec![PLAINTEXTKEYBLOB, 2, 0, 0];
        blob.extend(CALG_RC4.to_le_bytes());
        blob.extend((key_bytes.len() as u32).to_le_bytes());
        blob.extend(key_bytes);
        emu.maps.write_bytes(base, &blob);
        for flags in [0, CRYPT_EXPORTABLE] {
            assert_eq!(
                call(
                    &mut emu,
                    dll,
                    "CryptImportKey",
                    &[
                        provider,
                        base,
                        blob.len() as u64,
                        0,
                        u64::from(flags),
                        output
                    ]
                ),
                1
            );
            let original = read_pointer(&emu, output).unwrap();
            for (parameter, expected) in [
                (KP_ALGID, CALG_RC4),
                (KP_KEYLEN, (key_bytes.len() * 8) as u32),
            ] {
                emu.maps.write_dword(size, 4);
                assert_eq!(
                    call(
                        &mut emu,
                        dll,
                        "CryptGetKeyParam",
                        &[original, u64::from(parameter), copy_out, size, 0]
                    ),
                    1
                );
                assert_eq!(emu.maps.read_dword(copy_out), Some(expected));
            }
            assert_eq!(
                call(
                    &mut emu,
                    dll,
                    "CryptDuplicateKey",
                    &[original, 0, 0, copy_out]
                ),
                1
            );
            let copy = read_pointer(&emu, copy_out).unwrap();
            assert_ne!(original, copy);
            assert_eq!(call(&mut emu, dll, "CryptDestroyKey", &[original]), 1);
            let storage = base + 128;
            emu.maps.write_bytes(storage, &[0x5a; 32]);
            emu.maps.write_dword(size, 1);
            let args = [copy, 0, u64::from(PLAINTEXTKEYBLOB), 0, storage, size];
            assert_eq!(call(&mut emu, dll, "CryptExportKey", &args), 0);
            assert_eq!(emu.maps.read_byte(storage), Some(0x5a));
            if flags == 0 {
                assert_eq!(emu.get_last_error(), NTE_BAD_KEY_STATE);
            } else {
                assert_eq!(emu.get_last_error(), ERROR_MORE_DATA);
                assert_eq!(emu.maps.read_dword(size), Some(blob.len() as u32));
                assert_eq!(call(&mut emu, dll, "CryptExportKey", &args), 1);
                assert_eq!(
                    &*emu.maps.try_read_bytes(storage, blob.len()).unwrap(),
                    blob.as_slice()
                );
                assert_eq!(emu.maps.read_byte(storage + blob.len() as u64), Some(0x5a));
            }
            assert_eq!(call(&mut emu, dll, "CryptDestroyKey", &[copy]), 1);
        }
        assert_eq!(
            call(&mut emu, dll, "CryptReleaseContext", &[provider, 0]),
            1
        );
    }
}

#[test]
fn crypto_snapshots_preserve_partial_blocks_and_fork_object_lifetimes() {
    let dll = "bcrypt.dll";
    let prefix = [0x5a; 79];
    for (algorithm, size) in [
        (BCRYPT_MD5_ALG_HANDLE, 16),
        (BCRYPT_SHA1_ALG_HANDLE, 20),
        (BCRYPT_SHA256_ALG_HANDLE, 32),
    ] {
        let (mut original, buffer) = prepare_winapi(true);
        let (mut other, _) = prepare_winapi(true);
        assert_eq!(
            call(
                &mut original,
                dll,
                "BCryptCreateHash",
                &[algorithm, buffer, 0, 0, 0, 0, 0]
            ),
            STATUS_SUCCESS
        );
        let hash = memory::read_pointer(&original, buffer).unwrap();
        original.maps.write_bytes(buffer, &prefix);
        assert_eq!(
            call(
                &mut original,
                dll,
                "BCryptHashData",
                &[hash, buffer, prefix.len() as u64, 0]
            ),
            STATUS_SUCCESS
        );
        assert_eq!(
            call(&mut other, dll, "BCryptDestroyHash", &[hash]),
            STATUS_INVALID_HANDLE
        );

        let mut restored = roundtrip_snapshot(&original);
        let digest = |emu: &mut Emu, tail: u8| {
            emu.maps.write_byte(buffer, tail);
            assert_eq!(
                call(emu, dll, "BCryptHashData", &[hash, buffer, 1, 0]),
                STATUS_SUCCESS
            );
            assert_eq!(
                call(emu, dll, "BCryptFinishHash", &[hash, buffer, size, 0]),
                STATUS_SUCCESS
            );
            assert_eq!(call(emu, dll, "BCryptDestroyHash", &[hash]), STATUS_SUCCESS);
            emu.maps.read_bytes(buffer, size as usize).to_vec()
        };
        assert_eq!(digest(&mut original, 1), digest(&mut restored, 1));
    }
}

#[test]
fn certificate_stores_and_csp_providers_belong_to_the_restored_guest() {
    let (mut original, buffer) = prepare_winapi(false);
    let (mut other, _) = prepare_winapi(false);
    let store = call(
        &mut original,
        "crypt32.dll",
        "CertOpenStore",
        &[CERT_STORE_PROV_MEMORY, 0, 0, 0, 0],
    );
    assert_ne!(store, 0);
    assert_eq!(
        call(
            &mut original,
            "advapi32.dll",
            "CryptAcquireContextA",
            &[
                buffer,
                0,
                0,
                PROV_RSA_FULL.into(),
                CRYPT_VERIFYCONTEXT.into()
            ]
        ),
        1
    );
    let provider = memory::read_pointer(&original, buffer).unwrap();
    assert_eq!(
        call(
            &mut original,
            "advapi32.dll",
            "CryptGenKey",
            &[provider, CALG_RC4.into(), CRYPT_EXPORTABLE.into(), buffer]
        ),
        1
    );
    let key = memory::read_pointer(&original, buffer).unwrap();
    let mut restored = roundtrip_snapshot(&original);

    for (dll, api, args) in [
        ("crypt32.dll", "CertCloseStore", &[store, 0][..]),
        ("advapi32.dll", "CryptDestroyKey", &[key][..]),
        ("advapi32.dll", "CryptReleaseContext", &[provider, 0][..]),
    ] {
        assert_eq!(call(&mut other, dll, api, args), 0);
        assert_eq!(call(&mut original, dll, api, args), 1);
        assert_eq!(call(&mut restored, dll, api, args), 1);
    }
}
