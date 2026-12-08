use std::collections::HashMap;

use crate::window_peer::{PeerIdentity, ProcessStartTime};
use crate::window_transaction_adapter::JvmProcessLiveness;

pub struct FakeJvmCluster {
    pub processes: HashMap<u32, (PeerIdentity, ProcessStartTime, JvmProcessLiveness)>,
}

impl FakeJvmCluster {
    pub fn new() -> Self {
        let mut processes = HashMap::new();
        processes.insert(
            5962,
            (
                PeerIdentity {
                    pid: 5962,
                    pid_version: 10,
                    audit_token: [11, 9, 0, 0, 0, 0, 0, 0],
                },
                ProcessStartTime {
                    seconds: 1_700_000_100,
                    microseconds: 0,
                },
                JvmProcessLiveness::Running,
            ),
        );
        processes.insert(
            6169,
            (
                PeerIdentity {
                    pid: 6169,
                    pid_version: 20,
                    audit_token: [22, 9, 0, 0, 0, 0, 0, 0],
                },
                ProcessStartTime {
                    seconds: 1_700_000_200,
                    microseconds: 0,
                },
                JvmProcessLiveness::Running,
            ),
        );
        Self { processes }
    }

    pub fn crash(&mut self, pid: u32, signal: i32) {
        if let Some(entry) = self.processes.get_mut(&pid) {
            entry.2 = JvmProcessLiveness::Crashed {
                signal: Some(signal),
            };
        }
    }

    pub fn reuse_pid(&mut self, pid: u32) {
        if let Some(entry) = self.processes.get_mut(&pid) {
            entry.0.pid_version += 1;
            entry.1.seconds += 500;
        }
    }

    pub fn check(
        &self,
        pid: u32,
    ) -> (Option<PeerIdentity>, Option<ProcessStartTime>, JvmProcessLiveness) {
        match self.processes.get(&pid) {
            Some((id, st, live)) => (Some(id.clone()), Some(st.clone()), *live),
            None => (None, None, JvmProcessLiveness::IdentityUnconfirmed),
        }
    }
}
