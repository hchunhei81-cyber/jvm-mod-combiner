use crate::combat_drop_sync::{CombatEntity, CombatSyncState, DropEntity, DropSyncState, Vec3};
use crate::container_sync::{ContainerDelta, ContainerSnapshot, ContainerSyncState};
use crate::mechanical_gui_mirror::{
    MechanicalGuiMirrorState, MechanicalGuiSnapshot, MechanicalRenderState,
};
use crate::window_manager;
use crate::window_peer::{self, PeerIdentity};

use std::collections::HashMap;
use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::thread;
use std::time::{Duration, Instant};

const MAX_CLIENTS: usize = 8;
const MAX_MESSAGE: usize = 64 * 1024;
const OUT_QUEUE: usize = 1024;

enum WriterCommand {
    Message(String),
    BarrierAndShutdown(mpsc::Sender<Result<(), String>>),
}

type Sender = mpsc::SyncSender<WriterCommand>;

const REVOCATION_TIMEOUT: Duration = Duration::from_secs(7);

#[derive(Clone)]
struct Registration {
    sender: Sender,
    generation: u64,
}

#[derive(Clone, Debug)]
pub struct VerifiedAgentHello {
    pub role: String,
    pub pid: u32,
    pub pid_version: i32,
    pub loader: String,
    pub session_id: String,
    pub authority_epoch: u64,
    pub agent_version: String,
    pub build_id: String,
    pub agent_sha256: String,
    pub protocol_version: u32,
    pub generation_id: Option<String>,
    pub manifest_sha256: Option<String>,
    pub auth_generation: u64,
}

#[derive(Clone)]
struct Authorization {
    pid: u32,
    start_time: window_peer::ProcessStartTime,
    identity: Option<PeerIdentity>,
    generation: u64,
}

#[derive(Clone, Debug)]
struct PendingInteractIntent {
    request_id: String,
    action: String,
    target_id: String,
    item_id: String,
    session_id: Option<String>,
    authority_epoch: Option<u64>,
    created_at: Instant,
}

const INTERACT_ACK_TIMEOUT: Duration = Duration::from_secs(3);

fn build_fail_closed_interact_ack(
    request_id: &str,
    action: &str,
    target_id: &str,
    item_id: &str,
    session_id: Option<&str>,
    authority_epoch: Option<u64>,
    reason: &str,
) -> String {
    let mut payload = serde_json::json!({
        "type": "interact_ack",
        "request_id": request_id,
        "action": action,
        "target_id": target_id,
        "item_id": item_id,
        "accepted": false,
        "reason": reason
    });
    if let Some(sid) = session_id.filter(|s| !s.is_empty()) {
        payload["session_id"] = serde_json::Value::String(sid.to_string());
    }
    if let Some(epoch) = authority_epoch {
        payload["authority_epoch"] = serde_json::Value::Number(epoch.into());
    }
    payload.to_string()
}

#[derive(Default)]
struct RegistryCompatState {
    fabric_reported: bool,
    neoforge_reported: bool,
    fabric_mod_ids: std::collections::HashSet<String>,
    neoforge_mod_ids: std::collections::HashSet<String>,
    fabric_mod_items: std::collections::HashSet<String>,
    neoforge_mod_items: std::collections::HashSet<String>,
    fabric_mod_blocks: std::collections::HashSet<String>,
    neoforge_mod_blocks: std::collections::HashSet<String>,
    item_sync_count: u64,
    block_sync_count: u64,
    interact_intent_count: u64,
    interact_ack_count: u64,
    pending_interacts: HashMap<String, PendingInteractIntent>,
    create_runtime_present: Option<bool>,
    latest_mech_summary: Option<String>,
    mechanical_mirror: MechanicalGuiMirrorState,
    container_sync: ContainerSyncState,
    drop_sync: DropSyncState,
    combat_sync: CombatSyncState,
}

impl RegistryCompatState {
    fn reset_fabric_mechanical_state(&mut self) {
        self.create_runtime_present = None;
        self.latest_mech_summary = None;
        self.mechanical_mirror.reset();
        self.container_sync.reset();
        self.drop_sync.reset();
        self.combat_sync.reset();
    }
    fn record(
        &mut self,
        role: &str,
        mod_ids: Vec<String>,
        mod_items: Vec<String>,
        mod_blocks: Vec<String>,
    ) {
        if role == "fabric" {
            self.fabric_reported = true;
            self.fabric_mod_ids = mod_ids.into_iter().collect();
            self.fabric_mod_items = mod_items.into_iter().collect();
            self.fabric_mod_blocks = mod_blocks.into_iter().collect();
        } else if role == "neoforge" {
            self.neoforge_reported = true;
            self.neoforge_mod_ids = mod_ids.into_iter().collect();
            self.neoforge_mod_items = mod_items.into_iter().collect();
            self.neoforge_mod_blocks = mod_blocks.into_iter().collect();
        }
        if self.fabric_reported && self.neoforge_reported {
            let common: Vec<&String> = self
                .fabric_mod_ids
                .intersection(&self.neoforge_mod_ids)
                .collect();
            let fabric_only: Vec<&String> = self
                .fabric_mod_ids
                .difference(&self.neoforge_mod_ids)
                .collect();
            let neoforge_only: Vec<&String> = self
                .neoforge_mod_ids
                .difference(&self.fabric_mod_ids)
                .collect();
            eprintln!(
                "[DataBus][RegistryCompat] common_mods={:?} fabric_only_mods={:?} neoforge_only_mods={:?}",
                common, fabric_only, neoforge_only
            );
        }
    }

    fn map_item_for_neoforge(&self, item_id: &str) -> (String, bool) {
        if item_id.is_empty() || item_id.starts_with("minecraft:") || !self.neoforge_reported {
            return (item_id.to_string(), false);
        }
        if self.neoforge_mod_items.contains(item_id) {
            (item_id.to_string(), false)
        } else {
            ("minecraft:barrier".to_string(), true)
        }
    }

    fn map_block_for_neoforge(&self, block_id: &str) -> (String, bool) {
        if block_id.is_empty() || block_id.starts_with("minecraft:") || !self.neoforge_reported {
            return (block_id.to_string(), false);
        }
        if self.neoforge_mod_blocks.contains(block_id) {
            (block_id.to_string(), false)
        } else {
            ("minecraft:stone".to_string(), true)
        }
    }

    fn fabric_has_target(&self, target_id: &str) -> bool {
        if target_id.is_empty() || target_id.starts_with("minecraft:") {
            return true;
        }
        self.fabric_mod_items.contains(target_id) || self.fabric_mod_blocks.contains(target_id)
    }

    fn evaluate_interact_intent(
        &self,
        _action: &str,
        target_id: &str,
        item_id: &str,
        authority_online: bool,
    ) -> Result<(), &'static str> {
        if !authority_online {
            return Err("authority_offline");
        }
        if target_id.is_empty() && item_id.is_empty() {
            return Err("missing_interaction_target");
        }
        if !target_id.is_empty() && !self.fabric_has_target(target_id) {
            return Err("unknown_mod_id_on_authority");
        }
        if !item_id.is_empty() && !self.fabric_has_target(item_id) {
            return Err("unknown_mod_item_on_authority");
        }
        Ok(())
    }

    fn track_pending_interact(&mut self, pending: PendingInteractIntent) {
        self.pending_interacts
            .insert(pending.request_id.clone(), pending);
    }

    fn resolve_pending_interact(&mut self, request_id: &str) -> bool {
        self.pending_interacts.remove(request_id).is_some()
    }

    fn drain_expired_interacts(
        &mut self,
        now: Instant,
        timeout: Duration,
    ) -> Vec<PendingInteractIntent> {
        let expired_keys: Vec<String> = self
            .pending_interacts
            .iter()
            .filter(|(_, p)| now.saturating_duration_since(p.created_at) >= timeout)
            .map(|(k, _)| k.clone())
            .collect();
        let mut expired = Vec::with_capacity(expired_keys.len());
        for key in expired_keys {
            if let Some(item) = self.pending_interacts.remove(&key) {
                expired.push(item);
            }
        }
        expired
    }

    fn drain_all_pending_interacts(&mut self) -> Vec<PendingInteractIntent> {
        self.pending_interacts.drain().map(|(_, v)| v).collect()
    }
}

fn send_fail_closed_interacts_to_neoforge(
    state: &mut State,
    pending: Vec<PendingInteractIntent>,
    reason: &str,
) {
    if pending.is_empty() {
        return;
    }
    let Some(neoforge_tx) = state
        .registrations
        .get("neoforge")
        .map(|reg| reg.sender.clone())
    else {
        return;
    };
    for item in pending {
        let ack = build_fail_closed_interact_ack(
            &item.request_id,
            &item.action,
            &item.target_id,
            &item.item_id,
            item.session_id.as_deref(),
            item.authority_epoch,
            reason,
        );
        let _ = neoforge_tx.try_send(WriterCommand::Message(ack));
    }
}

struct State {
    authorizations: HashMap<String, Authorization>,
    registrations: HashMap<String, Registration>,
    agent_hellos: HashMap<String, VerifiedAgentHello>,
    player_sync_count: u64,
    player_sync_ack_count: u64,
    fabric_world_id: Option<String>,
    neoforge_world_id: Option<String>,
    entity_sync_count: u64,
    entity_sync_ack_count: u64,
    registry_compat: RegistryCompatState,
}

struct Server {
    path: PathBuf,
    inode: u64,
    state: Arc<Mutex<State>>,
    stopping: Arc<AtomicBool>,
    clients: Arc<AtomicUsize>,
    accept_thread: Option<thread::JoinHandle<()>>,
}

static SERVER: OnceLock<Server> = OnceLock::new();
static START_LOCK: Mutex<()> = Mutex::new(());
static NEXT_AUTHORIZATION_GENERATION: AtomicU64 = AtomicU64::new(1);

fn allocate_generation(counter: &AtomicU64) -> io::Result<u64> {
    loop {
        let current = counter.load(Ordering::Relaxed);

        if current == 0 {
            return Err(io::Error::other(
                "DataBus authorization generation exhausted",
            ));
        }

        let next = current.checked_add(1).unwrap_or(0);

        match counter.compare_exchange_weak(current, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return Ok(current),
            Err(_) => continue,
        }
    }
}

fn next_authorization_generation() -> io::Result<u64> {
    allocate_generation(&NEXT_AUTHORIZATION_GENERATION)
}

pub fn socket_path() -> io::Result<PathBuf> {
    SERVER
        .get()
        .map(|s| s.path.clone())
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotConnected, "DataBus is not running"))
}

struct BoundSocketGuard {
    path: PathBuf,
    inode: Option<u64>,
    active: bool,
}

impl BoundSocketGuard {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            inode: None,
            active: true,
        }
    }

    fn set_inode(&mut self, inode: u64) {
        self.inode = Some(inode);
    }

    fn disarm(&mut self) {
        self.active = false;
    }
}

impl Drop for BoundSocketGuard {
    fn drop(&mut self) {
        if !self.active {
            return;
        }

        let Some(expected_inode) = self.inode else {
            return;
        };

        if let Ok(metadata) = fs::symlink_metadata(&self.path) {
            if metadata.file_type().is_socket() && metadata.ino() == expected_inode {
                let _ = fs::remove_file(&self.path);
            }
        }
    }
}

pub fn start() -> io::Result<()> {
    let _start_guard = START_LOCK
        .lock()
        .map_err(|_| io::Error::other("DataBus start lock poisoned"))?;

    if SERVER.get().is_some() {
        return Ok(());
    }

    #[cfg(not(target_os = "macos"))]
    {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "authenticated DataBus currently requires macOS peer credentials",
        ));
    }

    #[cfg(target_os = "macos")]
    {
        let dir = window_manager::private_runtime_dir()?;
        let path = window_manager::unique_socket_path("bus")?;

        if path.exists() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "refusing to replace existing DataBus socket path",
            ));
        }

        let listener = UnixListener::bind(&path)?;
        let mut socket_guard = BoundSocketGuard::new(path.clone());

        // Capture the bound inode before changing permissions. Cleanup will
        // only ever unlink this exact socket, never a replacement at this path.
        let bound_metadata = fs::symlink_metadata(&path)?;
        if !bound_metadata.file_type().is_socket() {
            return Err(io::Error::other("bound DataBus path is not a socket"));
        }
        socket_guard.set_inode(bound_metadata.ino());

        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;

        let metadata = fs::symlink_metadata(&path)?;
        if metadata.ino() != bound_metadata.ino() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "DataBus socket path changed during startup",
            ));
        }
        if !metadata.file_type().is_socket()
            || metadata.uid() != unsafe { libc::getuid() }
            || metadata.mode() & 0o777 != 0o600
        {
            let _ = fs::remove_file(&path);
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "DataBus socket ownership or permissions invalid",
            ));
        }

        listener.set_nonblocking(true)?;

        let state = Arc::new(Mutex::new(State {
            authorizations: HashMap::new(),
            registrations: HashMap::new(),
            agent_hellos: HashMap::new(),
            player_sync_count: 0,
            player_sync_ack_count: 0,
            fabric_world_id: None,
            neoforge_world_id: None,
            entity_sync_count: 0,
            entity_sync_ack_count: 0,
            registry_compat: RegistryCompatState::default(),
        }));
        let stopping = Arc::new(AtomicBool::new(false));
        let clients = Arc::new(AtomicUsize::new(0));

        let thread_state = state.clone();
        let thread_stopping = stopping.clone();
        let thread_clients = clients.clone();

        let accept_thread =
            match thread::Builder::new()
                .name("jvm-data-bus".into())
                .spawn(move || {
                    while !thread_stopping.load(Ordering::Acquire) {
                        match listener.accept() {
                            Ok((stream, _)) => {
                                if thread_clients.fetch_add(1, Ordering::AcqRel) >= MAX_CLIENTS {
                                    thread_clients.fetch_sub(1, Ordering::AcqRel);
                                    drop(stream);
                                    continue;
                                }

                                let state = thread_state.clone();
                                let clients = thread_clients.clone();

                                let spawned = thread::Builder::new()
                                    .name("jvm-data-bus-peer".into())
                                    .spawn(move || {
                                        let _guard = ClientGuard(clients);
                                        handle_client(stream, state);
                                    });

                                if spawned.is_err() {
                                    // Closure is dropped when spawn fails, but ClientGuard
                                    // was not constructed; explicitly roll back the slot.
                                    thread_clients.fetch_sub(1, Ordering::AcqRel);
                                }
                            }
                            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                                thread::sleep(Duration::from_millis(20));
                            }
                            Err(_) => thread::sleep(Duration::from_millis(50)),
                        }
                    }
                }) {
                Ok(handle) => handle,
                Err(error) => {
                    if let Ok(current) = fs::symlink_metadata(&path) {
                        if current.file_type().is_socket() && current.ino() == metadata.ino() {
                            let _ = fs::remove_file(&path);
                        }
                    }
                    return Err(error);
                }
            };

        let server = Server {
            path,
            inode: metadata.ino(),
            state,
            stopping,
            clients,
            accept_thread: Some(accept_thread),
        };

        SERVER.set(server).map_err(|_| {
            io::Error::new(io::ErrorKind::AlreadyExists, "DataBus already initialized")
        })?;

        socket_guard.disarm();
        let _ = dir;
        eprintln!("[DataBus] authenticated UDS server ready");
        Ok(())
    }
}

struct ClientGuard(Arc<AtomicUsize>);
impl Drop for ClientGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

pub fn authorize(role: &str, pid: u32) -> io::Result<()> {
    if !matches!(role, "fabric" | "neoforge" | "forge") || pid == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid DataBus role or PID",
        ));
    }

    // 父进程授权时捕获进程启动时间，不能等首次连接后才绑定 PID。
    let start_time = window_peer::process_start_time(pid)?;

    let server = SERVER
        .get()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotConnected, "DataBus is not running"))?;

    let mut state = server
        .state
        .lock()
        .map_err(|_| io::Error::other("DataBus authorization lock poisoned"))?;

    if state.authorizations.contains_key(role)
        || state.authorizations.values().any(|entry| entry.pid == pid)
    {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "DataBus role or PID already authorized",
        ));
    }

    let generation = next_authorization_generation()?;

    state.authorizations.insert(
        role.to_string(),
        Authorization {
            pid,
            start_time,
            identity: None,
            generation,
        },
    );

    eprintln!(
        "[DataBus] authorized role={role} pid={pid} start_time={}.{:06}",
        start_time.seconds, start_time.microseconds
    );
    Ok(())
}

fn revoke_from_state(state: &mut State, role: &str, pid: u32) -> io::Result<Option<Sender>> {
    let Some(auth) = state.authorizations.get(role) else {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "DataBus authorization not found",
        ));
    };

    if auth.pid != pid {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "DataBus authorization PID mismatch",
        ));
    }

    state.authorizations.remove(role);
    state.agent_hellos.remove(role);
    if role == "fabric" {
        state.fabric_world_id = None;
        state.registry_compat.reset_fabric_mechanical_state();
        let pending = state.registry_compat.drain_all_pending_interacts();
        send_fail_closed_interacts_to_neoforge(state, pending, "authority_disconnected");
    }

    Ok(state
        .registrations
        .remove(role)
        .map(|registration| registration.sender))
}

pub fn connected_roles() -> (bool, bool) {
    let Some(server) = SERVER.get() else {
        return (false, false);
    };
    let Ok(state) = server.state.lock() else {
        return (false, false);
    };
    let fabric = state.registrations.contains_key("fabric") && state.authorizations.contains_key("fabric");
    let neoforge = state.registrations.contains_key("neoforge") && state.authorizations.contains_key("neoforge");
    (fabric, neoforge)
}

pub fn verified_agent_hello(role: &str) -> Option<VerifiedAgentHello> {
    let server = SERVER.get()?;
    let state = server.state.lock().ok()?;
    let hello = state.agent_hellos.get(role)?;
    let auth = state.authorizations.get(role)?;
    if auth.generation == hello.auth_generation && auth.pid == hello.pid {
        Some(hello.clone())
    } else {
        None
    }
}

pub fn player_sync_stats() -> (u64, u64, Option<String>, Option<String>) {
    let Some(server) = SERVER.get() else {
        return (0, 0, None, None);
    };
    let Ok(guard) = server.state.lock() else {
        return (0, 0, None, None);
    };
    (
        guard.player_sync_count,
        guard.player_sync_ack_count,
        guard.fabric_world_id.clone(),
        guard.neoforge_world_id.clone(),
    )
}

pub fn entity_sync_stats() -> (u64, u64) {
    let Some(server) = SERVER.get() else {
        return (0, 0);
    };
    let Ok(guard) = server.state.lock() else {
        return (0, 0);
    };
    (guard.entity_sync_count, guard.entity_sync_ack_count)
}

fn revoke_registration(state: &Arc<Mutex<State>>, role: &str, pid: u32) -> io::Result<()> {
    let sender = {
        let mut locked = state
            .lock()
            .map_err(|_| io::Error::other("DataBus revocation lock poisoned"))?;

        revoke_from_state(&mut locked, role, pid)?
    };

    if let Some(sender) = sender {
        shutdown_writer(&sender)?;
    }

    Ok(())
}

pub fn revoke(role: &str, pid: u32) -> io::Result<()> {
    if !matches!(role, "fabric" | "neoforge" | "forge") || pid == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid DataBus role or PID",
        ));
    }

    let server = SERVER
        .get()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotConnected, "DataBus is not running"))?;

    revoke_registration(&server.state, role, pid)?;

    eprintln!("[DataBus] revoked role={role} pid={pid}");
    Ok(())
}

enum BoundedLine {
    Line(String),
    Eof,
    Idle,
}

fn read_bounded_line(stream: &mut UnixStream) -> io::Result<BoundedLine> {
    let mut bytes = Vec::with_capacity(1024);
    let mut byte = [0u8; 1];

    loop {
        match stream.read(&mut byte) {
            Ok(0) if bytes.is_empty() => return Ok(BoundedLine::Eof),
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "truncated message",
                ));
            }
            Ok(_) if byte[0] == b'\n' => break,
            Ok(_) => {
                if bytes.len() >= MAX_MESSAGE {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "message too large",
                    ));
                }
                bytes.push(byte[0]);
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                ) =>
            {
                if bytes.is_empty() {
                    return Ok(BoundedLine::Idle);
                }
                return Err(error);
            }
            Err(error) => return Err(error),
        }
    }

    String::from_utf8(bytes)
        .map(BoundedLine::Line)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "message is not UTF-8"))
}

fn write_all_resilient(stream: &mut UnixStream, mut data: &[u8]) -> io::Result<()> {
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while !data.is_empty() {
        match stream.write(data) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "failed to write whole buffer",
                ));
            }
            Ok(n) => data = &data[n..],
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::Interrupted
                        | io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                ) =>
            {
                if std::time::Instant::now() >= deadline {
                    return Err(e);
                }
                thread::sleep(Duration::from_millis(5));
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn writer_loop(mut stream: UnixStream, rx: mpsc::Receiver<WriterCommand>) {
    while let Ok(command) = rx.recv() {
        match command {
            WriterCommand::Message(message) => {
                if write_all_resilient(&mut stream, message.as_bytes()).is_err()
                    || write_all_resilient(&mut stream, b"\n").is_err()
                {
                    break;
                }
            }
            WriterCommand::BarrierAndShutdown(ack) => {
                let result = stream
                    .flush()
                    .and_then(|_| stream.shutdown(std::net::Shutdown::Write))
                    .map_err(|error| error.to_string());

                let _ = ack.send(result);
                break;
            }
        }
    }
}

fn shutdown_writer(tx: &Sender) -> io::Result<()> {
    shutdown_writer_with_timeout(tx, REVOCATION_TIMEOUT)
}

fn shutdown_writer_with_timeout(tx: &Sender, timeout: Duration) -> io::Result<()> {
    let (ack_tx, ack_rx) = mpsc::channel();

    let mut command = WriterCommand::BarrierAndShutdown(ack_tx);

    let deadline = std::time::Instant::now() + timeout;

    loop {
        match tx.try_send(command) {
            Ok(()) => break,
            Err(mpsc::TrySendError::Disconnected(_)) => {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "DataBus writer disconnected before revocation barrier",
                ));
            }
            Err(mpsc::TrySendError::Full(returned)) => {
                command = returned;

                if std::time::Instant::now() >= deadline {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "DataBus revocation queue barrier timed out",
                    ));
                }

                thread::sleep(Duration::from_millis(5));
            }
        }
    }

    let remaining = deadline.saturating_duration_since(std::time::Instant::now());

    match ack_rx.recv_timeout(remaining) {
        Ok(Ok(())) => Ok(()),
        Ok(Err(error)) => Err(io::Error::other(error)),
        Err(mpsc::RecvTimeoutError::Timeout) => Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "DataBus writer did not acknowledge revocation barrier",
        )),
        Err(mpsc::RecvTimeoutError::Disconnected) => Err(io::Error::new(
            io::ErrorKind::BrokenPipe,
            "DataBus writer exited before acknowledging revocation",
        )),
    }
}

fn send_error(tx: &Sender, code: &str) {
    let payload = serde_json::json!({"error": code}).to_string();
    let _ = tx.try_send(WriterCommand::Message(payload));
}

fn handle_client(mut stream: UnixStream, state: Arc<Mutex<State>>) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));

    let identity = match window_peer::peer_identity(&stream) {
        Ok(identity) => identity,
        Err(_) => return,
    };

    // audit token 提供连接对端的内核 PID/version；
    // proc_pidinfo 再确认该 PID 仍是父进程授权时捕获的同一个进程实例。
    let peer_start_time = match window_peer::process_start_time(identity.pid) {
        Ok(start_time) => start_time,
        Err(_) => return,
    };

    let role = {
        let mut state = match state.lock() {
            Ok(state) => state,
            Err(_) => return,
        };

        let role = state
            .authorizations
            .iter()
            .find(|(_, auth)| auth.pid == identity.pid && auth.start_time == peer_start_time)
            .map(|(role, _)| role.clone());

        let Some(role) = role else {
            return;
        };

        let auth = match state.authorizations.get_mut(&role) {
            Some(auth) => auth,
            None => return,
        };

        match &auth.identity {
            Some(previous) if previous != &identity => return,
            Some(_) => {}
            None => auth.identity = Some(identity.clone()),
        }

        (role, auth.generation)
    };

    let (role, generation) = role;

    let (tx, rx) = mpsc::sync_channel::<WriterCommand>(OUT_QUEUE);

    let writer_stream = match stream.try_clone() {
        Ok(stream) => stream,
        Err(_) => return,
    };

    let writer = thread::Builder::new()
        .name("jvm-data-bus-writer".into())
        .spawn(move || writer_loop(writer_stream, rx));

    if writer.is_err() {
        return;
    }

    {
        let mut state = match state.lock() {
            Ok(state) => state,
            Err(_) => return,
        };

        let still_authorized = state.authorizations.get(&role).is_some_and(|auth| {
            auth.pid == identity.pid
                && auth.generation == generation
                && auth.identity.as_ref() == Some(&identity)
        });

        if !still_authorized {
            send_error(&tx, "authorization_revoked");
            return;
        }

        if state.registrations.contains_key(&role) {
            send_error(&tx, "role_already_connected");
            return;
        }

        state.registrations.insert(
            role.clone(),
            Registration {
                sender: tx.clone(),
                generation,
            },
        );
    }

    eprintln!(
        "[DataBus] authenticated peer connected: role={role} pid={}",
        identity.pid
    );

    loop {
        let line = match read_bounded_line(&mut stream) {
            Ok(BoundedLine::Line(line)) => line,
            Ok(BoundedLine::Eof) => break,
            Ok(BoundedLine::Idle) => {
                let authorized = match state.lock() {
                    Ok(state) => state.authorizations.get(&role).is_some_and(|auth| {
                        auth.pid == identity.pid
                            && auth.generation == generation
                            && auth.identity.as_ref() == Some(&identity)
                    }),
                    Err(_) => false,
                };

                if !authorized {
                    break;
                }
                continue;
            }
            Err(_) => break,
        };

        if line.trim().is_empty() {
            continue;
        }

        let mut message: serde_json::Value = match serde_json::from_str::<serde_json::Value>(&line)
        {
            Ok(value) if value.is_object() => value,
            _ => {
                send_error(&tx, "invalid_json");
                continue;
            }
        };

        if message.get("register").is_some() || message.get("from").is_some() {
            send_error(&tx, "client_identity_fields_forbidden");
            continue;
        }

        let kind = message
            .get("type")
            .or_else(|| message.get("kind"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        if matches!(kind.as_str(), "agent_hello" | "agent_handshake") {
            let claimed_loader = message
                .get("loader")
                .and_then(|v| v.as_str())
                .unwrap_or(role.as_str());
            if claimed_loader != role {
                send_error(&tx, "agent_loader_mismatch");
                continue;
            }
            if let Some(claimed_pid) = message.get("pid").and_then(|v| v.as_u64()) {
                if claimed_pid != u64::from(identity.pid) {
                    send_error(&tx, "agent_pid_mismatch");
                    continue;
                }
            }
            let hello = VerifiedAgentHello {
                role: role.clone(),
                pid: identity.pid,
                pid_version: identity.pid_version,
                loader: claimed_loader.to_string(),
                session_id: message
                    .get("session_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                authority_epoch: message
                    .get("authority_epoch")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0),
                agent_version: message
                    .get("agent_version")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                build_id: message
                    .get("build_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                agent_sha256: message
                    .get("agent_sha256")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                protocol_version: message
                    .get("protocol_version")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0) as u32,
                generation_id: message
                    .get("generation_id")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string()),
                manifest_sha256: message
                    .get("manifest_sha256")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string()),
                auth_generation: generation,
            };
            if let Ok(mut st) = state.lock() {
                let still_auth = st.authorizations.get(&role).is_some_and(|a| {
                    a.pid == identity.pid && a.generation == generation
                });
                if !still_auth {
                    send_error(&tx, "authorization_revoked");
                    break;
                }
                st.agent_hellos.insert(role.clone(), hello);
            }
            eprintln!(
                "[DataBus] Verified Agent HELLO: role={role} pid={} pid_version={}",
                identity.pid, identity.pid_version
            );
            let ack = serde_json::json!({
                "agent_hello_ack": true,
                "role": role,
                "pid": identity.pid,
                "pid_version": identity.pid_version,
            })
            .to_string();
            let _ = tx.try_send(WriterCommand::Message(ack));
            continue;
        }
        let mut to = message
            .get("to")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let mut broadcast = message
            .get("broadcast")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        let authoritative = matches!(
            kind.as_str(),
            "player_move"
                | "player_sync"
                | "player_leave"
                | "entity_spawn"
                | "entity_update"
                | "entity_remove"
                | "monster_spawn"
                | "monster_update"
                | "monster_remove"
                | "mechanical_state"
                | "mechanical_snapshot"
                | "mechanical_operation_result"
                | "item_sync"
                | "block_sync"
                | "container_snapshot"
                | "container_delta"
                | "container_close"
                | "drop_spawn"
                | "drop_update"
                | "drop_despawn"
                | "drop_pickup_ack"
                | "interact_ack"
                | "craft_reserve_ack"
                | "craft_ack"
        );

        // Create runs only inside the NeoForge JVM in the 1.21.1 setup, so read-only
        // mechanical telemetry (display-only, never world-mutating) is accepted from NeoForge too.
        let read_only_mech_telemetry = kind == "mechanical_state" && role == "neoforge";
        if authoritative && role != "fabric" && !read_only_mech_telemetry {
            send_error(&tx, "state_authority_violation");
            continue;
        }

        if kind == "player_sync" && role == "fabric" {
            if let Ok(mut st) = state.lock() {
                st.player_sync_count = st.player_sync_count.saturating_add(1);
                if let Some(wid) = message.get("world_id").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                    st.fabric_world_id = Some(wid.to_string());
                }
                if st.player_sync_count == 1 || st.player_sync_count % 40 == 0 {
                    eprintln!("[DataBus][PlayerSync] fabric->bus count={}", st.player_sync_count);
                }
            }
        } else if kind == "player_leave" && role == "fabric" {
            if let Ok(mut st) = state.lock() {
                st.fabric_world_id = None;
                st.registry_compat.reset_fabric_mechanical_state();
                eprintln!("[DataBus][PlayerSync] fabric left world");
            }
        } else if kind == "player_sync_ack" && role == "neoforge" {
            let applied = message.get("applied").and_then(|v| v.as_bool()).unwrap_or(true);
            if applied {
                if let Ok(mut st) = state.lock() {
                    st.player_sync_ack_count = st.player_sync_ack_count.saturating_add(1);
                    if let Some(wid) = message.get("neoforge_world_id").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                        st.neoforge_world_id = Some(wid.to_string());
                    }
                    if st.player_sync_ack_count == 1 || st.player_sync_ack_count % 40 == 0 {
                        eprintln!("[DataBus][PlayerSync] neoforge->bus ack_count={}", st.player_sync_ack_count);
                    }
                }
            }
        } else if matches!(kind.as_str(), "monster_spawn" | "monster_update" | "monster_remove") && role == "fabric" {
            if let Ok(mut st) = state.lock() {
                st.entity_sync_count = st.entity_sync_count.saturating_add(1);
                if let Some(eid) = message
                    .get("entity_id")
                    .or_else(|| message.get("id"))
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                {
                    if kind == "monster_remove" {
                        st.registry_compat.combat_sync.remove_entity(eid);
                    } else {
                        let hp = message.get("hp").and_then(|v| v.as_f64()).unwrap_or(20.0) as f32;
                        let max_hp = message.get("max_hp").and_then(|v| v.as_f64()).unwrap_or(20.0) as f32;
                        let x = message.get("x").and_then(|v| v.as_f64()).unwrap_or(0.0);
                        let y = message.get("y").and_then(|v| v.as_f64()).unwrap_or(64.0);
                        let z = message.get("z").and_then(|v| v.as_f64()).unwrap_or(0.0);
                        let epoch = message.get("authority_epoch").and_then(|v| v.as_u64()).unwrap_or(0);
                        let _ = st.registry_compat.combat_sync.upsert_entity(
                            CombatEntity {
                                entity_id: eid.to_string(),
                                hp,
                                max_hp,
                                alive: hp > 0.0,
                                pos: Vec3 { x, y, z },
                                death_drop_item: None,
                            },
                            epoch,
                        );
                    }
                }
                if st.entity_sync_count == 1 || st.entity_sync_count % 40 == 0 {
                    eprintln!("[DataBus][EntitySync] fabric->bus kind={kind} count={}", st.entity_sync_count);
                }
            }
        } else if matches!(kind.as_str(), "drop_spawn" | "drop_update") && role == "fabric" {
            let drop = DropEntity {
                drop_id: message.get("drop_id").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                item_id: message.get("item_id").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                count: message.get("count").and_then(|v| v.as_u64()).unwrap_or(0) as u32,
                pos: Vec3 {
                    x: message.get("x").and_then(|v| v.as_f64()).unwrap_or(0.0),
                    y: message.get("y").and_then(|v| v.as_f64()).unwrap_or(64.0),
                    z: message.get("z").and_then(|v| v.as_f64()).unwrap_or(0.0),
                },
                vel: Vec3 {
                    x: message.get("vx").and_then(|v| v.as_f64()).unwrap_or(0.0),
                    y: message.get("vy").and_then(|v| v.as_f64()).unwrap_or(0.0),
                    z: message.get("vz").and_then(|v| v.as_f64()).unwrap_or(0.0),
                },
                authority_epoch: message.get("authority_epoch").and_then(|v| v.as_u64()).unwrap_or(0),
                seq: message.get("seq").and_then(|v| v.as_u64()).unwrap_or(0),
                claimed_by: None,
            };
            let mapped = if let Ok(mut st) = state.lock() {
                match st.registry_compat.drop_sync.upsert_drop(drop.clone()) {
                    Ok(()) => Some(st.registry_compat.map_item_for_neoforge(&drop.item_id)),
                    Err(err) => {
                        eprintln!("[DataBus][DropSync] rejected {kind} id={}: {:?}", drop.drop_id, err);
                        None
                    }
                }
            } else {
                None
            };
            let Some((mapped_item_id, degraded)) = mapped else {
                continue;
            };
            message["mapped_item_id"] = serde_json::Value::String(mapped_item_id);
            message["degraded"] = serde_json::Value::Bool(degraded);
        } else if kind == "drop_despawn" && role == "fabric" {
            let drop_id = message.get("drop_id").and_then(|v| v.as_str()).unwrap_or("");
            let epoch = message.get("authority_epoch").and_then(|v| v.as_u64()).unwrap_or(0);
            let seq = message.get("seq").and_then(|v| v.as_u64()).unwrap_or(0);
            let ok = state
                .lock()
                .ok()
                .is_some_and(|mut st| st.registry_compat.drop_sync.despawn_drop(drop_id, epoch, seq).is_ok());
            if !ok {
                eprintln!("[DataBus][DropSync] rejected drop_despawn id={drop_id} epoch={epoch} seq={seq}");
                continue;
            }
        } else if kind == "drop_pickup_intent" && role == "neoforge" {
            let drop_id = message.get("drop_id").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let claimant = role.clone();
            message["claimant"] = serde_json::Value::String(claimant.clone());
            let epoch = message.get("authority_epoch").and_then(|v| v.as_u64()).unwrap_or(0);
            let result = if let Ok(mut st) = state.lock() {
                let fabric_online = st.registrations.get("fabric").zip(st.authorizations.get("fabric")).is_some_and(|(r, a)| r.generation == a.generation);
                if !fabric_online {
                    Err("authority_offline")
                } else {
                    match st.registry_compat.drop_sync.claim_pickup(&drop_id, &claimant, epoch) {
                        Ok(_) => Ok(()),
                        Err(_) => Err("drop_claim_rejected"),
                    }
                }
            } else {
                Err("bus_lock_busy")
            };
            if let Err(reason) = result {
                let mut reject_obj = serde_json::json!({
                    "type": "drop_pickup_ack",
                    "loader": "fabric",
                    "drop_id": drop_id,
                    "item_id": "",
                    "count": 0,
                    "claimant": claimant,
                    "authority_epoch": epoch,
                    "accepted": false,
                    "reason": reason
                });
                if let Some(sid) = message
                    .get("session_id")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                {
                    reject_obj["session_id"] = serde_json::Value::String(sid.to_string());
                }
                let _ = tx.try_send(WriterCommand::Message(reject_obj.to_string()));
                continue;
            }
            if to.is_empty() && !broadcast {
                to = "fabric".to_string();
            }
        } else if kind == "drop_pickup_ack" && role == "fabric" {
            let accepted = message.get("accepted").and_then(|v| v.as_bool()).unwrap_or(false);
            let drop_id = message.get("drop_id").and_then(|v| v.as_str()).unwrap_or("");
            let item_id = message.get("item_id").and_then(|v| v.as_str()).unwrap_or("");
            if let Ok(mut st) = state.lock() {
                if !drop_id.is_empty() {
                    if accepted {
                        st.registry_compat.drop_sync.confirm_pickup_tombstone(drop_id);
                    } else {
                        st.registry_compat.drop_sync.rollback_pickup_claim(drop_id);
                    }
                }
                if !item_id.is_empty() {
                    let (mapped_item_id, degraded) = st.registry_compat.map_item_for_neoforge(item_id);
                    message["mapped_item_id"] = serde_json::Value::String(mapped_item_id);
                    message["degraded"] = serde_json::Value::Bool(degraded);
                }
            }
        } else if kind == "monster_ack" && role == "neoforge" {
            let applied = message.get("applied").and_then(|v| v.as_bool()).unwrap_or(true);
            if applied {
                if let Ok(mut st) = state.lock() {
                    st.entity_sync_ack_count = st.entity_sync_ack_count.saturating_add(1);
                    if st.entity_sync_ack_count == 1 || st.entity_sync_ack_count % 40 == 0 {
                        eprintln!("[DataBus][EntitySync] neoforge->bus ack_count={}", st.entity_sync_ack_count);
                    }
                }
            }
        } else if kind == "registry_sync" {
            let vanilla_items = message.get("vanilla_items").and_then(|v| v.as_u64()).unwrap_or(0);
            let vanilla_blocks = message.get("vanilla_blocks").and_then(|v| v.as_u64()).unwrap_or(0);
            let mod_ids: Vec<String> = message
                .get("mod_ids")
                .and_then(|v| v.as_array())
                .map(|arr| arr.iter().filter_map(|x| x.as_str().map(String::from)).collect())
                .unwrap_or_default();
            let mod_items: Vec<String> = message
                .get("mod_items")
                .and_then(|v| v.as_array())
                .map(|arr| arr.iter().filter_map(|x| x.as_str().map(String::from)).collect())
                .unwrap_or_default();
            let mod_blocks: Vec<String> = message
                .get("mod_blocks")
                .and_then(|v| v.as_array())
                .map(|arr| arr.iter().filter_map(|x| x.as_str().map(String::from)).collect())
                .unwrap_or_default();
            eprintln!(
                "[DataBus][RegistrySync] role={} vanilla_items={} vanilla_blocks={} mod_ids={:?} mod_items={} mod_blocks={}",
                role, vanilla_items, vanilla_blocks, mod_ids, mod_items.len(), mod_blocks.len()
            );
            if let Ok(mut st) = state.lock() {
                st.registry_compat.record(&role, mod_ids, mod_items, mod_blocks);
            }
        } else if kind == "item_sync" && role == "fabric" {
            let main_item = message.get("main_hand_item").and_then(|v| v.as_str()).unwrap_or("minecraft:air").to_string();
            let off_item = message.get("off_hand_item").and_then(|v| v.as_str()).unwrap_or("minecraft:air").to_string();
            let raw_hotbar = message.get("hotbar").and_then(|v| v.as_str()).unwrap_or("").to_string();
            if let Ok(mut st) = state.lock() {
                st.registry_compat.item_sync_count = st.registry_compat.item_sync_count.saturating_add(1);
                let (mapped_main, deg_main) = st.registry_compat.map_item_for_neoforge(&main_item);
                let (mapped_off, deg_off) = st.registry_compat.map_item_for_neoforge(&off_item);
                let mut degraded = deg_main || deg_off;
                if !raw_hotbar.is_empty() {
                    let mapped_slots: Vec<String> = raw_hotbar
                        .split(',')
                        .map(|slot| {
                            if let Some((id, count)) = slot.split_once('#') {
                                let (mapped_id, deg) = st.registry_compat.map_item_for_neoforge(id);
                                if deg {
                                    degraded = true;
                                }
                                format!("{mapped_id}#{count}")
                            } else {
                                slot.to_string()
                            }
                        })
                        .collect();
                    message["hotbar"] = serde_json::Value::String(mapped_slots.join(","));
                }
                message["mapped_main_hand_item"] = serde_json::Value::String(mapped_main.clone());
                message["mapped_off_hand_item"] = serde_json::Value::String(mapped_off.clone());
                message["degraded"] = serde_json::Value::Bool(degraded);
                if st.registry_compat.item_sync_count <= 5 || st.registry_compat.item_sync_count % 20 == 0 {
                    eprintln!(
                        "[DataBus][ItemSync] count={} main={}->{} off={}->{} degraded={}",
                        st.registry_compat.item_sync_count, main_item, mapped_main, off_item, mapped_off, degraded
                    );
                }
            }
        } else if kind == "block_sync" && role == "fabric" {
            let block_id = message.get("block_id").and_then(|v| v.as_str()).unwrap_or("minecraft:air").to_string();
            if let Ok(mut st) = state.lock() {
                st.registry_compat.block_sync_count = st.registry_compat.block_sync_count.saturating_add(1);
                let (mapped_block, degraded) = st.registry_compat.map_block_for_neoforge(&block_id);
                message["mapped_block_id"] = serde_json::Value::String(mapped_block.clone());
                message["degraded"] = serde_json::Value::Bool(degraded);
                if st.registry_compat.block_sync_count <= 5 || st.registry_compat.block_sync_count % 20 == 0 {
                    eprintln!(
                        "[DataBus][BlockSync] count={} block={}->{} degraded={}",
                        st.registry_compat.block_sync_count, block_id, mapped_block, degraded
                    );
                }
            }
        } else if kind == "container_snapshot" && role == "fabric" {
            let snapshot = match ContainerSnapshot::from_databus_message(&message) {
                Ok(snap) => snap,
                Err(err) => {
                    eprintln!("[DataBus][ContainerSync] rejected invalid snapshot: {:?}", err);
                    continue;
                }
            };
            let normalized = if let Ok(mut st) = state.lock() {
                let neoforge_reported = st.registry_compat.neoforge_reported;
                let neoforge_items = st.registry_compat.neoforge_mod_items.clone();
                st.registry_compat.container_sync.apply_snapshot(snapshot, |id| {
                    if id.is_empty() || id.starts_with("minecraft:") || !neoforge_reported {
                        (id.to_string(), false)
                    } else if neoforge_items.contains(id) {
                        (id.to_string(), false)
                    } else {
                        ("minecraft:barrier".to_string(), true)
                    }
                })
            } else {
                continue;
            };
            match normalized {
                Ok(norm) => {
                    let slots_json: Vec<serde_json::Value> = norm
                        .slots
                        .values()
                        .map(|s| serde_json::to_value(s).unwrap_or(serde_json::Value::Null))
                        .collect();
                    message["slots"] = serde_json::Value::Array(slots_json);
                    message["read_only_to_fabric_world"] = serde_json::Value::Bool(true);
                }
                Err(err) => {
                    eprintln!("[DataBus][ContainerSync] rejected snapshot: {:?}", err);
                    continue;
                }
            }
        } else if kind == "container_delta" && role == "fabric" {
            let delta = match ContainerDelta::from_databus_message(&message) {
                Ok(d) => d,
                Err(err) => {
                    eprintln!("[DataBus][ContainerSync] rejected invalid delta: {:?}", err);
                    continue;
                }
            };
            let normalized = if let Ok(mut st) = state.lock() {
                let neoforge_reported = st.registry_compat.neoforge_reported;
                let neoforge_items = st.registry_compat.neoforge_mod_items.clone();
                st.registry_compat.container_sync.apply_delta(delta, |id| {
                    if id.is_empty() || id.starts_with("minecraft:") || !neoforge_reported {
                        (id.to_string(), false)
                    } else if neoforge_items.contains(id) {
                        (id.to_string(), false)
                    } else {
                        ("minecraft:barrier".to_string(), true)
                    }
                })
            } else {
                continue;
            };
            match normalized {
                Ok(norm) => {
                    let changes_json: Vec<serde_json::Value> = norm
                        .changes
                        .iter()
                        .map(|s| serde_json::to_value(s).unwrap_or(serde_json::Value::Null))
                        .collect();
                    message["changes"] = serde_json::Value::Array(changes_json);
                    message["read_only_to_fabric_world"] = serde_json::Value::Bool(true);
                }
                Err(err) => {
                    eprintln!("[DataBus][ContainerSync] rejected delta: {:?}", err);
                    continue;
                }
            }
        } else if kind == "container_close" && role == "fabric" {
            let cid = message
                .get("container_id")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let epoch = message
                .get("authority_epoch")
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            let seq = message.get("seq").and_then(|v| v.as_u64()).unwrap_or(0);
            if let Ok(mut st) = state.lock() {
                if let Err(err) = st.registry_compat.container_sync.close_container(cid, epoch, seq) {
                    eprintln!("[DataBus][ContainerSync] rejected close: {:?}", err);
                    continue;
                }
            }
        } else if matches!(kind.as_str(), "container_mutate" | "cmd_container_mutate") {
            let reason = match ContainerSyncState::attempt_client_container_mutation() {
                Err(crate::container_sync::ContainerSyncError::MutationRejected(r)) => r,
                _ => "real_cross_process_container_mutation_disabled",
            };
            send_error(&tx, reason);
            continue;
        } else if kind == "interact_intent" && role == "neoforge" {
            let req_id = message.get("request_id").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let action = message
                .get("action")
                .and_then(|v| v.as_str())
                .unwrap_or("right_click_block")
                .to_string();
            let target_id = message.get("target_id").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let item_id = message.get("item_id").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let session_id = message
                .get("session_id")
                .and_then(|v| v.as_str())
                .map(String::from);
            let authority_epoch = message.get("authority_epoch").and_then(|v| v.as_u64());
            if req_id.is_empty() {
                send_error(&tx, "missing_request_id");
                continue;
            }
            let decision = if let Ok(mut st) = state.lock() {
                let expired = st
                    .registry_compat
                    .drain_expired_interacts(Instant::now(), INTERACT_ACK_TIMEOUT);
                send_fail_closed_interacts_to_neoforge(&mut st, expired, "interact_ack_timeout");

                st.registry_compat.interact_intent_count = st.registry_compat.interact_intent_count.saturating_add(1);
                let authority_online = match (
                    st.registrations.get("fabric"),
                    st.authorizations.get("fabric"),
                ) {
                    (Some(reg), Some(auth)) => reg.generation == auth.generation,
                    _ => false,
                };
                let res = st.registry_compat.evaluate_interact_intent(
                    &action,
                    &target_id,
                    &item_id,
                    authority_online,
                );
                if res.is_ok() {
                    st.registry_compat.track_pending_interact(PendingInteractIntent {
                        request_id: req_id.clone(),
                        action: action.clone(),
                        target_id: target_id.clone(),
                        item_id: item_id.clone(),
                        session_id: session_id.clone(),
                        authority_epoch,
                        created_at: Instant::now(),
                    });
                }
                res
            } else {
                Err("state_lock_poisoned")
            };
            if let Err(reason) = decision {
                eprintln!(
                    "[DataBus][Interact] rejected req={} action={} target={} item={} reason={}",
                    req_id, action, target_id, item_id, reason
                );
                let reject = build_fail_closed_interact_ack(
                    &req_id,
                    &action,
                    &target_id,
                    &item_id,
                    session_id.as_deref(),
                    authority_epoch,
                    reason,
                );
                let _ = tx.try_send(WriterCommand::Message(reject));
                continue;
            }
            if to.is_empty() && !broadcast {
                to = "fabric".to_string();
            }
            eprintln!(
                "[DataBus][Interact] routed req={} action={} target={} item={}",
                req_id, action, target_id, item_id
            );
        } else if kind == "interact_ack" && role == "fabric" {
            let req_id = message.get("request_id").and_then(|v| v.as_str()).unwrap_or("");
            let target_id = message.get("target_id").and_then(|v| v.as_str()).unwrap_or("");
            let accepted = message.get("accepted").and_then(|v| v.as_bool()).unwrap_or(false);
            let reason = message.get("reason").and_then(|v| v.as_str()).unwrap_or("");
            if let Ok(mut st) = state.lock() {
                st.registry_compat.interact_ack_count = st.registry_compat.interact_ack_count.saturating_add(1);
                st.registry_compat.resolve_pending_interact(req_id);
            }
            eprintln!(
                "[DataBus][Interact] ack req={} target={} accepted={} reason={}",
                req_id, target_id, accepted, reason
            );
        } else if kind == "craft_registry_sync" && (role == "fabric" || role == "neoforge") {
            let items_arr = message
                .get("items")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();
            let recipes_arr = message
                .get("recipes")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();
            let items = items_arr.len();
            let recipes = recipes_arr.len();
            if let Ok(mut live) = craft_drawer_live_state().lock() {
                if !items_arr.is_empty() {
                    let mut drawer_items = Vec::with_capacity(items_arr.len().min(512));
                    for item in items_arr.iter().take(512) {
                        if let Some(id) = item.get("id").and_then(|v| v.as_str()) {
                            let name = item
                                .get("display_name")
                                .or_else(|| item.get("name"))
                                .and_then(|v| v.as_str())
                                .unwrap_or(id);
                            let ns = item
                                .get("namespace")
                                .and_then(|v| v.as_str())
                                .unwrap_or_else(|| id.split(':').next().unwrap_or("mod"));
                            let icon = item.get("icon_path").and_then(|v| v.as_str());
                            let mut ingredients = Vec::new();
                            for r in &recipes_arr {
                                if r.get("result_id").and_then(|v| v.as_str()) == Some(id) {
                                    if let Some(ings) =
                                        r.get("ingredients").and_then(|v| v.as_array())
                                    {
                                        for ing in ings.iter().take(16) {
                                            if let Some(ing_id) =
                                                ing.get("id").and_then(|v| v.as_str())
                                            {
                                                let count = ing
                                                    .get("count")
                                                    .and_then(|v| v.as_u64())
                                                    .unwrap_or(1);
                                                ingredients.push(serde_json::json!({
                                                    "id": ing_id,
                                                    "count": count
                                                }));
                                            }
                                        }
                                    }
                                    break;
                                }
                            }
                            let mut obj = serde_json::json!({
                                "id": id,
                                "displayName": name,
                                "namespace": ns,
                                "ingredients": ingredients
                            });
                            if let Some(icon_path) = icon {
                                obj["iconPath"] = serde_json::Value::String(icon_path.to_string());
                            }
                            drawer_items.push(obj);
                        }
                    }
                    live.items = drawer_items;
                    live.version = live.version.wrapping_add(1);
                }
            }
            eprintln!(
                "[DataBus][CraftBridge] craft_registry_sync role={} items={} recipes={}",
                role, items, recipes
            );
        } else if kind == "screen_open" && (role == "fabric" || role == "neoforge") {
            let screen = message.get("screen").and_then(|v| v.as_str()).unwrap_or("");
            let open = message
                .get("open")
                .and_then(|v| v.as_bool())
                .unwrap_or(!screen.is_empty());
            if role == "fabric" {
                if let Ok(mut live) = craft_drawer_live_state().lock() {
                    live.screen_open = open;
                }
            }
            eprintln!(
                "[DataBus][CraftBridge] screen_open role={} open={} screen={}",
                role, open, screen
            );
        } else if kind == "craft_intent" && (role == "fabric" || role == "neoforge") {
            let tx_id = message.get("tx_id").and_then(|v| v.as_str()).unwrap_or("");
            if !crate::craft_bridge::is_craft_bridge_enabled_from_env() {
                let reject = serde_json::json!({
                    "type": "craft_ack",
                    "tx_id": tx_id,
                    "accepted": false,
                    "reason": "craft_bridge_disabled"
                })
                .to_string();
                let _ = tx.try_send(WriterCommand::Message(reject));
                continue;
            }
            if to.is_empty() && !broadcast {
                to = "fabric".to_string();
            }
            eprintln!(
                "[DataBus][CraftBridge] craft_intent routed role={} tx_id={}",
                role, tx_id
            );
        } else if kind == "craft_reserve_ack" && role == "fabric" {
            let tx_id = message.get("tx_id").and_then(|v| v.as_str()).unwrap_or("");
            let accepted = message.get("accepted").and_then(|v| v.as_bool()).unwrap_or(false);
            if to.is_empty() && !broadcast {
                to = "neoforge".to_string();
            }
            eprintln!(
                "[DataBus][CraftBridge] craft_reserve_ack tx_id={} accepted={}",
                tx_id, accepted
            );
        } else if kind == "craft_grant_ack" && role == "neoforge" {
            let tx_id = message.get("tx_id").and_then(|v| v.as_str()).unwrap_or("");
            let accepted = message.get("accepted").and_then(|v| v.as_bool()).unwrap_or(false);
            if to.is_empty() && !broadcast {
                to = "fabric".to_string();
            }
            eprintln!(
                "[DataBus][CraftBridge] craft_grant_ack tx_id={} accepted={}",
                tx_id, accepted
            );
        } else if kind == "craft_ack" && (role == "fabric" || role == "neoforge") {
            let tx_id = message.get("tx_id").and_then(|v| v.as_str()).unwrap_or("");
            let accepted = message.get("accepted").and_then(|v| v.as_bool()).unwrap_or(false);
            eprintln!(
                "[DataBus][CraftBridge] craft_ack role={} tx_id={} accepted={}",
                role, tx_id, accepted
            );
        } else if kind == "mechanical_probe" && (role == "fabric" || role == "neoforge") {
            let present = message
                .get("create_runtime_present")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let epoch = message
                .get("authority_epoch")
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            if let Ok(mut st) = state.lock() {
                // Do not let a loader without Create overwrite a positive probe from the other loader.
                let already_present = st.registry_compat.create_runtime_present == Some(true);
                if present || !already_present {
                    st.registry_compat.create_runtime_present = Some(present);
                    st.registry_compat
                        .mechanical_mirror
                        .apply_probe(present, epoch);
                }
            }
            eprintln!(
                "[DataBus][MechanicalProbe] role={} create_runtime_present={} epoch={}",
                role, present, epoch
            );
        } else if kind == "mechanical_state" && (role == "fabric" || role == "neoforge") {
            let snapshot = match MechanicalGuiSnapshot::from_databus_mechanical_state(&message) {
                Ok(snap) => snap,
                Err(reason) => {
                    eprintln!(
                        "[DataBus][MechanicalState] rejected invalid payload: {:?}",
                        reason
                    );
                    continue;
                }
            };
            let normalized = {
                let Ok(mut st) = state.lock() else {
                    continue;
                };
                if let Err(reason) = st.registry_compat.mechanical_mirror.apply_snapshot(snapshot.clone()) {
                    eprintln!(
                        "[DataBus][MechanicalState] rejected frame id={} epoch={} seq={}: {:?}",
                        snapshot.structure_id, snapshot.authority_epoch, snapshot.seq, reason
                    );
                    continue;
                }
                st.registry_compat.create_runtime_present = Some(snapshot.create_runtime_present);
                st.registry_compat.latest_mech_summary = Some(
                    st.registry_compat
                        .mechanical_mirror
                        .to_hud_summary()
                        .strip_prefix("Create: ")
                        .unwrap_or("")
                        .to_string(),
                );
                snapshot.to_databus_payload()
            };
            if let Some(obj) = message.as_object_mut() {
                if let Some(norm_obj) = normalized.as_object() {
                    for (k, v) in norm_obj {
                        if k != "loader" {
                            obj.insert(k.clone(), v.clone());
                        }
                    }
                }
            }
            eprintln!(
                "[DataBus][MechanicalState] id={} rpm={:.2} stress={:.2} capacity={:.2} overstressed={} epoch={} seq={}",
                snapshot.structure_id,
                snapshot.rpm,
                snapshot.stress_su,
                snapshot.capacity_su,
                snapshot.overstressed,
                snapshot.authority_epoch,
                snapshot.seq
            );
        } else if kind == "mod_block_proxy" && role == "neoforge" {
            let mod_block_id = message
                .get("mod_block_id")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            let proxy_action = message
                .get("proxy_action")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            let is_non_vanilla = mod_block_id.contains(':') && !mod_block_id.starts_with("minecraft:");
            let valid_action = proxy_action == "place" || proxy_action == "remove";
            if !is_non_vanilla || !valid_action {
                send_error(&tx, "invalid_mod_block_proxy");
                continue;
            }
            let proxy_block = if proxy_action == "remove" {
                "minecraft:air"
            } else {
                choose_vanilla_collision_proxy(&mod_block_id)
            };
            if let Some(obj) = message.as_object_mut() {
                obj.insert(
                    "proxy_block_id".to_string(),
                    serde_json::Value::String(proxy_block.to_string()),
                );
                obj.insert(
                    "to".to_string(),
                    serde_json::Value::String("fabric".to_string()),
                );
                obj.insert("broadcast".to_string(), serde_json::Value::Bool(false));
            }
            to = "fabric".to_string();
            broadcast = false;
            eprintln!(
                "[DataBus][ModBlockProxy] action={} mod={} -> proxy={}",
                proxy_action, mod_block_id, proxy_block
            );
        } else if matches!(kind.as_str(), "mechanical_control" | "cmd_mech_mutate") {
            let action = message.get("action").and_then(|v| v.as_str()).unwrap_or("");
            let rejected = state
                .lock()
                .ok()
                .is_some_and(|st| st.registry_compat.mechanical_mirror.attempt_control_mutation(action).is_err());
            if rejected {
                send_error(&tx, "real_cross_process_mech_exec_disabled");
            }
            continue;
        }

        // Attack execution requires a separately authenticated server-side
        // authority. No such endpoint is currently registered in this bus.
        // Never confuse successful message routing with applied damage.
        if kind == "attack_request" {
            if role == "fabric" {
                send_error(&tx, "attack_authority_unavailable");
            } else {
                send_error(&tx, "state_authority_violation");
            }
            continue;
        }

        // Client runtimes must never manufacture authoritative attack results.
        if kind == "attack_result" {
            send_error(&tx, "attack_result_authority_violation");
            continue;
        }

        if to.is_empty() && !broadcast {
            send_error(&tx, "missing_to");
            continue;
        }

        message["from"] = serde_json::Value::String(role.clone());
        let payload = match serde_json::to_string(&message) {
            Ok(payload) if payload.len() <= MAX_MESSAGE => payload,
            _ => {
                send_error(&tx, "message_too_large");
                continue;
            }
        };

        // 授权检查、接收方 generation 检查和 try_send 必须处于同一锁作用域。
        // 这样 revoke() 返回成功后，不可能再有旧授权消息被投递。
        // try_send 是非阻塞操作，不会等待接收队列腾出空间。
        let (authorized, target_count, delivered) = {
            let mut state = match state.lock() {
                Ok(state) => state,
                Err(_) => break,
            };

            let authorized = state.authorizations.get(&role).is_some_and(|auth| {
                auth.pid == identity.pid
                    && auth.generation == generation
                    && auth.identity.as_ref() == Some(&identity)
            });

            if !authorized {
                if kind == "drop_pickup_intent" && role == "neoforge" {
                    if let Some(drop_id) = message.get("drop_id").and_then(|v| v.as_str()) {
                        state.registry_compat.drop_sync.rollback_pickup_claim(drop_id);
                    }
                }
                (false, 0usize, false)
            } else {
                let mut target_count = 0usize;
                let mut delivered = false;

                if broadcast {
                    for (name, registration) in &state.registrations {
                        if name == &role {
                            continue;
                        }

                        let recipient_authorized = state
                            .authorizations
                            .get(name)
                            .is_some_and(|auth| auth.generation == registration.generation);

                        if !recipient_authorized {
                            continue;
                        }

                        target_count += 1;
                        if registration
                            .sender
                            .try_send(WriterCommand::Message(payload.clone()))
                            .is_ok()
                        {
                            delivered = true;
                        }
                    }
                } else if let Some(registration) = state.registrations.get(&to) {
                    let recipient_authorized = state
                        .authorizations
                        .get(&to)
                        .is_some_and(|auth| auth.generation == registration.generation);

                    if recipient_authorized {
                        target_count = 1;
                        delivered = registration
                            .sender
                            .try_send(WriterCommand::Message(payload.clone()))
                            .is_ok();
                    }
                }

                if (target_count == 0 || !delivered)
                    && kind == "drop_pickup_intent"
                    && role == "neoforge"
                {
                    if let Some(drop_id) = message.get("drop_id").and_then(|v| v.as_str()) {
                        state.registry_compat.drop_sync.rollback_pickup_claim(drop_id);
                    }
                }

                (true, target_count, delivered)
            }
        };

        if !authorized {
            send_error(&tx, "authorization_revoked");
            break;
        }

        if target_count == 0 {
            send_error(&tx, "peer_offline");
            continue;
        }

        if delivered {
            let ack = serde_json::json!({
                "routed": true,
                "from": role,
                "to": if broadcast { "*".to_string() } else { to.clone() }
            })
            .to_string();
            let _ = tx.try_send(WriterCommand::Message(ack));
        } else {
            send_error(&tx, "peer_backpressure");
        }
    }

    if let Ok(mut state) = state.lock() {
        let owns_registration = state
            .registrations
            .get(&role)
            .is_some_and(|registration| registration.generation == generation);

        if owns_registration {
            state.registrations.remove(&role);
            state.agent_hellos.remove(&role);
            if role == "fabric" {
                state.fabric_world_id = None;
                state.registry_compat.reset_fabric_mechanical_state();
                let pending = state.registry_compat.drain_all_pending_interacts();
                send_fail_closed_interacts_to_neoforge(&mut state, pending, "authority_disconnected");
            }
        }
    }

    eprintln!("[DataBus] peer disconnected: role={role}");
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::Release);

        if let Some(handle) = self.accept_thread.take() {
            if handle.thread().id() != thread::current().id() {
                let _ = handle.join();
            }
        }

        if let Ok(metadata) = fs::symlink_metadata(&self.path) {
            if metadata.file_type().is_socket() && metadata.ino() == self.inode {
                let _ = fs::remove_file(&self.path);
            }
        }

        if let Ok(mut state) = self.state.lock() {
            state.registrations.clear();
            state.authorizations.clear();
        }
        let _ = &self.clients;
    }
}

pub fn choose_vanilla_collision_proxy(mod_block_id: &str) -> &'static str {
    let lower = mod_block_id.to_ascii_lowercase();
    let path = lower.split_once(':').map(|(_, p)| p).unwrap_or(lower.as_str());
    if path.contains("glass") {
        "minecraft:tinted_glass"
    } else if path.contains("copper")
        || path.contains("fluid")
        || path.contains("pipe")
        || path.contains("tank")
        || path.contains("pump")
        || path.contains("hose")
        || path.contains("spout")
        || path.contains("drain")
    {
        "minecraft:copper_block"
    } else if path.contains("water_wheel")
        || path.contains("windmill")
        || path.contains("wood")
        || path.contains("depot")
        || path.contains("chute")
    {
        "minecraft:stripped_spruce_wood"
    } else if path.contains("brass")
        || path.contains("motor")
        || path.contains("arm")
        || path.contains("funnel")
        || path.contains("tunnel")
        || path.contains("smart")
        || path.contains("controller")
    {
        "minecraft:gold_block"
    } else if path.contains("iron")
        || path.contains("press")
        || path.contains("mixer")
        || path.contains("saw")
        || path.contains("drill")
        || path.contains("crushing")
        || path.contains("roller")
        || path.contains("harvester")
        || path.contains("plough")
        || path.contains("bearing")
        || path.contains("piston")
    {
        "minecraft:iron_block"
    } else {
        "minecraft:polished_andesite"
    }
}

pub fn mechanical_mirror_render_state() -> Option<MechanicalRenderState> {
    let server = SERVER.get()?;
    let st = server.state.lock().ok()?;
    Some(st.registry_compat.mechanical_mirror.to_render_state())
}

#[derive(Default)]
struct CraftDrawerLiveState {
    screen_open: bool,
    version: u64,
    items: Vec<serde_json::Value>,
}

fn craft_drawer_live_state() -> &'static Mutex<CraftDrawerLiveState> {
    static STATE: OnceLock<Mutex<CraftDrawerLiveState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(CraftDrawerLiveState::default()))
}

pub fn craft_drawer_snapshot() -> (bool, u64, Vec<serde_json::Value>) {
    let Ok(live) = craft_drawer_live_state().lock() else {
        return (false, 0, Vec::new());
    };
    (live.screen_open, live.version, live.items.clone())
}

pub fn mechanical_mirror_snapshot() -> Option<crate::mechanical_gui_mirror::MechanicalGuiSnapshot> {
    let server = SERVER.get()?;
    let st = server.state.lock().ok()?;
    st.registry_compat.mechanical_mirror.latest_snapshot.clone()
}

pub fn live_hud_summary() -> String {
    let Some(server) = SERVER.get() else {
        return "Fusion HUD: DataBus offline".to_string();
    };
    let Ok(st) = server.state.lock() else {
        return "Fusion HUD: lock busy".to_string();
    };
    let rc = &st.registry_compat;
    let common = rc.fabric_mod_ids.intersection(&rc.neoforge_mod_ids).count();
    let f_only = rc.fabric_mod_ids.difference(&rc.neoforge_mod_ids).count();
    let nf_only = rc.neoforge_mod_ids.difference(&rc.fabric_mod_ids).count();
    let create_part = if rc.mechanical_mirror.latest_snapshot.is_some() {
        rc.mechanical_mirror.to_hud_summary()
    } else {
        match (&rc.latest_mech_summary, rc.create_runtime_present) {
            (Some(summary), _) => format!("Create: {summary}"),
            (None, Some(true)) => "Create: ON (idle)".to_string(),
            (None, Some(false)) => "Create: OFF".to_string(),
            (None, None) => "Create: ...".to_string(),
        }
    };
    format!(
        "Mods c={common} f={f_only} nf={nf_only} | {create_part}"
    )
}

#[cfg(test)]
mod writer_barrier_tests {
    use super::*;

    #[test]
    fn barrier_drains_queued_messages_before_eof() {
        let (server, mut peer) = UnixStream::pair().unwrap();
        let (tx, rx) = mpsc::sync_channel(8);

        let writer = thread::spawn(move || writer_loop(server, rx));

        tx.try_send(WriterCommand::Message("first".into())).unwrap();
        tx.try_send(WriterCommand::Message("second".into()))
            .unwrap();
        tx.try_send(WriterCommand::Message("third".into())).unwrap();

        shutdown_writer(&tx).unwrap();
        writer.join().unwrap();

        let mut received = Vec::new();
        std::io::Read::read_to_end(&mut peer, &mut received).unwrap();

        assert_eq!(received, b"first\nsecond\nthird\n");
    }

    #[test]
    fn barrier_fails_when_writer_is_disconnected() {
        let (tx, rx) = mpsc::sync_channel(1);
        drop(rx);

        let error = shutdown_writer(&tx).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
    }

    #[test]
    fn barrier_times_out_when_queue_is_full_and_writer_is_stalled() {
        let (tx, _rx) = mpsc::sync_channel(1);
        tx.try_send(WriterCommand::Message("queued".into()))
            .unwrap();

        let error = shutdown_writer_with_timeout(&tx, Duration::from_millis(30)).unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    }
}

#[cfg(test)]
mod revocation_tests {
    use super::*;

    fn state_with_authorization(role: &str, pid: u32) -> State {
        let mut authorizations = HashMap::new();
        authorizations.insert(
            role.to_string(),
            Authorization {
                pid,
                start_time: window_peer::ProcessStartTime {
                    seconds: 1,
                    microseconds: 0,
                },
                identity: None,
                generation: 7,
            },
        );

        State {
            authorizations,
            registrations: HashMap::new(),
            agent_hellos: HashMap::new(),
            player_sync_count: 0,
            player_sync_ack_count: 0,
            fabric_world_id: None,
            neoforge_world_id: None,
            entity_sync_count: 0,
            entity_sync_ack_count: 0,
            registry_compat: RegistryCompatState::default(),
        }
    }

    #[test]
    fn revoke_removes_only_matching_authorization() {
        let mut state = state_with_authorization("fabric", 1234);

        revoke_from_state(&mut state, "fabric", 1234).unwrap();

        assert!(!state.authorizations.contains_key("fabric"));
        assert!(!state.registrations.contains_key("fabric"));
    }

    #[test]
    fn revoke_rejects_pid_mismatch_without_mutation() {
        let mut state = state_with_authorization("fabric", 1234);

        let error = revoke_from_state(&mut state, "fabric", 5678).unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(state.authorizations.get("fabric").unwrap().pid, 1234);
    }

    #[test]
    fn repeated_revoke_reports_not_found() {
        let mut state = state_with_authorization("fabric", 1234);

        revoke_from_state(&mut state, "fabric", 1234).unwrap();

        let error = revoke_from_state(&mut state, "fabric", 1234).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn revoke_removes_live_registration() {
        let mut state = state_with_authorization("fabric", 1234);
        let (tx, _rx) = mpsc::sync_channel::<WriterCommand>(1);
        state.registrations.insert(
            "fabric".to_string(),
            Registration {
                sender: tx,
                generation: 7,
            },
        );

        revoke_from_state(&mut state, "fabric", 1234).unwrap();

        assert!(state.registrations.is_empty());
        assert!(state.authorizations.is_empty());
    }
}

#[cfg(all(test, target_os = "macos"))]
mod integration_tests {
    use super::*;
    use std::io::{BufRead, BufReader, BufWriter};
    use std::os::unix::fs::PermissionsExt;
    use std::process::{Child, ChildStdin, Command, Stdio};
    use std::sync::mpsc::{self, Receiver};
    use std::time::{Instant, SystemTime, UNIX_EPOCH};

    struct ChildClient {
        child: Child,
        input: BufWriter<ChildStdin>,
        output: Receiver<String>,
    }

    impl ChildClient {
        fn spawn(socket: &std::path::Path, authorized: bool) -> Self {
            let mut command = Command::new(std::env::current_exe().unwrap());
            command
                .arg("--exact")
                .arg("data_bus::integration_tests::subprocess_client_entry")
                .arg("--nocapture")
                .env("JVM_COMBINER_DATABUS_CHILD", "1")
                .env("JVM_COMBINER_DATABUS_SOCKET", socket)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null());

            if !authorized {
                command.env("JVM_COMBINER_DATABUS_UNAUTHORIZED", "1");
            }

            let mut child = command.spawn().expect("spawn DataBus child");
            let input = BufWriter::new(child.stdin.take().unwrap());
            let stdout = child.stdout.take().unwrap();
            let (tx, rx) = mpsc::channel();

            thread::spawn(move || {
                for line in BufReader::new(stdout).lines() {
                    let Ok(line) = line else { break };
                    if line.starts_with("CHILD:") && tx.send(line).is_err() {
                        break;
                    }
                }
            });

            Self {
                child,
                input,
                output: rx,
            }
        }

        fn command(&mut self, command: &str) {
            writeln!(self.input, "{command}").unwrap();
            self.input.flush().unwrap();
        }

        fn receive(&self) -> String {
            self.output
                .recv_timeout(Duration::from_secs(10))
                .expect("timed out waiting for child response")
        }

        fn connect(&mut self) {
            self.command("CONNECT");
            assert_eq!(self.receive(), "CHILD:READY");
        }

        fn send_json(&mut self, json: &str) -> String {
            self.command(&format!("SEND {json}"));
            self.receive()
        }

        fn receive_message(&mut self) -> String {
            self.command("RECV");
            self.receive()
        }
    }

    impl Drop for ChildClient {
        fn drop(&mut self) {
            let _ = writeln!(self.input, "EXIT");
            let _ = self.input.flush();

            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            loop {
                match self.child.try_wait() {
                    Ok(Some(_)) => break,
                    Ok(None) if Instant::now() < deadline => {
                        thread::sleep(Duration::from_millis(20));
                    }
                    _ => {
                        let _ = self.child.kill();
                        let _ = self.child.wait();
                        break;
                    }
                }
            }
        }
    }

    fn add_authorization(state: &Arc<Mutex<State>>, role: &str, pid: u32) {
        let start_time = window_peer::process_start_time(pid).unwrap();
        let mut state = state.lock().unwrap();

        assert!(!state.authorizations.contains_key(role));
        assert!(!state.authorizations.values().any(|entry| entry.pid == pid));

        state.authorizations.insert(
            role.to_string(),
            Authorization {
                pid,
                start_time,
                identity: None,
                generation: next_authorization_generation()
                    .expect("test generation allocation failed"),
            },
        );
    }

    fn wait_registered(state: &Arc<Mutex<State>>, role: &str, child: &mut ChildClient) {
        let deadline = Instant::now() + Duration::from_secs(4);
        loop {
            {
                let state = state.lock().unwrap();
                if state.registrations.contains_key(role) {
                    return;
                }
            }

            match child.child.try_wait() {
                Ok(Some(status)) => {
                    panic!("child exited before registration: role={role}, status={status}");
                }
                Ok(None) => {}
                Err(error) => panic!("child status check failed: {error}"),
            }

            if let Ok(event) = child.output.try_recv() {
                panic!("child event before registration: role={role}, event={event}");
            }

            if Instant::now() >= deadline {
                let state = state.lock().unwrap();
                let registrations = state.registrations.keys().cloned().collect::<Vec<_>>();
                let authorizations = state.authorizations.keys().cloned().collect::<Vec<_>>();
                panic!(
                    "registration timeout: role={role}, registrations={registrations:?},                      authorizations={authorizations:?}"
                );
            }

            thread::sleep(Duration::from_millis(10));
        }
    }

    fn start_test_server() -> (
        PathBuf,
        Arc<Mutex<State>>,
        Arc<AtomicBool>,
        thread::JoinHandle<()>,
    ) {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();

        let path = std::env::temp_dir().join(format!(
            "jvm-databus-test-{}-{nonce}.sock",
            std::process::id()
        ));

        let listener = UnixListener::bind(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        listener.set_nonblocking(true).unwrap();

        let state = Arc::new(Mutex::new(State {
            authorizations: HashMap::new(),
            registrations: HashMap::new(),
            agent_hellos: HashMap::new(),
            player_sync_count: 0,
            player_sync_ack_count: 0,
            fabric_world_id: None,
            neoforge_world_id: None,
            entity_sync_count: 0,
            entity_sync_ack_count: 0,
            registry_compat: RegistryCompatState::default(),
        }));
        let stopping = Arc::new(AtomicBool::new(false));

        let thread_state = state.clone();
        let thread_stopping = stopping.clone();

        let accept_thread = thread::spawn(move || {
            while !thread_stopping.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let state = thread_state.clone();
                        thread::spawn(move || handle_client(stream, state));
                    }
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
        });

        (path, state, stopping, accept_thread)
    }

    fn stop_test_server(
        path: &std::path::Path,
        stopping: &AtomicBool,
        accept_thread: thread::JoinHandle<()>,
    ) {
        stopping.store(true, Ordering::Release);
        let _ = accept_thread.join();
        let _ = fs::remove_file(path);
    }

    fn response_json(line: &str) -> serde_json::Value {
        let payload = line.strip_prefix("CHILD:RESP:").unwrap_or_else(|| {
            panic!("expected CHILD:RESP, received: {line:?}");
        });
        serde_json::from_str(payload).unwrap_or_else(|error| {
            panic!("invalid child JSON response: {error}; payload={payload:?}");
        })
    }

    #[test]
    fn subprocess_client_entry() {
        if std::env::var_os("JVM_COMBINER_DATABUS_CHILD").is_none() {
            return;
        }

        let socket = std::env::var_os("JVM_COMBINER_DATABUS_SOCKET").unwrap();
        let stdin = io::stdin();
        let mut commands = BufReader::new(stdin.lock());
        let mut stream: Option<UnixStream> = None;
        let mut reader: Option<BufReader<UnixStream>> = None;
        let stdout = io::stdout();

        loop {
            let mut command = String::new();
            if commands.read_line(&mut command).unwrap_or(0) == 0 {
                let mut out = stdout.lock();
                let _ = writeln!(out, "CHILD:STDIN_EOF");
                let _ = out.flush();
                break;
            }

            let command = command.trim_end();
            if command == "EXIT" {
                break;
            }

            if command == "CONNECT" {
                let connected = UnixStream::connect(PathBuf::from(socket.clone()));
                match connected {
                    Ok(connection) => {
                        reader = Some(BufReader::new(connection.try_clone().unwrap()));
                        stream = Some(connection);
                        let mut out = stdout.lock();
                        writeln!(out, "CHILD:READY").unwrap();
                        out.flush().unwrap();
                    }
                    Err(error) => {
                        let mut out = stdout.lock();
                        writeln!(out, "CHILD:CONNECT_ERROR:{error}").unwrap();
                        out.flush().unwrap();
                        break;
                    }
                }
                continue;
            }

            if let Some(json) = command.strip_prefix("SEND ") {
                let Some(connection) = stream.as_mut() else {
                    continue;
                };
                if connection.write_all(json.as_bytes()).is_err()
                    || connection.write_all(b"\n").is_err()
                    || connection.flush().is_err()
                {
                    break;
                }
            } else if command != "RECV" {
                continue;
            }

            let Some(reader) = reader.as_mut() else {
                continue;
            };
            let mut response = String::new();
            let result = reader.read_line(&mut response);
            let reached_eof = matches!(&result, Ok(0));

            let mut out = stdout.lock();
            match result {
                Ok(0) => {
                    writeln!(out, "CHILD:EOF").unwrap();
                }
                Ok(_) => {
                    writeln!(out, "CHILD:RESP:{}", response.trim_end()).unwrap();
                }
                Err(error) => {
                    writeln!(out, "CHILD:READ_ERROR:{error}").unwrap();
                }
            }
            out.flush().unwrap();

            if reached_eof {
                break;
            }
        }
    }

    #[test]
    fn authenticated_subprocess_routing_and_revocation() {
        let (path, state, stopping, accept_thread) = start_test_server();

        let mut fabric = ChildClient::spawn(&path, true);
        let mut neoforge = ChildClient::spawn(&path, true);

        add_authorization(&state, "fabric", fabric.child.id());
        add_authorization(&state, "neoforge", neoforge.child.id());

        fabric.connect();
        neoforge.connect();

        wait_registered(&state, "fabric", &mut fabric);
        wait_registered(&state, "neoforge", &mut neoforge);

        // Fabric -> NeoForge: sender identity is assigned by the server.
        let ack = response_json(&fabric.send_json(r#"{"type":"hello","to":"neoforge"}"#));
        assert_eq!(ack["routed"], true);
        assert_eq!(ack["from"], "fabric");
        assert_eq!(ack["to"], "neoforge");

        let routed = response_json(&neoforge.receive_message());
        assert_eq!(routed["type"], "hello");
        assert_eq!(routed["from"], "fabric");

        // NeoForge -> Fabric: ordinary messages are bidirectional.
        let ack = response_json(&neoforge.send_json(r#"{"type":"hello_back","to":"fabric"}"#));
        assert_eq!(ack["routed"], true);
        let routed = response_json(&fabric.receive_message());
        assert_eq!(routed["type"], "hello_back");
        assert_eq!(routed["from"], "neoforge");

        // Clients cannot inject server-owned identity fields.
        let error = response_json(
            &fabric.send_json(r#"{"type":"hello","to":"neoforge","from":"neoforge"}"#),
        );
        assert_eq!(error["error"], "client_identity_fields_forbidden");

        // Only Fabric may publish authoritative game-state messages.
        let error = response_json(&neoforge.send_json(r#"{"type":"player_move","to":"fabric"}"#));
        assert_eq!(error["error"], "state_authority_violation");

        // Attack requests fail closed until a server-side authority exists.
        let error =
            response_json(&fabric.send_json(r#"{"type":"attack_request","to":"neoforge"}"#));
        assert_eq!(error["error"], "attack_authority_unavailable");

        // A non-authoritative client cannot submit attack requests.
        let error =
            response_json(&neoforge.send_json(r#"{"type":"attack_request","to":"fabric"}"#));
        assert_eq!(error["error"], "state_authority_violation");

        // Neither client may claim that damage was authoritatively applied.
        let error = response_json(&neoforge.send_json(r#"{"type":"attack_result","to":"fabric"}"#));
        assert_eq!(error["error"], "attack_result_authority_violation");

        let error = response_json(&fabric.send_json(r#"{"type":"attack_result","to":"neoforge"}"#));
        assert_eq!(error["error"], "attack_result_authority_violation");

        // An unauthorised process must not acquire a role by connecting.
        let mut unauthorised = ChildClient::spawn(&path, false);
        unauthorised.connect();
        unauthorised.command("RECV");
        assert_eq!(unauthorised.receive(), "CHILD:EOF");
        drop(unauthorised);

        // Cross the server's 5-second idle read timeout without losing authorization.
        thread::sleep(Duration::from_millis(6_200));

        {
            let locked = state.lock().unwrap();
            for role in ["fabric", "neoforge"] {
                assert!(
                    locked.authorizations.contains_key(role),
                    "authorization unexpectedly lost after idle timeout: {role}"
                );
                assert!(
                    locked.registrations.contains_key(role),
                    "registration unexpectedly lost after idle timeout: {role}"
                );
            }
        }

        // An idle connection must remain fully usable after the timeout.
        let ack = response_json(&neoforge.send_json(r#"{"type":"idle_survival","to":"fabric"}"#));
        assert_eq!(ack["routed"], true);
        assert_eq!(ack["from"], "neoforge");

        let routed = response_json(&fabric.receive_message());
        assert_eq!(routed["type"], "idle_survival");
        assert_eq!(routed["from"], "neoforge");

        // Revocation during the next idle read cycle must close the old connection.
        revoke_registration(&state, "fabric", fabric.child.id()).unwrap();

        fabric.command("RECV");
        assert_eq!(fabric.receive(), "CHILD:EOF");

        drop(fabric);
        drop(neoforge);

        stop_test_server(&path, &stopping, accept_thread);
    }

    #[test]
    fn real_java_agent_hello_verified_and_mismatched_loader_rejected() {
        let agent_jar = std::path::Path::new("target/combiner-agent.jar");
        if !agent_jar.is_file() {
            panic!("target/combiner-agent.jar must exist before running real_java_agent_hello test");
        }
        let (_, expected_sha) = crate::fusion_resilience::compute_file_sha256(agent_jar).unwrap();
        let (path, state, stopping, accept_thread) = start_test_server();

        // 1. Forged loader claim over authorized socket must be rejected fail-closed.
        let mut forged = ChildClient::spawn(&path, true);
        add_authorization(&state, "neoforge", forged.child.id());
        forged.connect();
        wait_registered(&state, "neoforge", &mut forged);
        let err = response_json(&forged.send_json(
            r#"{"type":"agent_hello","broadcast":true,"loader":"fabric","session_id":"sess-real","authority_epoch":7}"#,
        ));
        assert_eq!(err["error"], "agent_loader_mismatch");
        assert!(state.lock().unwrap().agent_hellos.get("neoforge").is_none());
        revoke_registration(&state, "neoforge", forged.child.id()).unwrap();
        drop(forged);

        // 2. Real JVM executing CombinerBusAgent sends real HELLO with JAR SHA-256 and Generation.
        let java_arg = format!(
            "loader=neoforge,bus={},session=sess-real,mode=fusion,epoch=7,generation=gen-real-1,manifest_sha256=msha-1",
            path.display()
        );
        let mut child = std::process::Command::new("java")
            .arg(format!("-javaagent:{}={}", agent_jar.display(), java_arg))
            .arg("-cp")
            .arg(agent_jar)
            .arg("com.jvmcombiner.agent.CombinerBusAgent")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn java with CombinerBusAgent");

        // wait briefly while loop prints main if needed; authorize PID immediately just like Fusion does.
        let pid = child.id();
        add_authorization(&state, "neoforge", pid);

        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let mut verified = None;
        while std::time::Instant::now() < deadline {
            if let Some(h) = state.lock().unwrap().agent_hellos.get("neoforge").cloned() {
                verified = Some(h);
                break;
            }
            thread::sleep(Duration::from_millis(25));
        }

        let hello = verified.expect("expected real Java Agent HELLO in DataBus state");
        assert_eq!(hello.role, "neoforge");
        assert_eq!(hello.pid, pid);
        assert_eq!(hello.loader, "neoforge");
        assert_eq!(hello.session_id, "sess-real");
        assert_eq!(hello.authority_epoch, 7);
        assert_eq!(hello.agent_version, "1.2.0");
        assert_eq!(hello.build_id, "jvm-combiner-agent-v2");
        assert_eq!(hello.protocol_version, 2);
        assert_eq!(hello.agent_sha256, expected_sha);
        assert_eq!(hello.generation_id.as_deref(), Some("gen-real-1"));
        assert_eq!(hello.manifest_sha256.as_deref(), Some("msha-1"));

        let _ = child.kill();
        let _ = child.wait();
        let _ = revoke_registration(&state, "neoforge", pid);
        stop_test_server(&path, &stopping, accept_thread);
    }
}

#[cfg(test)]
mod registry_compat_interact_tests {
    use super::RegistryCompatState;

    #[test]
    fn allows_vanilla_block_and_item_when_authority_online() {
        let compat = RegistryCompatState::default();
        assert_eq!(
            compat.evaluate_interact_intent(
                "right_click_block",
                "minecraft:oak_door",
                "minecraft:stick",
                true
            ),
            Ok(())
        );
    }

    #[test]
    fn rejects_when_authority_offline() {
        let compat = RegistryCompatState::default();
        assert_eq!(
            compat.evaluate_interact_intent(
                "right_click_block",
                "minecraft:oak_door",
                "",
                false
            ),
            Err("authority_offline")
        );
    }

    #[test]
    fn rejects_unknown_mod_block_and_item_fail_closed() {
        let mut compat = RegistryCompatState::default();
        compat.record(
            "fabric",
            vec!["create".to_string()],
            vec!["create:wrench".to_string()],
            vec!["create:cogwheel".to_string()],
        );
        assert_eq!(
            compat.evaluate_interact_intent(
                "right_click_block",
                "unknownmod:mystery_block",
                "minecraft:air",
                true
            ),
            Err("unknown_mod_id_on_authority")
        );
        assert_eq!(
            compat.evaluate_interact_intent(
                "use_item",
                "minecraft:stone",
                "unknownmod:magic_wand",
                true
            ),
            Err("unknown_mod_item_on_authority")
        );
    }

    #[test]
    fn allows_known_mod_block_and_item_after_registry_sync() {
        let mut compat = RegistryCompatState::default();
        compat.record(
            "fabric",
            vec!["create".to_string()],
            vec!["create:wrench".to_string()],
            vec!["create:cogwheel".to_string()],
        );
        assert_eq!(
            compat.evaluate_interact_intent(
                "right_click_block",
                "create:cogwheel",
                "create:wrench",
                true
            ),
            Ok(())
        );
    }

    #[test]
    fn rejects_empty_target_and_item() {
        let compat = RegistryCompatState::default();
        assert_eq!(
            compat.evaluate_interact_intent("use_item", "", "", true),
            Err("missing_interaction_target")
        );
    }

    #[test]
    fn item_and_block_fallback_mapping_degrades_unknown_mod_ids() {
        let mut compat = RegistryCompatState::default();
        compat.record(
            "neoforge",
            vec!["create".to_string()],
            vec!["create:wrench".to_string()],
            vec!["create:cogwheel".to_string()],
        );
        assert_eq!(
            compat.map_item_for_neoforge("create:wrench"),
            ("create:wrench".to_string(), false)
        );
        assert_eq!(
            compat.map_item_for_neoforge("fabricmod:custom_sword"),
            ("minecraft:barrier".to_string(), true)
        );
        assert_eq!(
            compat.map_block_for_neoforge("create:cogwheel"),
            ("create:cogwheel".to_string(), false)
        );
        assert_eq!(
            compat.map_block_for_neoforge("fabricmod:custom_ore"),
            ("minecraft:stone".to_string(), true)
        );
    }

    #[test]
    fn pending_interact_times_out_with_fail_closed_ack() {
        use super::{build_fail_closed_interact_ack, PendingInteractIntent};
        use std::time::{Duration, Instant};

        let mut compat = RegistryCompatState::default();
        let start = Instant::now();
        compat.track_pending_interact(PendingInteractIntent {
            request_id: "req-timeout-1".to_string(),
            action: "right_click_block".to_string(),
            target_id: "minecraft:oak_door".to_string(),
            item_id: "".to_string(),
            session_id: Some("sess-1".to_string()),
            authority_epoch: Some(3),
            created_at: start,
        });

        assert!(compat
            .drain_expired_interacts(start + Duration::from_secs(1), Duration::from_secs(3))
            .is_empty());

        let expired =
            compat.drain_expired_interacts(start + Duration::from_secs(3), Duration::from_secs(3));
        assert_eq!(expired.len(), 1);
        let ack_str = build_fail_closed_interact_ack(
            &expired[0].request_id,
            &expired[0].action,
            &expired[0].target_id,
            &expired[0].item_id,
            expired[0].session_id.as_deref(),
            expired[0].authority_epoch,
            "interact_ack_timeout",
        );
        let parsed: serde_json::Value = serde_json::from_str(&ack_str).unwrap();
        assert_eq!(parsed["type"], "interact_ack");
        assert_eq!(parsed["request_id"], "req-timeout-1");
        assert_eq!(parsed["accepted"], false);
        assert_eq!(parsed["reason"], "interact_ack_timeout");
        assert_eq!(parsed["session_id"], "sess-1");
        assert_eq!(parsed["authority_epoch"], 3);
    }

    #[test]
    fn pending_interact_resolved_before_timeout_does_not_expire() {
        use super::PendingInteractIntent;
        use std::time::{Duration, Instant};

        let mut compat = RegistryCompatState::default();
        let start = Instant::now();
        compat.track_pending_interact(PendingInteractIntent {
            request_id: "req-ok-1".to_string(),
            action: "use_item".to_string(),
            target_id: "".to_string(),
            item_id: "minecraft:ender_pearl".to_string(),
            session_id: None,
            authority_epoch: None,
            created_at: start,
        });
        assert!(compat.resolve_pending_interact("req-ok-1"));
        assert!(!compat.resolve_pending_interact("req-ok-1"));
        assert!(compat
            .drain_expired_interacts(start + Duration::from_secs(10), Duration::from_secs(3))
            .is_empty());
    }

    #[test]
    fn pending_interact_drains_on_fabric_disconnect() {
        use super::PendingInteractIntent;
        use std::time::Instant;

        let mut compat = RegistryCompatState::default();
        compat.track_pending_interact(PendingInteractIntent {
            request_id: "req-disc-1".to_string(),
            action: "right_click_block".to_string(),
            target_id: "minecraft:oak_door".to_string(),
            item_id: "".to_string(),
            session_id: Some("sess-2".to_string()),
            authority_epoch: Some(5),
            created_at: Instant::now(),
        });
        let drained = compat.drain_all_pending_interacts();
        assert_eq!(drained.len(), 1);
        assert_eq!(drained[0].request_id, "req-disc-1");
        assert!(compat.drain_all_pending_interacts().is_empty());
    }
}

#[cfg(test)]
mod mechanical_mirror_bus_tests {
    use super::*;
    use crate::mechanical_gui_mirror::{MechanicalMirrorSource, MechanicalRenderStatus, MirrorRejectReason};

    #[test]
    fn mechanical_probe_false_sets_degraded_mock_and_reset_clears_it() {
        let mut compat = RegistryCompatState::default();
        compat.create_runtime_present = Some(false);
        compat.mechanical_mirror.apply_probe(false, 2);

        let rs = compat.mechanical_mirror.to_render_state();
        assert_eq!(rs.status, MechanicalRenderStatus::Degraded);
        assert_eq!(rs.source, MechanicalMirrorSource::Mock);
        assert_eq!(compat.mechanical_mirror.to_hud_summary(), "Create: OFF (Mock)");

        compat.reset_fabric_mechanical_state();
        assert_eq!(compat.create_runtime_present, None);
        assert_eq!(compat.latest_mech_summary, None);
        assert_eq!(
            compat.mechanical_mirror.to_render_state().status,
            MechanicalRenderStatus::Offline
        );
    }

    #[test]
    fn mechanical_state_validates_epoch_seq_and_normalizes_payload() {
        let mut compat = RegistryCompatState::default();
        let msg = serde_json::json!({
            "type": "mechanical_state",
            "authority_epoch": 4,
            "seq": 7,
            "structure_id": "create@2,64,8",
            "rpm": 32.0,
            "stress_su": 100.0,
            "capacity_su": 256.0,
            "overstressed": false
        });
        let snap = MechanicalGuiSnapshot::from_databus_mechanical_state(&msg).unwrap();
        assert!(compat.mechanical_mirror.apply_snapshot(snap.clone()).is_ok());

        let normalized = snap.to_databus_payload();
        assert_eq!(normalized["block_id"], "create:kinetic_unknown");
        assert_eq!(normalized["read_only_to_fabric_world"], true);
        assert_eq!(normalized["create_runtime_present"], true);

        // Duplicate seq rejected
        assert_eq!(
            compat.mechanical_mirror.apply_snapshot(snap.clone()),
            Err(MirrorRejectReason::DuplicateSeq { seq: 7 })
        );

        // Stale epoch rejected
        let mut stale = snap;
        stale.authority_epoch = 3;
        stale.seq = 99;
        assert_eq!(
            compat.mechanical_mirror.apply_snapshot(stale),
            Err(MirrorRejectReason::StaleEpoch {
                incoming: 3,
                current: 4
            })
        );
    }

    #[test]
    fn mechanical_control_mutation_is_always_rejected() {
        let compat = RegistryCompatState::default();
        assert_eq!(
            compat
                .mechanical_mirror
                .attempt_control_mutation("set_target_rpm"),
            Err(MirrorRejectReason::MutationRejected)
        );
    }
}

#[cfg(test)]
mod combat_drop_bus_tests {
    use super::*;
    use crate::combat_drop_sync::SyncRejectReason;

    #[test]
    fn drop_sync_integrates_with_registry_compat_and_resets_on_leave() {
        let mut compat = RegistryCompatState::default();
        compat.record(
            "neoforge",
            vec![],
            vec![],
            vec![],
        );
        let drop = DropEntity {
            drop_id: "drop-1".to_string(),
            item_id: "fabricmod:ruby".to_string(),
            count: 2,
            pos: Vec3 { x: 0.0, y: 64.0, z: 0.0 },
            vel: Vec3 { x: 0.0, y: 0.0, z: 0.0 },
            authority_epoch: 1,
            seq: 1,
            claimed_by: None,
        };
        assert!(compat.drop_sync.upsert_drop(drop).is_ok());
        assert_eq!(
            compat.map_item_for_neoforge("fabricmod:ruby"),
            ("minecraft:barrier".to_string(), true)
        );

        // Cross-epoch pickup rejected
        assert_eq!(
            compat.drop_sync.claim_pickup("drop-1", "neoforge", 2),
            Err(SyncRejectReason::EpochMismatch {
                incoming: 2,
                current: 1
            })
        );

        // Valid pickup succeeds once (pending authority confirmation)
        assert!(compat.drop_sync.claim_pickup("drop-1", "neoforge", 1).is_ok());
        assert_eq!(
            compat.drop_sync.claim_pickup("drop-1", "fabric", 1),
            Err(SyncRejectReason::DropAlreadyClaimed {
                claimed_by: "neoforge".to_string()
            })
        );
        // After Fabric confirms pickup, drop is tombstoned
        compat.drop_sync.confirm_pickup_tombstone("drop-1");
        assert_eq!(
            compat.drop_sync.claim_pickup("drop-1", "fabric", 1),
            Err(SyncRejectReason::DropNotFound)
        );

        compat.reset_fabric_mechanical_state();
        assert_eq!(compat.drop_sync.authority_epoch, 0);
        assert!(compat.drop_sync.drops.is_empty());
        assert!(compat.combat_sync.entities.is_empty());
    }

    #[test]
    fn choose_vanilla_collision_proxy_maps_create_categories_deterministically() {
        assert_eq!(
            choose_vanilla_collision_proxy("create:water_wheel"),
            "minecraft:stripped_spruce_wood"
        );
        assert_eq!(
            choose_vanilla_collision_proxy("create:fluid_tank"),
            "minecraft:copper_block"
        );
        assert_eq!(
            choose_vanilla_collision_proxy("create:creative_motor"),
            "minecraft:gold_block"
        );
        assert_eq!(
            choose_vanilla_collision_proxy("create:mechanical_press"),
            "minecraft:iron_block"
        );
        assert_eq!(
            choose_vanilla_collision_proxy("create:gearbox"),
            "minecraft:polished_andesite"
        );
    }
}
