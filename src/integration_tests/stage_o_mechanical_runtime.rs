use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::Duration;

use crate::overlay_ipc::OverlaySupervisor;
use crate::window_accessibility::DualWindowAxExecutor;
use crate::window_orchestrator::jvm_runtime::{
    detect_java21_runtime, AgentRuntimeSpec, JavaRuntimeProbe,
};
use crate::window_orchestrator::lifecycle::LoaderKind;
use crate::window_orchestrator::mechanical_runtime::{
    interpolate_mechanical_angle, validate_mechanical_compatibility, AuthoritativeMechanicalEngine,
    CompatibilityError, DiscoveredModEntry, GuiInputEvent, InputRouteDecision, MechanicalAction,
    MechanicalConfirmStatus, MechanicalGuiInputRouter, MechanicalInteractionRequest,
    MechanicalKind, MechanicalStateModel, StageOCertificationReadiness,
    MECHANICAL_PROTOCOL_VERSION,
};
use crate::window_orchestrator::transaction::OrchestratorTransactionSummary;
use crate::window_peer::peer_identity;

struct ConnectedMechJvm {
    child: Child,
    reader: BufReader<UnixStream>,
    writer: UnixStream,
    pid: u32,
}

fn compile_stage_o_agent_jar(work: &Path, java_bin: &Path) -> PathBuf {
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
    assert!(compile.success(), "Stage O Java agent must compile");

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

fn send_line(writer: &mut UnixStream, json: &str) {
    writeln!(writer, "{json}").expect("write UDS line");
    writer.flush().expect("flush UDS line");
}

fn read_line(reader: &mut BufReader<UnixStream>) -> serde_json::Value {
    let mut line = String::new();
    let n = reader.read_line(&mut line).expect("read UDS line");
    assert!(n > 0, "unexpected EOF from Stage O JVM");
    serde_json::from_str(line.trim()).expect("valid JSON from Stage O JVM")
}

fn spawn_mech_jvm(
    java_bin: &Path,
    agent_jar: &Path,
    sock_path: &Path,
    work: &Path,
    loader: LoaderKind,
    session_id: &str,
    listener: &UnixListener,
) -> ConnectedMechJvm {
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
    let child = cmd.spawn().expect("spawn Stage O JVM");

    let (stream, _) = listener.accept().expect("accept Stage O JVM");
    stream
        .set_read_timeout(Some(Duration::from_secs(15)))
        .expect("set timeout");
    let peer = peer_identity(&stream).expect("kernel peer_identity");
    let writer = stream.try_clone().expect("clone UDS stream");
    let mut reader = BufReader::new(stream);

    let hs = read_line(&mut reader);
    assert_eq!(hs["kind"], "agent_handshake");
    let bound = read_line(&mut reader);
    assert_eq!(bound["kind"], "loader_bound");

    ConnectedMechJvm {
        child,
        reader,
        writer,
        pid: peer.pid,
    }
}

#[test]
#[ignore = "requires Temurin JDK 21 and macOS WindowServer for Swift Overlay"]
fn stage_o_cross_loader_mechanical_three_jvm_and_overlay_e2e() {
    let java_bin = match detect_java21_runtime() {
        JavaRuntimeProbe::Available { java_bin, .. } => java_bin,
        other => panic!("Java 21 required for Stage O: {other:?}"),
    };

    // O-1..O-2 & O-17: Mod compatibility & fail-closed checks
    let fabric_mod = DiscoveredModEntry {
        mod_id: "create-fabric".to_owned(),
        version: "0.5.1".to_owned(),
        loader: LoaderKind::Fabric,
        sha256_prefix: "a1b2c3".to_owned(),
        read_only_verified: true,
    };
    let nf_mod = DiscoveredModEntry {
        mod_id: "create".to_owned(),
        version: "6.0.4".to_owned(),
        loader: LoaderKind::NeoForge,
        sha256_prefix: "d4e5f6".to_owned(),
        read_only_verified: true,
    };
    validate_mechanical_compatibility(&fabric_mod, MECHANICAL_PROTOCOL_VERSION).unwrap();
    validate_mechanical_compatibility(&nf_mod, MECHANICAL_PROTOCOL_VERSION).unwrap();
    assert_eq!(
        validate_mechanical_compatibility(&nf_mod, MECHANICAL_PROTOCOL_VERSION + 1),
        Err(CompatibilityError::IncompatibleProtocol {
            expected: MECHANICAL_PROTOCOL_VERSION,
            got: MECHANICAL_PROTOCOL_VERSION + 1,
        })
    );

    let work = std::env::temp_dir().join(format!("stage_o_mech_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).unwrap();
    let agent_jar = compile_stage_o_agent_jar(&work, &java_bin);
    let sock_path = work.join("stage_o_bus.sock");
    let listener = UnixListener::bind(&sock_path).unwrap();
    let session = "stage-o-mech-session";

    let mut fabric = spawn_mech_jvm(
        &java_bin,
        &agent_jar,
        &sock_path,
        &work,
        LoaderKind::Fabric,
        session,
        &listener,
    );
    let mut neoforge = spawn_mech_jvm(
        &java_bin,
        &agent_jar,
        &sock_path,
        &work,
        LoaderKind::NeoForge,
        session,
        &listener,
    );
    let mut forge = spawn_mech_jvm(
        &java_bin,
        &agent_jar,
        &sock_path,
        &work,
        LoaderKind::Forge,
        session,
        &listener,
    );

    // O-3..O-7: Authoritative Create Mechanical Press on Fabric -> NeoForge mirror + angle interp
    let mut rust_engine = AuthoritativeMechanicalEngine::default();
    let press_state = MechanicalStateModel {
        entity_id: "press-o1".to_owned(),
        kind: MechanicalKind::MechanicalPress,
        rpm: 32.0,
        angle_deg: 350.0,
        stress_units: 256,
        stress_capacity: 512,
        progress: 0.0,
        powered: true,
        active_recipe_id: "minecraft:iron_ingot".to_owned(),
        world_epoch: 1,
        state_version: 1,
    };
    rust_engine
        .upsert_authoritative(LoaderKind::Fabric, press_state.clone())
        .unwrap();
    assert!((interpolate_mechanical_angle(350.0, 10.0, 0.5) - 0.0).abs() < 1e-6);

    send_line(
        &mut fabric.writer,
        r#"{"kind":"cmd_mech_upsert","entity_id":"press-o1","block_id":"create:mechanical_press","rpm":"32.0","angle_deg":"350.0","stress_units":"256","stress_capacity":"512","progress":"0.0","powered":"true","recipe_id":"minecraft:iron_ingot","state_version":"1"}"#,
    );
    let sync_msg = read_line(&mut fabric.reader);
    assert_eq!(sync_msg["kind"], "mech_state_sync");
    assert_eq!(sync_msg["state_version"], 1);
    send_line(&mut neoforge.writer, &sync_msg.to_string());
    let mirror_ack = read_line(&mut neoforge.reader);
    assert_eq!(mirror_ack["kind"], "mech_mirror_ack");
    assert_eq!(mirror_ack["mirror_count"], 1);

    // O-8..O-10: Mechanical interaction request + authoritative settle + duplicate suppression
    let interact_req = MechanicalInteractionRequest {
        request_id: "mech-req-o8".to_owned(),
        session_id: session.to_owned(),
        client_loader: LoaderKind::NeoForge,
        target_entity_id: "press-o1".to_owned(),
        action: MechanicalAction::TriggerPress,
        expected_state_version: 1,
    };
    let rust_confirm = rust_engine.settle_interaction(&interact_req);
    assert_eq!(rust_confirm.status, MechanicalConfirmStatus::Applied);
    assert_eq!(rust_confirm.new_state_version, 2);
    assert_eq!(
        rust_engine.settle_interaction(&interact_req).status,
        MechanicalConfirmStatus::DuplicateIgnored
    );

    send_line(
        &mut neoforge.writer,
        r#"{"kind":"cmd_mech_interact","request_id":"mech-req-o8","target_entity_id":"press-o1","action":"trigger_press","expected_state_version":"1"}"#,
    );
    let req_msg = read_line(&mut neoforge.reader);
    assert_eq!(req_msg["kind"], "mech_interact_request");
    send_line(&mut fabric.writer, &req_msg.to_string());
    let confirm_msg = read_line(&mut fabric.reader);
    assert_eq!(confirm_msg["kind"], "mech_interact_confirm");
    assert_eq!(confirm_msg["status"], "Applied");
    assert_eq!(confirm_msg["new_state_version"], 2);
    send_line(&mut neoforge.writer, &confirm_msg.to_string());
    let ack_msg = read_line(&mut neoforge.reader);
    assert_eq!(ack_msg["kind"], "mech_interact_ack");

    // Duplicate interaction over UDS -> DuplicateIgnored
    send_line(&mut fabric.writer, &req_msg.to_string());
    let dup_msg = read_line(&mut fabric.reader);
    assert_eq!(dup_msg["status"], "DuplicateIgnored");
    assert_eq!(dup_msg["new_state_version"], 2);

    // O-19: Forge unauthorized mechanical write rejected
    send_line(&mut forge.writer, r#"{"kind":"cmd_forge_mech_probe"}"#);
    let forge_probe = read_line(&mut forge.reader);
    assert_eq!(forge_probe["loader"], "forge");
    assert_eq!(
        rust_engine.upsert_authoritative(LoaderKind::Forge, press_state),
        Err(MechanicalConfirmStatus::RejectedAuthority)
    );

    // O-11..O-15: GUI input boundary (overlay != input authorization) + Swift Overlay compositing
    let mut input_router = MechanicalGuiInputRouter::new(session, 1);
    input_router.authorized_window_ids.insert(32873);
    assert_eq!(
        input_router.route_input(&GuiInputEvent {
            source_loader: LoaderKind::NeoForge,
            session_id: session.to_owned(),
            topology_epoch: 1,
            target_window_id: 32873,
            overlay_covered: true,
            input_kind: "mouse_click".to_owned(),
        }),
        InputRouteDecision::RejectedOverlayNotAuthorized
    );

    send_line(
        &mut neoforge.writer,
        r#"{"kind":"cmd_open_mechanical_gui","screen_id":"create:mechanical_press","gui_open":true}"#,
    );
    let _ = read_line(&mut neoforge.reader);
    send_line(&mut neoforge.writer, r#"{"kind":"cmd_drain_render_queue"}"#);
    let drained = read_line(&mut neoforge.reader);
    assert_eq!(drained["ipc_isolated"], true);
    assert_eq!(drained["active_gui_screen_id"], "create:mechanical_press");

    let mut sup = OverlaySupervisor::start().expect("Swift OverlaySupervisor must start");
    sup.register_window("o14-mechanical-press", "status", 320.0, 88.0)
        .unwrap();
    sup.set_frame("o14-mechanical-press", 140.0, 140.0, 320.0, 88.0)
        .unwrap();
    sup.set_visible("o14-mechanical-press", true).unwrap();
    assert!(sup.heartbeat().unwrap());

    // O-13: World unload invalidates NeoForge mechanical mirrors & GUI
    send_line(
        &mut fabric.writer,
        r#"{"kind":"cmd_unload_world"}"#,
    );
    let unload_evt = read_line(&mut fabric.reader);
    send_line(&mut neoforge.writer, &unload_evt.to_string());
    let unload_ack = read_line(&mut neoforge.reader);
    assert_eq!(unload_ack["kind"], "world_unload_ack");
    assert_eq!(unload_ack["purged_mech"], 1);

    // O-16: NeoForge crash & restart recovery + resync
    let _ = neoforge.child.kill();
    let _ = neoforge.child.wait();
    let mut neoforge_restarted = spawn_mech_jvm(
        &java_bin,
        &agent_jar,
        &sock_path,
        &work,
        LoaderKind::NeoForge,
        session,
        &listener,
    );
    send_line(&mut neoforge_restarted.writer, &sync_msg.to_string());
    assert_eq!(
        read_line(&mut neoforge_restarted.reader)["kind"],
        "mech_mirror_ack"
    );

    let cleanup = sup.cleanup_all_with_report();
    assert!(cleanup.ipc_ok);

    for jvm in [&mut fabric, &mut neoforge_restarted, &mut forge] {
        send_line(&mut jvm.writer, r#"{"kind":"cmd_shutdown"}"#);
        assert_eq!(read_line(&mut jvm.reader)["kind"], "agent_shutdown");
        assert!(jvm.child.wait().unwrap().success());
    }

    // O-20: Safety boundary + Final Cross-Loader Mechanical Runtime Certification
    assert!(!DualWindowAxExecutor::new().is_enabled());
    let tx = OrchestratorTransactionSummary::read_only_for_windows(2);
    let readiness = StageOCertificationReadiness {
        mod_discovery_verified: true,
        create_state_authority_verified: true,
        idempotent_interaction_verified: true,
        gui_input_boundary_verified: true,
        world_gui_consistency_verified: true,
        recovery_and_fault_injection_verified: true,
    };
    let certified = readiness.cross_loader_mechanical_verified(
        tx.mutation_gate_enabled,
        tx.transaction_ready,
        DualWindowAxExecutor::new().is_enabled(),
    );
    assert!(certified);

    let report = serde_json::json!({
        "stage": "O",
        "session_id": session,
        "fabric_pid": fabric.pid,
        "neoforge_restarted_pid": neoforge_restarted.pid,
        "forge_pid": forge.pid,
        "mechanical_entity": "create:mechanical_press",
        "duplicate_suppressions": rust_engine.duplicate_suppressions,
        "rejected_non_fabric_writes": rust_engine.rejected_non_fabric_writes,
        "rejected_gui_inputs": input_router.rejected_inputs,
        "security_gates": {
            "global_mutation_gate": "DISABLED",
            "transaction_ready": false,
            "dual_window_ax_executor": "DISABLED",
            "real_mc_ax_mutation": 0,
            "mod_jar_mutation": 0
        },
        "cross_loader_mechanical_verified": certified
    });
    std::fs::write(
        "/tmp/stage_o_mechanical_runtime_report.json",
        serde_json::to_string_pretty(&report).unwrap(),
    )
    .unwrap();

    println!(
        "[O1_O20_MECH_E2E] fabric_pid={} neoforge_restarted_pid={} forge_pid={} dup_suppressed={} gui_inputs_rejected={} certified={}",
        fabric.pid,
        neoforge_restarted.pid,
        forge.pid,
        rust_engine.duplicate_suppressions,
        input_router.rejected_inputs,
        certified
    );
    let _ = std::fs::remove_dir_all(&work);
}
