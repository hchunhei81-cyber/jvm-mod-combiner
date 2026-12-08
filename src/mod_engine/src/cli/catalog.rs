use std::{error::Error, fs, path::Path};

use serde::Deserialize;

use mod_engine::mod_manager::{
    metadata::common::{Dependency, DependencyKind},
    version::VersionReq,
    version_resolver::{InMemoryCatalog, ModRelease},
};

use super::parse_loader;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CatalogFile {
    releases: Vec<ReleaseDto>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReleaseDto {
    id: String,
    loader: String,
    version: String,
    name: Option<String>,
    #[serde(default)]
    minecraft_versions: Vec<String>,
    #[serde(default)]
    provides: Vec<String>,
    #[serde(default)]
    dependencies: Vec<DepDto>,
    download_url: Option<String>,
    file_name: Option<String>,
    sha256: Option<String>,
    size_bytes: Option<u64>,
    #[serde(default)]
    prerelease: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DepDto {
    id: String,
    #[serde(default = "default_dep_kind")]
    kind: String,
    #[serde(default = "default_dep_req")]
    req: String,
}

fn default_dep_kind() -> String {
    "required".to_owned()
}

fn default_dep_req() -> String {
    "*".to_owned()
}

fn parse_dep_kind(raw: &str) -> Result<DependencyKind, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "required" => Ok(DependencyKind::Required),
        "optional" => Ok(DependencyKind::Optional),
        "incompatible" | "breaks" | "conflicts" => Ok(DependencyKind::Incompatible),
        other => Err(format!(
            "unknown dependency kind `{other}` (expected required, optional, or incompatible)"
        )),
    }
}

fn convert_release(dto: ReleaseDto) -> Result<ModRelease, String> {
    let loader = parse_loader(&dto.loader)?;
    let mut release = ModRelease::new(loader, &dto.id, &dto.version);

    if let Some(name) = dto.name {
        release = release.with_name(name);
    }
    if !dto.minecraft_versions.is_empty() {
        release = release.with_minecraft_versions(dto.minecraft_versions);
    }
    if !dto.provides.is_empty() {
        release = release.with_provides(dto.provides);
    }

    for dep in dto.dependencies {
        let kind = parse_dep_kind(&dep.kind)?;
        let req = VersionReq::parse_fabric(&[dep.req]);
        release = release.with_dependency(Dependency::new(&dep.id, kind, req));
    }

    if dto.download_url.is_some() || dto.file_name.is_some() {
        let url = dto.download_url.unwrap_or_default();
        let file_name = dto.file_name.unwrap_or(release.file_name.clone());
        release = release.with_download(url, file_name);
    }
    if let Some(sha) = dto.sha256 {
        release = release.with_sha256(sha);
    }
    if let Some(size) = dto.size_bytes {
        release = release.with_size_bytes(size);
    }
    if dto.prerelease {
        release = release.with_prerelease(true);
    }

    Ok(release)
}

pub fn load_catalog(path: &Path) -> Result<InMemoryCatalog, Box<dyn Error>> {
    let raw = fs::read_to_string(path)
        .map_err(|e| format!("failed to read catalog `{}`: {e}", path.display()))?;
    let parsed: CatalogFile = serde_json::from_str(&raw)
        .map_err(|e| format!("invalid catalog JSON in `{}`: {e}", path.display()))?;

    let mut releases = Vec::with_capacity(parsed.releases.len());
    for (idx, dto) in parsed.releases.into_iter().enumerate() {
        let release = convert_release(dto).map_err(|e| {
            format!(
                "invalid release entry #{idx} in catalog `{}`: {e}",
                path.display()
            )
        })?;
        releases.push(release);
    }

    Ok(InMemoryCatalog::from_releases(releases))
}

#[cfg(test)]
mod tests {
    use super::*;
    use mod_engine::mod_manager::{
        metadata::common::LoaderKind, version_resolver::ModCatalog,
    };

    #[test]
    fn converts_release_dto_with_deps_provides_and_sha() {
        let raw = r#"{
            "releases": [{
                "id": "Sodium",
                "loader": "fabric",
                "version": "0.6.0",
                "name": "Sodium",
                "minecraft_versions": ["1.21.4"],
                "provides": ["sodium-api"],
                "dependencies": [
                    { "id": "fabric-api", "kind": "required", "req": ">=0.100.0" },
                    { "id": "optifine", "kind": "incompatible", "req": "*" }
                ],
                "file_name": "sodium-0.6.0.jar",
                "sha256": "deadbeef",
                "size_bytes": 1234,
                "prerelease": true
            }]
        }"#;
        let parsed: CatalogFile = serde_json::from_str(raw).unwrap();
        let release = convert_release(parsed.releases.into_iter().next().unwrap()).unwrap();
        assert_eq!(release.id, "sodium");
        assert_eq!(release.loader, LoaderKind::Fabric);
        assert_eq!(release.provides, vec!["sodium-api"]);
        assert_eq!(release.dependencies.len(), 2);
        assert_eq!(release.dependencies[0].kind, DependencyKind::Required);
        assert_eq!(release.dependencies[1].kind, DependencyKind::Incompatible);
        assert_eq!(release.file_name, "sodium-0.6.0.jar");
        assert_eq!(release.sha256.as_deref(), Some("deadbeef"));
        assert_eq!(release.size_bytes, Some(1234));
        assert!(release.prerelease);

        let catalog = InMemoryCatalog::from_releases(vec![release]);
        assert_eq!(
            catalog.find_releases("sodium", LoaderKind::Fabric).unwrap().len(),
            1
        );
    }
}
