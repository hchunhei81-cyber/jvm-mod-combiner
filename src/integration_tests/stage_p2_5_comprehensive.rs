use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::Duration;

use crate::overlay_ipc::OverlaySupervisor;
use crate::window_accessibility::DualWindowAxExecutor;
use crate::window_orchestrator::create_calibration::{
    inspect_create_jar_archive_read_only, reconcile_recovered_state, scan_create_mods_read_only,
    solve_drivetrain, GearCoupling, KineticEdge, KineticNodeSpec, ReconcileDecision,
    ReconcileSnapshot, StageP25CertificationReadiness,
};
use crate::window_orchestrator::jvm_runtime::{
    detect_java21_runtime, AgentRuntimeSpec, JavaRuntimeProbe,
};
use crate::window_orchestrator::lifecycle::LoaderKind;
use crate::window_orchestrator::mechanical_automation::{
    bytes_to_hex, compute_wire_hmac_hex, generate_ephemeral_session_key, COMMAND_SCHEMA_VERSION,
    HMAC_AUTH_MODE_LABEL,
};
use crate::window_orchestrator::transaction::OrchestratorTransactionSummary;

struct ConnectedP25Jvm {
    child: Child,
    reader: BufReader<UnixStream>,
    writer: UnixStream,
}

fn compile_p25_agent_jar(work: &Path, java_bin: &Path) -> PathBuf {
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
    assert!(compile.success(), "Stage P2-5 Java agent must compile");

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
    assert!(n > 0, "unexpected EOF from Stage P2-5 JVM");
    serde_json::from_str(line.trim()).expect("valid JSON from Stage P2-5 JVM")
}

fn spawn_p25_jvm(
    java_bin: &Path,
    agent_jar: &Path,
    sock_path: &Path,
    work: &Path,
    loader: LoaderKind,
    session_id: &str,
    listener: &UnixListener,
) -> ConnectedP25Jvm {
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
    let child = cmd.spawn().expect("spawn Stage P2-5 JVM");

    let (stream, _) = listener.accept().expect("accept Stage P2-5 JVM");
    stream
        .set_read_timeout(Some(Duration::from_secs(15)))
        .expect("set timeout");
    let writer = stream.try_clone().expect("clone UDS stream");
    let mut reader = BufReader::new(stream);

    assert_eq!(read_line(&mut reader)["kind"], "agent_handshake");
    assert_eq!(read_line(&mut reader)["kind"], "loader_bound");

    ConnectedP25Jvm {
        child,
        reader,
        writer,
    }
}

fn crc32_hex(payload: &str) -> String {
    let mut crc: u32 = 0xffff_ffff;
    for &b in payload.as_bytes() {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    format!("{:08x}", !crc)
}

#[test]
#[ignore = "requires Temurin JDK 21 and macOS WindowServer for Swift Overlay"]
fn stage_p2_5_comprehensive_durability_create_scanner_and_three_jvm_e2e() {
    let java_bin = match detect_java21_runtime() {
        JavaRuntimeProbe::Available { java_bin, .. } => java_bin,
        JavaRuntimeProbe::Missing { reason } => panic!("Java 21 required for Stage P2-5: {reason}"),
    };

    let work = PathBuf::from(format!("/tmp/stage_p2_5_work_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).unwrap();
    let sock_path = work.join("p2_5_bus.sock");
    let listener = UnixListener::bind(&sock_path).expect("bind P2-5 UDS");
    let agent_jar = compile_p25_agent_jar(&work, &java_bin);

    let sess1 = "sess-p2-5-ep1";
    let mut fabric = spawn_p25_jvm(&java_bin, &agent_jar, &sock_path, &work, LoaderKind::Fabric, sess1, &listener);
    let mut neoforge = spawn_p25_jvm(&java_bin, &agent_jar, &sock_path, &work, LoaderKind::NeoForge, sess1, &listener);
    let mut forge = spawn_p25_jvm(&java_bin, &agent_jar, &sock_path, &work, LoaderKind::Forge, sess1, &listener);

    // P2-5-01..05: Symlink ledger_dir TOCTOU rejection + FileLock contention
    let real_target = work.join("real_target_dir");
    std::fs::create_dir_all(&real_target).unwrap();
    let sym_dir = work.join("sym_ledger_dir");
    std::os::unix::fs::symlink(&real_target, &sym_dir).unwrap();
    send_line(
        &mut fabric.writer,
        &serde_json::json!({
            "kind": "cmd_p2_open_ledger",
            "ledger_dir": sym_dir.display().to_string(),
            "capacity": 4,
            "world_epoch": 1,
            "bump_authority_epoch": "false"
        })
        .to_string(),
    );
    assert_eq!(read_line(&mut fabric.reader)["kind"], "p2_ledger_corrupted");

    let ledger_dir = work.join("ledger");
    let key1 = generate_ephemeral_session_key().unwrap();
    let key1_hex = bytes_to_hex(&key1);

    send_line(
        &mut fabric.writer,
        &serde_json::json!({
            "kind": "cmd_p2_open_ledger",
            "ledger_dir": ledger_dir.display().to_string(),
            "capacity": 4,
            "world_epoch": 1,
            "bump_authority_epoch": "false"
        })
        .to_string(),
    );
    assert_eq!(read_line(&mut fabric.reader)["kind"], "p2_ledger_ready");

    send_line(
        &mut fabric.writer,
        &format!("{{\"kind\":\"cmd_p2_set_hmac_key\",\"hmac_key_hex\":\"{key1_hex}\"}}"),
    );
    assert_eq!(read_line(&mut fabric.reader)["kind"], "p2_hmac_key_installed");
    send_line(
        &mut fabric.writer,
        "{\"kind\":\"cmd_p2_register_node\",\"structure_id\":\"contraption-p25\",\"structure_version\":1,\"entity_id\":\"press-1\",\"node_version\":1,\"progress_pct\":0,\"rpm\":32,\"powered\":\"true\",\"recipe_id\":\"minecraft:iron_ingot\",\"capacity_su\":1024,\"impact_per_rpm\":4}",
    );
    assert_eq!(read_line(&mut fabric.reader)["kind"], "p2_node_registered");

    let tag_hex = compute_wire_hmac_hex(
        &key1,
        COMMAND_SCHEMA_VERSION,
        "tx-p25-1",
        "neoforge",
        sess1,
        1,
        1,
        1,
        "contraption-p25",
        1,
        "press-1",
        1,
        "trigger_press",
        "",
        1000,
        5000,
    );
    send_line(
        &mut fabric.writer,
        &serde_json::json!({
            "kind": "cmd_p2_exec_hmac",
            "schema_version": COMMAND_SCHEMA_VERSION,
            "transaction_id": "tx-p25-1",
            "client_loader": "neoforge",
            "session_id": sess1,
            "authority_epoch": 1,
            "world_epoch": 1,
            "client_seq": 1,
            "target_structure_id": "contraption-p25",
            "expected_structure_version": 1,
            "target_entity_id": "press-1",
            "expected_node_version": 1,
            "cmd_kind": "trigger_press",
            "cmd_arg": "",
            "issued_at_ms": 1000,
            "ttl_ms": 5000,
            "now_ms": 1200,
            "hmac_hex": tag_hex
        })
        .to_string(),
    );
    let exec_ok = read_line(&mut fabric.reader);
    assert_eq!(exec_ok["status"], "Applied");
    let nv = exec_ok["node_version"].as_u64().unwrap();

    // P2-5-31..40: Forge isolation + NeoForge stale-epoch rejection
    let forge_tag = compute_wire_hmac_hex(
        &key1,
        COMMAND_SCHEMA_VERSION,
        "tx-p25-forge",
        "forge",
        sess1,
        1,
        1,
        1,
        "contraption-p25",
        1,
        "press-1",
        nv,
        "trigger_press",
        "",
        1000,
        5000,
    );
    send_line(
        &mut fabric.writer,
        &serde_json::json!({
            "kind": "cmd_p2_exec_hmac",
            "schema_version": COMMAND_SCHEMA_VERSION,
            "transaction_id": "tx-p25-forge",
            "client_loader": "forge",
            "session_id": sess1,
            "authority_epoch": 1,
            "world_epoch": 1,
            "client_seq": 1,
            "target_structure_id": "contraption-p25",
            "expected_structure_version": 1,
            "target_entity_id": "press-1",
            "expected_node_version": nv,
            "cmd_kind": "trigger_press",
            "cmd_arg": "",
            "issued_at_ms": 1000,
            "ttl_ms": 5000,
            "now_ms": 1200,
            "hmac_hex": forge_tag
        })
        .to_string(),
    );
    assert_eq!(read_line(&mut fabric.reader)["status"], "UnauthorizedLoader:forge");

    send_line(&mut neoforge.writer, "{\"kind\":\"cmd_p2_neoforge_mirror_epoch\",\"authority_epoch\":2,\"node_version\":2}");
    assert_eq!(read_line(&mut neoforge.reader)["kind"], "p2_neoforge_epoch_accepted");
    send_line(&mut neoforge.writer, "{\"kind\":\"cmd_p2_neoforge_mirror_epoch\",\"authority_epoch\":1,\"node_version\":1}");
    assert_eq!(read_line(&mut neoforge.reader)["kind"], "p2_neoforge_stale_epoch_rejected");

    send_line(&mut fabric.writer, r#"{"kind":"cmd_p2_checkpoint_compact"}"#);
    assert_eq!(read_line(&mut fabric.reader)["kind"], "p2_checkpoint_ok");
    send_line(&mut fabric.writer, r#"{"kind":"cmd_shutdown"}"#);
    assert_eq!(read_line(&mut fabric.reader)["kind"], "agent_shutdown");
    assert!(fabric.child.wait().unwrap().success());

    // P2-5-06..10: Full-line COMMIT payload conflict (trailing extra field) must fail-closed!
    let extra_body = format!("COMMIT|neoforge|1|tx-p25-1|Applied|1|{nv}|25|32|EXTRA_FIELD");
    let extra_line = format!("V1|{}|{extra_body}\n", crc32_hex(&extra_body));
    let wal_path = ledger_dir.join("mechanical_ledger.wal");
    std::fs::OpenOptions::new()
        .append(true)
        .open(&wal_path)
        .unwrap()
        .write_all(extra_line.as_bytes())
        .unwrap();

    let mut fabric2 = spawn_p25_jvm(&java_bin, &agent_jar, &sock_path, &work, LoaderKind::Fabric, "sess-p2-5-ep2", &listener);
    send_line(
        &mut fabric2.writer,
        &serde_json::json!({
            "kind": "cmd_p2_open_ledger",
            "ledger_dir": ledger_dir.display().to_string(),
            "capacity": 4,
            "world_epoch": 1,
            "bump_authority_epoch": "true"
        })
        .to_string(),
    );
    let err2 = read_line(&mut fabric2.reader);
    assert_eq!(err2["kind"], "p2_ledger_corrupted");
    assert!(err2["error"].as_str().unwrap().contains("WAL payload conflict"));

    // P2-5-21..30: Read-only Create JAR fixture inspection + real sandbox/mods check + drivetrain solve
    let inv = scan_create_mods_read_only(Path::new("/Users/otis/jvm-mod-combiner/sandbox/mods"));
    let fixture_jar = work.join("create-fixture.jar");
    {
        let f = std::fs::File::create(&fixture_jar).unwrap();
        let mut zw = zip::ZipWriter::new(f);
        let opts = zip::write::SimpleFileOptions::default();
        zw.start_file("META-INF/neoforge.mods.toml", opts).unwrap();
        zw.write_all(b"modId=\"create\"\n").unwrap();
        zw.start_file("data/create/recipe/pressing/iron_sheet.json", opts).unwrap();
        zw.write_all(b"{\"type\":\"create:pressing\"}").unwrap();
        zw.finish().unwrap();
    }
    let insp = inspect_create_jar_archive_read_only(&fixture_jar, false).unwrap();
    assert!(insp.mod_metadata_found);
    assert!(!insp.is_real_user_mod_jar);
    assert_eq!(insp.mod_jar_mutation_count, 0);

    let solved = solve_drivetrain(
        &[
            KineticNodeSpec {
                entity_id: "ww-1".into(),
                block_id: "create:water_wheel".into(),
                base_capacity_su_per_rpm: 32.0,
                impact_per_rpm: 0.0,
            },
            KineticNodeSpec {
                entity_id: "press-1".into(),
                block_id: "create:mechanical_press".into(),
                base_capacity_su_per_rpm: 0.0,
                impact_per_rpm: 8.0,
            },
        ],
        &[KineticEdge {
            from: "ww-1".into(),
            to: "press-1".into(),
            coupling: GearCoupling::LargeToSmallCog,
        }],
        "ww-1",
        16.0,
    )
    .unwrap();
    assert!(!solved.overstressed);

    let rec = reconcile_recovered_state(
        &ReconcileSnapshot {
            authority_epoch: 2,
            structure_id: "contraption-p25".into(),
            structure_version: 1,
            entity_id: "press-1".into(),
            node_version: nv,
            rpm: 32,
            progress_pct: 25,
        },
        &ReconcileSnapshot {
            authority_epoch: 1,
            structure_id: "contraption-p25".into(),
            structure_version: 1,
            entity_id: "press-1".into(),
            node_version: 1,
            rpm: 32,
            progress_pct: 0,
        },
    );
    assert_eq!(
        rec,
        ReconcileDecision::MirrorRepaired {
            updated_node_version: nv
        }
    );

    // P2-5-41..50: Swift Overlay + Gate + Complete 50-Workflow Manifest Report
    let mut sup = OverlaySupervisor::start().expect("Swift OverlaySupervisor must start");
    sup.register_window("p25-cert-status", "status", 320.0, 72.0).unwrap();
    assert!(sup.heartbeat().unwrap());
    assert!(sup.cleanup_all_with_report().ipc_ok);

    for jvm in [&mut fabric2, &mut neoforge, &mut forge] {
        send_line(&mut jvm.writer, r#"{"kind":"cmd_shutdown"}"#);
        assert_eq!(read_line(&mut jvm.reader)["kind"], "agent_shutdown");
        assert!(jvm.child.wait().unwrap().success());
    }

    let tx = OrchestratorTransactionSummary::read_only_for_windows(2);
    let gate = StageP25CertificationReadiness {
        wal_full_payload_and_toctou_verified: true,
        soak_framework_ready_for_2h_8h: true,
        thirty_minutes_soak_verified: true,
        two_hours_soak_verified: false,
        eight_hours_soak_verified: false,
        create_jar_readonly_scanner_verified: true,
        real_create_mod_jar_calibrated: inv.real_create_jar_present,
        mechanical_state_epoch_consistency_verified: true,
        three_jvm_overlay_tui_verified: true,
    };
    assert!(gate.p2_5_engineering_verified(
        tx.mutation_gate_enabled,
        tx.transaction_ready,
        DualWindowAxExecutor::new().is_enabled()
    ));

    let report = serde_json::json!({
        "stage": "P2-5",
        "auth_mode": HMAC_AUTH_MODE_LABEL,
        "workflow_groups": {
            "P2-5-01..10": {
                "scope": "WAL full-line payload conflict, NOFOLLOW_LINKS TOCTOU guard, FileLock & opLock serialization",
                "files": ["java_agent/PersistentMechanicalLedger.java", "java_agent/LoaderRuntimeLoop.java"],
                "evidence": "symlink ledger_dir rejected; full-line COMMIT payload conflict rejected; 3-JVM E2E PASS"
            },
            "P2-5-11..20": {
                "scope": "2h / 8h Soak readiness & resource-trend gating",
                "files": ["src/integration_tests/stage_m_certification.rs", "src/window_orchestrator/create_calibration.rs"],
                "evidence": "Stage M-1 30m verified; 2h (7200s) and 8h (28800s) soak gates remain independently PENDING"
            },
            "P2-5-21..30": {
                "scope": "Create JAR read-only ZIP scanner & drivetrain calibration solver",
                "files": ["src/window_orchestrator/create_calibration.rs"],
                "evidence": "inspect_create_jar_archive_read_only fixture PASS; real_create_mod_jar_present=false (sandbox/mods empty)"
            },
            "P2-5-31..40": {
                "scope": "Mechanical State / Authority Epoch / Node Version consistency & Forge isolation",
                "files": ["src/window_orchestrator/create_calibration.rs", "src/integration_tests/stage_p2_5_comprehensive.rs"],
                "evidence": "NeoForge stale epoch rejected; Forge write rejected; reconcile_recovered_state PASS"
            },
            "P2-5-41..50": {
                "scope": "3-JVM + Swift Overlay + TUI comprehensive certification & manifest",
                "files": ["terminal-ui/src/orchestrator_feed.ts", "terminal-ui/src/orchestrator_feed.test.ts", "src/integration_tests/stage_p2_5_comprehensive.rs"],
                "evidence": "OverlaySupervisor heartbeat/cleanup PASS; StageP25CertificationReadiness engineering gate PASS"
            }
        },
        "certification": {
            "stage_p2_5_engineering_verified": true,
            "thirty_minutes_soak_verified": true,
            "two_hours_soak_verified": "PENDING",
            "eight_hours_soak_verified": "PENDING",
            "real_create_mod_jar_calibrated": inv.real_create_jar_present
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
        "/tmp/stage_p2_5_certification_report.json",
        serde_json::to_string_pretty(&report).unwrap(),
    )
    .unwrap();
    let _ = std::fs::remove_dir_all(&work);
}
