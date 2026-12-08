use std::{collections::BTreeSet, error::Error, fmt::Write as _, path::PathBuf};

use serde::Serialize;

use mod_engine::mod_manager::{
    dependency_installer::LocalMirrorDownloader,
    metadata::common::normalize_id,
    update_executor::{ExecutionOptions, ExecutionResult, UpdateExecutor},
    update_planner::{BumpScope, UpdatePlan, UpdatePlanner, UpgradePolicy},
    version_resolver::LockMode,
};

use super::{
    catalog::load_catalog, load_lockfile, optional_path, parse_flags, parse_loader, print_output,
    require_non_empty_positional, scan_placements,
};

pub const UPDATE_USAGE: &str = "usage: mod_engine update <mods_dir> <mc_version> --loader <fabric|forge|neoforge|legacyforge> --catalog <file> [--lockfile <file>] [--mirror <dir>] [--apply] [--max-bump <patch|minor|any>] [--lock-mode <strict|prefer|ignore>] [--allow-prerelease] [--allow-downgrade] [--only <id1,id2>] [--keep-backups] [--java <version>] [--recursive] [--json]";

#[derive(Serialize)]
struct UpdateApplyOutput<'a> {
    plan: &'a UpdatePlan,
    execution: &'a ExecutionResult,
}

fn parse_bump_scope(raw: &str) -> Result<BumpScope, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "patch" => Ok(BumpScope::Patch),
        "minor" => Ok(BumpScope::Minor),
        "any" => Ok(BumpScope::Any),
        other => Err(format!(
            "unknown --max-bump `{other}` (expected patch, minor, or any)"
        )),
    }
}

fn parse_lock_mode(raw: &str) -> Result<LockMode, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "strict" => Ok(LockMode::Strict),
        "prefer" => Ok(LockMode::Prefer),
        "ignore" => Ok(LockMode::Ignore),
        other => Err(format!(
            "unknown --lock-mode `{other}` (expected strict, prefer, or ignore)"
        )),
    }
}

fn format_update_plan(plan: &UpdatePlan) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "Update plan ({} / MC {}): {} change(s), {} locked skipped, {} up-to-date, {} unresolved",
        plan.loader,
        plan.minecraft,
        plan.changes.len(),
        plan.skipped_locked.len(),
        plan.up_to_date.len(),
        plan.unresolved_dependencies.len()
    );
    for c in &plan.changes {
        let cur = c.current_version.as_deref().unwrap_or("-");
        let tgt = c
            .target_release
            .as_ref()
            .map(|r| r.version.as_str())
            .unwrap_or("-");
        let _ = writeln!(out, "  {}: {} -> {} ({:?}) {}", c.mod_id, cur, tgt, c.action, c.reason);
    }
    for s in &plan.skipped_locked {
        let _ = writeln!(out, "  [locked] {}: {}", s.mod_id, s.reason);
    }
    for u in &plan.unresolved_dependencies {
        let _ = writeln!(out, "  [unresolved] {}: {}", u.dep_id, u.reason);
    }
    let _ = write!(out, "{}", plan.simulation.summary());
    out
}

pub fn run(args: &[String]) -> Result<(), Box<dyn Error>> {
    let flags = parse_flags(
        args,
        &[
            "--apply",
            "--allow-prerelease",
            "--allow-downgrade",
            "--keep-backups",
            "--recursive",
            "--json",
        ],
        &[
            "--loader",
            "--catalog",
            "--lockfile",
            "--mirror",
            "--max-bump",
            "--lock-mode",
            "--only",
            "--java",
        ],
        &[],
        UPDATE_USAGE,
    )?;

    if flags.positionals.len() > 2 {
        return Err(format!(
            "unexpected positional argument: {}\n{UPDATE_USAGE}",
            flags.positionals[2]
        )
        .into());
    }

    let mods_dir = PathBuf::from(require_non_empty_positional(
        flags.positionals.first(),
        UPDATE_USAGE,
    )?);
    let mc_version = require_non_empty_positional(flags.positionals.get(1), UPDATE_USAGE)?;

    let loader = parse_loader(
        flags
            .get_one("--loader")
            .ok_or_else(|| format!("missing required --loader\n{UPDATE_USAGE}"))?,
    )?;
    let catalog_path = PathBuf::from(
        flags
            .get_one("--catalog")
            .ok_or_else(|| format!("missing required --catalog\n{UPDATE_USAGE}"))?,
    );

    let apply = flags.has("--apply");
    let mirror_dir = optional_path(&flags, "--mirror");
    if apply && mirror_dir.is_none() {
        return Err("--apply requires --mirror <dir>".into());
    }

    let max_bump = flags
        .get_one("--max-bump")
        .map(parse_bump_scope)
        .transpose()?
        .unwrap_or_default();
    let lock_mode = flags
        .get_one("--lock-mode")
        .map(parse_lock_mode)
        .transpose()?
        .unwrap_or_default();

    let target_mods: BTreeSet<String> = flags
        .get_one("--only")
        .map(|raw| {
            raw.split(',')
                .map(normalize_id)
                .filter(|id| !id.is_empty())
                .collect()
        })
        .unwrap_or_default();

    let lockfile_path = optional_path(&flags, "--lockfile");
    let lockfile = load_lockfile(lockfile_path.as_deref())?;
    let catalog = load_catalog(&catalog_path)?;
    let (env, placements) = scan_placements(
        &mods_dir,
        &mc_version,
        flags.get_one("--java"),
        flags.has("--recursive"),
        loader,
    )?;

    let policy = UpgradePolicy {
        allow_prerelease: flags.has("--allow-prerelease"),
        max_bump,
        allow_downgrade_for_compat: flags.has("--allow-downgrade"),
        lock_mode,
        target_mods,
        ..Default::default()
    };

    let plan = UpdatePlanner::plan_updates(loader, &placements, &env, &catalog, &lockfile, &policy);
    let json = flags.has("--json");

    if !apply {
        return print_output(json, &plan, || format_update_plan(&plan));
    }

    let mirror = mirror_dir.expect("checked above");
    let downloader = LocalMirrorDownloader::new(mirror);
    let mut opts = ExecutionOptions::new(&mods_dir);
    opts.keep_backups = flags.has("--keep-backups");
    opts.update_lockfile = lockfile_path;

    let execution = UpdateExecutor::execute_plan(&plan, Some(&env), &downloader, &opts)?;
    print_output(
        json,
        &UpdateApplyOutput {
            plan: &plan,
            execution: &execution,
        },
        || {
            format!(
                "{}\nExecution {} committed={} applied={} rolled_back={}",
                format_update_plan(&plan),
                execution.transaction_id,
                execution.committed,
                execution.applied_changes.len(),
                execution.rolled_back
            )
        },
    )?;

    if !execution.committed || execution.error.is_some() {
        return Err(execution
            .error
            .unwrap_or_else(|| "update execution failed".to_owned())
            .into());
    }

    Ok(())
}
