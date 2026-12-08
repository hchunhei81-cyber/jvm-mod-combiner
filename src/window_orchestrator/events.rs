use std::collections::VecDeque;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OrchestratorEventKind {
    SnapshotRefreshed,
    WindowDiscovered { window_id: u32, loader: String },
    WindowLost { window_id: u32, loader: String },
    IdentityChanged { window_id: u32, reason: String },
    TopologyChanged { reason: String },
    OverlayStatusChanged { status: String },
    RecoveryEvaluated { state: String },
    HeartbeatMissed { subsystem: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrchestratorEvent {
    pub seq: u64,
    pub state_version: u64,
    pub timestamp_ms: u64,
    pub kind: OrchestratorEventKind,
    pub detail: String,
}

#[derive(Debug, Clone)]
pub struct EventRingBuffer {
    capacity: usize,
    next_seq: u64,
    events: VecDeque<OrchestratorEvent>,
}

impl EventRingBuffer {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            next_seq: 1,
            events: VecDeque::with_capacity(capacity.max(1)),
        }
    }

    pub fn push(
        &mut self,
        state_version: u64,
        timestamp_ms: u64,
        kind: OrchestratorEventKind,
        detail: impl Into<String>,
    ) -> OrchestratorEvent {
        let seq = self.next_seq;
        self.next_seq += 1;
        let event = OrchestratorEvent {
            seq,
            state_version,
            timestamp_ms,
            kind,
            detail: detail.into(),
        };
        if self.events.len() == self.capacity {
            self.events.pop_front();
        }
        self.events.push_back(event.clone());
        event
    }

    pub fn since_seq(&self, last_seen_seq: u64) -> (Vec<OrchestratorEvent>, u64) {
        let (list, dropped, _) = self.since_seq_checked(last_seen_seq);
        (list, dropped)
    }

    /// Returns `(events_after_last_seen, dropped_count, sequence_regression_detected)`.
    /// If `last_seen_seq > self.latest_seq()`, the consumer's cursor came from a
    /// restarted/reset orchestrator session; we return all buffered events and flag
    /// `sequence_regression_detected = true` instead of silently returning empty.
    pub fn since_seq_checked(&self, last_seen_seq: u64) -> (Vec<OrchestratorEvent>, u64, bool) {
        let latest = self.latest_seq();
        if last_seen_seq > latest {
            return (self.events.iter().cloned().collect(), 0, true);
        }
        let oldest_seq = self.events.front().map(|e| e.seq).unwrap_or(self.next_seq);
        let dropped = if last_seen_seq + 1 < oldest_seq {
            oldest_seq - (last_seen_seq + 1)
        } else {
            0
        };
        let list = self
            .events
            .iter()
            .filter(|e| e.seq > last_seen_seq)
            .cloned()
            .collect();
        (list, dropped, false)
    }

    pub fn oldest_seq(&self) -> u64 {
        self.events.front().map(|e| e.seq).unwrap_or(self.next_seq)
    }

    pub fn latest_seq(&self) -> u64 {
        self.next_seq.saturating_sub(1)
    }

    pub fn len(&self) -> usize {
        self.events.len()
    }
}
