use crate::window_orchestrator::events::OrchestratorEvent;
use crate::window_orchestrator::lifecycle::ManagedWindowState;
use crate::window_orchestrator::recovery::OrchestratorRecoverySummary;
use crate::window_orchestrator::topology::OrchestratorTopologyState;
use crate::window_orchestrator::transaction::OrchestratorTransactionSummary;

#[derive(Debug, Clone, PartialEq)]
pub struct OrchestratorReadOnlySnapshot {
    pub session_id: String,
    pub state_version: u64,
    pub topology_epoch: u64,
    pub seq: u64,
    pub oldest_available_seq: u64,
    pub timestamp_ms: u64,
    pub stale: bool,
    pub history_incomplete: bool,
    pub session_reset_detected: bool,
    pub windows: Vec<ManagedWindowState>,
    pub topology: OrchestratorTopologyState,
    pub transaction: OrchestratorTransactionSummary,
    pub recovery: OrchestratorRecoverySummary,
    pub recent_events: Vec<OrchestratorEvent>,
    pub dropped_events: u64,
}

impl OrchestratorReadOnlySnapshot {
    pub fn to_json_value(&self) -> serde_json::Value {
        serde_json::json!({
            "session_id": self.session_id,
            "state_version": self.state_version,
            "topology_epoch": self.topology_epoch,
            "seq": self.seq,
            "oldest_available_seq": self.oldest_available_seq,
            "timestamp_ms": self.timestamp_ms,
            "stale": self.stale,
            "history_incomplete": self.history_incomplete,
            "session_reset_detected": self.session_reset_detected,
            "mutation_gate_enabled": self.transaction.mutation_gate_enabled,
            "transaction_ready": self.transaction.transaction_ready,
            "ax_executor_enabled": self.transaction.ax_executor_enabled,
            "window_count": self.windows.len(),
            "windows": self.windows.iter().map(|w| serde_json::json!({
                "loader": w.loader.as_str(),
                "window_id": w.window_id,
                "pid": w.pid,
                "title": w.title,
                "identity_verified": w.identity_verified,
                "bounds": {
                    "x": w.bounds.x,
                    "y": w.bounds.y,
                    "width": w.bounds.width,
                    "height": w.bounds.height,
                }
            })).collect::<Vec<_>>(),
            "topology_valid": self.topology.valid,
            "display_count": self.topology.displays.len(),
            "recovery": {
                "overlay_status": self.recovery.overlay_status,
                "consistency": self.recovery.consistency,
                "requires_repreflight": self.recovery.requires_repreflight,
            },
            "recent_event_count": self.recent_events.len(),
            "recent_events": self.recent_events.iter().map(|e| serde_json::json!({
                "seq": e.seq,
                "state_version": e.state_version,
                "timestamp_ms": e.timestamp_ms,
                "detail": e.detail,
            })).collect::<Vec<_>>(),
            "dropped_events": self.dropped_events,
        })
    }
}
