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
use std::time::Duration;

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
    create_runtime_present: Option<bool>,
    latest_mech_summary: Option<String>,
}

impl RegistryCompatState {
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
        let to = message
            .get("to")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let broadcast = message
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
                | "interact_ack"
        );

        if authoritative && role != "fabric" {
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
                if st.entity_sync_count == 1 || st.entity_sync_count % 40 == 0 {
                    eprintln!("[DataBus][EntitySync] fabric->bus kind={kind} count={}", st.entity_sync_count);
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
        } else if kind == "interact_intent" && role == "neoforge" {
            let req_id = message.get("request_id").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let target_id = message.get("target_id").and_then(|v| v.as_str()).unwrap_or("").to_string();
            if req_id.is_empty() {
                send_error(&tx, "missing_request_id");
                continue;
            }
            let allowed = if let Ok(mut st) = state.lock() {
                st.registry_compat.interact_intent_count = st.registry_compat.interact_intent_count.saturating_add(1);
                st.registry_compat.fabric_has_target(&target_id)
            } else {
                false
            };
            if !allowed {
                let reject = serde_json::json!({
                    "type": "interact_ack",
                    "request_id": req_id,
                    "target_id": target_id,
                    "accepted": false,
                    "reason": "unknown_mod_id_on_authority"
                })
                .to_string();
                let _ = tx.try_send(WriterCommand::Message(reject));
                continue;
            }
        } else if kind == "interact_ack" && role == "fabric" {
            if let Ok(mut st) = state.lock() {
                st.registry_compat.interact_ack_count = st.registry_compat.interact_ack_count.saturating_add(1);
            }
        } else if kind == "mechanical_probe" && role == "fabric" {
            let present = message
                .get("create_runtime_present")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if let Ok(mut st) = state.lock() {
                st.registry_compat.create_runtime_present = Some(present);
            }
            eprintln!(
                "[DataBus][MechanicalProbe] role=fabric create_runtime_present={}",
                present
            );
        } else if kind == "mechanical_state" && role == "fabric" {
            let sid = message.get("structure_id").and_then(|v| v.as_str()).unwrap_or("unknown");
            let rpm = message.get("rpm").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let stress = message.get("stress_su").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let cap = message.get("capacity_su").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let over = message.get("overstressed").and_then(|v| v.as_bool()).unwrap_or(false);
            if let Ok(mut st) = state.lock() {
                st.registry_compat.create_runtime_present = Some(true);
                st.registry_compat.latest_mech_summary = Some(format!(
                    "{} {:.0}RPM {:.0}/{:.0}SU{}",
                    sid,
                    rpm,
                    stress,
                    cap,
                    if over { " OVER" } else { "" }
                ));
            }
            eprintln!(
                "[DataBus][MechanicalState] id={} rpm={:.2} stress={:.2} capacity={:.2} overstressed={}",
                sid, rpm, stress, cap, over
            );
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
            let state = match state.lock() {
                Ok(state) => state,
                Err(_) => break,
            };

            let authorized = state.authorizations.get(&role).is_some_and(|auth| {
                auth.pid == identity.pid
                    && auth.generation == generation
                    && auth.identity.as_ref() == Some(&identity)
            });

            if !authorized {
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
    let create_part = match (&rc.latest_mech_summary, rc.create_runtime_present) {
        (Some(summary), _) => format!("Create: {summary}"),
        (None, Some(true)) => "Create: ON (idle)".to_string(),
        (None, Some(false)) => "Create: OFF".to_string(),
        (None, None) => "Create: ...".to_string(),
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
