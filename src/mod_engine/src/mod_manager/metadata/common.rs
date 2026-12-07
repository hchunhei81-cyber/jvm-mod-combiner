//! Unified metadata model shared by every loader.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::mod_manager::version::{Verdict, VersionReq};

// ------------------------------------------------------------------ loaders

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum LoaderKind {
    Fabric,
    Forge,
    NeoForge,
    /// Forge up to 1.12.2 (`mcmod.info`).
    LegacyForge,
}

pub struct LoaderInfo {
    pub kind: LoaderKind,
    pub slug: &'static str,
    pub display: &'static str,
    /// Dependency ids that refer to the platform itself, never to another mod (lowercase).
    pub platform_ids: &'static [&'static str],
    /// Minecraft versions this loader can run (Fabric-style ranges, OR-ed).
    pub minecraft: &'static [&'static str],
    /// Launch hints; a real launcher should prefer the version manifest.
    pub main_class: &'static str,
    pub game_args: &'static [&'static str],
}

/// Indexed by `LoaderKind as usize` (verified by a unit test).
static INFO: [LoaderInfo; 4] = [
    LoaderInfo {
        kind: LoaderKind::Fabric,
        slug: "fabric",
        display: "Fabric",
        platform_ids: &["fabricloader", "fabric-loader", "java", "minecraft"],
        minecraft: &[">=1.14"],
        main_class: "net.fabricmc.loader.impl.launch.knot.KnotClient",
        game_args: &[],
    },
    LoaderInfo {
        kind: LoaderKind::Forge,
        slug: "forge",
        display: "Forge",
        platform_ids: &["forge", "fml", "javafml", "lowcodefml", "java", "minecraft"],
        minecraft: &[">=1.13"],
        main_class: "cpw.mods.bootstraplauncher.BootstrapLauncher",
        game_args: &["--launchTarget", "forgeclient"],
    },
    LoaderInfo {
        kind: LoaderKind::NeoForge,
        slug: "neoforge",
        display: "NeoForge",
        platform_ids: &[
            "neoforge",
            "forge",
            "fml",
            "javafml",
            "lowcodefml",
            "java",
            "minecraft",
        ],
        minecraft: &[">=1.20.1"],
        main_class: "cpw.mods.bootstraplauncher.BootstrapLauncher",
        game_args: &["--launchTarget", "neoforgeclient"],
    },
    LoaderInfo {
        kind: LoaderKind::LegacyForge,
        slug: "legacy-forge",
        display: "Legacy Forge",
        platform_ids: &["forge", "fml", "mcp", "java", "minecraft"],
        minecraft: &["<1.13"],
        main_class: "net.minecraft.launchwrapper.Launch",
        game_args: &[
            "--tweakClass",
            "net.minecraftforge.fml.common.launcher.FMLTweaker",
        ],
    },
];

impl LoaderKind {
    pub const ALL: [LoaderKind; 4] = [Self::Fabric, Self::Forge, Self::NeoForge, Self::LegacyForge];

    pub fn info(self) -> &'static LoaderInfo {
        &INFO[self as usize]
    }

    pub fn is_platform_id(self, id: &str) -> bool {
        self.info().platform_ids.iter().any(|p| *p == id)
    }
}

impl fmt::Display for LoaderKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.info().display)
    }
}

// --------------------------------------------------------------- dependency

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum DependencyKind {
    Required,
    Optional,
    /// "breaks" / "conflicts" / "incompatible"
    Incompatible,
}

impl DependencyKind {
    /// Does this verdict (about the dependency's version matching) break the declaration?
    pub fn is_violated(self, verdict: Verdict) -> bool {
        match self {
            Self::Required => verdict == Verdict::Incompatible,
            Self::Incompatible => verdict == Verdict::Compatible,
            Self::Optional => false,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Dependency {
    pub id: String,
    pub kind: DependencyKind,
    pub req: VersionReq,
}

impl Dependency {
    pub fn new(id: &str, kind: DependencyKind, req: VersionReq) -> Self {
        Self {
            id: normalize_id(id),
            kind,
            req,
        }
    }
}

// ----------------------------------------------------------------- metadata

#[derive(Debug, Clone, Serialize)]
pub struct ModMetadata {
    pub loader: LoaderKind,
    pub id: String,
    pub name: String,
    pub version: String,
    pub provides: Vec<String>,
    pub dependencies: Vec<Dependency>,
}

impl ModMetadata {
    pub fn new(loader: LoaderKind, id: &str, name: Option<String>, version: String) -> Self {
        let id = normalize_id(id);
        let name = name
            .map(|n| n.trim().to_owned())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| id.clone());
        Self {
            loader,
            id,
            name,
            version,
            provides: Vec::new(),
            dependencies: Vec::new(),
        }
    }

    pub fn with_provides(mut self, provides: Vec<String>) -> Self {
        self.provides = provides;
        self
    }

    pub fn with_dependencies(mut self, dependencies: Vec<Dependency>) -> Self {
        self.dependencies = dependencies;
        self
    }

    /// Own id plus every id it `provides`.
    pub fn provided_ids(&self) -> impl Iterator<Item = &str> {
        std::iter::once(self.id.as_str()).chain(self.provides.iter().map(String::as_str))
    }
}

/// Validate a loader-independent mod identifier before normalizing it.
/// IDs are deliberately restricted to portable ASCII identifiers.
pub fn validate_mod_id(id: &str) -> Result<(), MetadataError> {
    let id = id.trim();
    let valid = !id.is_empty()
        && id.len() <= 64
        && id.as_bytes()[0].is_ascii_alphanumeric()
        && id.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-' | b'.')
        });

    if valid {
        Ok(())
    } else {
        Err(MetadataError::Invalid(format!("invalid mod id: {id:?}")))
    }
}

pub fn normalize_id(id: &str) -> String {
    id.trim().to_ascii_lowercase()
}

// ------------------------------------------------------------------ parsing

#[derive(Debug, Default, Clone)]
pub struct ParseContext {
    /// `Implementation-Version` from MANIFEST.MF.
    pub jar_version: Option<String>,
}

/// Replaces missing / unresolved (`${...}`) versions with the jar's manifest version.
pub fn resolve_version(raw: Option<&str>, ctx: &ParseContext) -> String {
    raw.map(str::trim)
        .filter(|v| !v.is_empty() && !v.contains("${"))
        .map(str::to_owned)
        .or_else(|| ctx.jar_version.clone())
        .unwrap_or_else(|| "0.0.0".to_owned())
}

#[derive(Debug, thiserror::Error)]
pub enum MetadataError {
    #[error("invalid JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("invalid TOML: {0}")]
    Toml(#[from] toml::de::Error),
    #[error("metadata declares no mods")]
    Empty,
    #[error("invalid metadata: {0}")]
    Invalid(String),
}

/// One implementation per metadata file format. Adding a loader = adding one impl
/// and one line in `metadata::PARSERS`; nothing else needs a new `match` arm.
pub trait MetadataParser: Sync {
    fn entry_path(&self) -> &'static str;
    fn parse(&self, content: &str, ctx: &ParseContext) -> Result<Vec<ModMetadata>, MetadataError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn info_table_is_aligned_with_enum() {
        for (i, kind) in LoaderKind::ALL.iter().enumerate() {
            assert_eq!(*kind as usize, i);
            assert_eq!(kind.info().kind, *kind);
        }
    }
}
