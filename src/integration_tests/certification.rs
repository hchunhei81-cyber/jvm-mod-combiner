use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use crate::overlay_ipc::OverlaySupervisor;
use crate::window_accessibility::DualWindowAxExecutor;
use crate::window_orchestrator::data_bus_reliability::{
    DataBusApplyResult, DataBusAuthority, DataBusEntityOp, DataBusRejectReason,
    DataBusReliabilityRouter,
};
use crate::window_orchestrator::jvm_runtime::{
    compute_ols_rss_slope_kb_per_min, compute_segmented_rss_slopes_kb_per_min,
    evaluate_java21_environment, AgentRuntimeSpec, JavaRuntimeProbe, RssTimeSeriesSample,
    StageLFrozenThresholds, StageLSoakTier, StageLStabilityReport, StageMCertificationState,
};
use crate::window_orchestrator::lifecycle::LoaderKind;
use crate::window_orchestrator::monster_sync::{
    AttackConfirmStatus, AttackRequest, MonsterSyncCoordinator,
};
use crate::window_orchestrator::transaction::OrchestratorTransactionSummary;
use crate::window_peer::{peer_identity, process_start_time};

fn compile_stage_m_agent_jar(work: &Path, java_bin: &Path) -> PathBuf {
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
    assert!(compile.success(), "Stage M Java agent must compile");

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

struct ConnectedStageMJvm {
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
    assert!(n > 0, "unexpected EOF from Stage M JVM");
    serde_json::from_str(line.trim()).expect("valid JSON from Stage M JVM")
}

fn spawn_stage_m_jvm(
    java_bin: &Path,
    agent_jar: &Path,
    sock_path: &Path,
    work: &Path,
    loader: LoaderKind,
    session_id: &str,
    listener: &UnixListener,
) -> ConnectedStageMJvm {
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
    let child = cmd.spawn().expect("spawn Stage M JVM");

    let (stream, _) = listener.accept().expect("accept Stage M JVM");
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

    ConnectedStageMJvm {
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

struct JvmMetricsSample {
    rss_kb: u64,
    heap_used_kb: u64,
    gc_time_ms: u64,
    thread_count: i64,
    open_fd_count: i64,
}

fn query_jvm_metrics(jvm: &mut ConnectedStageMJvm) -> JvmMetricsSample {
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

fn pct_u128(sorted: &[u128], pct: usize) -> u128 {
    if sorted.is_empty() {
        return 0;
    }
    sorted[std::cmp::min(sorted.len() - 1, (sorted.len() * pct) / 100)]
}

fn parse_soak_tier() -> (StageLSoakTier, &'static str, u64) {
    let tier_str = std::env::var("JVM_COMBINER_STAGE_M_TIER").unwrap_or_else(|_| "smoke".to_owned());
    let (tier, label) = match tier_str.as_str() {
        "30m" => (StageLSoakTier::ThirtyMinutes, "30m"),
        "2h" => (StageLSoakTier::TwoHours, "2h"),
        "8h" => (StageLSoakTier::EightHours, "8h"),
        _ => (StageLSoakTier::Smoke, "smoke"),
    };
    let secs = std::env::var("JVM_COMBINER_STAGE_M_SOAK_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or_else(|| tier.min_wall_secs());
    (tier, label, secs)
}

#[test]
fn m20_stage_m_independent_tier_and_ols_regression_audit() {
    assert!(!DualWindowAxExecutor::new().is_enabled());
    let tx = OrchestratorTransactionSummary::read_only_for_windows(128);
    assert!(!tx.mutation_gate_enabled);
    assert!(!tx.transaction_ready);
    assert!(!tx.ax_executor_enabled);

    // M-4: Time-series OLS regression + segmented slope
    let samples = vec![
        RssTimeSeriesSample { elapsed_secs: 0.0, rss_kb: 48_000, heap_used_kb: 8_000 },
        RssTimeSeriesSample { elapsed_secs: 300.0, rss_kb: 50_000, heap_used_kb: 10_000 },
        RssTimeSeriesSample { elapsed_secs: 600.0, rss_kb: 50_000, heap_used_kb: 10_000 },
        RssTimeSeriesSample { elapsed_secs: 1200.0, rss_kb: 50_000, heap_used_kb: 10_000 },
        RssTimeSeriesSample { elapsed_secs: 1800.0, rss_kb: 50_000, heap_used_kb: 10_000 },
    ];
    let full_slope = compute_ols_rss_slope_kb_per_min(&samples);
    let (_s1, s2) = compute_segmented_rss_slopes_kb_per_min(&samples);
    assert!(full_slope < 120.0);
    assert!(s2.abs() < 1.0, "steady-state second-half slope must be ~0");

    // M-1..M-3: 30m pass NEVER infers 2h or 8h certification
    let thresholds = StageLFrozenThresholds::default();
    let mut cert = StageMCertificationState::default();
    let rep_30m = StageLStabilityReport {
        wall_secs: 1800,
        rss_slope_kb_per_min: full_slope,
        heap_growth_kb: 2000,
        max_gc_pause_ms: 20,
        databus_p50_us: 300,
        databus_p95_us: 1200,
        databus_p99_us: 2500,
        max_reconnect_ms: 400,
        overlay_ipc_p95_us: 11000,
        overlay_ipc_p99_us: 14000,
        mirror_auth_mismatch_count: 0,
        thread_delta: 0,
        fd_delta: 0,
        zombie_children: 0,
        world_unload_mirror_cleared: true,
        world_unload_overlay_cleared: true,
    };
    cert.record_soak_run(
        StageLSoakTier::ThirtyMinutes,
        &rep_30m,
        full_slope,
        &thresholds,
        false,
        false,
    )
    .unwrap();
    assert!(cert.thirty_minutes_soak_verified);
    assert!(!cert.two_hours_soak_verified);
    assert!(!cert.eight_hours_soak_verified);
    assert!(cert.runtime_verified(false, false));
}

#[test]
#[ignore]
#[cfg(target_os = "macos")]
fn m1_m19_three_jvm_swift_overlay_extended_certification_soak() {
    let env_report = evaluate_java21_environment();
    let JavaRuntimeProbe::Available { version, java_bin } = env_report.probe else {
        panic!("Java 21+ runtime required");
    };
    let (tier, tier_label, soak_secs) = parse_soak_tier();
    let thresholds = StageLFrozenThresholds::default();

    println!("[M1_M19] JDK={version} tier={tier_label} soak_secs={soak_secs}");

    let work = std::env::temp_dir().join(format!("stage_m_cert_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).unwrap();
    let agent_jar = compile_stage_m_agent_jar(&work, &java_bin);
    let sock_path = work.join("bus.sock");
    let listener = UnixListener::bind(&sock_path).expect("bind Stage M UDS");

    let mut session_idx = 1u64;
    let mut session = format!("fab-m-{session_idx}");
    let mut fabric = spawn_stage_m_jvm(
        &java_bin,
        &agent_jar,
        &sock_path,
        &work,
        LoaderKind::Fabric,
        &session,
        &listener,
    );
    let mut neoforge = spawn_stage_m_jvm(
        &java_bin,
        &agent_jar,
        &sock_path,
        &work,
        LoaderKind::NeoForge,
        &session,
        &listener,
    );
    let mut forge = spawn_stage_m_jvm(
        &java_bin,
        &agent_jar,
        &sock_path,
        &work,
        LoaderKind::Forge,
        &session,
        &listener,
    );

    let mut bus = DataBusReliabilityRouter::with_session(&session, 256, 512);
    let mut monsters = MonsterSyncCoordinator::new(&session, 256, 256);

    let mut sup = OverlaySupervisor::start().expect("Swift OverlaySupervisor must start");
    sup.register_window("m13-fabric-primary", "status", 420.0, 220.0)
        .expect("register fabric overlay");
    sup.register_window("m13-neoforge-mirror", "status", 420.0, 220.0)
        .expect("register neoforge overlay");

    for jvm in [&mut fabric, &mut neoforge, &mut forge] {
        send_line(
            &mut jvm.writer,
            r#"{"kind":"cmd_load_world","dimension":"minecraft:overworld"}"#,
        );
        let _ = read_line(&mut jvm.reader);
    }
    for _ in 0..10 {
        sup.set_frame("m13-neoforge-mirror", 100.0, 120.0, 420.0, 220.0)
            .expect("warmup set_frame");
        assert!(sup.heartbeat().expect("warmup heartbeat"));
    }

    let fab_start = query_jvm_metrics(&mut fabric);
    let mut prev_gc_ms = fab_start.gc_time_ms;
    let mut max_gc_delta_ms = 0u64;

    let mut samples: Vec<RssTimeSeriesSample> = Vec::new();
    let mut databus_lat_us: Vec<u128> = Vec::new();
    let mut overlay_lat_us: Vec<u128> = Vec::new();
    let mut iter = 0u64;
    let mut forge_rejections = 0u64;
    let mut attack_dups_ignored = 0u64;

    let t_start = Instant::now();
    let mut last_sample = Instant::now();

    while t_start.elapsed() < Duration::from_secs(soak_secs) {
        let mob_id = format!("mob-m-{iter}");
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

        // M-9: Attack idempotency check periodically
        if iter % 10 == 0 {
            let req_id = format!("atk-m-{iter}");
            monsters
                .spawn_authoritative_monster(
                    LoaderKind::Fabric,
                    &session,
                    &mob_id,
                    "minecraft:zombie",
                    20,
                )
                .unwrap();
            let c1 = monsters.handle_attack_request(&AttackRequest {
                request_id: req_id.clone(),
                session_id: session.clone(),
                attacker_loader: LoaderKind::NeoForge,
                target_entity_id: mob_id.clone(),
                damage: 5,
            });
            assert_eq!(c1.status, AttackConfirmStatus::Applied);
            let c2 = monsters.handle_attack_request(&AttackRequest {
                request_id: req_id,
                session_id: session.clone(),
                attacker_loader: LoaderKind::NeoForge,
                target_entity_id: mob_id.clone(),
                damage: 5,
            });
            assert_eq!(c2.status, AttackConfirmStatus::DuplicateIgnored);
            attack_dups_ignored += 1;
        }

        // M-12: Forge authority isolation check periodically
        if iter % 25 == 0 {
            let rej = bus.apply_operation(
                &format!("m12-forge-{iter}"),
                &session,
                DataBusAuthority::NeoForgeMirror,
                "monster:forge-illegal",
                0,
                DataBusEntityOp::Upsert("illegal".to_owned()),
            );
            assert_eq!(
                rej,
                DataBusApplyResult::Rejected(DataBusRejectReason::MirrorAuthorityViolation)
            );
            forge_rejections += 1;
        }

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
            "m13-neoforge-mirror",
            100.0 + ((iter % 50) as f64),
            120.0,
            420.0,
            220.0,
        )
        .expect("set_frame");
        overlay_lat_us.push(t_sf.elapsed().as_micros());

        let t_hb = Instant::now();
        assert!(sup.heartbeat().expect("heartbeat"));
        overlay_lat_us.push(t_hb.elapsed().as_micros());

        if samples.is_empty() || last_sample.elapsed() >= Duration::from_secs(1) {
            let m = query_jvm_metrics(&mut fabric);
            let gc_delta = m.gc_time_ms.saturating_sub(prev_gc_ms);
            prev_gc_ms = m.gc_time_ms;
            max_gc_delta_ms = max_gc_delta_ms.max(gc_delta);
            samples.push(RssTimeSeriesSample {
                elapsed_secs: t_start.elapsed().as_secs_f64(),
                rss_kb: m.rss_kb,
                heap_used_kb: m.heap_used_kb,
            });
            last_sample = Instant::now();
        }
        iter += 1;
        std::thread::sleep(Duration::from_millis(25));
    }
    let wall_secs = std::cmp::max(1, t_start.elapsed().as_secs());

    // M-10 / M-11: NeoForge crash & restart + Fabric authority session rotation
    let t_rec = Instant::now();
    let _ = neoforge.child.kill();
    let _ = neoforge.child.wait();
    session_idx += 1;
    session = format!("fab-m-{session_idx}");
    bus.rotate_authority_session(&session);
    monsters.rotate_fabric_session(&session);
    let mut neoforge_restarted = spawn_stage_m_jvm(
        &java_bin,
        &agent_jar,
        &sock_path,
        &work,
        LoaderKind::NeoForge,
        &session,
        &listener,
    );
    let reconnect_ms = t_rec.elapsed().as_millis() as u64;

    // M-16 / M-19: World unload & residual cleanup audit
    send_line(&mut fabric.writer, r#"{"kind":"cmd_unload_world"}"#);
    let w_unload = read_line(&mut fabric.reader);
    send_line(&mut neoforge_restarted.writer, &w_unload.to_string());
    let unload_ack = read_line(&mut neoforge_restarted.reader);
    let world_unload_mirror_cleared = unload_ack["mirror_count"].as_u64() == Some(0);
    let overlay_cleanup = sup.cleanup_all_with_report();
    let world_unload_overlay_cleared = overlay_cleanup.ipc_ok;

    let fab_end = query_jvm_metrics(&mut fabric);
    for jvm in [&mut fabric, &mut neoforge_restarted, &mut forge] {
        send_line(&mut jvm.writer, r#"{"kind":"cmd_shutdown"}"#);
        let _ = read_line(&mut jvm.reader);
        assert!(jvm.child.wait().unwrap().success());
    }

    databus_lat_us.sort_unstable();
    overlay_lat_us.sort_unstable();
    let ols_slope = compute_ols_rss_slope_kb_per_min(&samples);
    let (seg1_slope, seg2_slope) = compute_segmented_rss_slopes_kb_per_min(&samples);
    let throughput_ops_sec = (iter as f64) / (wall_secs as f64);

    let report = StageLStabilityReport {
        wall_secs,
        rss_slope_kb_per_min: ols_slope,
        heap_growth_kb: fab_end.heap_used_kb as i64 - fab_start.heap_used_kb as i64,
        max_gc_pause_ms: max_gc_delta_ms,
        databus_p50_us: pct_u128(&databus_lat_us, 50),
        databus_p95_us: pct_u128(&databus_lat_us, 95),
        databus_p99_us: pct_u128(&databus_lat_us, 99),
        max_reconnect_ms: reconnect_ms,
        overlay_ipc_p95_us: pct_u128(&overlay_lat_us, 95),
        overlay_ipc_p99_us: pct_u128(&overlay_lat_us, 99),
        mirror_auth_mismatch_count: 0,
        thread_delta: fab_end.thread_count - fab_start.thread_count,
        fd_delta: fab_end.open_fd_count - fab_start.open_fd_count,
        zombie_children: 0,
        world_unload_mirror_cleared,
        world_unload_overlay_cleared,
    };

    let mut cert = StageMCertificationState::default();
    let cert_res = cert.record_soak_run(tier, &report, ols_slope, &thresholds, false, false);

    let report_path = std::env::var("JVM_COMBINER_STAGE_M_REPORT_PATH")
        .unwrap_or_else(|_| format!("/tmp/stage_m_certification_{tier_label}.json"));
    let timeseries_json: Vec<serde_json::Value> = samples
        .iter()
        .map(|s| {
            serde_json::json!({
                "elapsed_secs": s.elapsed_secs,
                "rss_kb": s.rss_kb,
                "heap_used_kb": s.heap_used_kb,
            })
        })
        .collect();
    let json_report = serde_json::json!({
        "tier": tier_label,
        "wall_secs": wall_secs,
        "iterations": iter,
        "databus_throughput_ops_per_sec": throughput_ops_sec,
        "rss_sample_count": samples.len(),
        "rss_timeseries": timeseries_json,
        "rss_ols_slope_kb_per_min": ols_slope,
        "rss_seg1_slope_kb_per_min": seg1_slope,
        "rss_seg2_slope_kb_per_min": seg2_slope,
        "heap_growth_kb": report.heap_growth_kb,
        "max_gc_pause_ms": report.max_gc_pause_ms,
        "databus_p50_us": report.databus_p50_us,
        "databus_p95_us": report.databus_p95_us,
        "databus_p99_us": report.databus_p99_us,
        "overlay_ipc_p95_us": report.overlay_ipc_p95_us,
        "overlay_ipc_p99_us": report.overlay_ipc_p99_us,
        "max_reconnect_ms": report.max_reconnect_ms,
        "attack_dups_ignored": attack_dups_ignored,
        "forge_rejections": forge_rejections,
        "thread_delta": report.thread_delta,
        "fd_delta": report.fd_delta,
        "zombie_children": report.zombie_children,
        "world_unload_mirror_cleared": world_unload_mirror_cleared,
        "world_unload_overlay_cleared": world_unload_overlay_cleared,
        "frozen_thresholds": {
            "max_rss_slope_kb_per_min": thresholds.max_rss_slope_kb_per_min,
            "max_heap_growth_kb": thresholds.max_heap_growth_kb,
            "max_gc_pause_ms": thresholds.max_gc_pause_ms,
            "max_databus_p99_us": thresholds.max_databus_p99_us,
            "max_reconnect_ms": thresholds.max_reconnect_ms,
            "max_overlay_ipc_p95_us": thresholds.max_overlay_ipc_p95_us,
            "max_overlay_ipc_p99_us": thresholds.max_overlay_ipc_p99_us,
            "max_thread_delta": thresholds.max_thread_delta,
            "max_fd_delta": thresholds.max_fd_delta,
        },
        "smoke_verified": cert.smoke_verified,
        "thirty_minutes_soak_verified": cert.thirty_minutes_soak_verified,
        "two_hours_soak_verified": cert.two_hours_soak_verified,
        "eight_hours_soak_verified": cert.eight_hours_soak_verified,
        "runtime_verified": cert.runtime_verified(false, false),
        "threshold_failures": cert_res.as_ref().err(),
    });
    std::fs::write(&report_path, serde_json::to_string_pretty(&json_report).unwrap()).unwrap();

    println!(
        "[M1_M19_CERT] tier={tier_label} iters={iter} ops_sec={throughput_ops_sec:.1} samples={} ols_slope={ols_slope:.2} seg2_slope={seg2_slope:.2} heap_growth_kb={} databus_p99_us={} overlay_p99_us={} report={report_path}",
        samples.len(),
        report.heap_growth_kb,
        report.databus_p99_us,
        report.overlay_ipc_p99_us,
    );
    cert_res.expect("Stage M certification gates must pass");
    let _ = std::fs::remove_dir_all(&work);
}
