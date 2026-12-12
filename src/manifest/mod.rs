//! Reader and writer for Epic's binary manifest (`.manifest`) and chunk
//! (`.chunk`) formats.
//!
//! The format is little-endian. A manifest holds:
//! - metadata (app name, build version, launch executable, prerequisites)
//! - a chunk data list (GUID, hashes, sizes and CDN path)
//! - a file manifest list (filename, SHA-1, flags and chunk parts)
//! - custom fields (notably `CloudSaveFolder` for cloud saves)
//!
//! Only the manifest versions Epic uses for Windows games are accepted.
//! Encrypted manifests (feature level 24) and encrypted chunks (feature level
//! 22+) are supported.

pub mod chunk;

use crate::error::{Error, Result};
use base64::Engine;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

const MANIFEST_MAGIC: u32 = 0x44BE_C00C;
const MAX_MANIFEST_BODY: usize = 512 * 1024 * 1024;
const MAX_STRING: usize = 4 * 1024 * 1024;
const MAX_ELEMENTS: usize = 4_000_000;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ManifestMeta {
    pub data_version: u8,
    pub feature_level: u32,
    pub is_file_data: bool,
    pub app_id: u32,
    pub app_name: String,
    pub build_version: String,
    pub launch_exe: String,
    pub launch_command: String,
    pub prereq_ids: Vec<String>,
    pub prereq_name: String,
    pub prereq_path: String,
    pub prereq_args: String,
    pub build_id: String,
    pub uninstall_action_path: String,
    pub uninstall_action_args: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ChunkInfo {
    pub guid: [u8; 16],
    pub hash: u64,
    pub sha_hash: [u8; 20],
    pub group_num: u8,
    pub window_size: u32,
    pub file_size: u64,
    pub secret_guid: [u8; 16],
    pub window_size_compressed: u32,
    pub encryption_tag: [u8; 16],
}

impl ChunkInfo {
    /// CDN path, relative to a manifest base URL.
    pub fn path(&self, manifest_version: u32) -> String {
        let group = if manifest_version >= 22 {
            self.group_num
        } else {
            group_number(&self.guid)
        };
        if manifest_version >= 22 {
            let secret = if self.secret_guid.iter().all(|byte| *byte == 0) {
                "plain".to_string()
            } else {
                base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(self.secret_guid)
            };
            let hash =
                base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(self.hash.to_le_bytes());
            let guid = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(self.guid);
            format!(
                "{}/{secret}/{group:02}/{hash}_{guid}.chunk",
                chunk_dir(manifest_version)
            )
        } else {
            format!(
                "{}/{:02}/{:016X}_{}.chunk",
                chunk_dir(manifest_version),
                group,
                self.hash,
                guid_text(&self.guid)
            )
        }
    }

    /// Secrets for encrypted chunks are keyed by the uppercase GUID text.
    pub fn secret_key(&self) -> String {
        guid_text(&self.secret_guid)
    }

    pub fn guid_text(&self) -> String {
        guid_text(&self.guid)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ChunkPart {
    pub guid: [u8; 16],
    pub offset: u32,
    pub size: u32,
    /// Offset inside the destination file. Reconstructed on read.
    pub file_offset: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct FileManifest {
    pub filename: String,
    pub symlink_target: String,
    pub hash: [u8; 20],
    pub flags: u8,
    pub install_tags: Vec<String>,
    pub chunk_parts: Vec<ChunkPart>,
    pub file_size: u64,
    pub mime_type: String,
    pub hash_sha256: [u8; 32],
}

impl FileManifest {
    pub fn executable(&self) -> bool {
        self.flags & 0x4 != 0
    }

    pub fn read_only(&self) -> bool {
        self.flags & 0x1 != 0
    }

    pub fn is_symlink(&self) -> bool {
        !self.symlink_target.is_empty()
    }
}

#[derive(Debug, Clone, Default)]
pub struct Manifest {
    pub version: u32,
    pub meta: ManifestMeta,
    pub chunks: Vec<ChunkInfo>,
    pub files: Vec<FileManifest>,
    pub custom_fields: BTreeMap<String, String>,
    pub encrypted: bool,
    pub secret_guid: [u8; 16],
    pub encryption_tag: [u8; 16],
    pub encrypted_data: Option<EncryptedData>,
}

/// Encrypted section of a feature-level 24 manifest. Epic encrypts the launch
/// executable, prerequisites and every file name so a manifest alone does not
/// reveal the build layout.
#[derive(Debug, Clone, Default)]
pub struct EncryptedData {
    pub version: u8,
    pub header: EncryptedHeader,
    pub ciphertext: Vec<u8>,
}

#[derive(Debug, Clone, Default)]
pub struct EncryptedHeader {
    pub version: u32,
    pub stored_as: u8,
    pub data_uncompressed: u32,
    pub data_compressed: u32,
    pub iv: Vec<u8>,
}

impl Manifest {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let mut reader = Reader::new(bytes);
        if reader.u32()? != MANIFEST_MAGIC {
            return Err(Error::Manifest("invalid manifest magic".to_string()));
        }
        let header_size = reader.u32()? as usize;
        let size_uncompressed = reader.u32()? as usize;
        let size_compressed = reader.u32()? as usize;
        let sha_hash = reader.bytes(20)?.to_vec();
        let stored_as = reader.u8()?;
        let version = reader.u32()?;
        let mut secret_guid = [0u8; 16];
        let mut encryption_tag = [0u8; 16];
        if version >= 22 {
            secret_guid.copy_from_slice(reader.bytes(16)?);
            encryption_tag.copy_from_slice(reader.bytes(16)?);
        }
        if header_size < reader.position() || header_size > bytes.len() {
            return Err(Error::Manifest("invalid manifest header size".to_string()));
        }
        reader.set_position(header_size);

        let compressed = stored_as & 0x1 != 0;
        let encrypted = stored_as & 0x2 != 0;
        let body = if compressed {
            if size_uncompressed > MAX_MANIFEST_BODY {
                return Err(Error::Manifest("manifest is too large".to_string()));
            }
            chunk::zlib_decompress_limited(reader.remaining(), MAX_MANIFEST_BODY)?
        } else {
            reader.remaining().to_vec()
        };
        if body.len() != size_uncompressed && size_uncompressed != 0 && compressed {
            return Err(Error::Manifest(format!(
                "manifest size mismatch: header {size_uncompressed}, body {}",
                body.len()
            )));
        }
        if sha_hash.iter().any(|byte| *byte != 0)
            && crate::util::sha1_digest(&body).as_slice() != sha_hash.as_slice()
        {
            return Err(Error::Manifest(
                "manifest body does not match its SHA-1".to_string(),
            ));
        }
        if size_compressed > 0 && compressed && reader.remaining().len() < size_compressed {
            return Err(Error::Manifest("truncated manifest body".to_string()));
        }

        let mut body_reader = Reader::new(&body);
        let meta = read_meta(&mut body_reader)?;
        let chunks = read_chunk_list(&mut body_reader, meta.feature_level)?;
        let files = read_file_list(&mut body_reader)?;
        let custom_fields = read_custom_fields(&mut body_reader).unwrap_or_default();
        let encrypted_data = if encrypted {
            if meta.feature_level < 24 {
                return Err(Error::Unsupported(
                    "this manifest is encrypted but has no encryption header".to_string(),
                ));
            }
            Some(read_encrypted_data(&mut body_reader)?)
        } else {
            None
        };
        Ok(Self {
            version,
            meta,
            chunks,
            files,
            custom_fields,
            encrypted,
            secret_guid,
            encryption_tag,
            encrypted_data,
        })
    }

    pub fn from_file(path: &std::path::Path) -> Result<Self> {
        let bytes = std::fs::read(path)?;
        Self::parse(&bytes)
    }

    pub fn is_encrypted(&self) -> bool {
        self.encrypted
    }

    /// Decrypts the launch parameters and file names of a feature-level 24
    /// manifest. The chunk list is never encrypted. Secrets come from the
    /// launcher asset response and are keyed by the uppercase secret GUID.
    pub fn decrypt(&mut self, secrets: &HashMap<String, String>) -> Result<()> {
        if !self.encrypted {
            return Ok(());
        }
        let data = self.encrypted_data.as_ref().ok_or_else(|| {
            Error::Manifest("encrypted manifest has no encrypted data block".to_string())
        })?;
        let key_name = guid_text(&self.secret_guid);
        let secret = secrets.get(&key_name).ok_or_else(|| {
            Error::Manifest(format!(
                "manifest secret {key_name} is missing from the launcher response"
            ))
        })?;
        let key = hex::decode(secret)
            .map_err(|_| Error::Manifest("manifest secret is not hexadecimal".to_string()))?;
        let mut plain = chunk::decrypt_gcm(
            &key,
            &data.header.iv,
            &data.ciphertext,
            &self.encryption_tag,
        )?;
        if data.header.stored_as & 0x1 != 0 {
            plain = chunk::zlib_decompress_limited(&plain, MAX_MANIFEST_BODY)?;
        }
        let mut reader = Reader::new(&plain);
        self.meta.launch_exe = reader.fstring()?;
        self.meta.launch_command = reader.fstring()?;
        let prereq_count = bounded_count(reader.u32()? as usize)?;
        let mut prereq_ids = Vec::with_capacity(prereq_count);
        for _ in 0..prereq_count {
            prereq_ids.push(reader.fstring()?);
        }
        self.meta.prereq_ids = prereq_ids;
        self.meta.prereq_name = reader.fstring()?;
        self.meta.prereq_path = reader.fstring()?;
        self.meta.prereq_args = reader.fstring()?;
        self.meta.uninstall_action_path = reader.fstring()?;
        self.meta.uninstall_action_args = reader.fstring()?;
        for file in &mut self.files {
            file.filename = reader.fstring()?;
            file.symlink_target = reader.fstring()?;
        }
        self.encrypted = false;
        self.encrypted_data = None;
        Ok(())
    }

    pub fn chunk_index(&self) -> std::collections::HashMap<[u8; 16], &ChunkInfo> {
        self.chunks
            .iter()
            .map(|chunk| (chunk.guid, chunk))
            .collect()
    }

    pub fn file_by_name(&self, name: &str) -> Option<&FileManifest> {
        self.files.iter().find(|file| file.filename == name)
    }

    pub fn total_file_size(&self) -> u64 {
        self.files.iter().map(|file| file.file_size).sum()
    }

    pub fn total_download_size(&self) -> u64 {
        self.chunks.iter().map(|chunk| chunk.file_size).sum()
    }

    /// Serialises a manifest without encryption. Used for cloud-save uploads
    /// (version 18) and to store a decrypted copy of an installed manifest so
    /// `verify` and `repair` can read file names without the launcher secrets.
    /// The original section versions, custom fields and chunk encryption
    /// metadata are preserved.
    pub fn to_bytes(&self) -> Result<Vec<u8>> {
        if self.encrypted {
            return Err(Error::Unsupported(
                "cannot serialise an encrypted manifest".to_string(),
            ));
        }
        let version = self.version.max(18);
        let mut body = Vec::new();
        write_meta(&mut body, &self.meta);
        // The reader chooses the chunk layout from `meta.feature_level`, not
        // from the header version, so the writer must use the same value.
        write_chunk_list(&mut body, &self.chunks, self.meta.feature_level);
        write_file_list(&mut body, &self.files);
        write_custom_fields(&mut body, &self.custom_fields);

        let sha_hash = crate::util::sha1_digest(&body);
        let compressed = zlib_compress(&body)?;
        let header_size = if version >= 22 { 73 } else { 41 };
        let mut out = Vec::with_capacity(header_size + compressed.len());
        out.extend_from_slice(&MANIFEST_MAGIC.to_le_bytes());
        out.extend_from_slice(&(header_size as u32).to_le_bytes());
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(&(compressed.len() as u32).to_le_bytes());
        out.extend_from_slice(&sha_hash);
        out.push(0x1); // compressed, not encrypted
        out.extend_from_slice(&version.to_le_bytes());
        if version >= 22 {
            out.extend_from_slice(&[0u8; 16]);
            out.extend_from_slice(&[0u8; 16]);
        }
        out.extend_from_slice(&compressed);
        Ok(out)
    }
}

/// New empty manifest metadata for cloud-save uploads.
pub fn save_manifest(app_name: &str, build_version: &str, cloud_folder: Option<&str>) -> Manifest {
    let mut custom_fields = BTreeMap::new();
    if let Some(folder) = cloud_folder {
        custom_fields.insert("CloudSaveFolder".to_string(), folder.to_string());
    }
    Manifest {
        version: 18,
        meta: ManifestMeta {
            data_version: 0,
            feature_level: 18,
            is_file_data: false,
            app_id: 0,
            app_name: app_name.to_string(),
            build_version: build_version.to_string(),
            ..ManifestMeta::default()
        },
        chunks: Vec::new(),
        files: Vec::new(),
        custom_fields,
        ..Manifest::default()
    }
}

fn read_meta(reader: &mut Reader<'_>) -> Result<ManifestMeta> {
    let start = reader.position();
    let meta_size = reader.u32()? as usize;
    let data_version = reader.u8()?;
    let feature_level = reader.u32()?;
    let is_file_data = reader.u8()? == 1;
    let app_id = reader.u32()?;
    let app_name = reader.fstring()?;
    let build_version = reader.fstring()?;
    let launch_exe = reader.fstring()?;
    let launch_command = reader.fstring()?;
    let prereq_count = reader.u32()? as usize;
    if prereq_count > 4096 {
        return Err(Error::Manifest("too many prerequisites".to_string()));
    }
    let mut prereq_ids = Vec::with_capacity(prereq_count);
    for _ in 0..prereq_count {
        prereq_ids.push(reader.fstring()?);
    }
    let prereq_name = reader.fstring()?;
    let prereq_path = reader.fstring()?;
    let prereq_args = reader.fstring()?;
    let mut build_id = String::new();
    if data_version >= 1 {
        build_id = reader.fstring()?;
    }
    let mut uninstall_action_path = String::new();
    let mut uninstall_action_args = String::new();
    if data_version >= 2 {
        uninstall_action_path = reader.fstring()?;
        uninstall_action_args = reader.fstring()?;
    }
    if meta_size >= 4 && start + meta_size <= reader.len() {
        reader.set_position(start + meta_size);
    }
    Ok(ManifestMeta {
        data_version,
        feature_level,
        is_file_data,
        app_id,
        app_name,
        build_version,
        launch_exe,
        launch_command,
        prereq_ids,
        prereq_name,
        prereq_path,
        prereq_args,
        build_id,
        uninstall_action_path,
        uninstall_action_args,
    })
}

fn read_chunk_list(reader: &mut Reader<'_>, manifest_version: u32) -> Result<Vec<ChunkInfo>> {
    let start = reader.position();
    let size = reader.u32()? as usize;
    let _version = reader.u8()?;
    let count = bounded_count(reader.u32()? as usize)?;
    let mut chunks = vec![ChunkInfo::default(); count];
    for chunk in &mut chunks {
        chunk.guid.copy_from_slice(reader.bytes(16)?);
    }
    for chunk in &mut chunks {
        chunk.hash = reader.u64()?;
    }
    for chunk in &mut chunks {
        chunk.sha_hash.copy_from_slice(reader.bytes(20)?);
    }
    for chunk in &mut chunks {
        chunk.group_num = reader.u8()?;
    }
    for chunk in &mut chunks {
        chunk.window_size = reader.u32()?;
    }
    for chunk in &mut chunks {
        chunk.file_size = reader.u64()?;
    }
    if manifest_version >= 22 {
        for chunk in &mut chunks {
            chunk.secret_guid.copy_from_slice(reader.bytes(16)?);
        }
        for chunk in &mut chunks {
            chunk.window_size_compressed = reader.u32()?;
        }
        for chunk in &mut chunks {
            chunk.encryption_tag.copy_from_slice(reader.bytes(16)?);
        }
    }
    if size >= 4 && start + size <= reader.len() {
        reader.set_position(start + size);
    }
    Ok(chunks)
}

fn read_file_list(reader: &mut Reader<'_>) -> Result<Vec<FileManifest>> {
    let start = reader.position();
    let size = reader.u32()? as usize;
    let version = reader.u8()?;
    let count = bounded_count(reader.u32()? as usize)?;
    let mut files = vec![FileManifest::default(); count];
    for file in &mut files {
        file.filename = reader.fstring()?;
    }
    for file in &mut files {
        file.symlink_target = reader.fstring()?;
    }
    for file in &mut files {
        file.hash.copy_from_slice(reader.bytes(20)?);
    }
    for file in &mut files {
        file.flags = reader.u8()?;
    }
    for file in &mut files {
        let tags = bounded_count(reader.u32()? as usize)?;
        for _ in 0..tags {
            file.install_tags.push(reader.fstring()?);
        }
    }
    for file in &mut files {
        let parts = bounded_count(reader.u32()? as usize)?;
        let mut offset = 0u64;
        for _ in 0..parts {
            let part_start = reader.position();
            let part_size = reader.u32()? as usize;
            let mut part = ChunkPart::default();
            part.guid.copy_from_slice(reader.bytes(16)?);
            part.offset = reader.u32()?;
            part.size = reader.u32()?;
            part.file_offset = offset;
            offset += part.size as u64;
            file.chunk_parts.push(part);
            let read = reader.position() - part_start;
            if part_size > read {
                reader.skip(part_size - read)?;
            }
        }
        file.file_size = offset;
    }
    if version >= 1 {
        for _ in 0..files.len() {
            let has_md5 = reader.u32()?;
            if has_md5 != 0 {
                let _ = reader.bytes(16)?;
            }
        }
        for file in &mut files {
            file.mime_type = reader.fstring()?;
        }
    }
    if version >= 2 {
        for file in &mut files {
            file.hash_sha256.copy_from_slice(reader.bytes(32)?);
        }
    }
    if size >= 4 && start + size <= reader.len() {
        reader.set_position(start + size);
    }
    Ok(files)
}

fn read_encrypted_data(reader: &mut Reader<'_>) -> Result<EncryptedData> {
    let start = reader.position();
    let size = reader.u32()? as usize;
    let version = reader.u8()?;
    let _cipher_size = reader.u32()? as usize;
    let header_start = reader.position();
    let header_size = reader.u32()? as usize;
    let header_version = reader.u32()?;
    let stored_as = reader.u8()?;
    let data_uncompressed = reader.u32()?;
    let data_compressed = reader.u32()?;
    let iv_len = reader.u32()? as usize;
    if iv_len > 1024 {
        return Err(Error::Manifest(
            "encrypted manifest IV is too long".to_string(),
        ));
    }
    let iv = reader.bytes(iv_len)?.to_vec();
    if header_size < 4 || header_start + header_size > reader.len() {
        return Err(Error::Manifest(
            "invalid encrypted manifest header".to_string(),
        ));
    }
    reader.set_position(header_start + header_size);
    let ciphertext_size = reader.u32()? as usize;
    if ciphertext_size > MAX_MANIFEST_BODY {
        return Err(Error::Manifest(
            "encrypted manifest payload is too large".to_string(),
        ));
    }
    let ciphertext = reader.bytes(ciphertext_size)?.to_vec();
    if size >= 4 && start + size <= reader.len() {
        reader.set_position(start + size);
    }
    Ok(EncryptedData {
        version,
        header: EncryptedHeader {
            version: header_version,
            stored_as,
            data_uncompressed,
            data_compressed,
            iv,
        },
        ciphertext,
    })
}

fn read_custom_fields(reader: &mut Reader<'_>) -> Result<BTreeMap<String, String>> {
    let start = reader.position();
    if reader.remaining().len() < 9 {
        return Ok(BTreeMap::new());
    }
    let size = reader.u32()? as usize;
    let _version = reader.u8()?;
    let count = bounded_count(reader.u32()? as usize)?;
    let mut keys = Vec::with_capacity(count);
    for _ in 0..count {
        keys.push(reader.fstring()?);
    }
    let mut values = Vec::with_capacity(count);
    for _ in 0..count {
        values.push(reader.fstring()?);
    }
    let fields = keys.into_iter().zip(values).collect();
    if size >= 4 && start + size <= reader.len() {
        reader.set_position(start + size);
    }
    Ok(fields)
}

fn write_meta(out: &mut Vec<u8>, meta: &ManifestMeta) {
    let start = out.len();
    out.extend_from_slice(&0u32.to_le_bytes());
    out.push(meta.data_version);
    out.extend_from_slice(&meta.feature_level.to_le_bytes());
    out.push(u8::from(meta.is_file_data));
    out.extend_from_slice(&meta.app_id.to_le_bytes());
    write_fstring(out, &meta.app_name);
    write_fstring(out, &meta.build_version);
    write_fstring(out, &meta.launch_exe);
    write_fstring(out, &meta.launch_command);
    out.extend_from_slice(&(meta.prereq_ids.len() as u32).to_le_bytes());
    for id in &meta.prereq_ids {
        write_fstring(out, id);
    }
    write_fstring(out, &meta.prereq_name);
    write_fstring(out, &meta.prereq_path);
    write_fstring(out, &meta.prereq_args);
    if meta.data_version >= 1 {
        write_fstring(out, &meta.build_id);
    }
    if meta.data_version >= 2 {
        write_fstring(out, &meta.uninstall_action_path);
        write_fstring(out, &meta.uninstall_action_args);
    }
    let end = out.len();
    out[start..start + 4].copy_from_slice(&((end - start) as u32).to_le_bytes());
}

fn write_chunk_list(out: &mut Vec<u8>, chunks: &[ChunkInfo], version: u32) {
    let start = out.len();
    out.extend_from_slice(&0u32.to_le_bytes());
    out.push(0);
    out.extend_from_slice(&(chunks.len() as u32).to_le_bytes());
    for chunk in chunks {
        out.extend_from_slice(&chunk.guid);
    }
    for chunk in chunks {
        out.extend_from_slice(&chunk.hash.to_le_bytes());
    }
    for chunk in chunks {
        out.extend_from_slice(&chunk.sha_hash);
    }
    for chunk in chunks {
        out.push(if version >= 22 {
            chunk.group_num
        } else {
            group_number(&chunk.guid)
        });
    }
    for chunk in chunks {
        out.extend_from_slice(&chunk.window_size.to_le_bytes());
    }
    for chunk in chunks {
        out.extend_from_slice(&chunk.file_size.to_le_bytes());
    }
    if version >= 22 {
        for chunk in chunks {
            out.extend_from_slice(&chunk.secret_guid);
        }
        for chunk in chunks {
            out.extend_from_slice(&chunk.window_size_compressed.to_le_bytes());
        }
        for chunk in chunks {
            out.extend_from_slice(&chunk.encryption_tag);
        }
    }
    let end = out.len();
    out[start..start + 4].copy_from_slice(&((end - start) as u32).to_le_bytes());
}

fn write_file_list(out: &mut Vec<u8>, files: &[FileManifest]) {
    let start = out.len();
    out.extend_from_slice(&0u32.to_le_bytes());
    out.push(0);
    out.extend_from_slice(&(files.len() as u32).to_le_bytes());
    for file in files {
        write_fstring(out, &file.filename);
    }
    for file in files {
        write_fstring(out, &file.symlink_target);
    }
    for file in files {
        out.extend_from_slice(&file.hash);
    }
    for file in files {
        out.push(file.flags);
    }
    for file in files {
        out.extend_from_slice(&(file.install_tags.len() as u32).to_le_bytes());
        for tag in &file.install_tags {
            write_fstring(out, tag);
        }
    }
    for file in files {
        out.extend_from_slice(&(file.chunk_parts.len() as u32).to_le_bytes());
        for part in &file.chunk_parts {
            out.extend_from_slice(&28u32.to_le_bytes());
            out.extend_from_slice(&part.guid);
            out.extend_from_slice(&part.offset.to_le_bytes());
            out.extend_from_slice(&part.size.to_le_bytes());
        }
    }
    let end = out.len();
    out[start..start + 4].copy_from_slice(&((end - start) as u32).to_le_bytes());
}

fn write_custom_fields(out: &mut Vec<u8>, fields: &BTreeMap<String, String>) {
    let start = out.len();
    out.extend_from_slice(&0u32.to_le_bytes());
    out.push(0);
    out.extend_from_slice(&(fields.len() as u32).to_le_bytes());
    for key in fields.keys() {
        write_fstring(out, key);
    }
    for value in fields.values() {
        write_fstring(out, value);
    }
    let end = out.len();
    out[start..start + 4].copy_from_slice(&((end - start) as u32).to_le_bytes());
}

pub fn write_fstring(out: &mut Vec<u8>, value: &str) {
    if value.is_empty() {
        out.extend_from_slice(&0i32.to_le_bytes());
        return;
    }
    if value.is_ascii() {
        out.extend_from_slice(&((value.len() + 1) as i32).to_le_bytes());
        out.extend_from_slice(value.as_bytes());
        out.push(0);
    } else {
        let units: Vec<u16> = value.encode_utf16().collect();
        out.extend_from_slice(&(-((units.len() + 1) as i32)).to_le_bytes());
        for unit in units {
            out.extend_from_slice(&unit.to_le_bytes());
        }
        out.extend_from_slice(&0u16.to_le_bytes());
    }
}

pub fn chunk_dir(version: u32) -> &'static str {
    if version >= 22 {
        "ChunksV5"
    } else if version >= 15 {
        "ChunksV4"
    } else if version >= 6 {
        "ChunksV3"
    } else if version >= 3 {
        "ChunksV2"
    } else {
        "Chunks"
    }
}

/// Chunk folder number: CRC-32 of the four little-endian GUID words, mod 100.
/// Epic's GUID text is four little-endian 32-bit words, each printed as eight
/// uppercase hex digits. This is not a plain byte-to-hex conversion.
pub fn guid_text(guid: &[u8; 16]) -> String {
    let mut text = String::with_capacity(32);
    for word in guid.chunks_exact(4) {
        let value = u32::from_le_bytes([word[0], word[1], word[2], word[3]]);
        text.push_str(&format!("{value:08X}"));
    }
    text
}

pub fn group_number(guid: &[u8; 16]) -> u8 {
    let crc = crc32fast::hash(guid);
    (crc % 100) as u8
}

fn bounded_count(count: usize) -> Result<usize> {
    if count > MAX_ELEMENTS {
        Err(Error::Manifest("manifest list is too large".to_string()))
    } else {
        Ok(count)
    }
}

fn zlib_compress(data: &[u8]) -> Result<Vec<u8>> {
    use flate2::write::ZlibEncoder;
    use flate2::Compression;
    use std::io::Write;
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(data)?;
    Ok(encoder.finish()?)
}

/// Bounds-checked little-endian reader. Every read returns an error instead of
/// panicking on a truncated or hostile manifest.
struct Reader<'a> {
    data: &'a [u8],
    position: usize,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, position: 0 }
    }

    fn position(&self) -> usize {
        self.position
    }

    fn set_position(&mut self, position: usize) {
        self.position = position.min(self.data.len());
    }

    fn len(&self) -> usize {
        self.data.len()
    }

    fn remaining(&self) -> &'a [u8] {
        &self.data[self.position.min(self.data.len())..]
    }

    fn skip(&mut self, count: usize) -> Result<()> {
        let end = self.position.saturating_add(count);
        if end > self.data.len() {
            return Err(Error::Manifest("truncated manifest".to_string()));
        }
        self.position = end;
        Ok(())
    }

    fn bytes(&mut self, count: usize) -> Result<&'a [u8]> {
        let end = self.position.saturating_add(count);
        if end > self.data.len() {
            return Err(Error::Manifest("truncated manifest".to_string()));
        }
        let slice = &self.data[self.position..end];
        self.position = end;
        Ok(slice)
    }

    fn u8(&mut self) -> Result<u8> {
        Ok(self.bytes(1)?[0])
    }

    fn u32(&mut self) -> Result<u32> {
        let bytes = self.bytes(4)?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn u64(&mut self) -> Result<u64> {
        let bytes = self.bytes(8)?;
        let mut array = [0u8; 8];
        array.copy_from_slice(bytes);
        Ok(u64::from_le_bytes(array))
    }

    fn fstring(&mut self) -> Result<String> {
        let length = self.u32()? as i32;
        if length == 0 {
            return Ok(String::new());
        }
        if length < 0 {
            // Negative length counts UTF-16 code units, including the null.
            let units = length.unsigned_abs() as usize;
            let bytes = units.saturating_mul(2);
            if !(2..=MAX_STRING).contains(&bytes) {
                return Err(Error::Manifest("invalid UTF-16 string".to_string()));
            }
            let payload = self.bytes(bytes - 2)?;
            self.skip(2)?;
            let units: Vec<u16> = payload
                .chunks_exact(2)
                .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
                .collect();
            Ok(String::from_utf16_lossy(&units))
        } else {
            let bytes = length as usize;
            if bytes > MAX_STRING {
                return Err(Error::Manifest("string is too long".to_string()));
            }
            let payload = self.bytes(bytes - 1)?;
            self.skip(1)?;
            Ok(String::from_utf8_lossy(payload).to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_manifest() -> Manifest {
        let file_bytes = b"hello manifest".to_vec();
        let encoded = chunk::encode_chunk(&file_bytes, [7u8; 16]).unwrap();
        let mut save = save_manifest("AppAccount", "2026.01.02-03.04.05", Some("{appdata}/Game"));
        save.chunks.push(ChunkInfo {
            guid: encoded.guid,
            hash: encoded.hash,
            sha_hash: encoded.sha_hash,
            group_num: group_number(&encoded.guid),
            window_size: encoded.window_size,
            file_size: encoded.bytes.len() as u64,
            ..ChunkInfo::default()
        });
        save.files.push(FileManifest {
            filename: "Saves/slot1.sav".to_string(),
            hash: crate::util::sha1_digest(&file_bytes),
            chunk_parts: vec![ChunkPart {
                guid: encoded.guid,
                offset: 0,
                size: file_bytes.len() as u32,
                file_offset: 0,
            }],
            file_size: file_bytes.len() as u64,
            ..FileManifest::default()
        });
        save
    }

    #[test]
    fn chunk_paths_match_epic_layouts() {
        let guid = [
            0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0A, 0x0B, 0x0C, 0x0D, 0x0E,
            0x0F, 0x10,
        ];
        let chunk = ChunkInfo {
            guid,
            hash: 0x1234,
            ..ChunkInfo::default()
        };
        // Epic writes four little-endian words, not raw byte order.
        assert_eq!(guid_text(&guid), "04030201080706050C0B0A09100F0E0D");
        assert!(chunk
            .path(18)
            .ends_with("_04030201080706050C0B0A09100F0E0D.chunk"));
        assert!(chunk.path(18).starts_with("ChunksV4/"));
        assert!(chunk.path(22).starts_with("ChunksV5/plain/"));
        assert!(chunk.path(22).contains('_'));
    }

    #[test]
    fn secret_keys_use_the_epic_guid_order() {
        let guid = [
            0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0A, 0x0B, 0x0C, 0x0D, 0x0E,
            0x0F, 0x10,
        ];
        let chunk = ChunkInfo {
            secret_guid: guid,
            ..ChunkInfo::default()
        };
        assert_eq!(chunk.secret_key(), "04030201080706050C0B0A09100F0E0D");
    }

    #[test]
    fn a_decrypted_manifest_keeps_file_names_and_chunk_secrets_when_stored() {
        let mut manifest = sample_manifest();
        manifest.version = 24;
        manifest.meta.feature_level = 24;
        manifest.chunks[0].secret_guid = [0x11; 16];
        manifest.chunks[0].encryption_tag = [0x22; 16];
        let bytes = manifest.to_bytes().unwrap();
        let parsed = Manifest::parse(&bytes).unwrap();
        assert_eq!(parsed.version, 24);
        assert!(!parsed.is_encrypted());
        assert_eq!(parsed.files[0].filename, "Saves/slot1.sav");
        assert_eq!(parsed.chunks[0].secret_guid, [0x11; 16]);
        assert_eq!(parsed.chunks[0].encryption_tag, [0x22; 16]);
        assert!(parsed.chunks[0].path(24).starts_with("ChunksV5/"));
    }

    #[test]
    fn save_manifests_round_trip() {
        let manifest = sample_manifest();
        let bytes = manifest.to_bytes().unwrap();
        let parsed = Manifest::parse(&bytes).unwrap();
        assert_eq!(parsed.version, 18);
        assert_eq!(parsed.meta.app_name, "AppAccount");
        assert_eq!(parsed.meta.build_version, "2026.01.02-03.04.05");
        assert_eq!(
            parsed
                .custom_fields
                .get("CloudSaveFolder")
                .map(String::as_str),
            Some("{appdata}/Game")
        );
        assert_eq!(parsed.files.len(), 1);
        assert_eq!(parsed.files[0].filename, "Saves/slot1.sav");
        assert_eq!(parsed.chunks.len(), 1);
        assert_eq!(parsed.chunks[0].guid, [7u8; 16]);
        assert_eq!(parsed.files[0].file_size, 14);
    }

    #[test]
    fn encrypted_manifests_are_decrypted_with_launcher_secrets() {
        use aes_gcm::aead::AeadInPlace;
        use aes_gcm::{Aes128Gcm, KeyInit, Nonce};

        let secret_guid = [0x11u8; 16];
        let key = [0x22u8; 16];
        let meta = ManifestMeta {
            feature_level: 24,
            app_name: "AppAccount".to_string(),
            build_version: "1.0".to_string(),
            ..ManifestMeta::default()
        };
        let file = FileManifest {
            filename: "encrypted".to_string(),
            hash: [1u8; 20],
            ..FileManifest::default()
        };
        let mut body = Vec::new();
        write_meta(&mut body, &meta);
        write_chunk_list(&mut body, &[], 24);
        write_file_list(&mut body, std::slice::from_ref(&file));
        write_custom_fields(&mut body, &BTreeMap::new());

        let mut plain = Vec::new();
        write_fstring(&mut plain, "Game.exe");
        write_fstring(&mut plain, "-windowed");
        plain.extend_from_slice(&0u32.to_le_bytes());
        write_fstring(&mut plain, "");
        write_fstring(&mut plain, "");
        write_fstring(&mut plain, "");
        write_fstring(&mut plain, "");
        write_fstring(&mut plain, "");
        write_fstring(&mut plain, "Bin/Real.exe");
        write_fstring(&mut plain, "");
        let compressed = zlib_compress(&plain).unwrap();
        let iv = [3u8; 12];
        let mut ciphertext = compressed.clone();
        let cipher = Aes128Gcm::new_from_slice(&key).unwrap();
        let tag = cipher
            .encrypt_in_place_detached(Nonce::from_slice(&iv), b"", &mut ciphertext)
            .unwrap();

        let ed_start = body.len();
        body.extend_from_slice(&0u32.to_le_bytes());
        body.push(0);
        let cipher_start = body.len();
        body.extend_from_slice(&0u32.to_le_bytes());
        let header_start = body.len();
        body.extend_from_slice(&0u32.to_le_bytes());
        body.extend_from_slice(&0u32.to_le_bytes());
        body.push(1);
        body.extend_from_slice(&(plain.len() as u32).to_le_bytes());
        body.extend_from_slice(&(compressed.len() as u32).to_le_bytes());
        body.extend_from_slice(&(iv.len() as u32).to_le_bytes());
        body.extend_from_slice(&iv);
        let header_end = body.len();
        body[header_start..header_start + 4]
            .copy_from_slice(&((header_end - header_start) as u32).to_le_bytes());
        body.extend_from_slice(&(ciphertext.len() as u32).to_le_bytes());
        body.extend_from_slice(&ciphertext);
        let ed_end = body.len();
        body[cipher_start..cipher_start + 4]
            .copy_from_slice(&((ed_end - cipher_start) as u32).to_le_bytes());
        body[ed_start..ed_start + 4].copy_from_slice(&((ed_end - ed_start) as u32).to_le_bytes());

        let sha = crate::util::sha1_digest(&body);
        let body_compressed = zlib_compress(&body).unwrap();
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&MANIFEST_MAGIC.to_le_bytes());
        bytes.extend_from_slice(&73u32.to_le_bytes());
        bytes.extend_from_slice(&(body.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&(body_compressed.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&sha);
        bytes.push(0x3);
        bytes.extend_from_slice(&24u32.to_le_bytes());
        bytes.extend_from_slice(&secret_guid);
        bytes.extend_from_slice(&tag);
        bytes.extend_from_slice(&body_compressed);

        let mut manifest = Manifest::parse(&bytes).unwrap();
        assert!(manifest.is_encrypted());
        assert!(manifest.decrypt(&HashMap::new()).is_err());
        let mut secrets = HashMap::new();
        secrets.insert(guid_text(&secret_guid), hex::encode(key));
        manifest.decrypt(&secrets).unwrap();
        assert!(!manifest.is_encrypted());
        assert_eq!(manifest.meta.launch_exe, "Game.exe");
        assert_eq!(manifest.meta.launch_command, "-windowed");
        assert_eq!(manifest.files[0].filename, "Bin/Real.exe");
    }

    #[test]
    fn unicode_strings_survive_the_round_trip() {
        let mut out = Vec::new();
        write_fstring(&mut out, "Sauvegarde café");
        let mut reader = Reader::new(&out);
        assert_eq!(reader.fstring().unwrap(), "Sauvegarde café");
    }

    #[test]
    fn corrupt_manifests_are_rejected_without_panicking() {
        let manifest = sample_manifest();
        let mut bytes = manifest.to_bytes().unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 0xFF;
        assert!(Manifest::parse(&bytes).is_err());
        assert!(Manifest::parse(b"not a manifest").is_err());
    }

    #[test]
    fn fstring_length_is_bounded() {
        let mut reader = Reader::new(&[0xFF, 0xFF, 0xFF, 0x7F]);
        assert!(reader.fstring().is_err());
    }
}
