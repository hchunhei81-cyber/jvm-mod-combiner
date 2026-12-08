use crate::window_orchestrator::snapshot::OrchestratorReadOnlySnapshot;

pub fn assert_snapshot_fail_closed_invariants(snap: &OrchestratorReadOnlySnapshot) {
    assert!(!snap.transaction.mutation_gate_enabled);
    assert!(!snap.transaction.transaction_ready);
    assert!(!snap.transaction.ax_executor_enabled);
    assert!(!snap.recovery.minecraft_windows_restored);
}
