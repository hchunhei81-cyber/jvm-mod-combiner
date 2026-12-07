//! Automatic configuration file discovery, format parsing/serialization,
//! and binding between configuration files and installed mods.

use std::{
    collections::BTreeMap,
    fmt, fs, io,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::mod_manager::metadata::common::{normalize_id, ModMetadata};
use crate::mod_manager::resolver::Placement;

pub const MAX_CONFIG_FILES: usize = 8192;
pub const MAX_CONFIG_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Debug, Error)]
pub enum DiscoveryError {
    #[error("io error at {path}: {source}")]
    Io { path: PathBuf, source: io::Error },
    #[error("config file `{path}` exceeds size limit ({size} > {limit} bytes)")]
    FileTooLarge {
        path: PathBuf,
        size: u64,
        limit: u64,
    },
    #[error("parse error ({format:?}): {message}")]
    Parse {
        format: ConfigFormat,
        message: String,
    },
    #[error("serialization error ({format:?}): {message}")]
    Serialize {
        format: ConfigFormat,
        message: String,
    },
}

fn io_at(path: &Path) -> impl Fn(io::Error) -> DiscoveryError {
    let path = path.to_path_buf();
    move |source| DiscoveryError::Io {
        path: path.clone(),
        source,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum ConfigFormat {
    Toml,
    Json,
    Json5,
    Properties,
    Yaml,
    Ini,
    Other(String),
}

impl ConfigFormat {
    pub fn from_path(path: &Path) -> Option<Self> {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        match ext.as_str() {
            "toml" => Some(Self::Toml),
            "json" => Some(Self::Json),
            "json5" => Some(Self::Json5),
            "properties" | "cfg" => Some(Self::Properties),
            "yml" | "yaml" => Some(Self::Yaml),
            "ini" => Some(Self::Ini),
            "conf" | "txt" => Some(Self::Other(ext)),
            _ => None,
        }
    }

    pub fn extension(&self) -> &str {
        match self {
            Self::Toml => "toml",
            Self::Json => "json",
            Self::Json5 => "json5",
            Self::Properties => "properties",
            Self::Yaml => "yaml",
            Self::Ini => "ini",
            Self::Other(ext) => ext.as_str(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum ConfigScope {
    Client,
    Common,
    Server,
    DefaultConfig,
    Unknown,
}

impl ConfigScope {
    pub fn infer(relative_path: &Path) -> Self {
        let lower_path = relative_path.to_string_lossy().to_ascii_lowercase();
        if lower_path.starts_with("defaultconfigs/") || lower_path.contains("/defaultconfigs/") {
            return Self::DefaultConfig;
        }
        let stem = relative_path
            .file_stem()
            .map(|s| s.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        if stem.ends_with("-client") || stem.ends_with("_client") || stem.contains(".client") {
            Self::Client
        } else if stem.ends_with("-server") || stem.ends_with("_server") || stem.contains(".server")
        {
            Self::Server
        } else if stem.ends_with("-common") || stem.ends_with("_common") || stem.contains(".common")
        {
            Self::Common
        } else {
            Self::Unknown
        }
    }
}

/// Format-neutral structured configuration value used for diffing, migration, and checks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ConfigValue {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    String(String),
    Array(Vec<ConfigValue>),
    Table(BTreeMap<String, ConfigValue>),
}

impl ConfigValue {
    pub fn type_name(&self) -> &'static str {
        match self {
            Self::Null => "null",
            Self::Bool(_) => "bool",
            Self::Int(_) => "int",
            Self::Float(_) => "float",
            Self::String(_) => "string",
            Self::Array(_) => "array",
            Self::Table(_) => "table",
        }
    }
}

impl fmt::Display for ConfigValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Null => f.write_str("null"),
            Self::Bool(b) => write!(f, "{b}"),
            Self::Int(i) => write!(f, "{i}"),
            Self::Float(n) => write!(f, "{n}"),
            Self::String(s) => write!(f, "{s:?}"),
            Self::Array(arr) => {
                f.write_str("[")?;
                for (idx, item) in arr.iter().enumerate() {
                    if idx > 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{item}")?;
                }
                f.write_str("]")
            }
            Self::Table(map) => {
                f.write_str("{")?;
                for (idx, (k, v)) in map.iter().enumerate() {
                    if idx > 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{k}: {v}")?;
                }
                f.write_str("}")
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConfigDocument {
    pub format: ConfigFormat,
    pub entries: BTreeMap<String, ConfigValue>,
    pub raw_text: String,
}

impl ConfigDocument {
    pub fn parse(format: ConfigFormat, raw_text: &str) -> Result<Self, DiscoveryError> {
        let entries = match &format {
            ConfigFormat::Toml => parse_toml(raw_text)?,
            ConfigFormat::Json => parse_json(raw_text)?,
            ConfigFormat::Json5 => parse_json5_lenient(raw_text)?,
            ConfigFormat::Properties | ConfigFormat::Ini => parse_key_value_lines(raw_text),
            ConfigFormat::Yaml => parse_simple_yaml(raw_text),
            ConfigFormat::Other(_) => BTreeMap::new(),
        };
        Ok(Self {
            format,
            entries,
            raw_text: raw_text.to_owned(),
        })
    }

    pub fn from_file(path: &Path) -> Result<Self, DiscoveryError> {
        let meta = fs::symlink_metadata(path).map_err(io_at(path))?;
        if !meta.file_type().is_file() {
            return Err(DiscoveryError::Io {
                path: path.to_path_buf(),
                source: io::Error::new(io::ErrorKind::InvalidInput, "not a regular file"),
            });
        }
        if meta.len() > MAX_CONFIG_BYTES {
            return Err(DiscoveryError::FileTooLarge {
                path: path.to_path_buf(),
                size: meta.len(),
                limit: MAX_CONFIG_BYTES,
            });
        }
        let format =
            ConfigFormat::from_path(path).unwrap_or_else(|| ConfigFormat::Other("raw".to_owned()));
        let raw_text = fs::read_to_string(path).map_err(io_at(path))?;
        Self::parse(format, &raw_text)
    }

    pub fn serialize(&self) -> Result<String, DiscoveryError> {
        serialize_entries(&self.format, &self.entries, &self.raw_text)
    }

    pub fn get_path(&self, key_path: &str) -> Option<&ConfigValue> {
        let mut parts = key_path.split('.');
        let first = parts.next()?;
        let mut current = self.entries.get(first)?;
        for part in parts {
            match current {
                ConfigValue::Table(map) => current = map.get(part)?,
                _ => return None,
            }
        }
        Some(current)
    }

    pub fn set_path(&mut self, key_path: &str, value: ConfigValue) -> bool {
        let parts: Vec<&str> = key_path.split('.').filter(|p| !p.is_empty()).collect();
        if parts.is_empty() {
            return false;
        }
        set_in_map(&mut self.entries, &parts, value);
        true
    }

    pub fn remove_path(&mut self, key_path: &str) -> Option<ConfigValue> {
        let parts: Vec<&str> = key_path.split('.').filter(|p| !p.is_empty()).collect();
        if parts.is_empty() {
            return None;
        }
        remove_from_map(&mut self.entries, &parts)
    }
}

fn set_in_map(map: &mut BTreeMap<String, ConfigValue>, parts: &[&str], value: ConfigValue) {
    if parts.len() == 1 {
        map.insert(parts[0].to_owned(), value);
        return;
    }
    let entry = map
        .entry(parts[0].to_owned())
        .or_insert_with(|| ConfigValue::Table(BTreeMap::new()));
    if !matches!(entry, ConfigValue::Table(_)) {
        *entry = ConfigValue::Table(BTreeMap::new());
    }
    if let ConfigValue::Table(child) = entry {
        set_in_map(child, &parts[1..], value);
    }
}

fn remove_from_map(map: &mut BTreeMap<String, ConfigValue>, parts: &[&str]) -> Option<ConfigValue> {
    if parts.len() == 1 {
        return map.remove(parts[0]);
    }
    match map.get_mut(parts[0]) {
        Some(ConfigValue::Table(child)) => remove_from_map(child, &parts[1..]),
        _ => None,
    }
}

pub fn serialize_entries(
    format: &ConfigFormat,
    entries: &BTreeMap<String, ConfigValue>,
    fallback_raw: &str,
) -> Result<String, DiscoveryError> {
    match format {
        ConfigFormat::Toml => {
            let mut table = toml::map::Map::new();
            for (k, v) in entries {
                if let Some(tv) = config_to_toml(v) {
                    table.insert(k.clone(), tv);
                }
            }
            toml::to_string_pretty(&toml::Value::Table(table)).map_err(|e| {
                DiscoveryError::Serialize {
                    format: format.clone(),
                    message: e.to_string(),
                }
            })
        }
        ConfigFormat::Json | ConfigFormat::Json5 => {
            let mut map = serde_json::Map::new();
            for (k, v) in entries {
                map.insert(k.clone(), config_to_json(v));
            }
            serde_json::to_string_pretty(&serde_json::Value::Object(map)).map_err(|e| {
                DiscoveryError::Serialize {
                    format: format.clone(),
                    message: e.to_string(),
                }
            })
        }
        ConfigFormat::Properties | ConfigFormat::Ini => Ok(serialize_key_value_lines(entries)),
        ConfigFormat::Yaml => Ok(serialize_simple_yaml(entries, 0)),
        ConfigFormat::Other(_) => Ok(fallback_raw.to_owned()),
    }
}

// ------------------------------------------------------------------ Format Parsers

fn parse_toml(raw: &str) -> Result<BTreeMap<String, ConfigValue>, DiscoveryError> {
    let val: toml::Value = toml::from_str(raw).map_err(|e| DiscoveryError::Parse {
        format: ConfigFormat::Toml,
        message: e.to_string(),
    })?;
    match toml_to_config(&val) {
        ConfigValue::Table(map) => Ok(map),
        _ => Ok(BTreeMap::new()),
    }
}

fn toml_to_config(val: &toml::Value) -> ConfigValue {
    match val {
        toml::Value::String(s) => ConfigValue::String(s.clone()),
        toml::Value::Integer(i) => ConfigValue::Int(*i),
        toml::Value::Float(f) => ConfigValue::Float(*f),
        toml::Value::Boolean(b) => ConfigValue::Bool(*b),
        toml::Value::Datetime(dt) => ConfigValue::String(dt.to_string()),
        toml::Value::Array(arr) => ConfigValue::Array(arr.iter().map(toml_to_config).collect()),
        toml::Value::Table(tbl) => ConfigValue::Table(
            tbl.iter()
                .map(|(k, v)| (k.clone(), toml_to_config(v)))
                .collect(),
        ),
    }
}

fn config_to_toml(val: &ConfigValue) -> Option<toml::Value> {
    match val {
        ConfigValue::Null => None,
        ConfigValue::Bool(b) => Some(toml::Value::Boolean(*b)),
        ConfigValue::Int(i) => Some(toml::Value::Integer(*i)),
        ConfigValue::Float(f) => Some(toml::Value::Float(*f)),
        ConfigValue::String(s) => Some(toml::Value::String(s.clone())),
        ConfigValue::Array(arr) => Some(toml::Value::Array(
            arr.iter().filter_map(config_to_toml).collect(),
        )),
        ConfigValue::Table(tbl) => {
            let mut out = toml::map::Map::new();
            for (k, v) in tbl {
                if let Some(tv) = config_to_toml(v) {
                    out.insert(k.clone(), tv);
                }
            }
            Some(toml::Value::Table(out))
        }
    }
}

fn parse_json(raw: &str) -> Result<BTreeMap<String, ConfigValue>, DiscoveryError> {
    let val: serde_json::Value = serde_json::from_str(raw).map_err(|e| DiscoveryError::Parse {
        format: ConfigFormat::Json,
        message: e.to_string(),
    })?;
    match json_to_config(&val) {
        ConfigValue::Table(map) => Ok(map),
        _ => Ok(BTreeMap::new()),
    }
}

fn parse_json5_lenient(raw: &str) -> Result<BTreeMap<String, ConfigValue>, DiscoveryError> {
    let stripped = strip_json_comments(raw);
    let val: serde_json::Value =
        serde_json::from_str(&stripped).map_err(|e| DiscoveryError::Parse {
            format: ConfigFormat::Json5,
            message: e.to_string(),
        })?;
    match json_to_config(&val) {
        ConfigValue::Table(map) => Ok(map),
        _ => Ok(BTreeMap::new()),
    }
}

fn strip_json_comments(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    let mut in_string = false;
    let mut escaped = false;

    while let Some(c) = chars.next() {
        if in_string {
            out.push(c);
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_string = false;
            }
            continue;
        }
        if c == '"' {
            in_string = true;
            out.push(c);
            continue;
        }
        if c == '/' && chars.peek() == Some(&'/') {
            for next in chars.by_ref() {
                if next == '\n' {
                    out.push('\n');
                    break;
                }
            }
            continue;
        }
        if c == '/' && chars.peek() == Some(&'*') {
            chars.next();
            while let Some(next) = chars.next() {
                if next == '*' && chars.peek() == Some(&'/') {
                    chars.next();
                    break;
                }
                if next == '\n' {
                    out.push('\n');
                }
            }
            continue;
        }
        out.push(c);
    }
    out
}

fn json_to_config(val: &serde_json::Value) -> ConfigValue {
    match val {
        serde_json::Value::Null => ConfigValue::Null,
        serde_json::Value::Bool(b) => ConfigValue::Bool(*b),
        serde_json::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                ConfigValue::Int(i)
            } else {
                ConfigValue::Float(n.as_f64().unwrap_or(0.0))
            }
        }
        serde_json::Value::String(s) => ConfigValue::String(s.clone()),
        serde_json::Value::Array(arr) => {
            ConfigValue::Array(arr.iter().map(json_to_config).collect())
        }
        serde_json::Value::Object(obj) => ConfigValue::Table(
            obj.iter()
                .map(|(k, v)| (k.clone(), json_to_config(v)))
                .collect(),
        ),
    }
}

fn config_to_json(val: &ConfigValue) -> serde_json::Value {
    match val {
        ConfigValue::Null => serde_json::Value::Null,
        ConfigValue::Bool(b) => serde_json::Value::Bool(*b),
        ConfigValue::Int(i) => serde_json::Value::Number((*i).into()),
        ConfigValue::Float(f) => serde_json::Number::from_f64(*f)
            .map(serde_json::Value::Number)
            .unwrap_or(serde_json::Value::Null),
        ConfigValue::String(s) => serde_json::Value::String(s.clone()),
        ConfigValue::Array(arr) => {
            serde_json::Value::Array(arr.iter().map(config_to_json).collect())
        }
        ConfigValue::Table(tbl) => {
            let mut map = serde_json::Map::new();
            for (k, v) in tbl {
                map.insert(k.clone(), config_to_json(v));
            }
            serde_json::Value::Object(map)
        }
    }
}

fn parse_scalar(raw: &str) -> ConfigValue {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("true") {
        return ConfigValue::Bool(true);
    }
    if trimmed.eq_ignore_ascii_case("false") {
        return ConfigValue::Bool(false);
    }
    if let Ok(i) = trimmed.parse::<i64>() {
        return ConfigValue::Int(i);
    }
    if let Ok(f) = trimmed.parse::<f64>() {
        if f.is_finite() {
            return ConfigValue::Float(f);
        }
    }
    let unquoted = trimmed
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .or_else(|| {
            trimmed
                .strip_prefix('\'')
                .and_then(|s| s.strip_suffix('\''))
        })
        .unwrap_or(trimmed);
    ConfigValue::String(unquoted.to_owned())
}

fn parse_key_value_lines(raw: &str) -> BTreeMap<String, ConfigValue> {
    let mut root = BTreeMap::new();
    let mut current_section: Option<String> = None;

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            let sec = trimmed[1..trimmed.len() - 1].trim();
            if !sec.is_empty() {
                current_section = Some(sec.to_owned());
            }
            continue;
        }
        let split = trimmed.split_once('=').or_else(|| trimmed.split_once(':'));
        let Some((key, value)) = split else {
            continue;
        };
        let key = key.trim();
        if key.is_empty() {
            continue;
        }
        let parsed = parse_scalar(value);
        if let Some(section) = &current_section {
            let entry = root
                .entry(section.clone())
                .or_insert_with(|| ConfigValue::Table(BTreeMap::new()));
            if let ConfigValue::Table(tbl) = entry {
                tbl.insert(key.to_owned(), parsed);
            }
        } else {
            root.insert(key.to_owned(), parsed);
        }
    }
    root
}

fn serialize_key_value_lines(entries: &BTreeMap<String, ConfigValue>) -> String {
    let mut out = String::new();
    for (k, v) in entries {
        if let ConfigValue::Table(section) = v {
            out.push_str(&format!("[{k}]\n"));
            for (sk, sv) in section {
                out.push_str(&format!("{sk}={}\n", format_flat_scalar(sv)));
            }
        } else {
            out.push_str(&format!("{k}={}\n", format_flat_scalar(v)));
        }
    }
    out
}

fn format_flat_scalar(val: &ConfigValue) -> String {
    match val {
        ConfigValue::Null => String::new(),
        ConfigValue::Bool(b) => b.to_string(),
        ConfigValue::Int(i) => i.to_string(),
        ConfigValue::Float(f) => f.to_string(),
        ConfigValue::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn parse_simple_yaml(raw: &str) -> BTreeMap<String, ConfigValue> {
    let mut root = BTreeMap::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with("---") {
            continue;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            let key = k.trim();
            let val = v.trim();
            if !key.is_empty() && !val.is_empty() {
                root.insert(key.to_owned(), parse_scalar(val));
            }
        }
    }
    root
}

fn serialize_simple_yaml(entries: &BTreeMap<String, ConfigValue>, indent: usize) -> String {
    let mut out = String::new();
    let pad = " ".repeat(indent);
    for (k, v) in entries {
        match v {
            ConfigValue::Table(child) => {
                out.push_str(&format!("{pad}{k}:\n"));
                out.push_str(&serialize_simple_yaml(child, indent + 2));
            }
            _ => {
                out.push_str(&format!("{pad}{k}: {}\n", format_flat_scalar(v)));
            }
        }
    }
    out
}

// ------------------------------------------------------------------ Discovery & Mod Binding

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveredConfig {
    pub absolute_path: PathBuf,
    pub relative_path: PathBuf,
    pub format: ConfigFormat,
    pub scope: ConfigScope,
    pub size_bytes: u64,
    pub parse_error: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DiscoveryReport {
    pub root: PathBuf,
    pub configs: Vec<DiscoveredConfig>,
    pub skipped_or_errors: Vec<String>,
}

/// Discovers regular configuration files recursively inside `root` without following symlinks.
pub fn discover_configs(root: &Path) -> Result<DiscoveryReport, DiscoveryError> {
    let mut report = DiscoveryReport {
        root: root.to_path_buf(),
        configs: Vec::new(),
        skipped_or_errors: Vec::new(),
    };

    if !root.exists() {
        return Ok(report);
    }

    let mut stack = vec![root.to_path_buf()];
    'walk: while let Some(dir) = stack.pop() {
        let entries = match fs::read_dir(&dir) {
            Ok(e) => e,
            Err(err) => {
                report
                    .skipped_or_errors
                    .push(format!("cannot read {}: {err}", dir.display()));
                continue;
            }
        };

        let mut sorted = Vec::new();
        for entry in entries {
            match entry {
                Ok(e) => sorted.push(e),
                Err(err) => report
                    .skipped_or_errors
                    .push(format!("entry error in {}: {err}", dir.display())),
            }
        }
        sorted.sort_by_key(|e| e.path());

        let mut child_dirs = Vec::new();
        for entry in sorted {
            let path = entry.path();
            let file_type = match entry.file_type() {
                Ok(ft) => ft,
                Err(err) => {
                    report
                        .skipped_or_errors
                        .push(format!("cannot inspect {}: {err}", path.display()));
                    continue;
                }
            };

            // Reject symlinks, sockets, FIFOs, and device nodes.
            if file_type.is_dir() {
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy())
                    .unwrap_or_default();
                if !name.starts_with('.') {
                    child_dirs.push(path);
                }
                continue;
            }
            if !file_type.is_file() {
                continue;
            }

            let Some(format) = ConfigFormat::from_path(&path) else {
                continue;
            };
            if report.configs.len() >= MAX_CONFIG_FILES {
                report.skipped_or_errors.push(format!(
                    "discovery stopped: config file limit reached ({MAX_CONFIG_FILES})"
                ));
                break 'walk;
            }

            let size_bytes = fs::symlink_metadata(&path).map(|m| m.len()).unwrap_or(0);
            let rel = path.strip_prefix(root).unwrap_or(&path).to_path_buf();
            let scope = ConfigScope::infer(&rel);

            let parse_error = if size_bytes > MAX_CONFIG_BYTES {
                Some(format!(
                    "exceeds size limit ({size_bytes} > {MAX_CONFIG_BYTES} bytes)"
                ))
            } else {
                match fs::read_to_string(&path) {
                    Ok(content) => ConfigDocument::parse(format.clone(), &content)
                        .err()
                        .map(|e| e.to_string()),
                    Err(err) => Some(err.to_string()),
                }
            };

            report.configs.push(DiscoveredConfig {
                absolute_path: path,
                relative_path: rel,
                format,
                scope,
                size_bytes,
                parse_error,
            });
        }

        stack.extend(child_dirs.into_iter().rev());
    }

    report
        .configs
        .sort_by(|a, b| a.relative_path.cmp(&b.relative_path));
    Ok(report)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BindingConfidence {
    ManualOverride,
    ExactId,
    DirectoryMatch,
    AliasOrPrefix,
    Unbound,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConfigBinding {
    pub relative_path: PathBuf,
    pub mod_id: Option<String>,
    pub confidence: BindingConfidence,
    pub format: ConfigFormat,
    pub scope: ConfigScope,
}

fn canonical_token(s: &str) -> String {
    s.trim()
        .to_ascii_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect()
}

fn strip_scope_suffix(stem: &str) -> String {
    let lower = stem.to_ascii_lowercase();
    for suffix in [
        "-client", "_client", ".client", "-common", "_common", ".common", "-server", "_server",
        ".server", "-config", "_config", ".config",
    ] {
        if let Some(stripped) = lower.strip_suffix(suffix) {
            return stripped.to_owned();
        }
    }
    lower
}

/// Automatically binds discovered config files to mods using manual overrides,
/// exact mod ID / provided ID matching, parent folder names, and normalized prefixes.
pub fn bind_configs_to_mods(
    configs: &[DiscoveredConfig],
    mods: &[&ModMetadata],
    manual_overrides: &BTreeMap<String, String>,
) -> Vec<ConfigBinding> {
    let mut id_lookup: BTreeMap<String, String> = BTreeMap::new();
    let mut canonical_lookup: BTreeMap<String, String> = BTreeMap::new();

    for m in mods {
        for pid in m.provided_ids() {
            id_lookup
                .entry(normalize_id(pid))
                .or_insert_with(|| m.id.clone());
            canonical_lookup
                .entry(canonical_token(pid))
                .or_insert_with(|| m.id.clone());
        }
        let name_tok = canonical_token(&m.name);
        if !name_tok.is_empty() {
            canonical_lookup
                .entry(name_tok)
                .or_insert_with(|| m.id.clone());
        }
    }

    configs
        .iter()
        .map(|cfg| {
            let rel_key = cfg.relative_path.to_string_lossy().replace('\\', "/");
            if let Some(manual_id) = manual_overrides.get(&rel_key) {
                return ConfigBinding {
                    relative_path: cfg.relative_path.clone(),
                    mod_id: Some(normalize_id(manual_id)),
                    confidence: BindingConfidence::ManualOverride,
                    format: cfg.format.clone(),
                    scope: cfg.scope,
                };
            }

            let raw_stem = cfg
                .relative_path
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            let base_stem = strip_scope_suffix(&raw_stem);
            let norm_stem = normalize_id(&base_stem);

            // 1. Exact ID / provided ID match on filename stem
            if let Some(mod_id) = id_lookup.get(&norm_stem) {
                return ConfigBinding {
                    relative_path: cfg.relative_path.clone(),
                    mod_id: Some(mod_id.clone()),
                    confidence: BindingConfidence::ExactId,
                    format: cfg.format.clone(),
                    scope: cfg.scope,
                };
            }

            // 2. Match top-level subdirectory under config root (e.g., `sodium/options.json`)
            let components: Vec<String> = cfg
                .relative_path
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect();
            for comp in components.iter().take(components.len().saturating_sub(1)) {
                let comp_norm = normalize_id(comp);
                if comp_norm == "defaultconfigs" {
                    continue;
                }
                if let Some(mod_id) = id_lookup
                    .get(&comp_norm)
                    .or_else(|| canonical_lookup.get(&canonical_token(comp)))
                {
                    return ConfigBinding {
                        relative_path: cfg.relative_path.clone(),
                        mod_id: Some(mod_id.clone()),
                        confidence: BindingConfidence::DirectoryMatch,
                        format: cfg.format.clone(),
                        scope: cfg.scope,
                    };
                }
            }

            // 3. Canonical token / prefix match
            let stem_canon = canonical_token(&base_stem);
            if let Some(mod_id) = canonical_lookup.get(&stem_canon) {
                return ConfigBinding {
                    relative_path: cfg.relative_path.clone(),
                    mod_id: Some(mod_id.clone()),
                    confidence: BindingConfidence::AliasOrPrefix,
                    format: cfg.format.clone(),
                    scope: cfg.scope,
                };
            }

            let prefix_hit = id_lookup
                .iter()
                .filter(|(k, _)| {
                    k.len() >= 3 && (norm_stem.starts_with(k.as_str()) || k.starts_with(&norm_stem))
                })
                .max_by_key(|(k, _)| k.len())
                .map(|(_, v)| v.clone());
            if let Some(mod_id) = prefix_hit {
                return ConfigBinding {
                    relative_path: cfg.relative_path.clone(),
                    mod_id: Some(mod_id),
                    confidence: BindingConfidence::AliasOrPrefix,
                    format: cfg.format.clone(),
                    scope: cfg.scope,
                };
            }

            ConfigBinding {
                relative_path: cfg.relative_path.clone(),
                mod_id: None,
                confidence: BindingConfidence::Unbound,
                format: cfg.format.clone(),
                scope: cfg.scope,
            }
        })
        .collect()
}

pub fn bind_configs_to_placements(
    configs: &[DiscoveredConfig],
    placements: &[Placement],
    manual_overrides: &BTreeMap<String, String>,
) -> Vec<ConfigBinding> {
    let refs: Vec<&ModMetadata> = placements.iter().map(|p| &p.meta).collect();
    bind_configs_to_mods(configs, &refs, manual_overrides)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mod_manager::metadata::common::LoaderKind;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str) -> Self {
            let nonce = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "mod-engine-cfg-disc-{tag}-{}-{nonce}",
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
    fn discovers_and_binds_configs_across_formats_and_scopes() {
        let dir = TempDir::new("bind");
        fs::write(
            dir.0.join("sodium-options.json"),
            r#"{"quality": {"leaves": "fancy"}, "vsync": true}"#,
        )
        .unwrap();
        fs::create_dir_all(dir.0.join("jei")).unwrap();
        fs::write(
            dir.0.join("jei/jei-client.toml"),
            "[general]\ncheatMode = false\n",
        )
        .unwrap();
        fs::write(dir.0.join("unknown.properties"), "maxThreads=4\n").unwrap();

        let report = discover_configs(&dir.0).unwrap();
        assert_eq!(report.configs.len(), 3);
        assert!(report.configs.iter().all(|c| c.parse_error.is_none()));

        let sodium = ModMetadata::new(LoaderKind::Fabric, "sodium", None, "0.5.8".into());
        let jei = ModMetadata::new(LoaderKind::Forge, "jei", None, "15.2.0".into());

        let mut overrides = BTreeMap::new();
        overrides.insert("unknown.properties".to_owned(), "custom_mod".to_owned());

        let bindings = bind_configs_to_mods(&report.configs, &[&sodium, &jei], &overrides);
        let by_path: BTreeMap<String, ConfigBinding> = bindings
            .into_iter()
            .map(|b| (b.relative_path.to_string_lossy().replace('\\', "/"), b))
            .collect();

        assert_eq!(
            by_path["sodium-options.json"].mod_id.as_deref(),
            Some("sodium")
        );
        assert_eq!(
            by_path["sodium-options.json"].confidence,
            BindingConfidence::AliasOrPrefix
        );
        assert_eq!(
            by_path["jei/jei-client.toml"].mod_id.as_deref(),
            Some("jei")
        );
        assert_eq!(by_path["jei/jei-client.toml"].scope, ConfigScope::Client);
        assert_eq!(
            by_path["unknown.properties"].mod_id.as_deref(),
            Some("custom_mod")
        );
        assert_eq!(
            by_path["unknown.properties"].confidence,
            BindingConfidence::ManualOverride
        );
    }

    #[test]
    fn parses_json5_comments_and_roundtrips_toml() {
        let doc = ConfigDocument::parse(
            ConfigFormat::Json5,
            "// header comment\n{\n  /* block */ \"enabled\": true,\n  \"limit\": 16\n}\n",
        )
        .unwrap();
        assert_eq!(doc.get_path("enabled"), Some(&ConfigValue::Bool(true)));
        assert_eq!(doc.get_path("limit"), Some(&ConfigValue::Int(16)));

        let mut toml_doc =
            ConfigDocument::parse(ConfigFormat::Toml, "[net]\nport = 25565\n").unwrap();
        assert!(toml_doc.set_path("net.timeout", ConfigValue::Int(30)));
        let rendered = toml_doc.serialize().unwrap();
        assert!(rendered.contains("port = 25565"));
        assert!(rendered.contains("timeout = 30"));
    }
}
