//! Unified configuration store: version/revision history, manual mod bindings,
//! SHA-256 integrity hashing, and ZIP/directory import and export.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};
use thiserror::Error;
use zip::{write::SimpleFileOptions, ZipArchive, ZipWriter};

use crate::mod_manager::metadata::common::{normalize_id, ModMetadata};

use super::discovery::{
    bind_configs_to_mods, discover_configs, ConfigBinding, ConfigFormat, ConfigScope,
    DiscoveryError,
};

const STORE_FILE_NAME: &str = "config_manifest.json";
const BUNDLE_MANIFEST_ENTRY: &str = "bundle_manifest.json";

#[derive(Debug, Error)]
pub enum StoreError {
    #[error("io error at {path}: {source}")]
    Io { path: PathBuf, source: io::Error },
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("zip error: {0}")]
    Zip(#[from] zip::result::ZipError),
    #[error("discovery error: {0}")]
    Discovery(#[from] DiscoveryError),
    #[error("unsafe relative path `{0}`")]
    UnsafePath(String),
    #[error("checksum mismatch for `{path}`: expected {expected}, got {actual}")]
    ChecksumMismatch {
        path: String,
        expected: String,
        actual: String,
    },
    #[error("import conflict: `{0}` already exists in target config directory")]
    ImportConflict(String),
    #[error("invalid bundle: {0}")]
    InvalidBundle(String),
}

fn io_at(path: &Path) -> impl Fn(io::Error) -> StoreError {
    let path = path.to_path_buf();
    move |source| StoreError::Io {
        path: path.clone(),
        source,
    }
}

pub fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Validates and normalizes a relative path, rejecting `..`, root prefixes, and Windows drive prefixes.
pub fn sanitize_relative_path(raw: &Path) -> Result<PathBuf, StoreError> {
    let mut clean = PathBuf::new();
    for comp in raw.components() {
        match comp {
            Component::Normal(part) => clean.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(StoreError::UnsafePath(raw.display().to_string()));
            }
        }
    }
    if clean.as_os_str().is_empty() {
        return Err(StoreError::UnsafePath(raw.display().to_string()));
    }
    Ok(clean)
}

pub fn normalize_rel_key(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

// ------------------------------------------------------------------ SHA-256 (FIPS 180-4)

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

struct Sha256 {
    state: [u32; 8],
    len_bits: u64,
    buf: [u8; 64],
    buf_len: usize,
}

impl Sha256 {
    fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ],
            len_bits: 0,
            buf: [0u8; 64],
            buf_len: 0,
        }
    }

    fn update(&mut self, data: &[u8]) {
        self.len_bits = self
            .len_bits
            .wrapping_add((data.len() as u64).wrapping_mul(8));
        let mut offset = 0;

        if self.buf_len > 0 {
            let need = 64 - self.buf_len;
            if data.len() < need {
                self.buf[self.buf_len..self.buf_len + data.len()].copy_from_slice(data);
                self.buf_len += data.len();
                return;
            }
            self.buf[self.buf_len..64].copy_from_slice(&data[..need]);
            let block = self.buf;
            self.compress(&block);
            self.buf_len = 0;
            offset = need;
        }

        while offset + 64 <= data.len() {
            let block: [u8; 64] = data[offset..offset + 64].try_into().unwrap();
            self.compress(&block);
            offset += 64;
        }

        let rem = data.len() - offset;
        if rem > 0 {
            self.buf[..rem].copy_from_slice(&data[offset..]);
            self.buf_len = rem;
        }
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        let delta = [a, b, c, d, e, f, g, h];
        for (s, add) in self.state.iter_mut().zip(delta) {
            *s = s.wrapping_add(add);
        }
    }

    fn finalize_hex(mut self) -> String {
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;

        if self.buf_len > 56 {
            self.buf[self.buf_len..64].fill(0);
            let block = self.buf;
            self.compress(&block);
            self.buf_len = 0;
        }
        self.buf[self.buf_len..56].fill(0);
        self.buf[56..64].copy_from_slice(&self.len_bits.to_be_bytes());
        let block = self.buf;
        self.compress(&block);

        let mut hex = String::with_capacity(64);
        for word in self.state {
            use std::fmt::Write;
            let _ = write!(hex, "{word:08x}");
        }
        hex
    }
}

pub fn sha256_bytes(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hasher.finalize_hex()
}

pub fn sha256_file(path: &Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize_hex())
}

// ------------------------------------------------------------------ Versioned Store

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConfigRevision {
    pub revision: u64,
    pub timestamp_ms: u64,
    pub mod_version: Option<String>,
    pub schema_version: u32,
    pub sha256: String,
    pub note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManagedConfigEntry {
    pub relative_path: String,
    pub mod_id: Option<String>,
    pub format: ConfigFormat,
    pub scope: ConfigScope,
    pub schema_version: u32,
    pub mod_version: Option<String>,
    pub current_revision: u64,
    pub current_sha256: String,
    pub history: Vec<ConfigRevision>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConfigStoreIndex {
    pub schema_version: u32,
    pub instance_id: String,
    pub manual_bindings: BTreeMap<String, String>,
    pub entries: BTreeMap<String, ManagedConfigEntry>,
}

impl Default for ConfigStoreIndex {
    fn default() -> Self {
        Self {
            schema_version: 1,
            instance_id: "default".to_owned(),
            manual_bindings: BTreeMap::new(),
            entries: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ConfigStore {
    store_dir: PathBuf,
    pub index: ConfigStoreIndex,
}

impl ConfigStore {
    pub fn open_or_create(
        store_dir: impl Into<PathBuf>,
        instance_id: &str,
    ) -> Result<Self, StoreError> {
        let store_dir = store_dir.into();
        let manifest_path = store_dir.join(STORE_FILE_NAME);
        if manifest_path.is_file() {
            let content = fs::read_to_string(&manifest_path).map_err(io_at(&manifest_path))?;
            let index: ConfigStoreIndex = serde_json::from_str(&content)?;
            Ok(Self { store_dir, index })
        } else {
            Ok(Self {
                store_dir,
                index: ConfigStoreIndex {
                    instance_id: instance_id.to_owned(),
                    ..ConfigStoreIndex::default()
                },
            })
        }
    }

    pub fn store_dir(&self) -> &Path {
        &self.store_dir
    }

    pub fn save(&self) -> Result<PathBuf, StoreError> {
        fs::create_dir_all(&self.store_dir).map_err(io_at(&self.store_dir))?;
        let path = self.store_dir.join(STORE_FILE_NAME);
        fs::write(&path, serde_json::to_string_pretty(&self.index)?).map_err(io_at(&path))?;
        Ok(path)
    }

    pub fn set_manual_binding(&mut self, relative_path: &Path, mod_id: &str) {
        let key = normalize_rel_key(relative_path);
        let norm_mod = normalize_id(mod_id);
        self.index
            .manual_bindings
            .insert(key.clone(), norm_mod.clone());
        if let Some(entry) = self.index.entries.get_mut(&key) {
            entry.mod_id = Some(norm_mod);
        }
    }

    pub fn remove_manual_binding(&mut self, relative_path: &Path) -> Option<String> {
        self.index
            .manual_bindings
            .remove(&normalize_rel_key(relative_path))
    }

    pub fn get_entry(&self, relative_path: &Path) -> Option<&ManagedConfigEntry> {
        self.index.entries.get(&normalize_rel_key(relative_path))
    }

    pub fn get_history(&self, relative_path: &Path) -> &[ConfigRevision] {
        self.get_entry(relative_path)
            .map(|e| e.history.as_slice())
            .unwrap_or(&[])
    }

    pub fn configs_for_mod(&self, mod_id: &str) -> Vec<&ManagedConfigEntry> {
        let target = normalize_id(mod_id);
        self.index
            .entries
            .values()
            .filter(|e| e.mod_id.as_deref() == Some(target.as_str()))
            .collect()
    }

    /// Scans `config_root`, binds configs to `mods`, and records a new revision whenever
    /// a file's SHA-256 or bound mod version changes.
    pub fn sync_from_disk(
        &mut self,
        config_root: &Path,
        mods: &[&ModMetadata],
        note: &str,
    ) -> Result<Vec<ConfigBinding>, StoreError> {
        let discovery = discover_configs(config_root)?;
        let bindings = bind_configs_to_mods(&discovery.configs, mods, &self.index.manual_bindings);
        let mod_versions: BTreeMap<&str, &str> = mods
            .iter()
            .map(|m| (m.id.as_str(), m.version.as_str()))
            .collect();

        for (disc, binding) in discovery.configs.iter().zip(bindings.iter()) {
            let key = normalize_rel_key(&disc.relative_path);
            let sha256 = sha256_file(&disc.absolute_path).map_err(io_at(&disc.absolute_path))?;
            let mod_version = binding
                .mod_id
                .as_deref()
                .and_then(|id| mod_versions.get(id).map(|v| (*v).to_owned()));

            self.record_revision_internal(
                &key,
                binding.mod_id.clone(),
                disc.format.clone(),
                disc.scope,
                None,
                mod_version,
                sha256,
                note,
            );
        }

        Ok(bindings)
    }

    pub fn record_revision(
        &mut self,
        relative_path: &Path,
        mod_id: Option<String>,
        format: ConfigFormat,
        scope: ConfigScope,
        schema_version: u32,
        mod_version: Option<String>,
        sha256: String,
        note: &str,
    ) -> u64 {
        let key = normalize_rel_key(relative_path);
        self.record_revision_internal(
            &key,
            mod_id,
            format,
            scope,
            Some(schema_version),
            mod_version,
            sha256,
            note,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn record_revision_internal(
        &mut self,
        key: &str,
        mod_id: Option<String>,
        format: ConfigFormat,
        scope: ConfigScope,
        explicit_schema: Option<u32>,
        mod_version: Option<String>,
        sha256: String,
        note: &str,
    ) -> u64 {
        let ts = now_epoch_ms();
        match self.index.entries.get_mut(key) {
            Some(entry) => {
                entry.mod_id = mod_id;
                entry.format = format;
                entry.scope = scope;
                let next_schema = explicit_schema.unwrap_or(entry.schema_version);
                let changed = entry.current_sha256 != sha256
                    || entry.schema_version != next_schema
                    || entry.mod_version != mod_version;
                entry.schema_version = next_schema;
                entry.mod_version = mod_version.clone();
                if changed {
                    entry.current_revision += 1;
                    entry.current_sha256 = sha256.clone();
                    entry.history.push(ConfigRevision {
                        revision: entry.current_revision,
                        timestamp_ms: ts,
                        mod_version,
                        schema_version: next_schema,
                        sha256,
                        note: note.to_owned(),
                    });
                }
                entry.current_revision
            }
            None => {
                let schema_version = explicit_schema.unwrap_or(1);
                let entry = ManagedConfigEntry {
                    relative_path: key.to_owned(),
                    mod_id,
                    format,
                    scope,
                    schema_version,
                    mod_version: mod_version.clone(),
                    current_revision: 1,
                    current_sha256: sha256.clone(),
                    history: vec![ConfigRevision {
                        revision: 1,
                        timestamp_ms: ts,
                        mod_version,
                        schema_version,
                        sha256,
                        note: note.to_owned(),
                    }],
                };
                self.index.entries.insert(key.to_owned(), entry);
                1
            }
        }
    }

    // ------------------------------------------------------------------ Import / Export

    pub fn export_zip_bundle(
        &self,
        config_root: &Path,
        zip_path: &Path,
        filter: &ExportFilter,
    ) -> Result<ExportReport, StoreError> {
        let discovery = discover_configs(config_root)?;
        if let Some(parent) = zip_path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent).map_err(io_at(parent))?;
            }
        }

        let mut bundle_files = Vec::new();
        let file = File::create(zip_path).map_err(io_at(zip_path))?;
        let mut zip = ZipWriter::new(file);
        let opts = SimpleFileOptions::default();

        for disc in &discovery.configs {
            let key = normalize_rel_key(&disc.relative_path);
            let managed = self.index.entries.get(&key);
            let mod_id = managed.and_then(|m| m.mod_id.clone());

            if !filter.matches(mod_id.as_deref(), disc.scope) {
                continue;
            }

            let safe_rel = sanitize_relative_path(&disc.relative_path)?;
            let archive_path = format!("configs/{}", normalize_rel_key(&safe_rel));
            let bytes = fs::read(&disc.absolute_path).map_err(io_at(&disc.absolute_path))?;
            let sha256 = sha256_bytes(&bytes);

            zip.start_file(&archive_path, opts)?;
            zip.write_all(&bytes).map_err(io_at(zip_path))?;

            bundle_files.push(BundleFileMeta {
                relative_path: normalize_rel_key(&safe_rel),
                mod_id,
                mod_version: managed.and_then(|m| m.mod_version.clone()),
                schema_version: managed.map(|m| m.schema_version).unwrap_or(1),
                format: disc.format.clone(),
                scope: disc.scope,
                sha256,
                size_bytes: bytes.len() as u64,
            });
        }

        let manifest = BundleManifest {
            schema_version: 1,
            exported_at_ms: now_epoch_ms(),
            source_instance: self.index.instance_id.clone(),
            files: bundle_files.clone(),
        };
        zip.start_file(BUNDLE_MANIFEST_ENTRY, opts)?;
        zip.write_all(serde_json::to_string_pretty(&manifest)?.as_bytes())
            .map_err(io_at(zip_path))?;
        zip.finish()?;

        Ok(ExportReport {
            destination: zip_path.to_path_buf(),
            exported_count: bundle_files.len(),
            files: bundle_files,
        })
    }

    pub fn import_zip_bundle(
        &mut self,
        zip_path: &Path,
        target_config_root: &Path,
        options: &ImportOptions,
    ) -> Result<ImportReport, StoreError> {
        let file = File::open(zip_path).map_err(io_at(zip_path))?;
        let mut archive = ZipArchive::new(file)?;

        let manifest: BundleManifest = {
            let mut manifest_entry = archive.by_name(BUNDLE_MANIFEST_ENTRY).map_err(|_| {
                StoreError::InvalidBundle(format!("missing `{BUNDLE_MANIFEST_ENTRY}`"))
            })?;
            let mut raw = String::new();
            manifest_entry
                .read_to_string(&mut raw)
                .map_err(io_at(zip_path))?;
            serde_json::from_str(&raw)?
        };

        let mut imported = Vec::new();
        let mut skipped = Vec::new();

        for meta in &manifest.files {
            if !options.filter.matches(meta.mod_id.as_deref(), meta.scope) {
                skipped.push((meta.relative_path.clone(), "filtered out".to_owned()));
                continue;
            }

            let safe_rel = sanitize_relative_path(Path::new(&meta.relative_path))?;
            let archive_entry_name = format!("configs/{}", normalize_rel_key(&safe_rel));
            let dest_path = target_config_root.join(&safe_rel);

            if dest_path.exists() {
                match options.conflict_policy {
                    ImportConflictPolicy::FailOnExisting => {
                        return Err(StoreError::ImportConflict(meta.relative_path.clone()));
                    }
                    ImportConflictPolicy::SkipExisting => {
                        skipped.push((meta.relative_path.clone(), "already exists".to_owned()));
                        continue;
                    }
                    ImportConflictPolicy::Overwrite => {}
                }
            }

            let mut entry = archive.by_name(&archive_entry_name).map_err(|_| {
                StoreError::InvalidBundle(format!(
                    "manifest references missing archive entry `{archive_entry_name}`"
                ))
            })?;
            let mut bytes = Vec::new();
            entry.read_to_end(&mut bytes).map_err(io_at(zip_path))?;

            if options.verify_checksums {
                let actual = sha256_bytes(&bytes);
                if !actual.eq_ignore_ascii_case(&meta.sha256) {
                    return Err(StoreError::ChecksumMismatch {
                        path: meta.relative_path.clone(),
                        expected: meta.sha256.clone(),
                        actual,
                    });
                }
            }

            if !options.dry_run {
                if let Some(parent) = dest_path.parent() {
                    if !parent.as_os_str().is_empty() {
                        fs::create_dir_all(parent).map_err(io_at(parent))?;
                    }
                }
                fs::write(&dest_path, &bytes).map_err(io_at(&dest_path))?;
                let sha = sha256_bytes(&bytes);
                self.record_revision_internal(
                    &normalize_rel_key(&safe_rel),
                    meta.mod_id.clone(),
                    meta.format.clone(),
                    meta.scope,
                    Some(meta.schema_version),
                    meta.mod_version.clone(),
                    sha,
                    &format!("imported from bundle ({})", manifest.source_instance),
                );
            }

            imported.push(meta.relative_path.clone());
        }

        Ok(ImportReport {
            dry_run: options.dry_run,
            imported,
            skipped,
        })
    }

    pub fn export_directory(
        &self,
        config_root: &Path,
        dest_dir: &Path,
        filter: &ExportFilter,
    ) -> Result<ExportReport, StoreError> {
        let discovery = discover_configs(config_root)?;
        fs::create_dir_all(dest_dir).map_err(io_at(dest_dir))?;
        let mut files = Vec::new();

        for disc in &discovery.configs {
            let key = normalize_rel_key(&disc.relative_path);
            let managed = self.index.entries.get(&key);
            let mod_id = managed.and_then(|m| m.mod_id.clone());
            if !filter.matches(mod_id.as_deref(), disc.scope) {
                continue;
            }
            let safe_rel = sanitize_relative_path(&disc.relative_path)?;
            let out_path = dest_dir.join(&safe_rel);
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent).map_err(io_at(parent))?;
            }
            let bytes = fs::read(&disc.absolute_path).map_err(io_at(&disc.absolute_path))?;
            fs::write(&out_path, &bytes).map_err(io_at(&out_path))?;
            files.push(BundleFileMeta {
                relative_path: normalize_rel_key(&safe_rel),
                mod_id,
                mod_version: managed.and_then(|m| m.mod_version.clone()),
                schema_version: managed.map(|m| m.schema_version).unwrap_or(1),
                format: disc.format.clone(),
                scope: disc.scope,
                sha256: sha256_bytes(&bytes),
                size_bytes: bytes.len() as u64,
            });
        }

        Ok(ExportReport {
            destination: dest_dir.to_path_buf(),
            exported_count: files.len(),
            files,
        })
    }

    pub fn import_directory(
        &mut self,
        source_dir: &Path,
        target_config_root: &Path,
        mods: &[&ModMetadata],
        options: &ImportOptions,
    ) -> Result<ImportReport, StoreError> {
        let discovery = discover_configs(source_dir)?;
        let bindings = bind_configs_to_mods(&discovery.configs, mods, &self.index.manual_bindings);
        let mut imported = Vec::new();
        let mut skipped = Vec::new();

        for (disc, binding) in discovery.configs.iter().zip(bindings.iter()) {
            let rel_key = normalize_rel_key(&disc.relative_path);
            if !options
                .filter
                .matches(binding.mod_id.as_deref(), disc.scope)
            {
                skipped.push((rel_key, "filtered out".to_owned()));
                continue;
            }
            let safe_rel = sanitize_relative_path(&disc.relative_path)?;
            let dest_path = target_config_root.join(&safe_rel);
            if dest_path.exists() {
                match options.conflict_policy {
                    ImportConflictPolicy::FailOnExisting => {
                        return Err(StoreError::ImportConflict(rel_key));
                    }
                    ImportConflictPolicy::SkipExisting => {
                        skipped.push((rel_key, "already exists".to_owned()));
                        continue;
                    }
                    ImportConflictPolicy::Overwrite => {}
                }
            }
            if !options.dry_run {
                if let Some(parent) = dest_path.parent() {
                    fs::create_dir_all(parent).map_err(io_at(parent))?;
                }
                let bytes = fs::read(&disc.absolute_path).map_err(io_at(&disc.absolute_path))?;
                fs::write(&dest_path, &bytes).map_err(io_at(&dest_path))?;
                let sha = sha256_bytes(&bytes);
                self.record_revision_internal(
                    &rel_key,
                    binding.mod_id.clone(),
                    disc.format.clone(),
                    disc.scope,
                    None,
                    None,
                    sha,
                    "imported from directory",
                );
            }
            imported.push(rel_key);
        }

        Ok(ImportReport {
            dry_run: options.dry_run,
            imported,
            skipped,
        })
    }
}

#[derive(Debug, Clone, Default)]
pub struct ExportFilter {
    pub mod_ids: Option<BTreeSet<String>>,
    pub scopes: Option<BTreeSet<ConfigScope>>,
    pub include_unbound: bool,
}

impl ExportFilter {
    pub fn all() -> Self {
        Self {
            mod_ids: None,
            scopes: None,
            include_unbound: true,
        }
    }

    pub fn for_mods<S: AsRef<str>>(ids: impl IntoIterator<Item = S>) -> Self {
        Self {
            mod_ids: Some(ids.into_iter().map(|s| normalize_id(s.as_ref())).collect()),
            scopes: None,
            include_unbound: false,
        }
    }

    pub fn matches(&self, mod_id: Option<&str>, scope: ConfigScope) -> bool {
        if let Some(allowed_scopes) = &self.scopes {
            if !allowed_scopes.contains(&scope) {
                return false;
            }
        }
        match (&self.mod_ids, mod_id) {
            (None, None) => self.include_unbound,
            (None, Some(_)) => true,
            (Some(_), None) => self.include_unbound,
            (Some(set), Some(id)) => set.contains(&normalize_id(id)),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportConflictPolicy {
    Overwrite,
    SkipExisting,
    FailOnExisting,
}

#[derive(Debug, Clone)]
pub struct ImportOptions {
    pub conflict_policy: ImportConflictPolicy,
    pub dry_run: bool,
    pub verify_checksums: bool,
    pub filter: ExportFilter,
}

impl Default for ImportOptions {
    fn default() -> Self {
        Self {
            conflict_policy: ImportConflictPolicy::Overwrite,
            dry_run: false,
            verify_checksums: true,
            filter: ExportFilter::all(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BundleFileMeta {
    pub relative_path: String,
    pub mod_id: Option<String>,
    pub mod_version: Option<String>,
    pub schema_version: u32,
    pub format: ConfigFormat,
    pub scope: ConfigScope,
    pub sha256: String,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BundleManifest {
    pub schema_version: u32,
    pub exported_at_ms: u64,
    pub source_instance: String,
    pub files: Vec<BundleFileMeta>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ExportReport {
    pub destination: PathBuf,
    pub exported_count: usize,
    pub files: Vec<BundleFileMeta>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ImportReport {
    pub dry_run: bool,
    pub imported: Vec<String>,
    pub skipped: Vec<(String, String)>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mod_manager::metadata::common::LoaderKind;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "mod-engine-cfg-store-{tag}-{}-{}",
                std::process::id(),
                now_epoch_ms()
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn tracks_config_revisions_and_persists_manifest() {
        let root = TempDir::new("revisions");
        let cfg_dir = root.0.join("config");
        let store_dir = root.0.join("store");
        fs::create_dir_all(&cfg_dir).unwrap();
        fs::write(cfg_dir.join("sodium.json"), r#"{"vsync": true}"#).unwrap();

        let sodium = ModMetadata::new(LoaderKind::Fabric, "sodium", None, "0.5.8".into());
        let mut store = ConfigStore::open_or_create(&store_dir, "survival").unwrap();
        store
            .sync_from_disk(&cfg_dir, &[&sodium], "initial")
            .unwrap();
        assert_eq!(store.get_history(Path::new("sodium.json")).len(), 1);

        // Modify config -> revision bumps to 2
        fs::write(cfg_dir.join("sodium.json"), r#"{"vsync": false}"#).unwrap();
        store
            .sync_from_disk(&cfg_dir, &[&sodium], "toggled vsync")
            .unwrap();
        let history = store.get_history(Path::new("sodium.json"));
        assert_eq!(history.len(), 2);
        assert_eq!(history[1].revision, 2);

        store.save().unwrap();
        let reloaded = ConfigStore::open_or_create(&store_dir, "survival").unwrap();
        assert_eq!(reloaded.get_history(Path::new("sodium.json")).len(), 2);
    }

    #[test]
    fn exports_and_imports_zip_bundle_with_checksum_verification() {
        let root = TempDir::new("bundle");
        let src_cfg = root.0.join("src_cfg");
        let dst_cfg = root.0.join("dst_cfg");
        let store_dir = root.0.join("store");
        let bundle_path = root.0.join("export.zip");
        fs::create_dir_all(&src_cfg).unwrap();
        fs::write(src_cfg.join("sodium.json"), r#"{"clouds": false}"#).unwrap();
        fs::write(src_cfg.join("other.toml"), "enabled = true\n").unwrap();

        let sodium = ModMetadata::new(LoaderKind::Fabric, "sodium", None, "0.5.8".into());
        let mut src_store = ConfigStore::open_or_create(&store_dir, "pack-a").unwrap();
        src_store
            .sync_from_disk(&src_cfg, &[&sodium], "snapshot")
            .unwrap();

        let export = src_store
            .export_zip_bundle(&src_cfg, &bundle_path, &ExportFilter::for_mods(["sodium"]))
            .unwrap();
        assert_eq!(export.exported_count, 1);

        let mut dst_store =
            ConfigStore::open_or_create(root.0.join("dst_store"), "pack-b").unwrap();
        let import = dst_store
            .import_zip_bundle(&bundle_path, &dst_cfg, &ImportOptions::default())
            .unwrap();
        assert_eq!(import.imported, vec!["sodium.json"]);
        assert!(dst_cfg.join("sodium.json").is_file());
        assert!(!dst_cfg.join("other.toml").exists());
    }
}
