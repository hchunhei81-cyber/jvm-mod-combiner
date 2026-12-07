//! `fabric.mod.json`

use std::collections::BTreeMap;

use serde::Deserialize;

use super::common::*;
use crate::mod_manager::version::VersionReq;

pub struct FabricParser;

#[derive(Deserialize)]
#[serde(untagged)]
enum OneOrMany {
    One(String),
    Many(Vec<String>),
}

impl OneOrMany {
    fn into_vec(self) -> Vec<String> {
        match self {
            Self::One(s) => vec![s],
            Self::Many(v) => v,
        }
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Provided {
    Id(String),
    Detailed { id: String },
}

impl Provided {
    fn as_id(&self) -> &str {
        match self {
            Self::Id(s) | Self::Detailed { id: s } => s,
        }
    }

    fn into_id(self) -> String {
        match self {
            Self::Id(s) | Self::Detailed { id: s } => s,
        }
    }
}

type DepMap = BTreeMap<String, OneOrMany>;

#[derive(Deserialize)]
struct FabricModJson {
    id: String,
    name: Option<String>,
    version: Option<String>,
    #[serde(default)]
    provides: Vec<Provided>,
    #[serde(default)]
    depends: DepMap,
    #[serde(default)]
    recommends: DepMap,
    #[serde(default)]
    suggests: DepMap,
    #[serde(default)]
    breaks: DepMap,
    #[serde(default)]
    conflicts: DepMap,
}

impl MetadataParser for FabricParser {
    fn entry_path(&self) -> &'static str {
        "fabric.mod.json"
    }

    fn parse(&self, content: &str, ctx: &ParseContext) -> Result<Vec<ModMetadata>, MetadataError> {
        let j: FabricModJson = serde_json::from_str(content)?;

        validate_mod_id(&j.id)?;

        for id in j.provides.iter().map(Provided::as_id) {
            validate_mod_id(id)?;
        }

        for map in [
            &j.depends,
            &j.recommends,
            &j.suggests,
            &j.breaks,
            &j.conflicts,
        ] {
            for id in map.keys() {
                validate_mod_id(id)?;
            }
        }

        let groups = [
            (j.depends, DependencyKind::Required),
            (j.recommends, DependencyKind::Optional),
            (j.suggests, DependencyKind::Optional),
            (j.breaks, DependencyKind::Incompatible),
            (j.conflicts, DependencyKind::Incompatible),
        ];
        let mut dependencies = Vec::new();
        for (map, kind) in groups {
            for (id, reqs) in map {
                let requirement =
                    VersionReq::try_parse_fabric(&reqs.into_vec()).map_err(|error| {
                        MetadataError::Invalid(format!(
                            "invalid Fabric version requirement for {id}: {error}"
                        ))
                    })?;
                dependencies.push(Dependency::new(&id, kind, requirement));
            }
        }

        let provides = j
            .provides
            .into_iter()
            .map(|p| normalize_id(&p.into_id()))
            .collect();
        let version = resolve_version(j.version.as_deref(), ctx);

        Ok(vec![ModMetadata::new(
            LoaderKind::Fabric,
            &j.id,
            j.name,
            version,
        )
        .with_provides(provides)
        .with_dependencies(dependencies)])
    }
}
