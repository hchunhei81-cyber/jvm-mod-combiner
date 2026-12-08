use crate::window_discovery::{DiscoveredWindow, WindowBounds};
use crate::window_peer::{PeerIdentity, ProcessStartTime};
use crate::window_transaction_adapter::JvmProcessLiveness;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LoaderKind {
    Fabric,
    Forge,
    NeoForge,
}

impl LoaderKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Fabric => "fabric",
            Self::Forge => "forge",
            Self::NeoForge => "neoforge",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct OrchestratorWindowCandidate {
    pub loader: LoaderKind,
    pub window_id: u32,
    pub pid: u32,
    pub expected_identity: Option<PeerIdentity>,
    pub expected_start_time: Option<ProcessStartTime>,
    pub expected_owner: Option<String>,
    pub expected_title: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ManagedWindowState {
    pub loader: LoaderKind,
    pub window_id: u32,
    pub pid: u32,
    pub owner_name: Option<String>,
    pub title: String,
    pub bounds: WindowBounds,
    pub peer_identity: Option<PeerIdentity>,
    pub start_time: Option<ProcessStartTime>,
    pub liveness: JvmProcessLiveness,
    pub identity_verified: bool,
}

pub fn verify_managed_windows(
    candidates: &[OrchestratorWindowCandidate],
    discovered: &[DiscoveredWindow],
    mut check_process: impl FnMut(u32) -> (Option<PeerIdentity>, Option<ProcessStartTime>, JvmProcessLiveness),
) -> Vec<ManagedWindowState> {
    let mut results = Vec::with_capacity(candidates.len());
    for c in candidates {
        let mut matches = discovered.iter().filter(|w| w.window_id == c.window_id);
        let found = matches.next().filter(|_| matches.next().is_none());
        let (peer_id, start_time, liveness) = check_process(c.pid);

        match found {
            Some(win) => {
                let title = win.title.clone().unwrap_or_default();
                let pid_ok = win.pid == c.pid;
                let owner_ok = c
                    .expected_owner
                    .as_ref()
                    .is_none_or(|o| win.owner_name.as_ref() == Some(o));
                let title_ok = c
                    .expected_title
                    .as_ref()
                    .is_none_or(|t| t == &title)
                    && !title.trim().is_empty();
                let peer_ok = peer_id.is_some()
                    && c.expected_identity
                        .as_ref()
                        .is_none_or(|exp| peer_id.as_ref() == Some(exp));
                let st_ok = start_time.is_some()
                    && c.expected_start_time
                        .as_ref()
                        .is_none_or(|exp| start_time.as_ref() == Some(exp));
                let identity_verified = pid_ok
                    && owner_ok
                    && title_ok
                    && peer_ok
                    && st_ok
                    && matches!(liveness, JvmProcessLiveness::Running);

                results.push(ManagedWindowState {
                    loader: c.loader,
                    window_id: win.window_id,
                    pid: win.pid,
                    owner_name: win.owner_name.clone(),
                    title,
                    bounds: win.bounds.clone(),
                    peer_identity: peer_id,
                    start_time,
                    liveness,
                    identity_verified,
                });
            }
            None => {
                let effective_liveness = match liveness {
                    JvmProcessLiveness::Running => JvmProcessLiveness::IdentityUnconfirmed,
                    other => other,
                };
                results.push(ManagedWindowState {
                    loader: c.loader,
                    window_id: c.window_id,
                    pid: c.pid,
                    owner_name: c.expected_owner.clone(),
                    title: c.expected_title.clone().unwrap_or_default(),
                    bounds: WindowBounds {
                        x: 0.0,
                        y: 0.0,
                        width: 0.0,
                        height: 0.0,
                    },
                    peer_identity: peer_id,
                    start_time,
                    liveness: effective_liveness,
                    identity_verified: false,
                });
            }
        }
    }
    results
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JvmProcessRecord {
    pub loader: LoaderKind,
    pub pid: u32,
    pub restarts: u64,
    pub consecutive_unresponsive: u32,
    pub last_liveness: JvmProcessLiveness,
    pub healthy: bool,
}

/// F-9: Tracks multi-JVM launch, exit, crash, unresponsive, and restart health.
#[derive(Debug, Default, Clone)]
pub struct JvmLifecycleManager {
    records: Vec<JvmProcessRecord>,
}

impl JvmLifecycleManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record_observation(&mut self, loader: LoaderKind, pid: u32, liveness: JvmProcessLiveness) {
        let healthy = matches!(liveness, JvmProcessLiveness::Running);
        if let Some(existing) = self.records.iter_mut().find(|r| r.loader == loader) {
            if existing.pid != pid {
                existing.restarts += 1;
                existing.pid = pid;
                existing.consecutive_unresponsive = 0;
            }
            if matches!(liveness, JvmProcessLiveness::Unresponsive) {
                existing.consecutive_unresponsive += 1;
            } else if healthy {
                existing.consecutive_unresponsive = 0;
            }
            existing.last_liveness = liveness;
            existing.healthy = healthy;
        } else {
            self.records.push(JvmProcessRecord {
                loader,
                pid,
                restarts: 0,
                consecutive_unresponsive: if matches!(liveness, JvmProcessLiveness::Unresponsive) {
                    1
                } else {
                    0
                },
                last_liveness: liveness,
                healthy,
            });
        }
    }

    pub fn unhealthy_loaders(&self) -> Vec<LoaderKind> {
        self.records
            .iter()
            .filter(|r| !r.healthy)
            .map(|r| r.loader)
            .collect()
    }

    pub fn records(&self) -> &[JvmProcessRecord] {
        &self.records
    }
}

#[cfg(test)]
mod f9_tests {
    use super::*;

    #[test]
    fn f9_jvm_lifecycle_manager_tracks_exit_crash_unresponsive_and_restarts() {
        let mut mgr = JvmLifecycleManager::new();
        mgr.record_observation(LoaderKind::Fabric, 1001, JvmProcessLiveness::Running);
        mgr.record_observation(LoaderKind::NeoForge, 1002, JvmProcessLiveness::Running);
        assert!(mgr.unhealthy_loaders().is_empty());

        mgr.record_observation(LoaderKind::Fabric, 1001, JvmProcessLiveness::Unresponsive);
        mgr.record_observation(LoaderKind::Fabric, 1001, JvmProcessLiveness::Unresponsive);
        assert_eq!(mgr.unhealthy_loaders(), vec![LoaderKind::Fabric]);
        assert_eq!(mgr.records()[0].consecutive_unresponsive, 2);

        mgr.record_observation(LoaderKind::Fabric, 1001, JvmProcessLiveness::Crashed { signal: Some(11) });
        assert_eq!(mgr.unhealthy_loaders(), vec![LoaderKind::Fabric]);

        // Restart with new PID
        mgr.record_observation(LoaderKind::Fabric, 2001, JvmProcessLiveness::Running);
        assert!(mgr.unhealthy_loaders().is_empty());
        assert_eq!(mgr.records()[0].restarts, 1);
        assert_eq!(mgr.records()[0].consecutive_unresponsive, 0);
    }
}
