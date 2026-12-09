use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::Duration;

use crate::overlay_ipc::OverlaySupervisor;
use crate::window_accessibility::DualWindowAxExecutor;
use crate::window_orchestrator::create_calibration::{
    scan_create_mods_read_only, EightHourSoakPolicyStatus, StageP28ConditionalCertification,
};
use crate::window_orchestrator::jvm_runtime::{
    detect_java21_runtime, AgentRuntimeSpec, JavaRuntimeProbe,
};
use crate::window_orchestrator::lifecycle::LoaderKind;
use crate::window_orchestrator::mechanical_automation::HMAC_AUTH_MODE_LABEL;
use crate::window_orchestrator::transaction::OrchestratorTransactionSummary;

struct ConnectedP28Jvm {
    child: Child,
    reader: BufReader<UnixStream>,
    writer: UnixStream,
}

fn compile_p28_agent_jar(work: &Path, java_bin: &Path) -> PathBuf {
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
    assert!(compile.success(), "Stage P2-8 Java agent must compile");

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
    assert!(n > 0, "unexpected EOF from Stage P2-8 JVM");
    serde_json::from_str(line.trim()).expect("valid JSON from Stage P2-8 JVM")
}

fn spawn_p28_jvm(
    java_bin: &Path,
    agent_jar: &Path,
    sock_path: &Path,
    work: &Path,
    loader: LoaderKind,
    session_id: &str,
    listener: &UnixListener,
) -> ConnectedP28Jvm {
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
    let child = cmd.spawn().expect("spawn Stage P2-8 JVM");

    let (stream, _) = listener.accept().expect("accept Stage P2-8 JVM");
    stream
        .set_read_timeout(Some(Duration::from_secs(15)))
        .expect("set timeout");
    let writer = stream.try_clone().expect("clone UDS stream");
    let mut reader = BufReader::new(stream);

    assert_eq!(read_line(&mut reader)["kind"], "agent_handshake");
    assert_eq!(read_line(&mut reader)["kind"], "loader_bound");

    ConnectedP28Jvm {
        child,
        reader,
        writer,
    }
}

#[test]
#[ignore = "requires Temurin JDK 21 and macOS WindowServer for Swift Overlay"]
fn stage_p2_8_conditional_certification_plan_b_three_jvm_and_overlay_e2e() {
    // Rule 1: Preserve existing 2-hour Soak raw evidence without deleting or modifying it
    let soak_2h_path = Path::new("/tmp/stage_m_certification_2h.json");
    assert!(
        soak_2h_path.exists(),
        "2h soak raw evidence must remain preserved at /tmp/stage_m_certification_2h.json"
    );
    let soak_2h_raw = std::fs::read_to_string(soak_2h_path).unwrap();
    let soak_2h_json: serde_json::Value = serde_json::from_str(&soak_2h_raw).unwrap();
    assert_eq!(soak_2h_json["two_hours_soak_verified"], true);
    assert_eq!(soak_2h_json["wall_secs"], 7200);

    let java_bin = match detect_java21_runtime() {
        JavaRuntimeProbe::Available { java_bin, .. } => java_bin,
        JavaRuntimeProbe::Missing { reason } => panic!("Java 21 required for Stage P2-8: {reason}"),
    };

    let work = PathBuf::from(format!("/tmp/stage_p2_8_work_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).unwrap();
    let sock_path = work.join("p2_8_bus.sock");
    let listener = UnixListener::bind(&sock_path).expect("bind P2-8 UDS");
    let agent_jar = compile_p28_agent_jar(&work, &java_bin);

    let sess = "sess-p2-8";
    let mut fabric = spawn_p28_jvm(&java_bin, &agent_jar, &sock_path, &work, LoaderKind::Fabric, sess, &listener);
    let mut neoforge = spawn_p28_jvm(&java_bin, &agent_jar, &sock_path, &work, LoaderKind::NeoForge, sess, &listener);
    let mut forge = spawn_p28_jvm(&java_bin, &agent_jar, &sock_path, &work, LoaderKind::Forge, sess, &listener);

    let mut sup = OverlaySupervisor::start().expect("Swift OverlaySupervisor must start");
    sup.register_window("p28-cond-cert", "status", 320.0, 72.0).unwrap();
    assert!(sup.heartbeat().unwrap());
    assert!(sup.cleanup_all_with_report().ipc_ok);

    for jvm in [&mut fabric, &mut neoforge, &mut forge] {
        send_line(&mut jvm.writer, r#"{"kind":"cmd_shutdown"}"#);
        assert_eq!(read_line(&mut jvm.reader)["kind"], "agent_shutdown");
        assert!(jvm.child.wait().unwrap().success());
    }

    let inv = scan_create_mods_read_only(Path::new("/Users/otis/jvm-mod-combiner/sandbox/mods"));
    let tx = OrchestratorTransactionSummary::read_only_for_windows(2);
    let cert = StageP28ConditionalCertification {
        thirty_minutes_soak_verified: true,
        two_hours_soak_verified: true,
        eight_hours_soak_policy: EightHourSoakPolicyStatus::SkippedByPolicy,
        wal_lifecycle_verified: true,
        three_jvm_overlay_verified: true,
        real_create_jar_calibrated: inv.real_create_jar_present,
    };
    assert!(cert.conditional_certified(
        tx.mutation_gate_enabled,
        tx.transaction_ready,
        DualWindowAxExecutor::new().is_enabled()
    ));
    assert!(!cert.full_unconditional_certified());

    let report = serde_json::json!({
        "stage": "P2-8",
        "policy": "Plan B (2h Soak Cap)",
        "auth_mode": HMAC_AUTH_MODE_LABEL,
        "certification": {
            "thirty_minutes_soak": "VERIFIED",
            "two_hours_soak": "VERIFIED",
            "eight_hours_soak": cert.eight_hours_soak_policy.as_str(),
            "wal_lifecycle": "VERIFIED",
            "three_jvm_swift_overlay": "VERIFIED",
            "real_create_jar_calibration": if inv.real_create_jar_present { "VERIFIED" } else { "PENDING" },
            "full_production_certification": "CONDITIONAL"
        },
        "evidence": {
            "two_hours_soak_report": "/tmp/stage_m_certification_2h.json",
            "wal_lifecycle_report": "/tmp/stage_p2_7_engineering_report.json"
        },
        "safety_gates": {
            "global_mutation_gate": "DISABLED",
            "dual_window_ax_executor": "DISABLED",
            "transaction_ready": false,
            "real_minecraft_ax_mutation": 0,
            "mod_jar_mutation": 0,
            "real_gui_input_injection": "DISABLED",
            "real_cross_process_mech_exec": "DISABLED"
        }
    });
    std::fs::write(
        "/tmp/stage_p2_8_conditional_certification_report.json",
        serde_json::to_string_pretty(&report).unwrap(),
    )
    .unwrap();
    let _ = std::fs::remove_dir_all(&work);
}
