use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs::{self, OpenOptions};
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlacementManifestInput {
    schema_version: u32,
    minecraft_version: String,
    target_loader: String,
    sandbox_root: PathBuf,
    mods_directory: PathBuf,
    entries: Vec<PlacementEntryInput>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlacementEntryInput {
    mod_id: String,
    version: String,
    loader: String,
    source_jar: PathBuf,
    destination_jar: PathBuf,
    size_bytes: u64,
    sha256: String,
}

impl PlacementEntryInput {
    pub fn mod_id(&self) -> &str {
        &self.mod_id
    }
    pub fn version(&self) -> &str {
        &self.version
    }
    pub fn loader(&self) -> &str {
        &self.loader
    }
    pub fn source_jar(&self) -> &Path {
        &self.source_jar
    }
    pub fn destination_jar(&self) -> &Path {
        &self.destination_jar
    }
    pub fn size_bytes(&self) -> u64 {
        self.size_bytes
    }
    pub fn sha256(&self) -> &str {
        &self.sha256
    }
}
/// Caller-owned trust anchors. Paths must be absolute paths.
#[derive(Debug, Clone)]
pub struct PlacementManifestContext {
    pub minecraft_version: String,
    pub target_loader: String,
    pub sandbox_root: PathBuf,
    pub mods_directory: PathBuf,
}

/// Constructed only after every manifest entry has passed validation.
#[derive(Debug, Clone)]
pub struct ValidatedPlacementManifest {
    manifest: PlacementManifestInput,
}

impl ValidatedPlacementManifest {
    pub fn minecraft_version(&self) -> &str {
        &self.manifest.minecraft_version
    }

    pub fn target_loader(&self) -> &str {
        &self.manifest.target_loader
    }

    pub fn sandbox_root(&self) -> &Path {
        &self.manifest.sandbox_root
    }

    pub fn mods_directory(&self) -> &Path {
        &self.manifest.mods_directory
    }

    pub fn entries(&self) -> &[PlacementEntryInput] {
        &self.manifest.entries
    }
}

/// Parse and validate the entire manifest. Any error rejects the whole input.
pub fn validate_manifest_json(
    json: &str,
    context: &PlacementManifestContext,
) -> Result<ValidatedPlacementManifest, String> {
    // Deserialize directly into structs. Serde rejects duplicate struct fields;
    // deny_unknown_fields rejects schema extensions until explicitly reviewed.
    let manifest: PlacementManifestInput =
        serde_json::from_str(json).map_err(|e| format!("invalid placement manifest JSON: {e}"))?;

    if manifest.schema_version != 2 {
        return Err(format!(
            "unsupported placement manifest schema: {}",
            manifest.schema_version
        ));
    }

    if context.minecraft_version.trim().is_empty()
        || manifest.minecraft_version != context.minecraft_version
    {
        return Err("Minecraft version does not match trusted context".into());
    }

    if !valid_loader(&context.target_loader) || manifest.target_loader != context.target_loader {
        return Err("target Loader does not match trusted context".into());
    }

    let expected_root = checked_existing_path(&context.sandbox_root, true)?;
    let expected_mods = checked_existing_path(&context.mods_directory, true)?;

    if !expected_mods.starts_with(&expected_root) || expected_mods == expected_root {
        return Err("trusted mods directory is outside the sandbox root".into());
    }

    let manifest_root = checked_existing_path(&manifest.sandbox_root, true)?;
    let manifest_mods = checked_existing_path(&manifest.mods_directory, true)?;

    if manifest_root != expected_root || manifest_mods != expected_mods {
        return Err("manifest paths do not match trusted context".into());
    }

    if manifest.entries.is_empty() {
        return Err("placement manifest contains no entries".into());
    }

    let mut mod_ids = BTreeSet::new();
    let mut source_paths = BTreeSet::new();
    let mut destination_paths = BTreeSet::new();
    let mut destination_names = BTreeSet::new();
    let mut previous_sort_key: Option<(String, PathBuf)> = None;

    for entry in &manifest.entries {
        if entry.mod_id.trim().is_empty() || entry.version.trim().is_empty() {
            return Err("manifest contains an empty mod ID or version".into());
        }

        if !mod_ids.insert(entry.mod_id.clone()) {
            return Err(format!("duplicate mod ID: {}", entry.mod_id));
        }

        if entry.loader != context.target_loader {
            return Err(format!("Loader mismatch for mod {}", entry.mod_id));
        }

        if entry.size_bytes == 0 {
            return Err(format!("empty source JAR is not allowed: {}", entry.mod_id));
        }

        if !valid_sha256(&entry.sha256) {
            return Err(format!("invalid SHA-256 encoding for mod {}", entry.mod_id));
        }

        let source = checked_existing_path(&entry.source_jar, false)?;
        if !source.starts_with(&expected_root) {
            return Err(format!("source JAR escapes sandbox root: {}", entry.mod_id));
        }

        let source_metadata = fs::symlink_metadata(&source)
            .map_err(|e| format!("cannot inspect source JAR for {}: {e}", entry.mod_id))?;
        if source_metadata.file_type().is_symlink() || !source_metadata.is_file() {
            return Err(format!("source is not a regular file: {}", entry.mod_id));
        }

        if !source_paths.insert(source.clone()) {
            return Err(format!("duplicate source JAR: {}", entry.mod_id));
        }

        let source_name = source
            .file_name()
            .ok_or_else(|| format!("source JAR has no filename: {}", entry.mod_id))?;

        let destination = &entry.destination_jar;
        if !destination.is_absolute()
            || destination.parent() != Some(expected_mods.as_path())
            || destination.file_name() != Some(source_name)
        {
            return Err(format!("unsafe destination path for mod {}", entry.mod_id));
        }

        let destination_name = source_name.to_string_lossy().to_lowercase();
        if !destination_names.insert(destination_name) {
            return Err(format!("destination filename collision: {}", entry.mod_id));
        }

        if !destination_paths.insert(destination.clone()) {
            return Err(format!("duplicate destination path: {}", entry.mod_id));
        }

        match fs::symlink_metadata(destination) {
            Ok(_) => {
                return Err(format!(
                    "destination already exists for mod {}",
                    entry.mod_id
                ));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(format!(
                    "cannot inspect destination for {}: {e}",
                    entry.mod_id
                ));
            }
        }

        let sort_key = (entry.mod_id.clone(), source.clone());
        if previous_sort_key
            .as_ref()
            .is_some_and(|previous| previous >= &sort_key)
        {
            return Err("manifest entries are not in strict deterministic order".into());
        }
        previous_sort_key = Some(sort_key);

        // Hash through a no-follow descriptor and compare the opened file's
        // identity against metadata obtained before opening.
        let (actual_size, actual_hash) = hash_source(&source, &source_metadata, &entry.mod_id)?;

        if actual_size != entry.size_bytes {
            return Err(format!("source size mismatch for mod {}", entry.mod_id));
        }
        if actual_hash != entry.sha256 {
            return Err(format!("source SHA-256 mismatch for mod {}", entry.mod_id));
        }
    }

    Ok(ValidatedPlacementManifest { manifest })
}

fn valid_loader(loader: &str) -> bool {
    matches!(loader, "fabric" | "forge" | "neoforge")
}

fn valid_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Reject symlinks in every existing path component before canonicalization.
fn checked_existing_path(path: &Path, require_directory: bool) -> Result<PathBuf, String> {
    if !path.is_absolute() {
        return Err(format!("path must be absolute: {}", path.display()));
    }

    let mut current = PathBuf::from("/");
    for component in path.components() {
        match component {
            Component::RootDir => {}
            Component::Normal(part) => {
                current.push(part);
                let metadata = fs::symlink_metadata(&current)
                    .map_err(|e| format!("cannot inspect path {}: {e}", current.display()))?;

                if metadata.file_type().is_symlink() {
                    return Err(format!(
                        "symlink path component rejected: {}",
                        current.display()
                    ));
                }
                if current != path && !metadata.is_dir() {
                    return Err(format!(
                        "non-directory path component: {}",
                        current.display()
                    ));
                }
            }
            _ => return Err(format!("unsafe path component: {}", path.display())),
        }
    }

    let metadata = fs::symlink_metadata(path)
        .map_err(|e| format!("cannot inspect path {}: {e}", path.display()))?;

    if metadata.file_type().is_symlink() {
        return Err(format!("symlink path rejected: {}", path.display()));
    }
    if require_directory && !metadata.is_dir() {
        return Err(format!("expected directory: {}", path.display()));
    }
    if !require_directory && !metadata.is_file() {
        return Err(format!("expected regular file: {}", path.display()));
    }

    let canonical = fs::canonicalize(path)
        .map_err(|e| format!("cannot canonicalize {}: {e}", path.display()))?;

    // The producer emits canonical paths. Reject aliases rather than silently
    // normalizing attacker-controlled manifest paths.
    if canonical != path {
        return Err(format!("path is not canonical: {}", path.display()));
    }

    Ok(canonical)
}

fn hash_source(
    path: &Path,
    expected: &fs::Metadata,
    mod_id: &str,
) -> Result<(u64, String), String> {
    let mut options = OpenOptions::new();
    options
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);

    let mut file = options
        .open(path)
        .map_err(|e| format!("cannot safely open source for {mod_id}: {e}"))?;

    let before = file
        .metadata()
        .map_err(|e| format!("cannot inspect opened source for {mod_id}: {e}"))?;

    if !before.is_file() || before.dev() != expected.dev() || before.ino() != expected.ino() {
        return Err(format!("source identity changed before hashing: {mod_id}"));
    }

    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    let mut total = 0u64;

    loop {
        let count = file
            .read(&mut buffer)
            .map_err(|e| format!("cannot read source for {mod_id}: {e}"))?;
        if count == 0 {
            break;
        }
        total = total
            .checked_add(count as u64)
            .ok_or_else(|| format!("source size overflow: {mod_id}"))?;
        hasher.update(&buffer[..count]);
    }

    let after = file
        .metadata()
        .map_err(|e| format!("cannot re-inspect source for {mod_id}: {e}"))?;

    let unchanged = after.is_file()
        && before.dev() == after.dev()
        && before.ino() == after.ino()
        && before.len() == after.len()
        && before.mtime() == after.mtime()
        && before.mtime_nsec() == after.mtime_nsec()
        && before.ctime() == after.ctime()
        && before.ctime_nsec() == after.ctime_nsec()
        && total == before.len();

    if !unchanged {
        return Err(format!("source changed while hashing: {mod_id}"));
    }

    let digest = hasher.finalize();
    let hash = digest.iter().map(|b| format!("{b:02x}")).collect();
    Ok((total, hash))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_unknown_schema_fields() {
        let json = r#"{
            "schema_version":2,
            "minecraft_version":"1.21.4",
            "target_loader":"fabric",
            "sandbox_root":"/tmp/sandbox",
            "mods_directory":"/tmp/sandbox/mods",
            "entries":[],
            "unexpected":true
        }"#;

        let result: Result<PlacementManifestInput, _> = serde_json::from_str(json);
        assert!(result.is_err());
    }

    #[test]
    fn rejects_duplicate_json_fields() {
        let json = r#"{
            "schema_version":2,
            "schema_version":2,
            "minecraft_version":"1.21.4",
            "target_loader":"fabric",
            "sandbox_root":"/tmp/sandbox",
            "mods_directory":"/tmp/sandbox/mods",
            "entries":[]
        }"#;

        let result: Result<PlacementManifestInput, _> = serde_json::from_str(json);
        assert!(result.is_err());
    }

    #[test]
    fn rejects_invalid_hash_encodings() {
        assert!(!valid_sha256(""));
        assert!(!valid_sha256(&"A".repeat(64)));
        assert!(!valid_sha256(&"g".repeat(64)));
        assert!(valid_sha256(&"a".repeat(64)));
    }

    #[test]
    fn rejects_unknown_loader() {
        assert!(!valid_loader("unknown"));
        assert!(!valid_loader("Fabric"));
        assert!(valid_loader("fabric"));
        assert!(valid_loader("forge"));
        assert!(valid_loader("neoforge"));
    }

    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_ID: AtomicU64 = AtomicU64::new(0);

    fn fixture() -> (
        PathBuf,
        PlacementManifestContext,
        serde_json::Value,
        PathBuf,
    ) {
        let id = TEST_ID.fetch_add(1, Ordering::Relaxed);
        let root =
            std::env::temp_dir().join(format!("placement-consumer-{}-{id}", std::process::id()));
        let sandbox = root.join("sandbox");
        let input = sandbox.join("input");
        let output = sandbox.join("output");

        fs::create_dir_all(&input).unwrap();
        fs::create_dir_all(&output).unwrap();

        let source = input.join("mod-a.jar");
        fs::write(&source, b"placement consumer test jar bytes").unwrap();

        let canonical_root = fs::canonicalize(&sandbox).unwrap();
        let canonical_output = fs::canonicalize(&output).unwrap();
        let canonical_source = fs::canonicalize(&source).unwrap();

        let metadata = fs::symlink_metadata(&canonical_source).unwrap();
        let (size, hash) = hash_source(&canonical_source, &metadata, "mod_a").unwrap();

        let context = PlacementManifestContext {
            minecraft_version: "1.21.4".into(),
            target_loader: "fabric".into(),
            sandbox_root: canonical_root.clone(),
            mods_directory: canonical_output.clone(),
        };

        let json = serde_json::json!({
            "schema_version": 2,
            "minecraft_version": "1.21.4",
            "target_loader": "fabric",
            "sandbox_root": canonical_root,
            "mods_directory": canonical_output,
            "entries": [{
                "mod_id": "mod_a",
                "version": "1.0.0",
                "loader": "fabric",
                "source_jar": canonical_source,
                "destination_jar": canonical_output.join("mod-a.jar"),
                "size_bytes": size,
                "sha256": hash
            }]
        });

        (root, context, json, source)
    }

    #[test]
    fn accepts_real_manifest_and_revalidates_source_hash() {
        let (root, context, json, _) = fixture();
        let validated = validate_manifest_json(&json.to_string(), &context).unwrap();

        assert_eq!(validated.entries().len(), 1);
        assert_eq!(validated.entries()[0].mod_id, "mod_a");
        assert_eq!(validated.target_loader(), "fabric");

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rejects_source_replacement_or_content_change() {
        let (root, context, json, source) = fixture();

        // Replace the bytes after manifest creation. The consumer must detect
        // that the current source no longer matches the recorded digest.
        fs::write(&source, b"replacement bytes with different content").unwrap();

        let result = validate_manifest_json(&json.to_string(), &context);
        assert!(result.unwrap_err().contains("mismatch"));

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rejects_symlink_source() {
        use std::os::unix::fs::symlink;

        let (root, context, mut json, source) = fixture();
        let alias = source.parent().unwrap().join("alias.jar");
        symlink(&source, &alias).unwrap();

        let output = context.mods_directory.join("alias.jar");
        json["entries"][0]["source_jar"] =
            serde_json::Value::String(alias.to_string_lossy().into_owned());
        json["entries"][0]["destination_jar"] =
            serde_json::Value::String(output.to_string_lossy().into_owned());

        assert!(validate_manifest_json(&json.to_string(), &context).is_err());

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rejects_destination_path_traversal() {
        let (root, context, mut json, _) = fixture();
        let escaped = context.mods_directory.join("../outside/mod-a.jar");
        json["entries"][0]["destination_jar"] =
            serde_json::Value::String(escaped.to_string_lossy().into_owned());

        assert!(validate_manifest_json(&json.to_string(), &context).is_err());

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rejects_existing_destination() {
        let (root, context, json, _) = fixture();
        let destination = context.mods_directory.join("mod-a.jar");
        fs::write(&destination, b"pre-existing destination").unwrap();

        let result = validate_manifest_json(&json.to_string(), &context);
        assert!(result.unwrap_err().contains("already exists"));

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rejects_entire_manifest_when_any_entry_fails() {
        let (root, context, mut json, source) = fixture();

        let second_source = source.parent().unwrap().join("mod-z.jar");
        fs::write(&second_source, b"second source bytes").unwrap();
        let canonical_second = fs::canonicalize(&second_source).unwrap();
        let metadata = fs::symlink_metadata(&canonical_second).unwrap();
        let (size, hash) = hash_source(&canonical_second, &metadata, "mod_z").unwrap();

        let mut second = json["entries"][0].clone();
        second["mod_id"] = serde_json::Value::String("mod_z".into());
        second["source_jar"] =
            serde_json::Value::String(canonical_second.to_string_lossy().into_owned());
        second["destination_jar"] = serde_json::Value::String(
            context
                .mods_directory
                .join("mod-z.jar")
                .to_string_lossy()
                .into_owned(),
        );
        second["size_bytes"] = serde_json::json!(size);
        second["sha256"] = serde_json::Value::String(hash);

        // The first entry is valid; deliberately corrupt the second entry.
        second["sha256"] = serde_json::Value::String("0".repeat(64));
        json["entries"].as_array_mut().unwrap().push(second);

        assert!(validate_manifest_json(&json.to_string(), &context).is_err());

        fs::remove_dir_all(root).unwrap();
    }
}
