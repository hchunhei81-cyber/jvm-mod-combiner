use std::collections::{HashMap, VecDeque};

use crate::window_orchestrator::lifecycle::LoaderKind;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MonsterSyncState {
    pub entity_id: String,
    pub kind: String,
    pub hp: i32,
    pub max_hp: i32,
    pub alive: bool,
    pub authoritative_seq: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttackRequest {
    pub request_id: String,
    pub session_id: String,
    pub attacker_loader: LoaderKind,
    pub target_entity_id: String,
    pub damage: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttackConfirmStatus {
    Applied,
    DuplicateIgnored,
    TargetAlreadyDead,
    RejectedAuthority,
    RejectedStaleSession,
    RejectedUnknownTarget,
    RejectedInvalidDamage,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttackConfirmation {
    pub request_id: String,
    pub target_entity_id: String,
    pub status: AttackConfirmStatus,
    pub applied_damage: i32,
    pub remaining_hp: i32,
    pub alive: bool,
    pub authoritative_seq: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttackPendingState {
    TimedOutIndeterminate,
    Confirmed(AttackConfirmStatus),
}

/// H-11 & H-12: Fabric-authoritative MonsterSync & AttackRequest/Confirmation coordinator.
/// - Only Fabric may spawn/despawn/authoritatively mutate monsters.
/// - NeoForge/Forge may only submit `AttackRequest` with a unique `request_id`.
/// - Duplicate `request_id` never deals damage twice.
/// - Timeouts never infer attack success (`TimedOutIndeterminate`).
pub struct MonsterSyncCoordinator {
    active_fabric_session: String,
    monsters: HashMap<String, MonsterSyncState>,
    seen_attacks: HashMap<String, AttackConfirmation>,
    seen_order: VecDeque<String>,
    max_seen_attacks: usize,
    global_seq: u64,
    history: VecDeque<(u64, MonsterSyncState)>,
    max_history: usize,
}

impl MonsterSyncCoordinator {
    pub fn new(
        fabric_session: impl Into<String>,
        max_seen_attacks: usize,
        max_history: usize,
    ) -> Self {
        Self {
            active_fabric_session: fabric_session.into(),
            monsters: HashMap::new(),
            seen_attacks: HashMap::new(),
            seen_order: VecDeque::new(),
            max_seen_attacks: max_seen_attacks.max(1),
            global_seq: 0,
            history: VecDeque::new(),
            max_history: max_history.max(1),
        }
    }

    pub fn rotate_fabric_session(&mut self, new_session: impl Into<String>) {
        self.active_fabric_session = new_session.into();
    }

    pub fn spawn_authoritative_monster(
        &mut self,
        loader: LoaderKind,
        session_id: &str,
        entity_id: impl Into<String>,
        kind: impl Into<String>,
        max_hp: i32,
    ) -> Result<MonsterSyncState, &'static str> {
        if loader != LoaderKind::Fabric {
            return Err("only Fabric may spawn authoritative monsters");
        }
        if session_id != self.active_fabric_session {
            return Err("stale Fabric authority session");
        }
        if max_hp <= 0 {
            return Err("max_hp must be positive");
        }
        let entity_id = entity_id.into();
        let next_seq = self
            .monsters
            .get(&entity_id)
            .map(|m| m.authoritative_seq + 1)
            .unwrap_or(1);
        let state = MonsterSyncState {
            entity_id: entity_id.clone(),
            kind: kind.into(),
            hp: max_hp,
            max_hp,
            alive: true,
            authoritative_seq: next_seq,
        };
        self.record_monster(state.clone());
        Ok(state)
    }

    pub fn handle_attack_request(&mut self, req: &AttackRequest) -> AttackConfirmation {
        if let Some(cached) = self.seen_attacks.get(&req.request_id) {
            let mut dup = cached.clone();
            dup.status = AttackConfirmStatus::DuplicateIgnored;
            dup.applied_damage = 0;
            return dup;
        }
        if req.session_id != self.active_fabric_session {
            return AttackConfirmation {
                request_id: req.request_id.clone(),
                target_entity_id: req.target_entity_id.clone(),
                status: AttackConfirmStatus::RejectedStaleSession,
                applied_damage: 0,
                remaining_hp: 0,
                alive: false,
                authoritative_seq: 0,
            };
        }
        if req.damage <= 0 {
            return AttackConfirmation {
                request_id: req.request_id.clone(),
                target_entity_id: req.target_entity_id.clone(),
                status: AttackConfirmStatus::RejectedInvalidDamage,
                applied_damage: 0,
                remaining_hp: 0,
                alive: false,
                authoritative_seq: 0,
            };
        }

        let Some(current) = self.monsters.get(&req.target_entity_id).cloned() else {
            return AttackConfirmation {
                request_id: req.request_id.clone(),
                target_entity_id: req.target_entity_id.clone(),
                status: AttackConfirmStatus::RejectedUnknownTarget,
                applied_damage: 0,
                remaining_hp: 0,
                alive: false,
                authoritative_seq: 0,
            };
        };

        if !current.alive || current.hp <= 0 {
            let conf = AttackConfirmation {
                request_id: req.request_id.clone(),
                target_entity_id: req.target_entity_id.clone(),
                status: AttackConfirmStatus::TargetAlreadyDead,
                applied_damage: 0,
                remaining_hp: 0,
                alive: false,
                authoritative_seq: current.authoritative_seq,
            };
            self.cache_confirmation(conf.clone());
            return conf;
        }

        let new_hp = (current.hp - req.damage).max(0);
        let applied = current.hp - new_hp;
        let updated = MonsterSyncState {
            hp: new_hp,
            alive: new_hp > 0,
            authoritative_seq: current.authoritative_seq + 1,
            ..current
        };
        self.record_monster(updated.clone());

        let conf = AttackConfirmation {
            request_id: req.request_id.clone(),
            target_entity_id: updated.entity_id.clone(),
            status: AttackConfirmStatus::Applied,
            applied_damage: applied,
            remaining_hp: updated.hp,
            alive: updated.alive,
            authoritative_seq: updated.authoritative_seq,
        };
        self.cache_confirmation(conf.clone());
        conf
    }

    pub fn classify_timed_out_attack() -> AttackPendingState {
        AttackPendingState::TimedOutIndeterminate
    }

    pub fn recover_since(&self, last_global_seq: u64) -> Vec<MonsterSyncState> {
        self.history
            .iter()
            .filter(|(seq, _)| *seq > last_global_seq)
            .map(|(_, st)| st.clone())
            .collect()
    }

    pub fn get_monster(&self, entity_id: &str) -> Option<&MonsterSyncState> {
        self.monsters.get(entity_id)
    }

    pub fn latest_global_seq(&self) -> u64 {
        self.global_seq
    }

    fn record_monster(&mut self, state: MonsterSyncState) {
        self.monsters.insert(state.entity_id.clone(), state.clone());
        self.global_seq += 1;
        if self.history.len() == self.max_history {
            self.history.pop_front();
        }
        self.history.push_back((self.global_seq, state));
    }

    fn cache_confirmation(&mut self, conf: AttackConfirmation) {
        if self.seen_order.len() == self.max_seen_attacks {
            if let Some(oldest) = self.seen_order.pop_front() {
                self.seen_attacks.remove(&oldest);
            }
        }
        self.seen_order.push_back(conf.request_id.clone());
        self.seen_attacks.insert(conf.request_id.clone(), conf);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn h11_h12_fabric_authoritative_monster_sync_and_idempotent_attack_confirmation() {
        let mut coord = MonsterSyncCoordinator::new("fab-1", 32, 32);

        // NeoForge cannot spawn authoritative monsters
        assert!(coord
            .spawn_authoritative_monster(LoaderKind::NeoForge, "fab-1", "zombie-1", "zombie", 20)
            .is_err());

        let m = coord
            .spawn_authoritative_monster(LoaderKind::Fabric, "fab-1", "zombie-1", "zombie", 20)
            .unwrap();
        assert_eq!(m.hp, 20);

        let req = AttackRequest {
            request_id: "atk-100".to_owned(),
            session_id: "fab-1".to_owned(),
            attacker_loader: LoaderKind::NeoForge,
            target_entity_id: "zombie-1".to_owned(),
            damage: 7,
        };
        let c1 = coord.handle_attack_request(&req);
        assert_eq!(c1.status, AttackConfirmStatus::Applied);
        assert_eq!(c1.remaining_hp, 13);

        // Timeout never infers success; retrying same request_id must not double-damage
        assert_eq!(
            MonsterSyncCoordinator::classify_timed_out_attack(),
            AttackPendingState::TimedOutIndeterminate
        );
        let c_dup = coord.handle_attack_request(&req);
        assert_eq!(c_dup.status, AttackConfirmStatus::DuplicateIgnored);
        assert_eq!(c_dup.applied_damage, 0);
        assert_eq!(coord.get_monster("zombie-1").unwrap().hp, 13);

        // Session rotation rejects stale session attacks
        coord.rotate_fabric_session("fab-2");
        let c_stale = coord.handle_attack_request(&AttackRequest {
            request_id: "atk-101".to_owned(),
            session_id: "fab-1".to_owned(),
            attacker_loader: LoaderKind::NeoForge,
            target_entity_id: "zombie-1".to_owned(),
            damage: 5,
        });
        assert_eq!(c_stale.status, AttackConfirmStatus::RejectedStaleSession);
        assert_eq!(coord.get_monster("zombie-1").unwrap().hp, 13);
    }
}
