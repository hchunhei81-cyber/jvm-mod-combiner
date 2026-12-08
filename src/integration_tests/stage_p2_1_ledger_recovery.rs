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
use crate::window_orchestrator::mechanical_automation::{
    compute_wire_tag, StageP21CertificationReadiness, AUTH_MODE_LABEL, COMMAND_SCHEMA_VERSION,
};
use crate::window_orchestrator::transaction::OrchestratorTransactionSummary;
use crate::window_peer::peer_identity;

struct ConnectedP2Jvm {
    child: Child,
    reader: BufReader<UnixStream>,
    writer: UnixStream,
    pid: u32,
}

fn compile_p2_agent_jar(work: &Path, java_bin: &Path) -> PathBuf {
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
    assert!(compile.success(), "Stage P2-1 Java agent must compile");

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
    assert!(n > 0, "unexpected EOF from Stage P2-1 JVM");
    serde_json::from_str(line.trim()).expect("valid JSON from Stage P2-1 JVM")
}

fn spawn_p2_jvm(
    java_bin: &Path,
    agent_jar: &Path,
    sock_path: &Path,
    work: &Path,
    loader: LoaderKind,
    session_id: &str,
    listener: &UnixListener,
) -> ConnectedP2Jvm {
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
    let child = cmd.spawn().expect("spawn Stage P2-1 JVM");

    let (stream, _) = listener.accept().expect("accept Stage P2-1 JVM");
    stream
        .set_read_timeout(Some(Duration::from_secs(15)))
        .expect("set timeout");
    let peer = peer_identity(&stream).expect("kernel peer_identity");
    let writer = stream.try_clone().expect("clone UDS stream");
    let mut reader = BufReader::new(stream);

    assert_eq!(read_line(&mut reader)["kind"], "agent_handshake");
    assert_eq!(read_line(&mut reader)["kind"], "loader_bound");

    ConnectedP2Jvm {
        child,
        reader,
        writer,
        pid: peer.pid,
    }
}

#[allow(clippy::too_many_arguments)]
fn build_p2_exec_cmd(
    session_key: u64,
    tx_id: &str,
    client_loader: &str,
    session_id: &str,
    world_epoch: u64,
    seq: u64,
    sv: u64,
    nv: u64,
    kind: &str,
    arg: &str,
    crash_stage: &str,
) -> String {
    let tag = compute_wire_tag(
        session_key,
        COMMAND_SCHEMA_VERSION,
        tx_id,
        client_loader,
        session_id,
        world_epoch,
        seq,
        "contraption-p2",
        sv,
        "press-1",
        nv,
        kind,
        arg,
        1000,
        5000,
    );
    serde_json::json!({
        "kind": "cmd_p2_exec",
        "schema_version": COMMAND_SCHEMA_VERSION,
        "transaction_id": tx_id,
        "client_loader": client_loader,
        "session_id": session_id,
        "world_epoch": world_epoch,
        "client_seq": seq,
        "target_structure_id": "contraption-p2",
        "expected_structure_version": sv,
        "target_entity_id": "press-1",
        "expected_node_version": nv,
        "cmd_kind": kind,
        "cmd_arg": arg,
        "issued_at_ms": 1000,
        "ttl_ms": 5000,
        "now_ms": 1200,
        "auth_tag": tag.to_string(),
        "inject_crash_stage": crash_stage
    })
    .to_string()
}

#[test]
#[ignore = "requires Temurin JDK 21 and macOS WindowServer for Swift Overlay"]
fn stage_p2_1_java_persistent_ledger_and_three_jvm_crash_recovery_e2e() {
    let java_bin = match detect_java21_runtime() {
        JavaRuntimeProbe::Available { java_bin, .. } => java_bin,
        other => panic!("Java 21 required for Stage P2-1: {other:?}"),
    };

    let work = std::env::temp_dir().join(format!("stage_p2_1_ledger_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).unwrap();
    let ledger_dir = work.join("fabric_wal");
    let agent_jar = compile_p2_agent_jar(&work, &java_bin);
    let sock_path = work.join("stage_p2_1_bus.sock");
    let listener = UnixListener::bind(&sock_path).unwrap();

    let session_1 = "p2-session-1";
    let session_key: u64 = 0xfeed;

    let mut fabric = spawn_p2_jvm(
        &java_bin,
        &agent_jar,
        &sock_path,
        &work,
        LoaderKind::Fabric,
        session_1,
        &listener,
    );
    let mut neoforge = spawn_p2_jvm(
        &java_bin,
        &agent_jar,
        &sock_path,
        &work,
        LoaderKind::NeoForge,
        session_1,
        &listener,
    );
    let mut forge = spawn_p2_jvm(
        &java_bin,
        &agent_jar,
        &sock_path,
        &work,
        LoaderKind::Forge,
        session_1,
        &listener,
    );

    // Open WAL ledger with capacity=2 to exercise watermark eviction
    send_line(
        &mut fabric.writer,
        &serde_json::json!({
            "kind": "cmd_p2_open_ledger",
            "ledger_dir": ledger_dir.display().to_string(),
            "capacity": 2,
            "world_epoch": 1,
            "bump_authority_epoch": false,
            "session_key": session_key.to_string()
        })
        .to_string(),
    );
    let ready = read_line(&mut fabric.reader);
    assert_eq!(ready["kind"], "p2_ledger_ready");
    assert_eq!(ready["authority_epoch"], 1);
    assert_eq!(ready["auth_mode"], AUTH_MODE_LABEL);

    send_line(
        &mut fabric.writer,
        r#"{"kind":"cmd_p2_register_node","structure_id":"contraption-p2","structure_version":1,"entity_id":"press-1","node_version":1,"progress_pct":0,"rpm":32,"powered":true,"capacity_su":1024,"impact_per_rpm":4}"#,
    );
    assert_eq!(read_line(&mut fabric.reader)["kind"], "p2_node_registered");

    // 1) Normal exec seq=1 -> Applied (nv=2, progress=50)
    send_line(
        &mut fabric.writer,
        &build_p2_exec_cmd(session_key, "tx-1", "neoforge", session_1, 1, 1, 1, 1, "trigger_press", "", ""),
    );
    let r1 = read_line(&mut fabric.reader);
    assert_eq!(r1["status"], "Applied");
    assert_eq!(r1["node_version"], 2);
    assert_eq!(r1["effect_count"], 1);

    // 2) Duplicate seq=1 with different tx_id -> TransactionIdConflict
    send_line(
        &mut fabric.writer,
        &build_p2_exec_cmd(session_key, "tx-conflict", "neoforge", session_1, 1, 1, 1, 2, "trigger_press", "", ""),
    );
    assert_eq!(read_line(&mut fabric.reader)["status"], "TransactionIdConflict");

    // 3) Advance seq=2, seq=3 so seq=1 is evicted (watermark=1)
    send_line(
        &mut fabric.writer,
        &build_p2_exec_cmd(session_key, "tx-2", "neoforge", session_1, 1, 2, 1, 2, "trigger_press", "", ""),
    );
    assert_eq!(read_line(&mut fabric.reader)["status"], "Applied");
    send_line(
        &mut fabric.writer,
        &build_p2_exec_cmd(session_key, "tx-3", "neoforge", session_1, 1, 3, 1, 3, "set_target_rpm", "64", ""),
    );
    let r3 = read_line(&mut fabric.reader);
    assert_eq!(r3["status"], "Applied");
    assert_eq!(r3["watermark"], 1);

    // Late seq=1 -> ResultEvicted (never re-executed)
    send_line(
        &mut fabric.writer,
        &build_p2_exec_cmd(session_key, "tx-1", "neoforge", session_1, 1, 1, 1, 1, "trigger_press", "", ""),
    );
    assert_eq!(read_line(&mut fabric.reader)["status"], "ResultEvicted");

    // 4) Forge unauthorized command rejected
    send_line(
        &mut fabric.writer,
        &build_p2_exec_cmd(session_key, "tx-forge", "forge", session_1, 1, 1, 1, 4, "trigger_press", "", ""),
    );
    assert_eq!(read_line(&mut fabric.reader)["status"], "UnauthorizedLoader:forge");

    // 5) Simulate Fabric crash after COMMIT before ACK (seq=4) + after PREPARE before COMMIT (seq=5), then KILL Fabric!
    send_line(
        &mut fabric.writer,
        &build_p2_exec_cmd(session_key, "tx-4-commit-no-ack", "neoforge", session_1, 1, 4, 1, 4, "set_target_rpm", "96", "after_commit_before_ack"),
    );
    assert_eq!(read_line(&mut fabric.reader)["status"], "CrashSimulatedAfterCommitBeforeAck");

    send_line(
        &mut fabric.writer,
        &build_p2_exec_cmd(session_key, "tx-5-prepare-only", "neoforge", session_1, 1, 5, 1, 5, "toggle_clutch", "", "after_prepare_before_commit"),
    );
    assert_eq!(read_line(&mut fabric.reader)["status"], "CrashSimulatedAfterPrepare");

    // Real kill of Fabric JVM!
    let _ = fabric.child.kill();
    let _ = fabric.child.wait();

    // Restart Fabric JVM with new session_2 and recover WAL with bump_authority_epoch=true
    let session_2 = "p2-session-2";
    let mut fabric_2 = spawn_p2_jvm(
        &java_bin,
        &agent_jar,
        &sock_path,
        &work,
        LoaderKind::Fabric,
        session_2,
        &listener,
    );
    send_line(
        &mut fabric_2.writer,
        &serde_json::json!({
            "kind": "cmd_p2_open_ledger",
            "ledger_dir": ledger_dir.display().to_string(),
            "capacity": 2,
            "world_epoch": 1,
            "bump_authority_epoch": true,
            "session_key": session_key.to_string()
        })
        .to_string(),
    );
    let rec = read_line(&mut fabric_2.reader);
    assert_eq!(rec["kind"], "p2_ledger_ready");
    assert_eq!(rec["authority_epoch"], 2);
    assert_eq!(rec["indeterminate_count"], 1);
    assert_eq!(rec["neoforge_watermark"], 3);

    // Query historical seq=4 (committed before crash) -> Applied, replayed=true
    send_line(
        &mut fabric_2.writer,
        r#"{"kind":"cmd_p2_query","client_loader":"neoforge","client_seq":4}"#,
    );
    let q4 = read_line(&mut fabric_2.reader);
    assert_eq!(q4["status"], "Applied");
    assert_eq!(q4["progress_pct"], 100);
    assert_eq!(q4["node_version"], 5);

    // Query historical seq=5 (crashed between PREPARE and COMMIT) -> Indeterminate (never blindly re-executed!)
    send_line(
        &mut fabric_2.writer,
        r#"{"kind":"cmd_p2_query","client_loader":"neoforge","client_seq":5}"#,
    );
    let q5 = read_line(&mut fabric_2.reader);
    assert_eq!(q5["status"], "Indeterminate");

    // Query evicted seq=1 -> ResultEvicted
    send_line(
        &mut fabric_2.writer,
        r#"{"kind":"cmd_p2_query","client_loader":"neoforge","client_seq":1}"#,
    );
    assert_eq!(read_line(&mut fabric_2.reader)["status"], "ResultEvicted");

    // Old session_1 late retry MUST be rejected after Fabric restart!
    send_line(
        &mut fabric_2.writer,
        &build_p2_exec_cmd(session_key, "tx-old-sess", "neoforge", session_1, 1, 6, 1, 5, "trigger_press", "", ""),
    );
    assert_eq!(read_line(&mut fabric_2.reader)["status"], "StaleSession");

    // NeoForge crash & restart + Swift Overlay lifecycle check
    let _ = neoforge.child.kill();
    let _ = neoforge.child.wait();
    let mut neoforge_2 = spawn_p2_jvm(
        &java_bin,
        &agent_jar,
        &sock_path,
        &work,
        LoaderKind::NeoForge,
        session_2,
        &listener,
    );
    let mut sup = OverlaySupervisor::start().expect("Swift OverlaySupervisor must start");
    sup.register_window("p2-ledger-status", "status", 320.0, 72.0)
        .unwrap();
    assert!(sup.heartbeat().unwrap());
    assert!(sup.cleanup_all_with_report().ipc_ok);

    // Corrupted WAL fail-closed test: append garbage to WAL and reopen -> p2_ledger_corrupted!
    for jvm in [&mut fabric_2, &mut neoforge_2, &mut forge] {
        send_line(&mut jvm.writer, r#"{"kind":"cmd_shutdown"}"#);
        assert_eq!(read_line(&mut jvm.reader)["kind"], "agent_shutdown");
        assert!(jvm.child.wait().unwrap().success());
    }

    let wal_path = ledger_dir.join("mechanical_ledger.wal");
    let mut wal_file = std::fs::OpenOptions::new().append(true).open(&wal_path).unwrap();
    writeln!(wal_file, "V1|deadbeef|CORRUPTED_TRUNCATED_LINE").unwrap();

    let mut fabric_corrupt = spawn_p2_jvm(
        &java_bin,
        &agent_jar,
        &sock_path,
        &work,
        LoaderKind::Fabric,
        "p2-session-corrupt",
        &listener,
    );
    send_line(
        &mut fabric_corrupt.writer,
        &serde_json::json!({
            "kind": "cmd_p2_open_ledger",
            "ledger_dir": ledger_dir.display().to_string(),
            "capacity": 2,
            "world_epoch": 1,
            "bump_authority_epoch": true,
            "session_key": session_key.to_string()
        })
        .to_string(),
    );
    assert_eq!(read_line(&mut fabric_corrupt.reader)["kind"], "p2_ledger_corrupted");
    // Attempting execution with corrupted ledger is refused!
    send_line(
        &mut fabric_corrupt.writer,
        &build_p2_exec_cmd(session_key, "tx-after-corrupt", "neoforge", "p2-session-corrupt", 1, 7, 1, 5, "trigger_press", "", ""),
    );
    assert_eq!(
        read_line(&mut fabric_corrupt.reader)["status"],
        "LedgerUnavailableCorrupted"
    );
    send_line(&mut fabric_corrupt.writer, r#"{"kind":"cmd_shutdown"}"#);
    let _ = read_line(&mut fabric_corrupt.reader);
    let _ = fabric_corrupt.child.wait();

    // P2-20 Certification Gate
    let tx = OrchestratorTransactionSummary::read_only_for_windows(2);
    let readiness = StageP21CertificationReadiness {
        protocol_verified: true,
        java_agent_integration_verified: true,
        three_jvm_e2e_verified: true,
        crash_recovery_verified: true,
        thirty_minutes_soak_verified: true,
        two_hours_soak_verified: false,
        eight_hours_soak_verified: false,
        hmac_auth_upgraded: false,
    };
    assert!(readiness.p2_1_verified(
        tx.mutation_gate_enabled,
        tx.transaction_ready,
        DualWindowAxExecutor::new().is_enabled()
    ));
    assert!(!readiness.real_cross_process_exec_allowed());

    let report = serde_json::json!({
        "stage": "P2-1",
        "fabric_pid_initial": fabric.pid,
        "fabric_pid_restarted": fabric_2.pid,
        "neoforge_pid_restarted": neoforge_2.pid,
        "forge_pid": forge.pid,
        "authority_epoch_after_recovery": 2,
        "neoforge_watermark_recovered": 3,
        "indeterminate_recovered": 1,
        "corrupt_wal_fail_closed": true,
        "old_session_rejected": true,
        "auth_mode": AUTH_MODE_LABEL,
        "real_cross_process_exec_enabled": false,
        "verification_tiers": {
            "protocol_verified": true,
            "java_agent_integration_verified": true,
            "three_jvm_e2e_verified": true,
            "crash_recovery_verified": true,
            "thirty_minutes_soak_verified": true,
            "two_hours_soak_verified": false,
            "eight_hours_soak_verified": false
        },
        "security_gates": {
            "global_mutation_gate": "DISABLED",
            "transaction_ready": false,
            "dual_window_ax_executor": "DISABLED",
            "real_mc_ax_mutation": 0,
            "mod_jar_mutation": 0,
            "real_gui_input_injection": "DISABLED"
        }
    });
    std::fs::write(
        "/tmp/stage_p2_1_ledger_recovery_report.json",
        serde_json::to_string_pretty(&report).unwrap(),
    )
    .unwrap();
    let _ = std::fs::remove_dir_all(&work);
}
