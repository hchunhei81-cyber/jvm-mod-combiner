use std::fs;
use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

use zip::ZipWriter;
use zip::write::SimpleFileOptions;

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

fn temp_project(label: &str) -> PathBuf {
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        "jvm-combiner-cli-e2e-{}-{id}-{label}",
        std::process::id()
    ));
    fs::create_dir_all(root.join("sandbox/input")).unwrap();
    fs::create_dir_all(root.join("sandbox/output")).unwrap();
    root
}

fn make_fabric_jar() -> Vec<u8> {
    let cursor = Cursor::new(Vec::new());
    let mut writer = ZipWriter::new(cursor);
    writer
        .start_file("fabric.mod.json", SimpleFileOptions::default())
        .unwrap();
    writer
        .write_all(
            br#"{"schemaVersion":1,"id":"cli_e2e_mod","version":"1.0.0","name":"CLI E2E","depends":{"minecraft":"~1.21.4"}}"#,
        )
        .unwrap();
    writer.finish().unwrap().into_inner()
}

fn run_cli(project: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_jvm-mod-combiner"))
        .args(args)
        .current_dir(project)
        .output()
        .expect("failed to launch CLI binary")
}

fn base_args() -> Vec<&'static str> {
    vec![
        "--mode",
        "mod-scan",
        "--target-loader",
        "fabric",
        "--minecraft-version",
        "1.21.4",
        "--emit-manifest",
        "--mods-dir",
        "input",
        "--destination-mods-dir",
        "output",
    ]
}

#[test]
fn cli_emits_pure_json_manifest_and_does_not_modify_source() {
    let root = temp_project("success");
    let source = root.join("sandbox/input/cli-e2e.jar");
    let destination = root.join("sandbox/output/cli-e2e.jar");
    let original = make_fabric_jar();
    fs::write(&source, &original).unwrap();

    let output = run_cli(&root, &base_args());

    assert!(
        output.status.success(),
        "CLI failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stderr.is_empty(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let stdout = String::from_utf8(output.stdout).unwrap();
    let json: serde_json::Value =
        serde_json::from_str(&stdout).expect("stdout must contain only valid JSON");

    assert_eq!(json["schema_version"], 1);
    assert_eq!(json["minecraft_version"], "1.21.4");
    assert_eq!(json["target_loader"], "fabric");
    assert_eq!(json["entries"][0]["mod_id"], "cli_e2e_mod");
    assert_eq!(
        json["entries"][0]["source_jar"],
        fs::canonicalize(&source)
            .unwrap()
            .to_string_lossy()
            .as_ref()
    );
    assert_eq!(
        json["entries"][0]["destination_jar"],
        fs::canonicalize(root.join("sandbox/output"))
            .unwrap()
            .join("cli-e2e.jar")
            .to_string_lossy()
            .as_ref()
    );

    assert_eq!(fs::read(&source).unwrap(), original);
    assert!(!destination.exists());
    assert_eq!(
        fs::read_dir(root.join("sandbox/output")).unwrap().count(),
        0
    );

    fs::remove_dir_all(root).unwrap();
}

#[test]
fn cli_rejects_empty_source_directory_with_exit_two() {
    let root = temp_project("empty");
    let output = run_cli(&root, &base_args());

    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("no mods"),
        "unexpected stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    fs::remove_dir_all(root).unwrap();
}

#[test]
fn cli_requires_destination_directory_argument() {
    let root = temp_project("missing-destination");
    let mut args = base_args();
    args.truncate(args.len() - 2);

    let output = run_cli(&root, &args);

    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("--destination-mods-dir"),
        "unexpected stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    fs::remove_dir_all(root).unwrap();
}

#[test]
fn cli_rejects_destination_path_traversal() {
    let root = temp_project("traversal");
    fs::write(root.join("sandbox/input/cli-e2e.jar"), make_fabric_jar()).unwrap();

    let mut args = base_args();
    let destination_index = args
        .iter()
        .position(|arg| *arg == "--destination-mods-dir")
        .unwrap();
    args[destination_index + 1] = "../outside";

    let output = run_cli(&root, &args);

    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("unsafe path component"),
        "unexpected stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(root.join("sandbox/input/cli-e2e.jar").is_file());

    fs::remove_dir_all(root).unwrap();
}
