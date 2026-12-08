use std::os::unix::net::UnixStream;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::Duration;

use super::assertions::assert_snapshot_fail_closed_invariants;
use super::fixtures::default_displays;
use crate::window_discovery::{DiscoveredWindow, WindowBounds};
use crate::window_orchestrator::coordinator::WindowOrchestrator;
use crate::window_orchestrator::events::OrchestratorEventKind;
use crate::window_orchestrator::lifecycle::{LoaderKind, OrchestratorWindowCandidate};
use crate::window_peer::{PeerIdentity, ProcessStartTime, peer_identity, process_start_time};
use crate::window_transaction_adapter::JvmProcessLiveness;

fn spawn_real_peer_process() -> Child {
    Command::new("/bin/sleep")
        .arg("30")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("must spawn real OS child process")
}

fn inspect_real_child(
    child: &mut Child,
    fallback_peer: &PeerIdentity,
) -> (Option<PeerIdentity>, Option<ProcessStartTime>, JvmProcessLiveness) {
    let pid = child.id();
    match child.try_wait() {
        Ok(Some(status)) => (
            None,
            None,
            JvmProcessLiveness::Exited {
                exit_code: status.code(),
            },
        ),
        Ok(None) => match process_start_time(pid) {
            Ok(st) => {
                let mut id = fallback_peer.clone();
                id.pid = pid;
                (Some(id), Some(st), JvmProcessLiveness::Running)
            }
            Err(_) => (None, None, JvmProcessLiveness::IdentityUnconfirmed),
        },
        Err(_) => (None, None, JvmProcessLiveness::IdentityUnconfirmed),
    }
}

#[test]
fn d5_real_os_multi_process_concurrent_exit_and_identity_invalidation() {
    let (sock_a, _sock_b) = UnixStream::pair().expect("UDS pair must succeed");
    let kernel_peer = peer_identity(&sock_a).expect("kernel peer_identity must succeed");

    let mut proc_fabric = spawn_real_peer_process();
    let mut proc_neoforge = spawn_real_peer_process();
    let pid_fabric = proc_fabric.id();
    let pid_neoforge = proc_neoforge.id();

    let st_fabric = process_start_time(pid_fabric).expect("real start_time for fabric");
    let st_neoforge = process_start_time(pid_neoforge).expect("real start_time for neoforge");

    let mut id_fabric = kernel_peer.clone();
    id_fabric.pid = pid_fabric;
    let mut id_neoforge = kernel_peer.clone();
    id_neoforge.pid = pid_neoforge;

    let candidates = vec![
        OrchestratorWindowCandidate {
            loader: LoaderKind::Fabric,
            window_id: 90001,
            pid: pid_fabric,
            expected_identity: Some(id_fabric),
            expected_start_time: Some(st_fabric),
            expected_owner: Some("sleep".to_owned()),
            expected_title: Some("Fabric Real Peer".to_owned()),
        },
        OrchestratorWindowCandidate {
            loader: LoaderKind::NeoForge,
            window_id: 90002,
            pid: pid_neoforge,
            expected_identity: Some(id_neoforge),
            expected_start_time: Some(st_neoforge),
            expected_owner: Some("sleep".to_owned()),
            expected_title: Some("NeoForge Real Peer".to_owned()),
        },
    ];
    let discovered = vec![
        DiscoveredWindow {
            window_id: 90001,
            pid: pid_fabric,
            owner_name: Some("sleep".to_owned()),
            title: Some("Fabric Real Peer".to_owned()),
            bounds: WindowBounds {
                x: 0.0,
                y: 0.0,
                width: 800.0,
                height: 600.0,
            },
        },
        DiscoveredWindow {
            window_id: 90002,
            pid: pid_neoforge,
            owner_name: Some("sleep".to_owned()),
            title: Some("NeoForge Real Peer".to_owned()),
            bounds: WindowBounds {
                x: 800.0,
                y: 0.0,
                width: 800.0,
                height: 600.0,
            },
        },
    ];

    let mut orch = WindowOrchestrator::new(32);
    let snap1 = orch.refresh_read_only_snapshot(
        1000,
        5000,
        0,
        &candidates,
        &discovered,
        default_displays(),
        true,
        |pid| {
            if pid == pid_fabric {
                inspect_real_child(&mut proc_fabric, &kernel_peer)
            } else {
                inspect_real_child(&mut proc_neoforge, &kernel_peer)
            }
        },
    );
    assert_snapshot_fail_closed_invariants(&snap1);
    assert!(snap1.windows.iter().all(|w| w.identity_verified));
    assert!(!snap1.recovery.requires_repreflight);

    // Real process fault: kill Fabric child process while NeoForge continues running
    proc_fabric.kill().expect("must kill real fabric process");
    let _ = proc_fabric.wait();

    let snap2 = orch.refresh_read_only_snapshot(
        2000,
        5000,
        snap1.seq,
        &candidates,
        &discovered,
        default_displays(),
        true,
        |pid| {
            if pid == pid_fabric {
                inspect_real_child(&mut proc_fabric, &kernel_peer)
            } else {
                inspect_real_child(&mut proc_neoforge, &kernel_peer)
            }
        },
    );
    assert_snapshot_fail_closed_invariants(&snap2);
    assert!(!snap2.windows[0].identity_verified);
    assert!(snap2.windows[1].identity_verified);
    assert!(snap2.recovery.requires_repreflight);
    assert!(snap2.recent_events.iter().any(|e| matches!(
        e.kind,
        OrchestratorEventKind::IdentityChanged {
            window_id: 90001,
            ..
        }
    )));

    // Clean up remaining real child
    let _ = proc_neoforge.kill();
    let _ = proc_neoforge.wait();
}

#[test]
#[ignore]
#[cfg(target_os = "macos")]
fn d5_real_rust_swift_concurrent_process_chaos() {
    use crate::overlay_ipc::{
        OverlayHealthStatus, OverlayHeartbeatClassification, OverlaySupervisor,
    };

    let mut supervisor =
        OverlaySupervisor::start().expect("Real Swift Overlay must start and authenticate");
    supervisor
        .register_window("d5-fabric-hud", "status", 300.0, 120.0)
        .expect("register fabric overlay");
    supervisor
        .register_window("d5-neoforge-hud", "diagnostic", 300.0, 120.0)
        .expect("register neoforge overlay");
    assert!(matches!(
        supervisor.heartbeat_classified(),
        OverlayHeartbeatClassification::Healthy { window_count: 2 }
    ));

    let mut proc_fabric = spawn_real_peer_process();
    let mut proc_neoforge = spawn_real_peer_process();
    let swift_pid = supervisor.child_pid();

    // Concurrent fault: kill real Swift Overlay AND real Fabric child process
    unsafe {
        libc::kill(swift_pid as libc::pid_t, libc::SIGKILL);
    }
    proc_fabric.kill().expect("kill fabric child");
    let _ = proc_fabric.wait();

    // Wait briefly for OS to reap/deliver SIGKILL to Swift process
    let mut exited = false;
    for _ in 0..20 {
        if !supervisor.is_process_alive() {
            exited = true;
            break;
        }
        thread::sleep(Duration::from_millis(25));
    }
    assert!(exited, "Swift overlay process must exit after SIGKILL");
    assert!(!supervisor.is_alive());
    assert!(matches!(
        supervisor.check_health(),
        OverlayHealthStatus::ProcessExited { .. }
    ));

    let cleanup = supervisor.cleanup_all_with_report();
    assert!(!cleanup.ipc_ok);
    assert_eq!(cleanup.failed_instances.len(), 2);

    // Restart Swift overlay cleanly and verify new session works
    let mut restarted = OverlaySupervisor::start().expect("Restarted Swift overlay must work");
    assert!(restarted.is_alive());
    let _ = restarted.cleanup_all_with_report();

    let _ = proc_neoforge.kill();
    let _ = proc_neoforge.wait();
}
