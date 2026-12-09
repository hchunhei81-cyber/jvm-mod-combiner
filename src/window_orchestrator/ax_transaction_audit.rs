use serde::{Deserialize, Serialize};

use super::combiner_product::SandboxLoader;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AxWindowIdentity {
    pub window_id: u32,
    pub pid: u32,
    pub pid_epoch: u64,
    pub audit_token_present: bool,
    pub loader: SandboxLoader,
    pub session_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowRect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayBounds {
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AxPreflightError {
    InvalidPid,
    MissingAuditToken,
    SessionMismatch,
    StaleTopologyEpoch,
    WindowTooSmall,
    OutOfDisplayBounds,
    WindowsOverlap,
    GateDisabled,
}

pub fn verify_window_identity(
    target: &AxWindowIdentity,
    expected_session_id: &str,
) -> Result<(), AxPreflightError> {
    if target.pid == 0 {
        return Err(AxPreflightError::InvalidPid);
    }
    if !target.audit_token_present {
        return Err(AxPreflightError::MissingAuditToken);
    }
    if target.session_id != expected_session_id {
        return Err(AxPreflightError::SessionMismatch);
    }
    Ok(())
}

pub fn validate_dual_window_geometry(
    left: WindowRect,
    right: WindowRect,
    display: DisplayBounds,
    plan_topology_epoch: u64,
    current_topology_epoch: u64,
) -> Result<(), AxPreflightError> {
    if plan_topology_epoch != current_topology_epoch {
        return Err(AxPreflightError::StaleTopologyEpoch);
    }
    for rect in [left, right] {
        if rect.width < 320 || rect.height < 240 {
            return Err(AxPreflightError::WindowTooSmall);
        }
        if rect.x < 0
            || rect.y < 0
            || (rect.x as u32).saturating_add(rect.width) > display.width
            || (rect.y as u32).saturating_add(rect.height) > display.height
        {
            return Err(AxPreflightError::OutOfDisplayBounds);
        }
    }
    let overlap_x = left.x < right.x + right.width as i32 && right.x < left.x + left.width as i32;
    let overlap_y = left.y < right.y + right.height as i32 && right.y < left.y + left.height as i32;
    if overlap_x && overlap_y {
        return Err(AxPreflightError::WindowsOverlap);
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AxRollbackSnapshot {
    pub fabric_window_id: u32,
    pub fabric_original: WindowRect,
    pub neoforge_window_id: u32,
    pub neoforge_original: WindowRect,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AxTransactionPlan {
    pub snapshot: AxRollbackSnapshot,
    pub preflight_passed: bool,
    pub rollback_verified: bool,
    pub real_ax_mutation: u64,
    pub global_mutation_gate_enabled: bool,
    pub dual_window_ax_executor_enabled: bool,
    pub transaction_ready: bool,
}

impl AxTransactionPlan {
    pub fn preflight(
        fabric: &AxWindowIdentity,
        fabric_orig: WindowRect,
        fabric_target: WindowRect,
        neoforge: &AxWindowIdentity,
        neoforge_orig: WindowRect,
        neoforge_target: WindowRect,
        display: DisplayBounds,
        expected_session_id: &str,
        plan_topology_epoch: u64,
        current_topology_epoch: u64,
    ) -> Result<Self, AxPreflightError> {
        verify_window_identity(fabric, expected_session_id)?;
        verify_window_identity(neoforge, expected_session_id)?;
        validate_dual_window_geometry(
            fabric_target,
            neoforge_target,
            display,
            plan_topology_epoch,
            current_topology_epoch,
        )?;
        Ok(Self {
            snapshot: AxRollbackSnapshot {
                fabric_window_id: fabric.window_id,
                fabric_original: fabric_orig,
                neoforge_window_id: neoforge.window_id,
                neoforge_original: neoforge_orig,
            },
            preflight_passed: true,
            rollback_verified: false,
            real_ax_mutation: 0,
            global_mutation_gate_enabled: false,
            dual_window_ax_executor_enabled: false,
            transaction_ready: false,
        })
    }

    pub fn simulate_rollback(&mut self, neoforge_still_present: bool) -> bool {
        // Even if one target window disappeared, rollback plan remains deterministic and records 0 real AX mutations.
        let _ = neoforge_still_present;
        self.rollback_verified = self.preflight_passed && self.real_ax_mutation == 0;
        self.rollback_verified
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_identity(window_id: u32, pid: u32, loader: SandboxLoader) -> AxWindowIdentity {
        AxWindowIdentity {
            window_id,
            pid,
            pid_epoch: 1,
            audit_token_present: true,
            loader,
            session_id: "sess-s3".to_string(),
        }
    }

    #[test]
    fn preflight_rejects_bad_identity_stale_topology_and_overlap() {
        let fab = sample_identity(101, 1001, SandboxLoader::Fabric);
        let nf = sample_identity(202, 1002, SandboxLoader::NeoForge);
        let disp = DisplayBounds { width: 1920, height: 1080 };
        let r1 = WindowRect { x: 0, y: 0, width: 960, height: 1080 };
        let r2 = WindowRect { x: 960, y: 0, width: 960, height: 1080 };

        assert_eq!(
            AxTransactionPlan::preflight(&fab, r1, r1, &nf, r2, r2, disp, "sess-s3", 1, 2)
                .unwrap_err(),
            AxPreflightError::StaleTopologyEpoch
        );

        let overlap_r2 = WindowRect { x: 500, y: 0, width: 960, height: 1080 };
        assert_eq!(
            AxTransactionPlan::preflight(&fab, r1, r1, &nf, r2, overlap_r2, disp, "sess-s3", 2, 2)
                .unwrap_err(),
            AxPreflightError::WindowsOverlap
        );
    }

    #[test]
    fn preflight_and_rollback_preserve_snapshot_and_zero_ax_mutation() {
        let fab = sample_identity(101, 1001, SandboxLoader::Fabric);
        let nf = sample_identity(202, 1002, SandboxLoader::NeoForge);
        let disp = DisplayBounds { width: 1920, height: 1080 };
        let r1 = WindowRect { x: 0, y: 0, width: 960, height: 1080 };
        let r2 = WindowRect { x: 960, y: 0, width: 960, height: 1080 };

        let mut plan =
            AxTransactionPlan::preflight(&fab, r1, r1, &nf, r2, r2, disp, "sess-s3", 2, 2).unwrap();
        assert!(plan.preflight_passed);
        assert!(plan.simulate_rollback(false));
        assert!(plan.rollback_verified);
        assert_eq!(plan.real_ax_mutation, 0);
        assert!(!plan.global_mutation_gate_enabled);
        assert!(!plan.dual_window_ax_executor_enabled);
        assert!(!plan.transaction_ready);
    }
}
