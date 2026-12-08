mod cli;

use std::{env, error::Error, path::PathBuf, process::ExitCode};

use mod_engine::mod_manager::{
    compatibility::Environment, launcher::LaunchBuilder, manifest::ManifestStore, ModEngine,
};

const USAGE: &str = "usage: mod_engine <mods_dir> <minecraft_version> \
[--java <version>] [--recursive] [--json] [--out <dir>]\n\
subcommands:\n  \
mod_engine deps <mods_dir> <mc_version> --loader <L> --catalog <file> [options]\n  \
mod_engine update <mods_dir> <mc_version> --loader <L> --catalog <file> [options]\n  \
mod_engine config <workspace_dir> <action> [options]";

struct CliArgs {
    mods_dir: PathBuf,
    minecraft_version: String,
    java_version: Option<String>,
    recursive: bool,
    json: bool,
    output_dir: Option<PathBuf>,
}

fn parse_args(args: &[String]) -> Result<CliArgs, String> {
    if args.len() < 2 {
        return Err(USAGE.to_owned());
    }

    let mods_dir = PathBuf::from(&args[0]);
    let minecraft_version = args[1].clone();

    if mods_dir.as_os_str().is_empty()
        || args[0].starts_with('-')
        || minecraft_version.trim().is_empty()
        || minecraft_version.starts_with('-')
    {
        return Err(USAGE.to_owned());
    }

    let mut java_version = None;
    let mut recursive = false;
    let mut json = false;
    let mut output_dir = None;

    let mut i = 2;
    while i < args.len() {
        match args[i].as_str() {
            "--recursive" => {
                if recursive {
                    return Err("duplicate option: --recursive".into());
                }
                recursive = true;
                i += 1;
            }
            "--json" => {
                if json {
                    return Err("duplicate option: --json".into());
                }
                json = true;
                i += 1;
            }
            "--java" | "--out" => {
                let option = args[i].clone();
                let value = args
                    .get(i + 1)
                    .ok_or_else(|| format!("missing value for {option}\n{USAGE}"))?;

                if value.trim().is_empty() || value.starts_with('-') {
                    return Err(format!("invalid value for {option}\n{USAGE}"));
                }

                if option == "--java" {
                    if java_version.is_some() {
                        return Err("duplicate option: --java".into());
                    }
                    java_version = Some(value.clone());
                } else {
                    if output_dir.is_some() {
                        return Err("duplicate option: --out".into());
                    }
                    output_dir = Some(PathBuf::from(value));
                }
                i += 2;
            }
            other if other.starts_with('-') => {
                return Err(format!("unknown option: {other}\n{USAGE}"));
            }
            other => {
                return Err(format!("unexpected positional argument: {other}\n{USAGE}"));
            }
        }
    }

    Ok(CliArgs {
        mods_dir,
        minecraft_version,
        java_version,
        recursive,
        json,
        output_dir,
    })
}

fn run() -> Result<(), Box<dyn Error>> {
    let raw_args: Vec<String> = env::args().skip(1).collect();
    match raw_args.first().map(String::as_str) {
        Some("deps") => return cli::deps::run(&raw_args[1..]),
        Some("update") => return cli::update::run(&raw_args[1..]),
        Some("config") => return cli::config::run(&raw_args[1..]),
        Some("help" | "--help" | "-h") => {
            println!(
                "{USAGE}\n\n{}\n{}\n{}",
                cli::deps::DEPS_USAGE,
                cli::update::UPDATE_USAGE,
                cli::config::CONFIG_USAGE
            );
            return Ok(());
        }
        _ => {}
    }

    let args = parse_args(&raw_args).map_err(|e| -> Box<dyn Error> { e.into() })?;

    if !args.mods_dir.is_dir() {
        return Err(format!(
            "mods directory does not exist or is not a directory: {}",
            args.mods_dir.display()
        )
        .into());
    }

    let mut environment = Environment::new(&args.minecraft_version);
    if let Some(java) = args.java_version.as_deref() {
        environment = environment.with_java(java);
    }

    let engine = ModEngine::new(environment);
    let run = engine.run(&args.mods_dir, args.recursive)?;

    if args.json {
        println!("{}", run.report.to_json()?);
    } else {
        println!("{}", run.report.to_text());
    }

    if let Some(out) = args.output_dir {
        let manifests = ManifestStore::new(out.join("manifests")).save_all(&run.resolution)?;
        let profiles =
            LaunchBuilder::new(out.join("instances")).build_all(&engine.env, &run.resolution)?;

        let summary = format!(
            "Wrote {} manifest(s) and {} launch profile(s) under {}",
            manifests.len(),
            profiles.len(),
            out.display()
        );
        if args.json {
            eprintln!("{summary}");
        } else {
            println!("\\n{summary}");
        }
    }

    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod cli_tests {
    use super::parse_args;
    use std::path::PathBuf;

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn parses_all_supported_options() {
        let parsed = parse_args(&args(&[
            "mods",
            "1.21.4",
            "--java",
            "21",
            "--recursive",
            "--json",
            "--out",
            "build",
        ]))
        .unwrap();

        assert_eq!(parsed.mods_dir, PathBuf::from("mods"));
        assert_eq!(parsed.minecraft_version, "1.21.4");
        assert_eq!(parsed.java_version.as_deref(), Some("21"));
        assert!(parsed.recursive);
        assert!(parsed.json);
        assert_eq!(parsed.output_dir, Some(PathBuf::from("build")));
    }

    #[test]
    fn rejects_missing_positionals() {
        assert!(parse_args(&args(&[])).is_err());
        assert!(parse_args(&args(&["mods"])).is_err());
    }

    #[test]
    fn rejects_missing_or_flag_like_option_values() {
        for values in [
            &["mods", "1.21.4", "--java"][..],
            &["mods", "1.21.4", "--java", "--json"][..],
            &["mods", "1.21.4", "--out"][..],
            &["mods", "1.21.4", "--out", "--recursive"][..],
        ] {
            assert!(parse_args(&args(values)).is_err(), "{values:?}");
        }
    }

    #[test]
    fn rejects_duplicate_options() {
        for values in [
            &["mods", "1.21.4", "--java", "21", "--java", "17"][..],
            &["mods", "1.21.4", "--out", "a", "--out", "b"][..],
            &["mods", "1.21.4", "--json", "--json"][..],
            &["mods", "1.21.4", "--recursive", "--recursive"][..],
        ] {
            assert!(parse_args(&args(values)).is_err(), "{values:?}");
        }
    }

    #[test]
    fn rejects_unknown_options_and_extra_positionals() {
        assert!(parse_args(&args(&["mods", "1.21.4", "--unknown"])).is_err());
        assert!(parse_args(&args(&["mods", "1.21.4", "another-mods-dir"])).is_err());
        assert!(parse_args(&args(&["mods", "1.21.4", "--json=true"])).is_err());
    }

    #[test]
    fn accepts_options_in_any_order() {
        let parsed = parse_args(&args(&[
            "mods",
            "1.21.4",
            "--json",
            "--out",
            "build",
            "--recursive",
            "--java",
            "21",
        ]))
        .unwrap();

        assert!(parsed.json && parsed.recursive);
        assert_eq!(parsed.java_version.as_deref(), Some("21"));
        assert_eq!(parsed.output_dir, Some(PathBuf::from("build")));
    }
}
