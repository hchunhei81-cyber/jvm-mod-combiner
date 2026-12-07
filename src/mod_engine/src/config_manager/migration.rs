//! Version- and schema-aware configuration migration rules, dry-run diff previews,
//! format conversion, and backup-protected execution.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::mod_manager::metadata::common::normalize_id;
use crate::mod_manager::version::{Version, VersionReq};

use super::backup::{BackupError, ConfigBackupManager};
use super::diff::{diff_documents, DocumentDiff};
use super::discovery::{ConfigDocument, ConfigFormat, ConfigScope, ConfigValue, DiscoveryError};
use super::store::{sha256_bytes, ConfigStore, ExportFilter, StoreError};

#[derive(Debug, Error)]
pub enum MigrationError {
    #[error("discovery error: {0}")]
    Discovery(#[from] DiscoveryError),
    #[error("backup error: {0}")]
    Backup(#[from] BackupError),
    #[error("store error: {0}")]
    Store(#[from] StoreError),
    #[error("io error at {path}: {source}")]
    Io { path: PathBuf, source: io::Error },
}

fn io_at(path: &Path) -> impl Fn(io::Error) -> MigrationError {
    let path = path.to_path_buf();
    move |source| MigrationError::Io {
        path: path.clone(),
        source,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ValueTransform {
    ScaleFloat(f64),
    ScaleInt(i64),
    ClampInt { min: i64, max: i64 },
    BoolToString { true_val: String, false_val: String },
    StringReplace { from: String, to: String },
    MapString(BTreeMap<String, ConfigValue>),
}

impl ValueTransform {
    pub fn apply(&self, val: &ConfigValue) -> Option<ConfigValue> {
        match (self, val) {
            (Self::ScaleFloat(factor), ConfigValue::Float(f)) => {
                Some(ConfigValue::Float(f * factor))
            }
            (Self::ScaleFloat(factor), ConfigValue::Int(i)) => {
                Some(ConfigValue::Float((*i as f64) * factor))
            }
            (Self::ScaleInt(factor), ConfigValue::Int(i)) => {
                Some(ConfigValue::Int(i.saturating_mul(*factor)))
            }
            (Self::ClampInt { min, max }, ConfigValue::Int(i)) => {
                Some(ConfigValue::Int((*i).clamp(*min, *max)))
            }
            (
                Self::BoolToString {
                    true_val,
                    false_val,
                },
                ConfigValue::Bool(b),
            ) => Some(ConfigValue::String(if *b {
                true_val.clone()
            } else {
                false_val.clone()
            })),
            (Self::StringReplace { from, to }, ConfigValue::String(s)) => {
                Some(ConfigValue::String(s.replace(from, to)))
            }
            (Self::MapString(mapping), ConfigValue::String(s)) => mapping.get(s).cloned(),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum MigrationOperation {
    RenameKey {
        from: String,
        to: String,
    },
    CopyKey {
        from: String,
        to: String,
    },
    RemoveKey {
        key: String,
    },
    SetDefault {
        key: String,
        value: ConfigValue,
    },
    SetValue {
        key: String,
        value: ConfigValue,
    },
    TransformValue {
        key: String,
        transform: ValueTransform,
    },
    ConvertFormat {
        target_format: ConfigFormat,
    },
}

#[derive(Debug, Clone)]
pub struct MigrationRule {
    pub id: String,
    pub mod_id: String,
    pub from_version: VersionReq,
    pub to_version: VersionReq,
    pub from_schema: u32,
    pub to_schema: u32,
    pub description: String,
    pub operations: Vec<MigrationOperation>,
}

impl MigrationRule {
    pub fn new(
        id: impl Into<String>,
        mod_id: &str,
        from_schema: u32,
        to_schema: u32,
        description: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            mod_id: normalize_id(mod_id),
            from_version: VersionReq::any(),
            to_version: VersionReq::any(),
            from_schema,
            to_schema,
            description: description.into(),
            operations: Vec::new(),
        }
    }

    pub fn with_version_range(mut self, from_version: VersionReq, to_version: VersionReq) -> Self {
        self.from_version = from_version;
        self.to_version = to_version;
        self
    }

    pub fn with_operation(mut self, op: MigrationOperation) -> Self {
        self.operations.push(op);
        self
    }

    pub fn with_operations(mut self, ops: Vec<MigrationOperation>) -> Self {
        self.operations = ops;
        self
    }

    pub fn apply_to_document(&self, doc: &mut ConfigDocument) -> Vec<String> {
        let mut applied_notes = Vec::new();
        for op in &self.operations {
            match op {
                MigrationOperation::RenameKey { from, to } => {
                    if let Some(val) = doc.remove_path(from) {
                        doc.set_path(to, val);
                        applied_notes.push(format!("renamed `{from}` -> `{to}`"));
                    }
                }
                MigrationOperation::CopyKey { from, to } => {
                    if let Some(val) = doc.get_path(from).cloned() {
                        doc.set_path(to, val);
                        applied_notes.push(format!("copied `{from}` -> `{to}`"));
                    }
                }
                MigrationOperation::RemoveKey { key } => {
                    if doc.remove_path(key).is_some() {
                        applied_notes.push(format!("removed `{key}`"));
                    }
                }
                MigrationOperation::SetDefault { key, value } => {
                    if doc.get_path(key).is_none() {
                        doc.set_path(key, value.clone());
                        applied_notes.push(format!("set default `{key}` = {value}"));
                    }
                }
                MigrationOperation::SetValue { key, value } => {
                    doc.set_path(key, value.clone());
                    applied_notes.push(format!("set `{key}` = {value}"));
                }
                MigrationOperation::TransformValue { key, transform } => {
                    if let Some(current) = doc.get_path(key).cloned() {
                        if let Some(updated) = transform.apply(&current) {
                            doc.set_path(key, updated);
                            applied_notes.push(format!("transformed `{key}`"));
                        }
                    }
                }
                MigrationOperation::ConvertFormat { target_format } => {
                    if &doc.format != target_format {
                        applied_notes.push(format!(
                            "converted format {:?} -> {:?}",
                            doc.format, target_format
                        ));
                        doc.format = target_format.clone();
                    }
                }
            }
        }
        applied_notes
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct MigrationReport {
    pub mod_id: String,
    pub source_relative_path: PathBuf,
    pub target_relative_path: PathBuf,
    pub applied_rule_ids: Vec<String>,
    pub from_schema: u32,
    pub to_schema: u32,
    pub dry_run: bool,
    pub backup_snapshot_id: Option<String>,
    pub diff: DocumentDiff,
    pub notes: Vec<String>,
}

#[derive(Debug, Default, Clone)]
pub struct MigrationRegistry {
    rules: Vec<MigrationRule>,
}

impl MigrationRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, rule: MigrationRule) {
        self.rules.push(rule);
    }

    /// Computes an ordered chain of migration rules for `mod_id` starting at `current_schema`
    /// and matching `(from_mod_version, to_mod_version)`.
    pub fn plan_chain(
        &self,
        mod_id: &str,
        from_mod_version: Option<&str>,
        to_mod_version: Option<&str>,
        current_schema: u32,
    ) -> Vec<&MigrationRule> {
        let target_mod = normalize_id(mod_id);
        let from_v = from_mod_version.map(Version::parse);
        let to_v = to_mod_version.map(Version::parse);

        let mut schema = current_schema;
        let mut chain = Vec::new();
        let mut used_ids = BTreeSet::new();

        loop {
            let next = self.rules.iter().find(|r| {
                r.mod_id == target_mod
                    && r.from_schema == schema
                    && r.to_schema > schema
                    && !used_ids.contains(&r.id)
                    && from_v.as_ref().is_none_or(|v| r.from_version.matches(v))
                    && to_v.as_ref().is_none_or(|v| r.to_version.matches(v))
            });
            let Some(rule) = next else {
                break;
            };
            used_ids.insert(rule.id.clone());
            schema = rule.to_schema;
            chain.push(rule);
        }

        chain
    }

    pub fn preview_document(
        &self,
        original: &ConfigDocument,
        rules: &[&MigrationRule],
    ) -> (ConfigDocument, DocumentDiff, Vec<String>) {
        let mut migrated = original.clone();
        let mut notes = Vec::new();
        for rule in rules {
            notes.extend(rule.apply_to_document(&mut migrated));
        }
        let diff = diff_documents(original, &migrated);
        (migrated, diff, notes)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn migrate_file(
        &self,
        config_root: &Path,
        relative_path: &Path,
        mod_id: &str,
        from_mod_version: Option<&str>,
        to_mod_version: Option<&str>,
        mut store: Option<&mut ConfigStore>,
        backups: Option<&ConfigBackupManager>,
        dry_run: bool,
    ) -> Result<MigrationReport, MigrationError> {
        let current_schema = store
            .as_deref()
            .and_then(|s| s.get_entry(relative_path))
            .map(|e| e.schema_version)
            .unwrap_or(1);

        let rules = self.plan_chain(mod_id, from_mod_version, to_mod_version, current_schema);
        let abs_path = config_root.join(relative_path);
        let original = ConfigDocument::from_file(&abs_path)?;
        let (mut migrated, diff, notes) = self.preview_document(&original, &rules);
        let to_schema = rules.last().map(|r| r.to_schema).unwrap_or(current_schema);

        let target_relative_path = if migrated.format != original.format {
            relative_path.with_extension(migrated.format.extension())
        } else {
            relative_path.to_path_buf()
        };

        let mut backup_snapshot_id = None;
        if !dry_run && !rules.is_empty() {
            if let Some(bm) = backups {
                let instance_id = store
                    .as_deref()
                    .map(|s| s.index.instance_id.as_str())
                    .unwrap_or("default");
                let snap = bm.create_backup(
                    config_root,
                    store.as_deref(),
                    instance_id,
                    &format!("pre-migration {mod_id} schema {current_schema}->{to_schema}"),
                    &ExportFilter::all(),
                )?;
                backup_snapshot_id = Some(snap.snapshot_id);
            }

            let rendered = migrated.serialize()?;
            migrated.raw_text = rendered.clone();

            let target_abs = config_root.join(&target_relative_path);
            if let Some(parent) = target_abs.parent() {
                fs::create_dir_all(parent).map_err(io_at(parent))?;
            }
            fs::write(&target_abs, rendered.as_bytes()).map_err(io_at(&target_abs))?;

            if target_abs != abs_path && abs_path.exists() {
                fs::remove_file(&abs_path).map_err(io_at(&abs_path))?;
            }

            if let Some(s) = store.as_deref_mut() {
                let sha = sha256_bytes(rendered.as_bytes());
                let scope = ConfigScope::infer(&target_relative_path);
                s.record_revision(
                    &target_relative_path,
                    Some(normalize_id(mod_id)),
                    migrated.format.clone(),
                    scope,
                    to_schema,
                    to_mod_version.map(str::to_owned),
                    sha,
                    &format!("migrated schema {current_schema} -> {to_schema}"),
                );
            }
        }

        Ok(MigrationReport {
            mod_id: normalize_id(mod_id),
            source_relative_path: relative_path.to_path_buf(),
            target_relative_path,
            applied_rule_ids: rules.iter().map(|r| r.id.clone()).collect(),
            from_schema: current_schema,
            to_schema,
            dry_run,
            backup_snapshot_id,
            diff,
            notes,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mod_manager::metadata::common::{LoaderKind, ModMetadata};
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str) -> Self {
            let nonce = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "mod-engine-cfg-mig-{tag}-{}-{nonce}",
                std::process::id()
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
    fn executes_multi_step_migration_with_format_conversion_and_backup() {
        let root = TempDir::new("chain");
        let cfg_dir = root.0.join("config");
        let store_dir = root.0.join("store");
        let backup_dir = root.0.join("backups");
        fs::create_dir_all(&cfg_dir).unwrap();
        fs::write(
            cfg_dir.join("mymod.json"),
            r#"{"old_scale": 2, "legacy_flag": true, "drop_me": "bye"}"#,
        )
        .unwrap();

        let mod_meta = ModMetadata::new(LoaderKind::Fabric, "mymod", None, "1.0.0".into());
        let mut store = ConfigStore::open_or_create(&store_dir, "default").unwrap();
        store.sync_from_disk(&cfg_dir, &[&mod_meta], "v1").unwrap();
        let backups = ConfigBackupManager::new(&backup_dir);

        let mut registry = MigrationRegistry::new();
        registry.register(
            MigrationRule::new("v1-to-v2", "mymod", 1, 2, "rename and scale settings")
                .with_version_range(
                    VersionReq::parse_fabric(&["<2.0.0"]),
                    VersionReq::parse_fabric(&[">=2.0.0"]),
                )
                .with_operations(vec![
                    MigrationOperation::RenameKey {
                        from: "old_scale".into(),
                        to: "render.scale".into(),
                    },
                    MigrationOperation::TransformValue {
                        key: "render.scale".into(),
                        transform: ValueTransform::ScaleInt(10),
                    },
                    MigrationOperation::TransformValue {
                        key: "legacy_flag".into(),
                        transform: ValueTransform::BoolToString {
                            true_val: "enabled".into(),
                            false_val: "disabled".into(),
                        },
                    },
                    MigrationOperation::RemoveKey {
                        key: "drop_me".into(),
                    },
                    MigrationOperation::SetDefault {
                        key: "render.mode".into(),
                        value: ConfigValue::String("fast".into()),
                    },
                ]),
        );
        registry.register(
            MigrationRule::new("v2-to-v3", "mymod", 2, 3, "convert json to toml").with_operation(
                MigrationOperation::ConvertFormat {
                    target_format: ConfigFormat::Toml,
                },
            ),
        );

        let report = registry
            .migrate_file(
                &cfg_dir,
                Path::new("mymod.json"),
                "mymod",
                Some("1.0.0"),
                Some("2.0.0"),
                Some(&mut store),
                Some(&backups),
                false,
            )
            .unwrap();

        assert_eq!(report.applied_rule_ids, vec!["v1-to-v2", "v2-to-v3"]);
        assert_eq!(report.from_schema, 1);
        assert_eq!(report.to_schema, 3);
        assert_eq!(report.target_relative_path, PathBuf::from("mymod.toml"));
        assert!(report.backup_snapshot_id.is_some());
        assert!(!cfg_dir.join("mymod.json").exists());
        assert!(cfg_dir.join("mymod.toml").is_file());

        let migrated_doc = ConfigDocument::from_file(&cfg_dir.join("mymod.toml")).unwrap();
        assert_eq!(
            migrated_doc.get_path("render.scale"),
            Some(&ConfigValue::Int(20))
        );
        assert_eq!(
            migrated_doc.get_path("legacy_flag"),
            Some(&ConfigValue::String("enabled".into()))
        );
        assert_eq!(migrated_doc.get_path("drop_me"), None);
        assert_eq!(
            migrated_doc.get_path("render.mode"),
            Some(&ConfigValue::String("fast".into()))
        );
    }
}
