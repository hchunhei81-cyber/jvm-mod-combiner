//! Configuration snapshot backups, integrity verification, retention pruning,
//! and rollback-safe configuration restoration.

use std::{
    collections::BTreeSet,
    fs, io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::mod_manager::metadata::common::normalize_id;

use super::discovery::{discover_configs, ConfigFormat, ConfigScope, DiscoveryError};
use super::store::{
    normalize_rel_key, now_epoch_ms, sanitize_relative_path, sha256_file, ConfigStore,
    ExportFilter, StoreError,
};

static SNAPSHOT_SEQ: AtomicU64 = AtomicU64::new(0);
const SNAPSHOT_MANIFEST_FILE: &str = "snapshot.json";

#[derive(Debug, Error)]
pub enum BackupError {
    #[error("io error at {path}: {source}")]
    Io { path: PathBuf, source: io::Error },
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("discovery error: {0}")]
    Discovery(#[from] DiscoveryError),
    #[error("store error: {0}")]
    Store(#[from] StoreError),
    #[error("invalid snapshot id: `{0}`")]
    InvalidSnapshotId(String),
    #[error("snapshot manifest id does not match directory: `{0}`")]
    SnapshotIdMismatch(String),
    #[error("unsafe snapshot filesystem path: {0}")]
    UnsafePath(PathBuf),
    #[error("snapshot `{0}` not found")]
    NotFound(String),
    #[error("snapshot `{snapshot_id}` failed verification: {errors:?}")]
    CorruptSnapshot {
        snapshot_id: String,
        errors: Vec<String>,
    },
}

fn io_at(path: &Path) -> impl Fn(io::Error) -> BackupError {
    let path = path.to_path_buf();
    move |source| BackupError::Io {
        path: path.clone(),
        source,
    }
}

fn validate_snapshot_id(snapshot_id: &str) -> Result<(), BackupError> {
    let parts: Vec<_> = snapshot_id.split('-').collect();
    if parts.len() != 4
        || parts[0] != "snap"
        || parts[1..]
            .iter()
            .any(|part| part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()))
    {
        return Err(BackupError::InvalidSnapshotId(snapshot_id.to_owned()));
    }
    Ok(())
}

fn require_real_directory(path: &Path) -> Result<(), BackupError> {
    let metadata = fs::symlink_metadata(path).map_err(io_at(path))?;
    if !metadata.file_type().is_dir() {
        return Err(BackupError::UnsafePath(path.to_path_buf()));
    }
    Ok(())
}

fn canonical_real_directory(path: &Path) -> Result<PathBuf, BackupError> {
    let metadata = fs::symlink_metadata(path).map_err(io_at(path))?;
    if !metadata.file_type().is_dir() {
        return Err(BackupError::UnsafePath(path.to_path_buf()));
    }

    let canonical = fs::canonicalize(path).map_err(io_at(path))?;
    require_real_directory(&canonical)?;
    Ok(canonical)
}

fn prepare_backup_root(path: &Path) -> Result<PathBuf, BackupError> {
    let name = path
        .file_name()
        .ok_or_else(|| BackupError::UnsafePath(path.to_path_buf()))?;
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let canonical_parent = canonical_real_directory(parent)?;
    let root = canonical_parent.join(name);

    match fs::symlink_metadata(&root) {
        Ok(meta) if meta.file_type().is_dir() => {}
        Ok(_) => return Err(BackupError::UnsafePath(root)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            fs::create_dir(&root).map_err(io_at(&root))?;
        }
        Err(err) => return Err(io_at(&root)(err)),
    }

    require_real_directory(&root)?;
    Ok(root)
}

fn create_safe_parent_directories(root: &Path, relative: &Path) -> Result<(), BackupError> {
    let parent = relative.parent().unwrap_or_else(|| Path::new(""));
    let mut current = root.to_path_buf();

    for component in parent.components() {
        current.push(component.as_os_str());
        match fs::symlink_metadata(&current) {
            Ok(meta) if meta.file_type().is_dir() => {}
            Ok(_) => return Err(BackupError::UnsafePath(current)),
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                fs::create_dir(&current).map_err(io_at(&current))?;
                require_real_directory(&current)?;
            }
            Err(err) => return Err(io_at(&current)(err)),
        }
    }
    Ok(())
}

fn require_regular_file(path: &Path) -> Result<(), BackupError> {
    let metadata = fs::symlink_metadata(path).map_err(io_at(path))?;
    if !metadata.file_type().is_file() {
        return Err(BackupError::UnsafePath(path.to_path_buf()));
    }
    Ok(())
}

fn validate_path_chain(root: &Path, relative: &Path) -> Result<PathBuf, BackupError> {
    require_real_directory(root)?;
    let safe_rel = sanitize_relative_path(relative)?;
    let mut current = root.to_path_buf();
    let components: Vec<_> = safe_rel.components().collect();

    for (index, component) in components.iter().enumerate() {
        current.push(component.as_os_str());
        match fs::symlink_metadata(&current) {
            Ok(meta) if index + 1 == components.len() => {
                if !meta.file_type().is_file() {
                    return Err(BackupError::UnsafePath(current));
                }
            }
            Ok(meta) if meta.file_type().is_dir() => {}
            Ok(_) => return Err(BackupError::UnsafePath(current)),
            Err(err) if err.kind() == io::ErrorKind::NotFound => break,
            Err(err) => return Err(io_at(&current)(err)),
        }
    }
    Ok(safe_rel)
}

fn rollback_writes_checked(records: &[(PathBuf, Option<Vec<u8>>)]) -> Result<(), BackupError> {
    let mut failures = Vec::new();
    for (path, original) in records.iter().rev() {
        let result = match original {
            Some(bytes) => fs::write(path, bytes),
            None => match fs::remove_file(path) {
                Ok(()) => Ok(()),
                Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(err) => Err(err),
            },
        };
        if let Err(err) = result {
            failures.push(format!("{}: {err}", path.display()));
        }
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(BackupError::CorruptSnapshot {
            snapshot_id: "rollback-failed".to_owned(),
            errors: failures,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupFileEntry {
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
pub struct BackupManifest {
    pub schema_version: u32,
    pub snapshot_id: String,
    pub instance_id: String,
    pub created_at_ms: u64,
    pub label: String,
    pub files: Vec<BackupFileEntry>,
}

#[derive(Debug, Clone, Serialize)]
pub struct BackupVerification {
    pub snapshot_id: String,
    pub passed: bool,
    pub verified_files: usize,
    pub errors: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct RestoreOptions {
    pub mod_ids: Option<BTreeSet<String>>,
    pub relative_paths: Option<BTreeSet<String>>,
    pub delete_extra_files: bool,
    pub create_safety_backup: bool,
    pub dry_run: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct RestoreReport {
    pub snapshot_id: String,
    pub dry_run: bool,
    pub restored_files: Vec<String>,
    pub deleted_files: Vec<String>,
    pub skipped_files: Vec<String>,
    pub safety_snapshot_id: Option<String>,
}

pub struct ConfigBackupManager {
    backup_root: PathBuf,
}

impl ConfigBackupManager {
    pub fn new(backup_root: impl Into<PathBuf>) -> Self {
        Self {
            backup_root: backup_root.into(),
        }
    }

    pub fn backup_root(&self) -> &Path {
        &self.backup_root
    }

    pub fn snapshot_dir(&self, snapshot_id: &str) -> PathBuf {
        self.backup_root.join(snapshot_id)
    }

    pub fn snapshot_files_dir(&self, snapshot_id: &str) -> PathBuf {
        self.snapshot_dir(snapshot_id).join("files")
    }

    pub fn create_backup(
        &self,
        config_root: &Path,
        store: Option<&ConfigStore>,
        instance_id: &str,
        label: &str,
        filter: &ExportFilter,
    ) -> Result<BackupManifest, BackupError> {
        let canonical_config_root = canonical_real_directory(config_root)?;
        let backup_root = prepare_backup_root(&self.backup_root)?;
        let discovery = discover_configs(&canonical_config_root)?;

        let ts = now_epoch_ms();
        let seq = SNAPSHOT_SEQ.fetch_add(1, Ordering::Relaxed);
        let snapshot_id = format!("snap-{ts}-{}-{seq}", std::process::id());
        let snap_dir = backup_root.join(&snapshot_id);

        // Exclusive creation: never reuse or overwrite an existing snapshot directory.
        fs::create_dir(&snap_dir).map_err(io_at(&snap_dir))?;
        let files_dir = snap_dir.join("files");

        let operation = (|| -> Result<BackupManifest, BackupError> {
            fs::create_dir(&files_dir).map_err(io_at(&files_dir))?;

            let mut entries = Vec::new();
            for disc in &discovery.configs {
                let rel_key = normalize_rel_key(&disc.relative_path);
                let managed = store.and_then(|s| s.index.entries.get(&rel_key));
                let mod_id = managed.and_then(|m| m.mod_id.clone());

                if !filter.matches(mod_id.as_deref(), disc.scope) {
                    continue;
                }

                let safe_rel = sanitize_relative_path(&disc.relative_path)?;
                let source_rel = validate_path_chain(&canonical_config_root, &safe_rel)?;
                let source_file = canonical_config_root.join(source_rel);
                require_regular_file(&source_file)?;

                create_safe_parent_directories(&files_dir, &safe_rel)?;
                let backup_file = files_dir.join(&safe_rel);

                // Read only after validating the source chain, then write into the
                // exclusively-created snapshot tree.
                let bytes = fs::read(&source_file).map_err(io_at(&source_file))?;
                fs::write(&backup_file, &bytes).map_err(io_at(&backup_file))?;

                let size_bytes = bytes.len() as u64;
                let sha256 = sha256_file(&backup_file).map_err(io_at(&backup_file))?;

                entries.push(BackupFileEntry {
                    relative_path: rel_key,
                    mod_id,
                    mod_version: managed.and_then(|m| m.mod_version.clone()),
                    schema_version: managed.map(|m| m.schema_version).unwrap_or(1),
                    format: disc.format.clone(),
                    scope: disc.scope,
                    sha256,
                    size_bytes,
                });
            }

            let manifest = BackupManifest {
                schema_version: 1,
                snapshot_id: snapshot_id.clone(),
                instance_id: instance_id.to_owned(),
                created_at_ms: ts,
                label: label.to_owned(),
                files: entries,
            };

            // Manifest is written last; its presence marks a completed snapshot.
            let manifest_path = snap_dir.join(SNAPSHOT_MANIFEST_FILE);
            let manifest_bytes = serde_json::to_vec_pretty(&manifest)?;
            fs::write(&manifest_path, manifest_bytes).map_err(io_at(&manifest_path))?;

            Ok(manifest)
        })();

        match operation {
            Ok(manifest) => Ok(manifest),
            Err(operation_error) => match fs::remove_dir_all(&snap_dir) {
                Ok(()) => Err(operation_error),
                Err(cleanup_error) => Err(BackupError::CorruptSnapshot {
                    snapshot_id,
                    errors: vec![
                        format!("snapshot creation failed: {operation_error}"),
                        format!(
                            "partial snapshot cleanup failed at {}: {cleanup_error}",
                            snap_dir.display()
                        ),
                    ],
                }),
            },
        }
    }

    pub fn load_manifest(&self, snapshot_id: &str) -> Result<BackupManifest, BackupError> {
        validate_snapshot_id(snapshot_id)?;

        match fs::symlink_metadata(&self.backup_root) {
            Ok(meta) if meta.file_type().is_dir() => {}
            Ok(_) => return Err(BackupError::UnsafePath(self.backup_root.clone())),
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return Err(BackupError::NotFound(snapshot_id.to_owned()));
            }
            Err(err) => return Err(io_at(&self.backup_root)(err)),
        }

        let snapshot_dir = self.snapshot_dir(snapshot_id);
        require_real_directory(&snapshot_dir)?;

        let path = snapshot_dir.join(SNAPSHOT_MANIFEST_FILE);
        require_regular_file(&path)?;

        let content = fs::read_to_string(&path).map_err(io_at(&path))?;
        let manifest: BackupManifest = serde_json::from_str(&content)?;
        if manifest.snapshot_id != snapshot_id {
            return Err(BackupError::SnapshotIdMismatch(snapshot_id.to_owned()));
        }
        Ok(manifest)
    }

    /// Lists all snapshots sorted newest-first.
    pub fn list_backups(&self) -> Result<Vec<BackupManifest>, BackupError> {
        let root_meta = match fs::symlink_metadata(&self.backup_root) {
            Ok(meta) => meta,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(io_at(&self.backup_root)(err)),
        };
        if !root_meta.file_type().is_dir() {
            return Err(BackupError::UnsafePath(self.backup_root.clone()));
        }

        let mut backups = Vec::new();
        for entry in fs::read_dir(&self.backup_root).map_err(io_at(&self.backup_root))? {
            let entry = entry.map_err(io_at(&self.backup_root))?;
            let file_type = entry.file_type().map_err(io_at(&entry.path()))?;
            if !file_type.is_dir() {
                continue;
            }

            let Some(snapshot_id) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if validate_snapshot_id(&snapshot_id).is_err() {
                continue;
            }

            let manifest_path = entry.path().join(SNAPSHOT_MANIFEST_FILE);
            let Ok(meta) = fs::symlink_metadata(&manifest_path) else {
                continue;
            };
            if !meta.file_type().is_file() {
                continue;
            }

            let Ok(content) = fs::read_to_string(&manifest_path) else {
                continue;
            };
            let Ok(manifest) = serde_json::from_str::<BackupManifest>(&content) else {
                continue;
            };
            if manifest.snapshot_id != snapshot_id {
                continue;
            }
            backups.push(manifest);
        }

        backups.sort_by(|a, b| a.snapshot_id.cmp(&b.snapshot_id));
        Ok(backups)
    }

    pub fn verify_backup(&self, snapshot_id: &str) -> Result<BackupVerification, BackupError> {
        let manifest = self.load_manifest(snapshot_id)?;
        let files_dir = self.snapshot_files_dir(snapshot_id);
        let mut errors = Vec::new();
        let mut verified_files = 0;

        for entry in &manifest.files {
            let safe_rel = match sanitize_relative_path(Path::new(&entry.relative_path)) {
                Ok(p) => p,
                Err(err) => {
                    errors.push(err.to_string());
                    continue;
                }
            };
            let backed_rel = match validate_path_chain(&files_dir, &safe_rel) {
                Ok(path) => path,
                Err(err) => {
                    errors.push(format!(
                        "unsafe or missing snapshot path `{}`: {err}",
                        entry.relative_path
                    ));
                    continue;
                }
            };
            let backed_file = files_dir.join(backed_rel);
            let Ok(meta) = fs::symlink_metadata(&backed_file) else {
                errors.push(format!("missing snapshot file `{}`", entry.relative_path));
                continue;
            };
            if !meta.file_type().is_file() {
                errors.push(format!("`{}` is not a regular file", entry.relative_path));
                continue;
            }
            if meta.len() != entry.size_bytes {
                errors.push(format!(
                    "size mismatch for `{}`: expected {}, got {}",
                    entry.relative_path,
                    entry.size_bytes,
                    meta.len()
                ));
                continue;
            }
            match sha256_file(&backed_file) {
                Ok(actual) if actual.eq_ignore_ascii_case(&entry.sha256) => {
                    verified_files += 1;
                }
                Ok(actual) => {
                    errors.push(format!(
                        "sha256 mismatch for `{}`: expected {}, got {actual}",
                        entry.relative_path, entry.sha256
                    ));
                }
                Err(err) => {
                    errors.push(format!("cannot hash `{}`: {err}", entry.relative_path));
                }
            }
        }

        Ok(BackupVerification {
            snapshot_id: snapshot_id.to_owned(),
            passed: errors.is_empty(),
            verified_files,
            errors,
        })
    }

    /// Restores configuration files from `snapshot_id` into `target_config_dir`.
    /// Verifies the snapshot first, optionally creates a pre-restore safety snapshot,
    /// and rolls back partial writes if an error occurs during restoration.
    pub fn restore_backup(
        &self,
        snapshot_id: &str,
        target_config_dir: &Path,
        mut store: Option<&mut ConfigStore>,
        options: &RestoreOptions,
    ) -> Result<RestoreReport, BackupError> {
        let verification = self.verify_backup(snapshot_id)?;
        if !verification.passed {
            return Err(BackupError::CorruptSnapshot {
                snapshot_id: snapshot_id.to_owned(),
                errors: verification.errors,
            });
        }

        let manifest = self.load_manifest(snapshot_id)?;
        let files_dir = self.snapshot_files_dir(snapshot_id);
        require_real_directory(&files_dir)?;

        if !options.dry_run {
            require_real_directory(target_config_dir)?;
        }

        let safety_snapshot_id = if !options.dry_run && options.create_safety_backup {
            let store_ref = store.as_deref();
            let snap = self.create_backup(
                target_config_dir,
                store_ref,
                &manifest.instance_id,
                &format!("pre-restore safety backup before {snapshot_id}"),
                &ExportFilter::all(),
            )?;
            Some(snap.snapshot_id)
        } else {
            None
        };

        let normalized_mod_filter: Option<BTreeSet<String>> = options
            .mod_ids
            .as_ref()
            .map(|set| set.iter().map(|id| normalize_id(id)).collect());

        let mut restored_files = Vec::new();
        let mut skipped_files = Vec::new();
        let mut restored_set = BTreeSet::new();
        let mut deleted_files = Vec::new();
        let mut rollback_originals: Vec<(PathBuf, Option<Vec<u8>>)> = Vec::new();
        let store_before = store.as_deref().cloned();

        let operation = (|| -> Result<(), BackupError> {
            for entry in &manifest.files {
                let mod_ok = match (&normalized_mod_filter, &entry.mod_id) {
                    (None, _) => true,
                    (Some(_), None) => false,
                    (Some(set), Some(id)) => set.contains(&normalize_id(id)),
                };
                let path_ok = options
                    .relative_paths
                    .as_ref()
                    .is_none_or(|set| set.contains(&entry.relative_path));

                if !mod_ok || !path_ok {
                    skipped_files.push(entry.relative_path.clone());
                    continue;
                }

                let safe_rel = sanitize_relative_path(Path::new(&entry.relative_path))?;
                let src_rel = validate_path_chain(&files_dir, &safe_rel)?;
                let src_file = files_dir.join(src_rel);
                require_regular_file(&src_file)?;

                let dst_file = target_config_dir.join(&safe_rel);
                if !options.dry_run {
                    let mut current = target_config_dir.to_path_buf();
                    let parts: Vec<_> = safe_rel.components().collect();
                    for component in parts.iter().take(parts.len().saturating_sub(1)) {
                        current.push(component.as_os_str());
                        match fs::symlink_metadata(&current) {
                            Ok(meta) if meta.file_type().is_dir() => {}
                            Ok(_) => return Err(BackupError::UnsafePath(current)),
                            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                            Err(err) => return Err(io_at(&current)(err)),
                        }
                    }

                    let previous = match fs::symlink_metadata(&dst_file) {
                        Ok(meta) if meta.file_type().is_file() => {
                            Some(fs::read(&dst_file).map_err(io_at(&dst_file))?)
                        }
                        Ok(_) => return Err(BackupError::UnsafePath(dst_file.clone())),
                        Err(err) if err.kind() == io::ErrorKind::NotFound => None,
                        Err(err) => return Err(io_at(&dst_file)(err)),
                    };
                    rollback_originals.push((dst_file.clone(), previous));

                    if let Some(parent) = dst_file.parent() {
                        fs::create_dir_all(parent).map_err(io_at(parent))?;
                        require_real_directory(parent)?;
                    }

                    let bytes = fs::read(&src_file).map_err(io_at(&src_file))?;
                    fs::write(&dst_file, &bytes).map_err(io_at(&dst_file))?;

                    if let Some(store_ref) = store.as_deref_mut() {
                        store_ref.record_revision(
                            &safe_rel,
                            entry.mod_id.clone(),
                            entry.format.clone(),
                            entry.scope,
                            entry.schema_version,
                            entry.mod_version.clone(),
                            entry.sha256.clone(),
                            &format!("restored from snapshot {snapshot_id}"),
                        );
                    }
                }

                restored_set.insert(entry.relative_path.clone());
                restored_files.push(entry.relative_path.clone());
            }

            if options.delete_extra_files {
                let live = discover_configs(target_config_dir)?;
                for disc in live.configs {
                    let rel_key = normalize_rel_key(&disc.relative_path);
                    if restored_set.contains(&rel_key) {
                        continue;
                    }
                    if !options.dry_run {
                        let safe_rel = validate_path_chain(target_config_dir, &disc.relative_path)?;
                        let path = target_config_dir.join(safe_rel);
                        let previous = fs::read(&path).map_err(io_at(&path))?;
                        rollback_originals.push((path.clone(), Some(previous)));
                        fs::remove_file(&path).map_err(io_at(&path))?;
                    }
                    deleted_files.push(rel_key);
                }
            }
            Ok(())
        })();

        if let Err(operation_error) = operation {
            let rollback_result = rollback_writes_checked(&rollback_originals);
            if let (Some(store_ref), Some(previous)) = (store.as_deref_mut(), store_before) {
                *store_ref = previous;
            }
            if let Err(rollback_error) = rollback_result {
                return Err(rollback_error);
            }
            return Err(operation_error);
        }

        Ok(RestoreReport {
            snapshot_id: snapshot_id.to_owned(),
            dry_run: options.dry_run,
            restored_files,
            deleted_files,
            skipped_files,
            safety_snapshot_id,
        })
    }

    /// Removes snapshots older than the newest `keep_latest` entries.
    pub fn prune_backups(&self, keep_latest: usize) -> Result<Vec<String>, BackupError> {
        let all = self.list_backups()?;
        let mut removed = Vec::new();

        for old in all.into_iter().skip(keep_latest) {
            validate_snapshot_id(&old.snapshot_id)?;
            let dir = self.snapshot_dir(&old.snapshot_id);
            require_real_directory(&dir)?;

            // Re-read and authenticate the manifest immediately before deletion.
            let manifest = self.load_manifest(&old.snapshot_id)?;
            if manifest.snapshot_id != old.snapshot_id {
                return Err(BackupError::SnapshotIdMismatch(old.snapshot_id));
            }

            fs::remove_dir_all(&dir).map_err(io_at(&dir))?;
            removed.push(old.snapshot_id);
        }
        Ok(removed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mod_manager::metadata::common::{LoaderKind, ModMetadata};

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str) -> Self {
            let seq = SNAPSHOT_SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "mod-engine-cfg-backup-{tag}-{}-{}-{seq}",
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
    fn creates_verifies_and_restores_backup_with_safety_snapshot() {
        let root = TempDir::new("restore");
        let cfg_dir = root.0.join("config");
        let backup_dir = root.0.join("backups");
        let store_dir = root.0.join("store");
        fs::create_dir_all(&cfg_dir).unwrap();
        fs::write(cfg_dir.join("sodium.json"), r#"{"particles": "all"}"#).unwrap();

        let sodium = ModMetadata::new(LoaderKind::Fabric, "sodium", None, "0.5.8".into());
        let mut store = ConfigStore::open_or_create(&store_dir, "main").unwrap();
        store
            .sync_from_disk(&cfg_dir, &[&sodium], "baseline")
            .unwrap();

        let mgr = ConfigBackupManager::new(&backup_dir);
        let snap = mgr
            .create_backup(
                &cfg_dir,
                Some(&store),
                "main",
                "before edit",
                &ExportFilter::all(),
            )
            .unwrap();
        assert!(mgr.verify_backup(&snap.snapshot_id).unwrap().passed);

        // Mutate live config + add extra file
        fs::write(cfg_dir.join("sodium.json"), r#"{"particles": "minimal"}"#).unwrap();
        fs::write(cfg_dir.join("extra.toml"), "flag = true\n").unwrap();

        let report = mgr
            .restore_backup(
                &snap.snapshot_id,
                &cfg_dir,
                Some(&mut store),
                &RestoreOptions {
                    delete_extra_files: true,
                    create_safety_backup: true,
                    ..RestoreOptions::default()
                },
            )
            .unwrap();

        assert_eq!(report.restored_files, vec!["sodium.json"]);
        assert_eq!(report.deleted_files, vec!["extra.toml"]);
        assert!(report.safety_snapshot_id.is_some());
        assert_eq!(
            fs::read_to_string(cfg_dir.join("sodium.json")).unwrap(),
            r#"{"particles": "all"}"#
        );
        assert!(!cfg_dir.join("extra.toml").exists());
    }

    #[test]
    fn rejects_corrupted_backup_on_restore() {
        let root = TempDir::new("corrupt");
        let cfg_dir = root.0.join("config");
        let backup_dir = root.0.join("backups");
        fs::create_dir_all(&cfg_dir).unwrap();
        fs::write(cfg_dir.join("mod.toml"), "a = 1\n").unwrap();

        let mgr = ConfigBackupManager::new(&backup_dir);
        let snap = mgr
            .create_backup(&cfg_dir, None, "main", "initial", &ExportFilter::all())
            .unwrap();

        // Corrupt backed-up file
        fs::write(
            mgr.snapshot_files_dir(&snap.snapshot_id).join("mod.toml"),
            "a = 999\n",
        )
        .unwrap();

        let err = mgr
            .restore_backup(
                &snap.snapshot_id,
                &cfg_dir,
                None,
                &RestoreOptions::default(),
            )
            .unwrap_err();
        assert!(matches!(err, BackupError::CorruptSnapshot { .. }));
    }

    #[test]
    fn load_manifest_rejects_path_traversal_snapshot_ids() {
        let root = TempDir::new("invalid-id");
        let mgr = ConfigBackupManager::new(&root.0.join("backups"));
        let err = mgr.load_manifest("../../victim").unwrap_err();
        assert!(matches!(err, BackupError::InvalidSnapshotId(_)));
    }

    #[test]
    fn list_and_prune_ignore_manifest_id_mismatch() {
        let root = TempDir::new("manifest-mismatch");
        let cfg_dir = root.0.join("config");
        let backup_dir = root.0.join("backups");
        fs::create_dir_all(&cfg_dir).unwrap();
        fs::write(cfg_dir.join("test.toml"), "value = 1\n").unwrap();

        let mgr = ConfigBackupManager::new(&backup_dir);
        let snap = mgr
            .create_backup(&cfg_dir, None, "main", "test", &ExportFilter::all())
            .unwrap();

        let outside = root.0.join("victim");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("keep.txt"), "must survive").unwrap();

        let manifest_path = mgr
            .snapshot_dir(&snap.snapshot_id)
            .join(SNAPSHOT_MANIFEST_FILE);
        let mut manifest: serde_json::Value =
            serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
        manifest["snapshot_id"] = serde_json::Value::String("../../victim".to_owned());
        fs::write(&manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();

        assert!(mgr.list_backups().unwrap().is_empty());
        assert!(mgr.prune_backups(0).unwrap().is_empty());
        assert_eq!(
            fs::read_to_string(outside.join("keep.txt")).unwrap(),
            "must survive"
        );
    }

    #[cfg(unix)]
    #[test]
    fn create_backup_rejects_symlinked_config_root() {
        let root = TempDir::new("create-source-root-symlink");
        let real_config = root.0.join("real-config");
        let linked_config = root.0.join("linked-config");
        let backup_dir = root.0.join("backups");

        fs::create_dir_all(&real_config).unwrap();
        fs::write(real_config.join("mod.toml"), "value = 1\n").unwrap();
        std::os::unix::fs::symlink(&real_config, &linked_config).unwrap();

        let mgr = ConfigBackupManager::new(&backup_dir);
        let err = mgr
            .create_backup(
                &linked_config,
                None,
                "main",
                "symlink source",
                &ExportFilter::all(),
            )
            .unwrap_err();

        assert!(matches!(err, BackupError::UnsafePath(_)));
        assert!(!backup_dir.exists());
    }

    #[cfg(unix)]
    #[test]
    fn create_backup_rejects_symlinked_backup_root() {
        let root = TempDir::new("create-backup-root-symlink");
        let config_dir = root.0.join("config");
        let outside = root.0.join("outside");
        let linked_backup = root.0.join("linked-backups");

        fs::create_dir_all(&config_dir).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(config_dir.join("mod.toml"), "value = 1\n").unwrap();
        std::os::unix::fs::symlink(&outside, &linked_backup).unwrap();

        let mgr = ConfigBackupManager::new(&linked_backup);
        let err = mgr
            .create_backup(
                &config_dir,
                None,
                "main",
                "symlink backup",
                &ExportFilter::all(),
            )
            .unwrap_err();

        assert!(matches!(err, BackupError::UnsafePath(_)));
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn verify_rejects_symlinked_intermediate_snapshot_directory() {
        let root = TempDir::new("verify-symlink-chain");
        let cfg_dir = root.0.join("config");
        let nested = cfg_dir.join("nested");
        let backup_dir = root.0.join("backups");
        let outside = root.0.join("outside");

        fs::create_dir_all(&nested).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(nested.join("mod.toml"), "value = 1\n").unwrap();
        fs::write(outside.join("mod.toml"), "value = 1\n").unwrap();

        let mgr = ConfigBackupManager::new(&backup_dir);
        let snap = mgr
            .create_backup(&cfg_dir, None, "main", "symlink test", &ExportFilter::all())
            .unwrap();

        let snapshot_nested = mgr.snapshot_files_dir(&snap.snapshot_id).join("nested");
        fs::remove_dir_all(&snapshot_nested).unwrap();
        std::os::unix::fs::symlink(&outside, &snapshot_nested).unwrap();

        let verification = mgr.verify_backup(&snap.snapshot_id).unwrap();
        assert!(!verification.passed);
        assert!(
            verification
                .errors
                .iter()
                .any(|error| error.contains("unsafe or missing snapshot path")),
            "expected path-chain rejection, got: {:?}",
            verification.errors
        );
    }
}
