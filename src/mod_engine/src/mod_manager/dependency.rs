//! Dependency analysis for one loader instance: missing / mismatched dependencies
//! and a load order (with cycle detection).

use std::collections::{BTreeSet, HashMap};

use serde::Serialize;

use super::metadata::common::{DependencyKind, ModMetadata};
use super::version::Version;

#[derive(Debug, Clone, Serialize)]
pub struct DependencyIssue {
    pub mod_id: String,
    pub dep_id: String,
    pub kind: DependencyKind,
    pub required: String,
    /// `None` = not installed at all; `Some(v)` = installed but versions don't match.
    pub found: Option<String>,
}

impl DependencyIssue {
    pub fn describe(&self) -> String {
        match &self.found {
            None => format!(
                "{} needs `{}` {} which is not installed",
                self.mod_id, self.dep_id, self.required
            ),
            Some(f) => format!(
                "{} needs `{}` {} but found {}",
                self.mod_id, self.dep_id, self.required, f
            ),
        }
    }
}

/// id (own or provided) -> indexes of the mods that supply it.
pub(crate) fn build_index(mods: &[&ModMetadata]) -> HashMap<String, Vec<usize>> {
    let mut index: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, m) in mods.iter().enumerate() {
        for id in m.provided_ids() {
            index.entry(id.to_owned()).or_default().push(i);
        }
    }
    index
}

/// Platform ids (minecraft, java, loader) are checked by `compatibility`, not here.
/// Optional dependencies that are simply absent are not issues.
pub fn analyze(mods: &[&ModMetadata]) -> Vec<DependencyIssue> {
    let index = build_index(mods);
    let mut issues = Vec::new();

    for m in mods {
        let wanted = m
            .dependencies
            .iter()
            .filter(|d| d.kind != DependencyKind::Incompatible && !m.loader.is_platform_id(&d.id));

        for d in wanted {
            let found: Vec<&str> = index
                .get(&d.id)
                .into_iter()
                .flatten()
                .map(|&p| mods[p].version.as_str())
                .collect();
            if found.iter().any(|v| d.req.matches(&Version::parse(v))) {
                continue;
            }
            let missing = found.is_empty();
            if missing && d.kind == DependencyKind::Optional {
                continue;
            }
            issues.push(DependencyIssue {
                mod_id: m.id.clone(),
                dep_id: d.id.clone(),
                kind: d.kind,
                required: d.req.to_string(),
                found: (!missing).then(|| found.join(", ")),
            });
        }
    }
    issues
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct LoadOrder {
    pub order: Vec<String>,
    /// Mods that sit in (or behind) a dependency cycle.
    pub cyclic: Vec<String>,
}

/// Kahn's algorithm; ties are broken alphabetically so the order is deterministic.
pub fn load_order(mods: &[&ModMetadata]) -> LoadOrder {
    let index = build_index(mods);
    let n = mods.len();
    let mut indegree = vec![0usize; n];
    let mut dependents: Vec<Vec<usize>> = vec![Vec::new(); n];

    for (i, m) in mods.iter().enumerate() {
        let providers: BTreeSet<usize> = m
            .dependencies
            .iter()
            .filter(|d| d.kind != DependencyKind::Incompatible)
            .flat_map(|d| index.get(&d.id).into_iter().flatten().copied())
            .filter(|&p| p != i)
            .collect();
        indegree[i] = providers.len();
        for p in providers {
            dependents[p].push(i);
        }
    }

    let mut ready: BTreeSet<(String, usize)> = (0..n)
        .filter(|&i| indegree[i] == 0)
        .map(|i| (mods[i].id.clone(), i))
        .collect();
    let mut order = Vec::with_capacity(n);

    while let Some((_, i)) = ready.pop_first() {
        order.push(mods[i].id.clone());
        for &d in &dependents[i] {
            indegree[d] -= 1;
            if indegree[d] == 0 {
                ready.insert((mods[d].id.clone(), d));
            }
        }
    }

    let cyclic = (0..n)
        .filter(|&i| indegree[i] > 0)
        .map(|i| mods[i].id.clone())
        .collect();
    LoadOrder { order, cyclic }
}
