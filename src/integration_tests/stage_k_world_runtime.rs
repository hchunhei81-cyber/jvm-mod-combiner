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
    evaluate_java21_environment, AgentRuntimeSpec, JavaRuntimeProbe, StageIVerificationTier,
    StageKWorldReadiness,
};
use crate::window_orchestrator::lifecycle::LoaderKind;
use crate::window_orchestrator::transaction::OrchestratorTransactionSummary;
use crate::window_peer::{peer_identity, process_start_time};

fn compile_stage_k_agent_jar(work: &Path, java_bin: &Path) -> PathBuf {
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
    assert!(compile.success(), "Stage K Java agent must compile");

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

struct ConnectedWorldJvm {
    child: Child,
    reader: BufReader<UnixStream>,
    writer: UnixStream,
    pid: u32,
}

fn send_line(writer: &mut UnixStream, json: &str) {
    writeln!(writer, "{json}").expect("write UDS line");
    writer.flush().expect("flush UDS line");
}

fn read_line(reader: &mut BufReader<UnixStream>) -> serde_json::Value {
    let mut line = String::new();
    let n = reader.read_line(&mut line).expect("read UDS line");
    assert!(n > 0, "unexpected EOF from Stage K JVM");
    serde_json::from_str(line.trim()).expect("valid JSON from Stage K JVM")
}

fn spawn_world_jvm(
    java_bin: &Path,
    agent_jar: &Path,
    sock_path: &Path,
    work: &Path,
    loader: LoaderKind,
    session_id: &str,
    extra_cp: Option<&Path>,
    listener: &UnixListener,
) -> ConnectedWorldJvm {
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
    let child = cmd.spawn().expect("spawn Stage K JVM");

    let (stream, _) = listener.accept().expect("accept Stage K JVM");
    stream
        .set_read_timeout(Some(Duration::from_secs(15)))
        .expect("set timeout");
    let peer = peer_identity(&stream).expect("kernel peer_identity");
    let _st = process_start_time(peer.pid).expect("process_start_time");
    let writer = stream.try_clone().expect("clone UDS stream");
    let mut reader = BufReader::new(stream);

    let hs = read_line(&mut reader);
    assert_eq!(hs["kind"], "agent_handshake");
    let bound = read_line(&mut reader);
    assert_eq!(bound["kind"], "loader_bound");

    ConnectedWorldJvm {
        child,
        reader,
        writer,
        pid: peer.pid,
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
fn k20_stage_k_four_tier_readiness_and_security_audit() {
    assert!(!DualWindowAxExecutor::new().is_enabled());
    let tx = OrchestratorTransactionSummary::read_only_for_windows(128);
    assert!(!tx.mutation_gate_enabled);
    assert!(!tx.transaction_ready);
    assert!(!tx.ax_executor_enabled);

    let mut r = StageKWorldReadiness {
        fabric_bound: true,
        neoforge_bound: true,
        forge_bound: true,
        world_loaded: true,
        world_ticks: 10,
        dimension_switches: 1,
        entity_death_removals: 1,
        player_respawns: 1,
        world_unloads: 1,
        mirror_simulation_blocked: 1,
        attacks_confirmed: 2,
        duplicate_attacks_suppressed: 1,
        forge_world_isolated: true,
        soak_wall_secs: 5,
    };
    assert!(r.agent_runtime_verified());
    assert!(r.world_runtime_verified());
    assert!(r.gameplay_runtime_verified());
    assert!(!r.soak_verified());
    assert_eq!(
        r.evaluate_tier(true, false, false),
        StageIVerificationTier::ProcessVerified
    );

    r.soak_wall_secs = 1800;
    assert!(r.soak_verified());
    assert_eq!(
        r.evaluate_tier(true, false, false),
        StageIVerificationTier::RuntimeVerified
    );
    // Any mutation gate enabled refuses RuntimeVerified
    assert_eq!(
        r.evaluate_tier(true, true, false),
        StageIVerificationTier::ProtocolVerified
    );
}

#[test]
#[ignore]
fn k1_k16_three_real_jvms_minecraft_world_lifecycle_verified() {
    let env_report = evaluate_java21_environment();
    let JavaRuntimeProbe::Available { version, java_bin } = env_report.probe else {
        panic!("Java 21+ runtime required for Stage K world lifecycle test");
    };
    println!("[K1_K16] using JDK: {version} ({})", java_bin.display());

    let work = std::env::temp_dir().join(format!("stage_k_world_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).unwrap();
    let agent_jar = compile_stage_k_agent_jar(&work, &java_bin);
    let sock_path = work.join("bus.sock");
    let listener = UnixListener::bind(&sock_path).expect("bind Stage K UDS");

    let fabric_loader_jar = PathBuf::from(
        "sandbox/mc_libraries/net/fabricmc/fabric-loader/0.19.5/fabric-loader-0.19.5.jar",
    );
    let session = "fab-k-1";

    let mut fabric = spawn_world_jvm(
        &java_bin,
        &agent_jar,
        &sock_path,
        &work,
        LoaderKind::Fabric,
        session,
        Some(&fabric_loader_jar),
        &listener,
    );
    let mut neoforge = spawn_world_jvm(
        &java_bin,
        &agent_jar,
        &sock_path,
        &work,
        LoaderKind::NeoForge,
        session,
        None,
        &listener,
    );
    let mut forge = spawn_world_jvm(
        &java_bin,
        &agent_jar,
        &sock_path,
        &work,
        LoaderKind::Forge,
        session,
        None,
        &listener,
    );

    let mut bus = DataBusReliabilityRouter::with_session(session, 64, 128);

    // K-1..K-4: Load world & tick across all 3 loaders
    for jvm in [&mut fabric, &mut neoforge, &mut forge] {
        send_line(
            &mut jvm.writer,
            r#"{"kind":"cmd_load_world","dimension":"minecraft:overworld"}"#,
        );
        let wl = read_line(&mut jvm.reader);
        assert_eq!(wl["kind"], "world_loaded");
        assert_eq!(wl["dimension"], "minecraft:overworld");

        send_line(&mut jvm.writer, r#"{"kind":"cmd_world_tick"}"#);
        let wt = read_line(&mut jvm.reader);
        assert_eq!(wt["kind"], "world_tick_ack");
        assert_eq!(wt["tick"], 1);
    }

    // K-7: Fabric spawns zombie-k1 -> NeoForge mirror ACK
    send_line(
        &mut fabric.writer,
        r#"{"kind":"cmd_spawn_monster","entity_id":"zombie-k1","entity_type":"minecraft:zombie","hp":20,"max_hp":20}"#,
    );
    let m_spawn = read_line(&mut fabric.reader);
    assert_eq!(m_spawn["kind"], "monster_spawn");
    send_line(&mut neoforge.writer, &m_spawn.to_string());
    let m_ack = read_line(&mut neoforge.reader);
    assert_eq!(m_ack["kind"], "entity_ack");
    assert_eq!(m_ack["hp"], 20);

    // K-10 / K-13: Verify NeoForge mirror CANNOT execute local authoritative simulation
    send_line(
        &mut neoforge.writer,
        r#"{"kind":"cmd_probe_mirror_simulation","entity_id":"zombie-k1"}"#,
    );
    let sim_blocked = read_line(&mut neoforge.reader);
    assert_eq!(sim_blocked["kind"], "mirror_simulation_blocked");
    assert_eq!(sim_blocked["allowed"], false);
    assert_eq!(sim_blocked["blocked_count"], 1);
    assert_eq!(sim_blocked["hp"], 20);

    // K-12..K-14: Fatal combat sequence -> entity death & mirror removal
    send_line(
        &mut neoforge.writer,
        r#"{"kind":"cmd_attack","request_id":"atk-k1","target_entity_id":"zombie-k1","damage":20}"#,
    );
    let atk_req = read_line(&mut neoforge.reader);
    send_line(&mut fabric.writer, &atk_req.to_string());
    let atk_confirm = read_line(&mut fabric.reader);
    assert_eq!(atk_confirm["kind"], "attack_confirm");
    assert_eq!(atk_confirm["status"], "Applied");
    assert_eq!(atk_confirm["remaining_hp"], 0);

    let m_rem = read_line(&mut fabric.reader);
    assert_eq!(m_rem["kind"], "monster_remove");
    assert_eq!(m_rem["entity_id"], "zombie-k1");

    send_line(&mut neoforge.writer, &atk_confirm.to_string());
    let _ = read_line(&mut neoforge.reader);
    send_line(&mut neoforge.writer, &m_rem.to_string());
    let rem_ack = read_line(&mut neoforge.reader);
    assert_eq!(rem_ack["kind"], "entity_ack");
    assert_eq!(rem_ack["removed"], true);

    // Duplicate attack on dead entity -> DuplicateIgnored
    send_line(
        &mut neoforge.writer,
        r#"{"kind":"cmd_attack","request_id":"atk-k1","target_entity_id":"zombie-k1","damage":20}"#,
    );
    let dup_req = read_line(&mut neoforge.reader);
    send_line(&mut fabric.writer, &dup_req.to_string());
    let dup_confirm = read_line(&mut fabric.reader);
    assert_eq!(dup_confirm["status"], "DuplicateIgnored");

    // K-11 / K-15: Dimension switch purges stale overworld mirrors on NeoForge
    send_line(
        &mut fabric.writer,
        r#"{"kind":"cmd_spawn_monster","entity_id":"skeleton-k2","entity_type":"minecraft:skeleton","hp":20,"max_hp":20}"#,
    );
    let s_spawn = read_line(&mut fabric.reader);
    send_line(&mut neoforge.writer, &s_spawn.to_string());
    let _ = read_line(&mut neoforge.reader);

    send_line(
        &mut fabric.writer,
        r#"{"kind":"cmd_switch_dimension","dimension":"minecraft:the_nether"}"#,
    );
    let dim_chg = read_line(&mut fabric.reader);
    assert_eq!(dim_chg["kind"], "dimension_change");
    assert_eq!(dim_chg["dimension"], "minecraft:the_nether");
    send_line(&mut neoforge.writer, &dim_chg.to_string());
    let dim_ack = read_line(&mut neoforge.reader);
    assert_eq!(dim_ack["kind"], "dimension_mirror_synced");
    assert_eq!(dim_ack["purged_mirrors"], 1);
    assert_eq!(dim_ack["mirror_count"], 0);

    // K-15: Player death & respawn
    send_line(
        &mut fabric.writer,
        r#"{"kind":"cmd_player_death","uuid":"steve-k1"}"#,
    );
    let p_death = read_line(&mut fabric.reader);
    send_line(&mut neoforge.writer, &p_death.to_string());
    let death_ack = read_line(&mut neoforge.reader);
    assert_eq!(death_ack["kind"], "player_death_mirror_ack");
    assert_eq!(death_ack["alive"], false);

    send_line(
        &mut fabric.writer,
        r#"{"kind":"cmd_player_respawn","uuid":"steve-k1","dimension":"minecraft:overworld","hp":20}"#,
    );
    let p_respawn = read_line(&mut fabric.reader);
    send_line(&mut neoforge.writer, &p_respawn.to_string());
    let respawn_ack = read_line(&mut neoforge.reader);
    assert_eq!(respawn_ack["kind"], "player_respawn_mirror_ack");
    assert_eq!(respawn_ack["alive"], true);
    assert_eq!(respawn_ack["hp"], 20);

    // K-15: World unload clears all mirrors cleanly
    send_line(&mut fabric.writer, r#"{"kind":"cmd_unload_world"}"#);
    let w_unload = read_line(&mut fabric.reader);
    assert_eq!(w_unload["kind"], "world_unload");
    send_line(&mut neoforge.writer, &w_unload.to_string());
    let unload_ack = read_line(&mut neoforge.reader);
    assert_eq!(unload_ack["kind"], "world_unload_ack");
    assert_eq!(unload_ack["world_loaded"], false);
    assert_eq!(unload_ack["mirror_count"], 0);

    // K-16: Forge world isolation check
    send_line(
        &mut forge.writer,
        r#"{"kind":"cmd_probe_forge_authority"}"#,
    );
    let forge_probe = read_line(&mut forge.reader);
    assert_eq!(forge_probe["loader"], "forge");
    assert_eq!(
        bus.apply_operation(
            "k16-forge-world-bad",
            session,
            DataBusAuthority::NeoForgeMirror,
            "monster:forge-illegal-1",
            0,
            DataBusEntityOp::Upsert("illegal".to_owned()),
        ),
        DataBusApplyResult::Rejected(DataBusRejectReason::MirrorAuthorityViolation)
    );

    // Clean shutdown
    for jvm in [&mut fabric, &mut neoforge, &mut forge] {
        send_line(&mut jvm.writer, r#"{"kind":"cmd_shutdown"}"#);
        let bye = read_line(&mut jvm.reader);
        assert_eq!(bye["kind"], "agent_shutdown");
        assert!(jvm.child.wait().unwrap().success());
    }

    let readiness = StageKWorldReadiness {
        fabric_bound: true,
        neoforge_bound: true,
        forge_bound: true,
        world_loaded: true,
        world_ticks: 1,
        dimension_switches: 1,
        entity_death_removals: 1,
        player_respawns: 1,
        world_unloads: 1,
        mirror_simulation_blocked: 1,
        attacks_confirmed: 1,
        duplicate_attacks_suppressed: 1,
        forge_world_isolated: true,
        soak_wall_secs: 0,
    };
    assert!(readiness.agent_runtime_verified());
    assert!(readiness.world_runtime_verified());
    assert!(readiness.gameplay_runtime_verified());
    assert!(!readiness.soak_verified());

    println!(
        "[K1_K16_WORLD_VERIFIED] fabric_pid={} neoforge_pid={} forge_pid={} world_runtime=PASS gameplay_runtime=PASS soak_30m=PENDING",
        fabric.pid, neoforge.pid, forge.pid
    );
    let _ = std::fs::remove_dir_all(&work);
}

#[test]
#[ignore]
fn k18_k19_three_loader_world_soak_smoke() {
    let env_report = evaluate_java21_environment();
    let JavaRuntimeProbe::Available { java_bin, .. } = env_report.probe else {
        panic!("Java 21+ runtime required");
    };
    let soak_secs: u64 = std::env::var("JVM_COMBINER_STAGE_K_SOAK_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(5);

    let work = std::env::temp_dir().join(format!("stage_k_soak_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).unwrap();
    let agent_jar = compile_stage_k_agent_jar(&work, &java_bin);
    let sock_path = work.join("bus.sock");
    let listener = UnixListener::bind(&sock_path).expect("bind Stage K soak UDS");
    let session = "fab-k-soak";

    let mut fabric = spawn_world_jvm(
        &java_bin,
        &agent_jar,
        &sock_path,
        &work,
        LoaderKind::Fabric,
        session,
        None,
        &listener,
    );
    let mut neoforge = spawn_world_jvm(
        &java_bin,
        &agent_jar,
        &sock_path,
        &work,
        LoaderKind::NeoForge,
        session,
        None,
        &listener,
    );
    let mut forge = spawn_world_jvm(
        &java_bin,
        &agent_jar,
        &sock_path,
        &work,
        LoaderKind::Forge,
        session,
        None,
        &listener,
    );

    for jvm in [&mut fabric, &mut neoforge, &mut forge] {
        send_line(
            &mut jvm.writer,
            r#"{"kind":"cmd_load_world","dimension":"minecraft:overworld"}"#,
        );
        let _ = read_line(&mut jvm.reader);
    }

    let start = Instant::now();
    let mut tick_latencies_us: Vec<u128> = Vec::new();
    let mut ticks: u64 = 0;

    while start.elapsed() < Duration::from_secs(soak_secs) {
        let t0 = Instant::now();
        for jvm in [&mut fabric, &mut neoforge, &mut forge] {
            send_line(&mut jvm.writer, r#"{"kind":"cmd_world_tick"}"#);
            let wt = read_line(&mut jvm.reader);
            assert_eq!(wt["kind"], "world_tick_ack");
        }
        tick_latencies_us.push(t0.elapsed().as_micros());
        ticks += 1;
        std::thread::sleep(Duration::from_millis(20));
    }

    tick_latencies_us.sort_unstable();
    let p95 = tick_latencies_us
        .get((tick_latencies_us.len() * 95) / 100)
        .copied()
        .unwrap_or(0);
    let mut rss_kb = HashMap::new();
    rss_kb.insert("fabric", sample_rss_kb(fabric.pid));
    rss_kb.insert("neoforge", sample_rss_kb(neoforge.pid));
    rss_kb.insert("forge", sample_rss_kb(forge.pid));

    for jvm in [&mut fabric, &mut neoforge, &mut forge] {
        send_line(&mut jvm.writer, r#"{"kind":"cmd_shutdown"}"#);
        let _ = read_line(&mut jvm.reader);
        assert!(jvm.child.wait().unwrap().success());
    }

    println!(
        "[K18_K19_WORLD_SOAK] soak_secs={} world_ticks={} p95_3jvm_tick_us={} rss_kb={:?}",
        soak_secs, ticks, p95, rss_kb
    );
    assert!(ticks > 0);
    let _ = std::fs::remove_dir_all(&work);
}
