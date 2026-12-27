#![allow(dead_code)]

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

/// High-risk cross-process container mutation gate.
/// Must remain `false` by default (fail-closed): only the Fabric authority may
/// mutate container contents; NeoForge receives read-only mirrors.
pub const REAL_CROSS_PROCESS_CONTAINER_MUTATION_ENABLED: bool = false;

pub const MAX_CONTAINER_SLOTS: u16 = 256;
pub const FALLBACK_MISSING_MOD_ITEM: &str = "minecraft:barrier";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContainerType {
    Chest,
    Barrel,
    Furnace,
    BlastFurnace,
    Smoker,
    Hopper,
    Dispenser,
    Dropper,
    ShulkerBox,
    Generic,
}

impl ContainerType {
    pub fn from_str_lossy(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "chest" | "minecraft:chest" | "trapped_chest" | "minecraft:trapped_chest" => {
                Self::Chest
            }
            "barrel" | "minecraft:barrel" => Self::Barrel,
            "furnace" | "minecraft:furnace" => Self::Furnace,
            "blast_furnace" | "minecraft:blast_furnace" => Self::BlastFurnace,
            "smoker" | "minecraft:smoker" => Self::Smoker,
            "hopper" | "minecraft:hopper" => Self::Hopper,
            "dispenser" | "minecraft:dispenser" => Self::Dispenser,
            "dropper" | "minecraft:dropper" => Self::Dropper,
            "shulker_box" | "minecraft:shulker_box" => Self::ShulkerBox,
            _ => Self::Generic,
        }
    }

    pub fn default_max_slots(self) -> u16 {
        match self {
            Self::Chest | Self::Barrel | Self::ShulkerBox => 27,
            Self::Furnace | Self::BlastFurnace | Self::Smoker => 3,
            Self::Hopper => 5,
            Self::Dispenser | Self::Dropper => 9,
            Self::Generic => 27,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContainerSlotItem {
    pub slot: u16,
    pub item_id: String,
    pub count: u8,
    #[serde(default)]
    pub degraded: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContainerSnapshot {
    pub container_id: String,
    pub container_type: ContainerType,
    pub max_slots: u16,
    pub authority_epoch: u64,
    pub seq: u64,
    pub slots: BTreeMap<u16, ContainerSlotItem>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContainerDelta {
    pub container_id: String,
    pub authority_epoch: u64,
    pub seq: u64,
    pub changes: Vec<ContainerSlotItem>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContainerSyncError {
    EmptyContainerId,
    InvalidMaxSlots,
    StaleEpoch { incoming: u64, current: u64 },
    ReplayOrOutOfOrderSeq { incoming: u64, last: u64 },
    ContainerNotOpen,
    SlotOutOfRange { slot: u16, max_slots: u16 },
    MutationRejected(&'static str),
}

#[derive(Debug, Clone)]
struct OpenContainerRecord {
    container_type: ContainerType,
    max_slots: u16,
    last_seq: u64,
    slots: BTreeMap<u16, ContainerSlotItem>,
}

#[derive(Debug, Default)]
pub struct ContainerSyncState {
    authority_epoch: u64,
    open_containers: HashMap<String, OpenContainerRecord>,
    /// Tracks the highest sequence number seen when a container was closed in the
    /// current epoch so late/replayed deltas or stale re-opens cannot duplicate items.
    closed_containers: HashMap<String, u64>,
}

impl ContainerSyncState {
    pub fn attempt_client_container_mutation() -> Result<(), ContainerSyncError> {
        if !REAL_CROSS_PROCESS_CONTAINER_MUTATION_ENABLED {
            return Err(ContainerSyncError::MutationRejected(
                "real_cross_process_container_mutation_disabled",
            ));
        }
        Err(ContainerSyncError::MutationRejected(
            "container_mutation_authority_unavailable",
        ))
    }

    pub fn authority_epoch(&self) -> u64 {
        self.authority_epoch
    }

    pub fn open_container_count(&self) -> usize {
        self.open_containers.len()
    }

    pub fn get_open_slots(&self, container_id: &str) -> Option<&BTreeMap<u16, ContainerSlotItem>> {
        self.open_containers.get(container_id).map(|r| &r.slots)
    }

    pub fn reset(&mut self) {
        self.authority_epoch = 0;
        self.open_containers.clear();
        self.closed_containers.clear();
    }

    fn advance_epoch_if_needed(&mut self, incoming_epoch: u64) -> Result<(), ContainerSyncError> {
        if incoming_epoch < self.authority_epoch {
            return Err(ContainerSyncError::StaleEpoch {
                incoming: incoming_epoch,
                current: self.authority_epoch,
            });
        }
        if incoming_epoch > self.authority_epoch {
            self.authority_epoch = incoming_epoch;
            self.open_containers.clear();
            self.closed_containers.clear();
        }
        Ok(())
    }

    pub fn apply_snapshot<F>(
        &mut self,
        snapshot: ContainerSnapshot,
        mut map_item: F,
    ) -> Result<ContainerSnapshot, ContainerSyncError>
    where
        F: FnMut(&str) -> (String, bool),
    {
        if snapshot.container_id.trim().is_empty() {
            return Err(ContainerSyncError::EmptyContainerId);
        }
        if snapshot.max_slots == 0 || snapshot.max_slots > MAX_CONTAINER_SLOTS {
            return Err(ContainerSyncError::InvalidMaxSlots);
        }
        if snapshot.seq == 0 {
            return Err(ContainerSyncError::ReplayOrOutOfOrderSeq {
                incoming: 0,
                last: 0,
            });
        }

        self.advance_epoch_if_needed(snapshot.authority_epoch)?;

        if let Some(open) = self.open_containers.get(&snapshot.container_id) {
            if snapshot.seq <= open.last_seq {
                return Err(ContainerSyncError::ReplayOrOutOfOrderSeq {
                    incoming: snapshot.seq,
                    last: open.last_seq,
                });
            }
        }
        if let Some(&closed_seq) = self.closed_containers.get(&snapshot.container_id) {
            if snapshot.seq <= closed_seq {
                return Err(ContainerSyncError::ReplayOrOutOfOrderSeq {
                    incoming: snapshot.seq,
                    last: closed_seq,
                });
            }
        }

        let mut normalized_slots = BTreeMap::new();
        for (&slot_key, item) in &snapshot.slots {
            let slot = if item.slot == slot_key {
                slot_key
            } else {
                item.slot
            };
            if slot >= snapshot.max_slots {
                return Err(ContainerSyncError::SlotOutOfRange {
                    slot,
                    max_slots: snapshot.max_slots,
                });
            }
            if item.count == 0 || item.item_id.is_empty() || item.item_id == "minecraft:air" {
                continue;
            }
            let (mapped_id, degraded) = map_item(&item.item_id);
            normalized_slots.insert(
                slot,
                ContainerSlotItem {
                    slot,
                    item_id: mapped_id,
                    count: item.count,
                    degraded: item.degraded || degraded,
                },
            );
        }

        self.closed_containers.remove(&snapshot.container_id);
        self.open_containers.insert(
            snapshot.container_id.clone(),
            OpenContainerRecord {
                container_type: snapshot.container_type,
                max_slots: snapshot.max_slots,
                last_seq: snapshot.seq,
                slots: normalized_slots.clone(),
            },
        );

        Ok(ContainerSnapshot {
            container_id: snapshot.container_id,
            container_type: snapshot.container_type,
            max_slots: snapshot.max_slots,
            authority_epoch: snapshot.authority_epoch,
            seq: snapshot.seq,
            slots: normalized_slots,
        })
    }

    pub fn apply_delta<F>(
        &mut self,
        delta: ContainerDelta,
        mut map_item: F,
    ) -> Result<ContainerDelta, ContainerSyncError>
    where
        F: FnMut(&str) -> (String, bool),
    {
        if delta.container_id.trim().is_empty() {
            return Err(ContainerSyncError::EmptyContainerId);
        }
        if delta.authority_epoch < self.authority_epoch {
            return Err(ContainerSyncError::StaleEpoch {
                incoming: delta.authority_epoch,
                current: self.authority_epoch,
            });
        }
        if delta.authority_epoch > self.authority_epoch {
            // A delta cannot implicitly open a container in a new epoch without a snapshot.
            return Err(ContainerSyncError::ContainerNotOpen);
        }

        let record = self
            .open_containers
            .get(&delta.container_id)
            .ok_or(ContainerSyncError::ContainerNotOpen)?;

        if delta.seq == 0 || delta.seq <= record.last_seq {
            return Err(ContainerSyncError::ReplayOrOutOfOrderSeq {
                incoming: delta.seq,
                last: record.last_seq,
            });
        }

        // Validate and map all changes before mutating state (atomic anti-dupe).
        let max_slots = record.max_slots;
        let mut normalized_changes = Vec::with_capacity(delta.changes.len());
        for change in &delta.changes {
            if change.slot >= max_slots {
                return Err(ContainerSyncError::SlotOutOfRange {
                    slot: change.slot,
                    max_slots,
                });
            }
            if change.count == 0 || change.item_id.is_empty() || change.item_id == "minecraft:air" {
                normalized_changes.push(ContainerSlotItem {
                    slot: change.slot,
                    item_id: "minecraft:air".to_string(),
                    count: 0,
                    degraded: false,
                });
            } else {
                let (mapped_id, degraded) = map_item(&change.item_id);
                normalized_changes.push(ContainerSlotItem {
                    slot: change.slot,
                    item_id: mapped_id,
                    count: change.count,
                    degraded: change.degraded || degraded,
                });
            }
        }

        let record_mut = self
            .open_containers
            .get_mut(&delta.container_id)
            .ok_or(ContainerSyncError::ContainerNotOpen)?;
        record_mut.last_seq = delta.seq;
        for change in &normalized_changes {
            if change.count == 0 || change.item_id == "minecraft:air" {
                record_mut.slots.remove(&change.slot);
            } else {
                record_mut.slots.insert(change.slot, change.clone());
            }
        }

        Ok(ContainerDelta {
            container_id: delta.container_id,
            authority_epoch: delta.authority_epoch,
            seq: delta.seq,
            changes: normalized_changes,
        })
    }

    pub fn close_container(
        &mut self,
        container_id: &str,
        authority_epoch: u64,
        seq: u64,
    ) -> Result<(), ContainerSyncError> {
        if container_id.trim().is_empty() {
            return Err(ContainerSyncError::EmptyContainerId);
        }
        if seq == 0 {
            return Err(ContainerSyncError::ReplayOrOutOfOrderSeq {
                incoming: 0,
                last: 0,
            });
        }
        self.advance_epoch_if_needed(authority_epoch)?;
        if let Some(open) = self.open_containers.get(container_id) {
            if seq <= open.last_seq {
                return Err(ContainerSyncError::ReplayOrOutOfOrderSeq {
                    incoming: seq,
                    last: open.last_seq,
                });
            }
        }
        if let Some(&closed_seq) = self.closed_containers.get(container_id) {
            if seq <= closed_seq {
                return Err(ContainerSyncError::ReplayOrOutOfOrderSeq {
                    incoming: seq,
                    last: closed_seq,
                });
            }
        }
        self.open_containers.remove(container_id);
        self.closed_containers
            .insert(container_id.to_string(), seq);
        Ok(())
    }
}

impl ContainerSnapshot {
    pub fn from_databus_message(message: &serde_json::Value) -> Result<Self, ContainerSyncError> {
        let container_id = message
            .get("container_id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if container_id.is_empty() {
            return Err(ContainerSyncError::EmptyContainerId);
        }
        let container_type = message
            .get("container_type")
            .and_then(|v| v.as_str())
            .map(ContainerType::from_str_lossy)
            .unwrap_or(ContainerType::Generic);
        let max_slots = message
            .get("max_slots")
            .and_then(|v| v.as_u64())
            .and_then(|n| u16::try_from(n).ok())
            .unwrap_or_else(|| container_type.default_max_slots());
        let authority_epoch = message
            .get("authority_epoch")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let seq = message.get("seq").and_then(|v| v.as_u64()).unwrap_or(0);

        let mut slots = BTreeMap::new();
        if let Some(arr) = message.get("slots").and_then(|v| v.as_array()) {
            for entry in arr {
                let slot = entry
                    .get("slot")
                    .and_then(|v| v.as_u64())
                    .and_then(|n| u16::try_from(n).ok())
                    .unwrap_or(u16::MAX);
                let item_id = entry
                    .get("item_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("minecraft:air")
                    .to_string();
                let count = entry
                    .get("count")
                    .and_then(|v| v.as_u64())
                    .map(|n| n.min(u8::MAX as u64) as u8)
                    .unwrap_or(0);
                let degraded = entry
                    .get("degraded")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                slots.insert(
                    slot,
                    ContainerSlotItem {
                        slot,
                        item_id,
                        count,
                        degraded,
                    },
                );
            }
        }

        Ok(Self {
            container_id,
            container_type,
            max_slots,
            authority_epoch,
            seq,
            slots,
        })
    }
}

impl ContainerDelta {
    pub fn from_databus_message(message: &serde_json::Value) -> Result<Self, ContainerSyncError> {
        let container_id = message
            .get("container_id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if container_id.is_empty() {
            return Err(ContainerSyncError::EmptyContainerId);
        }
        let authority_epoch = message
            .get("authority_epoch")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let seq = message.get("seq").and_then(|v| v.as_u64()).unwrap_or(0);

        let mut changes = Vec::new();
        if let Some(arr) = message.get("changes").and_then(|v| v.as_array()) {
            for entry in arr {
                let slot = entry
                    .get("slot")
                    .and_then(|v| v.as_u64())
                    .and_then(|n| u16::try_from(n).ok())
                    .unwrap_or(u16::MAX);
                let item_id = entry
                    .get("item_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("minecraft:air")
                    .to_string();
                let count = entry
                    .get("count")
                    .and_then(|v| v.as_u64())
                    .map(|n| n.min(u8::MAX as u64) as u8)
                    .unwrap_or(0);
                let degraded = entry
                    .get("degraded")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                changes.push(ContainerSlotItem {
                    slot,
                    item_id,
                    count,
                    degraded,
                });
            }
        }

        Ok(Self {
            container_id,
            authority_epoch,
            seq,
            changes,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mock_mapper(item_id: &str) -> (String, bool) {
        if item_id.starts_with("minecraft:") || item_id == "create:wrench" {
            (item_id.to_string(), false)
        } else {
            (FALLBACK_MISSING_MOD_ITEM.to_string(), true)
        }
    }

    fn sample_chest_snapshot(epoch: u64, seq: u64) -> ContainerSnapshot {
        let mut slots = BTreeMap::new();
        slots.insert(
            0,
            ContainerSlotItem {
                slot: 0,
                item_id: "minecraft:diamond".to_string(),
                count: 16,
                degraded: false,
            },
        );
        slots.insert(
            1,
            ContainerSlotItem {
                slot: 1,
                item_id: "unknownmod:relic".to_string(),
                count: 1,
                degraded: false,
            },
        );
        ContainerSnapshot {
            container_id: "overworld:10,64,-5".to_string(),
            container_type: ContainerType::Chest,
            max_slots: 27,
            authority_epoch: epoch,
            seq,
            slots,
        }
    }

    #[test]
    fn snapshot_maps_missing_mod_item_to_barrier_and_preserves_vanilla() {
        let mut state = ContainerSyncState::default();
        let out = state
            .apply_snapshot(sample_chest_snapshot(1, 10), mock_mapper)
            .expect("snapshot should succeed");

        assert_eq!(out.slots.len(), 2);
        assert_eq!(out.slots[&0].item_id, "minecraft:diamond");
        assert!(!out.slots[&0].degraded);
        assert_eq!(out.slots[&1].item_id, FALLBACK_MISSING_MOD_ITEM);
        assert!(out.slots[&1].degraded);
        assert_eq!(state.open_container_count(), 1);
    }

    #[test]
    fn delta_updates_and_clears_slots_and_rejects_replay() {
        let mut state = ContainerSyncState::default();
        state
            .apply_snapshot(sample_chest_snapshot(1, 10), mock_mapper)
            .unwrap();

        let delta = ContainerDelta {
            container_id: "overworld:10,64,-5".to_string(),
            authority_epoch: 1,
            seq: 11,
            changes: vec![
                ContainerSlotItem {
                    slot: 0,
                    item_id: "minecraft:air".to_string(),
                    count: 0,
                    degraded: false,
                },
                ContainerSlotItem {
                    slot: 2,
                    item_id: "minecraft:iron_ingot".to_string(),
                    count: 32,
                    degraded: false,
                },
            ],
        };
        state.apply_delta(delta.clone(), mock_mapper).unwrap();

        let slots = state.get_open_slots("overworld:10,64,-5").unwrap();
        assert!(!slots.contains_key(&0));
        assert_eq!(slots[&2].item_id, "minecraft:iron_ingot");
        assert_eq!(slots[&2].count, 32);

        // Replay of seq=11 must be rejected (anti-dupe).
        assert_eq!(
            state.apply_delta(delta, mock_mapper),
            Err(ContainerSyncError::ReplayOrOutOfOrderSeq {
                incoming: 11,
                last: 11
            })
        );
    }

    #[test]
    fn close_container_blocks_late_delta_and_stale_reopen_anti_dupe() {
        let mut state = ContainerSyncState::default();
        state
            .apply_snapshot(sample_chest_snapshot(1, 10), mock_mapper)
            .unwrap();
        state
            .close_container("overworld:10,64,-5", 1, 12)
            .unwrap();
        assert_eq!(state.open_container_count(), 0);

        // Late delta after close must fail closed.
        let late_delta = ContainerDelta {
            container_id: "overworld:10,64,-5".to_string(),
            authority_epoch: 1,
            seq: 13,
            changes: vec![ContainerSlotItem {
                slot: 0,
                item_id: "minecraft:diamond".to_string(),
                count: 64,
                degraded: false,
            }],
        };
        assert_eq!(
            state.apply_delta(late_delta, mock_mapper),
            Err(ContainerSyncError::ContainerNotOpen)
        );

        // Re-open with seq <= close watermark (12) must be rejected.
        assert_eq!(
            state.apply_snapshot(sample_chest_snapshot(1, 12), mock_mapper),
            Err(ContainerSyncError::ReplayOrOutOfOrderSeq {
                incoming: 12,
                last: 12
            })
        );

        // Re-open with seq > 12 succeeds cleanly.
        assert!(state
            .apply_snapshot(sample_chest_snapshot(1, 13), mock_mapper)
            .is_ok());
    }

    #[test]
    fn delta_is_atomic_when_any_slot_out_of_range() {
        let mut state = ContainerSyncState::default();
        state
            .apply_snapshot(sample_chest_snapshot(1, 10), mock_mapper)
            .unwrap();

        let bad_delta = ContainerDelta {
            container_id: "overworld:10,64,-5".to_string(),
            authority_epoch: 1,
            seq: 11,
            changes: vec![
                ContainerSlotItem {
                    slot: 0,
                    item_id: "minecraft:gold_ingot".to_string(),
                    count: 64,
                    degraded: false,
                },
                ContainerSlotItem {
                    slot: 99,
                    item_id: "minecraft:emerald".to_string(),
                    count: 1,
                    degraded: false,
                },
            ],
        };
        assert_eq!(
            state.apply_delta(bad_delta, mock_mapper),
            Err(ContainerSyncError::SlotOutOfRange {
                slot: 99,
                max_slots: 27
            })
        );
        // Slot 0 must remain untouched (minecraft:diamond x16).
        let slots = state.get_open_slots("overworld:10,64,-5").unwrap();
        assert_eq!(slots[&0].item_id, "minecraft:diamond");
        assert_eq!(slots[&0].count, 16);
    }

    #[test]
    fn epoch_advancement_and_disconnect_reset_clear_stale_containers() {
        let mut state = ContainerSyncState::default();
        state
            .apply_snapshot(sample_chest_snapshot(2, 5), mock_mapper)
            .unwrap();

        // Stale epoch rejected.
        assert_eq!(
            state.apply_snapshot(sample_chest_snapshot(1, 99), mock_mapper),
            Err(ContainerSyncError::StaleEpoch {
                incoming: 1,
                current: 2
            })
        );

        // Higher epoch clears old containers and accepts fresh seq=1.
        let mut furnace = sample_chest_snapshot(3, 1);
        furnace.container_id = "overworld:1,64,1".to_string();
        furnace.container_type = ContainerType::Furnace;
        furnace.max_slots = 3;
        state.apply_snapshot(furnace, mock_mapper).unwrap();
        assert_eq!(state.open_container_count(), 1);
        assert!(state.get_open_slots("overworld:10,64,-5").is_none());
        assert!(state.get_open_slots("overworld:1,64,1").is_some());

        // Disconnect / player_leave reset clears everything.
        state.reset();
        assert_eq!(state.open_container_count(), 0);
    }

    #[test]
    fn client_container_mutation_gate_is_fail_closed() {
        assert!(!REAL_CROSS_PROCESS_CONTAINER_MUTATION_ENABLED);
        assert_eq!(
            ContainerSyncState::attempt_client_container_mutation(),
            Err(ContainerSyncError::MutationRejected(
                "real_cross_process_container_mutation_disabled"
            ))
        );
    }

    #[test]
    fn reset_clears_authority_epoch_so_new_session_epoch_one_succeeds() {
        let mut state = ContainerSyncState::default();
        state
            .apply_snapshot(sample_chest_snapshot(4, 10), mock_mapper)
            .unwrap();
        assert_eq!(state.authority_epoch(), 4);

        state.reset();
        assert_eq!(state.authority_epoch(), 0);
        assert_eq!(state.open_container_count(), 0);

        // New session starting from epoch=1, seq=1 must succeed after reset.
        state
            .apply_snapshot(sample_chest_snapshot(1, 1), mock_mapper)
            .expect("new session epoch=1 should succeed after reset");
        assert_eq!(state.authority_epoch(), 1);
        assert_eq!(state.open_container_count(), 1);
    }

    #[test]
    fn out_of_order_or_zero_close_does_not_close_reopened_container() {
        let mut state = ContainerSyncState::default();
        // Open at seq=8, close at seq=9, reopen at seq=10.
        state
            .apply_snapshot(sample_chest_snapshot(1, 8), mock_mapper)
            .unwrap();
        state
            .close_container("overworld:10,64,-5", 1, 9)
            .unwrap();
        state
            .apply_snapshot(sample_chest_snapshot(1, 10), mock_mapper)
            .unwrap();

        // Zero seq close rejected.
        assert_eq!(
            state.close_container("overworld:10,64,-5", 1, 0),
            Err(ContainerSyncError::ReplayOrOutOfOrderSeq {
                incoming: 0,
                last: 0
            })
        );
        // Late/replayed close(seq=9) must NOT close the reopened seq=10 container.
        assert_eq!(
            state.close_container("overworld:10,64,-5", 1, 9),
            Err(ContainerSyncError::ReplayOrOutOfOrderSeq {
                incoming: 9,
                last: 10
            })
        );
        assert_eq!(state.open_container_count(), 1);

        // Subsequent delta(seq=11) on the reopened container still succeeds.
        let delta = ContainerDelta {
            container_id: "overworld:10,64,-5".to_string(),
            authority_epoch: 1,
            seq: 11,
            changes: vec![ContainerSlotItem {
                slot: 3,
                item_id: "minecraft:torch".to_string(),
                count: 8,
                degraded: false,
            }],
        };
        assert!(state.apply_delta(delta, mock_mapper).is_ok());
    }
}
