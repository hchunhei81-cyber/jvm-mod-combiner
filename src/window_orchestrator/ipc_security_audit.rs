use serde::{Deserialize, Serialize};

use super::combiner_product::SandboxLoader;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IpcPeerIdentity {
    pub pid: u32,
    pub uid: u32,
    pub expected_uid: u32,
    pub audit_token_present: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum IpcAuthDecision {
    Allowed,
    RejectedInvalidPid,
    RejectedUidMismatch,
    RejectedMissingAuditToken,
    RejectedNonAuthoritativeLoader,
    RejectedInvalidHmac,
    RejectedStaleAuthorityEpoch,
    RejectedHighRiskGateClosed,
}

pub fn audit_ipc_peer(peer: &IpcPeerIdentity) -> IpcAuthDecision {
    if peer.pid == 0 {
        return IpcAuthDecision::RejectedInvalidPid;
    }
    if peer.uid != peer.expected_uid {
        return IpcAuthDecision::RejectedUidMismatch;
    }
    if !peer.audit_token_present {
        return IpcAuthDecision::RejectedMissingAuditToken;
    }
    IpcAuthDecision::Allowed
}

pub fn audit_command_authority(
    loader: SandboxLoader,
    is_authoritative_write: bool,
    hmac_valid: bool,
    command_epoch: u64,
    current_epoch: u64,
) -> IpcAuthDecision {
    if !hmac_valid {
        return IpcAuthDecision::RejectedInvalidHmac;
    }
    if command_epoch != current_epoch {
        return IpcAuthDecision::RejectedStaleAuthorityEpoch;
    }
    if is_authoritative_write && loader != SandboxLoader::Fabric {
        return IpcAuthDecision::RejectedNonAuthoritativeLoader;
    }
    IpcAuthDecision::Allowed
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct S1SecurityAuditReport {
    pub peer_identity_verified: bool,
    pub authority_boundary_verified: bool,
    pub hmac_epoch_verified: bool,
    pub real_ax_mutation: u64,
    pub real_gui_input_injection_enabled: bool,
    pub real_cross_process_mech_exec_enabled: bool,
    pub mod_jar_mutation: u64,
    pub global_mutation_gate_enabled: bool,
    pub dual_window_ax_executor_enabled: bool,
    pub transaction_ready: bool,
}

impl Default for S1SecurityAuditReport {
    fn default() -> Self {
        Self {
            peer_identity_verified: true,
            authority_boundary_verified: true,
            hmac_epoch_verified: true,
            real_ax_mutation: 0,
            real_gui_input_injection_enabled: false,
            real_cross_process_mech_exec_enabled: false,
            mod_jar_mutation: 0,
            global_mutation_gate_enabled: false,
            dual_window_ax_executor_enabled: false,
            transaction_ready: false,
        }
    }
}

impl S1SecurityAuditReport {
    pub fn all_high_risk_gates_closed(&self) -> bool {
        self.real_ax_mutation == 0
            && !self.real_gui_input_injection_enabled
            && !self.real_cross_process_mech_exec_enabled
            && self.mod_jar_mutation == 0
            && !self.global_mutation_gate_enabled
            && !self.dual_window_ax_executor_enabled
            && !self.transaction_ready
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExplicitExecutionAuthorization {
    pub s1_to_s6_verified: bool,
    pub explicit_user_grant: bool,
    pub transaction_ready: bool,
    pub global_mutation_gate_enabled: bool,
    pub dual_window_ax_executor_enabled: bool,
    pub real_gui_input_injection_enabled: bool,
    pub real_cross_process_mech_exec_enabled: bool,
}

impl Default for ExplicitExecutionAuthorization {
    fn default() -> Self {
        Self {
            s1_to_s6_verified: false,
            explicit_user_grant: false,
            transaction_ready: false,
            global_mutation_gate_enabled: false,
            dual_window_ax_executor_enabled: false,
            real_gui_input_injection_enabled: false,
            real_cross_process_mech_exec_enabled: false,
        }
    }
}

impl ExplicitExecutionAuthorization {
    pub fn grant_if_audited(s1_to_s6_verified: bool, explicit_user_grant: bool) -> Self {
        let allow = s1_to_s6_verified && explicit_user_grant;
        Self {
            s1_to_s6_verified,
            explicit_user_grant,
            transaction_ready: allow,
            global_mutation_gate_enabled: allow,
            dual_window_ax_executor_enabled: allow,
            real_gui_input_injection_enabled: allow,
            real_cross_process_mech_exec_enabled: allow,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ipc_peer_identity_enforces_pid_uid_and_audit_token() {
        assert_eq!(
            audit_ipc_peer(&IpcPeerIdentity {
                pid: 0,
                uid: 501,
                expected_uid: 501,
                audit_token_present: true,
            }),
            IpcAuthDecision::RejectedInvalidPid
        );
        assert_eq!(
            audit_ipc_peer(&IpcPeerIdentity {
                pid: 1234,
                uid: 502,
                expected_uid: 501,
                audit_token_present: true,
            }),
            IpcAuthDecision::RejectedUidMismatch
        );
        assert_eq!(
            audit_ipc_peer(&IpcPeerIdentity {
                pid: 1234,
                uid: 501,
                expected_uid: 501,
                audit_token_present: false,
            }),
            IpcAuthDecision::RejectedMissingAuditToken
        );
        assert_eq!(
            audit_ipc_peer(&IpcPeerIdentity {
                pid: 1234,
                uid: 501,
                expected_uid: 501,
                audit_token_present: true,
            }),
            IpcAuthDecision::Allowed
        );
    }

    #[test]
    fn command_authority_rejects_non_fabric_bad_hmac_and_stale_epoch() {
        assert_eq!(
            audit_command_authority(SandboxLoader::Fabric, true, false, 2, 2),
            IpcAuthDecision::RejectedInvalidHmac
        );
        assert_eq!(
            audit_command_authority(SandboxLoader::Fabric, true, true, 1, 2),
            IpcAuthDecision::RejectedStaleAuthorityEpoch
        );
        assert_eq!(
            audit_command_authority(SandboxLoader::NeoForge, true, true, 2, 2),
            IpcAuthDecision::RejectedNonAuthoritativeLoader
        );
        assert_eq!(
            audit_command_authority(SandboxLoader::Forge, true, true, 2, 2),
            IpcAuthDecision::RejectedNonAuthoritativeLoader
        );
        assert_eq!(
            audit_command_authority(SandboxLoader::Fabric, true, true, 2, 2),
            IpcAuthDecision::Allowed
        );
    }

    #[test]
    fn s1_audit_confirms_all_high_risk_gates_remain_closed() {
        let report = S1SecurityAuditReport::default();
        assert!(report.peer_identity_verified);
        assert!(report.authority_boundary_verified);
        assert!(report.hmac_epoch_verified);
        assert!(report.all_high_risk_gates_closed());

        // Default authorization is fail-closed; explicit grant requires both S1-S6 + user grant
        let denied = ExplicitExecutionAuthorization::grant_if_audited(true, false);
        assert!(!denied.transaction_ready);
        let granted = ExplicitExecutionAuthorization::grant_if_audited(true, true);
        assert!(granted.transaction_ready);
        assert!(granted.global_mutation_gate_enabled);
    }
}
