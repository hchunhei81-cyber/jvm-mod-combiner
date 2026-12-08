use std::{error::Error, fmt::Write as _, path::PathBuf};

use serde::Serialize;

use mod_engine::{
    config_manager::{
        backup::{ConfigBackupManager, RestoreOptions},
        diff,
        discovery::{ConfigBinding, DiscoveryReport},
        isolation::{IsolationPolicy, UniqueSettingRule},
        store::{ExportFilter, ImportConflictPolicy, ImportOptions},
        ConfigManager,
    },
    mod_manager::metadata::common::ModMetadata,
};

use super::{parse_flags, print_output, require_non_empty_positional, scan_all_metadata};

pub const CONFIG_USAGE: &str = "usage: mod_engine config <workspace_dir> <init|list|sync|conflicts|backup|backups|restore|export|import|diff> [options]";

#[derive(Serialize)]
struct SyncOutput {
    discovery: DiscoveryReport,
    bindings: Vec<ConfigBinding>,
}

fn parse_policy(raw: &str) -> Result<IsolationPolicy, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "strict" => Ok(IsolationPolicy::Strict),
        "copy-on-write-template" | "copy_on_write_template" | "cow" => {
            Ok(IsolationPolicy::CopyOnWriteTemplate)
        }
        other => Err(format!(
            "unknown --policy `{other}` (expected strict or copy-on-write-template)"
        )),
    }
}

fn parse_conflict_policy(raw: &str) -> Result<ImportConflictPolicy, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "overwrite" => Ok(ImportConflictPolicy::Overwrite),
        "skip" | "skip-existing" => Ok(ImportConflictPolicy::SkipExisting),
        "fail" | "fail-on-existing" => Ok(ImportConflictPolicy::FailOnExisting),
        other => Err(format!(
            "unknown --on-conflict `{other}` (expected overwrite, skip, or fail)"
        )),
    }
}

fn parse_unique_rule(raw: &str) -> Result<UniqueSettingRule, String> {
    let (key_path, label) = raw
        .split_once('=')
        .ok_or_else(|| format!("invalid --unique `{raw}` (expected key_path=label)"))?;
    if key_path.trim().is_empty() || label.trim().is_empty() {
        return Err(format!(
            "invalid --unique `{raw}` (key_path and label must be non-empty)"
        ));
    }
    Ok(UniqueSettingRule {
        key_path: key_path.trim().to_owned(),
        label: label.trim().to_owned(),
    })
}

fn reject_extra_positionals(positionals: &[String], expected: usize, usage: &str) -> Result<(), String> {
    if positionals.len() > expected {
        return Err(format!(
            "unexpected positional argument: {}\n{usage}",
            positionals[expected]
        ));
    }
    Ok(())
}

pub fn run(args: &[String]) -> Result<(), Box<dyn Error>> {
    if args.len() < 2 {
        return Err(CONFIG_USAGE.into());
    }
    let workspace = PathBuf::from(&args[0]);
    if args[0].trim().is_empty() || args[0].starts_with('-') || args[1].starts_with('-') {
        return Err(CONFIG_USAGE.into());
    }

    let action = args[1].as_str();
    let rest = &args[2..];
    let mgr = ConfigManager::new(&workspace);

    match action {
        "init" => {
            let flags = parse_flags(rest, &["--json"], &["--policy"], &[], CONFIG_USAGE)?;
            reject_extra_positionals(&flags.positionals, 1, CONFIG_USAGE)?;
            let id = require_non_empty_positional(flags.positionals.first(), CONFIG_USAGE)?;
            let policy = flags
                .get_one("--policy")
                .map(parse_policy)
                .transpose()?
                .unwrap_or_default();
            let profile = mgr.ensure_instance(&id, policy)?;
            print_output(flags.has("--json"), &profile, || {
                format!(
                    "Instance `{}` ready (policy={:?}, config={})",
                    profile.instance_id,
                    profile.policy,
                    profile.config_dir.display()
                )
            })
        }
        "list" => {
            let flags = parse_flags(rest, &["--json"], &[], &[], CONFIG_USAGE)?;
            reject_extra_positionals(&flags.positionals, 0, CONFIG_USAGE)?;
            let instances = mgr.instances.list_instances()?;
            print_output(flags.has("--json"), &instances, || {
                if instances.is_empty() {
                    "No instances found.".to_owned()
                } else {
                    instances
                        .iter()
                        .map(|i| format!("{} ({:?}) {}", i.instance_id, i.policy, i.config_dir.display()))
                        .collect::<Vec<_>>()
                        .join("\n")
                }
            })
        }
        "sync" => {
            let flags = parse_flags(
                rest,
                &["--recursive", "--json"],
                &["--mods", "--note"],
                &[],
                CONFIG_USAGE,
            )?;
            reject_extra_positionals(&flags.positionals, 1, CONFIG_USAGE)?;
            let id = require_non_empty_positional(flags.positionals.first(), CONFIG_USAGE)?;
            let mods_dir = PathBuf::from(
                flags
                    .get_one("--mods")
                    .ok_or_else(|| format!("sync requires --mods <dir>\n{CONFIG_USAGE}"))?,
            );
            let note = flags.get_one("--note").unwrap_or("cli sync");

            let metas_owned = scan_all_metadata(&mods_dir, flags.has("--recursive"))?;
            let metas: Vec<&ModMetadata> = metas_owned.iter().collect();

            let (discovery, bindings) = mgr.discover_and_sync(&id, &metas, note)?;
            let out = SyncOutput { discovery, bindings };
            print_output(flags.has("--json"), &out, || {
                format!(
                    "Synced {} config file(s), {} binding(s) for `{id}`",
                    out.discovery.configs.len(),
                    out.bindings.len()
                )
            })
        }
        "conflicts" => {
            let flags = parse_flags(
                rest,
                &["--recursive", "--json"],
                &["--mods"],
                &["--unique"],
                CONFIG_USAGE,
            )?;
            reject_extra_positionals(&flags.positionals, 1, CONFIG_USAGE)?;
            let id = require_non_empty_positional(flags.positionals.first(), CONFIG_USAGE)?;
            let mods_dir = PathBuf::from(
                flags
                    .get_one("--mods")
                    .ok_or_else(|| format!("conflicts requires --mods <dir>\n{CONFIG_USAGE}"))?,
            );
            let rules: Vec<UniqueSettingRule> = flags
                .get_all("--unique")
                .iter()
                .map(|r| parse_unique_rule(r))
                .collect::<Result<_, _>>()?;

            let metas_owned = scan_all_metadata(&mods_dir, flags.has("--recursive"))?;
            let metas: Vec<&ModMetadata> = metas_owned.iter().collect();

            let report = mgr.detect_conflicts(&id, &metas, &rules)?;
            print_output(flags.has("--json"), &report, || {
                let mut out = format!("Detected {} config conflict(s)", report.conflicts.len());
                for c in &report.conflicts {
                    let _ = write!(out, "\n  [{:?}/{:?}] {}", c.severity, c.kind, c.description);
                }
                out
            })
        }
        "backup" => {
            let flags = parse_flags(rest, &["--json"], &["--label"], &[], CONFIG_USAGE)?;
            reject_extra_positionals(&flags.positionals, 1, CONFIG_USAGE)?;
            let id = require_non_empty_positional(flags.positionals.first(), CONFIG_USAGE)?;
            let label = flags.get_one("--label").unwrap_or("manual");
            let filter = ExportFilter {
                include_unbound: true,
                ..Default::default()
            };
            let manifest = mgr.backup_instance(&id, label, &filter)?;
            print_output(flags.has("--json"), &manifest, || {
                format!(
                    "Created backup {} ({} file(s), label={})",
                    manifest.snapshot_id,
                    manifest.files.len(),
                    manifest.label
                )
            })
        }
        "backups" => {
            let flags = parse_flags(rest, &["--json"], &[], &[], CONFIG_USAGE)?;
            reject_extra_positionals(&flags.positionals, 1, CONFIG_USAGE)?;
            let id = require_non_empty_positional(flags.positionals.first(), CONFIG_USAGE)?;
            let profile = mgr.instances.load_profile(&id)?;
            let list = ConfigBackupManager::new(&profile.backup_dir).list_backups()?;
            print_output(flags.has("--json"), &list, || {
                if list.is_empty() {
                    format!("No backups found for `{id}`.")
                } else {
                    list.iter()
                        .map(|b| format!("{} ({} file(s), label={})", b.snapshot_id, b.files.len(), b.label))
                        .collect::<Vec<_>>()
                        .join("\n")
                }
            })
        }
        "restore" => {
            let flags = parse_flags(rest, &["--delete-extra", "--json"], &[], &[], CONFIG_USAGE)?;
            reject_extra_positionals(&flags.positionals, 2, CONFIG_USAGE)?;
            let id = require_non_empty_positional(flags.positionals.first(), CONFIG_USAGE)?;
            let snapshot_id =
                require_non_empty_positional(flags.positionals.get(1), CONFIG_USAGE)?;
            let opts = RestoreOptions {
                delete_extra_files: flags.has("--delete-extra"),
                ..Default::default()
            };
            let report = mgr.restore_instance(&id, &snapshot_id, &opts)?;
            print_output(flags.has("--json"), &report, || {
                format!(
                    "Restored {} ({} restored, {} deleted, {} skipped)",
                    report.snapshot_id,
                    report.restored_files.len(),
                    report.deleted_files.len(),
                    report.skipped_files.len()
                )
            })
        }
        "export" => {
            let flags = parse_flags(rest, &["--json"], &[], &[], CONFIG_USAGE)?;
            reject_extra_positionals(&flags.positionals, 2, CONFIG_USAGE)?;
            let id = require_non_empty_positional(flags.positionals.first(), CONFIG_USAGE)?;
            let zip_path =
                PathBuf::from(require_non_empty_positional(flags.positionals.get(1), CONFIG_USAGE)?);
            let filter = ExportFilter {
                include_unbound: true,
                ..Default::default()
            };
            let report = mgr.export_instance_bundle(&id, &zip_path, &filter)?;
            print_output(flags.has("--json"), &report, || {
                format!(
                    "Exported {} file(s) to {}",
                    report.exported_count,
                    report.destination.display()
                )
            })
        }
        "import" => {
            let flags = parse_flags(
                rest,
                &["--dry-run", "--json"],
                &["--on-conflict"],
                &[],
                CONFIG_USAGE,
            )?;
            reject_extra_positionals(&flags.positionals, 2, CONFIG_USAGE)?;
            let id = require_non_empty_positional(flags.positionals.first(), CONFIG_USAGE)?;
            let zip_path =
                PathBuf::from(require_non_empty_positional(flags.positionals.get(1), CONFIG_USAGE)?);
            let conflict_policy = flags
                .get_one("--on-conflict")
                .map(parse_conflict_policy)
                .transpose()?
                .unwrap_or(ImportConflictPolicy::Overwrite);
            let opts = ImportOptions {
                conflict_policy,
                dry_run: flags.has("--dry-run"),
                ..Default::default()
            };
            let report = mgr.import_instance_bundle(&id, &zip_path, &opts)?;
            print_output(flags.has("--json"), &report, || {
                format!(
                    "Import (dry_run={}): {} imported, {} skipped",
                    report.dry_run,
                    report.imported.len(),
                    report.skipped.len()
                )
            })
        }
        "diff" => {
            let flags = parse_flags(rest, &["--json"], &[], &[], CONFIG_USAGE)?;
            reject_extra_positionals(&flags.positionals, 2, CONFIG_USAGE)?;
            let left =
                PathBuf::from(require_non_empty_positional(flags.positionals.first(), CONFIG_USAGE)?);
            let right =
                PathBuf::from(require_non_empty_positional(flags.positionals.get(1), CONFIG_USAGE)?);
            let report = diff::diff_directories(&left, &right, "left", "right")?;
            print_output(flags.has("--json"), &report, || {
                format!("Diff ({} file(s) compared)", report.files.len())
            })
        }
        other => Err(format!("unknown config action `{other}`\n{CONFIG_USAGE}").into()),
    }
}
