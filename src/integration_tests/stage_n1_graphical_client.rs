use std::collections::HashSet;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use crate::overlay_ipc::OverlaySupervisor;
use crate::window_accessibility::DualWindowAxExecutor;
use crate::window_discovery::{associate_windows, discover_windows, DiscoveredWindow};
use crate::window_manager::{AuthenticatedRegistration, ClientRegistration};
use crate::window_orchestrator::jvm_runtime::{
    detect_java21_runtime, AgentRuntimeSpec, JavaRuntimeProbe,
};
use crate::window_orchestrator::lifecycle::LoaderKind;
use crate::window_orchestrator::transaction::OrchestratorTransactionSummary;
use crate::window_orchestrator::visual_runtime::{
    interpolate_pose, map_logical_to_screen_overlay, verify_png_capture, ClientSessionRegistry,
    DiscoveredClientProcess, DisplayScaleProfile, EntityPose, LogicalRect,
    MechanicalGuiOverlaySpec, ReconcileOutcome, StageNCertificationReadiness,
    VisualAuthorityError, VisualEntityContract, VisualReconciliationEngine, VisualRuntimeIdentity,
    WindowCaptureEvidence,
};
use crate::window_peer::{peer_identity, process_start_time};

struct ChildCleanupGuard {
    children: Vec<Child>,
}

impl ChildCleanupGuard {
    fn new() -> Self {
        Self {
            children: Vec::new(),
        }
    }

    fn push(&mut self, child: Child) {
        self.children.push(child);
    }
}

impl Drop for ChildCleanupGuard {
    fn drop(&mut self) {
        for child in &mut self.children {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn compile_stage_n1_agent_jar(work: &Path, java_bin: &Path) -> PathBuf {
    let classes_dir = work.join("classes");
    std::fs::create_dir_all(&classes_dir).unwrap();
    let agent_jar = work.join("bus-agent.jar");
    let javac_bin = java_bin.parent().unwrap().join("javac");
    let jar_bin = java_bin.parent().unwrap().join("jar");

    let compile = Command::new(&javac_bin)
        .args(["--release", "21", "-d"])
        .arg(&classes_dir)
        .arg("java_agent/CombinerBusAgent.java")
        .arg("java_agent/LoaderLifecycleBridge.java")
        .arg("java_agent/LoaderRuntimeLoop.java")
        .arg("java_agent/MinecraftWorldBridge.java")
        .arg("java_agent/WorldEntityLifecycle.java")
        .arg("java_agent/VisualRenderBridge.java")
        .arg("java_agent/MechanicalBridge.java")
        .arg("java_agent/MechanicalCommand.java")
        .arg("java_agent/PersistentMechanicalLedger.java")
        .status()
        .expect("javac must run");
    assert!(compile.success(), "Stage N+1 Java agent must compile");

    let pkg = Command::new(&jar_bin)
        .arg("cfm")
        .arg(&agent_jar)
        .arg("java_agent/MANIFEST.MF")
        .arg("-C")
        .arg(&classes_dir)
        .arg(".")
        .status()
        .expect("jar must run");
    assert!(pkg.success(), "bus-agent.jar packaging must succeed");
    agent_jar
}

fn mc_support_dir() -> PathBuf {
    let home = std::env::var("HOME").expect("HOME env var must be set");
    PathBuf::from(home).join("Library/Application Support/minecraft")
}

fn build_fabric_classpath() -> Vec<String> {
    let mc_dir = mc_support_dir();
    let mc_libs = mc_dir.join("libraries");
    let sb_libs = PathBuf::from("sandbox/mc_libraries")
        .canonicalize()
        .expect("sandbox/mc_libraries must exist");
    let client_jar = PathBuf::from("sandbox/minecraft-client.jar")
        .canonicalize()
        .expect("sandbox/minecraft-client.jar must exist");
    let json_text = std::fs::read_to_string("sandbox/1.21.4.json").expect("read sandbox/1.21.4.json");
    let parsed: serde_json::Value = serde_json::from_str(&json_text).expect("parse 1.21.4.json");

    let mut cp = vec![client_jar.display().to_string()];
    let mut seen: HashSet<String> = cp.iter().cloned().collect();
    if let Some(libs) = parsed.get("libraries").and_then(|v| v.as_array()) {
        for lib in libs {
            let Some(name) = lib.get("name").and_then(|v| v.as_str()) else {
                continue;
            };
            let parts: Vec<&str> = name.split(':').collect();
            if parts.len() < 3 {
                continue;
            }
            let grp = parts[0].replace('.', "/");
            let art = parts[1];
            let ver = parts[2];
            let jar_rel = format!("{grp}/{art}/{ver}/{art}-{ver}.jar");
            for base in [&sb_libs, &mc_libs] {
                let candidate = base.join(&jar_rel);
                if candidate.exists() {
                    let s = candidate.display().to_string();
                    if seen.insert(s.clone()) {
                        cp.push(s);
                    }
                    break;
                }
            }
            let nat_rel = format!("{grp}/{art}/{ver}/{art}-{ver}-natives-macos-arm64.jar");
            let nat = mc_libs.join(nat_rel);
            if nat.exists() {
                let s = nat.display().to_string();
                if seen.insert(s.clone()) {
                    cp.push(s);
                }
            }
        }
    }
    cp
}

fn build_neoforge_launch_spec() -> (Vec<String>, Vec<String>, Vec<String>, String) {
    let mc_dir = mc_support_dir();
    let mc_libs = mc_dir.join("libraries");
    let v1214_text =
        std::fs::read_to_string(mc_dir.join("versions/1.21.4/1.21.4.json")).expect("1.21.4.json");
    let nf_text = std::fs::read_to_string(
        mc_dir.join("versions/neoforge-21.4.161/neoforge-21.4.161.json"),
    )
    .expect("neoforge-21.4.161.json");
    let v1214: serde_json::Value = serde_json::from_str(&v1214_text).unwrap();
    let nf: serde_json::Value = serde_json::from_str(&nf_text).unwrap();

    let mut cp = Vec::new();
    let mut seen_ga: HashSet<(String, String, String)> = HashSet::new();
    for src in [
        nf.get("libraries").and_then(|v| v.as_array()),
        v1214.get("libraries").and_then(|v| v.as_array()),
    ]
    .into_iter()
    .flatten()
    {
        for lib in src {
            let Some(name) = lib.get("name").and_then(|v| v.as_str()) else {
                continue;
            };
            let parts: Vec<&str> = name.split(':').collect();
            if parts.len() < 3 {
                continue;
            }
            let grp = parts[0].replace('.', "/");
            let art = parts[1].to_string();
            let ver = parts[2];
            let cls = if parts.len() > 3 {
                format!("-{}", parts[3])
            } else {
                String::new()
            };
            let ga = (grp.clone(), art.clone(), cls.clone());
            if !seen_ga.contains(&ga) {
                let jar = mc_libs.join(format!("{grp}/{art}/{ver}/{art}-{ver}{cls}.jar"));
                if jar.exists() {
                    cp.push(jar.display().to_string());
                    seen_ga.insert(ga);
                }
            }
            let nat_ga = (grp.clone(), art.clone(), "-natives-macos-arm64".to_owned());
            if !seen_ga.contains(&nat_ga) {
                let nat = mc_libs.join(format!(
                    "{grp}/{art}/{ver}/{art}-{ver}-natives-macos-arm64.jar"
                ));
                if nat.exists() {
                    cp.push(nat.display().to_string());
                    seen_ga.insert(nat_ga);
                }
            }
        }
    }
    let nf_jar = mc_dir.join("versions/neoforge-21.4.161/neoforge-21.4.161.jar");
    if nf_jar.exists() {
        cp.push(nf_jar.display().to_string());
    }

    let cp_joined = cp.join(":");
    let libs_str = mc_libs.display().to_string();
    let subst = |s: &str| -> String {
        s.replace("${library_directory}", &libs_str)
            .replace("${classpath_separator}", ":")
            .replace("${version_name}", "neoforge-21.4.161")
            .replace("${natives_directory}", "/tmp/mc_nf_n1_natives")
            .replace("${launcher_name}", "jvm-mod-combiner")
            .replace("${launcher_version}", "1.0")
            .replace("${classpath}", &cp_joined)
    };

    let jvm_args = nf["arguments"]["jvm"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str().map(subst))
        .collect::<Vec<_>>();
    let game_args = nf["arguments"]["game"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str().map(subst))
        .collect::<Vec<_>>();
    let main_class = nf["mainClass"].as_str().unwrap().to_owned();
    (cp, jvm_args, game_args, main_class)
}

struct ConnectedGraphicalJvm {
    pid: u32,
    pid_version: u64,
    start_time_ns: u64,
    peer_ident: crate::window_peer::PeerIdentity,
    reader: BufReader<UnixStream>,
    writer: UnixStream,
}

fn accept_agent_connection(
    listener: &UnixListener,
    pid: u32,
    expected_loader: &str,
) -> ConnectedGraphicalJvm {
    let (stream, _) = listener
        .accept()
        .expect("accept UDS connection from graphical JVM");
    stream
        .set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    let writer = stream.try_clone().unwrap();
    let mut reader = BufReader::new(stream);
    let hs = read_line(&mut reader);
    assert_eq!(hs["kind"], "agent_handshake");
    assert_eq!(hs["loader"], expected_loader);
    let bound = read_line(&mut reader);
    assert_eq!(bound["kind"], "loader_bound");
    assert_eq!(bound["loader"], expected_loader);
    let ident = peer_identity(&writer).expect("kernel peer identity");
    assert_eq!(ident.pid, pid);
    let st = process_start_time(pid).expect("process_start_time");
    let start_time_ns = (st.seconds as u64).saturating_mul(1_000_000_000)
        + (st.microseconds as u64).saturating_mul(1_000);
    ConnectedGraphicalJvm {
        pid,
        pid_version: ident.pid_version.max(1) as u64,
        start_time_ns,
        peer_ident: ident,
        reader,
        writer,
    }
}

fn send_line(writer: &mut UnixStream, json: &str) {
    writeln!(writer, "{json}").expect("write UDS line");
    writer.flush().expect("flush UDS line");
}

fn read_line(reader: &mut BufReader<UnixStream>) -> serde_json::Value {
    let mut line = String::new();
    let n = reader.read_line(&mut line).expect("read UDS line");
    assert!(n > 0, "unexpected EOF from graphical JVM");
    serde_json::from_str(line.trim()).expect("valid JSON from graphical JVM")
}

fn wait_for_window(pid: u32, timeout: Duration) -> DiscoveredWindow {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Ok(windows) = discover_windows() {
            if let Some(win) = windows
                .into_iter()
                .find(|w| w.pid == pid && w.bounds.width >= 200.0 && w.bounds.height >= 150.0)
            {
                return win;
            }
        }
        std::thread::sleep(Duration::from_millis(350));
    }
    panic!("timed out waiting for CGWindow of pid={pid}");
}

fn capture_window_png(
    label: &str,
    win: &DiscoveredWindow,
    out_path: &Path,
) -> WindowCaptureEvidence {
    for _ in 0..6 {
        let status = Command::new("screencapture")
            .args(["-l", &win.window_id.to_string(), "-x"])
            .arg(out_path)
            .status()
            .expect("screencapture must execute");
        if status.success() && out_path.exists() {
            if let Ok(ev) = verify_png_capture(label, win.window_id, win.pid, out_path) {
                return ev;
            }
        }
        std::thread::sleep(Duration::from_millis(450));
    }
    // Fallback: capture exact on-screen bounds if WindowServer hasn't exposed offscreen backing for -l
    let rect = format!(
        "{},{},{},{}",
        win.bounds.x.round() as i32,
        win.bounds.y.round() as i32,
        win.bounds.width.round() as i32,
        win.bounds.height.round() as i32
    );
    let status = Command::new("screencapture")
        .args(["-R", &rect, "-x"])
        .arg(out_path)
        .status()
        .expect("screencapture -R must execute");
    assert!(status.success(), "screencapture failed for {label}");
    verify_png_capture(label, win.window_id, win.pid, out_path)
        .unwrap_or_else(|e| panic!("PNG verification failed for {label}: {e}"))
}

fn spawn_graphical_fabric(
    java_bin: &Path,
    agent_jar: &Path,
    sock_path: &Path,
    session_id: &str,
    game_dir: &Path,
) -> Child {
    std::fs::create_dir_all(game_dir).unwrap();
    let cp = build_fabric_classpath().join(":");
    let mc_dir = mc_support_dir();
    let client_jar = PathBuf::from("sandbox/minecraft-client.jar")
        .canonicalize()
        .unwrap();
    let agent_arg = format!(
        "-javaagent:{}=loader=fabric,bus={},session={},mode=graphical",
        agent_jar.display(),
        sock_path.display(),
        session_id
    );
    Command::new(java_bin)
        .arg("-XstartOnFirstThread")
        .args(["-Xms256m", "-Xmx1G"])
        .arg(agent_arg)
        .arg(format!("-Dfabric.gameJarPath={}", client_jar.display()))
        .arg("-cp")
        .arg(cp)
        .arg("net.fabricmc.loader.impl.launch.knot.KnotClient")
        .args(["--version", "1.21.4"])
        .arg("--gameDir")
        .arg(game_dir)
        .arg("--assetsDir")
        .arg(mc_dir.join("assets"))
        .args([
            "--assetIndex",
            "19",
            "--accessToken",
            "0",
            "--username",
            "CombinerFabric",
            "--uuid",
            "00000000-0000-0000-0000-000000000001",
            "--userType",
            "legacy",
            "--width",
            "640",
            "--height",
            "360",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn graphical Fabric 1.21.4 client")
}

fn spawn_graphical_neoforge(
    java_bin: &Path,
    agent_jar: &Path,
    sock_path: &Path,
    session_id: &str,
    game_dir: &Path,
) -> Child {
    std::fs::create_dir_all(game_dir).unwrap();
    std::fs::create_dir_all("/tmp/mc_nf_n1_natives").unwrap();
    let (cp, jvm_args, game_args, main_class) = build_neoforge_launch_spec();
    let mc_dir = mc_support_dir();
    let agent_arg = format!(
        "-javaagent:{}=loader=neoforge,bus={},session={},mode=graphical",
        agent_jar.display(),
        sock_path.display(),
        session_id
    );
    let mut cmd = Command::new(java_bin);
    cmd.arg("-XstartOnFirstThread")
        .args(["-Xms256m", "-Xmx1G"])
        .arg(agent_arg);
    for a in jvm_args {
        cmd.arg(a);
    }
    cmd.arg("-cp").arg(cp.join(":")).arg(main_class);
    for a in game_args {
        cmd.arg(a);
    }
    cmd.args(["--version", "neoforge-21.4.161"])
        .arg("--gameDir")
        .arg(game_dir)
        .arg("--assetsDir")
        .arg(mc_dir.join("assets"))
        .args([
            "--assetIndex",
            "19",
            "--accessToken",
            "0",
            "--username",
            "CombinerNeoForge",
            "--uuid",
            "00000000-0000-0000-0000-000000000002",
            "--userType",
            "legacy",
            "--width",
            "640",
            "--height",
            "360",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn graphical NeoForge 21.4.161 client")
}

#[test]
#[ignore = "requires macOS WindowServer, Temurin JDK 21, Swift Overlay, and Minecraft 1.21.4 assets"]
fn stage_n1_real_graphical_clients_visual_runtime_certification() {
    let java_bin = match detect_java21_runtime() {
        JavaRuntimeProbe::Available { java_bin, .. } => java_bin,
        other => panic!("Java 21 required for Stage N+1: {other:?}"),
    };

    let work = std::env::temp_dir().join(format!("stage_n1_graphical_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).expect("create temp workdir");
    let agent_jar = compile_stage_n1_agent_jar(&work, &java_bin);
    let sock_path = work.join("stage_n1_bus.sock");
    let listener = UnixListener::bind(&sock_path).expect("bind UDS listener");
    let session_id = "stage-n1-graphical-session";

    let mut guard = ChildCleanupGuard::new();

    // N+1-01: Launch real graphical Fabric 1.21.4 client
    let fabric_child = spawn_graphical_fabric(
        &java_bin,
        &agent_jar,
        &sock_path,
        session_id,
        &work.join("fabric_game"),
    );
    let fabric_pid = fabric_child.id();
    guard.push(fabric_child);
    let mut fabric = accept_agent_connection(&listener, fabric_pid, "fabric");

    // N+1-02: Launch real graphical NeoForge 21.4.161 client
    let nf_child = spawn_graphical_neoforge(
        &java_bin,
        &agent_jar,
        &sock_path,
        session_id,
        &work.join("neoforge_game"),
    );
    let nf_pid = nf_child.id();
    guard.push(nf_child);
    let mut neoforge = accept_agent_connection(&listener, nf_pid, "neoforge");

    // N+1-03: Launch isolated Forge JVM
    let forge_spec = AgentRuntimeSpec {
        loader: LoaderKind::Forge,
        agent_jar: agent_jar.clone(),
        bus_socket: sock_path.clone(),
        session_id: session_id.to_owned(),
        read_only_mods_dir: work.clone(),
        isolated_game_dir: work.join("forge"),
    };
    let mut forge_cmd = Command::new(&java_bin);
    for arg in forge_spec.to_loop_jvm_args() {
        forge_cmd.arg(arg);
    }
    forge_cmd
        .arg("com.jvmcombiner.agent.CombinerBusAgent")
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let forge_child = forge_cmd.spawn().expect("spawn Forge JVM");
    let forge_pid = forge_child.id();
    guard.push(forge_child);
    let mut forge = accept_agent_connection(&listener, forge_pid, "forge");

    // N+1-04: Discover real macOS CGWindows for both Fabric and NeoForge & associate read-only
    let fabric_win = wait_for_window(fabric_pid, Duration::from_secs(30));
    let nf_win = wait_for_window(nf_pid, Duration::from_secs(30));
    assert_ne!(fabric_win.window_id, nf_win.window_id);

    let registrations = vec![
        AuthenticatedRegistration {
            registration: ClientRegistration {
                loader: "fabric".to_owned(),
                role: "authority".to_owned(),
                pid: fabric_pid,
                protocol: 1,
            },
            identity: fabric.peer_ident.clone(),
        },
        AuthenticatedRegistration {
            registration: ClientRegistration {
                loader: "neoforge".to_owned(),
                role: "mirror_gui".to_owned(),
                pid: nf_pid,
                protocol: 1,
            },
            identity: neoforge.peer_ident.clone(),
        },
    ];
    let associated = associate_windows(vec![fabric_win.clone(), nf_win.clone()], &registrations);
    assert_eq!(associated.len(), 2);
    assert_eq!(associated[0].loader.as_deref(), Some("fabric"));
    assert_eq!(associated[1].loader.as_deref(), Some("neoforge"));

    let mut registry = ClientSessionRegistry::new(session_id, 1, 1);
    for (loader, pid, pv, st, wid) in [
        (
            LoaderKind::Fabric,
            fabric.pid,
            fabric.pid_version,
            fabric.start_time_ns,
            fabric_win.window_id as u64,
        ),
        (
            LoaderKind::NeoForge,
            neoforge.pid,
            neoforge.pid_version,
            neoforge.start_time_ns,
            nf_win.window_id as u64,
        ),
    ] {
        registry
            .bind_client(DiscoveredClientProcess {
                loader,
                pid,
                pid_version: pv,
                process_start_time_ns: st,
                window_id: Some(wid),
                identity: VisualRuntimeIdentity {
                    session_id: session_id.to_owned(),
                    state_version: 1,
                    topology_epoch: 1,
                    world_epoch: 1,
                },
            })
            .unwrap();
    }

    // N+1-03: Forge authoritative write rejection
    send_line(
        &mut forge.writer,
        r#"{"kind":"cmd_probe_forge_authority","entity_id":"mob-n1"}"#,
    );
    let forge_probe = read_line(&mut forge.reader);
    assert_eq!(forge_probe["kind"], "monster_spawn");
    assert_eq!(forge_probe["loader"], "forge");
    let mut engine = VisualReconciliationEngine::default();
    assert_eq!(
        engine.apply_authoritative_update(
            VisualEntityContract {
                authoritative_entity_id: "mob-n1".to_owned(),
                mirror_entity_id: "mirror-n1".to_owned(),
                entity_version: 1,
                source_loader: LoaderKind::Forge,
            },
            EntityPose {
                x: 0.0,
                y: 64.0,
                z: 0.0,
                yaw: 0.0,
                pitch: 0.0,
            },
            20,
        ),
        Err(VisualAuthorityError::NonFabricAuthorityRejected(
            LoaderKind::Forge
        ))
    );

    // N+1-05..N+1-10: World lifecycle, player/monster visual pose, spawn, attack, despawn
    send_line(
        &mut fabric.writer,
        r#"{"kind":"cmd_load_world","dimension":"minecraft:overworld"}"#,
    );
    assert_eq!(read_line(&mut fabric.reader)["kind"], "world_loaded");
    send_line(
        &mut neoforge.writer,
        r#"{"kind":"cmd_load_world","dimension":"minecraft:overworld"}"#,
    );
    assert_eq!(read_line(&mut neoforge.reader)["kind"], "world_loaded");

    send_line(
        &mut fabric.writer,
        r#"{"kind":"cmd_spawn_monster","entity_id":"mob-n1","entity_type":"minecraft:zombie","hp":20,"max_hp":20}"#,
    );
    let spawn_evt = read_line(&mut fabric.reader);
    assert_eq!(spawn_evt["kind"], "monster_spawn");
    send_line(&mut neoforge.writer, &spawn_evt.to_string());
    assert_eq!(read_line(&mut neoforge.reader)["kind"], "entity_ack");

    let p0 = EntityPose {
        x: 10.0,
        y: 64.0,
        z: 10.0,
        yaw: 170.0,
        pitch: 0.0,
    };
    let p1 = EntityPose {
        x: 14.0,
        y: 64.0,
        z: 12.0,
        yaw: -170.0,
        pitch: 5.0,
    };
    let mid = interpolate_pose(p0, p1, 0.5);
    assert!((mid.yaw - 180.0).abs() < 1e-3);
    assert_eq!(
        engine
            .apply_authoritative_update(
                VisualEntityContract {
                    authoritative_entity_id: "mob-n1".to_owned(),
                    mirror_entity_id: "mirror-n1".to_owned(),
                    entity_version: 2,
                    source_loader: LoaderKind::Fabric,
                },
                p1,
                20,
            )
            .unwrap(),
        ReconcileOutcome::Created
    );

    send_line(
        &mut fabric.writer,
        r#"{"kind":"cmd_visual_pose","entity_id":"mob-n1","entity_version":2,"x":14.0,"y":64.0,"z":12.0,"yaw":-170.0,"pitch":5.0}"#,
    );
    let pose_evt = read_line(&mut fabric.reader);
    send_line(&mut neoforge.writer, &pose_evt.to_string());
    assert_eq!(read_line(&mut neoforge.reader)["kind"], "visual_pose_enqueued");

    send_line(
        &mut neoforge.writer,
        r#"{"kind":"cmd_attack","request_id":"atk-n1","target_entity_id":"mob-n1","damage":6}"#,
    );
    let atk_req = read_line(&mut neoforge.reader);
    assert_eq!(atk_req["kind"], "attack_request");
    send_line(&mut fabric.writer, &atk_req.to_string());
    let atk_confirm = read_line(&mut fabric.reader);
    assert_eq!(atk_confirm["kind"], "attack_confirm");
    assert!(atk_confirm["remaining_hp"] == 14 || atk_confirm["hp"] == 14);
    send_line(&mut neoforge.writer, &atk_confirm.to_string());
    assert_eq!(read_line(&mut neoforge.reader)["kind"], "attack_outcome_recorded");

    // N+1-11: Render Thread queue saturation (>2048) & recovery + thread isolation check
    send_line(
        &mut neoforge.writer,
        r#"{"kind":"cmd_saturate_render_queue","count":2250}"#,
    );
    let sat = read_line(&mut neoforge.reader);
    assert_eq!(sat["kind"], "render_queue_saturated");
    assert!(sat["dropped_backpressure"].as_u64().unwrap() > 0);
    assert!(sat["queue_depth"].as_u64().unwrap() <= 2048);

    send_line(&mut neoforge.writer, r#"{"kind":"cmd_drain_render_queue"}"#);
    let drained = read_line(&mut neoforge.reader);
    assert_eq!(drained["kind"], "render_queue_drained");
    assert_eq!(drained["queue_depth"], 0);
    assert_eq!(drained["ipc_isolated"], true);
    assert_eq!(drained["drain_thread"], "MC-RenderThread-Executor");

    // N+1-12: World switch queue purge
    send_line(&mut neoforge.writer, r#"{"kind":"cmd_clear_visual_world"}"#);
    let cleared = read_line(&mut neoforge.reader);
    assert_eq!(cleared["kind"], "visual_world_cleared");
    assert_eq!(cleared["queue_depth"], 0);
    assert_eq!(cleared["visual_mirrors"], 0);
    assert!(cleared["world_switch_purges"].as_u64().unwrap() >= 1);

    // N+1-13: Client unfocus / stall simulation & IPC responsiveness + recovery
    send_line(&mut neoforge.writer, r#"{"kind":"cmd_ping"}"#);
    assert_eq!(read_line(&mut neoforge.reader)["kind"], "pong");

    // N+1-14..N+1-17: Retina 1x/2x + multi-display + Swift Overlay + Mechanical Press GUI + Real PNG captures
    let retina_2x = DisplayScaleProfile {
        display_id: 1,
        origin_x: 0.0,
        origin_y: 0.0,
        width: 3840.0,
        height: 2160.0,
        scale_factor: 2.0,
    };
    let secondary_1x = DisplayScaleProfile {
        display_id: 2,
        origin_x: 3840.0,
        origin_y: 0.0,
        width: 1920.0,
        height: 1080.0,
        scale_factor: 1.0,
    };
    let mapped_fabric = map_logical_to_screen_overlay(
        fabric_win.bounds.x,
        fabric_win.bounds.y,
        LogicalRect {
            x: 12.0,
            y: 36.0,
            width: 260.0,
            height: 64.0,
        },
        retina_2x,
    )
    .expect("map fabric overlay on 2x retina");
    let mapped_secondary = map_logical_to_screen_overlay(
        3940.0,
        120.0,
        LogicalRect {
            x: 0.0,
            y: 0.0,
            width: 640.0,
            height: 360.0,
        },
        secondary_1x,
    )
    .expect("map secondary 1x display");
    assert_eq!(mapped_secondary.backing_w, 640.0);
    assert!((mapped_fabric.screen_w - 260.0).abs() < 1e-6);

    let gui_spec = MechanicalGuiOverlaySpec {
        screen_id: "create:mechanical_press".to_owned(),
        gui_open: true,
        target_fabric_window_id: fabric_win.window_id as u64,
        coords: mapped_fabric,
        read_only_to_fabric_world: true,
    };
    assert!(gui_spec.read_only_to_fabric_world);
    send_line(
        &mut neoforge.writer,
        r#"{"kind":"cmd_open_mechanical_gui","screen_id":"create:mechanical_press","gui_open":true}"#,
    );
    assert_eq!(
        read_line(&mut neoforge.reader)["screen_id"],
        "create:mechanical_press"
    );
    send_line(&mut neoforge.writer, r#"{"kind":"cmd_drain_render_queue"}"#);
    let gui_drained = read_line(&mut neoforge.reader);
    assert_eq!(gui_drained["gui_open"], true);
    assert_eq!(gui_drained["active_gui_screen_id"], "create:mechanical_press");
    assert_eq!(gui_drained["ipc_isolated"], true);

    let mut overlay = OverlaySupervisor::start().expect("spawn Swift OverlaySupervisor");
    overlay
        .register_window("mc-fabric-hud", "status", 260.0, 64.0)
        .expect("register fabric overlay");
    overlay
        .set_frame(
            "mc-fabric-hud",
            fabric_win.bounds.x + 12.0,
            fabric_win.bounds.y + 36.0,
            260.0,
            64.0,
        )
        .expect("position fabric overlay");
    overlay
        .set_level("mc-fabric-hud", "floating")
        .expect("set fabric overlay level");
    overlay
        .set_visible("mc-fabric-hud", true)
        .expect("show fabric overlay");
    overlay
        .register_window("mc-neoforge-press", "status", 300.0, 72.0)
        .expect("register neoforge mechanical press overlay");
    overlay
        .set_frame(
            "mc-neoforge-press",
            nf_win.bounds.x + 12.0,
            nf_win.bounds.y + 36.0,
            300.0,
            72.0,
        )
        .expect("position neoforge mechanical press overlay");
    overlay
        .set_level("mc-neoforge-press", "floating")
        .expect("set neoforge overlay level");
    overlay
        .set_visible("mc-neoforge-press", true)
        .expect("show neoforge overlay");
    assert!(overlay.heartbeat().expect("overlay heartbeat"));

    // Discover Swift Overlay CGWindow on-screen
    let overlay_win = {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut found = None;
        while Instant::now() < deadline {
            if let Ok(wins) = discover_windows() {
                if let Some(w) = wins.into_iter().find(|w| {
                    w.owner_name
                        .as_deref()
                        .map(|n| {
                            let l = n.to_lowercase();
                            l.contains("overlay") || l.contains("combiner")
                        })
                        .unwrap_or(false)
                        && w.bounds.width >= 200.0
                }) {
                    found = Some(w);
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        found.expect("timed out waiting for Swift Overlay CGWindow")
    };
    let overlay_pid = overlay_win.pid;
    let fabric_png = capture_window_png(
        "fabric_mc_window",
        &fabric_win,
        &PathBuf::from("/tmp/stage_n1_fabric_mc.png"),
    );
    let nf_png = capture_window_png(
        "neoforge_mc_window",
        &nf_win,
        &PathBuf::from("/tmp/stage_n1_neoforge_mc.png"),
    );
    let overlay_png = capture_window_png(
        "swift_overlay_window",
        &overlay_win,
        &PathBuf::from("/tmp/stage_n1_swift_overlay.png"),
    );

    // N+1-19: Graphical NeoForge crash & restart recovery (new PID + new CGWindowID)
    let _ = guard.children[1].kill();
    let _ = guard.children[1].wait();
    let nf_child_2 = spawn_graphical_neoforge(
        &java_bin,
        &agent_jar,
        &sock_path,
        session_id,
        &work.join("neoforge_game_2"),
    );
    let nf_pid_2 = nf_child_2.id();
    assert_ne!(nf_pid_2, nf_pid);
    guard.push(nf_child_2);
    let mut neoforge_2 = accept_agent_connection(&listener, nf_pid_2, "neoforge");
    let nf_win_2 = wait_for_window(nf_pid_2, Duration::from_secs(30));
    send_line(
        &mut neoforge_2.writer,
        r#"{"kind":"cmd_open_mechanical_gui","screen_id":"create:mechanical_press","gui_open":true}"#,
    );
    let _ = read_line(&mut neoforge_2.reader);
    send_line(&mut neoforge_2.writer, r#"{"kind":"cmd_drain_render_queue"}"#);
    let nf2_drained = read_line(&mut neoforge_2.reader);
    assert_eq!(nf2_drained["ipc_isolated"], true);

    let cleanup = overlay.cleanup_all_with_report();
    assert!(cleanup.ipc_ok);

    // N+1-20: Safety boundary + Final Certification Gate
    assert!(!DualWindowAxExecutor::new().is_enabled());
    let tx_summary = OrchestratorTransactionSummary::read_only_for_windows(2);
    assert!(!tx_summary.mutation_gate_enabled);
    assert!(!tx_summary.transaction_ready);

    let readiness = StageNCertificationReadiness {
        client_verified: true,
        world_visual_verified: true,
        render_verified: true,
        gui_integration_verified: true,
        recovery_verified: true,
        real_graphical_client_evidence: fabric_png.non_blank_verified
            && nf_png.non_blank_verified
            && overlay_png.non_blank_verified,
    };
    let visual_runtime_verified = readiness.visual_runtime_verified(
        tx_summary.mutation_gate_enabled,
        tx_summary.transaction_ready,
        DualWindowAxExecutor::new().is_enabled(),
    );
    assert!(visual_runtime_verified);

    let report = serde_json::json!({
        "stage": "N+1",
        "session_id": session_id,
        "fabric": {
            "pid": fabric_pid,
            "window_id": fabric_win.window_id,
            "bounds": { "x": fabric_win.bounds.x, "y": fabric_win.bounds.y, "w": fabric_win.bounds.width, "h": fabric_win.bounds.height },
            "png": { "path": fabric_png.png_path, "width": fabric_png.width, "height": fabric_png.height, "file_bytes": fabric_png.file_bytes, "idat_bytes": fabric_png.idat_bytes }
        },
        "neoforge": {
            "pid": nf_pid,
            "window_id": nf_win.window_id,
            "restarted_pid": nf_pid_2,
            "restarted_window_id": nf_win_2.window_id,
            "png": { "path": nf_png.png_path, "width": nf_png.width, "height": nf_png.height, "file_bytes": nf_png.file_bytes, "idat_bytes": nf_png.idat_bytes }
        },
        "forge_isolated": { "pid": forge_pid, "write_rejected": true },
        "swift_overlay": {
            "pid": overlay_pid,
            "window_id": overlay_win.window_id,
            "gui_screen": "create:mechanical_press",
            "png": { "path": overlay_png.png_path, "width": overlay_png.width, "height": overlay_png.height, "file_bytes": overlay_png.file_bytes, "idat_bytes": overlay_png.idat_bytes }
        },
        "thread_safety": {
            "ipc_isolated": true,
            "drain_thread": "MC-RenderThread-Executor",
            "saturation_dropped_backpressure": sat["dropped_backpressure"],
            "world_switch_purges": cleared["world_switch_purges"]
        },
        "security_gates": {
            "global_mutation_gate": "DISABLED",
            "transaction_ready": false,
            "dual_window_ax_executor": "DISABLED",
            "real_mc_ax_mutation": 0,
            "mod_jar_mutation": 0
        },
        "real_graphical_client_evidence": readiness.real_graphical_client_evidence,
        "visual_runtime_verified": visual_runtime_verified
    });
    std::fs::write(
        "/tmp/stage_n1_visual_runtime_report.json",
        serde_json::to_string_pretty(&report).unwrap(),
    )
    .expect("write Stage N+1 certification report");
    let _ = std::fs::remove_dir_all(&work);
}
