//! `META-INF/mods.toml` (Forge 1.13+) and `mcmod.info` (Forge <= 1.12.2).

use std::collections::BTreeMap;

use serde::Deserialize;

use super::common::*;
use crate::mod_manager::version::VersionReq;

pub struct ForgeParser;
pub struct LegacyForgeParser;

// ------------------------------------------------------------------ mods.toml

#[derive(Deserialize)]
struct ModsToml {
    #[serde(default)]
    mods: Vec<ModEntry>,
    #[serde(default)]
    dependencies: BTreeMap<String, Vec<DepEntry>>,
}

#[derive(Deserialize)]
struct ModEntry {
    #[serde(rename = "modId")]
    mod_id: String,
    version: Option<String>,
    #[serde(rename = "displayName")]
    display_name: Option<String>,
}

#[derive(Deserialize)]
struct DepEntry {
    #[serde(rename = "modId")]
    mod_id: String,
    mandatory: Option<bool>,
    #[serde(rename = "type")]
    kind: Option<String>,
    #[serde(rename = "versionRange")]
    version_range: Option<String>,
}

const KIND_NAMES: [(&str, DependencyKind); 4] = [
    ("required", DependencyKind::Required),
    ("optional", DependencyKind::Optional),
    ("discouraged", DependencyKind::Optional),
    ("incompatible", DependencyKind::Incompatible),
];

fn kind_of(d: &DepEntry) -> DependencyKind {
    d.kind
        .as_deref()
        .map(|t| {
            KIND_NAMES
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case(t))
                .map_or(DependencyKind::Required, |(_, k)| *k)
        })
        .unwrap_or_else(|| {
            [DependencyKind::Optional, DependencyKind::Required]
                [d.mandatory.unwrap_or(true) as usize]
        })
}

fn to_dependency(d: DepEntry) -> Dependency {
    let req = d
        .version_range
        .as_deref()
        .map(VersionReq::parse_maven)
        .unwrap_or_default();
    Dependency::new(&d.mod_id, kind_of(&d), req)
}

/// Shared by Forge and NeoForge: both use the same TOML layout.
/// `classify` decides which loader a parsed mod belongs to.
pub(super) fn parse_mods_toml(
    content: &str,
    ctx: &ParseContext,
    classify: fn(&[Dependency]) -> LoaderKind,
) -> Result<Vec<ModMetadata>, MetadataError> {
    let parsed: ModsToml = toml::from_str(content)?;
    if parsed.mods.is_empty() {
        return Err(MetadataError::Empty);
    }
    let mut deps = parsed.dependencies;
    Ok(parsed
        .mods
        .into_iter()
        .map(|m| {
            let dependencies: Vec<Dependency> = deps
                .remove(&m.mod_id)
                .unwrap_or_default()
                .into_iter()
                .map(to_dependency)
                .collect();
            let loader = classify(&dependencies);
            let version = resolve_version(m.version.as_deref(), ctx);
            ModMetadata::new(loader, &m.mod_id, m.display_name, version)
                .with_dependencies(dependencies)
        })
        .collect())
}

/// NeoForge 1.20.1-1.20.4 still shipped `mods.toml`; a dependency on `neoforge`
/// (and none on `forge`) identifies those.
fn classify_forge(deps: &[Dependency]) -> LoaderKind {
    let declares = |id: &str| deps.iter().any(|d| d.id == id);
    [LoaderKind::Forge, LoaderKind::NeoForge][(declares("neoforge") && !declares("forge")) as usize]
}

impl MetadataParser for ForgeParser {
    fn entry_path(&self) -> &'static str {
        "META-INF/mods.toml"
    }

    fn parse(&self, content: &str, ctx: &ParseContext) -> Result<Vec<ModMetadata>, MetadataError> {
        parse_mods_toml(content, ctx, classify_forge)
    }
}

// ------------------------------------------------------------------ mcmod.info

#[derive(Deserialize)]
#[serde(untagged)]
enum McmodInfo {
    List(Vec<LegacyMod>),
    Wrapped {
        #[serde(rename = "modList")]
        mod_list: Vec<LegacyMod>,
    },
}

#[derive(Deserialize)]
struct LegacyMod {
    modid: String,
    name: Option<String>,
    version: Option<String>,
    mcversion: Option<String>,
    #[serde(default)]
    dependencies: Vec<String>,
    #[serde(default, rename = "requiredMods")]
    required_mods: Vec<String>,
}

fn mc_requirement(v: &str) -> VersionReq {
    let ranged = v.starts_with(|c: char| c == '[' || c == '(');
    if ranged {
        VersionReq::parse_maven(v)
    } else {
        VersionReq::exact(v)
    }
}

/// "required-after:Forge@[10.13,)" -> id `forge`, range `[10.13,)`
fn legacy_dep(spec: &str, kind: DependencyKind) -> Dependency {
    let body = spec.rsplit(':').next().unwrap_or(spec);
    let (id, range) = body.split_once('@').unwrap_or((body, ""));
    Dependency::new(id, kind, VersionReq::parse_maven(range))
}

fn legacy_to_meta(m: LegacyMod, ctx: &ParseContext) -> ModMetadata {
    // Forge itself only warns on an `mcversion` mismatch for old mods, and many
    // authors wrote "1.12" for 1.12.2, so this is Optional (a warning), not Required.
    let minecraft = m
        .mcversion
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty() && !v.contains("${"))
        .map(|v| Dependency::new("minecraft", DependencyKind::Optional, mc_requirement(v)));
    let required = m
        .required_mods
        .iter()
        .map(|s| legacy_dep(s, DependencyKind::Required));
    let optional = m
        .dependencies
        .iter()
        .map(|s| legacy_dep(s, DependencyKind::Optional));
    let dependencies: Vec<Dependency> = minecraft
        .into_iter()
        .chain(required)
        .chain(optional)
        .collect();
    let version = resolve_version(m.version.as_deref(), ctx);
    ModMetadata::new(LoaderKind::LegacyForge, &m.modid, m.name, version)
        .with_dependencies(dependencies)
}

impl MetadataParser for LegacyForgeParser {
    fn entry_path(&self) -> &'static str {
        "mcmod.info"
    }

    fn parse(&self, content: &str, ctx: &ParseContext) -> Result<Vec<ModMetadata>, MetadataError> {
        let mods = match serde_json::from_str::<McmodInfo>(content)? {
            McmodInfo::List(v) => v,
            McmodInfo::Wrapped { mod_list } => mod_list,
        };
        if mods.is_empty() {
            return Err(MetadataError::Empty);
        }
        Ok(mods.into_iter().map(|m| legacy_to_meta(m, ctx)).collect())
    }
}
