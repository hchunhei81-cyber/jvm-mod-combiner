//! Structured and line-level configuration diffing across documents,
//! directories, and backup snapshots.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write,
    path::Path,
};

use serde::Serialize;
use thiserror::Error;

use super::backup::{BackupError, ConfigBackupManager};
use super::discovery::{
    discover_configs, ConfigDocument, ConfigFormat, ConfigValue, DiscoveryError,
};
use super::store::{normalize_rel_key, sha256_file};

#[derive(Debug, Error)]
pub enum DiffError {
    #[error("discovery error: {0}")]
    Discovery(#[from] DiscoveryError),
    #[error("backup error: {0}")]
    Backup(#[from] BackupError),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum DiffKind {
    Added,
    Removed,
    Modified,
    TypeChanged,
}

#[derive(Debug, Clone, Serialize)]
pub struct DiffEntry {
    pub key_path: String,
    pub kind: DiffKind,
    pub left: Option<ConfigValue>,
    pub right: Option<ConfigValue>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct DiffSummary {
    pub added: usize,
    pub removed: usize,
    pub modified: usize,
    pub type_changed: usize,
    pub unchanged: usize,
}

impl DiffSummary {
    pub fn has_changes(&self) -> bool {
        self.added > 0 || self.removed > 0 || self.modified > 0 || self.type_changed > 0
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct LineChange {
    pub line_number: usize,
    pub kind: DiffKind,
    pub left: Option<String>,
    pub right: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DocumentDiff {
    pub left_format: ConfigFormat,
    pub right_format: ConfigFormat,
    pub entries: Vec<DiffEntry>,
    pub line_changes: Vec<LineChange>,
    pub summary: DiffSummary,
}

impl DocumentDiff {
    pub fn has_changes(&self) -> bool {
        self.summary.has_changes() || !self.line_changes.is_empty()
    }

    pub fn to_text(&self) -> String {
        if !self.has_changes() {
            return "no differences".to_owned();
        }
        let mut out = String::new();
        for e in &self.entries {
            match e.kind {
                DiffKind::Added => {
                    let _ = writeln!(out, "+ {}: {}", e.key_path, e.right.as_ref().unwrap());
                }
                DiffKind::Removed => {
                    let _ = writeln!(out, "- {}: {}", e.key_path, e.left.as_ref().unwrap());
                }
                DiffKind::Modified | DiffKind::TypeChanged => {
                    let _ = writeln!(
                        out,
                        "~ {}: {} -> {}",
                        e.key_path,
                        e.left.as_ref().unwrap(),
                        e.right.as_ref().unwrap()
                    );
                }
            }
        }
        for l in &self.line_changes {
            match l.kind {
                DiffKind::Added => {
                    let _ = writeln!(
                        out,
                        "+ L{}: {}",
                        l.line_number,
                        l.right.as_deref().unwrap_or("")
                    );
                }
                DiffKind::Removed => {
                    let _ = writeln!(
                        out,
                        "- L{}: {}",
                        l.line_number,
                        l.left.as_deref().unwrap_or("")
                    );
                }
                DiffKind::Modified | DiffKind::TypeChanged => {
                    let _ = writeln!(
                        out,
                        "~ L{}: {} -> {}",
                        l.line_number,
                        l.left.as_deref().unwrap_or(""),
                        l.right.as_deref().unwrap_or("")
                    );
                }
            }
        }
        out
    }
}

/// Computes a structural key-path diff between two `ConfigDocument`s,
/// falling back to line diff when both documents are unstructured.
pub fn diff_documents(left: &ConfigDocument, right: &ConfigDocument) -> DocumentDiff {
    let mut entries = Vec::new();
    let mut summary = DiffSummary::default();

    if matches!(left.format, ConfigFormat::Other(_))
        && matches!(right.format, ConfigFormat::Other(_))
    {
        let line_changes = diff_text_lines(&left.raw_text, &right.raw_text);
        return DocumentDiff {
            left_format: left.format.clone(),
            right_format: right.format.clone(),
            entries,
            line_changes,
            summary,
        };
    }

    diff_tables(
        "",
        &left.entries,
        &right.entries,
        &mut entries,
        &mut summary,
    );

    DocumentDiff {
        left_format: left.format.clone(),
        right_format: right.format.clone(),
        entries,
        line_changes: Vec::new(),
        summary,
    }
}

fn diff_tables(
    prefix: &str,
    left: &BTreeMap<String, ConfigValue>,
    right: &BTreeMap<String, ConfigValue>,
    out: &mut Vec<DiffEntry>,
    summary: &mut DiffSummary,
) {
    let all_keys: BTreeSet<&str> = left
        .keys()
        .chain(right.keys())
        .map(String::as_str)
        .collect();

    for key in all_keys {
        let full_key = if prefix.is_empty() {
            key.to_owned()
        } else {
            format!("{prefix}.{key}")
        };

        match (left.get(key), right.get(key)) {
            (None, Some(r)) => {
                summary.added += 1;
                out.push(DiffEntry {
                    key_path: full_key,
                    kind: DiffKind::Added,
                    left: None,
                    right: Some(r.clone()),
                });
            }
            (Some(l), None) => {
                summary.removed += 1;
                out.push(DiffEntry {
                    key_path: full_key,
                    kind: DiffKind::Removed,
                    left: Some(l.clone()),
                    right: None,
                });
            }
            (Some(ConfigValue::Table(lt)), Some(ConfigValue::Table(rt))) => {
                diff_tables(&full_key, lt, rt, out, summary);
            }
            (Some(l), Some(r)) => {
                if values_equal(l, r) {
                    summary.unchanged += 1;
                } else if l.type_name() != r.type_name() {
                    summary.type_changed += 1;
                    out.push(DiffEntry {
                        key_path: full_key,
                        kind: DiffKind::TypeChanged,
                        left: Some(l.clone()),
                        right: Some(r.clone()),
                    });
                } else {
                    summary.modified += 1;
                    out.push(DiffEntry {
                        key_path: full_key,
                        kind: DiffKind::Modified,
                        left: Some(l.clone()),
                        right: Some(r.clone()),
                    });
                }
            }
            (None, None) => {}
        }
    }
}

fn values_equal(left: &ConfigValue, right: &ConfigValue) -> bool {
    match (left, right) {
        (ConfigValue::Float(a), ConfigValue::Float(b)) => (a - b).abs() <= f64::EPSILON,
        _ => left == right,
    }
}

pub fn diff_text_lines(left: &str, right: &str) -> Vec<LineChange> {
    let left_lines: Vec<&str> = left.lines().collect();
    let right_lines: Vec<&str> = right.lines().collect();
    let max_len = left_lines.len().max(right_lines.len());
    let mut changes = Vec::new();

    for i in 0..max_len {
        match (left_lines.get(i), right_lines.get(i)) {
            (None, Some(r)) => changes.push(LineChange {
                line_number: i + 1,
                kind: DiffKind::Added,
                left: None,
                right: Some((*r).to_owned()),
            }),
            (Some(l), None) => changes.push(LineChange {
                line_number: i + 1,
                kind: DiffKind::Removed,
                left: Some((*l).to_owned()),
                right: None,
            }),
            (Some(l), Some(r)) if l != r => changes.push(LineChange {
                line_number: i + 1,
                kind: DiffKind::Modified,
                left: Some((*l).to_owned()),
                right: Some((*r).to_owned()),
            }),
            _ => {}
        }
    }
    changes
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum FileDiffStatus {
    Added,
    Removed,
    Modified,
    Unchanged,
    ParseFailed,
}

#[derive(Debug, Clone, Serialize)]
pub struct FileDiff {
    pub relative_path: String,
    pub status: FileDiffStatus,
    pub document_diff: Option<DocumentDiff>,
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DirectoryDiff {
    pub left_label: String,
    pub right_label: String,
    pub files: Vec<FileDiff>,
}

impl DirectoryDiff {
    pub fn changed_files(&self) -> Vec<&FileDiff> {
        self.files
            .iter()
            .filter(|f| f.status != FileDiffStatus::Unchanged)
            .collect()
    }

    pub fn to_json(&self) -> serde_json::Result<String> {
        serde_json::to_string_pretty(self)
    }

    pub fn to_text(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "Diff {} -> {}:", self.left_label, self.right_label);
        for f in &self.files {
            if f.status == FileDiffStatus::Unchanged {
                continue;
            }
            let _ = writeln!(out, "  [{:?}] {}", f.status, f.relative_path);
            if let Some(note) = &f.note {
                let _ = writeln!(out, "    note: {note}");
            }
            if let Some(doc_diff) = &f.document_diff {
                for line in doc_diff.to_text().lines() {
                    let _ = writeln!(out, "    {line}");
                }
            }
        }
        out
    }
}

pub fn diff_directories(
    left_dir: &Path,
    right_dir: &Path,
    left_label: &str,
    right_label: &str,
) -> Result<DirectoryDiff, DiffError> {
    let left_disc = discover_configs(left_dir)?;
    let right_disc = discover_configs(right_dir)?;

    let left_map: BTreeMap<String, _> = left_disc
        .configs
        .into_iter()
        .map(|c| (normalize_rel_key(&c.relative_path), c))
        .collect();
    let right_map: BTreeMap<String, _> = right_disc
        .configs
        .into_iter()
        .map(|c| (normalize_rel_key(&c.relative_path), c))
        .collect();

    let all_paths: BTreeSet<&str> = left_map
        .keys()
        .chain(right_map.keys())
        .map(String::as_str)
        .collect();

    let mut files = Vec::new();
    for path in all_paths {
        match (left_map.get(path), right_map.get(path)) {
            (None, Some(_)) => files.push(FileDiff {
                relative_path: path.to_owned(),
                status: FileDiffStatus::Added,
                document_diff: None,
                note: None,
            }),
            (Some(_), None) => files.push(FileDiff {
                relative_path: path.to_owned(),
                status: FileDiffStatus::Removed,
                document_diff: None,
                note: None,
            }),
            (Some(l), Some(r)) => {
                let l_hash = sha256_file(&l.absolute_path)?;
                let r_hash = sha256_file(&r.absolute_path)?;
                if l_hash == r_hash {
                    files.push(FileDiff {
                        relative_path: path.to_owned(),
                        status: FileDiffStatus::Unchanged,
                        document_diff: None,
                        note: None,
                    });
                    continue;
                }
                match (
                    ConfigDocument::from_file(&l.absolute_path),
                    ConfigDocument::from_file(&r.absolute_path),
                ) {
                    (Ok(ldoc), Ok(rdoc)) => {
                        let doc_diff = diff_documents(&ldoc, &rdoc);
                        let status = if doc_diff.has_changes() {
                            FileDiffStatus::Modified
                        } else {
                            FileDiffStatus::Unchanged
                        };
                        files.push(FileDiff {
                            relative_path: path.to_owned(),
                            status,
                            document_diff: Some(doc_diff),
                            note: None,
                        });
                    }
                    (l_res, r_res) => {
                        let msg = [l_res.err(), r_res.err()]
                            .into_iter()
                            .flatten()
                            .map(|e| e.to_string())
                            .collect::<Vec<_>>()
                            .join("; ");
                        files.push(FileDiff {
                            relative_path: path.to_owned(),
                            status: FileDiffStatus::ParseFailed,
                            document_diff: None,
                            note: Some(msg),
                        });
                    }
                }
            }
            (None, None) => {}
        }
    }

    Ok(DirectoryDiff {
        left_label: left_label.to_owned(),
        right_label: right_label.to_owned(),
        files,
    })
}

pub fn diff_backup_against_live(
    backups: &ConfigBackupManager,
    snapshot_id: &str,
    live_dir: &Path,
) -> Result<DirectoryDiff, DiffError> {
    let verification = backups.verify_backup(snapshot_id)?;
    if !verification.passed {
        return Err(DiffError::Backup(BackupError::CorruptSnapshot {
            snapshot_id: snapshot_id.to_owned(),
            errors: verification.errors,
        }));
    }
    let snap_dir = backups.snapshot_files_dir(snapshot_id);
    diff_directories(
        &snap_dir,
        live_dir,
        &format!("snapshot:{snapshot_id}"),
        "live",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str) -> Self {
            let nonce = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "mod-engine-cfg-diff-{tag}-{}-{nonce}",
                std::process::id()
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn diffs_nested_documents_even_across_formats() {
        let left = ConfigDocument::parse(
            ConfigFormat::Toml,
            "[graphics]\nfps = 60\nvsync = true\nold_key = 1\n",
        )
        .unwrap();
        let right = ConfigDocument::parse(
            ConfigFormat::Json,
            r#"{"graphics": {"fps": 120, "vsync": true, "clouds": "fast"}}"#,
        )
        .unwrap();

        let diff = diff_documents(&left, &right);
        assert_eq!(diff.summary.added, 1);
        assert_eq!(diff.summary.removed, 1);
        assert_eq!(diff.summary.modified, 1);
        assert_eq!(diff.summary.unchanged, 1);
        assert!(diff.to_text().contains("graphics.fps: 60 -> 120"));
    }

    #[test]
    fn diffs_two_config_directories() {
        let root = TempDir::new("dirs");
        let a = root.0.join("a");
        let b = root.0.join("b");
        fs::create_dir_all(&a).unwrap();
        fs::create_dir_all(&b).unwrap();

        fs::write(a.join("same.toml"), "x = 1\n").unwrap();
        fs::write(b.join("same.toml"), "x = 1\n").unwrap();
        fs::write(a.join("changed.json"), r#"{"mode": "normal"}"#).unwrap();
        fs::write(b.join("changed.json"), r#"{"mode": "fast"}"#).unwrap();
        fs::write(b.join("added.properties"), "k=v\n").unwrap();

        let dir_diff = diff_directories(&a, &b, "old", "new").unwrap();
        let changed = dir_diff.changed_files();
        assert_eq!(changed.len(), 2);
        assert_eq!(changed[0].relative_path, "added.properties");
        assert_eq!(changed[0].status, FileDiffStatus::Added);
        assert_eq!(changed[1].relative_path, "changed.json");
        assert_eq!(changed[1].status, FileDiffStatus::Modified);
    }
}
