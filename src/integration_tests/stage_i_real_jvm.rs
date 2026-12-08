use std::path::PathBuf;

use crate::window_accessibility::DualWindowAxExecutor;
use crate::window_orchestrator::data_bus_reliability::{
    DataBusApplyResult, DataBusAuthority, DataBusEntityOp, DataBusRejectReason,
    DataBusReliabilityRouter,
};
use crate::window_orchestrator::jvm_runtime::{
    AgentRuntimeSpec, StageIVerificationTier, evaluate_java21_environment,
};
use crate::window_orchestrator::lifecycle::LoaderKind;
use crate::window_orchestrator::monster_sync::{
    AttackConfirmStatus, AttackRequest, MonsterSyncCoordinator,
};
use crate::window_orchestrator::transaction::OrchestratorTransactionSummary;

#[test]
fn i1_i5_java21_environment_and_agent_manifest_static_verification() {
    let env_report = evaluate_java21_environment();
    println!(
        "[I1_ENV] arch={} ready_for_real_jvm={} tier={:?} reason={:?}",
        env_report.host_arch,
        env_report.ready_for_real_jvm,
        env_report.verification_tier,
        env_report.blocked_reason
    );

    if !env_report.ready_for_real_jvm {
        assert_eq!(
            env_report.verification_tier,
            StageIVerificationTier::BlockedMissingJava21
        );
    }

    let manifest = std::fs::read_to_string("java_agent/MANIFEST.MF")
        .expect("java_agent/MANIFEST.MF must exist");
    assert!(manifest.contains("Premain-Class: com.jvmcombiner.agent.CombinerBusAgent"));
    assert!(manifest.contains("Can-Redefine-Classes: false"));
    assert!(manifest.contains("Can-Retransform-Classes: false"));

    let agent_src = std::fs::read_to_string("java_agent/CombinerBusAgent.java")
        .expect("java_agent/CombinerBusAgent.java must exist");
    assert!(agent_src.contains("UnixDomainSocketAddress"));
    assert!(agent_src.contains("public static void premain"));

    for loader in [LoaderKind::Fabric, LoaderKind::NeoForge, LoaderKind::Forge] {
        let spec = AgentRuntimeSpec {
            loader,
            agent_jar: PathBuf::from("java_agent/bus-agent.jar"),
            bus_socket: PathBuf::from("/tmp/jvm-combiner-bus.sock"),
            session_id: format!("i-sess-{}", loader.as_str()),
            read_only_mods_dir: PathBuf::from("/mods"),
            isolated_game_dir: PathBuf::from(format!("/instances/{}", loader.as_str())),
        };
        let args = spec.to_jvm_args();
        assert!(args[0].starts_with("-javaagent:java_agent/bus-agent.jar="));
        assert!(args.iter().any(|a| a == "-Djvm.combiner.modsReadOnly=true"));
    }
}

#[test]
fn i6_i17_protocol_verified_player_monster_attack_recovery_and_forge_isolation() {
    // ProtocolVerified tier for I-6..I-17
    let mut bus = DataBusReliabilityRouter::with_session("fab-i-1", 64, 64);

    // I-8/I-9: Fabric publishes player state -> NeoForge mirror recovers
    assert!(matches!(
        bus.apply_operation(
            "i8-player-1",
            "fab-i-1",
            DataBusAuthority::FabricAuthoritative,
            "player:steve",
            0,
            DataBusEntityOp::Upsert("x=10,y=64,z=-5,hp=20".to_owned()),
        ),
        DataBusApplyResult::Applied(_)
    ));

    // I-17: Forge runs independently and CANNOT publish Fabric-authoritative state
    assert_eq!(
        bus.apply_operation(
            "i17-forge-bad",
            "fab-i-1",
            DataBusAuthority::NeoForgeMirror,
            "player:steve",
            1,
            DataBusEntityOp::Upsert("forge-override".to_owned()),
        ),
        DataBusApplyResult::Rejected(DataBusRejectReason::MirrorAuthorityViolation)
    );

    // I-10..I-14: MonsterSync + NeoForge AttackRequest + Fabric ACK + duplicate suppression
    let mut monsters = MonsterSyncCoordinator::new("fab-i-1", 64, 64);
    monsters
        .spawn_authoritative_monster(LoaderKind::Fabric, "fab-i-1", "creeper-1", "creeper", 20)
        .unwrap();
    let pre_crash_seq = monsters.latest_global_seq();

    let atk = AttackRequest {
        request_id: "i12-atk-1".to_owned(),
        session_id: "fab-i-1".to_owned(),
        attacker_loader: LoaderKind::NeoForge,
        target_entity_id: "creeper-1".to_owned(),
        damage: 9,
    };
    let c1 = monsters.handle_attack_request(&atk);
    assert_eq!(c1.status, AttackConfirmStatus::Applied);
    assert_eq!(c1.remaining_hp, 11);

    let c_dup = monsters.handle_attack_request(&atk);
    assert_eq!(c_dup.status, AttackConfirmStatus::DuplicateIgnored);
    assert_eq!(monsters.get_monster("creeper-1").unwrap().hp, 11);

    // I-16: NeoForge restart recovers missed monster transitions
    let recovered = monsters.recover_since(pre_crash_seq);
    assert_eq!(recovered.len(), 1);
    assert_eq!(recovered[0].hp, 11);

    // I-15: Fabric restart rotates session -> old session rejected
    monsters.rotate_fabric_session("fab-i-2");
    let c_stale = monsters.handle_attack_request(&AttackRequest {
        request_id: "i15-atk-stale".to_owned(),
        session_id: "fab-i-1".to_owned(),
        attacker_loader: LoaderKind::NeoForge,
        target_entity_id: "creeper-1".to_owned(),
        damage: 5,
    });
    assert_eq!(c_stale.status, AttackConfirmStatus::RejectedStaleSession);
}

#[test]
fn i20_stage_i_security_and_release_audit() {
    assert!(!DualWindowAxExecutor::new().is_enabled());
    let tx = OrchestratorTransactionSummary::read_only_for_windows(128);
    assert!(!tx.mutation_gate_enabled);
    assert!(!tx.transaction_ready);
    assert!(!tx.ax_executor_enabled);
}

#[test]
#[ignore]
fn i3_i7_real_jvm_agent_premain_uds_handshake_process_verified() {
    use std::io::{BufRead, BufReader};
    use std::os::unix::net::UnixListener;
    use std::process::Command;

    use crate::window_orchestrator::jvm_runtime::JavaRuntimeProbe;
    use crate::window_peer::{peer_identity, process_start_time};

    let env_report = evaluate_java21_environment();
    let JavaRuntimeProbe::Available { version, java_bin } = env_report.probe else {
        panic!("Java 21+ runtime required for real JVM ProcessVerified test");
    };
    println!("[I3_REAL_JVM] using JDK: {version} ({})", java_bin.display());

    let work = std::env::temp_dir().join(format!("i3_real_jvm_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).unwrap();
    let classes_dir = work.join("classes");
    std::fs::create_dir_all(&classes_dir).unwrap();
    let agent_jar = work.join("bus-agent.jar");
    let sock_path = work.join("bus.sock");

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
    assert!(compile.success(), "CombinerBusAgent.java must compile");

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

    let listener = UnixListener::bind(&sock_path).expect("bind UDS");
    let mut seen_loaders = Vec::new();
    let mut children = Vec::new();

    for loader in [LoaderKind::Fabric, LoaderKind::NeoForge, LoaderKind::Forge] {
        let spec = AgentRuntimeSpec {
            loader,
            agent_jar: agent_jar.clone(),
            bus_socket: sock_path.clone(),
            session_id: format!("real-jvm-{}", loader.as_str()),
            read_only_mods_dir: work.clone(),
            isolated_game_dir: work.join(loader.as_str()),
        };
        let mut cmd = Command::new(&java_bin);
        for arg in spec.to_jvm_args() {
            cmd.arg(arg);
        }
        cmd.arg("-cp").arg(&agent_jar).arg("com.jvmcombiner.agent.CombinerBusAgent");
        let child = cmd.spawn().expect("spawn real JVM with -javaagent");
        children.push((loader, child));
    }

    for _ in 0..3 {
        let (stream, _) = listener.accept().expect("accept real JVM agent UDS");
        let peer = peer_identity(&stream).expect("kernel peer_identity for real JVM");
        let _st = process_start_time(peer.pid).expect("process_start_time for real JVM");
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        reader.read_line(&mut line).expect("read agent handshake");
        let v: serde_json::Value = serde_json::from_str(line.trim()).expect("valid JSON");
        assert_eq!(v["kind"], "agent_handshake");
        let loader_str = v["loader"].as_str().unwrap().to_owned();
        println!(
            "[I6_I7_PROCESS_VERIFIED] loader={loader_str} jvm_pid={} peer_pid_version={}",
            peer.pid, peer.pid_version
        );
        seen_loaders.push(loader_str);
    }

    for (_, mut child) in children {
        let status = child.wait().expect("wait JVM child");
        assert!(status.success());
    }
    seen_loaders.sort();
    assert_eq!(seen_loaders, vec!["fabric", "forge", "neoforge"]);
    let _ = std::fs::remove_dir_all(&work);
}
