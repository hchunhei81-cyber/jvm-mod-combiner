//! Conflict detection: duplicate mod ids and `breaks` / `conflicts` / `incompatible` declarations.

use std::collections::BTreeMap;

use serde::Serialize;

use super::dependency::build_index;
use super::metadata::common::{DependencyKind, ModMetadata};
use super::version::Version;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum ConflictCategory {
    DuplicateId,
    DeclaredIncompatible,
}

#[derive(Debug, Clone, Serialize)]
pub struct Conflict {
    pub category: ConflictCategory,
    pub subject: String,
    pub other: String,
    pub description: String,
}

pub fn detect(mods: &[&ModMetadata]) -> Vec<Conflict> {
    let mut out = duplicate_ids(mods);
    out.extend(declared_incompatibilities(mods));
    out
}

fn duplicate_ids(mods: &[&ModMetadata]) -> Vec<Conflict> {
    let mut by_id: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for m in mods {
        by_id
            .entry(m.id.as_str())
            .or_default()
            .push(m.version.as_str());
    }
    by_id
        .into_iter()
        .filter(|(_, versions)| versions.len() > 1)
        .map(|(id, versions)| Conflict {
            category: ConflictCategory::DuplicateId,
            subject: id.to_owned(),
            other: id.to_owned(),
            description: format!(
                "mod id `{id}` appears {} times (versions {})",
                versions.len(),
                versions.join(", ")
            ),
        })
        .collect()
}

fn declared_incompatibilities(mods: &[&ModMetadata]) -> Vec<Conflict> {
    let index = build_index(mods);
    let mut out = Vec::new();

    for (i, m) in mods.iter().enumerate() {
        for d in m
            .dependencies
            .iter()
            .filter(|d| d.kind == DependencyKind::Incompatible)
        {
            let hits = index
                .get(&d.id)
                .into_iter()
                .flatten()
                .copied()
                .filter(|&p| p != i);
            for p in hits {
                let other = mods[p];
                if d.req.matches(&Version::parse(&other.version)) {
                    out.push(Conflict {
                        category: ConflictCategory::DeclaredIncompatible,
                        subject: m.id.clone(),
                        other: other.id.clone(),
                        description: format!(
                            "{} {} declares it breaks `{}` {}, but {} {} is installed",
                            m.id, m.version, d.id, d.req, other.id, other.version
                        ),
                    });
                }
            }
        }
    }
    out
}
