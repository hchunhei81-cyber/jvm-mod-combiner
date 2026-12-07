//! Generates one isolated game directory + `launch.json` per loader instance.
//! Mod jars are hard-linked (falling back to copy) into `<instance>/mods`.
//! The main class / game args are hints; a real launcher should merge them with
//! the version manifest of the chosen loader build.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use serde::Serialize;

use super::compatibility::Environment;
use super::metadata::common::LoaderKind;
use super::resolver::{InstanceResolution, Resolution};
use super::scanner::file_name_of;

#[derive(Debug, thiserror::Error)]
pub enum LaunchError {
    #[error("io error at {path}: {source}")]
    Io { path: PathBuf, source: io::Error },
    #[error("two mods share the file name `{0}`")]
    NameCollision(String),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
}

fn io_at(path: &Path) -> impl Fn(io::Error) -> LaunchError {
    let path = path.to_path_buf();
    move |source| LaunchError::Io {
        path: path.clone(),
        source,
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct LaunchProfile {
    pub name: String,
    pub loader: LoaderKind,
    pub minecraft: String,
    pub loader_version: Option<String>,
    pub main_class: String,
    pub game_args: Vec<String>,
    pub jvm_args: Vec<String>,
    pub game_dir: PathBuf,
    pub mods_dir: PathBuf,
    pub mods: Vec<String>,
}

pub struct LaunchBuilder {
    root: PathBuf,
    jvm_args: Vec<String>,
}

fn sanitize(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn link_or_copy(src: &Path, dst: &Path) -> io::Result<()> {
    fs::hard_link(src, dst).or_else(|_| fs::copy(src, dst).map(|_| ()))
}

/// Only removes `.jar` files inside the generated mods directory.
fn clear_jars(dir: &Path) -> Result<(), LaunchError> {
    for entry in fs::read_dir(dir).map_err(io_at(dir))? {
        let path = entry.map_err(io_at(dir))?.path();
        if path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("jar"))
        {
            fs::remove_file(&path).map_err(io_at(&path))?;
        }
    }
    Ok(())
}

impl LaunchBuilder {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            jvm_args: vec!["-Xmx4G".to_owned()],
        }
    }

    pub fn with_jvm_args(mut self, args: Vec<String>) -> Self {
        self.jvm_args = args;
        self
    }

    pub fn build_all(
        &self,
        env: &Environment,
        resolution: &Resolution,
    ) -> Result<Vec<LaunchProfile>, LaunchError> {
        resolution
            .instances
            .values()
            .filter(|inst| !inst.mods.is_empty())
            .map(|inst| self.build_one(env, &resolution.minecraft, inst))
            .collect()
    }

    fn build_one(
        &self,
        env: &Environment,
        minecraft: &str,
        inst: &InstanceResolution,
    ) -> Result<LaunchProfile, LaunchError> {
        let info = inst.loader.info();
        let name = format!("{}-{}", info.slug, sanitize(minecraft));
        let game_dir = self.root.join(&name);
        let mods_dir = game_dir.join("mods");

        fs::create_dir_all(&mods_dir).map_err(io_at(&mods_dir))?;
        clear_jars(&mods_dir)?;

        let mut files = Vec::with_capacity(inst.mods.len());
        for placed in &inst.mods {
            let file = file_name_of(&placed.path);
            let dest = mods_dir.join(&file);
            if dest.exists() {
                return Err(LaunchError::NameCollision(file));
            }
            link_or_copy(&placed.path, &dest).map_err(io_at(&dest))?;
            files.push(file);
        }

        let profile = LaunchProfile {
            name,
            loader: inst.loader,
            minecraft: minecraft.to_owned(),
            loader_version: env.loaders.get(&inst.loader).map(|v| v.to_string()),
            main_class: info.main_class.to_owned(),
            game_args: info.game_args.iter().map(|s| s.to_string()).collect(),
            jvm_args: self.jvm_args.clone(),
            game_dir: game_dir.clone(),
            mods_dir,
            mods: files,
        };
        fs::write(
            game_dir.join("launch.json"),
            serde_json::to_string_pretty(&profile)?,
        )
        .map_err(io_at(&game_dir))?;
        Ok(profile)
    }
}
