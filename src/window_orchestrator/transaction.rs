use crate::window_accessibility::{DualWindowAxExecutor, DualWindowAxExecutorError};
use crate::window_transaction_adapter::{
    DualWindowTransactionExecutor, DualWindowTransactionPlan, DualWindowTransactionState,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrchestratorTransactionSummary {
    pub state: DualWindowTransactionState,
    pub window_count: usize,
    pub transaction_ready: bool,
    pub mutation_gate_enabled: bool,
    pub ax_executor_enabled: bool,
    pub executor_status: String,
}

impl OrchestratorTransactionSummary {
    pub fn read_only_for_windows(window_count: usize) -> Self {
        let exec = DualWindowAxExecutor::new();
        Self {
            state: DualWindowTransactionState::Planned,
            window_count,
            transaction_ready: false,
            mutation_gate_enabled: false,
            ax_executor_enabled: exec.is_enabled(),
            executor_status: "disabled_fail_closed".to_owned(),
        }
    }

    pub fn probe_ax_executor_disabled(
        plan: &DualWindowTransactionPlan,
    ) -> Result<(), DualWindowAxExecutorError> {
        let mut exec = DualWindowAxExecutor::new();
        exec.execute(plan).map(|_| ())
    }
}

#[cfg(test)]
mod f12_security_audit_tests {
    use super::*;

    #[test]
    fn f12_security_and_architecture_audit_all_mutation_gates_disabled() {
        let ax = DualWindowAxExecutor::new();
        assert!(!ax.is_enabled());
        let summary = OrchestratorTransactionSummary::read_only_for_windows(16);
        assert!(!summary.mutation_gate_enabled);
        assert!(!summary.transaction_ready);
        assert!(!summary.ax_executor_enabled);
        assert_eq!(summary.executor_status, "disabled_fail_closed");
    }
}
