use std::{error::Error, fmt::Write as _, path::PathBuf};

use serde::Serialize;

use mod_engine::mod_manager::{
    dependency_installer::{
        DependencyInstaller, InstallPlan, InstallerConfig, LocalMirrorDownloader,
    },
    update_executor::{ExecutionOptions, ExecutionResult, UpdateExecutor},
};

use super::{
    catalog::load_catalog, load_lockfile, optional_path, parse_flags, parse_loader, print_output,
    require_non_empty_positional, scan_placements,
};

pub const DEPS_USAGE: &str = "usage: mod_engine deps <mods_dir> <mc_version> --loader <fabric|forge|neoforge|legacyforge> --catalog <file> [--lockfile <file>] [--mirror <dir>] [--install] [--include-optional] [--java <version>] [--recursive] [--json]";

#[derive(Serialize)]
struct DepsInstallOutput<'a> {
    plan: &'a InstallPlan,
    execution: &'a ExecutionResult,
}

fn format_install_plan(plan: &InstallPlan) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "Dependency plan ({}) — {} missing detected, {} to install, {} unresolved",
        plan.loader,
        plan.missing_detected.len(),
        plan.to_install.len(),
        plan.unresolved.len()
    );
    for item in &plan.to_install {
        let reqs = if item.required_by.is_empty() {
            "direct".to_owned()
        } else {
            item.required_by.join(", ")
        };
        let _ = writeln!(
            out,
            "  + {} {} (required by {})",
            item.release.id, item.release.version, reqs
        );
    }
    for unres in &plan.unresolved {
        let _ = writeln!(out, "  ! {} unresolved: {}", unres.dep_id, unres.reason);
    }
    for sug in &plan.suggestions {
        let _ = writeln!(out, "  * suggestion: {}", sug.message);
    }
    out.trim_end().to_owned()
}

fn format_execution(res: &ExecutionResult) -> String {
    format!(
        "Execution {} committed={} applied={} rolled_back={}",
        res.transaction_id,
        res.committed,
        res.applied_changes.len(),
        res.rolled_back
    )
}

pub fn run(args: &[String]) -> Result<(), Box<dyn Error>> {
    let flags = parse_flags(
        args,
        &["--install", "--include-optional", "--recursive", "--json"],
        &["--loader", "--catalog", "--lockfile", "--mirror", "--java"],
        &[],
        DEPS_USAGE,
    )?;

    if flags.positionals.len() > 2 {
        return Err(format!(
            "unexpected positional argument: {}\n{DEPS_USAGE}",
            flags.positionals[2]
        )
        .into());
    }

    let mods_dir = PathBuf::from(require_non_empty_positional(
        flags.positionals.first(),
        DEPS_USAGE,
    )?);
    let mc_version = require_non_empty_positional(flags.positionals.get(1), DEPS_USAGE)?;

    let loader_raw = flags
        .get_one("--loader")
        .ok_or_else(|| format!("missing required --loader\n{DEPS_USAGE}"))?;
    let loader = parse_loader(loader_raw)?;

    let catalog_path = PathBuf::from(
        flags
            .get_one("--catalog")
            .ok_or_else(|| format!("missing required --catalog\n{DEPS_USAGE}"))?,
    );

    let install = flags.has("--install");
    let mirror_dir = optional_path(&flags, "--mirror");
    if install && mirror_dir.is_none() {
        return Err("--install requires --mirror <dir>".into());
    }

    let lockfile_path = optional_path(&flags, "--lockfile");
    let lockfile = if lockfile_path.is_some() {
        Some(load_lockfile(lockfile_path.as_deref())?)
    } else {
        None
    };

    let catalog = load_catalog(&catalog_path)?;
    let (env, placements) = scan_placements(
        &mods_dir,
        &mc_version,
        flags.get_one("--java"),
        flags.has("--recursive"),
        loader,
    )?;

    let installer = DependencyInstaller::new(InstallerConfig {
        include_optional: flags.has("--include-optional"),
        ..Default::default()
    });
    let plan = installer.plan_missing(loader, &placements, &env, &catalog, lockfile.as_ref());

    let json = flags.has("--json");
    if !install {
        return print_output(json, &plan, || format_install_plan(&plan));
    }

    if !plan.is_complete() {
        let reasons: Vec<String> = plan
            .unresolved
            .iter()
            .map(|u| format!("{}: {}", u.dep_id, u.reason))
            .collect();
        return Err(format!(
            "cannot install incomplete dependency plan: {}",
            reasons.join("; ")
        )
        .into());
    }

    let mirror = mirror_dir.expect("checked above");
    let downloader = LocalMirrorDownloader::new(mirror);
    let mut opts = ExecutionOptions::new(&mods_dir);
    opts.update_lockfile = lockfile_path;

    let execution = UpdateExecutor::execute_install_plan(&plan, Some(&env), &downloader, &opts)?;
    print_output(
        json,
        &DepsInstallOutput {
            plan: &plan,
            execution: &execution,
        },
        || format!("{}\n{}", format_install_plan(&plan), format_execution(&execution)),
    )?;

    if !execution.committed || execution.error.is_some() {
        return Err(execution
            .error
            .unwrap_or_else(|| "dependency installation failed".to_owned())
            .into());
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_without_mirror_is_rejected() {
        let args: Vec<String> = [
            "mods",
            "1.21.4",
            "--loader",
            "fabric",
            "--catalog",
            "cat.json",
            "--install",
        ]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
        let err = run(&args).unwrap_err().to_string();
        assert!(err.contains("--mirror"), "unexpected error: {err}");
    }
}
