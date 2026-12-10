use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthoritativeMechanicalState {
    pub structure_id: String,
    pub structure_version: u64,
    pub assembly_nonce: u64,
    pub authority_epoch: u64,
    pub rpm: i32,
    pub stress_su: u32,
    pub capacity_su: u32,
    pub overstressed: bool,
    pub recipe_progress_pct: u8,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MechanicalOpRequest {
    pub request_id: String,
    pub structure_id: String,
    pub expected_version: u64,
    pub expected_nonce: u64,
    pub op_kind: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MechanicalOpOutcome {
    Confirmed,
    DuplicateIdempotent,
    RejectedStaleVersionOrNonce,
    RejectedOverstressed,
    RejectedUnknownStructure,
}

#[derive(Debug, Default)]
pub struct FabricMechanicalPublisher {
    pub authority_epoch: u64,
    pub structures: BTreeMap<String, AuthoritativeMechanicalState>,
    pub processed_requests: BTreeMap<String, MechanicalOpOutcome>,
}

impl FabricMechanicalPublisher {
    pub fn new(authority_epoch: u64) -> Self {
        Self {
            authority_epoch,
            structures: BTreeMap::new(),
            processed_requests: BTreeMap::new(),
        }
    }

    pub fn publish_state(
        &mut self,
        structure_id: impl Into<String>,
        structure_version: u64,
        assembly_nonce: u64,
        rpm: i32,
        stress_su: u32,
        capacity_su: u32,
        recipe_progress_pct: u8,
    ) -> AuthoritativeMechanicalState {
        let id = structure_id.into();
        let state = AuthoritativeMechanicalState {
            structure_id: id.clone(),
            structure_version,
            assembly_nonce,
            authority_epoch: self.authority_epoch,
            rpm,
            stress_su,
            capacity_su,
            overstressed: stress_su > capacity_su,
            recipe_progress_pct: recipe_progress_pct.min(100),
        };
        self.structures.insert(id, state.clone());
        state
    }

    pub fn settle_request(&mut self, req: &MechanicalOpRequest) -> MechanicalOpOutcome {
        if self.processed_requests.contains_key(&req.request_id) {
            return MechanicalOpOutcome::DuplicateIdempotent;
        }
        let outcome = match self.structures.get_mut(&req.structure_id) {
            None => MechanicalOpOutcome::RejectedUnknownStructure,
            Some(st) => {
                if st.structure_version != req.expected_version
                    || st.assembly_nonce != req.expected_nonce
                {
                    MechanicalOpOutcome::RejectedStaleVersionOrNonce
                } else if st.overstressed {
                    MechanicalOpOutcome::RejectedOverstressed
                } else {
                    st.structure_version += 1;
                    st.recipe_progress_pct = (st.recipe_progress_pct + 25).min(100);
                    MechanicalOpOutcome::Confirmed
                }
            }
        };
        self.processed_requests.insert(req.request_id.clone(), outcome);
        outcome
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NeoForgeMechanicalGuiView {
    pub structure_id: String,
    pub rpm_label: String,
    pub su_label: String,
    pub progress_pct: u8,
    pub overstressed_warning: bool,
    pub can_request_operation: bool,
}

#[derive(Debug, Default)]
pub struct NeoForgeMechanicalMirror {
    pub current_epoch: u64,
    pub mirrored: BTreeMap<String, AuthoritativeMechanicalState>,
}

impl NeoForgeMechanicalMirror {
    pub fn apply_state(&mut self, state: AuthoritativeMechanicalState) -> bool {
        if state.authority_epoch < self.current_epoch {
            return false;
        }
        self.current_epoch = state.authority_epoch;
        if let Some(existing) = self.mirrored.get(&state.structure_id) {
            if state.structure_version < existing.structure_version
                && state.authority_epoch == existing.authority_epoch
            {
                return false;
            }
        }
        self.mirrored.insert(state.structure_id.clone(), state);
        true
    }

    pub fn gui_view(&self, structure_id: &str) -> Option<NeoForgeMechanicalGuiView> {
        self.mirrored.get(structure_id).map(|st| NeoForgeMechanicalGuiView {
            structure_id: st.structure_id.clone(),
            rpm_label: format!("{} RPM", st.rpm),
            su_label: format!("{}/{} SU", st.stress_su, st.capacity_su),
            progress_pct: st.recipe_progress_pct,
            overstressed_warning: st.overstressed,
            can_request_operation: !st.overstressed && st.rpm != 0,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BusLoaderIdentity {
    Fabric,
    NeoForge,
    Forge,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MechanicalMessageKind {
    MechanicalState,
    MechanicalSnapshotRequest,
    MechanicalSnapshot,
    MechanicalOperationRequest,
    MechanicalOperationResult,
    MechanicalResultQuery,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MechanicalBusEnvelope {
    pub protocol_version: u32,
    pub session_generation: u64,
    pub authority_epoch: u64,
    pub sequence: u64,
    pub request_id: String,
    pub structure_id: String,
    pub structure_version: u64,
    pub assembly_nonce: u64,
    pub kind: MechanicalMessageKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BusRouteDecision {
    Accepted,
    RejectedUnauthorizedSender,
    RejectedStaleEpoch,
    RejectedReplaySequence,
    RejectedStaleGeneration,
}

#[derive(Debug, Default)]
pub struct MechanicalCrossJvmBus {
    pub current_epoch: u64,
    pub current_generation: u64,
    pub last_seq_by_sender: BTreeMap<String, u64>,
}

impl MechanicalCrossJvmBus {
    pub fn new(epoch: u64, generation: u64) -> Self {
        Self {
            current_epoch: epoch,
            current_generation: generation,
            last_seq_by_sender: BTreeMap::new(),
        }
    }

    /// Sender identity is taken strictly from the authenticated connection context, never payload.
    pub fn route(
        &mut self,
        authenticated_sender: BusLoaderIdentity,
        env: &MechanicalBusEnvelope,
    ) -> BusRouteDecision {
        let allowed = match env.kind {
            MechanicalMessageKind::MechanicalState
            | MechanicalMessageKind::MechanicalSnapshot
            | MechanicalMessageKind::MechanicalOperationResult => {
                authenticated_sender == BusLoaderIdentity::Fabric
            }
            MechanicalMessageKind::MechanicalOperationRequest
            | MechanicalMessageKind::MechanicalSnapshotRequest
            | MechanicalMessageKind::MechanicalResultQuery => {
                authenticated_sender == BusLoaderIdentity::NeoForge
            }
        };
        if !allowed {
            return BusRouteDecision::RejectedUnauthorizedSender;
        }
        if env.session_generation != self.current_generation {
            return BusRouteDecision::RejectedStaleGeneration;
        }
        if env.authority_epoch != self.current_epoch {
            return BusRouteDecision::RejectedStaleEpoch;
        }
        let sender_key = format!("{authenticated_sender:?}");
        let prev_seq = self.last_seq_by_sender.get(&sender_key).copied().unwrap_or(0);
        if env.sequence <= prev_seq {
            return BusRouteDecision::RejectedReplaySequence;
        }
        self.last_seq_by_sender.insert(sender_key, env.sequence);
        BusRouteDecision::Accepted
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn core_mechanical_publish_mirror_request_confirm_and_gui_view() {
        let mut fabric = FabricMechanicalPublisher::new(2);
        let mut neoforge = NeoForgeMechanicalMirror::default();

        // 1. Fabric publishes authoritative state
        let s1 = fabric.publish_state("press-1", 1, 50, 16, 256, 512, 25);
        assert!(neoforge.apply_state(s1));

        // Stale epoch rejected by NeoForge
        let mut stale = fabric.publish_state("press-1", 1, 50, 16, 256, 512, 25);
        stale.authority_epoch = 1;
        assert!(!neoforge.apply_state(stale));

        // 2. NeoForge GUI view reflects mirrored state
        let gui = neoforge.gui_view("press-1").unwrap();
        assert_eq!(gui.rpm_label, "16 RPM");
        assert_eq!(gui.su_label, "256/512 SU");
        assert_eq!(gui.progress_pct, 25);
        assert!(!gui.overstressed_warning);
        assert!(gui.can_request_operation);

        // 3. NeoForge -> Fabric request-confirm loop
        let req = MechanicalOpRequest {
            request_id: "op-1".to_string(),
            structure_id: "press-1".to_string(),
            expected_version: 1,
            expected_nonce: 50,
            op_kind: "trigger_press".to_string(),
        };
        assert_eq!(fabric.settle_request(&req), MechanicalOpOutcome::Confirmed);
        assert_eq!(
            fabric.settle_request(&req),
            MechanicalOpOutcome::DuplicateIdempotent
        );

        // 4. Updated Fabric state syncs to NeoForge GUI
        let updated = fabric.structures.get("press-1").unwrap().clone();
        assert!(neoforge.apply_state(updated));
        let gui_after = neoforge.gui_view("press-1").unwrap();
        assert_eq!(gui_after.progress_pct, 50);
    }

    #[test]
    fn cross_jvm_bus_enforces_sender_auth_epoch_generation_and_replay() {
        let mut bus = MechanicalCrossJvmBus::new(2, 10);
        let env = MechanicalBusEnvelope {
            protocol_version: 1,
            session_generation: 10,
            authority_epoch: 2,
            sequence: 1,
            request_id: "req-m1".to_string(),
            structure_id: "press-1".to_string(),
            structure_version: 1,
            assembly_nonce: 50,
            kind: MechanicalMessageKind::MechanicalState,
        };

        assert_eq!(bus.route(BusLoaderIdentity::Forge, &env), BusRouteDecision::RejectedUnauthorizedSender);
        assert_eq!(bus.route(BusLoaderIdentity::NeoForge, &env), BusRouteDecision::RejectedUnauthorizedSender);
        assert_eq!(bus.route(BusLoaderIdentity::Fabric, &env), BusRouteDecision::Accepted);
        assert_eq!(bus.route(BusLoaderIdentity::Fabric, &env), BusRouteDecision::RejectedReplaySequence);

        let mut op_env = env.clone();
        op_env.kind = MechanicalMessageKind::MechanicalOperationRequest;
        op_env.sequence = 1;
        assert_eq!(bus.route(BusLoaderIdentity::NeoForge, &op_env), BusRouteDecision::Accepted);

        op_env.sequence = 2;
        op_env.authority_epoch = 1;
        assert_eq!(bus.route(BusLoaderIdentity::NeoForge, &op_env), BusRouteDecision::RejectedStaleEpoch);
    }
}
