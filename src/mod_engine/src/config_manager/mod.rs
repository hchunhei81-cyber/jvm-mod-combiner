//! Unified Mod Configuration Management layer: discovery, mod binding,
//! versioned store, import/export, backup/restore, diffing, migration,
//! multi-instance isolation, and conflict detection.

pub mod backup;
pub mod diff;
pub mod discovery;
pub mod isolation;
pub mod migration;
pub mod store;

use std::path::Path;

use crate::mod_manager::metadata::common::ModMetadata;

use backup::{BackupManifest, ConfigBackupManager, RestoreOptions, RestoreReport};
use discovery::{ConfigBinding, DiscoveryReport};
use isolation::{
    ConfigConflictDetector, ConfigConflictReport, InstanceConfigManager, InstanceConfigProfile,
    IsolationError, IsolationPolicy, UniqueSettingRule,
};
use migration::MigrationRegistry;
use store::{ConfigStore, ExportFilter, ExportReport, ImportOptions, ImportReport};

/// High-level facade coordinating isolated per-instance config stores, backups,
/// discovery, conflict checks, and migrations.
pub struct ConfigManager {
    pub instances: InstanceConfigManager,
    pub migrations: MigrationRegistry,
}

impl ConfigManager {
    pub fn new(workspace_root: impl AsRef<Path>) -> Self {
        Self {
            instances: InstanceConfigManager::new(workspace_root.as_ref()),
            migrations: MigrationRegistry::new(),
        }
    }

    pub fn ensure_instance(
        &self,
        instance_id: &str,
        policy: IsolationPolicy,
    ) -> Result<InstanceConfigProfile, IsolationError> {
        match self.instances.load_profile(instance_id) {
            Ok(profile) => Ok(profile),
            Err(IsolationError::NotFound(_)) => {
                self.instances
                    .create_instance(instance_id, None, None, policy)
            }
            Err(err) => Err(err),
        }
    }

    pub fn discover_and_sync(
        &self,
        instance_id: &str,
        mods: &[&ModMetadata],
        note: &str,
    ) -> Result<(DiscoveryReport, Vec<ConfigBinding>), IsolationError> {
        let profile = self.instances.load_profile(instance_id)?;
        let report = discovery::discover_configs(&profile.config_dir)?;
        let mut store = self.instances.open_store(instance_id)?;
        let bindings = store.sync_from_disk(&profile.config_dir, mods, note)?;
        store.save()?;
        Ok((report, bindings))
    }

    pub fn backup_instance(
        &self,
        instance_id: &str,
        label: &str,
        filter: &ExportFilter,
    ) -> Result<BackupManifest, Box<dyn std::error::Error>> {
        let profile = self.instances.load_profile(instance_id)?;
        let store = self.instances.open_store(instance_id)?;
        let mgr = ConfigBackupManager::new(&profile.backup_dir);
        Ok(mgr.create_backup(
            &profile.config_dir,
            Some(&store),
            &profile.instance_id,
            label,
            filter,
        )?)
    }

    pub fn restore_instance(
        &self,
        instance_id: &str,
        snapshot_id: &str,
        options: &RestoreOptions,
    ) -> Result<RestoreReport, Box<dyn std::error::Error>> {
        let profile = self.instances.load_profile(instance_id)?;
        let mut store = self.instances.open_store(instance_id)?;
        let mgr = ConfigBackupManager::new(&profile.backup_dir);
        let report =
            mgr.restore_backup(snapshot_id, &profile.config_dir, Some(&mut store), options)?;
        store.save()?;
        Ok(report)
    }

    pub fn export_instance_bundle(
        &self,
        instance_id: &str,
        zip_path: &Path,
        filter: &ExportFilter,
    ) -> Result<ExportReport, Box<dyn std::error::Error>> {
        let profile = self.instances.load_profile(instance_id)?;
        let store = self.instances.open_store(instance_id)?;
        Ok(store.export_zip_bundle(&profile.config_dir, zip_path, filter)?)
    }

    pub fn import_instance_bundle(
        &self,
        instance_id: &str,
        zip_path: &Path,
        options: &ImportOptions,
    ) -> Result<ImportReport, Box<dyn std::error::Error>> {
        let profile = self.instances.load_profile(instance_id)?;
        let mut store = self.instances.open_store(instance_id)?;
        let report = store.import_zip_bundle(zip_path, &profile.config_dir, options)?;
        store.save()?;
        Ok(report)
    }

    pub fn detect_conflicts(
        &self,
        instance_id: &str,
        mods: &[&ModMetadata],
        unique_rules: &[UniqueSettingRule],
    ) -> Result<ConfigConflictReport, IsolationError> {
        let profile = self.instances.load_profile(instance_id)?;
        let store: ConfigStore = self.instances.open_store(instance_id)?;
        ConfigConflictDetector::detect(&profile.config_dir, mods, Some(&store), unique_rules)
    }
}
