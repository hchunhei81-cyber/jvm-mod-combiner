use crate::placement_journal::{
    self, ApplyJournal, FileIdentity, JOURNAL_VERSION, JournalFile, JournalState,
};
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

/// Acquire a persistent advisory lock for cooperating Apply processes.
/// The lock file is intentionally never unlinked: unlinking it could split
/// concurrent processes across different lock inodes.
fn acquire_apply_lock(dir: &File) -> Result<File, String> {
    let name = CString::new(".jvm-combiner-apply.lock").unwrap();

    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDWR | libc::O_CREAT | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o600,
        )
    };

    if fd < 0 {
        return Err(format!(
            "cannot open Apply lock: {}",
            std::io::Error::last_os_error()
        ));
    }

    let lock = unsafe { File::from_raw_fd(fd) };
    let metadata = lock
        .metadata()
        .map_err(|e| format!("cannot inspect Apply lock: {e}"))?;

    if !metadata.is_file()
        || metadata.uid() != unsafe { libc::geteuid() } as u32
        || metadata.mode() & 0o777 != 0o600
        || metadata.nlink() != 1
    {
        return Err("Apply lock has unsafe type, owner, permissions, or link count".into());
    }

    let result = unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };

    if result != 0 {
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::EWOULDBLOCK) {
            return Err("another Apply operation holds the deployment lock".into());
        }
        return Err(format!("cannot acquire Apply lock: {error}"));
    }

    Ok(lock)
}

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

struct StagingArea {
    name: CString,
    dir: File,
}

#[derive(Clone, Copy)]
struct Identity {
    dev: u64,
    ino: u64,
}

fn verify_staging_entry(parent: &File, name: &CString, dir: &File) -> Result<(), String> {
    let metadata = dir
        .metadata()
        .map_err(|e| format!("cannot inspect staging directory FD: {e}"))?;

    if !metadata.is_dir() {
        return Err("open staging FD is not a directory".into());
    }

    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    let result = unsafe {
        libc::fstatat(
            parent.as_raw_fd(),
            name.as_ptr(),
            stat.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };

    if result != 0 {
        return Err(format!(
            "cannot verify staging directory entry: {}",
            std::io::Error::last_os_error()
        ));
    }

    let stat = unsafe { stat.assume_init() };

    if (stat.st_mode & libc::S_IFMT) != libc::S_IFDIR
        || stat.st_dev as u64 != metadata.dev()
        || stat.st_ino as u64 != metadata.ino()
    {
        return Err("staging directory entry does not match open FD".into());
    }

    Ok(())
}

fn remove_staging_entry(parent: &File, name: &CString, dir: &File) -> Result<(), String> {
    verify_staging_entry(parent, name, dir)?;

    let result = unsafe { libc::unlinkat(parent.as_raw_fd(), name.as_ptr(), libc::AT_REMOVEDIR) };

    if result != 0 {
        return Err(format!(
            "cannot remove staging directory: {}",
            std::io::Error::last_os_error()
        ));
    }

    parent
        .sync_all()
        .map_err(|e| format!("cannot sync parent after staging cleanup: {e}"))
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

fn create_staging_area(parent: &File) -> Result<StagingArea, String> {
    for _ in 0..TEMP_ATTEMPTS {
        let id = TEMP_ID.fetch_add(1, Ordering::Relaxed);
        let name = CString::new(format!(
            ".jvm-combiner-stage-dir-{}-{id}",
            std::process::id()
        ))
        .unwrap();

        let mkdir_result = unsafe { libc::mkdirat(parent.as_raw_fd(), name.as_ptr(), 0o700) };

        if mkdir_result != 0 {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() == Some(libc::EEXIST) {
                continue;
            }
            return Err(format!("cannot create private staging directory: {error}"));
        }

        let fd = unsafe {
            libc::openat(
                parent.as_raw_fd(),
                name.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };

        if fd < 0 {
            // Fail closed: without an opened FD, directory identity cannot
            // be verified. Preserve the entry rather than deleting by name.
            let open_error = std::io::Error::last_os_error();

            return Err(format!(
                "cannot open private staging directory: {open_error}; \
                 staging entry preserved for manual inspection: {}",
                name.to_string_lossy()
            ));
        }

        let dir = unsafe { File::from_raw_fd(fd) };

        if let Err(error) = verify_staging_entry(parent, &name, &dir) {
            return Err(format!(
                "staging directory identity verification failed: {error}"
            ));
        }

        let metadata = match dir.metadata() {
            Ok(metadata) => metadata,
            Err(error) => {
                let cleanup_error = match remove_staging_entry(parent, &name, &dir) {
                    Ok(()) => String::new(),
                    Err(e) => format!("; staging directory cleanup failed: {e}"),
                };

                return Err(format!(
                    "cannot inspect private staging directory: {error}{cleanup_error}"
                ));
            }
        };

        if !metadata.is_dir()
            || metadata.uid() != unsafe { libc::geteuid() } as u32
            || metadata.mode() & 0o777 != 0o700
        {
            let cleanup_error = match remove_staging_entry(parent, &name, &dir) {
                Ok(()) => String::new(),
                Err(e) => format!("; unsafe staging directory cleanup failed: {e}"),
            };
            return Err(format!(
                "private staging directory has unsafe type, owner, or permissions{cleanup_error}"
            ));
        }

        if let Err(error) = parent.sync_all() {
            let cleanup_error = match remove_staging_entry(parent, &name, &dir) {
                Ok(()) => String::new(),
                Err(e) => format!("; staging directory cleanup failed: {e}"),
            };
            return Err(format!(
                "cannot sync destination after staging directory creation: {error}{cleanup_error}"
            ));
        }

        return Ok(StagingArea { name, dir });
    }

    Err("private staging directory collision limit reached".into())
}

fn cleanup_staging_area(parent: &File, area: &StagingArea, staged: &[Staged]) -> Vec<String> {
    let mut failures = cleanup_staged(&area.dir, staged);

    if let Err(error) = area.dir.sync_all() {
        failures.push(format!("cannot sync private staging directory: {error}"));
    }

    // Preserve the directory if any staged entry could not be safely removed.
    if !failures.is_empty() {
        return failures;
    }

    let expected = match area.dir.metadata() {
        Ok(metadata) => Identity {
            dev: metadata.dev(),
            ino: metadata.ino(),
        },
        Err(error) => {
            failures.push(format!("cannot inspect open staging directory: {error}"));
            return failures;
        }
    };

    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    let result = unsafe {
        libc::fstatat(
            parent.as_raw_fd(),
            area.name.as_ptr(),
            stat.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };

    if result != 0 {
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ENOENT) {
            failures.push("staging directory entry disappeared before cleanup".into());
            return failures;
        }
        failures.push(format!("cannot inspect staging directory entry: {error}"));
        return failures;
    }

    let stat = unsafe { stat.assume_init() };
    if (stat.st_mode & libc::S_IFMT) != libc::S_IFDIR
        || stat.st_dev as u64 != expected.dev
        || stat.st_ino as u64 != expected.ino
    {
        failures.push("staging directory identity changed; refusing removal".into());
        return failures;
    }

    // As with unlink_owned(), fstatat + unlinkat is not an atomic
    // identity-conditional removal. The parent directory's ownership and
    // permissions limit the threat boundary, but do not isolate same-UID
    // processes. Preserve the existing fail-closed identity check above.
    let result =
        unsafe { libc::unlinkat(parent.as_raw_fd(), area.name.as_ptr(), libc::AT_REMOVEDIR) };

    if result != 0 {
        failures.push(format!(
            "cannot remove private staging directory: {}",
            std::io::Error::last_os_error()
        ));
        return failures;
    }

    if let Err(error) = parent.sync_all() {
        failures.push(format!(
            "cannot sync destination after staging cleanup: {error}"
        ));
    }

    failures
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

// The identity check prevents ordinary stale-name cleanup, but POSIX has no
// unlink-by-inode primitive. A same-UID process able to mutate this directory
// can still race the check and unlinkat; the Apply flock only coordinates
// cooperating Apply processes.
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

fn publish_link(
    staging_dir: &File,
    destination_dir: &File,
    temp: &CString,
    destination: &CString,
) -> Result<(), String> {
    let result = unsafe {
        libc::linkat(
            staging_dir.as_raw_fd(),
            temp.as_ptr(),
            destination_dir.as_raw_fd(),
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

fn publish_link_expected(
    staging_dir: &File,
    destination_dir: &File,
    temp: &CString,
    destination: &CString,
    expected: Identity,
) -> Result<(), String> {
    let actual = inspect_identity(staging_dir, temp)?;
    if !same_identity(actual, expected) {
        return Err("staging source identity changed immediately before publication".into());
    }

    publish_link(staging_dir, destination_dir, temp, destination)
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
/// rollback checks each published path against the expected inode before
/// attempting removal. POSIX does not provide atomic unlink-by-inode, so a
/// same-UID process racing directory mutations remains outside this guarantee.
/// This is compensating rollback, not an atomic multi-file transaction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ApplyPhase {
    Stage,
    Publish,
}

pub fn apply_validated_manifest(
    manifest: &ValidatedPlacementManifest,
) -> Result<ApplyReport, String> {
    apply_validated_manifest_with_hook(manifest, |_, _, _| Ok(()))
}

fn apply_validated_manifest_with_hook<F>(
    manifest: &ValidatedPlacementManifest,
    mut checkpoint: F,
) -> Result<ApplyReport, String>
where
    F: FnMut(ApplyPhase, usize, &Path) -> Result<(), String>,
{
    let dir = open_absolute(manifest.mods_directory(), true)?;
    validate_destination_directory(&dir)?;
    // Keep the descriptor alive for the entire operation.
    let _apply_lock = acquire_apply_lock(&dir)?;

    // A prior journal or interrupted journal write must be recovered first.
    placement_journal::ensure_empty_at(&dir)?;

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

    // Phase 2: stage every file in a private directory before publishing.
    let staging = create_staging_area(&dir)?;
    let mut staged: Vec<Staged> = Vec::with_capacity(sources.len());

    for (index, source) in sources.iter_mut().enumerate() {
        let (temp_name, mut temp_file) = match create_temp(&staging.dir) {
            Ok(value) => value,
            Err(error) => {
                return Err(append_cleanup_errors(
                    error,
                    cleanup_staging_area(&dir, &staging, &staged),
                ));
            }
        };

        if let Err(error) = checkpoint(ApplyPhase::Stage, index, manifest.mods_directory()) {
            let cleanup_current = identity_from_file(&temp_file)
                .and_then(|identity| unlink_owned(&staging.dir, &temp_name, identity));
            drop(temp_file);

            let mut failures = Vec::new();
            if let Err(e) = cleanup_current {
                failures.push(format!("current staging cleanup failed: {e}"));
            }
            failures.extend(cleanup_staging_area(&dir, &staging, &staged));
            return Err(append_cleanup_errors(error, failures));
        }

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
                if let Err(e) = unlink_owned(&staging.dir, &temp_name, identity) {
                    cleanup.push(format!("current staging cleanup failed: {e}"));
                }
            } else if let Err(e) = current_identity {
                cleanup.push(e);
            }
            cleanup.extend(cleanup_staging_area(&dir, &staging, &staged));
            return Err(append_cleanup_errors(error, cleanup));
        }

        staged.push(Staged {
            temp_name,
            destination_name: destinations[index].0.clone(),
            destination_path: destinations[index].1.clone(),
            file: temp_file,
        });
    }

    // Phase 3: persist transaction intent before publishing any destination.
    staging
        .dir
        .sync_all()
        .map_err(|e| format!("cannot sync completed staging directory: {e}"))?;

    let destination_metadata = dir
        .metadata()
        .map_err(|e| format!("cannot inspect destination directory: {e}"))?;
    let staging_metadata = staging
        .dir
        .metadata()
        .map_err(|e| format!("cannot inspect staging directory: {e}"))?;

    let mut journal = ApplyJournal {
        version: JOURNAL_VERSION,
        transaction_id: format!(
            "apply-{}-{}",
            std::process::id(),
            TEMP_ID.fetch_add(1, Ordering::Relaxed)
        ),
        state: JournalState::Prepared,
        destination_directory: FileIdentity {
            dev: destination_metadata.dev(),
            ino: destination_metadata.ino(),
        },
        staging_directory: FileIdentity {
            dev: staging_metadata.dev(),
            ino: staging_metadata.ino(),
        },
        files: Vec::with_capacity(staged.len()),
    };

    for (index, item) in staged.iter().enumerate() {
        let identity = match identity_from_file(&item.file) {
            Ok(value) => value,
            Err(error) => {
                return Err(append_cleanup_errors(
                    error,
                    cleanup_staging_area(&dir, &staging, &staged),
                ));
            }
        };

        match inspect_identity(&staging.dir, &item.temp_name) {
            Ok(actual) if actual.dev == identity.dev && actual.ino == identity.ino => {}
            Ok(_) => {
                return Err(append_cleanup_errors(
                    "staging inode changed before journal creation".into(),
                    cleanup_staging_area(&dir, &staging, &staged),
                ));
            }
            Err(error) => {
                return Err(append_cleanup_errors(
                    error,
                    cleanup_staging_area(&dir, &staging, &staged),
                ));
            }
        }

        let entry = &manifest.entries()[index];
        journal.files.push(JournalFile {
            destination_name: item.destination_name.to_string_lossy().into_owned(),
            staging_name: item.temp_name.to_string_lossy().into_owned(),
            identity: FileIdentity {
                dev: identity.dev,
                ino: identity.ino,
            },
            size: entry.size_bytes(),
            sha256: entry.sha256().to_owned(),
            published: false,
        });
    }

    // A failed persistence may leave journal.tmp. Preserve staging evidence
    // rather than attempting cleanup when persistence outcome is uncertain.
    placement_journal::persist_at(&dir, &journal)
        .map_err(|e| format!("cannot persist PREPARED journal; staging preserved: {e}"))?;

    journal.state = JournalState::Publishing;
    placement_journal::persist_at(&dir, &journal)
        .map_err(|e| format!("cannot persist PUBLISHING journal; staging preserved: {e}"))?;

    let mut published: Vec<(CString, Identity)> = Vec::new();
    let mut published_paths = Vec::new();

    // Ordinary, known failures may be compensated. If rollback or staging
    // cleanup fails, retain the journal and remaining evidence for recovery.
    let abort_transaction = |error: String, published: &[(CString, Identity)]| -> String {
        let rollback_errors = rollback(&dir, published);
        if !rollback_errors.is_empty() {
            return format!(
                "{error}; rollback incomplete; journal and staging preserved: {}",
                rollback_errors.join("; ")
            );
        }

        let cleanup_errors = cleanup_staging_area(&dir, &staging, &staged);
        if !cleanup_errors.is_empty() {
            return format!(
                "{error}; rollback complete; staging cleanup incomplete; \
                     journal preserved: {}",
                cleanup_errors.join("; ")
            );
        }

        match placement_journal::remove_at(&dir) {
            Ok(()) => error,
            Err(remove_error) => format!(
                "{error}; rollback and staging cleanup complete, \
                     but journal removal failed: {remove_error}"
            ),
        }
    };

    for (publish_index, item) in staged.iter().enumerate() {
        if let Err(error) = checkpoint(
            ApplyPhase::Publish,
            publish_index,
            manifest.mods_directory(),
        ) {
            return Err(abort_transaction(error, &published));
        }

        let identity = match identity_from_file(&item.file) {
            Ok(value) => value,
            Err(error) => return Err(abort_transaction(error, &published)),
        };

        match inspect_identity(&staging.dir, &item.temp_name) {
            Ok(actual) if actual.dev == identity.dev && actual.ino == identity.ino => {}
            Ok(_) => {
                return Err(abort_transaction(
                    "staging path identity changed before publication".into(),
                    &published,
                ));
            }
            Err(error) => return Err(abort_transaction(error, &published)),
        }

        if let Err(error) = publish_link_expected(
            &staging.dir,
            &dir,
            &item.temp_name,
            &item.destination_name,
            identity,
        ) {
            return Err(abort_transaction(error, &published));
        }

        // Keep the staging hard link until COMMITTED is durable.
        published.push((item.destination_name.clone(), identity));
        published_paths.push(item.destination_path.clone());

        match inspect_identity(&dir, &item.destination_name) {
            Ok(actual) if actual.dev == identity.dev && actual.ino == identity.ino => {}
            Ok(_) => {
                return Err(abort_transaction(
                    "published destination identity changed".into(),
                    &published,
                ));
            }
            Err(error) => return Err(abort_transaction(error, &published)),
        }

        // Destination durability precedes the journal progress marker.
        if let Err(error) = dir.sync_all() {
            return Err(abort_transaction(
                format!("published directory sync failed: {error}"),
                &published,
            ));
        }

        journal.files[publish_index].published = true;

        // A progress-write failure is ambiguous: it may have left journal.tmp.
        // Do not rollback or clean staging; recovery must inspect actual inodes.
        if let Err(error) = placement_journal::persist_at(&dir, &journal) {
            return Err(format!(
                "publication progress persistence failed; \
                 published state and staging evidence preserved: {error}"
            ));
        }
    }

    if let Err(error) = dir.sync_all() {
        return Err(abort_transaction(
            format!("final published directory sync failed: {error}"),
            &published,
        ));
    }

    // COMMITTED is the point of no return. A failed commit write is ambiguous,
    // so preserve all output and evidence for recovery rather than rolling back.
    journal.state = JournalState::Committed;
    if let Err(error) = placement_journal::persist_at(&dir, &journal) {
        return Err(format!(
            "COMMITTED persistence outcome uncertain; \
             published files and staging evidence preserved: {error}"
        ));
    }

    // Never rollback after COMMITTED has been durably persisted.
    let cleanup_errors = cleanup_staging_area(&dir, &staging, &staged);
    if !cleanup_errors.is_empty() {
        return Err(format!(
            "Apply COMMITTED successfully; published files were not rolled back; \
             staging cleanup incomplete: {}",
            cleanup_errors.join("; ")
        ));
    }

    if let Err(error) = placement_journal::remove_at(&dir) {
        return Err(format!(
            "Apply COMMITTED successfully; staging cleanup complete; \
             journal removal failed: {error}"
        ));
    }

    Ok(ApplyReport {
        published_files: published_paths,
    })
}

fn optional_identity(dir: &File, name: &CString) -> Result<Option<Identity>, String> {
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
            return Ok(None);
        }
        return Err(format!("cannot inspect recovery destination: {error}"));
    }

    let stat = unsafe { stat.assume_init() };
    if (stat.st_mode & libc::S_IFMT) != libc::S_IFREG {
        return Err("recovery destination is not a regular file".into());
    }

    Ok(Some(Identity {
        dev: stat.st_dev as u64,
        ino: stat.st_ino as u64,
    }))
}

fn same_identity(left: Identity, right: Identity) -> bool {
    left.dev == right.dev && left.ino == right.ino
}

fn open_recovery_file(
    dir: &File,
    name: &CString,
    expected: Identity,
) -> Result<Option<File>, String> {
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
            return Ok(None);
        }
        return Err(format!("cannot inspect recovery staging file: {error}"));
    }

    let stat = unsafe { stat.assume_init() };
    if (stat.st_mode & libc::S_IFMT) != libc::S_IFREG
        || stat.st_uid != unsafe { libc::geteuid() }
        || stat.st_mode & 0o777 != 0o600
        || (stat.st_nlink != 1 && stat.st_nlink != 2)
        || stat.st_dev as u64 != expected.dev
        || stat.st_ino as u64 != expected.ino
    {
        return Err("recovery staging file has unsafe metadata or changed identity".into());
    }

    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };

    if fd < 0 {
        return Err(format!(
            "cannot open recovery staging file: {}",
            std::io::Error::last_os_error()
        ));
    }

    let file = unsafe { File::from_raw_fd(fd) };
    let metadata = file
        .metadata()
        .map_err(|e| format!("cannot inspect opened recovery staging file: {e}"))?;

    if !metadata.is_file()
        || metadata.uid() != unsafe { libc::geteuid() } as u32
        || metadata.mode() & 0o777 != 0o600
        || (metadata.nlink() != 1 && metadata.nlink() != 2)
        || metadata.dev() != expected.dev
        || metadata.ino() != expected.ino
    {
        return Err("opened recovery staging file failed identity validation".into());
    }

    Ok(Some(file))
}

fn verify_file_content(
    file: &mut File,
    expected_size: u64,
    expected_hash: &str,
) -> Result<(), String> {
    let (size, hash) = hash_file(file)?;
    if size != expected_size || hash != expected_hash {
        return Err("recovery file content does not match journal size/SHA-256".into());
    }
    Ok(())
}

fn verify_committed_destination(dir: &File, record: &JournalFile) -> Result<(), String> {
    let name = CString::new(record.destination_name.as_bytes())
        .map_err(|_| "invalid destination filename in journal".to_owned())?;

    let identity = optional_identity(dir, &name)?.ok_or_else(|| {
        format!(
            "COMMITTED destination is missing: {}",
            record.destination_name
        )
    })?;

    let expected = Identity {
        dev: record.identity.dev,
        ino: record.identity.ino,
    };

    if !same_identity(identity, expected) {
        return Err(format!(
            "COMMITTED destination identity changed: {}",
            record.destination_name
        ));
    }

    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };

    if fd < 0 {
        return Err(format!(
            "cannot open COMMITTED destination {}: {}",
            record.destination_name,
            std::io::Error::last_os_error()
        ));
    }

    let mut file = unsafe { File::from_raw_fd(fd) };
    let metadata = file
        .metadata()
        .map_err(|e| format!("cannot inspect COMMITTED destination: {e}"))?;

    if !metadata.is_file() || metadata.dev() != expected.dev || metadata.ino() != expected.ino {
        return Err(format!(
            "COMMITTED destination changed while opening: {}",
            record.destination_name
        ));
    }

    verify_file_content(&mut file, record.size, &record.sha256)
        .map_err(|e| format!("COMMITTED destination {}: {e}", record.destination_name))
}

/// Find the staging directory by its recorded device/inode identity.
/// The journal intentionally does not provide an authority-bearing path.
fn find_recovery_staging_area(
    parent: &File,
    mods_directory: &Path,
    expected: FileIdentity,
) -> Result<Option<StagingArea>, String> {
    let mut matched: Option<StagingArea> = None;

    for entry in fs::read_dir(mods_directory)
        .map_err(|e| format!("cannot scan destination for staging directories: {e}"))?
    {
        let entry = entry.map_err(|e| format!("cannot read destination entry: {e}"))?;
        let name_os = entry.file_name();
        let name_text = name_os.to_string_lossy();

        if !name_text.starts_with(".jvm-combiner-stage-dir-") {
            continue;
        }

        let name = CString::new(name_os.as_bytes())
            .map_err(|_| "staging directory name contains NUL".to_owned())?;

        let fd = unsafe {
            libc::openat(
                parent.as_raw_fd(),
                name.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };

        if fd < 0 {
            return Err(format!(
                "cannot safely open staging directory {}; preserving evidence: {}",
                name_text,
                std::io::Error::last_os_error()
            ));
        }

        let dir = unsafe { File::from_raw_fd(fd) };
        verify_staging_entry(parent, &name, &dir)?;

        let metadata = dir
            .metadata()
            .map_err(|e| format!("cannot inspect recovery staging directory: {e}"))?;

        if !metadata.is_dir()
            || metadata.uid() != unsafe { libc::geteuid() } as u32
            || metadata.mode() & 0o777 != 0o700
        {
            return Err(format!(
                "staging directory has unsafe owner or permissions: {name_text}"
            ));
        }

        if metadata.dev() == expected.dev && metadata.ino() == expected.ino {
            if matched.is_some() {
                return Err("multiple staging directories match the journal identity".into());
            }
            matched = Some(StagingArea { name, dir });
        }
    }

    Ok(matched)
}

fn recovery_staged_files(
    area: &StagingArea,
    mods_directory: &Path,
    journal: &ApplyJournal,
    allow_missing: bool,
) -> Result<Vec<Option<Staged>>, String> {
    let mut result = Vec::with_capacity(journal.files.len());

    for record in &journal.files {
        let staging_name = CString::new(record.staging_name.as_bytes())
            .map_err(|_| "invalid staging filename in journal".to_owned())?;
        let expected = Identity {
            dev: record.identity.dev,
            ino: record.identity.ino,
        };

        let Some(mut file) = open_recovery_file(&area.dir, &staging_name, expected)? else {
            if allow_missing {
                result.push(None);
                continue;
            }
            return Err(format!(
                "required recovery staging file is missing: {}",
                record.staging_name
            ));
        };

        let metadata = file
            .metadata()
            .map_err(|e| format!("cannot inspect recovery staging file: {e}"))?;
        if metadata.len() != record.size {
            return Err(format!(
                "recovery staging file size mismatch: {}",
                record.staging_name
            ));
        }

        verify_file_content(&mut file, record.size, &record.sha256)
            .map_err(|e| format!("staging file {}: {e}", record.staging_name))?;

        let destination_name = CString::new(record.destination_name.as_bytes())
            .map_err(|_| "invalid destination filename in journal".to_owned())?;

        result.push(Some(Staged {
            temp_name: staging_name,
            destination_name,
            destination_path: mods_directory.join(&record.destination_name),
            file,
        }));
    }

    Ok(result)
}

/// Recover a durable Apply journal. This API is intentionally not CLI-wired.
/// Any ambiguous or conflicting evidence is preserved and returned as an error.
pub fn recover_incomplete_applies(
    mods_directory: &Path,
) -> Result<placement_journal::RecoveryReport, String> {
    let dir = open_absolute(mods_directory, true)?;
    validate_destination_directory(&dir)?;
    let _apply_lock = acquire_apply_lock(&dir)?;

    placement_journal::ensure_no_temp_at(&dir)?;

    let journal_path = mods_directory.join(placement_journal::JOURNAL_FILE);
    let journal_name = CString::new(placement_journal::JOURNAL_FILE).unwrap();

    let journal_exists = {
        let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
        let result = unsafe {
            libc::fstatat(
                dir.as_raw_fd(),
                journal_name.as_ptr(),
                stat.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        };
        if result == 0 {
            true
        } else {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() == Some(libc::ENOENT) {
                false
            } else {
                return Err(format!("cannot inspect Apply journal: {error}"));
            }
        }
    };

    if !journal_exists {
        let mut preserved = Vec::new();
        for entry in fs::read_dir(mods_directory)
            .map_err(|e| format!("cannot scan for orphan staging directories: {e}"))?
        {
            let entry = entry.map_err(|e| format!("cannot read destination entry: {e}"))?;
            if entry
                .file_name()
                .to_string_lossy()
                .starts_with(".jvm-combiner-stage-dir-")
            {
                preserved.push(entry.path());
            }
        }

        return Ok(placement_journal::RecoveryReport {
            recovered_transactions: 0,
            committed_transactions: 0,
            cleaned_transactions: 0,
            preserved_transactions: preserved,
        });
    }

    let mut journal = placement_journal::read_at(&dir)?;
    journal.validate_structure()?;

    let destination_metadata = dir
        .metadata()
        .map_err(|e| format!("cannot inspect recovery destination directory: {e}"))?;

    if destination_metadata.dev() != journal.destination_directory.dev
        || destination_metadata.ino() != journal.destination_directory.ino
    {
        return Err(
            "Apply journal destination directory identity mismatch; preserving evidence".into(),
        );
    }

    let staging_area = find_recovery_staging_area(&dir, mods_directory, journal.staging_directory)?;

    let mut report = placement_journal::RecoveryReport {
        recovered_transactions: 0,
        committed_transactions: 0,
        cleaned_transactions: 0,
        preserved_transactions: Vec::new(),
    };

    match journal.state {
        JournalState::Prepared => {
            let area = staging_area.as_ref().ok_or_else(|| {
                "PREPARED staging directory is missing; preserving journal".to_owned()
            })?;

            let staged = recovery_staged_files(area, mods_directory, &journal, false)?;

            for record in &journal.files {
                let name = CString::new(record.destination_name.as_bytes()).unwrap();
                if optional_identity(&dir, &name)?.is_some() {
                    return Err(format!(
                        "PREPARED transaction has an unexpected destination; preserving evidence: {}",
                        record.destination_name
                    ));
                }
            }

            let staged: Vec<Staged> = staged.into_iter().flatten().collect();
            let cleanup = cleanup_staging_area(&dir, area, &staged);
            if !cleanup.is_empty() {
                return Err(format!(
                    "PREPARED staging cleanup incomplete; journal preserved: {}",
                    cleanup.join("; ")
                ));
            }

            placement_journal::remove_at(&dir)?;
            report.recovered_transactions = 1;
            report.cleaned_transactions = 1;
        }

        JournalState::Publishing => {
            let staged = match staging_area.as_ref() {
                Some(area) => recovery_staged_files(area, mods_directory, &journal, true)?,
                None => (0..journal.files.len()).map(|_| None).collect(),
            };

            for index in 0..journal.files.len() {
                let record = &journal.files[index];
                let expected = Identity {
                    dev: record.identity.dev,
                    ino: record.identity.ino,
                };
                let destination_name = CString::new(record.destination_name.as_bytes())
                    .map_err(|_| "invalid destination filename in journal".to_owned())?;

                match optional_identity(&dir, &destination_name)? {
                    Some(actual) if same_identity(actual, expected) => {
                        // An expected inode is not sufficient by itself:
                        // verify the published file's size and SHA-256 before
                        // accepting it as recovered output.
                        verify_committed_destination(&dir, record)?;

                        if !journal.files[index].published {
                            journal.files[index].published = true;
                            placement_journal::persist_at(&dir, &journal)?;
                        }
                    }
                    Some(_) => {
                        return Err(format!(
                            "PUBLISHING destination identity conflict; preserving evidence: {}",
                            record.destination_name
                        ));
                    }
                    None => {
                        if journal.files[index].published {
                            return Err(format!(
                                "PUBLISHING journal marks a missing destination as published; preserving evidence: {}",
                                record.destination_name
                            ));
                        }

                        let staged_file = staged[index].as_ref().ok_or_else(|| {
                            format!(
                                "destination and staging file are both missing; preserving evidence: {}",
                                record.destination_name
                            )
                        })?;

                        // recovery_staged_files already opened this exact inode
                        // relative to the verified staging directory and checked
                        // its size and SHA-256. Do not reopen it via mods_directory:
                        // staging files live in the private staging subdirectory.

                        let area = staging_area.as_ref().ok_or_else(|| {
                            "staging directory is missing for an unpublished destination; preserving evidence".to_owned()
                        })?;
                        publish_link_expected(
                            &area.dir,
                            &dir,
                            &staged_file.temp_name,
                            &staged_file.destination_name,
                            expected,
                        )?;

                        let published_identity =
                            inspect_identity(&dir, &staged_file.destination_name)?;
                        if !same_identity(published_identity, expected) {
                            return Err(format!(
                                "published recovery inode mismatch: {}",
                                record.destination_name
                            ));
                        }

                        dir.sync_all()
                            .map_err(|e| format!("cannot sync recovered publication: {e}"))?;

                        journal.files[index].published = true;
                        placement_journal::persist_at(&dir, &journal)?;
                    }
                }
            }

            dir.sync_all()
                .map_err(|e| format!("cannot sync recovered destination directory: {e}"))?;

            journal.state = JournalState::Committed;
            placement_journal::persist_at(&dir, &journal)?;

            if let Some(area) = staging_area.as_ref() {
                let staged: Vec<Staged> = staged.into_iter().flatten().collect();
                let cleanup = cleanup_staging_area(&dir, area, &staged);
                if !cleanup.is_empty() {
                    return Err(format!(
                        "recovery committed successfully; staging cleanup incomplete: {}",
                        cleanup.join("; ")
                    ));
                }
            }

            placement_journal::remove_at(&dir)?;
            report.recovered_transactions = 1;
            report.cleaned_transactions = 1;
        }

        JournalState::Committed => {
            report.committed_transactions = 1;

            for record in &journal.files {
                verify_committed_destination(&dir, record)?;
            }

            if let Some(area) = staging_area.as_ref() {
                let staged = recovery_staged_files(area, mods_directory, &journal, true)?;
                let staged: Vec<Staged> = staged.into_iter().flatten().collect();

                let cleanup = cleanup_staging_area(&dir, area, &staged);
                if !cleanup.is_empty() {
                    return Err(format!(
                        "COMMITTED outputs verified; staging cleanup incomplete: {}",
                        cleanup.join("; ")
                    ));
                }
            }

            placement_journal::remove_at(&dir)?;
            report.cleaned_transactions = 1;
        }
    }

    // Keep unrelated orphan staging directories visible to the caller.
    for entry in
        fs::read_dir(mods_directory).map_err(|e| format!("cannot rescan staging evidence: {e}"))?
    {
        let entry = entry.map_err(|e| format!("cannot read destination entry: {e}"))?;
        if entry
            .file_name()
            .to_string_lossy()
            .starts_with(".jvm-combiner-stage-dir-")
        {
            report.preserved_transactions.push(entry.path());
        }
    }

    let _ = journal_path;
    Ok(report)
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

        fn multi_manifest(&self) -> ValidatedPlacementManifest {
            let second_source = self.sandbox.join("source").join("example-two.jar");
            let second_bytes = b"second fixture jar payload";
            fs::write(&second_source, second_bytes).expect("write second source");

            let first_bytes = fs::read(&self.source).expect("read first source");
            let first_hash = Sha256::digest(&first_bytes);
            let first_sha256: String = first_hash.iter().map(|b| format!("{b:02x}")).collect();

            let second_hash = Sha256::digest(second_bytes);
            let second_sha256: String = second_hash.iter().map(|b| format!("{b:02x}")).collect();

            let json = serde_json::json!({
                "schema_version": 2,
                "minecraft_version": "1.21.4",
                "target_loader": "fabric",
                "sandbox_root": self.sandbox,
                "mods_directory": self.mods,
                "entries": [
                    {
                        "mod_id": "example",
                        "version": "1.0.0",
                        "loader": "fabric",
                        "source_jar": self.source,
                        "destination_jar": self.destination(),
                        "size_bytes": first_bytes.len(),
                        "sha256": first_sha256
                    },
                    {
                        "mod_id": "example_two",
                        "version": "1.0.0",
                        "loader": "fabric",
                        "source_jar": second_source,
                        "destination_jar": self.mods.join("example-two.jar"),
                        "size_bytes": second_bytes.len(),
                        "sha256": second_sha256
                    }
                ]
            });

            let context = PlacementManifestContext {
                minecraft_version: "1.21.4".into(),
                target_loader: "fabric".into(),
                sandbox_root: self.sandbox.clone(),
                mods_directory: self.mods.clone(),
            };

            validate_manifest_json(&json.to_string(), &context)
                .expect("validate multi-file fixture manifest")
        }

        fn assert_no_staging_files(&self) {
            for entry in fs::read_dir(&self.mods).expect("read mods directory") {
                let entry = entry.expect("read mods entry");
                let name = entry.file_name();
                let name = name.to_string_lossy();
                assert!(
                    !name.starts_with(".jvm-combiner-stage-"),
                    "staging file remains: {name}"
                );
            }
        }
    }

    fn make_recovery_fixture(state: JournalState) -> (Fixture, StagingArea, ApplyJournal) {
        let fixture = Fixture::new();
        let parent = open_absolute(&fixture.mods, true).expect("open recovery parent");
        let staging = create_staging_area(&parent).expect("create recovery staging area");

        let staging_name = CString::new(".jvm-combiner-stage-recovery-test").expect("staging name");
        let fd = unsafe {
            libc::openat(
                staging.dir.as_raw_fd(),
                staging_name.as_ptr(),
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                0o600,
            )
        };
        assert!(
            fd >= 0,
            "create recovery staging file: {}",
            std::io::Error::last_os_error()
        );

        let mut staged_file = unsafe { File::from_raw_fd(fd) };
        let payload = b"recovery fixture payload";
        staged_file
            .write_all(payload)
            .expect("write staged payload");
        staged_file.sync_all().expect("sync staged payload");

        let staged_metadata = staged_file.metadata().expect("staged metadata");
        let parent_metadata = parent.metadata().expect("parent metadata");
        let staging_metadata = staging.dir.metadata().expect("staging metadata");
        let digest = Sha256::digest(payload);
        let sha256: String = digest.iter().map(|b| format!("{b:02x}")).collect();

        let journal = ApplyJournal {
            version: JOURNAL_VERSION,
            transaction_id: format!(
                "recovery-test-{}-{}",
                std::process::id(),
                TEMP_ID.fetch_add(1, Ordering::Relaxed)
            ),
            state,
            destination_directory: FileIdentity {
                dev: parent_metadata.dev(),
                ino: parent_metadata.ino(),
            },
            staging_directory: FileIdentity {
                dev: staging_metadata.dev(),
                ino: staging_metadata.ino(),
            },
            files: vec![JournalFile {
                destination_name: "example.jar".into(),
                staging_name: staging_name.to_string_lossy().into_owned(),
                identity: FileIdentity {
                    dev: staged_metadata.dev(),
                    ino: staged_metadata.ino(),
                },
                size: payload.len() as u64,
                sha256,
                published: false,
            }],
        };

        staging.dir.sync_all().expect("sync staging directory");
        placement_journal::persist_at(&parent, &journal).expect("persist recovery journal");
        drop(staged_file);

        (fixture, staging, journal)
    }

    fn append_recovery_file(
        staging: &StagingArea,
        journal: &mut ApplyJournal,
        destination_name: &str,
        staging_name: &str,
        payload: &[u8],
    ) {
        let name = CString::new(staging_name).unwrap();
        let fd = unsafe {
            libc::openat(
                staging.dir.as_raw_fd(),
                name.as_ptr(),
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                0o600,
            )
        };
        assert!(fd >= 0, "create second recovery staging file");

        let mut file = unsafe { File::from_raw_fd(fd) };
        file.write_all(payload)
            .expect("write second recovery payload");
        file.sync_all().expect("sync second recovery payload");

        let metadata = file.metadata().expect("second staging metadata");
        let digest = Sha256::digest(payload);
        let sha256: String = digest.iter().map(|b| format!("{b:02x}")).collect();

        journal.files.push(JournalFile {
            destination_name: destination_name.into(),
            staging_name: staging_name.into(),
            identity: FileIdentity {
                dev: metadata.dev(),
                ino: metadata.ino(),
            },
            size: payload.len() as u64,
            sha256,
            published: false,
        });

        drop(file);
        staging.dir.sync_all().expect("sync second staging entry");
    }

    #[test]
    fn recovery_publishing_recovers_multi_file_partial_publication() {
        let (fixture, staging, mut journal) = make_recovery_fixture(JournalState::Publishing);
        let second_payload = b"second recovery fixture payload";
        append_recovery_file(
            &staging,
            &mut journal,
            "example-two.jar",
            ".jvm-combiner-stage-recovery-two",
            second_payload,
        );

        let parent = open_absolute(&fixture.mods, true).expect("open recovery parent");
        placement_journal::persist_at(&parent, &journal).expect("persist two-file journal");

        // Simulate a crash after the first link became durable but before
        // the second file was published.
        let first = &journal.files[0];
        publish_link(
            &staging.dir,
            &parent,
            &CString::new(first.staging_name.as_bytes()).unwrap(),
            &CString::new(first.destination_name.as_bytes()).unwrap(),
        )
        .expect("publish first file before simulated crash");

        let report =
            recover_incomplete_applies(&fixture.mods).expect("recover partial multi-file publish");

        assert_eq!(report.recovered_transactions, 1);
        assert_eq!(
            fs::read(fixture.destination()).unwrap(),
            b"recovery fixture payload"
        );
        assert_eq!(
            fs::read(fixture.mods.join("example-two.jar")).unwrap(),
            second_payload
        );
        assert!(!fixture.mods.join(placement_journal::JOURNAL_FILE).exists());
        fixture.assert_no_staging_files();
    }

    #[test]
    fn recovery_prepared_cleans_staging_without_publishing() {
        let (fixture, _staging, _journal) = make_recovery_fixture(JournalState::Prepared);

        let report =
            recover_incomplete_applies(&fixture.mods).expect("recover PREPARED transaction");

        assert_eq!(report.recovered_transactions, 1);
        assert_eq!(report.cleaned_transactions, 1);
        assert!(!fixture.destination().exists());
        assert!(!fixture.mods.join(placement_journal::JOURNAL_FILE).exists());
        fixture.assert_no_staging_files();
    }

    #[test]
    fn recovery_publishing_publishes_missing_destination_and_is_idempotent() {
        let (fixture, _staging, _journal) = make_recovery_fixture(JournalState::Publishing);

        let report =
            recover_incomplete_applies(&fixture.mods).expect("recover PUBLISHING transaction");

        assert_eq!(report.recovered_transactions, 1);
        assert_eq!(
            fs::read(fixture.destination()).expect("read recovered destination"),
            b"recovery fixture payload"
        );
        assert!(!fixture.mods.join(placement_journal::JOURNAL_FILE).exists());
        fixture.assert_no_staging_files();

        let second =
            recover_incomplete_applies(&fixture.mods).expect("second recovery is idempotent");
        assert_eq!(second.recovered_transactions, 0);
        assert_eq!(second.cleaned_transactions, 0);
        assert_eq!(
            fs::read(fixture.destination()).expect("destination survives second recovery"),
            b"recovery fixture payload"
        );
    }

    #[test]
    fn recovery_publishing_rejects_expected_inode_with_tampered_content() {
        let (fixture, staging, journal) = make_recovery_fixture(JournalState::Publishing);

        let record = &journal.files[0];
        let staging_name = CString::new(record.staging_name.as_bytes()).unwrap();
        let destination_name = CString::new(record.destination_name.as_bytes()).unwrap();
        let parent = open_absolute(&fixture.mods, true).expect("open recovery parent");

        publish_link(&staging.dir, &parent, &staging_name, &destination_name)
            .expect("publish recovery fixture output");

        let destination = fixture.destination();
        let before = fs::metadata(&destination).expect("inspect published inode");

        // The destination and staging entry are hard links to the same inode.
        // Truncating through the destination simulates same-inode content damage.
        fs::write(&destination, b"tampered recovery payload")
            .expect("tamper with published content");

        let after = fs::metadata(&destination).expect("inspect tampered inode");
        assert_eq!(before.dev(), after.dev(), "device identity must remain");
        assert_eq!(before.ino(), after.ino(), "inode identity must remain");

        let error = recover_incomplete_applies(&fixture.mods)
            .expect_err("recovery must reject content that fails the journal hash");
        assert!(
            !error.is_empty(),
            "recovery should explain why the transaction was rejected"
        );

        let disk_journal =
            placement_journal::read_at(&parent).expect("journal evidence must remain readable");
        assert_eq!(disk_journal.state, JournalState::Publishing);
        assert!(!disk_journal.files[0].published);

        let staging_path = fixture.mods.join(staging.name.to_string_lossy().as_ref());
        assert!(staging_path.is_dir(), "staging directory must be preserved");
        assert!(
            staging_path.join(&record.staging_name).exists(),
            "staging hard link must be preserved"
        );
        assert!(
            fixture.mods.join(placement_journal::JOURNAL_FILE).exists(),
            "journal must be preserved"
        );
        assert_eq!(
            fs::read(&destination).expect("read tampered destination"),
            b"tampered recovery payload"
        );
    }

    #[test]
    fn recovery_publishing_recognizes_link_created_before_progress_marker() {
        let (fixture, staging, journal) = make_recovery_fixture(JournalState::Publishing);

        let staging_name = CString::new(journal.files[0].staging_name.as_bytes()).unwrap();
        let destination_name = CString::new(journal.files[0].destination_name.as_bytes()).unwrap();
        let parent = open_absolute(&fixture.mods, true).expect("open recovery parent");

        // Simulate process death after linkat but before journal progress is persisted.
        publish_link(&staging.dir, &parent, &staging_name, &destination_name)
            .expect("simulate completed linkat");

        let disk_journal =
            placement_journal::read_at(&parent).expect("read journal before recovery");
        assert!(!disk_journal.files[0].published);

        let report =
            recover_incomplete_applies(&fixture.mods).expect("recover link-before-progress crash");

        assert_eq!(report.recovered_transactions, 1);
        assert_eq!(
            fs::read(fixture.destination()).expect("read published destination"),
            b"recovery fixture payload"
        );
        assert!(!fixture.mods.join(placement_journal::JOURNAL_FILE).exists());
        fixture.assert_no_staging_files();
    }

    #[test]
    fn recovery_publishing_finishes_when_staging_is_gone_but_output_exists() {
        let (fixture, staging, journal) = make_recovery_fixture(JournalState::Publishing);

        let record = &journal.files[0];
        let parent = open_absolute(&fixture.mods, true).expect("open recovery parent");
        publish_link(
            &staging.dir,
            &parent,
            &CString::new(record.staging_name.as_bytes()).unwrap(),
            &CString::new(record.destination_name.as_bytes()).unwrap(),
        )
        .expect("publish output before staging loss");

        fs::remove_file(
            fixture
                .mods
                .join(staging.name.to_string_lossy().as_ref())
                .join(&record.staging_name),
        )
        .expect("remove staging hard link");
        drop(staging);
        fs::remove_dir(
            fs::read_dir(&fixture.mods)
                .unwrap()
                .find_map(|entry| {
                    let entry = entry.unwrap();
                    entry
                        .file_name()
                        .to_string_lossy()
                        .starts_with(".jvm-combiner-stage-dir-")
                        .then_some(entry.path())
                })
                .expect("locate empty staging directory"),
        )
        .expect("remove empty staging directory");

        let report = recover_incomplete_applies(&fixture.mods)
            .expect("finish recovery from already-published output");

        assert_eq!(report.recovered_transactions, 1);
        assert_eq!(
            fs::read(fixture.destination()).unwrap(),
            b"recovery fixture payload"
        );
        assert!(!fixture.mods.join(placement_journal::JOURNAL_FILE).exists());
    }

    #[test]
    fn recovery_committed_verifies_output_then_cleans_staging() {
        let (fixture, staging, mut journal) = make_recovery_fixture(JournalState::Committed);

        let staging_name = CString::new(journal.files[0].staging_name.as_bytes()).unwrap();
        let destination_name = CString::new(journal.files[0].destination_name.as_bytes()).unwrap();
        let parent = open_absolute(&fixture.mods, true).expect("open recovery parent");

        publish_link(&staging.dir, &parent, &staging_name, &destination_name)
            .expect("publish committed fixture output");

        journal.files[0].published = true;
        placement_journal::persist_at(&parent, &journal).expect("persist COMMITTED progress");

        let report =
            recover_incomplete_applies(&fixture.mods).expect("recover COMMITTED transaction");

        assert_eq!(report.committed_transactions, 1);
        assert_eq!(report.cleaned_transactions, 1);
        assert_eq!(
            fs::read(fixture.destination()).expect("read committed destination"),
            b"recovery fixture payload"
        );
        assert!(!fixture.mods.join(placement_journal::JOURNAL_FILE).exists());
        fixture.assert_no_staging_files();
    }

    #[test]
    fn recovery_publishing_preserves_conflicting_destination_and_evidence() {
        let (fixture, _staging, _journal) = make_recovery_fixture(JournalState::Publishing);
        let replacement = b"unrelated replacement inode";
        fs::write(fixture.destination(), replacement).expect("create conflicting destination");

        let error = recover_incomplete_applies(&fixture.mods)
            .expect_err("destination inode conflict must fail closed");

        assert!(error.contains("identity conflict"), "{error}");
        assert_eq!(fs::read(fixture.destination()).unwrap(), replacement);
        assert!(
            fixture.mods.join(placement_journal::JOURNAL_FILE).is_file(),
            "journal evidence must remain"
        );
        assert!(
            fs::read_dir(&fixture.mods).unwrap().any(|entry| entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".jvm-combiner-stage-dir-")),
            "staging directory evidence must remain"
        );
    }

    #[test]
    fn recovery_rejects_corrupt_journal_without_cleaning_staging() {
        let (fixture, _staging, _journal) = make_recovery_fixture(JournalState::Prepared);
        fs::write(
            fixture.mods.join(placement_journal::JOURNAL_FILE),
            b"{corrupt journal",
        )
        .expect("corrupt journal contents");

        let error = recover_incomplete_applies(&fixture.mods)
            .expect_err("corrupt journal must fail closed");

        assert!(
            error.contains("parse") || error.contains("journal"),
            "{error}"
        );
        assert!(fixture.mods.join(placement_journal::JOURNAL_FILE).is_file());
        assert!(
            fs::read_dir(&fixture.mods).unwrap().any(|entry| entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".jvm-combiner-stage-dir-")),
            "staging evidence must remain"
        );
    }

    #[test]
    fn recovery_rejects_leftover_journal_temp_without_deleting_evidence() {
        let (fixture, _staging, _journal) = make_recovery_fixture(JournalState::Prepared);
        let temp = fixture.mods.join(placement_journal::JOURNAL_TEMP_FILE);
        fs::write(&temp, b"interrupted journal write").expect("create journal.tmp");
        fs::set_permissions(&temp, fs::Permissions::from_mode(0o600)).expect("secure journal.tmp");

        let error = recover_incomplete_applies(&fixture.mods)
            .expect_err("leftover journal.tmp must fail closed");

        assert!(error.contains("temporary file"), "{error}");
        assert!(temp.is_file(), "journal.tmp evidence must remain");
        assert!(
            fixture.mods.join(placement_journal::JOURNAL_FILE).is_file(),
            "journal evidence must remain"
        );
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn apply_lock_excludes_concurrent_apply_and_releases_cleanly() {
        let fixture = Fixture::new();
        let dir = open_absolute(&fixture.mods, true).expect("open mods directory");
        let lock = acquire_apply_lock(&dir).expect("acquire first lock");

        let error = apply_validated_manifest(&fixture.manifest)
            .expect_err("second Apply must be rejected while lock is held");
        assert!(
            error.contains("another Apply operation holds the deployment lock"),
            "{error}"
        );
        assert!(!fixture.destination().exists());
        fixture.assert_no_staging_files();

        drop(lock);

        apply_validated_manifest(&fixture.manifest)
            .expect("Apply should succeed after lock release");
        assert!(fixture.destination().is_file());
    }

    #[test]
    fn apply_rejects_symlink_lock_file() {
        let fixture = Fixture::new();
        let lock_path = fixture.mods.join(".jvm-combiner-apply.lock");
        let target = fixture.root.join("lock-target");
        fs::write(&target, b"not a lock").expect("create symlink target");
        std::os::unix::fs::symlink(&target, &lock_path).expect("create lock symlink");

        let dir = open_absolute(&fixture.mods, true).expect("open mods directory");
        let error = acquire_apply_lock(&dir).expect_err("symlink lock must be rejected");

        assert!(error.contains("cannot open Apply lock"), "{error}");
        assert!(
            fs::symlink_metadata(&lock_path)
                .unwrap()
                .file_type()
                .is_symlink()
        );
    }

    #[test]
    fn apply_rejects_lock_file_with_owner_execute_permission() {
        let fixture = Fixture::new();
        let lock_path = fixture.mods.join(".jvm-combiner-apply.lock");
        fs::write(&lock_path, b"").expect("create lock file");
        fs::set_permissions(&lock_path, fs::Permissions::from_mode(0o700))
            .expect("set unsafe owner permissions");
        let dir = open_absolute(&fixture.mods, true).expect("open mods directory");
        let error = acquire_apply_lock(&dir).expect_err("0700 lock must be rejected");
        assert!(
            error.contains("unsafe type, owner, permissions, or link count"),
            "{error}"
        );
    }

    #[test]
    fn apply_rejects_overly_permissive_lock_file() {
        let fixture = Fixture::new();
        let lock_path = fixture.mods.join(".jvm-combiner-apply.lock");
        fs::write(&lock_path, b"").expect("create lock file");
        fs::set_permissions(&lock_path, fs::Permissions::from_mode(0o644))
            .expect("set unsafe lock permissions");

        let dir = open_absolute(&fixture.mods, true).expect("open mods directory");
        let error = acquire_apply_lock(&dir).expect_err("permissive lock must be rejected");

        assert!(
            error.contains("unsafe type, owner, permissions, or link count"),
            "{error}"
        );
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
    fn staging_cleanup_rejects_renamed_directory_entry() {
        let fixture = Fixture::new();
        let parent = open_absolute(&fixture.mods, true).expect("open mods directory");
        let staging = create_staging_area(&parent).expect("create staging area");
        let renamed_name = CString::new(".jvm-combiner-stage-dir-renamed-test").unwrap();

        let rename_result = unsafe {
            libc::renameat(
                parent.as_raw_fd(),
                staging.name.as_ptr(),
                parent.as_raw_fd(),
                renamed_name.as_ptr(),
            )
        };
        assert_eq!(
            rename_result,
            0,
            "rename staging directory: {}",
            std::io::Error::last_os_error()
        );

        let failures = cleanup_staging_area(&parent, &staging, &[]);
        assert!(
            failures
                .iter()
                .any(|e| e.contains("disappeared before cleanup")),
            "{failures:?}"
        );

        let renamed_staging = StagingArea {
            name: renamed_name,
            dir: staging.dir,
        };
        let cleanup = cleanup_staging_area(&parent, &renamed_staging, &[]);
        assert!(cleanup.is_empty(), "{cleanup:?}");
        fixture.assert_no_staging_files();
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

    #[test]
    fn staging_failure_cleans_current_and_prior_temporary_files() {
        let fixture = Fixture::new();
        let manifest = fixture.multi_manifest();

        let error = apply_validated_manifest_with_hook(&manifest, |phase, index, _| {
            if phase == ApplyPhase::Stage && index == 1 {
                return Err("injected second-stage failure".into());
            }
            Ok(())
        })
        .expect_err("injected staging failure must abort");

        assert!(error.contains("injected second-stage failure"), "{error}");
        assert!(!error.contains("cleanup incomplete"), "{error}");
        assert!(!fixture.destination().exists());
        assert!(!fixture.mods.join("example-two.jar").exists());
        fixture.assert_no_staging_files();
    }

    #[test]
    fn partial_publish_failure_rolls_back_prior_files_and_cleans_staging() {
        let fixture = Fixture::new();
        let manifest = fixture.multi_manifest();

        let error = apply_validated_manifest_with_hook(&manifest, |phase, index, _| {
            if phase == ApplyPhase::Publish && index == 1 {
                return Err("injected second-publish failure".into());
            }
            Ok(())
        })
        .expect_err("injected publish failure must abort");

        assert!(error.contains("injected second-publish failure"), "{error}");
        assert!(!error.contains("rollback incomplete"), "{error}");
        assert!(!error.contains("cleanup incomplete"), "{error}");
        assert!(!fixture.destination().exists());
        assert!(!fixture.mods.join("example-two.jar").exists());
        fixture.assert_no_staging_files();
    }

    #[test]
    fn partial_publish_rollback_preserves_replacement_inode_and_recovery_evidence() {
        let fixture = Fixture::new();
        let manifest = fixture.multi_manifest();
        let replacement = b"replacement created during rollback window";

        let error = apply_validated_manifest_with_hook(&manifest, |phase, index, _| {
            if phase == ApplyPhase::Publish && index == 1 {
                let first_destination = fixture.destination();
                fs::remove_file(&first_destination).expect("remove first published inode");
                fs::write(&first_destination, replacement).expect("create replacement inode");
                return Err("injected failure after destination replacement".into());
            }
            Ok(())
        })
        .expect_err("injected failure must abort");

        assert!(
            error.contains("injected failure after destination replacement"),
            "{error}"
        );
        assert!(error.contains("rollback incomplete"), "{error}");
        assert!(error.contains("identity changed"), "{error}");
        assert_eq!(fs::read(fixture.destination()).unwrap(), replacement);
        assert!(!fixture.mods.join("example-two.jar").exists());

        // An incomplete rollback must preserve the journal and staging
        // directory so recovery can inspect the original published inode.
        assert!(
            fixture
                .mods
                .join(crate::placement_journal::JOURNAL_FILE)
                .is_file(),
            "Apply journal must survive an incomplete rollback"
        );

        let staging_entries = fs::read_dir(&fixture.mods)
            .expect("read mods directory")
            .map(|entry| entry.expect("read directory entry").file_name())
            .filter(|name| name.to_string_lossy().starts_with(".jvm-combiner-stage-"))
            .collect::<Vec<_>>();

        assert!(
            !staging_entries.is_empty(),
            "staging evidence must survive an incomplete rollback"
        );
    }
}
