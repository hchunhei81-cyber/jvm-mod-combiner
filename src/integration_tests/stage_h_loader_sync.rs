use crate::window_accessibility::DualWindowAxExecutor;
use crate::window_orchestrator::lifecycle::LoaderKind;
use crate::window_orchestrator::monster_sync::{
    AttackConfirmStatus, AttackPendingState, AttackRequest, MonsterSyncCoordinator,
};
use crate::window_orchestrator::transaction::OrchestratorTransactionSummary;

#[test]
fn h19_h20_cross_loader_monster_attack_recovery_and_security_audit() {
    let mut monsters = MonsterSyncCoordinator::new("fab-h19-1", 64, 64);

    // 1. Fabric spawns authoritative monster
    let m = monsters
        .spawn_authoritative_monster(LoaderKind::Fabric, "fab-h19-1", "warden-1", "warden", 500)
        .expect("Fabric authoritative spawn");
    assert_eq!(m.hp, 500);
    let cursor_before_crash = monsters.latest_global_seq();

    // 2. NeoForge submits attack request (unique ID) -> Applied
    let atk1 = AttackRequest {
        request_id: "h19-atk-1".to_owned(),
        session_id: "fab-h19-1".to_owned(),
        attacker_loader: LoaderKind::NeoForge,
        target_entity_id: "warden-1".to_owned(),
        damage: 45,
    };
    let c1 = monsters.handle_attack_request(&atk1);
    assert_eq!(c1.status, AttackConfirmStatus::Applied);
    assert_eq!(c1.remaining_hp, 455);

    // 3. Timeout never implies success; duplicate resend is idempotent
    assert_eq!(
        MonsterSyncCoordinator::classify_timed_out_attack(),
        AttackPendingState::TimedOutIndeterminate
    );
    let c1_retry = monsters.handle_attack_request(&atk1);
    assert_eq!(c1_retry.status, AttackConfirmStatus::DuplicateIgnored);
    assert_eq!(monsters.get_monster("warden-1").unwrap().hp, 455);

    // 4. NeoForge restarts and incrementally recovers missed updates
    let missed = monsters.recover_since(cursor_before_crash);
    assert_eq!(missed.len(), 1);
    assert_eq!(missed[0].hp, 455);

    // 5. Fabric restarts -> old session rejected
    monsters.rotate_fabric_session("fab-h19-2");
    let stale_atk = monsters.handle_attack_request(&AttackRequest {
        request_id: "h19-atk-2".to_owned(),
        session_id: "fab-h19-1".to_owned(),
        attacker_loader: LoaderKind::NeoForge,
        target_entity_id: "warden-1".to_owned(),
        damage: 50,
    });
    assert_eq!(stale_atk.status, AttackConfirmStatus::RejectedStaleSession);
    assert_eq!(monsters.get_monster("warden-1").unwrap().hp, 455);

    // 6. H-20 Security & Release Audit
    assert!(!DualWindowAxExecutor::new().is_enabled());
    let tx_summary = OrchestratorTransactionSummary::read_only_for_windows(128);
    assert!(!tx_summary.mutation_gate_enabled);
    assert!(!tx_summary.transaction_ready);
    assert!(!tx_summary.ax_executor_enabled);
}
