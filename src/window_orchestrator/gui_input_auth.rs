use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use super::combiner_product::SandboxLoader;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuiTargetWindow {
    pub window_id: u32,
    pub pid: u32,
    pub pid_epoch: u64,
    pub audit_token_present: bool,
    pub session_id: String,
    pub loader: SandboxLoader,
    pub window_role: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuiInputRequest {
    pub request_id: String,
    pub source: String,
    pub target_window_id: u32,
    pub expected_pid: u32,
    pub expected_pid_epoch: u64,
    pub session_id: String,
    pub action_kind: String,
    pub issued_at_ms: u64,
    pub ttl_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum GuiInputDecision {
    SimulatedAuthorized,
    RejectedGateDisabled,
    RejectedInvalidIdentity,
    RejectedSessionOrEpochMismatch,
    RejectedWindowReplacedOrMissing,
    RejectedDuplicateReplay,
    RejectedExpired,
    RejectedUnauthorizedRoleOrLoader,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuiInputAuditEntry {
    pub request_id: String,
    pub source: String,
    pub target_window_id: u32,
    pub decision: GuiInputDecision,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GuiInputGate {
    pub real_gui_input_injection_enabled: bool,
    pub seen_request_ids: BTreeSet<String>,
    pub audit_log: Vec<GuiInputAuditEntry>,
}

impl Default for GuiInputGate {
    fn default() -> Self {
        Self {
            real_gui_input_injection_enabled: false,
            seen_request_ids: BTreeSet::new(),
            audit_log: Vec::new(),
        }
    }
}

impl GuiInputGate {
    pub fn evaluate_simulated(
        &mut self,
        req: &GuiInputRequest,
        target: Option<&GuiTargetWindow>,
        now_ms: u64,
    ) -> GuiInputDecision {
        let decision = if !self.seen_request_ids.insert(req.request_id.clone()) {
            GuiInputDecision::RejectedDuplicateReplay
        } else if req.issued_at_ms.saturating_add(req.ttl_ms) < now_ms {
            GuiInputDecision::RejectedExpired
        } else if let Some(win) = target {
            if win.pid == 0 || !win.audit_token_present {
                GuiInputDecision::RejectedInvalidIdentity
            } else if win.window_id != req.target_window_id {
                GuiInputDecision::RejectedWindowReplacedOrMissing
            } else if win.pid != req.expected_pid
                || win.pid_epoch != req.expected_pid_epoch
                || win.session_id != req.session_id
            {
                GuiInputDecision::RejectedSessionOrEpochMismatch
            } else if win.loader == SandboxLoader::Forge || win.window_role != "mechanical_gui" {
                GuiInputDecision::RejectedUnauthorizedRoleOrLoader
            } else if self.real_gui_input_injection_enabled {
                GuiInputDecision::RejectedGateDisabled
            } else {
                GuiInputDecision::SimulatedAuthorized
            }
        } else {
            GuiInputDecision::RejectedWindowReplacedOrMissing
        };

        self.audit_log.push(GuiInputAuditEntry {
            request_id: req.request_id.clone(),
            source: req.source.clone(),
            target_window_id: req.target_window_id,
            decision,
        });
        decision
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_target() -> GuiTargetWindow {
        GuiTargetWindow {
            window_id: 202,
            pid: 1002,
            pid_epoch: 1,
            audit_token_present: true,
            session_id: "sess-s4".to_string(),
            loader: SandboxLoader::NeoForge,
            window_role: "mechanical_gui".to_string(),
        }
    }

    fn sample_req(id: &str) -> GuiInputRequest {
        GuiInputRequest {
            request_id: id.to_string(),
            source: "overlay_ipc".to_string(),
            target_window_id: 202,
            expected_pid: 1002,
            expected_pid_epoch: 1,
            session_id: "sess-s4".to_string(),
            action_kind: "click_press".to_string(),
            issued_at_ms: 1000,
            ttl_ms: 500,
        }
    }

    #[test]
    fn gate_enforces_identity_replay_expiry_and_default_closed() {
        let mut gate = GuiInputGate::default();
        assert!(!gate.real_gui_input_injection_enabled);
        let target = sample_target();

        // Valid simulated authorization
        assert_eq!(
            gate.evaluate_simulated(&sample_req("r1"), Some(&target), 1200),
            GuiInputDecision::SimulatedAuthorized
        );
        // Replay rejected
        assert_eq!(
            gate.evaluate_simulated(&sample_req("r1"), Some(&target), 1250),
            GuiInputDecision::RejectedDuplicateReplay
        );
        // Expired rejected
        assert_eq!(
            gate.evaluate_simulated(&sample_req("r2"), Some(&target), 2000),
            GuiInputDecision::RejectedExpired
        );
        // Missing / replaced window rejected
        assert_eq!(
            gate.evaluate_simulated(&sample_req("r3"), None, 1200),
            GuiInputDecision::RejectedWindowReplacedOrMissing
        );
        // Forge rejected
        let mut forge_target = sample_target();
        forge_target.loader = SandboxLoader::Forge;
        assert_eq!(
            gate.evaluate_simulated(&sample_req("r4"), Some(&forge_target), 1200),
            GuiInputDecision::RejectedUnauthorizedRoleOrLoader
        );
        assert_eq!(gate.audit_log.len(), 5);
    }
}
