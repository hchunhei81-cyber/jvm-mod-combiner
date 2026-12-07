//! Dynamic version resolution, version locking, compatibility checks,
//! and conflict resolution suggestions.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::Path,
};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::compatibility::{check_platform, Environment};
use super::conflict::{self, ConflictCategory};
use super::dependency;
use super::metadata::common::{normalize_id, Dependency, DependencyKind, LoaderKind, ModMetadata};
use super::version::{McVersion, Verdict, Version, VersionReq};

#[derive(Debug, Error)]
pub enum ResolutionError {
    #[error("catalog lookup failed: {0}")]
    Catalog(String),
    #[error("lockfile io error: {0}")]
    LockfileIo(#[from] io::Error),
    #[error("invalid lockfile json: {0}")]
    LockfileJson(#[from] serde_json::Error),
    #[error("strict version lock on `{mod_id}` ({pinned}) cannot be satisfied: {reason}")]
    LockViolation {
        mod_id: String,
        pinned: String,
        reason: String,
    },
}

// ------------------------------------------------------------------ Lockfile

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum LockMode {
    /// Locked mods must remain at their pinned version; upgrades/conflicts fail rather than override.
    #[default]
    Strict,
    /// Prefer the pinned version if it satisfies constraints, otherwise fall back to compatible versions.
    Prefer,
    /// Ignore locks when resolving versions.
    Ignore,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VersionLock {
    pub mod_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loader: Option<LoaderKind>,
    pub pinned_version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl VersionLock {
    pub fn new(mod_id: &str, pinned_version: &str) -> Self {
        Self {
            mod_id: normalize_id(mod_id),
            loader: None,
            pinned_version: pinned_version.trim().to_owned(),
            sha256: None,
            reason: None,
        }
    }

    pub fn with_loader(mut self, loader: LoaderKind) -> Self {
        self.loader = Some(loader);
        self
    }

    pub fn with_sha256(mut self, sha256: impl Into<String>) -> Self {
        self.sha256 = Some(sha256.into());
        self
    }

    pub fn with_reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }

    pub fn matches_release(&self, release: &ModRelease) -> bool {
        if let Some(loader) = self.loader {
            if loader != release.loader {
                return false;
            }
        }
        if Version::parse(&self.pinned_version) != release.parsed_version() {
            return false;
        }
        match (&self.sha256, &release.sha256) {
            (Some(expected), Some(actual)) => expected.eq_ignore_ascii_case(actual),
            _ => true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VersionLockfile {
    pub schema_version: u32,
    pub locks: BTreeMap<String, VersionLock>,
}

impl Default for VersionLockfile {
    fn default() -> Self {
        Self {
            schema_version: 1,
            locks: BTreeMap::new(),
        }
    }
}

impl VersionLockfile {
    pub fn load(path: &Path) -> Result<Self, ResolutionError> {
        let content = fs::read_to_string(path)?;
        Ok(serde_json::from_str(&content)?)
    }

    pub fn save(&self, path: &Path) -> Result<(), ResolutionError> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        fs::write(path, serde_json::to_string_pretty(self)?)?;
        Ok(())
    }

    pub fn lock(&mut self, entry: VersionLock) {
        let key = normalize_id(&entry.mod_id);
        self.locks.insert(key, entry);
    }

    pub fn unlock(&mut self, mod_id: &str) -> Option<VersionLock> {
        self.locks.remove(&normalize_id(mod_id))
    }

    pub fn get(&self, mod_id: &str, loader: LoaderKind) -> Option<&VersionLock> {
        let key = normalize_id(mod_id);
        self.locks
            .get(&key)
            .filter(|lock| lock.loader.is_none_or(|l| l == loader))
    }

    pub fn is_locked(&self, mod_id: &str, loader: LoaderKind) -> bool {
        self.get(mod_id, loader).is_some()
    }
}

// ------------------------------------------------------------------ Catalog

#[derive(Debug, Clone, Serialize)]
pub struct ModRelease {
    pub id: String,
    pub name: String,
    pub loader: LoaderKind,
    pub version: String,
    pub minecraft_versions: Vec<String>,
    pub provides: Vec<String>,
    pub dependencies: Vec<Dependency>,
    pub download_url: String,
    pub file_name: String,
    pub sha256: Option<String>,
    pub size_bytes: Option<u64>,
    pub prerelease: bool,
}

impl ModRelease {
    pub fn new(loader: LoaderKind, id: &str, version: &str) -> Self {
        let id = normalize_id(id);
        let version = version.trim().to_owned();
        let file_name = format!("{id}-{version}.jar");
        Self {
            id: id.clone(),
            name: id,
            loader,
            version,
            minecraft_versions: Vec::new(),
            provides: Vec::new(),
            dependencies: Vec::new(),
            download_url: String::new(),
            file_name,
            sha256: None,
            size_bytes: None,
            prerelease: false,
        }
    }

    pub fn with_name(mut self, name: impl Into<String>) -> Self {
        self.name = name.into();
        self
    }

    pub fn with_minecraft_versions<S: Into<String>>(
        mut self,
        versions: impl IntoIterator<Item = S>,
    ) -> Self {
        self.minecraft_versions = versions.into_iter().map(Into::into).collect();
        self
    }

    pub fn with_provides<S: Into<String>>(mut self, provides: impl IntoIterator<Item = S>) -> Self {
        self.provides = provides
            .into_iter()
            .map(|p| normalize_id(&p.into()))
            .collect();
        self
    }

    pub fn with_dependencies(mut self, deps: Vec<Dependency>) -> Self {
        self.dependencies = deps;
        self
    }

    pub fn with_dependency(mut self, dep: Dependency) -> Self {
        self.dependencies.push(dep);
        self
    }

    pub fn with_download(mut self, url: impl Into<String>, file_name: impl Into<String>) -> Self {
        self.download_url = url.into();
        self.file_name = file_name.into();
        self
    }

    pub fn with_sha256(mut self, sha256: impl Into<String>) -> Self {
        self.sha256 = Some(sha256.into());
        self
    }

    pub fn with_size_bytes(mut self, size_bytes: u64) -> Self {
        self.size_bytes = Some(size_bytes);
        self
    }

    pub fn with_prerelease(mut self, prerelease: bool) -> Self {
        self.prerelease = prerelease;
        self
    }

    pub fn parsed_version(&self) -> Version {
        Version::parse(&self.version)
    }

    pub fn provided_ids(&self) -> impl Iterator<Item = &str> {
        std::iter::once(self.id.as_str()).chain(self.provides.iter().map(String::as_str))
    }

    pub fn to_metadata(&self) -> ModMetadata {
        let mut deps = self.dependencies.clone();
        if !self.minecraft_versions.is_empty() && !deps.iter().any(|d| d.id == "minecraft") {
            deps.push(Dependency::new(
                "minecraft",
                DependencyKind::Required,
                VersionReq::parse_fabric(&self.minecraft_versions),
            ));
        }
        ModMetadata::new(
            self.loader,
            &self.id,
            Some(self.name.clone()),
            self.version.clone(),
        )
        .with_provides(self.provides.clone())
        .with_dependencies(deps)
    }
}

/// Abstract repository of available mod releases (e.g. Modrinth, CurseForge, or local index).
pub trait ModCatalog: Sync {
    fn find_releases(
        &self,
        mod_id: &str,
        loader: LoaderKind,
    ) -> Result<Vec<ModRelease>, ResolutionError>;

    fn search_by_provided_id(
        &self,
        dep_id: &str,
        loader: LoaderKind,
    ) -> Result<Vec<ModRelease>, ResolutionError> {
        self.find_releases(dep_id, loader)
    }
}

/// In-memory catalog useful for offline registries, manifest indexes, and tests.
#[derive(Debug, Default, Clone)]
pub struct InMemoryCatalog {
    releases: Vec<ModRelease>,
}

impl InMemoryCatalog {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn from_releases(releases: Vec<ModRelease>) -> Self {
        Self { releases }
    }

    pub fn add_release(&mut self, release: ModRelease) {
        self.releases.push(release);
    }

    pub fn add_releases(&mut self, releases: impl IntoIterator<Item = ModRelease>) {
        self.releases.extend(releases);
    }
}

impl ModCatalog for InMemoryCatalog {
    fn find_releases(
        &self,
        mod_id: &str,
        loader: LoaderKind,
    ) -> Result<Vec<ModRelease>, ResolutionError> {
        let target = normalize_id(mod_id);
        Ok(self
            .releases
            .iter()
            .filter(|r| r.loader == loader && r.id == target)
            .cloned()
            .collect())
    }

    fn search_by_provided_id(
        &self,
        dep_id: &str,
        loader: LoaderKind,
    ) -> Result<Vec<ModRelease>, ResolutionError> {
        let target = normalize_id(dep_id);
        Ok(self
            .releases
            .iter()
            .filter(|r| r.loader == loader && r.provided_ids().any(|id| id == target))
            .cloned()
            .collect())
    }
}

// ------------------------------------------------------------------ Resolution

#[derive(Debug, Clone)]
pub struct VersionSelectionPolicy {
    pub allow_prerelease: bool,
    pub lock_mode: LockMode,
    /// When true, picks the highest compatible version; when false, picks the minimal compatible version.
    pub prefer_newest: bool,
}

impl Default for VersionSelectionPolicy {
    fn default() -> Self {
        Self {
            allow_prerelease: false,
            lock_mode: LockMode::Strict,
            prefer_newest: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompatibilityStatus {
    Compatible,
    Incompatible(Vec<String>),
}

impl CompatibilityStatus {
    pub fn is_compatible(&self) -> bool {
        matches!(self, Self::Compatible)
    }
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub enum ConflictSuggestionKind {
    InstallMissing {
        mod_id: String,
        suggested_version: Option<String>,
        required_by: String,
    },
    UpgradeMod {
        mod_id: String,
        from_version: String,
        to_version: String,
    },
    DowngradeMod {
        mod_id: String,
        from_version: String,
        to_version: String,
    },
    RemoveIncompatible {
        mod_id: String,
        conflicts_with: String,
    },
    RelaxLock {
        mod_id: String,
        locked_version: String,
        needed_requirement: String,
    },
    SwitchLoaderOrMcVersion {
        mod_id: String,
        detail: String,
    },
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ConflictSuggestion {
    pub kind: ConflictSuggestionKind,
    pub message: String,
}

pub struct VersionResolver;

impl VersionResolver {
    /// Checks whether a candidate release is compatible with the target platform environment
    /// and does not violate declared incompatibilities against currently installed/selected mods.
    pub fn check_release_compatibility(
        release: &ModRelease,
        env: &Environment,
        existing_mods: &[&ModMetadata],
    ) -> CompatibilityStatus {
        let mut reasons = Vec::new();

        if env.loader_supports_minecraft(release.loader) == Verdict::Incompatible {
            reasons.push(format!(
                "loader {} does not support Minecraft {}",
                release.loader, env.minecraft
            ));
        }

        if !release.minecraft_versions.is_empty() {
            let mc_req = VersionReq::parse_fabric(&release.minecraft_versions);
            let mc_verdict = match &env.minecraft {
                McVersion::Release(_) => env.minecraft.matches(&mc_req),
                McVersion::Unordered(raw) => {
                    Verdict::from_bool(release.minecraft_versions.iter().any(|v| v.trim() == raw))
                }
            };
            if mc_verdict == Verdict::Incompatible {
                reasons.push(format!(
                    "{} {} targets Minecraft [{}], incompatible with {}",
                    release.id,
                    release.version,
                    release.minecraft_versions.join(", "),
                    env.minecraft
                ));
            }
        }

        let meta = release.to_metadata();
        for check in check_platform(&meta, env) {
            if check.kind.is_violated(check.verdict) {
                reasons.push(format!(
                    "{} {} platform mismatch on `{}`: requires {} but target is {}",
                    release.id, release.version, check.dep_id, check.required, check.actual
                ));
            }
        }

        let release_ver = release.parsed_version();
        for other in existing_mods {
            if other.id == release.id {
                continue;
            }
            let other_ver = Version::parse(&other.version);

            for dep in release
                .dependencies
                .iter()
                .filter(|d| d.kind == DependencyKind::Incompatible)
            {
                if other.provided_ids().any(|pid| pid == dep.id) && dep.req.matches(&other_ver) {
                    reasons.push(format!(
                        "{} {} declares incompatibility with `{}` {} (installed {})",
                        release.id, release.version, dep.id, dep.req, other.version
                    ));
                }
            }

            for dep in other
                .dependencies
                .iter()
                .filter(|d| d.kind == DependencyKind::Incompatible)
            {
                if release.provided_ids().any(|pid| pid == dep.id) && dep.req.matches(&release_ver)
                {
                    reasons.push(format!(
                        "installed {} {} declares incompatibility with `{}` {} (candidate {})",
                        other.id, other.version, dep.id, dep.req, release.version
                    ));
                }
            }
        }

        if reasons.is_empty() {
            CompatibilityStatus::Compatible
        } else {
            CompatibilityStatus::Incompatible(reasons)
        }
    }

    /// Selects the best release matching all `constraints`, platform `env`, `existing_mods`,
    /// and any version pin in `lockfile`.
    pub fn select_best_version(
        mod_id: &str,
        loader: LoaderKind,
        constraints: &[&VersionReq],
        candidates: &[ModRelease],
        env: &Environment,
        existing_mods: &[&ModMetadata],
        lockfile: Option<&VersionLockfile>,
        policy: &VersionSelectionPolicy,
    ) -> Result<Option<ModRelease>, ResolutionError> {
        let active_lock = match policy.lock_mode {
            LockMode::Ignore => None,
            LockMode::Strict | LockMode::Prefer => lockfile.and_then(|lf| lf.get(mod_id, loader)),
        };

        let mut compatible: Vec<&ModRelease> = candidates
            .iter()
            .filter(|r| r.loader == loader)
            .filter(|r| {
                policy.allow_prerelease
                    || !r.prerelease
                    || active_lock.is_some_and(|l| l.matches_release(r))
            })
            .filter(|r| {
                let ver = r.parsed_version();
                constraints.iter().all(|req| req.matches(&ver))
            })
            .filter(|r| Self::check_release_compatibility(r, env, existing_mods).is_compatible())
            .collect();

        compatible.sort_by(|a, b| {
            let ord = a.parsed_version().cmp(&b.parsed_version());
            if policy.prefer_newest {
                ord.reverse()
            } else {
                ord
            }
        });

        if let Some(lock) = active_lock {
            if let Some(locked_match) = compatible.iter().find(|r| lock.matches_release(r)) {
                return Ok(Some((*locked_match).clone()));
            }
            if policy.lock_mode == LockMode::Strict {
                return Err(ResolutionError::LockViolation {
                    mod_id: normalize_id(mod_id),
                    pinned: lock.pinned_version.clone(),
                    reason: "no compatible release matches pinned version and all constraints"
                        .to_owned(),
                });
            }
        }

        Ok(compatible.into_iter().next().cloned())
    }

    /// Inspects dependencies, conflicts, platform checks, and locks to produce actionable
    /// conflict resolution suggestions using the catalog.
    pub fn suggest_conflict_resolutions(
        installed: &[&ModMetadata],
        env: &Environment,
        catalog: &dyn ModCatalog,
        lockfile: Option<&VersionLockfile>,
    ) -> Vec<ConflictSuggestion> {
        let mut suggestions = Vec::new();
        let mut seen_messages = BTreeSet::new();

        let mut push_unique = |suggestion: ConflictSuggestion| {
            if seen_messages.insert(suggestion.message.clone()) {
                suggestions.push(suggestion);
            }
        };

        // 1. Analyze existing conflicts (duplicate IDs & declared incompatibilities)
        for c in conflict::detect(installed) {
            match c.category {
                ConflictCategory::DuplicateId => {
                    push_unique(ConflictSuggestion {
                        kind: ConflictSuggestionKind::RemoveIncompatible {
                            mod_id: c.subject.clone(),
                            conflicts_with: c.other.clone(),
                        },
                        message: format!(
                            "Remove duplicate JARs for `{}` and keep only one compatible version",
                            c.subject
                        ),
                    });
                }
                ConflictCategory::DeclaredIncompatible => {
                    let resolved_by_upgrade = Self::try_find_non_conflicting_release(
                        &c.other, installed, env, catalog, lockfile,
                    );
                    if let Some((from_v, to_v)) = resolved_by_upgrade {
                        let cmp = Version::parse(&to_v).cmp(&Version::parse(&from_v));
                        if cmp == std::cmp::Ordering::Greater {
                            push_unique(ConflictSuggestion {
                                kind: ConflictSuggestionKind::UpgradeMod {
                                    mod_id: c.other.clone(),
                                    from_version: from_v.clone(),
                                    to_version: to_v.clone(),
                                },
                                message: format!(
                                    "Upgrade `{}` from {} to {} to resolve incompatibility with `{}`",
                                    c.other, from_v, to_v, c.subject
                                ),
                            });
                        } else {
                            push_unique(ConflictSuggestion {
                                kind: ConflictSuggestionKind::DowngradeMod {
                                    mod_id: c.other.clone(),
                                    from_version: from_v.clone(),
                                    to_version: to_v.clone(),
                                },
                                message: format!(
                                    "Downgrade `{}` from {} to {} to resolve incompatibility with `{}`",
                                    c.other, from_v, to_v, c.subject
                                ),
                            });
                        }
                    } else {
                        push_unique(ConflictSuggestion {
                            kind: ConflictSuggestionKind::RemoveIncompatible {
                                mod_id: c.other.clone(),
                                conflicts_with: c.subject.clone(),
                            },
                            message: format!(
                                "Remove `{}` or `{}` because they declare incompatibility ({})",
                                c.subject, c.other, c.description
                            ),
                        });
                    }
                }
            }
        }

        // 2. Analyze missing or version-mismatched dependencies
        let meta_by_id: BTreeMap<&str, &ModMetadata> =
            installed.iter().map(|m| (m.id.as_str(), *m)).collect();

        for issue in dependency::analyze(installed) {
            let Some(owner) = meta_by_id.get(issue.mod_id.as_str()) else {
                continue;
            };
            let loader = owner.loader;
            let req = owner
                .dependencies
                .iter()
                .find(|d| d.id == issue.dep_id)
                .map(|d| &d.req);

            let candidates = catalog
                .search_by_provided_id(&issue.dep_id, loader)
                .unwrap_or_default();

            let best = if let Some(req) = req {
                let policy = VersionSelectionPolicy {
                    lock_mode: LockMode::Prefer,
                    ..VersionSelectionPolicy::default()
                };
                Self::select_best_version(
                    &issue.dep_id,
                    loader,
                    &[req],
                    &candidates,
                    env,
                    installed,
                    lockfile,
                    &policy,
                )
                .ok()
                .flatten()
            } else {
                None
            };

            match &issue.found {
                None => {
                    push_unique(ConflictSuggestion {
                        kind: ConflictSuggestionKind::InstallMissing {
                            mod_id: issue.dep_id.clone(),
                            suggested_version: best.as_ref().map(|r| r.version.clone()),
                            required_by: issue.mod_id.clone(),
                        },
                        message: match &best {
                            Some(r) => format!(
                                "Install `{}` {} (required {} by `{}`)",
                                r.id, r.version, issue.required, issue.mod_id
                            ),
                            None => format!(
                                "Install `{}` matching {} for `{}` (no compatible release found in catalog)",
                                issue.dep_id, issue.required, issue.mod_id
                            ),
                        },
                    });
                }
                Some(found_ver) => {
                    if let Some(lock) = lockfile.and_then(|lf| lf.get(&issue.dep_id, loader)) {
                        push_unique(ConflictSuggestion {
                            kind: ConflictSuggestionKind::RelaxLock {
                                mod_id: issue.dep_id.clone(),
                                locked_version: lock.pinned_version.clone(),
                                needed_requirement: issue.required.clone(),
                            },
                            message: format!(
                                "Relax version lock on `{}` ({}) so it can satisfy `{}` requirement {}",
                                issue.dep_id, lock.pinned_version, issue.mod_id, issue.required
                            ),
                        });
                    }
                    if let Some(target) = best {
                        let current_v = Version::parse(found_ver);
                        let target_v = target.parsed_version();
                        if target_v > current_v {
                            push_unique(ConflictSuggestion {
                                kind: ConflictSuggestionKind::UpgradeMod {
                                    mod_id: issue.dep_id.clone(),
                                    from_version: found_ver.clone(),
                                    to_version: target.version.clone(),
                                },
                                message: format!(
                                    "Upgrade `{}` from {} to {} to satisfy `{}` ({})",
                                    issue.dep_id,
                                    found_ver,
                                    target.version,
                                    issue.mod_id,
                                    issue.required
                                ),
                            });
                        } else if target_v < current_v {
                            push_unique(ConflictSuggestion {
                                kind: ConflictSuggestionKind::DowngradeMod {
                                    mod_id: issue.dep_id.clone(),
                                    from_version: found_ver.clone(),
                                    to_version: target.version.clone(),
                                },
                                message: format!(
                                    "Downgrade `{}` from {} to {} to satisfy `{}` ({})",
                                    issue.dep_id,
                                    found_ver,
                                    target.version,
                                    issue.mod_id,
                                    issue.required
                                ),
                            });
                        }
                    }
                }
            }
        }

        // 3. Analyze platform compatibility issues
        for m in installed {
            let has_platform_violation = check_platform(m, env)
                .into_iter()
                .any(|c| c.kind.is_violated(c.verdict));
            if !has_platform_violation {
                continue;
            }

            let candidates = catalog.find_releases(&m.id, m.loader).unwrap_or_default();
            let policy = VersionSelectionPolicy {
                lock_mode: LockMode::Ignore,
                ..VersionSelectionPolicy::default()
            };
            if let Ok(Some(compat)) = Self::select_best_version(
                &m.id,
                m.loader,
                &[],
                &candidates,
                env,
                installed,
                lockfile,
                &policy,
            ) {
                let current_v = Version::parse(&m.version);
                let target_v = compat.parsed_version();
                if target_v >= current_v {
                    push_unique(ConflictSuggestion {
                        kind: ConflictSuggestionKind::UpgradeMod {
                            mod_id: m.id.clone(),
                            from_version: m.version.clone(),
                            to_version: compat.version.clone(),
                        },
                        message: format!(
                            "Upgrade `{}` from {} to {} for Minecraft {} compatibility",
                            m.id, m.version, compat.version, env.minecraft
                        ),
                    });
                } else {
                    push_unique(ConflictSuggestion {
                        kind: ConflictSuggestionKind::DowngradeMod {
                            mod_id: m.id.clone(),
                            from_version: m.version.clone(),
                            to_version: compat.version.clone(),
                        },
                        message: format!(
                            "Downgrade `{}` from {} to {} for Minecraft {} compatibility",
                            m.id, m.version, compat.version, env.minecraft
                        ),
                    });
                }
            } else {
                push_unique(ConflictSuggestion {
                    kind: ConflictSuggestionKind::SwitchLoaderOrMcVersion {
                        mod_id: m.id.clone(),
                        detail: format!(
                            "no release of `{}` supports Minecraft {} / loader {}",
                            m.id, env.minecraft, m.loader
                        ),
                    },
                    message: format!(
                        "Remove `{}` {} or switch Minecraft/loader target (no release supports {} on {})",
                        m.id, m.version, env.minecraft, m.loader
                    ),
                });
            }
        }

        suggestions
    }

    fn try_find_non_conflicting_release(
        mod_id: &str,
        installed: &[&ModMetadata],
        env: &Environment,
        catalog: &dyn ModCatalog,
        lockfile: Option<&VersionLockfile>,
    ) -> Option<(String, String)> {
        let current = installed.iter().find(|m| m.id == mod_id)?;
        let candidates = catalog.find_releases(mod_id, current.loader).ok()?;
        let policy = VersionSelectionPolicy::default();
        let selected = Self::select_best_version(
            mod_id,
            current.loader,
            &[],
            &candidates,
            env,
            installed,
            lockfile,
            &policy,
        )
        .ok()??;
        (Version::parse(&selected.version) != Version::parse(&current.version))
            .then(|| (current.version.clone(), selected.version))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_env() -> Environment {
        Environment::new("1.20.1")
            .with_java("17")
            .with_loader(LoaderKind::Fabric, "0.15.11")
    }

    #[test]
    fn selects_newest_compatible_and_respects_strict_lock() {
        let env = sample_env();
        let candidates = vec![
            ModRelease::new(LoaderKind::Fabric, "fabric-api", "0.90.0")
                .with_minecraft_versions(["1.20.1"]),
            ModRelease::new(LoaderKind::Fabric, "fabric-api", "0.92.2")
                .with_minecraft_versions(["1.20.1"]),
            ModRelease::new(LoaderKind::Fabric, "fabric-api", "0.100.0")
                .with_minecraft_versions(["1.21"]),
        ];

        let req = VersionReq::parse_fabric(&[">=0.89.0"]);
        let policy = VersionSelectionPolicy::default();

        let best = VersionResolver::select_best_version(
            "fabric-api",
            LoaderKind::Fabric,
            &[&req],
            &candidates,
            &env,
            &[],
            None,
            &policy,
        )
        .unwrap()
        .unwrap();
        assert_eq!(best.version, "0.92.2");

        let mut lockfile = VersionLockfile::default();
        lockfile.lock(VersionLock::new("fabric-api", "0.90.0"));

        let locked = VersionResolver::select_best_version(
            "fabric-api",
            LoaderKind::Fabric,
            &[&req],
            &candidates,
            &env,
            &[],
            Some(&lockfile),
            &policy,
        )
        .unwrap()
        .unwrap();
        assert_eq!(locked.version, "0.90.0");

        let strict_req = VersionReq::parse_fabric(&[">=0.91.0"]);
        let err = VersionResolver::select_best_version(
            "fabric-api",
            LoaderKind::Fabric,
            &[&strict_req],
            &candidates,
            &env,
            &[],
            Some(&lockfile),
            &policy,
        )
        .unwrap_err();
        assert!(matches!(err, ResolutionError::LockViolation { .. }));
    }

    #[test]
    fn lockfile_roundtrip_persists_entries() {
        let dir = std::env::temp_dir().join(format!("mod-engine-lock-test-{}", std::process::id()));
        let path = dir.join("mods.lock.json");

        let mut lf = VersionLockfile::default();
        lf.lock(
            VersionLock::new("Sodium", "0.5.8")
                .with_loader(LoaderKind::Fabric)
                .with_reason("pinned for shader pack"),
        );
        lf.save(&path).unwrap();

        let loaded = VersionLockfile::load(&path).unwrap();
        let entry = loaded.get("sodium", LoaderKind::Fabric).unwrap();
        assert_eq!(entry.pinned_version, "0.5.8");
        assert!(loaded.get("sodium", LoaderKind::NeoForge).is_none());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn generates_conflict_suggestions_for_missing_and_incompatible_mods() {
        let env = sample_env();
        let mut catalog = InMemoryCatalog::new();
        catalog.add_releases(vec![
            ModRelease::new(LoaderKind::Fabric, "fabric-api", "0.92.2")
                .with_minecraft_versions(["1.20.1"]),
            ModRelease::new(LoaderKind::Fabric, "helper", "2.0.0")
                .with_minecraft_versions(["1.20.1"]),
        ]);

        let mod_a = ModMetadata::new(LoaderKind::Fabric, "sodium", None, "0.5.8".into())
            .with_dependencies(vec![
                Dependency::new(
                    "fabric-api",
                    DependencyKind::Required,
                    VersionReq::parse_fabric(&[">=0.90.0"]),
                ),
                Dependency::new(
                    "helper",
                    DependencyKind::Incompatible,
                    VersionReq::parse_fabric(&["<2.0.0"]),
                ),
            ]);
        let helper_old = ModMetadata::new(LoaderKind::Fabric, "helper", None, "1.0.0".into());

        let installed = vec![&mod_a, &helper_old];
        let suggestions =
            VersionResolver::suggest_conflict_resolutions(&installed, &env, &catalog, None);

        assert!(suggestions.iter().any(|s| matches!(
            &s.kind,
            ConflictSuggestionKind::InstallMissing { mod_id, suggested_version: Some(v), .. }
            if mod_id == "fabric-api" && v == "0.92.2"
        )));
        assert!(suggestions.iter().any(|s| matches!(
            &s.kind,
            ConflictSuggestionKind::UpgradeMod { mod_id, to_version, .. }
            if mod_id == "helper" && to_version == "2.0.0"
        )));
    }
}
