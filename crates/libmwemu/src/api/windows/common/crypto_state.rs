use aes::cipher::{BlockDecrypt, BlockEncrypt, KeyInit};
use aes::{Aes128, Aes256};
use des::{Des, TdesEde3};
use md5_digest::Md5;
use serde::{Deserialize, Serialize};
use sha1::Sha1;
use sha2::digest::block_api::{Block, BlockSizeUser};
use sha2::digest::common::hazmat::SerializableState;
use sha2::{Digest as Sha2Digest, Sha256};
use std::collections::BTreeMap;

use crate::windows::constants::crypto::{
    CALG_3DES, CALG_AES_128, CALG_AES_256, CALG_DES, CALG_MD5, CALG_RC4, CALG_SHA_256, CALG_SHA1,
    HP_ALGID, HP_HASHSIZE, HP_HASHVAL, KP_ALGID, KP_BLOCKLEN, KP_KEYLEN, KP_SALT, MS_DEF_PROV,
    MS_STRONG_PROV, PROV_RSA_FULL, RC4_BASE_KEY_BYTES, RC4_STRONG_KEY_BYTES,
};

pub(crate) const DEFAULT_CSP_NAME: &str = MS_STRONG_PROV;
pub(crate) const CSP_PROVIDERS: &[(u32, &str)] = &[
    (PROV_RSA_FULL, MS_DEF_PROV),
    (PROV_RSA_FULL, MS_STRONG_PROV),
];

#[derive(Clone, Serialize, Deserialize)]
enum HashState {
    Md5(#[serde(with = "digest_state")] Md5),
    Sha1(#[serde(with = "digest_state")] Sha1),
    Sha256(#[serde(with = "digest_state")] Sha256),
    HmacMd5(HmacState<Md5>),
    HmacSha1(HmacState<Sha1>),
    HmacSha256(HmacState<Sha256>),
}

// Keep both RustCrypto contexts so snapshots can resume a streamed HMAC
// without retaining the message or the original key.
#[derive(Clone, Serialize, Deserialize)]
#[serde(bound = "")]
struct HmacState<D: SerializableState> {
    #[serde(with = "digest_state")]
    inner: D,
    #[serde(with = "digest_state")]
    outer: D,
}

impl<D> HmacState<D>
where
    D: Sha2Digest + Clone + SerializableState + BlockSizeUser,
{
    fn new(key: &[u8]) -> Self {
        // RFC 2104, section 2.
        const IPAD: u8 = 0x36;
        const OPAD: u8 = 0x5c;
        let mut block = Block::<D>::default();
        let digest;
        let key = if key.len() > block.len() {
            digest = D::digest(key);
            digest.as_slice()
        } else {
            key
        };
        block[..key.len()].copy_from_slice(key);
        for byte in &mut block {
            *byte ^= IPAD;
        }
        let inner = D::new_with_prefix(&block);
        for byte in &mut block {
            *byte ^= IPAD ^ OPAD;
        }
        let outer = D::new_with_prefix(&block);
        Self { inner, outer }
    }

    fn digest(&self) -> Vec<u8> {
        self.outer
            .clone()
            .chain_update(self.inner.clone().finalize())
            .finalize()
            .to_vec()
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct CryptoHash {
    alg_id: u32,
    state: HashState,
    finalized: Option<Vec<u8>>,
}

#[derive(Clone, Serialize, Deserialize)]
struct CryptoKey {
    alg_id: u32,
    exportable: bool,
    key_data: Vec<u8>,
    salt: Vec<u8>,
    stream: Option<Rc4Stream>,
}

mod digest_state {
    use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error};
    use sha2::digest::common::hazmat::{SerializableState, SerializedState};

    pub(super) fn serialize<T: SerializableState, S: Serializer>(
        state: &T,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        state.serialize().as_slice().serialize(serializer)
    }

    pub(super) fn deserialize<'de, T: SerializableState, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<T, D::Error> {
        let bytes = Vec::<u8>::deserialize(deserializer)?;
        let state = SerializedState::<T>::try_from(bytes.as_slice()).map_err(D::Error::custom)?;
        T::deserialize(&state).map_err(D::Error::custom)
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub(crate) struct CryptoStore {
    names: BTreeMap<u64, String>,
    hashes: BTreeMap<u64, CryptoHash>,
    keys: BTreeMap<u64, CryptoKey>,
}

impl CryptoStore {
    pub(crate) fn open(&mut self, name: impl Into<String>) -> u64 {
        // Pseudo-algorithm handles have the low bit set.
        let handle = self.names.last_key_value().map_or(4, |(last, _)| last + 4);
        self.names.insert(handle, name.into());
        handle
    }

    pub(crate) fn name(&self, handle: u64) -> &str {
        self.names.get(&handle).map_or("", String::as_str)
    }

    pub(crate) fn provider(&self, handle: u64) -> Option<&'static str> {
        let name = self.name(handle);
        CSP_PROVIDERS
            .iter()
            .find_map(|&(_, candidate)| (candidate == name).then_some(candidate))
    }

    pub(crate) fn rc4_key_bytes(&self, provider: u64) -> Option<usize> {
        match self.provider(provider)? {
            MS_DEF_PROV => Some(RC4_BASE_KEY_BYTES),
            MS_STRONG_PROV => Some(RC4_STRONG_KEY_BYTES),
            _ => None,
        }
    }

    pub(crate) fn close(&mut self, handle: u64) -> bool {
        self.names.remove(&handle).is_some()
    }

    pub(crate) fn create_hash(&mut self, handle: u64, alg_id: u32) -> bool {
        self.create_digest(handle, alg_id, None)
    }

    pub(crate) fn create_digest(&mut self, handle: u64, alg_id: u32, key: Option<&[u8]>) -> bool {
        let state = match (alg_id, key) {
            (CALG_MD5, None) => HashState::Md5(Md5::new()),
            (CALG_SHA1, None) => HashState::Sha1(Sha1::new()),
            (CALG_SHA_256, None) => HashState::Sha256(Sha256::new()),
            (CALG_MD5, Some(key)) => HashState::HmacMd5(HmacState::new(key)),
            (CALG_SHA1, Some(key)) => HashState::HmacSha1(HmacState::new(key)),
            (CALG_SHA_256, Some(key)) => HashState::HmacSha256(HmacState::new(key)),
            _ => return false,
        };
        self.hashes.insert(
            handle,
            CryptoHash {
                alg_id,
                state,
                finalized: None,
            },
        );
        true
    }

    pub(crate) fn hash_data(&mut self, handle: u64, data: &[u8]) -> bool {
        if let Some(h) = self.hashes.get_mut(&handle) {
            if h.finalized.is_some() {
                return false;
            }
            match &mut h.state {
                HashState::Md5(ctx) => ctx.update(data),
                HashState::Sha1(hasher) => hasher.update(data),
                HashState::Sha256(hasher) => hasher.update(data),
                HashState::HmacMd5(ctx) => ctx.inner.update(data),
                HashState::HmacSha1(ctx) => ctx.inner.update(data),
                HashState::HmacSha256(ctx) => ctx.inner.update(data),
            }
            true
        } else {
            false
        }
    }

    pub(crate) fn get_hash_param(&mut self, handle: u64, param: u32) -> Option<Vec<u8>> {
        let h = self.hashes.get_mut(&handle)?;
        match param {
            HP_HASHVAL => {
                if h.finalized.is_none() {
                    let digest = match &h.state {
                        HashState::Md5(ctx) => ctx.clone().finalize().to_vec(),
                        HashState::Sha1(hasher) => hasher.clone().finalize().to_vec(),
                        HashState::Sha256(hasher) => hasher.clone().finalize().to_vec(),
                        HashState::HmacMd5(ctx) => ctx.digest(),
                        HashState::HmacSha1(ctx) => ctx.digest(),
                        HashState::HmacSha256(ctx) => ctx.digest(),
                    };
                    h.finalized = Some(digest);
                }
                h.finalized.clone()
            }
            HP_HASHSIZE => {
                let size: u32 = match h.alg_id {
                    CALG_MD5 => 16,
                    CALG_SHA1 => 20,
                    CALG_SHA_256 => 32,
                    _ => 0,
                };
                Some(size.to_le_bytes().to_vec())
            }
            HP_ALGID => Some(h.alg_id.to_le_bytes().to_vec()),
            _ => None,
        }
    }

    pub(crate) fn destroy_hash(&mut self, handle: u64) -> bool {
        self.hashes.remove(&handle).is_some()
    }

    pub(crate) fn create_key(&mut self, handle: u64, alg_id: u32, key_len_bits: u32) -> bool {
        let key_len = (key_len_bits as usize + 7) / 8;
        let key_len = if key_len == 0 {
            match alg_id {
                CALG_RC4 => 16,
                CALG_AES_128 => 16,
                CALG_AES_256 => 32,
                _ => 16,
            }
        } else {
            key_len
        };
        let key_data: Vec<u8> = (0..key_len).map(|i| (i as u8).wrapping_mul(0x37)).collect();
        self.keys.insert(
            handle,
            CryptoKey {
                alg_id,
                key_data,
                exportable: false,
                salt: Vec::new(),
                stream: None,
            },
        );
        true
    }

    pub(crate) fn derive_key_from_hash(
        &mut self,
        key_handle: u64,
        hash_handle: u64,
        alg_id: u32,
    ) -> bool {
        let digest = match self.get_hash_param(hash_handle, HP_HASHVAL) {
            Some(d) => d,
            None => return false,
        };
        let key_len = match alg_id {
            CALG_RC4 => digest.len().min(256),
            CALG_AES_128 => 16,
            CALG_AES_256 => 32,
            CALG_DES => 8,
            CALG_3DES => 24,
            _ => digest.len().min(32),
        };
        let mut key_data = vec![0u8; key_len];
        for (i, b) in key_data.iter_mut().enumerate() {
            *b = if i < digest.len() { digest[i] } else { 0 };
        }
        self.keys.insert(
            key_handle,
            CryptoKey {
                alg_id,
                key_data,
                exportable: false,
                salt: Vec::new(),
                stream: None,
            },
        );
        true
    }

    pub(crate) fn set_key_data(&mut self, handle: u64, data: &[u8]) -> bool {
        if data.is_empty() {
            return false;
        }
        if let Some(k) = self.keys.get_mut(&handle) {
            k.key_data = data.to_vec();
            k.salt.clear();
            k.stream = None;
            true
        } else {
            false
        }
    }

    pub(crate) fn get_key_param(&self, handle: u64, param: u32) -> Option<Vec<u8>> {
        let k = self.keys.get(&handle)?;
        match param {
            KP_SALT if k.alg_id == CALG_RC4 => Some(k.salt.clone()),
            KP_KEYLEN => {
                let bits = (k.key_data.len() * 8) as u32;
                Some(bits.to_le_bytes().to_vec())
            }
            KP_BLOCKLEN => {
                let block: u32 = match k.alg_id {
                    CALG_AES_128 | CALG_AES_256 => 128,
                    CALG_RC4 => 0,
                    _ => 64,
                };
                Some(block.to_le_bytes().to_vec())
            }
            KP_ALGID => Some(k.alg_id.to_le_bytes().to_vec()),
            _ => None,
        }
    }

    pub(crate) fn derive_rc4(&mut self, handle: u64, hash: u64, provider: u64) -> bool {
        let Some(len) = self.rc4_key_bytes(provider) else {
            return false;
        };
        if !self.derive_key_from_hash(handle, hash, CALG_RC4) {
            return false;
        }
        let Some(key) = self.keys.get_mut(&handle) else {
            return false;
        };
        key.key_data.truncate(len);
        // The Base CSP keeps the unused bytes as zero salt. KP_KEYLEN and
        // PLAINTEXTKEYBLOB report just the effective key, without that salt.
        key.salt.resize(RC4_STRONG_KEY_BYTES - len, 0);
        true
    }

    pub(crate) fn transform_rc4(&mut self, handle: u64, data: &mut [u8], last: bool) -> bool {
        let Some(key) = self.keys.get_mut(&handle) else {
            return false;
        };
        if key.alg_id != CALG_RC4 || key.key_data.is_empty() {
            return false;
        }
        let stream = key.stream.get_or_insert_with(|| {
            let mut material = key.key_data.clone();
            material.extend_from_slice(&key.salt);
            Rc4Stream::new(&material)
        });
        if !stream.apply(data) {
            return false;
        }
        if last {
            key.stream = None;
        }
        true
    }

    pub(crate) fn encrypt_data(&self, handle: u64, data: &mut [u8]) -> bool {
        if let Some(k) = self.keys.get(&handle) {
            if k.key_data.is_empty() {
                return false;
            }
            match k.alg_id {
                CALG_RC4 => return Rc4Stream::new(&k.key_data).apply(data),
                CALG_DES => des_encrypt_ecb(&k.key_data, data),
                CALG_3DES => tdes_encrypt_ecb(&k.key_data, data),
                CALG_AES_128 => aes128_encrypt_ecb(&k.key_data, data),
                CALG_AES_256 => aes256_encrypt_ecb(&k.key_data, data),
                _ => return false,
            }
            true
        } else {
            false
        }
    }

    pub(crate) fn decrypt_data(&self, handle: u64, data: &mut [u8]) -> bool {
        if let Some(k) = self.keys.get(&handle) {
            if k.key_data.is_empty() {
                return false;
            }
            match k.alg_id {
                CALG_RC4 => return Rc4Stream::new(&k.key_data).apply(data),
                CALG_DES => des_decrypt_ecb(&k.key_data, data),
                CALG_3DES => tdes_decrypt_ecb(&k.key_data, data),
                CALG_AES_128 => aes128_decrypt_ecb(&k.key_data, data),
                CALG_AES_256 => aes256_decrypt_ecb(&k.key_data, data),
                _ => return false,
            }
            true
        } else {
            false
        }
    }

    pub(crate) fn export_key(&self, handle: u64) -> Option<Vec<u8>> {
        let k = self.keys.get(&handle)?;
        Some(k.key_data.clone())
    }

    pub(crate) fn destroy_key(&mut self, handle: u64) -> bool {
        self.keys.remove(&handle).is_some()
    }

    pub(crate) fn duplicate_object(&mut self, source: u64, target: u64, is_hash: bool) -> bool {
        if is_hash {
            let Some(hash) = self.hashes.get(&source).cloned() else {
                return false;
            };
            self.hashes.insert(target, hash);
        } else {
            let Some(key) = self.keys.get(&source).cloned() else {
                return false;
            };
            self.keys.insert(target, key);
        }
        true
    }

    pub(crate) fn set_exportable(&mut self, handle: u64, exportable: bool) {
        if let Some(key) = self.keys.get_mut(&handle) {
            key.exportable = exportable;
        }
    }

    pub(crate) fn is_exportable(&self, handle: u64) -> bool {
        self.keys.get(&handle).is_some_and(|k| k.exportable)
    }
}

const RC4_PERMUTATION_SIZE: usize = 256;

#[derive(Clone, Serialize, Deserialize)]
struct Rc4Stream {
    permutation: Vec<u8>,
    i: u8,
    j: u8,
}

impl Rc4Stream {
    fn new(key: &[u8]) -> Self {
        let mut permutation: Vec<u8> = (0..=u8::MAX).collect();
        let mut j = 0u8;
        for i in 0..RC4_PERMUTATION_SIZE {
            j = j
                .wrapping_add(permutation[i])
                .wrapping_add(key[i % key.len()]);
            permutation.swap(i, j as usize);
        }
        Self {
            permutation,
            i: 0,
            j: 0,
        }
    }

    fn apply(&mut self, data: &mut [u8]) -> bool {
        let s = &mut self.permutation;
        if s.len() != RC4_PERMUTATION_SIZE {
            return false;
        }
        for byte in data {
            self.i = self.i.wrapping_add(1);
            let i = self.i as usize;
            self.j = self.j.wrapping_add(s[i]);
            let j = self.j as usize;
            s.swap(i, j);
            *byte ^= s[s[i].wrapping_add(s[j]) as usize];
        }
        true
    }
}

fn des_encrypt_ecb(key: &[u8], data: &mut [u8]) {
    if key.len() < 8 {
        return;
    }
    if let Ok(cipher) = Des::new_from_slice(&key[..8]) {
        for chunk in data.chunks_mut(8) {
            if chunk.len() == 8 {
                let block = des::cipher::Block::<Des>::from_mut_slice(chunk);
                cipher.encrypt_block(block);
            }
        }
    }
}

fn des_decrypt_ecb(key: &[u8], data: &mut [u8]) {
    if key.len() < 8 {
        return;
    }
    if let Ok(cipher) = Des::new_from_slice(&key[..8]) {
        for chunk in data.chunks_mut(8) {
            if chunk.len() == 8 {
                let block = des::cipher::Block::<Des>::from_mut_slice(chunk);
                cipher.decrypt_block(block);
            }
        }
    }
}

fn tdes_encrypt_ecb(key: &[u8], data: &mut [u8]) {
    if key.len() < 24 {
        return;
    }
    if let Ok(cipher) = TdesEde3::new_from_slice(&key[..24]) {
        for chunk in data.chunks_mut(8) {
            if chunk.len() == 8 {
                let block = des::cipher::Block::<TdesEde3>::from_mut_slice(chunk);
                cipher.encrypt_block(block);
            }
        }
    }
}

fn tdes_decrypt_ecb(key: &[u8], data: &mut [u8]) {
    if key.len() < 24 {
        return;
    }
    if let Ok(cipher) = TdesEde3::new_from_slice(&key[..24]) {
        for chunk in data.chunks_mut(8) {
            if chunk.len() == 8 {
                let block = des::cipher::Block::<TdesEde3>::from_mut_slice(chunk);
                cipher.decrypt_block(block);
            }
        }
    }
}

fn aes128_encrypt_ecb(key: &[u8], data: &mut [u8]) {
    let Ok(cipher) = Aes128::new_from_slice(key.get(..16).unwrap_or_default()) else {
        return;
    };
    for chunk in data.chunks_mut(16) {
        if chunk.len() == 16 {
            let block = aes::Block::from_mut_slice(chunk);
            cipher.encrypt_block(block);
        }
    }
}

fn aes128_decrypt_ecb(key: &[u8], data: &mut [u8]) {
    let Ok(cipher) = Aes128::new_from_slice(key.get(..16).unwrap_or_default()) else {
        return;
    };
    for chunk in data.chunks_mut(16) {
        if chunk.len() == 16 {
            let block = aes::Block::from_mut_slice(chunk);
            cipher.decrypt_block(block);
        }
    }
}

fn aes256_encrypt_ecb(key: &[u8], data: &mut [u8]) {
    let Ok(cipher) = Aes256::new_from_slice(key.get(..32).unwrap_or_default()) else {
        return;
    };
    for chunk in data.chunks_mut(16) {
        if chunk.len() == 16 {
            let block = aes::Block::from_mut_slice(chunk);
            cipher.encrypt_block(block);
        }
    }
}

fn aes256_decrypt_ecb(key: &[u8], data: &mut [u8]) {
    let Ok(cipher) = Aes256::new_from_slice(key.get(..32).unwrap_or_default()) else {
        return;
    };
    for chunk in data.chunks_mut(16) {
        if chunk.len() == 16 {
            let block = aes::Block::from_mut_slice(chunk);
            cipher.decrypt_block(block);
        }
    }
}

const DPAPI_KEY: [u8; 32] = [
    0x4d, 0x57, 0x45, 0x4d, 0x55, 0x5f, 0x44, 0x50, 0x41, 0x50, 0x49, 0x5f, 0x4b, 0x45, 0x59, 0x5f,
    0x32, 0x35, 0x36, 0x5f, 0x42, 0x49, 0x54, 0x5f, 0x53, 0x54, 0x41, 0x54, 0x49, 0x43, 0x21, 0x00,
];

pub fn dpapi_protect(data: &[u8]) -> Vec<u8> {
    let padded_len = ((data.len() + 15) / 16) * 16;
    let mut padded = vec![0u8; padded_len + 4];
    padded[..4].copy_from_slice(&(data.len() as u32).to_le_bytes());
    padded[4..4 + data.len()].copy_from_slice(data);
    let Ok(cipher) = Aes256::new_from_slice(&DPAPI_KEY) else {
        return padded;
    };
    for chunk in padded[4..].chunks_mut(16) {
        if chunk.len() == 16 {
            let block = aes::Block::from_mut_slice(chunk);
            cipher.encrypt_block(block);
        }
    }
    padded
}

pub fn dpapi_unprotect(data: &[u8]) -> Vec<u8> {
    if data.len() < 20 {
        return data.to_vec();
    }
    let orig_len = u32::from_le_bytes([data[0], data[1], data[2], data[3]]) as usize;
    let mut decrypted = data[4..].to_vec();
    let Ok(cipher) = Aes256::new_from_slice(&DPAPI_KEY) else {
        return data.to_vec();
    };
    for chunk in decrypted.chunks_mut(16) {
        if chunk.len() == 16 {
            let block = aes::Block::from_mut_slice(chunk);
            cipher.decrypt_block(block);
        }
    }
    let safe_len = orig_len.min(decrypted.len());
    decrypted.truncate(safe_len);
    decrypted
}

pub fn pbkdf2_derive(alg_id: u32, password: &[u8], salt: &[u8], iterations: u32, out: &mut [u8]) {
    match alg_id {
        CALG_SHA1 => {
            pbkdf2::pbkdf2_hmac::<Sha1>(password, salt, iterations, out);
        }
        _ => {
            pbkdf2::pbkdf2_hmac::<Sha256>(password, salt, iterations, out);
        }
    }
}
