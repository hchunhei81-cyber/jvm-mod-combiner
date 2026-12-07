//! Transactional mod update execution, post-update JAR/metadata/SHA-256
//! integrity verification, and automatic rollback on failure.

use std::{
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

use serde::Serialize;
use thiserror::Error;

use super::archive::JarArchive;
use super::compatibility::Environment;
use super::dependency_installer::{InstallPlan, ModDownloader};
use super::detector::detect;
use super::metadata::common::{normalize_id, LoaderKind, ModMetadata};
use super::resolver::{Resolver, ResolverConfig};
use super::scanner::scan_dir;
use super::update_planner::{PlannedActionKind, PlannedModChange, UpdatePlan};
use super::version::Version;
use super::version_resolver::{ModRelease, VersionLock, VersionLockfile};

static TX_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Error)]
pub enum ExecutionError {
    #[error("refusing to execute unsafe update plan: {0}")]
    UnsafePlan(String),
    #[error("io error at {path}: {source}")]
    Io { path: PathBuf, source: io::Error },
    #[error("integrity verification failed for `{path}`: {reason}")]
    IntegrityFailed { path: PathBuf, reason: String },
    #[error("rollback failed after `{cause}`: {rollback_errors:?}")]
    RollbackFailed {
        cause: String,
        rollback_errors: Vec<String>,
    },
    #[error("lockfile update failed: {0}")]
    Lockfile(String),
}

fn io_at(path: &Path) -> impl Fn(io::Error) -> ExecutionError {
    let path = path.to_path_buf();
    move |source| ExecutionError::Io {
        path: path.clone(),
        source,
    }
}

// ------------------------------------------------------------------ SHA-256 (FIPS 180-4)

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

struct Sha256 {
    state: [u32; 8],
    len_bits: u64,
    buf: [u8; 64],
    buf_len: usize,
}

impl Sha256 {
    fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ],
            len_bits: 0,
            buf: [0u8; 64],
            buf_len: 0,
        }
    }

    fn update(&mut self, data: &[u8]) {
        self.len_bits = self
            .len_bits
            .wrapping_add((data.len() as u64).wrapping_mul(8));
        let mut offset = 0;

        if self.buf_len > 0 {
            let need = 64 - self.buf_len;
            if data.len() < need {
                self.buf[self.buf_len..self.buf_len + data.len()].copy_from_slice(data);
                self.buf_len += data.len();
                return;
            }
            self.buf[self.buf_len..64].copy_from_slice(&data[..need]);
            let block = self.buf;
            self.compress(&block);
            self.buf_len = 0;
            offset = need;
        }

        while offset + 64 <= data.len() {
            let block: [u8; 64] = data[offset..offset + 64].try_into().unwrap();
            self.compress(&block);
            offset += 64;
        }

        let rem = data.len() - offset;
        if rem > 0 {
            self.buf[..rem].copy_from_slice(&data[offset..]);
            self.buf_len = rem;
        }
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        let delta = [a, b, c, d, e, f, g, h];
        for (s, add) in self.state.iter_mut().zip(delta) {
            *s = s.wrapping_add(add);
        }
    }

    fn finalize_hex(mut self) -> String {
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;

        if self.buf_len > 56 {
            self.buf[self.buf_len..64].fill(0);
            let block = self.buf;
            self.compress(&block);
            self.buf_len = 0;
        }
        self.buf[self.buf_len..56].fill(0);
        self.buf[56..64].copy_from_slice(&self.len_bits.to_be_bytes());
        let block = self.buf;
        self.compress(&block);

        let mut hex = String::with_capacity(64);
        for word in self.state {
            use std::fmt::Write;
            let _ = write!(hex, "{word:08x}");
        }
        hex
    }
}

pub fn sha256_bytes(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hasher.finalize_hex()
}

pub fn sha256_file(path: &Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize_hex())
}

// ------------------------------------------------------------------ Integrity Verification

#[derive(Debug, Clone)]
pub struct IntegrityExpectation {
    pub mod_id: String,
    pub expected_version: String,
    pub expected_loader: LoaderKind,
    pub expected_sha256: Option<String>,
    pub expected_size_bytes: Option<u64>,
}

impl IntegrityExpectation {
    pub fn from_release(release: &ModRelease) -> Self {
        Self {
            mod_id: release.id.clone(),
            expected_version: release.version.clone(),
            expected_loader: release.loader,
            expected_sha256: release.sha256.clone(),
            expected_size_bytes: release.size_bytes,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct IntegrityReport {
    pub path: PathBuf,
    pub actual_sha256: String,
    pub actual_size_bytes: u64,
    pub detected_mods: Vec<ModMetadata>,
    pub passed: bool,
    pub errors: Vec<String>,
}

/// Validates file type, byte length, SHA-256 digest, ZIP/JAR structure (`JarArchive::open`),
/// and embedded mod metadata (`detector::detect`) against `expected`.
pub fn verify_jar_integrity(
    path: &Path,
    expected: &IntegrityExpectation,
) -> Result<IntegrityReport, ExecutionError> {
    let meta = fs::symlink_metadata(path).map_err(io_at(path))?;
    if !meta.file_type().is_file() {
        return Err(ExecutionError::IntegrityFailed {
            path: path.to_path_buf(),
            reason: "target is not a regular file".to_owned(),
        });
    }

    let actual_size_bytes = meta.len();
    let actual_sha256 = sha256_file(path).map_err(io_at(path))?;
    let mut errors = Vec::new();

    if let Some(exp_size) = expected.expected_size_bytes {
        if actual_size_bytes != exp_size {
            errors.push(format!(
                "size mismatch: expected {exp_size} bytes, got {actual_size_bytes}"
            ));
        }
    }

    if let Some(exp_sha) = &expected.expected_sha256 {
        if !actual_sha256.eq_ignore_ascii_case(exp_sha) {
            errors.push(format!(
                "sha256 mismatch: expected {exp_sha}, got {actual_sha256}"
            ));
        }
    }

    let mut detected_mods = Vec::new();
    match JarArchive::open(path) {
        Ok(mut archive) => {
            let detection = detect(&mut archive);
            detected_mods = detection.candidates;
            if detected_mods.is_empty() {
                let reason = if detection.issues.is_empty() {
                    "no valid mod metadata found inside JAR".to_owned()
                } else {
                    detection.issues.join("; ")
                };
                errors.push(reason);
            } else {
                let target_id = normalize_id(&expected.mod_id);
                let target_ver = Version::parse(&expected.expected_version);
                let matched = detected_mods.iter().any(|cand| {
                    cand.loader == expected.expected_loader
                        && cand.provided_ids().any(|pid| pid == target_id)
                        && Version::parse(&cand.version) == target_ver
                });
                if !matched {
                    let found_summary: Vec<String> = detected_mods
                        .iter()
                        .map(|c| format!("{} {} ({})", c.id, c.version, c.loader))
                        .collect();
                    errors.push(format!(
                        "metadata mismatch: expected {} {} ({}), found [{}]",
                        expected.mod_id,
                        expected.expected_version,
                        expected.expected_loader,
                        found_summary.join(", ")
                    ));
                }
            }
        }
        Err(err) => {
            errors.push(format!("invalid JAR archive: {err}"));
        }
    }

    let passed = errors.is_empty();
    Ok(IntegrityReport {
        path: path.to_path_buf(),
        actual_sha256,
        actual_size_bytes,
        detected_mods,
        passed,
        errors,
    })
}

// ------------------------------------------------------------------ Transactional Executor

#[derive(Debug, Clone)]
pub struct ExecutionOptions {
    pub mods_dir: PathBuf,
    pub staging_dir: PathBuf,
    pub backup_dir: PathBuf,
    pub keep_backups: bool,
    pub require_simulation_pass: bool,
    pub verify_post_install_scan: bool,
    pub update_lockfile: Option<PathBuf>,
}

impl ExecutionOptions {
    pub fn new(mods_dir: impl Into<PathBuf>) -> Self {
        let mods_dir = mods_dir.into();
        let staging_dir = mods_dir.join(".mod_update_staging");
        let backup_dir = mods_dir.join(".mod_update_backup");
        Self {
            mods_dir,
            staging_dir,
            backup_dir,
            keep_backups: false,
            require_simulation_pass: true,
            verify_post_install_scan: true,
            update_lockfile: None,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct AppliedChange {
    pub mod_id: String,
    pub action: PlannedActionKind,
    pub old_path: Option<PathBuf>,
    pub new_path: PathBuf,
    pub version: String,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ExecutionResult {
    pub transaction_id: String,
    pub committed: bool,
    pub applied_changes: Vec<AppliedChange>,
    pub integrity_reports: Vec<IntegrityReport>,
    pub rolled_back: bool,
    pub rollback_details: Vec<String>,
    pub backup_dir: Option<PathBuf>,
    pub error: Option<String>,
}

struct BackupRecord {
    original_path: PathBuf,
    backup_path: PathBuf,
}

struct TransactionJournal {
    tx_id: String,
    tx_staging: PathBuf,
    tx_backup: PathBuf,
    backed_up_files: Vec<BackupRecord>,
    created_files: Vec<PathBuf>,
}

impl TransactionJournal {
    fn new(options: &ExecutionOptions) -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let seq = TX_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tx_id = format!("tx-{}-{nonce}-{seq}", std::process::id());
        Self {
            tx_staging: options.staging_dir.join(&tx_id),
            tx_backup: options.backup_dir.join(&tx_id),
            tx_id,
            backed_up_files: Vec::new(),
            created_files: Vec::new(),
        }
    }

    fn backup_existing(&mut self, original: &Path, index: usize) -> Result<(), ExecutionError> {
        if !original.exists() {
            return Ok(());
        }
        fs::create_dir_all(&self.tx_backup).map_err(io_at(&self.tx_backup))?;
        let name = original
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "mod.jar".to_owned());
        let backup_path = self.tx_backup.join(format!("{index}_{name}"));
        fs::copy(original, &backup_path).map_err(io_at(&backup_path))?;
        self.backed_up_files.push(BackupRecord {
            original_path: original.to_path_buf(),
            backup_path,
        });
        Ok(())
    }

    fn rollback(&self) -> Result<Vec<String>, Vec<String>> {
        let mut details = Vec::new();
        let mut errors = Vec::new();

        // 1. Remove newly placed files in reverse order.
        for created in self.created_files.iter().rev() {
            if created.exists() {
                match fs::remove_file(created) {
                    Ok(()) => {
                        details.push(format!("removed staged artifact {}", created.display()))
                    }
                    Err(err) => errors.push(format!(
                        "failed to remove created file {}: {err}",
                        created.display()
                    )),
                }
            }
        }

        // 2. Restore backed-up files in reverse order.
        for rec in self.backed_up_files.iter().rev() {
            if let Some(parent) = rec.original_path.parent() {
                if let Err(err) = fs::create_dir_all(parent) {
                    errors.push(format!(
                        "failed to create directory {}: {err}",
                        parent.display()
                    ));
                    continue;
                }
            }
            match fs::copy(&rec.backup_path, &rec.original_path) {
                Ok(_) => details.push(format!(
                    "restored {} from backup",
                    rec.original_path.display()
                )),
                Err(err) => errors.push(format!(
                    "failed to restore {}: {err}",
                    rec.original_path.display()
                )),
            }
        }

        if errors.is_empty() {
            Ok(details)
        } else {
            Err(errors)
        }
    }

    fn cleanup_staging(&self) {
        let _ = fs::remove_dir_all(&self.tx_staging);
    }

    fn cleanup_backup(&self) {
        let _ = fs::remove_dir_all(&self.tx_backup);
    }
}

pub struct UpdateExecutor;

impl UpdateExecutor {
    /// Executes an `UpdatePlan` transactionally with pre-swap and post-swap integrity verification,
    /// optional full-directory scan/resolver verification, and automatic rollback on failure.
    pub fn execute_plan(
        plan: &UpdatePlan,
        env: Option<&Environment>,
        downloader: &dyn ModDownloader,
        options: &ExecutionOptions,
    ) -> Result<ExecutionResult, ExecutionError> {
        Self::execute_plan_with_hook(plan, env, downloader, options, |_| Ok(()))
    }

    /// Same as `execute_plan`, plus an optional post-swap validator hook (useful for custom
    /// smoke tests or fault-injection rollback tests).
    pub fn execute_plan_with_hook<F>(
        plan: &UpdatePlan,
        env: Option<&Environment>,
        downloader: &dyn ModDownloader,
        options: &ExecutionOptions,
        post_swap_hook: F,
    ) -> Result<ExecutionResult, ExecutionError>
    where
        F: FnOnce(&[AppliedChange]) -> Result<(), String>,
    {
        if options.require_simulation_pass && !plan.is_safe_to_execute() {
            return Err(ExecutionError::UnsafePlan(plan.simulation.summary()));
        }

        let actionable: Vec<&PlannedModChange> = plan.actionable_changes();
        Self::execute_changes(
            plan.loader,
            &actionable,
            env,
            downloader,
            options,
            post_swap_hook,
        )
    }

    /// Executes an `InstallPlan` produced by `DependencyInstaller` transactionally.
    pub fn execute_install_plan(
        plan: &InstallPlan,
        env: Option<&Environment>,
        downloader: &dyn ModDownloader,
        options: &ExecutionOptions,
    ) -> Result<ExecutionResult, ExecutionError> {
        if !plan.is_complete() {
            return Err(ExecutionError::UnsafePlan(format!(
                "{} unresolved dependencies remain",
                plan.unresolved.len()
            )));
        }
        let changes: Vec<PlannedModChange> = plan
            .to_install
            .iter()
            .map(|r| PlannedModChange {
                mod_id: r.release.id.clone(),
                loader: r.release.loader,
                action: if r.replaces_installed.is_some() {
                    PlannedActionKind::Upgrade
                } else {
                    PlannedActionKind::Install
                },
                current_version: None,
                current_path: r.replaces_installed.clone(),
                target_release: Some(r.release.clone()),
                reason: format!("required by {}", r.required_by.join(", ")),
            })
            .collect();
        let refs: Vec<&PlannedModChange> = changes.iter().collect();
        Self::execute_changes(plan.loader, &refs, env, downloader, options, |_| Ok(()))
    }

    fn execute_changes<F>(
        loader: LoaderKind,
        changes: &[&PlannedModChange],
        env: Option<&Environment>,
        downloader: &dyn ModDownloader,
        options: &ExecutionOptions,
        post_swap_hook: F,
    ) -> Result<ExecutionResult, ExecutionError>
    where
        F: FnOnce(&[AppliedChange]) -> Result<(), String>,
    {
        fs::create_dir_all(&options.mods_dir).map_err(io_at(&options.mods_dir))?;
        let mut journal = TransactionJournal::new(options);
        fs::create_dir_all(&journal.tx_staging).map_err(io_at(&journal.tx_staging))?;

        let mut staged: Vec<(&PlannedModChange, &ModRelease, PathBuf)> =
            Vec::with_capacity(changes.len());
        let mut integrity_reports = Vec::new();

        // Phase 1: Download all artifacts into isolated staging directory and verify staged JARs.
        for change in changes {
            let Some(release) = &change.target_release else {
                continue;
            };
            let staged_path = journal.tx_staging.join(&release.file_name);
            if let Err(err) = downloader.download(release, &staged_path) {
                journal.cleanup_staging();
                return Ok(ExecutionResult {
                    transaction_id: journal.tx_id,
                    committed: false,
                    applied_changes: Vec::new(),
                    integrity_reports,
                    rolled_back: false,
                    rollback_details: vec![
                        "aborted during staging download; mods_dir untouched".to_owned()
                    ],
                    backup_dir: None,
                    error: Some(err.to_string()),
                });
            }

            let expectation = IntegrityExpectation::from_release(release);
            match verify_jar_integrity(&staged_path, &expectation) {
                Ok(report) => {
                    let ok = report.passed;
                    let err_msg = report.errors.join("; ");
                    integrity_reports.push(report);
                    if !ok {
                        journal.cleanup_staging();
                        return Ok(ExecutionResult {
                            transaction_id: journal.tx_id,
                            committed: false,
                            applied_changes: Vec::new(),
                            integrity_reports,
                            rolled_back: false,
                            rollback_details: vec![
                                "aborted during staged integrity check; mods_dir untouched"
                                    .to_owned(),
                            ],
                            backup_dir: None,
                            error: Some(format!(
                                "staged JAR `{}` failed verification: {err_msg}",
                                release.file_name
                            )),
                        });
                    }
                }
                Err(err) => {
                    journal.cleanup_staging();
                    return Ok(ExecutionResult {
                        transaction_id: journal.tx_id,
                        committed: false,
                        applied_changes: Vec::new(),
                        integrity_reports,
                        rolled_back: false,
                        rollback_details: vec![
                            "aborted during staged integrity check; mods_dir untouched".to_owned(),
                        ],
                        backup_dir: None,
                        error: Some(err.to_string()),
                    });
                }
            }

            staged.push((change, release, staged_path));
        }

        // Phase 2: Back up old files & install staged files into mods_dir.
        let mut applied_changes = Vec::new();
        let mut failure_cause: Option<String> = None;

        for (idx, (change, release, staged_path)) in staged.iter().enumerate() {
            let dest_path = options.mods_dir.join(&release.file_name);

            if let Some(old_path) = &change.current_path {
                if let Err(err) = journal.backup_existing(old_path, idx) {
                    failure_cause = Some(err.to_string());
                    break;
                }
            }
            if dest_path.exists() && change.current_path.as_ref() != Some(&dest_path) {
                if let Err(err) = journal.backup_existing(&dest_path, idx + 10000) {
                    failure_cause = Some(err.to_string());
                    break;
                }
            }

            // Remove old JAR if filename changed.
            if let Some(old_path) = &change.current_path {
                if old_path != &dest_path && old_path.exists() {
                    if let Err(err) = fs::remove_file(old_path) {
                        failure_cause = Some(format!(
                            "failed to remove replaced JAR {}: {err}",
                            old_path.display()
                        ));
                        break;
                    }
                }
            }

            if let Err(err) = fs::copy(staged_path, &dest_path) {
                failure_cause = Some(format!(
                    "failed to write updated JAR {}: {err}",
                    dest_path.display()
                ));
                break;
            }
            journal.created_files.push(dest_path.clone());

            let sha = match sha256_file(&dest_path) {
                Ok(h) => h,
                Err(err) => {
                    failure_cause = Some(format!(
                        "failed to hash installed JAR {}: {err}",
                        dest_path.display()
                    ));
                    break;
                }
            };

            applied_changes.push(AppliedChange {
                mod_id: release.id.clone(),
                action: change.action,
                old_path: change.current_path.clone(),
                new_path: dest_path,
                version: release.version.clone(),
                sha256: sha,
            });
        }

        // Phase 3: Post-update integrity verification on destination files + directory scan.
        if failure_cause.is_none() {
            for (applied, (_, release, _)) in applied_changes.iter().zip(staged.iter()) {
                let expectation = IntegrityExpectation::from_release(release);
                match verify_jar_integrity(&applied.new_path, &expectation) {
                    Ok(report) => {
                        let ok = report.passed;
                        let msg = report.errors.join("; ");
                        integrity_reports.push(report);
                        if !ok {
                            failure_cause = Some(format!(
                                "post-update integrity verification failed for `{}`: {msg}",
                                applied.new_path.display()
                            ));
                            break;
                        }
                    }
                    Err(err) => {
                        failure_cause = Some(err.to_string());
                        break;
                    }
                }
            }
        }

        if failure_cause.is_none() && options.verify_post_install_scan {
            match scan_dir(&options.mods_dir, false) {
                Ok(scan) => {
                    if !scan.failures.is_empty() {
                        let reasons: Vec<String> = scan
                            .failures
                            .iter()
                            .map(|f| format!("{}: {}", f.path.display(), f.reason))
                            .collect();
                        failure_cause = Some(format!(
                            "post-update directory scan reported unreadable JAR(s): {}",
                            reasons.join("; ")
                        ));
                    } else if let Some(env) = env {
                        let mut cfg = ResolverConfig::default();
                        cfg.enabled_loaders.clear();
                        cfg.enabled_loaders.insert(loader);
                        let res = Resolver::new(env, cfg).resolve(&scan.mods);
                        if !res.rejected.is_empty() {
                            let reasons: Vec<String> = res
                                .rejected
                                .iter()
                                .map(|r| {
                                    format!(
                                        "{}: {}",
                                        r.mod_id.as_deref().unwrap_or("?"),
                                        r.reasons
                                            .iter()
                                            .map(ToString::to_string)
                                            .collect::<Vec<_>>()
                                            .join(", ")
                                    )
                                })
                                .collect();
                            failure_cause = Some(format!(
                                "post-update resolution rejected mod(s): {}",
                                reasons.join("; ")
                            ));
                        }
                    }
                }
                Err(err) => {
                    failure_cause = Some(format!("post-update scan failed: {err}"));
                }
            }
        }

        if failure_cause.is_none() {
            if let Err(msg) = post_swap_hook(&applied_changes) {
                failure_cause = Some(msg);
            }
        }

        // Phase 4: Rollback on any failure, or commit & optionally persist lockfile.
        if let Some(cause) = failure_cause {
            let rollback_details = match journal.rollback() {
                Ok(details) => details,
                Err(rollback_errors) => {
                    journal.cleanup_staging();
                    return Err(ExecutionError::RollbackFailed {
                        cause,
                        rollback_errors,
                    });
                }
            };
            journal.cleanup_staging();
            if !options.keep_backups {
                journal.cleanup_backup();
            }
            return Ok(ExecutionResult {
                transaction_id: journal.tx_id,
                committed: false,
                applied_changes,
                integrity_reports,
                rolled_back: true,
                rollback_details,
                backup_dir: options.keep_backups.then_some(journal.tx_backup),
                error: Some(cause),
            });
        }

        if let Some(lock_path) = &options.update_lockfile {
            let mut lockfile = if lock_path.is_file() {
                VersionLockfile::load(lock_path)
                    .map_err(|e| ExecutionError::Lockfile(e.to_string()))?
            } else {
                VersionLockfile::default()
            };
            for applied in &applied_changes {
                lockfile.lock(
                    VersionLock::new(&applied.mod_id, &applied.version)
                        .with_loader(loader)
                        .with_sha256(applied.sha256.clone()),
                );
            }
            lockfile
                .save(lock_path)
                .map_err(|e| ExecutionError::Lockfile(e.to_string()))?;
        }

        journal.cleanup_staging();
        let backup_dir = if options.keep_backups && !journal.backed_up_files.is_empty() {
            Some(journal.tx_backup)
        } else {
            journal.cleanup_backup();
            None
        };

        Ok(ExecutionResult {
            transaction_id: journal.tx_id,
            committed: true,
            applied_changes,
            integrity_reports,
            rolled_back: false,
            rollback_details: Vec::new(),
            backup_dir,
            error: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use zip::write::SimpleFileOptions;
    use zip::ZipWriter;

    use super::super::dependency_installer::InMemoryDownloader;
    use super::super::resolver::Placement;
    use super::super::scanner::scan_dir;
    use super::super::update_planner::{UpdatePlanner, UpgradePolicy};
    use super::super::version_resolver::InMemoryCatalog;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let nonce = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let seq = TX_COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "mod-engine-exec-{tag}-{}-{nonce}-{seq}",
                std::process::id()
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn make_fabric_jar(id: &str, version: &str) -> Vec<u8> {
        let mut buf = std::io::Cursor::new(Vec::new());
        {
            let mut zip = ZipWriter::new(&mut buf);
            let opts = SimpleFileOptions::default();
            zip.start_file("fabric.mod.json", opts).unwrap();
            let json = serde_json::json!({
                "schemaVersion": 1,
                "id": id,
                "version": version,
                "name": id,
                "depends": {
                    "minecraft": "1.20.1"
                }
            });
            zip.write_all(json.to_string().as_bytes()).unwrap();
            zip.finish().unwrap();
        }
        buf.into_inner()
    }

    #[test]
    fn sha256_matches_nist_test_vectors() {
        assert_eq!(
            sha256_bytes(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_bytes(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn executes_update_with_integrity_verification_and_lockfile_update() {
        let root = TempDir::new("ok");
        let mods_dir = root.0.join("mods");
        fs::create_dir_all(&mods_dir).unwrap();

        let old_jar_path = mods_dir.join("sodium-0.5.3.jar");
        fs::write(&old_jar_path, make_fabric_jar("sodium", "0.5.3")).unwrap();

        let new_jar_bytes = make_fabric_jar("sodium", "0.5.8");
        let new_sha = sha256_bytes(&new_jar_bytes);

        let mut catalog = InMemoryCatalog::new();
        catalog.add_release(
            ModRelease::new(LoaderKind::Fabric, "sodium", "0.5.8")
                .with_minecraft_versions(["1.20.1"])
                .with_sha256(new_sha.clone())
                .with_size_bytes(new_jar_bytes.len() as u64),
        );

        let mut downloader = InMemoryDownloader::new();
        downloader.insert("sodium-0.5.8.jar", new_jar_bytes);

        let env = Environment::new("1.20.1")
            .with_java("17")
            .with_loader(LoaderKind::Fabric, "0.15.11");

        let scan = scan_dir(&mods_dir, false).unwrap();
        let installed = vec![Placement {
            path: old_jar_path.clone(),
            meta: scan.mods[0].candidates[0].clone(),
            warnings: Vec::new(),
        }];

        let lockfile_path = root.0.join("mods.lock.json");
        let plan = UpdatePlanner::plan_updates(
            LoaderKind::Fabric,
            &installed,
            &env,
            &catalog,
            &VersionLockfile::default(),
            &UpgradePolicy::default(),
        );
        assert!(plan.is_safe_to_execute());

        let mut options = ExecutionOptions::new(&mods_dir);
        options.update_lockfile = Some(lockfile_path.clone());

        let result =
            UpdateExecutor::execute_plan(&plan, Some(&env), &downloader, &options).unwrap();
        assert!(result.committed, "error: {:?}", result.error);
        assert!(!result.rolled_back);
        assert!(!old_jar_path.exists());
        assert!(mods_dir.join("sodium-0.5.8.jar").is_file());

        let saved_locks = VersionLockfile::load(&lockfile_path).unwrap();
        let entry = saved_locks.get("sodium", LoaderKind::Fabric).unwrap();
        assert_eq!(entry.pinned_version, "0.5.8");
        assert_eq!(entry.sha256.as_deref(), Some(new_sha.as_str()));
    }

    #[test]
    fn rolls_back_original_jar_when_post_update_check_fails() {
        let root = TempDir::new("rollback");
        let mods_dir = root.0.join("mods");
        fs::create_dir_all(&mods_dir).unwrap();

        let old_bytes = make_fabric_jar("sodium", "0.5.3");
        let old_sha = sha256_bytes(&old_bytes);
        let old_jar_path = mods_dir.join("sodium-0.5.3.jar");
        fs::write(&old_jar_path, &old_bytes).unwrap();

        let new_bytes = make_fabric_jar("sodium", "0.5.8");
        let mut catalog = InMemoryCatalog::new();
        catalog.add_release(
            ModRelease::new(LoaderKind::Fabric, "sodium", "0.5.8")
                .with_minecraft_versions(["1.20.1"])
                .with_sha256(sha256_bytes(&new_bytes)),
        );

        let mut downloader = InMemoryDownloader::new();
        downloader.insert("sodium-0.5.8.jar", new_bytes);

        let env = Environment::new("1.20.1")
            .with_java("17")
            .with_loader(LoaderKind::Fabric, "0.15.11");
        let scan = scan_dir(&mods_dir, false).unwrap();
        let installed = vec![Placement {
            path: old_jar_path.clone(),
            meta: scan.mods[0].candidates[0].clone(),
            warnings: Vec::new(),
        }];

        let plan = UpdatePlanner::plan_updates(
            LoaderKind::Fabric,
            &installed,
            &env,
            &catalog,
            &VersionLockfile::default(),
            &UpgradePolicy::default(),
        );

        let options = ExecutionOptions::new(&mods_dir);
        let result = UpdateExecutor::execute_plan_with_hook(
            &plan,
            Some(&env),
            &downloader,
            &options,
            |_| Err("simulated post-update smoke test failure".to_owned()),
        )
        .unwrap();

        assert!(!result.committed);
        assert!(result.rolled_back);
        assert!(old_jar_path.is_file());
        assert!(!mods_dir.join("sodium-0.5.8.jar").exists());
        assert_eq!(sha256_file(&old_jar_path).unwrap(), old_sha);
    }

    #[test]
    fn aborts_before_touching_mods_dir_when_staged_jar_metadata_mismatches() {
        let root = TempDir::new("badjar");
        let mods_dir = root.0.join("mods");
        fs::create_dir_all(&mods_dir).unwrap();

        let old_bytes = make_fabric_jar("sodium", "0.5.3");
        let old_jar_path = mods_dir.join("sodium-0.5.3.jar");
        fs::write(&old_jar_path, &old_bytes).unwrap();

        // Downloaded JAR actually claims version 0.5.7 instead of 0.5.8!
        let spoofed_bytes = make_fabric_jar("sodium", "0.5.7");
        let mut catalog = InMemoryCatalog::new();
        catalog.add_release(
            ModRelease::new(LoaderKind::Fabric, "sodium", "0.5.8")
                .with_minecraft_versions(["1.20.1"])
                .with_sha256(sha256_bytes(&spoofed_bytes)),
        );

        let mut downloader = InMemoryDownloader::new();
        downloader.insert("sodium-0.5.8.jar", spoofed_bytes);

        let env = Environment::new("1.20.1")
            .with_java("17")
            .with_loader(LoaderKind::Fabric, "0.15.11");
        let scan = scan_dir(&mods_dir, false).unwrap();
        let installed = vec![Placement {
            path: old_jar_path.clone(),
            meta: scan.mods[0].candidates[0].clone(),
            warnings: Vec::new(),
        }];

        let plan = UpdatePlanner::plan_updates(
            LoaderKind::Fabric,
            &installed,
            &env,
            &catalog,
            &VersionLockfile::default(),
            &UpgradePolicy::default(),
        );

        let options = ExecutionOptions::new(&mods_dir);
        let result =
            UpdateExecutor::execute_plan(&plan, Some(&env), &downloader, &options).unwrap();

        assert!(!result.committed);
        assert!(result
            .error
            .as_deref()
            .unwrap()
            .contains("metadata mismatch"));
        assert!(old_jar_path.is_file());
        assert!(!mods_dir.join("sodium-0.5.8.jar").exists());
    }
}
