use crate::window_transaction_adapter::{
    OverlayStatus, SystemConsistencyState, SystemRecoveryReport,
};

#[derive(Debug, Clone, PartialEq)]
pub struct OrchestratorRecoverySummary {
    pub overlay_status: String,
    pub consistency: String,
    pub minecraft_windows_restored: bool,
    pub requires_repreflight: bool,
    pub transaction_ready: bool,
}

impl OrchestratorRecoverySummary {
    pub fn from_overlay_and_windows(
        overlay_active: bool,
        all_windows_verified: bool,
        topology_valid: bool,
    ) -> Self {
        let overlay_status = if overlay_active {
            "active".to_owned()
        } else {
            "exited_unexpectedly".to_owned()
        };
        let (consistency, requires_repreflight) = if !topology_valid {
            ("topology_invalidated".to_owned(), true)
        } else if !overlay_active {
            ("overlay_exited_windows_untouched".to_owned(), true)
        } else if !all_windows_verified {
            ("window_identity_unverified".to_owned(), true)
        } else {
            ("consistent_read_only".to_owned(), false)
        };

        Self {
            overlay_status,
            consistency,
            minecraft_windows_restored: false,
            requires_repreflight,
            transaction_ready: false,
        }
    }

    pub fn from_system_report(report: &SystemRecoveryReport) -> Self {
        let overlay_status = if !report.overlay_cleanup_attempted {
            "active"
        } else if report.overlay_cleaned_up {
            "cleaned_up"
        } else {
            "cleanup_failed"
        }
        .to_owned();
        let consistency = match &report.consistency {
            SystemConsistencyState::ConsistentWithRustState => "consistent_with_rust",
            SystemConsistencyState::DivergedFromRustState { .. } => "diverged_from_rust",
            SystemConsistencyState::OverlayExited { .. } => "overlay_exited",
            SystemConsistencyState::RustKernelExited => "rust_kernel_exited",
            SystemConsistencyState::MinecraftJvmExited { .. } => "minecraft_jvm_exited",
            SystemConsistencyState::RecoveryOutcomeUnknown { .. } => "recovery_outcome_unknown",
        }
        .to_owned();

        Self {
            overlay_status,
            consistency,
            minecraft_windows_restored: report.minecraft_windows_restored,
            requires_repreflight: report.requires_repreflight,
            transaction_ready: report.transaction_ready,
        }
    }
}

#[allow(dead_code)]
fn _overlay_status_marker(_: OverlayStatus) {}
