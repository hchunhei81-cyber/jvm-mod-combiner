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
