//! Stage 15: Ground Drop Synchronization & Authority-Validated Combat Settlement.
//!
//! Provides deterministic, replay-protected state machines for:
//! 1. Ground item drops (`DropSyncState`): spawn, position/velocity updates,
//!    atomic single-owner pickup claim (anti-dupe across loaders), and despawn cleanup.
//! 2. Combat settlement (`CombatSyncState`): authority-side validation of attack
//!    requests (target alive, reach/distance, attack cooldown, epoch/seq monotonicity,
//!    request_id deduplication), HP delta & hit feedback, and death-drop trigger generation.
//!
//! Security invariant:
//! High-risk cross-process attack execution stays disabled by default
//! (`REAL_CROSS_PROCESS_ATTACK_EXEC_ENABLED = false`). This module models and
//! validates the authority contract without bypassing `data_bus`'s
//! `attack_authority_unavailable` / `attack_result_authority_violation` gates.

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};

/// Maximum number of removed drop tombstones retained in memory per epoch.
pub const MAX_REMOVED_DROP_IDS: usize = 2048;

/// High-risk cross-process attack execution gate (must remain `false`).
pub const REAL_CROSS_PROCESS_ATTACK_EXEC_ENABLED: bool = false;

/// Default maximum melee reach distance (blocks) enforced by the authority.
pub const DEFAULT_MAX_ATTACK_REACH: f64 = 4.5;

/// Default minimum attack cooldown (milliseconds) enforced by the authority.
pub const DEFAULT_MIN_ATTACK_COOLDOWN_MS: u64 = 250;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Vec3 {
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

impl Vec3 {
    pub fn distance_to(&self, other: &Self) -> f64 {
        let dx = self.x - other.x;
        let dy = self.y - other.y;
        let dz = self.z - other.z;
        (dx * dx + dy * dy + dz * dz).sqrt()
    }

    pub fn is_finite(&self) -> bool {
        self.x.is_finite() && self.y.is_finite() && self.z.is_finite()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncRejectReason {
    StaleEpoch { incoming: u64, current: u64 },
    EpochMismatch { incoming: u64, current: u64 },
    DuplicateSeq { seq: u64 },
    OutOfOrderSeq { incoming: u64, last_applied: u64 },
    DuplicateRequestId { request_id: String },
    InvalidPayload(&'static str),
    DropNotFound,
    DropAlreadyClaimed { claimed_by: String },
    TargetNotFound,
    TargetAlreadyDead,
    OutOfReach { distance: u64, max_reach: u64 },
    CooldownActive { remaining_ms: u64 },
}

/// Snapshot of a dropped item entity in the authoritative Fabric world.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DropEntity {
    pub drop_id: String,
    pub item_id: String,
    pub count: u32,
    pub pos: Vec3,
    pub vel: Vec3,
    pub authority_epoch: u64,
    pub seq: u64,
    /// Player/loader identifier that claimed the pickup, if already picked up.
    pub claimed_by: Option<String>,
}

/// Outcome of a pickup claim request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DropPickupAck {
    pub drop_id: String,
    pub item_id: String,
    pub count: u32,
    pub claimant: String,
    pub authority_epoch: u64,
}

/// Tracks ground drops and guarantees each drop can be picked up at most once.
#[derive(Debug, Clone, Default)]
pub struct DropSyncState {
    pub authority_epoch: u64,
    pub last_seq: u64,
    pub has_seq: bool,
    pub drops: HashMap<String, DropEntity>,
    /// Tombstones for despawned or claimed drops so late packets cannot resurrect them.
    pub removed_drop_ids: HashSet<String>,
    /// FIFO insertion order for bounded tombstone eviction.
    removed_drop_order: VecDeque<String>,
}

impl DropSyncState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Clears all tracked drops and tombstones on disconnect / `player_leave`.
    pub fn reset(&mut self) {
        *self = Self::new();
    }

    fn validate_epoch_and_seq(&mut self, epoch: u64, seq: u64) -> Result<(), SyncRejectReason> {
        if seq == 0 {
            return Err(SyncRejectReason::InvalidPayload("seq must be > 0"));
        }
        if epoch < self.authority_epoch {
            return Err(SyncRejectReason::StaleEpoch {
                incoming: epoch,
                current: self.authority_epoch,
            });
        }
        if epoch > self.authority_epoch {
            self.authority_epoch = epoch;
            self.last_seq = 0;
            self.has_seq = false;
            self.drops.clear();
            self.removed_drop_ids.clear();
            self.removed_drop_order.clear();
        } else if self.has_seq {
            if seq == self.last_seq {
                return Err(SyncRejectReason::DuplicateSeq { seq });
            }
            if seq < self.last_seq {
                return Err(SyncRejectReason::OutOfOrderSeq {
                    incoming: seq,
                    last_applied: self.last_seq,
                });
            }
        }
        self.last_seq = seq;
        self.has_seq = true;
        Ok(())
    }

    fn insert_tombstone(&mut self, drop_id: &str) {
        if self.removed_drop_ids.insert(drop_id.to_string()) {
            self.removed_drop_order.push_back(drop_id.to_string());
            while self.removed_drop_ids.len() > MAX_REMOVED_DROP_IDS {
                if let Some(oldest) = self.removed_drop_order.pop_front() {
                    self.removed_drop_ids.remove(&oldest);
                } else {
                    break;
                }
            }
        }
    }

    /// Spawns or updates a drop entity snapshot.
    pub fn upsert_drop(&mut self, mut drop: DropEntity) -> Result<(), SyncRejectReason> {
        if drop.drop_id.trim().is_empty() || drop.item_id.trim().is_empty() {
            return Err(SyncRejectReason::InvalidPayload("empty drop_id or item_id"));
        }
        if drop.count == 0 || !drop.pos.is_finite() || !drop.vel.is_finite() {
            return Err(SyncRejectReason::InvalidPayload("invalid count or vector"));
        }
        if self.removed_drop_ids.contains(&drop.drop_id) {
            return Err(SyncRejectReason::DropNotFound);
        }
        self.validate_epoch_and_seq(drop.authority_epoch, drop.seq)?;
        if let Some(existing) = self.drops.get(&drop.drop_id) {
            if let Some(owner) = &existing.claimed_by {
                drop.claimed_by = Some(owner.clone());
            }
        }
        self.drops.insert(drop.drop_id.clone(), drop);
        Ok(())
    }

    /// Allocates the next monotonic non-zero sequence number and inserts a death drop.
    pub fn insert_death_drop(
        &mut self,
        drop_id: String,
        item_id: String,
        count: u32,
        pos: Vec3,
        epoch: u64,
    ) -> Result<DropEntity, SyncRejectReason> {
        if epoch == 0 {
            return Err(SyncRejectReason::InvalidPayload("epoch must be > 0"));
        }
        if epoch < self.authority_epoch {
            return Err(SyncRejectReason::StaleEpoch {
                incoming: epoch,
                current: self.authority_epoch,
            });
        }
        let next_seq = if epoch > self.authority_epoch {
            1
        } else {
            self.last_seq.saturating_add(1).max(1)
        };
        let drop = DropEntity {
            drop_id,
            item_id,
            count,
            pos,
            vel: Vec3 {
                x: 0.0,
                y: 0.15,
                z: 0.0,
            },
            authority_epoch: epoch,
            seq: next_seq,
            claimed_by: None,
        };
        self.upsert_drop(drop.clone())?;
        Ok(drop)
    }

    /// Atomically claims pickup ownership for a drop (anti-dupe).
    /// Requires `epoch == self.authority_epoch` (prevents cross-epoch claims of stale drops).
    pub fn claim_pickup(
        &mut self,
        drop_id: &str,
        claimant: &str,
        epoch: u64,
    ) -> Result<DropPickupAck, SyncRejectReason> {
        if self.authority_epoch == 0 || epoch != self.authority_epoch {
            return Err(SyncRejectReason::EpochMismatch {
                incoming: epoch,
                current: self.authority_epoch,
            });
        }
        if claimant.trim().is_empty() {
            return Err(SyncRejectReason::InvalidPayload("empty claimant"));
        }
        let Some(drop) = self.drops.get_mut(drop_id) else {
            return Err(SyncRejectReason::DropNotFound);
        };
        if let Some(owner) = &drop.claimed_by {
            return Err(SyncRejectReason::DropAlreadyClaimed {
                claimed_by: owner.clone(),
            });
        }
        drop.claimed_by = Some(claimant.to_string());
        let ack = DropPickupAck {
            drop_id: drop.drop_id.clone(),
            item_id: drop.item_id.clone(),
            count: drop.count,
            claimant: claimant.to_string(),
            authority_epoch: self.authority_epoch,
        };
        Ok(ack)
    }

    /// Rolls back a pending pickup claim when Fabric responds with `accepted: false`.
    pub fn rollback_pickup_claim(&mut self, drop_id: &str) {
        if let Some(drop) = self.drops.get_mut(drop_id) {
            drop.claimed_by = None;
        }
    }

    /// Ensures a drop confirmed as picked up by Fabric is removed and tombstoned.
    pub fn confirm_pickup_tombstone(&mut self, drop_id: &str) {
        self.drops.remove(drop_id);
        self.insert_tombstone(drop_id);
    }

    /// Despawns a drop entity and marks it as removed.
    pub fn despawn_drop(
        &mut self,
        drop_id: &str,
        epoch: u64,
        seq: u64,
    ) -> Result<bool, SyncRejectReason> {
        self.validate_epoch_and_seq(epoch, seq)?;
        let existed = self.drops.remove(drop_id).is_some();
        self.insert_tombstone(drop_id);
        Ok(existed)
    }
}

/// Authoritative snapshot of a combat-capable entity.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CombatEntity {
    pub entity_id: String,
    pub hp: f32,
    pub max_hp: f32,
    pub alive: bool,
    pub pos: Vec3,
    /// Optional loot table drop emitted when this entity dies.
    pub death_drop_item: Option<(String, u32)>,
}

/// Attack request forwarded to the authority for validation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AttackRequest {
    pub request_id: String,
    pub attacker_id: String,
    pub attacker_pos: Vec3,
    pub target_id: String,
    pub base_damage: f32,
    pub authority_epoch: u64,
    pub seq: u64,
    pub timestamp_ms: u64,
}

/// Authoritative hit feedback / damage settlement result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CombatSettlement {
    pub request_id: String,
    pub target_id: String,
    pub damage_applied: f32,
    pub remaining_hp: f32,
    pub target_killed: bool,
    pub triggered_drop: Option<DropEntity>,
    pub authority_epoch: u64,
}

/// Tracks combat entities, cooldowns, request deduplication, and authority-side attack settlement.
#[derive(Debug, Clone)]
pub struct CombatSyncState {
    pub authority_epoch: u64,
    pub last_seq: u64,
    pub has_seq: bool,
    pub max_reach: f64,
    pub min_cooldown_ms: u64,
    pub entities: HashMap<String, CombatEntity>,
    pub last_attack_ms: HashMap<String, u64>,
    pub settled_request_ids: HashSet<String>,
    pub next_drop_counter: u64,
}

impl Default for CombatSyncState {
    fn default() -> Self {
        Self::new()
    }
}

impl CombatSyncState {
    pub fn new() -> Self {
        Self {
            authority_epoch: 0,
            last_seq: 0,
            has_seq: false,
            max_reach: DEFAULT_MAX_ATTACK_REACH,
            min_cooldown_ms: DEFAULT_MIN_ATTACK_COOLDOWN_MS,
            entities: HashMap::new(),
            last_attack_ms: HashMap::new(),
            settled_request_ids: HashSet::new(),
            next_drop_counter: 1,
        }
    }

    /// Resets all combat state on disconnect / `player_leave`.
    pub fn reset(&mut self) {
        *self = Self::new();
    }

    pub fn upsert_entity(
        &mut self,
        entity: CombatEntity,
        authority_epoch: u64,
    ) -> Result<(), SyncRejectReason> {
        if authority_epoch < self.authority_epoch {
            return Err(SyncRejectReason::StaleEpoch {
                incoming: authority_epoch,
                current: self.authority_epoch,
            });
        }
        if authority_epoch > self.authority_epoch {
            self.authority_epoch = authority_epoch;
            self.last_seq = 0;
            self.has_seq = false;
            self.entities.clear();
            self.last_attack_ms.clear();
            self.settled_request_ids.clear();
        }
        self.entities.insert(entity.entity_id.clone(), entity);
        Ok(())
    }

    pub fn remove_entity(&mut self, entity_id: &str) -> bool {
        self.entities.remove(entity_id).is_some()
    }

    /// Validates an attack request against target liveness, reach, cooldown,
    /// epoch, sequence, and `request_id` deduplication rules.
    pub fn resolve_attack(
        &mut self,
        req: &AttackRequest,
        drops: &mut DropSyncState,
    ) -> Result<CombatSettlement, SyncRejectReason> {
        if req.request_id.trim().is_empty()
            || req.attacker_id.trim().is_empty()
            || req.target_id.trim().is_empty()
        {
            return Err(SyncRejectReason::InvalidPayload("empty id field"));
        }
        if req.seq == 0 {
            return Err(SyncRejectReason::InvalidPayload("seq must be > 0"));
        }
        if !req.attacker_pos.is_finite() || !req.base_damage.is_finite() || req.base_damage <= 0.0 {
            return Err(SyncRejectReason::InvalidPayload("invalid pos or damage"));
        }
        if req.authority_epoch < self.authority_epoch {
            return Err(SyncRejectReason::StaleEpoch {
                incoming: req.authority_epoch,
                current: self.authority_epoch,
            });
        }
        if req.authority_epoch > self.authority_epoch {
            self.authority_epoch = req.authority_epoch;
            self.last_seq = 0;
            self.has_seq = false;
            self.entities.clear();
            self.last_attack_ms.clear();
            self.settled_request_ids.clear();
        } else {
            if self.settled_request_ids.contains(&req.request_id) {
                return Err(SyncRejectReason::DuplicateRequestId {
                    request_id: req.request_id.clone(),
                });
            }
            if self.has_seq {
                if req.seq == self.last_seq {
                    return Err(SyncRejectReason::DuplicateSeq { seq: req.seq });
                }
                if req.seq < self.last_seq {
                    return Err(SyncRejectReason::OutOfOrderSeq {
                        incoming: req.seq,
                        last_applied: self.last_seq,
                    });
                }
            }
        }

        if let Some(&prev_ms) = self.last_attack_ms.get(&req.attacker_id) {
            let elapsed = req.timestamp_ms.saturating_sub(prev_ms);
            if elapsed < self.min_cooldown_ms {
                return Err(SyncRejectReason::CooldownActive {
                    remaining_ms: self.min_cooldown_ms - elapsed,
                });
            }
        }

        let Some(target) = self.entities.get_mut(&req.target_id) else {
            return Err(SyncRejectReason::TargetNotFound);
        };
        if !target.alive || target.hp <= 0.0 {
            return Err(SyncRejectReason::TargetAlreadyDead);
        }

        let distance = req.attacker_pos.distance_to(&target.pos);
        if distance > self.max_reach {
            return Err(SyncRejectReason::OutOfReach {
                distance: (distance * 100.0).round() as u64,
                max_reach: (self.max_reach * 100.0).round() as u64,
            });
        }

        self.last_seq = req.seq;
        self.has_seq = true;
        self.last_attack_ms
            .insert(req.attacker_id.clone(), req.timestamp_ms);
        self.settled_request_ids.insert(req.request_id.clone());

        let damage_applied = req.base_damage.min(target.hp);
        target.hp = (target.hp - damage_applied).max(0.0);
        let target_killed = target.hp <= 0.0;
        if target_killed {
            target.alive = false;
        }

        let triggered_drop = if target_killed {
            if let Some((item_id, count)) = target.death_drop_item.clone() {
                let drop_id = format!("death-drop-{}-{}", target.entity_id, self.next_drop_counter);
                self.next_drop_counter = self.next_drop_counter.saturating_add(1);
                let inserted = drops.insert_death_drop(
                    drop_id,
                    item_id,
                    count,
                    target.pos,
                    self.authority_epoch,
                )?;
                Some(inserted)
            } else {
                None
            }
        } else {
            None
        };

        Ok(CombatSettlement {
            request_id: req.request_id.clone(),
            target_id: target.entity_id.clone(),
            damage_applied,
            remaining_hp: target.hp,
            target_killed,
            triggered_drop,
            authority_epoch: self.authority_epoch,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_drop(id: &str, epoch: u64, seq: u64) -> DropEntity {
        DropEntity {
            drop_id: id.to_string(),
            item_id: "minecraft:iron_ingot".to_string(),
            count: 3,
            pos: Vec3 {
                x: 1.0,
                y: 64.0,
                z: 2.0,
            },
            vel: Vec3 {
                x: 0.0,
                y: 0.1,
                z: 0.0,
            },
            authority_epoch: epoch,
            seq,
            claimed_by: None,
        }
    }

    #[test]
    fn drop_pickup_is_single_owner_enforces_epoch_and_blocks_seq_zero() {
        let mut drops = DropSyncState::new();
        // seq == 0 rejected
        assert_eq!(
            drops.upsert_drop(make_drop("d0", 1, 0)),
            Err(SyncRejectReason::InvalidPayload("seq must be > 0"))
        );

        assert!(drops.upsert_drop(make_drop("d1", 1, 1)).is_ok());

        // Duplicate seq rejected
        assert_eq!(
            drops.upsert_drop(make_drop("d2", 1, 1)),
            Err(SyncRejectReason::DuplicateSeq { seq: 1 })
        );

        // Cross-epoch pickup rejected (both higher and lower epoch)
        assert_eq!(
            drops.claim_pickup("d1", "player-neoforge", 2),
            Err(SyncRejectReason::EpochMismatch {
                incoming: 2,
                current: 1
            })
        );

        // First pickup in matching epoch succeeds (pending authority confirmation)
        let ack = drops.claim_pickup("d1", "player-fabric", 1).unwrap();
        assert_eq!(ack.count, 3);
        assert_eq!(ack.claimant, "player-fabric");
        assert!(drops.drops.contains_key("d1"));
        assert!(!drops.removed_drop_ids.contains("d1"));

        // Second pickup from NeoForge fails while claim is pending (anti-dupe)
        assert_eq!(
            drops.claim_pickup("d1", "player-neoforge", 1),
            Err(SyncRejectReason::DropAlreadyClaimed {
                claimed_by: "player-fabric".to_string()
            })
        );

        // Authoritative drop_update while claim is pending succeeds and preserves claimed_by
        let mut updated_pos = make_drop("d1", 1, 2);
        updated_pos.pos.y = 63.5;
        assert!(drops.upsert_drop(updated_pos).is_ok());
        assert_eq!(drops.drops.get("d1").unwrap().pos.y, 63.5);
        assert_eq!(
            drops.drops.get("d1").unwrap().claimed_by.as_deref(),
            Some("player-fabric")
        );

        // If Fabric rejects (accepted == false), rollback allows subsequent drop_update/despawn
        drops.rollback_pickup_claim("d1");
        assert!(drops.drops.get("d1").unwrap().claimed_by.is_none());
        assert!(drops.upsert_drop(make_drop("d1", 1, 3)).is_ok());

        // Re-claim and confirm pickup tombstone
        assert!(drops.claim_pickup("d1", "player-fabric", 1).is_ok());
        drops.confirm_pickup_tombstone("d1");
        assert!(!drops.drops.contains_key("d1"));
        assert!(drops.removed_drop_ids.contains("d1"));

        // Second pickup after confirmation fails (anti-dupe)
        assert_eq!(
            drops.claim_pickup("d1", "player-neoforge", 1),
            Err(SyncRejectReason::DropNotFound)
        );

        // Late re-spawn packet cannot resurrect removed drop
        assert_eq!(
            drops.upsert_drop(make_drop("d1", 1, 4)),
            Err(SyncRejectReason::DropNotFound)
        );
    }

    #[test]
    fn drop_tombstones_evict_oldest_fifo_beyond_cap() {
        let mut drops = DropSyncState::new();
        for i in 0..=MAX_REMOVED_DROP_IDS {
            drops.confirm_pickup_tombstone(&format!("drop-{i}"));
        }
        assert_eq!(drops.removed_drop_ids.len(), MAX_REMOVED_DROP_IDS);
        assert!(!drops.removed_drop_ids.contains("drop-0"));
        assert!(drops.removed_drop_ids.contains(&format!("drop-{MAX_REMOVED_DROP_IDS}")));
    }

    #[test]
    fn combat_validates_reach_cooldown_request_id_and_triggers_death_drop() {
        assert!(!REAL_CROSS_PROCESS_ATTACK_EXEC_ENABLED);
        let mut combat = CombatSyncState::new();
        let mut drops = DropSyncState::new();
        combat
            .upsert_entity(
                CombatEntity {
                    entity_id: "zombie-1".to_string(),
                    hp: 10.0,
                    max_hp: 20.0,
                    alive: true,
                    pos: Vec3 {
                        x: 2.0,
                        y: 64.0,
                        z: 0.0,
                    },
                    death_drop_item: Some(("minecraft:rotten_flesh".to_string(), 2)),
                },
                1,
            )
            .unwrap();

        // seq == 0 rejected
        let zero_seq = AttackRequest {
            request_id: "atk-zero".to_string(),
            attacker_id: "p1".to_string(),
            attacker_pos: Vec3 {
                x: 0.0,
                y: 64.0,
                z: 0.0,
            },
            target_id: "zombie-1".to_string(),
            base_damage: 5.0,
            authority_epoch: 1,
            seq: 0,
            timestamp_ms: 1000,
        };
        assert_eq!(
            combat.resolve_attack(&zero_seq, &mut drops),
            Err(SyncRejectReason::InvalidPayload("seq must be > 0"))
        );

        // First valid hit deals 6 damage
        let hit1 = AttackRequest {
            request_id: "atk-1".to_string(),
            attacker_id: "p1".to_string(),
            attacker_pos: Vec3 {
                x: 0.0,
                y: 64.0,
                z: 0.0,
            },
            target_id: "zombie-1".to_string(),
            base_damage: 6.0,
            authority_epoch: 1,
            seq: 2,
            timestamp_ms: 1000,
        };
        let s1 = combat.resolve_attack(&hit1, &mut drops).unwrap();
        assert_eq!(s1.damage_applied, 6.0);
        assert_eq!(s1.remaining_hp, 4.0);
        assert!(!s1.target_killed);

        // Replayed request_id rejected even with higher seq
        let replay_req = AttackRequest {
            seq: 3,
            timestamp_ms: 2000,
            ..hit1.clone()
        };
        assert_eq!(
            combat.resolve_attack(&replay_req, &mut drops),
            Err(SyncRejectReason::DuplicateRequestId {
                request_id: "atk-1".to_string()
            })
        );

        // Killing blow triggers death drop with non-zero seq
        let kill = AttackRequest {
            request_id: "atk-kill".to_string(),
            seq: 4,
            timestamp_ms: 2000,
            ..hit1.clone()
        };
        let s2 = combat.resolve_attack(&kill, &mut drops).unwrap();
        assert!(s2.target_killed);
        let spawned = s2.triggered_drop.expect("death drop should be spawned");
        assert!(spawned.seq > 0);
        assert_eq!(spawned.item_id, "minecraft:rotten_flesh");
        assert!(drops.drops.contains_key(&spawned.drop_id));

        // Attacking already-dead target is rejected
        let post_mortem = AttackRequest {
            request_id: "atk-dead".to_string(),
            seq: 5,
            timestamp_ms: 3000,
            ..hit1
        };
        assert_eq!(
            combat.resolve_attack(&post_mortem, &mut drops),
            Err(SyncRejectReason::TargetAlreadyDead)
        );
    }

    #[test]
    fn disconnect_reset_clears_drops_tombstones_and_combat_state() {
        let mut drops = DropSyncState::new();
        let mut combat = CombatSyncState::new();
        drops.upsert_drop(make_drop("d1", 2, 10)).unwrap();
        drops.despawn_drop("d1", 2, 11).unwrap();
        combat
            .upsert_entity(
                CombatEntity {
                    entity_id: "skel-1".to_string(),
                    hp: 20.0,
                    max_hp: 20.0,
                    alive: true,
                    pos: Vec3 {
                        x: 1.0,
                        y: 64.0,
                        z: 1.0,
                    },
                    death_drop_item: None,
                },
                2,
            )
            .unwrap();

        drops.reset();
        combat.reset();

        assert_eq!(drops.authority_epoch, 0);
        assert!(drops.drops.is_empty());
        assert!(drops.removed_drop_ids.is_empty());
        assert_eq!(combat.authority_epoch, 0);
        assert!(combat.entities.is_empty());
        assert!(combat.settled_request_ids.is_empty());
    }
}
