use super::assertions::assert_snapshot_fail_closed_invariants;
use super::fake_jvm::FakeJvmCluster;
use super::fake_overlay::FakeOverlayBackend;
use super::fake_window_server::FakeWindowServer;
use super::fault_injection::{ChaosFault, apply_chaos_fault};
use super::fixtures::{default_candidates, default_displays, default_windows};
use crate::window_orchestrator::coordinator::WindowOrchestrator;

#[test]
fn c5_end_to_end_orchestrator_overlay_tui_json_and_chaos_scenarios() {
    let mut orch = WindowOrchestrator::new(32);
    let mut jvms = FakeJvmCluster::new();
    let mut ws = FakeWindowServer::new(default_windows(), default_displays());
    let mut overlay = FakeOverlayBackend::new();
    let candidates = default_candidates();

    // 1. Healthy baseline snapshot (Rust Orchestrator -> TUI JSON)
    let wins = ws.snapshot_windows();
    let snap1 = orch.refresh_read_only_snapshot(
        1000,
        5000,
        0,
        &candidates,
        &wins,
        ws.displays.clone(),
        overlay.active,
        |pid| jvms.check(pid),
    );
    assert_snapshot_fail_closed_invariants(&snap1);
    assert!(snap1.windows.iter().all(|w| w.identity_verified));
    assert!(!snap1.recovery.requires_repreflight);
    let json1 = snap1.to_json_value();
    assert_eq!(json1["mutation_gate_enabled"], false);
    assert_eq!(json1["transaction_ready"], false);

    // 2. Overlay crash -> Orchestrator marks repreflight without touching Minecraft windows
    apply_chaos_fault(ChaosFault::OverlayCrash, &mut jvms, &mut ws, &mut overlay);
    let wins2 = ws.snapshot_windows();
    let snap2 = orch.refresh_read_only_snapshot(
        2000,
        5000,
        snap1.seq,
        &candidates,
        &wins2,
        ws.displays.clone(),
        overlay.active,
        |pid| jvms.check(pid),
    );
    assert_snapshot_fail_closed_invariants(&snap2);
    assert_eq!(snap2.recovery.overlay_status, "exited_unexpectedly");
    assert!(snap2.recovery.requires_repreflight);

    // 3. Overlay reconnect + PID reuse -> identity verification fails closed
    overlay.reconnect();
    apply_chaos_fault(ChaosFault::PidReuse(5962), &mut jvms, &mut ws, &mut overlay);
    let wins3 = ws.snapshot_windows();
    let snap3 = orch.refresh_read_only_snapshot(
        3000,
        5000,
        snap2.seq,
        &candidates,
        &wins3,
        ws.displays.clone(),
        overlay.active,
        |pid| jvms.check(pid),
    );
    assert_snapshot_fail_closed_invariants(&snap3);
    assert!(!snap3.windows[0].identity_verified);
    assert!(snap3.recovery.requires_repreflight);

    // 4. Display hotplug -> topology invalidated
    apply_chaos_fault(ChaosFault::DisplayHotplug, &mut jvms, &mut ws, &mut overlay);
    let wins4 = ws.snapshot_windows();
    let snap4 = orch.refresh_read_only_snapshot(
        4000,
        5000,
        snap3.seq,
        &candidates,
        &wins4,
        ws.displays.clone(),
        overlay.active,
        |pid| jvms.check(pid),
    );
    assert!(!snap4.topology.valid);
    assert!(snap4.recovery.requires_repreflight);

    // 5. NeoForge JVM crash -> fail closed
    apply_chaos_fault(ChaosFault::JvmCrash(6169), &mut jvms, &mut ws, &mut overlay);
    let wins5 = ws.snapshot_windows();
    let snap5 = orch.refresh_read_only_snapshot(
        5000,
        5000,
        snap4.seq,
        &candidates,
        &wins5,
        ws.displays.clone(),
        overlay.active,
        |pid| jvms.check(pid),
    );
    assert_snapshot_fail_closed_invariants(&snap5);
    assert!(!snap5.windows[1].identity_verified);
}
