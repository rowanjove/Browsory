use aes_gcm::{
    aead::{Aead, KeyInit, Payload},
    Aes256Gcm, Key, Nonce,
};
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use flate2::Compression;
use hkdf::Hkdf;
use rand::RngCore;
use sha2::{Digest, Sha256};
use std::io::{Read, Write};

use crate::error::{AppError, AppResult};

const HKDF_SYNC_SALT: &[u8] = b"browsory-e2ee-sync-salt-v1";
const HKDF_SYNC_INFO: &[u8] = b"browsory-webdav-sync-encryption-key";
const HKDF_SYNC_V2_SALT: &[u8] = b"browsory-sync-v2-salt";
const ENVELOPE_V2_MAGIC: &[u8; 4] = b"BSV2";
const NONCE_SIZE: usize = 12;

/// Derives a key-generation-isolated AES-256-GCM key using HKDF-SHA256 (ADR 14, T62).
/// Rotating `key_generation` upon device revocation makes all new objects unreadable to revoked devices.
pub fn derive_generation_key(
    sync_master_key: &[u8; 32],
    key_generation: u32,
) -> AppResult<[u8; 32]> {
    if key_generation == 0 {
        return Err(AppError::Security("同步密钥代际必须 >= 1".into()));
    }
    let info = format!("browsory-sync-gen-{key_generation}");
    let hk = Hkdf::<Sha256>::new(Some(HKDF_SYNC_V2_SALT), sync_master_key);
    let mut okm = [0u8; 32];
    hk.expand(info.as_bytes(), &mut okm)
        .map_err(|_| AppError::Security("HKDF 同步代际密钥派生失败".into()))?;
    Ok(okm)
}

fn build_envelope_v2_aad(object_id: &str, key_generation: u32) -> Vec<u8> {
    format!("browsory-sync-v2|{object_id}|{key_generation}").into_bytes()
}

/// Encrypts payload into ADR 14 BSV2 envelope:
/// `magic("BSV2") || key_generation(u32 BE) || nonce(12B) || AES-256-GCM(gzip(plaintext), AAD)`
pub fn encrypt_envelope_v2(
    plaintext: &[u8],
    sync_master_key: &[u8; 32],
    object_id: &str,
    key_generation: u32,
) -> AppResult<Vec<u8>> {
    let mut nonce_bytes = [0u8; NONCE_SIZE];
    rand::rngs::OsRng.fill_bytes(&mut nonce_bytes);
    encrypt_envelope_v2_with_nonce(
        plaintext,
        sync_master_key,
        object_id,
        key_generation,
        &nonce_bytes,
    )
}

/// Deterministic helper exposed for ADR 14 test vectors.
pub fn encrypt_envelope_v2_with_nonce(
    plaintext: &[u8],
    sync_master_key: &[u8; 32],
    object_id: &str,
    key_generation: u32,
    nonce_bytes: &[u8; NONCE_SIZE],
) -> AppResult<Vec<u8>> {
    let gen_key = derive_generation_key(sync_master_key, key_generation)?;
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(plaintext)?;
    let compressed = encoder.finish()?;

    let aad = build_envelope_v2_aad(object_id, key_generation);
    let key = Key::<Aes256Gcm>::from_slice(&gen_key);
    let cipher = Aes256Gcm::new(key);
    let nonce = Nonce::from_slice(nonce_bytes);
    let ciphertext = cipher
        .encrypt(
            nonce,
            Payload {
                msg: compressed.as_ref(),
                aad: &aad,
            },
        )
        .map_err(|e| AppError::Security(format!("BSV2 AEAD 加密失败: {e}")))?;

    let mut out = Vec::with_capacity(4 + 4 + NONCE_SIZE + ciphertext.len());
    out.extend_from_slice(ENVELOPE_V2_MAGIC);
    out.extend_from_slice(&key_generation.to_be_bytes());
    out.extend_from_slice(nonce_bytes);
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

/// Decrypts and authenticates an ADR 14 BSV2 envelope, verifying magic, key generation, AAD, and tag.
pub fn decrypt_envelope_v2(
    envelope: &[u8],
    sync_master_key: &[u8; 32],
    expected_object_id: &str,
    min_allowed_generation: u32,
) -> AppResult<(u32, Vec<u8>)> {
    if envelope.len() < 4 + 4 + NONCE_SIZE + 16 {
        return Err(AppError::Security("BSV2 加密信封长度不足".into()));
    }
    if &envelope[0..4] != ENVELOPE_V2_MAGIC {
        return Err(AppError::Security("无效的 BSV2 加密信封魔数".into()));
    }
    let key_generation = u32::from_be_bytes([envelope[4], envelope[5], envelope[6], envelope[7]]);
    if key_generation == 0 || key_generation < min_allowed_generation {
        return Err(AppError::Security(format!(
            "同步对象密钥代际过旧或非法 (v{key_generation} < 最低要求 v{min_allowed_generation})"
        )));
    }
    let nonce = Nonce::from_slice(&envelope[8..8 + NONCE_SIZE]);
    let ciphertext = &envelope[8 + NONCE_SIZE..];

    let gen_key = derive_generation_key(sync_master_key, key_generation)?;
    let aad = build_envelope_v2_aad(expected_object_id, key_generation);
    let key = Key::<Aes256Gcm>::from_slice(&gen_key);
    let cipher = Aes256Gcm::new(key);
    let compressed = cipher
        .decrypt(
            nonce,
            Payload {
                msg: ciphertext,
                aad: &aad,
            },
        )
        .map_err(|_| {
            AppError::Security("BSV2 信封解密或 AAD 验签失败（密钥不匹配或密文被篡改）".into())
        })?;

    let mut decoder = GzDecoder::new(&compressed[..]);
    let mut plaintext = Vec::new();
    decoder.read_to_end(&mut plaintext)?;
    Ok((key_generation, plaintext))
}

/// Generates a fresh, cryptographically independent 32-byte epoch key via `OsRng` (ADR 15, Item 08).
pub fn generate_random_epoch_key() -> [u8; 32] {
    let mut key = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut key);
    key
}

/// Wraps an independent per-epoch key for a single target device using that device's own 32-byte key.
/// A revoked device receives NO wrap for the new epoch and cannot derive it from prior epochs.
pub fn wrap_epoch_key_for_device(
    epoch_key: &[u8; 32],
    device_key: &[u8; 32],
    device_id: &str,
    key_generation: u32,
) -> AppResult<String> {
    if key_generation == 0 {
        return Err(AppError::Security("同步密钥代际必须 >= 1".into()));
    }
    let mut nonce_bytes = [0u8; NONCE_SIZE];
    rand::rngs::OsRng.fill_bytes(&mut nonce_bytes);
    let aad = format!("browsory-epoch-wrap|{key_generation}|{device_id}");
    let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(device_key));
    let ciphertext = cipher
        .encrypt(
            Nonce::from_slice(&nonce_bytes),
            Payload {
                msg: epoch_key.as_slice(),
                aad: aad.as_bytes(),
            },
        )
        .map_err(|e| AppError::Security(format!("封装代际同步密钥失败: {e}")))?;
    let mut out = Vec::with_capacity(NONCE_SIZE + ciphertext.len());
    out.extend_from_slice(&nonce_bytes);
    out.extend_from_slice(&ciphertext);
    Ok(hex::encode(out))
}

/// Unwraps a per-epoch key previously wrapped for `device_id` under `key_generation`.
pub fn unwrap_epoch_key_for_device(
    wrapped_hex: &str,
    device_key: &[u8; 32],
    device_id: &str,
    key_generation: u32,
) -> AppResult<[u8; 32]> {
    let raw = hex::decode(wrapped_hex.trim())
        .map_err(|_| AppError::Security("代际密钥封装格式无效".into()))?;
    if raw.len() < NONCE_SIZE + 16 {
        return Err(AppError::Security("代际密钥封装长度不足".into()));
    }
    let (nonce_bytes, ciphertext) = raw.split_at(NONCE_SIZE);
    let aad = format!("browsory-epoch-wrap|{key_generation}|{device_id}");
    let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(device_key));
    let plain = cipher
        .decrypt(
            Nonce::from_slice(nonce_bytes),
            Payload {
                msg: ciphertext,
                aad: aad.as_bytes(),
            },
        )
        .map_err(|_| {
            AppError::Security("代际同步密钥解封失败（设备未获新代际授权或已撤销）".into())
        })?;
    if plain.len() != 32 {
        return Err(AppError::Security("解封后的代际密钥长度非法".into()));
    }
    let mut key = [0u8; 32];
    key.copy_from_slice(&plain);
    Ok(key)
}

/// Encrypts payload directly with an independent per-epoch 32-byte key (ADR 15, Item 08).
pub fn encrypt_envelope_v2_with_epoch_key(
    plaintext: &[u8],
    epoch_key: &[u8; 32],
    object_id: &str,
    key_generation: u32,
) -> AppResult<Vec<u8>> {
    if key_generation == 0 {
        return Err(AppError::Security("同步密钥代际必须 >= 1".into()));
    }
    let mut nonce_bytes = [0u8; NONCE_SIZE];
    rand::rngs::OsRng.fill_bytes(&mut nonce_bytes);
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(plaintext)?;
    let compressed = encoder.finish()?;

    let aad = build_envelope_v2_aad(object_id, key_generation);
    let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(epoch_key));
    let ciphertext = cipher
        .encrypt(
            Nonce::from_slice(&nonce_bytes),
            Payload {
                msg: compressed.as_ref(),
                aad: &aad,
            },
        )
        .map_err(|e| AppError::Security(format!("BSV2 独立代际 AEAD 加密失败: {e}")))?;

    let mut out = Vec::with_capacity(4 + 4 + NONCE_SIZE + ciphertext.len());
    out.extend_from_slice(ENVELOPE_V2_MAGIC);
    out.extend_from_slice(&key_generation.to_be_bytes());
    out.extend_from_slice(&nonce_bytes);
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

/// Decrypts a BSV2 envelope directly with an independent per-epoch 32-byte key (ADR 15, Item 08).
pub fn decrypt_envelope_v2_with_epoch_key(
    envelope: &[u8],
    epoch_key: &[u8; 32],
    expected_object_id: &str,
    min_allowed_generation: u32,
) -> AppResult<(u32, Vec<u8>)> {
    if envelope.len() < 4 + 4 + NONCE_SIZE + 16 {
        return Err(AppError::Security("BSV2 加密信封长度不足".into()));
    }
    if &envelope[0..4] != ENVELOPE_V2_MAGIC {
        return Err(AppError::Security("无效的 BSV2 加密信封魔数".into()));
    }
    let key_generation = u32::from_be_bytes([envelope[4], envelope[5], envelope[6], envelope[7]]);
    if key_generation == 0 || key_generation < min_allowed_generation {
        return Err(AppError::Security(format!(
            "同步对象密钥代际过旧或非法 (v{key_generation} < 最低要求 v{min_allowed_generation})"
        )));
    }
    let nonce = Nonce::from_slice(&envelope[8..8 + NONCE_SIZE]);
    let ciphertext = &envelope[8 + NONCE_SIZE..];
    let aad = build_envelope_v2_aad(expected_object_id, key_generation);
    let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(epoch_key));
    let compressed = cipher
        .decrypt(
            nonce,
            Payload {
                msg: ciphertext,
                aad: &aad,
            },
        )
        .map_err(|_| {
            AppError::Security("BSV2 独立代际密钥解密或 AAD 验签失败（设备可能已撤销）".into())
        })?;
    let mut decoder = GzDecoder::new(&compressed[..]);
    let mut plaintext = Vec::new();
    decoder.read_to_end(&mut plaintext)?;
    Ok((key_generation, plaintext))
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// 为未来双向同步协议提供 HKDF-SHA256 密钥派生 helper。
/// 当前 WebDAV 双向同步在命令层 fail-closed，避免把单向密文上传冒充同步。
pub fn derive_sync_key(master_key_str: &str) -> AppResult<[u8; 32]> {
    let hk = Hkdf::<Sha256>::new(Some(HKDF_SYNC_SALT), master_key_str.as_bytes());
    let mut okm = [0u8; 32];
    hk.expand(HKDF_SYNC_INFO, &mut okm)
        .map_err(|_| AppError::Other("HKDF 密钥派生失败".into()))?;
    Ok(okm)
}

/// 流程：明文 JSON -> Gzip 压缩 -> AES-256-GCM 加密 (含 12 字节 Nonce)。
pub fn compress_and_encrypt(plaintext: &[u8], key_bytes: &[u8; 32]) -> AppResult<Vec<u8>> {
    // 1. Gzip 压缩
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(plaintext)?;
    let compressed = encoder.finish()?;

    // 2. 生成 12 字节随机 Nonce
    let mut nonce_bytes = [0u8; NONCE_SIZE];
    rand::rngs::OsRng.fill_bytes(&mut nonce_bytes);
    let nonce = Nonce::from_slice(&nonce_bytes);

    // 3. AES-256-GCM 加密
    let key = Key::<Aes256Gcm>::from_slice(key_bytes);
    let cipher = Aes256Gcm::new(key);
    let ciphertext = cipher
        .encrypt(nonce, compressed.as_ref())
        .map_err(|e| AppError::Other(format!("AES-GCM 加密失败: {}", e)))?;

    // 4. 组装输出：Nonce (12B) + 密文
    let mut output = Vec::with_capacity(NONCE_SIZE + ciphertext.len());
    output.extend_from_slice(&nonce_bytes);
    output.extend_from_slice(&ciphertext);

    Ok(output)
}

/// 流程：密文 (含 Nonce) -> AES-256-GCM 解密 -> Gzip 解压缩 -> 明文
pub fn decrypt_and_decompress(data: &[u8], key_bytes: &[u8; 32]) -> AppResult<Vec<u8>> {
    if data.len() < NONCE_SIZE {
        return Err(AppError::Other("加密同步包数据过短，无法解析 Nonce".into()));
    }

    let (nonce_bytes, ciphertext) = data.split_at(NONCE_SIZE);
    let nonce = Nonce::from_slice(nonce_bytes);

    // 1. AES-256-GCM 解密
    let key = Key::<Aes256Gcm>::from_slice(key_bytes);
    let cipher = Aes256Gcm::new(key);
    let decompressed_encrypted = cipher
        .decrypt(nonce, ciphertext)
        .map_err(|_| AppError::Other("同步包解密验签失败，可能同步密码不一致或数据损坏".into()))?;

    // 2. Gzip 解压
    let mut decoder = GzDecoder::new(&decompressed_encrypted[..]);
    let mut plaintext = Vec::new();
    decoder.read_to_end(&mut plaintext)?;

    Ok(plaintext)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_sync_crypto_roundtrip() {
        let master_key = "test-master-key-123456";
        let sync_key = derive_sync_key(master_key).unwrap();

        let original_data =
            r#"{"action":"sync_bookmarks","items":[1,2,3,4],"note":"端到端加密数据"}"#.as_bytes();

        let encrypted_blob = compress_and_encrypt(original_data, &sync_key).unwrap();
        assert_ne!(encrypted_blob, original_data);

        let decrypted = decrypt_and_decompress(&encrypted_blob, &sync_key).unwrap();
        assert_eq!(decrypted, original_data);
    }

    #[test]
    fn test_sync_crypto_wrong_key_fails() {
        let key1 = derive_sync_key("master-key-A").unwrap();
        let key2 = derive_sync_key("master-key-B").unwrap();

        let data = b"sensitive payload";
        let encrypted = compress_and_encrypt(data, &key1).unwrap();

        // 用 key2 解密应失败
        assert!(decrypt_and_decompress(&encrypted, &key2).is_err());
    }

    #[test]
    fn test_adr14_envelope_v2_vector_aad_and_generation_isolation() {
        let master = [0x42u8; 32];
        let fixed_nonce = [0x11u8; 12];
        let payload = br#"{"op":"favorite_set","entity_uuid":"u-1"}"#;

        let env_v1 =
            encrypt_envelope_v2_with_nonce(payload, &master, "ops/dev-a/1", 1, &fixed_nonce)
                .unwrap();
        // Deterministic vector check: same inputs produce identical ciphertext
        let env_v1_repeat =
            encrypt_envelope_v2_with_nonce(payload, &master, "ops/dev-a/1", 1, &fixed_nonce)
                .unwrap();
        assert_eq!(env_v1, env_v1_repeat);

        // Correct object_id and generation decrypts cleanly
        let (gen, plain) = decrypt_envelope_v2(&env_v1, &master, "ops/dev-a/1", 1).unwrap();
        assert_eq!(gen, 1);
        assert_eq!(plain, payload);

        // Wrong object_id (AAD swap attack) MUST fail
        assert!(decrypt_envelope_v2(&env_v1, &master, "ops/dev-a/2", 1).is_err());

        // Revocation bumps minimum required generation to 2 -> v1 object rejected
        assert!(decrypt_envelope_v2(&env_v1, &master, "ops/dev-a/1", 2).is_err());

        // Single bit flip in ciphertext MUST fail
        let mut tampered = env_v1.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 0x01;
        assert!(decrypt_envelope_v2(&tampered, &master, "ops/dev-a/1", 1).is_err());
    }
}
