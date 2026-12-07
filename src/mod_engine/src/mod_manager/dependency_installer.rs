//! Dynamic missing-dependency detection, catalog lookup, recursive dependency
//! resolution, and recursive artifact downloading.

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs, io,
    path::{Path, PathBuf},
};

use serde::Serialize;
use thiserror::Error;

use super::compatibility::Environment;
use super::metadata::common::{normalize_id, DependencyKind, LoaderKind, ModMetadata};
use super::resolver::{InstanceResolution, Placement};
use super::update_executor::sha256_file;
use super::version::{Version, VersionReq};
use super::version_resolver::{
    ConflictSuggestion, LockMode, ModCatalog, ModRelease, ResolutionError, VersionLockfile,
    VersionResolver, VersionSelectionPolicy,
};

#[derive(Debug, Error)]
pub enum InstallError {
    #[error("resolution failed: {0}")]
    Resolution(#[from] ResolutionError),
    #[error("download failed for `{mod_id}` ({url}): {reason}")]
    DownloadFailed {
        mod_id: String,
        url: String,
        reason: String,
    },
    #[error("downloaded file `{path}` failed integrity check: {reason}")]
    ChecksumMismatch { path: PathBuf, reason: String },
    #[error("io error at {path}: {source}")]
    Io { path: PathBuf, source: io::Error },
}

fn io_at(path: &Path) -> impl Fn(io::Error) -> InstallError {
    let path = path.to_path_buf();
    move |source| InstallError::Io {
        path: path.clone(),
        source,
    }
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct MissingDependency {
    pub dep_id: String,
    pub loader: LoaderKind,
    pub kind: DependencyKind,
    /// `(dependent_mod_id, version_req)`
    pub required_by: Vec<(String, String)>,
    /// `None` if absent; `Some(version)` if installed version does not satisfy constraints.
    pub installed_version: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ResolvedDependency {
    pub release: ModRelease,
    pub required_by: Vec<String>,
    pub depth: usize,
    pub replaces_installed: Option<PathBuf>,
}

#[derive(Debug, Clone, Serialize)]
pub struct UnresolvedDependency {
    pub dep_id: String,
    pub required_by: Vec<(String, String)>,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct InstallPlan {
    pub loader: LoaderKind,
    pub missing_detected: Vec<MissingDependency>,
    /// Ordered dependency-first (leaves first, direct dependents after).
    pub to_install: Vec<ResolvedDependency>,
    pub unresolved: Vec<UnresolvedDependency>,
    pub suggestions: Vec<ConflictSuggestion>,
}

impl InstallPlan {
    pub fn is_complete(&self) -> bool {
        self.unresolved.is_empty()
    }
}

#[derive(Debug, Clone)]
pub struct InstallerConfig {
    pub include_optional: bool,
    pub max_depth: usize,
    pub selection: VersionSelectionPolicy,
}

impl Default for InstallerConfig {
    fn default() -> Self {
        Self {
            include_optional: false,
            max_depth: 16,
            selection: VersionSelectionPolicy::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct DownloadReceipt {
    pub mod_id: String,
    pub version: String,
    pub path: PathBuf,
    pub bytes_written: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct DownloadBatchResult {
    pub downloaded: Vec<DownloadReceipt>,
    pub failed: Vec<(String, String)>,
}

/// Pluggable downloader backend (HTTP client, local cache mirror, or test mock).
pub trait ModDownloader: Sync {
    fn download(
        &self,
        release: &ModRelease,
        dest_path: &Path,
    ) -> Result<DownloadReceipt, InstallError>;
}

/// Copies artifacts from a local mirror directory (`<mirror_root>/<file_name>`).
pub struct LocalMirrorDownloader {
    mirror_root: PathBuf,
}

impl LocalMirrorDownloader {
    pub fn new(mirror_root: impl Into<PathBuf>) -> Self {
        Self {
            mirror_root: mirror_root.into(),
        }
    }
}

impl ModDownloader for LocalMirrorDownloader {
    fn download(
        &self,
        release: &ModRelease,
        dest_path: &Path,
    ) -> Result<DownloadReceipt, InstallError> {
        let src = self.mirror_root.join(&release.file_name);
        if !src.is_file() {
            return Err(InstallError::DownloadFailed {
                mod_id: release.id.clone(),
                url: release.download_url.clone(),
                reason: format!("mirror artifact not found: {}", src.display()),
            });
        }
        if let Some(parent) = dest_path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent).map_err(io_at(parent))?;
            }
        }
        let bytes_written = fs::copy(&src, dest_path).map_err(io_at(dest_path))?;
        let sha256 = sha256_file(dest_path).map_err(io_at(dest_path))?;
        Ok(DownloadReceipt {
            mod_id: release.id.clone(),
            version: release.version.clone(),
            path: dest_path.to_path_buf(),
            bytes_written,
            sha256,
        })
    }
}

/// In-memory artifact store keyed by `(mod_id, version)` or `file_name` for offline tests.
#[derive(Default)]
pub struct InMemoryDownloader {
    artifacts: BTreeMap<String, Vec<u8>>,
}

impl InMemoryDownloader {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&mut self, file_name: impl Into<String>, bytes: Vec<u8>) {
        self.artifacts.insert(file_name.into(), bytes);
    }
}

impl ModDownloader for InMemoryDownloader {
    fn download(
        &self,
        release: &ModRelease,
        dest_path: &Path,
    ) -> Result<DownloadReceipt, InstallError> {
        let bytes =
            self.artifacts
                .get(&release.file_name)
                .ok_or_else(|| InstallError::DownloadFailed {
                    mod_id: release.id.clone(),
                    url: release.download_url.clone(),
                    reason: format!("artifact `{}` not found in memory store", release.file_name),
                })?;
        if let Some(parent) = dest_path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent).map_err(io_at(parent))?;
            }
        }
        fs::write(dest_path, bytes).map_err(io_at(dest_path))?;
        let sha256 = sha256_file(dest_path).map_err(io_at(dest_path))?;
        Ok(DownloadReceipt {
            mod_id: release.id.clone(),
            version: release.version.clone(),
            path: dest_path.to_path_buf(),
            bytes_written: bytes.len() as u64,
            sha256,
        })
    }
}

pub struct DependencyInstaller {
    pub config: InstallerConfig,
}

impl Default for DependencyInstaller {
    fn default() -> Self {
        Self::new(InstallerConfig::default())
    }
}

impl DependencyInstaller {
    pub fn new(config: InstallerConfig) -> Self {
        Self { config }
    }

    /// Scans `mods` independently to detect missing or version-mismatched dependencies.
    /// Platform IDs (`minecraft`, `java`, loader ids) and `Incompatible` declarations are excluded.
    pub fn detect_missing(&self, mods: &[ModMetadata]) -> Vec<MissingDependency> {
        let mut provided: BTreeMap<&str, Vec<&ModMetadata>> = BTreeMap::new();
        for m in mods {
            for pid in m.provided_ids() {
                provided.entry(pid).or_default().push(m);
            }
        }

        // (loader, dep_id) -> MissingDependency
        let mut grouped: BTreeMap<(LoaderKind, String), MissingDependency> = BTreeMap::new();

        for m in mods {
            for dep in &m.dependencies {
                if dep.kind == DependencyKind::Incompatible || m.loader.is_platform_id(&dep.id) {
                    continue;
                }
                if dep.kind == DependencyKind::Optional && !self.config.include_optional {
                    continue;
                }

                let suppliers = provided.get(dep.id.as_str());
                let satisfied = suppliers.is_some_and(|list| {
                    list.iter()
                        .any(|s| dep.req.matches(&Version::parse(&s.version)))
                });
                if satisfied {
                    continue;
                }

                let installed_version =
                    suppliers.and_then(|list| list.iter().map(|s| s.version.clone()).next());

                let entry = grouped
                    .entry((m.loader, dep.id.clone()))
                    .or_insert_with(|| MissingDependency {
                        dep_id: dep.id.clone(),
                        loader: m.loader,
                        kind: dep.kind,
                        required_by: Vec::new(),
                        installed_version,
                    });
                if dep.kind == DependencyKind::Required {
                    entry.kind = DependencyKind::Required;
                }
                entry.required_by.push((m.id.clone(), dep.req.to_string()));
            }
        }

        grouped.into_values().collect()
    }

    pub fn detect_missing_for_instance(
        &self,
        instance: &InstanceResolution,
    ) -> Vec<MissingDependency> {
        let metas: Vec<ModMetadata> = instance.mods.iter().map(|p| p.meta.clone()).collect();
        self.detect_missing(&metas)
    }

    /// Resolves all missing dependencies recursively against `catalog`, checking compatibility
    /// against `env`, existing `installed` mods, and `lockfile`.
    pub fn plan_missing(
        &self,
        loader: LoaderKind,
        installed: &[Placement],
        env: &Environment,
        catalog: &dyn ModCatalog,
        lockfile: Option<&VersionLockfile>,
    ) -> InstallPlan {
        let installed_metas: Vec<ModMetadata> = installed.iter().map(|p| p.meta.clone()).collect();
        let installed_paths: BTreeMap<String, PathBuf> = installed
            .iter()
            .map(|p| (p.meta.id.clone(), p.path.clone()))
            .collect();

        let missing_detected = self
            .detect_missing(&installed_metas)
            .into_iter()
            .filter(|m| m.loader == loader)
            .collect::<Vec<_>>();

        self.resolve_closure(
            loader,
            &installed_metas,
            &installed_paths,
            missing_detected,
            env,
            catalog,
            lockfile,
        )
    }

    /// Resolves a newly requested mod and all of its recursive dependencies against `installed`.
    pub fn plan_for_mod(
        &self,
        target_id: &str,
        target_req: &VersionReq,
        loader: LoaderKind,
        installed: &[Placement],
        env: &Environment,
        catalog: &dyn ModCatalog,
        lockfile: Option<&VersionLockfile>,
    ) -> InstallPlan {
        let installed_metas: Vec<ModMetadata> = installed.iter().map(|p| p.meta.clone()).collect();
        let installed_paths: BTreeMap<String, PathBuf> = installed
            .iter()
            .map(|p| (p.meta.id.clone(), p.path.clone()))
            .collect();

        let seed = MissingDependency {
            dep_id: normalize_id(target_id),
            loader,
            kind: DependencyKind::Required,
            required_by: vec![("<user-request>".to_owned(), target_req.to_string())],
            installed_version: installed_metas
                .iter()
                .find(|m| m.provided_ids().any(|p| p == normalize_id(target_id)))
                .map(|m| m.version.clone()),
        };

        let mut plan = self.resolve_closure(
            loader,
            &installed_metas,
            &installed_paths,
            vec![seed],
            env,
            catalog,
            lockfile,
        );

        // Ensure user-requested version constraint is also respected in the closure
        let norm_id = normalize_id(target_id);
        if let Some(entry) = plan.to_install.iter().find(|r| r.release.id == norm_id) {
            if !target_req.matches(&entry.release.parsed_version()) {
                plan.unresolved.push(UnresolvedDependency {
                    dep_id: norm_id,
                    required_by: vec![("<user-request>".to_owned(), target_req.to_string())],
                    reason: format!(
                        "selected version {} does not match requested {}",
                        entry.release.version, target_req
                    ),
                });
            }
        }
        plan
    }

    /// Recursively downloads every resolved dependency in `plan.to_install` into `dest_dir`
    /// and verifies downloaded file size / SHA-256 checksums.
    pub fn download_recursive(
        &self,
        plan: &InstallPlan,
        dest_dir: &Path,
        downloader: &dyn ModDownloader,
    ) -> Result<DownloadBatchResult, InstallError> {
        fs::create_dir_all(dest_dir).map_err(io_at(dest_dir))?;
        let mut downloaded = Vec::new();
        let mut failed = Vec::new();

        for item in &plan.to_install {
            let dest_path = dest_dir.join(&item.release.file_name);
            match downloader.download(&item.release, &dest_path) {
                Ok(receipt) => {
                    if let Some(expected_size) = item.release.size_bytes {
                        if receipt.bytes_written != expected_size {
                            let _ = fs::remove_file(&dest_path);
                            failed.push((
                                item.release.id.clone(),
                                format!(
                                    "size mismatch: expected {expected_size} bytes, got {}",
                                    receipt.bytes_written
                                ),
                            ));
                            continue;
                        }
                    }
                    if let Some(expected_sha) = &item.release.sha256 {
                        if !receipt.sha256.eq_ignore_ascii_case(expected_sha) {
                            let _ = fs::remove_file(&dest_path);
                            failed.push((
                                item.release.id.clone(),
                                format!(
                                    "sha256 mismatch: expected {expected_sha}, got {}",
                                    receipt.sha256
                                ),
                            ));
                            continue;
                        }
                    }
                    downloaded.push(receipt);
                }
                Err(err) => {
                    failed.push((item.release.id.clone(), err.to_string()));
                }
            }
        }

        Ok(DownloadBatchResult { downloaded, failed })
    }

    fn resolve_closure(
        &self,
        loader: LoaderKind,
        installed_metas: &[ModMetadata],
        installed_paths: &BTreeMap<String, PathBuf>,
        seeds: Vec<MissingDependency>,
        env: &Environment,
        catalog: &dyn ModCatalog,
        lockfile: Option<&VersionLockfile>,
    ) -> InstallPlan {
        // Track accumulated constraints for each dependency id from installed + newly selected mods.
        let mut constraints_map: BTreeMap<String, Vec<(String, VersionReq)>> = BTreeMap::new();
        for m in installed_metas {
            for d in &m.dependencies {
                if d.kind != DependencyKind::Incompatible && !m.loader.is_platform_id(&d.id) {
                    constraints_map
                        .entry(d.id.clone())
                        .or_default()
                        .push((m.id.clone(), d.req.clone()));
                }
            }
        }

        let installed_provided: BTreeMap<String, &ModMetadata> = installed_metas
            .iter()
            .flat_map(|m| m.provided_ids().map(move |pid| (pid.to_owned(), m)))
            .collect();

        // Queue items: (dep_id, required_by_mod_id, req, depth)
        let mut queue: VecDeque<(String, String, VersionReq, usize)> = VecDeque::new();
        for seed in &seeds {
            for (owner, req_str) in &seed.required_by {
                let req = parse_req_for_loader(loader, req_str);
                constraints_map
                    .entry(seed.dep_id.clone())
                    .or_default()
                    .push((owner.clone(), req.clone()));
                queue.push_back((seed.dep_id.clone(), owner.clone(), req, 0));
            }
        }

        let mut selected: BTreeMap<String, (ModRelease, usize, BTreeSet<String>)> = BTreeMap::new();
        let mut edges: Vec<(String, String)> = Vec::new(); // (dependent, dependency)
        let mut unresolved: BTreeMap<String, UnresolvedDependency> = BTreeMap::new();
        let mut visited_pairs: BTreeSet<(String, String)> = BTreeSet::new();

        while let Some((dep_id, owner_id, req, depth)) = queue.pop_front() {
            if depth > self.config.max_depth {
                unresolved
                    .entry(dep_id.clone())
                    .or_insert_with(|| UnresolvedDependency {
                        dep_id: dep_id.clone(),
                        required_by: vec![(owner_id.clone(), req.to_string())],
                        reason: format!(
                            "exceeded maximum dependency depth ({})",
                            self.config.max_depth
                        ),
                    });
                continue;
            }

            if !visited_pairs.insert((owner_id.clone(), dep_id.clone())) {
                continue;
            }

            // Already satisfied by an installed mod?
            if let Some(inst) = installed_provided.get(&dep_id) {
                let inst_ver = Version::parse(&inst.version);
                let all_reqs_ok = constraints_map
                    .get(&dep_id)
                    .is_none_or(|list| list.iter().all(|(_, r)| r.matches(&inst_ver)));
                if all_reqs_ok && req.matches(&inst_ver) {
                    continue;
                }
            }

            // Already selected in this closure? Verify the new constraint still matches it.
            if let Some((existing_release, _, owners)) = selected.get_mut(&dep_id) {
                owners.insert(owner_id.clone());
                edges.push((owner_id.clone(), existing_release.id.clone()));
                if req.matches(&existing_release.parsed_version()) {
                    continue;
                }
                // Re-resolve with combined constraints below if existing pick no longer satisfies.
            }

            let candidates = match catalog.search_by_provided_id(&dep_id, loader) {
                Ok(list) => list,
                Err(err) => {
                    unresolved.insert(
                        dep_id.clone(),
                        UnresolvedDependency {
                            dep_id: dep_id.clone(),
                            required_by: vec![(owner_id.clone(), req.to_string())],
                            reason: err.to_string(),
                        },
                    );
                    continue;
                }
            };

            if candidates.is_empty() {
                unresolved
                    .entry(dep_id.clone())
                    .and_modify(|u| u.required_by.push((owner_id.clone(), req.to_string())))
                    .or_insert_with(|| UnresolvedDependency {
                        dep_id: dep_id.clone(),
                        required_by: vec![(owner_id.clone(), req.to_string())],
                        reason: format!("no releases found in catalog for `{dep_id}` on {loader}"),
                    });
                continue;
            }

            let combined_reqs: Vec<&VersionReq> = constraints_map
                .get(&dep_id)
                .into_iter()
                .flatten()
                .map(|(_, r)| r)
                .collect();

            let mut effective_metas: Vec<ModMetadata> = installed_metas
                .iter()
                .filter(|m| m.id != dep_id)
                .cloned()
                .collect();
            for (sid, (rel, _, _)) in &selected {
                if sid != &dep_id {
                    effective_metas.push(rel.to_metadata());
                }
            }
            let effective_refs: Vec<&ModMetadata> = effective_metas.iter().collect();

            match VersionResolver::select_best_version(
                &dep_id,
                loader,
                &combined_reqs,
                &candidates,
                env,
                &effective_refs,
                lockfile,
                &self.config.selection,
            ) {
                Ok(Some(chosen)) => {
                    let chosen_id = chosen.id.clone();
                    let next_depth = depth + 1;
                    for transitive in &chosen.dependencies {
                        if transitive.kind == DependencyKind::Incompatible
                            || chosen.loader.is_platform_id(&transitive.id)
                        {
                            continue;
                        }
                        if transitive.kind == DependencyKind::Optional
                            && !self.config.include_optional
                        {
                            continue;
                        }
                        constraints_map
                            .entry(transitive.id.clone())
                            .or_default()
                            .push((chosen_id.clone(), transitive.req.clone()));
                        queue.push_back((
                            transitive.id.clone(),
                            chosen_id.clone(),
                            transitive.req.clone(),
                            next_depth,
                        ));
                    }

                    edges.push((owner_id.clone(), chosen_id.clone()));
                    let entry = selected
                        .entry(dep_id.clone())
                        .or_insert_with(|| (chosen.clone(), depth, BTreeSet::new()));
                    entry.0 = chosen;
                    entry.1 = entry.1.min(depth);
                    entry.2.insert(owner_id);
                    unresolved.remove(&dep_id);
                }
                Ok(None) => {
                    let req_summary: Vec<(String, String)> = constraints_map
                        .get(&dep_id)
                        .into_iter()
                        .flatten()
                        .map(|(o, r)| (o.clone(), r.to_string()))
                        .collect();
                    unresolved.insert(
                        dep_id.clone(),
                        UnresolvedDependency {
                            dep_id: dep_id.clone(),
                            required_by: req_summary,
                            reason: format!(
                                "no version of `{dep_id}` satisfies all version/environment/conflict constraints"
                            ),
                        },
                    );
                }
                Err(err) => {
                    let req_summary: Vec<(String, String)> = constraints_map
                        .get(&dep_id)
                        .into_iter()
                        .flatten()
                        .map(|(o, r)| (o.clone(), r.to_string()))
                        .collect();
                    unresolved.insert(
                        dep_id.clone(),
                        UnresolvedDependency {
                            dep_id: dep_id.clone(),
                            required_by: req_summary,
                            reason: err.to_string(),
                        },
                    );
                }
            }
        }

        // Order resolved items dependency-first (reverse topological / deepest-first tie-break).
        let to_install = order_dependency_first(selected, &edges, installed_paths);

        // Compute conflict suggestions if anything remains unresolved or installed has issues.
        let mut combined_metas = installed_metas.to_vec();
        for item in &to_install {
            if let Some(pos) = combined_metas.iter().position(|m| m.id == item.release.id) {
                combined_metas[pos] = item.release.to_metadata();
            } else {
                combined_metas.push(item.release.to_metadata());
            }
        }
        let combined_refs: Vec<&ModMetadata> = combined_metas.iter().collect();
        let suggestions = if unresolved.is_empty() {
            Vec::new()
        } else {
            let mut sug = VersionResolver::suggest_conflict_resolutions(
                &combined_refs,
                env,
                catalog,
                lockfile,
            );
            // Add targeted lock-relax hints for strict lock violations
            if self.config.selection.lock_mode == LockMode::Strict {
                for u in unresolved.values() {
                    if let Some(lock) = lockfile.and_then(|lf| lf.get(&u.dep_id, loader)) {
                        sug.push(ConflictSuggestion {
                            kind: super::version_resolver::ConflictSuggestionKind::RelaxLock {
                                mod_id: u.dep_id.clone(),
                                locked_version: lock.pinned_version.clone(),
                                needed_requirement: u
                                    .required_by
                                    .iter()
                                    .map(|(o, r)| format!("{o}: {r}"))
                                    .collect::<Vec<_>>()
                                    .join(", "),
                            },
                            message: format!(
                                "Unlock or update pinned `{}` ({}) to satisfy dependency constraints",
                                u.dep_id, lock.pinned_version
                            ),
                        });
                    }
                }
            }
            sug
        };

        InstallPlan {
            loader,
            missing_detected: seeds,
            to_install,
            unresolved: unresolved.into_values().collect(),
            suggestions,
        }
    }
}

fn parse_req_for_loader(loader: LoaderKind, req_str: &str) -> VersionReq {
    match loader {
        LoaderKind::Fabric => VersionReq::parse_fabric(&[req_str]),
        LoaderKind::Forge | LoaderKind::NeoForge | LoaderKind::LegacyForge => {
            if req_str.contains('[') || req_str.contains('(') {
                VersionReq::parse_maven(req_str)
            } else {
                VersionReq::parse_fabric(&[req_str])
            }
        }
    }
}

fn order_dependency_first(
    selected: BTreeMap<String, (ModRelease, usize, BTreeSet<String>)>,
    edges: &[(String, String)],
    installed_paths: &BTreeMap<String, PathBuf>,
) -> Vec<ResolvedDependency> {
    let mut by_id: BTreeMap<String, (ModRelease, usize, BTreeSet<String>)> = BTreeMap::new();
    for (_key, val) in selected {
        by_id.insert(val.0.id.clone(), val);
    }

    let ids: Vec<String> = by_id.keys().cloned().collect();
    let mut out_degree: BTreeMap<String, usize> = ids.iter().map(|id| (id.clone(), 0)).collect();
    let mut reverse_edges: BTreeMap<String, Vec<String>> = BTreeMap::new();

    let mut unique_edges = BTreeSet::new();
    for (dependent, dep) in edges {
        if by_id.contains_key(dependent) && by_id.contains_key(dep) && dependent != dep {
            if unique_edges.insert((dependent.clone(), dep.clone())) {
                *out_degree.entry(dependent.clone()).or_insert(0) += 1;
                reverse_edges
                    .entry(dep.clone())
                    .or_default()
                    .push(dependent.clone());
            }
        }
    }

    let mut ready: BTreeSet<String> = out_degree
        .iter()
        .filter(|(_, deg)| **deg == 0)
        .map(|(id, _)| id.clone())
        .collect();
    let mut ordered_ids = Vec::with_capacity(by_id.len());

    while let Some(id) = ready.pop_first() {
        ordered_ids.push(id.clone());
        if let Some(dependents) = reverse_edges.get(&id) {
            for d in dependents {
                if let Some(deg) = out_degree.get_mut(d) {
                    *deg = deg.saturating_sub(1);
                    if *deg == 0 {
                        ready.insert(d.clone());
                    }
                }
            }
        }
    }

    // Append any remaining cyclic items deterministically.
    for id in ids {
        if !ordered_ids.contains(&id) {
            ordered_ids.push(id);
        }
    }

    ordered_ids
        .into_iter()
        .filter_map(|id| {
            by_id
                .remove(&id)
                .map(|(release, depth, owners)| ResolvedDependency {
                    replaces_installed: installed_paths.get(&release.id).cloned(),
                    release,
                    required_by: owners.into_iter().collect(),
                    depth,
                })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::super::metadata::common::Dependency;
    use super::super::update_executor::sha256_bytes;
    use super::super::version_resolver::InMemoryCatalog;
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
    fn detects_and_resolves_recursive_dependencies_in_leaf_first_order() {
        let env = env_1201();
        let mut catalog = InMemoryCatalog::new();
        catalog.add_releases(vec![
            ModRelease::new(LoaderKind::Fabric, "cloth-config", "11.1.118")
                .with_minecraft_versions(["1.20.1"])
                .with_dependency(Dependency::new(
                    "fabric-api",
                    DependencyKind::Required,
                    VersionReq::parse_fabric(&[">=0.90.0"]),
                )),
            ModRelease::new(LoaderKind::Fabric, "fabric-api", "0.92.2")
                .with_minecraft_versions(["1.20.1"]),
        ]);

        let app_mod = ModMetadata::new(LoaderKind::Fabric, "my-mod", None, "1.0.0".into())
            .with_dependencies(vec![Dependency::new(
                "cloth-config",
                DependencyKind::Required,
                VersionReq::parse_fabric(&[">=11.0.0"]),
            )]);

        let installer = DependencyInstaller::default();
        let missing = installer.detect_missing(std::slice::from_ref(&app_mod));
        assert_eq!(missing.len(), 1);
        assert_eq!(missing[0].dep_id, "cloth-config");

        let plan = installer.plan_missing(
            LoaderKind::Fabric,
            &[placement(app_mod, "my-mod.jar")],
            &env,
            &catalog,
            None,
        );
        assert!(plan.is_complete(), "unresolved: {:?}", plan.unresolved);
        let ids: Vec<&str> = plan
            .to_install
            .iter()
            .map(|r| r.release.id.as_str())
            .collect();
        assert_eq!(ids, vec!["fabric-api", "cloth-config"]);
    }

    #[test]
    fn downloads_recursive_dependencies_and_verifies_sha256() {
        let env = env_1201();
        let bytes_api = b"fake-fabric-api-jar".to_vec();
        let bytes_lib = b"fake-lib-jar".to_vec();

        let mut catalog = InMemoryCatalog::new();
        catalog.add_releases(vec![
            ModRelease::new(LoaderKind::Fabric, "core-lib", "2.0.0")
                .with_minecraft_versions(["1.20.1"])
                .with_sha256(sha256_bytes(&bytes_lib))
                .with_size_bytes(bytes_lib.len() as u64)
                .with_dependency(Dependency::new(
                    "fabric-api",
                    DependencyKind::Required,
                    VersionReq::parse_fabric(&[">=0.90.0"]),
                )),
            ModRelease::new(LoaderKind::Fabric, "fabric-api", "0.92.2")
                .with_minecraft_versions(["1.20.1"])
                .with_sha256(sha256_bytes(&bytes_api))
                .with_size_bytes(bytes_api.len() as u64),
        ]);

        let mut downloader = InMemoryDownloader::new();
        downloader.insert("fabric-api-0.92.2.jar", bytes_api);
        downloader.insert("core-lib-2.0.0.jar", bytes_lib);

        let app_mod = ModMetadata::new(LoaderKind::Fabric, "my-mod", None, "1.0.0".into())
            .with_dependencies(vec![Dependency::new(
                "core-lib",
                DependencyKind::Required,
                VersionReq::parse_fabric(&[">=2.0.0"]),
            )]);

        let installer = DependencyInstaller::default();
        let plan = installer.plan_missing(
            LoaderKind::Fabric,
            &[placement(app_mod, "my-mod.jar")],
            &env,
            &catalog,
            None,
        );
        assert!(plan.is_complete());

        let dest = std::env::temp_dir().join(format!("mod-engine-dl-test-{}", std::process::id()));
        let batch = installer
            .download_recursive(&plan, &dest, &downloader)
            .unwrap();
        assert!(batch.failed.is_empty());
        assert_eq!(batch.downloaded.len(), 2);
        assert!(dest.join("fabric-api-0.92.2.jar").is_file());
        assert!(dest.join("core-lib-2.0.0.jar").is_file());

        let _ = fs::remove_dir_all(&dest);
    }

    #[test]
    fn reports_diamond_conflict_with_suggestions() {
        let env = env_1201();
        let mut catalog = InMemoryCatalog::new();
        catalog.add_releases(vec![
            ModRelease::new(LoaderKind::Fabric, "shared-lib", "1.5.0")
                .with_minecraft_versions(["1.20.1"]),
            ModRelease::new(LoaderKind::Fabric, "shared-lib", "2.1.0")
                .with_minecraft_versions(["1.20.1"]),
        ]);

        let mod_a = ModMetadata::new(LoaderKind::Fabric, "mod-a", None, "1.0.0".into())
            .with_dependencies(vec![Dependency::new(
                "shared-lib",
                DependencyKind::Required,
                VersionReq::parse_fabric(&["^1.0.0"]),
            )]);
        let mod_b = ModMetadata::new(LoaderKind::Fabric, "mod-b", None, "1.0.0".into())
            .with_dependencies(vec![Dependency::new(
                "shared-lib",
                DependencyKind::Required,
                VersionReq::parse_fabric(&["^2.0.0"]),
            )]);

        let installer = DependencyInstaller::default();
        let plan = installer.plan_missing(
            LoaderKind::Fabric,
            &[placement(mod_a, "a.jar"), placement(mod_b, "b.jar")],
            &env,
            &catalog,
            None,
        );
        assert!(!plan.is_complete());
        assert_eq!(plan.unresolved[0].dep_id, "shared-lib");
        assert!(!plan.suggestions.is_empty());
    }
}
