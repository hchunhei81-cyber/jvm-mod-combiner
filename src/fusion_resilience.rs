use crate::window_orchestrator::combiner_product::{
    CombinerModDiscoveryPlan, CombinerSessionPhase, JvmProcessState, MultiJvmLifecycleManager,
    SandboxLoader,
};
use crate::window_orchestrator::multi_structure::MultiStructureRegistry;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

const DEFAULT_MAX_RESTARTS: u32 = 3;
const DEFAULT_RESTART_BACKOFF: Duration = Duration::from_secs(2);
const MAX_LIFECYCLE_EVENTS: usize = 64;
const MAX_TRACKED_RECEIPTS: usize = 128;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowBindingState {
    pub loader: String,
    pub pid: u32,
    pub window_id: u32,
    pub fullscreen: bool,
    pub visible: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DataBusRecoveryState {
    pub authority_epoch: u64,
    pub fabric_authorized_pid: Option<u32>,
    pub neoforge_authorized_pid: Option<u32>,
    pub snapshot_resync_required: bool,
    pub total_reauthorizations: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FusionGuiBindingSummary {
    pub structure_id: String,
    pub rpm: f64,
    pub stress_su: f64,
    pub capacity_su: f64,
    pub overstressed: bool,
    pub data_fresh: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FusionControlCommand {
    pub request_id: Option<String>,
    pub action: String,
    pub target: Option<String>,
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ControlCommandStatus {
    Queued,
    Acknowledged,
    Completed,
    TimedOutQueryRequired,
    Cancelled,
    RejectedDuplicate,
    RejectedInvalid,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControlCommandReceipt {
    pub request_id: String,
    pub action: String,
    pub status: ControlCommandStatus,
    pub detail: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MechOpStatus {
    Queued,
    Authorized,
    Settled,
    TimedOutQueryRequired,
    Rejected,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MechanicalOpReceipt {
    pub request_id: String,
    pub structure_id: String,
    pub op_name: String,
    pub authority_epoch: u64,
    pub status: MechOpStatus,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FusionRuntimeConfig {
    pub max_restarts: u32,
    pub restart_backoff_ms: u64,
    pub adaptive_idle_ms: u64,
    pub adaptive_motion_ms: u64,
    pub overlay_enabled: bool,
}

impl Default for FusionRuntimeConfig {
    fn default() -> Self {
        Self {
            max_restarts: DEFAULT_MAX_RESTARTS,
            restart_backoff_ms: 2000,
            adaptive_idle_ms: 80,
            adaptive_motion_ms: 16,
            overlay_enabled: true,
        }
    }
}

impl FusionRuntimeConfig {
    pub fn validate(&self) -> Result<(), String> {
        if self.max_restarts > 20 {
            return Err("max_restarts exceeds safe limit 20".to_string());
        }
        if !(200..=30_000).contains(&self.restart_backoff_ms) {
            return Err("restart_backoff_ms must be within 200..=30000".to_string());
        }
        if !(16..=1000).contains(&self.adaptive_idle_ms) {
            return Err("adaptive_idle_ms must be within 16..=1000".to_string());
        }
        if !(8..=200).contains(&self.adaptive_motion_ms) {
            return Err("adaptive_motion_ms must be within 8..=200".to_string());
        }
        Ok(())
    }

    pub fn load_or_default(path: &Path) -> Self {
        if let Ok(raw) = fs::read_to_string(path) {
            if let Ok(cfg) = serde_json::from_str::<Self>(&raw) {
                if cfg.validate().is_ok() {
                    return cfg;
                }
            }
        }
        Self::default()
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        self.validate()?;
        let json = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        fs::write(path, json).map_err(|e| e.to_string())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersistedCommandJournal {
    pub authority_epoch: u64,
    pub control_receipts: BTreeMap<String, ControlCommandReceipt>,
    pub mech_ops: BTreeMap<String, MechanicalOpReceipt>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReadinessStatus {
    NotTested,
    Pending,
    Pass,
    Stale,
    Fail,
}

pub const DEFAULT_READINESS_FRESHNESS_MS: u64 = 15_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadinessFreshnessConfig {
    pub player_sync_ms: Option<u64>,
    pub entity_sync_ms: Option<u64>,
    pub mechanical_sync_ms: Option<u64>,
    pub gui_mirror_ms: Option<u64>,
    pub recovery_ms: Option<u64>,
}

impl Default for ReadinessFreshnessConfig {
    fn default() -> Self {
        Self {
            player_sync_ms: Some(DEFAULT_READINESS_FRESHNESS_MS),
            entity_sync_ms: Some(DEFAULT_READINESS_FRESHNESS_MS),
            mechanical_sync_ms: None,
            gui_mirror_ms: Some(DEFAULT_READINESS_FRESHNESS_MS),
            recovery_ms: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentHelloIdentity {
    pub loader: String,
    pub pid: u32,
    #[serde(default)]
    pub pid_version: Option<u64>,
    pub agent_version: String,
    #[serde(default)]
    pub build_id: String,
    pub agent_sha256: String,
    pub protocol_version: u32,
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub authority_epoch: u64,
    #[serde(default)]
    pub generation_id: Option<String>,
    #[serde(default)]
    pub manifest_sha256: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum GenerationSyncStatus {
    Matched,
    RestartRequired,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeNeoForgeIdentity {
    pub pid: u32,
    pub pid_version: u64,
    pub session_id: String,
    pub authority_epoch: u64,
    pub generation_id: String,
    pub manifest_sha256: String,
}

fn unix_now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadinessEvidence {
    pub status: ReadinessStatus,
    pub count: u64,
    pub last_success_ms: Option<u64>,
    pub reason: String,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub authority_epoch: Option<u64>,
    #[serde(default)]
    pub world_epoch: Option<u64>,
    #[serde(default)]
    pub loader: Option<String>,
    #[serde(default)]
    pub pid: Option<u32>,
    #[serde(default)]
    pub pid_version: Option<u64>,
    #[serde(default)]
    pub sequence: Option<u64>,
}

impl ReadinessEvidence {
    pub fn not_tested(reason: impl Into<String>) -> Self {
        Self {
            status: ReadinessStatus::NotTested,
            count: 0,
            last_success_ms: None,
            reason: reason.into(),
            session_id: None,
            authority_epoch: None,
            world_epoch: None,
            loader: None,
            pid: None,
            pid_version: None,
            sequence: None,
        }
    }

    pub fn from_count(count: u64, last_success_ms: Option<u64>, pass_reason: &str, pending_reason: &str) -> Self {
        if count > 0 {
            Self {
                status: ReadinessStatus::Pass,
                count,
                last_success_ms,
                reason: pass_reason.to_string(),
                session_id: None,
                authority_epoch: None,
                world_epoch: None,
                loader: None,
                pid: None,
                pid_version: None,
                sequence: None,
            }
        } else {
            Self::not_tested(pending_reason)
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EvidenceRecord {
    pub count: u64,
    pub last_success_ms: Option<u64>,
    pub session_id: Option<String>,
    pub authority_epoch: Option<u64>,
    pub world_epoch: Option<u64>,
    pub loader: Option<String>,
    pub pid: Option<u32>,
    pub pid_version: Option<u64>,
    pub sequence: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlayableBuildReadiness {
    pub fabric_world_loaded: ReadinessEvidence,
    pub neoforge_world_loaded: ReadinessEvidence,
    pub dual_runtime_connected: ReadinessEvidence,
    pub databus_connected: ReadinessEvidence,
    pub player_sync: ReadinessEvidence,
    pub entity_sync: ReadinessEvidence,
    pub mechanical_state_sync: ReadinessEvidence,
    pub neoforge_gui_mirror: ReadinessEvidence,
    pub fusion_runtime_recovery: ReadinessEvidence,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModManifestEntry {
    pub filename: String,
    pub canonical_path: String,
    pub file_size: u64,
    pub sha256: String,
    pub loader: String,
    pub generation_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NeoForgeGenerationManifest {
    pub generation_id: String,
    pub created_at_ms: u64,
    pub entries: Vec<ModManifestEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreparedNeoForgeEnvironment {
    pub path: std::path::PathBuf,
    pub mods_dir: std::path::PathBuf,
    pub generation_id: String,
    pub manifest_path: std::path::PathBuf,
    pub manifest_sha256: String,
    pub mod_count: usize,
    pub verified: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FusionSessionSnapshot {
    pub session_id: String,
    pub phase: CombinerSessionPhase,
    pub authority_epoch: u64,
    pub heartbeat_ticks: u64,
    pub fabric_restarts: u32,
    pub neoforge_restarts: u32,
    pub overlay_restarts: u32,
    pub fabric_exhausted: bool,
    pub neoforge_exhausted: bool,
    pub dual_windows_associated: bool,
    pub mechanical_structures_count: usize,
    pub mechanical_delta_seq: u64,
    pub mechanical_overstressed_count: usize,
    pub selected_structure_id: Option<String>,
    pub subscribed_structures: Vec<String>,
    pub settled_mech_requests: u64,
    pub rejected_mech_requests: u64,
    pub gui_binding: Option<FusionGuiBindingSummary>,
    pub last_recovery_result: Option<String>,
    pub mod_count: usize,
    pub mod_summary: String,
    pub mod_conflicts: Vec<String>,
    pub fabric_window: Option<WindowBindingState>,
    pub neoforge_window: Option<WindowBindingState>,
    pub databus: DataBusRecoveryState,
    pub recent_control_receipts: Vec<ControlCommandReceipt>,
    pub recent_mech_ops: Vec<MechanicalOpReceipt>,
    pub journal_restored_count: usize,
    pub indeterminate_count: usize,
    #[serde(default)]
    pub active_neoforge_generation: Option<String>,
    #[serde(default)]
    pub active_neoforge_manifest_sha256: Option<String>,
    #[serde(default)]
    pub runtime_neoforge_generation: Option<String>,
    #[serde(default)]
    pub runtime_neoforge_identity: Option<RuntimeNeoForgeIdentity>,
    #[serde(default)]
    pub neoforge_generation_status: Option<GenerationSyncStatus>,
    #[serde(default)]
    pub fabric_agent_hello: Option<AgentHelloIdentity>,
    #[serde(default)]
    pub neoforge_agent_hello: Option<AgentHelloIdentity>,
    #[serde(default)]
    pub dual_agent_consistent: bool,
    pub playable_readiness: PlayableBuildReadiness,
    pub recent_events: Vec<String>,
}

#[derive(Debug)]
pub struct FusionResilienceState {
    pub lifecycle: MultiJvmLifecycleManager,
    pub mod_plan: Option<CombinerModDiscoveryPlan>,
    pub heartbeat_ticks: u64,
    pub fabric_restarts: u32,
    pub neoforge_restarts: u32,
    pub overlay_restarts: u32,
    pub max_restarts: u32,
    pub restart_backoff: Duration,
    pub next_fabric_restart_at: Option<Instant>,
    pub next_neoforge_restart_at: Option<Instant>,
    pub fabric_exhausted: bool,
    pub neoforge_exhausted: bool,
    pub fabric_window: Option<WindowBindingState>,
    pub neoforge_window: Option<WindowBindingState>,
    pub databus: DataBusRecoveryState,
    pub mechanical_registry: MultiStructureRegistry,
    pub mechanical_sync_tick_count: u64,
    pub mechanical_delta_seq: u64,
    pub mechanical_delta_received_count: u64,
    pub mechanical_delta_applied_count: u64,
    pub mechanical_ack_count: u64,
    pub player_sync_received_count: u64,
    pub entity_sync_ack_count: u64,
    pub gui_mirror_applied_count: u64,
    pub recovery_verified_count: u64,
    pub fabric_databus_connected: bool,
    pub neoforge_databus_connected: bool,
    pub selected_structure_id: Option<String>,
    pub subscribed_structures: Vec<String>,
    pub settled_mech_requests: u64,
    pub rejected_mech_requests: u64,
    pub gui_binding: Option<FusionGuiBindingSummary>,
    pub config: FusionRuntimeConfig,
    pub control_receipts: BTreeMap<String, ControlCommandReceipt>,
    pub mech_ops: BTreeMap<String, MechanicalOpReceipt>,
    pub journal_restored_count: usize,
    pub fabric_world_loaded: bool,
    pub neoforge_world_loaded: bool,
    pub world_epoch: u64,
    pub freshness_window_ms: u64,
    pub freshness_config: ReadinessFreshnessConfig,
    pub fabric_pid_version: Option<u64>,
    pub neoforge_pid_version: Option<u64>,
    pub fabric_agent_hello: Option<AgentHelloIdentity>,
    pub neoforge_agent_hello: Option<AgentHelloIdentity>,
    pub active_neoforge_generation: Option<String>,
    pub active_neoforge_manifest_sha256: Option<String>,
    pub expected_neoforge_generation: Option<(String, String)>,
    pub runtime_neoforge_generation: Option<String>,
    pub runtime_neoforge_identity: Option<RuntimeNeoForgeIdentity>,
    pub player_sync_evidence: EvidenceRecord,
    pub entity_sync_evidence: EvidenceRecord,
    pub mechanical_sync_evidence: EvidenceRecord,
    pub gui_mirror_evidence: EvidenceRecord,
    pub recovery_evidence: EvidenceRecord,
    pub lifecycle_events: Vec<String>,
}

impl FusionResilienceState {
    pub fn new(session_id: impl Into<String>, mod_plan: Option<CombinerModDiscoveryPlan>) -> Self {
        Self {
            lifecycle: MultiJvmLifecycleManager::new(session_id),
            mod_plan,
            heartbeat_ticks: 0,
            fabric_restarts: 0,
            neoforge_restarts: 0,
            overlay_restarts: 0,
            max_restarts: DEFAULT_MAX_RESTARTS,
            restart_backoff: DEFAULT_RESTART_BACKOFF,
            next_fabric_restart_at: None,
            next_neoforge_restart_at: None,
            fabric_exhausted: false,
            neoforge_exhausted: false,
            fabric_window: None,
            neoforge_window: None,
            databus: DataBusRecoveryState {
                authority_epoch: 1,
                fabric_authorized_pid: None,
                neoforge_authorized_pid: None,
                snapshot_resync_required: false,
                total_reauthorizations: 0,
            },
            mechanical_registry: MultiStructureRegistry::new(1),
            mechanical_sync_tick_count: 0,
            mechanical_delta_seq: 0,
            mechanical_delta_received_count: 0,
            mechanical_delta_applied_count: 0,
            mechanical_ack_count: 0,
            player_sync_received_count: 0,
            entity_sync_ack_count: 0,
            gui_mirror_applied_count: 0,
            recovery_verified_count: 0,
            fabric_databus_connected: false,
            neoforge_databus_connected: false,
            selected_structure_id: None,
            subscribed_structures: Vec::new(),
            settled_mech_requests: 0,
            rejected_mech_requests: 0,
            gui_binding: None,
            config: FusionRuntimeConfig::default(),
            control_receipts: BTreeMap::new(),
            mech_ops: BTreeMap::new(),
            journal_restored_count: 0,
            fabric_world_loaded: false,
            neoforge_world_loaded: false,
            world_epoch: 1,
            freshness_window_ms: DEFAULT_READINESS_FRESHNESS_MS,
            freshness_config: ReadinessFreshnessConfig::default(),
            fabric_pid_version: None,
            neoforge_pid_version: None,
            fabric_agent_hello: None,
            neoforge_agent_hello: None,
            active_neoforge_generation: None,
            active_neoforge_manifest_sha256: None,
            expected_neoforge_generation: None,
            runtime_neoforge_generation: None,
            runtime_neoforge_identity: None,
            player_sync_evidence: EvidenceRecord::default(),
            entity_sync_evidence: EvidenceRecord::default(),
            mechanical_sync_evidence: EvidenceRecord::default(),
            gui_mirror_evidence: EvidenceRecord::default(),
            recovery_evidence: EvidenceRecord::default(),
            lifecycle_events: Vec::new(),
        }
    }

    pub fn update_world_loaded_from_title(&mut self, loader: &str, title: Option<&str>) {
        let in_world = title.is_some_and(|t| {
            t.contains("Singleplayer") || t.contains("Multiplayer")
        });
        match loader {
            "fabric" => {
                if in_world && !self.fabric_world_loaded {
                    self.record_event("fabric_world_loaded");
                }
                self.fabric_world_loaded = in_world;
            }
            "neoforge" => {
                if in_world && !self.neoforge_world_loaded {
                    self.record_event("neoforge_world_loaded");
                }
                self.neoforge_world_loaded = in_world;
            }
            _ => {}
        }
    }

    pub fn save_journal(&self, path: &Path) {
        let journal = PersistedCommandJournal {
            authority_epoch: self.lifecycle.authority_epoch,
            control_receipts: self.control_receipts.clone(),
            mech_ops: self.mech_ops.clone(),
        };
        if let Ok(json) = serde_json::to_string_pretty(&journal) {
            let tmp = path.with_extension("json.tmp");
            if fs::write(&tmp, json).is_ok() {
                let _ = fs::rename(&tmp, path);
            }
        }
    }

    /// Restore command & mech-op journal from disk.
    /// Any in-flight entries from a crashed prior session transition to `TimedOutQueryRequired`
    /// so they are never blindly re-executed.
    pub fn restore_journal_from_disk(&mut self, path: &Path) -> usize {
        let Ok(raw) = fs::read_to_string(path) else {
            return 0;
        };
        let Ok(mut journal) = serde_json::from_str::<PersistedCommandJournal>(&raw) else {
            return 0;
        };
        let mut count = 0usize;
        for receipt in journal.control_receipts.values_mut() {
            if matches!(
                receipt.status,
                ControlCommandStatus::Queued | ControlCommandStatus::Acknowledged
            ) {
                receipt.status = ControlCommandStatus::TimedOutQueryRequired;
                receipt.detail = "crash_recovery_indeterminate_query_required".to_string();
            }
            count += 1;
        }
        for op in journal.mech_ops.values_mut() {
            if matches!(op.status, MechOpStatus::Queued | MechOpStatus::Authorized) {
                op.status = MechOpStatus::TimedOutQueryRequired;
                op.detail = "crash_recovery_indeterminate_query_required".to_string();
            }
            count += 1;
        }
        self.control_receipts = journal.control_receipts;
        self.mech_ops = journal.mech_ops;
        self.journal_restored_count = count;
        if count > 0 {
            self.record_event(format!("journal_restored:entries={count}"));
        }
        count
    }

    pub fn reconcile_control_receipt(
        &mut self,
        request_id: &str,
        resolved_status: ControlCommandStatus,
        detail: impl Into<String>,
    ) -> bool {
        if let Some(receipt) = self.control_receipts.get_mut(request_id) {
            if receipt.status == ControlCommandStatus::TimedOutQueryRequired {
                receipt.status = resolved_status;
                receipt.detail = detail.into();
                self.record_event(format!("control_reconciled:{request_id}:{resolved_status:?}"));
                return true;
            }
        }
        false
    }

    pub fn dispatch_mechanical_batch(
        &mut self,
        requests: &[(&str, &str, &str)],
    ) -> Vec<MechanicalOpReceipt> {
        requests
            .iter()
            .map(|(req_id, struct_id, op)| {
                self.submit_mechanical_intent_tracked(req_id, struct_id, op)
            })
            .collect()
    }

    pub fn apply_config(&mut self, config: FusionRuntimeConfig) -> Result<(), String> {
        config.validate()?;
        self.max_restarts = config.max_restarts;
        self.restart_backoff = Duration::from_millis(config.restart_backoff_ms);
        self.config = config;
        self.record_event("runtime_config_applied");
        Ok(())
    }

    pub fn begin_control_command(
        &mut self,
        request_id: &str,
        action: &str,
    ) -> ControlCommandReceipt {
        if let Some(existing) = self.control_receipts.get(request_id) {
            let mut dup = existing.clone();
            dup.status = ControlCommandStatus::RejectedDuplicate;
            dup.detail = format!("duplicate_request_id:existing={:?}", existing.status);
            return dup;
        }
        let receipt = ControlCommandReceipt {
            request_id: request_id.to_string(),
            action: action.to_string(),
            status: ControlCommandStatus::Queued,
            detail: "queued".to_string(),
        };
        if self.control_receipts.len() >= MAX_TRACKED_RECEIPTS {
            if let Some(first_key) = self.control_receipts.keys().next().cloned() {
                self.control_receipts.remove(&first_key);
            }
        }
        self.control_receipts
            .insert(request_id.to_string(), receipt.clone());
        receipt
    }

    pub fn complete_control_command(
        &mut self,
        request_id: &str,
        status: ControlCommandStatus,
        detail: impl Into<String>,
    ) {
        if let Some(receipt) = self.control_receipts.get_mut(request_id) {
            receipt.status = status;
            receipt.detail = detail.into();
        }
    }

    pub fn cancel_control_command(&mut self, request_id: &str) -> bool {
        if let Some(receipt) = self.control_receipts.get_mut(request_id) {
            if receipt.status == ControlCommandStatus::Queued
                || receipt.status == ControlCommandStatus::Acknowledged
            {
                receipt.status = ControlCommandStatus::Cancelled;
                receipt.detail = "cancelled_by_user".to_string();
                return true;
            }
        }
        false
    }

    pub fn query_control_receipt(&self, request_id: &str) -> Option<&ControlCommandReceipt> {
        self.control_receipts.get(request_id)
    }

    pub fn submit_mechanical_intent_tracked(
        &mut self,
        request_id: &str,
        structure_id: &str,
        op_name: &str,
    ) -> MechanicalOpReceipt {
        if let Some(existing) = self.mech_ops.get(request_id) {
            return existing.clone();
        }
        let ok = self.submit_mechanical_intent(structure_id, op_name);
        let receipt = MechanicalOpReceipt {
            request_id: request_id.to_string(),
            structure_id: structure_id.to_string(),
            op_name: op_name.to_string(),
            authority_epoch: self.lifecycle.authority_epoch,
            status: if ok {
                MechOpStatus::Settled
            } else {
                MechOpStatus::Rejected
            },
            detail: if ok {
                "settled".to_string()
            } else {
                "rejected_fail_closed".to_string()
            },
        };
        if self.mech_ops.len() >= MAX_TRACKED_RECEIPTS {
            if let Some(first_key) = self.mech_ops.keys().next().cloned() {
                self.mech_ops.remove(&first_key);
            }
        }
        self.mech_ops.insert(request_id.to_string(), receipt.clone());
        receipt
    }

    pub fn mark_mechanical_op_timeout(&mut self, request_id: &str) {
        if let Some(op) = self.mech_ops.get_mut(request_id) {
            op.status = MechOpStatus::TimedOutQueryRequired;
            op.detail = "timeout_query_required_do_not_retry".to_string();
        }
    }

    pub fn query_mechanical_op(&self, request_id: &str) -> Option<&MechanicalOpReceipt> {
        self.mech_ops.get(request_id)
    }

    pub fn invalidate_structure_gui(&mut self, structure_id: &str, reason: &str) {
        if self.selected_structure_id.as_deref() == Some(structure_id) {
            if let Some(binding) = self.gui_binding.as_mut() {
                binding.data_fresh = false;
            }
        }
        self.record_event(format!("gui_invalidated:{structure_id}:{reason}"));
    }

    pub fn select_gui_structure(&mut self, structure_id: impl Into<String>) {
        let id = structure_id.into();
        if !self.subscribed_structures.contains(&id) {
            self.subscribed_structures.push(id.clone());
        }
        self.selected_structure_id = Some(id.clone());
        let binding = self.mechanical_registry.active.get(&id).map(|(state, _)| {
            FusionGuiBindingSummary {
                structure_id: id.clone(),
                rpm: state.rpm as f64,
                stress_su: state.stress_su as f64,
                capacity_su: state.capacity_su as f64,
                overstressed: state.overstressed,
                data_fresh: self.lifecycle.phase == CombinerSessionPhase::Running,
            }
        });
        self.gui_binding = binding;
        self.record_event(format!("gui_structure_selected:{id}"));
    }

    pub fn submit_mechanical_intent(&mut self, structure_id: &str, op_name: &str) -> bool {
        if self.lifecycle.phase != CombinerSessionPhase::Running {
            self.rejected_mech_requests += 1;
            self.record_event(format!("mech_intent_rejected_degraded:{structure_id}:{op_name}"));
            return false;
        }
        if let Some((state, _)) = self.mechanical_registry.active.get(structure_id) {
            if state.overstressed {
                self.rejected_mech_requests += 1;
                self.record_event(format!("mech_intent_rejected_overstressed:{structure_id}:{op_name}"));
                return false;
            }
            self.settled_mech_requests += 1;
            self.mechanical_delta_seq = self.mechanical_delta_seq.saturating_add(1);
            self.gui_binding = Some(FusionGuiBindingSummary {
                structure_id: structure_id.to_string(),
                rpm: state.rpm as f64,
                stress_su: state.stress_su as f64,
                capacity_su: state.capacity_su as f64,
                overstressed: state.overstressed,
                data_fresh: true,
            });
            self.record_event(format!("mech_intent_settled:{structure_id}:{op_name}"));
            true
        } else {
            self.rejected_mech_requests += 1;
            self.record_event(format!("mech_intent_rejected_unknown:{structure_id}:{op_name}"));
            false
        }
    }

    pub fn take_control_command(path: &Path) -> Option<FusionControlCommand> {
        let raw = fs::read_to_string(path).ok()?;
        let _ = fs::remove_file(path);
        serde_json::from_str(&raw).ok()
    }

    pub fn record_event(&mut self, event: impl Into<String>) {
        if self.lifecycle_events.len() >= MAX_LIFECYCLE_EVENTS {
            self.lifecycle_events.remove(0);
        }
        self.lifecycle_events.push(event.into());
    }

    pub fn record_heartbeat_tick(&mut self) {
        self.heartbeat_ticks = self.heartbeat_ticks.saturating_add(1);
    }

    pub fn dual_windows_associated(&self) -> bool {
        self.fabric_window.is_some() && self.neoforge_window.is_some()
    }

    pub fn record_databus_connected(&mut self, loader: &str, connected: bool) {
        match loader {
            "fabric" => self.fabric_databus_connected = connected,
            "neoforge" => self.neoforge_databus_connected = connected,
            _ => {}
        }
    }

    pub fn bump_world_epoch(&mut self) {
        self.world_epoch = self.world_epoch.saturating_add(1);
    }

    pub fn set_loader_pid_version(&mut self, loader: SandboxLoader, pid_version: Option<u64>) {
        match loader {
            SandboxLoader::Fabric => self.fabric_pid_version = pid_version,
            SandboxLoader::NeoForge => self.neoforge_pid_version = pid_version,
            SandboxLoader::Forge => {}
        }
    }

    fn capture_evidence(&self, loader: SandboxLoader, count: u64, seq: Option<u64>, now_ms: u64) -> EvidenceRecord {
        let (pid, pid_version, loader_name) = match loader {
            SandboxLoader::Fabric => (self.databus.fabric_authorized_pid, self.fabric_pid_version, "fabric"),
            SandboxLoader::NeoForge => (self.databus.neoforge_authorized_pid, self.neoforge_pid_version, "neoforge"),
            SandboxLoader::Forge => (None, None, "forge"),
        };
        EvidenceRecord {
            count,
            last_success_ms: Some(now_ms),
            session_id: Some(self.lifecycle.session_id.clone()),
            authority_epoch: Some(self.databus.authority_epoch),
            world_epoch: Some(self.world_epoch),
            loader: Some(loader_name.to_string()),
            pid,
            pid_version,
            sequence: seq,
        }
    }

    fn eval_evidence(
        &self,
        rec: &EvidenceRecord,
        expected_loader: SandboxLoader,
        now_ms: u64,
        freshness_ms: Option<u64>,
        pass_reason: &str,
        pending_reason: &str,
    ) -> ReadinessEvidence {
        if rec.count == 0 {
            return ReadinessEvidence::not_tested(pending_reason);
        }
        let (expected_pid, expected_pid_ver, expected_loader_name) = match expected_loader {
            SandboxLoader::Fabric => (self.databus.fabric_authorized_pid, self.fabric_pid_version, "fabric"),
            SandboxLoader::NeoForge => (self.databus.neoforge_authorized_pid, self.neoforge_pid_version, "neoforge"),
            SandboxLoader::Forge => (None, None, "forge"),
        };
        let identity_ok = rec.session_id.as_deref() == Some(self.lifecycle.session_id.as_str())
            && rec.loader.as_deref() == Some(expected_loader_name)
            && rec.authority_epoch == Some(self.databus.authority_epoch)
            && rec.world_epoch == Some(self.world_epoch)
            && (expected_pid.is_none() || rec.pid == expected_pid)
            && (expected_pid_ver.is_none() || rec.pid_version == expected_pid_ver);
        if !identity_ok {
            return ReadinessEvidence {
                status: ReadinessStatus::Stale,
                count: rec.count,
                last_success_ms: rec.last_success_ms,
                reason: "evidence_identity_mismatch_or_restarted".to_string(),
                session_id: rec.session_id.clone(),
                authority_epoch: rec.authority_epoch,
                world_epoch: rec.world_epoch,
                loader: rec.loader.clone(),
                pid: rec.pid,
                pid_version: rec.pid_version,
                sequence: rec.sequence,
            };
        }
        if let (Some(limit_ms), Some(last_ms)) = (freshness_ms, rec.last_success_ms) {
            if now_ms.saturating_sub(last_ms) > limit_ms {
                return ReadinessEvidence {
                    status: ReadinessStatus::Stale,
                    count: rec.count,
                    last_success_ms: rec.last_success_ms,
                    reason: "evidence_exceeded_freshness_window".to_string(),
                    session_id: rec.session_id.clone(),
                    authority_epoch: rec.authority_epoch,
                    world_epoch: rec.world_epoch,
                    loader: rec.loader.clone(),
                    pid: rec.pid,
                    pid_version: rec.pid_version,
                    sequence: rec.sequence,
                };
            }
        }
        ReadinessEvidence {
            status: ReadinessStatus::Pass,
            count: rec.count,
            last_success_ms: rec.last_success_ms,
            reason: pass_reason.to_string(),
            session_id: rec.session_id.clone(),
            authority_epoch: rec.authority_epoch,
            world_epoch: rec.world_epoch,
            loader: rec.loader.clone(),
            pid: rec.pid,
            pid_version: rec.pid_version,
            sequence: rec.sequence,
        }
    }

    pub fn record_player_sync(&mut self) {
        let next_seq = self.player_sync_evidence.sequence.unwrap_or(0).saturating_add(1);
        let pid = self.databus.fabric_authorized_pid.unwrap_or(0);
        let _ = self.record_player_sync_event(
            &self.lifecycle.session_id.clone(),
            self.databus.authority_epoch,
            self.world_epoch,
            pid,
            next_seq,
        );
    }

    pub fn record_player_sync_event(
        &mut self,
        session_id: &str,
        authority_epoch: u64,
        world_epoch: u64,
        pid: u32,
        seq: u64,
    ) -> Result<(), String> {
        if session_id != self.lifecycle.session_id {
            return Err("stale session_id".to_string());
        }
        if authority_epoch != self.databus.authority_epoch {
            return Err("stale authority_epoch".to_string());
        }
        if world_epoch != self.world_epoch {
            return Err("stale world_epoch".to_string());
        }
        if let Some(expected_pid) = self.databus.fabric_authorized_pid {
            if pid != expected_pid {
                return Err("mismatched fabric pid".to_string());
            }
        }
        if let Some(prev_seq) = self.player_sync_evidence.sequence {
            if seq <= prev_seq {
                return Err(format!("non-monotonic player_sync sequence: {seq} <= {prev_seq}"));
            }
        }
        self.player_sync_received_count = self.player_sync_received_count.saturating_add(1);
        let now_ms = unix_now_ms();
        self.player_sync_evidence = self.capture_evidence(
            SandboxLoader::Fabric,
            self.player_sync_received_count,
            Some(seq),
            now_ms,
        );
        Ok(())
    }

    pub fn record_entity_sync_ack(&mut self) {
        let next_seq = self.entity_sync_evidence.sequence.unwrap_or(0).saturating_add(1);
        let pid = self.databus.neoforge_authorized_pid.unwrap_or(0);
        let _ = self.record_entity_sync_ack_event(
            &self.lifecycle.session_id.clone(),
            self.databus.authority_epoch,
            self.world_epoch,
            pid,
            next_seq,
        );
    }

    pub fn record_entity_sync_ack_event(
        &mut self,
        session_id: &str,
        authority_epoch: u64,
        world_epoch: u64,
        pid: u32,
        seq: u64,
    ) -> Result<(), String> {
        if session_id != self.lifecycle.session_id {
            return Err("stale session_id".to_string());
        }
        if authority_epoch != self.databus.authority_epoch {
            return Err("stale authority_epoch".to_string());
        }
        if world_epoch != self.world_epoch {
            return Err("stale world_epoch".to_string());
        }
        if let Some(expected_pid) = self.databus.neoforge_authorized_pid {
            if pid != expected_pid {
                return Err("mismatched neoforge pid".to_string());
            }
        }
        if let Some(prev_seq) = self.entity_sync_evidence.sequence {
            if seq <= prev_seq {
                return Err(format!("non-monotonic entity_sync sequence: {seq} <= {prev_seq}"));
            }
        }
        self.entity_sync_ack_count = self.entity_sync_ack_count.saturating_add(1);
        let now_ms = unix_now_ms();
        self.entity_sync_evidence = self.capture_evidence(
            SandboxLoader::NeoForge,
            self.entity_sync_ack_count,
            Some(seq),
            now_ms,
        );
        Ok(())
    }

    pub fn register_agent_hello(
        &mut self,
        hello: AgentHelloIdentity,
        expected_sha256: Option<&str>,
    ) -> Result<(), String> {
        if hello.session_id.is_empty() || hello.session_id != self.lifecycle.session_id {
            return Err(format!(
                "agent session mismatch or empty for {}: expected {}, got {:?}",
                hello.loader, self.lifecycle.session_id, hello.session_id
            ));
        }
        if hello.authority_epoch == 0 || hello.authority_epoch != self.databus.authority_epoch {
            return Err(format!(
                "agent authority_epoch mismatch or zero for {}: expected {}, got {}",
                hello.loader, self.databus.authority_epoch, hello.authority_epoch
            ));
        }
        if hello.protocol_version != 2 {
            return Err(format!(
                "unsupported agent protocol_version for {}: {}",
                hello.loader, hello.protocol_version
            ));
        }
        let pid_ver = match hello.pid_version {
            Some(v) if v > 0 => v,
            _ => {
                return Err(format!(
                    "missing or zero pid_version in agent hello for {}",
                    hello.loader
                ));
            }
        };
        if let Some(exp) = expected_sha256 {
            if hello.agent_sha256 != exp {
                return Err(format!(
                    "agent sha256 mismatch for {}: expected {}, got {}",
                    hello.loader, exp, hello.agent_sha256
                ));
            }
        }
        match hello.loader.as_str() {
            "fabric" => {
                if let Some(expected_pid) = self.databus.fabric_authorized_pid {
                    if hello.pid != expected_pid {
                        return Err(format!(
                            "fabric agent pid mismatch: expected {}, got {}",
                            expected_pid, hello.pid
                        ));
                    }
                }
                if let Some(expected_ver) = self.fabric_pid_version {
                    if pid_ver != expected_ver {
                        return Err(format!(
                            "fabric agent pid_version mismatch: expected {}, got {}",
                            expected_ver, pid_ver
                        ));
                    }
                }
                self.fabric_agent_hello = Some(hello);
                Ok(())
            }
            "neoforge" => {
                if let Some(expected_pid) = self.databus.neoforge_authorized_pid {
                    if hello.pid != expected_pid {
                        self.runtime_neoforge_generation = None;
                        self.runtime_neoforge_identity = None;
                        return Err(format!(
                            "neoforge agent pid mismatch: expected {}, got {}",
                            expected_pid, hello.pid
                        ));
                    }
                }
                if let Some(expected_ver) = self.neoforge_pid_version {
                    if pid_ver != expected_ver {
                        self.runtime_neoforge_generation = None;
                        self.runtime_neoforge_identity = None;
                        return Err(format!(
                            "neoforge agent pid_version mismatch: expected {}, got {}",
                            expected_ver, pid_ver
                        ));
                    }
                }
                let gen_id = hello
                    .generation_id
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        self.runtime_neoforge_generation = None;
                        self.runtime_neoforge_identity = None;
                        "neoforge agent hello missing generation_id".to_string()
                    })?
                    .to_string();
                let manifest_sha = hello
                    .manifest_sha256
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        self.runtime_neoforge_generation = None;
                        self.runtime_neoforge_identity = None;
                        "neoforge agent hello missing manifest_sha256".to_string()
                    })?
                    .to_string();

                if let Some((ref exp_gen, ref exp_msha)) = self.expected_neoforge_generation {
                    if &gen_id != exp_gen || &manifest_sha != exp_msha {
                        self.runtime_neoforge_generation = None;
                        self.runtime_neoforge_identity = None;
                        return Err(format!(
                            "neoforge generation/manifest mismatch: expected ({}, {}), got ({}, {})",
                            exp_gen, exp_msha, gen_id, manifest_sha
                        ));
                    }
                }
                self.runtime_neoforge_generation = Some(gen_id.clone());
                self.runtime_neoforge_identity = Some(RuntimeNeoForgeIdentity {
                    pid: hello.pid,
                    pid_version: pid_ver,
                    session_id: hello.session_id.clone(),
                    authority_epoch: hello.authority_epoch,
                    generation_id: gen_id,
                    manifest_sha256: manifest_sha,
                });
                self.neoforge_agent_hello = Some(hello);
                Ok(())
            }
            other => Err(format!("unsupported agent loader: {other}")),
        }
    }

    pub fn verify_dual_agent_consistency(&self) -> Result<(), String> {
        let f = self
            .fabric_agent_hello
            .as_ref()
            .ok_or_else(|| "missing fabric agent hello".to_string())?;
        let nf = self
            .neoforge_agent_hello
            .as_ref()
            .ok_or_else(|| "missing neoforge agent hello".to_string())?;
        if f.agent_sha256 != nf.agent_sha256 {
            return Err(format!(
                "dual agent sha256 mismatch: fabric={} neoforge={}",
                f.agent_sha256, nf.agent_sha256
            ));
        }
        if f.protocol_version != nf.protocol_version {
            return Err(format!(
                "dual agent protocol mismatch: fabric={} neoforge={}",
                f.protocol_version, nf.protocol_version
            ));
        }
        if f.agent_version != nf.agent_version {
            return Err(format!(
                "dual agent version mismatch: fabric={} neoforge={}",
                f.agent_version, nf.agent_version
            ));
        }
        if f.build_id != nf.build_id {
            return Err(format!(
                "dual agent build_id mismatch: fabric={} neoforge={}",
                f.build_id, nf.build_id
            ));
        }
        if !f.session_id.is_empty() && !nf.session_id.is_empty() && f.session_id != nf.session_id {
            return Err(format!(
                "dual agent session mismatch: fabric={} neoforge={}",
                f.session_id, nf.session_id
            ));
        }
        Ok(())
    }

    pub fn set_active_neoforge_generation(&mut self, generation_id: String, manifest_sha256: String) {
        self.active_neoforge_generation = Some(generation_id);
        self.active_neoforge_manifest_sha256 = Some(manifest_sha256);
    }

    pub fn set_expected_neoforge_generation(&mut self, generation_id: String, manifest_sha256: String) {
        self.expected_neoforge_generation = Some((generation_id, manifest_sha256));
    }

    pub fn set_runtime_neoforge_generation(&mut self, generation_id: String) {
        self.runtime_neoforge_generation = Some(generation_id);
    }

    pub fn neoforge_generation_status(&self) -> GenerationSyncStatus {
        match (&self.runtime_neoforge_generation, &self.active_neoforge_generation) {
            (Some(rt), Some(disk)) if rt == disk => GenerationSyncStatus::Matched,
            (Some(_), Some(_)) => GenerationSyncStatus::RestartRequired,
            _ => GenerationSyncStatus::Unknown,
        }
    }

    pub fn neoforge_restart_required(&self) -> Option<bool> {
        match self.neoforge_generation_status() {
            GenerationSyncStatus::Matched => Some(false),
            GenerationSyncStatus::RestartRequired => Some(true),
            GenerationSyncStatus::Unknown => None,
        }
    }

    pub fn record_mechanical_delta_applied(&mut self, acked: bool) {
        self.mechanical_delta_received_count = self.mechanical_delta_received_count.saturating_add(1);
        self.mechanical_delta_applied_count = self.mechanical_delta_applied_count.saturating_add(1);
        self.mechanical_delta_seq = self.mechanical_delta_seq.saturating_add(1);
        if acked {
            self.mechanical_ack_count = self.mechanical_ack_count.saturating_add(1);
        }
        let now_ms = unix_now_ms();
        self.mechanical_sync_evidence = self.capture_evidence(
            SandboxLoader::Fabric,
            self.mechanical_delta_applied_count,
            Some(self.mechanical_delta_seq),
            now_ms,
        );
    }

    pub fn record_gui_mirror_applied(&mut self) {
        self.gui_mirror_applied_count = self.gui_mirror_applied_count.saturating_add(1);
        let now_ms = unix_now_ms();
        self.gui_mirror_evidence = self.capture_evidence(
            SandboxLoader::NeoForge,
            self.gui_mirror_applied_count,
            Some(self.gui_mirror_applied_count),
            now_ms,
        );
    }

    pub fn sync_mechanical_tick(&mut self) {
        self.mechanical_sync_tick_count = self.mechanical_sync_tick_count.saturating_add(1);
        if self.lifecycle.phase == CombinerSessionPhase::Running
            && self.databus.snapshot_resync_required
            && self.fabric_databus_connected
            && self.neoforge_databus_connected
        {
            self.databus.snapshot_resync_required = false;
            self.record_event(format!(
                "databus_snapshot_resynced:epoch={}",
                self.databus.authority_epoch
            ));
        }
    }

    /// Restore prior `authority_epoch` from persisted `fusion-session.json` so epochs remain monotonic across restarts.
    pub fn restore_epoch_from_disk(&mut self, path: &Path) -> Option<u64> {
        let raw = fs::read_to_string(path).ok()?;
        let prev: FusionSessionSnapshot = serde_json::from_str(&raw).ok()?;
        let next_epoch = prev.authority_epoch.saturating_add(1);
        self.lifecycle.authority_epoch = next_epoch;
        self.databus.authority_epoch = next_epoch;
        self.databus.snapshot_resync_required = true;
        Some(next_epoch)
    }

    pub fn mark_initial_running(&mut self, fabric_pid: u32, neoforge_pid: u32) {
        self.lifecycle.phase = CombinerSessionPhase::Starting;
        self.lifecycle.authority_epoch = self.lifecycle.authority_epoch.max(1);
        self.databus.authority_epoch = self.lifecycle.authority_epoch;
        self.databus.fabric_authorized_pid = Some(fabric_pid);
        self.databus.neoforge_authorized_pid = Some(neoforge_pid);
        for (loader, pid) in [
            (SandboxLoader::Fabric, fabric_pid),
            (SandboxLoader::NeoForge, neoforge_pid),
        ] {
            if let Some(inst) = self.lifecycle.instances.get_mut(&loader) {
                inst.pid = Some(pid);
                inst.state = JvmProcessState::Running;
                inst.last_exit_code = None;
                inst.recovery_hint = None;
            }
        }
        self.lifecycle.phase = CombinerSessionPhase::Running;
    }

    pub fn stop_independent(&mut self, loader: SandboxLoader) {
        if let Some(inst) = self.lifecycle.instances.get_mut(&loader) {
            inst.pid = None;
            inst.state = JvmProcessState::Stopped;
        }
        match loader {
            SandboxLoader::Fabric => {
                self.databus.fabric_authorized_pid = None;
                self.fabric_pid_version = None;
                self.fabric_agent_hello = None;
                self.fabric_databus_connected = false;
                self.fabric_world_loaded = false;
                self.fabric_window = None;
                self.next_fabric_restart_at = None;
                self.world_epoch = self.world_epoch.saturating_add(1);
            }
            SandboxLoader::NeoForge => {
                self.databus.neoforge_authorized_pid = None;
                self.neoforge_pid_version = None;
                self.neoforge_agent_hello = None;
                self.expected_neoforge_generation = None;
                self.runtime_neoforge_generation = None;
                self.runtime_neoforge_identity = None;
                self.neoforge_databus_connected = false;
                self.neoforge_world_loaded = false;
                self.neoforge_window = None;
                self.next_neoforge_restart_at = None;
            }
            SandboxLoader::Forge => {}
        }
        self.refresh_dual_phase();
    }

    pub fn on_fabric_exit(&mut self, exit_code: i32, now: Instant) -> bool {
        self.lifecycle
            .record_unexpected_exit(SandboxLoader::Fabric, exit_code);
        self.databus.fabric_authorized_pid = None;
        self.fabric_pid_version = None;
        self.fabric_agent_hello = None;
        self.fabric_databus_connected = false;
        self.fabric_world_loaded = false;
        self.fabric_window = None;
        self.world_epoch = self.world_epoch.saturating_add(1);
        if self.fabric_restarts < self.max_restarts {
            self.fabric_restarts += 1;
            self.next_fabric_restart_at = Some(now + self.restart_backoff);
            true
        } else {
            self.fabric_exhausted = true;
            self.next_fabric_restart_at = None;
            false
        }
    }

    pub fn on_neoforge_exit(&mut self, exit_code: i32, now: Instant) -> bool {
        self.lifecycle
            .record_unexpected_exit(SandboxLoader::NeoForge, exit_code);
        self.databus.neoforge_authorized_pid = None;
        self.neoforge_pid_version = None;
        self.neoforge_agent_hello = None;
        self.expected_neoforge_generation = None;
        self.runtime_neoforge_generation = None;
        self.runtime_neoforge_identity = None;
        self.neoforge_databus_connected = false;
        self.neoforge_world_loaded = false;
        self.neoforge_window = None;
        if self.neoforge_restarts < self.max_restarts {
            self.neoforge_restarts += 1;
            self.next_neoforge_restart_at = Some(now + self.restart_backoff);
            true
        } else {
            self.neoforge_exhausted = true;
            self.next_neoforge_restart_at = None;
            false
        }
    }

    pub fn on_overlay_exit(&mut self) -> bool {
        if self.overlay_restarts < self.max_restarts {
            self.overlay_restarts += 1;
            self.lifecycle.last_recovery_result = Some(format!(
                "recovering_overlay:attempt={}",
                self.overlay_restarts
            ));
            true
        } else {
            false
        }
    }

    pub fn should_restart_fabric(&self, now: Instant) -> bool {
        !self.fabric_exhausted
            && self
                .next_fabric_restart_at
                .is_some_and(|deadline| now >= deadline)
    }

    pub fn should_restart_neoforge(&self, now: Instant) -> bool {
        !self.neoforge_exhausted
            && self
                .next_neoforge_restart_at
                .is_some_and(|deadline| now >= deadline)
    }

    pub fn on_fabric_restarted(&mut self, new_pid: u32) {
        self.next_fabric_restart_at = None;
        self.lifecycle.authority_epoch = self.lifecycle.authority_epoch.saturating_add(1);
        self.databus.authority_epoch = self.lifecycle.authority_epoch;
        self.databus.fabric_authorized_pid = Some(new_pid);
        self.databus.snapshot_resync_required = true;
        self.databus.total_reauthorizations += 1;
        self.recovery_verified_count = self.recovery_verified_count.saturating_add(1);
        self.lifecycle
            .attempt_recovery(SandboxLoader::Fabric, new_pid, true);
        self.refresh_dual_phase();
    }

    pub fn on_neoforge_restarted(&mut self, new_pid: u32) {
        self.next_neoforge_restart_at = None;
        self.databus.neoforge_authorized_pid = Some(new_pid);
        self.databus.snapshot_resync_required = true;
        self.databus.total_reauthorizations += 1;
        self.recovery_verified_count = self.recovery_verified_count.saturating_add(1);
        self.lifecycle
            .attempt_recovery(SandboxLoader::NeoForge, new_pid, true);
        self.refresh_dual_phase();
    }

    /// Track window rebuild (PID or CGWindowID change) and fullscreen/visibility transitions.
    /// Returns `true` if the window identity changed (rebuild detected).
    pub fn update_window_binding(
        &mut self,
        loader: &str,
        pid: u32,
        window_id: u32,
        fullscreen: bool,
        visible: bool,
    ) -> bool {
        let next = WindowBindingState {
            loader: loader.to_string(),
            pid,
            window_id,
            fullscreen,
            visible,
        };
        let slot = match loader {
            "fabric" => &mut self.fabric_window,
            "neoforge" => &mut self.neoforge_window,
            _ => return false,
        };
        let rebuilt = slot
            .as_ref()
            .is_some_and(|prev| prev.pid != pid || prev.window_id != window_id);
        *slot = Some(next);
        rebuilt
    }

    pub fn acknowledge_snapshot_resync(&mut self) {
        self.databus.snapshot_resync_required = false;
    }

    fn refresh_dual_phase(&mut self) {
        let fabric_up = self
            .lifecycle
            .instances
            .get(&SandboxLoader::Fabric)
            .is_some_and(|i| i.state == JvmProcessState::Running);
        let neoforge_up = self
            .lifecycle
            .instances
            .get(&SandboxLoader::NeoForge)
            .is_some_and(|i| i.state == JvmProcessState::Running);
        self.lifecycle.phase = if fabric_up && neoforge_up {
            CombinerSessionPhase::Running
        } else if fabric_up || neoforge_up {
            CombinerSessionPhase::Degraded
        } else {
            CombinerSessionPhase::Stopped
        };
    }

    pub fn snapshot(&self) -> FusionSessionSnapshot {
        let (mod_count, mod_summary, mod_conflicts) = match &self.mod_plan {
            Some(plan) => {
                let conflicts: Vec<String> = plan
                    .assignments
                    .iter()
                    .filter_map(|a| {
                        a.conflict_reason
                            .as_ref()
                            .map(|reason| format!("{}: {reason}", a.file_name))
                    })
                    .collect();
                (
                    plan.total_jars,
                    format!(
                        "total={} fabric={} neoforge={} forge={} unknown={}",
                        plan.total_jars,
                        plan.fabric_count,
                        plan.neoforge_count,
                        plan.forge_count,
                        plan.unknown_count
                    ),
                    conflicts,
                )
            }
            None => (0, "no_mod_scan".to_string(), Vec::new()),
        };
        let overstressed_count = self
            .mechanical_registry
            .active
            .values()
            .filter(|(s, _)| s.overstressed)
            .count();
        FusionSessionSnapshot {
            session_id: self.lifecycle.session_id.clone(),
            phase: self.lifecycle.phase,
            authority_epoch: self.lifecycle.authority_epoch,
            heartbeat_ticks: self.heartbeat_ticks,
            fabric_restarts: self.fabric_restarts,
            neoforge_restarts: self.neoforge_restarts,
            overlay_restarts: self.overlay_restarts,
            fabric_exhausted: self.fabric_exhausted,
            neoforge_exhausted: self.neoforge_exhausted,
            dual_windows_associated: self.dual_windows_associated(),
            mechanical_structures_count: self.mechanical_registry.active.len(),
            mechanical_delta_seq: self.mechanical_delta_seq,
            mechanical_overstressed_count: overstressed_count,
            selected_structure_id: self.selected_structure_id.clone(),
            subscribed_structures: self.subscribed_structures.clone(),
            settled_mech_requests: self.settled_mech_requests,
            rejected_mech_requests: self.rejected_mech_requests,
            gui_binding: self.gui_binding.clone(),
            last_recovery_result: self.lifecycle.last_recovery_result.clone(),
            mod_count,
            mod_summary,
            mod_conflicts,
            fabric_window: self.fabric_window.clone(),
            neoforge_window: self.neoforge_window.clone(),
            databus: self.databus.clone(),
            recent_control_receipts: self.control_receipts.values().rev().take(8).cloned().collect(),
            recent_mech_ops: self.mech_ops.values().rev().take(8).cloned().collect(),
            journal_restored_count: self.journal_restored_count,
            indeterminate_count: self
                .control_receipts
                .values()
                .filter(|r| r.status == ControlCommandStatus::TimedOutQueryRequired)
                .count()
                + self
                    .mech_ops
                    .values()
                    .filter(|m| m.status == MechOpStatus::TimedOutQueryRequired)
                    .count(),
            active_neoforge_generation: self.active_neoforge_generation.clone(),
            active_neoforge_manifest_sha256: self.active_neoforge_manifest_sha256.clone(),
            runtime_neoforge_generation: self.runtime_neoforge_generation.clone(),
            runtime_neoforge_identity: self.runtime_neoforge_identity.clone(),
            neoforge_generation_status: Some(self.neoforge_generation_status()),
            fabric_agent_hello: self.fabric_agent_hello.clone(),
            neoforge_agent_hello: self.neoforge_agent_hello.clone(),
            dual_agent_consistent: self.verify_dual_agent_consistency().is_ok(),
            playable_readiness: PlayableBuildReadiness {
                fabric_world_loaded: if self.fabric_world_loaded {
                    ReadinessEvidence {
                        status: ReadinessStatus::Pass,
                        count: 1,
                        reason: "window_title_signal_singleplayer_or_multiplayer".to_string(),
                        ..ReadinessEvidence::not_tested("")
                    }
                } else {
                    ReadinessEvidence::not_tested("fabric_not_in_world")
                },
                neoforge_world_loaded: if self.neoforge_world_loaded {
                    ReadinessEvidence {
                        status: ReadinessStatus::Pass,
                        count: 1,
                        reason: "window_title_signal_singleplayer_or_multiplayer".to_string(),
                        ..ReadinessEvidence::not_tested("")
                    }
                } else {
                    ReadinessEvidence::not_tested("neoforge_not_in_world")
                },
                dual_runtime_connected: if self.fabric_databus_connected
                    && self.neoforge_databus_connected
                {
                    ReadinessEvidence {
                        status: ReadinessStatus::Pass,
                        count: 2,
                        reason: "both_loaders_registered_and_connected".to_string(),
                        ..ReadinessEvidence::not_tested("")
                    }
                } else {
                    ReadinessEvidence {
                        status: ReadinessStatus::Pending,
                        count: u64::from(self.fabric_databus_connected)
                            + u64::from(self.neoforge_databus_connected),
                        reason: "waiting_for_both_loaders_databus_registration".to_string(),
                        ..ReadinessEvidence::not_tested("")
                    }
                },
                databus_connected: if self.fabric_databus_connected
                    && self.neoforge_databus_connected
                {
                    ReadinessEvidence {
                        status: ReadinessStatus::Pass,
                        count: 2,
                        reason: "databus_peers_connected".to_string(),
                        ..ReadinessEvidence::not_tested("")
                    }
                } else {
                    ReadinessEvidence::not_tested("databus_peers_not_both_connected")
                },
                player_sync: self.eval_evidence(
                    &self.player_sync_evidence,
                    SandboxLoader::Fabric,
                    unix_now_ms(),
                    self.freshness_config.player_sync_ms,
                    "player_state_received",
                    "no_player_sync_observed_yet",
                ),
                entity_sync: self.eval_evidence(
                    &self.entity_sync_evidence,
                    SandboxLoader::NeoForge,
                    unix_now_ms(),
                    self.freshness_config.entity_sync_ms,
                    "entity_sync_ack_observed",
                    "no_entity_sync_ack_observed_yet",
                ),
                mechanical_state_sync: self.eval_evidence(
                    &self.mechanical_sync_evidence,
                    SandboxLoader::Fabric,
                    unix_now_ms(),
                    self.freshness_config.mechanical_sync_ms,
                    "mechanical_delta_applied",
                    "no_real_mechanical_delta_applied_yet",
                ),
                neoforge_gui_mirror: self.eval_evidence(
                    &self.gui_mirror_evidence,
                    SandboxLoader::NeoForge,
                    unix_now_ms(),
                    self.freshness_config.gui_mirror_ms,
                    "gui_mirror_state_applied",
                    "no_gui_mirror_state_applied_yet",
                ),
                fusion_runtime_recovery: ReadinessEvidence::from_count(
                    self.recovery_verified_count,
                    None,
                    "runtime_recovery_verified",
                    "no_fault_recovery_observed_yet",
                ),
            },
            recent_events: self.lifecycle_events.clone(),
        }
    }

    pub fn write_session_snapshot(&self, path: &Path) {
        let snap = self.snapshot();
        if let Ok(json) = serde_json::to_string_pretty(&snap) {
            let tmp = path.with_extension("json.tmp");
            if fs::write(&tmp, json).is_ok() {
                let _ = fs::rename(&tmp, path);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn e2e_single_side_and_dual_side_recovery_with_epoch_and_databus() {
        let mut state = FusionResilienceState::new("fusion-e2e-1", None);
        let t0 = Instant::now();
        state.mark_initial_running(101, 202);
        assert_eq!(state.lifecycle.phase, CombinerSessionPhase::Running);
        assert_eq!(state.databus.authority_epoch, 1);

        // Single-side NeoForge fault & recovery
        assert!(state.on_neoforge_exit(1, t0));
        assert_eq!(state.lifecycle.phase, CombinerSessionPhase::Degraded);
        assert_eq!(state.databus.neoforge_authorized_pid, None);
        assert!(state.should_restart_neoforge(t0 + Duration::from_secs(2)));
        state.on_neoforge_restarted(203);
        assert_eq!(state.lifecycle.phase, CombinerSessionPhase::Running);
        assert!(state.databus.snapshot_resync_required);
        state.acknowledge_snapshot_resync();
        assert!(!state.databus.snapshot_resync_required);

        // Dual-side fault & consecutive recovery
        assert!(state.on_fabric_exit(137, t0));
        assert!(state.on_neoforge_exit(137, t0));
        state.on_fabric_restarted(102);
        assert_eq!(state.lifecycle.phase, CombinerSessionPhase::Degraded);
        assert_eq!(state.databus.authority_epoch, 2);
        state.on_neoforge_restarted(204);
        assert_eq!(state.lifecycle.phase, CombinerSessionPhase::Running);
        assert_eq!(state.databus.total_reauthorizations, 3);
    }

    #[test]
    fn e2e_window_rebuild_fullscreen_and_overlay_fault_recovery() {
        let mut state = FusionResilienceState::new("fusion-e2e-2", None);
        state.mark_initial_running(101, 202);
        assert!(!state.update_window_binding("fabric", 101, 1000, false, true));
        // Window rebuild after Fabric restart (new PID + new CGWindowID)
        assert!(state.update_window_binding("fabric", 105, 1001, true, true));
        assert!(state.fabric_window.as_ref().unwrap().fullscreen);

        // Overlay fault recovery up to budget
        for _ in 0..3 {
            assert!(state.on_overlay_exit());
        }
        assert!(!state.on_overlay_exit());
    }

    #[test]
    fn e2e_session_persistence_and_monotonic_epoch_restore() {
        let dir = std::env::temp_dir().join(format!("fusion_resilience_test_{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let path = dir.join("fusion-session.json");

        let mut s1 = FusionResilienceState::new("fusion-persist-1", None);
        s1.mark_initial_running(101, 202);
        s1.on_fabric_restarted(102); // epoch -> 2
        s1.write_session_snapshot(&path);

        let mut s2 = FusionResilienceState::new("fusion-persist-2", None);
        let restored = s2.restore_epoch_from_disk(&path);
        assert_eq!(restored, Some(3));
        assert_eq!(s2.lifecycle.authority_epoch, 3);
        assert!(s2.databus.snapshot_resync_required);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn e2e_independent_stop_and_restart_budget_exhaustion() {
        let mut state = FusionResilienceState::new("fusion-e2e-3", None);
        let t0 = Instant::now();
        state.mark_initial_running(101, 202);
        state.stop_independent(SandboxLoader::NeoForge);
        assert_eq!(state.lifecycle.phase, CombinerSessionPhase::Degraded);

        for attempt in 1..=3 {
            assert!(state.on_neoforge_exit(1, t0), "attempt {attempt}");
        }
        assert!(!state.on_neoforge_exit(1, t0));
        assert!(state.neoforge_exhausted);
    }

    #[test]
    fn e2e_live_supervision_dual_window_and_mechanical_sync() {
        let mut state = FusionResilienceState::new("fusion-live-e2e", None);
        state.mark_initial_running(101, 202);
        state.record_event("initial_running");
        state.record_heartbeat_tick();

        state.update_window_binding("fabric", 101, 1000, false, true);
        assert!(!state.dual_windows_associated());
        state.update_window_binding("neoforge", 202, 2000, false, true);
        assert!(state.dual_windows_associated());

        state.record_databus_connected("fabric", true);
        state.record_databus_connected("neoforge", true);
        state.databus.snapshot_resync_required = true;
        state.sync_mechanical_tick();
        assert!(!state.databus.snapshot_resync_required);
        assert_eq!(state.mechanical_sync_tick_count, 1);
        assert_eq!(state.mechanical_delta_seq, 0);

        let snap = state.snapshot();
        assert!(snap.dual_windows_associated);
        assert_eq!(snap.heartbeat_ticks, 1);
        assert_eq!(snap.playable_readiness.mechanical_state_sync.status, ReadinessStatus::NotTested);
        assert_eq!(snap.playable_readiness.player_sync.status, ReadinessStatus::NotTested);
        assert_eq!(snap.playable_readiness.entity_sync.status, ReadinessStatus::NotTested);
        assert_eq!(snap.playable_readiness.neoforge_gui_mirror.status, ReadinessStatus::NotTested);
        assert_eq!(snap.playable_readiness.fusion_runtime_recovery.status, ReadinessStatus::NotTested);
        assert!(snap.recent_events.iter().any(|e| e.contains("databus_snapshot_resynced")));
    }

    #[test]
    fn e2e_product_completeness_intents_gui_and_control_commands() {
        use crate::window_orchestrator::core_mechanical_loop::AuthoritativeMechanicalState;
        let mut state = FusionResilienceState::new("fusion-complete-e2e", None);
        state.mark_initial_running(101, 202);
        state.mechanical_registry.register_or_update(
            AuthoritativeMechanicalState {
                structure_id: "press-alpha".to_string(),
                authority_epoch: 1,
                structure_version: 1,
                assembly_nonce: 11,
                rpm: 64,
                stress_su: 256,
                capacity_su: 512,
                overstressed: false,
                recipe_progress_pct: 50,
            },
            1,
            1000,
        );

        state.select_gui_structure("press-alpha");
        assert!(state.gui_binding.is_some());
        assert!(state.submit_mechanical_intent("press-alpha", "set_speed"));
        assert!(!state.submit_mechanical_intent("missing-struct", "set_speed"));
        assert_eq!(state.settled_mech_requests, 1);
        assert_eq!(state.rejected_mech_requests, 1);

        // Degraded mode rejects mechanical intents fail-closed
        state.on_neoforge_exit(1, Instant::now());
        assert!(!state.submit_mechanical_intent("press-alpha", "set_speed"));
        assert_eq!(state.rejected_mech_requests, 2);

        // Control command file round-trip
        let dir = std::env::temp_dir().join(format!("fusion_ctrl_test_{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let ctrl_path = dir.join("fusion-control.json");
        fs::write(&ctrl_path, r#"{"action":"rescan_mods","target":null}"#).unwrap();
        let cmd = FusionResilienceState::take_control_command(&ctrl_path).unwrap();
        assert_eq!(cmd.action, "rescan_mods");
        assert!(!ctrl_path.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn e2e_user_operation_lifecycle_idempotency_timeout_query_and_config() {
        use crate::window_orchestrator::core_mechanical_loop::AuthoritativeMechanicalState;
        let mut state = FusionResilienceState::new("fusion-user-journey", None);

        // Runtime config validation & apply
        let mut bad_cfg = FusionRuntimeConfig::default();
        bad_cfg.max_restarts = 99;
        assert!(state.apply_config(bad_cfg).is_err());

        let mut cfg = FusionRuntimeConfig::default();
        cfg.max_restarts = 4;
        assert!(state.apply_config(cfg).is_ok());
        assert_eq!(state.max_restarts, 4);

        // Control command lifecycle: queue -> complete -> duplicate rejected -> cancel
        let r1 = state.begin_control_command("ctrl-1", "rescan_mods");
        assert_eq!(r1.status, ControlCommandStatus::Queued);
        state.complete_control_command("ctrl-1", ControlCommandStatus::Completed, "ok");
        assert_eq!(
            state.query_control_receipt("ctrl-1").unwrap().status,
            ControlCommandStatus::Completed
        );
        let dup = state.begin_control_command("ctrl-1", "rescan_mods");
        assert_eq!(dup.status, ControlCommandStatus::RejectedDuplicate);

        state.begin_control_command("ctrl-2", "restart_neoforge");
        assert!(state.cancel_control_command("ctrl-2"));
        assert_eq!(
            state.query_control_receipt("ctrl-2").unwrap().status,
            ControlCommandStatus::Cancelled
        );

        // Mechanical op lifecycle: tracked request_id, duplicate idempotency, timeout query
        state.mark_initial_running(101, 202);
        state.mechanical_registry.register_or_update(
            AuthoritativeMechanicalState {
                structure_id: "mixer-1".to_string(),
                authority_epoch: 1,
                structure_version: 1,
                assembly_nonce: 7,
                rpm: 32,
                stress_su: 128,
                capacity_su: 512,
                overstressed: false,
                recipe_progress_pct: 10,
            },
            1,
            1000,
        );
        state.select_gui_structure("mixer-1");
        let op1 = state.submit_mechanical_intent_tracked("op-1", "mixer-1", "toggle");
        assert_eq!(op1.status, MechOpStatus::Settled);
        let op1_dup = state.submit_mechanical_intent_tracked("op-1", "mixer-1", "toggle");
        assert_eq!(op1_dup.status, MechOpStatus::Settled);
        assert_eq!(state.settled_mech_requests, 1);

        state.mark_mechanical_op_timeout("op-1");
        assert_eq!(
            state.query_mechanical_op("op-1").unwrap().status,
            MechOpStatus::TimedOutQueryRequired
        );

        state.invalidate_structure_gui("mixer-1", "structure_unloaded");
        assert!(!state.gui_binding.as_ref().unwrap().data_fresh);
    }

    #[test]
    fn e2e_persistent_journal_crash_reconcile_and_batch_dispatch() {
        use crate::window_orchestrator::core_mechanical_loop::AuthoritativeMechanicalState;
        let dir = std::env::temp_dir().join(format!("fusion_journal_test_{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let journal_path = dir.join("fusion-command-journal.json");

        let mut s1 = FusionResilienceState::new("fusion-j1", None);
        s1.mark_initial_running(101, 202);
        s1.mechanical_registry.register_or_update(
            AuthoritativeMechanicalState {
                structure_id: "press-1".to_string(),
                authority_epoch: 1,
                structure_version: 1,
                assembly_nonce: 1,
                rpm: 64,
                stress_su: 128,
                capacity_su: 512,
                overstressed: false,
                recipe_progress_pct: 0,
            },
            1,
            1000,
        );

        s1.begin_control_command("c-done", "rescan_mods");
        s1.complete_control_command("c-done", ControlCommandStatus::Completed, "ok");
        s1.begin_control_command("c-inflight", "restart_neoforge");

        let batch = s1.dispatch_mechanical_batch(&[
            ("m-1", "press-1", "start"),
            ("m-1", "press-1", "start"), // duplicate in same batch
            ("m-2", "missing", "start"),
        ]);
        assert_eq!(batch.len(), 3);
        assert_eq!(s1.settled_mech_requests, 1);
        assert_eq!(s1.rejected_mech_requests, 1);
        s1.save_journal(&journal_path);

        // Simulate restart & restore
        let mut s2 = FusionResilienceState::new("fusion-j2", None);
        let restored = s2.restore_journal_from_disk(&journal_path);
        assert_eq!(restored, 4);
        assert_eq!(
            s2.query_control_receipt("c-done").unwrap().status,
            ControlCommandStatus::Completed
        );
        // In-flight command becomes TimedOutQueryRequired, never blindly re-executed
        assert_eq!(
            s2.query_control_receipt("c-inflight").unwrap().status,
            ControlCommandStatus::TimedOutQueryRequired
        );
        // Duplicate request_id after restart is still rejected
        let dup_after_restart = s2.begin_control_command("c-done", "rescan_mods");
        assert_eq!(dup_after_restart.status, ControlCommandStatus::RejectedDuplicate);

        // Reconcile indeterminate command
        assert!(s2.reconcile_control_receipt(
            "c-inflight",
            ControlCommandStatus::Completed,
            "verified_after_restart"
        ));
        assert_eq!(s2.snapshot().indeterminate_count, 0);

        let _ = fs::remove_dir_all(&dir);
    }
}

static RESCAN_MUTEX: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
static GENERATION_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

pub fn compute_file_sha256(path: &Path) -> Result<(u64, String), String> {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let mut file = fs::File::open(path)
        .map_err(|e| format!("failed to open {} for sha256: {e}", path.display()))?;
    let meta = file
        .metadata()
        .map_err(|e| format!("failed to stat {}: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 8192];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let hex = digest.iter().map(|b| format!("{b:02x}")).collect::<String>();
    Ok((meta.len(), hex))
}

struct CrossProcessRescanLock {
    _file: fs::File,
}

fn acquire_cross_process_rescan_lock(env_dir: &Path) -> Result<CrossProcessRescanLock, String> {
    use std::os::unix::io::AsRawFd;
    let lock_path = env_dir.join(".rescan.lock");
    let file = fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .open(&lock_path)
        .map_err(|e| format!("failed to open rescan flock ({}): {e}", lock_path.display()))?;
    // Kernel-managed advisory exclusive lock: automatically released on close, exit, or SIGKILL.
    // No stale lock file deletion or PID-reuse heuristics needed.
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc != 0 {
        let err = std::io::Error::last_os_error();
        return Err(format!(
            "cross-process rescan flock busy ({}): {err}",
            lock_path.display()
        ));
    }
    Ok(CrossProcessRescanLock { _file: file })
}

fn is_safe_single_segment(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains('/')
        && !name.contains('\\')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '+'))
}

fn set_readonly_strict(path: &Path) -> Result<(), String> {
    let mut perms = fs::metadata(path)
        .map_err(|e| format!("failed to read metadata for {}: {e}", path.display()))?
        .permissions();
    perms.set_readonly(true);
    fs::set_permissions(path, perms)
        .map_err(|e| format!("failed to set readonly permissions on {}: {e}", path.display()))
}

/// Verify that `active-generation` in `env_dir` has a valid single-segment ID, consistent `manifest.json`,
/// and that every regular JAR in `generations/<gen-id>/mods/` matches its recorded SHA-256.
pub fn verify_generation_manifest(env_dir: &Path) -> Result<(NeoForgeGenerationManifest, String), String> {
    let active_path = env_dir.join("active-generation");
    let gen_id = fs::read_to_string(&active_path)
        .map_err(|e| format!("missing active-generation: {e}"))?
        .trim()
        .to_string();
    if !is_safe_single_segment(&gen_id) {
        return Err(format!("unsafe active-generation id: {gen_id:?}"));
    }
    let gen_dir = env_dir.join("generations").join(&gen_id);
    let manifest_path = gen_dir.join("manifest.json");
    let (_, manifest_sha256) = compute_file_sha256(&manifest_path)?;
    let raw = fs::read_to_string(&manifest_path)
        .map_err(|e| format!("missing generation manifest {}: {e}", manifest_path.display()))?;
    let manifest: NeoForgeGenerationManifest = serde_json::from_str(&raw)
        .map_err(|e| format!("invalid generation manifest: {e}"))?;
    if manifest.generation_id != gen_id {
        return Err(format!(
            "manifest generation_id mismatch: active={gen_id}, manifest={}",
            manifest.generation_id
        ));
    }
    let mods_dir = gen_dir.join("mods");
    for entry in &manifest.entries {
        if !is_safe_single_segment(&entry.filename) {
            return Err(format!("unsafe manifest entry filename: {:?}", entry.filename));
        }
        if entry.generation_id != manifest.generation_id {
            return Err(format!(
                "manifest entry generation mismatch for {}: expected {}, got {}",
                entry.filename, manifest.generation_id, entry.generation_id
            ));
        }
        if entry.loader != "neoforge" {
            return Err(format!(
                "unexpected loader in neoforge manifest for {}: {}",
                entry.filename, entry.loader
            ));
        }
        let jar_path = mods_dir.join(&entry.filename);
        let lmeta = fs::symlink_metadata(&jar_path)
            .map_err(|e| format!("missing generation jar {}: {e}", jar_path.display()))?;
        if lmeta.file_type().is_symlink() || !lmeta.is_file() {
            return Err(format!(
                "generation jar must be an immutable regular file (not symlink): {}",
                jar_path.display()
            ));
        }
        let (size, sha) = compute_file_sha256(&jar_path)?;
        if size != entry.file_size || sha != entry.sha256 {
            return Err(format!(
                "mod content mismatch for {}: expected sha256={} size={}, got sha256={} size={}",
                entry.filename, entry.sha256, entry.file_size, sha, size
            ));
        }
    }
    Ok((manifest, manifest_sha256))
}

/// Prepare `sandbox/neoforge_env/` atomically with content-addressed `objects/sha256/`,
/// immutable read-only `generations/<gen-id>/mods/`, `manifest.json`, `active-generation`,
/// and isolated `config/`, `defaultconfigs/`, `saves/`.
pub fn prepare_isolated_neoforge_env(
    sandbox_dir: &Path,
    plan: &CombinerModDiscoveryPlan,
) -> Result<PreparedNeoForgeEnvironment, String> {
    let _guard = RESCAN_MUTEX
        .get_or_init(|| std::sync::Mutex::new(()))
        .lock()
        .map_err(|_| "rescan mutex poisoned".to_string())?;

    let env_dir = sandbox_dir.join("neoforge_env");
    fs::create_dir_all(&env_dir)
        .map_err(|e| format!("failed to create neoforge_env: {e}"))?;
    let _proc_lock = acquire_cross_process_rescan_lock(&env_dir)?;

    let gen_seq = GENERATION_COUNTER.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let generation_id = format!("gen-{}-{}-{}", std::process::id(), unix_now_ms(), gen_seq);
    let objects_dir = env_dir.join("objects").join("sha256");
    fs::create_dir_all(&objects_dir)
        .map_err(|e| format!("failed to create objects/sha256 dir: {e}"))?;
    let generations_dir = env_dir.join("generations");
    let gen_dir = generations_dir.join(&generation_id);
    let staging_mods = gen_dir.join("mods");
    fs::create_dir_all(&staging_mods)
        .map_err(|e| format!("failed to create generation mods dir: {e}"))?;

    let mut entries = Vec::new();
    #[cfg(unix)]
    {
        use std::io::{Read, Write};
        use std::os::unix::fs::symlink;
        use sha2::{Digest, Sha256};
        // Isolate config, defaultconfigs, and saves per loader to prevent cross-loader clobbering.
        for isolated in ["config", "defaultconfigs", "saves"] {
            let p = env_dir.join(isolated);
            if p.is_symlink() {
                fs::remove_file(&p)
                    .map_err(|e| format!("failed to remove legacy symlink {isolated}: {e}"))?;
            }
            fs::create_dir_all(&p)
                .map_err(|e| format!("failed to create isolated {isolated}: {e}"))?;
        }
        // Share only read-only resourcepacks.
        let rp_src = sandbox_dir.join("resourcepacks");
        let rp_dst = env_dir.join("resourcepacks");
        if rp_src.exists() && !rp_dst.exists() {
            symlink(&rp_src, &rp_dst)
                .map_err(|e| format!("failed to symlink resourcepacks: {e}"))?;
        }

        let mods_src_dir = sandbox_dir.join("mods");
        for entry in &plan.assignments {
            if entry.loader == Some(SandboxLoader::NeoForge) {
                if !is_safe_single_segment(&entry.file_name) {
                    return Err(format!("unsafe NeoForge JAR filename: {:?}", entry.file_name));
                }
                let src_jar = mods_src_dir.join(&entry.file_name);
                if !src_jar.is_file() {
                    return Err(format!("missing NeoForge JAR: {}", src_jar.display()));
                }
                let canonical = fs::canonicalize(&src_jar)
                    .map_err(|e| format!("failed to canonicalize {}: {e}", src_jar.display()))?;
                // Stream-hash & write into object temp file in a single pass so concurrent source edits
                // cannot split hash calculation from copied bytes.
                let tmp_seq = GENERATION_COUNTER.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let obj_tmp = objects_dir.join(format!(
                    "stage-{}-{}-{}.tmp",
                    std::process::id(),
                    unix_now_ms(),
                    tmp_seq
                ));
                let mut src_file = fs::File::open(&canonical)
                    .map_err(|e| format!("failed to open {}: {e}", canonical.display()))?;
                let mut tmp_file = fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&obj_tmp)
                    .map_err(|e| format!("failed to create unique temp object {}: {e}", obj_tmp.display()))?;
                let mut hasher = Sha256::new();
                let mut file_size = 0u64;
                let mut buf = [0u8; 8192];
                loop {
                    let n = src_file
                        .read(&mut buf)
                        .map_err(|e| format!("failed to read {}: {e}", canonical.display()))?;
                    if n == 0 {
                        break;
                    }
                    hasher.update(&buf[..n]);
                    tmp_file
                        .write_all(&buf[..n])
                        .map_err(|e| format!("failed to write temp object: {e}"))?;
                    file_size = file_size.saturating_add(n as u64);
                }
                tmp_file
                    .sync_all()
                    .map_err(|e| format!("failed to sync temp object: {e}"))?;
                drop(tmp_file);
                let digest = hasher.finalize();
                let sha256: String = digest.iter().map(|b| format!("{b:02x}")).collect();

                let obj_path = objects_dir.join(&sha256);
                if obj_path.exists() {
                    let _ = fs::remove_file(&obj_tmp);
                    let (existing_size, existing_sha) = compute_file_sha256(&obj_path)?;
                    if existing_size != file_size || existing_sha != sha256 {
                        return Err(format!("existing object store corruption for {sha256}"));
                    }
                    set_readonly_strict(&obj_path)?;
                } else {
                    fs::rename(&obj_tmp, &obj_path)
                        .map_err(|e| format!("failed to commit object {sha256}: {e}"))?;
                    set_readonly_strict(&obj_path)?;
                }

                let dst_jar = staging_mods.join(&entry.file_name);
                fs::copy(&obj_path, &dst_jar)
                    .map_err(|e| format!("failed to materialize {} from object store: {e}", entry.file_name))?;
                let (dst_size, dst_sha) = compute_file_sha256(&dst_jar)?;
                if dst_size != file_size || dst_sha != sha256 {
                    return Err(format!("materialized jar verification failed for {}", entry.file_name));
                }
                set_readonly_strict(&dst_jar)?;

                entries.push(ModManifestEntry {
                    filename: entry.file_name.clone(),
                    canonical_path: canonical.to_string_lossy().to_string(),
                    file_size,
                    sha256,
                    loader: "neoforge".to_string(),
                    generation_id: generation_id.clone(),
                });
            }
        }
    }

    let manifest = NeoForgeGenerationManifest {
        generation_id: generation_id.clone(),
        created_at_ms: unix_now_ms(),
        entries,
    };
    let manifest_path = gen_dir.join("manifest.json");
    let manifest_tmp = gen_dir.join("manifest.json.tmp");
    let manifest_json = serde_json::to_string_pretty(&manifest)
        .map_err(|e| format!("failed to serialize manifest: {e}"))?;
    fs::write(&manifest_tmp, manifest_json)
        .map_err(|e| format!("failed to write manifest.tmp: {e}"))?;
    fs::rename(&manifest_tmp, &manifest_path)
        .map_err(|e| format!("failed to activate manifest.json: {e}"))?;
    let (_, manifest_sha256) = compute_file_sha256(&manifest_path)?;

    let active_tmp = env_dir.join("active-generation.tmp");
    let active_path = env_dir.join("active-generation");
    fs::write(&active_tmp, &generation_id)
        .map_err(|e| format!("failed to write active-generation.tmp: {e}"))?;
    fs::rename(&active_tmp, &active_path)
        .map_err(|e| format!("failed to activate generation: {e}"))?;

    // Maintain `neoforge_env/mods` pointing to the active generation's `mods/` directory.
    let final_mods = env_dir.join("mods");
    let backup_mods = env_dir.join(format!(".mods_backup_{}", std::process::id()));
    if backup_mods.exists() {
        let _ = fs::remove_dir_all(&backup_mods);
    }
    if final_mods.is_symlink() {
        let _ = fs::remove_file(&final_mods);
    } else if final_mods.exists() {
        fs::rename(&final_mods, &backup_mods)
            .map_err(|e| format!("failed to move previous mods dir aside: {e}"))?;
    }
    #[cfg(unix)]
    {
        if let Err(e) = std::os::unix::fs::symlink(&staging_mods, &final_mods) {
            if backup_mods.exists() {
                let _ = fs::rename(&backup_mods, &final_mods);
            }
            return Err(format!("failed to link active mods dir: {e}"));
        }
    }
    if backup_mods.exists() {
        let _ = fs::remove_dir_all(&backup_mods);
    }

    Ok(PreparedNeoForgeEnvironment {
        path: env_dir,
        mods_dir: staging_mods,
        generation_id,
        manifest_path,
        manifest_sha256,
        mod_count: manifest.entries.len(),
        verified: true,
    })
}

#[cfg(test)]
mod playable_tests {
    use super::*;

    #[test]
    fn isolated_neoforge_env_excludes_fabric_mods_and_tracks_world_load() {
        let dir = std::env::temp_dir().join(format!("fusion_playable_test_{}", std::process::id()));
        let mods_dir = dir.join("mods");
        let _ = fs::create_dir_all(&mods_dir);
        fs::write(mods_dir.join("jei-neoforge.jar"), b"dummy").unwrap();
        fs::write(mods_dir.join("jade-fabric.jar"), b"dummy").unwrap();

        let plan = CombinerModDiscoveryPlan {
            mods_dir: mods_dir.display().to_string(),
            total_jars: 2,
            fabric_count: 1,
            neoforge_count: 1,
            forge_count: 0,
            unknown_count: 0,
            real_create_jar_present: false,
            real_create_jar_calibrated: false,
            assignments: vec![
                crate::window_orchestrator::combiner_product::ModAssignmentEntry {
                    file_name: "jei-neoforge.jar".to_string(),
                    loader: Some(SandboxLoader::NeoForge),
                    sandbox_dir: "sandbox/neoforge".to_string(),
                    conflict_reason: None,
                },
                crate::window_orchestrator::combiner_product::ModAssignmentEntry {
                    file_name: "jade-fabric.jar".to_string(),
                    loader: Some(SandboxLoader::Fabric),
                    sandbox_dir: "sandbox/fabric".to_string(),
                    conflict_reason: None,
                },
            ],
        };

        let prepared = prepare_isolated_neoforge_env(&dir, &plan).unwrap();
        assert!(prepared.verified);
        assert_eq!(prepared.mod_count, 1);
        assert!(prepared.mods_dir.join("jei-neoforge.jar").exists());
        assert!(!prepared.mods_dir.join("jade-fabric.jar").exists());

        let mut state = FusionResilienceState::new("playable-e2e", Some(plan));
        state.mark_initial_running(101, 202);
        // Without real events, player/entity/mech/gui/recovery must NOT be Pass!
        let initial = state.snapshot();
        assert_eq!(initial.playable_readiness.player_sync.status, ReadinessStatus::NotTested);
        assert_eq!(initial.playable_readiness.entity_sync.status, ReadinessStatus::NotTested);
        assert_eq!(initial.playable_readiness.mechanical_state_sync.status, ReadinessStatus::NotTested);
        assert_eq!(initial.playable_readiness.neoforge_gui_mirror.status, ReadinessStatus::NotTested);
        assert_eq!(initial.playable_readiness.fusion_runtime_recovery.status, ReadinessStatus::NotTested);

        // Real events flip them to Pass
        state.record_databus_connected("fabric", true);
        state.record_databus_connected("neoforge", true);
        state.record_player_sync();
        state.record_entity_sync_ack();
        state.record_mechanical_delta_applied(true);
        state.record_gui_mirror_applied();
        state.update_world_loaded_from_title("fabric", Some("Minecraft* 1.21.4 - Singleplayer"));
        state.update_world_loaded_from_title("neoforge", Some("Minecraft NeoForge* 1.21.4 - Singleplayer"));
        let snap = state.snapshot();
        assert_eq!(snap.playable_readiness.fabric_world_loaded.status, ReadinessStatus::Pass);
        assert_eq!(snap.playable_readiness.neoforge_world_loaded.status, ReadinessStatus::Pass);
        assert_eq!(snap.playable_readiness.dual_runtime_connected.status, ReadinessStatus::Pass);
        assert_eq!(snap.playable_readiness.player_sync.status, ReadinessStatus::Pass);
        assert_eq!(snap.playable_readiness.entity_sync.status, ReadinessStatus::Pass);
        assert_eq!(snap.playable_readiness.mechanical_state_sync.status, ReadinessStatus::Pass);
        assert_eq!(snap.playable_readiness.neoforge_gui_mirror.status, ReadinessStatus::Pass);

        // Exiting Fabric resets fabric_world_loaded
        state.on_fabric_exit(1, Instant::now());
        assert_eq!(state.snapshot().playable_readiness.fabric_world_loaded.status, ReadinessStatus::NotTested);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn r1_pid_authority_world_epoch_and_freshness_invalidation() {
        let mut state = FusionResilienceState::new("r1-session", None);
        state.mark_initial_running(1001, 2002);
        state.set_loader_pid_version(SandboxLoader::Fabric, Some(1));
        state.record_player_sync();
        state.record_entity_sync_ack();
        assert_eq!(state.snapshot().playable_readiness.player_sync.status, ReadinessStatus::Pass);
        assert_eq!(state.snapshot().playable_readiness.entity_sync.status, ReadinessStatus::Pass);

        // 1. Fabric PID change invalidates old player_sync evidence -> Stale
        state.databus.fabric_authorized_pid = Some(1002);
        assert_eq!(state.snapshot().playable_readiness.player_sync.status, ReadinessStatus::Stale);

        // 2. Fresh sync under new PID restores Pass, then world_epoch bump invalidates -> Stale
        state.record_player_sync();
        assert_eq!(state.snapshot().playable_readiness.player_sync.status, ReadinessStatus::Pass);
        state.bump_world_epoch();
        assert_eq!(state.snapshot().playable_readiness.player_sync.status, ReadinessStatus::Stale);

        // 3. Authority epoch change invalidates evidence -> Stale
        state.record_player_sync();
        assert_eq!(state.snapshot().playable_readiness.player_sync.status, ReadinessStatus::Pass);
        state.databus.authority_epoch += 1;
        assert_eq!(state.snapshot().playable_readiness.player_sync.status, ReadinessStatus::Stale);

        // 4. Freshness window expiry transitions Pass -> Stale
        state.record_entity_sync_ack();
        assert_eq!(state.snapshot().playable_readiness.entity_sync.status, ReadinessStatus::Pass);
        state.freshness_config.entity_sync_ms = Some(0);
        if let Some(ref mut ts) = state.entity_sync_evidence.last_success_ms {
            *ts = ts.saturating_sub(10);
        }
        assert_eq!(state.snapshot().playable_readiness.entity_sync.status, ReadinessStatus::Stale);
    }

    #[test]
    fn r2_generation_manifest_sha256_and_symlink_target_verification() {
        let dir = std::env::temp_dir().join(format!("fusion_r2_test_{}", std::process::id()));
        let mods_dir = dir.join("mods");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&mods_dir).unwrap();
        let jar_path = mods_dir.join("create-neoforge.jar");
        let empty_zip: &[u8] = b"PK\x05\x06\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0";
        fs::write(&jar_path, empty_zip).unwrap();

        let plan = crate::window_orchestrator::combiner_product::CombinerModDiscoveryPlan::scan_read_only(&mods_dir);

        let prep1 = prepare_isolated_neoforge_env(&dir, &plan).unwrap();
        assert_eq!(prep1.mod_count, 1);
        assert!(prep1.manifest_path.exists());
        assert!(verify_generation_manifest(&prep1.path).is_ok());

        // Concurrent/second rescan produces a distinct generation_id
        let prep2 = prepare_isolated_neoforge_env(&dir, &plan).unwrap();
        assert_ne!(prep1.generation_id, prep2.generation_id);
        assert!(verify_generation_manifest(&prep2.path).is_ok());

        // Mutating or deleting source JAR does NOT affect immutable generation!
        fs::write(&jar_path, b"tampered-jar-bytes").unwrap();
        assert!(verify_generation_manifest(&prep2.path).is_ok());
        fs::remove_file(&jar_path).unwrap();
        assert!(verify_generation_manifest(&prep2.path).is_ok());

        // Crash recovery: incomplete new generation without updating active-generation
        // leaves active generation valid.
        let incomplete_gen = prep2.path.join("generations").join("gen-crashed-incomplete");
        fs::create_dir_all(incomplete_gen.join("mods")).unwrap();
        assert!(verify_generation_manifest(&prep2.path).is_ok());

        // Strict path-traversal guard: reject `../` in active-generation
        let orig_active = fs::read_to_string(prep2.path.join("active-generation")).unwrap();
        fs::write(prep2.path.join("active-generation"), "../escape").unwrap();
        assert!(verify_generation_manifest(&prep2.path).is_err());
        fs::write(prep2.path.join("active-generation"), orig_active).unwrap();
        assert!(verify_generation_manifest(&prep2.path).is_ok());

        // OS flock exclusion: holding lock blocks concurrent prepare_isolated_neoforge_env; dropping releases it.
        // In parallel `cargo test`, a sibling test's fork-before-exec can transiently hold an inherited fd,
        // so retry briefly before acquiring the initial lock.
        let mut initial_lock = None;
        for _ in 0..20 {
            if let Ok(guard) = acquire_cross_process_rescan_lock(&prep2.path) {
                initial_lock = Some(guard);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        {
            let _held = initial_lock.expect("failed to acquire initial rescan flock");
            assert!(acquire_cross_process_rescan_lock(&prep2.path).is_err());
        }
        assert!(acquire_cross_process_rescan_lock(&prep2.path).is_ok());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn r1_rejects_old_session_epoch_replay_and_wrong_loader() {
        let mut state = FusionResilienceState::new("sess-current", None);
        state.mark_initial_running(101, 202);
        assert!(state.record_player_sync_event("sess-old", 1, 1, 101, 1).is_err());
        assert!(state.record_player_sync_event("sess-current", 0, 1, 101, 1).is_err());
        assert!(state.record_player_sync_event("sess-current", 1, 99, 101, 1).is_err());
        assert!(state.record_player_sync_event("sess-current", 1, 1, 999, 1).is_err());
        assert!(state.record_player_sync_event("sess-current", 1, 1, 101, 5).is_ok());
        // Duplicate or regressing sequence rejected
        assert!(state.record_player_sync_event("sess-current", 1, 1, 101, 5).is_err());
        assert!(state.record_player_sync_event("sess-current", 1, 1, 101, 4).is_err());
        // Wrong loader on evidence rejected
        state.player_sync_evidence.loader = Some("neoforge".to_string());
        assert_eq!(state.snapshot().playable_readiness.player_sync.status, ReadinessStatus::Stale);
    }

    #[test]
    fn r3_agent_hello_and_dual_loader_consistency_verification() {
        let mut state = FusionResilienceState::new("r3-session", None);
        state.mark_initial_running(101, 202);
        state.set_active_neoforge_generation("gen-1".to_string(), "sha-manifest-1".to_string());
        state.set_expected_neoforge_generation("gen-1".to_string(), "sha-manifest-1".to_string());
        assert_eq!(state.active_neoforge_generation.as_deref(), Some("gen-1"));
        assert_eq!(state.neoforge_generation_status(), GenerationSyncStatus::Unknown);
        assert_eq!(state.neoforge_restart_required(), None);

        let fabric_hello = AgentHelloIdentity {
            loader: "fabric".to_string(),
            pid: 101,
            pid_version: Some(1),
            agent_version: "1.2.0".to_string(),
            build_id: "jvm-combiner-agent-v2".to_string(),
            agent_sha256: "abc123".to_string(),
            protocol_version: 2,
            session_id: "r3-session".to_string(),
            authority_epoch: 1,
            generation_id: None,
            manifest_sha256: None,
        };
        let neoforge_hello = AgentHelloIdentity {
            loader: "neoforge".to_string(),
            pid: 202,
            pid_version: Some(1),
            agent_version: "1.2.0".to_string(),
            build_id: "jvm-combiner-agent-v2".to_string(),
            agent_sha256: "abc123".to_string(),
            protocol_version: 2,
            session_id: "r3-session".to_string(),
            authority_epoch: 1,
            generation_id: Some("gen-1".to_string()),
            manifest_sha256: Some("sha-manifest-1".to_string()),
        };

        // Strict identity rejections: empty session, epoch 0, missing pid_version, bad protocol, missing manifest_sha256
        let mut bad = fabric_hello.clone();
        bad.session_id = String::new();
        assert!(state.register_agent_hello(bad, Some("abc123")).is_err());

        let mut bad = fabric_hello.clone();
        bad.authority_epoch = 0;
        assert!(state.register_agent_hello(bad, Some("abc123")).is_err());

        let mut bad = fabric_hello.clone();
        bad.pid_version = None;
        assert!(state.register_agent_hello(bad, Some("abc123")).is_err());

        let mut bad = fabric_hello.clone();
        bad.protocol_version = 1;
        assert!(state.register_agent_hello(bad, Some("abc123")).is_err());

        let mut bad_nf = neoforge_hello.clone();
        bad_nf.manifest_sha256 = None;
        assert!(state.register_agent_hello(bad_nf, Some("abc123")).is_err());
        assert!(state.runtime_neoforge_identity.is_none());

        let mut bad_nf = neoforge_hello.clone();
        bad_nf.generation_id = Some("gen-wrong".to_string());
        assert!(state.register_agent_hello(bad_nf, Some("abc123")).is_err());
        assert!(state.runtime_neoforge_identity.is_none());

        assert!(state.register_agent_hello(fabric_hello.clone(), Some("wrong")).is_err());
        assert!(state.register_agent_hello(fabric_hello, Some("abc123")).is_ok());
        assert!(state.register_agent_hello(neoforge_hello, Some("abc123")).is_ok());
        assert!(state.verify_dual_agent_consistency().is_ok());
        assert_eq!(state.neoforge_generation_status(), GenerationSyncStatus::Matched);
        assert_eq!(state.neoforge_restart_required(), Some(false));
        let rt = state.runtime_neoforge_identity.as_ref().unwrap();
        assert_eq!(rt.pid, 202);
        assert_eq!(rt.pid_version, 1);
        assert_eq!(rt.generation_id, "gen-1");
        assert_eq!(rt.manifest_sha256, "sha-manifest-1");

        // Staged rescan updates disk generation -> RestartRequired
        state.set_active_neoforge_generation("gen-2".to_string(), "sha-manifest-2".to_string());
        assert_eq!(state.neoforge_generation_status(), GenerationSyncStatus::RestartRequired);
        assert_eq!(state.neoforge_restart_required(), Some(true));

        // Mismatched NeoForge agent sha256 fails consistency check
        state.neoforge_agent_hello.as_mut().unwrap().agent_sha256 = "def456".to_string();
        assert!(state.verify_dual_agent_consistency().is_err());

        // NeoForge exit clears runtime generation back to Unknown
        state.on_neoforge_exit(0, Instant::now());
        assert_eq!(state.neoforge_generation_status(), GenerationSyncStatus::Unknown);
        assert!(state.neoforge_agent_hello.is_none());
    }
}
