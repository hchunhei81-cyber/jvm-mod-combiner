use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};

/// P2-4-21..23: Read-only Create mod JAR inventory (never mutates JARs).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateInstallInventory {
    pub mods_dir: PathBuf,
    pub mod_jars: Vec<String>,
    pub real_create_jar_present: bool,
    pub mod_jar_mutation_count: u64,
}

pub fn scan_create_mods_read_only(mods_dir: &Path) -> CreateInstallInventory {
    let mut mod_jars = Vec::new();
    if let Ok(entries) = std::fs::read_dir(mods_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.to_ascii_lowercase().ends_with(".jar") {
                mod_jars.push(name);
            }
        }
    }
    mod_jars.sort();
    let real_create_jar_present = mod_jars
        .iter()
        .any(|n| n.to_ascii_lowercase().contains("create"));
    CreateInstallInventory {
        mods_dir: mods_dir.to_path_buf(),
        mod_jars,
        real_create_jar_present,
        mod_jar_mutation_count: 0,
    }
}

/// P2-4-24..30: Create kinetic coupling & SU stress network solver.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum GearCoupling {
    DirectShaft,
    AdjacentSameCog,
    SmallToLargeCog,
    LargeToSmallCog,
    RotationSpeedController { ratio: f64 },
}

impl GearCoupling {
    pub fn multiplier(self) -> f64 {
        match self {
            Self::DirectShaft => 1.0,
            Self::AdjacentSameCog => -1.0,
            Self::SmallToLargeCog => -0.5,
            Self::LargeToSmallCog => -2.0,
            Self::RotationSpeedController { ratio } => ratio,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct KineticNodeSpec {
    pub entity_id: String,
    pub block_id: String,
    pub base_capacity_su_per_rpm: f64,
    pub impact_per_rpm: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct KineticEdge {
    pub from: String,
    pub to: String,
    pub coupling: GearCoupling,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SolvedKineticNetwork {
    pub node_rpms: BTreeMap<String, f64>,
    pub total_capacity_su: f64,
    pub total_stress_su: f64,
    pub overstressed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DrivetrainSolveError {
    MissingSourceNode(String),
    GearRatioConflict { node: String },
    NonFiniteSpeed { node: String },
}

pub fn solve_drivetrain(
    nodes: &[KineticNodeSpec],
    edges: &[KineticEdge],
    source_id: &str,
    source_rpm: f64,
) -> Result<SolvedKineticNetwork, DrivetrainSolveError> {
    if !source_rpm.is_finite() {
        return Err(DrivetrainSolveError::NonFiniteSpeed {
            node: source_id.to_owned(),
        });
    }
    let node_map: BTreeMap<&str, &KineticNodeSpec> =
        nodes.iter().map(|n| (n.entity_id.as_str(), n)).collect();
    if !node_map.contains_key(source_id) {
        return Err(DrivetrainSolveError::MissingSourceNode(source_id.to_owned()));
    }

    let mut adj: BTreeMap<&str, Vec<(&str, f64)>> = BTreeMap::new();
    for e in edges {
        let m = e.coupling.multiplier();
        adj.entry(e.from.as_str()).or_default().push((e.to.as_str(), m));
        if m.abs() > f64::EPSILON {
            adj.entry(e.to.as_str())
                .or_default()
                .push((e.from.as_str(), 1.0 / m));
        }
    }

    let mut rpms: BTreeMap<String, f64> = BTreeMap::new();
    rpms.insert(source_id.to_owned(), source_rpm);
    let mut q = VecDeque::new();
    q.push_back(source_id);

    while let Some(cur) = q.pop_front() {
        let cur_rpm = rpms[cur];
        if let Some(neighbors) = adj.get(cur) {
            for &(next, mult) in neighbors {
                let next_rpm = cur_rpm * mult;
                if !next_rpm.is_finite() {
                    return Err(DrivetrainSolveError::NonFiniteSpeed {
                        node: next.to_owned(),
                    });
                }
                if let Some(&existing) = rpms.get(next) {
                    if (existing - next_rpm).abs() > 1e-3 {
                        return Err(DrivetrainSolveError::GearRatioConflict {
                            node: next.to_owned(),
                        });
                    }
                } else {
                    rpms.insert(next.to_owned(), next_rpm);
                    q.push_back(next);
                }
            }
        }
    }

    let mut total_capacity_su = 0.0;
    let mut total_stress_su = 0.0;
    for spec in nodes {
        if let Some(&rpm) = rpms.get(&spec.entity_id) {
            let abs_rpm = rpm.abs();
            total_capacity_su += spec.base_capacity_su_per_rpm * abs_rpm;
            total_stress_su += spec.impact_per_rpm * abs_rpm;
        }
    }

    Ok(SolvedKineticNetwork {
        node_rpms: rpms,
        total_capacity_su,
        total_stress_su,
        overstressed: total_stress_su > total_capacity_su + 1e-6,
    })
}

/// P2-4-31..40: Cross-loader mechanical state reconciliation after crash/recovery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReconcileSnapshot {
    pub authority_epoch: u64,
    pub structure_id: String,
    pub structure_version: u64,
    pub entity_id: String,
    pub node_version: u64,
    pub rpm: i32,
    pub progress_pct: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReconcileDecision {
    InSync,
    MirrorRepaired { updated_node_version: u64 },
    RejectedStaleEpoch { incoming_epoch: u64, known_epoch: u64 },
    RejectedStaleVersion { incoming_version: u64, known_version: u64 },
}

pub fn reconcile_recovered_state(
    fabric_auth: &ReconcileSnapshot,
    neoforge_mirror: &ReconcileSnapshot,
) -> ReconcileDecision {
    if fabric_auth.authority_epoch < neoforge_mirror.authority_epoch {
        return ReconcileDecision::RejectedStaleEpoch {
            incoming_epoch: fabric_auth.authority_epoch,
            known_epoch: neoforge_mirror.authority_epoch,
        };
    }
    if fabric_auth.authority_epoch == neoforge_mirror.authority_epoch
        && (fabric_auth.structure_version < neoforge_mirror.structure_version
            || (fabric_auth.structure_version == neoforge_mirror.structure_version
                && fabric_auth.node_version < neoforge_mirror.node_version))
    {
        return ReconcileDecision::RejectedStaleVersion {
            incoming_version: fabric_auth.node_version,
            known_version: neoforge_mirror.node_version,
        };
    }
    if fabric_auth == neoforge_mirror {
        ReconcileDecision::InSync
    } else {
        ReconcileDecision::MirrorRepaired {
            updated_node_version: fabric_auth.node_version,
        }
    }
}

/// P2-4-41..50: Independent Stage P2-4 Certification Gate.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StageP24CertificationReadiness {
    pub wal_deep_audit_verified: bool,
    pub create_drivetrain_solver_verified: bool,
    pub real_create_mod_jar_present: bool,
    pub reconciliation_verified: bool,
    pub three_jvm_e2e_verified: bool,
    pub thirty_minutes_soak_verified: bool,
    pub two_hours_soak_verified: bool,
    pub eight_hours_soak_verified: bool,
}

impl StageP24CertificationReadiness {
    pub fn p2_4_engineering_verified(
        &self,
        mutation_gate: bool,
        transaction_ready: bool,
        ax_executor: bool,
    ) -> bool {
        !mutation_gate
            && !transaction_ready
            && !ax_executor
            && self.wal_deep_audit_verified
            && self.create_drivetrain_solver_verified
            && self.reconciliation_verified
            && self.three_jvm_e2e_verified
    }

    pub fn full_long_soak_and_real_create_certified(&self) -> bool {
        self.real_create_mod_jar_present
            && self.thirty_minutes_soak_verified
            && self.two_hours_soak_verified
            && self.eight_hours_soak_verified
    }
}

/// P2-5-21..30: Read-only Create JAR/ZIP archive inspector (metadata + recipe paths, zero mutation).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateJarInspection {
    pub jar_path: PathBuf,
    pub mod_metadata_found: bool,
    pub loader_declared: String,
    pub detected_create_version: Option<String>,
    pub create_recipes_found: Vec<String>,
    pub parsed_recipe_types: Vec<String>,
    pub is_real_user_mod_jar: bool,
    pub mod_jar_mutation_count: u64,
}

fn extract_quoted_field(text: &str, key: &str) -> Option<String> {
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix(key) {
            let rest = rest.trim_start();
            if let Some(after_eq) = rest.strip_prefix('=') {
                let val = after_eq.trim().trim_matches('"').trim_matches('\'');
                if !val.is_empty() {
                    return Some(val.to_owned());
                }
            }
        }
    }
    None
}

pub fn inspect_create_jar_archive_read_only(
    jar_path: &Path,
    is_real_user_mod_jar: bool,
) -> Result<CreateJarInspection, String> {
    use std::io::Read;
    let file = std::fs::File::open(jar_path).map_err(|e| format!("open jar failed: {e}"))?;
    let mut archive = zip::ZipArchive::new(file).map_err(|e| format!("invalid zip/jar: {e}"))?;
    let mut mod_metadata_found = false;
    let mut loader_declared = "unknown".to_owned();
    let mut detected_create_version = None;
    let mut create_recipes_found = Vec::new();
    let mut parsed_recipe_types = Vec::new();

    for idx in 0..archive.len() {
        let mut entry = archive
            .by_index(idx)
            .map_err(|e| format!("zip entry error: {e}"))?;
        let name = entry
            .name()
            .map_err(|e| format!("invalid zip entry name: {e}"))?
            .into_owned();
        if name == "META-INF/neoforge.mods.toml" || name == "META-INF/mods.toml" {
            mod_metadata_found = true;
            loader_declared = "neoforge".to_owned();
            let mut buf = String::new();
            let _ = entry.take(65536).read_to_string(&mut buf);
            if detected_create_version.is_none() {
                detected_create_version = extract_quoted_field(&buf, "version");
            }
        } else if name == "fabric.mod.json" {
            mod_metadata_found = true;
            loader_declared = "fabric".to_owned();
            let mut buf = String::new();
            let _ = entry.take(65536).read_to_string(&mut buf);
            if let Ok(val) = serde_json::from_str::<serde_json::Value>(&buf) {
                if let Some(v) = val.get("version").and_then(|v| v.as_str()) {
                    detected_create_version = Some(v.to_owned());
                }
            }
        } else if (name.starts_with("data/create/recipes/") || name.starts_with("data/create/recipe/"))
            && name.ends_with(".json")
        {
            create_recipes_found.push(name);
            let mut buf = String::new();
            let _ = entry.take(65536).read_to_string(&mut buf);
            if let Ok(val) = serde_json::from_str::<serde_json::Value>(&buf) {
                if let Some(t) = val.get("type").and_then(|v| v.as_str()) {
                    if !parsed_recipe_types.contains(&t.to_owned()) {
                        parsed_recipe_types.push(t.to_owned());
                    }
                }
            }
        }
    }
    create_recipes_found.sort();
    parsed_recipe_types.sort();
    Ok(CreateJarInspection {
        jar_path: jar_path.to_path_buf(),
        mod_metadata_found,
        loader_declared,
        detected_create_version,
        create_recipes_found,
        parsed_recipe_types,
        is_real_user_mod_jar,
        mod_jar_mutation_count: 0,
    })
}

/// P2-6-11..20: Frozen Stage M/P2-6 Soak Threshold Auditor.
#[derive(Debug, Clone, PartialEq)]
pub struct SoakThresholdAudit {
    pub wall_secs: u64,
    pub required_wall_secs: u64,
    pub rss_slope_kib_per_min: f64,
    pub heap_growth_kib: u64,
    pub max_gc_pause_ms: u64,
    pub databus_p99_us: u64,
    pub overlay_p95_us: u64,
    pub overlay_p99_us: u64,
    pub thread_delta: i64,
    pub fd_delta: i64,
    pub mirror_mismatch_count: u64,
    pub world_unload_failures: u64,
}

impl SoakThresholdAudit {
    pub fn passes_frozen_thresholds(&self) -> bool {
        self.wall_secs >= self.required_wall_secs
            && self.rss_slope_kib_per_min <= 1024.0
            && self.heap_growth_kib <= 65_536
            && self.max_gc_pause_ms <= 250
            && self.databus_p99_us <= 25_000
            && self.overlay_p95_us <= 25_000
            && self.overlay_p99_us <= 50_000
            && self.thread_delta <= 16
            && self.fd_delta <= 32
            && self.mirror_mismatch_count == 0
            && self.world_unload_failures == 0
    }
}

/// P2-6-41..50: Production Readiness Certification Gate.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StageP26CertificationReadiness {
    pub wal_bounded_index_verified: bool,
    pub soak_validator_ready: bool,
    pub thirty_minutes_soak_verified: bool,
    pub two_hours_soak_verified: bool,
    pub eight_hours_soak_verified: bool,
    pub create_jar_version_and_recipe_parser_verified: bool,
    pub real_create_mod_jar_calibrated: bool,
    pub topology_su_rpm_reconciliation_verified: bool,
    pub three_jvm_overlay_tui_verified: bool,
}

impl StageP26CertificationReadiness {
    pub fn p2_6_engineering_verified(
        &self,
        mutation_gate: bool,
        transaction_ready: bool,
        ax_executor: bool,
    ) -> bool {
        !mutation_gate
            && !transaction_ready
            && !ax_executor
            && self.wal_bounded_index_verified
            && self.soak_validator_ready
            && self.create_jar_version_and_recipe_parser_verified
            && self.topology_su_rpm_reconciliation_verified
            && self.three_jvm_overlay_tui_verified
    }

    pub fn p2_6_production_certified(&self) -> bool {
        self.thirty_minutes_soak_verified
            && self.two_hours_soak_verified
            && self.eight_hours_soak_verified
            && self.real_create_mod_jar_calibrated
    }
}

/// P2-8: Policy status for 8-hour soak (never disguised as PASS when skipped).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EightHourSoakPolicyStatus {
    Pending,
    SkippedByPolicy,
    Verified,
}

impl EightHourSoakPolicyStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "PENDING",
            Self::SkippedByPolicy => "SKIPPED_BY_POLICY",
            Self::Verified => "VERIFIED",
        }
    }
}

/// P2-8: Conditional Production Certification (Plan B: 2h Soak cap, 8h SKIPPED_BY_POLICY).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StageP28ConditionalCertification {
    pub thirty_minutes_soak_verified: bool,
    pub two_hours_soak_verified: bool,
    pub eight_hours_soak_policy: EightHourSoakPolicyStatus,
    pub wal_lifecycle_verified: bool,
    pub three_jvm_overlay_verified: bool,
    pub real_create_jar_calibrated: bool,
}

impl StageP28ConditionalCertification {
    pub fn conditional_certified(
        &self,
        mutation_gate: bool,
        transaction_ready: bool,
        ax_executor: bool,
    ) -> bool {
        !mutation_gate
            && !transaction_ready
            && !ax_executor
            && self.thirty_minutes_soak_verified
            && self.two_hours_soak_verified
            && self.eight_hours_soak_policy != EightHourSoakPolicyStatus::Pending
            && self.wal_lifecycle_verified
            && self.three_jvm_overlay_verified
    }

    pub fn full_unconditional_certified(&self) -> bool {
        self.thirty_minutes_soak_verified
            && self.two_hours_soak_verified
            && self.eight_hours_soak_policy == EightHourSoakPolicyStatus::Verified
            && self.real_create_jar_calibrated
    }
}

/// P2-11-01..20: Mechanical structure lifecycle, Assembly Nonce, retired node ID guard, merge/split.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedStructure {
    pub structure_id: String,
    pub structure_version: u64,
    pub assembly_nonce: u64,
    pub members: Vec<String>,
    pub disassembled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StructureLifecycleError {
    NotFound(String),
    AlreadyDisassembled(String),
    RetiredNodeIdReuse(String),
    StaleStructureVersionOrNonce { expected_v: u64, actual_v: u64, expected_n: u64, actual_n: u64 },
}

#[derive(Debug, Default)]
pub struct StructureLifecycleManager {
    next_id: u64,
    next_nonce: u64,
    pub structures: BTreeMap<String, ManagedStructure>,
    pub retired_node_ids: std::collections::BTreeSet<String>,
}

impl StructureLifecycleManager {
    pub fn assemble(&mut self, members: Vec<String>) -> Result<ManagedStructure, StructureLifecycleError> {
        for m in &members {
            if self.retired_node_ids.contains(m) {
                return Err(StructureLifecycleError::RetiredNodeIdReuse(m.clone()));
            }
        }
        self.next_id += 1;
        self.next_nonce += 1;
        let id = format!("struct-{}", self.next_id);
        let s = ManagedStructure {
            structure_id: id.clone(),
            structure_version: 1,
            assembly_nonce: self.next_nonce,
            members,
            disassembled: false,
        };
        self.structures.insert(id, s.clone());
        Ok(s)
    }

    pub fn add_member(
        &mut self,
        structure_id: &str,
        expected_version: u64,
        expected_nonce: u64,
        new_member: String,
    ) -> Result<ManagedStructure, StructureLifecycleError> {
        if self.retired_node_ids.contains(&new_member) {
            return Err(StructureLifecycleError::RetiredNodeIdReuse(new_member));
        }
        let s = self
            .structures
            .get_mut(structure_id)
            .ok_or_else(|| StructureLifecycleError::NotFound(structure_id.to_owned()))?;
        if s.disassembled {
            return Err(StructureLifecycleError::AlreadyDisassembled(structure_id.to_owned()));
        }
        if s.structure_version != expected_version || s.assembly_nonce != expected_nonce {
            return Err(StructureLifecycleError::StaleStructureVersionOrNonce {
                expected_v: expected_version,
                actual_v: s.structure_version,
                expected_n: expected_nonce,
                actual_n: s.assembly_nonce,
            });
        }
        self.next_nonce += 1;
        s.structure_version += 1;
        s.assembly_nonce = self.next_nonce;
        s.members.push(new_member);
        Ok(s.clone())
    }

    pub fn disassemble(&mut self, structure_id: &str) -> Result<(), StructureLifecycleError> {
        let s = self
            .structures
            .get_mut(structure_id)
            .ok_or_else(|| StructureLifecycleError::NotFound(structure_id.to_owned()))?;
        if s.disassembled {
            return Err(StructureLifecycleError::AlreadyDisassembled(structure_id.to_owned()));
        }
        s.disassembled = true;
        s.structure_version += 1;
        for m in &s.members {
            self.retired_node_ids.insert(m.clone());
        }
        Ok(())
    }

    pub fn merge(&mut self, target_id: &str, source_id: &str) -> Result<ManagedStructure, StructureLifecycleError> {
        let src_members = {
            let src = self
                .structures
                .get_mut(source_id)
                .ok_or_else(|| StructureLifecycleError::NotFound(source_id.to_owned()))?;
            if src.disassembled {
                return Err(StructureLifecycleError::AlreadyDisassembled(source_id.to_owned()));
            }
            src.disassembled = true;
            src.structure_version += 1;
            std::mem::take(&mut src.members)
        };
        let tgt = self
            .structures
            .get_mut(target_id)
            .ok_or_else(|| StructureLifecycleError::NotFound(target_id.to_owned()))?;
        if tgt.disassembled {
            return Err(StructureLifecycleError::AlreadyDisassembled(target_id.to_owned()));
        }
        self.next_nonce += 1;
        tgt.structure_version += 1;
        tgt.assembly_nonce = self.next_nonce;
        tgt.members.extend(src_members);
        Ok(tgt.clone())
    }

    /// P2-12-11..20: Persist & recover full lifecycle state (structures, assembly_nonce, retired_node_ids).
    pub fn persist_to_file(&self, path: &Path) -> Result<(), String> {
        let json = serde_json::json!({
            "next_id": self.next_id,
            "next_nonce": self.next_nonce,
            "retired_node_ids": self.retired_node_ids.iter().cloned().collect::<Vec<_>>(),
            "structures": self.structures.values().map(|s| serde_json::json!({
                "structure_id": s.structure_id,
                "structure_version": s.structure_version,
                "assembly_nonce": s.assembly_nonce,
                "members": s.members,
                "disassembled": s.disassembled,
            })).collect::<Vec<_>>(),
        });
        std::fs::write(path, serde_json::to_string_pretty(&json).unwrap())
            .map_err(|e| format!("persist lifecycle failed: {e}"))
    }

    pub fn recover_from_file(path: &Path) -> Result<Self, String> {
        let raw = std::fs::read_to_string(path).map_err(|e| format!("read lifecycle failed: {e}"))?;
        let val: serde_json::Value =
            serde_json::from_str(&raw).map_err(|e| format!("corrupt lifecycle json: {e}"))?;
        let mut mgr = Self {
            next_id: val["next_id"].as_u64().ok_or("missing next_id")?,
            next_nonce: val["next_nonce"].as_u64().ok_or("missing next_nonce")?,
            structures: BTreeMap::new(),
            retired_node_ids: std::collections::BTreeSet::new(),
        };
        if let Some(arr) = val["retired_node_ids"].as_array() {
            for item in arr {
                if let Some(s) = item.as_str() {
                    mgr.retired_node_ids.insert(s.to_owned());
                }
            }
        }
        if let Some(arr) = val["structures"].as_array() {
            for item in arr {
                let s = ManagedStructure {
                    structure_id: item["structure_id"].as_str().ok_or("missing structure_id")?.to_owned(),
                    structure_version: item["structure_version"].as_u64().ok_or("missing structure_version")?,
                    assembly_nonce: item["assembly_nonce"].as_u64().ok_or("missing assembly_nonce")?,
                    members: item["members"]
                        .as_array()
                        .ok_or("missing members")?
                        .iter()
                        .filter_map(|m| m.as_str().map(str::to_owned))
                        .collect(),
                    disassembled: item["disassembled"].as_bool().ok_or("missing disassembled")?,
                };
                mgr.structures.insert(s.structure_id.clone(), s);
            }
        }
        Ok(mgr)
    }

    /// P2-13-01..20 & P2-14-01..20: Atomic CRC32-checked persistence with exclusive PID lockfile & dir fsync.
    pub fn persist_atomic_checked(&self, path: &Path, inject_abort_tmp: bool) -> Result<(), String> {
        use std::io::Write;
        let lock_path = path.with_extension("lock");
        let mut lock_file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&lock_path)
            .map_err(|_| format!("lifecycle lock held by another instance: {}", lock_path.display()))?;
        let _ = writeln!(lock_file, "pid={}", std::process::id());
        let _ = lock_file.sync_all();

        let res = (|| -> Result<(), String> {
            let payload = serde_json::json!({
                "next_id": self.next_id,
                "next_nonce": self.next_nonce,
                "retired_node_ids": self.retired_node_ids.iter().cloned().collect::<Vec<_>>(),
                "structures": self.structures.values().map(|s| serde_json::json!({
                    "structure_id": s.structure_id,
                    "structure_version": s.structure_version,
                    "assembly_nonce": s.assembly_nonce,
                    "members": s.members,
                    "disassembled": s.disassembled,
                })).collect::<Vec<_>>(),
            })
            .to_string();
            let crc = simple_crc32(&payload);
            let envelope = format!("LC1|{crc:08x}|{payload}\n");
            let tmp_path = path.with_extension("tmp");
            {
                let mut f = std::fs::File::create(&tmp_path)
                    .map_err(|e| format!("create tmp failed: {e}"))?;
                f.write_all(envelope.as_bytes())
                    .map_err(|e| format!("write tmp failed: {e}"))?;
                f.sync_all().map_err(|e| format!("sync tmp failed: {e}"))?;
            }
            if inject_abort_tmp {
                return Err("INJECTED_ABORT_BEFORE_ATOMIC_RENAME".to_owned());
            }
            std::fs::rename(&tmp_path, path).map_err(|e| format!("atomic rename failed: {e}"))?;
            if let Some(parent) = path.parent() {
                if let Ok(dir_f) = std::fs::File::open(parent) {
                    let _ = dir_f.sync_all();
                }
            }
            Ok(())
        })();

        let _ = std::fs::remove_file(&lock_path);
        res
    }

    pub fn recover_atomic_checked(path: &Path) -> Result<Self, String> {
        let raw = std::fs::read_to_string(path).map_err(|e| format!("read lifecycle failed: {e}"))?;
        let trimmed = raw.trim_end_matches('\n');
        let mut parts = trimmed.splitn(3, '|');
        let prefix = parts.next().ok_or("missing prefix")?;
        let crc_hex = parts.next().ok_or("missing crc")?;
        let payload = parts.next().ok_or("missing payload")?;
        if prefix != "LC1" {
            return Err(format!("unsupported lifecycle prefix: {prefix}"));
        }
        let expected_crc =
            u32::from_str_radix(crc_hex, 16).map_err(|_| "invalid crc hex".to_owned())?;
        if simple_crc32(payload) != expected_crc {
            return Err("checksum mismatch (corrupted or truncated lifecycle file)".to_owned());
        }
        let val: serde_json::Value =
            serde_json::from_str(payload).map_err(|e| format!("corrupt lifecycle json: {e}"))?;
        let mut mgr = Self {
            next_id: val["next_id"].as_u64().ok_or("missing next_id")?,
            next_nonce: val["next_nonce"].as_u64().ok_or("missing next_nonce")?,
            structures: BTreeMap::new(),
            retired_node_ids: std::collections::BTreeSet::new(),
        };
        if let Some(arr) = val["retired_node_ids"].as_array() {
            for item in arr {
                if let Some(s) = item.as_str() {
                    mgr.retired_node_ids.insert(s.to_owned());
                }
            }
        }
        if let Some(arr) = val["structures"].as_array() {
            for item in arr {
                let s = ManagedStructure {
                    structure_id: item["structure_id"].as_str().ok_or("missing structure_id")?.to_owned(),
                    structure_version: item["structure_version"].as_u64().ok_or("missing structure_version")?,
                    assembly_nonce: item["assembly_nonce"].as_u64().ok_or("missing assembly_nonce")?,
                    members: item["members"]
                        .as_array()
                        .ok_or("missing members")?
                        .iter()
                        .filter_map(|m| m.as_str().map(str::to_owned))
                        .collect(),
                    disassembled: item["disassembled"].as_bool().ok_or("missing disassembled")?,
                };
                mgr.structures.insert(s.structure_id.clone(), s);
            }
        }
        Ok(mgr)
    }
}

fn simple_crc32(s: &str) -> u32 {
    let mut crc: u32 = 0xffff_ffff;
    for &b in s.as_bytes() {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}

/// P2-13-31..40: NeoForge full-snapshot + incremental structure mirror with stale-epoch/dup/ooo guards.
#[derive(Debug, Default)]
pub struct NeoForgeStructureMirror {
    pub known_authority_epoch: u64,
    pub structures: BTreeMap<String, ManagedStructure>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MirrorApplyStatus {
    Applied,
    RejectedStaleEpoch,
    RejectedDuplicateOrOutOfOrder,
}

impl NeoForgeStructureMirror {
    pub fn apply_update(&mut self, epoch: u64, s: ManagedStructure) -> MirrorApplyStatus {
        if epoch < self.known_authority_epoch {
            return MirrorApplyStatus::RejectedStaleEpoch;
        }
        if epoch > self.known_authority_epoch {
            self.known_authority_epoch = epoch;
        }
        if let Some(cur) = self.structures.get(&s.structure_id) {
            if s.structure_version <= cur.structure_version {
                return MirrorApplyStatus::RejectedDuplicateOrOutOfOrder;
            }
        }
        self.structures.insert(s.structure_id.clone(), s);
        MirrorApplyStatus::Applied
    }
}

/// P2-9-01..10: Create mod version compatibility matrix (fail-closed on unknown).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CreateCompatStatus {
    Compatible { target_mc: &'static str, loader: &'static str },
    IncompatibleFailClosed { reason: String },
}

pub fn check_create_version_compat(mc_version: &str, loader: &str, create_version: &str) -> CreateCompatStatus {
    match (mc_version, loader) {
        ("1.21.4", "neoforge") | ("1.21.1", "neoforge") if create_version.starts_with("6.0.") => {
            CreateCompatStatus::Compatible { target_mc: "1.21.x", loader: "neoforge" }
        }
        ("1.20.1", "forge") if create_version.starts_with("0.5.1") => {
            CreateCompatStatus::Compatible { target_mc: "1.20.1", loader: "forge" }
        }
        ("1.20.1", "fabric") if create_version.starts_with("0.5.1") => {
            CreateCompatStatus::Compatible { target_mc: "1.20.1", loader: "fabric" }
        }
        _ => CreateCompatStatus::IncompatibleFailClosed {
            reason: format!("unsupported tuple mc={mc_version} loader={loader} create={create_version}"),
        },
    }
}

/// P2-9-11..20: Create recipe JSON & mechanical block power model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedCreateRecipe {
    pub recipe_type: String,
    pub processing_time_ticks: u32,
    pub heat_requirement: String,
}

pub fn parse_create_recipe_json(raw_json: &str) -> Result<ParsedCreateRecipe, String> {
    let val: serde_json::Value =
        serde_json::from_str(raw_json).map_err(|e| format!("invalid recipe json: {e}"))?;
    let recipe_type = val
        .get("type")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "missing recipe type".to_owned())?
        .to_owned();
    if !recipe_type.starts_with("create:") {
        return Err(format!("non-create recipe type: {recipe_type}"));
    }
    let processing_time_ticks = val
        .get("processingTime")
        .and_then(|v| v.as_u64())
        .unwrap_or(100) as u32;
    let heat_requirement = val
        .get("heatRequirement")
        .and_then(|v| v.as_str())
        .unwrap_or("none")
        .to_owned();
    Ok(ParsedCreateRecipe {
        recipe_type,
        processing_time_ticks,
        heat_requirement,
    })
}

pub fn create_block_power_profile(block_id: &str) -> Option<(f64, f64)> {
    // Returns (base_capacity_su_per_rpm, impact_per_rpm)
    match block_id {
        "create:water_wheel" => Some((32.0, 0.0)),
        "create:large_water_wheel" => Some((128.0, 0.0)),
        "create:mechanical_press" => Some((0.0, 8.0)),
        "create:mechanical_mixer" => Some((0.0, 4.0)),
        "create:crushing_wheel" => Some((0.0, 8.0)),
        "create:cogwheel" | "create:large_cogwheel" | "create:shaft" => Some((0.0, 0.0)),
        _ => None,
    }
}

/// P2-5-41..50: Independent Stage P2-5 Certification Gate.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StageP25CertificationReadiness {
    pub wal_full_payload_and_toctou_verified: bool,
    pub soak_framework_ready_for_2h_8h: bool,
    pub thirty_minutes_soak_verified: bool,
    pub two_hours_soak_verified: bool,
    pub eight_hours_soak_verified: bool,
    pub create_jar_readonly_scanner_verified: bool,
    pub real_create_mod_jar_calibrated: bool,
    pub mechanical_state_epoch_consistency_verified: bool,
    pub three_jvm_overlay_tui_verified: bool,
}

impl StageP25CertificationReadiness {
    pub fn p2_5_engineering_verified(
        &self,
        mutation_gate: bool,
        transaction_ready: bool,
        ax_executor: bool,
    ) -> bool {
        !mutation_gate
            && !transaction_ready
            && !ax_executor
            && self.wal_full_payload_and_toctou_verified
            && self.soak_framework_ready_for_2h_8h
            && self.create_jar_readonly_scanner_verified
            && self.mechanical_state_epoch_consistency_verified
            && self.three_jvm_overlay_tui_verified
    }

    pub fn p2_5_full_long_runtime_certified(&self) -> bool {
        self.thirty_minutes_soak_verified
            && self.two_hours_soak_verified
            && self.eight_hours_soak_verified
            && self.real_create_mod_jar_calibrated
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn p2_4_create_drivetrain_gear_ratios_and_overstress() {
        let nodes = vec![
            KineticNodeSpec {
                entity_id: "water-wheel-1".into(),
                block_id: "create:water_wheel".into(),
                base_capacity_su_per_rpm: 32.0,
                impact_per_rpm: 0.0,
            },
            KineticNodeSpec {
                entity_id: "cog-small-1".into(),
                block_id: "create:cogwheel".into(),
                base_capacity_su_per_rpm: 0.0,
                impact_per_rpm: 0.0,
            },
            KineticNodeSpec {
                entity_id: "press-1".into(),
                block_id: "create:mechanical_press".into(),
                base_capacity_su_per_rpm: 0.0,
                impact_per_rpm: 8.0,
            },
        ];
        let edges = vec![
            KineticEdge {
                from: "water-wheel-1".into(),
                to: "cog-small-1".into(),
                coupling: GearCoupling::DirectShaft,
            },
            KineticEdge {
                from: "cog-small-1".into(),
                to: "press-1".into(),
                coupling: GearCoupling::LargeToSmallCog, // -2.0x speed
            },
        ];
        let solved = solve_drivetrain(&nodes, &edges, "water-wheel-1", 16.0).unwrap();
        assert!((solved.node_rpms["press-1"] - (-32.0)).abs() < 1e-6);
        assert!((solved.total_capacity_su - 512.0).abs() < 1e-6);
        assert!((solved.total_stress_su - 256.0).abs() < 1e-6);
        assert!(!solved.overstressed);

        // Overstressed case: 128 RPM at source -> 256 RPM at press -> 2048 SU > capacity? Wait: capacity=128*32=4096,
        // so test with a conflicting gear loop instead:
        let conflict_edges = vec![
            edges[0].clone(),
            edges[1].clone(),
            KineticEdge {
                from: "water-wheel-1".into(),
                to: "press-1".into(),
                coupling: GearCoupling::DirectShaft,
            },
        ];
        assert_eq!(
            solve_drivetrain(&nodes, &conflict_edges, "water-wheel-1", 16.0),
            Err(DrivetrainSolveError::GearRatioConflict {
                node: "press-1".into()
            })
        );
    }

    #[test]
    fn p2_4_reconciliation_and_readiness_gates() {
        let auth = ReconcileSnapshot {
            authority_epoch: 3,
            structure_id: "s1".into(),
            structure_version: 2,
            entity_id: "press-1".into(),
            node_version: 5,
            rpm: 32,
            progress_pct: 50,
        };
        let stale_epoch = ReconcileSnapshot {
            authority_epoch: 2,
            node_version: 4,
            ..auth.clone()
        };
        assert_eq!(
            reconcile_recovered_state(&stale_epoch, &auth),
            ReconcileDecision::RejectedStaleEpoch {
                incoming_epoch: 2,
                known_epoch: 3
            }
        );
        assert_eq!(
            reconcile_recovered_state(&auth, &stale_epoch),
            ReconcileDecision::MirrorRepaired {
                updated_node_version: 5
            }
        );

        let inv = scan_create_mods_read_only(Path::new("/Users/otis/jvm-mod-combiner/sandbox/mods"));
        assert_eq!(inv.mod_jar_mutation_count, 0);

        let ready = StageP24CertificationReadiness {
            wal_deep_audit_verified: true,
            create_drivetrain_solver_verified: true,
            real_create_mod_jar_present: false,
            reconciliation_verified: true,
            three_jvm_e2e_verified: true,
            thirty_minutes_soak_verified: true,
            two_hours_soak_verified: false,
            eight_hours_soak_verified: false,
        };
        assert!(ready.p2_4_engineering_verified(false, false, false));
        assert!(!ready.full_long_soak_and_real_create_certified());
    }

    #[test]
    fn p2_5_create_jar_readonly_inspector_fixture_and_gate() {
        use std::io::Write;
        let jar_path = std::env::temp_dir().join(format!("p2_5_create_fixture_{}.jar", std::process::id()));
        {
            let f = std::fs::File::create(&jar_path).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            let opts = zip::write::SimpleFileOptions::default();
            zw.start_file("META-INF/neoforge.mods.toml", opts).unwrap();
            zw.write_all(b"modId=\"create\"\n").unwrap();
            zw.start_file("data/create/recipe/pressing/iron_sheet.json", opts).unwrap();
            zw.write_all(b"{\"type\":\"create:pressing\"}").unwrap();
            zw.finish().unwrap();
        }
        let insp = inspect_create_jar_archive_read_only(&jar_path, false).unwrap();
        let _ = std::fs::remove_file(&jar_path);

        assert!(insp.mod_metadata_found);
        assert_eq!(insp.loader_declared, "neoforge");
        assert_eq!(insp.create_recipes_found, vec!["data/create/recipe/pressing/iron_sheet.json"]);
        assert!(!insp.is_real_user_mod_jar);
        assert_eq!(insp.mod_jar_mutation_count, 0);

        let gate = StageP25CertificationReadiness {
            wal_full_payload_and_toctou_verified: true,
            soak_framework_ready_for_2h_8h: true,
            thirty_minutes_soak_verified: true,
            two_hours_soak_verified: false,
            eight_hours_soak_verified: false,
            create_jar_readonly_scanner_verified: true,
            real_create_mod_jar_calibrated: false,
            mechanical_state_epoch_consistency_verified: true,
            three_jvm_overlay_tui_verified: true,
        };
        assert!(gate.p2_5_engineering_verified(false, false, false));
        assert!(!gate.p2_5_full_long_runtime_certified());
    }

    #[test]
    fn p2_6_create_version_parser_and_soak_threshold_audit() {
        use std::io::Write;
        let jar_path = std::env::temp_dir().join(format!("p2_6_create_ver_{}.jar", std::process::id()));
        {
            let f = std::fs::File::create(&jar_path).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            let opts = zip::write::SimpleFileOptions::default();
            zw.start_file("META-INF/neoforge.mods.toml", opts).unwrap();
            zw.write_all(b"modId=\"create\"\nversion=\"6.0.4\"\n").unwrap();
            zw.start_file("data/create/recipe/pressing/iron_sheet.json", opts).unwrap();
            zw.write_all(b"{\"type\":\"create:pressing\"}").unwrap();
            zw.finish().unwrap();
        }
        let insp = inspect_create_jar_archive_read_only(&jar_path, false).unwrap();
        let _ = std::fs::remove_file(&jar_path);
        assert_eq!(insp.detected_create_version.as_deref(), Some("6.0.4"));
        assert_eq!(insp.parsed_recipe_types, vec!["create:pressing"]);

        let soak_2h_pass = SoakThresholdAudit {
            wall_secs: 7205,
            required_wall_secs: 7200,
            rss_slope_kib_per_min: 120.0,
            heap_growth_kib: 4096,
            max_gc_pause_ms: 42,
            databus_p99_us: 3200,
            overlay_p95_us: 11000,
            overlay_p99_us: 18000,
            thread_delta: 1,
            fd_delta: 2,
            mirror_mismatch_count: 0,
            world_unload_failures: 0,
        };
        assert!(soak_2h_pass.passes_frozen_thresholds());

        let mut soak_8h_too_short = soak_2h_pass;
        soak_8h_too_short.required_wall_secs = 28800;
        assert!(!soak_8h_too_short.passes_frozen_thresholds());
    }

    #[test]
    fn p2_8_conditional_certification_policy_gate() {
        let cert = StageP28ConditionalCertification {
            thirty_minutes_soak_verified: true,
            two_hours_soak_verified: true,
            eight_hours_soak_policy: EightHourSoakPolicyStatus::SkippedByPolicy,
            wal_lifecycle_verified: true,
            three_jvm_overlay_verified: true,
            real_create_jar_calibrated: false,
        };
        assert_eq!(cert.eight_hours_soak_policy.as_str(), "SKIPPED_BY_POLICY");
        assert!(cert.conditional_certified(false, false, false));
        assert!(!cert.conditional_certified(true, false, false));
        assert!(!cert.full_unconditional_certified());
    }

    #[test]
    fn p2_9_create_compat_recipe_and_block_power_profiles() {
        assert_eq!(
            check_create_version_compat("1.21.4", "neoforge", "6.0.4"),
            CreateCompatStatus::Compatible { target_mc: "1.21.x", loader: "neoforge" }
        );
        assert!(matches!(
            check_create_version_compat("1.21.4", "forge", "6.0.4"),
            CreateCompatStatus::IncompatibleFailClosed { .. }
        ));

        let rec = parse_create_recipe_json(
            r#"{"type":"create:mixing","processingTime":200,"heatRequirement":"heated"}"#,
        )
        .unwrap();
        assert_eq!(rec.recipe_type, "create:mixing");
        assert_eq!(rec.processing_time_ticks, 200);
        assert_eq!(rec.heat_requirement, "heated");

        assert_eq!(create_block_power_profile("create:large_water_wheel"), Some((128.0, 0.0)));
        assert_eq!(create_block_power_profile("create:mechanical_press"), Some((0.0, 8.0)));
        assert_eq!(create_block_power_profile("unknown:block"), None);
    }

    #[test]
    fn p2_10_closed_loop_gear_trains_zero_rpm_and_su_overstress() {
        let cog_nodes: Vec<KineticNodeSpec> = (1..=4)
            .map(|i| KineticNodeSpec {
                entity_id: format!("cog-{i}"),
                block_id: "create:cogwheel".into(),
                base_capacity_su_per_rpm: if i == 1 { 32.0 } else { 0.0 },
                impact_per_rpm: 0.0,
            })
            .collect();

        // Valid 4-cog even-parity closed loop: +1 * -1 * -1 * -1 * -1 = +1
        let valid_loop = vec![
            KineticEdge { from: "cog-1".into(), to: "cog-2".into(), coupling: GearCoupling::AdjacentSameCog },
            KineticEdge { from: "cog-2".into(), to: "cog-3".into(), coupling: GearCoupling::AdjacentSameCog },
            KineticEdge { from: "cog-3".into(), to: "cog-4".into(), coupling: GearCoupling::AdjacentSameCog },
            KineticEdge { from: "cog-4".into(), to: "cog-1".into(), coupling: GearCoupling::AdjacentSameCog },
        ];
        let solved_loop = solve_drivetrain(&cog_nodes, &valid_loop, "cog-1", 16.0).unwrap();
        assert!((solved_loop.node_rpms["cog-2"] - (-16.0)).abs() < 1e-6);
        assert!((solved_loop.node_rpms["cog-3"] - 16.0).abs() < 1e-6);

        // Conflicting 3-cog odd-parity triangle: must fail with GearRatioConflict
        let odd_triangle = vec![
            KineticEdge { from: "cog-1".into(), to: "cog-2".into(), coupling: GearCoupling::AdjacentSameCog },
            KineticEdge { from: "cog-2".into(), to: "cog-3".into(), coupling: GearCoupling::AdjacentSameCog },
            KineticEdge { from: "cog-3".into(), to: "cog-1".into(), coupling: GearCoupling::AdjacentSameCog },
        ];
        assert!(matches!(
            solve_drivetrain(&cog_nodes[..3], &odd_triangle, "cog-1", 16.0),
            Err(DrivetrainSolveError::GearRatioConflict { .. })
        ));

        // Zero-RPM halted source
        let halted = solve_drivetrain(&cog_nodes, &valid_loop, "cog-1", 0.0).unwrap();
        assert!((halted.total_capacity_su - 0.0).abs() < 1e-6);
        assert!(!halted.overstressed);

        // Overstressed network: WaterWheel 16 RPM (512 SU) driving Press @ 32 RPM (256 SU) + 2x CrushingWheel @ 32 RPM (512 SU) = 768 SU > 512 SU
        let over_nodes = vec![
            KineticNodeSpec { entity_id: "ww".into(), block_id: "create:water_wheel".into(), base_capacity_su_per_rpm: 32.0, impact_per_rpm: 0.0 },
            KineticNodeSpec { entity_id: "press".into(), block_id: "create:mechanical_press".into(), base_capacity_su_per_rpm: 0.0, impact_per_rpm: 8.0 },
            KineticNodeSpec { entity_id: "crush".into(), block_id: "create:crushing_wheel".into(), base_capacity_su_per_rpm: 0.0, impact_per_rpm: 16.0 },
        ];
        let over_edges = vec![
            KineticEdge { from: "ww".into(), to: "press".into(), coupling: GearCoupling::LargeToSmallCog },
            KineticEdge { from: "press".into(), to: "crush".into(), coupling: GearCoupling::DirectShaft },
        ];
        let over_solved = solve_drivetrain(&over_nodes, &over_edges, "ww", 16.0).unwrap();
        assert!(over_solved.overstressed);
        assert!((over_solved.total_stress_su - 768.0).abs() < 1e-6);
        assert!((over_solved.total_capacity_su - 512.0).abs() < 1e-6);
    }

    #[test]
    fn p2_11_structure_lifecycle_nonce_retired_node_and_merge() {
        let mut mgr = StructureLifecycleManager::default();
        let s1 = mgr.assemble(vec!["n1".into(), "n2".into()]).unwrap();
        let s1_v2 = mgr.add_member(&s1.structure_id, 1, s1.assembly_nonce, "n3".into()).unwrap();
        assert_eq!(s1_v2.structure_version, 2);
        assert_ne!(s1_v2.assembly_nonce, s1.assembly_nonce);

        // Stale nonce/version rejected
        assert!(matches!(
            mgr.add_member(&s1.structure_id, 1, s1.assembly_nonce, "n4".into()),
            Err(StructureLifecycleError::StaleStructureVersionOrNonce { .. })
        ));

        let s2 = mgr.assemble(vec!["n5".into()]).unwrap();
        let merged = mgr.merge(&s1.structure_id, &s2.structure_id).unwrap();
        assert_eq!(merged.members.len(), 4);

        mgr.disassemble(&s1.structure_id).unwrap();
        assert_eq!(
            mgr.assemble(vec!["n1".into()]),
            Err(StructureLifecycleError::RetiredNodeIdReuse("n1".into()))
        );
    }

    #[test]
    fn p2_12_concurrent_structure_contention_and_wal_recovery() {
        use std::sync::{Arc, Mutex};
        let mgr = Arc::new(Mutex::new(StructureLifecycleManager::default()));
        let s0 = mgr.lock().unwrap().assemble(vec!["base-1".into()]).unwrap();

        let mut successes = 0usize;
        let mut stale_conflicts = 0usize;
        std::thread::scope(|scope| {
            let mut handles = Vec::new();
            for t in 0..8 {
                let m = Arc::clone(&mgr);
                let sid = s0.structure_id.clone();
                handles.push(scope.spawn(move || {
                    let mut ok = 0usize;
                    let mut conflict = 0usize;
                    for i in 0..10 {
                        let mut guard = m.lock().unwrap();
                        // Deliberately pass stale (v=1, nonce=s0.assembly_nonce) on odd iterations to test contention
                        let (ev, en) = if i % 2 == 0 {
                            let cur = &guard.structures[&sid];
                            (cur.structure_version, cur.assembly_nonce)
                        } else {
                            (1, s0.assembly_nonce)
                        };
                        match guard.add_member(&sid, ev, en, format!("t{t}-m{i}")) {
                            Ok(_) => ok += 1,
                            Err(StructureLifecycleError::StaleStructureVersionOrNonce { .. }) => conflict += 1,
                            Err(e) => panic!("unexpected error: {e:?}"),
                        }
                    }
                    (ok, conflict)
                }));
            }
            for h in handles {
                let (o, c) = h.join().unwrap();
                successes += o;
                stale_conflicts += c;
            }
        });
        assert_eq!(successes, 40);
        assert_eq!(stale_conflicts, 40);

        let snap_path = std::env::temp_dir().join(format!("p2_12_lifecycle_{}.json", std::process::id()));
        {
            let mut guard = mgr.lock().unwrap();
            let s_ret = guard.assemble(vec!["retire-me".into()]).unwrap();
            guard.disassemble(&s_ret.structure_id).unwrap();
            guard.persist_to_file(&snap_path).unwrap();
        }
        let mut recovered = StructureLifecycleManager::recover_from_file(&snap_path).unwrap();
        let _ = std::fs::remove_file(&snap_path);
        assert_eq!(
            recovered.assemble(vec!["retire-me".into()]),
            Err(StructureLifecycleError::RetiredNodeIdReuse("retire-me".into()))
        );
    }

    #[test]
    fn p2_13_atomic_crc_persistence_faults_and_mirror_convergence() {
        let path = std::env::temp_dir().join(format!("p2_13_atomic_{}.lc", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(path.with_extension("lock"));
        let _ = std::fs::remove_file(path.with_extension("tmp"));

        let mut mgr = StructureLifecycleManager::default();
        let s1 = mgr.assemble(vec!["m1".into()]).unwrap();
        mgr.persist_atomic_checked(&path, false).unwrap();

        // Interrupted write before rename must NOT overwrite valid file
        let s1_v2 = mgr.add_member(&s1.structure_id, 1, s1.assembly_nonce, "m2".into()).unwrap();
        assert!(mgr.persist_atomic_checked(&path, true).is_err());
        let rec_v1 = StructureLifecycleManager::recover_atomic_checked(&path).unwrap();
        assert_eq!(rec_v1.structures[&s1.structure_id].structure_version, 1);

        // Truncation / corruption must fail closed
        let mut raw = std::fs::read_to_string(&path).unwrap();
        raw.truncate(raw.len() - 5);
        std::fs::write(&path, raw).unwrap();
        assert!(StructureLifecycleManager::recover_atomic_checked(&path).is_err());
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(path.with_extension("tmp"));

        // NeoForgeStructureMirror rejects stale epoch, duplicate, and out-of-order
        let mut mirror = NeoForgeStructureMirror::default();
        assert_eq!(mirror.apply_update(2, s1_v2.clone()), MirrorApplyStatus::Applied);
        assert_eq!(mirror.apply_update(1, s1.clone()), MirrorApplyStatus::RejectedStaleEpoch);
        assert_eq!(mirror.apply_update(2, s1_v2), MirrorApplyStatus::RejectedDuplicateOrOutOfOrder);
    }

    #[test]
    fn p2_14_stale_lock_refusal_idempotent_recovery_and_long_mirror_sequence() {
        let path = std::env::temp_dir().join(format!("p2_14_lock_{}.lc", std::process::id()));
        let lock_path = path.with_extension("lock");
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(&lock_path);

        // Residual lock must NOT be silently deleted by unverified process
        std::fs::write(&lock_path, "pid=999999\n").unwrap();
        let mut mgr = StructureLifecycleManager::default();
        let s0 = mgr.assemble(vec!["n0".into()]).unwrap();
        assert!(mgr.persist_atomic_checked(&path, false).is_err());
        assert!(lock_path.exists(), "residual lock must not be deleted");
        let _ = std::fs::remove_file(&lock_path);

        mgr.persist_atomic_checked(&path, false).unwrap();
        let r1 = StructureLifecycleManager::recover_atomic_checked(&path).unwrap();
        let r2 = StructureLifecycleManager::recover_atomic_checked(&path).unwrap();
        assert_eq!(r1.structures, r2.structures);
        let _ = std::fs::remove_file(&path);

        // Long 100-event mirror convergence with duplicates, out-of-order, and stale-epoch
        let mut mirror = NeoForgeStructureMirror::default();
        let mut cur = s0;
        for v in 1..=100u64 {
            cur.structure_version = v;
            cur.assembly_nonce = v;
            let epoch = if v <= 40 { 1 } else if v <= 80 { 2 } else { 3 };
            assert_eq!(mirror.apply_update(epoch, cur.clone()), MirrorApplyStatus::Applied);
            assert_eq!(mirror.apply_update(epoch, cur.clone()), MirrorApplyStatus::RejectedDuplicateOrOutOfOrder);
            if epoch > 1 {
                assert_eq!(mirror.apply_update(epoch - 1, cur.clone()), MirrorApplyStatus::RejectedStaleEpoch);
            }
        }
        assert_eq!(mirror.known_authority_epoch, 3);
        assert_eq!(mirror.structures[&cur.structure_id].structure_version, 100);
    }
}
