use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fmt;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};
use zip::ZipArchive;

/// Default maximum number of JAR files scanned in one pass.
pub const MAX_JARS_PER_SCAN: usize = 256;
/// Default maximum number of entries inspected per JAR.
pub const MAX_ENTRIES_PER_JAR: usize = 4096;
/// Default maximum uncompressed size for a single item icon PNG (256 KiB).
pub const MAX_ICON_BYTES: u64 = 256 * 1024;
/// Default maximum total icons extracted in one pass.
pub const MAX_TOTAL_ICONS: usize = 2048;
/// Default timeout for a two-phase craft transaction.
pub const DEFAULT_TX_TIMEOUT: Duration = Duration::from_secs(5);
/// Env var that explicitly enables cross-JVM crafting (fail-closed by default).
pub const CRAFT_BRIDGE_ENV: &str = "CRAFT_BRIDGE_ENABLED";

/// Returns whether the craft bridge gate is explicitly enabled via env var.
/// Always defaults to `false` (fail-closed).
pub fn is_craft_bridge_enabled_from_env() -> bool {
    matches!(
        env::var(CRAFT_BRIDGE_ENV).as_deref(),
        Ok("1") | Ok("true") | Ok("TRUE") | Ok("yes")
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CraftBridgeError {
    GateDisabled,
    InvalidPath(String),
    SymlinkRejected(PathBuf),
    EntryTooLarge { entry: String, size: u64, limit: u64 },
    Io(String),
    Zip(String),
    DuplicateTransaction(String),
    UnknownTransaction(String),
    InvalidTransition { tx_id: String, from: String, to: String },
    MissingField(&'static str),
}

impl fmt::Display for CraftBridgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::GateDisabled => write!(f, "craft_bridge_disabled"),
            Self::InvalidPath(p) => write!(f, "invalid_path:{p}"),
            Self::SymlinkRejected(p) => write!(f, "symlink_rejected:{}", p.display()),
            Self::EntryTooLarge { entry, size, limit } => {
                write!(f, "entry_too_large:{entry}:{size}>{limit}")
            }
            Self::Io(e) => write!(f, "io_error:{e}"),
            Self::Zip(e) => write!(f, "zip_error:{e}"),
            Self::DuplicateTransaction(id) => write!(f, "duplicate_tx:{id}"),
            Self::UnknownTransaction(id) => write!(f, "unknown_tx:{id}"),
            Self::InvalidTransition { tx_id, from, to } => {
                write!(f, "invalid_transition:{tx_id}:{from}->{to}")
            }
            Self::MissingField(field) => write!(f, "missing_field:{field}"),
        }
    }
}

impl std::error::Error for CraftBridgeError {}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExportedItem {
    pub id: String,
    pub display_name: String,
    pub namespace: String,
    pub icon_path: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum RecipeKind {
    Shaped,
    Shapeless,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RecipeIngredient {
    pub item_id: String,
    pub count: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CraftRecipe {
    pub id: String,
    pub result_id: String,
    pub result_count: u32,
    pub kind: RecipeKind,
    pub ingredients: Vec<RecipeIngredient>,
}

#[derive(Debug, Default, Clone)]
pub struct CraftRegistryCache {
    pub items: BTreeMap<String, ExportedItem>,
    pub recipes: BTreeMap<String, CraftRecipe>,
}

impl CraftRegistryCache {
    pub fn upsert_item(&mut self, item: ExportedItem) {
        self.items.insert(item.id.clone(), item);
    }

    pub fn upsert_recipe(&mut self, recipe: CraftRecipe) {
        self.recipes.insert(recipe.id.clone(), recipe);
    }

    pub fn get_item(&self, id: &str) -> Option<&ExportedItem> {
        self.items.get(id)
    }

    pub fn get_recipe(&self, id: &str) -> Option<&CraftRecipe> {
        self.recipes.get(id)
    }

    pub fn attach_icon(&mut self, item_id: &str, icon_path: String) {
        if let Some(item) = self.items.get_mut(item_id) {
            item.icon_path = Some(icon_path);
        }
    }

    pub fn clear(&mut self) {
        self.items.clear();
        self.recipes.clear();
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct IconExtractReport {
    pub extracted: BTreeMap<String, PathBuf>,
    pub rejected_entries: Vec<String>,
    pub jars_scanned: usize,
}

fn validate_safe_namespace_or_name(seg: &str) -> bool {
    !seg.is_empty()
        && seg != "."
        && seg != ".."
        && !seg.contains('/')
        && !seg.contains('\\')
        && seg
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

/// Validates a zip entry name for safe icon extraction.
/// Returns `Some((namespace, item_name))` only for `assets/<ns>/textures/item/<name>.png`
/// with no traversal, absolute paths, or backslashes.
pub fn parse_safe_icon_entry(entry_name: &str) -> Option<(String, String)> {
    if entry_name.starts_with('/') || entry_name.contains('\\') || entry_name.contains('\0') {
        return None;
    }
    let path = Path::new(entry_name);
    for comp in path.components() {
        match comp {
            Component::Normal(_) => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) | Component::CurDir => {
                return None;
            }
        }
    }
    let parts: Vec<&str> = entry_name.split('/').collect();
    if parts.len() != 5 {
        return None;
    }
    if parts[0] != "assets" || parts[2] != "textures" || parts[3] != "item" {
        return None;
    }
    let ns = parts[1];
    let file = parts[4];
    if !file.ends_with(".png") || file.len() <= 4 {
        return None;
    }
    let item_name = &file[..file.len() - 4];
    if !validate_safe_namespace_or_name(ns) || !validate_safe_namespace_or_name(item_name) {
        return None;
    }
    Some((ns.to_string(), item_name.to_string()))
}

fn ensure_not_symlink(path: &Path) -> Result<(), CraftBridgeError> {
    let meta = fs::symlink_metadata(path).map_err(|e| CraftBridgeError::Io(e.to_string()))?;
    if meta.file_type().is_symlink() {
        return Err(CraftBridgeError::SymlinkRejected(path.to_path_buf()));
    }
    Ok(())
}

/// Bounded, safe read-only JAR icon extractor.
/// Scans `mods_dir/*.jar` for `assets/<ns>/textures/item/*.png` and writes them under `cache_dir/<ns>/<item>.png`.
/// Rejects symlinks, path traversal (`..`), absolute paths, and oversized entries.
pub fn extract_item_icons(
    mods_dir: &Path,
    cache_dir: &Path,
) -> Result<IconExtractReport, CraftBridgeError> {
    let mut report = IconExtractReport::default();
    if !mods_dir.exists() {
        return Ok(report);
    }
    ensure_not_symlink(mods_dir)?;

    if cache_dir.exists() {
        ensure_not_symlink(cache_dir)?;
    } else {
        fs::create_dir_all(cache_dir).map_err(|e| CraftBridgeError::Io(e.to_string()))?;
    }

    let mut jar_paths: Vec<PathBuf> = Vec::new();
    for entry in fs::read_dir(mods_dir).map_err(|e| CraftBridgeError::Io(e.to_string()))? {
        let entry = entry.map_err(|e| CraftBridgeError::Io(e.to_string()))?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path).map_err(|e| CraftBridgeError::Io(e.to_string()))?;
        if meta.file_type().is_symlink() {
            report
                .rejected_entries
                .push(format!("symlink:{}", path.display()));
            continue;
        }
        if !meta.file_type().is_file() {
            continue;
        }
        let is_jar = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("jar"))
            .unwrap_or(false);
        if is_jar {
            jar_paths.push(path);
        }
    }
    jar_paths.sort();
    jar_paths.truncate(MAX_JARS_PER_SCAN);

    let mut seen_ids = BTreeSet::new();
    for jar_path in jar_paths {
        report.jars_scanned += 1;
        let file = File::open(&jar_path).map_err(|e| CraftBridgeError::Io(e.to_string()))?;
        let mut archive =
            ZipArchive::new(file).map_err(|e| CraftBridgeError::Zip(e.to_string()))?;
        let count = archive.len().min(MAX_ENTRIES_PER_JAR);

        for idx in 0..count {
            if report.extracted.len() >= MAX_TOTAL_ICONS {
                break;
            }
            let entry = archive
                .by_index(idx)
                .map_err(|e| CraftBridgeError::Zip(e.to_string()))?;
            let raw_name = match entry.name() {
                Ok(name) => name.to_string(),
                Err(e) => {
                    report
                        .rejected_entries
                        .push(format!("invalid_entry_name:{e}"));
                    continue;
                }
            };
            if entry.is_dir() {
                continue;
            }
            // Reject symlinks stored inside zip metadata (Unix mode S_IFLNK = 0o120000).
            if let Some(mode) = entry.unix_mode() {
                if (mode & 0o170000) == 0o120000 {
                    report.rejected_entries.push(format!("zip_symlink:{raw_name}"));
                    continue;
                }
            }
            let Some((ns, item_name)) = parse_safe_icon_entry(&raw_name) else {
                if raw_name.contains("..") || raw_name.starts_with('/') || raw_name.contains('\\') {
                    report.rejected_entries.push(format!("unsafe_path:{raw_name}"));
                }
                continue;
            };
            if entry.size() > MAX_ICON_BYTES {
                report.rejected_entries.push(format!(
                    "oversized:{raw_name}:{}",
                    entry.size()
                ));
                continue;
            }
            let mut buf = Vec::with_capacity(entry.size().min(MAX_ICON_BYTES) as usize);
            let mut limited = entry.take(MAX_ICON_BYTES + 1);
            limited
                .read_to_end(&mut buf)
                .map_err(|e| CraftBridgeError::Io(e.to_string()))?;
            if buf.len() as u64 > MAX_ICON_BYTES {
                report
                    .rejected_entries
                    .push(format!("oversized_stream:{raw_name}"));
                continue;
            }

            let item_id = format!("{ns}:{item_name}");
            if !seen_ids.insert(item_id.clone()) {
                continue;
            }
            let ns_dir = cache_dir.join(&ns);
            fs::create_dir_all(&ns_dir).map_err(|e| CraftBridgeError::Io(e.to_string()))?;
            ensure_not_symlink(&ns_dir)?;
            let out_path = ns_dir.join(format!("{item_name}.png"));
            if out_path.exists() {
                ensure_not_symlink(&out_path)?;
            }
            fs::write(&out_path, &buf).map_err(|e| CraftBridgeError::Io(e.to_string()))?;
            report.extracted.insert(item_id, out_path);
        }
    }

    Ok(report)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CraftTxState {
    IntentReceived,
    ReservingOnFabric,
    GrantingOnNeoForge,
    Committed,
    RolledBack,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CraftTransaction {
    pub tx_id: String,
    pub recipe_id: String,
    pub result_id: String,
    pub result_count: u32,
    pub state: CraftTxState,
    pub reason: Option<String>,
    pub created_at: Instant,
}

/// Outbound commands produced by the two-phase craft state machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CraftCommand {
    CraftReserve {
        tx_id: String,
        recipe_id: String,
    },
    CraftGrant {
        tx_id: String,
        result_id: String,
        result_count: u32,
    },
    CraftRollback {
        tx_id: String,
        reason: String,
    },
    CraftAck {
        tx_id: String,
        accepted: bool,
        reason: String,
    },
}

/// Two-phase craft coordinator:
/// `craft_intent` -> gate check -> Fabric `craft_reserve` -> NeoForge `craft_grant` -> `craft_ack`,
/// with automatic `craft_rollback` on failure or timeout.
#[derive(Debug)]
pub struct CraftBridgeState {
    pub enabled: bool,
    pub timeout: Duration,
    pub registry: CraftRegistryCache,
    pub transactions: BTreeMap<String, CraftTransaction>,
    pub intent_count: u64,
    pub commit_count: u64,
    pub rollback_count: u64,
}

impl Default for CraftBridgeState {
    fn default() -> Self {
        Self::new(false)
    }
}

impl CraftBridgeState {
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            timeout: DEFAULT_TX_TIMEOUT,
            registry: CraftRegistryCache::default(),
            transactions: BTreeMap::new(),
            intent_count: 0,
            commit_count: 0,
            rollback_count: 0,
        }
    }

    pub fn from_env() -> Self {
        Self::new(is_craft_bridge_enabled_from_env())
    }

    /// Handles `craft_intent`. Fail-closed when `self.enabled == false`.
    pub fn handle_intent(
        &mut self,
        tx_id: &str,
        recipe_id: &str,
        result_id: &str,
        result_count: u32,
        now: Instant,
    ) -> Result<CraftCommand, CraftBridgeError> {
        self.intent_count = self.intent_count.saturating_add(1);
        if tx_id.is_empty() {
            return Err(CraftBridgeError::MissingField("tx_id"));
        }
        if recipe_id.is_empty() {
            return Err(CraftBridgeError::MissingField("recipe_id"));
        }
        if !self.enabled {
            return Err(CraftBridgeError::GateDisabled);
        }
        if self.transactions.contains_key(tx_id) {
            return Err(CraftBridgeError::DuplicateTransaction(tx_id.to_string()));
        }

        let tx = CraftTransaction {
            tx_id: tx_id.to_string(),
            recipe_id: recipe_id.to_string(),
            result_id: result_id.to_string(),
            result_count: result_count.max(1),
            state: CraftTxState::ReservingOnFabric,
            reason: None,
            created_at: now,
        };
        self.transactions.insert(tx_id.to_string(), tx);
        Ok(CraftCommand::CraftReserve {
            tx_id: tx_id.to_string(),
            recipe_id: recipe_id.to_string(),
        })
    }

    /// Handles Fabric's `craft_reserve_ack`.
    pub fn handle_reserve_ack(
        &mut self,
        tx_id: &str,
        accepted: bool,
        reason: &str,
    ) -> Result<CraftCommand, CraftBridgeError> {
        let tx = self
            .transactions
            .get_mut(tx_id)
            .ok_or_else(|| CraftBridgeError::UnknownTransaction(tx_id.to_string()))?;
        if tx.state != CraftTxState::ReservingOnFabric {
            return Err(CraftBridgeError::InvalidTransition {
                tx_id: tx_id.to_string(),
                from: format!("{:?}", tx.state),
                to: "GrantingOnNeoForge".to_string(),
            });
        }
        if accepted {
            tx.state = CraftTxState::GrantingOnNeoForge;
            Ok(CraftCommand::CraftGrant {
                tx_id: tx_id.to_string(),
                result_id: tx.result_id.clone(),
                result_count: tx.result_count,
            })
        } else {
            let why = if reason.is_empty() {
                "fabric_reserve_rejected".to_string()
            } else {
                reason.to_string()
            };
            tx.state = CraftTxState::RolledBack;
            tx.reason = Some(why.clone());
            self.rollback_count = self.rollback_count.saturating_add(1);
            Ok(CraftCommand::CraftAck {
                tx_id: tx_id.to_string(),
                accepted: false,
                reason: why,
            })
        }
    }

    /// Handles NeoForge's `craft_grant_ack`.
    /// On failure, transitions to `RolledBack` and returns `(CraftRollback, CraftAck)`.
    pub fn handle_grant_ack(
        &mut self,
        tx_id: &str,
        accepted: bool,
        reason: &str,
    ) -> Result<Vec<CraftCommand>, CraftBridgeError> {
        let tx = self
            .transactions
            .get_mut(tx_id)
            .ok_or_else(|| CraftBridgeError::UnknownTransaction(tx_id.to_string()))?;
        if tx.state != CraftTxState::GrantingOnNeoForge {
            return Err(CraftBridgeError::InvalidTransition {
                tx_id: tx_id.to_string(),
                from: format!("{:?}", tx.state),
                to: "Committed".to_string(),
            });
        }
        if accepted {
            tx.state = CraftTxState::Committed;
            tx.reason = Some("ok".to_string());
            self.commit_count = self.commit_count.saturating_add(1);
            Ok(vec![CraftCommand::CraftAck {
                tx_id: tx_id.to_string(),
                accepted: true,
                reason: "ok".to_string(),
            }])
        } else {
            let why = if reason.is_empty() {
                "neoforge_grant_failed".to_string()
            } else {
                reason.to_string()
            };
            tx.state = CraftTxState::RolledBack;
            tx.reason = Some(why.clone());
            self.rollback_count = self.rollback_count.saturating_add(1);
            Ok(vec![
                CraftCommand::CraftRollback {
                    tx_id: tx_id.to_string(),
                    reason: why.clone(),
                },
                CraftCommand::CraftAck {
                    tx_id: tx_id.to_string(),
                    accepted: false,
                    reason: why,
                },
            ])
        }
    }

    /// Rolls back any in-flight transactions that have exceeded `self.timeout`.
    pub fn drain_expired(&mut self, now: Instant) -> Vec<CraftCommand> {
        let mut out = Vec::new();
        for (tx_id, tx) in self.transactions.iter_mut() {
            if matches!(
                tx.state,
                CraftTxState::ReservingOnFabric | CraftTxState::GrantingOnNeoForge
            ) && now.duration_since(tx.created_at) >= self.timeout
            {
                let needs_fabric_rollback = tx.state == CraftTxState::GrantingOnNeoForge;
                tx.state = CraftTxState::RolledBack;
                tx.reason = Some("craft_tx_timeout".to_string());
                self.rollback_count = self.rollback_count.saturating_add(1);
                if needs_fabric_rollback {
                    out.push(CraftCommand::CraftRollback {
                        tx_id: tx_id.clone(),
                        reason: "craft_tx_timeout".to_string(),
                    });
                }
                out.push(CraftCommand::CraftAck {
                    tx_id: tx_id.clone(),
                    accepted: false,
                    reason: "craft_tx_timeout".to_string(),
                });
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};
    use zip::write::SimpleFileOptions;
    use zip::ZipWriter;

    static NEXT_TMP_ID: AtomicU64 = AtomicU64::new(1);

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(prefix: &str) -> Self {
            let id = NEXT_TMP_ID.fetch_add(1, Ordering::Relaxed);
            let dir = env::temp_dir().join(format!("{prefix}_{}_{}", std::process::id(), id));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn registry_cache_stores_items_and_recipes() {
        let mut cache = CraftRegistryCache::default();
        cache.upsert_item(ExportedItem {
            id: "create:brass_ingot".to_string(),
            display_name: "Brass Ingot".to_string(),
            namespace: "create".to_string(),
            icon_path: None,
        });
        cache.attach_icon("create:brass_ingot", "/tmp/brass_ingot.png".to_string());
        cache.upsert_recipe(CraftRecipe {
            id: "create:brass_ingot".to_string(),
            result_id: "create:brass_ingot".to_string(),
            result_count: 2,
            kind: RecipeKind::Shapeless,
            ingredients: vec![
                RecipeIngredient {
                    item_id: "minecraft:copper_ingot".to_string(),
                    count: 1,
                },
                RecipeIngredient {
                    item_id: "create:zinc_ingot".to_string(),
                    count: 1,
                },
            ],
        });

        let item = cache.get_item("create:brass_ingot").unwrap();
        assert_eq!(item.icon_path.as_deref(), Some("/tmp/brass_ingot.png"));
        let recipe = cache.get_recipe("create:brass_ingot").unwrap();
        assert_eq!(recipe.result_count, 2);
        assert_eq!(recipe.kind, RecipeKind::Shapeless);
    }

    #[test]
    fn icon_extraction_rejects_traversal_absolute_and_oversized() {
        let mods = TempDir::new("craft_bridge_mods");
        let cache = TempDir::new("craft_bridge_cache");
        let jar_path = mods.path().join("sample.jar");

        let file = File::create(&jar_path).unwrap();
        let mut zip = ZipWriter::new(file);
        let opts = SimpleFileOptions::default();

        // Valid icon
        zip.start_file("assets/create/textures/item/cogwheel.png", opts)
            .unwrap();
        zip.write_all(&[137, 80, 78, 71, 13, 10, 26, 10]).unwrap();

        // Path traversal
        zip.start_file("assets/create/textures/item/../../evil.png", opts)
            .unwrap();
        zip.write_all(b"nope").unwrap();

        // Absolute path
        zip.start_file("/assets/create/textures/item/abs.png", opts)
            .unwrap();
        zip.write_all(b"nope").unwrap();

        // Oversized entry
        zip.start_file("assets/create/textures/item/huge.png", opts)
            .unwrap();
        zip.write_all(&vec![0u8; (MAX_ICON_BYTES as usize) + 16])
            .unwrap();

        zip.finish().unwrap();

        let report = extract_item_icons(mods.path(), cache.path()).unwrap();
        assert_eq!(report.jars_scanned, 1);
        assert_eq!(report.extracted.len(), 1);
        assert!(report.extracted.contains_key("create:cogwheel"));
        assert!(report.rejected_entries.len() >= 3);
    }

    #[test]
    fn craft_bridge_gate_is_fail_closed_by_default() {
        let mut state = CraftBridgeState::default();
        assert!(!state.enabled);
        let err = state
            .handle_intent("tx-1", "create:cogwheel", "create:cogwheel", 1, Instant::now())
            .unwrap_err();
        assert_eq!(err, CraftBridgeError::GateDisabled);
        assert!(state.transactions.is_empty());
    }

    #[test]
    fn two_phase_craft_happy_path_commits() {
        let mut state = CraftBridgeState::new(true);
        let now = Instant::now();

        let cmd1 = state
            .handle_intent("tx-ok", "create:cogwheel", "create:cogwheel", 4, now)
            .unwrap();
        assert_eq!(
            cmd1,
            CraftCommand::CraftReserve {
                tx_id: "tx-ok".to_string(),
                recipe_id: "create:cogwheel".to_string(),
            }
        );

        let cmd2 = state.handle_reserve_ack("tx-ok", true, "").unwrap();
        assert_eq!(
            cmd2,
            CraftCommand::CraftGrant {
                tx_id: "tx-ok".to_string(),
                result_id: "create:cogwheel".to_string(),
                result_count: 4,
            }
        );

        let cmds3 = state.handle_grant_ack("tx-ok", true, "ok").unwrap();
        assert_eq!(
            cmds3,
            vec![CraftCommand::CraftAck {
                tx_id: "tx-ok".to_string(),
                accepted: true,
                reason: "ok".to_string(),
            }]
        );
        assert_eq!(state.transactions["tx-ok"].state, CraftTxState::Committed);
        assert_eq!(state.commit_count, 1);
        assert_eq!(state.rollback_count, 0);
    }

    #[test]
    fn two_phase_craft_rolls_back_on_neoforge_failure_and_timeout() {
        let mut state = CraftBridgeState::new(true);
        state.timeout = Duration::from_secs(2);
        let t0 = Instant::now();

        // Failure on NeoForge grant -> emits CraftRollback + CraftAck(false)
        state
            .handle_intent("tx-fail", "create:shaft", "create:shaft", 2, t0)
            .unwrap();
        state.handle_reserve_ack("tx-fail", true, "").unwrap();
        let cmds = state
            .handle_grant_ack("tx-fail", false, "inventory_full")
            .unwrap();
        assert_eq!(
            cmds,
            vec![
                CraftCommand::CraftRollback {
                    tx_id: "tx-fail".to_string(),
                    reason: "inventory_full".to_string(),
                },
                CraftCommand::CraftAck {
                    tx_id: "tx-fail".to_string(),
                    accepted: false,
                    reason: "inventory_full".to_string(),
                },
            ]
        );
        assert_eq!(state.transactions["tx-fail"].state, CraftTxState::RolledBack);

        // Timeout while granting -> emits CraftRollback + CraftAck(false)
        state
            .handle_intent("tx-to", "create:wrench", "create:wrench", 1, t0)
            .unwrap();
        state.handle_reserve_ack("tx-to", true, "").unwrap();
        let expired = state.drain_expired(t0 + Duration::from_secs(3));
        assert_eq!(
            expired,
            vec![
                CraftCommand::CraftRollback {
                    tx_id: "tx-to".to_string(),
                    reason: "craft_tx_timeout".to_string(),
                },
                CraftCommand::CraftAck {
                    tx_id: "tx-to".to_string(),
                    accepted: false,
                    reason: "craft_tx_timeout".to_string(),
                },
            ]
        );
        assert_eq!(state.transactions["tx-to"].state, CraftTxState::RolledBack);
        assert_eq!(state.rollback_count, 2);
    }
}
