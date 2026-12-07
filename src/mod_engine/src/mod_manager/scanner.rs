//! Finds `.jar` files and turns each into a `ScannedMod`.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use super::archive::JarArchive;
use super::detector::detect;
use super::metadata::common::ModMetadata;

#[derive(Debug, Clone)]
pub struct ScannedMod {
    pub path: PathBuf,
    /// One entry per loader the jar supports (multi-loader jars have several).
    pub candidates: Vec<ModMetadata>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct ScanFailure {
    pub path: PathBuf,
    pub reason: String,
}

#[derive(Debug, Default)]
pub struct ScanResult {
    pub mods: Vec<ScannedMod>,
    pub failures: Vec<ScanFailure>,
}

pub fn file_name_of(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn is_jar(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("jar"))
}

const MAX_SCANNED_JARS: usize = 4096;

/// Collect regular JAR files without following symlinks.
/// Traversal is deterministic and bounded by the global scan limit.
fn collect_jars(root: &Path, recursive: bool) -> (Vec<PathBuf>, Vec<ScanFailure>) {
    let mut jars = Vec::new();
    let mut failures = Vec::new();
    let mut stack = vec![root.to_path_buf()];

    'directories: while let Some(dir) = stack.pop() {
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => {
                failures.push(ScanFailure {
                    path: dir,
                    reason: format!("cannot read Mod directory: {error}"),
                });
                continue;
            }
        };

        let mut directory_entries = Vec::new();
        for entry in entries {
            match entry {
                Ok(entry) => directory_entries.push(entry),
                Err(error) => failures.push(ScanFailure {
                    path: dir.clone(),
                    reason: format!("directory entry error: {error}"),
                }),
            }
        }
        directory_entries.sort_by_key(|entry| entry.path());

        let mut child_dirs = Vec::new();

        for entry in directory_entries {
            let path = entry.path();
            let file_type = match entry.file_type() {
                Ok(file_type) => file_type,
                Err(error) => {
                    failures.push(ScanFailure {
                        path,
                        reason: format!("cannot inspect directory entry type: {error}"),
                    });
                    continue;
                }
            };

            if file_type.is_dir() {
                if recursive {
                    child_dirs.push(path);
                }
                continue;
            }

            // Deliberately reject symlinks, FIFOs, sockets and device files.
            if !file_type.is_file() || !is_jar(&path) {
                continue;
            }

            if jars.len() >= MAX_SCANNED_JARS {
                failures.push(ScanFailure {
                    path,
                    reason: format!("scan stopped: JAR count limit reached ({MAX_SCANNED_JARS})"),
                });
                break 'directories;
            }

            jars.push(path);
        }

        // Reverse push makes the next popped directory lexically first.
        stack.extend(child_dirs.into_iter().rev());
    }

    jars.sort();
    failures.sort_by(|a, b| a.path.cmp(&b.path).then_with(|| a.reason.cmp(&b.reason)));

    (jars, failures)
}

pub fn scan_file(path: &Path) -> Result<ScannedMod, ScanFailure> {
    let fail = |reason: String| ScanFailure {
        path: path.to_path_buf(),
        reason,
    };

    let mut archive = JarArchive::open(path).map_err(|e| fail(e.to_string()))?;
    let detection = detect(&mut archive);

    if detection.candidates.is_empty() {
        let reason = Some(detection.issues.join("; "))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                "no supported mod metadata (not a Fabric/Forge/NeoForge/mcmod.info mod, \
                 or an old Forge mod that only uses @Mod annotations)"
                    .to_owned()
            });
        return Err(fail(reason));
    }
    Ok(ScannedMod {
        path: path.to_path_buf(),
        candidates: detection.candidates,
        warnings: detection.issues,
    })
}

pub fn scan_dir(root: &Path, recursive: bool) -> io::Result<ScanResult> {
    let (jars, failures) = collect_jars(root, recursive);
    let mut result = ScanResult {
        mods: Vec::new(),
        failures,
    };

    for jar in jars {
        match scan_file(&jar) {
            Ok(m) => result.mods.push(m),
            Err(f) => result.failures.push(f),
        }
    }

    result.mods.sort_by(|a, b| a.path.cmp(&b.path));
    result
        .failures
        .sort_by(|a, b| a.path.cmp(&b.path).then_with(|| a.reason.cmp(&b.reason)));

    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        sync::atomic::{AtomicU64, Ordering},
        time::{SystemTime, UNIX_EPOCH},
    };

    static NEXT_ID: AtomicU64 = AtomicU64::new(0);

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            let nonce = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "mod-engine-scanner-{}-{nonce}-{id}",
                std::process::id()
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn touch(path: &Path) {
        fs::write(path, []).unwrap();
    }

    #[test]
    fn collects_only_regular_jar_files_and_sorts_them() {
        let dir = TestDir::new();
        touch(&dir.path().join("z.jar"));
        touch(&dir.path().join("a.JAR"));
        touch(&dir.path().join("ignored.zip"));
        fs::create_dir(dir.path().join("directory.jar")).unwrap();

        let (jars, failures) = collect_jars(dir.path(), false);

        assert!(failures.is_empty());
        assert_eq!(
            jars,
            vec![dir.path().join("a.JAR"), dir.path().join("z.jar"),]
        );
    }

    #[test]
    fn recursive_flag_controls_subdirectory_scanning() {
        let dir = TestDir::new();
        let nested = dir.path().join("nested");
        fs::create_dir(&nested).unwrap();
        touch(&dir.path().join("root.jar"));
        touch(&nested.join("nested.jar"));

        let (shallow, shallow_failures) = collect_jars(dir.path(), false);
        let (deep, deep_failures) = collect_jars(dir.path(), true);

        assert!(shallow_failures.is_empty());
        assert!(deep_failures.is_empty());
        assert_eq!(shallow, vec![dir.path().join("root.jar")]);
        assert_eq!(
            deep,
            vec![
                dir.path().join("nested/nested.jar"),
                dir.path().join("root.jar"),
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn does_not_follow_file_or_directory_symlinks() {
        use std::os::unix::fs::symlink;

        let dir = TestDir::new();
        let outside = TestDir::new();
        touch(&outside.path().join("external.jar"));
        touch(&dir.path().join("real.jar"));

        symlink(
            outside.path().join("external.jar"),
            dir.path().join("linked.jar"),
        )
        .unwrap();
        symlink(outside.path(), dir.path().join("linked-directory")).unwrap();

        let (jars, failures) = collect_jars(dir.path(), true);

        assert!(failures.is_empty());
        assert_eq!(jars, vec![dir.path().join("real.jar")]);
    }

    #[test]
    fn enforces_global_jar_limit_and_reports_overflow() {
        let dir = TestDir::new();

        for index in 0..=MAX_SCANNED_JARS {
            touch(&dir.path().join(format!("{index:04}.jar")));
        }

        let (jars, failures) = collect_jars(dir.path(), false);

        assert_eq!(jars.len(), MAX_SCANNED_JARS);
        assert_eq!(failures.len(), 1);
        assert_eq!(
            failures[0].path,
            dir.path().join(format!("{:04}.jar", MAX_SCANNED_JARS))
        );
        assert!(failures[0].reason.contains("count limit"));
    }

    #[test]
    fn missing_root_is_ignored() {
        let dir = TestDir::new();
        let missing = dir.path().join("does-not-exist");

        let (jars, failures) = collect_jars(&missing, true);

        assert!(jars.is_empty());
        assert!(failures.is_empty());
    }
}
