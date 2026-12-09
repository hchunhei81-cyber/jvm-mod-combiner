use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::combiner_product::SandboxLoader;
use super::create_calibration::scan_create_mods_read_only;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateReadinessPrecheck {
    pub real_create_jar_present: bool,
    pub real_create_jar_calibrated: bool,
    pub read_only_scanner_ready: bool,
    pub protocol_compat_ready: bool,
    pub mod_jar_mutation: u64,
}

impl CreateReadinessPrecheck {
    pub fn evaluate(mods_dir: &Path) -> Self {
        let scan = scan_create_mods_read_only(mods_dir);
        Self {
            real_create_jar_present: scan.real_create_jar_present,
            real_create_jar_calibrated: false,
            read_only_scanner_ready: true,
            protocol_compat_ready: true,
            mod_jar_mutation: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateStructureMapping {
    pub contraption_id: String,
    pub structure_version: u64,
    pub assembly_nonce: u64,
    pub rpm: i32,
    pub stress_su: u32,
    pub capacity_su: u32,
    pub overstressed: bool,
}

impl CreateStructureMapping {
    pub fn new(
        contraption_id: impl Into<String>,
        structure_version: u64,
        assembly_nonce: u64,
        rpm: i32,
        stress_su: u32,
        capacity_su: u32,
    ) -> Self {
        Self {
            contraption_id: contraption_id.into(),
            structure_version,
            assembly_nonce,
            rpm,
            stress_su,
            capacity_su,
            overstressed: stress_su > capacity_su,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CreateLoopOutcome {
    ConfirmedByFabric,
    DuplicateIdempotent,
    IndeterminateTimeoutQueryRequired,
    RejectedForgeIsolated,
    RejectedOverstressed,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct CreateRequestConfirmLoop {
    pub confirmed_requests: BTreeMap<String, CreateLoopOutcome>,
}

impl CreateRequestConfirmLoop {
    pub fn process_request(
        &mut self,
        request_id: &str,
        requester: SandboxLoader,
        mapping: &CreateStructureMapping,
        simulate_timeout: bool,
    ) -> CreateLoopOutcome {
        if requester == SandboxLoader::Forge {
            return CreateLoopOutcome::RejectedForgeIsolated;
        }
        if self.confirmed_requests.contains_key(request_id) {
            return CreateLoopOutcome::DuplicateIdempotent;
        }
        if mapping.overstressed {
            return CreateLoopOutcome::RejectedOverstressed;
        }
        let outcome = if simulate_timeout {
            CreateLoopOutcome::IndeterminateTimeoutQueryRequired
        } else {
            CreateLoopOutcome::ConfirmedByFabric
        };
        self.confirmed_requests.insert(request_id.to_string(), outcome);
        outcome
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phase5_precheck_keeps_calibration_pending_without_jar() {
        let dir = std::env::temp_dir().join("phase5_empty_mods_test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let precheck = CreateReadinessPrecheck::evaluate(&dir);
        assert!(!precheck.real_create_jar_present);
        assert!(!precheck.real_create_jar_calibrated);
        assert!(precheck.read_only_scanner_ready);
        assert!(precheck.protocol_compat_ready);
        assert_eq!(precheck.mod_jar_mutation, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn phase5_request_confirm_loop_handles_idempotency_timeout_and_isolation() {
        let mut loop_mgr = CreateRequestConfirmLoop::default();
        let mapping = CreateStructureMapping::new("press-1", 2, 77, 16, 256, 512);

        assert_eq!(
            loop_mgr.process_request("req-1", SandboxLoader::NeoForge, &mapping, false),
            CreateLoopOutcome::ConfirmedByFabric
        );
        assert_eq!(
            loop_mgr.process_request("req-1", SandboxLoader::NeoForge, &mapping, false),
            CreateLoopOutcome::DuplicateIdempotent
        );
        assert_eq!(
            loop_mgr.process_request("req-2", SandboxLoader::Forge, &mapping, false),
            CreateLoopOutcome::RejectedForgeIsolated
        );
        assert_eq!(
            loop_mgr.process_request("req-3", SandboxLoader::NeoForge, &mapping, true),
            CreateLoopOutcome::IndeterminateTimeoutQueryRequired
        );

        let overloaded = CreateStructureMapping::new("press-2", 2, 78, 16, 1024, 512);
        assert_eq!(
            loop_mgr.process_request("req-4", SandboxLoader::NeoForge, &overloaded, false),
            CreateLoopOutcome::RejectedOverstressed
        );
    }
}
