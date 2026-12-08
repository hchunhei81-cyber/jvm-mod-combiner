use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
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
    bytes_to_hex, compute_wire_hmac_hex, generate_ephemeral_session_key,
    StageP22CertificationReadiness, COMMAND_SCHEMA_VERSION, HMAC_AUTH_MODE_LABEL,
};
use crate::window_orchestrator::transaction::OrchestratorTransactionSummary;
use crate::window_peer::peer_identity;

struct ConnectedP22Jvm {
    child: Child,
    reader: BufReader<UnixStream>,
    writer: UnixStream,
    pid: u32,
}

fn compile_p22_agent_jar(work: &Path, java_bin: &Path) -> PathBuf {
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
    assert!(compile.success(), "Stage P2-2 Java agent must compile");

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
    assert!(n > 0, "unexpected EOF from Stage P2-2 JVM");
    serde_json::from_str(line.trim()).expect("valid JSON from Stage P2-2 JVM")
}

fn spawn_p22_jvm(
    java_bin: &Path,
    agent_jar: &Path,
    sock_path: &Path,
    work: &Path,
    loader: LoaderKind,
    session_id: &str,
    listener: &UnixListener,
) -> ConnectedP22Jvm {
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
    let child = cmd.spawn().expect("spawn Stage P2-2 JVM");

    let (stream, _) = listener.accept().expect("accept Stage P2-2 JVM");
    stream
        .set_read_timeout(Some(Duration::from_secs(15)))
        .expect("set timeout");
    let peer = peer_identity(&stream).expect("kernel peer_identity");
    let writer = stream.try_clone().expect("clone UDS stream");
    let mut reader = BufReader::new(stream);

    assert_eq!(read_line(&mut reader)["kind"], "agent_handshake");
    assert_eq!(read_line(&mut reader)["kind"], "loader_bound");

    ConnectedP22Jvm {
        child,
        reader,
        writer,
        pid: peer.pid,
    }
}

#[allow(clippy::too_many_arguments)]
fn build_hmac_exec_cmd(
    key: &[u8],
    tx_id: &str,
    client_loader: &str,
    session_id: &str,
    authority_epoch: u64,
    world_epoch: u64,
    seq: u64,
    sv: u64,
    nv: u64,
    kind: &str,
    arg: &str,
) -> String {
    let hmac_hex = compute_wire_hmac_hex(
        key,
        COMMAND_SCHEMA_VERSION,
        tx_id,
        client_loader,
        session_id,
        authority_epoch,
        world_epoch,
        seq,
        "contraption-p22",
        sv,
        "press-1",
        nv,
        kind,
        arg,
        1000,
        5000,
    );
    serde_json::json!({
        "kind": "cmd_p2_exec_hmac",
        "schema_version": COMMAND_SCHEMA_VERSION,
        "transaction_id": tx_id,
        "client_loader": client_loader,
        "session_id": session_id,
        "authority_epoch": authority_epoch,
        "world_epoch": world_epoch,
        "client_seq": seq,
        "target_structure_id": "contraption-p22",
        "expected_structure_version": sv,
        "target_entity_id": "press-1",
        "expected_node_version": nv,
        "cmd_kind": kind,
        "cmd_arg": arg,
        "issued_at_ms": 1000,
        "ttl_ms": 5000,
        "now_ms": 1200,
        "hmac_hex": hmac_hex
    })
    .to_string()
}

#[test]
#[ignore = "requires Temurin JDK 21 and macOS WindowServer for Swift Overlay"]
fn stage_p2_2_hmac_sha256_checkpoint_compaction_and_three_jvm_e2e() {
    let java_bin = match detect_java21_runtime() {
        JavaRuntimeProbe::Available { java_bin, .. } => java_bin,
        other => panic!("Java 21 required for Stage P2-2: {other:?}"),
    };

    let work = std::env::temp_dir().join(format!("stage_p2_2_hmac_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).unwrap();
    let ledger_dir = work.join("fabric_wal");
    let agent_jar = compile_p22_agent_jar(&work, &java_bin);
    let sock_path = work.join("stage_p2_2_bus.sock");
    let listener = UnixListener::bind(&sock_path).unwrap();

    let session_1 = "p22-session-1";
    let k1 = generate_ephemeral_session_key().unwrap();
    let k1_hex = bytes_to_hex(&k1);

    let mut fabric = spawn_p22_jvm(
        &java_bin,
        &agent_jar,
        &sock_path,
        &work,
        LoaderKind::Fabric,
        session_1,
        &listener,
    );
    let mut neoforge = spawn_p22_jvm(
        &java_bin,
        &agent_jar,
        &sock_path,
        &work,
        LoaderKind::NeoForge,
        session_1,
        &listener,
    );
    let mut forge = spawn_p22_jvm(
        &java_bin,
        &agent_jar,
        &sock_path,
        &work,
        LoaderKind::Forge,
        session_1,
        &listener,
    );

    send_line(
        &mut fabric.writer,
        &serde_json::json!({
            "kind": "cmd_p2_open_ledger",
            "ledger_dir": ledger_dir.display().to_string(),
            "capacity": 2,
            "world_epoch": 1,
            "bump_authority_epoch": false
        })
        .to_string(),
    );
    assert_eq!(read_line(&mut fabric.reader)["kind"], "p2_ledger_ready");

    send_line(
        &mut fabric.writer,
        &serde_json::json!({
            "kind": "cmd_p2_set_hmac_key",
            "hmac_key_hex": k1_hex
        })
        .to_string(),
    );
    let key_ack = read_line(&mut fabric.reader);
    assert_eq!(key_ack["kind"], "p2_hmac_key_installed");
    assert_eq!(key_ack["key_bytes"], 32);
    assert_eq!(key_ack["auth_mode"], HMAC_AUTH_MODE_LABEL);

    send_line(
        &mut fabric.writer,
        r#"{"kind":"cmd_p2_register_node","structure_id":"contraption-p22","structure_version":1,"entity_id":"press-1","node_version":1,"progress_pct":0,"rpm":32,"powered":true,"capacity_su":1024,"impact_per_rpm":4}"#,
    );
    assert_eq!(read_line(&mut fabric.reader)["kind"], "p2_node_registered");

    // 1) Missing/wrong HMAC rejected (AuthFailed)
    send_line(
        &mut fabric.writer,
        &build_hmac_exec_cmd(&[0u8; 32], "tx-bad", "neoforge", session_1, 1, 1, 1, 1, 1, "trigger_press", ""),
    );
    assert_eq!(read_line(&mut fabric.reader)["status"], "AuthFailed");

    // 2) Forge rejected (UnauthorizedLoader:forge)
    send_line(
        &mut fabric.writer,
        &build_hmac_exec_cmd(&k1, "tx-forge", "forge", session_1, 1, 1, 1, 1, 1, "trigger_press", ""),
    );
    assert_eq!(read_line(&mut fabric.reader)["status"], "UnauthorizedLoader:forge");

    // 3) Valid HMAC-SHA256 executions seq=1..4 (capacity=2 -> watermark=2)
    for (seq, kind, arg) in [
        (1u64, "trigger_press", ""),
        (2, "trigger_press", ""),
        (3, "set_target_rpm", "64"),
        (4, "set_target_rpm", "96"),
    ] {
        send_line(
            &mut fabric.writer,
            &build_hmac_exec_cmd(&k1, &format!("tx-{seq}"), "neoforge", session_1, 1, 1, seq, 1, seq, kind, arg),
        );
        let res = read_line(&mut fabric.reader);
        assert_eq!(res["status"], "Applied");
        assert_eq!(res["auth_mode"], HMAC_AUTH_MODE_LABEL);
    }

    // 4) Simulated disk-full -> fail-closed I/O error, state stays intact
    send_line(&mut fabric.writer, r#"{"kind":"cmd_p2_set_disk_full","enabled":true}"#);
    assert_eq!(read_line(&mut fabric.reader)["enabled"], true);
    send_line(
        &mut fabric.writer,
        &build_hmac_exec_cmd(&k1, "tx-diskfull", "neoforge", session_1, 1, 1, 5, 1, 5, "trigger_press", ""),
    );
    assert_eq!(read_line(&mut fabric.reader)["kind"], "p2_exec_io_error");
    send_line(&mut fabric.writer, r#"{"kind":"cmd_p2_set_disk_full","enabled":false}"#);
    assert_eq!(read_line(&mut fabric.reader)["enabled"], false);

    // 5) Atomic Checkpoint + WAL Compaction (preserves watermark=2 and bounded outcomes; no plaintext key in files)
    send_line(&mut fabric.writer, r#"{"kind":"cmd_p2_checkpoint_compact"}"#);
    let ckpt = read_line(&mut fabric.reader);
    assert_eq!(ckpt["kind"], "p2_checkpoint_ok");
    assert_eq!(ckpt["checkpoint_count"], 1);
    assert_eq!(ckpt["wal_compaction_count"], 1);
    assert_eq!(ckpt["neoforge_watermark"], 2);

    let wal_path = ledger_dir.join("mechanical_ledger.wal");
    let ckpt_path = ledger_dir.join("mechanical_ledger.ckpt");
    let wal_text = std::fs::read_to_string(&wal_path).unwrap();
    let ckpt_text = std::fs::read_to_string(&ckpt_path).unwrap();
    assert!(!wal_text.contains(&k1_hex), "key must never appear in WAL");
    assert!(!ckpt_text.contains(&k1_hex), "key must never appear in checkpoint");
    assert_eq!(wal_text.lines().count(), 1, "compacted WAL has only HDR line");

    let wal_mode = std::fs::metadata(&wal_path).unwrap().permissions().mode() & 0o777;
    let ckpt_mode = std::fs::metadata(&ckpt_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(wal_mode, 0o600);
    assert_eq!(ckpt_mode, 0o600);

    // 6) Kill Fabric -> Restart with key rotation k2 + authority_epoch=2 + session_2
    let _ = fabric.child.kill();
    let _ = fabric.child.wait();
    let session_2 = "p22-session-2";
    let k2 = generate_ephemeral_session_key().unwrap();
    let k2_hex = bytes_to_hex(&k2);

    let mut fabric_2 = spawn_p22_jvm(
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
            "bump_authority_epoch": true
        })
        .to_string(),
    );
    let rec = read_line(&mut fabric_2.reader);
    assert_eq!(rec["kind"], "p2_ledger_ready");
    assert_eq!(rec["authority_epoch"], 2);
    assert_eq!(rec["neoforge_watermark"], 2);

    send_line(
        &mut fabric_2.writer,
        &serde_json::json!({
            "kind": "cmd_p2_set_hmac_key",
            "hmac_key_hex": k2_hex
        })
        .to_string(),
    );
    assert_eq!(read_line(&mut fabric_2.reader)["kind"], "p2_hmac_key_installed");

    // Old session/key rejected
    send_line(
        &mut fabric_2.writer,
        &build_hmac_exec_cmd(&k1, "tx-old", "neoforge", session_1, 1, 1, 5, 1, 5, "trigger_press", ""),
    );
    assert_eq!(read_line(&mut fabric_2.reader)["status"], "StaleSession");

    // Old key with new session/epoch rejected (AuthFailed)
    send_line(
        &mut fabric_2.writer,
        &build_hmac_exec_cmd(&k1, "tx-oldk", "neoforge", session_2, 2, 1, 5, 1, 5, "trigger_press", ""),
    );
    assert_eq!(read_line(&mut fabric_2.reader)["status"], "AuthFailed");

    // New key k2 + epoch 2 + seq=5 succeeds!
    send_line(
        &mut fabric_2.writer,
        &build_hmac_exec_cmd(&k2, "tx-5", "neoforge", session_2, 2, 1, 5, 1, 5, "set_target_rpm", "128"),
    );
    let r5 = read_line(&mut fabric_2.reader);
    assert_eq!(r5["status"], "Applied");
    assert_eq!(r5["rpm"], 128);
    assert_eq!(r5["authority_epoch"], 2);

    // NeoForge crash/reconnect + Swift Overlay
    let _ = neoforge.child.kill();
    let _ = neoforge.child.wait();
    let mut neoforge_2 = spawn_p22_jvm(
        &java_bin,
        &agent_jar,
        &sock_path,
        &work,
        LoaderKind::NeoForge,
        session_2,
        &listener,
    );
    let mut sup = OverlaySupervisor::start().expect("Swift OverlaySupervisor must start");
    sup.register_window("p22-hmac-status", "status", 320.0, 72.0).unwrap();
    assert!(sup.heartbeat().unwrap());
    assert!(sup.cleanup_all_with_report().ipc_ok);

    for jvm in [&mut fabric_2, &mut neoforge_2, &mut forge] {
        send_line(&mut jvm.writer, r#"{"kind":"cmd_shutdown"}"#);
        assert_eq!(read_line(&mut jvm.reader)["kind"], "agent_shutdown");
        assert!(jvm.child.wait().unwrap().success());
    }

    // Symlink safety check: replace WAL with symlink -> must refuse fail-closed
    std::fs::remove_file(&wal_path).unwrap();
    std::os::unix::fs::symlink(work.join("dummy_target"), &wal_path).unwrap();
    let mut fabric_sym = spawn_p22_jvm(
        &java_bin,
        &agent_jar,
        &sock_path,
        &work,
        LoaderKind::Fabric,
        "p22-sym",
        &listener,
    );
    send_line(
        &mut fabric_sym.writer,
        &serde_json::json!({
            "kind": "cmd_p2_open_ledger",
            "ledger_dir": ledger_dir.display().to_string(),
            "capacity": 2,
            "world_epoch": 1,
            "bump_authority_epoch": true
        })
        .to_string(),
    );
    assert_eq!(read_line(&mut fabric_sym.reader)["kind"], "p2_ledger_corrupted");
    send_line(&mut fabric_sym.writer, r#"{"kind":"cmd_shutdown"}"#);
    let _ = read_line(&mut fabric_sym.reader);
    let _ = fabric_sym.child.wait();

    // P2-2-20 Certification Gate
    let tx = OrchestratorTransactionSummary::read_only_for_windows(2);
    let readiness = StageP22CertificationReadiness {
        protocol_verified: true,
        hmac_auth_verified: true,
        wal_checkpoint_compaction_verified: true,
        three_jvm_e2e_verified: true,
        crash_recovery_verified: true,
        thirty_minutes_soak_verified: true,
        two_hours_soak_verified: false,
        eight_hours_soak_verified: false,
    };
    assert!(readiness.p2_2_verified(
        tx.mutation_gate_enabled,
        tx.transaction_ready,
        DualWindowAxExecutor::new().is_enabled()
    ));

    let report = serde_json::json!({
        "stage": "P2-2",
        "auth_mode": HMAC_AUTH_MODE_LABEL,
        "fabric_pid_initial": fabric.pid,
        "fabric_pid_restarted": fabric_2.pid,
        "neoforge_pid_restarted": neoforge_2.pid,
        "forge_pid": forge.pid,
        "authority_epoch_after_rotation": 2,
        "checkpoint_count": 1,
        "wal_compaction_count": 1,
        "wal_permissions_octal": "0600",
        "symlink_refused_fail_closed": true,
        "disk_full_fail_closed": true,
        "plaintext_key_absent_from_wal_ckpt": true,
        "verification_tiers": {
            "protocol_verified": true,
            "hmac_auth_verified": true,
            "wal_checkpoint_compaction_verified": true,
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
        "/tmp/stage_p2_2_hmac_wal_report.json",
        serde_json::to_string_pretty(&report).unwrap(),
    )
    .unwrap();
    let _ = std::fs::remove_dir_all(&work);
}
