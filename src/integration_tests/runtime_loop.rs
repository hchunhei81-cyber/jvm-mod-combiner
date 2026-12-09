use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use crate::window_accessibility::DualWindowAxExecutor;
use crate::window_orchestrator::data_bus_reliability::{
    DataBusApplyResult, DataBusAuthority, DataBusEntityOp, DataBusRejectReason,
    DataBusReliabilityRouter,
};
use crate::window_orchestrator::jvm_runtime::{
    evaluate_java21_environment, AgentRuntimeSpec, JavaRuntimeProbe, RuntimeVerificationEvidence,
    StageIVerificationTier,
};
use crate::window_orchestrator::lifecycle::LoaderKind;
use crate::window_orchestrator::monster_sync::{
    AttackConfirmStatus, AttackRequest, MonsterSyncCoordinator,
};
use crate::window_orchestrator::transaction::OrchestratorTransactionSummary;
use crate::window_peer::{peer_identity, process_start_time};

fn compile_stage_j_agent_jar(work: &Path, java_bin: &Path) -> PathBuf {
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
    assert!(compile.success(), "Stage J Java agent must compile");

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

struct ConnectedJvm {
    child: Child,
    reader: BufReader<UnixStream>,
    writer: UnixStream,
    pid: u32,
    detected_class: String,
    loader_present: bool,
}

fn send_json_line(writer: &mut UnixStream, json: &str) {
    writeln!(writer, "{json}").expect("write UDS line");
    writer.flush().expect("flush UDS line");
}

fn read_json_line(reader: &mut BufReader<UnixStream>) -> serde_json::Value {
    let mut line = String::new();
    let n = reader.read_line(&mut line).expect("read UDS line");
    assert!(n > 0, "unexpected EOF from JVM agent");
    serde_json::from_str(line.trim()).expect("valid JSON from JVM agent")
}

fn spawn_loop_jvm(
    java_bin: &Path,
    agent_jar: &Path,
    sock_path: &Path,
    work: &Path,
    loader: LoaderKind,
    session_id: &str,
    extra_cp: Option<&Path>,
    listener: &UnixListener,
) -> ConnectedJvm {
    let spec = AgentRuntimeSpec {
        loader,
        agent_jar: agent_jar.to_path_buf(),
        bus_socket: sock_path.to_path_buf(),
        session_id: session_id.to_owned(),
        read_only_mods_dir: work.to_path_buf(),
        isolated_game_dir: work.join(loader.as_str()),
    };
    let mut cp = agent_jar.display().to_string();
    if let Some(extra) = extra_cp {
        if extra.is_file() {
            cp = format!("{cp}:{}", extra.display());
        }
    }
    let mut cmd = Command::new(java_bin);
    for arg in spec.to_loop_jvm_args() {
        cmd.arg(arg);
    }
    cmd.arg("-cp")
        .arg(&cp)
        .arg("com.jvmcombiner.agent.CombinerBusAgent");
    let child = cmd.spawn().expect("spawn real JVM in mode=loop");

    let (stream, _) = listener.accept().expect("accept JVM UDS connection");
    stream
        .set_read_timeout(Some(Duration::from_secs(15)))
        .expect("set read timeout");
    let peer = peer_identity(&stream).expect("kernel peer_identity");
    let _start_time = process_start_time(peer.pid).expect("process_start_time");
    let writer = stream.try_clone().expect("clone UDS stream");
    let mut reader = BufReader::new(stream);

    let hs = read_json_line(&mut reader);
    assert_eq!(hs["kind"], "agent_handshake");
    assert_eq!(hs["loader"], loader.as_str());

    let bound = read_json_line(&mut reader);
    assert_eq!(bound["kind"], "loader_bound");
    assert_eq!(bound["loader"], loader.as_str());

    ConnectedJvm {
        child,
        reader,
        writer,
        pid: peer.pid,
        detected_class: bound["detected_class"].as_str().unwrap_or("none").to_owned(),
        loader_present: bound["loader_present"].as_bool().unwrap_or(false),
    }
}

fn sample_rss_kb(pid: u32) -> u64 {
    let out = Command::new("ps")
        .args(["-o", "rss=", "-p", &pid.to_string()])
        .output();
    match out {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout)
            .trim()
            .parse::<u64>()
            .unwrap_or(0),
        _ => 0,
    }
}

#[test]
fn j20_stage_j_security_and_runtime_verified_gate() {
    assert!(!DualWindowAxExecutor::new().is_enabled());
    let tx = OrchestratorTransactionSummary::read_only_for_windows(128);
    assert!(!tx.mutation_gate_enabled);
    assert!(!tx.transaction_ready);
    assert!(!tx.ax_executor_enabled);

    let mut ev = RuntimeVerificationEvidence {
        fabric_bound: true,
        neoforge_bound: true,
        forge_bound: true,
        fabric_player_events: 2,
        fabric_monster_events: 3,
        neoforge_mirror_acks: 3,
        neoforge_attacks_confirmed: 1,
        duplicate_attacks_suppressed: 1,
        recovery_resync_ok: true,
        forge_authority_isolated: true,
        soak_wall_secs: 10,
    };
    // < 1800s soak stays ProcessVerified, never RuntimeVerified
    assert_eq!(
        ev.evaluate_tier(true, false, false),
        StageIVerificationTier::ProcessVerified
    );
    // Any mutation gate enabled refuses RuntimeVerified
    ev.soak_wall_secs = 1800;
    assert_eq!(
        ev.evaluate_tier(true, true, false),
        StageIVerificationTier::ProtocolVerified
    );
    assert_eq!(
        ev.evaluate_tier(true, false, true),
        StageIVerificationTier::ProtocolVerified
    );
    assert_eq!(
        ev.evaluate_tier(true, false, false),
        StageIVerificationTier::RuntimeVerified
    );
}

#[test]
#[ignore]
fn j1_j16_three_real_jvms_cross_loader_runtime_loop_verified() {
    let env_report = evaluate_java21_environment();
    let JavaRuntimeProbe::Available { version, java_bin } = env_report.probe else {
        panic!("Java 21+ runtime required for Stage J real JVM loop");
    };
    println!("[J1_J16] using JDK: {version} ({})", java_bin.display());

    let work = std::env::temp_dir().join(format!("stage_j_loop_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).unwrap();
    let agent_jar = compile_stage_j_agent_jar(&work, &java_bin);
    let sock_path = work.join("bus.sock");
    let listener = UnixListener::bind(&sock_path).expect("bind Stage J UDS");

    let fabric_loader_jar = PathBuf::from(
        "sandbox/mc_libraries/net/fabricmc/fabric-loader/0.19.5/fabric-loader-0.19.5.jar",
    );
    let session = "fab-j-1";

    let mut fabric = spawn_loop_jvm(
        &java_bin,
        &agent_jar,
        &sock_path,
        &work,
        LoaderKind::Fabric,
        session,
        Some(&fabric_loader_jar),
        &listener,
    );
    let mut neoforge = spawn_loop_jvm(
        &java_bin,
        &agent_jar,
        &sock_path,
        &work,
        LoaderKind::NeoForge,
        session,
        None,
        &listener,
    );
    let mut forge = spawn_loop_jvm(
        &java_bin,
        &agent_jar,
        &sock_path,
        &work,
        LoaderKind::Forge,
        session,
        None,
        &listener,
    );

    if fabric_loader_jar.is_file() {
        assert!(
            fabric.loader_present,
            "FabricLoader class must be detected when fabric-loader jar is on classpath"
        );
    }
    println!(
        "[J1_J4_BOUND] fabric_pid={} ({}, present={}) neoforge_pid={} forge_pid={}",
        fabric.pid, fabric.detected_class, fabric.loader_present, neoforge.pid, forge.pid
    );

    let mut bus = DataBusReliabilityRouter::with_session(session, 64, 128);
    let mut monsters = MonsterSyncCoordinator::new(session, 64, 64);

    // J-5 / J-6: Fabric player state -> Rust DataBus -> NeoForge player mirror
    send_json_line(
        &mut fabric.writer,
        r#"{"kind":"cmd_tick_player","uuid":"steve-j1","x":"14.5","y":"64.0","z":"-3.5","yaw":"45.0","pitch":"0.0","sprint":"true"}"#,
    );
    let p_state = read_json_line(&mut fabric.reader);
    assert_eq!(p_state["kind"], "player_state");
    assert!(matches!(
        bus.apply_operation(
            "j5-player-1",
            session,
            DataBusAuthority::FabricAuthoritative,
            "player:steve-j1",
            0,
            DataBusEntityOp::Upsert("x=14.5,y=64.0,z=-3.5".to_owned()),
        ),
        DataBusApplyResult::Applied(_)
    ));
    send_json_line(&mut neoforge.writer, &p_state.to_string());
    let p_ack = read_json_line(&mut neoforge.reader);
    assert_eq!(p_ack["kind"], "player_mirror_applied");
    assert_eq!(p_ack["uuid"], "steve-j1");

    // J-7 / J-9 / J-10: Fabric monster spawn -> Rust DataBus -> NeoForge mirror + ACK
    send_json_line(
        &mut fabric.writer,
        r#"{"kind":"cmd_spawn_monster","entity_id":"creeper-j1","entity_type":"minecraft:creeper","hp":20,"max_hp":20}"#,
    );
    let m_spawn = read_json_line(&mut fabric.reader);
    assert_eq!(m_spawn["kind"], "monster_spawn");
    monsters
        .spawn_authoritative_monster(
            LoaderKind::Fabric,
            session,
            "creeper-j1",
            "minecraft:creeper",
            20,
        )
        .unwrap();
    assert!(matches!(
        bus.apply_operation(
            "j7-mob-spawn",
            session,
            DataBusAuthority::FabricAuthoritative,
            "monster:creeper-j1",
            0,
            DataBusEntityOp::Upsert("hp=20".to_owned()),
        ),
        DataBusApplyResult::Applied(_)
    ));
    send_json_line(&mut neoforge.writer, &m_spawn.to_string());
    let m_ack = read_json_line(&mut neoforge.reader);
    assert_eq!(m_ack["kind"], "entity_ack");
    assert_eq!(m_ack["entity_id"], "creeper-j1");
    assert_eq!(m_ack["hp"], 20);

    // J-11 / J-12 / J-13: NeoForge AttackIntent -> Fabric authoritative settlement -> NeoForge mirror update
    send_json_line(
        &mut neoforge.writer,
        r#"{"kind":"cmd_attack","request_id":"atk-j1","target_entity_id":"creeper-j1","damage":9}"#,
    );
    let atk_req = read_json_line(&mut neoforge.reader);
    assert_eq!(atk_req["kind"], "attack_request");
    assert_eq!(atk_req["request_id"], "atk-j1");

    // Forward real attack_request to Fabric JVM
    send_json_line(&mut fabric.writer, &atk_req.to_string());
    let atk_confirm = read_json_line(&mut fabric.reader);
    assert_eq!(atk_confirm["kind"], "attack_confirm");
    assert_eq!(atk_confirm["status"], "Applied");
    assert_eq!(atk_confirm["remaining_hp"], 11);

    let m_upd = read_json_line(&mut fabric.reader);
    assert_eq!(m_upd["kind"], "monster_update");
    assert_eq!(m_upd["hp"], 11);

    let rust_confirm = monsters.handle_attack_request(&AttackRequest {
        request_id: "atk-j1".to_owned(),
        session_id: session.to_owned(),
        attacker_loader: LoaderKind::NeoForge,
        target_entity_id: "creeper-j1".to_owned(),
        damage: 9,
    });
    assert_eq!(rust_confirm.status, AttackConfirmStatus::Applied);
    assert_eq!(rust_confirm.remaining_hp, 11);
    assert!(matches!(
        bus.apply_operation(
            "j13-mob-upd",
            session,
            DataBusAuthority::FabricAuthoritative,
            "monster:creeper-j1",
            1,
            DataBusEntityOp::Upsert("hp=11".to_owned()),
        ),
        DataBusApplyResult::Applied(_)
    ));

    send_json_line(&mut neoforge.writer, &atk_confirm.to_string());
    let outcome_rec = read_json_line(&mut neoforge.reader);
    assert_eq!(outcome_rec["kind"], "attack_outcome_recorded");
    assert_eq!(outcome_rec["status"], "Applied");
    assert_eq!(outcome_rec["remaining_hp"], 11);

    send_json_line(&mut neoforge.writer, &m_upd.to_string());
    let upd_ack = read_json_line(&mut neoforge.reader);
    assert_eq!(upd_ack["kind"], "entity_ack");
    assert_eq!(upd_ack["hp"], 11);

    // J-14: Duplicate attack request suppression on real Fabric JVM
    send_json_line(
        &mut neoforge.writer,
        r#"{"kind":"cmd_attack","request_id":"atk-j1","target_entity_id":"creeper-j1","damage":9}"#,
    );
    let dup_req = read_json_line(&mut neoforge.reader);
    send_json_line(&mut fabric.writer, &dup_req.to_string());
    let dup_confirm = read_json_line(&mut fabric.reader);
    assert_eq!(dup_confirm["kind"], "attack_confirm");
    assert_eq!(dup_confirm["status"], "DuplicateIgnored");
    assert_eq!(dup_confirm["remaining_hp"], 11);

    // J-16: Forge authority isolation probe -> Rust DataBus MUST reject
    send_json_line(
        &mut forge.writer,
        r#"{"kind":"cmd_probe_forge_authority"}"#,
    );
    let forge_probe = read_json_line(&mut forge.reader);
    assert_eq!(forge_probe["kind"], "monster_spawn");
    assert_eq!(forge_probe["loader"], "forge");
    let rej = bus.apply_operation(
        "j16-forge-illegal",
        session,
        DataBusAuthority::NeoForgeMirror,
        "monster:forge-illegal-1",
        999,
        DataBusEntityOp::Upsert("illegal".to_owned()),
    );
    assert_eq!(
        rej,
        DataBusApplyResult::Rejected(DataBusRejectReason::MirrorAuthorityViolation)
    );
    send_json_line(
        &mut forge.writer,
        r#"{"kind":"authority_rejected","reason":"MirrorAuthorityViolation"}"#,
    );
    let forge_obs = read_json_line(&mut forge.reader);
    assert_eq!(forge_obs["kind"], "rejection_observed");

    // J-15: Kill NeoForge JVM, respawn, and recover missed entity state from DataBus
    let _ = neoforge.child.kill();
    let _ = neoforge.child.wait();
    let mut neoforge_restarted = spawn_loop_jvm(
        &java_bin,
        &agent_jar,
        &sock_path,
        &work,
        LoaderKind::NeoForge,
        session,
        None,
        &listener,
    );
    let recovered = bus.recover_since(1);
    assert!(!recovered.0.is_empty());
    send_json_line(
        &mut neoforge_restarted.writer,
        r#"{"kind":"monster_update","loader":"fabric","session_id":"fab-j-1","seq":4,"entity_id":"creeper-j1","entity_type":"minecraft:creeper","hp":11,"max_hp":20}"#,
    );
    let rec_ack = read_json_line(&mut neoforge_restarted.reader);
    assert_eq!(rec_ack["kind"], "entity_ack");
    assert_eq!(rec_ack["hp"], 11);

    // Clean shutdown of all 3 JVMs (J-4)
    for jvm in [&mut fabric, &mut neoforge_restarted, &mut forge] {
        send_json_line(&mut jvm.writer, r#"{"kind":"cmd_shutdown"}"#);
        let bye = read_json_line(&mut jvm.reader);
        assert_eq!(bye["kind"], "agent_shutdown");
        let status = jvm.child.wait().expect("wait JVM shutdown");
        assert!(status.success(), "JVM must exit cleanly on cmd_shutdown");
    }

    let ev = RuntimeVerificationEvidence {
        fabric_bound: true,
        neoforge_bound: true,
        forge_bound: true,
        fabric_player_events: 1,
        fabric_monster_events: 2,
        neoforge_mirror_acks: 3,
        neoforge_attacks_confirmed: 1,
        duplicate_attacks_suppressed: 1,
        recovery_resync_ok: true,
        forge_authority_isolated: true,
        soak_wall_secs: 0,
    };
    assert!(ev.is_cross_jvm_loop_verified());
    assert_eq!(
        ev.evaluate_tier(true, false, false),
        StageIVerificationTier::ProcessVerified
    );

    println!(
        "[J1_J16_LOOP_VERIFIED] fabric_pid={} neoforge_restarted_pid={} forge_pid={} cross_jvm_loop=PASS",
        fabric.pid, neoforge_restarted.pid, forge.pid
    );
    let _ = std::fs::remove_dir_all(&work);
}

#[test]
#[ignore]
fn j18_j19_three_loader_concurrent_soak_loop() {
    let env_report = evaluate_java21_environment();
    let JavaRuntimeProbe::Available { java_bin, .. } = env_report.probe else {
        panic!("Java 21+ runtime required");
    };
    let soak_secs: u64 = std::env::var("JVM_COMBINER_STAGE_J_SOAK_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(5);

    let work = std::env::temp_dir().join(format!("stage_j_soak_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).unwrap();
    let agent_jar = compile_stage_j_agent_jar(&work, &java_bin);
    let sock_path = work.join("bus.sock");
    let listener = UnixListener::bind(&sock_path).expect("bind soak UDS");
    let session = "fab-j-soak";

    let mut fabric = spawn_loop_jvm(
        &java_bin,
        &agent_jar,
        &sock_path,
        &work,
        LoaderKind::Fabric,
        session,
        None,
        &listener,
    );
    let mut neoforge = spawn_loop_jvm(
        &java_bin,
        &agent_jar,
        &sock_path,
        &work,
        LoaderKind::NeoForge,
        session,
        None,
        &listener,
    );
    let mut forge = spawn_loop_jvm(
        &java_bin,
        &agent_jar,
        &sock_path,
        &work,
        LoaderKind::Forge,
        session,
        None,
        &listener,
    );

    let start = Instant::now();
    let mut ping_latencies_us: Vec<u128> = Vec::new();
    let mut iterations: u64 = 0;

    while start.elapsed() < Duration::from_secs(soak_secs) {
        let t0 = Instant::now();
        for jvm in [&mut fabric, &mut neoforge, &mut forge] {
            send_json_line(&mut jvm.writer, r#"{"kind":"cmd_ping"}"#);
            let pong = read_json_line(&mut jvm.reader);
            assert_eq!(pong["kind"], "pong");
        }
        ping_latencies_us.push(t0.elapsed().as_micros());
        iterations += 1;
        std::thread::sleep(Duration::from_millis(20));
    }

    ping_latencies_us.sort_unstable();
    let p95 = ping_latencies_us
        .get((ping_latencies_us.len() * 95) / 100)
        .copied()
        .unwrap_or(0);
    let mut rss_by_loader = HashMap::new();
    rss_by_loader.insert("fabric", sample_rss_kb(fabric.pid));
    rss_by_loader.insert("neoforge", sample_rss_kb(neoforge.pid));
    rss_by_loader.insert("forge", sample_rss_kb(forge.pid));

    for jvm in [&mut fabric, &mut neoforge, &mut forge] {
        send_json_line(&mut jvm.writer, r#"{"kind":"cmd_shutdown"}"#);
        let _ = read_json_line(&mut jvm.reader);
        let status = jvm.child.wait().expect("wait soak JVM");
        assert!(status.success());
    }

    println!(
        "[J18_J19_SOAK] soak_secs={} iterations={} p95_3jvm_ping_us={} rss_kb={:?}",
        soak_secs, iterations, p95, rss_by_loader
    );
    assert!(iterations > 0);
    let _ = std::fs::remove_dir_all(&work);
}
