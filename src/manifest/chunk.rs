//! Epic chunk files: zlib (and optionally AES-GCM) payloads with a 66+ byte
//! header. Chunks are one MiB when uncompressed.

use crate::error::{Error, Result};
use aes_gcm::aead::AeadInPlace;
use aes_gcm::{Aes128Gcm, Aes256Gcm, KeyInit, Nonce, Tag};
use std::collections::HashMap;
use std::io::Read;

const CHUNK_MAGIC: u32 = 0xB1FE_3AA2;
const MIB: usize = 1024 * 1024;

/// A chunk ready to upload. `bytes` includes the header and compressed body.
#[derive(Debug, Clone)]
pub struct EncodedChunk {
    pub guid: [u8; 16],
    pub hash: u64,
    pub sha_hash: [u8; 20],
    pub window_size: u32,
    pub compressed_size: u32,
    pub bytes: Vec<u8>,
}

/// Encodes up to 1 MiB of data into a chunk. Smaller input is zero-padded,
/// exactly like Epic's own savegame packer.
pub fn encode_chunk(content: &[u8], guid: [u8; 16]) -> Result<EncodedChunk> {
    if content.len() > MIB {
        return Err(Error::InvalidData(
            "a chunk cannot hold more than 1 MiB".to_string(),
        ));
    }
    let mut data = content.to_vec();
    data.resize(MIB, 0);
    let sha_hash = crate::util::sha1_digest(&data);
    let hash = rolling_hash(&data);
    let compressed = zlib_compress(&data)?;
    let header_size = 66u32;
    let mut bytes = Vec::with_capacity(header_size as usize + compressed.len());
    bytes.extend_from_slice(&CHUNK_MAGIC.to_le_bytes());
    bytes.extend_from_slice(&3u32.to_le_bytes());
    bytes.extend_from_slice(&header_size.to_le_bytes());
    bytes.extend_from_slice(&(compressed.len() as u32).to_le_bytes());
    bytes.extend_from_slice(&guid);
    bytes.extend_from_slice(&hash.to_le_bytes());
    bytes.push(0x1); // compressed
    bytes.extend_from_slice(&sha_hash);
    bytes.push(0x3); // rolling + SHA-1
    bytes.extend_from_slice(&(MIB as u32).to_le_bytes());
    bytes.extend_from_slice(&compressed);
    Ok(EncodedChunk {
        guid,
        hash,
        sha_hash,
        window_size: MIB as u32,
        compressed_size: compressed.len() as u32,
        bytes,
    })
}

/// Decodes and validates a chunk. Secrets are keyed by the uppercase hex
/// secret GUID from the manifest.
pub fn decode_chunk(data: &[u8], secrets: &HashMap<String, String>) -> Result<Vec<u8>> {
    if data.len() < 48 {
        return Err(Error::Manifest("chunk is truncated".to_string()));
    }
    if read_u32(data, 0)? != CHUNK_MAGIC {
        return Err(Error::Manifest("chunk magic does not match".to_string()));
    }
    let version = read_u32(data, 4)?;
    let header_size = read_u32(data, 8)? as usize;
    let compressed_size = read_u32(data, 12)? as usize;
    let mut guid = [0u8; 16];
    guid.copy_from_slice(&data[16..32]);
    let mut sha_hash = [0u8; 20];
    let mut hash_type = 0u8;
    let mut stored_as = data[40];
    let mut secret_guid = [0u8; 16];
    let mut encryption_tag = [0u8; 16];
    let mut _uncompressed_size = 0u32;

    if header_size > data.len() {
        return Err(Error::Manifest(
            "chunk header is larger than the chunk".to_string(),
        ));
    }
    if version >= 2 {
        if data.len() < 62 {
            return Err(Error::Manifest("chunk header is truncated".to_string()));
        }
        sha_hash.copy_from_slice(&data[41..61]);
        hash_type = data[61];
    }
    if version >= 3 {
        if data.len() < 66 {
            return Err(Error::Manifest("chunk header is truncated".to_string()));
        }
        _uncompressed_size = read_u32(data, 62)?;
    }
    if version >= 4 {
        if data.len() < 98 {
            return Err(Error::Manifest("chunk header is truncated".to_string()));
        }
        secret_guid.copy_from_slice(&data[66..82]);
        encryption_tag.copy_from_slice(&data[82..98]);
    }
    let payload_start = header_size;
    let payload_end = payload_start.saturating_add(compressed_size);
    if payload_end > data.len() {
        return Err(Error::Manifest("chunk payload is truncated".to_string()));
    }
    let mut payload = data[payload_start..payload_end].to_vec();

    if stored_as & 0x2 != 0 {
        let key_text = crate::manifest::guid_text(&secret_guid);
        let secret = secrets.get(&key_text).ok_or_else(|| {
            Error::Manifest(format!(
                "chunk is encrypted and its secret {key_text} is missing"
            ))
        })?;
        let key = hex::decode(secret)
            .map_err(|_| Error::Manifest("chunk secret is not hexadecimal".to_string()))?;
        let nonce = &sha_hash[..12];
        payload = decrypt_gcm(&key, nonce, &payload, &encryption_tag)?;
        stored_as &= !0x2;
    }
    if stored_as & 0x1 != 0 {
        payload = zlib_decompress_limited(&payload, 2 * MIB)?;
    }
    if hash_type & 0x2 != 0
        && sha_hash.iter().any(|byte| *byte != 0)
        && crate::util::sha1_digest(&payload) != sha_hash
    {
        return Err(Error::Manifest(
            "chunk SHA-1 does not match its header".to_string(),
        ));
    }
    Ok(payload)
}

pub(crate) fn decrypt_gcm(
    key: &[u8],
    nonce: &[u8],
    ciphertext: &[u8],
    tag: &[u8],
) -> Result<Vec<u8>> {
    use aes_gcm::aead::generic_array::GenericArray;
    use aes_gcm::AesGcm;
    if nonce.len() != 12 || tag.len() != 16 {
        return Err(Error::Manifest(
            "invalid AES-GCM nonce or tag length".to_string(),
        ));
    }
    let mut buffer = ciphertext.to_vec();
    match key.len() {
        16 => {
            let cipher = Aes128Gcm::new(GenericArray::from_slice(key));
            let nonce = Nonce::from_slice(nonce);
            let tag = Tag::from_slice(tag);
            cipher
                .decrypt_in_place_detached(nonce, b"", &mut buffer, tag)
                .map_err(|_| Error::Manifest("chunk decryption failed".to_string()))?;
        }
        24 => {
            type Aes192Gcm = AesGcm<aes::Aes192, aes_gcm::aead::consts::U12>;
            let cipher = Aes192Gcm::new(GenericArray::from_slice(key));
            let nonce = Nonce::from_slice(nonce);
            let tag = Tag::from_slice(tag);
            cipher
                .decrypt_in_place_detached(nonce, b"", &mut buffer, tag)
                .map_err(|_| Error::Manifest("chunk decryption failed".to_string()))?;
        }
        32 => {
            let cipher = Aes256Gcm::new(GenericArray::from_slice(key));
            let nonce = Nonce::from_slice(nonce);
            let tag = Tag::from_slice(tag);
            cipher
                .decrypt_in_place_detached(nonce, b"", &mut buffer, tag)
                .map_err(|_| Error::Manifest("chunk decryption failed".to_string()))?;
        }
        length => {
            return Err(Error::Manifest(format!(
                "unsupported AES key length: {length} bytes"
            )))
        }
    }
    Ok(buffer)
}

pub fn zlib_decompress_limited(data: &[u8], limit: usize) -> Result<Vec<u8>> {
    let decoder = flate2::read::ZlibDecoder::new(data);
    let mut out = Vec::new();
    decoder
        .take(limit as u64 + 1)
        .read_to_end(&mut out)
        .map_err(|error| Error::InvalidData(format!("zlib: {error}")))?;
    if out.len() > limit {
        return Err(Error::InvalidData(
            "compressed data is larger than the allowed limit".to_string(),
        ));
    }
    Ok(out)
}

fn zlib_compress(data: &[u8]) -> Result<Vec<u8>> {
    use flate2::write::ZlibEncoder;
    use flate2::Compression;
    use std::io::Write;
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(data)?;
    Ok(encoder.finish()?)
}

fn read_u32(data: &[u8], offset: usize) -> Result<u32> {
    let bytes = data
        .get(offset..offset + 4)
        .ok_or_else(|| Error::Manifest("chunk field is truncated".to_string()))?;
    Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

/// Epic's variation of CRC-64-ECMA, used for chunk file names.
pub fn rolling_hash(data: &[u8]) -> u64 {
    const POLY: u64 = 0xC96C_5795_D787_0F42;
    static TABLE: std::sync::OnceLock<[u64; 256]> = std::sync::OnceLock::new();
    let table = TABLE.get_or_init(|| {
        let mut table = [0u64; 256];
        for (index, slot) in table.iter_mut().enumerate() {
            let mut value = index as u64;
            for _ in 0..8 {
                value = if value & 1 != 0 {
                    (value >> 1) ^ POLY
                } else {
                    value >> 1
                };
            }
            *slot = value;
        }
        table
    });
    let mut hash = 0u64;
    for byte in data {
        hash = hash.rotate_left(1) ^ table[*byte as usize];
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunks_round_trip_and_validate_their_sha() {
        let content = b"save data for the player";
        let encoded = encode_chunk(content, [9u8; 16]).unwrap();
        let decoded = decode_chunk(&encoded.bytes, &HashMap::new()).unwrap();
        assert_eq!(&decoded[..content.len()], content);
        assert_eq!(decoded.len(), MIB);
        assert_eq!(encoded.sha_hash, crate::util::sha1_digest(&decoded));
    }

    #[test]
    fn corrupt_chunks_are_rejected() {
        let encoded = encode_chunk(b"data", [1u8; 16]).unwrap();
        let mut bytes = encoded.bytes.clone();
        let last = bytes.len() - 1;
        bytes[last] ^= 0xFF;
        assert!(decode_chunk(&bytes, &HashMap::new()).is_err());
        assert!(decode_chunk(&[], &HashMap::new()).is_err());
    }

    #[test]
    fn rolling_hash_is_deterministic() {
        assert_eq!(rolling_hash(b""), 0);
        assert_ne!(rolling_hash(b"a"), rolling_hash(b"b"));
        assert_eq!(rolling_hash(b"abc"), rolling_hash(b"abc"));
    }
}
