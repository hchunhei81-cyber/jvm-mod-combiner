use std::collections::{HashMap, VecDeque};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DataBusAuthority {
    FabricAuthoritative,
    NeoForgeMirror,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataBusEntityState {
    pub entity_id: String,
    pub authoritative_seq: u64,
    pub payload: String,
    pub deleted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DataBusEntityOp {
    Upsert(String),
    Delete,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataBusAck {
    pub request_id: String,
    pub entity_id: String,
    pub authoritative_seq: u64,
    pub duplicate: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DataBusRejectReason {
    MirrorAuthorityViolation,
    StaleAuthoritySession { expected: String, got: String },
    SeqMismatch { expected: u64, got: u64 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DataBusApplyResult {
    Applied(DataBusAck),
    DuplicateCached(DataBusAck),
    Rejected(DataBusRejectReason),
}

/// F-7 / G-1..G-4: Reliable DataBus state & message protocol separating Fabric
/// authoritative state from NeoForge mirror state, with session rotation, entity
/// create/update/delete, request deduplication, ACK, and incremental recovery.
pub struct DataBusReliabilityRouter {
    active_authority_session_id: String,
    next_global_seq: u64,
    entities: HashMap<String, DataBusEntityState>,
    seen_requests: HashMap<String, DataBusAck>,
    seen_order: VecDeque<String>,
    max_seen_requests: usize,
    recovery_log: VecDeque<(u64, DataBusEntityState)>,
    max_recovery_log: usize,
}

impl DataBusReliabilityRouter {
    pub fn new(max_seen_requests: usize, max_recovery_log: usize) -> Self {
        Self::with_session("fabric-session-1", max_seen_requests, max_recovery_log)
    }

    pub fn with_session(
        authority_session_id: impl Into<String>,
        max_seen_requests: usize,
        max_recovery_log: usize,
    ) -> Self {
        Self {
            active_authority_session_id: authority_session_id.into(),
            next_global_seq: 1,
            entities: HashMap::new(),
            seen_requests: HashMap::new(),
            seen_order: VecDeque::new(),
            max_seen_requests: max_seen_requests.max(1),
            recovery_log: VecDeque::new(),
            max_recovery_log: max_recovery_log.max(1),
        }
    }

    pub fn rotate_authority_session(&mut self, new_session_id: impl Into<String>) {
        self.active_authority_session_id = new_session_id.into();
    }

    pub fn active_authority_session(&self) -> &str {
        &self.active_authority_session_id
    }

    pub fn apply_message(
        &mut self,
        request_id: &str,
        sender: DataBusAuthority,
        entity_id: &str,
        expected_entity_seq: u64,
        payload: impl Into<String>,
    ) -> DataBusApplyResult {
        let session = self.active_authority_session_id.clone();
        self.apply_operation(
            request_id,
            &session,
            sender,
            entity_id,
            expected_entity_seq,
            DataBusEntityOp::Upsert(payload.into()),
        )
    }

    pub fn apply_operation(
        &mut self,
        request_id: &str,
        session_id: &str,
        sender: DataBusAuthority,
        entity_id: &str,
        expected_entity_seq: u64,
        op: DataBusEntityOp,
    ) -> DataBusApplyResult {
        if let Some(cached) = self.seen_requests.get(request_id) {
            let mut dup = cached.clone();
            dup.duplicate = true;
            return DataBusApplyResult::DuplicateCached(dup);
        }
        if sender != DataBusAuthority::FabricAuthoritative {
            return DataBusApplyResult::Rejected(DataBusRejectReason::MirrorAuthorityViolation);
        }
        if session_id != self.active_authority_session_id {
            return DataBusApplyResult::Rejected(DataBusRejectReason::StaleAuthoritySession {
                expected: self.active_authority_session_id.clone(),
                got: session_id.to_owned(),
            });
        }

        let current_seq = self
            .entities
            .get(entity_id)
            .map(|e| e.authoritative_seq)
            .unwrap_or(0);
        if expected_entity_seq != current_seq {
            return DataBusApplyResult::Rejected(DataBusRejectReason::SeqMismatch {
                expected: current_seq,
                got: expected_entity_seq,
            });
        }

        let new_entity_seq = current_seq + 1;
        let (payload, deleted) = match op {
            DataBusEntityOp::Upsert(p) => (p, false),
            DataBusEntityOp::Delete => (String::new(), true),
        };
        let state = DataBusEntityState {
            entity_id: entity_id.to_owned(),
            authoritative_seq: new_entity_seq,
            payload,
            deleted,
        };
        self.entities.insert(entity_id.to_owned(), state.clone());

        let global_seq = self.next_global_seq;
        self.next_global_seq += 1;
        if self.recovery_log.len() == self.max_recovery_log {
            self.recovery_log.pop_front();
        }
        self.recovery_log.push_back((global_seq, state));

        let ack = DataBusAck {
            request_id: request_id.to_owned(),
            entity_id: entity_id.to_owned(),
            authoritative_seq: new_entity_seq,
            duplicate: false,
        };
        if self.seen_order.len() == self.max_seen_requests {
            if let Some(oldest) = self.seen_order.pop_front() {
                self.seen_requests.remove(&oldest);
            }
        }
        self.seen_order.push_back(request_id.to_owned());
        self.seen_requests.insert(request_id.to_owned(), ack.clone());
        DataBusApplyResult::Applied(ack)
    }

    pub fn latest_global_seq(&self) -> u64 {
        self.next_global_seq.saturating_sub(1)
    }

    pub fn recover_since(&self, last_global_seq: u64) -> (Vec<DataBusEntityState>, u64) {
        let oldest = self
            .recovery_log
            .front()
            .map(|(seq, _)| *seq)
            .unwrap_or(self.next_global_seq);
        let dropped = if last_global_seq + 1 < oldest {
            oldest - (last_global_seq + 1)
        } else {
            0
        };
        let list = self
            .recovery_log
            .iter()
            .filter(|(seq, _)| *seq > last_global_seq)
            .map(|(_, st)| st.clone())
            .collect();
        (list, dropped)
    }

    pub fn get_entity(&self, entity_id: &str) -> Option<&DataBusEntityState> {
        self.entities.get(entity_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn f7_databus_ack_dedup_authority_and_recovery() {
        let mut bus = DataBusReliabilityRouter::new(16, 16);

        // Mirror cannot mutate authoritative Fabric entity state
        assert_eq!(
            bus.apply_message("req-0", DataBusAuthority::NeoForgeMirror, "player-1", 0, "bad"),
            DataBusApplyResult::Rejected(DataBusRejectReason::MirrorAuthorityViolation)
        );

        // Authoritative Fabric update succeeds with ACK
        assert_eq!(
            bus.apply_message("req-1", DataBusAuthority::FabricAuthoritative, "player-1", 0, "hp=20"),
            DataBusApplyResult::Applied(DataBusAck {
                request_id: "req-1".to_owned(),
                entity_id: "player-1".to_owned(),
                authoritative_seq: 1,
                duplicate: false,
            })
        );

        // Duplicate request returns cached ACK without double-applying
        assert_eq!(
            bus.apply_message("req-1", DataBusAuthority::FabricAuthoritative, "player-1", 0, "hp=20"),
            DataBusApplyResult::DuplicateCached(DataBusAck {
                request_id: "req-1".to_owned(),
                entity_id: "player-1".to_owned(),
                authoritative_seq: 1,
                duplicate: true,
            })
        );

        // Second authoritative update + reconnect recovery from seq 1
        assert!(matches!(
            bus.apply_message("req-2", DataBusAuthority::FabricAuthoritative, "player-1", 1, "hp=18"),
            DataBusApplyResult::Applied(_)
        ));
        let (recovered, dropped) = bus.recover_since(1);
        assert_eq!(dropped, 0);
        assert_eq!(recovered.len(), 1);
        assert_eq!(recovered[0].payload, "hp=18");
    }
}
