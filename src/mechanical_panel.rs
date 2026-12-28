//! P2 Read-Only NeoForge In-Game Mechanical GUI Panel View-Model.
//!
//! Formats authoritative mirrored Fabric mechanical state (`MechanicalGuiMirrorState`)
//! into structured, read-only panel text and JSON payloads suitable for direct
//! rendering inside the Swift AppKit Overlay (`set_text` / `set_visible`) or HUD.
//!
//! Security invariant:
//! - Strictly read-only (`badge = "READ-ONLY"`, `read_only_to_fabric_world = true`).
//! - `REAL_CROSS_PROCESS_MECH_EXEC_ENABLED` remains `false`.

use crate::mechanical_gui_mirror::{
    MechanicalGuiMirrorState, MechanicalGuiSnapshot, MechanicalMirrorSource, MechanicalRenderState,
    MechanicalRenderStatus, REAL_CROSS_PROCESS_MECH_EXEC_ENABLED,
};
use serde::{Deserialize, Serialize};

pub const PANEL_READ_ONLY_BADGE: &str = "READ-ONLY";
const PROGRESS_BAR_WIDTH: usize = 10;

/// UI toggle state controlling whether the mechanical overlay panel is visible and expanded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MechanicalPanelState {
    pub visible: bool,
    pub expanded: bool,
}

impl Default for MechanicalPanelState {
    fn default() -> Self {
        Self::default_expanded()
    }
}

impl MechanicalPanelState {
    pub fn default_expanded() -> Self {
        Self {
            visible: true,
            expanded: true,
        }
    }

    pub fn default_collapsed() -> Self {
        Self {
            visible: true,
            expanded: false,
        }
    }

    /// Toggles panel visibility and returns the new `visible` state.
    pub fn toggle_visible(&mut self) -> bool {
        self.visible = !self.visible;
        self.visible
    }

    /// Toggles panel expansion (full card vs compact line) and returns the new `expanded` state.
    pub fn toggle_expanded(&mut self) -> bool {
        self.expanded = !self.expanded;
        self.expanded
    }

    pub fn set_visible(&mut self, visible: bool) {
        self.visible = visible;
    }

    pub fn set_expanded(&mut self, expanded: bool) {
        self.expanded = expanded;
    }
}

/// Structured, immutable read-only view-model ready for Swift Overlay or HUD rendering.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MechanicalPanelViewModel {
    pub badge: String,
    pub read_only_to_fabric_world: bool,
    pub status: MechanicalRenderStatus,
    pub source: MechanicalMirrorSource,
    pub visible: bool,
    pub expanded: bool,
    pub header: String,
    pub lines: Vec<String>,
    pub compact_text: String,
    pub overlay_text: String,
    pub progress_pct: f64,
    pub overstressed: bool,
}

fn format_progress_bar(pct: f64) -> String {
    let clamped = if pct.is_finite() {
        pct.clamp(0.0, 100.0)
    } else {
        0.0
    };
    let filled = ((clamped / 100.0) * PROGRESS_BAR_WIDTH as f64).round() as usize;
    let filled = filled.min(PROGRESS_BAR_WIDTH);
    let empty = PROGRESS_BAR_WIDTH - filled;
    format!(
        "[{}{}] {:.0}%",
        "#".repeat(filled),
        "-".repeat(empty),
        clamped
    )
}

/// Builds a read-only panel view-model from the live mirror state and UI toggle state.
pub fn build_panel_view_model(
    mirror: &MechanicalGuiMirrorState,
    panel_state: &MechanicalPanelState,
) -> MechanicalPanelViewModel {
    let rs = mirror.to_render_state();
    build_panel_from_render_state(&rs, mirror.latest_snapshot.as_ref(), panel_state)
}

/// Builds a read-only panel view-model from a pre-computed `MechanicalRenderState`
/// and optional snapshot.
pub fn build_panel_from_render_state(
    rs: &MechanicalRenderState,
    snapshot: Option<&MechanicalGuiSnapshot>,
    panel_state: &MechanicalPanelState,
) -> MechanicalPanelViewModel {
    debug_assert!(!REAL_CROSS_PROCESS_MECH_EXEC_ENABLED);

    let progress_pct = if rs.progress_pct.is_finite() {
        rs.progress_pct.clamp(0.0, 100.0)
    } else {
        0.0
    };

    let header = match rs.status {
        MechanicalRenderStatus::Offline => format!("[{}] Create: Offline", PANEL_READ_ONLY_BADGE),
        MechanicalRenderStatus::Degraded => {
            format!("[{}] Create: OFF (Mock)", PANEL_READ_ONLY_BADGE)
        }
        MechanicalRenderStatus::Normal => {
            format!("[{}] {}", PANEL_READ_ONLY_BADGE, rs.title)
        }
        MechanicalRenderStatus::Overstressed => {
            format!("[{}] {}", PANEL_READ_ONLY_BADGE, rs.title)
        }
    };

    let compact_text = match rs.status {
        MechanicalRenderStatus::Offline => {
            format!("[{}] Create: ...", PANEL_READ_ONLY_BADGE)
        }
        MechanicalRenderStatus::Degraded => {
            format!("[{}] Create: OFF (Mock)", PANEL_READ_ONLY_BADGE)
        }
        MechanicalRenderStatus::Normal => {
            if let Some(snap) = snapshot {
                format!(
                    "[{}] Create: {} {:.0}RPM {:.0}/{:.0}SU {:.0}%",
                    PANEL_READ_ONLY_BADGE,
                    snap.structure_id,
                    snap.rpm,
                    snap.stress_su,
                    snap.capacity_su,
                    progress_pct
                )
            } else {
                format!("[{}] {} | {}", PANEL_READ_ONLY_BADGE, rs.title, rs.detail_line)
            }
        }
        MechanicalRenderStatus::Overstressed => {
            if let Some(snap) = snapshot {
                format!(
                    "[{}] Create: {} {:.0}RPM {:.0}/{:.0}SU OVER",
                    PANEL_READ_ONLY_BADGE,
                    snap.structure_id,
                    snap.rpm,
                    snap.stress_su,
                    snap.capacity_su
                )
            } else {
                format!("[{}] {} [OVER]", PANEL_READ_ONLY_BADGE, rs.title)
            }
        }
    };

    let mut lines = Vec::new();
    match rs.status {
        MechanicalRenderStatus::Offline => {
            lines.push("Status: Waiting for Fabric mechanical probe".to_string());
        }
        MechanicalRenderStatus::Degraded => {
            lines.push("Status: Degraded (Create: OFF / Mock)".to_string());
            lines.push(format!("Reason: {}", rs.detail_line));
        }
        MechanicalRenderStatus::Normal | MechanicalRenderStatus::Overstressed => {
            if let Some(snap) = snapshot {
                lines.push(format!("Block: {}", snap.block_id));
                lines.push(format!("Speed: {:.1} RPM", snap.rpm));
                lines.push(format!(
                    "Stress: {:.0} / {:.0} SU ({:.0}%)",
                    snap.stress_su,
                    snap.capacity_su,
                    snap.stress_ratio() * 100.0
                ));
                lines.push(format!(
                    "State: {}",
                    if snap.overstressed {
                        "OVERSTRESSED"
                    } else {
                        "NORMAL"
                    }
                ));
                lines.push(format!("Recipe: {}", format_progress_bar(progress_pct)));
            } else {
                lines.push(rs.detail_line.clone());
                lines.push(format!("Recipe: {}", format_progress_bar(progress_pct)));
            }
        }
    }

    let overlay_text = if !panel_state.visible {
        String::new()
    } else if panel_state.expanded {
        let mut all = Vec::with_capacity(lines.len() + 1);
        all.push(header.clone());
        all.extend(lines.iter().cloned());
        all.join("\n")
    } else {
        compact_text.clone()
    };

    MechanicalPanelViewModel {
        badge: PANEL_READ_ONLY_BADGE.to_string(),
        read_only_to_fabric_world: true,
        status: rs.status.clone(),
        source: rs.source,
        visible: panel_state.visible,
        expanded: panel_state.expanded,
        header,
        lines,
        compact_text,
        overlay_text,
        progress_pct,
        overstressed: rs.overstressed,
    }
}

/// Returns the formatted text string ready for Swift Overlay `set_text`.
pub fn format_panel_text(vm: &MechanicalPanelViewModel) -> String {
    vm.overlay_text.clone()
}

/// Serializes the panel view-model as a structured JSON string.
pub fn format_panel_json(vm: &MechanicalPanelViewModel) -> String {
    serde_json::to_string(vm).unwrap_or_else(|_| "{}".to_string())
}

/// Builds a compact JSON payload suitable for Overlay / HUD telemetry consumers.
pub fn format_overlay_payload(vm: &MechanicalPanelViewModel) -> serde_json::Value {
    serde_json::json!({
        "badge": PANEL_READ_ONLY_BADGE,
        "read_only": true,
        "read_only_to_fabric_world": true,
        "real_cross_process_mech_exec_enabled": REAL_CROSS_PROCESS_MECH_EXEC_ENABLED,
        "visible": vm.visible,
        "expanded": vm.expanded,
        "status": vm.status,
        "source": vm.source,
        "header": vm.header,
        "text": vm.overlay_text,
        "compact_text": vm.compact_text,
        "progress_pct": vm.progress_pct,
        "overstressed": vm.overstressed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mechanical_gui_mirror::MechanicalGuiMirrorState;

    fn sample_live_snapshot(overstressed: bool, progress: f64) -> MechanicalGuiSnapshot {
        MechanicalGuiSnapshot {
            structure_id: "create@10,64,-4".to_string(),
            block_id: "create:mechanical_press".to_string(),
            rpm: 64.0,
            stress_su: if overstressed { 320.0 } else { 128.0 },
            capacity_su: 256.0,
            overstressed,
            recipe_progress_pct: progress,
            authority_epoch: 1,
            seq: 1,
            create_runtime_present: true,
            source: MechanicalMirrorSource::Live,
            degraded_reason: None,
            read_only_to_fabric_world: true,
        }
    }

    #[test]
    fn offline_panel_contains_read_only_badge() {
        let mirror = MechanicalGuiMirrorState::new();
        let state = MechanicalPanelState::default_expanded();
        let vm = build_panel_view_model(&mirror, &state);
        assert_eq!(vm.badge, "READ-ONLY");
        assert!(vm.read_only_to_fabric_world);
        assert_eq!(vm.status, MechanicalRenderStatus::Offline);
        assert!(vm.overlay_text.contains("READ-ONLY"));
        assert!(vm.overlay_text.contains("Offline"));
        assert!(vm.compact_text.contains("Create: ..."));
    }

    #[test]
    fn degraded_mock_panel_matches_create_off_contract() {
        let mut mirror = MechanicalGuiMirrorState::new();
        mirror.apply_probe(false, 2);
        let state = MechanicalPanelState::default_expanded();
        let vm = build_panel_view_model(&mirror, &state);
        assert_eq!(vm.status, MechanicalRenderStatus::Degraded);
        assert_eq!(vm.source, MechanicalMirrorSource::Mock);
        assert!(vm.header.contains("Create: OFF (Mock)"));
        assert!(vm.compact_text.contains("Create: OFF (Mock)"));
        assert!(vm.overlay_text.contains("READ-ONLY"));
        assert!(vm.overlay_text.contains("create_runtime_present=false"));
    }

    #[test]
    fn live_normal_panel_formats_metrics_and_progress_bar() {
        let mut mirror = MechanicalGuiMirrorState::new();
        mirror
            .apply_snapshot(sample_live_snapshot(false, 40.0))
            .unwrap();
        let state = MechanicalPanelState::default_expanded();
        let vm = build_panel_view_model(&mirror, &state);
        assert_eq!(vm.status, MechanicalRenderStatus::Normal);
        assert!(!vm.overstressed);
        assert!(vm.overlay_text.contains("READ-ONLY"));
        assert!(vm.overlay_text.contains("create:mechanical_press"));
        assert!(vm.overlay_text.contains("64.0 RPM"));
        assert!(vm.overlay_text.contains("128 / 256 SU (50%)"));
        assert!(vm.overlay_text.contains("[####------] 40%"));
        assert!(vm.compact_text.contains("64RPM 128/256SU 40%"));
    }

    #[test]
    fn overstressed_panel_highlights_over_state() {
        let mut mirror = MechanicalGuiMirrorState::new();
        mirror
            .apply_snapshot(sample_live_snapshot(true, 10.0))
            .unwrap();
        let state = MechanicalPanelState::default_expanded();
        let vm = build_panel_view_model(&mirror, &state);
        assert_eq!(vm.status, MechanicalRenderStatus::Overstressed);
        assert!(vm.overstressed);
        assert!(vm.overlay_text.contains("OVERSTRESSED"));
        assert!(vm.compact_text.contains("OVER"));
    }

    #[test]
    fn toggle_helpers_control_expanded_and_visible_text() {
        let mut mirror = MechanicalGuiMirrorState::new();
        mirror
            .apply_snapshot(sample_live_snapshot(false, 75.0))
            .unwrap();

        let mut state = MechanicalPanelState::default_expanded();
        assert!(state.visible && state.expanded);

        // Collapse to single compact line
        assert!(!state.toggle_expanded());
        let collapsed = build_panel_view_model(&mirror, &state);
        assert_eq!(collapsed.overlay_text, collapsed.compact_text);
        assert!(!collapsed.overlay_text.contains('\n'));

        // Hide panel completely
        assert!(!state.toggle_visible());
        let hidden = build_panel_view_model(&mirror, &state);
        assert!(hidden.overlay_text.is_empty());

        // Show again
        assert!(state.toggle_visible());
        let shown = build_panel_view_model(&mirror, &state);
        assert!(!shown.overlay_text.is_empty());
    }

    #[test]
    fn overlay_payload_and_json_preserve_read_only_invariants() {
        assert!(!REAL_CROSS_PROCESS_MECH_EXEC_ENABLED);
        let mirror = MechanicalGuiMirrorState::new();
        let vm = build_panel_view_model(&mirror, &MechanicalPanelState::default_collapsed());
        let payload = format_overlay_payload(&vm);
        assert_eq!(payload["badge"], "READ-ONLY");
        assert_eq!(payload["read_only"], true);
        assert_eq!(payload["read_only_to_fabric_world"], true);
        assert_eq!(payload["real_cross_process_mech_exec_enabled"], false);
        assert_eq!(payload["expanded"], false);

        let json = format_panel_json(&vm);
        let roundtrip: MechanicalPanelViewModel = serde_json::from_str(&json).unwrap();
        assert_eq!(roundtrip.badge, "READ-ONLY");
        assert!(roundtrip.read_only_to_fabric_world);
    }
}
