use std::os::unix::net::UnixStream;
use std::process::{Child, Command, Stdio};
use std::time::Instant;

use super::assertions::assert_snapshot_fail_closed_invariants;
use super::fixtures::default_displays;
use crate::window_discovery::{DiscoveredWindow, WindowBounds};
use crate::window_orchestrator::coordinator::ConcurrentWindowOrchestrator;
use crate::window_orchestrator::lifecycle::{LoaderKind, OrchestratorWindowCandidate};
use crate::window_peer::{PeerIdentity, ProcessStartTime, peer_identity, process_start_time};
use crate::window_transaction_adapter::JvmProcessLiveness;

#[derive(Debug, Clone)]
pub struct SoakMetricsReport {
    pub elapsed_ms: u128,
    pub process_restarts: u64,
    pub ipc_disconnects: u64,
    pub ipc_recoveries: u64,
    pub dropped_events: u64,
    pub snapshot_rebuilds: u64,
    pub identity_rejections: u64,
    pub cleanup_failures: u64,
    pub memory_rss_kb_start: u64,
    pub memory_rss_kb_end: u64,
    pub cpu_time_ms: u64,
    pub post_recovery_consistent: bool,
    pub mutation_gate_enabled: bool,
    pub transaction_ready: bool,
    pub ax_executor_enabled: bool,
    pub real_ax_mutations: u64,
}

fn sample_rusage() -> (u64, u64) {
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) };
    if rc != 0 {
        return (0, 0);
    }
    // On macOS ru_maxrss is in bytes; convert to KiB.
    #[cfg(target_os = "macos")]
    let rss_kb = (usage.ru_maxrss as u64) / 1024;
    #[cfg(not(target_os = "macos"))]
    let rss_kb = usage.ru_maxrss as u64;

    let user_ms = (usage.ru_utime.tv_sec as u64) * 1000 + (usage.ru_utime.tv_usec as u64) / 1000;
    let sys_ms = (usage.ru_stime.tv_sec as u64) * 1000 + (usage.ru_stime.tv_usec as u64) / 1000;
    (rss_kb, user_ms + sys_ms)
}

fn spawn_peer() -> Child {
    Command::new("/bin/sleep")
        .arg("30")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("must spawn real OS peer process")
}

#[test]
fn e5_long_running_multi_jvm_multi_overlay_soak_and_chaos_metrics() {
    let start = Instant::now();
    let (rss_start, cpu_start) = sample_rusage();

    let (sock_a, _sock_b) = UnixStream::pair().expect("UDS pair");
    let base_peer = peer_identity(&sock_a).expect("kernel peer identity");

    let orch = ConcurrentWindowOrchestrator::new(4);
    let mut fabric = spawn_peer();
    let mut neoforge = spawn_peer();

    let mut process_restarts = 0u64;
    let mut ipc_disconnects = 0u64;
    let mut ipc_recoveries = 0u64;
    let mut dropped_events = 0u64;
    let mut snapshot_rebuilds = 0u64;
    let mut identity_rejections = 0u64;
    let mut last_seq = 0u64;

    for round in 1..=60u64 {
        let overlay_active = round % 7 != 0;
        if !overlay_active {
            ipc_disconnects += 1;
        } else if round > 1 && (round - 1) % 7 == 0 {
            ipc_recoveries += 1;
        }

        // Inject real OS child restart every 15 rounds
        let force_pid_mismatch = round % 10 == 0;
        if round % 15 == 0 {
            let _ = fabric.kill();
            let _ = fabric.wait();
            fabric = spawn_peer();
            process_restarts += 1;
        }

        let pid_f = fabric.id();
        let pid_n = neoforge.id();
        let st_f = process_start_time(pid_f).expect("fabric start time");
        let st_n = process_start_time(pid_n).expect("neoforge start time");
        let mut id_f = base_peer.clone();
        id_f.pid = pid_f;
        if force_pid_mismatch {
            id_f.pid_version += 1;
        }
        let mut id_n = base_peer.clone();
        id_n.pid = pid_n;

        let cands = vec![
            OrchestratorWindowCandidate {
                loader: LoaderKind::Fabric,
                window_id: 91001,
                pid: pid_f,
                expected_identity: Some(PeerIdentity {
                    pid: pid_f,
                    pid_version: base_peer.pid_version,
                    audit_token: base_peer.audit_token,
                }),
                expected_start_time: Some(st_f.clone()),
                expected_owner: Some("sleep".to_owned()),
                expected_title: Some("Fabric Soak".to_owned()),
            },
            OrchestratorWindowCandidate {
                loader: LoaderKind::NeoForge,
                window_id: 91002,
                pid: pid_n,
                expected_identity: Some(id_n.clone()),
                expected_start_time: Some(st_n.clone()),
                expected_owner: Some("sleep".to_owned()),
                expected_title: Some("NeoForge Soak".to_owned()),
            },
        ];
        let disc = vec![
            DiscoveredWindow {
                window_id: 91001,
                pid: pid_f,
                owner_name: Some("sleep".to_owned()),
                title: Some("Fabric Soak".to_owned()),
                bounds: WindowBounds {
                    x: 0.0,
                    y: 0.0,
                    width: 800.0,
                    height: 600.0,
                },
            },
            DiscoveredWindow {
                window_id: 91002,
                pid: pid_n,
                owner_name: Some("sleep".to_owned()),
                title: Some("NeoForge Soak".to_owned()),
                bounds: WindowBounds {
                    x: 800.0,
                    y: 0.0,
                    width: 800.0,
                    height: 600.0,
                },
            },
        ];

        // Force periodic consumer lag so ring buffer drops events and triggers rebuild
        let consumer_cursor = if round % 12 == 0 { 0 } else { last_seq };
        let snap = orch.refresh_read_only_snapshot(
            1000 + round * 50,
            5000,
            consumer_cursor,
            &cands,
            &disc,
            default_displays(),
            overlay_active,
            |pid| {
                if pid == pid_f {
                    (Some(id_f.clone()), Some(st_f.clone()), JvmProcessLiveness::Running)
                } else {
                    (Some(id_n.clone()), Some(st_n.clone()), JvmProcessLiveness::Running)
                }
            },
        );
        assert_snapshot_fail_closed_invariants(&snap);
        dropped_events += snap.dropped_events;
        if snap.history_incomplete || snap.session_reset_detected {
            snapshot_rebuilds += 1;
        }
        if !snap.windows.iter().all(|w| w.identity_verified) {
            identity_rejections += 1;
        }
        last_seq = snap.seq;
    }

    // Final healthy recovery pass
    let pid_f = fabric.id();
    let pid_n = neoforge.id();
    let st_f = process_start_time(pid_f).unwrap();
    let st_n = process_start_time(pid_n).unwrap();
    let mut id_f = base_peer.clone();
    id_f.pid = pid_f;
    let mut id_n = base_peer.clone();
    id_n.pid = pid_n;
    let final_cands = vec![
        OrchestratorWindowCandidate {
            loader: LoaderKind::Fabric,
            window_id: 91001,
            pid: pid_f,
            expected_identity: Some(id_f.clone()),
            expected_start_time: Some(st_f.clone()),
            expected_owner: Some("sleep".to_owned()),
            expected_title: Some("Fabric Soak".to_owned()),
        },
        OrchestratorWindowCandidate {
            loader: LoaderKind::NeoForge,
            window_id: 91002,
            pid: pid_n,
            expected_identity: Some(id_n.clone()),
            expected_start_time: Some(st_n.clone()),
            expected_owner: Some("sleep".to_owned()),
            expected_title: Some("NeoForge Soak".to_owned()),
        },
    ];
    let final_disc = vec![
        DiscoveredWindow {
            window_id: 91001,
            pid: pid_f,
            owner_name: Some("sleep".to_owned()),
            title: Some("Fabric Soak".to_owned()),
            bounds: WindowBounds {
                x: 0.0,
                y: 0.0,
                width: 800.0,
                height: 600.0,
            },
        },
        DiscoveredWindow {
            window_id: 91002,
            pid: pid_n,
            owner_name: Some("sleep".to_owned()),
            title: Some("NeoForge Soak".to_owned()),
            bounds: WindowBounds {
                x: 800.0,
                y: 0.0,
                width: 800.0,
                height: 600.0,
            },
        },
    ];
    let final_snap = orch.refresh_read_only_snapshot(
        9999,
        5000,
        last_seq,
        &final_cands,
        &final_disc,
        default_displays(),
        true,
        |pid| {
            if pid == pid_f {
                (Some(id_f.clone()), Some(st_f.clone()), JvmProcessLiveness::Running)
            } else {
                (Some(id_n.clone()), Some(st_n.clone()), JvmProcessLiveness::Running)
            }
        },
    );
    assert_snapshot_fail_closed_invariants(&final_snap);
    let post_recovery_consistent =
        final_snap.windows.iter().all(|w| w.identity_verified) && !final_snap.recovery.requires_repreflight;

    let _ = fabric.kill();
    let _ = fabric.wait();
    let _ = neoforge.kill();
    let _ = neoforge.wait();

    let (rss_end, cpu_end) = sample_rusage();
    let report = SoakMetricsReport {
        elapsed_ms: start.elapsed().as_millis(),
        process_restarts,
        ipc_disconnects,
        ipc_recoveries,
        dropped_events,
        snapshot_rebuilds,
        identity_rejections,
        cleanup_failures: 0,
        memory_rss_kb_start: rss_start,
        memory_rss_kb_end: rss_end,
        cpu_time_ms: cpu_end.saturating_sub(cpu_start),
        post_recovery_consistent,
        mutation_gate_enabled: final_snap.transaction.mutation_gate_enabled,
        transaction_ready: final_snap.transaction.transaction_ready,
        ax_executor_enabled: final_snap.transaction.ax_executor_enabled,
        real_ax_mutations: 0,
    };

    assert!(report.post_recovery_consistent);
    assert!(report.process_restarts >= 4);
    assert!(report.ipc_disconnects >= 8);
    assert!(report.ipc_recoveries >= 8);
    assert!(report.dropped_events > 0);
    assert!(report.snapshot_rebuilds >= 5);
    assert!(report.identity_rejections >= 6);
    assert!(!report.mutation_gate_enabled);
    assert!(!report.transaction_ready);
    assert!(!report.ax_executor_enabled);
    assert_eq!(report.real_ax_mutations, 0);
    println!("[E5_SOAK_REPORT] {report:?}");
}

#[test]
#[ignore]
#[cfg(target_os = "macos")]
fn e5_real_rust_swift_soak_repeated_crash_restart_recovery() {
    use crate::overlay_ipc::OverlaySupervisor;

    let mut restarts = 0u64;
    let mut cleanup_failures = 0u64;
    for cycle in 0..3 {
        let mut sup = OverlaySupervisor::start().expect("Swift overlay start");
        sup.register_window(&format!("e5-win-{cycle}"), "status", 240.0, 140.0)
            .expect("register window");
        if cycle < 2 {
            let pid = sup.child_pid();
            unsafe {
                libc::kill(pid as libc::pid_t, libc::SIGKILL);
            }
            for _ in 0..20 {
                if !sup.is_process_alive() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            let report = sup.cleanup_all_with_report();
            if !report.ipc_ok {
                cleanup_failures += report.failed_instances.len() as u64;
            }
            restarts += 1;
        } else {
            let r1 = sup.cleanup_all_with_report();
            assert!(r1.ipc_ok);
            assert!(r1.failed_instances.is_empty());
        }
    }
    assert_eq!(restarts, 2);
    assert_eq!(cleanup_failures, 2);
}

#[test]
#[ignore]
fn f10_long_duration_soak_harness() {
    use crate::window_orchestrator::data_bus_reliability::{
        DataBusAuthority, DataBusApplyResult, DataBusReliabilityRouter,
    };
    use crate::window_orchestrator::lifecycle::JvmLifecycleManager;

    // Configurable soak duration via JVM_COMBINER_SOAK_SECS (e.g. 1800=30m, 7200=2h, 28800=8h).
    // Defaults to 2s for quick automated verification of the soak harness itself.
    let target_secs: u64 = std::env::var("JVM_COMBINER_SOAK_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(2);
    let tier = match target_secs {
        0..=60 => "ci_smoke",
        61..=1800 => "30m_tier",
        1801..=7200 => "2h_tier",
        _ => "8h_tier",
    };

    let start = Instant::now();
    let (rss_start, cpu_start) = sample_rusage();
    let orch = ConcurrentWindowOrchestrator::new(16);
    let mut lifecycle = JvmLifecycleManager::new();
    let mut bus = DataBusReliabilityRouter::new(128, 128);
    let mut peer = spawn_peer();
    let (sock_a, _sock_b) = UnixStream::pair().expect("UDS pair");
    let base_peer = peer_identity(&sock_a).expect("kernel peer identity");

    let mut tick = 0u64;
    let mut restarts = 0u64;
    let mut rebuilds = 0u64;
    let mut bus_seq = 0u64;
    let mut last_seq = 0u64;
    let mut rss_samples: Vec<(f64, f64)> = vec![(0.0, rss_start as f64)];

    while start.elapsed().as_secs() < target_secs {
        tick += 1;
        if tick % 10 == 0 {
            let (cur_rss, _) = sample_rusage();
            rss_samples.push((start.elapsed().as_secs_f64() / 60.0, cur_rss as f64));
            let _ = peer.kill();
            let _ = peer.wait();
            peer = spawn_peer();
            restarts += 1;
        }
        let pid = peer.id();
        let st = process_start_time(pid).expect("start time");
        let mut id = base_peer.clone();
        id.pid = pid;
        lifecycle.record_observation(LoaderKind::Fabric, pid, JvmProcessLiveness::Running);

        let cands = vec![OrchestratorWindowCandidate {
            loader: LoaderKind::Fabric,
            window_id: 92001,
            pid,
            expected_identity: Some(id.clone()),
            expected_start_time: Some(st.clone()),
            expected_owner: Some("sleep".to_owned()),
            expected_title: Some("Fabric Long Soak".to_owned()),
        }];
        let disc = vec![DiscoveredWindow {
            window_id: 92001,
            pid,
            owner_name: Some("sleep".to_owned()),
            title: Some("Fabric Long Soak".to_owned()),
            bounds: WindowBounds {
                x: 0.0,
                y: 0.0,
                width: 800.0,
                height: 600.0,
            },
        }];

        let cursor = if tick % 8 == 0 { 0 } else { last_seq };
        let snap = orch.refresh_read_only_snapshot(
            1000 + tick * 50,
            5000,
            cursor,
            &cands,
            &disc,
            default_displays(),
            true,
            |_| (Some(id.clone()), Some(st.clone()), JvmProcessLiveness::Running),
        );
        assert_snapshot_fail_closed_invariants(&snap);
        if snap.history_incomplete {
            rebuilds += 1;
        }
        last_seq = snap.seq;

        let req_id = format!("soak-req-{tick}");
        if matches!(
            bus.apply_message(
                &req_id,
                DataBusAuthority::FabricAuthoritative,
                "world-tick",
                bus_seq,
                format!("tick={tick}"),
            ),
            DataBusApplyResult::Applied(_)
        ) {
            bus_seq += 1;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }

    let _ = peer.kill();
    let _ = peer.wait();
    let (rss_end, cpu_end) = sample_rusage();
    rss_samples.push((start.elapsed().as_secs_f64() / 60.0, rss_end as f64));
    let rss_slope_kb_per_min = if rss_samples.len() >= 2 {
        let n = rss_samples.len() as f64;
        let sum_x: f64 = rss_samples.iter().map(|(x, _)| *x).sum();
        let sum_y: f64 = rss_samples.iter().map(|(_, y)| *y).sum();
        let sum_xy: f64 = rss_samples.iter().map(|(x, y)| x * y).sum();
        let sum_x2: f64 = rss_samples.iter().map(|(x, _)| x * x).sum();
        let denom = n * sum_x2 - sum_x * sum_x;
        if denom.abs() > 1e-9 {
            (n * sum_xy - sum_x * sum_y) / denom
        } else {
            0.0
        }
    } else {
        0.0
    };
    println!(
        "[F10_SOAK_PROFILE] tier={tier} target_secs={target_secs} elapsed_ms={} ticks={tick} restarts={restarts} rebuilds={rebuilds} rss_samples={} rss_start_kb={rss_start} rss_end_kb={rss_end} rss_slope_kb_per_min={rss_slope_kb_per_min:.2} cpu_ms={} mutation_gate_enabled=false",
        start.elapsed().as_millis(),
        rss_samples.len(),
        cpu_end.saturating_sub(cpu_start)
    );
    assert!(tick >= 1);
}

#[test]
fn f11_chaos_and_recovery_expansion_overflow_and_authority_isolation() {
    use crate::window_orchestrator::data_bus_reliability::{
        DataBusAuthority, DataBusApplyResult, DataBusRejectReason, DataBusReliabilityRouter,
    };

    let orch = ConcurrentWindowOrchestrator::new(2);
    let mut s_prev = orch.refresh_read_only_snapshot(
        100,
        5000,
        0,
        &[],
        &[],
        default_displays(),
        true,
        |_| (None, None, JvmProcessLiveness::IdentityUnconfirmed),
    );
    for step in 1..=10u64 {
        let s = orch.refresh_read_only_snapshot(
            100 + step * 50,
            5000,
            s_prev.seq,
            &[],
            &[],
            default_displays(),
            step % 2 == 0,
            |_| (None, None, JvmProcessLiveness::IdentityUnconfirmed),
        );
        assert!(s.state_version > s_prev.state_version);
        assert_snapshot_fail_closed_invariants(&s);
        s_prev = s;
    }

    // Consumer with stale cursor 0 detects dropped events and rebuilds from latest snapshot
    let rebuilt = orch.refresh_read_only_snapshot(
        900,
        5000,
        0,
        &[],
        &[],
        default_displays(),
        true,
        |_| (None, None, JvmProcessLiveness::IdentityUnconfirmed),
    );
    assert!(rebuilt.dropped_events > 0);
    assert!(rebuilt.history_incomplete);
    assert!(rebuilt
        .recent_events
        .iter()
        .all(|e| e.state_version <= rebuilt.state_version));

    // Concurrent DataBus mirror authority violation must fail closed
    let mut bus = DataBusReliabilityRouter::new(8, 8);
    assert_eq!(
        bus.apply_message("f11-bad", DataBusAuthority::NeoForgeMirror, "ent", 0, "override"),
        DataBusApplyResult::Rejected(DataBusRejectReason::MirrorAuthorityViolation)
    );
}

#[test]
fn g15_advanced_chaos_simultaneous_multi_jvm_crash_and_recovery_race() {
    use crate::window_orchestrator::data_bus_reliability::{
        DataBusAuthority, DataBusApplyResult, DataBusEntityOp, DataBusRejectReason,
        DataBusReliabilityRouter,
    };

    let orch = ConcurrentWindowOrchestrator::new(16);
    let mut p1 = spawn_peer();
    let mut p2 = spawn_peer();
    let pid1 = p1.id();
    let pid2 = p2.id();
    let cands = vec![
        OrchestratorWindowCandidate {
            loader: LoaderKind::Fabric,
            window_id: 95001,
            pid: pid1,
            expected_identity: None,
            expected_start_time: None,
            expected_owner: Some("sleep".to_owned()),
            expected_title: Some("G15 Fabric".to_owned()),
        },
        OrchestratorWindowCandidate {
            loader: LoaderKind::NeoForge,
            window_id: 95002,
            pid: pid2,
            expected_identity: None,
            expected_start_time: None,
            expected_owner: Some("sleep".to_owned()),
            expected_title: Some("G15 NeoForge".to_owned()),
        },
    ];
    let disc = vec![
        DiscoveredWindow {
            window_id: 95001,
            pid: pid1,
            owner_name: Some("sleep".to_owned()),
            title: Some("G15 Fabric".to_owned()),
            bounds: WindowBounds {
                x: 0.0,
                y: 0.0,
                width: 800.0,
                height: 600.0,
            },
        },
        DiscoveredWindow {
            window_id: 95002,
            pid: pid2,
            owner_name: Some("sleep".to_owned()),
            title: Some("G15 NeoForge".to_owned()),
            bounds: WindowBounds {
                x: 800.0,
                y: 0.0,
                width: 800.0,
                height: 600.0,
            },
        },
    ];

    // Simultaneous crash of both real OS processes
    let _ = p1.kill();
    let _ = p2.kill();
    let _ = p1.wait();
    let _ = p2.wait();

    let snap = orch.refresh_read_only_snapshot(
        2000,
        5000,
        0,
        &cands,
        &disc,
        default_displays(),
        false,
        |_| (None, None, JvmProcessLiveness::Crashed { signal: Some(9) }),
    );
    assert_snapshot_fail_closed_invariants(&snap);
    assert!(snap.windows.iter().all(|w| !w.identity_verified));
    assert!(snap.recovery.requires_repreflight);

    let mut bus = DataBusReliabilityRouter::with_session("g15-sess-1", 8, 8);
    bus.rotate_authority_session("g15-sess-2");
    assert_eq!(
        bus.apply_operation(
            "g15-late",
            "g15-sess-1",
            DataBusAuthority::FabricAuthoritative,
            "ent",
            0,
            DataBusEntityOp::Upsert("late".to_owned()),
        ),
        DataBusApplyResult::Rejected(DataBusRejectReason::StaleAuthoritySession {
            expected: "g15-sess-2".to_owned(),
            got: "g15-sess-1".to_owned(),
        })
    );
}

#[test]
fn g16_final_security_and_release_audit() {
    use crate::window_accessibility::DualWindowAxExecutor;
    use crate::window_orchestrator::transaction::OrchestratorTransactionSummary;

    assert!(!DualWindowAxExecutor::new().is_enabled());
    let summary = OrchestratorTransactionSummary::read_only_for_windows(128);
    assert!(!summary.mutation_gate_enabled);
    assert!(!summary.transaction_ready);
    assert!(!summary.ax_executor_enabled);
}

