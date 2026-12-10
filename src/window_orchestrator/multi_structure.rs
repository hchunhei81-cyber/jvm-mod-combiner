use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use super::core_mechanical_loop::{
    AuthoritativeMechanicalState, BusLoaderIdentity, MechanicalOpOutcome, MechanicalOpRequest,
    NeoForgeMechanicalGuiView,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StructureIdentity {
    pub structure_id: String,
    pub structure_version: u64,
    pub assembly_nonce: u64,
    pub authority_epoch: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StructureSyncMetadata {
    pub sequence: u64,
    pub last_updated_ms: u64,
    pub topology_version: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TransitionKind {
    Merge,
    Split,
    Move,
    Rebuild,
    Disassemble,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StructureLineage {
    pub source_structure_ids: Vec<String>,
    pub resulting_structure_ids: Vec<String>,
    pub transition_kind: TransitionKind,
    pub transition_sequence: u64,
}

#[derive(Debug, Default)]
pub struct MultiStructureRegistry {
    pub authority_epoch: u64,
    pub transition_seq: u64,
    pub active: BTreeMap<String, (AuthoritativeMechanicalState, StructureSyncMetadata)>,
    pub invalidated: BTreeSet<String>,
    pub lineage: Vec<StructureLineage>,
    pub processed_requests: BTreeMap<String, MechanicalOpOutcome>,
}

impl MultiStructureRegistry {
    pub fn new(authority_epoch: u64) -> Self {
        Self {
            authority_epoch,
            ..Default::default()
        }
    }

    pub fn register_or_update(
        &mut self,
        state: AuthoritativeMechanicalState,
        seq: u64,
        now_ms: u64,
    ) -> bool {
        if state.authority_epoch < self.authority_epoch {
            return false;
        }
        if self.invalidated.contains(&state.structure_id) {
            return false;
        }
        let topo = self
            .active
            .get(&state.structure_id)
            .map(|(_, m)| m.topology_version)
            .unwrap_or(1);
        self.active.insert(
            state.structure_id.clone(),
            (
                state,
                StructureSyncMetadata {
                    sequence: seq,
                    last_updated_ms: now_ms,
                    topology_version: topo,
                },
            ),
        );
        true
    }

    pub fn move_structure(&mut self, structure_id: &str, now_ms: u64) -> bool {
        if let Some((_, meta)) = self.active.get_mut(structure_id) {
            meta.topology_version += 1;
            meta.last_updated_ms = now_ms;
            self.transition_seq += 1;
            self.lineage.push(StructureLineage {
                source_structure_ids: vec![structure_id.to_string()],
                resulting_structure_ids: vec![structure_id.to_string()],
                transition_kind: TransitionKind::Move,
                transition_sequence: self.transition_seq,
            });
            true
        } else {
            false
        }
    }

    pub fn merge_structures(
        &mut self,
        sources: Vec<String>,
        new_id: String,
        new_nonce: u64,
        now_ms: u64,
    ) -> bool {
        let unique: BTreeSet<&String> = sources.iter().collect();
        if sources.is_empty()
            || unique.len() != sources.len()
            || self.invalidated.contains(&new_id)
            || sources.iter().any(|id| !self.active.contains_key(id))
        {
            return false;
        }
        let mut total_stress = 0u32;
        let mut total_cap = 0u32;
        let mut rpm = 0i32;
        for id in &sources {
            if let Some((st, _)) = self.active.remove(id) {
                total_stress = total_stress.saturating_add(st.stress_su);
                total_cap = total_cap.saturating_add(st.capacity_su);
                rpm = st.rpm;
                self.invalidated.insert(id.clone());
            }
        }
        self.transition_seq += 1;
        self.lineage.push(StructureLineage {
            source_structure_ids: sources,
            resulting_structure_ids: vec![new_id.clone()],
            transition_kind: TransitionKind::Merge,
            transition_sequence: self.transition_seq,
        });
        let merged = AuthoritativeMechanicalState {
            structure_id: new_id,
            structure_version: 1,
            assembly_nonce: new_nonce,
            authority_epoch: self.authority_epoch,
            rpm,
            stress_su: total_stress,
            capacity_su: total_cap,
            overstressed: total_stress > total_cap,
            recipe_progress_pct: 0,
        };
        self.register_or_update(merged, self.transition_seq, now_ms)
    }

    pub fn disassemble(&mut self, structure_id: &str) -> bool {
        if self.active.remove(structure_id).is_some() {
            self.invalidated.insert(structure_id.to_string());
            self.transition_seq += 1;
            self.lineage.push(StructureLineage {
                source_structure_ids: vec![structure_id.to_string()],
                resulting_structure_ids: vec![],
                transition_kind: TransitionKind::Disassemble,
                transition_sequence: self.transition_seq,
            });
            true
        } else {
            false
        }
    }

    pub fn route_intent(
        &mut self,
        sender: BusLoaderIdentity,
        req: &MechanicalOpRequest,
    ) -> MechanicalOpOutcome {
        if sender == BusLoaderIdentity::Forge {
            return MechanicalOpOutcome::RejectedUnknownStructure;
        }
        if self.processed_requests.contains_key(&req.request_id) {
            return MechanicalOpOutcome::DuplicateIdempotent;
        }
        let outcome = match self.active.get_mut(&req.structure_id) {
            None => MechanicalOpOutcome::RejectedUnknownStructure,
            Some((st, _)) => {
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

#[derive(Debug, Default)]
pub struct MultiStructureGuiRegistry {
    pub selected_structure_id: Option<String>,
    pub views: BTreeMap<String, NeoForgeMechanicalGuiView>,
}

impl MultiStructureGuiRegistry {
    pub fn sync_from_registry(&mut self, reg: &MultiStructureRegistry) {
        self.views.clear();
        for (id, (st, _)) in &reg.active {
            self.views.insert(
                id.clone(),
                NeoForgeMechanicalGuiView {
                    structure_id: st.structure_id.clone(),
                    rpm_label: format!("{} RPM", st.rpm),
                    su_label: format!("{}/{} SU", st.stress_su, st.capacity_su),
                    progress_pct: st.recipe_progress_pct,
                    overstressed_warning: st.overstressed,
                    can_request_operation: !st.overstressed && st.rpm != 0,
                },
            );
        }
        if let Some(sel) = &self.selected_structure_id {
            if !self.views.contains_key(sel) {
                self.selected_structure_id = None;
            }
        }
    }

    pub fn select(&mut self, structure_id: &str) -> Option<&NeoForgeMechanicalGuiView> {
        if self.views.contains_key(structure_id) {
            self.selected_structure_id = Some(structure_id.to_string());
            self.views.get(structure_id)
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StructureDelta {
    pub structure_id: String,
    pub authority_epoch: u64,
    pub sequence: u64,
    pub rpm: Option<i32>,
    pub stress_su: Option<u32>,
    pub capacity_su: Option<u32>,
    pub recipe_progress_pct: Option<u8>,
}

impl StructureDelta {
    pub fn diff(
        prev: &AuthoritativeMechanicalState,
        curr: &AuthoritativeMechanicalState,
        sequence: u64,
    ) -> Self {
        Self {
            structure_id: curr.structure_id.clone(),
            authority_epoch: curr.authority_epoch,
            sequence,
            rpm: (prev.rpm != curr.rpm).then_some(curr.rpm),
            stress_su: (prev.stress_su != curr.stress_su).then_some(curr.stress_su),
            capacity_su: (prev.capacity_su != curr.capacity_su).then_some(curr.capacity_su),
            recipe_progress_pct: (prev.recipe_progress_pct != curr.recipe_progress_pct)
                .then_some(curr.recipe_progress_pct),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DeltaApplyOutcome {
    Applied,
    NeedsSnapshot,
    RejectedStaleEpochOrSeq,
}

#[derive(Debug, Default)]
pub struct DeltaSyncReceiver {
    pub current_epoch: u64,
    pub last_seq: BTreeMap<String, u64>,
    pub states: BTreeMap<String, AuthoritativeMechanicalState>,
    pub subscriptions: BTreeSet<String>,
}

impl DeltaSyncReceiver {
    pub fn subscribe(&mut self, structure_id: &str) {
        self.subscriptions.clear();
        self.subscriptions.insert(structure_id.to_string());
    }

    pub fn apply_snapshot(&mut self, state: AuthoritativeMechanicalState, seq: u64) {
        if !self.subscriptions.is_empty() && !self.subscriptions.contains(&state.structure_id) {
            return;
        }
        self.current_epoch = self.current_epoch.max(state.authority_epoch);
        self.last_seq.insert(state.structure_id.clone(), seq);
        self.states.insert(state.structure_id.clone(), state);
    }

    pub fn apply_delta(&mut self, delta: &StructureDelta) -> DeltaApplyOutcome {
        if !self.subscriptions.is_empty() && !self.subscriptions.contains(&delta.structure_id) {
            return DeltaApplyOutcome::RejectedStaleEpochOrSeq;
        }
        if delta.authority_epoch < self.current_epoch {
            return DeltaApplyOutcome::RejectedStaleEpochOrSeq;
        }
        let prev_seq = self.last_seq.get(&delta.structure_id).copied().unwrap_or(0);
        if delta.sequence <= prev_seq {
            return DeltaApplyOutcome::RejectedStaleEpochOrSeq;
        }
        if delta.sequence != prev_seq + 1 {
            return DeltaApplyOutcome::NeedsSnapshot;
        }
        if let Some(st) = self.states.get_mut(&delta.structure_id) {
            if let Some(rpm) = delta.rpm {
                st.rpm = rpm;
            }
            if let Some(stress) = delta.stress_su {
                st.stress_su = stress;
            }
            if let Some(cap) = delta.capacity_su {
                st.capacity_su = cap;
            }
            if let Some(pct) = delta.recipe_progress_pct {
                st.recipe_progress_pct = pct;
            }
            st.overstressed = st.stress_su > st.capacity_su;
            self.last_seq.insert(delta.structure_id.clone(), delta.sequence);
            DeltaApplyOutcome::Applied
        } else {
            DeltaApplyOutcome::NeedsSnapshot
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_state(id: &str, ver: u64, nonce: u64, epoch: u64, rpm: i32) -> AuthoritativeMechanicalState {
        AuthoritativeMechanicalState {
            structure_id: id.to_string(),
            structure_version: ver,
            assembly_nonce: nonce,
            authority_epoch: epoch,
            rpm,
            stress_su: 128,
            capacity_su: 512,
            overstressed: false,
            recipe_progress_pct: 0,
        }
    }

    #[test]
    fn multi_structure_isolation_merge_gui_switch_and_concurrent_intents() {
        let mut reg = MultiStructureRegistry::new(2);
        assert!(reg.register_or_update(make_state("press-a", 1, 10, 2, 16), 1, 100));
        assert!(reg.register_or_update(make_state("mixer-b", 1, 20, 2, 32), 2, 100));
        assert!(reg.move_structure("press-a", 110));

        let mut gui = MultiStructureGuiRegistry::default();
        gui.sync_from_registry(&reg);
        assert_eq!(gui.select("press-a").unwrap().rpm_label, "16 RPM");
        assert_eq!(gui.select("mixer-b").unwrap().rpm_label, "32 RPM");

        // Merge press-a and mixer-b into combo-c; old IDs invalidated
        assert!(reg.merge_structures(
            vec!["press-a".to_string(), "mixer-b".to_string()],
            "combo-c".to_string(),
            99,
            120,
        ));
        gui.sync_from_registry(&reg);
        assert!(gui.selected_structure_id.is_none());
        assert_eq!(gui.select("combo-c").unwrap().su_label, "256/1024 SU");

        // Old structure request rejected
        let stale_req = MechanicalOpRequest {
            request_id: "r-old".to_string(),
            structure_id: "press-a".to_string(),
            expected_version: 1,
            expected_nonce: 10,
            op_kind: "press".to_string(),
        };
        assert_eq!(
            reg.route_intent(BusLoaderIdentity::NeoForge, &stale_req),
            MechanicalOpOutcome::RejectedUnknownStructure
        );

        // Valid request on merged structure + idempotent replay
        let ok_req = MechanicalOpRequest {
            request_id: "r-new".to_string(),
            structure_id: "combo-c".to_string(),
            expected_version: 1,
            expected_nonce: 99,
            op_kind: "press".to_string(),
        };
        assert_eq!(
            reg.route_intent(BusLoaderIdentity::NeoForge, &ok_req),
            MechanicalOpOutcome::Confirmed
        );
        assert_eq!(
            reg.route_intent(BusLoaderIdentity::NeoForge, &ok_req),
            MechanicalOpOutcome::DuplicateIdempotent
        );
    }

    #[test]
    fn delta_sync_reconciles_gaps_via_snapshot_and_tracks_subscriptions() {
        let mut rx = DeltaSyncReceiver::default();
        rx.subscribe("press-a");
        assert!(rx.subscriptions.contains("press-a"));

        let s1 = make_state("press-a", 1, 10, 2, 16);
        rx.apply_snapshot(s1.clone(), 1);

        let mut s2 = s1.clone();
        s2.rpm = 32;
        s2.recipe_progress_pct = 50;
        let d2 = StructureDelta::diff(&s1, &s2, 2);
        assert!(d2.stress_su.is_none());
        assert_eq!(d2.rpm, Some(32));
        assert_eq!(rx.apply_delta(&d2), DeltaApplyOutcome::Applied);
        assert_eq!(rx.states.get("press-a").unwrap().rpm, 32);

        // Gap seq=4 -> NeedsSnapshot -> snapshot recovers
        let d4 = StructureDelta::diff(&s2, &s2, 4);
        assert_eq!(rx.apply_delta(&d4), DeltaApplyOutcome::NeedsSnapshot);
        rx.apply_snapshot(s2, 4);
        assert_eq!(rx.last_seq.get("press-a"), Some(&4));
    }
}
