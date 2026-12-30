//! P2 Read-Only Mechanical GUI Mirror.
//!
//! Synchronizes authoritative Fabric mechanical probe/state snapshots
//! (RPM, stress, capacity, overstressed flag, recipe progress, structure/block ID)
//! into a NeoForge-side render/state model while keeping strict backwards compatibility
//! with existing `mechanical_probe` and `mechanical_state` DataBus messages.
//!
//! Security invariant: read-only mirror only.
//! `REAL_CROSS_PROCESS_MECH_EXEC=DISABLED` — no cross-process mechanical mutations
//! are ever dispatched through this module.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Mirrors the safety gate in `window_orchestrator::mechanical_automation`.
pub const REAL_CROSS_PROCESS_MECH_EXEC_ENABLED: bool = false;

/// Origin / health state of the mirrored mechanical data.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MechanicalMirrorSource {
    /// No probe or state has been received yet, or the session was reset.
    Offline,
    /// Authoritative live data received from Fabric `KineticBlockEntity`.
    Live,
    /// `create_runtime_present=false`: degraded read-only fallback without live Create runtime.
    Degraded,
    /// Explicit synthetic/mock snapshot used when Create runtime is unavailable.
    Mock,
}

/// Reason a snapshot was rejected by epoch/sequence/validation guards.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MirrorRejectReason {
    StaleEpoch { incoming: u64, current: u64 },
    OutOfOrderSeq { incoming: u64, last_applied: u64 },
    DuplicateSeq { seq: u64 },
    EmptyStructureId,
    MutationRejected,
}

/// Normalized, backwards-compatible mechanical snapshot synced over DataBus.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MechanicalGuiSnapshot {
    pub structure_id: String,
    #[serde(default = "default_block_id")]
    pub block_id: String,
    pub rpm: f64,
    pub stress_su: f64,
    pub capacity_su: f64,
    pub overstressed: bool,
    /// Recipe or process progress percentage, clamped to `0.0..=100.0`.
    #[serde(default)]
    pub recipe_progress_pct: f64,
    #[serde(default)]
    pub authority_epoch: u64,
    #[serde(default)]
    pub seq: u64,
    #[serde(default)]
    pub create_runtime_present: bool,
    #[serde(default = "default_source")]
    pub source: MechanicalMirrorSource,
    #[serde(default)]
    pub degraded_reason: Option<String>,
    /// Always `true`; this mirror never permits write-back into Fabric world state.
    #[serde(default = "default_true")]
    pub read_only_to_fabric_world: bool,
}

fn default_block_id() -> String {
    "create:kinetic_unknown".to_string()
}

fn default_source() -> MechanicalMirrorSource {
    MechanicalMirrorSource::Live
}

fn default_true() -> bool {
    true
}

fn sanitize_non_negative(v: f64) -> f64 {
    if v.is_finite() && v >= 0.0 {
        v
    } else {
        0.0
    }
}

fn sanitize_finite(v: f64) -> f64 {
    if v.is_finite() {
        v
    } else {
        0.0
    }
}

fn clamp_progress(v: f64) -> f64 {
    if !v.is_finite() {
        return 0.0;
    }
    v.clamp(0.0, 100.0)
}

impl MechanicalGuiSnapshot {
    /// Parses a legacy or extended DataBus `mechanical_state` JSON payload.
    /// Missing optional fields (`block_id`, `recipe_progress_pct`, `seq`, `authority_epoch`)
    /// fall back to safe defaults so existing agents continue to work unchanged.
    pub fn from_databus_mechanical_state(msg: &Value) -> Result<Self, MirrorRejectReason> {
        let structure_id = msg
            .get("structure_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("")
            .to_string();
        if structure_id.is_empty() {
            return Err(MirrorRejectReason::EmptyStructureId);
        }

        let block_id = msg
            .get("block_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .unwrap_or_else(default_block_id);

        let rpm = sanitize_finite(msg.get("rpm").and_then(Value::as_f64).unwrap_or(0.0));
        let stress_su = sanitize_non_negative(
            msg.get("stress_su").and_then(Value::as_f64).unwrap_or(0.0),
        );
        let capacity_su = sanitize_non_negative(
            msg.get("capacity_su").and_then(Value::as_f64).unwrap_or(0.0),
        );
        let overstressed = msg
            .get("overstressed")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let recipe_progress_pct = clamp_progress(
            msg.get("recipe_progress_pct")
                .and_then(Value::as_f64)
                .unwrap_or(0.0),
        );
        let authority_epoch = msg
            .get("authority_epoch")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let seq = msg.get("seq").and_then(Value::as_u64).unwrap_or(0);

        Ok(Self {
            structure_id,
            block_id,
            rpm,
            stress_su,
            capacity_su,
            overstressed,
            recipe_progress_pct,
            authority_epoch,
            seq,
            create_runtime_present: true,
            source: MechanicalMirrorSource::Live,
            degraded_reason: None,
            read_only_to_fabric_world: true,
        })
    }

    /// Creates a degraded/mock snapshot for environments where `create_runtime_present=false`.
    pub fn degraded_mock(authority_epoch: u64, seq: u64, reason: impl Into<String>) -> Self {
        Self {
            structure_id: "mock:create_unavailable".to_string(),
            block_id: "minecraft:barrier".to_string(),
            rpm: 0.0,
            stress_su: 0.0,
            capacity_su: 0.0,
            overstressed: false,
            recipe_progress_pct: 0.0,
            authority_epoch,
            seq,
            create_runtime_present: false,
            source: MechanicalMirrorSource::Mock,
            degraded_reason: Some(reason.into()),
            read_only_to_fabric_world: true,
        }
    }

    /// Stress utilization ratio in `[0.0, f64::MAX)`. Returns `0.0` when capacity is `0`.
    pub fn stress_ratio(&self) -> f64 {
        if self.capacity_su <= 0.0 {
            0.0
        } else {
            self.stress_su / self.capacity_su
        }
    }

    /// Encodes a backwards-compatible DataBus `mechanical_state` JSON payload.
    pub fn to_databus_payload(&self) -> Value {
        serde_json::json!({
            "type": "mechanical_state",
            "broadcast": true,
            "loader": "fabric",
            "authority_epoch": self.authority_epoch,
            "structure_id": self.structure_id,
            "block_id": self.block_id,
            "rpm": self.rpm,
            "stress_su": self.stress_su,
            "capacity_su": self.capacity_su,
            "overstressed": self.overstressed,
            "recipe_progress_pct": self.recipe_progress_pct,
            "seq": self.seq,
            "create_runtime_present": self.create_runtime_present,
            "source": self.source,
            "degraded_reason": self.degraded_reason,
            "read_only_to_fabric_world": true,
        })
    }
}

/// High-level render state consumed by the NeoForge GUI mirror / HUD overlay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MechanicalRenderStatus {
    Offline,
    Degraded,
    Normal,
    Overstressed,
}

/// Immutable view-model ready for NeoForge GUI / Overlay rendering.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MechanicalRenderState {
    pub status: MechanicalRenderStatus,
    pub source: MechanicalMirrorSource,
    pub title: String,
    pub detail_line: String,
    pub progress_pct: f64,
    pub overstressed: bool,
    pub read_only_badge: &'static str,
    pub read_only_to_fabric_world: bool,
}

/// Stateful mirror tracker enforcing epoch monotonicity and sequence replay protection.
#[derive(Debug, Clone)]
pub struct MechanicalGuiMirrorState {
    pub authority_epoch: u64,
    pub last_seq: u64,
    pub has_seq: bool,
    pub create_runtime_present: Option<bool>,
    pub latest_snapshot: Option<MechanicalGuiSnapshot>,
    pub accepted_count: u64,
    pub rejected_count: u64,
}

impl Default for MechanicalGuiMirrorState {
    fn default() -> Self {
        Self::new()
    }
}

impl MechanicalGuiMirrorState {
    pub fn new() -> Self {
        Self {
            authority_epoch: 0,
            last_seq: 0,
            has_seq: false,
            create_runtime_present: None,
            latest_snapshot: None,
            accepted_count: 0,
            rejected_count: 0,
        }
    }

    /// Resets cached mirror state on disconnect / `player_leave` / reconnect.
    pub fn reset(&mut self) {
        *self = Self::new();
    }

    /// Handles a `mechanical_probe` message (`create_runtime_present`).
    pub fn apply_probe(&mut self, create_runtime_present: bool, authority_epoch: u64) {
        if authority_epoch < self.authority_epoch {
            self.rejected_count = self.rejected_count.saturating_add(1);
            return;
        }
        if authority_epoch > self.authority_epoch {
            self.authority_epoch = authority_epoch;
            self.last_seq = 0;
            self.has_seq = false;
        }
        self.create_runtime_present = Some(create_runtime_present);
        if !create_runtime_present {
            self.latest_snapshot = Some(MechanicalGuiSnapshot::degraded_mock(
                self.authority_epoch,
                self.last_seq,
                "create_runtime_present=false",
            ));
        } else if self.latest_snapshot.as_ref().is_some_and(|s| {
            !s.create_runtime_present
                || matches!(
                    s.source,
                    MechanicalMirrorSource::Mock | MechanicalMirrorSource::Degraded
                )
        }) {
            // Clear stale Mock/Degraded snapshot when a positive Create runtime probe arrives.
            self.latest_snapshot = None;
        }
    }

    /// Applies an incoming snapshot with strict epoch and sequence validation.
    pub fn apply_snapshot(
        &mut self,
        mut snapshot: MechanicalGuiSnapshot,
    ) -> Result<(), MirrorRejectReason> {
        if snapshot.structure_id.trim().is_empty() {
            self.rejected_count = self.rejected_count.saturating_add(1);
            return Err(MirrorRejectReason::EmptyStructureId);
        }
        if snapshot.authority_epoch < self.authority_epoch {
            self.rejected_count = self.rejected_count.saturating_add(1);
            return Err(MirrorRejectReason::StaleEpoch {
                incoming: snapshot.authority_epoch,
                current: self.authority_epoch,
            });
        }
        if snapshot.authority_epoch > self.authority_epoch {
            self.authority_epoch = snapshot.authority_epoch;
            self.last_seq = 0;
            self.has_seq = false;
        } else if self.has_seq && snapshot.seq > 0 {
            if snapshot.seq == self.last_seq {
                self.rejected_count = self.rejected_count.saturating_add(1);
                return Err(MirrorRejectReason::DuplicateSeq { seq: snapshot.seq });
            }
            if snapshot.seq < self.last_seq {
                self.rejected_count = self.rejected_count.saturating_add(1);
                return Err(MirrorRejectReason::OutOfOrderSeq {
                    incoming: snapshot.seq,
                    last_applied: self.last_seq,
                });
            }
        }

        // Enforce read-only invariant regardless of incoming payload.
        snapshot.read_only_to_fabric_world = true;
        snapshot.recipe_progress_pct = clamp_progress(snapshot.recipe_progress_pct);

        if snapshot.seq > 0 {
            self.last_seq = snapshot.seq;
            self.has_seq = true;
        }
        self.create_runtime_present = Some(snapshot.create_runtime_present);
        self.latest_snapshot = Some(snapshot);
        self.accepted_count = self.accepted_count.saturating_add(1);
        Ok(())
    }

    /// Explicitly rejects any cross-process mechanical control mutation request.
    pub fn attempt_control_mutation(&self, _action: &str) -> Result<(), MirrorRejectReason> {
        debug_assert!(!REAL_CROSS_PROCESS_MECH_EXEC_ENABLED);
        Err(MirrorRejectReason::MutationRejected)
    }

    /// Converts the current mirror state into a NeoForge GUI/Overlay render view-model.
    pub fn to_render_state(&self) -> MechanicalRenderState {
        let Some(snap) = &self.latest_snapshot else {
            if self.create_runtime_present == Some(true) {
                return MechanicalRenderState {
                    status: MechanicalRenderStatus::Normal,
                    source: MechanicalMirrorSource::Live,
                    title: "Create: ON (Idle)".to_string(),
                    detail_line: "Ready — place a Create kinetic block nearby".to_string(),
                    progress_pct: 0.0,
                    overstressed: false,
                    read_only_badge: "READ-ONLY",
                    read_only_to_fabric_world: true,
                };
            }
            return MechanicalRenderState {
                status: MechanicalRenderStatus::Offline,
                source: MechanicalMirrorSource::Offline,
                title: "Create Mirror: Offline".to_string(),
                detail_line: "Waiting for Fabric mechanical probe".to_string(),
                progress_pct: 0.0,
                overstressed: false,
                read_only_badge: "READ-ONLY",
                read_only_to_fabric_world: true,
            };
        };

        let status = if !snap.create_runtime_present
            || matches!(
                snap.source,
                MechanicalMirrorSource::Degraded | MechanicalMirrorSource::Mock
            )
        {
            MechanicalRenderStatus::Degraded
        } else if snap.overstressed {
            MechanicalRenderStatus::Overstressed
        } else {
            MechanicalRenderStatus::Normal
        };

        let title = match status {
            MechanicalRenderStatus::Offline => "Create Mirror: Offline".to_string(),
            MechanicalRenderStatus::Degraded => "Create Mirror: Degraded (Mock)".to_string(),
            MechanicalRenderStatus::Normal => format!("Create: {}", snap.structure_id),
            MechanicalRenderStatus::Overstressed => {
                format!("Create: {} [OVERSTRESSED]", snap.structure_id)
            }
        };

        let detail_line = match status {
            MechanicalRenderStatus::Degraded => snap
                .degraded_reason
                .clone()
                .unwrap_or_else(|| "create_runtime_present=false".to_string()),
            _ => format!(
                "{} | {:.0}RPM {:.0}/{:.0}SU | {:.0}%",
                snap.block_id, snap.rpm, snap.stress_su, snap.capacity_su, snap.recipe_progress_pct
            ),
        };

        MechanicalRenderState {
            status,
            source: snap.source,
            title,
            detail_line,
            progress_pct: snap.recipe_progress_pct,
            overstressed: snap.overstressed,
            read_only_badge: "READ-ONLY",
            read_only_to_fabric_world: true,
        }
    }

    /// Compact single-line HUD summary compatible with `data_bus::live_hud_summary()`.
    pub fn to_hud_summary(&self) -> String {
        let rs = self.to_render_state();
        match rs.status {
            MechanicalRenderStatus::Offline => "Create: ...".to_string(),
            MechanicalRenderStatus::Degraded => "Create: OFF (Mock)".to_string(),
            MechanicalRenderStatus::Normal => {
                if let Some(snap) = &self.latest_snapshot {
                    format!(
                        "Create: {} {:.0}RPM {:.0}/{:.0}SU {:.0}%",
                        snap.structure_id,
                        snap.rpm,
                        snap.stress_su,
                        snap.capacity_su,
                        snap.recipe_progress_pct
                    )
                } else {
                    "Create: ON (idle)".to_string()
                }
            }
            MechanicalRenderStatus::Overstressed => {
                let snap = self.latest_snapshot.as_ref().unwrap();
                format!(
                    "Create: {} {:.0}RPM {:.0}/{:.0}SU OVER",
                    snap.structure_id, snap.rpm, snap.stress_su, snap.capacity_su
                )
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_legacy_mechanical_state_payload_with_defaults() {
        let legacy = serde_json::json!({
            "type": "mechanical_state",
            "structure_id": "create@10,64,-4",
            "rpm": 32.0,
            "stress_su": 128.0,
            "capacity_su": 256.0,
            "overstressed": false
        });
        let snap = MechanicalGuiSnapshot::from_databus_mechanical_state(&legacy).unwrap();
        assert_eq!(snap.structure_id, "create@10,64,-4");
        assert_eq!(snap.block_id, "create:kinetic_unknown");
        assert_eq!(snap.recipe_progress_pct, 0.0);
        assert_eq!(snap.authority_epoch, 0);
        assert_eq!(snap.seq, 0);
        assert!(snap.create_runtime_present);
        assert_eq!(snap.source, MechanicalMirrorSource::Live);
        assert!(snap.read_only_to_fabric_world);
        assert!((snap.stress_ratio() - 0.5).abs() < 1e-6);
    }

    #[test]
    fn parses_extended_fields_and_clamps_invalid_numbers() {
        let extended = serde_json::json!({
            "type": "mechanical_state",
            "authority_epoch": 3,
            "seq": 42,
            "structure_id": "create@0,70,0",
            "block_id": "create:mechanical_press",
            "rpm": -64.5,
            "stress_su": -10.0,
            "capacity_su": 512.0,
            "overstressed": true,
            "recipe_progress_pct": 145.0
        });
        let snap = MechanicalGuiSnapshot::from_databus_mechanical_state(&extended).unwrap();
        assert_eq!(snap.block_id, "create:mechanical_press");
        assert_eq!(snap.rpm, -64.5);
        assert_eq!(snap.stress_su, 0.0);
        assert_eq!(snap.recipe_progress_pct, 100.0);
        assert!(snap.overstressed);
        assert_eq!(snap.authority_epoch, 3);
        assert_eq!(snap.seq, 42);
    }

    #[test]
    fn rejects_empty_structure_id() {
        let bad = serde_json::json!({
            "type": "mechanical_state",
            "structure_id": "   "
        });
        assert_eq!(
            MechanicalGuiSnapshot::from_databus_mechanical_state(&bad),
            Err(MirrorRejectReason::EmptyStructureId)
        );
    }

    #[test]
    fn degraded_mock_state_when_create_runtime_absent() {
        let mut mirror = MechanicalGuiMirrorState::new();
        assert_eq!(mirror.to_render_state().status, MechanicalRenderStatus::Offline);
        assert_eq!(mirror.to_hud_summary(), "Create: ...");

        mirror.apply_probe(false, 2);
        let rs = mirror.to_render_state();
        assert_eq!(rs.status, MechanicalRenderStatus::Degraded);
        assert_eq!(rs.source, MechanicalMirrorSource::Mock);
        assert!(rs.read_only_to_fabric_world);
        assert_eq!(rs.read_only_badge, "READ-ONLY");
        assert_eq!(mirror.to_hud_summary(), "Create: OFF (Mock)");

        // Positive probe from NeoForge clears the previous Mock snapshot into Normal/Idle.
        mirror.apply_probe(true, 2);
        let rs_on = mirror.to_render_state();
        assert_eq!(rs_on.status, MechanicalRenderStatus::Normal);
        assert_eq!(rs_on.source, MechanicalMirrorSource::Live);
        assert_eq!(mirror.to_hud_summary(), "Create: ON (idle)");
    }

    #[test]
    fn enforces_epoch_and_sequence_monotonicity() {
        let mut mirror = MechanicalGuiMirrorState::new();
        let make = |epoch: u64, seq: u64, over: bool| MechanicalGuiSnapshot {
            structure_id: "create@1,2,3".to_string(),
            block_id: "create:millstone".to_string(),
            rpm: 64.0,
            stress_su: 200.0,
            capacity_su: 256.0,
            overstressed: over,
            recipe_progress_pct: 50.0,
            authority_epoch: epoch,
            seq,
            create_runtime_present: true,
            source: MechanicalMirrorSource::Live,
            degraded_reason: None,
            read_only_to_fabric_world: true,
        };

        assert!(mirror.apply_snapshot(make(2, 10, false)).is_ok());
        assert_eq!(mirror.accepted_count, 1);

        // Duplicate seq rejected
        assert_eq!(
            mirror.apply_snapshot(make(2, 10, false)),
            Err(MirrorRejectReason::DuplicateSeq { seq: 10 })
        );
        // Out-of-order seq rejected
        assert_eq!(
            mirror.apply_snapshot(make(2, 9, false)),
            Err(MirrorRejectReason::OutOfOrderSeq {
                incoming: 9,
                last_applied: 10
            })
        );
        // Stale epoch rejected
        assert_eq!(
            mirror.apply_snapshot(make(1, 99, false)),
            Err(MirrorRejectReason::StaleEpoch {
                incoming: 1,
                current: 2
            })
        );
        // Newer epoch resets seq window
        assert!(mirror.apply_snapshot(make(3, 1, true)).is_ok());
        assert_eq!(mirror.authority_epoch, 3);
        assert_eq!(mirror.last_seq, 1);
        assert_eq!(mirror.accepted_count, 2);
        assert_eq!(mirror.rejected_count, 3);
        assert_eq!(
            mirror.to_render_state().status,
            MechanicalRenderStatus::Overstressed
        );
        assert!(mirror.to_hud_summary().contains("OVER"));
    }

    #[test]
    fn read_only_invariant_blocks_cross_process_mutation() {
        assert!(!REAL_CROSS_PROCESS_MECH_EXEC_ENABLED);
        let mirror = MechanicalGuiMirrorState::new();
        assert_eq!(
            mirror.attempt_control_mutation("set_target_rpm"),
            Err(MirrorRejectReason::MutationRejected)
        );
    }

    #[test]
    fn reset_clears_state_on_disconnect() {
        let mut mirror = MechanicalGuiMirrorState::new();
        mirror.apply_probe(false, 5);
        assert_eq!(mirror.to_render_state().status, MechanicalRenderStatus::Degraded);
        mirror.reset();
        assert_eq!(mirror.authority_epoch, 0);
        assert_eq!(mirror.last_seq, 0);
        assert_eq!(mirror.to_render_state().status, MechanicalRenderStatus::Offline);
    }
}
