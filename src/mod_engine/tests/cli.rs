use std::{
    fs,
    path::PathBuf,
    process::{Command, Output},
    sync::atomic::{AtomicU64, Ordering},
};

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

struct TestDir(PathBuf);

impl TestDir {
    fn new(label: &str) -> Self {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "mod-engine-cli-{label}-{}-{id}",
            std::process::id()
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn run(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_mod_engine"))
        .args(args)
        .output()
        .expect("failed to execute mod_engine binary")
}

#[test]
fn json_stdout_is_one_valid_document() {
    let temp = TestDir::new("json");
    let mods = temp.path().join("mods");
    fs::create_dir_all(&mods).unwrap();

    let output = run(&[mods.to_str().unwrap(), "1.21.4", "--json"]);

    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    let parsed: serde_json::Value =
        serde_json::from_str(&stdout).expect("stdout must contain exactly one JSON document");
    assert!(parsed.is_object());
}

#[test]
fn json_and_out_keep_stdout_machine_readable() {
    let temp = TestDir::new("json-out");
    let mods = temp.path().join("mods");
    let out_dir = temp.path().join("generated");
    fs::create_dir_all(&mods).unwrap();

    let output = run(&[
        mods.to_str().unwrap(),
        "1.21.4",
        "--json",
        "--out",
        out_dir.to_str().unwrap(),
    ]);

    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    let parsed: serde_json::Value =
        serde_json::from_str(&stdout).expect("--out summary must not contaminate JSON stdout");
    assert!(parsed.is_object());

    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("Wrote 0 manifest(s) and 0 launch profile(s)"));
}

#[test]
fn invalid_positionals_return_failure_without_stdout() {
    for args in [
        vec!["--json", "1.21.4"],
        vec!["mods", "--json"],
        vec!["mods", "1.21.4", "--java", "   "],
        vec!["mods", "1.21.4", "--out", "   "],
    ] {
        let output = run(&args);
        assert!(!output.status.success(), "accepted invalid args: {args:?}");
        assert!(output.stdout.is_empty(), "unexpected stdout for {args:?}");
        assert!(!output.stderr.is_empty(), "missing error for {args:?}");
    }
}

#[test]
fn missing_mod_directory_returns_failure() {
    let temp = TestDir::new("missing");
    let missing = temp.path().join("does-not-exist");

    let output = run(&[missing.to_str().unwrap(), "1.21.4", "--json"]);

    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("error:"),
        "expected a diagnostic on stderr"
    );
}

fn write_fabric_jar(path: &std::path::Path, fabric_mod_json: &str) {
    use std::io::Write;
    let file = fs::File::create(path).unwrap();
    let mut zip = zip::ZipWriter::new(file);
    let opts = zip::write::SimpleFileOptions::default();
    zip.start_file("fabric.mod.json", opts).unwrap();
    zip.write_all(fabric_mod_json.as_bytes()).unwrap();
    zip.finish().unwrap();
}

#[test]
fn deps_empty_catalog_outputs_valid_json() {
    let temp = TestDir::new("deps-empty");
    let mods = temp.path().join("mods");
    let catalog = temp.path().join("catalog.json");
    fs::create_dir_all(&mods).unwrap();
    fs::write(&catalog, r#"{"releases":[]}"#).unwrap();

    let output = run(&[
        "deps",
        mods.to_str().unwrap(),
        "1.21.4",
        "--loader",
        "fabric",
        "--catalog",
        catalog.to_str().unwrap(),
        "--json",
    ]);

    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let parsed: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("deps --json must emit one JSON object");
    assert!(parsed.is_object());
}

#[test]
fn deps_install_downloads_missing_dependency_from_mirror() {
    let temp = TestDir::new("deps-install");
    let mods = temp.path().join("mods");
    let mirror = temp.path().join("mirror");
    let catalog = temp.path().join("catalog.json");
    fs::create_dir_all(&mods).unwrap();
    fs::create_dir_all(&mirror).unwrap();

    write_fabric_jar(
        &mods.join("alpha-1.0.0.jar"),
        r#"{"schemaVersion":1,"id":"alpha","version":"1.0.0","depends":{"beta":">=1.0.0"}}"#,
    );
    write_fabric_jar(
        &mirror.join("beta-1.0.0.jar"),
        r#"{"schemaVersion":1,"id":"beta","version":"1.0.0"}"#,
    );
    fs::write(
        &catalog,
        r#"{
            "releases": [{
                "id": "beta",
                "loader": "fabric",
                "version": "1.0.0",
                "minecraft_versions": ["1.21.4"],
                "file_name": "beta-1.0.0.jar"
            }]
        }"#,
    )
    .unwrap();

    let output = run(&[
        "deps",
        mods.to_str().unwrap(),
        "1.21.4",
        "--loader",
        "fabric",
        "--catalog",
        catalog.to_str().unwrap(),
        "--mirror",
        mirror.to_str().unwrap(),
        "--install",
        "--json",
    ]);

    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let parsed: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("deps --install --json must emit one JSON object");
    assert_eq!(parsed["execution"]["committed"], true);
    assert!(mods.join("beta-1.0.0.jar").is_file());
}

#[test]
fn update_empty_catalog_outputs_valid_json() {
    let temp = TestDir::new("update-empty");
    let mods = temp.path().join("mods");
    let catalog = temp.path().join("catalog.json");
    fs::create_dir_all(&mods).unwrap();
    fs::write(&catalog, r#"{"releases":[]}"#).unwrap();

    let output = run(&[
        "update",
        mods.to_str().unwrap(),
        "1.21.4",
        "--loader",
        "fabric",
        "--catalog",
        catalog.to_str().unwrap(),
        "--json",
    ]);

    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let parsed: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("update --json must emit one JSON object");
    assert!(parsed.is_object());
}

#[test]
fn config_init_list_backup_and_diff_work_end_to_end() {
    let temp = TestDir::new("config-e2e");
    let ws = temp.path().join("ws");
    fs::create_dir_all(&ws).unwrap();

    let init_out = run(&["config", ws.to_str().unwrap(), "init", "inst1", "--json"]);
    assert!(
        init_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&init_out.stderr)
    );
    let init_json: serde_json::Value = serde_json::from_slice(&init_out.stdout).unwrap();
    let config_dir = PathBuf::from(init_json["config_dir"].as_str().unwrap());
    fs::write(config_dir.join("sample.json"), r#"{"enabled":true}"#).unwrap();

    let list_out = run(&["config", ws.to_str().unwrap(), "list", "--json"]);
    assert!(list_out.status.success());
    let list_json: serde_json::Value = serde_json::from_slice(&list_out.stdout).unwrap();
    assert!(list_json
        .as_array()
        .unwrap()
        .iter()
        .any(|i| i["instance_id"] == "inst1"));

    let backup_out = run(&[
        "config",
        ws.to_str().unwrap(),
        "backup",
        "inst1",
        "--label",
        "smoke",
        "--json",
    ]);
    assert!(
        backup_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&backup_out.stderr)
    );

    let backups_out = run(&["config", ws.to_str().unwrap(), "backups", "inst1", "--json"]);
    assert!(backups_out.status.success());
    let backups_json: serde_json::Value = serde_json::from_slice(&backups_out.stdout).unwrap();
    assert_eq!(backups_json.as_array().unwrap().len(), 1);

    let dir_a = temp.path().join("dirA");
    let dir_b = temp.path().join("dirB");
    fs::create_dir_all(&dir_a).unwrap();
    fs::create_dir_all(&dir_b).unwrap();
    fs::write(dir_a.join("a.json"), r#"{"k":1}"#).unwrap();
    fs::write(dir_b.join("a.json"), r#"{"k":2}"#).unwrap();

    let diff_out = run(&[
        "config",
        ws.to_str().unwrap(),
        "diff",
        dir_a.to_str().unwrap(),
        dir_b.to_str().unwrap(),
        "--json",
    ]);
    assert!(
        diff_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&diff_out.stderr)
    );
    let diff_json: serde_json::Value = serde_json::from_slice(&diff_out.stdout).unwrap();
    assert_eq!(diff_json["files"].as_array().unwrap().len(), 1);
}

#[test]
fn bad_subcommand_usage_fails_without_stdout() {
    for args in [
        vec!["config"],
        vec!["update", "mods", "1.21.4"],
        vec!["deps", "mods", "1.21.4", "--loader", "fabric"],
    ] {
        let output = run(&args);
        assert!(!output.status.success(), "accepted bad args: {args:?}");
        assert!(output.stdout.is_empty(), "unexpected stdout for {args:?}");
        assert!(!output.stderr.is_empty(), "missing stderr for {args:?}");
    }
}
