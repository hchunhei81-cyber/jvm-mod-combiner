use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub const JOURNAL_VERSION: u32 = 1;
pub const JOURNAL_FILE: &str = "journal.json";
pub const JOURNAL_TEMP_FILE: &str = "journal.tmp";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum JournalState {
    Prepared,
    Publishing,
    Committed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileIdentity {
    pub dev: u64,
    pub ino: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct JournalFile {
    pub destination_name: String,
    pub staging_name: String,
    pub identity: FileIdentity,
    pub size: u64,
    pub sha256: String,
    pub published: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ApplyJournal {
    pub version: u32,
    pub transaction_id: String,
    pub state: JournalState,
    pub destination_directory: FileIdentity,
    pub staging_directory: FileIdentity,
    pub files: Vec<JournalFile>,
}

impl ApplyJournal {
    pub fn validate_structure(&self) -> Result<(), String> {
        if self.version != JOURNAL_VERSION {
            return Err(format!(
                "unsupported Apply journal version: {}",
                self.version
            ));
        }

        if self.transaction_id.is_empty()
            || self.transaction_id.len() > 128
            || !self
                .transaction_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err("invalid Apply journal transaction ID".into());
        }

        if self.files.is_empty() || self.files.len() > 4096 {
            return Err("invalid Apply journal file count".into());
        }

        if self.destination_directory.dev == 0
            || self.destination_directory.ino == 0
            || self.staging_directory.dev == 0
            || self.staging_directory.ino == 0
        {
            return Err("invalid directory identity in Apply journal".into());
        }

        for file in &self.files {
            validate_component(&file.destination_name, "destination")?;
            validate_component(&file.staging_name, "staging")?;

            if !file.staging_name.starts_with(".jvm-combiner-stage-") {
                return Err("invalid staging filename in Apply journal".into());
            }

            if file.sha256.len() != 64 || !file.sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err("invalid SHA-256 in Apply journal".into());
            }

            if file.identity.dev == 0 || file.identity.ino == 0 {
                return Err("invalid file identity in Apply journal".into());
            }
        }

        let mut destinations = std::collections::HashSet::new();
        let mut staging_names = std::collections::HashSet::new();

        for file in &self.files {
            if !destinations.insert(file.destination_name.as_str()) {
                return Err("duplicate destination in Apply journal".into());
            }
            if !staging_names.insert(file.staging_name.as_str()) {
                return Err("duplicate staging filename in Apply journal".into());
            }
        }

        Ok(())
    }

    pub fn encode(&self) -> Result<Vec<u8>, String> {
        self.validate_structure()?;
        serde_json::to_vec(self).map_err(|e| format!("cannot encode Apply journal: {e}"))
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, String> {
        if bytes.is_empty() || bytes.len() > 1024 * 1024 {
            return Err("Apply journal has invalid size".into());
        }

        let journal: Self = serde_json::from_slice(bytes)
            .map_err(|e| format!("cannot parse Apply journal: {e}"))?;

        journal.validate_structure()?;
        Ok(journal)
    }
}

fn validate_component(value: &str, kind: &str) -> Result<(), String> {
    if value.is_empty()
        || value == "."
        || value == ".."
        || value.len() > 255
        || value.contains('/')
        || value.contains('\\')
        || value.as_bytes().contains(&0)
    {
        return Err(format!("invalid {kind} filename in Apply journal"));
    }

    Ok(())
}

#[derive(Debug)]
pub struct RecoveryReport {
    pub recovered_transactions: usize,
    pub committed_transactions: usize,
    pub cleaned_transactions: usize,
    pub preserved_transactions: Vec<PathBuf>,
}

use std::ffi::CString;
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::MetadataExt;

fn inspect_regular_private_file(dir: &File, name: &CString) -> Result<bool, String> {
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
            return Ok(false);
        }
        return Err(format!("cannot inspect Apply journal entry: {error}"));
    }

    let stat = unsafe { stat.assume_init() };
    if (stat.st_mode & libc::S_IFMT) != libc::S_IFREG
        || stat.st_uid != unsafe { libc::geteuid() }
        || stat.st_mode & 0o777 != 0o600
        || stat.st_nlink != 1
    {
        return Err("Apply journal entry has unsafe type, owner, mode, or link count".into());
    }

    Ok(true)
}

/// Refuse to begin a new transaction while any prior journal evidence exists.
/// Existing journal files must be handled by recovery, never overwritten by a
/// newly-started Apply operation.
pub fn ensure_empty_at(dir: &File) -> Result<(), String> {
    let final_name = CString::new(JOURNAL_FILE).unwrap();
    let temp_name = CString::new(JOURNAL_TEMP_FILE).unwrap();

    if inspect_regular_private_file(dir, &final_name)? {
        return Err("an existing Apply journal requires recovery; refusing new Apply".into());
    }

    if inspect_regular_private_file(dir, &temp_name)? {
        return Err("an Apply journal temporary file exists; preserving evidence".into());
    }

    Ok(())
}

/// Remove a completed or safely-aborted journal after validating its object
/// type and metadata. A temporary journal is never removed by this function.
pub fn remove_at(dir: &File) -> Result<(), String> {
    let name = CString::new(JOURNAL_FILE).unwrap();
    let temp_name = CString::new(JOURNAL_TEMP_FILE).unwrap();

    if inspect_regular_private_file(dir, &temp_name)? {
        return Err("Apply journal temporary file exists; preserving all journal evidence".into());
    }

    if !inspect_regular_private_file(dir, &name)? {
        return Ok(());
    }

    let result = unsafe { libc::unlinkat(dir.as_raw_fd(), name.as_ptr(), 0) };
    if result != 0 {
        return Err(format!(
            "cannot remove Apply journal: {}",
            std::io::Error::last_os_error()
        ));
    }

    dir.sync_all()
        .map_err(|e| format!("cannot sync directory after journal removal: {e}"))
}

pub fn persist_at(dir: &File, journal: &ApplyJournal) -> Result<(), String> {
    let bytes = journal.encode()?;
    let final_name = CString::new(JOURNAL_FILE).unwrap();
    let temp_name = CString::new(JOURNAL_TEMP_FILE).unwrap();

    // Never replace an unexpected journal object.
    inspect_regular_private_file(dir, &final_name)?;

    // A leftover temporary file indicates an interrupted or tampered write.
    // Preserve it for explicit recovery instead of deleting it by name.
    if inspect_regular_private_file(dir, &temp_name)? {
        return Err("stale Apply journal temporary file exists; preserving evidence".into());
    }

    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            temp_name.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o600,
        )
    };

    if fd < 0 {
        return Err(format!(
            "cannot create Apply journal temporary file: {}",
            std::io::Error::last_os_error()
        ));
    }

    let mut file = unsafe { File::from_raw_fd(fd) };

    let result = (|| -> Result<(), String> {
        let metadata = file
            .metadata()
            .map_err(|e| format!("cannot inspect journal temporary file: {e}"))?;

        if !metadata.is_file()
            || metadata.uid() != unsafe { libc::geteuid() } as u32
            || metadata.mode() & 0o777 != 0o600
            || metadata.nlink() != 1
        {
            return Err("journal temporary file has unsafe metadata".into());
        }

        file.write_all(&bytes)
            .map_err(|e| format!("cannot write Apply journal: {e}"))?;
        file.sync_all()
            .map_err(|e| format!("cannot sync Apply journal: {e}"))?;

        // Recheck the old journal immediately before replacement.
        inspect_regular_private_file(dir, &final_name)?;

        let result = unsafe {
            libc::renameat(
                dir.as_raw_fd(),
                temp_name.as_ptr(),
                dir.as_raw_fd(),
                final_name.as_ptr(),
            )
        };

        if result != 0 {
            return Err(format!(
                "cannot atomically replace Apply journal: {}",
                std::io::Error::last_os_error()
            ));
        }

        dir.sync_all()
            .map_err(|e| format!("cannot sync journal directory: {e}"))?;

        Ok(())
    })();

    if result.is_err() {
        // Do not unlink the temporary name here: a failed operation may have
        // left evidence needed to diagnose an interrupted transaction.
    }

    result
}

/// Reject an interrupted journal replacement. The temporary file is evidence:
/// recovery must not guess whether its contents represent a durable state.
pub fn ensure_no_temp_at(dir: &File) -> Result<(), String> {
    let temp_name = CString::new(JOURNAL_TEMP_FILE).unwrap();
    if inspect_regular_private_file(dir, &temp_name)? {
        return Err("Apply journal temporary file exists; preserving evidence".into());
    }
    Ok(())
}

pub fn read_at(dir: &File) -> Result<ApplyJournal, String> {
    let name = CString::new(JOURNAL_FILE).unwrap();

    if !inspect_regular_private_file(dir, &name)? {
        return Err("Apply journal does not exist".into());
    }

    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };

    if fd < 0 {
        return Err(format!(
            "cannot open Apply journal: {}",
            std::io::Error::last_os_error()
        ));
    }

    let file = unsafe { File::from_raw_fd(fd) };
    let metadata = file
        .metadata()
        .map_err(|e| format!("cannot inspect opened Apply journal: {e}"))?;

    if !metadata.is_file()
        || metadata.uid() != unsafe { libc::geteuid() } as u32
        || metadata.mode() & 0o777 != 0o600
        || metadata.nlink() != 1
        || metadata.len() == 0
        || metadata.len() > 1024 * 1024
    {
        return Err("opened Apply journal has unsafe metadata or size".into());
    }

    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(1024 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("cannot read Apply journal: {e}"))?;

    ApplyJournal::decode(&bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_ID: AtomicU64 = AtomicU64::new(0);

    fn fixture() -> (PathBuf, File, ApplyJournal) {
        let id = TEST_ID.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("jvm-journal-test-{}-{id}", std::process::id()));
        fs::create_dir(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();

        let dir = File::open(&path).unwrap();
        let meta = dir.metadata().unwrap();

        let journal = ApplyJournal {
            version: JOURNAL_VERSION,
            transaction_id: format!("test-{}-{id}", std::process::id()),
            state: JournalState::Prepared,
            destination_directory: FileIdentity {
                dev: meta.dev(),
                ino: meta.ino(),
            },
            staging_directory: FileIdentity { dev: 1, ino: 2 },
            files: vec![JournalFile {
                destination_name: "example.jar".into(),
                staging_name: ".jvm-combiner-stage-1-1".into(),
                identity: FileIdentity { dev: 3, ino: 4 },
                size: 123,
                sha256: "a".repeat(64),
                published: false,
            }],
        };

        (path, dir, journal)
    }

    #[test]
    fn journal_round_trip_preserves_fields() {
        let (path, dir, journal) = fixture();
        let encoded = journal.encode().unwrap();
        let decoded = ApplyJournal::decode(&encoded).unwrap();

        assert_eq!(decoded.version, journal.version);
        assert_eq!(decoded.transaction_id, journal.transaction_id);
        assert_eq!(decoded.state, journal.state);
        assert_eq!(decoded.files.len(), 1);
        assert_eq!(decoded.files[0].destination_name, "example.jar");
        assert_eq!(decoded.files[0].sha256, "a".repeat(64));

        drop(dir);
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn journal_rejects_path_traversal() {
        let (path, dir, mut journal) = fixture();
        journal.files[0].destination_name = "../outside.jar".to_string();

        assert!(journal.validate_structure().is_err());
        assert!(journal.encode().is_err());

        drop(dir);
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn journal_rejects_zero_directory_identity() {
        let (path, dir, mut journal) = fixture();

        journal.destination_directory.ino = 0;
        assert!(journal.validate_structure().is_err());

        journal.destination_directory.ino = 2;
        journal.staging_directory.dev = 0;
        assert!(journal.validate_structure().is_err());

        drop(dir);
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn journal_persist_refuses_stale_temp_without_overwriting_evidence() {
        let (path, dir, mut journal) = fixture();

        persist_at(&dir, &journal).expect("persist initial journal");

        let temp_path = path.join(JOURNAL_TEMP_FILE);
        fs::write(&temp_path, b"interrupted journal write")
            .expect("create interrupted temporary journal");
        fs::set_permissions(&temp_path, fs::Permissions::from_mode(0o600))
            .expect("secure temporary journal");

        journal.state = JournalState::Committed;
        let error =
            persist_at(&dir, &journal).expect_err("stale temporary journal must block replacement");

        assert!(error.contains("temporary file"), "{error}");
        assert!(temp_path.is_file(), "temporary evidence must remain");

        let disk_journal = read_at(&dir).expect("read original journal");
        assert_eq!(disk_journal.state, JournalState::Prepared);
        assert_eq!(
            fs::read(&temp_path).expect("read preserved temporary evidence"),
            b"interrupted journal write"
        );

        fs::remove_dir_all(path).expect("remove journal test fixture");
    }

    #[test]
    fn journal_persists_and_reads_from_disk() {
        let (path, dir, journal) = fixture();

        persist_at(&dir, &journal).unwrap();
        let decoded = read_at(&dir).unwrap();

        assert_eq!(decoded.transaction_id, journal.transaction_id);
        assert_eq!(decoded.files[0].destination_name, "example.jar");

        drop(dir);
        fs::remove_dir_all(path).unwrap();
    }
}
