//! Compatibility of a mod with the target platform (Minecraft, Java, loader versions).

use std::collections::BTreeMap;

use super::metadata::common::{Dependency, DependencyKind, LoaderKind, ModMetadata};
use super::version::{McVersion, Verdict, Version, VersionReq};

#[derive(Debug, Clone)]
pub struct Environment {
    pub minecraft: McVersion,
    pub java: Option<Version>,
    /// Known loader versions; unknown ones are simply not checked.
    pub loaders: BTreeMap<LoaderKind, Version>,
}

impl Environment {
    pub fn new(minecraft: &str) -> Self {
        Self {
            minecraft: McVersion::parse(minecraft),
            java: None,
            loaders: BTreeMap::new(),
        }
    }

    pub fn with_java(mut self, version: &str) -> Self {
        self.java = Some(Version::parse(version));
        self
    }

    pub fn with_loader(mut self, loader: LoaderKind, version: &str) -> Self {
        self.loaders.insert(loader, Version::parse(version));
        self
    }

    /// Can this loader run the target Minecraft version at all?
    pub fn loader_supports_minecraft(&self, loader: LoaderKind) -> Verdict {
        self.minecraft
            .matches(&VersionReq::parse_fabric(loader.info().minecraft))
    }

    /// `Some((verdict, actual))` when `dep` refers to the platform and its version is known.
    pub fn evaluate(&self, loader: LoaderKind, dep: &Dependency) -> Option<(Verdict, String)> {
        let id = dep.id.as_str();
        if id == "minecraft" {
            return Some((self.minecraft.matches(&dep.req), self.minecraft.to_string()));
        }
        let version = match id {
            "java" => self.java.as_ref(),
            _ if loader.is_platform_id(id) => self.loaders.get(&loader),
            _ => None,
        };
        version.map(|v| (Verdict::from_bool(dep.req.matches(v)), v.to_string()))
    }
}

#[derive(Debug, Clone)]
pub struct PlatformCheck {
    pub dep_id: String,
    pub kind: DependencyKind,
    pub required: String,
    pub actual: String,
    pub verdict: Verdict,
}

impl PlatformCheck {
    /// Soft problems that should be shown but must not block the mod.
    pub fn warning(&self) -> Option<String> {
        let soft = matches!(
            (self.kind, self.verdict),
            (DependencyKind::Required, Verdict::Unknown)
                | (DependencyKind::Optional, Verdict::Incompatible)
        );
        soft.then(|| {
            format!(
                "`{}` {} could not be confirmed against target {} ({:?})",
                self.dep_id, self.required, self.actual, self.verdict
            )
        })
    }
}

pub fn check_platform(meta: &ModMetadata, env: &Environment) -> Vec<PlatformCheck> {
    meta.dependencies
        .iter()
        .filter_map(|d| {
            env.evaluate(meta.loader, d)
                .map(|(verdict, actual)| PlatformCheck {
                    dep_id: d.id.clone(),
                    kind: d.kind,
                    required: d.req.to_string(),
                    actual,
                    verdict,
                })
        })
        .collect()
}
