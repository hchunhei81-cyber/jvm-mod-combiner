//! Loader identification: every registered parser whose metadata file exists in
//! the jar contributes a candidate. A jar may support several loaders.

use std::collections::BTreeSet;

use super::archive::JarArchive;
use super::metadata::common::{LoaderKind, ModMetadata, ParseContext};
use super::metadata::PARSERS;

#[derive(Debug, Default)]
pub struct Detection {
    pub candidates: Vec<ModMetadata>,
    /// Metadata files that existed but could not be read or parsed.
    pub issues: Vec<String>,
}

impl Detection {
    pub fn loaders(&self) -> BTreeSet<LoaderKind> {
        self.candidates.iter().map(|m| m.loader).collect()
    }
}

pub fn detect(archive: &mut JarArchive) -> Detection {
    let ctx = ParseContext {
        jar_version: archive.jar_version(),
    };
    let present: Vec<_> = PARSERS
        .iter()
        .filter(|p| archive.has_entry(p.entry_path()))
        .collect();

    let mut detection = Detection::default();
    for parser in present {
        let path = parser.entry_path();
        let outcome = archive
            .read_text(path)
            .map_err(|e| e.to_string())
            .and_then(|text| parser.parse(&text, &ctx).map_err(|e| e.to_string()));
        match outcome {
            Ok(mods) => detection.candidates.extend(mods),
            Err(e) => detection.issues.push(format!("{path}: {e}")),
        }
    }
    detection
}
