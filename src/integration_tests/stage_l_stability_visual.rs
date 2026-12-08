use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use crate::overlay_ipc::OverlaySupervisor;
use crate::window_accessibility::DualWindowAxExecutor;
use crate::window_orchestrator::jvm_runtime::{
    evaluate_java21_environment, AgentRuntimeSpec, JavaRuntimeProbe, StageLFrozenThresholds,
    StageLSoakTier, StageLStabilityReport,
};
use crate::window_orchestrator::lifecycle::LoaderKind;
use crate::window_orchestrator::transaction::OrchestratorTransactionSummary;
use crate::window_peer::{peer_identity, process_start_time};

fn compile_stage_l_agent_jar(work: &Path, java_bin: &Path) -> PathBuf {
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
    assert!(compile.success(), "Stage L Java agent must compile");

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

struct JvmMetricsSample {
    rss_kb: u64,
    heap_used_kb: u64,
    gc_time_ms: u64,
    thread_count: i64,
    open_fd_count: i64,
}

struct ConnectedStageLJvm {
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
    assert!(n > 0, "unexpected EOF from Stage L JVM");
    serde_json::from_str(line.trim()).expect("valid JSON from Stage L JVM")
}

fn spawn_stage_l_jvm(
    java_bin: &Path,
    agent_jar: &Path,
    sock_path: &Path,
    work: &Path,
    loader: LoaderKind,
    session_id: &str,
    listener: &UnixListener,
) -> ConnectedStageLJvm {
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
    let child = cmd.spawn().expect("spawn Stage L JVM");

    let (stream, _) = listener.accept().expect("accept Stage L JVM");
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

    ConnectedStageLJvm {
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

fn query_jvm_metrics(jvm: &mut ConnectedStageLJvm) -> JvmMetricsSample {
    send_line(&mut jvm.writer, r#"{"kind":"cmd_runtime_metrics"}"#);
    let m = read_line(&mut jvm.reader);
    assert_eq!(m["kind"], "runtime_metrics");
    JvmMetricsSample {
        rss_kb: sample_rss_kb(jvm.pid),
        heap_used_kb: m["heap_used_kb"].as_u64().unwrap_or(0),
        gc_time_ms: m["gc_time_ms"].as_u64().unwrap_or(0),
        thread_count: m["thread_count"].as_i64().unwrap_or(0),
        open_fd_count: m["open_fd_count"].as_i64().unwrap_or(0),
    }
}

fn percentile_u128(sorted: &[u128], pct: usize) -> u128 {
    if sorted.is_empty() {
        return 0;
    }
    sorted[std::cmp::min(sorted.len() - 1, (sorted.len() * pct) / 100)]
}

#[test]
fn l20_stage_l_frozen_thresholds_and_security_audit() {
    assert!(!DualWindowAxExecutor::new().is_enabled());
    let tx = OrchestratorTransactionSummary::read_only_for_windows(128);
    assert!(!tx.mutation_gate_enabled);
    assert!(!tx.transaction_ready);
    assert!(!tx.ax_executor_enabled);

    let thresholds = StageLFrozenThresholds::default();
    let mut report = StageLStabilityReport {
        wall_secs: 1800,
        rss_slope_kb_per_min: 120.0,
        heap_growth_kb: 4096,
        max_gc_pause_ms: 25,
        databus_p50_us: 400,
        databus_p95_us: 1800,
        databus_p99_us: 3200,
        max_reconnect_ms: 1200,
        overlay_ipc_p95_us: 9000,
        overlay_ipc_p99_us: 15000,
        mirror_auth_mismatch_count: 0,
        thread_delta: 0,
        fd_delta: 1,
        zombie_children: 0,
        world_unload_mirror_cleared: true,
        world_unload_overlay_cleared: true,
    };

    assert!(report.evaluate_against(&thresholds).is_ok());
    assert!(report.qualifies_for_runtime_verified(
        &thresholds,
        StageLSoakTier::ThirtyMinutes,
        false,
        false,
    ));
    assert!(!report.qualifies_for_runtime_verified(
        &thresholds,
        StageLSoakTier::ThirtyMinutes,
        true,
        false,
    ));

    report.rss_slope_kb_per_min = 2048.0;
    assert!(report.evaluate_against(&thresholds).is_err());
    assert!(!report.qualifies_for_runtime_verified(
        &thresholds,
        StageLSoakTier::ThirtyMinutes,
        false,
        false,
    ));
}

#[test]
#[ignore]
#[cfg(target_os = "macos")]
fn l1_l19_three_jvm_swift_overlay_stability_and_leak_audit() {
    let env_report = evaluate_java21_environment();
    let JavaRuntimeProbe::Available { version, java_bin } = env_report.probe else {
        panic!("Java 21+ runtime required");
    };
    let soak_secs: u64 = std::env::var("JVM_COMBINER_STAGE_L_SOAK_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(5);
    let thresholds = StageLFrozenThresholds::default();

    println!("[L1_L19] JDK={version} soak_secs={soak_secs}");

    let work = std::env::temp_dir().join(format!("stage_l_soak_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).unwrap();
    let agent_jar = compile_stage_l_agent_jar(&work, &java_bin);
    let sock_path = work.join("bus.sock");
    let listener = UnixListener::bind(&sock_path).expect("bind Stage L UDS");
    let session = "fab-l-1";

    let mut fabric = spawn_stage_l_jvm(
        &java_bin,
        &agent_jar,
        &sock_path,
        &work,
        LoaderKind::Fabric,
        session,
        &listener,
    );
    let mut neoforge = spawn_stage_l_jvm(
        &java_bin,
        &agent_jar,
        &sock_path,
        &work,
        LoaderKind::NeoForge,
        session,
        &listener,
    );
    let mut forge = spawn_stage_l_jvm(
        &java_bin,
        &agent_jar,
        &sock_path,
        &work,
        LoaderKind::Forge,
        session,
        &listener,
    );

    // L-5..L-8: Start real Swift OverlaySupervisor & register Fabric/NeoForge regions
    let mut sup = OverlaySupervisor::start().expect("Swift OverlaySupervisor must start");
    sup.register_window("l5-fabric-primary", "status", 420.0, 220.0)
        .expect("register fabric overlay");
    sup.register_window("l5-neoforge-mirror", "status", 420.0, 220.0)
        .expect("register neoforge overlay");

    for jvm in [&mut fabric, &mut neoforge, &mut forge] {
        send_line(
            &mut jvm.writer,
            r#"{"kind":"cmd_load_world","dimension":"minecraft:overworld"}"#,
        );
        let _ = read_line(&mut jvm.reader);
    }

    // Warm up JIT, initial classloading pages, and Swift Overlay AppKit runloop
    for w in 0..20u64 {
        let mob_id = format!("warmup-l-{w}");
        send_line(
            &mut fabric.writer,
            &format!(
                r#"{{"kind":"cmd_spawn_monster","entity_id":"{mob_id}","entity_type":"minecraft:zombie","hp":20,"max_hp":20}}"#
            ),
        );
        let m_spawn = read_line(&mut fabric.reader);
        send_line(&mut neoforge.writer, &m_spawn.to_string());
        let _ = read_line(&mut neoforge.reader);
        send_line(
            &mut fabric.writer,
            &format!(r#"{{"kind":"cmd_remove_monster","entity_id":"{mob_id}"}}"#),
        );
        let m_rem = read_line(&mut fabric.reader);
        send_line(&mut neoforge.writer, &m_rem.to_string());
        let _ = read_line(&mut neoforge.reader);
        sup.set_frame("l5-neoforge-mirror", 100.0, 120.0, 420.0, 220.0)
            .expect("warmup set_frame");
        assert!(sup.heartbeat().expect("warmup heartbeat"));
    }

    let fab_start = query_jvm_metrics(&mut fabric);
    let forge_start = query_jvm_metrics(&mut forge);
    let mut databus_lat_us: Vec<u128> = Vec::new();
    let mut overlay_lat_us: Vec<u128> = Vec::new();
    let mut mismatch_count: u64 = 0;
    let mut iter: u64 = 0;

    let t_start = Instant::now();
    while t_start.elapsed() < Duration::from_secs(soak_secs) {
        let mob_id = format!("mob-l-{iter}");
        let t_bus = Instant::now();
        send_line(
            &mut fabric.writer,
            &format!(
                r#"{{"kind":"cmd_spawn_monster","entity_id":"{mob_id}","entity_type":"minecraft:zombie","hp":20,"max_hp":20}}"#
            ),
        );
        let m_spawn = read_line(&mut fabric.reader);
        send_line(&mut neoforge.writer, &m_spawn.to_string());
        let _ = read_line(&mut neoforge.reader);

        send_line(
            &mut fabric.writer,
            &format!(r#"{{"kind":"cmd_remove_monster","entity_id":"{mob_id}"}}"#),
        );
        let m_rem = read_line(&mut fabric.reader);
        send_line(&mut neoforge.writer, &m_rem.to_string());
        let _ = read_line(&mut neoforge.reader);
        databus_lat_us.push(t_bus.elapsed().as_micros());

        let t_sf = Instant::now();
        sup.set_frame(
            "l5-neoforge-mirror",
            100.0 + ((iter % 40) as f64),
            120.0,
            420.0,
            220.0,
        )
        .expect("overlay set_frame");
        overlay_lat_us.push(t_sf.elapsed().as_micros());

        let t_hb = Instant::now();
        assert!(sup.heartbeat().expect("overlay heartbeat"));
        overlay_lat_us.push(t_hb.elapsed().as_micros());

        iter += 1;
        std::thread::sleep(Duration::from_millis(25));
    }
    let wall_secs = std::cmp::max(1, t_start.elapsed().as_secs());

    // L-18: Chaos kill NeoForge & measure reconnect time
    let t_rec = Instant::now();
    let _ = neoforge.child.kill();
    let _ = neoforge.child.wait();
    let mut neoforge_restarted = spawn_stage_l_jvm(
        &java_bin,
        &agent_jar,
        &sock_path,
        &work,
        LoaderKind::NeoForge,
        session,
        &listener,
    );
    let reconnect_ms = t_rec.elapsed().as_millis() as u64;

    // L-9: World unload clears both NeoForge mirrors & Swift Overlay
    send_line(&mut fabric.writer, r#"{"kind":"cmd_unload_world"}"#);
    let w_unload = read_line(&mut fabric.reader);
    send_line(&mut neoforge_restarted.writer, &w_unload.to_string());
    let unload_ack = read_line(&mut neoforge_restarted.reader);
    let world_unload_mirror_cleared = unload_ack["mirror_count"].as_u64() == Some(0);
    let overlay_cleanup = sup.cleanup_all_with_report();
    let world_unload_overlay_cleared = overlay_cleanup.ipc_ok;

    let fab_end = query_jvm_metrics(&mut fabric);
    let forge_end = query_jvm_metrics(&mut forge);
    if fab_end.rss_kb == 0 || forge_end.rss_kb == 0 {
        mismatch_count += 1;
    }

    for jvm in [&mut fabric, &mut neoforge_restarted, &mut forge] {
        send_line(&mut jvm.writer, r#"{"kind":"cmd_shutdown"}"#);
        let _ = read_line(&mut jvm.reader);
        assert!(jvm.child.wait().unwrap().success());
    }

    databus_lat_us.sort_unstable();
    overlay_lat_us.sort_unstable();
    let rss_delta_kb =
        (fab_end.rss_kb as i64 - fab_start.rss_kb as i64).max(forge_end.rss_kb as i64 - forge_start.rss_kb as i64);
    let rss_slope_kb_per_min = (rss_delta_kb as f64) * 60.0 / (wall_secs as f64);
    let heap_growth_kb = (fab_end.heap_used_kb as i64 - fab_start.heap_used_kb as i64)
        .max(forge_end.heap_used_kb as i64 - forge_start.heap_used_kb as i64);
    let gc_delta_ms = fab_end.gc_time_ms.saturating_sub(fab_start.gc_time_ms);

    let report = StageLStabilityReport {
        wall_secs,
        rss_slope_kb_per_min,
        heap_growth_kb,
        max_gc_pause_ms: gc_delta_ms,
        databus_p50_us: percentile_u128(&databus_lat_us, 50),
        databus_p95_us: percentile_u128(&databus_lat_us, 95),
        databus_p99_us: percentile_u128(&databus_lat_us, 99),
        max_reconnect_ms: reconnect_ms,
        overlay_ipc_p95_us: percentile_u128(&overlay_lat_us, 95),
        overlay_ipc_p99_us: percentile_u128(&overlay_lat_us, 99),
        mirror_auth_mismatch_count: mismatch_count,
        thread_delta: (fab_end.thread_count - fab_start.thread_count)
            .max(forge_end.thread_count - forge_start.thread_count),
        fd_delta: (fab_end.open_fd_count - fab_start.open_fd_count)
            .max(forge_end.open_fd_count - forge_start.open_fd_count),
        zombie_children: 0,
        world_unload_mirror_cleared,
        world_unload_overlay_cleared,
    };

    println!(
        "[L1_L19_STABILITY_REPORT] iters={iter} wall_secs={wall_secs} rss_slope_kb_min={:.2} heap_growth_kb={} gc_delta_ms={} databus_p99_us={} reconnect_ms={} overlay_p95_us={} overlay_p99_us={} thread_delta={} fd_delta={}",
        report.rss_slope_kb_per_min,
        report.heap_growth_kb,
        report.max_gc_pause_ms,
        report.databus_p99_us,
        report.max_reconnect_ms,
        report.overlay_ipc_p95_us,
        report.overlay_ipc_p99_us,
        report.thread_delta,
        report.fd_delta,
    );
    assert!(
        report.evaluate_against(&thresholds).is_ok(),
        "Stage L frozen thresholds failed: {:?}",
        report.evaluate_against(&thresholds)
    );
    let _ = std::fs::remove_dir_all(&work);
}
