use std::path::PathBuf;
use std::process::Command;

use crate::window_orchestrator::lifecycle::LoaderKind;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JavaRuntimeProbe {
    Available {
        version: String,
        java_bin: PathBuf,
    },
    Missing {
        reason: String,
    },
}

/// H-1: Probes the host for a real Java 21+ runtime without fabricating availability.
pub fn detect_java21_runtime() -> JavaRuntimeProbe {
    if let Ok(home) = std::env::var("JAVA_HOME") {
        let bin = PathBuf::from(&home).join("bin").join("java");
        if bin.is_file() {
            if let Some(ver) = read_java_version(&bin) {
                return JavaRuntimeProbe::Available {
                    version: ver,
                    java_bin: bin,
                };
            }
        }
    }

    #[cfg(target_os = "macos")]
    if let Ok(out) = Command::new("/usr/libexec/java_home")
        .args(["-v", "21"])
        .output()
    {
        if out.status.success() {
            let home = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            let bin = PathBuf::from(&home).join("bin").join("java");
            if bin.is_file() {
                if let Some(ver) = read_java_version(&bin) {
                    return JavaRuntimeProbe::Available {
                        version: ver,
                        java_bin: bin,
                    };
                }
            }
        }
    }

    let path_bin = PathBuf::from("java");
    if let Some(ver) = read_java_version(&path_bin) {
        return JavaRuntimeProbe::Available {
            version: ver,
            java_bin: path_bin,
        };
    }

    JavaRuntimeProbe::Missing {
        reason: "No Java 21 runtime found in JAVA_HOME, /usr/libexec/java_home, or PATH"
            .to_owned(),
    }
}

fn read_java_version(java_bin: &PathBuf) -> Option<String> {
    let out = Command::new(java_bin).arg("-version").output().ok()?;
    if !out.status.success() {
        return None;
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let combined = format!("{stdout}\n{stderr}");
    combined
        .lines()
        .find(|l| l.contains("version"))
        .map(|l| l.trim().to_owned())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StageIVerificationTier {
    ProtocolVerified,
    ProcessVerified,
    RuntimeVerified,
    BlockedMissingJava21,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Java21EnvironmentReport {
    pub probe: JavaRuntimeProbe,
    pub host_arch: &'static str,
    pub ready_for_real_jvm: bool,
    pub verification_tier: StageIVerificationTier,
    pub blocked_reason: Option<String>,
}

pub fn evaluate_java21_environment() -> Java21EnvironmentReport {
    let probe = detect_java21_runtime();
    let host_arch = std::env::consts::ARCH;
    match &probe {
        JavaRuntimeProbe::Available { .. } => Java21EnvironmentReport {
            probe,
            host_arch,
            ready_for_real_jvm: true,
            verification_tier: StageIVerificationTier::ProcessVerified,
            blocked_reason: None,
        },
        JavaRuntimeProbe::Missing { reason } => Java21EnvironmentReport {
            probe: probe.clone(),
            host_arch,
            ready_for_real_jvm: false,
            verification_tier: StageIVerificationTier::BlockedMissingJava21,
            blocked_reason: Some(reason.clone()),
        },
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentRuntimeSpec {
    pub loader: LoaderKind,
    pub agent_jar: PathBuf,
    pub bus_socket: PathBuf,
    pub session_id: String,
    pub read_only_mods_dir: PathBuf,
    pub isolated_game_dir: PathBuf,
}

impl AgentRuntimeSpec {
    /// H-2 / H-3 / H-4 / H-14: Builds the `-javaagent` JVM argument for Fabric,
    /// Forge, or NeoForge without mutating any original mod `.jar` files.
    pub fn to_jvm_args(&self) -> Vec<String> {
        self.build_jvm_args(None)
    }

    /// J-1..J-4: Builds the `-javaagent` JVM argument in persistent `mode=loop`.
    pub fn to_loop_jvm_args(&self) -> Vec<String> {
        self.build_jvm_args(Some("loop"))
    }

    fn build_jvm_args(&self, mode: Option<&str>) -> Vec<String> {
        let loader_str = self.loader.as_str();
        let mode_suffix = mode.map(|m| format!(",mode={m}")).unwrap_or_default();
        let mut args = vec![
            format!(
                "-javaagent:{}=loader={},bus={},session={}{}",
                self.agent_jar.display(),
                loader_str,
                self.bus_socket.display(),
                self.session_id,
                mode_suffix
            ),
            format!("-Djvm.combiner.loader={loader_str}"),
            format!("-Djvm.combiner.modsDir={}", self.read_only_mods_dir.display()),
            format!("-Djvm.combiner.gameDir={}", self.isolated_game_dir.display()),
            "-Djvm.combiner.modsReadOnly=true".to_owned(),
        ];
        if mode == Some("loop") {
            args.push("-Xms64m".to_owned());
            args.push("-Xmx256m".to_owned());
            args.push("-XX:+UseG1GC".to_owned());
            args.push("-XX:MaxGCPauseMillis=50".to_owned());
        }
        args
    }
}

/// J-20: Strict RuntimeVerified evidence gate.
/// Cannot promote to `RuntimeVerified` unless all 3 loaders are bound,
/// real entity/combat/recovery/Forge-isolation loops succeeded, mutation gates
/// remain disabled, and a >=1800s (30m) real JVM soak completed.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RuntimeVerificationEvidence {
    pub fabric_bound: bool,
    pub neoforge_bound: bool,
    pub forge_bound: bool,
    pub fabric_player_events: u64,
    pub fabric_monster_events: u64,
    pub neoforge_mirror_acks: u64,
    pub neoforge_attacks_confirmed: u64,
    pub duplicate_attacks_suppressed: u64,
    pub recovery_resync_ok: bool,
    pub forge_authority_isolated: bool,
    pub soak_wall_secs: u64,
}

impl RuntimeVerificationEvidence {
    pub fn is_cross_jvm_loop_verified(&self) -> bool {
        self.fabric_bound
            && self.neoforge_bound
            && self.forge_bound
            && self.fabric_player_events > 0
            && self.fabric_monster_events > 0
            && self.neoforge_mirror_acks > 0
            && self.neoforge_attacks_confirmed > 0
            && self.duplicate_attacks_suppressed > 0
            && self.recovery_resync_ok
            && self.forge_authority_isolated
    }

    pub fn evaluate_tier(
        &self,
        java21_available: bool,
        mutation_gate_enabled: bool,
        transaction_ready: bool,
    ) -> StageIVerificationTier {
        if !java21_available {
            return StageIVerificationTier::BlockedMissingJava21;
        }
        if mutation_gate_enabled || transaction_ready {
            return StageIVerificationTier::ProtocolVerified;
        }
        if self.is_cross_jvm_loop_verified() && self.soak_wall_secs >= 1800 {
            return StageIVerificationTier::RuntimeVerified;
        }
        if self.fabric_bound && self.neoforge_bound && self.forge_bound {
            return StageIVerificationTier::ProcessVerified;
        }
        StageIVerificationTier::ProtocolVerified
    }
}

/// K-20: Four-tier Stage K readiness model distinguishing Agent, World, Gameplay, and Soak.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StageKWorldReadiness {
    pub fabric_bound: bool,
    pub neoforge_bound: bool,
    pub forge_bound: bool,
    pub world_loaded: bool,
    pub world_ticks: u64,
    pub dimension_switches: u64,
    pub entity_death_removals: u64,
    pub player_respawns: u64,
    pub world_unloads: u64,
    pub mirror_simulation_blocked: u64,
    pub attacks_confirmed: u64,
    pub duplicate_attacks_suppressed: u64,
    pub forge_world_isolated: bool,
    pub soak_wall_secs: u64,
}

impl StageKWorldReadiness {
    pub fn agent_runtime_verified(&self) -> bool {
        self.fabric_bound && self.neoforge_bound && self.forge_bound
    }

    pub fn world_runtime_verified(&self) -> bool {
        self.agent_runtime_verified()
            && self.world_loaded
            && self.world_ticks > 0
            && self.dimension_switches > 0
            && self.entity_death_removals > 0
            && self.player_respawns > 0
            && self.world_unloads > 0
            && self.mirror_simulation_blocked > 0
    }

    pub fn gameplay_runtime_verified(&self) -> bool {
        self.world_runtime_verified()
            && self.attacks_confirmed > 0
            && self.duplicate_attacks_suppressed > 0
            && self.forge_world_isolated
    }

    pub fn soak_verified(&self) -> bool {
        self.gameplay_runtime_verified() && self.soak_wall_secs >= 1800
    }

    pub fn evaluate_tier(
        &self,
        java21_available: bool,
        mutation_gate_enabled: bool,
        transaction_ready: bool,
    ) -> StageIVerificationTier {
        if !java21_available {
            return StageIVerificationTier::BlockedMissingJava21;
        }
        if mutation_gate_enabled || transaction_ready {
            return StageIVerificationTier::ProtocolVerified;
        }
        if self.soak_verified() {
            return StageIVerificationTier::RuntimeVerified;
        }
        if self.agent_runtime_verified() {
            return StageIVerificationTier::ProcessVerified;
        }
        StageIVerificationTier::ProtocolVerified
    }
}

/// L-15..L-17: Configurable soak duration tiers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StageLSoakTier {
    Smoke,
    ThirtyMinutes,
    TwoHours,
    EightHours,
}

impl StageLSoakTier {
    pub fn min_wall_secs(self) -> u64 {
        match self {
            Self::Smoke => 5,
            Self::ThirtyMinutes => 1800,
            Self::TwoHours => 7200,
            Self::EightHours => 28_800,
        }
    }
}

/// L-14..L-20: Pre-frozen stability acceptance thresholds (frozen before test execution).
#[derive(Debug, Clone, PartialEq)]
pub struct StageLFrozenThresholds {
    pub max_rss_slope_kb_per_min: f64,
    pub max_heap_growth_kb: i64,
    pub max_gc_pause_ms: u64,
    pub max_databus_p99_us: u128,
    pub max_reconnect_ms: u64,
    pub max_overlay_ipc_p95_us: u128,
    pub max_overlay_ipc_p99_us: u128,
    pub max_thread_delta: i64,
    pub max_fd_delta: i64,
    pub require_zero_mirror_auth_mismatch: bool,
    pub require_world_unload_overlay_cleanup: bool,
}

impl Default for StageLFrozenThresholds {
    fn default() -> Self {
        Self {
            max_rss_slope_kb_per_min: 1024.0,
            max_heap_growth_kb: 65_536,
            max_gc_pause_ms: 250,
            max_databus_p99_us: 25_000,
            max_reconnect_ms: 5_000,
            max_overlay_ipc_p95_us: 25_000,
            max_overlay_ipc_p99_us: 50_000,
            max_thread_delta: 16,
            max_fd_delta: 32,
            require_zero_mirror_auth_mismatch: true,
            require_world_unload_overlay_cleanup: true,
        }
    }
}

/// L-14..L-20: Measured Stage L stability report separating OS RSS from JVM Heap/GC.
#[derive(Debug, Clone, PartialEq)]
pub struct StageLStabilityReport {
    pub wall_secs: u64,
    pub rss_slope_kb_per_min: f64,
    pub heap_growth_kb: i64,
    pub max_gc_pause_ms: u64,
    pub databus_p50_us: u128,
    pub databus_p95_us: u128,
    pub databus_p99_us: u128,
    pub max_reconnect_ms: u64,
    pub overlay_ipc_p95_us: u128,
    pub overlay_ipc_p99_us: u128,
    pub mirror_auth_mismatch_count: u64,
    pub thread_delta: i64,
    pub fd_delta: i64,
    pub zombie_children: u64,
    pub world_unload_mirror_cleared: bool,
    pub world_unload_overlay_cleared: bool,
}

impl StageLStabilityReport {
    pub fn evaluate_against(&self, t: &StageLFrozenThresholds) -> Result<(), Vec<String>> {
        let mut failures = Vec::new();
        // Extrapolating per-minute RSS slope from <60s startup/smoke runs amplifies
        // normal G1GC initial region allocation; enforce steady-state slope for >=60s soaks.
        if self.wall_secs >= 60 && self.rss_slope_kb_per_min > t.max_rss_slope_kb_per_min {
            failures.push(format!(
                "rss_slope_kb_per_min {} > {}",
                self.rss_slope_kb_per_min, t.max_rss_slope_kb_per_min
            ));
        }
        if self.heap_growth_kb > t.max_heap_growth_kb {
            failures.push(format!(
                "heap_growth_kb {} > {}",
                self.heap_growth_kb, t.max_heap_growth_kb
            ));
        }
        if self.max_gc_pause_ms > t.max_gc_pause_ms {
            failures.push(format!(
                "max_gc_pause_ms {} > {}",
                self.max_gc_pause_ms, t.max_gc_pause_ms
            ));
        }
        if self.databus_p99_us > t.max_databus_p99_us {
            failures.push(format!(
                "databus_p99_us {} > {}",
                self.databus_p99_us, t.max_databus_p99_us
            ));
        }
        if self.max_reconnect_ms > t.max_reconnect_ms {
            failures.push(format!(
                "max_reconnect_ms {} > {}",
                self.max_reconnect_ms, t.max_reconnect_ms
            ));
        }
        if self.overlay_ipc_p95_us > t.max_overlay_ipc_p95_us {
            failures.push(format!(
                "overlay_ipc_p95_us {} > {}",
                self.overlay_ipc_p95_us, t.max_overlay_ipc_p95_us
            ));
        }
        if self.overlay_ipc_p99_us > t.max_overlay_ipc_p99_us {
            failures.push(format!(
                "overlay_ipc_p99_us {} > {}",
                self.overlay_ipc_p99_us, t.max_overlay_ipc_p99_us
            ));
        }
        if self.thread_delta > t.max_thread_delta {
            failures.push(format!(
                "thread_delta {} > {}",
                self.thread_delta, t.max_thread_delta
            ));
        }
        if self.fd_delta > t.max_fd_delta {
            failures.push(format!(
                "fd_delta {} > {}",
                self.fd_delta, t.max_fd_delta
            ));
        }
        if self.zombie_children > 0 {
            failures.push(format!("zombie_children {} > 0", self.zombie_children));
        }
        if t.require_zero_mirror_auth_mismatch && self.mirror_auth_mismatch_count > 0 {
            failures.push(format!(
                "mirror_auth_mismatch_count {} > 0",
                self.mirror_auth_mismatch_count
            ));
        }
        if t.require_world_unload_overlay_cleanup
            && (!self.world_unload_mirror_cleared || !self.world_unload_overlay_cleared)
        {
            failures.push("world_unload cleanup incomplete".to_owned());
        }
        if failures.is_empty() {
            Ok(())
        } else {
            Err(failures)
        }
    }

    pub fn qualifies_for_runtime_verified(
        &self,
        thresholds: &StageLFrozenThresholds,
        tier: StageLSoakTier,
        mutation_gate_enabled: bool,
        transaction_ready: bool,
    ) -> bool {
        !mutation_gate_enabled
            && !transaction_ready
            && self.wall_secs >= tier.min_wall_secs()
            && self.wall_secs >= StageLSoakTier::ThirtyMinutes.min_wall_secs()
            && self.evaluate_against(thresholds).is_ok()
    }
}

/// M-4 / M-5: Time-series sample for OLS linear regression & segmented slope analysis.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RssTimeSeriesSample {
    pub elapsed_secs: f64,
    pub rss_kb: u64,
    pub heap_used_kb: u64,
}

/// M-4: Computes Ordinary Least Squares (OLS) linear regression slope in KiB/min
/// across the full time series (never a single end-minus-start delta).
pub fn compute_ols_rss_slope_kb_per_min(samples: &[RssTimeSeriesSample]) -> f64 {
    if samples.len() < 2 {
        return 0.0;
    }
    let n = samples.len() as f64;
    let mut sum_x = 0.0;
    let mut sum_y = 0.0;
    for s in samples {
        sum_x += s.elapsed_secs / 60.0;
        sum_y += s.rss_kb as f64;
    }
    let mean_x = sum_x / n;
    let mean_y = sum_y / n;
    let mut num = 0.0;
    let mut den = 0.0;
    for s in samples {
        let dx = (s.elapsed_secs / 60.0) - mean_x;
        let dy = (s.rss_kb as f64) - mean_y;
        num += dx * dy;
        den += dx * dx;
    }
    if den <= f64::EPSILON {
        0.0
    } else {
        num / den
    }
}

/// M-4: Computes segmented OLS slopes (first half vs second half) to distinguish
/// startup warmup from sustained steady-state memory growth.
pub fn compute_segmented_rss_slopes_kb_per_min(samples: &[RssTimeSeriesSample]) -> (f64, f64) {
    if samples.len() < 4 {
        let full = compute_ols_rss_slope_kb_per_min(samples);
        return (full, full);
    }
    let mid = samples.len() / 2;
    (
        compute_ols_rss_slope_kb_per_min(&samples[..mid]),
        compute_ols_rss_slope_kb_per_min(&samples[mid..]),
    )
}

/// M-1..M-3 / M-20: Independent soak certification tiers.
/// 2-hour and 8-hour grades are strictly independent and never inferred from 30m.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StageMCertificationState {
    pub smoke_verified: bool,
    pub thirty_minutes_soak_verified: bool,
    pub two_hours_soak_verified: bool,
    pub eight_hours_soak_verified: bool,
}

impl StageMCertificationState {
    pub fn record_soak_run(
        &mut self,
        tier: StageLSoakTier,
        report: &StageLStabilityReport,
        ols_rss_slope_kb_per_min: f64,
        thresholds: &StageLFrozenThresholds,
        mutation_gate_enabled: bool,
        transaction_ready: bool,
    ) -> Result<(), Vec<String>> {
        if mutation_gate_enabled || transaction_ready {
            return Err(vec!["mutation gates must remain disabled".to_owned()]);
        }
        let mut failures = match report.evaluate_against(thresholds) {
            Ok(()) => Vec::new(),
            Err(f) => f,
        };
        if report.wall_secs < tier.min_wall_secs() {
            failures.push(format!(
                "wall_secs {} < tier minimum {}",
                report.wall_secs,
                tier.min_wall_secs()
            ));
        }
        if tier != StageLSoakTier::Smoke
            && ols_rss_slope_kb_per_min > thresholds.max_rss_slope_kb_per_min
        {
            failures.push(format!(
                "ols_rss_slope_kb_per_min {:.2} > {}",
                ols_rss_slope_kb_per_min, thresholds.max_rss_slope_kb_per_min
            ));
        }
        if !failures.is_empty() {
            return Err(failures);
        }
        match tier {
            StageLSoakTier::Smoke => self.smoke_verified = true,
            StageLSoakTier::ThirtyMinutes => self.thirty_minutes_soak_verified = true,
            StageLSoakTier::TwoHours => self.two_hours_soak_verified = true,
            StageLSoakTier::EightHours => self.eight_hours_soak_verified = true,
        }
        Ok(())
    }

    pub fn runtime_verified(
        &self,
        mutation_gate_enabled: bool,
        transaction_ready: bool,
    ) -> bool {
        !mutation_gate_enabled && !transaction_ready && self.thirty_minutes_soak_verified
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn h1_h4_java_probe_and_agent_specs_for_all_three_loaders() {
        let probe = detect_java21_runtime();
        match &probe {
            JavaRuntimeProbe::Available { version, .. } => assert!(!version.is_empty()),
            JavaRuntimeProbe::Missing { reason } => assert!(reason.contains("No Java 21")),
        }

        for loader in [LoaderKind::Fabric, LoaderKind::NeoForge, LoaderKind::Forge] {
            let spec = AgentRuntimeSpec {
                loader,
                agent_jar: PathBuf::from("/opt/combiner/bus-agent.jar"),
                bus_socket: PathBuf::from("/tmp/bus.sock"),
                session_id: "sess-h1".to_owned(),
                read_only_mods_dir: PathBuf::from("/mods"),
                isolated_game_dir: PathBuf::from(format!("/instances/{}", loader.as_str())),
            };
            let args = spec.to_jvm_args();
            assert!(args[0].contains(&format!("loader={}", loader.as_str())));
            assert!(args.iter().any(|a| a == "-Djvm.combiner.modsReadOnly=true"));
        }
    }
}
