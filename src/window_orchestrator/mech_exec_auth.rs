use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::combiner_product::SandboxLoader;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MechExecTarget {
    pub session_id: String,
    pub world_epoch: u64,
    pub authority_epoch: u64,
    pub structure_version: u64,
    pub assembly_nonce: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MechExecRequest {
    pub tx_id: String,
    pub client_id: String,
    pub client_seq: u64,
    pub requester: SandboxLoader,
    pub approver: SandboxLoader,
    pub hmac_valid: bool,
    pub world_epoch: u64,
    pub authority_epoch: u64,
    pub structure_version: u64,
    pub assembly_nonce: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MechExecDecision {
    SimulatedCommitted,
    IndeterminateQueryRequired,
    RejectedForgeIsolated,
    RejectedNonFabricApprover,
    RejectedInvalidHmac,
    RejectedStaleEpochOrVersion,
    RejectedDuplicateOrStaleSeq,
    RejectedTxIdConflict,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MechExecAuditEntry {
    pub tx_id: String,
    pub requester: SandboxLoader,
    pub approver: SandboxLoader,
    pub decision: MechExecDecision,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MechExecGate {
    pub real_cross_process_mech_exec_enabled: bool,
    pub client_watermarks: BTreeMap<String, u64>,
    pub tx_records: BTreeMap<(String, u64), String>,
    pub audit_log: Vec<MechExecAuditEntry>,
}

impl Default for MechExecGate {
    fn default() -> Self {
        Self {
            real_cross_process_mech_exec_enabled: false,
            client_watermarks: BTreeMap::new(),
            tx_records: BTreeMap::new(),
            audit_log: Vec::new(),
        }
    }
}

impl MechExecGate {
    pub fn evaluate_simulated(
        &mut self,
        req: &MechExecRequest,
        target: &MechExecTarget,
        simulate_prepare_crash: bool,
    ) -> MechExecDecision {
        let decision = if req.requester == SandboxLoader::Forge {
            MechExecDecision::RejectedForgeIsolated
        } else if req.approver != SandboxLoader::Fabric {
            MechExecDecision::RejectedNonFabricApprover
        } else if !req.hmac_valid {
            MechExecDecision::RejectedInvalidHmac
        } else if req.world_epoch != target.world_epoch
            || req.authority_epoch != target.authority_epoch
            || req.structure_version != target.structure_version
            || req.assembly_nonce != target.assembly_nonce
        {
            MechExecDecision::RejectedStaleEpochOrVersion
        } else if let Some(prev_tx) = self.tx_records.get(&(req.client_id.clone(), req.client_seq)) {
            if prev_tx != &req.tx_id {
                MechExecDecision::RejectedTxIdConflict
            } else {
                MechExecDecision::RejectedDuplicateOrStaleSeq
            }
        } else {
            let wm = self.client_watermarks.get(&req.client_id).copied().unwrap_or(0);
            if req.client_seq <= wm {
                MechExecDecision::RejectedDuplicateOrStaleSeq
            } else {
                self.client_watermarks.insert(req.client_id.clone(), req.client_seq);
                self.tx_records.insert((req.client_id.clone(), req.client_seq), req.tx_id.clone());
                if simulate_prepare_crash {
                    MechExecDecision::IndeterminateQueryRequired
                } else {
                    MechExecDecision::SimulatedCommitted
                }
            }
        };

        self.audit_log.push(MechExecAuditEntry {
            tx_id: req.tx_id.clone(),
            requester: req.requester,
            approver: req.approver,
            decision,
        });
        decision
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_target() -> MechExecTarget {
        MechExecTarget {
            session_id: "sess-s5".to_string(),
            world_epoch: 3,
            authority_epoch: 2,
            structure_version: 5,
            assembly_nonce: 99,
        }
    }

    fn sample_req(tx_id: &str, seq: u64) -> MechExecRequest {
        MechExecRequest {
            tx_id: tx_id.to_string(),
            client_id: "neoforge-1".to_string(),
            client_seq: seq,
            requester: SandboxLoader::NeoForge,
            approver: SandboxLoader::Fabric,
            hmac_valid: true,
            world_epoch: 3,
            authority_epoch: 2,
            structure_version: 5,
            assembly_nonce: 99,
        }
    }

    #[test]
    fn mech_exec_gate_enforces_authority_replay_conflict_and_indeterminate() {
        let mut gate = MechExecGate::default();
        assert!(!gate.real_cross_process_mech_exec_enabled);
        let target = sample_target();

        // Valid simulated commit
        assert_eq!(
            gate.evaluate_simulated(&sample_req("tx-1", 1), &target, false),
            MechExecDecision::SimulatedCommitted
        );
        // Duplicate seq + same tx_id -> RejectedDuplicateOrStaleSeq
        assert_eq!(
            gate.evaluate_simulated(&sample_req("tx-1", 1), &target, false),
            MechExecDecision::RejectedDuplicateOrStaleSeq
        );
        // Duplicate seq + different tx_id -> RejectedTxIdConflict
        assert_eq!(
            gate.evaluate_simulated(&sample_req("tx-conflict", 1), &target, false),
            MechExecDecision::RejectedTxIdConflict
        );
        // Forge requester rejected
        let mut forge_req = sample_req("tx-2", 2);
        forge_req.requester = SandboxLoader::Forge;
        assert_eq!(
            gate.evaluate_simulated(&forge_req, &target, false),
            MechExecDecision::RejectedForgeIsolated
        );
        // Prepare crash -> IndeterminateQueryRequired
        assert_eq!(
            gate.evaluate_simulated(&sample_req("tx-3", 3), &target, true),
            MechExecDecision::IndeterminateQueryRequired
        );
        assert_eq!(gate.audit_log.len(), 5);
    }
}
