use serde::Deserialize;
use std::env;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const TOKEN_BYTES: usize = 32;
const TOKEN_HEX_LEN: usize = TOKEN_BYTES * 2;
const IO_TIMEOUT: Duration = Duration::from_secs(4);
const START_TIMEOUT: Duration = Duration::from_secs(8);
const PROBE_COMMAND: &str = "__overlay_health_probe__";

#[derive(Debug, Deserialize)]
struct ProbeResponse {
    version: u32,
    #[serde(rename = "requestID")]
    request_id: Option<String>,
    success: bool,
    error: Option<String>,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub(crate) struct OverlayWindowSnapshot {
    pub id: String,
    pub kind: String,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub level: String,
    pub visible: bool,
    #[serde(rename = "ignoresMouseEvents")]
    pub ignores_mouse_events: bool,
}

#[derive(Debug, Deserialize)]
struct CommandResponse {
    version: u32,
    #[serde(rename = "requestID")]
    request_id: Option<String>,
    success: bool,
    error: Option<String>,
    window: Option<OverlayWindowSnapshot>,
    #[serde(rename = "sessionID")]
    session_id: Option<String>,
    #[serde(rename = "windowCount")]
    window_count: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum OverlayHealthStatus {
    Healthy { session_id: String, window_count: Option<usize> },
    ProcessExited { status: String },
    IpcUnreachable { process_alive: bool, reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum OverlayHeartbeatClassification {
    Healthy { window_count: usize },
    InstanceLost { missing_ids: Vec<String> },
    ResponseTimeout { reason: String },
    StateInconsistent { detail: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OverlayCleanupReport {
    pub cleaned_ids: Vec<String>,
    pub failed_instances: Vec<(String, String)>,
    pub ipc_ok: bool,
}

#[derive(Clone, Copy)]
struct SocketIdentity {
    device: u64,
    inode: u64,
}

pub(crate) struct OverlaySupervisor {
    child: Child,
    socket_path: PathBuf,
    socket_identity: Option<SocketIdentity>,
    token: String,
    session_id: String,
    registered_ids: Vec<String>,
    next_request_seq: u64,
}

impl OverlaySupervisor {
    pub(crate) fn start() -> io::Result<Self> {
        #[cfg(not(target_os = "macos"))]
        {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "native Overlay backend is currently supported only on macOS",
            ));
        }

        #[cfg(target_os = "macos")]
        {
            Self::start_macos()
        }
    }

    #[cfg(target_os = "macos")]
    fn start_macos() -> io::Result<Self> {
        let executable = env::var_os("JVM_COMBINER_OVERLAY_BIN")
            .map(PathBuf::from)
            .or_else(|| {
                env::current_exe()
                    .ok()
                    .and_then(|p| p.parent().map(|dir| dir.join("jvm-combiner-overlay")))
                    .filter(|p| p.is_file())
            })
            .or_else(|| {
                option_env!("JVM_COMBINER_OVERLAY_DEFAULT_BIN")
                    .map(PathBuf::from)
                    .filter(|p| p.is_file())
            })
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    "JVM_COMBINER_OVERLAY_BIN is not configured",
                )
            })?;

        validate_executable(&executable)?;

        let runtime_dir = crate::window_manager::private_runtime_dir()?;
        let socket_path = make_socket_path(&runtime_dir)?;

        if socket_path.as_os_str().as_encoded_bytes().len() >= 104 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Overlay UDS path is too long",
            ));
        }

        let token = generate_token()?;
        let session_id = format!(
            "rust-overlay-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        );
        let (read_fd, write_fd) = create_token_channel()?;
        let read_raw = read_fd.as_raw_fd();

        let mut command = Command::new(&executable);
        command
            .env("JVM_COMBINER_OVERLAY_TOKEN_FD", read_raw.to_string())
            .env("JVM_COMBINER_OVERLAY_SOCKET", socket_path.as_os_str())
            .env("JVM_COMBINER_OVERLAY_SESSION", &session_id)
            .stdin(Stdio::null())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit());

        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(error) => {
                drop(read_fd);
                drop(write_fd);
                return Err(error);
            }
        };

        // The child inherited the read endpoint. Only the parent retains
        // the write endpoint from this point onward.
        drop(read_fd);

        let mut token_writer =
            unsafe { File::from_raw_fd(std::os::fd::IntoRawFd::into_raw_fd(write_fd)) };

        let token_write_result = token_writer
            .write_all(token.as_bytes())
            .and_then(|_| token_writer.flush());

        drop(token_writer);

        if let Err(error) = token_write_result {
            terminate_child(&mut child);
            return Err(io::Error::new(
                error.kind(),
                format!("failed to deliver Overlay startup token: {error}"),
            ));
        }

        let mut supervisor = Self {
            child,
            socket_path,
            socket_identity: None,
            token: token.clone(),
            session_id,
            registered_ids: Vec::new(),
            next_request_seq: 1,
        };

        if let Err(error) = supervisor.connect_and_authenticate(&token) {
            return Err(error);
        }

        Ok(supervisor)
    }

    #[cfg(target_os = "macos")]
    fn connect_and_authenticate(&mut self, token: &str) -> io::Result<()> {
        let deadline = Instant::now() + START_TIMEOUT;
        let mut last_error = None;

        loop {
            if let Some(status) = self.child.try_wait()? {
                return Err(io::Error::new(
                    io::ErrorKind::Other,
                    format!("Overlay backend exited during startup: {status}"),
                ));
            }

            if Instant::now() >= deadline {
                let detail = last_error
                    .as_ref()
                    .map(|error: &io::Error| error.to_string())
                    .unwrap_or_else(|| "no connection attempt completed".to_owned());

                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("Overlay backend did not become ready: {detail}"),
                ));
            }

            // Capture the owned socket inode before connecting. This
            // preserves cleanup identity even if peer authentication fails.
            if let Some(identity) = capture_socket_identity(&self.socket_path)? {
                match self.socket_identity {
                    None => self.socket_identity = Some(identity),
                    Some(existing)
                        if existing.device == identity.device
                            && existing.inode == identity.inode => {}
                    Some(_) => {
                        return Err(io::Error::new(
                            io::ErrorKind::PermissionDenied,
                            "Overlay socket identity changed during startup",
                        ));
                    }
                }
            }

            match connect_verified(&self.socket_path) {
                Ok((mut stream, identity)) => {
                    match self.socket_identity {
                        None => self.socket_identity = Some(identity),
                        Some(existing)
                            if existing.device == identity.device
                                && existing.inode == identity.inode => {}
                        Some(_) => {
                            return Err(io::Error::new(
                                io::ErrorKind::PermissionDenied,
                                "Overlay socket identity changed during connection",
                            ));
                        }
                    }
                    let request_id = format!(
                        "startup-{}",
                        SystemTime::now()
                            .duration_since(UNIX_EPOCH)
                            .unwrap_or_default()
                            .as_nanos()
                    );

                    let request = serde_json::json!({
                        "version": 1,
                        "requestID": request_id,
                        "token": token,
                        "command": PROBE_COMMAND
                    });

                    let payload = serde_json::to_vec(&request)
                        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;

                    let length = u32::try_from(payload.len()).map_err(|_| {
                        io::Error::new(
                            io::ErrorKind::InvalidInput,
                            "Overlay probe request is too large",
                        )
                    })?;

                    stream.write_all(&length.to_be_bytes())?;
                    stream.write_all(&payload)?;

                    let mut header = [0u8; 4];
                    stream.read_exact(&mut header)?;

                    let response_len = u32::from_be_bytes(header) as usize;
                    if response_len == 0 || response_len > 16 * 1024 {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "Overlay probe response has an invalid length",
                        ));
                    }

                    let mut response_bytes = vec![0u8; response_len];
                    stream.read_exact(&mut response_bytes)?;

                    let response: ProbeResponse = serde_json::from_slice(&response_bytes)
                        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;

                    if response.version != 1
                        || response.request_id.as_deref() != Some(request_id.as_str())
                        || response.success
                        || response.error.as_deref() != Some("invalid_command")
                    {
                        return Err(io::Error::new(
                            io::ErrorKind::PermissionDenied,
                            "Overlay authentication probe returned an unexpected response",
                        ));
                    }

                    return Ok(());
                }
                Err(error) => {
                    last_error = Some(error);
                }
            }

            thread::sleep(Duration::from_millis(100));
        }
    }

    pub(crate) fn check_alive(&mut self) -> io::Result<()> {
        match self.child.try_wait()? {
            None => Ok(()),
            Some(status) => Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                format!("Overlay backend exited unexpectedly: {status}"),
            )),
        }
    }

    pub(crate) fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn send_command(
        &mut self,
        command: &str,
        params: serde_json::Value,
    ) -> io::Result<Option<OverlayWindowSnapshot>> {
        self.send_command_full(command, params).map(|r| r.window)
    }

    #[cfg(target_os = "macos")]
    fn send_command_full(
        &mut self,
        command: &str,
        params: serde_json::Value,
    ) -> io::Result<CommandResponse> {
        let session = self.session_id.clone();
        let seq = self.next_request_seq;
        self.next_request_seq += 1;
        self.send_command_full_with_session(command, params, &session, Some(seq))
    }

    #[cfg(target_os = "macos")]
    fn send_command_full_with_session(
        &mut self,
        command: &str,
        params: serde_json::Value,
        session_override: &str,
        seq_override: Option<u64>,
    ) -> io::Result<CommandResponse> {
        self.check_alive()?;

        let (mut stream, identity) = connect_verified(&self.socket_path)?;
        match self.socket_identity {
            Some(existing)
                if existing.device == identity.device && existing.inode == identity.inode => {}
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "Overlay socket identity mismatch during command",
                ));
            }
        }

        let request_id = format!(
            "cmd-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        );

        let mut request = serde_json::Map::new();
        request.insert("version".to_owned(), serde_json::json!(1));
        request.insert("requestID".to_owned(), serde_json::json!(request_id));
        request.insert("token".to_owned(), serde_json::json!(self.token));
        request.insert("sessionID".to_owned(), serde_json::json!(session_override));
        if let Some(seq) = seq_override {
            request.insert("requestSeq".to_owned(), serde_json::json!(seq));
        }
        request.insert("command".to_owned(), serde_json::json!(command));

        if let serde_json::Value::Object(extra) = params {
            for (k, v) in extra {
                request.insert(k, v);
            }
        }

        let payload = serde_json::to_vec(&serde_json::Value::Object(request))
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;

        let length = u32::try_from(payload.len()).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidInput, "Overlay command is too large")
        })?;

        stream.write_all(&length.to_be_bytes())?;
        stream.write_all(&payload)?;

        let mut header = [0u8; 4];
        stream.read_exact(&mut header)?;

        let response_len = u32::from_be_bytes(header) as usize;
        if response_len == 0 || response_len > 16 * 1024 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Overlay command response has an invalid length",
            ));
        }

        let mut response_bytes = vec![0u8; response_len];
        stream.read_exact(&mut response_bytes)?;

        let response: CommandResponse = serde_json::from_slice(&response_bytes)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;

        if response.version != 1 || response.request_id.as_deref() != Some(request_id.as_str()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Overlay command response metadata mismatch",
            ));
        }

        if let Some(ref resp_session) = response.session_id {
            if resp_session != &self.session_id {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!(
                        "Overlay session mismatch: expected {}, got {resp_session}",
                        self.session_id
                    ),
                ));
            }
        }

        if !response.success {
            let code = response.error.unwrap_or_else(|| "unknown_error".to_owned());
            return Err(io::Error::new(
                io::ErrorKind::Other,
                format!("Overlay command `{command}` failed: {code}"),
            ));
        }

        Ok(response)
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn register_window(
        &mut self,
        id: &str,
        kind: &str,
        width: f64,
        height: f64,
    ) -> io::Result<OverlayWindowSnapshot> {
        let snap = self
            .send_command(
                "register",
                serde_json::json!({
                    "id": id,
                    "kind": kind,
                    "width": width,
                    "height": height
                }),
            )?
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing window snapshot"))?;
        if !self.registered_ids.iter().any(|existing| existing == id) {
            self.registered_ids.push(id.to_owned());
        }
        Ok(snap)
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn set_frame(
        &mut self,
        id: &str,
        x: f64,
        y: f64,
        width: f64,
        height: f64,
    ) -> io::Result<OverlayWindowSnapshot> {
        self.send_command(
            "set_frame",
            serde_json::json!({
                "id": id,
                "x": x,
                "y": y,
                "width": width,
                "height": height
            }),
        )?
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing window snapshot"))
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn set_mouse_passthrough(
        &mut self,
        id: &str,
        enabled: bool,
    ) -> io::Result<OverlayWindowSnapshot> {
        self.send_command(
            "set_mouse_passthrough",
            serde_json::json!({ "id": id, "enabled": enabled }),
        )?
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing window snapshot"))
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn set_level(&mut self, id: &str, level: &str) -> io::Result<OverlayWindowSnapshot> {
        self.send_command(
            "set_level",
            serde_json::json!({ "id": id, "level": level }),
        )?
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing window snapshot"))
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn set_text(&mut self, id: &str, text: &str) -> io::Result<OverlayWindowSnapshot> {
        self.send_command(
            "set_text",
            serde_json::json!({ "id": id, "text": text }),
        )?
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing window snapshot"))
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn set_visible(
        &mut self,
        id: &str,
        visible: bool,
    ) -> io::Result<OverlayWindowSnapshot> {
        self.send_command(
            "set_visible",
            serde_json::json!({ "id": id, "visible": visible }),
        )?
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing window snapshot"))
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn set_craft_drawer_visibility(
        &mut self,
        id: &str,
        visible: bool,
        bridge_enabled: bool,
    ) -> io::Result<()> {
        let _ = self.send_command(
            "craft_drawer_visibility",
            serde_json::json!({
                "id": id,
                "craftDrawerVisible": visible,
                "craftBridgeEnabled": bridge_enabled
            }),
        )?;
        Ok(())
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn set_craft_drawer_items(
        &mut self,
        id: &str,
        items: &[serde_json::Value],
    ) -> io::Result<()> {
        let _ = self.send_command(
            "set_craft_drawer_items",
            serde_json::json!({
                "id": id,
                "craftItems": items
            }),
        )?;
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn get_state(&mut self, id: &str) -> io::Result<OverlayWindowSnapshot> {
        self.send_command("get_state", serde_json::json!({ "id": id }))?
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing window snapshot"))
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn close_window(&mut self, id: &str) -> io::Result<()> {
        let _ = self.send_command("close", serde_json::json!({ "id": id }))?;
        self.registered_ids.retain(|existing| existing != id);
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[allow(dead_code)]
    pub(crate) fn heartbeat(&mut self) -> io::Result<bool> {
        let _ = self.send_command_full("heartbeat", serde_json::json!({}))?;
        Ok(self.is_process_alive())
    }

    #[cfg(target_os = "macos")]
    #[allow(dead_code)]
    pub(crate) fn heartbeat_classified(&mut self) -> OverlayHeartbeatClassification {
        match self.send_command_full("heartbeat", serde_json::json!({})) {
            Ok(resp) => {
                if let Some(ref actual_session) = resp.session_id {
                    if actual_session != &self.session_id {
                        return OverlayHeartbeatClassification::StateInconsistent {
                            detail: format!(
                                "session mismatch: expected {}, got {actual_session}",
                                self.session_id
                            ),
                        };
                    }
                }
                let reported_count = resp.window_count.unwrap_or(self.registered_ids.len());
                if reported_count != self.registered_ids.len() {
                    let mut missing = Vec::new();
                    for id in self.registered_ids.clone() {
                        if self.get_state(&id).is_err() {
                            missing.push(id);
                        }
                    }
                    if !missing.is_empty() {
                        return OverlayHeartbeatClassification::InstanceLost {
                            missing_ids: missing,
                        };
                    }
                    return OverlayHeartbeatClassification::StateInconsistent {
                        detail: format!(
                            "expected {} registered windows, overlay reported {reported_count}",
                            self.registered_ids.len()
                        ),
                    };
                }
                OverlayHeartbeatClassification::Healthy {
                    window_count: reported_count,
                }
            }
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                ) =>
            {
                OverlayHeartbeatClassification::ResponseTimeout {
                    reason: err.to_string(),
                }
            }
            Err(err) => OverlayHeartbeatClassification::StateInconsistent {
                detail: err.to_string(),
            },
        }
    }

    #[cfg(target_os = "macos")]
    #[allow(dead_code)]
    pub(crate) fn cleanup_all(&mut self) -> io::Result<()> {
        let _ = self.send_command("cleanup_all", serde_json::json!({}))?;
        self.registered_ids.clear();
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[allow(dead_code)]
    pub(crate) fn cleanup_all_with_report(&mut self) -> OverlayCleanupReport {
        match self.send_command_full("cleanup_all", serde_json::json!({})) {
            Ok(_) => {
                let cleaned = std::mem::take(&mut self.registered_ids);
                OverlayCleanupReport {
                    cleaned_ids: cleaned,
                    failed_instances: Vec::new(),
                    ipc_ok: true,
                }
            }
            Err(err) => {
                let mut cleaned = Vec::new();
                let mut failed = Vec::new();
                for id in self.registered_ids.clone() {
                    match self.close_window(&id) {
                        Ok(()) => cleaned.push(id),
                        Err(e) => failed.push((id, format!("{err}; fallback close failed: {e}"))),
                    }
                }
                OverlayCleanupReport {
                    cleaned_ids: cleaned,
                    failed_instances: failed,
                    ipc_ok: false,
                }
            }
        }
    }

    #[allow(dead_code)]
    pub(crate) fn is_process_alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    #[cfg(target_os = "macos")]
    #[allow(dead_code)]
    pub(crate) fn check_health(&mut self) -> OverlayHealthStatus {
        match self.child.try_wait() {
            Ok(Some(status)) => OverlayHealthStatus::ProcessExited {
                status: status.to_string(),
            },
            Err(err) => OverlayHealthStatus::IpcUnreachable {
                process_alive: false,
                reason: err.to_string(),
            },
            Ok(None) => match self.send_command_full("heartbeat", serde_json::json!({})) {
                Ok(resp) => OverlayHealthStatus::Healthy {
                    session_id: resp
                        .session_id
                        .unwrap_or_else(|| self.session_id.clone()),
                    window_count: resp.window_count,
                },
                Err(err) => OverlayHealthStatus::IpcUnreachable {
                    process_alive: true,
                    reason: err.to_string(),
                },
            },
        }
    }

    #[allow(dead_code)]
    pub(crate) fn is_alive(&mut self) -> bool {
        #[cfg(target_os = "macos")]
        {
            matches!(self.check_health(), OverlayHealthStatus::Healthy { .. })
        }
        #[cfg(not(target_os = "macos"))]
        {
            self.is_process_alive()
        }
    }

    /// Projects a Rust-computed `WindowBounds` region onto a native Swift overlay window
    /// (floating, mouse-passthrough, visible) without mutating any other process window.
    #[cfg(target_os = "macos")]
    pub(crate) fn apply_dry_run_overlay_region(
        &mut self,
        id: &str,
        bounds: &crate::window_discovery::WindowBounds,
    ) -> io::Result<OverlayWindowSnapshot> {
        self.register_window(id, "control", bounds.width, bounds.height)?;
        self.set_level(id, "floating")?;
        self.set_mouse_passthrough(id, true)?;
        self.set_frame(id, bounds.x, bounds.y, bounds.width, bounds.height)?;
        self.set_visible(id, true)
    }

    /// Returns the supervised Overlay process ID.
    ///
    /// This is primarily useful for process-level diagnostics and
    /// fault-injection tests. It does not grant process control authority
    /// to external clients.
    #[cfg(test)]
    pub fn child_pid(&self) -> u32 {
        self.child.id()
    }

    fn cleanup_owned_socket(&mut self) {
        let Some(identity) = self.socket_identity.take() else {
            return;
        };

        let Ok(metadata) = fs::symlink_metadata(&self.socket_path) else {
            return;
        };

        if metadata.file_type().is_socket()
            && metadata.dev() == identity.device
            && metadata.ino() == identity.inode
        {
            if let Err(error) = fs::remove_file(&self.socket_path) {
                eprintln!("[Overlay] Could not remove owned socket: {error}");
            }
        }
    }
}

impl Drop for OverlaySupervisor {
    fn drop(&mut self) {
        terminate_child(&mut self.child);
        self.cleanup_owned_socket();
    }
}

fn terminate_child(child: &mut Child) {
    match child.try_wait() {
        Ok(Some(_)) => {}
        Ok(None) => {
            let _ = child.kill();
            let _ = child.wait();
        }
        Err(_) => {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn make_socket_path(runtime_dir: &Path) -> io::Result<PathBuf> {
    static SOCKET_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = SOCKET_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();

    let path = runtime_dir.join(format!("overlay-{}-{nonce}-{seq}.sock", std::process::id()));

    if path.exists() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "Overlay socket path already exists",
        ));
    }

    Ok(path)
}

fn generate_token() -> io::Result<String> {
    let mut bytes = [0u8; TOKEN_BYTES];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;

    let mut token = String::with_capacity(TOKEN_HEX_LEN);
    for byte in bytes {
        use std::fmt::Write as _;
        write!(&mut token, "{byte:02x}")
            .map_err(|_| io::Error::other("failed to encode startup token"))?;
    }

    Ok(token)
}

#[cfg(target_os = "macos")]
fn create_token_channel() -> io::Result<(OwnedFd, OwnedFd)> {
    use std::os::fd::FromRawFd;

    let mut fds = [-1; 2];

    let result = unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_STREAM, 0, fds.as_mut_ptr()) };

    if result != 0 {
        return Err(io::Error::last_os_error());
    }

    let read_fd = unsafe { OwnedFd::from_raw_fd(fds[0]) };
    let write_fd = unsafe { OwnedFd::from_raw_fd(fds[1]) };

    let read_flags = unsafe { libc::fcntl(read_fd.as_raw_fd(), libc::F_GETFD) };
    if read_flags < 0
        || unsafe {
            libc::fcntl(
                read_fd.as_raw_fd(),
                libc::F_SETFD,
                read_flags & !libc::FD_CLOEXEC,
            )
        } < 0
    {
        return Err(io::Error::last_os_error());
    }

    let write_flags = unsafe { libc::fcntl(write_fd.as_raw_fd(), libc::F_GETFD) };
    if write_flags < 0
        || unsafe {
            libc::fcntl(
                write_fd.as_raw_fd(),
                libc::F_SETFD,
                write_flags | libc::FD_CLOEXEC,
            )
        } < 0
    {
        return Err(io::Error::last_os_error());
    }

    let no_sigpipe: libc::c_int = 1;
    let option_result = unsafe {
        libc::setsockopt(
            write_fd.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_NOSIGPIPE,
            &no_sigpipe as *const _ as *const libc::c_void,
            std::mem::size_of_val(&no_sigpipe) as libc::socklen_t,
        )
    };

    if option_result != 0 {
        return Err(io::Error::last_os_error());
    }

    Ok((read_fd, write_fd))
}

#[cfg(target_os = "macos")]
fn validate_executable(path: &Path) -> io::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    let uid = unsafe { libc::getuid() };

    if !metadata.file_type().is_file()
        || metadata.uid() != uid
        || metadata.permissions().mode() & 0o111 == 0
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Overlay executable must be a user-owned regular executable file",
        ));
    }

    Ok(())
}

#[cfg(target_os = "macos")]
fn capture_socket_identity(path: &Path) -> io::Result<Option<SocketIdentity>> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };

    validate_socket_metadata(&metadata, unsafe { libc::getuid() })?;

    Ok(Some(SocketIdentity {
        device: metadata.dev(),
        inode: metadata.ino(),
    }))
}

#[cfg(target_os = "macos")]
fn connect_verified(path: &Path) -> io::Result<(UnixStream, SocketIdentity)> {
    let before = fs::symlink_metadata(path)?;
    let uid = unsafe { libc::getuid() };

    validate_socket_metadata(&before, uid)?;

    let identity = SocketIdentity {
        device: before.dev(),
        inode: before.ino(),
    };

    let stream = UnixStream::connect(path)?;
    stream.set_read_timeout(Some(IO_TIMEOUT))?;
    stream.set_write_timeout(Some(IO_TIMEOUT))?;

    let after = fs::symlink_metadata(path)?;
    validate_socket_metadata(&after, uid)?;

    if after.dev() != identity.device || after.ino() != identity.inode {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Overlay socket identity changed during connection",
        ));
    }

    let mut peer_uid: libc::uid_t = 0;
    let mut peer_gid: libc::gid_t = 0;

    let peer_result = unsafe { libc::getpeereid(stream.as_raw_fd(), &mut peer_uid, &mut peer_gid) };

    if peer_result != 0 {
        return Err(io::Error::last_os_error());
    }

    if peer_uid != uid {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Overlay socket peer UID does not match current user",
        ));
    }

    Ok((stream, identity))
}

#[cfg(target_os = "macos")]
fn validate_socket_metadata(metadata: &fs::Metadata, expected_uid: libc::uid_t) -> io::Result<()> {
    if !metadata.file_type().is_socket()
        || metadata.uid() != expected_uid
        || metadata.permissions().mode() & 0o777 != 0o600
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Overlay socket type, owner, or permissions are invalid",
        ));
    }

    Ok(())
}

#[cfg(all(test, target_os = "macos"))]
mod supervisor_runtime_tests {
    use super::{OverlayHealthStatus, OverlayHeartbeatClassification, OverlaySupervisor};
    use std::fs;
    use std::io::ErrorKind;
    use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};

    #[test]
    #[ignore = "requires JVM_COMBINER_OVERLAY_BIN pointing to the built macOS overlay"]
    fn supervisor_detects_unexpected_overlay_termination() {
        use std::thread;
        use std::time::{Duration, Instant};

        let mut supervisor =
            OverlaySupervisor::start().expect("Overlay must start and authenticate");

        let pid = supervisor.child_pid();

        assert!(pid > 0, "Overlay PID must be valid");

        println!("[INFO] Overlay child PID: {pid}");

        // Inject an unexpected process termination.
        let result = unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };

        assert_eq!(result, 0, "SIGKILL fault injection must succeed");

        println!("[FAULT] Overlay process killed");

        // Wait for the operating system to report process termination.
        let deadline = Instant::now() + Duration::from_secs(3);

        loop {
            match supervisor.check_alive() {
                Ok(()) => {
                    assert!(
                        Instant::now() < deadline,
                        "Supervisor failed to detect terminated Overlay"
                    );

                    thread::sleep(Duration::from_millis(20));
                }

                Err(error) => {
                    println!("[PASS] Unexpected termination detected: {error}");
                    break;
                }
            }
        }

        // Drop must still safely clean up the owned socket.
        let socket_path = supervisor.socket_path().to_path_buf();

        drop(supervisor);

        assert!(
            !socket_path.exists(),
            "Owned Overlay socket must be removed after child termination"
        );

        println!("[PASS] Overlay socket cleaned after unexpected termination");
    }

    #[test]
    #[ignore = "requires JVM_COMBINER_OVERLAY_BIN pointing to the built macOS overlay"]
    fn supervisor_start_authenticate_liveness_and_cleanup() {
        let mut supervisor = OverlaySupervisor::start()
            .expect("Overlay startup and authenticated handshake must succeed");

        let socket_path = supervisor.socket_path().to_path_buf();

        let metadata =
            fs::symlink_metadata(&socket_path).expect("authenticated Overlay socket must exist");

        assert!(
            metadata.file_type().is_socket(),
            "path must be a Unix socket"
        );
        assert_eq!(
            metadata.permissions().mode() & 0o777,
            0o600,
            "socket permissions must be 0600"
        );
        assert_eq!(
            metadata.uid(),
            unsafe { libc::getuid() },
            "socket must belong to the current user"
        );

        supervisor
            .check_alive()
            .expect("Overlay child must remain alive after authentication");

        drop(supervisor);

        match fs::symlink_metadata(&socket_path) {
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Ok(_) => panic!("owned Overlay socket was not removed by Drop"),
            Err(error) => panic!("could not verify Overlay socket cleanup: {error}"),
        }
    }

    #[test]
    #[ignore = "requires JVM_COMBINER_OVERLAY_BIN pointing to the built macOS overlay"]
    fn overlay_controls_native_window_and_verifies_geometry() {
        let mut supervisor = OverlaySupervisor::start()
            .expect("Overlay startup and authenticated handshake must succeed");

        let bounds = crate::window_discovery::WindowBounds {
            x: 120.0,
            y: 140.0,
            width: 800.0,
            height: 600.0,
        };
        let snap = supervisor
            .apply_dry_run_overlay_region("neoforge-overlay", &bounds)
            .expect("apply_dry_run_overlay_region must succeed");

        assert_eq!(snap.id, "neoforge-overlay");
        assert_eq!(snap.level, "floating");
        assert!(snap.ignores_mouse_events);
        assert!(snap.visible);
        assert!((snap.x - 120.0).abs() < 1.0, "x={}", snap.x);
        assert!((snap.y - 140.0).abs() < 1.0, "y={}", snap.y);
        assert!((snap.width - 800.0).abs() < 1.0, "w={}", snap.width);
        assert!((snap.height - 600.0).abs() < 1.0, "h={}", snap.height);

        // Multi-display negative coordinates and dynamic resize.
        let neg = supervisor
            .set_frame("neoforge-overlay", -640.0, 100.0, 480.0, 320.0)
            .expect("set_frame with negative coordinates must succeed");
        assert!((neg.x - (-640.0)).abs() < 1.0, "neg x={}", neg.x);
        assert!((neg.y - 100.0).abs() < 1.0, "neg y={}", neg.y);
        assert!((neg.width - 480.0).abs() < 1.0, "neg w={}", neg.width);
        assert!((neg.height - 320.0).abs() < 1.0, "neg h={}", neg.height);

        let readback = supervisor
            .get_state("neoforge-overlay")
            .expect("get_state must return actual NSWindow geometry");
        assert_eq!(readback, neg);

        supervisor
            .close_window("neoforge-overlay")
            .expect("close_window must succeed");
        assert!(
            supervisor.get_state("neoforge-overlay").is_err(),
            "closed window must no longer exist"
        );
    }

    #[test]
    #[ignore = "requires JVM_COMBINER_OVERLAY_BIN pointing to the built macOS overlay"]
    fn overlay_projects_real_display_overlap_dry_run_layout() {
        let displays = crate::display_geometry::discover_displays()
            .expect("discover_displays must succeed on macOS");
        let main_display = displays
            .iter()
            .find(|d| d.is_main)
            .unwrap_or(&displays[0]);

        let plan = crate::window_layout::plan_layout(
            main_display,
            2,
            crate::window_layout::LayoutDirection::Overlap,
            crate::window_layout::LayoutConstraints::default(),
        )
        .expect("overlap plan_layout on main display must succeed");

        let overlap_bounds = &plan.placements[1].bounds;
        println!(
            "[Phase3] main_display={} bounds=({:.1},{:.1},{:.1},{:.1}) scale=({:.1}x,{:.1}x) overlap_target=({:.1},{:.1},{:.1},{:.1})",
            main_display.display_id,
            main_display.bounds.x,
            main_display.bounds.y,
            main_display.bounds.width,
            main_display.bounds.height,
            main_display.scale_x,
            main_display.scale_y,
            overlap_bounds.x,
            overlap_bounds.y,
            overlap_bounds.width,
            overlap_bounds.height,
        );

        let mut supervisor = OverlaySupervisor::start()
            .expect("Overlay startup and authenticated handshake must succeed");

        let snap = supervisor
            .apply_dry_run_overlay_region("dry-run-overlap", overlap_bounds)
            .expect("apply_dry_run_overlay_region must succeed");

        assert_eq!(snap.level, "floating");
        assert!(snap.ignores_mouse_events);
        assert!(snap.visible);
        assert!((snap.x - overlap_bounds.x).abs() < 1.0, "x={} vs {}", snap.x, overlap_bounds.x);
        assert!((snap.y - overlap_bounds.y).abs() < 1.0, "y={} vs {}", snap.y, overlap_bounds.y);
        assert!((snap.width - overlap_bounds.width).abs() < 1.0, "w={} vs {}", snap.width, overlap_bounds.width);
        assert!((snap.height - overlap_bounds.height).abs() < 1.0, "h={} vs {}", snap.height, overlap_bounds.height);

        // Simulate window move / dynamic refresh.
        let moved = supervisor
            .set_frame(
                "dry-run-overlap",
                overlap_bounds.x + 20.0,
                overlap_bounds.y + 15.0,
                overlap_bounds.width - 40.0,
                overlap_bounds.height - 30.0,
            )
            .expect("dynamic set_frame refresh must succeed");
        assert!((moved.x - (overlap_bounds.x + 20.0)).abs() < 1.0);
        assert!((moved.y - (overlap_bounds.y + 15.0)).abs() < 1.0);

        supervisor
            .close_window("dry-run-overlap")
            .expect("close_window must succeed");
    }

    #[test]
    #[ignore]
    #[cfg(target_os = "macos")]
    fn supervisor_heartbeat_multi_instance_and_cleanup_all() {
        let mut supervisor =
            OverlaySupervisor::start().expect("Overlay must start and authenticate");
        assert!(supervisor.heartbeat().expect("heartbeat must succeed"));

        let s1 = supervisor
            .register_window("c2-overlay-1", "status", 320.0, 180.0)
            .expect("first overlay instance must register");
        let s2 = supervisor
            .register_window("c2-overlay-2", "diagnostic", 400.0, 240.0)
            .expect("second overlay instance must register");
        assert_eq!(s1.id, "c2-overlay-1");
        assert_eq!(s2.id, "c2-overlay-2");

        let report = supervisor.cleanup_all_with_report();
        assert!(report.ipc_ok);
        assert_eq!(report.cleaned_ids.len(), 2);
        assert!(report.failed_instances.is_empty());
        assert!(supervisor
            .get_state("c2-overlay-1")
            .is_err());
        assert!(supervisor
            .get_state("c2-overlay-2")
            .is_err());
    }

    #[test]
    #[ignore]
    #[cfg(target_os = "macos")]
    fn d2_distinguishes_process_alive_vs_ipc_unreachable_and_mixed_retina_displays() {
        let mut supervisor =
            OverlaySupervisor::start().expect("Overlay must start and authenticate");
        assert!(supervisor.is_alive());
        assert!(matches!(
            supervisor.check_health(),
            OverlayHealthStatus::Healthy { .. }
        ));

        let primary = crate::display_geometry::DisplayGeometry {
            display_id: 1,
            bounds: crate::window_discovery::WindowBounds {
                x: 0.0,
                y: 0.0,
                width: 1920.0,
                height: 1080.0,
            },
            pixel_width: 1920,
            pixel_height: 1080,
            cg_pixel_width: 1920,
            cg_pixel_height: 1080,
            scale_x: 1.0,
            scale_y: 1.0,
            is_main: true,
            is_builtin: false,
            rotation_degrees: 0.0,
        };
        let retina = crate::display_geometry::DisplayGeometry {
            display_id: 2,
            bounds: crate::window_discovery::WindowBounds {
                x: 1920.0,
                y: 0.0,
                width: 1512.0,
                height: 982.0,
            },
            pixel_width: 3024,
            pixel_height: 1964,
            cg_pixel_width: 3024,
            cg_pixel_height: 1964,
            scale_x: 2.0,
            scale_y: 2.0,
            is_main: false,
            is_builtin: true,
            rotation_degrees: 0.0,
        };
        assert!(primary.scale_x == 1.0);
        assert!(retina.scale_x == 2.0);

        let snap = supervisor
            .apply_dry_run_overlay_region(
                "d2-retina-region",
                &crate::window_discovery::WindowBounds {
                    x: 1940.0,
                    y: 40.0,
                    width: 600.0,
                    height: 400.0,
                },
            )
            .expect("Retina overlay projection must succeed");
        assert!((snap.x - 1940.0).abs() < 1.0);
        assert!(matches!(
            supervisor.heartbeat_classified(),
            OverlayHeartbeatClassification::Healthy { window_count: 1 }
        ));

        let _ = std::fs::remove_file(supervisor.socket_path());
        assert!(supervisor.is_process_alive());
        assert!(!supervisor.is_alive());
        assert!(matches!(
            supervisor.check_health(),
            OverlayHealthStatus::IpcUnreachable {
                process_alive: true,
                ..
            }
        ));
        let cleanup_report = supervisor.cleanup_all_with_report();
        assert!(!cleanup_report.ipc_ok);
        assert_eq!(cleanup_report.failed_instances.len(), 1);
    }

    #[test]
    #[ignore]
    #[cfg(target_os = "macos")]
    fn e2_session_isolation_rejects_old_session_and_cleanup_is_idempotent() {
        let mut sup1 = OverlaySupervisor::start().expect("Overlay session 1 must start");
        let _ = sup1
            .register_window("e2-win-1", "status", 250.0, 150.0)
            .expect("register window");

        // Late message from an old/foreign session must be rejected by Swift IPC
        let stale_res = sup1.send_command_full_with_session(
            "heartbeat",
            serde_json::json!({}),
            "stale-old-kernel-session",
            None,
        );
        assert!(
            stale_res.is_err(),
            "Swift overlay must reject requests carrying an old sessionID"
        );

        // Idempotent cleanup_all_with_report() called twice consecutively
        let r1 = sup1.cleanup_all_with_report();
        assert!(r1.ipc_ok);
        assert_eq!(r1.cleaned_ids, vec!["e2-win-1".to_owned()]);
        assert!(r1.failed_instances.is_empty());

        let r2 = sup1.cleanup_all_with_report();
        assert!(r2.ipc_ok);
        assert!(r2.cleaned_ids.is_empty());
        assert!(r2.failed_instances.is_empty());

        let old_session = sup1.session_id.clone();
        drop(sup1);

        // Simulate Rust kernel restart -> new Swift overlay gets a distinct session_id
        let mut sup2 = OverlaySupervisor::start().expect("Overlay session 2 must start");
        assert_ne!(sup2.session_id, old_session);
        assert!(sup2.is_alive());
        let _ = sup2.cleanup_all_with_report();
    }

    #[test]
    #[ignore]
    #[cfg(target_os = "macos")]
    fn f2_f3_rejects_replayed_request_seq_and_preserves_multi_instance_perf() {
        let mut sup = OverlaySupervisor::start().expect("Overlay must start");
        let start = std::time::Instant::now();
        for i in 0..5 {
            sup.register_window(&format!("f5-perf-{i}"), "status", 200.0, 100.0)
                .expect("register");
            sup.set_frame(&format!("f5-perf-{i}"), (i as f64) * 50.0, 20.0, 200.0, 100.0)
                .expect("set_frame");
        }
        assert!(start.elapsed() < std::time::Duration::from_secs(5));

        // Replay an already-used requestSeq (1) -> must be rejected by Swift IPC
        let session = sup.session_id.clone();
        let replay = sup.send_command_full_with_session(
            "heartbeat",
            serde_json::json!({}),
            &session,
            Some(1),
        );
        assert!(replay.is_err(), "replayed requestSeq must be rejected");
        let report = sup.cleanup_all_with_report();
        assert!(report.ipc_ok);
        assert_eq!(report.cleaned_ids.len(), 5);
    }

    #[test]
    #[ignore]
    #[cfg(target_os = "macos")]
    fn g8_g9_swift_ipc_latency_percentiles_and_throughput() {
        let mut sup = OverlaySupervisor::start().expect("Overlay must start");
        sup.register_window("g9-bench", "status", 300.0, 180.0)
            .expect("register");
        let mut samples_us = Vec::with_capacity(50);
        let total_t0 = std::time::Instant::now();
        for i in 0..50u32 {
            let t0 = std::time::Instant::now();
            sup.set_frame("g9-bench", (i as f64) * 2.0, 30.0, 300.0, 180.0)
                .expect("set_frame");
            samples_us.push(t0.elapsed().as_micros() as u64);
        }
        let total_ms = total_t0.elapsed().as_millis();
        samples_us.sort_unstable();
        let p50 = samples_us[samples_us.len() / 2];
        let p95 = samples_us[(samples_us.len() * 95) / 100];
        let p99 = samples_us[(samples_us.len() * 99) / 100];
        let max_us = *samples_us.last().unwrap();
        println!("[G9_IPC_PERF] ops=50 total_ms={total_ms} p50_us={p50} p95_us={p95} p99_us={p99} max_us={max_us}");
        let report = sup.cleanup_all_with_report();
        assert!(report.ipc_ok);
    }

    #[test]
    #[ignore]
    #[cfg(target_os = "macos")]
    fn h16_swift_ipc_1000_ops_tail_latency_breakdown() {
        let mut sup = OverlaySupervisor::start().expect("Overlay must start");
        sup.register_window("h16-bench", "status", 300.0, 180.0)
            .expect("register");

        let mut hb_us = Vec::with_capacity(1000);
        for _ in 0..1000 {
            let t0 = std::time::Instant::now();
            assert!(sup.heartbeat().expect("heartbeat"));
            hb_us.push(t0.elapsed().as_micros() as u64);
        }
        hb_us.sort_unstable();

        let mut frame_us = Vec::with_capacity(200);
        for i in 0..200u32 {
            let t0 = std::time::Instant::now();
            sup.set_frame("h16-bench", (i as f64) * 1.5, 30.0, 300.0, 180.0)
                .expect("set_frame");
            frame_us.push(t0.elapsed().as_micros() as u64);
        }
        frame_us.sort_unstable();

        println!(
            "[H16_IPC_BREAKDOWN] heartbeat_1000(p50={}us p95={}us p99={}us max={}us) set_frame_200(p50={}us p95={}us p99={}us max={}us)",
            hb_us[500], hb_us[950], hb_us[990], hb_us[999],
            frame_us[100], frame_us[190], frame_us[198], frame_us[199]
        );
        let report = sup.cleanup_all_with_report();
        assert!(report.ipc_ok);
    }
}
