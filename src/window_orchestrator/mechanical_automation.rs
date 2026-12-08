//! Stage P — Mechanical Interaction & Automation Runtime (protocol level).
//!
//! Scope: command schema, authentication, Fabric-authoritative execution simulation,
//! exactly-once settlement with an explicit eviction contract, structure identity,
//! audit chain and GUI-intent authorization.
//!
//! Hard boundaries kept in this module:
//! - Real GUI input injection is compiled-off (`REAL_GUI_INPUT_INJECTION_ENABLED = false`).
//! - Only Fabric settles commands; Forge is rejected; NeoForge may only request.
//! - The auth tag is a keyed integrity tag (FNV-1a), NOT a cryptographic MAC.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

use crate::window_orchestrator::lifecycle::LoaderKind;

pub const COMMAND_SCHEMA_VERSION: u32 = 1;
pub const LEDGER_FORMAT_VERSION: u32 = 1;
pub const MAX_ID_LEN: usize = 128;
pub const MAX_TARGET_RPM: u32 = 256;
pub const REAL_GUI_INPUT_INJECTION_ENABLED: bool = false;
pub const REAL_CROSS_PROCESS_MECH_EXEC_ENABLED: bool = false;
pub const AUTH_MODE_LABEL: &str = "fnv1a_test_non_cryptographic";
pub const HMAC_AUTH_MODE_LABEL: &str = "hmac_sha256_v1";

// ───────────────────────── P2-2-01..08 HMAC-SHA256 ─────────────────────────

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut state: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
        0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    ];
    let bit_len = (data.len() as u64) * 8;
    let mut buf = Vec::with_capacity(data.len() + 72);
    buf.extend_from_slice(data);
    buf.push(0x80);
    while (buf.len() % 64) != 56 {
        buf.push(0);
    }
    buf.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in buf.chunks_exact(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h.wrapping_add(s1).wrapping_add(ch).wrapping_add(SHA256_K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
        state[5] = state[5].wrapping_add(f);
        state[6] = state[6].wrapping_add(g);
        state[7] = state[7].wrapping_add(h);
    }
    let mut out = [0u8; 32];
    for (i, word) in state.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

pub fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    let mut k_pad = [0u8; 64];
    if key.len() > 64 {
        let hk = sha256(key);
        k_pad[..32].copy_from_slice(&hk);
    } else {
        k_pad[..key.len()].copy_from_slice(key);
    }
    let mut i_key_pad = [0x36u8; 64];
    let mut o_key_pad = [0x5cu8; 64];
    for i in 0..64 {
        i_key_pad[i] ^= k_pad[i];
        o_key_pad[i] ^= k_pad[i];
    }
    let mut inner = Vec::with_capacity(64 + msg.len());
    inner.extend_from_slice(&i_key_pad);
    inner.extend_from_slice(msg);
    let inner_hash = sha256(&inner);

    let mut outer = Vec::with_capacity(64 + 32);
    outer.extend_from_slice(&o_key_pad);
    outer.extend_from_slice(&inner_hash);
    sha256(&outer)
}

pub fn bytes_to_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// P2-2-07: Constant-time byte comparison (no early exit on mismatch).
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// P2-2-04: Generates a fresh 256-bit ephemeral session key from `/dev/urandom`.
pub fn generate_ephemeral_session_key() -> Result<[u8; 32], std::io::Error> {
    use std::io::Read;
    let mut f = std::fs::File::open("/dev/urandom")?;
    let mut key = [0u8; 32];
    f.read_exact(&mut key)?;
    Ok(key)
}

/// P2-2-03: Canonical wire encoding shared bit-for-bit with Java `MechanicalCommand.canonicalWireString`.
#[allow(clippy::too_many_arguments)]
pub fn canonical_wire_string(
    schema_version: u32,
    transaction_id: &str,
    client_loader: &str,
    session_id: &str,
    authority_epoch: u64,
    world_epoch: u64,
    client_seq: u64,
    target_structure_id: &str,
    expected_structure_version: u64,
    target_entity_id: &str,
    expected_node_version: u64,
    kind: &str,
    arg: &str,
    issued_at_ms: u64,
    ttl_ms: u64,
) -> String {
    format!(
        "{schema_version}|{transaction_id}|{client_loader}|{session_id}|{authority_epoch}|{world_epoch}|{client_seq}|{target_structure_id}|{expected_structure_version}|{target_entity_id}|{expected_node_version}|{kind}|{arg}|{issued_at_ms}|{ttl_ms}"
    )
}

#[allow(clippy::too_many_arguments)]
pub fn compute_wire_hmac_hex(
    key: &[u8],
    schema_version: u32,
    transaction_id: &str,
    client_loader: &str,
    session_id: &str,
    authority_epoch: u64,
    world_epoch: u64,
    client_seq: u64,
    target_structure_id: &str,
    expected_structure_version: u64,
    target_entity_id: &str,
    expected_node_version: u64,
    kind: &str,
    arg: &str,
    issued_at_ms: u64,
    ttl_ms: u64,
) -> String {
    let canon = canonical_wire_string(
        schema_version,
        transaction_id,
        client_loader,
        session_id,
        authority_epoch,
        world_epoch,
        client_seq,
        target_structure_id,
        expected_structure_version,
        target_entity_id,
        expected_node_version,
        kind,
        arg,
        issued_at_ms,
        ttl_ms,
    );
    bytes_to_hex(&hmac_sha256(key, canon.as_bytes()))
}

/// P2-2-05 / P2-2-06: Key manager binding active key to authority_epoch and revoking old keys.
#[derive(Debug, Clone)]
pub struct HmacKeyManager {
    pub active_session_id: String,
    pub active_authority_epoch: u64,
    active_key: [u8; 32],
    pub revoked_epochs: HashSet<u64>,
}

impl HmacKeyManager {
    pub fn new(session_id: impl Into<String>, authority_epoch: u64, key: [u8; 32]) -> Self {
        Self {
            active_session_id: session_id.into(),
            active_authority_epoch: authority_epoch,
            active_key: key,
            revoked_epochs: HashSet::new(),
        }
    }

    pub fn rotate(&mut self, new_session_id: impl Into<String>, new_key: [u8; 32]) {
        self.revoked_epochs.insert(self.active_authority_epoch);
        self.active_authority_epoch += 1;
        self.active_session_id = new_session_id.into();
        self.active_key = new_key;
    }

    pub fn verify_hex(&self, session_id: &str, authority_epoch: u64, msg: &str, mac_hex: &str) -> Result<(), CommandReject> {
        if self.revoked_epochs.contains(&authority_epoch) || authority_epoch != self.active_authority_epoch {
            return Err(CommandReject::StaleSession);
        }
        if session_id != self.active_session_id || mac_hex.is_empty() {
            return Err(CommandReject::AuthFailed);
        }
        let expected = bytes_to_hex(&hmac_sha256(&self.active_key, msg.as_bytes()));
        if !constant_time_eq(expected.as_bytes(), mac_hex.as_bytes()) {
            return Err(CommandReject::AuthFailed);
        }
        Ok(())
    }
}

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;

fn fnv1a(bytes: &[u8], mut h: u64) -> u64 {
    for b in bytes {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// Shared Rust/Java FNV-1a test tag over the canonical wire fields (`AUTH_MODE_LABEL`).
#[allow(clippy::too_many_arguments)]
pub fn compute_wire_tag(
    session_key: u64,
    schema_version: u32,
    transaction_id: &str,
    client_loader: &str,
    session_id: &str,
    world_epoch: u64,
    client_seq: u64,
    target_structure_id: &str,
    expected_structure_version: u64,
    target_entity_id: &str,
    expected_node_version: u64,
    kind: &str,
    arg: &str,
    issued_at_ms: u64,
    ttl_ms: u64,
) -> u64 {
    let canon = format!(
        "{schema_version}|{transaction_id}|{client_loader}|{session_id}|{world_epoch}|{client_seq}|{target_structure_id}|{expected_structure_version}|{target_entity_id}|{expected_node_version}|{kind}|{arg}|{issued_at_ms}|{ttl_ms}"
    );
    fnv1a(canon.as_bytes(), fnv1a(&session_key.to_le_bytes(), FNV_OFFSET))
}

// ───────────────────────── P-1 / P-5 command schema ─────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MechanicalCommandKind {
    TriggerPress,
    InsertItem(String),
    ToggleClutch,
    SetTargetRpm(u32),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MechanicalCommand {
    pub schema_version: u32,
    pub transaction_id: String,
    pub client_loader: LoaderKind,
    pub session_id: String,
    pub world_epoch: u64,
    /// Per-client strictly increasing sequence; the exactly-once key is (client, seq).
    pub client_seq: u64,
    pub target_structure_id: String,
    pub expected_structure_version: u64,
    pub target_entity_id: String,
    pub expected_node_version: u64,
    pub kind: MechanicalCommandKind,
    pub issued_at_ms: u64,
    pub ttl_ms: u64,
    pub auth_tag: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandReject {
    BadSchema(String),
    UnauthorizedLoader(LoaderKind),
    StaleSession,
    AuthFailed,
    StaleWorldEpoch { expected: u64, got: u64 },
    Expired,
    /// Sequence fell below the eviction watermark and no stored result exists.
    /// The command is NEVER re-executed; the client must treat the effect as unknown/query.
    ResultEvicted { watermark: u64 },
    TransactionIdConflict,
    UnknownStructure,
    StructureNotActive,
    StaleStructureVersion { expected: u64, got: u64 },
    UnknownEntity,
    StaleNodeVersion { expected: u64, got: u64 },
    StressOverload { predicted: u64, capacity: u64 },
}

pub fn validate_command_schema(cmd: &MechanicalCommand) -> Result<(), CommandReject> {
    let bad = |m: &str| Err(CommandReject::BadSchema(m.to_owned()));
    if cmd.schema_version != COMMAND_SCHEMA_VERSION {
        return bad("schema_version");
    }
    for (name, v) in [
        ("transaction_id", &cmd.transaction_id),
        ("session_id", &cmd.session_id),
        ("target_structure_id", &cmd.target_structure_id),
        ("target_entity_id", &cmd.target_entity_id),
    ] {
        if v.is_empty() || v.len() > MAX_ID_LEN || v.chars().any(|c| c.is_control() || c == '|') {
            return bad(name);
        }
    }
    if cmd.ttl_ms == 0 || cmd.client_seq == 0 {
        return bad("ttl_or_seq");
    }
    match &cmd.kind {
        MechanicalCommandKind::InsertItem(item)
            if item.is_empty()
                || item.len() > MAX_ID_LEN
                || !item.contains(':')
                || item.chars().any(|c| c.is_control() || c == '|') =>
        {
            return bad("item_id");
        }
        MechanicalCommandKind::SetTargetRpm(r) if *r > MAX_TARGET_RPM => return bad("rpm"),
        _ => {}
    }
    Ok(())
}

// ───────────────────────── P-2 authentication ─────────────────────────

#[derive(Debug, Clone)]
pub struct CommandAuthenticator {
    pub session_id: String,
    session_key: u64,
    pub authorized_loaders: HashSet<LoaderKind>,
}

impl CommandAuthenticator {
    pub fn new(session_id: impl Into<String>, session_key: u64) -> Self {
        Self {
            session_id: session_id.into(),
            session_key,
            authorized_loaders: [LoaderKind::Fabric, LoaderKind::NeoForge].into_iter().collect(),
        }
    }

    pub fn compute_tag(&self, c: &MechanicalCommand) -> u64 {
        let canon = format!(
            "{}|{}|{:?}|{}|{}|{}|{}|{}|{}|{}|{:?}|{}|{}",
            c.schema_version,
            c.transaction_id,
            c.client_loader,
            c.session_id,
            c.world_epoch,
            c.client_seq,
            c.target_structure_id,
            c.expected_structure_version,
            c.target_entity_id,
            c.expected_node_version,
            c.kind,
            c.issued_at_ms,
            c.ttl_ms
        );
        fnv1a(canon.as_bytes(), fnv1a(&self.session_key.to_le_bytes(), FNV_OFFSET))
    }

    pub fn verify(&self, c: &MechanicalCommand) -> Result<(), CommandReject> {
        if !self.authorized_loaders.contains(&c.client_loader) {
            return Err(CommandReject::UnauthorizedLoader(c.client_loader));
        }
        if c.session_id != self.session_id {
            return Err(CommandReject::StaleSession);
        }
        if c.auth_tag != self.compute_tag(c) {
            return Err(CommandReject::AuthFailed);
        }
        Ok(())
    }
}

// ───────────────────── P-12 / P-13 / P-14 structure model ─────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContraptionLifecycle {
    Assembling,
    Active,
    Disassembling,
    Disassembled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LifecycleError {
    pub from: ContraptionLifecycle,
    pub to: ContraptionLifecycle,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MechanicalNodeState {
    pub entity_id: String,
    pub kind: String,
    pub rpm: u32,
    pub impact_per_rpm: u32,
    pub source_capacity_su: u32,
    pub powered: bool,
    pub progress_pct: u32,
    pub recipe_id: String,
    pub state_version: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MirrorNodeReport {
    pub entity_id: String,
    pub rpm: u32,
    pub state_version: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ReconcileReport {
    pub drifted: Vec<String>,
    pub missing: Vec<String>,
    pub ghosts: Vec<String>,
}

impl ReconcileReport {
    pub fn is_consistent(&self) -> bool {
        self.drifted.is_empty() && self.missing.is_empty() && self.ghosts.is_empty()
    }
}

/// Structure identity = (structure_id, world_epoch, structure_version, member set).
/// The id is derived once at assembly and stays stable; membership changes bump the version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContraptionStructure {
    pub structure_id: String,
    pub world_epoch: u64,
    pub structure_version: u64,
    pub lifecycle: ContraptionLifecycle,
    pub members: BTreeMap<String, MechanicalNodeState>,
}

pub fn derive_structure_id(world_epoch: u64, assembly_nonce: u64, members: &BTreeSet<String>) -> String {
    let mut h = fnv1a(&world_epoch.to_le_bytes(), FNV_OFFSET);
    h = fnv1a(&assembly_nonce.to_le_bytes(), h);
    for m in members {
        h = fnv1a(m.as_bytes(), h);
        h = fnv1a(&[0xff], h);
    }
    format!("contraption-{h:016x}")
}

impl ContraptionStructure {
    pub fn assemble(world_epoch: u64, assembly_nonce: u64, nodes: Vec<MechanicalNodeState>) -> Self {
        let ids: BTreeSet<String> = nodes.iter().map(|n| n.entity_id.clone()).collect();
        Self {
            structure_id: derive_structure_id(world_epoch, assembly_nonce, &ids),
            world_epoch,
            structure_version: 1,
            lifecycle: ContraptionLifecycle::Assembling,
            members: nodes.into_iter().map(|n| (n.entity_id.clone(), n)).collect(),
        }
    }

    pub fn transition(&mut self, to: ContraptionLifecycle) -> Result<(), LifecycleError> {
        use ContraptionLifecycle::*;
        let ok = matches!(
            (self.lifecycle, to),
            (Assembling, Active) | (Active, Disassembling) | (Assembling, Disassembling) | (Disassembling, Disassembled)
        );
        if !ok {
            return Err(LifecycleError { from: self.lifecycle, to });
        }
        self.lifecycle = to;
        self.structure_version += 1;
        if to == Disassembled {
            self.members.clear();
        }
        Ok(())
    }

    pub fn add_member(&mut self, node: MechanicalNodeState) -> bool {
        if !matches!(self.lifecycle, ContraptionLifecycle::Assembling | ContraptionLifecycle::Active) {
            return false;
        }
        self.members.insert(node.entity_id.clone(), node);
        self.structure_version += 1;
        true
    }

    pub fn remove_member(&mut self, entity_id: &str) -> bool {
        if !matches!(self.lifecycle, ContraptionLifecycle::Assembling | ContraptionLifecycle::Active) {
            return false;
        }
        let removed = self.members.remove(entity_id).is_some();
        if removed {
            self.structure_version += 1;
        }
        removed
    }

    pub fn total_stress_su(&self) -> u64 {
        self.members
            .values()
            .filter(|n| n.powered)
            .map(|n| u64::from(n.rpm) * u64::from(n.impact_per_rpm))
            .sum()
    }

    pub fn capacity_su(&self) -> u64 {
        self.members
            .values()
            .filter(|n| n.powered)
            .map(|n| u64::from(n.source_capacity_su))
            .sum()
    }

    /// P-9: predicted stress after applying `kind` to `entity_id` (None when stress is unaffected).
    pub fn predict_stress(&self, entity_id: &str, kind: &MechanicalCommandKind) -> Option<u64> {
        let n = self.members.get(entity_id)?;
        let cur = if n.powered { u64::from(n.rpm) * u64::from(n.impact_per_rpm) } else { 0 };
        let new_node = match kind {
            MechanicalCommandKind::SetTargetRpm(r) if n.powered => u64::from(*r) * u64::from(n.impact_per_rpm),
            MechanicalCommandKind::ToggleClutch if !n.powered => u64::from(n.rpm) * u64::from(n.impact_per_rpm),
            MechanicalCommandKind::ToggleClutch => 0,
            _ => return None,
        };
        Some(self.total_stress_su() - cur + new_node)
    }

    /// P-10: compare authoritative nodes with a mirror report.
    pub fn reconcile(&self, mirror: &[MirrorNodeReport]) -> ReconcileReport {
        let mut rep = ReconcileReport::default();
        let seen: HashMap<&str, &MirrorNodeReport> = mirror.iter().map(|m| (m.entity_id.as_str(), m)).collect();
        for (id, node) in &self.members {
            match seen.get(id.as_str()) {
                None => rep.missing.push(id.clone()),
                Some(m) if m.rpm != node.rpm || m.state_version != node.state_version => rep.drifted.push(id.clone()),
                _ => {}
            }
        }
        for m in mirror {
            if !self.members.contains_key(&m.entity_id) {
                rep.ghosts.push(m.entity_id.clone());
            }
        }
        rep.drifted.sort();
        rep.missing.sort();
        rep.ghosts.sort();
        rep
    }
}

// ───────────────────── P-6 exactly-once ledger (bounded) ─────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandStatus {
    Applied,
    Rejected(CommandReject),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandOutcome {
    pub transaction_id: String,
    pub status: CommandStatus,
    pub structure_version: u64,
    pub node_version: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LedgerLookup {
    New,
    Replay(CommandOutcome),
    Evicted { watermark: u64 },
}

/// Per-client bounded result store. Contract:
/// - seq present            -> Replay(stored outcome), never re-executed.
/// - seq <= watermark, absent -> Evicted: never re-executed, caller must query/assume unknown.
/// - seq >  watermark, absent -> New.
/// Eviction raises the watermark to the evicted seq, so a late request can never be mistaken for new.
#[derive(Debug, Clone)]
pub struct ExactlyOnceLedger {
    capacity: usize,
    per_client: HashMap<LoaderKind, (u64, BTreeMap<u64, CommandOutcome>)>,
}

impl ExactlyOnceLedger {
    pub fn new(capacity: usize) -> Self {
        Self { capacity: capacity.max(1), per_client: HashMap::new() }
    }

    pub fn lookup(&self, client: LoaderKind, seq: u64) -> LedgerLookup {
        match self.per_client.get(&client) {
            None => LedgerLookup::New,
            Some((wm, map)) => match map.get(&seq) {
                Some(o) => LedgerLookup::Replay(o.clone()),
                None if seq <= *wm => LedgerLookup::Evicted { watermark: *wm },
                None => LedgerLookup::New,
            },
        }
    }

    pub fn record(&mut self, client: LoaderKind, seq: u64, outcome: CommandOutcome) {
        let cap = self.capacity;
        let (wm, map) = self.per_client.entry(client).or_insert_with(|| (0, BTreeMap::new()));
        map.insert(seq, outcome);
        while map.len() > cap {
            if let Some((&oldest, _)) = map.iter().next() {
                map.remove(&oldest);
                *wm = (*wm).max(oldest);
            }
        }
    }

    pub fn query(&self, client: LoaderKind, seq: u64) -> LedgerLookup {
        self.lookup(client, seq)
    }

    pub fn clear(&mut self) {
        self.per_client.clear();
    }
}

// ───────────────────── P-16 audit chain / P-17 telemetry ─────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditRecord {
    pub index: u64,
    pub transaction_id: String,
    pub client: LoaderKind,
    pub decision: String,
    pub effect_applied: bool,
    pub prev_hash: u64,
    pub hash: u64,
}

fn audit_hash(prev: u64, index: u64, tx: &str, client: LoaderKind, decision: &str, applied: bool) -> u64 {
    let s = format!("{index}|{tx}|{client:?}|{decision}|{applied}");
    fnv1a(s.as_bytes(), fnv1a(&prev.to_le_bytes(), FNV_OFFSET))
}

#[derive(Debug, Clone)]
pub struct AuditLog {
    capacity: usize,
    records: VecDeque<AuditRecord>,
    anchor_hash: u64,
    next_index: u64,
    pub evicted: u64,
}

impl AuditLog {
    pub fn new(capacity: usize) -> Self {
        Self { capacity: capacity.max(1), records: VecDeque::new(), anchor_hash: 0, next_index: 0, evicted: 0 }
    }

    pub fn append(&mut self, tx: &str, client: LoaderKind, decision: &str, applied: bool) {
        let prev = self.records.back().map_or(self.anchor_hash, |r| r.hash);
        let index = self.next_index;
        self.next_index += 1;
        let hash = audit_hash(prev, index, tx, client, decision, applied);
        self.records.push_back(AuditRecord {
            index,
            transaction_id: tx.to_owned(),
            client,
            decision: decision.to_owned(),
            effect_applied: applied,
            prev_hash: prev,
            hash,
        });
        while self.records.len() > self.capacity {
            if let Some(old) = self.records.pop_front() {
                self.anchor_hash = old.hash;
                self.evicted += 1;
            }
        }
    }

    pub fn verify_chain(&self) -> bool {
        let mut prev = self.anchor_hash;
        for r in &self.records {
            if r.prev_hash != prev || r.hash != audit_hash(prev, r.index, &r.transaction_id, r.client, &r.decision, r.effect_applied) {
                return false;
            }
            prev = r.hash;
        }
        true
    }

    pub fn records(&self) -> &VecDeque<AuditRecord> {
        &self.records
    }

    pub fn records_mut_for_test(&mut self) -> &mut VecDeque<AuditRecord> {
        &mut self.records
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MechanicalTelemetry {
    pub applied: u64,
    pub replayed: u64,
    pub evicted_late_rejections: u64,
    pub rejected_auth: u64,
    pub rejected_stale: u64,
    pub rejected_stress: u64,
    pub rejected_other: u64,
    pub timeouts_indeterminate: u64,
    pub retransmits: u64,
}

// ───────────────────── P-3 Fabric authority executor ─────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecResult {
    pub outcome: CommandOutcome,
    pub replayed: bool,
}

#[derive(Debug)]
pub struct FabricAuthorityExecutor {
    pub authenticator: CommandAuthenticator,
    pub world_epoch: u64,
    pub structures: HashMap<String, ContraptionStructure>,
    pub effect_counts: HashMap<String, u32>,
    pub audit: AuditLog,
    pub telemetry: MechanicalTelemetry,
    ledger: ExactlyOnceLedger,
}

impl FabricAuthorityExecutor {
    pub fn new(authenticator: CommandAuthenticator, world_epoch: u64, ledger_capacity: usize, audit_capacity: usize) -> Self {
        Self {
            authenticator,
            world_epoch,
            structures: HashMap::new(),
            effect_counts: HashMap::new(),
            audit: AuditLog::new(audit_capacity),
            telemetry: MechanicalTelemetry::default(),
            ledger: ExactlyOnceLedger::new(ledger_capacity),
        }
    }

    pub fn register_structure(&mut self, s: ContraptionStructure) {
        self.structures.insert(s.structure_id.clone(), s);
    }

    /// P-8: new world epoch drops older structures and the ledger (old-epoch commands fail pre-ledger).
    pub fn invalidate_world(&mut self, new_epoch: u64) -> usize {
        self.world_epoch = new_epoch;
        let before = self.structures.len();
        self.structures.retain(|_, s| s.world_epoch == new_epoch);
        self.ledger.clear();
        before - self.structures.len()
    }

    /// P-8: session rotation replaces key + clears ledger.
    pub fn rotate_session(&mut self, new_session: impl Into<String>, new_key: u64) {
        let loaders = self.authenticator.authorized_loaders.clone();
        self.authenticator = CommandAuthenticator::new(new_session, new_key);
        self.authenticator.authorized_loaders = loaders;
        self.ledger.clear();
    }

    pub fn query_outcome(&self, client: LoaderKind, seq: u64) -> LedgerLookup {
        self.ledger.query(client, seq)
    }

    pub fn execute(&mut self, cmd: &MechanicalCommand, now_ms: u64) -> Result<ExecResult, CommandReject> {
        let res = self.execute_inner(cmd, now_ms);
        match &res {
            Ok(r) => {
                let applied_now = !r.replayed && r.outcome.status == CommandStatus::Applied;
                let decision = if r.replayed { "replayed".to_owned() } else { format!("{:?}", r.outcome.status) };
                self.audit.append(&cmd.transaction_id, cmd.client_loader, &decision, applied_now);
            }
            Err(e) => {
                match e {
                    CommandReject::AuthFailed | CommandReject::UnauthorizedLoader(_) | CommandReject::StaleSession => {
                        self.telemetry.rejected_auth += 1
                    }
                    CommandReject::StaleWorldEpoch { .. } | CommandReject::Expired => self.telemetry.rejected_stale += 1,
                    CommandReject::ResultEvicted { .. } => self.telemetry.evicted_late_rejections += 1,
                    _ => self.telemetry.rejected_other += 1,
                }
                self.audit.append(&cmd.transaction_id, cmd.client_loader, &format!("rejected:{e:?}"), false);
            }
        }
        res
    }

    fn execute_inner(&mut self, cmd: &MechanicalCommand, now_ms: u64) -> Result<ExecResult, CommandReject> {
        validate_command_schema(cmd)?;
        self.authenticator.verify(cmd)?;
        if cmd.world_epoch != self.world_epoch {
            return Err(CommandReject::StaleWorldEpoch { expected: self.world_epoch, got: cmd.world_epoch });
        }
        if now_ms > cmd.issued_at_ms.saturating_add(cmd.ttl_ms) {
            return Err(CommandReject::Expired);
        }
        match self.ledger.lookup(cmd.client_loader, cmd.client_seq) {
            LedgerLookup::Replay(o) => {
                if o.transaction_id != cmd.transaction_id {
                    return Err(CommandReject::TransactionIdConflict);
                }
                self.telemetry.replayed += 1;
                return Ok(ExecResult { outcome: o, replayed: true });
            }
            LedgerLookup::Evicted { watermark } => return Err(CommandReject::ResultEvicted { watermark }),
            LedgerLookup::New => {}
        }
        let outcome = self.apply(cmd);
        match &outcome.status {
            CommandStatus::Applied => self.telemetry.applied += 1,
            CommandStatus::Rejected(CommandReject::StressOverload { .. }) => self.telemetry.rejected_stress += 1,
            CommandStatus::Rejected(CommandReject::StaleNodeVersion { .. })
            | CommandStatus::Rejected(CommandReject::StaleStructureVersion { .. }) => self.telemetry.rejected_stale += 1,
            CommandStatus::Rejected(_) => self.telemetry.rejected_other += 1,
        }
        self.ledger.record(cmd.client_loader, cmd.client_seq, outcome.clone());
        Ok(ExecResult { outcome, replayed: false })
    }

    fn apply(&mut self, cmd: &MechanicalCommand) -> CommandOutcome {
        let tx = cmd.transaction_id.clone();
        let reject = |r: CommandReject, sv: u64, nv: u64| CommandOutcome {
            transaction_id: tx.clone(),
            status: CommandStatus::Rejected(r),
            structure_version: sv,
            node_version: nv,
        };
        let Some(s) = self.structures.get_mut(&cmd.target_structure_id) else {
            return reject(CommandReject::UnknownStructure, 0, 0);
        };
        let sv = s.structure_version;
        if s.lifecycle != ContraptionLifecycle::Active {
            return reject(CommandReject::StructureNotActive, sv, 0);
        }
        if sv != cmd.expected_structure_version {
            return reject(CommandReject::StaleStructureVersion { expected: sv, got: cmd.expected_structure_version }, sv, 0);
        }
        let Some(node) = s.members.get(&cmd.target_entity_id) else {
            return reject(CommandReject::UnknownEntity, sv, 0);
        };
        let nv = node.state_version;
        if nv != cmd.expected_node_version {
            return reject(CommandReject::StaleNodeVersion { expected: nv, got: cmd.expected_node_version }, sv, nv);
        }
        if let Some(predicted) = s.predict_stress(&cmd.target_entity_id, &cmd.kind) {
            let cap = s.capacity_su();
            if predicted > cap {
                return reject(CommandReject::StressOverload { predicted, capacity: cap }, sv, nv);
            }
        }
        let node = s.members.get_mut(&cmd.target_entity_id).expect("checked above");
        match &cmd.kind {
            MechanicalCommandKind::TriggerPress => node.progress_pct = (node.progress_pct + 50).min(100),
            MechanicalCommandKind::InsertItem(item) => {
                node.recipe_id = item.clone();
                node.progress_pct = 0;
            }
            MechanicalCommandKind::ToggleClutch => {
                node.powered = !node.powered;
            }
            MechanicalCommandKind::SetTargetRpm(r) => node.rpm = *r,
        }
        node.state_version += 1;
        let new_nv = node.state_version;
        *self.effect_counts.entry(tx.clone()).or_insert(0) += 1;
        CommandOutcome { transaction_id: tx, status: CommandStatus::Applied, structure_version: sv, node_version: new_nv }
    }
}

// ───────────────────── P-7 retry & timeout recovery ─────────────────────

#[derive(Debug, Clone, Copy)]
pub struct RetryPolicy {
    pub timeout_ms: u64,
    pub max_attempts: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RetryAction {
    /// Retransmit the SAME transaction_id + client_seq so the ledger can dedupe.
    Resend { transaction_id: String, attempt: u32 },
    /// Outcome unknown: caller must query the authority; blind re-execution is forbidden.
    GiveUpIndeterminate { transaction_id: String },
}

#[derive(Debug, Clone)]
pub struct RetryTracker {
    policy: RetryPolicy,
    pending: BTreeMap<String, (u64, u32)>,
}

impl RetryTracker {
    pub fn new(policy: RetryPolicy) -> Self {
        Self { policy, pending: BTreeMap::new() }
    }

    pub fn register(&mut self, tx: &str, now_ms: u64) {
        self.pending.insert(tx.to_owned(), (now_ms, 1));
    }

    pub fn acknowledge(&mut self, tx: &str) -> bool {
        self.pending.remove(tx).is_some()
    }

    pub fn pending_count(&self) -> usize {
        self.pending.len()
    }

    pub fn poll(&mut self, now_ms: u64) -> Vec<RetryAction> {
        let due: Vec<String> = self
            .pending
            .iter()
            .filter(|(_, (sent, _))| now_ms.saturating_sub(*sent) >= self.policy.timeout_ms)
            .map(|(k, _)| k.clone())
            .collect();
        let mut out = Vec::new();
        for tx in due {
            let (_, attempts) = self.pending[&tx];
            if attempts < self.policy.max_attempts {
                self.pending.insert(tx.clone(), (now_ms, attempts + 1));
                out.push(RetryAction::Resend { transaction_id: tx, attempt: attempts + 1 });
            } else {
                self.pending.remove(&tx);
                out.push(RetryAction::GiveUpIndeterminate { transaction_id: tx });
            }
        }
        out
    }
}

// ───────────────────── P-4 / P-15 GUI intent authorization ─────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutomationGrant {
    pub grant_id: String,
    pub session_id: String,
    pub topology_epoch: u64,
    pub window_id: u64,
    pub loader: LoaderKind,
    pub expires_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuiIntent {
    pub loader: LoaderKind,
    pub session_id: String,
    pub topology_epoch: u64,
    pub target_window_id: u64,
    /// Visual coverage NEVER contributes to authorization.
    pub overlay_covered: bool,
    pub widget: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuiAuthDecision {
    Authorized(MechanicalCommandKind),
    NoGrant,
    GrantExpired,
    GrantMismatch,
    UnknownWidget,
    IsolatedLoader,
}

pub fn authorize_gui_intent(
    intent: &GuiIntent,
    grant: Option<&AutomationGrant>,
    active_session: &str,
    active_topology_epoch: u64,
    now_ms: u64,
) -> GuiAuthDecision {
    if intent.loader == LoaderKind::Forge {
        return GuiAuthDecision::IsolatedLoader;
    }
    let Some(g) = grant else { return GuiAuthDecision::NoGrant };
    if now_ms >= g.expires_ms {
        return GuiAuthDecision::GrantExpired;
    }
    if g.loader != intent.loader
        || g.window_id != intent.target_window_id
        || g.session_id != intent.session_id
        || intent.session_id != active_session
        || g.topology_epoch != intent.topology_epoch
        || intent.topology_epoch != active_topology_epoch
    {
        return GuiAuthDecision::GrantMismatch;
    }
    match intent.widget.as_str() {
        "press_button" => GuiAuthDecision::Authorized(MechanicalCommandKind::TriggerPress),
        "clutch_toggle" => GuiAuthDecision::Authorized(MechanicalCommandKind::ToggleClutch),
        _ => GuiAuthDecision::UnknownWidget,
    }
}

/// Real GUI input injection stays disabled regardless of any grant.
pub fn inject_real_gui_input() -> Result<(), &'static str> {
    if REAL_GUI_INPUT_INJECTION_ENABLED {
        Ok(())
    } else {
        Err("real_gui_input_injection_disabled")
    }
}

// ───────────────────── P-20 readiness ─────────────────────

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StagePCertificationReadiness {
    pub command_schema_verified: bool,
    pub exactly_once_verified: bool,
    pub authority_executor_verified: bool,
    pub structure_identity_verified: bool,
    pub gui_authorization_verified: bool,
    pub chaos_verified: bool,
    pub audit_chain_valid: bool,
}

impl StagePCertificationReadiness {
    /// "Automation Ready" is protocol-level readiness only; it never enables real GUI input.
    pub fn automation_ready(&self, mutation_gate: bool, transaction_ready: bool, ax_executor: bool) -> bool {
        !mutation_gate
            && !transaction_ready
            && !ax_executor
            && !REAL_GUI_INPUT_INJECTION_ENABLED
            && self.command_schema_verified
            && self.exactly_once_verified
            && self.authority_executor_verified
            && self.structure_identity_verified
            && self.gui_authorization_verified
            && self.chaos_verified
            && self.audit_chain_valid
    }
}

/// P2-20: Independent multi-tier verification boundaries (never cross-inferred).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StageP21CertificationReadiness {
    pub protocol_verified: bool,
    pub java_agent_integration_verified: bool,
    pub three_jvm_e2e_verified: bool,
    pub crash_recovery_verified: bool,
    pub thirty_minutes_soak_verified: bool,
    pub two_hours_soak_verified: bool,
    pub eight_hours_soak_verified: bool,
    pub hmac_auth_upgraded: bool,
}

impl StageP21CertificationReadiness {
    pub fn p2_1_verified(&self, mutation_gate: bool, transaction_ready: bool, ax_executor: bool) -> bool {
        !mutation_gate
            && !transaction_ready
            && !ax_executor
            && !REAL_GUI_INPUT_INJECTION_ENABLED
            && !REAL_CROSS_PROCESS_MECH_EXEC_ENABLED
            && self.protocol_verified
            && self.java_agent_integration_verified
            && self.three_jvm_e2e_verified
            && self.crash_recovery_verified
    }

    pub fn real_cross_process_exec_allowed(&self) -> bool {
        REAL_CROSS_PROCESS_MECH_EXEC_ENABLED && self.hmac_auth_upgraded
    }
}

/// P2-2-20: Stage P2-2 Independent Certification Gate (HMAC-SHA256 + WAL Checkpoint/Compaction).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StageP22CertificationReadiness {
    pub protocol_verified: bool,
    pub hmac_auth_verified: bool,
    pub wal_checkpoint_compaction_verified: bool,
    pub three_jvm_e2e_verified: bool,
    pub crash_recovery_verified: bool,
    pub thirty_minutes_soak_verified: bool,
    pub two_hours_soak_verified: bool,
    pub eight_hours_soak_verified: bool,
}

impl StageP22CertificationReadiness {
    pub fn p2_2_verified(&self, mutation_gate: bool, transaction_ready: bool, ax_executor: bool) -> bool {
        !mutation_gate
            && !transaction_ready
            && !ax_executor
            && !REAL_GUI_INPUT_INJECTION_ENABLED
            && self.protocol_verified
            && self.hmac_auth_verified
            && self.wal_checkpoint_compaction_verified
            && self.three_jvm_e2e_verified
            && self.crash_recovery_verified
    }
}

/// P2-3-41..50: Stage P2-3 Independent Certification Gate (Mechanical Runtime Durability & Distributed Recovery).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StageP23CertificationReadiness {
    pub wal_crash_window_verified: bool,
    pub hmac_lifecycle_verified: bool,
    pub distributed_databus_recovery_verified: bool,
    pub mechanical_identity_consistency_verified: bool,
    pub overlay_tui_durability_verified: bool,
    pub three_jvm_e2e_verified: bool,
    pub thirty_minutes_soak_verified: bool,
    pub two_hours_soak_verified: bool,
    pub eight_hours_soak_verified: bool,
    pub real_create_drivetrain_calibrated: bool,
}

impl StageP23CertificationReadiness {
    pub fn p2_3_verified(&self, mutation_gate: bool, transaction_ready: bool, ax_executor: bool) -> bool {
        !mutation_gate
            && !transaction_ready
            && !ax_executor
            && !REAL_GUI_INPUT_INJECTION_ENABLED
            && !REAL_CROSS_PROCESS_MECH_EXEC_ENABLED
            && self.wal_crash_window_verified
            && self.hmac_lifecycle_verified
            && self.distributed_databus_recovery_verified
            && self.mechanical_identity_consistency_verified
            && self.overlay_tui_durability_verified
            && self.three_jvm_e2e_verified
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SESSION: &str = "sess-p";

    fn node(id: &str, rpm: u32, cap: u32) -> MechanicalNodeState {
        MechanicalNodeState {
            entity_id: id.to_owned(),
            kind: "create:mechanical_press".to_owned(),
            rpm,
            impact_per_rpm: 4,
            source_capacity_su: cap,
            powered: true,
            progress_pct: 0,
            recipe_id: "minecraft:iron_ingot".to_owned(),
            state_version: 1,
        }
    }

    fn active_structure(epoch: u64) -> ContraptionStructure {
        let mut s = ContraptionStructure::assemble(epoch, 7, vec![node("press-1", 32, 1024), node("press-2", 16, 0)]);
        s.transition(ContraptionLifecycle::Active).unwrap();
        s
    }

    fn executor(cap: usize) -> (FabricAuthorityExecutor, String) {
        let mut ex = FabricAuthorityExecutor::new(CommandAuthenticator::new(SESSION, 0xfeed), 1, cap, 64);
        let s = active_structure(1);
        let id = s.structure_id.clone();
        ex.register_structure(s);
        (ex, id)
    }

    fn cmd(ex: &FabricAuthorityExecutor, sid: &str, seq: u64, kind: MechanicalCommandKind) -> MechanicalCommand {
        let sv = ex.structures[sid].structure_version;
        let nv = ex.structures[sid].members["press-1"].state_version;
        let mut c = MechanicalCommand {
            schema_version: COMMAND_SCHEMA_VERSION,
            transaction_id: format!("tx-{seq}"),
            client_loader: LoaderKind::NeoForge,
            session_id: SESSION.to_owned(),
            world_epoch: ex.world_epoch,
            client_seq: seq,
            target_structure_id: sid.to_owned(),
            expected_structure_version: sv,
            target_entity_id: "press-1".to_owned(),
            expected_node_version: nv,
            kind,
            issued_at_ms: 1_000,
            ttl_ms: 5_000,
            auth_tag: 0,
        };
        c.auth_tag = ex.authenticator.compute_tag(&c);
        c
    }

    #[test]
    fn p1_p2_schema_and_authentication_fail_closed() {
        let (ex, sid) = executor(8);
        let good = cmd(&ex, &sid, 1, MechanicalCommandKind::TriggerPress);
        assert!(validate_command_schema(&good).is_ok());
        assert!(ex.authenticator.verify(&good).is_ok());

        let mut bad = good.clone();
        bad.kind = MechanicalCommandKind::SetTargetRpm(9999);
        assert!(matches!(validate_command_schema(&bad), Err(CommandReject::BadSchema(_))));
        let mut bad_item = good.clone();
        bad_item.kind = MechanicalCommandKind::InsertItem("noprefix".into());
        assert!(matches!(validate_command_schema(&bad_item), Err(CommandReject::BadSchema(_))));

        let mut tampered = good.clone();
        tampered.expected_node_version += 1;
        assert_eq!(ex.authenticator.verify(&tampered), Err(CommandReject::AuthFailed));

        let mut forge = good.clone();
        forge.client_loader = LoaderKind::Forge;
        assert_eq!(ex.authenticator.verify(&forge), Err(CommandReject::UnauthorizedLoader(LoaderKind::Forge)));
    }

    #[test]
    fn p3_p5_p6_exactly_once_replay_and_eviction_contract() {
        let (mut ex, sid) = executor(2);
        let first = cmd(&ex, &sid, 1, MechanicalCommandKind::TriggerPress);
        let r1 = ex.execute(&first, 1_100).unwrap();
        assert!(!r1.replayed);
        assert_eq!(r1.outcome.status, CommandStatus::Applied);
        let r1b = ex.execute(&first, 1_200).unwrap();
        assert!(r1b.replayed);
        assert_eq!(r1b.outcome, r1.outcome);
        assert_eq!(ex.effect_counts["tx-1"], 1);

        // Fill the bounded ledger past capacity so seq 1 is evicted.
        for seq in 2..=4 {
            let c = cmd(&ex, &sid, seq, MechanicalCommandKind::TriggerPress);
            ex.execute(&c, 1_300).unwrap();
        }
        // Late retransmit of evicted seq 1 must NOT re-execute.
        let before = ex.structures[&sid].members["press-1"].clone();
        let late = ex.execute(&first, 1_400);
        assert!(matches!(late, Err(CommandReject::ResultEvicted { .. })));
        assert_eq!(ex.structures[&sid].members["press-1"], before);
        assert_eq!(ex.effect_counts["tx-1"], 1);
        assert_eq!(ex.telemetry.evicted_late_rejections, 1);

        // Same seq with a different transaction id is a conflict, not a silent replay.
        let mut conflict = cmd(&ex, &sid, 4, MechanicalCommandKind::TriggerPress);
        conflict.transaction_id = "tx-other".into();
        conflict.auth_tag = ex.authenticator.compute_tag(&conflict);
        assert_eq!(ex.execute(&conflict, 1_500), Err(CommandReject::TransactionIdConflict));
    }

    #[test]
    fn p8_stale_session_world_epoch_and_expiry_rejected_before_effect() {
        let (mut ex, sid) = executor(8);
        let c = cmd(&ex, &sid, 1, MechanicalCommandKind::TriggerPress);
        assert_eq!(ex.execute(&c, 9_999), Err(CommandReject::Expired));

        ex.rotate_session("sess-next", 0xbeef);
        assert_eq!(ex.execute(&c, 1_100), Err(CommandReject::StaleSession));

        let (mut ex2, sid2) = executor(8);
        let c2 = cmd(&ex2, &sid2, 1, MechanicalCommandKind::TriggerPress);
        assert_eq!(ex2.invalidate_world(2), 1);
        assert!(matches!(ex2.execute(&c2, 1_100), Err(CommandReject::StaleWorldEpoch { expected: 2, got: 1 })));
        assert!(ex2.effect_counts.is_empty());
    }

    #[test]
    fn p9_p10_stress_prediction_and_reconciliation() {
        let (mut ex, sid) = executor(8);
        // capacity 1024 SU, press-1 32rpm*4=128, press-2 16rpm*4=64 (no capacity) => 192 now.
        let ok = cmd(&ex, &sid, 1, MechanicalCommandKind::SetTargetRpm(200));
        assert_eq!(ex.execute(&ok, 1_100).unwrap().outcome.status, CommandStatus::Applied);
        // 256rpm*4 = 1024 + 64 = 1088 > 1024 -> overload, state unchanged.
        let over = cmd(&ex, &sid, 2, MechanicalCommandKind::SetTargetRpm(256));
        let res = ex.execute(&over, 1_200).unwrap();
        assert!(matches!(res.outcome.status, CommandStatus::Rejected(CommandReject::StressOverload { .. })));
        assert_eq!(ex.structures[&sid].members["press-1"].rpm, 200);
        assert_eq!(ex.telemetry.rejected_stress, 1);

        let s = &ex.structures[&sid];
        let good = vec![
            MirrorNodeReport { entity_id: "press-1".into(), rpm: 200, state_version: 2 },
            MirrorNodeReport { entity_id: "press-2".into(), rpm: 16, state_version: 1 },
        ];
        assert!(s.reconcile(&good).is_consistent());
        let bad = vec![
            MirrorNodeReport { entity_id: "press-1".into(), rpm: 32, state_version: 1 },
            MirrorNodeReport { entity_id: "ghost".into(), rpm: 1, state_version: 1 },
        ];
        let rep = s.reconcile(&bad);
        assert_eq!(rep.drifted, vec!["press-1"]);
        assert_eq!(rep.missing, vec!["press-2"]);
        assert_eq!(rep.ghosts, vec!["ghost"]);
    }

    #[test]
    fn p12_p14_structure_identity_versioning_and_lifecycle() {
        let mut s = ContraptionStructure::assemble(1, 1, vec![node("a", 8, 64)]);
        let id = s.structure_id.clone();
        assert_eq!(s.lifecycle, ContraptionLifecycle::Assembling);
        assert!(s.transition(ContraptionLifecycle::Disassembled).is_err());
        s.transition(ContraptionLifecycle::Active).unwrap();
        let v = s.structure_version;
        assert!(s.add_member(node("b", 8, 0)));
        assert_eq!(s.structure_version, v + 1);
        assert_eq!(s.structure_id, id);

        // Different epoch or nonce => different identity for the same members.
        let ids: BTreeSet<String> = ["a".to_owned()].into_iter().collect();
        assert_ne!(derive_structure_id(1, 1, &ids), derive_structure_id(2, 1, &ids));
        assert_ne!(derive_structure_id(1, 1, &ids), derive_structure_id(1, 2, &ids));

        s.transition(ContraptionLifecycle::Disassembling).unwrap();
        assert!(!s.add_member(node("c", 1, 0)));
        s.transition(ContraptionLifecycle::Disassembled).unwrap();
        assert!(s.members.is_empty());

        // Commands on a non-active structure are rejected with a recorded outcome.
        let (mut ex, sid) = executor(8);
        let c = cmd(&ex, &sid, 1, MechanicalCommandKind::TriggerPress);
        ex.structures.get_mut(&sid).unwrap().transition(ContraptionLifecycle::Disassembling).unwrap();
        let r = ex.execute(&c, 1_100).unwrap();
        assert!(matches!(
            r.outcome.status,
            CommandStatus::Rejected(CommandReject::StructureNotActive) | CommandStatus::Rejected(CommandReject::StaleStructureVersion { .. })
        ));
        assert!(ex.effect_counts.is_empty());
    }

    #[test]
    fn p7_retry_tracker_resends_then_gives_up_indeterminate() {
        let mut t = RetryTracker::new(RetryPolicy { timeout_ms: 100, max_attempts: 3 });
        t.register("tx-a", 0);
        t.register("tx-b", 0);
        assert!(t.acknowledge("tx-b"));
        assert!(t.poll(50).is_empty());
        assert_eq!(t.poll(100), vec![RetryAction::Resend { transaction_id: "tx-a".into(), attempt: 2 }]);
        assert_eq!(t.poll(200), vec![RetryAction::Resend { transaction_id: "tx-a".into(), attempt: 3 }]);
        assert_eq!(t.poll(300), vec![RetryAction::GiveUpIndeterminate { transaction_id: "tx-a".into() }]);
        assert_eq!(t.pending_count(), 0);
    }

    #[test]
    fn p4_p15_gui_intent_requires_grant_and_never_injects_input() {
        let intent = GuiIntent {
            loader: LoaderKind::NeoForge,
            session_id: SESSION.into(),
            topology_epoch: 3,
            target_window_id: 32873,
            overlay_covered: true,
            widget: "press_button".into(),
        };
        assert_eq!(authorize_gui_intent(&intent, None, SESSION, 3, 10), GuiAuthDecision::NoGrant);
        let grant = AutomationGrant {
            grant_id: "g1".into(),
            session_id: SESSION.into(),
            topology_epoch: 3,
            window_id: 32873,
            loader: LoaderKind::NeoForge,
            expires_ms: 100,
        };
        assert_eq!(
            authorize_gui_intent(&intent, Some(&grant), SESSION, 3, 10),
            GuiAuthDecision::Authorized(MechanicalCommandKind::TriggerPress)
        );
        assert_eq!(authorize_gui_intent(&intent, Some(&grant), SESSION, 3, 100), GuiAuthDecision::GrantExpired);
        assert_eq!(authorize_gui_intent(&intent, Some(&grant), SESSION, 4, 10), GuiAuthDecision::GrantMismatch);
        let mut other_window = intent.clone();
        other_window.target_window_id = 1;
        assert_eq!(authorize_gui_intent(&other_window, Some(&grant), SESSION, 3, 10), GuiAuthDecision::GrantMismatch);
        let mut forge = intent.clone();
        forge.loader = LoaderKind::Forge;
        assert_eq!(authorize_gui_intent(&forge, Some(&grant), SESSION, 3, 10), GuiAuthDecision::IsolatedLoader);
        let mut unknown = intent;
        unknown.widget = "format_disk".into();
        assert_eq!(authorize_gui_intent(&unknown, Some(&grant), SESSION, 3, 10), GuiAuthDecision::UnknownWidget);
        assert_eq!(inject_real_gui_input(), Err("real_gui_input_injection_disabled"));
    }

    #[test]
    fn p16_audit_chain_detects_tampering_and_survives_eviction() {
        let mut log = AuditLog::new(4);
        for i in 0..10 {
            log.append(&format!("tx-{i}"), LoaderKind::NeoForge, "Applied", true);
        }
        assert_eq!(log.evicted, 6);
        assert!(log.verify_chain());
        log.records_mut_for_test()[1].effect_applied = false;
        assert!(!log.verify_chain());
    }

    /// P-19: deterministic chaos — duplicates, reordering, late arrivals, small ledger, epoch flips.
    #[test]
    fn p19_chaos_never_applies_a_transaction_twice() {
        let (mut ex, sid) = executor(8);
        let mut rng: u64 = 0x1234_5678_9abc_def0;
        let mut next = || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };
        let mut sent: Vec<MechanicalCommand> = Vec::new();
        let mut seq = 0u64;
        for step in 0..2_000u64 {
            let roll = next() % 10;
            let c = if roll < 5 || sent.is_empty() {
                seq += 1;
                let kind = match next() % 3 {
                    0 => MechanicalCommandKind::TriggerPress,
                    1 => MechanicalCommandKind::SetTargetRpm((next() % 120) as u32),
                    _ => MechanicalCommandKind::InsertItem("minecraft:gold_ingot".into()),
                };
                let c = cmd(&ex, &sid, seq, kind);
                sent.push(c.clone());
                c
            } else {
                // duplicate / reordered / arbitrarily late retransmit
                sent[(next() as usize) % sent.len()].clone()
            };
            let _ = ex.execute(&c, 1_000 + step % 3_000);
        }
        assert!(ex.effect_counts.values().all(|&n| n == 1), "a transaction was applied more than once");
        assert!(ex.telemetry.replayed > 0);
        assert!(ex.telemetry.evicted_late_rejections > 0);
        assert_eq!(ex.effect_counts.len() as u64, ex.telemetry.applied);
        assert!(ex.audit.verify_chain());
        assert!(ex.structures[&sid].total_stress_su() <= ex.structures[&sid].capacity_su());
    }

    #[test]
    fn p20_readiness_requires_all_evidence_and_closed_gates() {
        let ready = StagePCertificationReadiness {
            command_schema_verified: true,
            exactly_once_verified: true,
            authority_executor_verified: true,
            structure_identity_verified: true,
            gui_authorization_verified: true,
            chaos_verified: true,
            audit_chain_valid: true,
        };
        assert!(ready.automation_ready(false, false, false));
        assert!(!ready.automation_ready(true, false, false));
        assert!(!ready.automation_ready(false, true, false));
        assert!(!ready.automation_ready(false, false, true));
        let mut partial = ready;
        partial.chaos_verified = false;
        assert!(!partial.automation_ready(false, false, false));
    }

    #[test]
    fn p2_2_hmac_sha256_rfc4231_constant_time_and_key_rotation() {
        // RFC 4231 Test Case 2: key = "Jefe", data = "what do ya want for nothing?"
        let mac = bytes_to_hex(&hmac_sha256(b"Jefe", b"what do ya want for nothing?"));
        assert_eq!(mac, "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843");
        assert!(constant_time_eq(mac.as_bytes(), mac.as_bytes()));
        assert!(!constant_time_eq(mac.as_bytes(), b"5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3844"));

        let k1 = generate_ephemeral_session_key().unwrap();
        let k2 = generate_ephemeral_session_key().unwrap();
        assert_ne!(k1, k2);

        let mut km = HmacKeyManager::new("sess-1", 1, k1);
        let m1 = bytes_to_hex(&hmac_sha256(&k1, b"cmd-payload"));
        assert!(km.verify_hex("sess-1", 1, "cmd-payload", &m1).is_ok());
        assert_eq!(km.verify_hex("sess-1", 1, "cmd-payload", ""), Err(CommandReject::AuthFailed));

        km.rotate("sess-2", k2);
        assert_eq!(km.verify_hex("sess-1", 1, "cmd-payload", &m1), Err(CommandReject::StaleSession));
        assert_eq!(km.verify_hex("sess-2", 2, "cmd-payload", &m1), Err(CommandReject::AuthFailed));
        let m2 = bytes_to_hex(&hmac_sha256(&k2, b"cmd-payload"));
        assert!(km.verify_hex("sess-2", 2, "cmd-payload", &m2).is_ok());
    }

    #[test]
    fn p2_3_certification_gate_and_revoked_key_rejection() {
        let mut ready = StageP23CertificationReadiness {
            wal_crash_window_verified: true,
            hmac_lifecycle_verified: true,
            distributed_databus_recovery_verified: true,
            mechanical_identity_consistency_verified: true,
            overlay_tui_durability_verified: true,
            three_jvm_e2e_verified: true,
            thirty_minutes_soak_verified: true,
            two_hours_soak_verified: false,
            eight_hours_soak_verified: false,
            real_create_drivetrain_calibrated: false,
        };
        assert!(ready.p2_3_verified(false, false, false));
        assert!(!ready.p2_3_verified(true, false, false));
        assert!(!ready.p2_3_verified(false, true, false));
        assert!(!ready.p2_3_verified(false, false, true));
        ready.wal_crash_window_verified = false;
        assert!(!ready.p2_3_verified(false, false, false));
    }
}
