//! Per-loader mod manifests: build from a resolution, persist, load, query.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use super::metadata::common::LoaderKind;
use super::resolver::{InstanceResolution, Resolution};
use super::scanner::file_name_of;

#[derive(Debug, thiserror::Error)]
pub enum ManifestError {
    #[error("io error: {0}")]
    Io(#[from] io::Error),
    #[error("invalid manifest json: {0}")]
    Json(#[from] serde_json::Error),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManifestEntry {
    pub id: String,
    pub name: String,
    pub version: String,
    pub file: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoaderManifest {
    pub loader: LoaderKind,
    pub minecraft: String,
    pub mods: Vec<ManifestEntry>,
}

impl LoaderManifest {
    pub fn from_instance(minecraft: &str, inst: &InstanceResolution) -> Self {
        Self {
            loader: inst.loader,
            minecraft: minecraft.to_owned(),
            mods: inst
                .mods
                .iter()
                .map(|p| ManifestEntry {
                    id: p.meta.id.clone(),
                    name: p.meta.name.clone(),
                    version: p.meta.version.clone(),
                    file: file_name_of(&p.path),
                })
                .collect(),
        }
    }

    pub fn find(&self, id: &str) -> Option<&ManifestEntry> {
        self.mods.iter().find(|m| m.id == id)
    }
}

pub struct ManifestStore {
    dir: PathBuf,
}

impl ManifestStore {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn path_for(&self, loader: LoaderKind) -> PathBuf {
        self.dir.join(format!("{}.json", loader.info().slug))
    }

    pub fn save(&self, manifest: &LoaderManifest) -> Result<PathBuf, ManifestError> {
        fs::create_dir_all(&self.dir)?;
        let path = self.path_for(manifest.loader);
        fs::write(&path, serde_json::to_string_pretty(manifest)?)?;
        Ok(path)
    }

    pub fn load(&self, loader: LoaderKind) -> Result<LoaderManifest, ManifestError> {
        Ok(serde_json::from_str(&fs::read_to_string(
            self.path_for(loader),
        )?)?)
    }

    pub fn save_all(&self, resolution: &Resolution) -> Result<Vec<PathBuf>, ManifestError> {
        resolution
            .instances
            .values()
            .map(|inst| self.save(&LoaderManifest::from_instance(&resolution.minecraft, inst)))
            .collect()
    }
}
