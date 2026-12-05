use crate::placement_manifest::ValidatedPlacementManifest;
use sha2::{Digest, Sha256};
use std::ffi::CString;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static TEMP_ID: AtomicU64 = AtomicU64::new(0);

const BUFFER_SIZE: usize = 64 * 1024;
const TEMP_ATTEMPTS: usize = 128;

#[derive(Debug)]
pub struct ApplyReport {
    pub published_files: Vec<PathBuf>,
}

struct Source {
    file: File,
    before: fs::Metadata,
}

struct Staged {
    temp_name: CString,
    destination_name: CString,
    destination_path: PathBuf,
    file: File,
}

#[derive(Clone, Copy)]
struct Identity {
    dev: u64,
    ino: u64,
}

fn c_name(path: &Path) -> Result<CString, String> {
    let name = path
        .file_name()
        .ok_or_else(|| format!("missing filename: {}", path.display()))?;

    CString::new(name.as_bytes()).map_err(|_| format!("filename contains NUL: {}", path.display()))
}

/// Resolve an absolute path component by component, refusing symlinks.
/// The returned descriptor remains bound to the opened filesystem object.
fn open_absolute(path: &Path, directory: bool) -> Result<File, String> {
    if !path.is_absolute() {
        return Err(format!("path must be absolute: {}", path.display()));
    }

    let root = CString::new("/").unwrap();

    let fd = unsafe {
        libc::open(
            root.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
        )
    };

    if fd < 0 {
        return Err(format!(
            "cannot open filesystem root: {}",
            std::io::Error::last_os_error()
        ));
    }

    let mut current = unsafe { File::from_raw_fd(fd) };
    let components: Vec<_> = path.components().collect();

    if components.is_empty() {
        return Err("empty absolute path".into());
    }

    for (index, component) in components.iter().enumerate() {
        match component {
            Component::RootDir => continue,
            Component::Normal(part) => {
                let final_component = index == components.len() - 1;
                let name = CString::new(part.as_bytes())
                    .map_err(|_| "path component contains NUL".to_owned())?;

                let flags = if final_component && !directory {
                    libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC
                } else {
                    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC
                };

                let fd = unsafe { libc::openat(current.as_raw_fd(), name.as_ptr(), flags) };

                if fd < 0 {
                    return Err(format!(
                        "cannot safely open {}: {}",
                        path.display(),
                        std::io::Error::last_os_error()
                    ));
                }

                current = unsafe { File::from_raw_fd(fd) };
            }
            _ => return Err(format!("unsafe path component: {}", path.display())),
        }
    }

    let metadata = current
        .metadata()
        .map_err(|e| format!("cannot inspect {}: {e}", path.display()))?;

    if directory && !metadata.is_dir() {
        return Err(format!("not a directory: {}", path.display()));
    }
    if !directory && !metadata.is_file() {
        return Err(format!("not a regular file: {}", path.display()));
    }

    Ok(current)
}

fn hash_file(file: &mut File) -> Result<(u64, String), String> {
    file.seek(SeekFrom::Start(0))
        .map_err(|e| format!("cannot seek source: {e}"))?;

    let mut hasher = Sha256::new();
    let mut buffer = [0u8; BUFFER_SIZE];
    let mut total = 0u64;

    loop {
        let count = file
            .read(&mut buffer)
            .map_err(|e| format!("cannot read source: {e}"))?;

        if count == 0 {
            break;
        }

        total = total
            .checked_add(count as u64)
            .ok_or_else(|| "source size overflow".to_owned())?;

        hasher.update(&buffer[..count]);
    }

    let digest = hasher.finalize();
    let hash = digest.iter().map(|b| format!("{b:02x}")).collect();

    Ok((total, hash))
}

fn source_unchanged(before: &fs::Metadata, after: &fs::Metadata) -> bool {
    before.is_file()
        && after.is_file()
        && before.dev() == after.dev()
        && before.ino() == after.ino()
        && before.len() == after.len()
        && before.mtime() == after.mtime()
        && before.mtime_nsec() == after.mtime_nsec()
        && before.ctime() == after.ctime()
        && before.ctime_nsec() == after.ctime_nsec()
}

fn destination_absent(dir: &File, name: &CString) -> Result<(), String> {
    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();

    let result = unsafe {
        libc::fstatat(
            dir.as_raw_fd(),
            name.as_ptr(),
            stat.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };

    if result == 0 {
        return Err("destination already exists".into());
    }

    let error = std::io::Error::last_os_error();

    if error.raw_os_error() == Some(libc::ENOENT) {
        Ok(())
    } else {
        Err(format!("cannot inspect destination: {error}"))
    }
}

fn create_temp(dir: &File) -> Result<(CString, File), String> {
    for _ in 0..TEMP_ATTEMPTS {
        let id = TEMP_ID.fetch_add(1, Ordering::Relaxed);
        let name =
            CString::new(format!(".jvm-combiner-stage-{}-{id}", std::process::id())).unwrap();

        let fd = unsafe {
            libc::openat(
                dir.as_raw_fd(),
                name.as_ptr(),
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                0o600,
            )
        };

        if fd >= 0 {
            return Ok((name, unsafe { File::from_raw_fd(fd) }));
        }

        let error = std::io::Error::last_os_error();

        if error.raw_os_error() != Some(libc::EEXIST) {
            return Err(format!("cannot create staging file: {error}"));
        }
    }

    Err("staging filename collision limit reached".into())
}

fn unlink_owned(dir: &File, name: &CString, expected: Identity) -> Result<(), String> {
    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    let result = unsafe {
        libc::fstatat(
            dir.as_raw_fd(),
            name.as_ptr(),
            stat.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };

    if result != 0 {
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ENOENT) {
            return Ok(());
        }
        return Err(format!("cannot inspect cleanup target: {error}"));
    }

    let stat = unsafe { stat.assume_init() };
    if (stat.st_mode & libc::S_IFMT) != libc::S_IFREG
        || stat.st_dev as u64 != expected.dev
        || stat.st_ino as u64 != expected.ino
    {
        return Err("cleanup refused: file identity changed".into());
    }

    let result = unsafe { libc::unlinkat(dir.as_raw_fd(), name.as_ptr(), 0) };
    if result == 0 {
        Ok(())
    } else {
        Err(format!(
            "cannot unlink owned file: {}",
            std::io::Error::last_os_error()
        ))
    }
}

fn identity_from_file(file: &File) -> Result<Identity, String> {
    let metadata = file
        .metadata()
        .map_err(|e| format!("cannot inspect open file: {e}"))?;
    if !metadata.is_file() {
        return Err("open staging object is not a regular file".into());
    }
    Ok(Identity {
        dev: metadata.dev(),
        ino: metadata.ino(),
    })
}

fn cleanup_staged(dir: &File, staged: &[Staged]) -> Vec<String> {
    let mut failures = Vec::new();
    for item in staged {
        match identity_from_file(&item.file)
            .and_then(|identity| unlink_owned(dir, &item.temp_name, identity))
        {
            Ok(()) => {}
            Err(error) => failures.push(format!(
                "staging cleanup {} failed: {error}",
                item.temp_name.to_string_lossy()
            )),
        }
    }
    failures
}

fn append_cleanup_errors(mut error: String, failures: Vec<String>) -> String {
    if !failures.is_empty() {
        error.push_str("; cleanup incomplete: ");
        error.push_str(&failures.join("; "));
    }
    error
}

fn validate_destination_directory(dir: &File) -> Result<(), String> {
    let metadata = dir
        .metadata()
        .map_err(|e| format!("cannot inspect destination directory: {e}"))?;
    let effective_uid = unsafe { libc::geteuid() } as u32;

    if !metadata.is_dir() {
        return Err("destination is not a directory".into());
    }
    if metadata.uid() != effective_uid {
        return Err("destination directory is not owned by the effective user".into());
    }
    if metadata.mode() & 0o022 != 0 {
        return Err("destination directory is group/world writable".into());
    }
    Ok(())
}

fn publish_link(dir: &File, temp: &CString, destination: &CString) -> Result<(), String> {
    let result = unsafe {
        libc::linkat(
            dir.as_raw_fd(),
            temp.as_ptr(),
            dir.as_raw_fd(),
            destination.as_ptr(),
            0,
        )
    };

    if result == 0 {
        Ok(())
    } else {
        Err(format!(
            "cannot publish without overwriting: {}",
            std::io::Error::last_os_error()
        ))
    }
}

fn inspect_identity(dir: &File, name: &CString) -> Result<Identity, String> {
    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();

    let result = unsafe {
        libc::fstatat(
            dir.as_raw_fd(),
            name.as_ptr(),
            stat.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };

    if result != 0 {
        return Err(format!(
            "cannot inspect published file: {}",
            std::io::Error::last_os_error()
        ));
    }

    let stat = unsafe { stat.assume_init() };

    if (stat.st_mode & libc::S_IFMT) != libc::S_IFREG {
        return Err("published object is not a regular file".into());
    }

    Ok(Identity {
        dev: stat.st_dev as u64,
        ino: stat.st_ino as u64,
    })
}

fn rollback(dir: &File, published: &[(CString, Identity)]) -> Vec<String> {
    let mut failures = Vec::new();

    for (name, expected) in published.iter().rev() {
        if let Err(error) = unlink_owned(dir, name, *expected) {
            failures.push(format!(
                "rollback {} failed: {error}",
                name.to_string_lossy()
            ));
        }
    }

    if let Err(error) = dir.sync_all() {
        failures.push(format!("rollback directory sync failed: {error}"));
    }

    failures
}

/// Deploy a previously validated manifest.
///
/// Publication is per-file and uses no-overwrite hard links. On failure,
/// already-published files are removed only if their inode identity still
/// matches the open staging file. This is compensating rollback, not an
/// atomic multi-file transaction.
pub fn apply_validated_manifest(
    manifest: &ValidatedPlacementManifest,
) -> Result<ApplyReport, String> {
    let dir = open_absolute(manifest.mods_directory(), true)?;
    validate_destination_directory(&dir)?;

    let mut sources = Vec::with_capacity(manifest.entries().len());
    let mut destinations = Vec::with_capacity(manifest.entries().len());

    // Phase 1: verify every source and preflight every destination.
    for entry in manifest.entries() {
        if entry.loader() != manifest.target_loader() {
            return Err(format!("Loader mismatch: {}", entry.mod_id()));
        }

        let mut source = open_absolute(entry.source_jar(), false)?;
        let before = source
            .metadata()
            .map_err(|e| format!("cannot inspect {}: {e}", entry.mod_id()))?;

        let (size, hash) = hash_file(&mut source)?;
        let after = source
            .metadata()
            .map_err(|e| format!("cannot re-inspect {}: {e}", entry.mod_id()))?;

        if !source_unchanged(&before, &after)
            || size != entry.size_bytes()
            || hash != entry.sha256()
        {
            return Err(format!("source verification failed: {}", entry.mod_id()));
        }

        source
            .seek(SeekFrom::Start(0))
            .map_err(|e| format!("cannot rewind {}: {e}", entry.mod_id()))?;

        let destination_name = c_name(entry.destination_jar())?;
        destination_absent(&dir, &destination_name)?;

        sources.push(Source {
            file: source,
            before,
        });
        destinations.push((destination_name, entry.destination_jar().to_path_buf()));
    }

    // Phase 2: stage every file before publishing any destination.
    let mut staged: Vec<Staged> = Vec::with_capacity(sources.len());

    for (index, source) in sources.iter_mut().enumerate() {
        let (temp_name, mut temp_file) = match create_temp(&dir) {
            Ok(value) => value,
            Err(error) => {
                return Err(append_cleanup_errors(error, cleanup_staged(&dir, &staged)));
            }
        };

        let mut hasher = Sha256::new();
        let mut buffer = [0u8; BUFFER_SIZE];
        let mut total = 0u64;

        let copy_result = (|| -> Result<(), String> {
            loop {
                let count = source
                    .file
                    .read(&mut buffer)
                    .map_err(|e| format!("source read failed: {e}"))?;
                if count == 0 {
                    break;
                }

                total = total
                    .checked_add(count as u64)
                    .ok_or_else(|| "copy size overflow".to_owned())?;
                hasher.update(&buffer[..count]);
                temp_file
                    .write_all(&buffer[..count])
                    .map_err(|e| format!("staging write failed: {e}"))?;
            }

            let after = source
                .file
                .metadata()
                .map_err(|e| format!("cannot re-inspect source: {e}"))?;
            if !source_unchanged(&source.before, &after) {
                return Err("source changed during copy".into());
            }

            let entry = &manifest.entries()[index];
            let digest = hasher.finalize();
            let hash: String = digest.iter().map(|b| format!("{b:02x}")).collect();

            if total != entry.size_bytes() || hash != entry.sha256() {
                return Err(format!(
                    "copied content verification failed: {}",
                    entry.mod_id()
                ));
            }

            temp_file
                .sync_all()
                .map_err(|e| format!("staging sync failed: {e}"))?;
            Ok(())
        })();

        if let Err(error) = copy_result {
            let current_identity = identity_from_file(&temp_file);
            drop(temp_file);

            let mut cleanup = Vec::new();
            if let Ok(identity) = current_identity {
                if let Err(e) = unlink_owned(&dir, &temp_name, identity) {
                    cleanup.push(format!("current staging cleanup failed: {e}"));
                }
            } else if let Err(e) = current_identity {
                cleanup.push(e);
            }
            cleanup.extend(cleanup_staged(&dir, &staged));
            return Err(append_cleanup_errors(error, cleanup));
        }

        staged.push(Staged {
            temp_name,
            destination_name: destinations[index].0.clone(),
            destination_path: destinations[index].1.clone(),
            file: temp_file,
        });
    }

    // Phase 3: publish without overwriting and track each published inode.
    let mut published: Vec<(CString, Identity)> = Vec::new();
    let mut published_paths = Vec::new();

    for item in &staged {
        let identity = match identity_from_file(&item.file) {
            Ok(identity) => identity,
            Err(error) => {
                let rollback_errors = rollback(&dir, &published);
                let cleanup_errors = cleanup_staged(&dir, &staged);
                return Err(append_cleanup_errors(
                    format!(
                        "{error}; rollback: {}",
                        if rollback_errors.is_empty() {
                            "complete".into()
                        } else {
                            rollback_errors.join("; ")
                        }
                    ),
                    cleanup_errors,
                ));
            }
        };

        match inspect_identity(&dir, &item.temp_name) {
            Ok(actual) if actual.dev == identity.dev && actual.ino == identity.ino => {}
            Ok(_) => {
                let rollback_errors = rollback(&dir, &published);
                let cleanup_errors = cleanup_staged(&dir, &staged);
                return Err(append_cleanup_errors(
                    format!(
                        "staging path identity changed; rollback: {}",
                        rollback_errors.join("; ")
                    ),
                    cleanup_errors,
                ));
            }
            Err(error) => {
                let rollback_errors = rollback(&dir, &published);
                let cleanup_errors = cleanup_staged(&dir, &staged);
                return Err(append_cleanup_errors(
                    format!("{error}; rollback: {}", rollback_errors.join("; ")),
                    cleanup_errors,
                ));
            }
        }

        if let Err(error) = publish_link(&dir, &item.temp_name, &item.destination_name) {
            let rollback_errors = rollback(&dir, &published);
            let cleanup_errors = cleanup_staged(&dir, &staged);
            let error = if rollback_errors.is_empty() {
                error
            } else {
                format!(
                    "{error}; rollback incomplete: {}",
                    rollback_errors.join("; ")
                )
            };
            return Err(append_cleanup_errors(error, cleanup_errors));
        }

        // Record immediately after linkat succeeds, before any further fallible operation.
        published.push((item.destination_name.clone(), identity));
        published_paths.push(item.destination_path.clone());

        match inspect_identity(&dir, &item.destination_name) {
            Ok(actual) if actual.dev == identity.dev && actual.ino == identity.ino => {}
            Ok(_) => {
                let rollback_errors = rollback(&dir, &published);
                let cleanup_errors = cleanup_staged(&dir, &staged);
                return Err(append_cleanup_errors(
                    format!(
                        "published destination identity changed; rollback: {}",
                        rollback_errors.join("; ")
                    ),
                    cleanup_errors,
                ));
            }
            Err(error) => {
                let rollback_errors = rollback(&dir, &published);
                let cleanup_errors = cleanup_staged(&dir, &staged);
                return Err(append_cleanup_errors(
                    format!("{error}; rollback: {}", rollback_errors.join("; ")),
                    cleanup_errors,
                ));
            }
        }

        if let Err(error) = unlink_owned(&dir, &item.temp_name, identity) {
            let rollback_errors = rollback(&dir, &published);
            let cleanup_errors = cleanup_staged(&dir, &staged);
            let error = if rollback_errors.is_empty() {
                error
            } else {
                format!(
                    "{error}; rollback incomplete: {}",
                    rollback_errors.join("; ")
                )
            };
            return Err(append_cleanup_errors(error, cleanup_errors));
        }
    }

    if let Err(error) = dir.sync_all() {
        let rollback_errors = rollback(&dir, &published);
        let cleanup_errors = cleanup_staged(&dir, &staged);
        let error = if rollback_errors.is_empty() {
            format!("published directory sync failed: {error}")
        } else {
            format!(
                "published directory sync failed: {error}; rollback incomplete: {}",
                rollback_errors.join("; ")
            )
        };
        return Err(append_cleanup_errors(error, cleanup_errors));
    }

    Ok(ApplyReport {
        published_files: published_paths,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::placement_manifest::{PlacementManifestContext, validate_manifest_json};
    use std::os::unix::fs::PermissionsExt;

    struct Fixture {
        root: PathBuf,
        sandbox: PathBuf,
        mods: PathBuf,
        source: PathBuf,
        manifest: ValidatedPlacementManifest,
    }

    impl Fixture {
        fn new() -> Self {
            let base = std::env::temp_dir()
                .canonicalize()
                .expect("canonicalize temp directory");
            let id = TEMP_ID.fetch_add(1, Ordering::Relaxed);
            let root = base.join(format!(
                "jvm-combiner-apply-test-{}-{id}",
                std::process::id()
            ));
            let sandbox = root.join("sandbox");
            let mods = sandbox.join("mods");
            let source_dir = sandbox.join("source");
            let source = source_dir.join("example.jar");

            fs::create_dir_all(&mods).expect("create mods directory");
            fs::create_dir_all(&source_dir).expect("create source directory");
            fs::set_permissions(&root, fs::Permissions::from_mode(0o700))
                .expect("secure test root");
            fs::set_permissions(&sandbox, fs::Permissions::from_mode(0o700))
                .expect("secure sandbox");
            fs::set_permissions(&mods, fs::Permissions::from_mode(0o700))
                .expect("secure mods directory");
            fs::set_permissions(&source_dir, fs::Permissions::from_mode(0o700))
                .expect("secure source directory");

            let bytes = b"fixture jar payload";
            fs::write(&source, bytes).expect("write source fixture");

            let digest = Sha256::digest(bytes);
            let sha256: String = digest.iter().map(|b| format!("{b:02x}")).collect();

            let json = serde_json::json!({
                "schema_version": 2,
                "minecraft_version": "1.21.4",
                "target_loader": "fabric",
                "sandbox_root": sandbox,
                "mods_directory": mods,
                "entries": [{
                    "mod_id": "example",
                    "version": "1.0.0",
                    "loader": "fabric",
                    "source_jar": source,
                    "destination_jar": mods.join("example.jar"),
                    "size_bytes": bytes.len(),
                    "sha256": sha256
                }]
            });

            let context = PlacementManifestContext {
                minecraft_version: "1.21.4".into(),
                target_loader: "fabric".into(),
                sandbox_root: sandbox.clone(),
                mods_directory: mods.clone(),
            };

            let manifest = validate_manifest_json(&json.to_string(), &context)
                .expect("validate fixture manifest");

            Self {
                root,
                sandbox,
                mods,
                source,
                manifest,
            }
        }

        fn destination(&self) -> PathBuf {
            self.mods.join("example.jar")
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn apply_copies_verified_file_without_modifying_source() {
        let fixture = Fixture::new();
        let original = fs::read(&fixture.source).expect("read original source");

        let report = apply_validated_manifest(&fixture.manifest).expect("apply validated manifest");

        assert_eq!(report.published_files, vec![fixture.destination()]);
        assert_eq!(fs::read(&fixture.destination()).unwrap(), original);
        assert_eq!(fs::read(&fixture.source).unwrap(), original);
    }

    #[test]
    fn apply_rejects_source_changed_after_manifest_validation() {
        let fixture = Fixture::new();
        fs::write(&fixture.source, b"tampered after validation").expect("tamper source");

        let error = apply_validated_manifest(&fixture.manifest)
            .expect_err("changed source must be rejected");

        assert!(error.contains("source verification failed"), "{error}");
        assert!(!fixture.destination().exists());
    }

    #[test]
    fn apply_rejects_destination_created_after_prevalidation() {
        let fixture = Fixture::new();
        let destination = fixture.destination();
        fs::write(&destination, b"user data").expect("create competing destination");

        let error = apply_validated_manifest(&fixture.manifest)
            .expect_err("existing destination must be rejected");

        assert!(error.contains("destination already exists"), "{error}");
        assert_eq!(fs::read(destination).unwrap(), b"user data");
    }

    #[test]
    fn apply_rejects_fifo_source_without_blocking() {
        let fixture = Fixture::new();
        fs::remove_file(&fixture.source).expect("remove source fixture");

        let source_name = CString::new(fixture.source.as_os_str().as_bytes()).unwrap();
        let result = unsafe { libc::mkfifo(source_name.as_ptr(), 0o600) };
        assert_eq!(result, 0, "create FIFO source");

        let error =
            apply_validated_manifest(&fixture.manifest).expect_err("FIFO source must be rejected");

        assert!(error.contains("not a regular file"), "{error}");
        assert!(!fixture.destination().exists());
    }

    #[test]
    fn rollback_removes_only_the_published_inode() {
        let fixture = Fixture::new();
        let destination = fixture.destination();
        fs::write(&destination, b"published").expect("create published file");

        let open_file = File::open(&destination).expect("open published file");
        let identity = identity_from_file(&open_file).expect("published identity");
        let name = c_name(&destination).expect("destination name");

        let failures = rollback(
            &open_absolute(&fixture.mods, true).unwrap(),
            &[(name, identity)],
        );

        assert!(failures.is_empty(), "{failures:?}");
        assert!(!destination.exists());
        drop(open_file);
    }

    #[test]
    fn rollback_refuses_to_delete_replacement_inode() {
        let fixture = Fixture::new();
        let destination = fixture.destination();
        fs::write(&destination, b"original published inode").expect("create original file");

        // Keep the original inode open to prevent inode-number reuse.
        let original = File::open(&destination).expect("open original file");
        let identity = identity_from_file(&original).expect("original identity");
        let name = c_name(&destination).expect("destination name");

        fs::remove_file(&destination).expect("remove original directory entry");
        fs::write(&destination, b"replacement").expect("create replacement file");

        let dir = open_absolute(&fixture.mods, true).unwrap();
        let failures = rollback(&dir, &[(name, identity)]);

        assert_eq!(failures.len(), 1, "{failures:?}");
        assert!(failures[0].contains("identity changed"), "{failures:?}");
        assert_eq!(fs::read(&destination).unwrap(), b"replacement");
        drop(original);
    }
}
