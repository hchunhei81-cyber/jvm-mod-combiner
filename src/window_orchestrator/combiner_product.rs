use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::create_calibration::scan_create_mods_read_only;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum SandboxLoader {
    Fabric,
    NeoForge,
    Forge,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModAssignmentEntry {
    pub file_name: String,
    pub loader: Option<SandboxLoader>,
    pub sandbox_dir: String,
    pub conflict_reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CombinerModDiscoveryPlan {
    pub mods_dir: String,
    pub total_jars: usize,
    pub fabric_count: usize,
    pub neoforge_count: usize,
    pub forge_count: usize,
    pub unknown_count: usize,
    pub real_create_jar_present: bool,
    pub real_create_jar_calibrated: bool,
    pub assignments: Vec<ModAssignmentEntry>,
}

impl CombinerModDiscoveryPlan {
    /// Read-only scan of `mods_dir` to classify JARs and produce isolated sandbox assignments.
    pub fn scan_read_only(mods_dir: &Path) -> Self {
        let create_scan = scan_create_mods_read_only(mods_dir);
        let mut assignments = Vec::new();
        let mut fabric_count = 0usize;
        let mut neoforge_count = 0usize;
        let mut forge_count = 0usize;
        let mut unknown_count = 0usize;

        if let Ok(entries) = std::fs::read_dir(mods_dir) {
            let mut names: Vec<String> = entries
                .filter_map(|e| e.ok())
                .filter_map(|e| {
                    let p = e.path();
                    if p.extension().and_then(|s| s.to_str()) == Some("jar") {
                        p.file_name().and_then(|n| n.to_str()).map(|s| s.to_string())
                    } else {
                        None
                    }
                })
                .collect();
            names.sort();

            for name in names {
                let full_path = mods_dir.join(&name);
                let meta = std::fs::symlink_metadata(&full_path).ok();
                if meta.as_ref().is_some_and(|m| m.file_type().is_symlink()) {
                    unknown_count += 1;
                    assignments.push(ModAssignmentEntry {
                        file_name: name,
                        loader: None,
                        sandbox_dir: "unassigned".to_string(),
                        conflict_reason: Some("symlink_rejected_fail_closed".to_string()),
                    });
                    continue;
                }
                if meta.as_ref().is_some_and(|m| m.len() > 512 * 1024 * 1024) {
                    unknown_count += 1;
                    assignments.push(ModAssignmentEntry {
                        file_name: name,
                        loader: None,
                        sandbox_dir: "unassigned".to_string(),
                        conflict_reason: Some("jar_too_large_fail_closed".to_string()),
                    });
                    continue;
                }
                let archive_res = std::fs::File::open(&full_path)
                    .map_err(|_| "open_failed")
                    .and_then(|f| zip::ZipArchive::new(f).map_err(|_| "corrupted_jar_fail_closed"));
                let detected_from_jar = match archive_res {
                    Ok(mut archive) => {
                        if archive.by_name("fabric.mod.json").is_ok() {
                            Some(SandboxLoader::Fabric)
                        } else if archive.by_name("META-INF/neoforge.mods.toml").is_ok() {
                            Some(SandboxLoader::NeoForge)
                        } else if archive.by_name("META-INF/mods.toml").is_ok() {
                            Some(SandboxLoader::Forge)
                        } else {
                            None
                        }
                    }
                    Err(reason) => {
                        unknown_count += 1;
                        assignments.push(ModAssignmentEntry {
                            file_name: name,
                            loader: None,
                            sandbox_dir: "unassigned".to_string(),
                            conflict_reason: Some(reason.to_string()),
                        });
                        continue;
                    }
                };
                let lower = name.to_ascii_lowercase();
                let resolved = detected_from_jar.or_else(|| {
                    if lower.contains("fabric") {
                        Some(SandboxLoader::Fabric)
                    } else if lower.contains("neoforge") || lower.contains("create") {
                        Some(SandboxLoader::NeoForge)
                    } else if lower.contains("forge") {
                        Some(SandboxLoader::Forge)
                    } else {
                        None
                    }
                });
                let (loader, sandbox_dir, conflict_reason) = match resolved {
                    Some(SandboxLoader::Fabric) => {
                        fabric_count += 1;
                        (Some(SandboxLoader::Fabric), "sandbox/fabric/mods".to_string(), None)
                    }
                    Some(SandboxLoader::NeoForge) => {
                        neoforge_count += 1;
                        (Some(SandboxLoader::NeoForge), "sandbox/neoforge/mods".to_string(), None)
                    }
                    Some(SandboxLoader::Forge) => {
                        forge_count += 1;
                        (Some(SandboxLoader::Forge), "sandbox/forge/mods".to_string(), None)
                    }
                    None => {
                        unknown_count += 1;
                        (
                            None,
                            "unassigned".to_string(),
                            Some("unknown_loader_fail_closed".to_string()),
                        )
                    }
                };
                assignments.push(ModAssignmentEntry {
                    file_name: name,
                    loader,
                    sandbox_dir,
                    conflict_reason,
                });
            }
        }

        let mut real_create_jar_calibrated = false;
        if create_scan.real_create_jar_present {
            for entry in &assignments {
                let lower = entry.file_name.to_ascii_lowercase();
                if lower.starts_with("create-") && lower.ends_with(".jar") {
                    let jar_path = mods_dir.join(&entry.file_name);
                    if let Ok(inspected) =
                        crate::window_orchestrator::create_calibration::inspect_create_jar_archive_read_only(
                            &jar_path, true,
                        )
                    {
                        if inspected.mod_metadata_found
                            && inspected.detected_create_version.is_some()
                        {
                            real_create_jar_calibrated = true;
                            break;
                        }
                    }
                }
            }
        }

        Self {
            mods_dir: mods_dir.display().to_string(),
            total_jars: assignments.len(),
            fabric_count,
            neoforge_count,
            forge_count,
            unknown_count,
            real_create_jar_present: create_scan.real_create_jar_present,
            real_create_jar_calibrated,
            assignments,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum JvmProcessState {
    Stopped,
    Starting,
    Running,
    ExitedUnexpectedly,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JvmInstanceStatus {
    pub loader: SandboxLoader,
    pub pid: Option<u32>,
    pub state: JvmProcessState,
    pub authority_role: String,
    pub last_exit_code: Option<i32>,
    pub recovery_hint: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CombinerSessionPhase {
    Starting,
    Running,
    Degraded,
    Recovering,
    Stopping,
    Stopped,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MultiJvmLifecycleManager {
    pub session_id: String,
    pub phase: CombinerSessionPhase,
    pub authority_epoch: u64,
    pub instances: BTreeMap<SandboxLoader, JvmInstanceStatus>,
    pub last_recovery_result: Option<String>,
}

impl MultiJvmLifecycleManager {
    pub fn new(session_id: impl Into<String>) -> Self {
        let mut instances = BTreeMap::new();
        instances.insert(
            SandboxLoader::Fabric,
            JvmInstanceStatus {
                loader: SandboxLoader::Fabric,
                pid: None,
                state: JvmProcessState::Stopped,
                authority_role: "authority".to_string(),
                last_exit_code: None,
                recovery_hint: None,
            },
        );
        instances.insert(
            SandboxLoader::NeoForge,
            JvmInstanceStatus {
                loader: SandboxLoader::NeoForge,
                pid: None,
                state: JvmProcessState::Stopped,
                authority_role: "mirror_and_gui".to_string(),
                last_exit_code: None,
                recovery_hint: None,
            },
        );
        instances.insert(
            SandboxLoader::Forge,
            JvmInstanceStatus {
                loader: SandboxLoader::Forge,
                pid: None,
                state: JvmProcessState::Stopped,
                authority_role: "isolated".to_string(),
                last_exit_code: None,
                recovery_hint: None,
            },
        );
        Self {
            session_id: session_id.into(),
            phase: CombinerSessionPhase::Stopped,
            authority_epoch: 1,
            instances,
            last_recovery_result: None,
        }
    }

    pub fn start_all(&mut self, fabric_pid: u32, neoforge_pid: u32, forge_pid: u32) {
        self.phase = CombinerSessionPhase::Starting;
        self.authority_epoch = self.authority_epoch.saturating_add(1);
        for (loader, pid) in [
            (SandboxLoader::Fabric, fabric_pid),
            (SandboxLoader::NeoForge, neoforge_pid),
            (SandboxLoader::Forge, forge_pid),
        ] {
            if let Some(inst) = self.instances.get_mut(&loader) {
                inst.pid = Some(pid);
                inst.state = JvmProcessState::Running;
                inst.last_exit_code = None;
                inst.recovery_hint = None;
            }
        }
        self.phase = CombinerSessionPhase::Running;
    }

    pub fn stop_all(&mut self) {
        self.phase = CombinerSessionPhase::Stopping;
        for loader in [SandboxLoader::Forge, SandboxLoader::NeoForge, SandboxLoader::Fabric] {
            if let Some(inst) = self.instances.get_mut(&loader) {
                inst.pid = None;
                inst.state = JvmProcessState::Stopped;
                inst.recovery_hint = None;
            }
        }
        self.phase = CombinerSessionPhase::Stopped;
    }

    pub fn record_unexpected_exit(&mut self, loader: SandboxLoader, exit_code: i32) {
        self.phase = CombinerSessionPhase::Degraded;
        if let Some(inst) = self.instances.get_mut(&loader) {
            inst.pid = None;
            inst.state = JvmProcessState::ExitedUnexpectedly;
            inst.last_exit_code = Some(exit_code);
            inst.recovery_hint = Some(format!(
                "{loader:?} exited with code {exit_code}; restart {loader:?} and re-sync authority epoch {}",
                self.authority_epoch
            ));
        }
    }

    pub fn attempt_recovery(&mut self, loader: SandboxLoader, new_pid: u32, allowed: bool) -> bool {
        if !allowed {
            self.last_recovery_result = Some(format!("recovery_blocked_by_policy:{loader:?}"));
            return false;
        }
        self.phase = CombinerSessionPhase::Recovering;
        if let Some(inst) = self.instances.get_mut(&loader) {
            inst.pid = Some(new_pid);
            inst.state = JvmProcessState::Running;
            inst.recovery_hint = None;
        }
        self.phase = if self.all_running() {
            CombinerSessionPhase::Running
        } else {
            CombinerSessionPhase::Degraded
        };
        self.last_recovery_result = Some(format!("recovered:{loader:?}:pid={new_pid}"));
        true
    }

    pub fn all_running(&self) -> bool {
        self.instances
            .values()
            .all(|inst| inst.state == JvmProcessState::Running)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DualWindowLayoutPlan {
    pub fabric_window_id: Option<u32>,
    pub neoforge_window_id: Option<u32>,
    pub direction: String,
    pub simulated_only: bool,
    pub ax_mutation_enabled: bool,
    pub recovery_plan_ready: bool,
}

impl DualWindowLayoutPlan {
    pub fn simulate(fabric_window_id: Option<u32>, neoforge_window_id: Option<u32>) -> Self {
        let ready = fabric_window_id.is_some() && neoforge_window_id.is_some();
        Self {
            fabric_window_id,
            neoforge_window_id,
            direction: "horizontal".to_string(),
            simulated_only: true,
            ax_mutation_enabled: false,
            recovery_plan_ready: ready,
        }
    }

    pub fn on_topology_changed(&mut self, fabric_window_id: Option<u32>, neoforge_window_id: Option<u32>) {
        self.fabric_window_id = fabric_window_id;
        self.neoforge_window_id = neoforge_window_id;
        self.simulated_only = true;
        self.ax_mutation_enabled = false;
        self.recovery_plan_ready = fabric_window_id.is_some() && neoforge_window_id.is_some();
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverlayPresentationState {
    pub overlay_connected: bool,
    pub mechanical_gui_bound: bool,
    pub gui_input_injection_enabled: bool,
    pub cross_process_mech_exec_enabled: bool,
}

impl Default for OverlayPresentationState {
    fn default() -> Self {
        Self {
            overlay_connected: true,
            mechanical_gui_bound: true,
            gui_input_injection_enabled: false,
            cross_process_mech_exec_enabled: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mod_discovery_on_empty_dir_keeps_real_create_uncalibrated() {
        let dir = std::env::temp_dir().join("combiner_empty_mods_test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let plan = CombinerModDiscoveryPlan::scan_read_only(&dir);
        assert_eq!(plan.total_jars, 0);
        assert!(!plan.real_create_jar_present);
        assert!(!plan.real_create_jar_calibrated);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn multi_jvm_lifecycle_start_exit_recovery_and_stop() {
        let mut mgr = MultiJvmLifecycleManager::new("sess-post-p2");
        assert_eq!(mgr.phase, CombinerSessionPhase::Stopped);
        assert!(!mgr.all_running());
        mgr.start_all(1001, 1002, 1003);
        assert_eq!(mgr.phase, CombinerSessionPhase::Running);
        assert!(mgr.all_running());
        mgr.record_unexpected_exit(SandboxLoader::NeoForge, 137);
        assert_eq!(mgr.phase, CombinerSessionPhase::Degraded);
        assert!(!mgr.all_running());
        let nf = mgr.instances.get(&SandboxLoader::NeoForge).unwrap();
        assert_eq!(nf.state, JvmProcessState::ExitedUnexpectedly);
        assert!(nf.recovery_hint.as_deref().unwrap().contains("137"));
        assert!(!mgr.attempt_recovery(SandboxLoader::NeoForge, 1004, false));
        assert_eq!(mgr.phase, CombinerSessionPhase::Degraded);
        assert!(mgr.attempt_recovery(SandboxLoader::NeoForge, 1004, true));
        assert_eq!(mgr.phase, CombinerSessionPhase::Running);
        assert!(mgr.all_running());
        mgr.stop_all();
        assert_eq!(mgr.phase, CombinerSessionPhase::Stopped);
        assert!(!mgr.all_running());
    }

    #[test]
    fn dual_window_and_overlay_keep_safety_gates_disabled() {
        let layout = DualWindowLayoutPlan::simulate(Some(101), Some(202));
        assert!(layout.simulated_only);
        assert!(!layout.ax_mutation_enabled);
        assert!(layout.recovery_plan_ready);

        let overlay = OverlayPresentationState::default();
        assert!(!overlay.gui_input_injection_enabled);
        assert!(!overlay.cross_process_mech_exec_enabled);
    }

    #[test]
    fn mod_discovery_reads_jar_metadata_even_without_loader_in_filename() {
        use std::io::Write;
        let dir = std::env::temp_dir().join("combiner_jar_meta_test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let jar_path = dir.join("sodium-0.6.jar");
        let file = std::fs::File::create(&jar_path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        zip.start_file("fabric.mod.json", zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(br#"{"id":"sodium"}"#).unwrap();
        zip.finish().unwrap();

        let plan = CombinerModDiscoveryPlan::scan_read_only(&dir);
        assert_eq!(plan.total_jars, 1);
        assert_eq!(plan.fabric_count, 1);
        assert_eq!(plan.unknown_count, 0);
        assert_eq!(plan.assignments[0].loader, Some(SandboxLoader::Fabric));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
