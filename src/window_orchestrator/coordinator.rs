use std::sync::{
    Arc, Mutex, RwLock,
    atomic::{AtomicU64, Ordering},
};

use crate::display_geometry::DisplayGeometry;
use crate::window_accessibility::DualWindowAxPermit;
use crate::window_discovery::DiscoveredWindow;
use crate::window_orchestrator::events::{EventRingBuffer, OrchestratorEventKind};
use crate::window_orchestrator::lifecycle::{
    ManagedWindowState, OrchestratorWindowCandidate, verify_managed_windows,
};
use crate::window_orchestrator::recovery::OrchestratorRecoverySummary;
use crate::window_orchestrator::snapshot::OrchestratorReadOnlySnapshot;
use crate::window_orchestrator::topology::OrchestratorTopologyState;
use crate::window_orchestrator::transaction::OrchestratorTransactionSummary;
use crate::window_peer::{PeerIdentity, ProcessStartTime};
use crate::window_transaction_adapter::{
    DisplayTopologyChange, DisplayTopologyFingerprint, DualWindowPreflightReport,
    DualWindowTransactionPlan, JvmProcessLiveness, capture_display_topology_fingerprint,
    compare_display_topology,
};

static NEXT_SESSION_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Unified read-only window orchestrator (Stage C-1 + D-1).
/// Holds a single authoritative runtime state (state_version, session_id,
/// topology_epoch, windows, events) and keeps all real AX mutation gates disabled.
pub struct WindowOrchestrator {
    session_id: String,
    state_version: u64,
    topology_epoch: u64,
    events: EventRingBuffer,
    baseline_topology: Option<DisplayTopologyFingerprint>,
    latest_topology: Option<OrchestratorTopologyState>,
    last_windows: Vec<ManagedWindowState>,
    last_snapshot_ms: u64,
}

impl WindowOrchestrator {
    pub fn new(event_capacity: usize) -> Self {
        let id = NEXT_SESSION_COUNTER.fetch_add(1, Ordering::Relaxed);
        Self {
            session_id: format!("orch-session-{id}"),
            state_version: 0,
            topology_epoch: 0,
            events: EventRingBuffer::new(event_capacity),
            baseline_topology: None,
            latest_topology: None,
            last_windows: Vec::new(),
            last_snapshot_ms: 0,
        }
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub fn state_version(&self) -> u64 {
        self.state_version
    }

    pub fn topology_epoch(&self) -> u64 {
        self.topology_epoch
    }

    pub fn refresh_read_only_snapshot(
        &mut self,
        now_ms: u64,
        stale_after_ms: u64,
        last_seen_seq: u64,
        candidates: &[OrchestratorWindowCandidate],
        discovered_windows: &[DiscoveredWindow],
        displays: Vec<DisplayGeometry>,
        overlay_active: bool,
        check_process: impl FnMut(u32) -> (Option<PeerIdentity>, Option<ProcessStartTime>, JvmProcessLiveness),
    ) -> OrchestratorReadOnlySnapshot {
        self.state_version = self.state_version.saturating_add(1);
        let ver = self.state_version;
        let windows = verify_managed_windows(candidates, discovered_windows, check_process);

        for old in &self.last_windows {
            if !windows.iter().any(|w| w.window_id == old.window_id) {
                self.events.push(
                    ver,
                    now_ms,
                    OrchestratorEventKind::WindowLost {
                        window_id: old.window_id,
                        loader: old.loader.as_str().to_owned(),
                    },
                    format!("removed {} window {}", old.loader.as_str(), old.window_id),
                );
            }
        }

        for w in &windows {
            let prev = self
                .last_windows
                .iter()
                .find(|p| p.window_id == w.window_id);
            match prev {
                None if w.identity_verified => {
                    self.events.push(
                        ver,
                        now_ms,
                        OrchestratorEventKind::WindowDiscovered {
                            window_id: w.window_id,
                            loader: w.loader.as_str().to_owned(),
                        },
                        format!("verified {} window {}", w.loader.as_str(), w.window_id),
                    );
                }
                Some(old)
                    if old.pid != w.pid
                        || old.peer_identity != w.peer_identity
                        || old.start_time != w.start_time
                        || old.liveness != w.liveness
                        || (old.identity_verified && !w.identity_verified) =>
                {
                    self.events.push(
                        ver,
                        now_ms,
                        OrchestratorEventKind::IdentityChanged {
                            window_id: w.window_id,
                            reason: "window lost, PID reused, or process identity changed".to_owned(),
                        },
                        format!("window {} identity changed/invalidated", w.window_id),
                    );
                }
                _ => {}
            }
        }

        let topology =
            OrchestratorTopologyState::from_displays(displays, self.baseline_topology.as_ref());
        if self.baseline_topology.is_none() && topology.valid {
            self.baseline_topology = Some(topology.fingerprint.clone());
            self.topology_epoch = self.topology_epoch.saturating_add(1);
        } else if !topology.valid {
            self.topology_epoch = self.topology_epoch.saturating_add(1);
            self.events.push(
                ver,
                now_ms,
                OrchestratorEventKind::TopologyChanged {
                    reason: topology
                        .invalidation_reason
                        .clone()
                        .unwrap_or_else(|| "unknown".to_owned()),
                },
                "display topology invalidated baseline",
            );
        }

        if !overlay_active {
            self.events.push(
                ver,
                now_ms,
                OrchestratorEventKind::OverlayStatusChanged {
                    status: "exited_unexpectedly".to_owned(),
                },
                "Swift overlay inactive",
            );
        }

        self.events.push(
            ver,
            now_ms,
            OrchestratorEventKind::SnapshotRefreshed,
            format!("windows={}", windows.len()),
        );

        let all_verified = !windows.is_empty() && windows.iter().all(|w| w.identity_verified);
        let transaction = OrchestratorTransactionSummary::read_only_for_windows(windows.len());
        let recovery = OrchestratorRecoverySummary::from_overlay_and_windows(
            overlay_active,
            all_verified,
            topology.valid,
        );
        let (recent_events, dropped_events, session_reset_detected) =
            self.events.since_seq_checked(last_seen_seq);
        let history_incomplete = dropped_events > 0 || session_reset_detected;
        let oldest_available_seq = self.events.oldest_seq();
        let stale = self.last_snapshot_ms > 0
            && now_ms.saturating_sub(self.last_snapshot_ms) > stale_after_ms;

        self.last_windows = windows.clone();
        self.latest_topology = Some(topology.clone());
        self.last_snapshot_ms = now_ms;

        OrchestratorReadOnlySnapshot {
            session_id: self.session_id.clone(),
            state_version: self.state_version,
            topology_epoch: self.topology_epoch,
            seq: self.events.latest_seq(),
            oldest_available_seq,
            timestamp_ms: now_ms,
            stale,
            history_incomplete,
            session_reset_detected,
            windows,
            topology,
            transaction,
            recovery,
            recent_events,
            dropped_events,
        }
    }

    pub fn validate_preflight_against_runtime(
        &self,
        preflight: &DualWindowPreflightReport,
    ) -> Result<(), &'static str> {
        let Some(topo) = &self.latest_topology else {
            return Err("orchestrator has no topology snapshot");
        };
        if !topo.valid {
            return Err("display topology is invalid");
        }
        let preflight_fp = capture_display_topology_fingerprint(&preflight.display_topology.displays);
        if compare_display_topology(&preflight_fp, &topo.fingerprint)
            != DisplayTopologyChange::Unchanged
        {
            return Err("display topology changed since preflight");
        }
        let fabric_ok = self.last_windows.iter().any(|w| {
            w.identity_verified
                && w.window_id == preflight.fabric_identity.window_id
                && w.pid == preflight.fabric_identity.pid
                && w.peer_identity.as_ref() == Some(&preflight.fabric_identity.peer_identity)
        });
        let neoforge_ok = self.last_windows.iter().any(|w| {
            w.identity_verified
                && w.window_id == preflight.neoforge_identity.window_id
                && w.pid == preflight.neoforge_identity.pid
                && w.peer_identity.as_ref() == Some(&preflight.neoforge_identity.peer_identity)
        });
        if !fabric_ok || !neoforge_ok {
            return Err("window identity changed or unverified since preflight");
        }
        Ok(())
    }

    pub fn validate_plan_against_runtime(
        &self,
        plan: &DualWindowTransactionPlan,
    ) -> Result<(), &'static str> {
        let Some(topo) = &self.latest_topology else {
            return Err("orchestrator has no topology snapshot");
        };
        if !topo.valid {
            return Err("display topology is invalid");
        }
        let plan_fp = capture_display_topology_fingerprint(&plan.display_topology.displays);
        if compare_display_topology(&plan_fp, &topo.fingerprint)
            != DisplayTopologyChange::Unchanged
        {
            return Err("display topology changed since plan");
        }
        let fabric_ok = self.last_windows.iter().any(|w| {
            w.identity_verified
                && w.window_id == plan.fabric_identity.window_id
                && w.pid == plan.fabric_identity.pid
                && w.peer_identity.as_ref() == Some(&plan.fabric_identity.peer_identity)
        });
        let neoforge_ok = self.last_windows.iter().any(|w| {
            w.identity_verified
                && w.window_id == plan.neoforge_identity.window_id
                && w.pid == plan.neoforge_identity.pid
                && w.peer_identity.as_ref() == Some(&plan.neoforge_identity.peer_identity)
        });
        if !fabric_ok || !neoforge_ok {
            return Err("window identity changed or unverified since plan");
        }
        Ok(())
    }

    pub fn validate_permit_against_runtime(
        &self,
        permit: &DualWindowAxPermit,
    ) -> Result<(), &'static str> {
        if !self.latest_topology.as_ref().is_some_and(|t| t.valid) {
            return Err("display topology is invalid");
        }
        if permit.is_consumed() {
            return Err("permit already consumed");
        }
        let fabric_ok = self.last_windows.iter().any(|w| {
            w.identity_verified
                && w.window_id == permit.fabric_window_id()
                && w.pid == permit.fabric_pid()
        });
        let neoforge_ok = self.last_windows.iter().any(|w| {
            w.identity_verified
                && w.window_id == permit.neoforge_window_id()
                && w.pid == permit.neoforge_pid()
        });
        if !fabric_ok || !neoforge_ok {
            return Err("window identity changed or unverified for permit");
        }
        Ok(())
    }
}

/// F-1: Thread-safe concurrent wrapper around `WindowOrchestrator`.
/// Writers serialize state transitions under `writer`, while readers clone an `Arc`
/// snapshot under a short `RwLock::read()` without blocking on active writer pre-checks.
#[derive(Clone)]
pub struct ConcurrentWindowOrchestrator {
    writer: Arc<Mutex<WindowOrchestrator>>,
    latest_snapshot: Arc<RwLock<Option<Arc<OrchestratorReadOnlySnapshot>>>>,
}

impl ConcurrentWindowOrchestrator {
    pub fn new(event_capacity: usize) -> Self {
        Self {
            writer: Arc::new(Mutex::new(WindowOrchestrator::new(event_capacity))),
            latest_snapshot: Arc::new(RwLock::new(None)),
        }
    }

    pub fn refresh_read_only_snapshot(
        &self,
        now_ms: u64,
        stale_after_ms: u64,
        last_seen_seq: u64,
        candidates: &[OrchestratorWindowCandidate],
        discovered_windows: &[DiscoveredWindow],
        displays: Vec<DisplayGeometry>,
        overlay_active: bool,
        check_process: impl FnMut(u32) -> (Option<PeerIdentity>, Option<ProcessStartTime>, JvmProcessLiveness),
    ) -> OrchestratorReadOnlySnapshot {
        let mut guard = self
            .writer
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let snap = guard.refresh_read_only_snapshot(
            now_ms,
            stale_after_ms,
            last_seen_seq,
            candidates,
            discovered_windows,
            displays,
            overlay_active,
            check_process,
        );
        let arc_snap = Arc::new(snap.clone());
        {
            let mut rlock = self
                .latest_snapshot
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *rlock = Some(arc_snap);
        }
        snap
    }

    pub fn latest_snapshot(&self) -> Option<OrchestratorReadOnlySnapshot> {
        let rlock = self
            .latest_snapshot
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        rlock.as_deref().cloned()
    }

    pub fn latest_snapshot_arc(&self) -> Option<Arc<OrchestratorReadOnlySnapshot>> {
        let rlock = self
            .latest_snapshot
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        rlock.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::window_discovery::WindowBounds;
    use crate::window_orchestrator::lifecycle::LoaderKind;

    fn disp() -> DisplayGeometry {
        DisplayGeometry {
            display_id: 1,
            bounds: WindowBounds {
                x: 0.0,
                y: 0.0,
                width: 1470.0,
                height: 956.0,
            },
            pixel_width: 2940,
            pixel_height: 1912,
            cg_pixel_width: 2940,
            cg_pixel_height: 1912,
            scale_x: 2.0,
            scale_y: 2.0,
            is_main: true,
            is_builtin: true,
            rotation_degrees: 0.0,
        }
    }

    #[test]
    fn c1_orchestrator_manages_three_loaders_read_only_with_gate_disabled() {
        let mut orch = WindowOrchestrator::new(16);
        let candidates = vec![
            OrchestratorWindowCandidate {
                loader: LoaderKind::Fabric,
                window_id: 101,
                pid: 5001,
                expected_identity: None,
                expected_start_time: None,
                expected_owner: Some("java".to_owned()),
                expected_title: None,
            },
            OrchestratorWindowCandidate {
                loader: LoaderKind::Forge,
                window_id: 102,
                pid: 5002,
                expected_identity: None,
                expected_start_time: None,
                expected_owner: Some("java".to_owned()),
                expected_title: None,
            },
            OrchestratorWindowCandidate {
                loader: LoaderKind::NeoForge,
                window_id: 103,
                pid: 5003,
                expected_identity: None,
                expected_start_time: None,
                expected_owner: Some("java".to_owned()),
                expected_title: None,
            },
        ];
        let discovered = vec![
            DiscoveredWindow {
                window_id: 101,
                pid: 5001,
                owner_name: Some("java".to_owned()),
                title: Some("Minecraft Fabric".to_owned()),
                bounds: WindowBounds { x: 0.0, y: 0.0, width: 700.0, height: 400.0 },
            },
            DiscoveredWindow {
                window_id: 102,
                pid: 5002,
                owner_name: Some("java".to_owned()),
                title: Some("Minecraft Forge".to_owned()),
                bounds: WindowBounds { x: 10.0, y: 10.0, width: 700.0, height: 400.0 },
            },
            DiscoveredWindow {
                window_id: 103,
                pid: 5003,
                owner_name: Some("java".to_owned()),
                title: Some("Minecraft NeoForge".to_owned()),
                bounds: WindowBounds { x: 20.0, y: 20.0, width: 700.0, height: 400.0 },
            },
        ];

        let snap = orch.refresh_read_only_snapshot(
            1000,
            5000,
            0,
            &candidates,
            &discovered,
            vec![disp()],
            true,
            |pid| {
                (
                    Some(PeerIdentity {
                        pid,
                        pid_version: 1,
                        audit_token: [pid as u32, 0, 0, 0, 0, 0, 0, 0],
                    }),
                    Some(ProcessStartTime {
                        seconds: 1_700_000_000,
                        microseconds: 0,
                    }),
                    JvmProcessLiveness::Running,
                )
            },
        );

        assert_eq!(snap.windows.len(), 3);
        assert!(snap.windows.iter().all(|w| w.identity_verified));
        assert!(!snap.transaction.mutation_gate_enabled);
        assert!(!snap.transaction.transaction_ready);
        assert!(!snap.transaction.ax_executor_enabled);
        assert!(!snap.recovery.requires_repreflight);
        assert_eq!(snap.to_json_value()["window_count"], 3);
    }

    #[test]
    fn c1_orchestrator_detects_dropped_events_and_overlay_exit() {
        let mut orch = WindowOrchestrator::new(2);
        let snap1 = orch.refresh_read_only_snapshot(
            1000,
            500,
            0,
            &[],
            &[],
            vec![disp()],
            false,
            |_| (None, None, JvmProcessLiveness::IdentityUnconfirmed),
        );
        // Overlay exited + SnapshotRefreshed = 2 events. Next refresh pushes more and drops old ones.
        let snap2 = orch.refresh_read_only_snapshot(
            2000,
            500,
            0,
            &[],
            &[],
            vec![disp()],
            false,
            |_| (None, None, JvmProcessLiveness::IdentityUnconfirmed),
        );
        assert!(snap1.recovery.requires_repreflight);
        assert!(snap2.stale);
        assert!(snap2.dropped_events >= 1);
        assert!(snap2.history_incomplete);
    }

    #[test]
    fn d1_detects_window_removal_session_reset_and_topology_invalidation() {
        let mut orch = WindowOrchestrator::new(16);
        let cands = vec![
            OrchestratorWindowCandidate {
                loader: LoaderKind::Fabric,
                window_id: 25401,
                pid: 5962,
                expected_identity: None,
                expected_start_time: None,
                expected_owner: None,
                expected_title: None,
            },
            OrchestratorWindowCandidate {
                loader: LoaderKind::NeoForge,
                window_id: 25383,
                pid: 6169,
                expected_identity: None,
                expected_start_time: None,
                expected_owner: None,
                expected_title: None,
            },
        ];
        let disc = vec![
            DiscoveredWindow {
                window_id: 25401,
                pid: 5962,
                owner_name: Some("java".to_owned()),
                title: Some("Fabric 1.21.4".to_owned()),
                bounds: WindowBounds {
                    x: 0.0,
                    y: 0.0,
                    width: 800.0,
                    height: 600.0,
                },
            },
            DiscoveredWindow {
                window_id: 25383,
                pid: 6169,
                owner_name: Some("java".to_owned()),
                title: Some("NeoForge 1.21.4".to_owned()),
                bounds: WindowBounds {
                    x: 800.0,
                    y: 0.0,
                    width: 800.0,
                    height: 600.0,
                },
            },
        ];

        let s1 = orch.refresh_read_only_snapshot(
            100,
            5000,
            0,
            &cands,
            &disc,
            vec![disp()],
            true,
            |pid| (Some(PeerIdentity { pid, pid_version: 1, audit_token: [1; 8] }), Some(ProcessStartTime { seconds: 10, microseconds: 0 }), JvmProcessLiveness::Running),
        );
        assert_eq!(s1.state_version, 1);
        assert!(!s1.session_reset_detected);

        let s2 = orch.refresh_read_only_snapshot(
            200,
            5000,
            s1.seq,
            &cands[..1],
            &disc[..1],
            vec![disp()],
            true,
            |pid| (Some(PeerIdentity { pid, pid_version: 1, audit_token: [1; 8] }), Some(ProcessStartTime { seconds: 10, microseconds: 0 }), JvmProcessLiveness::Running),
        );
        assert_eq!(s2.state_version, 2);
        assert!(s2.recent_events.iter().any(|e| matches!(e.kind, OrchestratorEventKind::WindowLost { window_id: 25383, .. })));

        let mut second_disp = disp();
        second_disp.display_id = 2;
        second_disp.is_main = false;
        let s3 = orch.refresh_read_only_snapshot(
            300,
            5000,
            9999,
            &cands[..1],
            &disc[..1],
            vec![disp(), second_disp],
            true,
            |pid| (Some(PeerIdentity { pid, pid_version: 1, audit_token: [1; 8] }), Some(ProcessStartTime { seconds: 10, microseconds: 0 }), JvmProcessLiveness::Running),
        );
        assert!(s3.session_reset_detected);
        assert!(s3.history_incomplete);
        assert!(!s3.topology.valid);
    }

    #[test]
    fn e1_concurrent_multi_thread_updates_maintain_monotonic_version_and_consistency() {
        let conc = ConcurrentWindowOrchestrator::new(32);
        let mut handles = Vec::new();
        for tid in 0..4u64 {
            let c = conc.clone();
            handles.push(std::thread::spawn(move || {
                for step in 0..25u64 {
                    let snap = c.refresh_read_only_snapshot(
                        1000 + tid * 100 + step,
                        5000,
                        0,
                        &[],
                        &[],
                        vec![disp()],
                        true,
                        |_| (None, None, JvmProcessLiveness::IdentityUnconfirmed),
                    );
                    assert!(!snap.transaction.mutation_gate_enabled);
                    assert!(!snap.transaction.transaction_ready);
                    assert!(snap
                        .recent_events
                        .iter()
                        .all(|e| e.state_version <= snap.state_version && e.seq <= snap.seq));
                }
            }));
        }
        for _ in 0..4 {
            let c = conc.clone();
            handles.push(std::thread::spawn(move || {
                let mut prev_ver = 0u64;
                for _ in 0..40 {
                    if let Some(snap) = c.latest_snapshot() {
                        assert!(snap.state_version >= prev_ver);
                        prev_ver = snap.state_version;
                        assert!(!snap.transaction.mutation_gate_enabled);
                    }
                    std::thread::yield_now();
                }
            }));
        }
        for h in handles {
            h.join().expect("thread must not panic");
        }
        let final_snap = conc.latest_snapshot().unwrap();
        assert_eq!(final_snap.state_version, 100);
    }

    #[test]
    fn e1_interleaved_pid_reuse_exit_restart_never_restores_old_identity_auth() {
        let mut orch = WindowOrchestrator::new(16);
        let old_id = PeerIdentity {
            pid: 5962,
            pid_version: 10,
            audit_token: [11, 9, 0, 0, 0, 0, 0, 0],
        };
        let old_st = ProcessStartTime {
            seconds: 1_700_000_100,
            microseconds: 0,
        };
        let cands = vec![OrchestratorWindowCandidate {
            loader: LoaderKind::Fabric,
            window_id: 25401,
            pid: 5962,
            expected_identity: Some(old_id.clone()),
            expected_start_time: Some(old_st.clone()),
            expected_owner: Some("java".to_owned()),
            expected_title: Some("Fabric".to_owned()),
        }];
        let disc = vec![DiscoveredWindow {
            window_id: 25401,
            pid: 5962,
            owner_name: Some("java".to_owned()),
            title: Some("Fabric".to_owned()),
            bounds: WindowBounds {
                x: 0.0,
                y: 0.0,
                width: 800.0,
                height: 600.0,
            },
        }];

        // Step 1: Verified
        let s1 = orch.refresh_read_only_snapshot(
            100,
            5000,
            0,
            &cands,
            &disc,
            vec![disp()],
            true,
            |_| (Some(old_id.clone()), Some(old_st.clone()), JvmProcessLiveness::Running),
        );
        assert!(s1.windows[0].identity_verified);

        // Step 2: Process exits
        let s2 = orch.refresh_read_only_snapshot(
            200,
            5000,
            s1.seq,
            &cands,
            &disc,
            vec![disp()],
            true,
            |_| (None, None, JvmProcessLiveness::Exited { exit_code: Some(1) }),
        );
        assert!(!s2.windows[0].identity_verified);

        // Step 3: PID 5962 reused by a new process with bumped pid_version & start_time
        let reused_id = PeerIdentity {
            pid: 5962,
            pid_version: 11,
            audit_token: [99, 0, 0, 0, 0, 0, 0, 0],
        };
        let reused_st = ProcessStartTime {
            seconds: 1_700_000_999,
            microseconds: 0,
        };
        let s3 = orch.refresh_read_only_snapshot(
            300,
            5000,
            s2.seq,
            &cands,
            &disc,
            vec![disp()],
            true,
            |_| (Some(reused_id.clone()), Some(reused_st.clone()), JvmProcessLiveness::Running),
        );
        assert!(
            !s3.windows[0].identity_verified,
            "reused PID with new pid_version/start_time must NEVER satisfy old identity"
        );
        assert!(s3.recovery.requires_repreflight);
    }

    #[test]
    fn f4_scales_to_sixteen_windows_and_large_event_buffer() {
        let mut orch = WindowOrchestrator::new(1024);
        let mut cands = Vec::new();
        let mut disc = Vec::new();
        for i in 0..16u32 {
            let loader = match i % 3 {
                0 => LoaderKind::Fabric,
                1 => LoaderKind::Forge,
                _ => LoaderKind::NeoForge,
            };
            let wid = 30000 + i;
            let pid = 7000 + i;
            cands.push(OrchestratorWindowCandidate {
                loader,
                window_id: wid,
                pid,
                expected_identity: None,
                expected_start_time: None,
                expected_owner: Some("java".to_owned()),
                expected_title: None,
            });
            disc.push(DiscoveredWindow {
                window_id: wid,
                pid,
                owner_name: Some("java".to_owned()),
                title: Some(format!("MC Client {i}")),
                bounds: WindowBounds {
                    x: (i as f64) * 50.0,
                    y: 0.0,
                    width: 640.0,
                    height: 480.0,
                },
            });
        }
        let s = orch.refresh_read_only_snapshot(
            1000,
            5000,
            0,
            &cands,
            &disc,
            vec![disp()],
            true,
            |pid| {
                (
                    Some(PeerIdentity {
                        pid,
                        pid_version: 1,
                        audit_token: [1; 8],
                    }),
                    Some(ProcessStartTime {
                        seconds: 100,
                        microseconds: 0,
                    }),
                    JvmProcessLiveness::Running,
                )
            },
        );
        assert_eq!(s.windows.len(), 16);
        assert!(s.windows.iter().all(|w| w.identity_verified));
        assert!(!s.transaction.mutation_gate_enabled);
        assert_eq!(s.recent_events.len(), 17); // 16 WindowDiscovered + 1 SnapshotRefreshed
    }

    #[test]
    fn g6_g7_scales_to_32_64_128_windows_dynamic_churn_and_topology_hotplug() {
        use crate::window_orchestrator::lifecycle::JvmLifecycleManager;

        for &count in &[32u32, 64u32, 128u32] {
            let mut orch = WindowOrchestrator::new(2048);
            let mut lifecycle = JvmLifecycleManager::new();
            let mut latencies_us = Vec::new();
            let mut cands = Vec::with_capacity(count as usize);
            let mut disc = Vec::with_capacity(count as usize);
            for i in 0..count {
                let loader = match i % 3 {
                    0 => LoaderKind::Fabric,
                    1 => LoaderKind::Forge,
                    _ => LoaderKind::NeoForge,
                };
                let wid = 40000 + i;
                let pid = 8000 + i;
                cands.push(OrchestratorWindowCandidate {
                    loader,
                    window_id: wid,
                    pid,
                    expected_identity: None,
                    expected_start_time: None,
                    expected_owner: Some("java".to_owned()),
                    expected_title: None,
                });
                disc.push(DiscoveredWindow {
                    window_id: wid,
                    pid,
                    owner_name: Some("java".to_owned()),
                    title: Some(format!("Scale-{count}-{i}")),
                    bounds: WindowBounds {
                        x: (i as f64) * 10.0,
                        y: 0.0,
                        width: 640.0,
                        height: 480.0,
                    },
                });
                lifecycle.record_observation(loader, pid, JvmProcessLiveness::Running);
            }

            // 10 dynamic churn rounds (subset join/leave + PID reuse)
            let mut last_seq = 0u64;
            for r in 0..10u64 {
                let active_len = if r % 2 == 0 {
                    count as usize
                } else {
                    (count as usize) - 4
                };
                let t0 = std::time::Instant::now();
                let s = orch.refresh_read_only_snapshot(
                    1000 + r * 50,
                    5000,
                    last_seq,
                    &cands[..active_len],
                    &disc[..active_len],
                    vec![disp()],
                    true,
                    |pid| {
                        (
                            Some(PeerIdentity {
                                pid,
                                pid_version: if r == 5 && pid == 8000 { 99 } else { 1 },
                                audit_token: [1; 8],
                            }),
                            Some(ProcessStartTime {
                                seconds: 100,
                                microseconds: 0,
                            }),
                            JvmProcessLiveness::Running,
                        )
                    },
                );
                latencies_us.push(t0.elapsed().as_micros() as u64);
                assert_eq!(s.windows.len(), active_len);
                assert!(!s.transaction.mutation_gate_enabled);
                assert!(!s.transaction.transaction_ready);
                last_seq = s.seq;
            }
            latencies_us.sort_unstable();
            let p95 = latencies_us[(latencies_us.len() * 95) / 100];
            let p99 = latencies_us[(latencies_us.len() * 99) / 100];
            let max_us = *latencies_us.last().unwrap();
            println!("[G6_SCALE] windows={count} p95_us={p95} p99_us={p99} max_us={max_us}");

            // G-7: Display hotplug invalidates topology baseline
            let mut hotplug = disp();
            hotplug.display_id = 99;
            hotplug.is_main = false;
            hotplug.scale_x = 1.0;
            hotplug.scale_y = 1.0;
            let s_hot = orch.refresh_read_only_snapshot(
                9000,
                5000,
                last_seq,
                &cands,
                &disc,
                vec![disp(), hotplug],
                true,
                |pid| {
                    (
                        Some(PeerIdentity {
                            pid,
                            pid_version: 1,
                            audit_token: [1; 8],
                        }),
                        Some(ProcessStartTime {
                            seconds: 100,
                            microseconds: 0,
                        }),
                        JvmProcessLiveness::Running,
                    )
                },
            );
            assert!(!s_hot.topology.valid);
            assert!(s_hot.recovery.requires_repreflight);
        }
    }
}
