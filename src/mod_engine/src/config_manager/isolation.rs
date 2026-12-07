//! Multi-instance configuration isolation and configuration conflict detection.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write,
    fs, io,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::mod_manager::metadata::common::{DependencyKind, LoaderKind, ModMetadata};
use crate::mod_manager::resolver::InstanceResolution;
use crate::mod_manager::version::Version;

use super::backup::ConfigBackupManager;
use super::discovery::{
    bind_configs_to_mods, discover_configs, ConfigBinding, ConfigDocument, ConfigScope,
    ConfigValue, DiscoveryError,
};
use super::store::{
    normalize_rel_key, now_epoch_ms, sanitize_relative_path, sha256_file, ConfigStore,
    ExportFilter, ImportOptions, StoreError,
};

#[derive(Debug, Error)]
pub enum IsolationError {
    #[error("invalid instance id `{0}`")]
    InvalidInstanceId(String),
    #[error("instance `{0}` already exists")]
    AlreadyExists(String),
    #[error("instance `{0}` not found")]
    NotFound(String),
    #[error("unsafe instance filesystem path: {0}")]
    UnsafePath(PathBuf),
    #[error("path `{path}` escapes instance `{instance_id}` config sandbox")]
    SandboxEscape { instance_id: String, path: PathBuf },
    #[error("io error at {path}: {source}")]
    Io { path: PathBuf, source: io::Error },
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("discovery error: {0}")]
    Discovery(#[from] DiscoveryError),
    #[error("store error: {0}")]
    Store(#[from] StoreError),
}

fn io_at(path: &Path) -> impl Fn(io::Error) -> IsolationError {
    let path = path.to_path_buf();
    move |source| IsolationError::Io {
        path: path.clone(),
        source,
    }
}

fn require_real_directory(path: &Path) -> Result<(), IsolationError> {
    let metadata = fs::symlink_metadata(path).map_err(io_at(path))?;
    if !metadata.file_type().is_dir() {
        return Err(IsolationError::UnsafePath(path.to_path_buf()));
    }
    Ok(())
}

fn canonical_real_directory(path: &Path) -> Result<PathBuf, IsolationError> {
    require_real_directory(path)?;
    let canonical = fs::canonicalize(path).map_err(io_at(path))?;
    require_real_directory(&canonical)?;
    Ok(canonical)
}

pub fn validate_instance_id(id: &str) -> Result<String, IsolationError> {
    let trimmed = id.trim();
    let valid = !trimmed.is_empty()
        && trimmed.len() <= 64
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        && trimmed != "."
        && trimmed != "..";
    if valid {
        Ok(trimmed.to_owned())
    } else {
        Err(IsolationError::InvalidInstanceId(id.to_owned()))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum IsolationPolicy {
    /// Each instance owns a completely independent config directory.
    #[default]
    Strict,
    /// Bootstraps a new instance by copying files from the shared template directory.
    CopyOnWriteTemplate,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstanceConfigProfile {
    pub instance_id: String,
    pub loader: Option<LoaderKind>,
    pub minecraft: Option<String>,
    pub policy: IsolationPolicy,
    pub created_at_ms: u64,
    pub config_dir: PathBuf,
    pub store_dir: PathBuf,
    pub backup_dir: PathBuf,
}

#[derive(Debug, Clone, Serialize)]
pub struct IsolationAudit {
    pub isolated: bool,
    pub checked_instances: Vec<String>,
    pub violations: Vec<String>,
}

/// Manages per-instance isolated configuration directories, stores, and backups.
pub struct InstanceConfigManager {
    root: PathBuf,
}

impl InstanceConfigManager {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn shared_templates_dir(&self) -> PathBuf {
        self.root.join("shared_templates")
    }

    pub fn instance_root(&self, instance_id: &str) -> Result<PathBuf, IsolationError> {
        let valid = validate_instance_id(instance_id)?;
        Ok(self.root.join("instances").join(valid))
    }

    pub fn profile_path(&self, instance_id: &str) -> Result<PathBuf, IsolationError> {
        Ok(self.instance_root(instance_id)?.join("profile.json"))
    }

    fn canonical_workspace(&self) -> Result<PathBuf, IsolationError> {
        canonical_real_directory(&self.root)
    }

    fn checked_instances_dir(
        &self,
        workspace: &Path,
        create: bool,
    ) -> Result<PathBuf, IsolationError> {
        let path = workspace.join("instances");
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.file_type().is_dir() => {}
            Ok(_) => return Err(IsolationError::UnsafePath(path)),
            Err(err) if err.kind() == io::ErrorKind::NotFound && create => {
                fs::create_dir(&path).map_err(io_at(&path))?;
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return Err(IsolationError::NotFound("instances".to_owned()));
            }
            Err(err) => return Err(io_at(&path)(err)),
        }
        canonical_real_directory(&path)
    }

    fn validate_profile_directories(
        &self,
        profile: &mut InstanceConfigProfile,
        instance_root: &Path,
    ) -> Result<(), IsolationError> {
        let expected = [
            ("config", &mut profile.config_dir),
            ("store", &mut profile.store_dir),
            ("backups", &mut profile.backup_dir),
        ];

        for (name, stored_path) in expected {
            let expected_path = instance_root.join(name);
            let expected_canonical = canonical_real_directory(&expected_path)?;
            let stored_canonical = canonical_real_directory(stored_path)?;
            if stored_canonical != expected_canonical {
                return Err(IsolationError::UnsafePath(stored_path.to_path_buf()));
            }
            *stored_path = expected_canonical;
        }
        Ok(())
    }

    pub fn create_instance(
        &self,
        instance_id: &str,
        loader: Option<LoaderKind>,
        minecraft: Option<&str>,
        policy: IsolationPolicy,
    ) -> Result<InstanceConfigProfile, IsolationError> {
        let valid_id = validate_instance_id(instance_id)?;
        let workspace = self.canonical_workspace()?;
        let instances_dir = self.checked_instances_dir(&workspace, true)?;
        let inst_root = instances_dir.join(&valid_id);

        // Exclusive directory creation rejects existing directories and symlinks.
        fs::create_dir(&inst_root).map_err(|err| {
            if err.kind() == io::ErrorKind::AlreadyExists {
                IsolationError::AlreadyExists(valid_id.clone())
            } else {
                io_at(&inst_root)(err)
            }
        })?;

        let result = (|| -> Result<InstanceConfigProfile, IsolationError> {
            let config_dir = inst_root.join("config");
            let store_dir = inst_root.join("store");
            let backup_dir = inst_root.join("backups");

            fs::create_dir(&config_dir).map_err(io_at(&config_dir))?;
            fs::create_dir(&store_dir).map_err(io_at(&store_dir))?;
            fs::create_dir(&backup_dir).map_err(io_at(&backup_dir))?;

            let mut store = ConfigStore::open_or_create(&store_dir, &valid_id)?;
            if policy == IsolationPolicy::CopyOnWriteTemplate {
                let tpl = workspace.join("shared_templates");
                match fs::symlink_metadata(&tpl) {
                    Ok(meta) if meta.file_type().is_dir() => {
                        store.import_directory(
                            &tpl,
                            &config_dir,
                            &[],
                            &ImportOptions::default(),
                        )?;
                    }
                    Ok(_) => return Err(IsolationError::UnsafePath(tpl)),
                    Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                    Err(err) => return Err(io_at(&tpl)(err)),
                }
            }
            store.save()?;

            let mut profile = InstanceConfigProfile {
                instance_id: valid_id.clone(),
                loader,
                minecraft: minecraft.map(str::to_owned),
                policy,
                created_at_ms: now_epoch_ms(),
                config_dir,
                store_dir,
                backup_dir,
            };
            self.validate_profile_directories(&mut profile, &inst_root)?;

            let profile_path = inst_root.join("profile.json");
            let bytes = serde_json::to_vec_pretty(&profile)?;
            use std::io::Write as _;
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&profile_path)
                .map_err(io_at(&profile_path))?;
            file.write_all(&bytes).map_err(io_at(&profile_path))?;
            file.sync_all().map_err(io_at(&profile_path))?;

            Ok(profile)
        })();

        match result {
            Ok(profile) => Ok(profile),
            Err(err) => {
                if let Err(cleanup) = fs::remove_dir_all(&inst_root) {
                    return Err(IsolationError::Io {
                        path: inst_root,
                        source: cleanup,
                    });
                }
                Err(err)
            }
        }
    }

    pub fn load_profile(&self, instance_id: &str) -> Result<InstanceConfigProfile, IsolationError> {
        let valid_id = validate_instance_id(instance_id)?;
        let workspace = self.canonical_workspace()?;
        let instances_dir = self.checked_instances_dir(&workspace, false)?;
        let inst_root = instances_dir.join(&valid_id);
        require_real_directory(&inst_root)?;
        let inst_root = canonical_real_directory(&inst_root)?;
        let path = inst_root.join("profile.json");

        let metadata = match fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return Err(IsolationError::NotFound(valid_id));
            }
            Err(err) => return Err(io_at(&path)(err)),
        };
        if !metadata.file_type().is_file() {
            return Err(IsolationError::UnsafePath(path));
        }

        let raw = fs::read_to_string(&path).map_err(io_at(&path))?;
        let mut profile: InstanceConfigProfile = serde_json::from_str(&raw)?;
        if profile.instance_id != valid_id {
            return Err(IsolationError::UnsafePath(path));
        }
        self.validate_profile_directories(&mut profile, &inst_root)?;
        Ok(profile)
    }

    pub fn list_instances(&self) -> Result<Vec<InstanceConfigProfile>, IsolationError> {
        let workspace = self.canonical_workspace()?;
        let instances_dir = match self.checked_instances_dir(&workspace, false) {
            Ok(path) => path,
            Err(IsolationError::NotFound(_)) => return Ok(Vec::new()),
            Err(err) => return Err(err),
        };

        let mut profiles = Vec::new();
        for entry in fs::read_dir(&instances_dir).map_err(io_at(&instances_dir))? {
            let entry = entry.map_err(io_at(&instances_dir))?;
            let file_type = entry.file_type().map_err(io_at(&entry.path()))?;
            if !file_type.is_dir() {
                continue;
            }
            let name = entry.file_name();
            let Some(id) = name.to_str() else { continue };
            if validate_instance_id(id).is_err() {
                continue;
            }
            // Preserve list semantics: malformed or unsafe individual profiles are omitted.
            if let Ok(profile) = self.load_profile(id) {
                profiles.push(profile);
            }
        }
        profiles.sort_by(|a, b| a.instance_id.cmp(&b.instance_id));
        Ok(profiles)
    }

    pub fn resolve_sandboxed_path(
        &self,
        instance_id: &str,
        relative_path: &Path,
    ) -> Result<PathBuf, IsolationError> {
        let profile = self.load_profile(instance_id)?;
        let safe_rel =
            sanitize_relative_path(relative_path).map_err(|_| IsolationError::SandboxEscape {
                instance_id: profile.instance_id.clone(),
                path: relative_path.to_path_buf(),
            })?;
        Ok(profile.config_dir.join(safe_rel))
    }

    pub fn open_store(&self, instance_id: &str) -> Result<ConfigStore, IsolationError> {
        let profile = self.load_profile(instance_id)?;
        Ok(ConfigStore::open_or_create(
            &profile.store_dir,
            &profile.instance_id,
        )?)
    }

    pub fn backup_manager(&self, instance_id: &str) -> Result<ConfigBackupManager, IsolationError> {
        let profile = self.load_profile(instance_id)?;
        Ok(ConfigBackupManager::new(&profile.backup_dir))
    }

    /// Deep-copies all configuration files from `source_id` into an isolated `target_id` instance.
    pub fn clone_instance_configs(
        &self,
        source_id: &str,
        target_id: &str,
        loader: Option<LoaderKind>,
        minecraft: Option<&str>,
    ) -> Result<InstanceConfigProfile, IsolationError> {
        let src = self.load_profile(source_id)?;
        let dst = self.create_instance(
            target_id,
            loader.or(src.loader),
            minecraft.or(src.minecraft.as_deref()),
            IsolationPolicy::Strict,
        )?;
        let src_store = self.open_store(source_id)?;
        src_store.export_directory(&src.config_dir, &dst.config_dir, &ExportFilter::all())?;

        let mut dst_store = self.open_store(target_id)?;
        dst_store.index.manual_bindings = src_store.index.manual_bindings.clone();
        dst_store.sync_from_disk(&dst.config_dir, &[], "cloned from source instance")?;
        dst_store.save()?;
        Ok(dst)
    }

    pub fn sync_instance_from_resolution(
        &self,
        instance_id: &str,
        resolution: &InstanceResolution,
        note: &str,
    ) -> Result<Vec<ConfigBinding>, IsolationError> {
        let profile = self.load_profile(instance_id)?;
        let mut store = self.open_store(instance_id)?;
        let metas: Vec<&ModMetadata> = resolution.mods.iter().map(|p| &p.meta).collect();
        let bindings = store.sync_from_disk(&profile.config_dir, &metas, note)?;
        store.save()?;
        Ok(bindings)
    }

    /// Verifies that every instance's config directory is free of symlinks escaping its sandbox
    /// and that no files share underlying inodes (hardlinks) across different instances.
    pub fn verify_isolation(
        &self,
        instance_ids: &[&str],
    ) -> Result<IsolationAudit, IsolationError> {
        let mut violations = Vec::new();
        let mut checked = Vec::new();
        #[cfg(unix)]
        let mut seen_inodes: BTreeMap<(u64, u64), String> = BTreeMap::new();

        for id in instance_ids {
            let profile = self.load_profile(id)?;
            checked.push(profile.instance_id.clone());

            if !profile.config_dir.exists() {
                continue;
            }
            let mut stack = vec![profile.config_dir.clone()];
            while let Some(dir) = stack.pop() {
                let entries = fs::read_dir(&dir).map_err(io_at(&dir))?;
                for entry in entries {
                    let entry = entry.map_err(io_at(&dir))?;
                    let path = entry.path();
                    let meta = fs::symlink_metadata(&path).map_err(io_at(&path))?;
                    if meta.file_type().is_symlink() {
                        violations.push(format!(
                            "instance `{}` contains symlink `{}` violating strict isolation",
                            profile.instance_id,
                            path.display()
                        ));
                        continue;
                    }
                    if meta.file_type().is_dir() {
                        stack.push(path);
                        continue;
                    }
                    #[cfg(unix)]
                    if meta.file_type().is_file() {
                        use std::os::unix::fs::MetadataExt;
                        let key = (meta.dev(), meta.ino());
                        if let Some(other_instance) = seen_inodes.get(&key) {
                            if other_instance != &profile.instance_id {
                                violations.push(format!(
                                    "hardlink sharing detected between `{other_instance}` and `{}` at `{}`",
                                    profile.instance_id,
                                    path.display()
                                ));
                            }
                        } else {
                            seen_inodes.insert(key, profile.instance_id.clone());
                        }
                    }
                }
            }
        }

        Ok(IsolationAudit {
            isolated: violations.is_empty(),
            checked_instances: checked,
            violations,
        })
    }
}

// ------------------------------------------------------------------ Config Conflict Detection

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum ConflictSeverity {
    Error,
    Warning,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum ConfigConflictKind {
    ParseError,
    DuplicateModScopeBinding,
    ModVersionMismatch,
    OrphanedOrIncompatibleConfig,
    DuplicateSettingValue,
    UntrackedLiveDrift,
    IsolationViolation,
}

#[derive(Debug, Clone, Serialize)]
pub struct ConfigConflict {
    pub kind: ConfigConflictKind,
    pub severity: ConflictSeverity,
    pub files: Vec<String>,
    pub mod_ids: Vec<String>,
    pub description: String,
    pub suggestion: String,
}

/// Declares a setting key path that must have unique scalar values across mods
/// (e.g. `dimension_id`, `network.port`, `keybind`).
#[derive(Debug, Clone)]
pub struct UniqueSettingRule {
    pub key_path: String,
    pub label: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ConfigConflictReport {
    pub conflicts: Vec<ConfigConflict>,
}

impl ConfigConflictReport {
    pub fn has_errors(&self) -> bool {
        self.conflicts
            .iter()
            .any(|c| c.severity == ConflictSeverity::Error)
    }

    pub fn is_clean(&self) -> bool {
        self.conflicts.is_empty()
    }

    pub fn to_text(&self) -> String {
        if self.conflicts.is_empty() {
            return "no configuration conflicts detected".to_owned();
        }
        let mut out = String::new();
        for c in &self.conflicts {
            let _ = writeln!(
                out,
                "[{:?}/{:?}] {} (files: {}; suggestion: {})",
                c.severity,
                c.kind,
                c.description,
                c.files.join(", "),
                c.suggestion
            );
        }
        out
    }
}

pub struct ConfigConflictDetector;

impl ConfigConflictDetector {
    /// Detects syntax errors, duplicate mod/scope bindings, mod-version config drift,
    /// orphaned configs, untracked disk edits, and duplicate unique-setting collisions.
    pub fn detect(
        config_root: &Path,
        mods: &[&ModMetadata],
        store: Option<&ConfigStore>,
        unique_setting_rules: &[UniqueSettingRule],
    ) -> Result<ConfigConflictReport, IsolationError> {
        let discovery = discover_configs(config_root)?;
        let empty_overrides = BTreeMap::new();
        let overrides = store
            .map(|s| &s.index.manual_bindings)
            .unwrap_or(&empty_overrides);
        let bindings = bind_configs_to_mods(&discovery.configs, mods, overrides);

        let mods_by_id: BTreeMap<&str, &ModMetadata> =
            mods.iter().map(|m| (m.id.as_str(), *m)).collect();
        let mut conflicts = Vec::new();

        // 1. Parse/syntax errors
        for disc in &discovery.configs {
            if let Some(err) = &disc.parse_error {
                conflicts.push(ConfigConflict {
                    kind: ConfigConflictKind::ParseError,
                    severity: ConflictSeverity::Error,
                    files: vec![normalize_rel_key(&disc.relative_path)],
                    mod_ids: Vec::new(),
                    description: format!(
                        "configuration `{}` failed to parse: {err}",
                        disc.relative_path.display()
                    ),
                    suggestion: "Fix syntax errors or restore from the latest valid config backup"
                        .to_owned(),
                });
            }
        }

        // 2. Duplicate config bindings for the same (mod_id, scope)
        let mut by_mod_scope: BTreeMap<(String, ConfigScope), Vec<String>> = BTreeMap::new();
        for b in &bindings {
            if let Some(mod_id) = &b.mod_id {
                by_mod_scope
                    .entry((mod_id.clone(), b.scope))
                    .or_default()
                    .push(normalize_rel_key(&b.relative_path));
            }
        }
        for ((mod_id, scope), files) in by_mod_scope {
            if files.len() > 1 {
                conflicts.push(ConfigConflict {
                    kind: ConfigConflictKind::DuplicateModScopeBinding,
                    severity: ConflictSeverity::Warning,
                    files: files.clone(),
                    mod_ids: vec![mod_id.clone()],
                    description: format!(
                        "multiple {:?} configs ({}) bind to `{mod_id}`",
                        scope,
                        files.join(", ")
                    ),
                    suggestion: format!(
                        "Assign explicit manual bindings or remove obsolete duplicate configs for `{mod_id}`"
                    ),
                });
            }
        }

        // 3. Mod version mismatch, untracked live drift, and orphaned/incompatible configs
        if let Some(store) = store {
            for disc in &discovery.configs {
                let key = normalize_rel_key(&disc.relative_path);
                let Some(entry) = store.index.entries.get(&key) else {
                    continue;
                };

                if let Ok(live_sha) = sha256_file(&disc.absolute_path) {
                    if live_sha != entry.current_sha256 {
                        conflicts.push(ConfigConflict {
                            kind: ConfigConflictKind::UntrackedLiveDrift,
                            severity: ConflictSeverity::Warning,
                            files: vec![key.clone()],
                            mod_ids: entry.mod_id.clone().into_iter().collect(),
                            description: format!(
                                "config `{key}` changed on disk outside tracked store revisions"
                            ),
                            suggestion:
                                "Sync the config store to record a new revision or inspect diff against backup"
                                    .to_owned(),
                        });
                    }
                }

                if let Some(bound_mod) = &entry.mod_id {
                    match mods_by_id.get(bound_mod.as_str()) {
                        None => {
                            let incompatible_reason = mods.iter().find_map(|m| {
                                m.dependencies
                                    .iter()
                                    .find(|d| {
                                        d.kind == DependencyKind::Incompatible && d.id == *bound_mod
                                    })
                                    .map(|_| m.id.clone())
                            });
                            let desc = match incompatible_reason {
                                Some(other) => format!(
                                    "config `{key}` belongs to uninstalled mod `{bound_mod}` which conflicts with installed `{other}`"
                                ),
                                None => format!(
                                    "config `{key}` belongs to `{bound_mod}`, which is not installed"
                                ),
                            };
                            conflicts.push(ConfigConflict {
                                kind: ConfigConflictKind::OrphanedOrIncompatibleConfig,
                                severity: ConflictSeverity::Warning,
                                files: vec![key],
                                mod_ids: vec![bound_mod.clone()],
                                description: desc,
                                suggestion: "Archive or remove orphaned configs if the mod is permanently uninstalled"
                                    .to_owned(),
                            });
                        }
                        Some(installed) => {
                            if let Some(cfg_ver) = &entry.mod_version {
                                if Version::parse(cfg_ver) != Version::parse(&installed.version) {
                                    conflicts.push(ConfigConflict {
                                        kind: ConfigConflictKind::ModVersionMismatch,
                                        severity: ConflictSeverity::Warning,
                                        files: vec![key],
                                        mod_ids: vec![bound_mod.clone()],
                                        description: format!(
                                            "config for `{bound_mod}` was generated for version {cfg_ver}, but {} is installed",
                                            installed.version
                                        ),
                                        suggestion: format!(
                                            "Run config migration for `{bound_mod}` ({cfg_ver} -> {})",
                                            installed.version
                                        ),
                                    });
                                }
                            }
                        }
                    }
                }
            }
        }

        // 4. Cross-mod unique setting value collisions (e.g., duplicate IDs or ports)
        if !unique_setting_rules.is_empty() {
            // (rule_key_path, serialized_value) -> Vec<(file, mod_id)>
            let mut seen_values: BTreeMap<(String, String), Vec<(String, String)>> =
                BTreeMap::new();

            for (disc, binding) in discovery.configs.iter().zip(bindings.iter()) {
                if disc.parse_error.is_some() {
                    continue;
                }
                let Ok(doc) = ConfigDocument::from_file(&disc.absolute_path) else {
                    continue;
                };
                let file_key = normalize_rel_key(&disc.relative_path);
                let owner = binding
                    .mod_id
                    .clone()
                    .unwrap_or_else(|| "<unbound>".to_owned());

                for rule in unique_setting_rules {
                    if let Some(val) = doc.get_path(&rule.key_path) {
                        if matches!(val, ConfigValue::Null) {
                            continue;
                        }
                        seen_values
                            .entry((rule.key_path.clone(), val.to_string()))
                            .or_default()
                            .push((file_key.clone(), owner.clone()));
                    }
                }
            }

            let rule_labels: BTreeMap<&str, &str> = unique_setting_rules
                .iter()
                .map(|r| (r.key_path.as_str(), r.label.as_str()))
                .collect();

            for ((key_path, val_str), claimants) in seen_values {
                if claimants.len() <= 1 {
                    continue;
                }
                let files: Vec<String> = claimants.iter().map(|(f, _)| f.clone()).collect();
                let mod_ids: BTreeSet<String> = claimants.iter().map(|(_, m)| m.clone()).collect();
                let label = rule_labels
                    .get(key_path.as_str())
                    .copied()
                    .unwrap_or(&key_path);
                conflicts.push(ConfigConflict {
                    kind: ConfigConflictKind::DuplicateSettingValue,
                    severity: ConflictSeverity::Error,
                    files,
                    mod_ids: mod_ids.into_iter().collect(),
                    description: format!(
                        "conflicting {label} ({key_path} = {val_str}) claimed by multiple configs"
                    ),
                    suggestion: format!(
                        "Assign a distinct `{key_path}` in one of the conflicting configs"
                    ),
                });
            }
        }

        Ok(ConfigConflictReport { conflicts })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "mod-engine-cfg-iso-{tag}-{}-{}",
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
    fn isolates_multiple_instances_and_clones_cleanly() {
        let root = TempDir::new("multi");
        let mgr = InstanceConfigManager::new(&root.0);

        let inst_a = mgr
            .create_instance(
                "survival",
                Some(LoaderKind::Fabric),
                Some("1.20.1"),
                IsolationPolicy::Strict,
            )
            .unwrap();
        let inst_b = mgr
            .create_instance(
                "creative",
                Some(LoaderKind::Fabric),
                Some("1.20.1"),
                IsolationPolicy::Strict,
            )
            .unwrap();

        fs::write(inst_a.config_dir.join("sodium.json"), r#"{"fps": 120}"#).unwrap();
        fs::write(inst_b.config_dir.join("sodium.json"), r#"{"fps": 60}"#).unwrap();

        let audit = mgr.verify_isolation(&["survival", "creative"]).unwrap();
        assert!(audit.isolated, "violations: {:?}", audit.violations);

        let cloned = mgr
            .clone_instance_configs("survival", "survival-copy", None, None)
            .unwrap();
        assert_eq!(
            fs::read_to_string(cloned.config_dir.join("sodium.json")).unwrap(),
            r#"{"fps": 120}"#
        );

        assert!(mgr
            .resolve_sandboxed_path("survival", Path::new("../creative/config/sodium.json"))
            .is_err());
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlinked_workspace_root() {
        let root = TempDir::new("workspace-symlink");
        let outside = root.0.join("outside");
        let linked = root.0.join("linked");
        fs::create_dir(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, &linked).unwrap();

        let mgr = InstanceConfigManager::new(&linked);
        assert!(matches!(
            mgr.create_instance("alpha", None, None, IsolationPolicy::Strict),
            Err(IsolationError::UnsafePath(_))
        ));
        assert!(!outside.join("instances").exists());
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlinked_instances_directory() {
        let root = TempDir::new("instances-symlink");
        let outside = root.0.join("outside");
        fs::create_dir(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, root.0.join("instances")).unwrap();

        let mgr = InstanceConfigManager::new(&root.0);
        assert!(matches!(
            mgr.create_instance("alpha", None, None, IsolationPolicy::Strict),
            Err(IsolationError::UnsafePath(_))
        ));
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlinked_profile_file() {
        let root = TempDir::new("profile-symlink");
        let mgr = InstanceConfigManager::new(&root.0);
        let profile = mgr
            .create_instance("alpha", None, None, IsolationPolicy::Strict)
            .unwrap();
        let profile_path = mgr.profile_path("alpha").unwrap();
        let outside = root.0.join("outside-profile.json");
        fs::write(&outside, serde_json::to_vec(&profile).unwrap()).unwrap();
        fs::remove_file(&profile_path).unwrap();
        std::os::unix::fs::symlink(&outside, &profile_path).unwrap();

        assert!(matches!(
            mgr.load_profile("alpha"),
            Err(IsolationError::UnsafePath(_))
        ));
    }

    #[test]
    fn rejects_profile_identity_and_external_directory_tampering() {
        let root = TempDir::new("profile-tamper");
        let mgr = InstanceConfigManager::new(&root.0);
        let profile = mgr
            .create_instance("alpha", None, None, IsolationPolicy::Strict)
            .unwrap();
        let profile_path = mgr.profile_path("alpha").unwrap();
        let outside = root.0.join("outside");
        fs::create_dir(&outside).unwrap();

        let mut tampered = profile.clone();
        tampered.instance_id = "beta".to_owned();
        fs::write(&profile_path, serde_json::to_vec(&tampered).unwrap()).unwrap();
        assert!(mgr.load_profile("alpha").is_err());

        let mut tampered = profile;
        tampered.store_dir = outside;
        fs::write(&profile_path, serde_json::to_vec(&tampered).unwrap()).unwrap();
        assert!(mgr.load_profile("alpha").is_err());
    }

    #[test]
    fn detects_parse_version_drift_and_unique_setting_conflicts() {
        let root = TempDir::new("conflicts");
        let cfg_dir = root.0.join("config");
        let store_dir = root.0.join("store");
        fs::create_dir_all(&cfg_dir).unwrap();

        fs::write(cfg_dir.join("mod_a.toml"), "dimension_id = 7\n").unwrap();
        fs::write(cfg_dir.join("mod_b.toml"), "dimension_id = 7\n").unwrap();
        fs::write(cfg_dir.join("broken.json"), "{not-valid-json").unwrap();

        let mod_a_v1 = ModMetadata::new(LoaderKind::Forge, "mod_a", None, "1.0.0".into());
        let mod_b = ModMetadata::new(LoaderKind::Forge, "mod_b", None, "1.0.0".into());

        let mut store = ConfigStore::open_or_create(&store_dir, "test").unwrap();
        store
            .sync_from_disk(&cfg_dir, &[&mod_a_v1, &mod_b], "initial")
            .unwrap();

        // Simulate mod_a upgraded to 2.0.0 while config still tagged 1.0.0
        let mod_a_v2 = ModMetadata::new(LoaderKind::Forge, "mod_a", None, "2.0.0".into());
        let rules = vec![UniqueSettingRule {
            key_path: "dimension_id".to_owned(),
            label: "dimension ID".to_owned(),
        }];

        let report =
            ConfigConflictDetector::detect(&cfg_dir, &[&mod_a_v2, &mod_b], Some(&store), &rules)
                .unwrap();

        assert!(report.has_errors());
        assert!(report
            .conflicts
            .iter()
            .any(|c| c.kind == ConfigConflictKind::ParseError));
        assert!(report
            .conflicts
            .iter()
            .any(|c| c.kind == ConfigConflictKind::DuplicateSettingValue));
        assert!(report
            .conflicts
            .iter()
            .any(|c| c.kind == ConfigConflictKind::ModVersionMismatch));
    }
}
