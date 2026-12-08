pub mod catalog;
pub mod config;
pub mod deps;
pub mod update;

use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    path::{Path, PathBuf},
};

use serde::Serialize;

use mod_engine::mod_manager::{
    compatibility::Environment,
    metadata::common::{LoaderKind, ModMetadata},
    resolver::Placement,
    scanner::{scan_dir, ScanResult},
    version_resolver::VersionLockfile,
};

pub fn parse_loader(raw: &str) -> Result<LoaderKind, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "fabric" => Ok(LoaderKind::Fabric),
        "forge" => Ok(LoaderKind::Forge),
        "neoforge" => Ok(LoaderKind::NeoForge),
        "legacyforge" | "legacy_forge" | "legacy-forge" => Ok(LoaderKind::LegacyForge),
        other => Err(format!(
            "unknown loader `{other}` (expected fabric, forge, neoforge, or legacyforge)"
        )),
    }
}

pub fn print_output<T: Serialize>(
    json: bool,
    value: &T,
    text: impl FnOnce() -> String,
) -> Result<(), Box<dyn Error>> {
    if json {
        println!("{}", serde_json::to_string_pretty(value)?);
    } else {
        println!("{}", text());
    }
    Ok(())
}

pub fn load_lockfile(path: Option<&Path>) -> Result<VersionLockfile, Box<dyn Error>> {
    match path {
        Some(p) if p.exists() => Ok(VersionLockfile::load(p)?),
        _ => Ok(VersionLockfile::default()),
    }
}

fn scan_raw(mods_dir: &Path, recursive: bool) -> Result<ScanResult, Box<dyn Error>> {
    if !mods_dir.is_dir() {
        return Err(format!(
            "mods directory does not exist or is not a directory: {}",
            mods_dir.display()
        )
        .into());
    }

    let scan = scan_dir(mods_dir, recursive)?;
    for failure in &scan.failures {
        eprintln!(
            "warning: skipped unreadable jar {}: {}",
            failure.path.display(),
            failure.reason
        );
    }
    Ok(scan)
}

pub fn scan_placements(
    mods_dir: &Path,
    mc_version: &str,
    java_version: Option<&str>,
    recursive: bool,
    loader: LoaderKind,
) -> Result<(Environment, Vec<Placement>), Box<dyn Error>> {
    let scan = scan_raw(mods_dir, recursive)?;

    let mut env = Environment::new(mc_version);
    if let Some(java) = java_version {
        env = env.with_java(java);
    }

    let placements = scan
        .mods
        .into_iter()
        .filter_map(|sm| {
            let candidate = sm
                .candidates
                .into_iter()
                .find(|meta| meta.loader == loader)?;
            Some(Placement {
                path: sm.path,
                meta: candidate,
                warnings: sm.warnings,
            })
        })
        .collect();

    Ok((env, placements))
}

pub fn scan_all_metadata(
    mods_dir: &Path,
    recursive: bool,
) -> Result<Vec<ModMetadata>, Box<dyn Error>> {
    let scan = scan_raw(mods_dir, recursive)?;
    Ok(scan
        .mods
        .into_iter()
        .flat_map(|sm| sm.candidates)
        .collect())
}

#[derive(Debug, Default)]
pub struct ParsedFlags {
    pub positionals: Vec<String>,
    pub bools: BTreeSet<String>,
    pub values: BTreeMap<String, Vec<String>>,
}

impl ParsedFlags {
    pub fn has(&self, flag: &str) -> bool {
        self.bools.contains(flag)
    }

    pub fn get_one(&self, flag: &str) -> Option<&str> {
        self.values
            .get(flag)
            .and_then(|vals| vals.first())
            .map(String::as_str)
    }

    pub fn get_all(&self, flag: &str) -> &[String] {
        self.values.get(flag).map(Vec::as_slice).unwrap_or(&[])
    }
}

/// Strict flag parser that rejects duplicate flags (unless listed in `multi_flags`),
/// missing or flag-like option values, and unknown options.
pub fn parse_flags(
    args: &[String],
    bool_flags: &[&str],
    value_flags: &[&str],
    multi_flags: &[&str],
    usage: &str,
) -> Result<ParsedFlags, String> {
    let mut parsed = ParsedFlags::default();
    let mut i = 0;

    while i < args.len() {
        let arg = &args[i];
        if bool_flags.contains(&arg.as_str()) {
            if !parsed.bools.insert(arg.clone()) {
                return Err(format!("duplicate option: {arg}"));
            }
            i += 1;
        } else if value_flags.contains(&arg.as_str()) || multi_flags.contains(&arg.as_str()) {
            let value = args
                .get(i + 1)
                .ok_or_else(|| format!("missing value for {arg}\n{usage}"))?;
            if value.trim().is_empty() || value.starts_with('-') {
                return Err(format!("invalid value for {arg}\n{usage}"));
            }
            let allow_multi = multi_flags.contains(&arg.as_str());
            let entry = parsed.values.entry(arg.clone()).or_default();
            if !allow_multi && !entry.is_empty() {
                return Err(format!("duplicate option: {arg}"));
            }
            entry.push(value.clone());
            i += 2;
        } else if arg.starts_with('-') {
            return Err(format!("unknown option: {arg}\n{usage}"));
        } else {
            parsed.positionals.push(arg.clone());
            i += 1;
        }
    }

    Ok(parsed)
}

pub fn require_non_empty_positional(
    val: Option<&String>,
    usage: &str,
) -> Result<String, String> {
    let s = val.ok_or_else(|| usage.to_owned())?;
    if s.trim().is_empty() {
        return Err(usage.to_owned());
    }
    Ok(s.clone())
}

pub fn optional_path(flags: &ParsedFlags, flag: &str) -> Option<PathBuf> {
    flags.get_one(flag).map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vec_s(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn parses_loaders_case_insensitively() {
        assert_eq!(parse_loader("fabric").unwrap(), LoaderKind::Fabric);
        assert_eq!(parse_loader("FABRIC").unwrap(), LoaderKind::Fabric);
        assert_eq!(parse_loader("Forge").unwrap(), LoaderKind::Forge);
        assert_eq!(parse_loader("NeoForge").unwrap(), LoaderKind::NeoForge);
        assert_eq!(parse_loader("legacyforge").unwrap(), LoaderKind::LegacyForge);
        assert!(parse_loader("quilt").is_err());
    }

    #[test]
    fn parse_flags_rejects_duplicates_missing_and_unknown() {
        let usage = "usage: test";
        assert!(parse_flags(
            &vec_s(&["--json", "--json"]),
            &["--json"],
            &[],
            &[],
            usage
        )
        .is_err());

        assert!(parse_flags(
            &vec_s(&["--loader"]),
            &[],
            &["--loader"],
            &[],
            usage
        )
        .is_err());

        assert!(parse_flags(
            &vec_s(&["--loader", "--json"]),
            &["--json"],
            &["--loader"],
            &[],
            usage
        )
        .is_err());

        assert!(parse_flags(
            &vec_s(&["--unknown"]),
            &["--json"],
            &["--loader"],
            &[],
            usage
        )
        .is_err());
    }
}
