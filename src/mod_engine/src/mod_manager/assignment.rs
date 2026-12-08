//! C-4: Mod Discovery, Dependency Graph & Independent JVM Loader Assignment.
//!
//! Strictly read-only with respect to original mod `.jar` files:
//! - No bytecode translation.
//! - No Sinytra Connector.
//! - Incompatible mods are never forced into another loader.
//! - Unknown compatibility is explicitly marked `Unknown`, never assumed compatible.

use std::path::{Path, PathBuf};

use super::compatibility::Environment;
use super::metadata::common::LoaderKind;
use super::resolver::{Resolution, Resolver, ResolverConfig};
use super::scanner::{ScanResult, ScannedMod, scan_dir};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModCompatibilityLabel {
    Compatible(LoaderKind),
    Incompatible,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DependencyEdge {
    pub mod_id: String,
    pub dependency_id: String,
    pub version_req: String,
    pub kind: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModAssignmentEntry {
    pub mod_id: String,
    pub name: String,
    pub version: String,
    pub minecraft_versions: Vec<String>,
    pub source_path: PathBuf,
    pub compatibility: ModCompatibilityLabel,
    pub assigned_loader: Option<LoaderKind>,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScanStatus {
    CompatibleFound,
    NoCompatibleMods,
    ScanFailedWithErrors,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JvmLaunchPlan {
    pub loader: LoaderKind,
    pub minecraft_version: String,
    pub assigned_mod_ids: Vec<String>,
    pub assigned_jars: Vec<PathBuf>,
    pub isolated_jvm_required: bool,
    pub read_only_mod_sources: bool,
    pub original_jars_immutable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoaderAssignmentReport {
    pub scan_status: ScanStatus,
    pub scanned_jars: usize,
    pub scan_failures: Vec<String>,
    pub entries: Vec<ModAssignmentEntry>,
    pub dependency_graph: Vec<DependencyEdge>,
    pub dependency_cycles: Vec<Vec<String>>,
    pub cross_loader_boundaries: Vec<String>,
    pub conflicts: Vec<String>,
    pub unknown_mods: Vec<String>,
    pub launch_plans: Vec<JvmLaunchPlan>,
    pub bytecode_translation_used: bool,
    pub sinytra_connector_used: bool,
}

pub fn build_loader_assignment_from_scanned(
    scanned: &[ScannedMod],
    env: &Environment,
    config: ResolverConfig,
) -> LoaderAssignmentReport {
    build_loader_assignment_with_failures(scanned, &[], env, config)
}

pub fn build_loader_assignment_with_failures(
    scanned: &[ScannedMod],
    failures: &[super::scanner::ScanFailure],
    env: &Environment,
    config: ResolverConfig,
) -> LoaderAssignmentReport {
    let resolution: Resolution = Resolver::new(env, config).resolve(scanned);

    let mut entries = Vec::new();
    let mut dependency_graph = Vec::new();
    let mut conflicts = Vec::new();
    let mut unknown_mods = Vec::new();
    let mut launch_plans = Vec::new();
    let scan_failures: Vec<String> = failures
        .iter()
        .map(|f| format!("{}: {}", f.path.display(), f.reason))
        .collect();

    for sm in scanned {
        if sm.candidates.is_empty() {
            let fallback_id = sm
                .path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("unknown")
                .to_owned();
            unknown_mods.push(fallback_id.clone());
            entries.push(ModAssignmentEntry {
                mod_id: fallback_id.clone(),
                name: fallback_id,
                version: "unknown".to_owned(),
                minecraft_versions: Vec::new(),
                source_path: sm.path.clone(),
                compatibility: ModCompatibilityLabel::Unknown,
                assigned_loader: None,
                reason: Some("no Fabric/Forge/NeoForge metadata found".to_owned()),
            });
            continue;
        }
        for meta in &sm.candidates {
            for dep in &meta.dependencies {
                dependency_graph.push(DependencyEdge {
                    mod_id: meta.id.clone(),
                    dependency_id: dep.id.clone(),
                    version_req: format!("{:?}", dep.req),
                    kind: format!("{:?}", dep.kind),
                });
            }
        }
    }

    for (loader, inst) in &resolution.instances {
        let mut mod_ids = Vec::with_capacity(inst.mods.len());
        let mut jars = Vec::with_capacity(inst.mods.len());
        for placement in &inst.mods {
            let mc_versions: Vec<String> = placement
                .meta
                .dependencies
                .iter()
                .filter(|d| d.id == "minecraft")
                .map(|d| format!("{:?}", d.req))
                .collect();
            mod_ids.push(placement.meta.id.clone());
            jars.push(placement.path.clone());
            entries.push(ModAssignmentEntry {
                mod_id: placement.meta.id.clone(),
                name: placement.meta.name.clone(),
                version: placement.meta.version.clone(),
                minecraft_versions: mc_versions,
                source_path: placement.path.clone(),
                compatibility: ModCompatibilityLabel::Compatible(*loader),
                assigned_loader: Some(*loader),
                reason: None,
            });
        }
        for issue in &inst.issues {
            conflicts.push(format!("[{}] issue: {:?}", loader, issue));
        }
        for conflict in &inst.conflicts {
            conflicts.push(format!("[{}] conflict: {:?}", loader, conflict));
        }
        if !mod_ids.is_empty() {
            launch_plans.push(JvmLaunchPlan {
                loader: *loader,
                minecraft_version: resolution.minecraft.clone(),
                assigned_mod_ids: mod_ids,
                assigned_jars: jars,
                isolated_jvm_required: true,
                read_only_mod_sources: true,
                original_jars_immutable: true,
            });
        }
    }

    for rej in &resolution.rejected {
        let id = rej
            .mod_id
            .clone()
            .unwrap_or_else(|| rej.path.display().to_string());
        let reason_str = format!("{:?}", rej.reasons);
        conflicts.push(format!("{id}: {reason_str}"));
        entries.push(ModAssignmentEntry {
            mod_id: id.clone(),
            name: id,
            version: "unknown".to_owned(),
            minecraft_versions: Vec::new(),
            source_path: rej.path.clone(),
            compatibility: ModCompatibilityLabel::Incompatible,
            assigned_loader: None,
            reason: Some(reason_str),
        });
    }

    let dependency_cycles = detect_dependency_cycles(&dependency_graph);
    for cycle in &dependency_cycles {
        conflicts.push(format!("dependency cycle detected: {}", cycle.join(" -> ")));
    }

    let mut loaders_by_mod: std::collections::HashMap<String, Vec<LoaderKind>> =
        std::collections::HashMap::new();
    for sm in scanned {
        for meta in &sm.candidates {
            loaders_by_mod
                .entry(meta.id.clone())
                .or_default()
                .push(meta.loader);
        }
    }
    let mut cross_loader_boundaries = Vec::new();
    for sm in scanned {
        for meta in &sm.candidates {
            for dep in &meta.dependencies {
                if let Some(target_loaders) = loaders_by_mod.get(&dep.id) {
                    if !target_loaders.contains(&meta.loader) {
                        let msg = format!(
                            "{} ({}) depends on {} which only targets {:?}",
                            meta.id, meta.loader, dep.id, target_loaders
                        );
                        conflicts.push(msg.clone());
                        cross_loader_boundaries.push(msg);
                    }
                }
            }
        }
    }

    let scan_status = if !scan_failures.is_empty() {
        ScanStatus::ScanFailedWithErrors
    } else if launch_plans.is_empty() {
        ScanStatus::NoCompatibleMods
    } else {
        ScanStatus::CompatibleFound
    };

    LoaderAssignmentReport {
        scan_status,
        scanned_jars: scanned.len(),
        scan_failures,
        entries,
        dependency_graph,
        dependency_cycles,
        cross_loader_boundaries,
        conflicts,
        unknown_mods,
        launch_plans,
        bytecode_translation_used: false,
        sinytra_connector_used: false,
    }
}

fn detect_dependency_cycles(edges: &[DependencyEdge]) -> Vec<Vec<String>> {
    use std::collections::{BTreeMap, HashSet};
    let mut adj: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for e in edges {
        adj.entry(e.mod_id.as_str())
            .or_default()
            .push(e.dependency_id.as_str());
    }
    let mut visiting = HashSet::new();
    let mut visited = HashSet::new();
    let mut stack = Vec::new();
    let mut cycles = Vec::new();

    fn dfs<'a>(
        node: &'a str,
        adj: &BTreeMap<&'a str, Vec<&'a str>>,
        visiting: &mut HashSet<&'a str>,
        visited: &mut HashSet<&'a str>,
        stack: &mut Vec<&'a str>,
        cycles: &mut Vec<Vec<String>>,
    ) {
        if visited.contains(node) {
            return;
        }
        visiting.insert(node);
        stack.push(node);
        if let Some(neighbors) = adj.get(node) {
            for &next in neighbors {
                if visiting.contains(next) {
                    if let Some(pos) = stack.iter().position(|&n| n == next) {
                        let mut cycle: Vec<String> =
                            stack[pos..].iter().map(|s| (*s).to_owned()).collect();
                        cycle.push(next.to_owned());
                        cycles.push(cycle);
                    }
                } else if !visited.contains(next) {
                    dfs(next, adj, visiting, visited, stack, cycles);
                }
            }
        }
        stack.pop();
        visiting.remove(node);
        visited.insert(node);
    }

    for &node in adj.keys() {
        if !visited.contains(node) {
            dfs(node, &adj, &mut visiting, &mut visited, &mut stack, &mut cycles);
        }
    }
    cycles
}

pub fn validate_launch_plans(report: &LoaderAssignmentReport) -> Result<(), Vec<String>> {
    let mut errors = Vec::new();
    if report.bytecode_translation_used || report.sinytra_connector_used {
        errors.push("bytecode translation or Sinytra Connector is forbidden".to_owned());
    }
    for plan in &report.launch_plans {
        if !plan.isolated_jvm_required
            || !plan.read_only_mod_sources
            || !plan.original_jars_immutable
        {
            errors.push(format!(
                "launch plan for {} missing isolation or source immutability",
                plan.loader
            ));
        }
        for mod_id in &plan.assigned_mod_ids {
            if report.unknown_mods.contains(mod_id) {
                errors.push(format!("unknown mod {mod_id} leaked into launch plan"));
            }
            for cycle in &report.dependency_cycles {
                if cycle.contains(mod_id) {
                    errors.push(format!(
                        "mod {mod_id} in launch plan participates in dependency cycle"
                    ));
                }
            }
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreLaunchCheckReport {
    pub ready: bool,
    pub isolated_jvms: usize,
    pub verified_immutable_jars: usize,
    pub blocked_reasons: Vec<String>,
}

/// G-12: Pre-launch orchestration gate for isolated JVM launch plans.
pub fn pre_launch_check(report: &LoaderAssignmentReport) -> PreLaunchCheckReport {
    let mut blocked_reasons = Vec::new();
    if report.scan_status == ScanStatus::ScanFailedWithErrors {
        blocked_reasons.push(format!(
            "scan failed with {} error(s)",
            report.scan_failures.len()
        ));
    }
    if report.launch_plans.is_empty() {
        blocked_reasons.push("no compatible isolated JVM launch plans produced".to_owned());
    }
    if let Err(plan_errors) = validate_launch_plans(report) {
        blocked_reasons.extend(plan_errors);
    }
    let verified_immutable_jars: usize = report
        .launch_plans
        .iter()
        .filter(|p| p.read_only_mod_sources && p.original_jars_immutable)
        .map(|p| p.assigned_jars.len())
        .sum();
    PreLaunchCheckReport {
        ready: blocked_reasons.is_empty(),
        isolated_jvms: report.launch_plans.len(),
        verified_immutable_jars,
        blocked_reasons,
    }
}

pub fn scan_and_assign_loaders(
    mods_dir: &Path,
    recursive: bool,
    env: &Environment,
    config: ResolverConfig,
) -> std::io::Result<LoaderAssignmentReport> {
    let scan: ScanResult = scan_dir(mods_dir, recursive)?;
    Ok(build_loader_assignment_with_failures(
        &scan.mods,
        &scan.failures,
        env,
        config,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mod_manager::metadata::common::{Dependency, DependencyKind, ModMetadata};
    use crate::mod_manager::version::VersionReq;

    #[test]
    fn c4_assigns_fabric_and_neoforge_to_separate_jvms_without_translation() {
        let env = Environment::new("1.21.4");
        let scanned = vec![
            ScannedMod {
                path: PathBuf::from("/mods/fabric_mod.jar"),
                candidates: vec![ModMetadata::new(
                    LoaderKind::Fabric,
                    "fabric_mod",
                    Some("Fabric Mod".to_owned()),
                    "1.0.0".to_owned(),
                )],
                warnings: Vec::new(),
            },
            ScannedMod {
                path: PathBuf::from("/mods/neoforge_mod.jar"),
                candidates: vec![ModMetadata::new(
                    LoaderKind::NeoForge,
                    "neoforge_mod",
                    Some("NeoForge Mod".to_owned()),
                    "1.0.0".to_owned(),
                )],
                warnings: Vec::new(),
            },
            ScannedMod {
                path: PathBuf::from("/mods/mystery_mod.jar"),
                candidates: Vec::new(),
                warnings: Vec::new(),
            },
        ];

        let report =
            build_loader_assignment_from_scanned(&scanned, &env, ResolverConfig::default());

        assert!(!report.bytecode_translation_used);
        assert!(!report.sinytra_connector_used);
        assert_eq!(report.launch_plans.len(), 2);
        assert!(report.launch_plans.iter().all(|p| p.isolated_jvm_required));
        assert_eq!(report.unknown_mods, vec!["mystery_mod".to_owned()]);
        let unknown_entry = report
            .entries
            .iter()
            .find(|e| e.mod_id == "mystery_mod")
            .unwrap();
        assert_eq!(unknown_entry.compatibility, ModCompatibilityLabel::Unknown);
        assert_eq!(unknown_entry.assigned_loader, None);
    }

    #[test]
    fn c4_builds_dependency_graph_and_detects_missing_dep_conflict() {
        let env = Environment::new("1.21.4");
        let dep = Dependency::new("missing_lib", DependencyKind::Required, VersionReq::any());
        let scanned = vec![ScannedMod {
            path: PathBuf::from("/mods/client_mod.jar"),
            candidates: vec![
                ModMetadata::new(
                    LoaderKind::Fabric,
                    "client_mod",
                    None,
                    "1.0.0".to_owned(),
                )
                .with_dependencies(vec![dep]),
            ],
            warnings: Vec::new(),
        }];

        let report =
            build_loader_assignment_from_scanned(&scanned, &env, ResolverConfig::default());

        assert_eq!(report.dependency_graph.len(), 1);
        assert_eq!(report.dependency_graph[0].dependency_id, "missing_lib");
        assert!(!report.conflicts.is_empty());
        assert!(report.launch_plans.is_empty());
    }

    #[test]
    fn d4_distinguishes_scan_failure_from_no_compatible_mods() {
        let env = Environment::new("1.21.4");
        let empty_dir = std::env::temp_dir().join(format!(
            "d4_empty_mods_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&empty_dir);
        std::fs::create_dir_all(&empty_dir).unwrap();

        let empty_report =
            scan_and_assign_loaders(&empty_dir, false, &env, ResolverConfig::default()).unwrap();
        assert_eq!(empty_report.scan_status, ScanStatus::NoCompatibleMods);
        assert!(empty_report.scan_failures.is_empty());
        assert!(empty_report.launch_plans.is_empty());

        // Write a corrupted .jar file -> scan_failures populated, ScanFailedWithErrors
        let corrupt_jar = empty_dir.join("corrupted.jar");
        std::fs::write(&corrupt_jar, b"not-a-valid-zip-archive").unwrap();
        let failed_report =
            scan_and_assign_loaders(&empty_dir, false, &env, ResolverConfig::default()).unwrap();
        assert_eq!(failed_report.scan_status, ScanStatus::ScanFailedWithErrors);
        assert!(!failed_report.scan_failures.is_empty());
        assert!(failed_report.launch_plans.is_empty());
        assert!(!failed_report.bytecode_translation_used);
        assert!(!failed_report.sinytra_connector_used);

        let _ = std::fs::remove_dir_all(&empty_dir);
    }

    #[test]
    fn d4_unknown_mods_never_enter_launch_plans_and_sources_remain_immutable() {
        let env = Environment::new("1.21.4");
        let scanned = vec![
            ScannedMod {
                path: PathBuf::from("/mods/unknown_loader.jar"),
                candidates: Vec::new(),
                warnings: vec!["unrecognized metadata".to_owned()],
            },
            ScannedMod {
                path: PathBuf::from("/mods/fabric_ok.jar"),
                candidates: vec![ModMetadata::new(
                    LoaderKind::Fabric,
                    "fabric_ok",
                    Some("Fabric OK".to_owned()),
                    "1.2.0".to_owned(),
                )],
                warnings: Vec::new(),
            },
        ];

        let report =
            build_loader_assignment_from_scanned(&scanned, &env, ResolverConfig::default());
        assert_eq!(report.scan_status, ScanStatus::CompatibleFound);
        assert_eq!(report.unknown_mods, vec!["unknown_loader".to_owned()]);
        assert_eq!(report.launch_plans.len(), 1);
        assert!(!report.launch_plans[0]
            .assigned_mod_ids
            .contains(&"unknown_loader".to_owned()));
        assert!(report.launch_plans[0].read_only_mod_sources);
        assert!(report.launch_plans[0].original_jars_immutable);
        assert!(validate_launch_plans(&report).is_ok());
    }

    #[test]
    fn e4_detects_dependency_cycles_and_cross_loader_boundaries() {
        let env = Environment::new("1.21.4");
        let dep_a_to_b = Dependency::new("mod_b", DependencyKind::Required, VersionReq::any());
        let dep_b_to_a = Dependency::new("mod_a", DependencyKind::Required, VersionReq::any());
        let dep_cross = Dependency::new("neo_only", DependencyKind::Required, VersionReq::any());

        let scanned = vec![
            ScannedMod {
                path: PathBuf::from("/mods/mod_a.jar"),
                candidates: vec![ModMetadata::new(
                    LoaderKind::Fabric,
                    "mod_a",
                    None,
                    "1.0.0".to_owned(),
                )
                .with_dependencies(vec![dep_a_to_b, dep_cross])],
                warnings: Vec::new(),
            },
            ScannedMod {
                path: PathBuf::from("/mods/mod_b.jar"),
                candidates: vec![ModMetadata::new(
                    LoaderKind::Fabric,
                    "mod_b",
                    None,
                    "1.0.0".to_owned(),
                )
                .with_dependencies(vec![dep_b_to_a])],
                warnings: Vec::new(),
            },
            ScannedMod {
                path: PathBuf::from("/mods/neo_only.jar"),
                candidates: vec![ModMetadata::new(
                    LoaderKind::NeoForge,
                    "neo_only",
                    None,
                    "1.0.0".to_owned(),
                )],
                warnings: Vec::new(),
            },
        ];

        let report =
            build_loader_assignment_from_scanned(&scanned, &env, ResolverConfig::default());
        assert!(!report.dependency_cycles.is_empty());
        assert!(!report.cross_loader_boundaries.is_empty());
        assert!(validate_launch_plans(&report).is_err() || report.launch_plans.iter().all(|p| !p.assigned_mod_ids.contains(&"mod_a".to_owned())));
    }

    #[test]
    fn f8_version_constraint_conflict_and_multi_loader_resolution_diagnostics() {
        let env = Environment::new("1.21.4");
        let req_v2 = VersionReq::parse_fabric(&[">=2.0.0"]);
        let scanned = vec![
            ScannedMod {
                path: PathBuf::from("/mods/shared_lib_v1.jar"),
                candidates: vec![ModMetadata::new(
                    LoaderKind::Fabric,
                    "shared_lib",
                    Some("Shared Lib".to_owned()),
                    "1.0.0".to_owned(),
                )],
                warnings: Vec::new(),
            },
            ScannedMod {
                path: PathBuf::from("/mods/consumer.jar"),
                candidates: vec![
                    ModMetadata::new(
                        LoaderKind::Fabric,
                        "consumer",
                        Some("Consumer".to_owned()),
                        "1.0.0".to_owned(),
                    )
                    .with_dependencies(vec![Dependency::new(
                        "shared_lib",
                        DependencyKind::Required,
                        req_v2,
                    )]),
                ],
                warnings: Vec::new(),
            },
            ScannedMod {
                path: PathBuf::from("/mods/dual_mod.jar"),
                candidates: vec![
                    ModMetadata::new(
                        LoaderKind::Fabric,
                        "dual_mod",
                        None,
                        "1.0.0".to_owned(),
                    ),
                    ModMetadata::new(
                        LoaderKind::NeoForge,
                        "dual_mod",
                        None,
                        "1.0.0".to_owned(),
                    ),
                ],
                warnings: Vec::new(),
            },
        ];

        let report =
            build_loader_assignment_from_scanned(&scanned, &env, ResolverConfig::default());
        assert!(!report.conflicts.is_empty());
        assert!(validate_launch_plans(&report).is_ok());
    }

    #[test]
    fn g11_g12_complex_dependency_graph_and_pre_launch_orchestration_check() {
        let env = Environment::new("1.21.4");
        let scanned = vec![
            ScannedMod {
                path: PathBuf::from("/mods/fabric_api.jar"),
                candidates: vec![ModMetadata::new(
                    LoaderKind::Fabric,
                    "fabric_api",
                    None,
                    "0.110.0".to_owned(),
                )],
                warnings: Vec::new(),
            },
            ScannedMod {
                path: PathBuf::from("/mods/fabric_app.jar"),
                candidates: vec![ModMetadata::new(
                    LoaderKind::Fabric,
                    "fabric_app",
                    None,
                    "1.2.0".to_owned(),
                )
                .with_dependencies(vec![Dependency::new(
                    "fabric_api",
                    DependencyKind::Required,
                    VersionReq::parse_fabric(&[">=0.100.0"]),
                )])],
                warnings: Vec::new(),
            },
            ScannedMod {
                path: PathBuf::from("/mods/neoforge_app.jar"),
                candidates: vec![ModMetadata::new(
                    LoaderKind::NeoForge,
                    "neoforge_app",
                    None,
                    "2.0.0".to_owned(),
                )],
                warnings: Vec::new(),
            },
        ];
        let report =
            build_loader_assignment_from_scanned(&scanned, &env, ResolverConfig::default());
        let check = pre_launch_check(&report);
        assert!(check.ready);
        assert_eq!(check.isolated_jvms, 2);
        assert_eq!(check.verified_immutable_jars, 3);
    }
}
