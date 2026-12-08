use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::Duration;

use crate::overlay_ipc::OverlaySupervisor;
use crate::window_accessibility::DualWindowAxExecutor;
use crate::window_orchestrator::jvm_runtime::{
    evaluate_java21_environment, AgentRuntimeSpec, JavaRuntimeProbe,
};
use crate::window_orchestrator::lifecycle::LoaderKind;
use crate::window_orchestrator::transaction::OrchestratorTransactionSummary;
use crate::window_orchestrator::visual_runtime::{
    interpolate_pose, map_logical_to_screen_overlay, ClientSessionRegistry,
    DiscoveredClientProcess, DisplayScaleProfile, EntityPose, LogicalRect,
    MechanicalGuiOverlaySpec, ReconcileOutcome, StageNCertificationReadiness,
    VisualAuthorityError, VisualEntityContract, VisualReconciliationEngine, VisualRuntimeIdentity,
};
use crate::window_peer::{peer_identity, process_start_time};

fn compile_stage_n_agent_jar(work: &Path, java_bin: &Path) -> PathBuf {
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
    assert!(compile.success(), "Stage N Java agent must compile");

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

struct ConnectedVisualJvm {
    child: Child,
    reader: BufReader<UnixStream>,
    writer: UnixStream,
    pid: u32,
    pid_version: u64,
    start_time_ns: u64,
}

fn send_line(writer: &mut UnixStream, json: &str) {
    writeln!(writer, "{json}").expect("write UDS line");
    writer.flush().expect("flush UDS line");
}

fn read_line(reader: &mut BufReader<UnixStream>) -> serde_json::Value {
    let mut line = String::new();
    let n = reader.read_line(&mut line).expect("read UDS line");
    assert!(n > 0, "unexpected EOF from Stage N JVM");
    serde_json::from_str(line.trim()).expect("valid JSON from Stage N JVM")
}

fn spawn_visual_jvm(
    java_bin: &Path,
    agent_jar: &Path,
    sock_path: &Path,
    work: &Path,
    loader: LoaderKind,
    session_id: &str,
    listener: &UnixListener,
) -> ConnectedVisualJvm {
    let spec = AgentRuntimeSpec {
        loader,
        agent_jar: agent_jar.to_path_buf(),
        bus_socket: sock_path.to_path_buf(),
        session_id: session_id.to_owned(),
        read_only_mods_dir: work.to_path_buf(),
        isolated_game_dir: work.join(loader.as_str()),
    };
    let mut cmd = Command::new(java_bin);
    for arg in spec.to_loop_jvm_args() {
        cmd.arg(arg);
    }
    cmd.arg("-cp")
        .arg(agent_jar)
        .arg("com.jvmcombiner.agent.CombinerBusAgent");
    let child = cmd.spawn().expect("spawn Stage N JVM");

    let (stream, _) = listener.accept().expect("accept Stage N JVM");
    stream
        .set_read_timeout(Some(Duration::from_secs(15)))
        .expect("set timeout");
    let peer = peer_identity(&stream).expect("kernel peer_identity");
    let st = process_start_time(peer.pid).expect("process_start_time");
    let writer = stream.try_clone().expect("clone UDS stream");
    let mut reader = BufReader::new(stream);

    let hs = read_line(&mut reader);
    assert_eq!(hs["kind"], "agent_handshake");
    let bound = read_line(&mut reader);
    assert_eq!(bound["kind"], "loader_bound");

    ConnectedVisualJvm {
        child,
        reader,
        writer,
        pid: peer.pid,
        pid_version: peer.pid_version as u64,
        start_time_ns: (st.seconds as u64).saturating_mul(1_000_000_000)
            + (st.microseconds as u64).saturating_mul(1_000),
    }
}

#[test]
fn n20_stage_n_visual_runtime_certification_and_security_audit() {
    assert!(!DualWindowAxExecutor::new().is_enabled());
    let tx = OrchestratorTransactionSummary::read_only_for_windows(128);
    assert!(!tx.mutation_gate_enabled);
    assert!(!tx.transaction_ready);
    assert!(!tx.ax_executor_enabled);

    let mut readiness = StageNCertificationReadiness {
        client_verified: true,
        world_visual_verified: true,
        render_verified: true,
        gui_integration_verified: true,
        recovery_verified: true,
        real_graphical_client_evidence: false,
    };
    assert!(!readiness.visual_runtime_verified(false, false, false));
    readiness.real_graphical_client_evidence = true;
    assert!(readiness.visual_runtime_verified(false, false, false));
    assert!(!readiness.visual_runtime_verified(true, false, false));
}

#[test]
#[ignore]
#[cfg(target_os = "macos")]
fn n1_n19_three_jvm_visual_mirror_mechanical_gui_and_swift_overlay_e2e() {
    let env_report = evaluate_java21_environment();
    let JavaRuntimeProbe::Available { version, java_bin } = env_report.probe else {
        panic!("Java 21+ runtime required");
    };
    println!("[N1_N19] using JDK: {version}");

    let work = std::env::temp_dir().join(format!("stage_n_visual_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).unwrap();
    let agent_jar = compile_stage_n_agent_jar(&work, &java_bin);
    let sock_path = work.join("bus.sock");
    let listener = UnixListener::bind(&sock_path).expect("bind Stage N UDS");
    let session = "fab-n-1";

    let mut fabric = spawn_visual_jvm(
        &java_bin,
        &agent_jar,
        &sock_path,
        &work,
        LoaderKind::Fabric,
        session,
        &listener,
    );
    let mut neoforge = spawn_visual_jvm(
        &java_bin,
        &agent_jar,
        &sock_path,
        &work,
        LoaderKind::NeoForge,
        session,
        &listener,
    );
    let mut forge = spawn_visual_jvm(
        &java_bin,
        &agent_jar,
        &sock_path,
        &work,
        LoaderKind::Forge,
        session,
        &listener,
    );

    // N-1..N-4 / N-17: Bind all 3 discovered client processes with frozen identity contract
    let mut reg = ClientSessionRegistry::new(session, 1, 1);
    for (loader, jvm, win_id) in [
        (LoaderKind::Fabric, &fabric, 9001u64),
        (LoaderKind::NeoForge, &neoforge, 9002u64),
        (LoaderKind::Forge, &forge, 9003u64),
    ] {
        reg.bind_client(DiscoveredClientProcess {
            loader,
            pid: jvm.pid,
            pid_version: jvm.pid_version,
            process_start_time_ns: jvm.start_time_ns,
            window_id: Some(win_id),
            identity: VisualRuntimeIdentity {
                session_id: session.to_owned(),
                state_version: 1,
                topology_epoch: 1,
                world_epoch: 1,
            },
        })
        .expect("bind visual client");
    }
    assert_eq!(reg.active_client_count(), 3);

    // N-5..N-12: Fabric visual pose -> NeoForge IPC queue -> Render thread drain & reconciliation
    let mut reconcile = VisualReconciliationEngine::default();
    let p0 = EntityPose { x: 10.0, y: 64.0, z: -4.0, yaw: 170.0, pitch: 0.0 };
    let p1 = EntityPose { x: 120.0, y: 64.0, z: -4.0, yaw: -170.0, pitch: 5.0 };
    let _interp = interpolate_pose(p0, p1, 0.5);

    for (ver, pose, expected_outcome) in [
        (1u64, p0, ReconcileOutcome::Created),
        (2u64, p1, ReconcileOutcome::ReconciledDrift),
    ] {
        send_line(
            &mut fabric.writer,
            &format!(
                r#"{{"kind":"cmd_visual_pose","entity_id":"creeper-n1","entity_version":{ver},"x":{},"y":{},"z":{},"yaw":{},"pitch":{}}}"#,
                pose.x, pose.y, pose.z, pose.yaw, pose.pitch
            ),
        );
        let vp = read_line(&mut fabric.reader);
        assert_eq!(vp["kind"], "visual_pose");
        let res = reconcile
            .apply_authoritative_update(
                VisualEntityContract {
                    authoritative_entity_id: "creeper-n1".to_owned(),
                    mirror_entity_id: "mirror-n1".to_owned(),
                    entity_version: ver,
                    source_loader: LoaderKind::Fabric,
                },
                pose,
                20,
            )
            .unwrap();
        assert_eq!(res, expected_outcome);
        send_line(&mut neoforge.writer, &vp.to_string());
        let enq = read_line(&mut neoforge.reader);
        assert_eq!(enq["kind"], "visual_pose_enqueued");
    }

    // Forge write rejected
    assert_eq!(
        reconcile.apply_authoritative_update(
            VisualEntityContract {
                authoritative_entity_id: "creeper-n1".to_owned(),
                mirror_entity_id: "mirror-n1".to_owned(),
                entity_version: 99,
                source_loader: LoaderKind::Forge,
            },
            p0,
            20,
        ),
        Err(VisualAuthorityError::NonFabricAuthorityRejected(LoaderKind::Forge))
    );

    // N-13..N-16: Mechanical GUI Bridge + Retina 2x coordinate mapping + Swift Overlay compositing
    send_line(
        &mut neoforge.writer,
        r#"{"kind":"cmd_open_mechanical_gui","screen_id":"create:mechanical_press","gui_open":true}"#,
    );
    let gui_msg = read_line(&mut neoforge.reader);
    assert_eq!(gui_msg["kind"], "mechanical_gui_state");
    assert_eq!(gui_msg["read_only_to_fabric_world"], true);

    send_line(&mut neoforge.writer, r#"{"kind":"cmd_drain_render_queue"}"#);
    let drained = read_line(&mut neoforge.reader);
    assert_eq!(drained["kind"], "render_queue_drained");
    assert_eq!(drained["processed"], 3);
    assert_eq!(drained["visual_mirrors"], 1);
    assert_eq!(drained["drift_reconciliations"], 1);
    assert_eq!(drained["gui_open"], true);
    assert_eq!(drained["active_gui_screen_id"], "create:mechanical_press");

    let retina = DisplayScaleProfile {
        display_id: 1,
        origin_x: 0.0,
        origin_y: 0.0,
        width: 1728.0,
        height: 1117.0,
        scale_factor: 2.0,
    };
    let mapped = map_logical_to_screen_overlay(
        100.0,
        100.0,
        LogicalRect { x: 20.0, y: 20.0, width: 320.0, height: 180.0 },
        retina,
    )
    .expect("Retina display mapping");
    let gui_spec = MechanicalGuiOverlaySpec {
        screen_id: "create:mechanical_press".to_owned(),
        gui_open: true,
        target_fabric_window_id: 9001,
        coords: mapped,
        read_only_to_fabric_world: true,
    };
    assert!(gui_spec.read_only_to_fabric_world);

    let mut sup = OverlaySupervisor::start().expect("Swift OverlaySupervisor must start");
    sup.register_window("n16-mechanical-gui", "status", mapped.screen_w, mapped.screen_h)
        .expect("register mechanical GUI overlay");
    sup.set_frame(
        "n16-mechanical-gui",
        mapped.screen_x,
        mapped.screen_y,
        mapped.screen_w,
        mapped.screen_h,
    )
    .expect("position mechanical GUI overlay");
    assert!(sup.heartbeat().expect("overlay heartbeat"));

    // N-19: Topology epoch bump + NeoForge crash & recovery
    reg.bump_topology_epoch(2);
    assert_eq!(reg.active_client_count(), 0);
    let _ = neoforge.child.kill();
    let _ = neoforge.child.wait();
    let mut neoforge_restarted = spawn_visual_jvm(
        &java_bin,
        &agent_jar,
        &sock_path,
        &work,
        LoaderKind::NeoForge,
        session,
        &listener,
    );
    reg.bind_client(DiscoveredClientProcess {
        loader: LoaderKind::NeoForge,
        pid: neoforge_restarted.pid,
        pid_version: neoforge_restarted.pid_version,
        process_start_time_ns: neoforge_restarted.start_time_ns,
        window_id: Some(9002),
        identity: VisualRuntimeIdentity {
            session_id: session.to_owned(),
            state_version: 2,
            topology_epoch: 2,
            world_epoch: 1,
        },
    })
    .expect("rebind restarted NeoForge");

    let cleanup = sup.cleanup_all_with_report();
    assert!(cleanup.ipc_ok);

    for jvm in [&mut fabric, &mut neoforge_restarted, &mut forge] {
        send_line(&mut jvm.writer, r#"{"kind":"cmd_shutdown"}"#);
        let bye = read_line(&mut jvm.reader);
        assert_eq!(bye["kind"], "agent_shutdown");
        assert!(jvm.child.wait().unwrap().success());
    }

    // N-20: Headless 3-JVM + Swift Overlay verified, real graphical Minecraft client window still pending
    let readiness = StageNCertificationReadiness {
        client_verified: true,
        world_visual_verified: true,
        render_verified: true,
        gui_integration_verified: true,
        recovery_verified: true,
        real_graphical_client_evidence: false,
    };
    assert!(!readiness.visual_runtime_verified(false, false, false));

    println!(
        "[N1_N19_VISUAL_E2E] fabric_pid={} neoforge_restarted_pid={} forge_pid={} gui_screen=create:mechanical_press retina_scale=2.0 visual_runtime_verified=false(awaiting_full_mc_window)",
        fabric.pid, neoforge_restarted.pid, forge.pid
    );
    let _ = std::fs::remove_dir_all(&work);
}
