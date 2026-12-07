//! Automatic assignment of every scanned jar to exactly one loader instance.
//!
//! Pipeline:
//!  1. per jar, evaluate each loader candidate (enabled? supports this Minecraft?
//!     platform versions OK?) and pick the best by priority;
//!  2. per loader instance, drop duplicate ids (keep the newest);
//!  3. repeatedly drop mods whose *required* dependencies cannot be satisfied inside
//!     the instance until the set is stable (so failures cascade correctly);
//!  4. compute conflicts, remaining issues and load order for what is left.

use std::collections::{btree_map::Entry, BTreeMap, BTreeSet};
use std::path::PathBuf;

use serde::Serialize;
use thiserror::Error;

use super::compatibility::{check_platform, Environment};
use super::conflict::{self, Conflict};
use super::dependency::{self, DependencyIssue, LoadOrder};
use super::metadata::common::{DependencyKind, LoaderKind, ModMetadata};
use super::scanner::{file_name_of, ScannedMod};
use super::version::{Verdict, Version};

#[derive(Debug, Clone)]
pub struct ResolverConfig {
    /// Used to break ties for jars that support several loaders (first wins).
    pub loader_priority: Vec<LoaderKind>,
    pub enabled_loaders: BTreeSet<LoaderKind>,
}

impl Default for ResolverConfig {
    fn default() -> Self {
        Self {
            loader_priority: LoaderKind::ALL.to_vec(),
            enabled_loaders: LoaderKind::ALL.into_iter().collect(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Error)]
pub enum RejectReason {
    #[error("{loader} is disabled in the resolver configuration")]
    LoaderDisabled { loader: LoaderKind },
    #[error("{loader} cannot run Minecraft {minecraft}")]
    LoaderUnsupported {
        loader: LoaderKind,
        minecraft: String,
    },
    #[error("[{loader}] platform mismatch on `{dependency}`: mod declares {kind:?} {required}, target is {actual}")]
    PlatformMismatch {
        loader: LoaderKind,
        dependency: String,
        kind: DependencyKind,
        required: String,
        actual: String,
    },
    #[error("required dependency `{dependency}` ({required}) is not available")]
    MissingDependency {
        dependency: String,
        required: String,
    },
    #[error("`{dependency}` {required} is required, but only {found} is available")]
    DependencyVersion {
        dependency: String,
        required: String,
        found: String,
    },
    #[error("duplicate mod id `{id}`; kept {kept}")]
    Duplicate { id: String, kept: String },
}

#[derive(Debug, Clone, Serialize)]
pub struct Placement {
    pub path: PathBuf,
    pub meta: ModMetadata,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Rejection {
    pub path: PathBuf,
    pub mod_id: Option<String>,
    pub loader: Option<LoaderKind>,
    pub reasons: Vec<RejectReason>,
}

impl Rejection {
    fn of(p: Placement, reasons: Vec<RejectReason>) -> Self {
        Self {
            path: p.path,
            mod_id: Some(p.meta.id),
            loader: Some(p.meta.loader),
            reasons,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct InstanceResolution {
    pub loader: LoaderKind,
    pub mods: Vec<Placement>,
    pub issues: Vec<DependencyIssue>,
    pub conflicts: Vec<Conflict>,
    pub load_order: LoadOrder,
}

#[derive(Debug, Clone, Serialize)]
pub struct Resolution {
    pub minecraft: String,
    pub instances: BTreeMap<LoaderKind, InstanceResolution>,
    pub rejected: Vec<Rejection>,
}

struct Evaluation<'m> {
    meta: &'m ModMetadata,
    blockers: Vec<RejectReason>,
    warnings: Vec<String>,
}

pub struct Resolver<'a> {
    env: &'a Environment,
    config: ResolverConfig,
}

impl<'a> Resolver<'a> {
    pub fn new(env: &'a Environment, config: ResolverConfig) -> Self {
        Self { env, config }
    }

    pub fn resolve(&self, scanned: &[ScannedMod]) -> Resolution {
        let mut rejected = Vec::new();
        let mut by_loader: BTreeMap<LoaderKind, Vec<Placement>> = BTreeMap::new();

        for s in scanned {
            match self.choose(s) {
                Ok(p) => by_loader.entry(p.meta.loader).or_default().push(p),
                Err(r) => rejected.push(r),
            }
        }

        let instances: BTreeMap<LoaderKind, InstanceResolution> = by_loader
            .into_iter()
            .map(|(loader, list)| {
                let list = dedupe(list, &mut rejected);
                (loader, self.settle(loader, list, &mut rejected))
            })
            .filter(|(_, inst)| !inst.mods.is_empty())
            .collect();

        Resolution {
            minecraft: self.env.minecraft.to_string(),
            instances,
            rejected,
        }
    }

    // ---- step 1

    fn choose(&self, s: &ScannedMod) -> Result<Placement, Rejection> {
        let evals: Vec<Evaluation> = s.candidates.iter().map(|m| self.evaluate(m)).collect();

        let chosen = evals
            .iter()
            .filter(|e| e.blockers.is_empty())
            .min_by_key(|e| self.rank(e.meta.loader))
            .map(|e| Placement {
                path: s.path.clone(),
                meta: e.meta.clone(),
                warnings: e
                    .warnings
                    .iter()
                    .chain(s.warnings.iter())
                    .cloned()
                    .collect(),
            });

        chosen.ok_or_else(move || Rejection {
            path: s.path.clone(),
            mod_id: s.candidates.first().map(|m| m.id.clone()),
            loader: s.candidates.first().map(|m| m.loader),
            reasons: evals.into_iter().flat_map(|e| e.blockers).collect(),
        })
    }

    fn evaluate<'m>(&self, meta: &'m ModMetadata) -> Evaluation<'m> {
        let loader = meta.loader;
        let mut blockers = Vec::new();
        let mut warnings = Vec::new();

        if !self.config.enabled_loaders.contains(&loader) {
            blockers.push(RejectReason::LoaderDisabled { loader });
        }
        if self.env.loader_supports_minecraft(loader) == Verdict::Incompatible {
            blockers.push(RejectReason::LoaderUnsupported {
                loader,
                minecraft: self.env.minecraft.to_string(),
            });
        }
        for check in check_platform(meta, self.env) {
            warnings.extend(check.warning());
            if check.kind.is_violated(check.verdict) {
                blockers.push(RejectReason::PlatformMismatch {
                    loader,
                    dependency: check.dep_id,
                    kind: check.kind,
                    required: check.required,
                    actual: check.actual,
                });
            }
        }
        Evaluation {
            meta,
            blockers,
            warnings,
        }
    }

    fn rank(&self, loader: LoaderKind) -> usize {
        self.config
            .loader_priority
            .iter()
            .position(|&l| l == loader)
            .unwrap_or(usize::MAX)
    }

    // ---- steps 3 + 4

    fn settle(
        &self,
        loader: LoaderKind,
        mut placements: Vec<Placement>,
        rejected: &mut Vec<Rejection>,
    ) -> InstanceResolution {
        loop {
            let blocked = blocked_mods(&placements);
            if blocked.is_empty() {
                break;
            }
            let (gone, kept): (Vec<_>, Vec<_>) = placements
                .into_iter()
                .partition(|p| blocked.contains_key(&p.meta.id));
            rejected.extend(gone.into_iter().map(|p| {
                let reasons = blocked[&p.meta.id].clone();
                Rejection::of(p, reasons)
            }));
            placements = kept;
        }

        let (issues, conflicts, load_order) = {
            let metas: Vec<&ModMetadata> = placements.iter().map(|p| &p.meta).collect();
            (
                dependency::analyze(&metas),
                conflict::detect(&metas),
                dependency::load_order(&metas),
            )
        };
        InstanceResolution {
            loader,
            mods: placements,
            issues,
            conflicts,
            load_order,
        }
    }
}

fn reason_of(issue: DependencyIssue) -> RejectReason {
    match issue.found {
        None => RejectReason::MissingDependency {
            dependency: issue.dep_id,
            required: issue.required,
        },
        Some(found) => RejectReason::DependencyVersion {
            dependency: issue.dep_id,
            required: issue.required,
            found,
        },
    }
}

/// mod id -> reasons, for every mod with an unsatisfied *required* dependency.
fn blocked_mods(placements: &[Placement]) -> BTreeMap<String, Vec<RejectReason>> {
    let metas: Vec<&ModMetadata> = placements.iter().map(|p| &p.meta).collect();
    let mut blocked: BTreeMap<String, Vec<RejectReason>> = BTreeMap::new();
    for issue in dependency::analyze(&metas)
        .into_iter()
        .filter(|i| i.kind == DependencyKind::Required)
    {
        blocked
            .entry(issue.mod_id.clone())
            .or_default()
            .push(reason_of(issue));
    }
    blocked
}

// ---- step 2

fn dedupe(placements: Vec<Placement>, rejected: &mut Vec<Rejection>) -> Vec<Placement> {
    let mut best: BTreeMap<String, Placement> = BTreeMap::new();
    for p in placements {
        match best.entry(p.meta.id.clone()) {
            Entry::Vacant(slot) => {
                slot.insert(p);
            }
            Entry::Occupied(mut slot) => {
                let challenger_wins =
                    Version::parse(&p.meta.version) > Version::parse(&slot.get().meta.version);
                let loser = if challenger_wins { slot.insert(p) } else { p };
                let reason = RejectReason::Duplicate {
                    id: loser.meta.id.clone(),
                    kept: file_name_of(&slot.get().path),
                };
                rejected.push(Rejection::of(loser, vec![reason]));
            }
        }
    }
    best.into_values().collect()
}
