//! Mod & dependency upgrade planning, version-lock enforcement,
//! and pre-update compatibility simulation.

use std::{
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
};

use serde::Serialize;

use super::compatibility::{check_platform, Environment};
use super::conflict::{self, Conflict};
use super::dependency::{self, DependencyIssue, LoadOrder};
use super::dependency_installer::{DependencyInstaller, InstallerConfig, UnresolvedDependency};
use super::metadata::common::{normalize_id, DependencyKind, LoaderKind, ModMetadata};
use super::resolver::{InstanceResolution, Placement, Rejection, Resolver, ResolverConfig};
use super::scanner::ScannedMod;
use super::version::Version;
use super::version_resolver::{
    ConflictSuggestion, LockMode, ModCatalog, ModRelease, VersionLockfile, VersionResolver,
    VersionSelectionPolicy,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Default)]
pub enum BumpScope {
    Patch,
    Minor,
    #[default]
    Any,
}

impl BumpScope {
    pub fn allows(&self, current: &str, candidate: &str) -> bool {
        match self {
            Self::Any => true,
            Self::Minor => numeric_prefix(current, 1) == numeric_prefix(candidate, 1),
            Self::Patch => numeric_prefix(current, 2) == numeric_prefix(candidate, 2),
        }
    }
}

fn numeric_prefix(version: &str, count: usize) -> Option<Vec<u64>> {
    let parts: Vec<u64> = version
        .trim()
        .split(|c: char| !c.is_ascii_digit())
        .filter(|s| !s.is_empty())
        .take(count)
        .filter_map(|s| s.parse::<u64>().ok())
        .collect();
    (parts.len() == count).then_some(parts)
}

#[derive(Debug, Clone)]
pub struct UpgradePolicy {
    pub allow_prerelease: bool,
    pub max_bump: BumpScope,
    pub include_transitive_deps: bool,
    pub allow_downgrade_for_compat: bool,
    pub lock_mode: LockMode,
    /// Optional subset of mod IDs to consider for upgrade; empty = consider all installed mods.
    pub target_mods: BTreeSet<String>,
}

impl Default for UpgradePolicy {
    fn default() -> Self {
        Self {
            allow_prerelease: false,
            max_bump: BumpScope::Any,
            include_transitive_deps: true,
            allow_downgrade_for_compat: false,
            lock_mode: LockMode::Strict,
            target_mods: BTreeSet::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum PlannedActionKind {
    Install,
    Upgrade,
    Downgrade,
    KeepLocked,
    UpToDate,
}

impl PlannedActionKind {
    pub fn modifies_disk(self) -> bool {
        matches!(self, Self::Install | Self::Upgrade | Self::Downgrade)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct PlannedModChange {
    pub mod_id: String,
    pub loader: LoaderKind,
    pub action: PlannedActionKind,
    pub current_version: Option<String>,
    pub current_path: Option<PathBuf>,
    pub target_release: Option<ModRelease>,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct PreUpdateSimulation {
    pub passed: bool,
    pub platform_errors: Vec<String>,
    pub dependency_issues: Vec<DependencyIssue>,
    pub conflicts: Vec<Conflict>,
    pub load_order: LoadOrder,
    pub rejected_by_resolver: Vec<Rejection>,
    pub new_issues_compared_to_baseline: Vec<String>,
    pub suggestions: Vec<ConflictSuggestion>,
}

impl PreUpdateSimulation {
    pub fn summary(&self) -> String {
        if self.passed {
            format!(
                "simulation passed: {} mod(s) in load order, 0 conflicts, 0 dependency issues",
                self.load_order.order.len()
            )
        } else {
            format!(
                "simulation failed: {} platform error(s), {} dependency issue(s), {} conflict(s), {} resolver rejection(s)",
                self.platform_errors.len(),
                self.dependency_issues.len(),
                self.conflicts.len(),
                self.rejected_by_resolver.len()
            )
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct UpdatePlan {
    pub loader: LoaderKind,
    pub minecraft: String,
    pub changes: Vec<PlannedModChange>,
    pub skipped_locked: Vec<PlannedModChange>,
    pub up_to_date: Vec<String>,
    pub unresolved_dependencies: Vec<UnresolvedDependency>,
    pub simulation: PreUpdateSimulation,
}

impl UpdatePlan {
    pub fn actionable_changes(&self) -> Vec<&PlannedModChange> {
        self.changes
            .iter()
            .filter(|c| c.action.modifies_disk())
            .collect()
    }

    pub fn is_safe_to_execute(&self) -> bool {
        self.simulation.passed && self.unresolved_dependencies.is_empty()
    }
}

pub struct UpdatePlanner;

impl UpdatePlanner {
    pub fn plan_instance_updates(
        instance: &InstanceResolution,
        env: &Environment,
        catalog: &dyn ModCatalog,
        lockfile: &VersionLockfile,
        policy: &UpgradePolicy,
    ) -> UpdatePlan {
        Self::plan_updates(
            instance.loader,
            &instance.mods,
            env,
            catalog,
            lockfile,
            policy,
        )
    }

    pub fn plan_updates(
        loader: LoaderKind,
        installed: &[Placement],
        env: &Environment,
        catalog: &dyn ModCatalog,
        lockfile: &VersionLockfile,
        policy: &UpgradePolicy,
    ) -> UpdatePlan {
        let installed_for_loader: Vec<Placement> = installed
            .iter()
            .filter(|p| p.meta.loader == loader)
            .cloned()
            .collect();

        let installed_metas: Vec<ModMetadata> = installed_for_loader
            .iter()
            .map(|p| p.meta.clone())
            .collect();
        let installed_refs: Vec<&ModMetadata> = installed_metas.iter().collect();

        let mut changes = Vec::new();
        let mut skipped_locked = Vec::new();
        let mut up_to_date = Vec::new();
        let mut planned_by_id: BTreeMap<String, PlannedModChange> = BTreeMap::new();

        let selection_policy = VersionSelectionPolicy {
            allow_prerelease: policy.allow_prerelease,
            lock_mode: policy.lock_mode,
            prefer_newest: true,
        };

        for placement in &installed_for_loader {
            let mod_id = &placement.meta.id;
            if !policy.target_mods.is_empty()
                && !policy
                    .target_mods
                    .iter()
                    .any(|t| normalize_id(t) == *mod_id)
            {
                continue;
            }

            if policy.lock_mode == LockMode::Strict {
                if let Some(lock) = lockfile.get(mod_id, loader) {
                    if Version::parse(&lock.pinned_version)
                        == Version::parse(&placement.meta.version)
                    {
                        skipped_locked.push(PlannedModChange {
                            mod_id: mod_id.clone(),
                            loader,
                            action: PlannedActionKind::KeepLocked,
                            current_version: Some(placement.meta.version.clone()),
                            current_path: Some(placement.path.clone()),
                            target_release: None,
                            reason: lock
                                .reason
                                .clone()
                                .unwrap_or_else(|| format!("pinned at {}", lock.pinned_version)),
                        });
                        continue;
                    }
                }
            }

            let candidates = match catalog.find_releases(mod_id, loader) {
                Ok(c) => c,
                Err(_) => continue,
            };

            let current_ver = Version::parse(&placement.meta.version);
            let scoped_candidates: Vec<ModRelease> = candidates
                .into_iter()
                .filter(|r| {
                    let cand_ver = r.parsed_version();
                    match cand_ver.cmp(&current_ver) {
                        Ordering::Greater => {
                            policy.max_bump.allows(&placement.meta.version, &r.version)
                        }
                        Ordering::Equal => true,
                        Ordering::Less => policy.allow_downgrade_for_compat,
                    }
                })
                .collect();

            // Gather constraints on this mod from all other installed mods so we don't pick
            // an update that immediately breaks another installed mod's dependency constraint.
            let mut reverse_reqs = Vec::new();
            for other in &installed_metas {
                if other.id == *mod_id {
                    continue;
                }
                for d in &other.dependencies {
                    if d.kind != DependencyKind::Incompatible
                        && placement.meta.provided_ids().any(|pid| pid == d.id)
                    {
                        reverse_reqs.push(&d.req);
                    }
                }
            }

            let others_refs: Vec<&ModMetadata> = installed_refs
                .iter()
                .copied()
                .filter(|m| m.id != *mod_id)
                .collect();

            let best = VersionResolver::select_best_version(
                mod_id,
                loader,
                &reverse_reqs,
                &scoped_candidates,
                env,
                &others_refs,
                Some(lockfile),
                &selection_policy,
            );

            match best {
                Ok(Some(target)) => {
                    let target_ver = target.parsed_version();
                    match target_ver.cmp(&current_ver) {
                        Ordering::Greater => {
                            let change = PlannedModChange {
                                mod_id: mod_id.clone(),
                                loader,
                                action: PlannedActionKind::Upgrade,
                                current_version: Some(placement.meta.version.clone()),
                                current_path: Some(placement.path.clone()),
                                target_release: Some(target),
                                reason: "newer compatible release available".to_owned(),
                            };
                            planned_by_id.insert(mod_id.clone(), change);
                        }
                        Ordering::Less => {
                            let change = PlannedModChange {
                                mod_id: mod_id.clone(),
                                loader,
                                action: PlannedActionKind::Downgrade,
                                current_version: Some(placement.meta.version.clone()),
                                current_path: Some(placement.path.clone()),
                                target_release: Some(target),
                                reason: "downgraded for environment or dependency compatibility"
                                    .to_owned(),
                            };
                            planned_by_id.insert(mod_id.clone(), change);
                        }
                        Ordering::Equal => {
                            up_to_date.push(mod_id.clone());
                        }
                    }
                }
                Ok(None) => {
                    up_to_date.push(mod_id.clone());
                }
                Err(_) => {
                    if let Some(lock) = lockfile.get(mod_id, loader) {
                        skipped_locked.push(PlannedModChange {
                            mod_id: mod_id.clone(),
                            loader,
                            action: PlannedActionKind::KeepLocked,
                            current_version: Some(placement.meta.version.clone()),
                            current_path: Some(placement.path.clone()),
                            target_release: None,
                            reason: format!(
                                "strict lock at {} could not be updated",
                                lock.pinned_version
                            ),
                        });
                    }
                }
            }
        }

        // Resolve transitive / newly missing dependencies caused by candidate upgrades.
        let mut unresolved_dependencies = Vec::new();
        if policy.include_transitive_deps {
            let virtual_placements =
                apply_changes_to_placements(&installed_for_loader, &planned_by_id);
            let installer = DependencyInstaller::new(InstallerConfig {
                include_optional: false,
                max_depth: 16,
                selection: selection_policy,
            });
            let dep_plan =
                installer.plan_missing(loader, &virtual_placements, env, catalog, Some(lockfile));
            unresolved_dependencies = dep_plan.unresolved;

            for resolved in dep_plan.to_install {
                let dep_id = resolved.release.id.clone();
                if planned_by_id.contains_key(&dep_id) {
                    continue;
                }
                let existing = installed_for_loader.iter().find(|p| p.meta.id == dep_id);
                let action = match existing {
                    None => PlannedActionKind::Install,
                    Some(prev) => {
                        if resolved.release.parsed_version() < Version::parse(&prev.meta.version) {
                            PlannedActionKind::Downgrade
                        } else {
                            PlannedActionKind::Upgrade
                        }
                    }
                };
                changes.push(PlannedModChange {
                    mod_id: dep_id.clone(),
                    loader,
                    action,
                    current_version: existing.map(|p| p.meta.version.clone()),
                    current_path: existing.map(|p| p.path.clone()),
                    target_release: Some(resolved.release),
                    reason: format!("required by {}", resolved.required_by.join(", ")),
                });
            }
        }

        changes.extend(planned_by_id.into_values());

        let simulation = Self::simulate_update(
            loader,
            &installed_for_loader,
            &changes,
            env,
            catalog,
            lockfile,
        );

        UpdatePlan {
            loader,
            minecraft: env.minecraft.to_string(),
            changes,
            skipped_locked,
            up_to_date,
            unresolved_dependencies,
            simulation,
        }
    }

    /// Simulates the post-update mod set in memory before modifying any files on disk,
    /// running platform checks, dependency analysis, conflict detection, load-order sorting,
    /// and the full `Resolver` pipeline.
    pub fn simulate_update(
        loader: LoaderKind,
        installed: &[Placement],
        changes: &[PlannedModChange],
        env: &Environment,
        catalog: &dyn ModCatalog,
        lockfile: &VersionLockfile,
    ) -> PreUpdateSimulation {
        let baseline_metas: Vec<ModMetadata> = installed.iter().map(|p| p.meta.clone()).collect();
        let baseline_refs: Vec<&ModMetadata> = baseline_metas.iter().collect();
        let baseline_issues: BTreeSet<String> = dependency::analyze(&baseline_refs)
            .into_iter()
            .map(|i| i.describe())
            .collect();
        let baseline_conflicts: BTreeSet<String> = conflict::detect(&baseline_refs)
            .into_iter()
            .map(|c| c.description)
            .collect();

        let mut by_id: BTreeMap<String, Placement> = installed
            .iter()
            .map(|p| (p.meta.id.clone(), p.clone()))
            .collect();

        for change in changes {
            if !change.action.modifies_disk() {
                continue;
            }
            if let Some(release) = &change.target_release {
                let simulated_path = change
                    .current_path
                    .as_ref()
                    .and_then(|p| p.parent().map(|dir| dir.join(&release.file_name)))
                    .unwrap_or_else(|| PathBuf::from(&release.file_name));
                by_id.insert(
                    release.id.clone(),
                    Placement {
                        path: simulated_path,
                        meta: release.to_metadata(),
                        warnings: Vec::new(),
                    },
                );
            }
        }

        let simulated_placements: Vec<Placement> = by_id.into_values().collect();
        let simulated_metas: Vec<ModMetadata> = simulated_placements
            .iter()
            .map(|p| p.meta.clone())
            .collect();
        let simulated_refs: Vec<&ModMetadata> = simulated_metas.iter().collect();

        let mut platform_errors = Vec::new();
        for meta in &simulated_metas {
            for check in check_platform(meta, env) {
                if check.kind.is_violated(check.verdict) {
                    platform_errors.push(format!(
                        "{} {} incompatible with `{}` (requires {}, target {})",
                        meta.id, meta.version, check.dep_id, check.required, check.actual
                    ));
                }
            }
        }

        let dependency_issues = dependency::analyze(&simulated_refs);
        let conflicts = conflict::detect(&simulated_refs);
        let load_order = dependency::load_order(&simulated_refs);

        // Run the full Resolver pipeline against virtual ScannedMods
        let simulated_scanned: Vec<ScannedMod> = simulated_placements
            .iter()
            .map(|p| ScannedMod {
                path: p.path.clone(),
                candidates: vec![p.meta.clone()],
                warnings: Vec::new(),
            })
            .collect();
        let mut cfg = ResolverConfig::default();
        cfg.enabled_loaders.clear();
        cfg.enabled_loaders.insert(loader);
        let resolution = Resolver::new(env, cfg).resolve(&simulated_scanned);

        let mut new_issues_compared_to_baseline = Vec::new();
        for issue in &dependency_issues {
            let desc = issue.describe();
            if !baseline_issues.contains(&desc) {
                new_issues_compared_to_baseline.push(desc);
            }
        }
        for c in &conflicts {
            if !baseline_conflicts.contains(&c.description) {
                new_issues_compared_to_baseline.push(c.description.clone());
            }
        }

        let passed = platform_errors.is_empty()
            && dependency_issues.is_empty()
            && conflicts.is_empty()
            && load_order.cyclic.is_empty()
            && resolution.rejected.is_empty();

        let suggestions = if passed {
            Vec::new()
        } else {
            VersionResolver::suggest_conflict_resolutions(
                &simulated_refs,
                env,
                catalog,
                Some(lockfile),
            )
        };

        PreUpdateSimulation {
            passed,
            platform_errors,
            dependency_issues,
            conflicts,
            load_order,
            rejected_by_resolver: resolution.rejected,
            new_issues_compared_to_baseline,
            suggestions,
        }
    }
}

fn apply_changes_to_placements(
    installed: &[Placement],
    planned: &BTreeMap<String, PlannedModChange>,
) -> Vec<Placement> {
    let mut out = Vec::with_capacity(installed.len());
    for p in installed {
        if let Some(change) = planned.get(&p.meta.id) {
            if let Some(release) = &change.target_release {
                out.push(Placement {
                    path: p.path.clone(),
                    meta: release.to_metadata(),
                    warnings: Vec::new(),
                });
                continue;
            }
        }
        out.push(p.clone());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::super::metadata::common::Dependency;
    use super::super::version::VersionReq;
    use super::super::version_resolver::{InMemoryCatalog, VersionLock};
    use super::*;

    fn env_1201() -> Environment {
        Environment::new("1.20.1")
            .with_java("17")
            .with_loader(LoaderKind::Fabric, "0.15.11")
    }

    fn placement(meta: ModMetadata, file: &str) -> Placement {
        Placement {
            path: PathBuf::from(file),
            meta,
            warnings: Vec::new(),
        }
    }

    #[test]
    fn plans_upgrades_respecting_locks_bump_scope_and_transitive_deps() {
        let env = env_1201();
        let mut catalog = InMemoryCatalog::new();
        catalog.add_releases(vec![
            ModRelease::new(LoaderKind::Fabric, "sodium", "0.5.5")
                .with_minecraft_versions(["1.20.1"]),
            ModRelease::new(LoaderKind::Fabric, "sodium", "0.5.8")
                .with_minecraft_versions(["1.20.1"])
                .with_dependency(Dependency::new(
                    "fabric-api",
                    DependencyKind::Required,
                    VersionReq::parse_fabric(&[">=0.92.0"]),
                )),
            ModRelease::new(LoaderKind::Fabric, "sodium", "0.6.0")
                .with_minecraft_versions(["1.20.1"]),
            ModRelease::new(LoaderKind::Fabric, "fabric-api", "0.92.2")
                .with_minecraft_versions(["1.20.1"]),
            ModRelease::new(LoaderKind::Fabric, "iris", "1.7.0")
                .with_minecraft_versions(["1.20.1"]),
        ]);

        let installed = vec![
            placement(
                ModMetadata::new(LoaderKind::Fabric, "sodium", None, "0.5.3".into()),
                "mods/sodium-0.5.3.jar",
            ),
            placement(
                ModMetadata::new(LoaderKind::Fabric, "fabric-api", None, "0.90.0".into()),
                "mods/fabric-api-0.90.0.jar",
            ),
            placement(
                ModMetadata::new(LoaderKind::Fabric, "iris", None, "1.6.11".into()),
                "mods/iris-1.6.11.jar",
            ),
        ];

        let mut lockfile = VersionLockfile::default();
        lockfile.lock(VersionLock::new("iris", "1.6.11").with_reason("keep stable shaders"));

        let policy = UpgradePolicy {
            max_bump: BumpScope::Patch,
            ..UpgradePolicy::default()
        };

        let plan = UpdatePlanner::plan_updates(
            LoaderKind::Fabric,
            &installed,
            &env,
            &catalog,
            &lockfile,
            &policy,
        );

        assert!(plan.is_safe_to_execute(), "{}", plan.simulation.summary());
        assert_eq!(plan.skipped_locked.len(), 1);
        assert_eq!(plan.skipped_locked[0].mod_id, "iris");

        let sodium_change = plan.changes.iter().find(|c| c.mod_id == "sodium").unwrap();
        assert_eq!(sodium_change.action, PlannedActionKind::Upgrade);
        assert_eq!(
            sodium_change.target_release.as_ref().unwrap().version,
            "0.5.8"
        );

        let api_change = plan
            .changes
            .iter()
            .find(|c| c.mod_id == "fabric-api")
            .unwrap();
        assert_eq!(api_change.action, PlannedActionKind::Upgrade);
        assert_eq!(
            api_change.target_release.as_ref().unwrap().version,
            "0.92.2"
        );
    }

    #[test]
    fn simulation_catches_incompatibility_introduced_by_upgrade() {
        let env = env_1201();
        let mut catalog = InMemoryCatalog::new();
        catalog.add_releases(vec![ModRelease::new(LoaderKind::Fabric, "mod-a", "2.0.0")
            .with_minecraft_versions(["1.20.1"])
            .with_dependency(Dependency::new(
                "mod-b",
                DependencyKind::Incompatible,
                VersionReq::parse_fabric(&["<2.0.0"]),
            ))]);

        let installed = vec![
            placement(
                ModMetadata::new(LoaderKind::Fabric, "mod-a", None, "1.0.0".into()),
                "mods/mod-a-1.0.0.jar",
            ),
            placement(
                ModMetadata::new(LoaderKind::Fabric, "mod-b", None, "1.0.0".into()),
                "mods/mod-b-1.0.0.jar",
            ),
        ];

        let manual_changes = vec![PlannedModChange {
            mod_id: "mod-a".to_owned(),
            loader: LoaderKind::Fabric,
            action: PlannedActionKind::Upgrade,
            current_version: Some("1.0.0".to_owned()),
            current_path: Some(PathBuf::from("mods/mod-a-1.0.0.jar")),
            target_release: Some(
                catalog.find_releases("mod-a", LoaderKind::Fabric).unwrap()[0].clone(),
            ),
            reason: "forced upgrade".to_owned(),
        }];

        let sim = UpdatePlanner::simulate_update(
            LoaderKind::Fabric,
            &installed,
            &manual_changes,
            &env,
            &catalog,
            &VersionLockfile::default(),
        );
        assert!(!sim.passed);
        assert!(!sim.conflicts.is_empty());
        assert!(!sim.suggestions.is_empty());
    }
}
