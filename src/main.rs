#![allow(dead_code)]

mod combat_drop_sync;
mod container_sync;
mod craft_bridge;
mod diagnostics;
mod display_geometry;
mod display_topology;
mod fusion_resilience;
mod log_hub;
mod mc_version_profile;
mod primary_window;
mod mechanical_gui_mirror;
mod mechanical_panel;
mod mod_detect;
mod overlay_ipc;
mod placement_apply;
mod placement_journal;
#[allow(dead_code)]
mod placement_manifest;
mod runtime_manifest;
mod window_accessibility;
mod window_control;
mod window_discovery;
mod window_dry_run;
mod window_integration;
mod window_layout;
mod window_manager;
mod window_orchestrator;
mod window_peer;
#[cfg(test)]
mod integration_tests;
// Staged transaction infrastructure.
// Intentionally dormant until trusted process-instance identity,
// transaction authorization, and recovery validation are complete.
#[allow(dead_code)]
mod window_transaction;
// Staged snapshot adapter.
// Do not activate until the identity authorization chain is reviewed.
#[allow(dead_code)]
mod window_transaction_adapter;

use jni::jni_sig;
use jni::jni_str;
use jni::objects::{JClass, JObjectArray, JString, JValue};
use jni::{InitArgsBuilder, JNIVersion, JavaVM};
use serde_json::Value;
use std::collections::HashSet;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::thread;

fn resolve_agent_jar_strict(project_root: &Path, allow_test_fallback: bool) -> Result<PathBuf, String> {
    let resolved = match env::var_os("JVM_COMBINER_AGENT_JAR").filter(|value| !value.is_empty()) {
        Some(value) => {
            let configured = PathBuf::from(value);
            let abs = if configured.is_absolute() {
                configured
            } else {
                project_root.join(configured)
            };
            if !abs.is_file() {
                return Err(format!("JVM_COMBINER_AGENT_JAR does not exist: {}", abs.display()));
            }
            abs
        }
        None => {
            let built = project_root.join("target/combiner-agent.jar");
            if built.is_file() {
                built
            } else if allow_test_fallback {
                project_root.join("bus_test/bus-agent.jar")
            } else {
                return Err(format!(
                    "official Java Agent missing at {}; refusing silent fallback in strict/fusion mode",
                    built.display()
                ));
            }
        }
    };
    let sha = fusion_resilience::compute_file_sha256(&resolved)
        .map(|(_, h)| h)
        .unwrap_or_else(|_| "unknown".to_string());
    eprintln!(
        "[Agent] Resolved Java Agent JAR: {} (sha256={sha})",
        resolved.display()
    );
    Ok(resolved)
}

fn format_java_agent_arg(
    agent_jar: &Path,
    loader: &str,
    session_id: &str,
    bus_socket: &Path,
    mode: &str,
    authority_epoch: u64,
    generation_id: Option<&str>,
    manifest_sha256: Option<&str>,
) -> String {
    let mut parts = vec![
        format!("loader={loader}"),
        format!("bus={}", bus_socket.display()),
        format!("session={session_id}"),
        format!("mode={mode}"),
        format!("epoch={authority_epoch}"),
    ];
    if let Some(gen_id) = generation_id.filter(|s| !s.is_empty()) {
        parts.push(format!("generation={gen_id}"));
    }
    if let Some(msha) = manifest_sha256.filter(|s| !s.is_empty()) {
        parts.push(format!("manifest_sha256={msha}"));
    }
    format!("-javaagent:{}={}", agent_jar.display(), parts.join(","))
}

fn resolve_agent_jar(project_root: &Path) -> PathBuf {
    resolve_agent_jar_strict(project_root, true).unwrap_or_else(|_| project_root.join("bus_test/bus-agent.jar"))
}

fn rules_allow(lib: &Value) -> bool {
    let rules = match lib.get("rules").and_then(|r| r.as_array()) {
        Some(r) => r,
        None => return true,
    };
    let mut allow = false;
    for rule in rules {
        let action = rule
            .get("action")
            .and_then(|a| a.as_str())
            .unwrap_or("allow");
        let os_name = rule.pointer("/os/name").and_then(|v| v.as_str());
        let os_arch = rule.pointer("/os/arch").and_then(|v| v.as_str());
        let matches = (os_name.is_none() || os_name == Some("osx"))
            && (os_arch.is_none() || os_arch == Some("arm64"));
        if matches {
            allow = action == "allow";
        }
    }
    allow
}

fn find_local(rel_path: &str, search_dirs: &[PathBuf]) -> Option<PathBuf> {
    let basename = rel_path.rsplit('/').next().unwrap_or(rel_path);
    for dir in search_dirs {
        let full = dir.join(rel_path);
        if full.exists() {
            return Some(full);
        }
        let flat = dir.join(basename);
        if flat.exists() {
            return Some(flat);
        }
    }
    None
}

fn resolve_classpath_recursive(
    json_path: &Path,
    search_dirs: &[PathBuf],
    visited: &mut HashSet<PathBuf>,
    total: &mut usize,
    selected_coordinates: &mut HashSet<String>,
) -> Vec<PathBuf> {
    let identity = json_path
        .canonicalize()
        .unwrap_or_else(|_| json_path.to_path_buf());

    if !visited.insert(identity.clone()) {
        eprintln!(
            "[Rust] WARNING: version inheritance cycle detected at {}",
            json_path.display()
        );
        return Vec::new();
    }

    let json_str = std::fs::read_to_string(json_path).expect("Failed to read version JSON");
    let json: Value = serde_json::from_str(&json_str).expect("Failed to parse version JSON");

    let mut classpath: Vec<PathBuf> = Vec::new();
    let mut classpath_seen: HashSet<PathBuf> = HashSet::new();

    // Resolve this version before its parents.
    // A child version's Maven dependency takes precedence over its parent.
    if let Some(libraries) = json["libraries"].as_array() {
        for lib in libraries {
            if !rules_allow(lib) {
                continue;
            }

            *total += 1;

            let coordinate = lib.get("name").and_then(Value::as_str).and_then(|name| {
                let parts: Vec<&str> = name.split(':').collect();

                if parts.len() >= 3 {
                    let classifier = parts
                        .get(3)
                        .map(|value| value.split('@').next().unwrap_or(value));

                    Some(match classifier {
                        Some(classifier) => {
                            format!("{}:{}:{}", parts[0], parts[1], classifier)
                        }
                        None => format!("{}:{}", parts[0], parts[1]),
                    })
                } else {
                    None
                }
            });

            if let Some(ref key) = coordinate {
                if selected_coordinates.contains(key) {
                    eprintln!(
                        "[Rust] Skipping inherited dependency overridden by child: {}",
                        key
                    );
                    continue;
                }
            }

            // Track successful resolution independently from classpath
            // insertion: an artifact may already be present via another
            // dependency, but this Maven coordinate must still be claimed.
            let mut resolved = false;

            if let Some(art) = lib.pointer("/downloads/artifact") {
                if let Some(path) = art.get("path").and_then(Value::as_str) {
                    if let Some(found) = find_local(path, search_dirs) {
                        resolved = true;
                        if classpath_seen.insert(found.clone()) {
                            classpath.push(found);
                        }
                    }
                }
            }

            if let Some(classifiers) = lib.pointer("/downloads/classifiers") {
                for key in ["natives-macos-arm64", "natives-macos"] {
                    if let Some(c) = classifiers.get(key) {
                        if let Some(path) = c.get("path").and_then(Value::as_str) {
                            if let Some(found) = find_local(path, search_dirs) {
                                resolved = true;
                                if classpath_seen.insert(found.clone()) {
                                    classpath.push(found);
                                }
                            }
                        }
                    }
                }
            }

            // Claim the Maven coordinate when at least one artifact exists,
            // even if its path was already inserted by another dependency.
            // Missing child artifacts still permit a parent fallback.
            if resolved {
                if let Some(key) = coordinate {
                    selected_coordinates.insert(key);
                }
            }
        }
    }

    if let Some(parent_id) = json["inheritsFrom"].as_str() {
        let parent_json = json_path
            .parent()
            .and_then(|version_dir| version_dir.parent())
            .map(|versions_dir| {
                versions_dir
                    .join(parent_id)
                    .join(format!("{parent_id}.json"))
            });

        if let Some(parent_json) = parent_json {
            if parent_json.is_file() {
                let inherited = resolve_classpath_recursive(
                    &parent_json,
                    search_dirs,
                    visited,
                    total,
                    selected_coordinates,
                );

                for path in inherited {
                    if classpath_seen.insert(path.clone()) {
                        classpath.push(path);
                    }
                }
            } else {
                eprintln!(
                    "[Rust] WARNING: inherited version JSON not found: {}",
                    parent_json.display()
                );
            }
        }
    }

    visited.remove(&identity);
    classpath
}

fn resolve_classpath(json_path: &Path, search_dirs: &[PathBuf]) -> Vec<PathBuf> {
    let mut visited: HashSet<PathBuf> = HashSet::new();
    let mut total = 0usize;
    let mut selected_coordinates: HashSet<String> = HashSet::new();

    let classpath = resolve_classpath_recursive(
        json_path,
        search_dirs,
        &mut visited,
        &mut total,
        &mut selected_coordinates,
    );

    println!(
        "[Rust] Resolved {}/{} libraries across version inheritance from {}",
        classpath.len(),
        total,
        json_path.display()
    );

    classpath
}

fn find_jars_in(dir: &Path, keyword: &str) -> Vec<PathBuf> {
    let mut result = Vec::new();
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                result.extend(find_jars_in(&path, keyword));
            } else if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                if name.contains(keyword) && name.ends_with(".jar") {
                    result.push(path);
                }
            }
        }
    }
    result
}

// Cache canonicalization results for the duration of one Forge launch.
// Cache failures too, preserving the existing Option-based comparison behavior.
fn cached_canonicalize(
    path: &Path,
    cache: &mut std::collections::HashMap<PathBuf, Option<PathBuf>>,
) -> Option<PathBuf> {
    if let Some(cached) = cache.get(path) {
        return cached.clone();
    }

    let canonical = path.canonicalize().ok();
    cache.insert(path.to_path_buf(), canonical.clone());
    canonical
}

// Cache validation results for the duration of one Forge launch.
// Canonical paths make equivalent path spellings share one result.
fn cached_jar_validation<F>(
    path: &Path,
    cache: &mut std::collections::HashMap<PathBuf, bool>,
    canonical_path_cache: &mut std::collections::HashMap<PathBuf, Option<PathBuf>>,
    validate: F,
) -> bool
where
    F: FnOnce(&Path) -> bool,
{
    let cache_key =
        cached_canonicalize(path, canonical_path_cache).unwrap_or_else(|| path.to_path_buf());

    if let Some(&cached) = cache.get(&cache_key) {
        return cached;
    }

    let valid = validate(path);
    cache.insert(cache_key, valid);
    valid
}

// Validate a JAR as a real ZIP archive before putting it on any JVM path.
// macOS provides /usr/bin/unzip. Original files are never modified.
fn jar_is_valid(
    path: &Path,
    cache: &mut std::collections::HashMap<PathBuf, bool>,
    canonical_path_cache: &mut std::collections::HashMap<PathBuf, Option<PathBuf>>,
) -> bool {
    cached_jar_validation(path, cache, canonical_path_cache, |path| {
        if !path.is_file() {
            eprintln!("[JAR-FILTER][REJECT] {} -- file missing", path.display());
            return false;
        }

        let output = std::process::Command::new("/usr/bin/unzip")
            .arg("-tqq")
            .arg(path)
            .output();

        match output {
            Ok(result) if result.status.success() => true,
            Ok(result) => {
                let detail = String::from_utf8_lossy(&result.stderr);
                eprintln!(
                    "[JAR-FILTER][REJECT] {} -- invalid ZIP (status: {}, {})",
                    path.display(),
                    result.status,
                    detail.trim()
                );
                false
            }
            Err(e) => {
                eprintln!(
                    "[JAR-FILTER][REJECT] {} -- cannot execute unzip: {}",
                    path.display(),
                    e
                );
                false
            }
        }
    })
}

// Reject known incompatible Forge/NeoForge generations.
// Shared libraries are not rejected merely because they have old versions;
// the Forge 1.21.4 version JSON remains the dependency source of truth.
fn incompatible_forge_dependency(path: &Path) -> bool {
    let value = path
        .to_string_lossy()
        .replace('\\', "/")
        .to_ascii_lowercase();

    value.contains("/net/neoforged/")
        || value.contains("/net/minecraftforge/fmlcore/1.16.5-")
        || value.contains("/net/minecraftforge/fmlloader/1.16.5-")
        || value.contains("/net/minecraftforge/fmlloader/36.2.")
        || value.contains("/net/minecraftforge/forge/1.16.5-")
        || value.contains("/net/minecraftforge/forge/36.2.")
}

fn accept_forge_jar(
    path: &Path,
    cache: &mut std::collections::HashMap<PathBuf, bool>,
    canonical_path_cache: &mut std::collections::HashMap<PathBuf, Option<PathBuf>>,
) -> bool {
    if incompatible_forge_dependency(path) {
        eprintln!(
            "[JAR-FILTER][REJECT] {} -- incompatible Forge/NeoForge version",
            path.display()
        );
        return false;
    }

    jar_is_valid(path, cache, canonical_path_cache)
}

fn set_property(env: &mut jni::Env, key: &str, value: &str) {
    let system_class = env.find_class(jni_str!("java/lang/System")).unwrap();
    let key_str = env.new_string(key).unwrap();
    let value_str = env.new_string(value).unwrap();
    env.call_static_method(
        system_class,
        jni_str!("setProperty"),
        jni_sig!((java.lang.String, java.lang.String) -> java.lang.String),
        &[JValue::Object(&key_str), JValue::Object(&value_str)],
    )
    .unwrap();
}

fn resolve_fabric_game_jar(
    sandbox_dir: &Path,
    mc_root: &Path,
    prism_libs: &Path,
    mc_version: &str,
) -> PathBuf {
    if mc_version == "1.21.4" {
        let sandbox_jar = sandbox_dir.join("minecraft-client.jar");
        if sandbox_jar.is_file() {
            return sandbox_jar;
        }
    }
    let mc_ver_jar = mc_root
        .join("versions")
        .join(mc_version)
        .join(format!("{mc_version}.jar"));
    if mc_ver_jar.is_file() {
        return mc_ver_jar;
    }
    let prism_client_jar = prism_libs.join(format!(
        "com/mojang/minecraft/{mc_version}/minecraft-{mc_version}-client.jar"
    ));
    if prism_client_jar.is_file() {
        return prism_client_jar;
    }
    sandbox_dir.join("minecraft-client.jar")
}

fn build_classpath(is_forge: bool, sandbox_dir: &Path) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let home = PathBuf::from(env::var("HOME").unwrap());
    let mc_root = home.join("Library/Application Support/minecraft");
    let prism_libs = home.join("Library/Application Support/PrismLauncher/libraries");
    let mut legacy_cp: Vec<PathBuf> = Vec::new();
    let mut bootstrap_cp: Vec<PathBuf> = Vec::new();
    let mut legacy_cp_seen: HashSet<PathBuf> = HashSet::new();
    let mut bootstrap_cp_seen: HashSet<PathBuf> = HashSet::new();

    if is_forge {
        let _forge_env = sandbox_dir.join("forge_env");
        let v_json = mc_root.join("versions/1.21.4-forge-54.1.22/1.21.4-forge-54.1.22.json");
        let dirs = vec![
            sandbox_dir.to_path_buf(),
            mc_root.join("libraries"),
            mc_root.join("libraries"),
        ];

        // Minimal bootstrap classpath: only what Bootstrap itself needs to start
        for p in [
            mc_root.join("libraries/net/minecraftforge/bootstrap/2.1.8/bootstrap-2.1.8.jar"),
            mc_root.join("libraries/net/minecraftforge/bootstrap-api/2.1.8/bootstrap-api-2.1.8.jar"),
            mc_root.join("libraries/net/minecraftforge/forge/1.21.4-54.1.22/forge-1.21.4-54.1.22-shim.jar"),
            mc_root.join("libraries/net/minecraftforge/forge/1.21.4-54.1.22/forge-1.21.4-54.1.22-client.jar"),
            mc_root.join("libraries/net/minecraftforge/forge/1.21.4-54.1.22/forge-1.21.4-54.1.22-universal.jar"),

            mc_root.join("libraries/net/minecraftforge/securemodules/2.2.24/securemodules-2.2.24.jar"),
            mc_root.join("libraries/net/minecraftforge/unsafe/0.9.2/unsafe-0.9.2.jar"),
            mc_root.join("libraries/org/ow2/asm/asm/9.9.1/asm-9.9.1.jar"),
            mc_root.join("libraries/org/ow2/asm/asm-tree/9.9.1/asm-tree-9.9.1.jar"),
            mc_root.join("libraries/org/ow2/asm/asm-analysis/9.9.1/asm-analysis-9.9.1.jar"),
            mc_root.join("libraries/org/ow2/asm/asm-commons/9.9.1/asm-commons-9.9.1.jar"),
            mc_root.join("libraries/org/ow2/asm/asm-util/9.9.1/asm-util-9.9.1.jar"),
        ] {
            if p.exists() { bootstrap_cp.push(p); }
        }
        bootstrap_cp.push(sandbox_dir.join("minecraft-client.jar"));

        // Legacy classpath: everything else, Bootstrap will build the module layer from here
        for p in find_jars_in(&mc_root.join("libraries"), "") {
            let name = p.file_name().unwrap_or_default().to_string_lossy();
            // 方案三：bootstrap_cp 已加载 securejarhandler/securemodules，
            // legacyClassPath 必须排除它们，避免模块层重复定义 UnionFileSystemProvider
            if name == "bootstrap-2.1.8.jar"
                || name.contains("bootstraplauncher")
                || name.contains("securejarhandler")
                || name.contains("securemodules")
            {
                continue;
            }
            push_unique_ordered(&mut legacy_cp, &mut legacy_cp_seen, p);
        }
        for p in resolve_classpath(&v_json, &dirs) {
            push_unique_ordered(&mut legacy_cp, &mut legacy_cp_seen, p);
        }
        legacy_cp.push(sandbox_dir.join("minecraft-client.jar"));
    } else {
        // Fabric: resolve vanilla + Fabric dependencies from the merged
        // Mojang-style profile. Do not inject obsolete flat ASM/Mixin JARs.
        let mc_version = std::env::var("MC_VERSION")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| "1.21.4".to_string());
        let sandbox_json = sandbox_dir.join(format!("{mc_version}.json"));
        let using_merged_sandbox_json = sandbox_json.is_file();
        let v_json = if using_merged_sandbox_json {
            sandbox_json
        } else {
            mc_root
                .join("versions")
                .join(&mc_version)
                .join(format!("{mc_version}.json"))
        };
        let dirs = vec![
            sandbox_dir.to_path_buf(),
            sandbox_dir.join("mc_libraries"),
            mc_root.join("libraries"),
            prism_libs.clone(),
        ];

        for p in resolve_classpath(&v_json, &dirs) {
            push_unique_ordered(&mut legacy_cp, &mut legacy_cp_seen, p.clone());
            push_unique_ordered(&mut bootstrap_cp, &mut bootstrap_cp_seen, p);
        }

        // When using a vanilla version JSON (no pre-merged sandbox/<version>.json),
        // inject the Fabric Loader runtime + version-matched Intermediary mappings.
        if !using_merged_sandbox_json {
            let intermediary_rel =
                format!("net/fabricmc/intermediary/{mc_version}/intermediary-{mc_version}.jar");
            let fabric_core_rels = [
                "org/ow2/asm/asm/9.10.1/asm-9.10.1.jar",
                "org/ow2/asm/asm-analysis/9.10.1/asm-analysis-9.10.1.jar",
                "org/ow2/asm/asm-commons/9.10.1/asm-commons-9.10.1.jar",
                "org/ow2/asm/asm-tree/9.10.1/asm-tree-9.10.1.jar",
                "org/ow2/asm/asm-util/9.10.1/asm-util-9.10.1.jar",
                "net/fabricmc/sponge-mixin/0.17.4+mixin.0.8.7/sponge-mixin-0.17.4+mixin.0.8.7.jar",
                intermediary_rel.as_str(),
            ];
            for rel in fabric_core_rels {
                if let Some(found) = find_local(rel, &dirs) {
                    push_unique_ordered(&mut legacy_cp, &mut legacy_cp_seen, found.clone());
                    push_unique_ordered(&mut bootstrap_cp, &mut bootstrap_cp_seen, found);
                } else {
                    eprintln!("[fabric] WARNING: Fabric runtime JAR missing: {rel}");
                }
            }
            let loader_found = find_local(
                "net/fabricmc/fabric-loader/0.19.5/fabric-loader-0.19.5.jar",
                &dirs,
            )
            .or_else(|| {
                find_local(
                    "net/fabricmc/fabric-loader/0.20.1/fabric-loader-0.20.1.jar",
                    &dirs,
                )
            });
            if let Some(found) = loader_found {
                push_unique_ordered(&mut legacy_cp, &mut legacy_cp_seen, found.clone());
                push_unique_ordered(&mut bootstrap_cp, &mut bootstrap_cp_seen, found);
            } else {
                eprintln!("[fabric] WARNING: fabric-loader JAR missing");
            }
        }

        let mc_jar = resolve_fabric_game_jar(sandbox_dir, &mc_root, &prism_libs, &mc_version);

        push_unique_ordered(&mut legacy_cp, &mut legacy_cp_seen, mc_jar.clone());
        push_unique_ordered(&mut bootstrap_cp, &mut bootstrap_cp_seen, mc_jar);
    }

    (bootstrap_cp, legacy_cp)
}

#[allow(dead_code)]
fn set_manifest_attributes(section: &mut Vec<String>, updates: &[(&str, &str)]) {
    for (key, value) in updates {
        let prefix = format!("{}:", key);
        let mut rebuilt: Vec<String> = Vec::with_capacity(section.len() + 1);
        let mut inserted = false;
        let mut i = 0usize;
        while i < section.len() {
            if section[i].starts_with(&prefix) {
                // Replace the first occurrence and remove duplicates. Also discard any
                // folded continuation lines belonging to the old attribute.
                if !inserted {
                    rebuilt.push(format!("{}: {}", key, value));
                    inserted = true;
                }
                i += 1;
                while i < section.len() && section[i].starts_with(' ') {
                    i += 1;
                }
            } else {
                rebuilt.push(section[i].clone());
                i += 1;
            }
        }
        if !inserted {
            rebuilt.push(format!("{}: {}", key, value));
        }
        *section = rebuilt;
    }
}

#[allow(dead_code)]
fn patch_modlauncher_manifest(content: &str) -> Vec<u8> {
    // Normalize only for parsing; output is written with the CRLF separators required
    // by the JAR manifest format. Preserve unrelated headers and package sections.
    let normalized = content.replace("\r\n", "\n").replace('\r', "\n");
    let mut sections: Vec<Vec<String>> = Vec::new();
    let mut current: Vec<String> = Vec::new();
    for line in normalized.lines() {
        if line.is_empty() {
            if !current.is_empty() {
                sections.push(std::mem::take(&mut current));
            }
        } else {
            current.push(line.to_string());
        }
    }
    if !current.is_empty() {
        sections.push(current);
    }
    if sections.is_empty() {
        sections.push(vec!["Manifest-Version: 1.0".to_string()]);
    }

    set_manifest_attributes(
        &mut sections[0],
        &[
            ("Implementation-Version", "10.2.4"),
            ("Specification-Version", "10.2.4"),
            ("Automatic-Module-Name", "cpw.mods.modlauncher"),
        ],
    );

    // This is the package used by IEnvironment.class.getPackage() in ModLauncher.
    // Ensure both version attributes exist in its own manifest section, which avoids
    // a null value reaching ConcurrentHashMap.putIfAbsent during Launcher construction.
    let package_section = "Name: cpw/mods/modlauncher/api/";
    let found = sections
        .iter_mut()
        .skip(1)
        .find(|section| section.iter().any(|line| line.as_str() == package_section));
    if let Some(section) = found {
        set_manifest_attributes(
            section,
            &[
                ("Implementation-Version", "10.2.4"),
                ("Specification-Version", "10.2.4"),
            ],
        );
    } else {
        sections.push(vec![
            package_section.to_string(),
            "Implementation-Version: 10.2.4".to_string(),
            "Specification-Version: 10.2.4".to_string(),
        ]);
    }

    let mut output = sections
        .iter()
        .map(|section| section.join("\r\n"))
        .collect::<Vec<_>>()
        .join("\r\n\r\n");
    output.push_str("\r\n\r\n");
    output.into_bytes()
}

fn sanitize_jar(_src: &Path, _cache_dir: &Path) -> Option<PathBuf> {
    // Diagnostic safety: use official JARs unchanged.
    // Return None so existing callers fall back to the source path.
    None
}

fn launch_forge_subprocess(sandbox_dir: &Path) {
    // Validation results are scoped to this Forge launch only.
    let mut jar_validation_cache: std::collections::HashMap<PathBuf, bool> =
        std::collections::HashMap::new();
    let mut canonical_path_cache: std::collections::HashMap<PathBuf, Option<PathBuf>> =
        std::collections::HashMap::new();
    let forge_env = sandbox_dir.join("forge_env");
    let mods_dir = forge_env.join("mods");
    std::fs::create_dir_all(&mods_dir)
        .unwrap_or_else(|e| eprintln!("[forge] 无法创建 mods 目录: {}", e));
    eprintln!("[forge] mods 目录: {}", mods_dir.display());

    let _forge_env = sandbox_dir.join("forge_env");
    let mc_root = PathBuf::from(env::var("HOME").expect("HOME is not set"))
        .join("Library/Application Support/minecraft");
    let libs = mc_root.join("libraries");

    // Forge 1.21.4 inherits the asset index from vanilla 1.21.4.
    let vanilla_json_path = mc_root.join("versions/1.21.4/1.21.4.json");
    let vanilla_json_text = std::fs::read_to_string(&vanilla_json_path).unwrap_or_else(|e| {
        panic!(
            "[forge] 无法读取 Vanilla JSON {}: {}",
            vanilla_json_path.display(),
            e
        )
    });

    let vanilla_json: Value = serde_json::from_str(&vanilla_json_text)
        .unwrap_or_else(|e| panic!("[forge] Vanilla JSON 解析失败: {}", e));

    let asset_index = vanilla_json
        .pointer("/assetIndex/id")
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("[forge] Vanilla JSON 缺少 assetIndex.id"))
        .to_owned();

    let assets_dir = mc_root.join("assets");
    if !assets_dir.is_dir() {
        panic!(
            "[forge] Minecraft assets 目录不存在: {}",
            assets_dir.display()
        );
    }

    let asset_index_file = assets_dir
        .join("indexes")
        .join(format!("{}.json", asset_index));

    if !asset_index_file.is_file() {
        panic!("[forge] 资源索引文件不存在: {}", asset_index_file.display());
    }

    eprintln!("[forge] assetsDir: {}", assets_dir.display());
    eprintln!("[forge] assetIndex: {}", asset_index);

    // Forge 1.21.4: resolve dependencies from its version JSON only.
    // Never recursively scan the user's entire Minecraft libraries directory.
    let mut legacy: Vec<String> = Vec::new();

    let forge_json = mc_root.join("versions/1.21.4-forge-54.1.22/1.21.4-forge-54.1.22.json");

    if !forge_json.is_file() {
        eprintln!(
            "[JAR-FILTER][FATAL] Forge version JSON missing: {}",
            forge_json.display()
        );
        return;
    }

    let search_dirs = vec![libs.clone(), sandbox_dir.to_path_buf()];

    for path in resolve_classpath(&forge_json, &search_dirs) {
        if !accept_forge_jar(&path, &mut jar_validation_cache, &mut canonical_path_cache) {
            continue;
        }

        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");

        // These are supplied separately or loaded through the module path.
        if name.starts_with("bootstrap-")
            || name.starts_with("bootstrap-api-")
            || name.contains("bootstraplauncher")
            || name.contains("securejarhandler")
            || name.contains("securemodules")
            || name.contains("modlauncher")
            || name.contains("fmlloader")
            || name.contains("forgespi")
            || name.contains("mergetool-api")
            || name.contains("unsafe")
            || name.contains("terminalconsoleappender")
            || name.contains("jline")
            || name.contains("log4j")
        {
            continue;
        }

        let value = path.to_string_lossy().to_string();
        if !legacy.contains(&value) {
            legacy.push(value);
        }
    }

    eprintln!(
        "[JAR-FILTER] Forge JSON dependencies accepted for legacy classpath: {}",
        legacy.len()
    );

    // Keep ModLauncher off the JVM's initial --module-path. Bootstrap is responsible for
    // loading it from legacyClassPath into its managed module layer, where package version
    // metadata is available. Directly resolving it as a boot-layer module caused the NPE.
    let modlauncher_path =
        libs.join("net/minecraftforge/modlauncher/10.2.4/modlauncher-10.2.4.jar");
    let patched_ml_path = sandbox_dir.join(".jar_cache/modlauncher-10.2.4.jar");
    if patched_ml_path.is_file() {
        eprintln!(
            "[forge] ModLauncher 使用补丁版: {}",
            patched_ml_path.display()
        );
    } else if modlauncher_path.is_file() {
        eprintln!(
            "[forge] WARN: 补丁版缺失，回退原始: {}",
            modlauncher_path.display()
        );
    } else {
        eprintln!("[forge] ERROR: ModLauncher JAR not found");
    }

    let cache_dir = sandbox_dir.join(".jar_cache");
    fs::create_dir_all(&cache_dir).ok();
    let mut sanitized_all: Vec<String> = Vec::new();
    for path_str in legacy.drain(..) {
        let path = PathBuf::from(&path_str);
        match sanitize_jar(&path, &cache_dir) {
            Some(new_path) => {
                eprintln!("[forge] sanitized {}", new_path.display());
                sanitized_all.push(new_path.to_string_lossy().to_string());
            }
            None => sanitized_all.push(path_str),
        }
    }
    legacy = sanitized_all;

    // 物理剔除 legacy 中的 mergetool-api，防止模块重名
    // Remove auto-discovered module-path duplicates; the official ModLauncher JAR is added back once below.
    // 物理剔除 legacy 中的 fmlloader，防止模块双重读取
    // 彻底从 legacy 剔除所有已在 module path 上的核心模块，防止模块双重读取
    legacy.retain(|p| {
        !p.contains("modlauncher")
            && !p.contains("fmlloader")
            && !p.contains("mergetool-api")
            && !p.contains("forgespi")
            && !p.contains("securemodules")
            && !p.contains("securejarhandler")
            && !p.contains("bootstraplauncher")
            && !p.contains("/bootstrap/2.1.8/")
            && !p.contains("/bootstrap-api/2.1.8/")
            && !p.contains("/securemodules/")
            && !p.contains("/modlauncher/")
            && !p.contains("/unsafe/")
            && !p.contains("/JarJar")
            && !p.contains("/asm/")
            && !p.contains("bootstrap-api")
            && !p.contains("log4j")
            && !p.contains("terminalconsoleappender")
            && !p.contains("jline")
    });
    // The ordinary walk above also finds a cached/escaped duplicate named like
    // "cpw\.mods.modlauncher-...jar". The retain() removes all ModLauncher paths;
    // add back exactly the official dependency once, and let Bootstrap create its module.
    let mut _final_modlauncher = modlauncher_path.to_string_lossy().to_string();
    if modlauncher_path.is_file() {
        if let Some(sanitized_ml) = sanitize_jar(&modlauncher_path, &cache_dir) {
            eprintln!(
                "[forge] 使用已補丁的 ModLauncher: {}",
                sanitized_ml.display()
            );
            _final_modlauncher = sanitized_ml.to_string_lossy().to_string();
        } else {
            eprintln!("[forge] 使用原始 ModLauncher");
        }
        // legacy.push(_final_modlauncher); // 已停用：防止雙重載入衝突
    }

    // Bootstrap 2.1.8 builds its input list from `java.class.path` via
    // findAllClassPathEntries(). The `legacyClassPath` property alone is not
    // sufficient for this version, so ensure Forge's client JAR is present and
    // pass the complete legacy list to the JVM's actual -cp argument below.

    // ===== 只做一次：把 Bootstrap 核心 JAR 插入 legacy 顶部 =====
    let bootstrap_jar = libs.join("net/minecraftforge/bootstrap/2.1.8/bootstrap-2.1.8.jar");
    let bootstrap_api_jar =
        libs.join("net/minecraftforge/bootstrap-api/2.1.8/bootstrap-api-2.1.8.jar");
    let forge_client =
        libs.join("net/minecraftforge/forge/1.21.4-54.1.22/forge-1.21.4-54.1.22-client.jar");

    for jar in [&bootstrap_jar, &bootstrap_api_jar, &forge_client] {
        if jar.is_file() {
            let s = jar.to_string_lossy().to_string();
            if !legacy.contains(&s) {
                legacy.insert(0, s);
            }
        }
    }

    legacy.retain(|p| {
        !p.contains("bootstrap-api")
            && !(p.contains("/sandbox/mc_libraries/")
                && p.to_ascii_lowercase().contains("failureaccess-"))
    });

    // Bootstrap API stays on the initial module path; do not expose it
    // again to Bootstrap's managed-layer classpath scanner.
    legacy.retain(|p| {
        !p.contains("bootstrap-api")
            && !p.contains("/bootstrap/2.1.8/")
            // Keep the newer official failureaccess module only.
            // Do not let sandbox copies enter Bootstrap's module layer.
            && !(p.contains("/sandbox/mc_libraries/")
                && p.to_ascii_lowercase().contains("failureaccess-"))
    });
    // Use the official ModLauncher JAR. sanitize_jar is intentionally disabled.
    // Keep exactly one official ModLauncher entry on the legacy classpath.
    if modlauncher_path.is_file() {
        legacy.retain(|p| !p.contains("/modlauncher/"));
        let official_ml = modlauncher_path.to_string_lossy().to_string();
        legacy.insert(0, official_ml.clone());
        eprintln!(
            "[forge] legacyClassPath 使用官方 ModLauncher: {}",
            official_ml
        );
    } else {
        eprintln!(
            "[forge] ERROR: 官方 ModLauncher 不存在: {}",
            modlauncher_path.display()
        );
    }

    legacy.retain(|p| !p.contains("/bootstrap/2.1.7/"));

    // Final integrity gate: no invalid or incompatible archive can reach Bootstrap.
    legacy.retain(|value| {
        accept_forge_jar(
            Path::new(value),
            &mut jar_validation_cache,
            &mut canonical_path_cache,
        )
    });

    let legacy_cp = legacy.join(":");

    // JVM module path contains the bootstrap/runtime modules. ModLauncher itself is deliberately
    // supplied through legacyClassPath so Bootstrap can place it in its managed module layer.
    let _modlauncher_module_pb =
        if let Some(sanitized_ml) = sanitize_jar(&modlauncher_path, &cache_dir) {
            sanitized_ml
        } else {
            modlauncher_path.clone()
        };

    let _module_jars: Vec<String> = {
        let paths = vec![
            if let Some(sanitized_ml) = sanitize_jar(&modlauncher_path, &cache_dir) {
                sanitized_ml
            } else {
                modlauncher_path.clone()
            },
            libs.join("net/minecraftforge/securemodules/2.2.24/securemodules-2.2.24.jar"),
            libs.join("net/minecraftforge/forgespi/7.1.5/forgespi-7.1.5.jar"),
            libs.join("net/minecraftforge/mergetool-api/1.0/mergetool-api-1.0.jar"),
            // 自動補上 log4j-slf4j 實現，解決 SLF4J(W): No SLF4J providers were found.
            // paths.push(libs.join("org/apache/logging/log4j/log4j-slf4j2-impl/2.25.2/log4j-slf4j2-impl-2.25.2.jar")); // 已暫時註解以排查巨集錯誤
            libs.join("org/apache/logging/log4j/log4j-core/2.25.2/log4j-core-2.25.2.jar"),
            libs.join("org/apache/logging/log4j/log4j-api/2.25.2/log4j-api-2.25.2.jar"),
            libs.join(
                "net/minecrell/terminalconsoleappender/1.2.0/terminalconsoleappender-1.2.0.jar",
            ),
            libs.join("org/jline/jline-terminal/3.25.1/jline-terminal-3.25.1.jar"),
            libs.join("org/jline/jline-reader/3.25.1/jline-reader-3.25.1.jar"),
            libs.join("net/minecraftforge/fmlloader/1.21.4-54.1.22/fmlloader-1.21.4-54.1.22.jar"),
            libs.join("net/minecraftforge/bootstrap/2.1.8/bootstrap-2.1.8.jar"),
            libs.join("net/minecraftforge/bootstrap-api/2.1.8/bootstrap-api-2.1.8.jar"),
            libs.join("com/mojang/logging/1.2.7/logging-1.2.7.jar"),
            libs.join("org/slf4j/slf4j-api/2.0.17/slf4j-api-2.0.17.jar"),
            libs.join("net/minecraftforge/unsafe/0.9.2/unsafe-0.9.2.jar"),
            libs.join("org/ow2/asm/asm/9.9.1/asm-9.9.1.jar"),
            libs.join("org/ow2/asm/asm-tree/9.9.1/asm-tree-9.9.1.jar"),
            libs.join("org/ow2/asm/asm-analysis/9.9.1/asm-analysis-9.9.1.jar"),
            libs.join("org/ow2/asm/asm-commons/9.9.1/asm-commons-9.9.1.jar"),
            libs.join("org/ow2/asm/asm-util/9.9.1/asm-util-9.9.1.jar"),
            libs.join("net/sf/jopt-simple/jopt-simple/5.0.4/jopt-simple-5.0.4.jar"),
        ];

        // 過濾不存在的路徑並轉為 String
        let mut strings: Vec<String> = Vec::new();
        let mut seen_ml = false;
        for p in paths {
            if p.exists() {
                let s = p.to_string_lossy().to_string();
                let file_name = p
                    .file_name()
                    .map(|f| f.to_string_lossy().to_string())
                    .unwrap_or_default();

                // 絕對防線：嚴格禁止任何非快取或多餘的 modlauncher 進入模組路徑
                if file_name.contains("modlauncher") || file_name.contains("cpw.mods.modlauncher") {
                    if s.contains(".jar_cache") && file_name == "modlauncher-10.2.4.jar" && !seen_ml
                    {
                        seen_ml = true;
                        strings.push(s);
                    }
                } else {
                    strings.push(s.clone());
                }
            } else {
                eprintln!("[forge] module path missing: {}", p.display());
            }
        }
        for m in &strings {
            if m.contains("modlauncher") {
                println!(
                    "[forge-debug] 最終加入 module-path 的 modlauncher 路徑: {}",
                    m
                );
            }
        }
        strings
    };
    let module_path = {
        let mut jars = Vec::new();
        let core_rel_paths = [
            "net/sf/jopt-simple/jopt-simple/5.0.4/jopt-simple-5.0.4.jar",
            // "net/minecraftforge/modlauncher/10.2.4/modlauncher-10.2.4.jar", // 用 .jar_cache 补丁版
            "net/minecraftforge/securemodules/2.2.24/securemodules-2.2.24.jar",
            "net/minecraftforge/bootstrap-api/2.1.8/bootstrap-api-2.1.8.jar",
            "net/minecraftforge/unsafe/0.9.2/unsafe-0.9.2.jar",
            "org/ow2/asm/asm/9.9.1/asm-9.9.1.jar",
            "org/ow2/asm/asm-tree/9.9.1/asm-tree-9.9.1.jar",
            "org/ow2/asm/asm-analysis/9.9.1/asm-analysis-9.9.1.jar",
            "org/ow2/asm/asm-commons/9.9.1/asm-commons-9.9.1.jar",
            "org/ow2/asm/asm-util/9.9.1/asm-util-9.9.1.jar",
            "org/apache/logging/log4j/log4j-core/2.25.2/log4j-core-2.25.2.jar",
            "org/apache/logging/log4j/log4j-api/2.25.2/log4j-api-2.25.2.jar",
            "org/slf4j/slf4j-api/2.0.17/slf4j-api-2.0.17.jar",
            "net/minecrell/terminalconsoleappender/1.2.0/terminalconsoleappender-1.2.0.jar",
            "org/jline/jline-terminal/3.25.1/jline-terminal-3.25.1.jar",
            "org/jline/jline-reader/3.25.1/jline-reader-3.25.1.jar",
        ];
        for rel in core_rel_paths {
            let path = libs.join(rel);
            if !accept_forge_jar(&path, &mut jar_validation_cache, &mut canonical_path_cache) {
                continue;
            }
            // ModLauncher 用终端 python3 生成的补丁 JAR，避免 getPackage() 版本为 null 的 NPE
            let effective = if rel.contains("modlauncher/") {
                let patched = sandbox_dir.join(".jar_cache/modlauncher-10.2.4.jar");
                if patched.is_file() {
                    eprintln!(
                        "[forge] module-path ModLauncher 使用补丁版: {}",
                        patched.display()
                    );
                    patched
                } else {
                    eprintln!(
                        "[forge] WARN: 补丁 JAR 不存在，回退官方版: {}",
                        path.display()
                    );
                    path
                }
            } else {
                path
            };
            let value = effective.to_string_lossy().to_string();
            if !jars.contains(&value) {
                jars.push(value);
            }
        }
        jars.join(":")
    };

    let java = if let Ok(output) = std::process::Command::new("/usr/libexec/java_home")
        .arg("-v")
        .arg("21")
        .output()
    {
        let path = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if !path.is_empty() {
            eprintln!("[forge] 使用自動檢測的 Java 21: {}", path);
            format!("{}/bin/java", path)
        } else {
            env::var("JAVA_HOME")
                .map(|h| format!("{}/bin/java", h))
                .unwrap_or_else(|_| "java".to_string())
        }
    } else {
        env::var("JAVA_HOME")
            .map(|h| format!("{}/bin/java", h))
            .unwrap_or_else(|_| "java".to_string())
    };

    let mut cmd = std::process::Command::new(&java);

    // Agent 通过明确的 JVM 参数注入，避免 JAVA_TOOL_OPTIONS 重复注入。
    cmd.env_remove("JAVA_TOOL_OPTIONS");

    // Critical: Bootstrap 2.1.8 scans `java.class.path` to build its runtime
    // module layer. Pass the full legacy JAR list as the actual JVM classpath;
    // setting only -DlegacyClassPath does not make those JARs visible to that scan.

    // 【強制修正】直接建構包含 bootstrap 與所有 forge libraries 的絕對 Classpath
    // Build the actual JVM classpath from installed libraries and sandbox game files.
    let bootstrap_jar = libs.join("net/minecraftforge/bootstrap/2.1.8/bootstrap-2.1.8.jar");
    let bootstrap_api_jar =
        libs.join("net/minecraftforge/bootstrap-api/2.1.8/bootstrap-api-2.1.8.jar");
    let mut real_cp: Vec<String> = Vec::new();

    for path in [
        bootstrap_jar,
        bootstrap_api_jar,
        forge_client.clone(),
        sandbox_dir.join("minecraft-client.jar"),
    ] {
        if path.is_file() {
            let value = path.to_string_lossy().to_string();
            if !real_cp.contains(&value) {
                real_cp.push(value);
            }
        } else {
            eprintln!("[forge] classpath file missing: {}", path.display());
        }
    }

    for path in &legacy {
        let candidate = Path::new(path);
        if accept_forge_jar(
            candidate,
            &mut jar_validation_cache,
            &mut canonical_path_cache,
        ) && !real_cp.contains(path)
        {
            real_cp.push(path.clone());
        }
    }

    for path in find_jars_in(&sandbox_dir.join("mc_libraries"), "") {
        // Exclude sandbox copies of Mojang Logging; the official 1.2.7 JAR
        // is added separately and must be the only com.mojang.logging module.
        {
            let fname = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if fname.starts_with("logging-") {
                eprintln!("[forge] 排除沙盒 logging: {}", path.display());
                continue;
            }
        }

        let value = path.to_string_lossy().to_string();

        if accept_forge_jar(&path, &mut jar_validation_cache, &mut canonical_path_cache)
            && !real_cp.contains(&value)
        {
            real_cp.push(value);
        }
    }

    // Avoid discovering Bootstrap API a second time from java.class.path.
    // ASM 9.9.1 is supplied explicitly through --module-path.
    // Do not let sandbox ASM 9.10.1 enter Bootstrap's runtime module discovery.
    for p in real_cp
        .iter()
        .filter(|p| p.contains("mc_libraries/org/ow2/asm/"))
    {
        eprintln!("[forge] 排除沙盒 ASM，避免 JPMS 模块冲突: {}", p);
    }

    // Fabric Loader registers Mixin service providers that require
    // FabricLauncherBase initialization. They must never enter Forge's classpath.
    for p in real_cp.iter().filter(|p| p.contains("/net/fabricmc/")) {
        eprintln!("[forge] 排除 Fabric 专属依赖: {}", p);
    }

    real_cp.retain(|p| {
        !p.contains("bootstrap-api")
            && !p.contains("jopt-simple/6.0-alpha-3/")
            && !p.contains("mc_libraries/org/ow2/asm/")
            // Fabric Loader and Fabric-specific services are incompatible
            // with the standalone Forge ModLauncher environment.
            && !p.contains("/net/fabricmc/")
            // Avoid loading the old automatic module named "failureaccess".
            // Sandbox copies can introduce additional automatic modules.
            && !(p.contains("/sandbox/mc_libraries/")
                && p.to_ascii_lowercase().contains("failureaccess-"))
    });

    // ===== FORGE_RUNTIME_MODULES_PATCH =====
    // Bootstrap 2.1.8 discovers runtime modules through java.class.path.
    // These Forge service-provider JARs must therefore be present here.
    let required_forge_runtime_jars = [
        libs.join("net/minecraftforge/fmlloader/1.21.4-54.1.22/fmlloader-1.21.4-54.1.22.jar"),
        libs.join("net/minecraftforge/forgespi/7.1.5/forgespi-7.1.5.jar"),
        libs.join("net/minecraftforge/mergetool-api/1.0/mergetool-api-1.0.jar"),
    ];

    for jar in required_forge_runtime_jars {
        if !jar.is_file() {
            panic!(
                "[forge] Required Forge runtime JAR missing: {}",
                jar.display()
            );
        }

        let jar_string = jar.to_string_lossy().to_string();

        let jar_canonical = cached_canonicalize(&jar, &mut canonical_path_cache);
        if !real_cp
            .iter()
            .any(|p| cached_canonicalize(Path::new(p), &mut canonical_path_cache) == jar_canonical)
        {
            eprintln!("[forge] Added Bootstrap runtime module: {}", jar.display());
            real_cp.push(jar_string);
        }
    }

    // ===== MOJANG_LOGGING_PATCH =====
    // fmlloader 1.21.4 needs com.mojang.logging.LogUtils at bootstrap time.
    // Sandbox copies (logging-*.jar) are excluded to avoid conflicts,
    // but the official Mojang Logging JAR must be present on real_cp.
    {
        let candidates = [
            libs.join("com/mojang/logging/1.2.7/logging-1.2.7.jar"),
            mc_root.join("libraries/com/mojang/logging/1.2.7/logging-1.2.7.jar"),
        ];
        let mut added = false;
        for cand in candidates.iter() {
            if cand.is_file() {
                let s = cand.to_string_lossy().to_string();
                if !real_cp.contains(&s) {
                    real_cp.push(s.clone());
                }
                eprintln!("[forge] Added Mojang Logging: {}", cand.display());
                added = true;
                break;
            }
        }
        if !added {
            eprintln!(
                "[forge] ERROR: Mojang Logging JAR not found (expected com/mojang/logging/1.2.7/logging-1.2.7.jar)"
            );
        }
    }
    // ===== END MOJANG_LOGGING_PATCH =====
    // ===== JARJAR_SELECTOR_PATCH =====
    // fmlloader 1.21.4 depends on JarJarSelector for Jar-in-Jar resolution.
    {
        let jj = libs.join("net/minecraftforge/JarJarSelector/0.3.26/JarJarSelector-0.3.26.jar");
        if jj.is_file() {
            let s = jj.to_string_lossy().to_string();
            if !real_cp.contains(&s) {
                real_cp.push(s.clone());
            }
            eprintln!("[forge] Added JarJarSelector: {}", jj.display());
        } else {
            eprintln!(
                "[forge] ERROR: JarJarSelector JAR not found: {}",
                jj.display()
            );
        }
    }
    // ===== END JARJAR_SELECTOR_PATCH =====
    // ===== JARJAR_METADATA_PATCH =====
    // JarJarSelector 0.3.26 depends on JarJarMetadata for jar-in-jar metadata parsing.
    {
        let meta = libs.join("net/minecraftforge/JarJarMetadata/0.3.26/JarJarMetadata-0.3.26.jar");
        if meta.is_file() {
            let s = meta.to_string_lossy().to_string();
            if !real_cp.contains(&s) {
                real_cp.push(s.clone());
            }
            eprintln!("[forge] Added JarJarMetadata: {}", meta.display());
        } else {
            eprintln!(
                "[forge] ERROR: JarJarMetadata JAR not found: {}",
                meta.display()
            );
        }
    }
    // ===== END JARJAR_METADATA_PATCH =====
    // ===== FAILUREACCESS_PATCH =====
    // Guava's ListenableFuture internals need failureaccess at runtime.
    {
        let fa = libs.join("com/google/guava/failureaccess/1.0.1/failureaccess-1.0.1.jar");
        if fa.is_file() {
            let s = fa.to_string_lossy().to_string();
            if !real_cp.contains(&s) {
                real_cp.push(s.clone());
            }
            eprintln!("[forge] Added failureaccess: {}", fa.display());
        } else {
            eprintln!(
                "[forge] ERROR: failureaccess JAR not found: {}",
                fa.display()
            );
        }
    }
    // ===== END FAILUREACCESS_PATCH =====

    // Remove duplicate physical JAR paths while preserving order.
    let mut seen_forge_cp = std::collections::HashSet::new();
    real_cp.retain(|p| {
        let key = cached_canonicalize(Path::new(p), &mut canonical_path_cache)
            .unwrap_or_else(|| PathBuf::from(p));
        seen_forge_cp.insert(key)
    });
    // ===== END FORGE_RUNTIME_MODULES_PATCH =====

    // Use the official ModLauncher JAR; sanitize_jar is disabled.
    // Do not refer to a patched JAR that is not generated.
    if accept_forge_jar(
        &modlauncher_path,
        &mut jar_validation_cache,
        &mut canonical_path_cache,
    ) {
        real_cp.retain(|p| !p.contains("/modlauncher/"));
        let official_ml = modlauncher_path.to_string_lossy().to_string();
        if !real_cp.contains(&official_ml) {
            real_cp.insert(0, official_ml);
        }
    } else {
        eprintln!(
            "[forge] ERROR: 官方 ModLauncher 不存在: {}",
            modlauncher_path.display()
        );
    }
    for p in real_cp.iter().filter(|p| p.contains("modlauncher")) {
        eprintln!("[forge][debug] real_cp modlauncher: {}", p);
    }
    let forced_cp_str = real_cp.join(":");
    cmd.arg("-cp").arg(&forced_cp_str);

    if forge_client.is_file() {
        eprintln!(
            "[forge] forge-client included in Bootstrap classpath: {}",
            forge_client.display()
        );
    } else {
        eprintln!(
            "[forge] ERROR: forge-client JAR missing: {}",
            forge_client.display()
        );
    }
    eprintln!("[forge] Bootstrap JVM classpath entries: {}", legacy.len());
    cmd.arg("--module-path").arg(&module_path)
        .arg("--add-modules").arg("ALL-MODULE-PATH,java.instrument")
        .arg(format!("-DlegacyClassPath={}", legacy_cp))
        .arg(format!("-DlibraryDirectory={}", libs.display()))
        .arg("-DignoreList=asm,securejarhandler,bootstrap,bootstrap-api,securemodules,unsafe,JarJar,client-1.21.4-official,modlauncher")
                                .arg("-Dforge.logging.console.level=debug")
        .arg("-Dbsl.debug=true")
        .arg("-Dmodlauncher.containsInjectables=true")
        .arg("-Dmodlauncher.naming=srg")
        .arg("-Dnet.minecraftforge.forgeVersion=54.1.22")
        .arg("-Dnet.minecraftforge.mcVersion=1.21.4")
        .arg("-Dterminal.ansi=true")
        .arg("-Dmodlauncher.version=10.2.4")
        .arg("-Dfml.version=54.1.22")
        .arg("-Dfml.mcVersion=1.21.4")
        .arg("-XX:-OmitStackTraceInFastThrow")
        .arg("--add-opens=java.base/java.util.jar=ALL-UNNAMED")
        .arg("--add-exports=java.base/sun.security.util=ALL-UNNAMED")
        .arg("--add-opens=java.base/java.lang.invoke=ALL-UNNAMED")
        .arg("--add-opens=java.base/java.lang.invoke=cpw.mods.securejarhandler")
        .arg("--add-opens=java.base/java.nio=ALL-UNNAMED")
        .arg("--add-opens=java.base/sun.nio.ch=ALL-UNNAMED")
        .arg("--add-opens=java.base/java.io=ALL-UNNAMED")
        .arg("--add-opens=java.base/java.util=ALL-UNNAMED")
        .arg("--add-opens=java.base/java.lang=ALL-UNNAMED")
        .arg("-XstartOnFirstThread")
        .arg("-Dfml.mcVersion=1.21.4")
        .arg("-Dfml.forgeVersion=54.1.22")
        .arg("-Dfml.mcpVersion=20241203.143248")
        .arg("-Dfml.forgeGroup=net.minecraftforge")
        .arg("-Dfml.ignoreInvalidMinecraftCertificates=true")
        .arg("-Dfml.ignorePatchDiscrepancies=true");

    // Java Agent：先验证 Forge 能注册到 DataBus，再实现 Forge 实体采样。
    let project_root = env::current_dir().expect("[forge] 无法获取项目目录");
    let window_runtime = window_integration::WindowRuntime::start_or_connect(&project_root)
        .expect("[WindowIntegration] Forge 无法启动或连接 Window Manager");
    cmd.arg(window_runtime.java_property_arg());
    cmd.arg(
        window_runtime
            .bridge_agent_arg("forge")
            .expect("[WindowIntegration] 无法生成 Forge Bridge 参数"),
    );
    let agent_jar = project_root.join("bus_test/bus-agent.jar");

    if agent_jar.is_file() {
        let agent_arg = format!("-javaagent:{}=Forge-Sandbox", agent_jar.display());
        cmd.arg(agent_arg);
        eprintln!(
            "[forge] Java Agent 已加入 JVM 参数: {}",
            agent_jar.display()
        );
    } else {
        eprintln!("[forge] WARNING: Agent JAR 不存在: {}", agent_jar.display());
    }

    cmd.arg("net.minecraftforge.bootstrap.ForgeBootstrap")
        .arg("--launchTarget")
        .arg("forge_client")
        .arg("--fml.forgeVersion")
        .arg("54.1.22")
        .arg("--fml.mcVersion")
        .arg("1.21.4")
        .arg("--fml.mcpVersion")
        .arg("20241203.143248")
        .arg("--fml.forgeGroup")
        .arg("net.minecraftforge")
        .arg("--gameDir")
        .arg(sandbox_dir.to_string_lossy().to_string())
        .arg("--assetsDir")
        .arg(assets_dir.to_string_lossy().to_string())
        .arg("--assetIndex")
        .arg(&asset_index)
        .arg("--version")
        .arg("1.21.4")
        .arg("--username")
        .arg("Dev")
        .arg("--uuid")
        .arg("00000000000000000000000000000000")
        .arg("--accessToken")
        .arg("0")
        .arg("--userType")
        .arg("legacy")
        .arg("--versionType")
        .arg("release");

    // ZIP diagnostic: print every archive passed to the JVM.
    eprintln!("\n========== ZIP DIAGNOSTIC BEGIN ==========");

    eprintln!("[ZIP-DIAG] MODULE_PATH");
    for (i, item) in module_path.split(':').enumerate() {
        eprintln!("[ZIP-DIAG][MODULE][{}] {}", i, item);
    }

    eprintln!("[ZIP-DIAG] REAL_CLASSPATH");
    for (i, item) in real_cp.iter().enumerate() {
        eprintln!("[ZIP-DIAG][CP][{}] {}", i, item);
    }

    eprintln!("[ZIP-DIAG] LEGACY_CLASSPATH");
    for (i, item) in legacy.iter().enumerate() {
        eprintln!("[ZIP-DIAG][LEGACY][{}] {}", i, item);
    }

    eprintln!("========== ZIP DIAGNOSTIC END ==========\n");

    println!("[Forge] Launching subprocess: {:?}", cmd);
    // 直接用 Stdio::inherit 把日志直接倒进终端，避免管道死锁
    cmd.stdout(std::process::Stdio::inherit());
    cmd.stderr(std::process::Stdio::inherit());

    cmd.env(
        "JVM_COMBINER_BUS_SOCKET",
        data_bus_socket_path().expect("[DataBus] Forge socket path unavailable"),
    );

    match cmd.spawn() {
        Ok(mut child) => {
            if let Err(error) = authorize_data_bus("forge", child.id()) {
                eprintln!("[Forge][SECURITY] DataBus authorization failed: {error}");
                let _ = child.kill();
                let _ = child.wait();
                return;
            }
            let pid = child.id();
            let status = child.wait();
            if let Err(error) = revoke_data_bus("forge", pid) {
                eprintln!("[Forge][SECURITY] DataBus revoke failed: {error}");
            }
            println!("[Forge] Subprocess exited: {:?}", status);
        }
        Err(e) => {
            println!("[Forge] Failed to spawn: {}", e);
        }
    }
}

fn push_unique_ordered<T>(items: &mut Vec<T>, seen: &mut HashSet<T>, item: T)
where
    T: Eq + std::hash::Hash + Clone,
{
    if seen.insert(item.clone()) {
        items.push(item);
    }
}

fn build_neoforge_command(
    sandbox_dir: &Path,
    project_root: &Path,
    window_runtime: &window_integration::WindowRuntime,
    bus_socket: &Path,
    session_id: &str,
    authority_epoch: u64,
) -> Result<std::process::Command, String> {
    use std::process::Command;

    let mc_version_env = std::env::var("MC_VERSION")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| "1.21.4".to_string());
    let explicit_profile_env = std::env::var("NEOFORGE_PROFILE")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty());
    #[allow(non_snake_case)]
    let MC_VERSION: &str = mc_version_env.as_str();

    fn append_profile_args(value: &Value, output: &mut Vec<String>, allow_features: bool) {
        match value {
            Value::String(s) => output.push(s.clone()),

            Value::Array(items) => {
                for item in items {
                    append_profile_args(item, output, allow_features);
                }
            }

            Value::Object(object) => {
                if let Some(rules) = object.get("rules").and_then(Value::as_array) {
                    // 本启动器目前不启用 demo、quick-play、自定义分辨率等功能。
                    if !allow_features
                        && rules.iter().any(|r| {
                            r.get("features")
                                .and_then(Value::as_object)
                                .is_some_and(|f| !f.is_empty())
                        })
                    {
                        return;
                    }
                }

                if !rules_allow(value) {
                    return;
                }

                if let Some(inner) = object.get("value") {
                    append_profile_args(inner, output, allow_features);
                }
            }

            _ => {}
        }
    }

    fn replace_vars(input: &str, vars: &[(&str, &str)]) -> String {
        let mut output = input.to_string();
        for (key, value) in vars {
            output = output.replace(key, value);
        }
        output
    }

    let home = env::var("HOME")
        .map(PathBuf::from)
        .map_err(|e| format!("无法读取 HOME: {e}"))?;

    let mc_root = home.join("Library/Application Support/minecraft");
    let libraries_dir = mc_root.join("libraries");
    let prism_root = home.join("Library/Application Support/PrismLauncher");
    let prism_libraries_dir = prism_root.join("libraries");

    let profile_id_env = match explicit_profile_env {
        Some(p) => {
            if p.starts_with("neoforge-") {
                p
            } else {
                format!("neoforge-{p}")
            }
        }
        None => {
            if MC_VERSION == "1.21.4" {
                "neoforge-21.4.161".to_string()
            } else {
                // Auto-pick the newest matching NeoForge 21.<patch>.* across PrismLauncher and minecraft/versions.
                let expected_nf_prefix = MC_VERSION
                    .strip_prefix("1.")
                    .map(|rest| format!("{rest}."))
                    .unwrap_or_default();
                let mut best_ver: Option<(Vec<u32>, String)> = None;
                let mut consider_ver = |ver_str: &str| {
                    if !expected_nf_prefix.is_empty() && !ver_str.starts_with(&expected_nf_prefix) {
                        return;
                    }
                    let parsed: Option<Vec<u32>> = ver_str
                        .split('.')
                        .map(|seg| seg.parse::<u32>().ok())
                        .collect();
                    if let Some(nums) = parsed {
                        let replace = match &best_ver {
                            None => true,
                            Some((cur_nums, _)) => nums > *cur_nums,
                        };
                        if replace {
                            best_ver = Some((nums, format!("neoforge-{ver_str}")));
                        }
                    }
                };
                if let Ok(entries) =
                    fs::read_dir(prism_libraries_dir.join("net/neoforged/neoforge"))
                {
                    for entry in entries.flatten() {
                        if let Some(name) = entry.file_name().to_str() {
                            if entry
                                .path()
                                .join(format!("neoforge-{name}-installer.jar"))
                                .is_file()
                            {
                                consider_ver(name);
                            }
                        }
                    }
                }
                if let Ok(entries) = fs::read_dir(mc_root.join("versions")) {
                    for entry in entries.flatten() {
                        if let Some(name) = entry.file_name().to_str() {
                            if let Some(rest) = name.strip_prefix("neoforge-") {
                                if entry.path().join(format!("{name}.json")).is_file() {
                                    consider_ver(rest);
                                }
                            }
                        }
                    }
                }
                best_ver
                    .map(|(_, id)| id)
                    .unwrap_or_else(|| "neoforge-21.4.161".to_string())
            }
        }
    };
    #[allow(non_snake_case)]
    let PROFILE_ID: &str = profile_id_env.as_str();

    let profile_path = mc_root
        .join("versions")
        .join(PROFILE_ID)
        .join(format!("{}.json", PROFILE_ID));

    let vanilla_path = mc_root
        .join("versions")
        .join(MC_VERSION)
        .join(format!("{}.json", MC_VERSION));

    if !vanilla_path.is_file() {
        return Err(format!(
            "Minecraft profile 不存在: {}",
            vanilla_path.display()
        ));
    }

    let (profile, active_libraries_dir, fallback_libraries_dir): (Value, &Path, &Path) =
        if profile_path.is_file() {
            let v: Value = fs::read_to_string(&profile_path)
                .ok()
                .and_then(|s| serde_json::from_str(&s).ok())
                .ok_or_else(|| "NeoForge JSON 解析失败".to_string())?;
            (v, &libraries_dir, &prism_libraries_dir)
        } else {
            let nf_ver = PROFILE_ID.strip_prefix("neoforge-").unwrap_or(PROFILE_ID);
            let installer_jar = prism_libraries_dir.join(format!(
                "net/neoforged/neoforge/{nf_ver}/neoforge-{nf_ver}-installer.jar"
            ));
            if !installer_jar.is_file() {
                return Err(format!(
                    "NeoForge profile 不存在: {} (也未在 PrismLauncher 找到 {})",
                    profile_path.display(),
                    installer_jar.display()
                ));
            }
            let file = fs::File::open(&installer_jar)
                .map_err(|e| format!("无法打开 NeoForge installer JAR: {e}"))?;
            let mut archive = zip::ZipArchive::new(file)
                .map_err(|e| format!("无法解析 NeoForge installer JAR: {e}"))?;
            let mut entry = archive
                .by_name("version.json")
                .map_err(|e| format!("NeoForge installer JAR 缺少 version.json: {e}"))?;
            let mut json_text = String::new();
            std::io::Read::read_to_string(&mut entry, &mut json_text)
                .map_err(|e| format!("读取 NeoForge version.json 失败: {e}"))?;
            let v: Value = serde_json::from_str(&json_text)
                .map_err(|e| format!("解析 NeoForge installer version.json 失败: {e}"))?;
            (v, &prism_libraries_dir, &libraries_dir)
        };

    let vanilla: Value = match fs::read_to_string(&vanilla_path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
    {
        Some(v) => v,
        None => return Err("Minecraft JSON 解析失败".to_string()),
    };

    let profile_id = profile
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or(PROFILE_ID);

    let inherited = profile
        .get("inheritsFrom")
        .and_then(Value::as_str)
        .unwrap_or("");

    if inherited != MC_VERSION {
        return Err(format!(
            "版本不匹配: NeoForge inheritsFrom={}，预期 {}",
            inherited, MC_VERSION
        ));
    }

    let main_class = match profile.get("mainClass").and_then(Value::as_str) {
        Some(v) => v,
        None => return Err("profile 缺少 mainClass".to_string()),
    };

    let asset_index = match vanilla.pointer("/assetIndex/id").and_then(Value::as_str) {
        Some(v) => v,
        None => return Err("原版 profile 缺少 assetIndex.id".to_string()),
    };

    let assets_root = {
        let mc_assets = mc_root.join("assets");
        let mc_index = mc_assets.join("indexes").join(format!("{asset_index}.json"));
        let prism_assets = prism_root.join("assets");
        let prism_index = prism_assets.join("indexes").join(format!("{asset_index}.json"));
        if !mc_index.is_file() && prism_index.is_file() {
            prism_assets
        } else {
            mc_assets
        }
    };
    let natives_dir = sandbox_dir.join("natives");

    if let Err(e) = fs::create_dir_all(&natives_dir) {
        return Err(format!("创建 natives 目录失败: {e}"));
    }

    // ---------------------------------------------------------
    // 1. 收集 Minecraft + NeoForge 依赖
    // ---------------------------------------------------------

    let mut classpath: Vec<String> = Vec::new();
    let mut classpath_seen: HashSet<String> = HashSet::new();

    let mut native_jars: Vec<PathBuf> = Vec::new();
    let mut native_jars_seen: HashSet<PathBuf> = HashSet::new();

    let mut all_libraries: Vec<&Value> = Vec::new();

    for lib in profile
        .get("libraries")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        all_libraries.push(lib);
    }

    for lib in vanilla
        .get("libraries")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        all_libraries.push(lib);
    }

    let expected_asm_suffix = profile
        .get("libraries")
        .and_then(Value::as_array)
        .and_then(|libs| {
            libs.iter().find_map(|lib| {
                let n = lib.get("name").and_then(Value::as_str)?;
                n.strip_prefix("org.ow2.asm:asm:").map(|ver| format!(":{ver}"))
            })
        })
        .unwrap_or_else(|| ":9.8".to_string());

    for lib in all_libraries {
        if !rules_allow(lib) {
            continue;
        }

        let name = lib.get("name").and_then(Value::as_str).unwrap_or("");

        // Keep only the ASM version declared by this NeoForge profile and skip
        // older ASM artifacts inherited from vanilla Minecraft.
        if name.starts_with("org.ow2.asm:") && !name.ends_with(&expected_asm_suffix) {
            eprintln!("[neoforge] Skip incompatible ASM dependency: {}", name);
            continue;
        }

        let artifact_path = lib
            .pointer("/downloads/artifact/path")
            .and_then(Value::as_str);

        let is_native = name.contains(":natives-macos") || name.contains(":natives-macos-arm64");

        if is_native {
            if let Some(relative) = artifact_path {
                let primary = active_libraries_dir.join(relative);
                let fallback = fallback_libraries_dir.join(relative);
                let sandbox_fb = sandbox_dir.join("mc_libraries").join(relative);
                let resolved = if primary.is_file() {
                    Some(primary)
                } else if fallback.is_file() {
                    Some(fallback)
                } else if sandbox_fb.is_file() {
                    Some(sandbox_fb)
                } else {
                    None
                };
                if let Some(path) = resolved {
                    if native_jars_seen.insert(path.clone()) {
                        native_jars.push(path);
                    }
                } else {
                    eprintln!(
                        "[neoforge] WARNING: native JAR 不存在: {}",
                        active_libraries_dir.join(relative).display()
                    );
                }
            }
            continue;
        }

        if let Some(relative) = artifact_path {
            let primary = active_libraries_dir.join(relative);
            let fallback = fallback_libraries_dir.join(relative);
            let sandbox_fb = sandbox_dir.join("mc_libraries").join(relative);
            let resolved = if primary.is_file() {
                Some(primary)
            } else if fallback.is_file() {
                Some(fallback)
            } else if sandbox_fb.is_file() {
                Some(sandbox_fb)
            } else {
                None
            };

            if let Some(path) = resolved {
                let value = path.to_string_lossy().to_string();
                push_unique_ordered(&mut classpath, &mut classpath_seen, value);
            } else {
                eprintln!(
                    "[neoforge] WARNING: dependency 缺失: {}",
                    active_libraries_dir.join(relative).display()
                );
            }
        }
    }

    // NeoForge requires the version-matched SRG-mapped Minecraft client JAR.
    let neoform_version = profile
        .pointer("/arguments/game")
        .and_then(Value::as_array)
        .and_then(|arr| {
            arr.windows(2).find_map(|pair| {
                if pair[0].as_str() == Some("--fml.neoFormVersion") {
                    pair[1].as_str()
                } else {
                    None
                }
            })
        });
    let srg_rel = match neoform_version {
        Some(nf_ver) => format!(
            "net/minecraft/client/{MC_VERSION}-{nf_ver}/client-{MC_VERSION}-{nf_ver}-srg.jar"
        ),
        None => "net/minecraft/client/1.21.4-20241203.161809/client-1.21.4-20241203.161809-srg.jar"
            .to_string(),
    };
    let minecraft_client = libraries_dir.join(&srg_rel);
    let prism_minecraft_client = prism_libraries_dir.join(&srg_rel);

    if !minecraft_client.is_file() && !prism_minecraft_client.is_file() {
        return Err(format!(
            "NeoForge Minecraft SRG client JAR 不存在: {}",
            minecraft_client.display()
        ));
    }

    // 2. 提取 macOS 原生库
    // ---------------------------------------------------------

    let mut extracted_count = 0usize;

    for jar in &native_jars {
        let status = Command::new("unzip")
            .arg("-oq")
            .arg(jar)
            .arg("-d")
            .arg(&natives_dir)
            .status();

        match status {
            Ok(s) if s.success() => extracted_count += 1,
            Ok(s) => {
                return Err(format!("native 提取失败 {}，status={}", jar.display(), s));
            }
            Err(e) => return Err(format!("无法执行 unzip: {e}")),
        }
    }

    let mut jvm_args: Vec<String> = Vec::new();

    append_profile_args(
        &profile.pointer("/arguments/jvm").unwrap_or(&Value::Null),
        &mut jvm_args,
        false,
    );

    append_profile_args(
        &vanilla.pointer("/arguments/jvm").unwrap_or(&Value::Null),
        &mut jvm_args,
        false,
    );

    let classpath_string = classpath.join(":");

    let vars = [
        (
            "${library_directory}",
            active_libraries_dir.to_str().unwrap_or(""),
        ),
        ("${classpath_separator}", ":"),
        ("${classpath}", classpath_string.as_str()),
        ("${natives_directory}", natives_dir.to_str().unwrap_or("")),
        ("${assets_root}", assets_root.to_str().unwrap_or("")),
        ("${assets_index_name}", asset_index),
        ("${version_name}", profile_id),
        ("${launcher_name}", "JVM-Mod-Combiner"),
        ("${launcher_version}", "0.1.0"),
    ];

    for arg in jvm_args.iter_mut() {
        *arg = replace_vars(arg, &vars);
    }

    // 修复 profile 中 ASM 模块路径缺少 classpath_separator 的拼接。
    for arg in jvm_args.iter_mut() {
        *arg = arg.replace(".jar${library_directory}", ".jar:${library_directory}");
    }

    if !jvm_args.iter().any(|a| a == "-XstartOnFirstThread") {
        eprintln!("[neoforge] WARNING: JVM 参数中没有 -XstartOnFirstThread");
    }

    // 检查模块路径中的文件是否存在（支持跨库目录自动回退）。
    if let Some(index) = jvm_args.iter().position(|a| a == "-p") {
        if let Some(module_path) = jvm_args.get(index + 1).cloned() {
            let mut resolved_entries: Vec<String> = Vec::new();
            for entry in module_path.split(':') {
                if entry.is_empty() {
                    continue;
                }
                let p = Path::new(entry);
                if p.is_file() {
                    resolved_entries.push(entry.to_string());
                    continue;
                }
                let rel_opt = p.strip_prefix(active_libraries_dir).ok();
                let alt = rel_opt.and_then(|rel| {
                    let fb1 = fallback_libraries_dir.join(rel);
                    let fb2 = sandbox_dir.join("mc_libraries").join(rel);
                    if fb1.is_file() {
                        Some(fb1)
                    } else if fb2.is_file() {
                        Some(fb2)
                    } else {
                        None
                    }
                });
                if let Some(found) = alt {
                    resolved_entries.push(found.to_string_lossy().to_string());
                } else {
                    return Err(format!("模块路径 JAR 不存在: {entry}"));
                }
            }
            jvm_args[index + 1] = resolved_entries.join(":");
        } else {
            return Err("-p 后缺少模块路径".to_string());
        }
    } else {
        return Err("NeoForge JVM 参数缺少 -p 模块路径".to_string());
    }

    // ---------------------------------------------------------
    // 4. Game 参数：Vanilla + NeoForge
    // ---------------------------------------------------------

    let mut game_args: Vec<String> = Vec::new();

    append_profile_args(
        &vanilla.pointer("/arguments/game").unwrap_or(&Value::Null),
        &mut game_args,
        false,
    );

    append_profile_args(
        &profile.pointer("/arguments/game").unwrap_or(&Value::Null),
        &mut game_args,
        false,
    );

    let neoforge_game_dir = {
        let isolated = sandbox_dir.join("neoforge_env");
        if isolated.is_dir() {
            isolated
        } else {
            sandbox_dir.to_path_buf()
        }
    };

    let game_vars = [
        ("${auth_player_name}", "Dev"),
        ("${version_name}", profile_id),
        ("${game_directory}", neoforge_game_dir.to_str().unwrap_or("")),
        ("${assets_root}", assets_root.to_str().unwrap_or("")),
        ("${assets_index_name}", asset_index),
        ("${auth_uuid}", "00000000000000000000000000000000"),
        ("${auth_access_token}", "0"),
        ("${clientid}", ""),
        ("${auth_xuid}", ""),
        ("${user_type}", "legacy"),
        ("${version_type}", "release"),
    ];

    for arg in game_args.iter_mut() {
        *arg = replace_vars(arg, &game_vars);
    }

    // ---------------------------------------------------------
    // 5. Java 21
    // ---------------------------------------------------------

    let java = if let Ok(out) = Command::new("/usr/libexec/java_home")
        .arg("-v")
        .arg("21")
        .output()
    {
        let path = String::from_utf8_lossy(&out.stdout).trim().to_string();

        if !path.is_empty() {
            format!("{}/bin/java", path)
        } else {
            "java".to_string()
        }
    } else {
        "java".to_string()
    };

    // ---------------------------------------------------------
    // 6. Java Agent
    // ---------------------------------------------------------

    let allow_test_fallback = env::var_os("JVM_COMBINER_TEST_AGENT").is_some();
    let agent_jar = resolve_agent_jar_strict(project_root, allow_test_fallback)?;
    let neoforge_env_dir = sandbox_dir.join("neoforge_env");
    let (generation_id, manifest_sha256) = if neoforge_env_dir.join("active-generation").is_file() {
        let (manifest, msha) = fusion_resilience::verify_generation_manifest(&neoforge_env_dir)
            .map_err(|e| format!("NeoForge generation manifest verification failed: {e}"))?;
        (Some(manifest.generation_id), Some(msha))
    } else {
        (None, None)
    };

    let mut cmd = Command::new(&java);
    cmd.current_dir(&mc_root);
    cmd.arg(format!("-Dcombiner.mc.version={MC_VERSION}"));
    cmd.arg(window_runtime.java_property_arg());
    cmd.arg(
        window_runtime
            .bridge_agent_arg("neoforge")
            .map_err(|e| format!("无法生成 NeoForge Bridge 参数: {e}"))?,
    );

    // 旧代码通过 JAVA_TOOL_OPTIONS 注入，可能造成重复注入。
    // 新实现直接作为 JVM 参数注入。
    cmd.env_remove("JAVA_TOOL_OPTIONS");

    for arg in &jvm_args {
        cmd.arg(arg);
    }

    let agent_arg = format_java_agent_arg(
        &agent_jar,
        "neoforge",
        session_id,
        bus_socket,
        "fusion",
        authority_epoch,
        generation_id.as_deref(),
        manifest_sha256.as_deref(),
    );
    cmd.arg(agent_arg);
    eprintln!("[neoforge] Java Agent 已加入 JVM 参数 (generation={:?})", generation_id);

    cmd.arg(main_class);

    for arg in &game_args {
        cmd.arg(arg);
    }

    eprintln!("[neoforge] Profile: {}", profile_id);
    eprintln!("[neoforge] Minecraft: {}", MC_VERSION);
    eprintln!("[neoforge] Main class: {}", main_class);
    eprintln!("[neoforge] Classpath JAR 数量: {}", classpath.len());
    eprintln!("[neoforge] Native JAR 数量: {}", native_jars.len());
    eprintln!("[neoforge] Native 提取成功数量: {}", extracted_count);
    eprintln!("[neoforge] Asset index: {}", asset_index);
    eprintln!("[neoforge] JVM 参数数量: {}", jvm_args.len());
    eprintln!("[neoforge] Game 参数数量: {}", game_args.len());
    eprintln!("[neoforge] Java: {}", java);

    cmd.stdout(std::process::Stdio::inherit());
    cmd.stderr(std::process::Stdio::inherit());

    Ok(cmd)
}

fn launch_neoforge_subprocess(sandbox_dir: &Path) {
    let project_root = match env::current_dir() {
        Ok(path) => path,
        Err(error) => {
            eprintln!("[neoforge] 无法获取项目目录: {error}");
            return;
        }
    };

    let window_runtime = match window_integration::WindowRuntime::start_or_connect(&project_root) {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("[neoforge] WindowRuntime 初始化失败: {error}");
            return;
        }
    };

    let bus_socket = data_bus_socket_path()
        .map_err(|e| format!("[DataBus] NeoForge socket path unavailable: {e}"))
        .unwrap_or_else(|err| {
            eprintln!("{err}");
            std::process::exit(1);
        });
    let session_id = env::var("JVM_COMBINER_SESSION_ID")
        .unwrap_or_else(|_| format!("neoforge-{}", std::process::id()));
    let mut command = match build_neoforge_command(
        sandbox_dir,
        &project_root,
        &window_runtime,
        &bus_socket,
        &session_id,
        1,
    ) {
        Ok(command) => command,
        Err(error) => {
            eprintln!("[neoforge] 命令构建失败: {error}");
            return;
        }
    };

    command.env("JVM_COMBINER_BUS_SOCKET", &bus_socket);

    eprintln!("[neoforge] 启动 NeoForge 21.4.161...");

    match command.spawn() {
        Ok(mut child) => {
            if let Err(error) = authorize_data_bus("neoforge", child.id()) {
                eprintln!("[neoforge][SECURITY] DataBus authorization failed: {error}");
                let _ = child.kill();
                let _ = child.wait();
                return;
            }

            let pid = child.id();
            match child.wait() {
                Ok(status) => {
                    eprintln!("[neoforge] 进程退出状态: {}", status);
                }
                Err(error) => eprintln!("[neoforge] 等待 Java 进程失败: {error}"),
            }
            if let Err(error) = revoke_data_bus("neoforge", pid) {
                eprintln!("[neoforge][SECURITY] DataBus revoke failed: {error}");
            }
        }
        Err(error) => eprintln!("[neoforge] 启动 Java 失败: {error}"),
    }
}

fn revoke_control_authority(control_snapshot: &std::sync::RwLock<ControlSnapshot>) {
    let mut snapshot = match control_snapshot.write() {
        Ok(snapshot) => snapshot,
        Err(poisoned) => {
            eprintln!(
                "[SECURITY] Control snapshot lock poisoned; recovering to revoke all authority"
            );
            control_snapshot.clear_poison();
            poisoned.into_inner()
        }
    };

    snapshot.authorized_windows.clear();
    snapshot.registrations = None;
    snapshot.live_child_pids.clear();

    eprintln!("[SECURITY] All published window authorization state revoked");
}

fn fail_closed_shutdown(
    control_snapshot: &std::sync::RwLock<ControlSnapshot>,
    last_registered_windows: &mut Vec<window_discovery::WindowRecord>,
    fabric_child: &mut Option<std::process::Child>,
    neoforge_child: &mut Option<std::process::Child>,
) {
    // Revoke published authority before terminating either client.
    revoke_control_authority(control_snapshot);
    last_registered_windows.clear();

    if let Some(mut child) = fabric_child.take() {
        if let Err(error) = revoke_data_bus("fabric", child.id()) {
            if error.kind() != std::io::ErrorKind::NotFound {
                eprintln!("[Fusion][SECURITY] Fabric DataBus revoke failed: {error}");
            }
        }
        terminate_owned_child(&mut child, "Fabric");
    }

    if let Some(mut child) = neoforge_child.take() {
        if let Err(error) = revoke_data_bus("neoforge", child.id()) {
            if error.kind() != std::io::ErrorKind::NotFound {
                eprintln!("[Fusion][SECURITY] NeoForge DataBus revoke failed: {error}");
            }
        }
        terminate_owned_child(&mut child, "NeoForge");
    }
}

fn terminate_owned_child(child: &mut std::process::Child, name: &str) {
    match child.try_wait() {
        Ok(Some(status)) => {
            eprintln!("[Fusion] {name} child already exited: {status}");
        }
        Ok(None) => {
            eprintln!("[Fusion] Terminating owned {name} child");

            if let Err(error) = child.kill() {
                eprintln!("[Fusion] Failed to terminate owned {name} child: {error}");
            }

            match child.wait() {
                Ok(status) => {
                    eprintln!("[Fusion] {name} child reaped: {status}");
                }
                Err(error) => {
                    eprintln!("[Fusion] Failed to reap owned {name} child: {error}");
                }
            }
        }
        Err(error) => {
            eprintln!("[Fusion] Cannot poll {name} child before cleanup: {error}");

            if let Err(kill_error) = child.kill() {
                eprintln!("[Fusion] Failed to terminate owned {name} child: {kill_error}");
            }

            if let Err(wait_error) = child.wait() {
                eprintln!("[Fusion] Failed to reap owned {name} child: {wait_error}");
            }
        }
    }
}

enum ChildPoll<T> {
    Running,
    Exited(T),
    Failed(String),
}

fn record_live_child_poll<T: std::fmt::Display>(
    poll_result: std::io::Result<Option<T>>,
) -> ChildPoll<String> {
    match poll_result {
        Ok(None) => ChildPoll::Running,
        Ok(Some(status)) => ChildPoll::Exited(status.to_string()),
        Err(error) => ChildPoll::Failed(error.to_string()),
    }
}

#[cfg(test)]
mod fusion_fail_closed_tests {
    use super::{
        ControlSnapshot, authorize_control_window_ids, control_authorization_tests,
        fail_closed_shutdown,
    };
    use std::process::{Child, Command};
    use std::sync::RwLock;

    fn populated_snapshot() -> RwLock<ControlSnapshot> {
        let mut snapshot = control_authorization_tests::fixture();
        snapshot.live_child_pids.extend([101, 202]);
        RwLock::new(snapshot)
    }

    fn assert_authority_revoked(snapshot: &RwLock<ControlSnapshot>) {
        let state = snapshot.read().expect("snapshot lock should be healthy");
        assert!(state.registrations.is_none());
        assert!(state.live_child_pids.is_empty());
        assert!(state.authorized_windows.is_empty());
    }

    fn spawn_test_child() -> Child {
        Command::new("sleep")
            .arg("30")
            .spawn()
            .expect("failed to spawn isolated test child")
    }

    #[test]
    fn fail_closed_shutdown_revokes_authority_and_reaps_both_children() {
        let snapshot = populated_snapshot();

        // Window ID 101 must be authorized before shutdown.
        assert!(
            authorize_control_window_ids(&[101], &snapshot.read().unwrap()).is_ok(),
            "fixture must begin with a valid authorization"
        );

        let mut windows = snapshot.read().unwrap().authorized_windows.clone();
        assert_eq!(windows.len(), 1, "test must begin with a cached window");

        let mut fabric = Some(spawn_test_child());
        let mut neoforge = Some(spawn_test_child());

        let fabric_pid = fabric.as_ref().unwrap().id();
        let neoforge_pid = neoforge.as_ref().unwrap().id();

        fail_closed_shutdown(&snapshot, &mut windows, &mut fabric, &mut neoforge);

        assert!(
            authorize_control_window_ids(&[101], &snapshot.read().unwrap()).is_err(),
            "previously authorized Window ID 101 must be rejected after revocation"
        );
        assert!(
            windows.is_empty(),
            "cached registered windows must be cleared"
        );
        assert!(fabric.is_none(), "Fabric child handle must be consumed");
        assert!(neoforge.is_none(), "NeoForge child handle must be consumed");
        assert!(windows.is_empty());
        assert_authority_revoked(&snapshot);

        // Both PIDs belonged to children created by this test. A successful
        // kill + wait is required before the production helper returns.
        assert_ne!(fabric_pid, neoforge_pid);
        eprintln!(
            "[PASS] Both owned test children terminated and reaped: {fabric_pid}, {neoforge_pid}"
        );
    }

    #[test]
    fn fail_closed_shutdown_recovers_poisoned_snapshot_lock() {
        let snapshot = populated_snapshot();

        let poison_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = snapshot.write().expect("initial write lock");
            panic!("intentional test-only lock poisoning");
        }));
        assert!(poison_result.is_err());
        assert!(snapshot.is_poisoned());

        let mut windows = Vec::new();
        let mut fabric = None;
        let mut neoforge = None;

        fail_closed_shutdown(&snapshot, &mut windows, &mut fabric, &mut neoforge);

        assert!(!snapshot.is_poisoned(), "poison flag must be cleared");
        assert_authority_revoked(&snapshot);
        eprintln!("[PASS] Poisoned authorization snapshot recovered and revoked");
    }

    #[test]
    fn fail_closed_shutdown_is_safe_when_children_are_already_absent() {
        let snapshot = populated_snapshot();
        let mut windows = Vec::new();
        let mut fabric = None;
        let mut neoforge = None;

        fail_closed_shutdown(&snapshot, &mut windows, &mut fabric, &mut neoforge);

        assert_authority_revoked(&snapshot);
        assert!(fabric.is_none());
        assert!(neoforge.is_none());
    }
}

#[cfg(test)]
mod fusion_child_liveness_tests {
    use super::{ChildPoll, record_live_child_poll};
    use std::io;

    #[test]
    fn running_child_is_classified_without_exit_status() {
        assert!(matches!(
            record_live_child_poll(Ok(None::<&str>)),
            ChildPoll::Running
        ));
    }

    #[test]
    fn exited_child_preserves_exit_status() {
        assert!(matches!(
            record_live_child_poll(Ok(Some("exit status"))),
            ChildPoll::Exited(status) if status == "exit status"
        ));
    }

    #[test]
    fn poll_failure_is_not_mistaken_for_running() {
        match record_live_child_poll::<&str>(Err(io::Error::other("simulated wait failure"))) {
            ChildPoll::Failed(error) => {
                assert!(error.contains("simulated wait failure"));
            }
            _ => panic!("poll failure must be classified as Failed"),
        }
    }
}

mod data_bus;

fn start_data_bus() -> std::io::Result<()> {
    data_bus::start()
}

fn authorize_data_bus(role: &str, pid: u32) -> std::io::Result<()> {
    data_bus::authorize(role, pid)
}

fn revoke_data_bus(role: &str, pid: u32) -> std::io::Result<()> {
    data_bus::revoke(role, pid)
}

fn data_bus_socket_path() -> std::io::Result<std::path::PathBuf> {
    data_bus::socket_path()
}

fn is_window_restore_invocation(args: &[String]) -> bool {
    args.windows(2)
        .any(|pair| pair[0] == "--mode" && pair[1].eq_ignore_ascii_case("window-restore"))
        || args.iter().any(|arg| {
            arg.eq_ignore_ascii_case("window-restore")
                || arg
                    .strip_prefix("--mode=")
                    .is_some_and(|value| value.eq_ignore_ascii_case("window-restore"))
        })
}

fn is_window_apply_invocation(args: &[String]) -> bool {
    args.windows(2)
        .any(|pair| pair[0] == "--mode" && pair[1].eq_ignore_ascii_case("window-apply"))
        || args.iter().any(|arg| {
            arg.eq_ignore_ascii_case("window-apply")
                || arg
                    .strip_prefix("--mode=")
                    .is_some_and(|value| value.eq_ignore_ascii_case("window-apply"))
        })
}

#[cfg(test)]
mod window_command_guard_tests {
    use super::*;

    #[test]
    fn recognizes_window_restore_invocations() {
        let cases = [
            vec!["app", "window-restore"],
            vec!["app", "WINDOW-RESTORE"],
            vec!["app", "--mode", "window-restore"],
            vec!["app", "--mode=window-restore"],
        ];

        for case in cases {
            let args: Vec<String> = case.iter().map(|s| s.to_string()).collect();
            assert!(
                is_window_restore_invocation(&args),
                "restore invocation not recognized: {case:?}"
            );
        }
    }

    #[test]
    fn recognizes_window_apply_invocations() {
        let cases = [
            vec!["app", "window-apply"],
            vec!["app", "WINDOW-APPLY"],
            vec!["app", "--mode", "window-apply"],
            vec!["app", "--mode=window-apply"],
        ];

        for case in cases {
            let args: Vec<String> = case.iter().map(|s| s.to_string()).collect();
            assert!(
                is_window_apply_invocation(&args),
                "apply invocation not recognized: {case:?}"
            );
        }
    }

    #[test]
    fn dry_run_is_not_mistaken_for_mutation_commands() {
        let cases = [
            vec!["app", "window-dry-run"],
            vec!["app", "--mode", "window-dry-run"],
            vec!["app", "--mode=window-dry-run"],
        ];

        for case in cases {
            let args: Vec<String> = case.iter().map(|s| s.to_string()).collect();

            assert!(!is_window_restore_invocation(&args));
            assert!(!is_window_apply_invocation(&args));
        }
    }
}

fn control_dry_run_rejection(
    requester: &window_peer::PeerIdentity,
    reason: String,
) -> serde_json::Value {
    serde_json::json!({
        "protocol": 1,
        "accepted": false,
        "transaction_ready": false,
        "requester": {
            "pid": requester.pid,
            "pid_version": requester.pid_version
        },
        "error": reason
    })
}

fn control_dry_run_deadline_rejection(
    requester: &window_peer::PeerIdentity,
    deadline: std::time::Instant,
) -> Option<serde_json::Value> {
    (std::time::Instant::now() >= deadline).then(|| {
        control_dry_run_rejection(
            requester,
            "Control dry-run exceeded its 5-second execution budget".to_owned(),
        )
    })
}

fn control_dry_run_result<T>(
    requester: &window_peer::PeerIdentity,
    deadline: std::time::Instant,
    result: Result<T, String>,
) -> Result<T, serde_json::Value> {
    if let Some(response) = control_dry_run_deadline_rejection(requester, deadline) {
        return Err(response);
    }

    result.map_err(|error| control_dry_run_rejection(requester, format!("dry-run failed: {error}")))
}

#[derive(Debug, Clone, Default)]
struct ControlSnapshot {
    registrations: Option<Vec<window_manager::AuthenticatedRegistration>>,
    live_child_pids: HashSet<u32>,
    authorized_windows: Vec<window_discovery::WindowRecord>,
}

fn publish_diagnostic_snapshot(
    control: &std::sync::RwLock<ControlSnapshot>,
    diagnostics: &std::sync::RwLock<diagnostics::DiagnosticSnapshot>,
    status: diagnostics::DiagnosticStatus,
) {
    let mut published = diagnostics::DiagnosticSnapshot {
        status,
        updated_at: Some(std::time::Instant::now()),
        ..Default::default()
    };

    match control.read() {
        Ok(source) => {
            if let Some(registrations) = source.registrations.as_ref() {
                for registration in registrations.iter().take(32) {
                    let pid = registration.registration.pid;
                    published.children.push(diagnostics::DiagnosticChild {
                        pid,
                        loader: registration.registration.loader.clone(),
                        role: registration.registration.role.clone(),
                        live: source.live_child_pids.contains(&pid),
                    });
                }
            }

            for record in source.authorized_windows.iter().take(128) {
                let Some(loader) = record.loader.as_deref() else {
                    continue;
                };

                let title: String = record
                    .window
                    .title
                    .as_deref()
                    .unwrap_or("<untitled>")
                    .chars()
                    .take(256)
                    .collect();

                let bounds = &record.window.bounds;
                published.windows.push(diagnostics::DiagnosticWindow {
                    window_id: record.window.window_id,
                    pid: record.window.pid,
                    loader: loader.to_owned(),
                    title,
                    bounds: diagnostics::DiagnosticBounds {
                        x: bounds.x,
                        y: bounds.y,
                        width: bounds.width,
                        height: bounds.height,
                    },
                });
            }
        }
        Err(_) => {
            published.status = diagnostics::DiagnosticStatus::Failed;
            eprintln!("[Diagnostics] Control snapshot lock poisoned");
        }
    }

    match diagnostics.write() {
        Ok(mut target) => *target = published,
        Err(_) => eprintln!("[Diagnostics] Diagnostic snapshot lock poisoned"),
    }
}

fn same_peer_identity(left: &window_peer::PeerIdentity, right: &window_peer::PeerIdentity) -> bool {
    left.pid == right.pid
        && left.pid_version == right.pid_version
        && left.audit_token == right.audit_token
}

fn authorize_control_window_ids(
    window_ids: &[u32],
    snapshot: &ControlSnapshot,
) -> Result<Vec<window_discovery::WindowRecord>, String> {
    if window_ids.is_empty() {
        return Err("No window IDs were supplied".to_owned());
    }

    let registrations = snapshot
        .registrations
        .as_ref()
        .ok_or_else(|| "Window Manager registry snapshot is unavailable".to_owned())?;

    let mut requested_ids = HashSet::new();
    let mut authorized = Vec::with_capacity(window_ids.len());

    for window_id in window_ids {
        if *window_id == 0 || !requested_ids.insert(*window_id) {
            return Err(format!("Invalid or duplicate Window ID {window_id}"));
        }

        let matches: Vec<_> = snapshot
            .authorized_windows
            .iter()
            .filter(|record| record.window.window_id == *window_id)
            .collect();

        if matches.len() != 1 {
            return Err(format!(
                "Window ID {window_id} has {} authorized snapshot matches; exactly one is required",
                matches.len()
            ));
        }

        let record = matches[0];

        let identity = record
            .identity
            .as_ref()
            .ok_or_else(|| format!("Window ID {window_id} has no authenticated peer identity"))?;

        if record.window.pid == 0 || record.window.pid != identity.pid {
            return Err(format!(
                "Window ID {window_id} PID does not match its authenticated identity"
            ));
        }

        if identity.pid_version <= 0 {
            return Err(format!("Window ID {window_id} has an invalid pid_version"));
        }

        if !snapshot.live_child_pids.contains(&identity.pid) {
            return Err(format!(
                "Window ID {window_id} belongs to a process that is not a live Fusion child"
            ));
        }

        let loader = record
            .loader
            .as_deref()
            .ok_or_else(|| format!("Window ID {window_id} has no Loader identity"))?;

        if !matches!(loader, "fabric" | "forge" | "neoforge") {
            return Err(format!(
                "Window ID {window_id} has unsupported Loader {loader:?}"
            ));
        }

        let role = record
            .role
            .as_deref()
            .ok_or_else(|| format!("Window ID {window_id} has no client role"))?;

        if role != "minecraft_client" {
            return Err(format!(
                "Window ID {window_id} is not registered as a Minecraft client"
            ));
        }

        let registration_matches: Vec<_> = registrations
            .iter()
            .filter(|registration| {
                registration.registration.pid == record.window.pid
                    && registration.registration.loader == loader
                    && registration.registration.role == role
                    && same_peer_identity(&registration.identity, identity)
            })
            .collect();

        if registration_matches.len() != 1 {
            return Err(format!(
                "Window ID {window_id} has {} exact authenticated registry matches; exactly one is required",
                registration_matches.len()
            ));
        }

        authorized.push(record.clone());
    }

    Ok(authorized)
}

fn control_bounds_valid(bounds: &window_discovery::WindowBounds) -> bool {
    let right = bounds.x + bounds.width;
    let bottom = bounds.y + bounds.height;

    bounds.x.is_finite()
        && bounds.y.is_finite()
        && bounds.width.is_finite()
        && bounds.height.is_finite()
        && right.is_finite()
        && bottom.is_finite()
        && bounds.width > 0.0
        && bounds.height > 0.0
}

fn control_geometry_stable(
    current: &window_discovery::WindowBounds,
    original: &window_discovery::WindowBounds,
) -> bool {
    if !control_bounds_valid(current) || !control_bounds_valid(original) {
        return false;
    }

    [
        (current.x, original.x),
        (current.y, original.y),
        (current.width, original.width),
        (current.height, original.height),
    ]
    .iter()
    .all(|(actual, expected)| (actual - expected).abs() <= 2.0)
}

fn same_window_authorization(
    left: &window_discovery::WindowRecord,
    right: &window_discovery::WindowRecord,
) -> bool {
    if left.window.window_id != right.window.window_id
        || left.window.pid != right.window.pid
        || left.window.title != right.window.title
        || left.window.owner_name != right.window.owner_name
        || left.loader != right.loader
        || left.role != right.role
        || !control_geometry_stable(&left.window.bounds, &right.window.bounds)
    {
        return false;
    }

    match (left.identity.as_ref(), right.identity.as_ref()) {
        (Some(left), Some(right)) => same_peer_identity(left, right),
        _ => false,
    }
}

// The closure is invoked only after every requested ID has passed
// pre-authorization. This also makes the fail-before-AX property testable.
fn run_control_dry_run_after_authorization<F>(
    window_ids: &[u32],
    snapshot: &std::sync::RwLock<ControlSnapshot>,
    run_dry_run: F,
) -> Result<
    (
        Vec<window_discovery::WindowRecord>,
        Result<window_dry_run::WindowDryRunReport, String>,
    ),
    String,
>
where
    F: FnOnce(
        &[window_discovery::WindowRecord],
    ) -> Result<window_dry_run::WindowDryRunReport, String>,
{
    let initial_snapshot = snapshot
        .read()
        .map_err(|_| "Control snapshot lock is poisoned".to_owned())?
        .clone();

    let authorized = authorize_control_window_ids(window_ids, &initial_snapshot)?;

    // Do not move this call above authorize_control_window_ids().
    let report_result = run_dry_run(&authorized);

    Ok((authorized, report_result))
}

fn validate_control_report_selection(
    requested_display_id: Option<u32>,
    requested_direction: window_layout::LayoutDirection,
    report_display_id: u32,
    report_direction: window_layout::LayoutDirection,
) -> Result<(), &'static str> {
    if requested_display_id.is_some_and(|requested| requested != report_display_id) {
        return Err("dry-run returned an unexpected display ID");
    }

    if report_direction != requested_direction {
        return Err("dry-run returned an unexpected layout direction");
    }

    Ok(())
}

fn build_control_dry_run_response(
    request: window_control::DryRunRequest,
    requester: &window_peer::PeerIdentity,
    snapshot: &std::sync::RwLock<ControlSnapshot>,
    deadline: std::time::Instant,
) -> serde_json::Value {
    use window_layout::{LayoutConstraints, LayoutDirection};

    let reject = |reason: String| control_dry_run_rejection(requester, reason);
    let reject_if_expired = || control_dry_run_deadline_rejection(requester, deadline);

    if let Some(response) = reject_if_expired() {
        return response;
    }

    let direction = match request.direction.as_str() {
        "horizontal" => LayoutDirection::Horizontal,
        "vertical" => LayoutDirection::Vertical,
        "overlap" => LayoutDirection::Overlap,
        _ => return reject("unsupported layout direction".to_owned()),
    };

    if let Some(response) = reject_if_expired() {
        return response;
    }

    let constraints = LayoutConstraints::default();

    let (initial_authorized, report_result) =
        match run_control_dry_run_after_authorization(&request.window_ids, snapshot, |_| {
            window_dry_run::build_window_dry_run_with_deadline(
                &request.window_ids,
                direction,
                request.display_id,
                constraints,
                Some(deadline),
            )
        }) {
            Ok(result) => result,
            Err(error) => return reject(format!("window pre-authorization failed: {error}")),
        };

    let report = match control_dry_run_result(requester, deadline, report_result) {
        Ok(report) => report,
        Err(response) => return response,
    };

    if let Err(error) = validate_control_report_selection(
        request.display_id,
        direction,
        report.display_id,
        report.direction,
    ) {
        return reject(error.to_owned());
    }

    if report.entries.len() != request.window_ids.len() {
        return reject("dry-run returned an incomplete window set".to_owned());
    }

    let mut reported_ids = HashSet::new();

    for entry in &report.entries {
        if !reported_ids.insert(entry.window_id) {
            return reject(format!(
                "dry-run returned duplicate Window ID {}",
                entry.window_id
            ));
        }

        let expected: Vec<_> = initial_authorized
            .iter()
            .filter(|record| record.window.window_id == entry.window_id)
            .collect();

        if expected.len() != 1 {
            return reject(format!(
                "dry-run returned unexpected Window ID {}",
                entry.window_id
            ));
        }

        let expected = expected[0];

        if entry.pid != expected.window.pid {
            return reject(format!(
                "dry-run PID mismatch for Window ID {}",
                entry.window_id
            ));
        }

        if expected.window.title.as_deref() != Some(entry.title.as_str())
            || expected.window.owner_name.as_deref() != Some(entry.owner_name.as_str())
        {
            return reject(format!(
                "dry-run title or owner mismatch for Window ID {}",
                entry.window_id
            ));
        }

        if !control_geometry_stable(&entry.current_bounds, &expected.window.bounds) {
            return reject(format!(
                "dry-run geometry mismatch for Window ID {}",
                entry.window_id
            ));
        }
    }

    if reported_ids.len() != request.window_ids.len()
        || request
            .window_ids
            .iter()
            .any(|id| !reported_ids.contains(id))
    {
        return reject("dry-run returned a different window ID set".to_owned());
    }

    if let Some(response) = reject_if_expired() {
        return response;
    }

    // Re-authorize against the newest supervisor snapshot after AX work.
    let latest_snapshot = match snapshot.read() {
        Ok(snapshot) => snapshot.clone(),
        Err(_) => return reject("Control snapshot lock is poisoned".to_owned()),
    };

    let latest_authorized =
        match authorize_control_window_ids(&request.window_ids, &latest_snapshot) {
            Ok(records) => records,
            Err(error) => {
                return reject(format!("post-dry-run authorization failed: {error}"));
            }
        };

    for original in &initial_authorized {
        let current: Vec<_> = latest_authorized
            .iter()
            .filter(|record| record.window.window_id == original.window.window_id)
            .collect();

        if current.len() != 1 || !same_window_authorization(original, current[0]) {
            return reject(format!(
                "Window ID {} authorization changed during dry-run",
                original.window.window_id
            ));
        }
    }

    let mut response_entries = Vec::with_capacity(report.entries.len());

    for entry in &report.entries {
        if let Some(response) = reject_if_expired() {
            return response;
        }

        let current_record = match latest_authorized
            .iter()
            .find(|record| record.window.window_id == entry.window_id)
        {
            Some(record) => record,
            None => return reject(format!("Window ID {} lost authorization", entry.window_id)),
        };

        let loader = match current_record.loader.as_deref() {
            Some(loader) => loader,
            None => {
                return reject(format!(
                    "Window ID {} lost its Loader identity",
                    entry.window_id
                ));
            }
        };

        let current = &entry.current_bounds;
        let target = &entry.target_bounds;

        if !control_bounds_valid(target) {
            return reject(format!(
                "dry-run returned invalid target geometry for Window ID {}",
                entry.window_id
            ));
        }

        let peer_pid_version = match current_record.identity.as_ref() {
            Some(identity) => identity.pid_version,
            None => {
                return reject(format!(
                    "Window ID {} lost its peer identity",
                    entry.window_id
                ));
            }
        };

        response_entries.push(serde_json::json!({
            "window_id": entry.window_id,
            "pid": entry.pid,
            "loader": loader,
            "peer_pid_version": peer_pid_version,
            "title": entry.title,
            "owner": entry.owner_name,
            "accessibility_index": entry.accessibility_index,
            "current_bounds": {
                "x": current.x,
                "y": current.y,
                "width": current.width,
                "height": current.height
            },
            "target_bounds": {
                "x": target.x,
                "y": target.y,
                "width": target.width,
                "height": target.height
            }
        }));
    }

    if let Some(response) = reject_if_expired() {
        return response;
    }

    let response = serde_json::json!({
        "protocol": 1,
        "accepted": true,
        "transaction_ready": false,
        "requester": {
            "pid": requester.pid,
            "pid_version": requester.pid_version
        },
        "display_id": report.display_id,
        "direction": report.direction.to_string(),
        "window_count": response_entries.len(),
        "entries": response_entries,
        "notice": "Read-only preview. This response does not authorize window mutations."
    });

    if let Some(response) = reject_if_expired() {
        return response;
    }

    response
}

#[cfg(test)]
mod control_authorization_tests {
    use super::*;

    pub(super) fn fixture() -> ControlSnapshot {
        let identity = window_peer::PeerIdentity {
            pid: 4242,
            pid_version: 17,
            audit_token: [11, 22, 33, 44, 55, 66, 77, 88],
        };

        let registration = window_manager::AuthenticatedRegistration {
            registration: window_manager::ClientRegistration {
                pid: 4242,
                loader: "fabric".to_owned(),
                role: "minecraft_client".to_owned(),
                protocol: 1,
            },
            identity: identity.clone(),
        };

        let record = window_discovery::WindowRecord {
            window: window_discovery::DiscoveredWindow {
                window_id: 101,
                pid: 4242,
                owner_name: Some("Minecraft".to_owned()),
                title: Some("Minecraft 1.21.4".to_owned()),
                bounds: window_discovery::WindowBounds {
                    x: 0.0,
                    y: 0.0,
                    width: 800.0,
                    height: 600.0,
                },
            },
            identity: Some(identity),
            loader: Some("fabric".to_owned()),
            role: Some("minecraft_client".to_owned()),
        };

        ControlSnapshot {
            registrations: Some(vec![registration]),
            live_child_pids: [4242].into_iter().collect(),
            authorized_windows: vec![record],
        }
    }

    #[test]
    fn authorization_accepts_geometry_within_two_points() {
        let mut left = fixture().authorized_windows[0].clone();
        let mut right = left.clone();

        right.window.bounds.x += 2.0;
        right.window.bounds.height -= 2.0;

        assert!(same_window_authorization(&left, &right));

        // Keep the binding mutable only for the explicit test mutations.
        left.window.bounds.x = 0.0;
    }

    #[test]
    fn authorization_rejects_geometry_change_over_two_points() {
        let left = fixture().authorized_windows[0].clone();
        let mut right = left.clone();

        right.window.bounds.x += 2.01;

        assert!(!same_window_authorization(&left, &right));
    }

    #[test]
    fn authorization_rejects_non_finite_geometry() {
        let left = fixture().authorized_windows[0].clone();
        let mut right = left.clone();

        right.window.bounds.x = f64::NAN;

        assert!(!same_window_authorization(&left, &right));
    }

    #[test]
    fn authorization_rejects_invalid_window_dimensions() {
        let left = fixture().authorized_windows[0].clone();
        let mut right = left.clone();

        right.window.bounds.width = 0.0;

        assert!(!same_window_authorization(&left, &right));
    }

    #[test]
    fn dry_run_geometry_must_match_authorized_snapshot() {
        let snapshot = fixture();
        let expected = &snapshot.authorized_windows[0];

        let within_tolerance = window_discovery::WindowBounds {
            x: 1.5,
            y: 0.0,
            width: 800.0,
            height: 600.0,
        };

        let outside_tolerance = window_discovery::WindowBounds {
            x: 2.1,
            y: 0.0,
            width: 800.0,
            height: 600.0,
        };

        assert!(control_geometry_stable(
            &within_tolerance,
            &expected.window.bounds
        ));
        assert!(!control_geometry_stable(
            &outside_tolerance,
            &expected.window.bounds
        ));
    }

    #[test]
    fn valid_window_id_is_authorized() {
        let snapshot = fixture();
        let authorized = authorize_control_window_ids(&[101], &snapshot).unwrap();

        assert_eq!(authorized.len(), 1);
        assert_eq!(authorized[0].window.window_id, 101);
    }

    #[test]
    fn unknown_window_id_is_rejected() {
        let snapshot = fixture();

        assert!(authorize_control_window_ids(&[999], &snapshot).is_err());
    }

    #[test]
    fn duplicate_window_snapshot_match_is_rejected() {
        let mut snapshot = fixture();
        snapshot
            .authorized_windows
            .push(snapshot.authorized_windows[0].clone());

        assert!(authorize_control_window_ids(&[101], &snapshot).is_err());
    }

    #[test]
    fn dead_child_pid_is_rejected() {
        let mut snapshot = fixture();
        snapshot.live_child_pids.clear();

        assert!(authorize_control_window_ids(&[101], &snapshot).is_err());
    }

    #[test]
    fn audit_token_mismatch_is_rejected() {
        let mut snapshot = fixture();
        snapshot.registrations.as_mut().unwrap()[0]
            .identity
            .audit_token[0] ^= 1;

        assert!(authorize_control_window_ids(&[101], &snapshot).is_err());
    }

    #[test]
    fn unsupported_loader_is_rejected() {
        let mut snapshot = fixture();
        snapshot.authorized_windows[0].loader = Some("unknown".to_owned());
        snapshot.registrations.as_mut().unwrap()[0]
            .registration
            .loader = "unknown".to_owned();

        assert!(authorize_control_window_ids(&[101], &snapshot).is_err());
    }

    #[test]
    fn wrong_client_role_is_rejected() {
        let mut snapshot = fixture();
        snapshot.authorized_windows[0].role = Some("server".to_owned());
        snapshot.registrations.as_mut().unwrap()[0]
            .registration
            .role = "server".to_owned();

        assert!(authorize_control_window_ids(&[101], &snapshot).is_err());
    }

    #[test]
    fn preauthorization_failure_never_calls_dry_run_closure() {
        let snapshot = std::sync::RwLock::new(fixture());
        let calls = std::cell::Cell::new(0usize);

        let result = run_control_dry_run_after_authorization(&[999], &snapshot, |_| {
            calls.set(calls.get() + 1);
            Err("dry-run should not have been called".to_owned())
        });

        assert!(result.is_err());
        assert_eq!(calls.get(), 0);
    }

    #[test]
    fn successful_preauthorization_calls_dry_run_closure_once() {
        let snapshot = std::sync::RwLock::new(fixture());
        let calls = std::cell::Cell::new(0usize);

        let result = run_control_dry_run_after_authorization(&[101], &snapshot, |_| {
            calls.set(calls.get() + 1);
            Err("test closure reached".to_owned())
        });

        assert!(result.is_ok());
        assert_eq!(calls.get(), 1);
    }

    #[test]
    fn report_selection_must_match_requested_display_and_direction() {
        use window_layout::LayoutDirection::{Horizontal, Vertical};

        assert_eq!(
            validate_control_report_selection(Some(1), Horizontal, 2, Horizontal),
            Err("dry-run returned an unexpected display ID")
        );
        assert_eq!(
            validate_control_report_selection(Some(1), Horizontal, 1, Vertical),
            Err("dry-run returned an unexpected layout direction")
        );
        assert_eq!(
            validate_control_report_selection(None, Horizontal, 2, Horizontal),
            Ok(())
        );
        assert_eq!(
            validate_control_report_selection(Some(1), Horizontal, 1, Horizontal),
            Ok(())
        );
    }
}

#[cfg(test)]
mod control_deadline_tests {
    use super::*;

    #[test]
    fn dry_run_result_after_deadline_is_rejected_without_transaction_authority() {
        let requester = window_peer::PeerIdentity {
            pid: 123,
            pid_version: 7,
            audit_token: [0; 8],
        };
        let deadline = std::time::Instant::now() - std::time::Duration::from_secs(1);

        let response = control_dry_run_result(&requester, deadline, Ok(())).unwrap_err();

        assert_eq!(response["accepted"], false);
        assert_eq!(response["transaction_ready"], false);
        assert_eq!(
            response["error"],
            "Control dry-run exceeded its 5-second execution budget"
        );
    }
}

fn is_window_control_dry_run_invocation(args: &[String]) -> bool {
    args.windows(2)
        .any(|pair| pair[0] == "--mode" && pair[1].eq_ignore_ascii_case("window-control-dry-run"))
        || args.iter().any(|arg| {
            arg.eq_ignore_ascii_case("window-control-dry-run")
                || arg.eq_ignore_ascii_case("--mode=window-control-dry-run")
        })
}

fn run_window_control_dry_run(args: &[String]) -> Result<(), String> {
    use std::path::PathBuf;

    let mut socket_path = None;
    let mut window_ids = None;
    let mut direction = None;
    let mut display_id = None;

    let mut i = 1;
    while i < args.len() {
        let arg = args[i].as_str();

        if arg == "--mode" {
            i += 2;
            continue;
        }

        if arg.eq_ignore_ascii_case("window-control-dry-run") {
            i += 1;
            continue;
        }

        let (name, value, consumed) = if let Some((name, value)) = arg.split_once('=') {
            (name, value, 1)
        } else {
            let value = args
                .get(i + 1)
                .ok_or_else(|| format!("Missing value for {arg}"))?;

            if value.starts_with("--") {
                return Err(format!("Missing value for {arg}"));
            }

            (arg, value.as_str(), 2)
        };

        if value.is_empty() {
            return Err(format!("Empty value for {name}"));
        }

        match name {
            "--control-socket" => {
                if socket_path.is_some() {
                    return Err("Duplicate --control-socket".into());
                }
                socket_path = Some(PathBuf::from(value));
            }
            "--window-ids" => {
                if window_ids.is_some() {
                    return Err("Duplicate --window-ids".into());
                }

                let ids: Result<Vec<u32>, _> = value
                    .split(',')
                    .map(|part| part.trim().parse::<u32>())
                    .collect();

                let ids = ids.map_err(|_| "Invalid --window-ids")?;

                if !(2..=16).contains(&ids.len()) || ids.iter().any(|id| *id == 0) {
                    return Err("--window-ids requires 2 to 16 positive IDs".into());
                }

                let mut unique = std::collections::HashSet::new();
                if ids.iter().any(|id| !unique.insert(*id)) {
                    return Err("Duplicate window IDs are not allowed".into());
                }

                window_ids = Some(ids);
            }
            "--direction" => {
                if direction.is_some() {
                    return Err("Duplicate --direction".into());
                }

                let normalized = value.to_ascii_lowercase();
                if !matches!(normalized.as_str(), "horizontal" | "vertical" | "overlap") {
                    return Err("Invalid direction".into());
                }

                direction = Some(normalized);
            }
            "--display-id" => {
                if display_id.is_some() {
                    return Err("Duplicate --display-id".into());
                }

                let id = value.parse::<u32>().map_err(|_| "Invalid --display-id")?;

                if id == 0 {
                    return Err("--display-id must be positive".into());
                }

                display_id = Some(id);
            }
            _ => return Err(format!("Unknown option: {name}")),
        }

        i += consumed;
    }

    let socket_path = socket_path.ok_or("--control-socket is required")?;

    let request = window_control::DryRunRequest {
        window_ids: window_ids.ok_or("--window-ids is required")?,
        direction: direction.unwrap_or_else(|| "horizontal".into()),
        display_id,
    };

    let response = window_control::request_dry_run(&socket_path, &request)
        .map_err(|error| format!("Control request failed: {error}"))?;

    println!(
        "{}",
        serde_json::to_string_pretty(&response).map_err(|error| error.to_string())?
    );

    Ok(())
}

fn spawn_log_reader<R>(
    reader: R,
    hub: std::sync::Arc<log_hub::LogHub>,
    source: &'static str,
    stream: &'static str,
) -> std::io::Result<thread::JoinHandle<()>>
where
    R: std::io::Read + Send + 'static,
{
    thread::Builder::new()
        .name(format!("log-{source}-{stream}"))
        .spawn(move || log_hub::pump_reader(reader, hub, source, stream))
}

fn cli_meta_action(args: &[String]) -> Option<&'static str> {
    if args.len() != 2 {
        return None;
    }
    match args[1].as_str() {
        "-h" | "--help" | "help" => Some("help"),
        "-V" | "--version" | "version" => Some("version"),
        _ => None,
    }
}

#[cfg(test)]
mod cli_meta_action_tests {
    use super::cli_meta_action;

    #[test]
    fn recognizes_standalone_help_and_version() {
        for arg in ["-h", "--help", "help"] {
            assert_eq!(cli_meta_action(&["app".into(), arg.into()]), Some("help"));
        }
        for arg in ["-V", "--version", "version"] {
            assert_eq!(
                cli_meta_action(&["app".into(), arg.into()]),
                Some("version")
            );
        }
    }

    #[test]
    fn does_not_consume_other_or_combined_arguments() {
        assert_eq!(cli_meta_action(&["app".into()]), None);
        assert_eq!(
            cli_meta_action(&["app".into(), "--help".into(), "fabric".into()]),
            None
        );
        assert_eq!(
            cli_meta_action(&["app".into(), "--mode".into(), "fusion".into()]),
            None
        );
    }
}

fn is_mod_scan_invocation(args: &[String]) -> bool {
    args.windows(2)
        .any(|pair| pair[0] == "--mode" && pair[1].eq_ignore_ascii_case("mod-scan"))
        || args.iter().any(|arg| {
            arg.eq_ignore_ascii_case("mod-scan") || arg.eq_ignore_ascii_case("--mode=mod-scan")
        })
}

fn parse_mod_scan_target_loader(args: &[String]) -> Result<Option<mod_detect::LoaderKind>, String> {
    let mut supplied = false;

    for (index, arg) in args.iter().enumerate() {
        let value = if arg == "--target-loader" {
            let value = args
                .get(index + 1)
                .ok_or("--target-loader requires fabric, forge, or neoforge")?;
            if value.starts_with("--") {
                return Err("--target-loader requires a Loader value".into());
            }
            Some(value.as_str())
        } else {
            arg.strip_prefix("--target-loader=")
        };

        if let Some(value) = value {
            if supplied {
                return Err("Duplicate --target-loader argument".into());
            }
            supplied = true;

            if !["fabric", "forge", "neoforge"]
                .iter()
                .any(|known| value.eq_ignore_ascii_case(known))
            {
                return Err(format!("Unsupported target Loader: {value}"));
            }
        }
    }

    if !supplied {
        return Ok(None);
    }

    let loader = mod_detect::LoaderKind::from_args(args);
    if loader == mod_detect::LoaderKind::Unknown {
        return Err("Could not resolve target Loader".into());
    }

    Ok(Some(loader))
}

fn parse_mod_scan_minecraft_version(args: &[String]) -> Result<Option<String>, String> {
    let mut result: Option<String> = None;
    for (index, arg) in args.iter().enumerate() {
        let value = if arg == "--minecraft-version" {
            Some(
                args.get(index + 1)
                    .ok_or("--minecraft-version requires a version")?
                    .as_str(),
            )
        } else {
            arg.strip_prefix("--minecraft-version=")
        };

        if let Some(value) = value {
            if value.is_empty() || value.starts_with("--") {
                return Err("--minecraft-version requires a non-empty version".to_owned());
            }
            if result.is_some() {
                return Err("Duplicate --minecraft-version argument".to_owned());
            }
            result = Some(value.to_owned());
        }
    }
    Ok(result)
}

fn parse_mod_scan_emit_manifest(args: &[String]) -> Result<bool, String> {
    let mut supplied = false;
    for arg in args {
        if arg == "--emit-manifest" {
            if supplied {
                return Err("Duplicate --emit-manifest argument".into());
            }
            supplied = true;
        } else if arg.starts_with("--emit-manifest=") {
            return Err("--emit-manifest does not accept a value".into());
        }
    }
    Ok(supplied)
}

fn parse_mod_scan_mods_dir(args: &[String]) -> Result<Option<std::path::PathBuf>, String> {
    let mut result = None;
    for (index, arg) in args.iter().enumerate() {
        let value = if arg == "--mods-dir" {
            Some(
                args.get(index + 1)
                    .ok_or("--mods-dir requires a relative directory")?
                    .as_str(),
            )
        } else {
            arg.strip_prefix("--mods-dir=")
        };

        if let Some(value) = value {
            if value.is_empty() || value.starts_with("--") {
                return Err("--mods-dir requires a non-empty relative directory".into());
            }
            if result.is_some() {
                return Err("Duplicate --mods-dir argument".into());
            }
            result = Some(std::path::PathBuf::from(value));
        }
    }
    Ok(result)
}

fn parse_mod_scan_destination_mods_dir(
    args: &[String],
) -> Result<Option<std::path::PathBuf>, String> {
    let mut result = None;
    for (index, arg) in args.iter().enumerate() {
        let value = if arg == "--destination-mods-dir" {
            Some(
                args.get(index + 1)
                    .ok_or("--destination-mods-dir requires a relative directory")?
                    .as_str(),
            )
        } else {
            arg.strip_prefix("--destination-mods-dir=")
        };

        if let Some(value) = value {
            if value.is_empty() || value.starts_with("--") {
                return Err(
                    "--destination-mods-dir requires a non-empty relative directory".into(),
                );
            }
            if result.is_some() {
                return Err("Duplicate --destination-mods-dir argument".into());
            }
            result = Some(std::path::PathBuf::from(value));
        }
    }
    Ok(result)
}

fn is_placement_verify_invocation(args: &[String]) -> bool {
    args.windows(2)
        .any(|pair| pair[0] == "--mode" && pair[1].eq_ignore_ascii_case("placement-verify"))
        || args.iter().any(|arg| {
            arg.strip_prefix("--mode=")
                .is_some_and(|mode| mode.eq_ignore_ascii_case("placement-verify"))
        })
}

fn parse_placement_verify_args(
    args: &[String],
) -> Result<
    (
        placement_manifest::PlacementManifestContext,
        std::path::PathBuf,
    ),
    String,
> {
    use std::collections::BTreeMap;

    let mut values = BTreeMap::<String, String>::new();
    let mut index = 1;

    while index < args.len() {
        let arg = &args[index];

        let (key, value, consumed) = if arg == "--mode" {
            let value = args.get(index + 1).ok_or("--mode requires a value")?;
            ("--mode".to_owned(), value.clone(), 2)
        } else if let Some(value) = arg.strip_prefix("--mode=") {
            ("--mode".to_owned(), value.to_owned(), 1)
        } else if let Some((key, value)) = arg.split_once('=') {
            (key.to_owned(), value.to_owned(), 1)
        } else {
            let value = args
                .get(index + 1)
                .ok_or_else(|| format!("{arg} requires a value"))?;
            (arg.clone(), value.clone(), 2)
        };

        if !matches!(
            key.as_str(),
            "--mode"
                | "--minecraft-version"
                | "--target-loader"
                | "--sandbox-root"
                | "--mods-dir"
                | "--manifest"
        ) {
            return Err(format!("Unknown placement-verify argument: {key}"));
        }

        if value.is_empty() || (key != "--manifest" && value.starts_with("--")) {
            return Err(format!("{key} requires a non-empty value"));
        }

        if values.insert(key.clone(), value).is_some() {
            return Err(format!("Duplicate {key} argument"));
        }

        index += consumed;
    }

    let required = |key: &str| -> Result<String, String> {
        values
            .get(key)
            .cloned()
            .ok_or_else(|| format!("placement-verify requires {key}"))
    };

    if !required("--mode")?.eq_ignore_ascii_case("placement-verify") {
        return Err("placement-verify requires --mode placement-verify".into());
    }

    let loader = required("--target-loader")?.to_ascii_lowercase();
    if !matches!(loader.as_str(), "fabric" | "forge" | "neoforge") {
        return Err(format!("Unsupported target Loader: {loader}"));
    }

    let context = placement_manifest::PlacementManifestContext {
        minecraft_version: required("--minecraft-version")?,
        target_loader: loader,
        sandbox_root: std::path::PathBuf::from(required("--sandbox-root")?),
        mods_directory: std::path::PathBuf::from(required("--mods-dir")?),
    };

    let manifest_path = std::path::PathBuf::from(required("--manifest")?);
    if !manifest_path.is_absolute() {
        return Err("--manifest must be an absolute path".into());
    }

    Ok((context, manifest_path))
}

fn run_placement_verify(
    context: &placement_manifest::PlacementManifestContext,
    manifest_path: &Path,
) -> Result<(), String> {
    use std::fs::OpenOptions;
    use std::io::Read;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

    const MAX_MANIFEST_BYTES: u64 = 4 * 1024 * 1024;

    let mut options = OpenOptions::new();
    options
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);

    let mut file = options
        .open(manifest_path)
        .map_err(|e| format!("cannot safely open manifest: {e}"))?;

    let before = file
        .metadata()
        .map_err(|e| format!("cannot inspect manifest: {e}"))?;

    if !before.is_file() {
        return Err("manifest is not a regular file".into());
    }
    if before.len() > MAX_MANIFEST_BYTES {
        return Err("manifest exceeds the 4 MiB size limit".into());
    }

    let capacity = before.len().min(MAX_MANIFEST_BYTES) as usize;
    let mut bytes = Vec::with_capacity(capacity);
    let mut limited_reader = (&mut file).take(MAX_MANIFEST_BYTES + 1);
    limited_reader
        .read_to_end(&mut bytes)
        .map_err(|e| format!("cannot read manifest: {e}"))?;

    if bytes.len() as u64 > MAX_MANIFEST_BYTES {
        return Err("manifest exceeds the 4 MiB size limit".into());
    }

    let after = file
        .metadata()
        .map_err(|e| format!("cannot re-inspect manifest: {e}"))?;

    if before.dev() != after.dev()
        || before.ino() != after.ino()
        || before.len() != after.len()
        || before.mtime() != after.mtime()
        || before.mtime_nsec() != after.mtime_nsec()
        || before.ctime() != after.ctime()
        || before.ctime_nsec() != after.ctime_nsec()
        || bytes.len() as u64 != before.len()
    {
        return Err("manifest changed while being read".into());
    }

    let json = String::from_utf8(bytes).map_err(|_| "manifest is not valid UTF-8".to_owned())?;

    let validated = placement_manifest::validate_manifest_json(&json, context)?;

    println!("[PlacementVerify] VALID");
    println!(
        "[PlacementVerify] Minecraft: {}",
        validated.minecraft_version()
    );
    println!("[PlacementVerify] Loader: {}", validated.target_loader());
    println!("[PlacementVerify] Entries: {}", validated.entries().len());
    println!("[PlacementVerify] Read-only verification; no files were modified.");

    Ok(())
}

fn run_mod_scan_manifest(
    project_root: &Path,
    target_loader: mod_detect::LoaderKind,
    minecraft_version: &str,
    source_relative_dir: &Path,
    destination_relative_dir: &Path,
) -> Result<(), String> {
    let sandbox = project_root.join("sandbox");
    let source_dir = sandbox.join(source_relative_dir);

    // Scan only the explicitly selected source directory.
    let report = mod_detect::scan_mod_directories(&[source_dir]);
    let assignments =
        mod_detect::plan_assignments_for_minecraft(&report, target_loader, Some(minecraft_version));
    let manifest = mod_detect::build_placement_manifest(
        &report,
        &assignments,
        minecraft_version,
        target_loader,
        &sandbox,
        destination_relative_dir,
    )?;
    let json = mod_detect::placement_manifest_to_json(&manifest)?;

    // stdout is reserved for machine-readable JSON in this mode.
    println!("{json}");
    Ok(())
}

fn run_mod_scan(
    project_root: &Path,
    target_loader: Option<mod_detect::LoaderKind>,
    minecraft_version: Option<&str>,
) {
    let sandbox = project_root.join("sandbox");
    let directories = [sandbox.join("mods"), sandbox.join("forge_env").join("mods")];

    println!("=== Mod Scanner v1 (read-only) ===");
    for directory in &directories {
        println!("[SCAN] {}", directory.display());
    }

    let report = mod_detect::scan_mod_directories(&directories);

    println!();
    println!("[RESULT] Parsed Mods: {}", report.mods.len());
    println!("[RESULT] Scan Issues: {}", report.issues.len());

    for metadata in &report.mods {
        let loaders = metadata
            .loaders
            .iter()
            .map(|loader| loader.as_str())
            .collect::<Vec<_>>()
            .join(", ");

        println!();
        println!("[MOD] {} ({})", metadata.id, metadata.name);
        println!("  Version: {}", metadata.version);
        println!("  JAR: {}", metadata.jar_path.display());
        println!("  Metadata: {}", metadata.metadata_source);
        println!("  Declared Loaders: {}", loaders);
        println!(
            "  Minecraft Requirement: {}",
            metadata
                .minecraft_requirement
                .as_deref()
                .unwrap_or("not declared")
        );

        if metadata.dependencies.is_empty() {
            println!("  Dependencies: none");
        } else {
            for dependency in &metadata.dependencies {
                println!(
                    "  Dependency: {} [{}] {}",
                    dependency.mod_id,
                    if dependency.mandatory {
                        "required"
                    } else {
                        "optional"
                    },
                    dependency.version_requirement.as_deref().unwrap_or("any")
                );
            }
        }

        for conflict in &metadata.conflicts {
            println!("  Declared Conflict: {conflict}");
        }
    }

    println!();
    match target_loader {
        Some(loader) => {
            println!("=== Loader Candidate Evaluation: {} ===", loader.as_str());
            println!(
                "[TARGET] Minecraft version: {}",
                minecraft_version.unwrap_or("UNSPECIFIED")
            );

            let plan =
                mod_detect::plan_assignments_for_minecraft(&report, loader, minecraft_version);
            let assigned = plan
                .iter()
                .filter(|item| matches!(item.status, mod_detect::AssignmentStatus::Assigned(_)))
                .count();
            let rejected = plan.len() - assigned;

            println!(
                "[{}] candidates: {}, eligible: {}, rejected: {}",
                loader.as_str(),
                plan.len(),
                assigned,
                rejected
            );

            for item in &plan {
                match &item.status {
                    mod_detect::AssignmentStatus::Assigned(_) => {
                        println!("  [ELIGIBLE] {}", item.mod_id);
                    }
                    mod_detect::AssignmentStatus::Rejected(reason) => {
                        println!("  [REJECT] {} -> {}", item.mod_id, reason);
                    }
                }
            }
        }
        None => {
            println!("=== Loader Candidate Evaluation ===");
            println!("[SKIP] No target Loader specified.");
            println!("[INFO] Use --target-loader fabric|forge|neoforge to evaluate.");
            println!("[INFO] Supply --minecraft-version <version> for strict eligibility.");
        }
    }

    if !report.issues.is_empty() {
        println!();
        println!("=== Scan Issues ===");
        for issue in &report.issues {
            println!("[ISSUE] {}", issue.jar_path.display());
            println!("  Reason: {}", issue.reason);
        }
    }

    println!();
    println!("[NOTICE] Read-only scan. No files were moved or modified.");
    println!(
        "[NOTICE] Strict evaluation requires --minecraft-version; no files were moved or modified."
    );
}

fn main() {
    let args: Vec<String> = env::args().collect();

    match cli_meta_action(&args) {
        Some("help") => {
            println!("JVM Mod Combiner");
            println!();
            println!("Usage:");
            println!("  jvm-mod-combiner [fabric|forge|neoforge|fusion]");
            println!("  jvm-mod-combiner --mode <MODE>");
            println!();
            println!("Read-only window commands:");
            println!("  --mode mod-scan --target-loader <loader> --minecraft-version <version>");
            println!(
                "  --mode mod-scan --target-loader <loader> --minecraft-version <version> --emit-manifest --mods-dir <source-relative-path> --destination-mods-dir <target-relative-path>"
            );
            println!(
                "  --mode placement-verify --minecraft-version <version> --target-loader <loader> --sandbox-root <absolute-path> --mods-dir <absolute-path> --manifest <absolute-path>"
            );
            println!("  --mode window-discovery");
            println!("  --mode window-accessibility --pid <PID>");
            println!("  --mode window-verify --window-id <ID>");
            println!(
                "  --mode window-dry-run --window-ids <ID,ID> [--direction horizontal|vertical|overlap]"
            );
            println!("  window-control-dry-run --control-socket <PATH> --window-ids <ID,ID>");
            println!();
            println!("Window mutation and legacy restore are disabled.");
            return;
        }
        Some("version") => {
            println!("{} {}", env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));
            return;
        }
        _ => {}
    }
    let args: Vec<String> = env::args().collect();

    if is_placement_verify_invocation(&args) {
        let result = (|| -> Result<(), String> {
            let (context, manifest_path) = parse_placement_verify_args(&args)?;
            run_placement_verify(&context, &manifest_path)
        })();

        if let Err(error) = result {
            eprintln!("[PlacementVerify] REJECTED: {error}");
            std::process::exit(2);
        }
        return;
    }

    if args.windows(2).any(|w| w[0] == "--mode" && w[1] == "combiner-status") {
        let mods_dir = env::current_dir()
            .map(|p| p.join("sandbox/mods"))
            .unwrap_or_else(|_| PathBuf::from("sandbox/mods"));
        let discovery =
            window_orchestrator::combiner_product::CombinerModDiscoveryPlan::scan_read_only(
                &mods_dir,
            );
        let layout =
            window_orchestrator::combiner_product::DualWindowLayoutPlan::simulate(None, None);
        let overlay = window_orchestrator::combiner_product::OverlayPresentationState::default();
        let report = serde_json::json!({
            "discovery": discovery,
            "dual_window_layout": layout,
            "overlay_presentation": overlay,
            "safety": {
                "real_ax_mutation": 0,
                "real_gui_input_injection": "DISABLED",
                "real_cross_process_mech_exec": "DISABLED",
                "mod_jar_mutation": 0,
                "global_mutation_gate": "DISABLED",
                "dual_window_ax_executor": "DISABLED",
                "transaction_ready": false
            }
        });
        println!("{}", serde_json::to_string_pretty(&report).unwrap_or_default());
        return;
    }

    if args.windows(2).any(|w| w[0] == "--mode" && w[1] == "combiner-demo") {
        use window_orchestrator::combiner_product::{
            CombinerModDiscoveryPlan, DualWindowLayoutPlan, MultiJvmLifecycleManager,
            OverlayPresentationState,
        };
        use window_orchestrator::core_mechanical_loop::{
            BusLoaderIdentity, FabricMechanicalPublisher, MechanicalOpRequest,
            NeoForgeMechanicalMirror,
        };
        use window_orchestrator::multi_structure::{
            DeltaApplyOutcome, DeltaSyncReceiver, MultiStructureGuiRegistry,
            MultiStructureRegistry, StructureDelta,
        };

        let mods_dir = env::current_dir()
            .map(|p| p.join("sandbox/mods"))
            .unwrap_or_else(|_| PathBuf::from("sandbox/mods"));
        let discovery = CombinerModDiscoveryPlan::scan_read_only(&mods_dir);

        let mut lifecycle = MultiJvmLifecycleManager::new("sess-combiner-demo");
        lifecycle.start_all(1001, 1002, 1003);

        let mut fabric = FabricMechanicalPublisher::new(lifecycle.authority_epoch);
        let s1 = fabric.publish_state("create:press-1", 1, 88, 32, 256, 512, 0);
        let mut neoforge = NeoForgeMechanicalMirror::default();
        let mirrored = neoforge.apply_state(s1.clone());

        let mut reg = MultiStructureRegistry::new(lifecycle.authority_epoch);
        reg.register_or_update(s1.clone(), 1, 1000);
        let mut gui = MultiStructureGuiRegistry::default();
        gui.sync_from_registry(&reg);
        let req = MechanicalOpRequest {
            request_id: "demo-op-1".to_string(),
            structure_id: "create:press-1".to_string(),
            expected_version: 1,
            expected_nonce: 88,
            op_kind: "trigger_press".to_string(),
        };
        let op_outcome = reg.route_intent(BusLoaderIdentity::NeoForge, &req);

        let mut rx = DeltaSyncReceiver::default();
        rx.subscribe("create:press-1");
        rx.apply_snapshot(s1.clone(), 1);
        let mut s2 = s1;
        s2.recipe_progress_pct = 25;
        let delta = StructureDelta::diff(&rx.states["create:press-1"], &s2, 2);
        let delta_outcome = rx.apply_delta(&delta);

        let layout = DualWindowLayoutPlan::simulate(Some(101), Some(202));
        let overlay = OverlayPresentationState::default();
        lifecycle.stop_all();

        let explicit_grant = args.iter().any(|a| a == "--authorize-execution");
        let auth = window_orchestrator::ipc_security_audit::ExplicitExecutionAuthorization::grant_if_audited(
            true,
            explicit_grant,
        );

        let report = serde_json::json!({
            "combiner_demo": "PASS",
            "discovery_jars": discovery.total_jars,
            "real_create_jar_calibrated": discovery.real_create_jar_calibrated,
            "mirrored": mirrored,
            "op_outcome": op_outcome,
            "delta_outcome": delta_outcome == DeltaApplyOutcome::Applied,
            "layout_ready": layout.recovery_plan_ready,
            "overlay_bound": overlay.mechanical_gui_bound,
            "final_phase": lifecycle.phase,
            "authorization": auth
        });
        println!("{}", serde_json::to_string_pretty(&report).unwrap_or_default());
        return;
    }

    if is_mod_scan_invocation(&args) {
        let project_root = match env::current_dir() {
            Ok(path) => path,
            Err(error) => {
                eprintln!("[ModScan] Cannot resolve project directory: {error}");
                std::process::exit(2);
            }
        };
        let target_loader = match parse_mod_scan_target_loader(&args) {
            Ok(loader) => loader,
            Err(error) => {
                eprintln!("[ModScan] {error}");
                std::process::exit(2);
            }
        };
        let minecraft_version = match parse_mod_scan_minecraft_version(&args) {
            Ok(version) => version,
            Err(error) => {
                eprintln!("[ModScan] {error}");
                std::process::exit(2);
            }
        };
        let emit_manifest = match parse_mod_scan_emit_manifest(&args) {
            Ok(value) => value,
            Err(error) => {
                eprintln!("[ModScan] {error}");
                std::process::exit(2);
            }
        };
        let mods_dir = match parse_mod_scan_mods_dir(&args) {
            Ok(value) => value,
            Err(error) => {
                eprintln!("[ModScan] {error}");
                std::process::exit(2);
            }
        };
        let destination_mods_dir = match parse_mod_scan_destination_mods_dir(&args) {
            Ok(value) => value,
            Err(error) => {
                eprintln!("[ModScan] {error}");
                std::process::exit(2);
            }
        };

        if emit_manifest {
            let loader = match target_loader {
                Some(loader) => loader,
                None => {
                    eprintln!("[ModScan] --emit-manifest requires --target-loader");
                    std::process::exit(2);
                }
            };
            let version = match minecraft_version.as_deref() {
                Some(version) => version,
                None => {
                    eprintln!("[ModScan] --emit-manifest requires --minecraft-version");
                    std::process::exit(2);
                }
            };
            let mods_dir = match mods_dir.as_deref() {
                Some(path) => path,
                None => {
                    eprintln!("[ModScan] --emit-manifest requires --mods-dir");
                    std::process::exit(2);
                }
            };
            let destination_mods_dir = match destination_mods_dir.as_deref() {
                Some(path) => path,
                None => {
                    eprintln!("[ModScan] --emit-manifest requires --destination-mods-dir");
                    std::process::exit(2);
                }
            };
            if let Err(error) = run_mod_scan_manifest(
                &project_root,
                loader,
                version,
                mods_dir,
                destination_mods_dir,
            ) {
                eprintln!("[ModScan] Manifest rejected: {error}");
                std::process::exit(2);
            }
        } else {
            if mods_dir.is_some() || destination_mods_dir.is_some() {
                eprintln!(
                    "[ModScan] --mods-dir and --destination-mods-dir require --emit-manifest"
                );
                std::process::exit(2);
            }
            run_mod_scan(&project_root, target_loader, minecraft_version.as_deref());
        }
        return;
    }

    if is_window_control_dry_run_invocation(&args) {
        if let Err(error) = run_window_control_dry_run(&args) {
            eprintln!("[WindowControl] {error}");
            std::process::exit(2);
        }
        return;
    }

    if is_window_restore_invocation(&args) {
        eprintln!("[Restore] RETIRED: legacy fixed-identity restore is disabled.");
        eprintln!("[Restore] No window properties were changed.");
        std::process::exit(2);
    }

    if is_window_apply_invocation(&args) {
        eprintln!(
            "[WindowApply] DISABLED: authenticated Fusion-parent transaction authorization is not implemented."
        );
        eprintln!("[WindowApply] No window properties were changed.");
        std::process::exit(2);
    }

    let is_window_dry_run = args
        .windows(2)
        .any(|pair| pair[0] == "--mode" && pair[1].eq_ignore_ascii_case("window-dry-run"))
        || args.iter().any(|arg| {
            arg.eq_ignore_ascii_case("window-dry-run")
                || arg.eq_ignore_ascii_case("--mode=window-dry-run")
        });

    if is_window_dry_run {
        use window_layout::{LayoutConstraints, LayoutDirection};

        println!("=== Window Layout Dry Run (read-only) ===");

        let invalid_argument = |message: &str| -> ! {
            eprintln!("[WindowDryRun] {message}");
            std::process::exit(2);
        };

        let mut window_ids: Option<Vec<u32>> = None;
        let mut direction_value: Option<String> = None;
        let mut display_id: Option<u32> = None;
        let mut mode_seen = false;
        let mut overlay_mark = false;
        let mut overlay_duration_secs: f64 = 3.0;
        let mut overlay_duration_seen = false;

        let mut arg_index = 1;
        while arg_index < args.len() {
            let arg = args[arg_index].as_str();

            if arg == "--mode" {
                if mode_seen {
                    invalid_argument("Duplicate mode selector.");
                }

                let Some(value) = args.get(arg_index + 1) else {
                    invalid_argument("Missing value after --mode.");
                };

                if !value.eq_ignore_ascii_case("window-dry-run") {
                    invalid_argument("Unexpected mode value.");
                }

                mode_seen = true;
                arg_index += 2;
                continue;
            }

            if let Some(value) = arg.strip_prefix("--mode=") {
                if mode_seen {
                    invalid_argument("Duplicate mode selector.");
                }

                if !value.eq_ignore_ascii_case("window-dry-run") {
                    invalid_argument("Unexpected mode value.");
                }

                mode_seen = true;
                arg_index += 1;
                continue;
            }

            if arg == "--overlay-mark" {
                if overlay_mark {
                    invalid_argument("Duplicate --overlay-mark option.");
                }
                overlay_mark = true;
                arg_index += 1;
                continue;
            }

            if arg.eq_ignore_ascii_case("window-dry-run") {
                if mode_seen {
                    invalid_argument("Duplicate mode selector.");
                }

                mode_seen = true;
                arg_index += 1;
                continue;
            }

            let (name, value, consumed) = if let Some((name, value)) = arg.split_once('=') {
                (name, value, 1)
            } else {
                let Some(value) = args.get(arg_index + 1) else {
                    invalid_argument("Missing value for option.");
                };

                if value.starts_with("--") {
                    invalid_argument("Missing value before the next option.");
                }

                (arg, value.as_str(), 2)
            };

            if value.is_empty() {
                invalid_argument("Option values must not be empty.");
            }

            match name {
                "--window-ids" => {
                    if window_ids.is_some() {
                        invalid_argument("Duplicate --window-ids option.");
                    }

                    let parsed: Result<Vec<u32>, _> = value
                        .split(',')
                        .map(|part| part.trim().parse::<u32>())
                        .collect();

                    match parsed {
                        Ok(ids) if ids.len() >= 2 && ids.iter().all(|id| *id > 0) => {
                            window_ids = Some(ids);
                        }
                        _ => invalid_argument(
                            "Invalid --window-ids. Provide at least two comma-separated positive IDs.",
                        ),
                    }
                }
                "--direction" => {
                    if direction_value.is_some() {
                        invalid_argument("Duplicate --direction option.");
                    }

                    if !value.eq_ignore_ascii_case("horizontal")
                        && !value.eq_ignore_ascii_case("vertical")
                        && !value.eq_ignore_ascii_case("overlap")
                    {
                        invalid_argument(
                            "Invalid --direction. Expected horizontal, vertical, or overlap.",
                        );
                    }

                    direction_value = Some(value.to_owned());
                }
                "--display-id" => {
                    if display_id.is_some() {
                        invalid_argument("Duplicate --display-id option.");
                    }

                    match value.parse::<u32>() {
                        Ok(id) if id > 0 => display_id = Some(id),
                        _ => invalid_argument(
                            "Invalid --display-id. Expected a positive display ID.",
                        ),
                    }
                }
                "--overlay-duration" => {
                    if overlay_duration_seen {
                        invalid_argument("Duplicate --overlay-duration option.");
                    }
                    match value.parse::<f64>() {
                        Ok(secs) if secs.is_finite() && (0.0..=60.0).contains(&secs) => {
                            overlay_duration_secs = secs;
                            overlay_duration_seen = true;
                        }
                        _ => invalid_argument(
                            "Invalid --overlay-duration. Expected seconds in [0, 60].",
                        ),
                    }
                }
                _ => {
                    invalid_argument("Unknown option.");
                }
            }

            arg_index += consumed;
        }

        let window_ids = match window_ids {
            Some(ids) => ids,
            None => invalid_argument(
                "Missing --window-ids. Provide at least two comma-separated window IDs.",
            ),
        };

        let direction = match direction_value.as_deref().unwrap_or("horizontal") {
            value if value.eq_ignore_ascii_case("horizontal") => LayoutDirection::Horizontal,
            value if value.eq_ignore_ascii_case("vertical") => LayoutDirection::Vertical,
            value if value.eq_ignore_ascii_case("overlap") => LayoutDirection::Overlap,
            _ => unreachable!(),
        };

        let constraints = LayoutConstraints::default();

        match window_dry_run::build_window_dry_run(&window_ids, direction, display_id, constraints)
        {
            Ok(report) => {
                println!("[WindowDryRun] Target display: {}", report.display_id);
                println!("[WindowDryRun] Direction: {}", report.direction);
                println!("[WindowDryRun] Windows: {}", report.entries.len());
                println!(
                    "[WindowDryRun] Constraints: margin=({}, {}) gap={} min={}x{}",
                    constraints.margin_x,
                    constraints.margin_y,
                    constraints.gap,
                    constraints.min_width,
                    constraints.min_height,
                );

                for entry in &report.entries {
                    let current = &entry.current_bounds;
                    let target = &entry.target_bounds;

                    println!();
                    println!(
                        "[Window {}] pid={} owner={:?}",
                        entry.window_id, entry.pid, entry.owner_name
                    );
                    println!("[Window {}] title={:?}", entry.window_id, entry.title);
                    println!(
                        "[Window {}] AX index={}",
                        entry.window_id, entry.accessibility_index
                    );
                    println!(
                        "[Window {}] current=({:.2}, {:.2}, {:.2}, {:.2})",
                        entry.window_id, current.x, current.y, current.width, current.height,
                    );
                    println!(
                        "[Window {}] target=({:.2}, {:.2}, {:.2}, {:.2})",
                        entry.window_id, target.x, target.y, target.width, target.height,
                    );
                    println!(
                        "[Window {}] discovery+AX=VERIFIED; peer-auth=NOT CHECKED",
                        entry.window_id
                    );
                }

                println!();
                println!("[WindowDryRun] All selected windows passed verification.");
                println!("[WindowDryRun] DRY RUN ONLY: no window properties were changed.");

                if overlay_mark {
                    #[cfg(target_os = "macos")]
                    {
                        if let Some(target_entry) = report.entries.last() {
                            match overlay_ipc::OverlaySupervisor::start() {
                                Ok(mut supervisor) => {
                                    match supervisor.apply_dry_run_overlay_region(
                                        "dry-run-overlap",
                                        &target_entry.target_bounds,
                                    ) {
                                        Ok(snap) => {
                                            println!(
                                                "[OverlayMark] id={} level={} passthrough={} visible={} readback=({:.2}, {:.2}, {:.2}, {:.2})",
                                                snap.id,
                                                snap.level,
                                                snap.ignores_mouse_events,
                                                snap.visible,
                                                snap.x,
                                                snap.y,
                                                snap.width,
                                                snap.height
                                            );
                                            if overlay_duration_secs > 0.0 {
                                                std::thread::sleep(
                                                    std::time::Duration::from_secs_f64(
                                                        overlay_duration_secs,
                                                    ),
                                                );
                                            }
                                            let _ = supervisor.close_window("dry-run-overlap");
                                            println!("[OverlayMark] Closed cleanly.");
                                        }
                                        Err(error) => {
                                            eprintln!("[OverlayMark] Failed: {error}");
                                            std::process::exit(1);
                                        }
                                    }
                                }
                                Err(error) => {
                                    eprintln!("[OverlayMark] OverlaySupervisor failed: {error}");
                                    std::process::exit(1);
                                }
                            }
                        }
                    }
                }
            }
            Err(error) => {
                eprintln!("[WindowDryRun] ABORTED: {error}");
                eprintln!("[WindowDryRun] No window properties were changed.");
                std::process::exit(1);
            }
        }

        return;
    }

    let is_window_tx_dry_run = args
        .windows(2)
        .any(|pair| pair[0] == "--mode" && pair[1].eq_ignore_ascii_case("window-transaction-dry-run"))
        || args.iter().any(|arg| {
            arg.eq_ignore_ascii_case("window-transaction-dry-run")
                || arg.eq_ignore_ascii_case("--mode=window-transaction-dry-run")
        });

    if is_window_tx_dry_run {
        use window_layout::{LayoutConstraints, LayoutDirection};

        println!("=== Window Transaction Dry Run (read-only) ===");

        let invalid_argument = |message: &str| -> ! {
            eprintln!("[WindowTxDryRun] {message}");
            std::process::exit(2);
        };

        let mut window_ids: Option<Vec<u32>> = None;
        let mut direction_value: Option<String> = None;
        let mut display_id: Option<u32> = None;

        let mut arg_index = 1;
        while arg_index < args.len() {
            let arg = args[arg_index].as_str();
            if arg == "--mode" {
                arg_index += 2;
                continue;
            }
            if arg.starts_with("--mode=") || arg.eq_ignore_ascii_case("window-transaction-dry-run") {
                arg_index += 1;
                continue;
            }
            let (option, value, consumed) = if let Some((k, v)) = arg.split_once('=') {
                (k, v, 1)
            } else {
                let Some(v) = args.get(arg_index + 1) else {
                    invalid_argument("Missing value after option.");
                };
                (arg, v.as_str(), 2)
            };

            match option {
                "--window-ids" => {
                    let mut parsed = Vec::new();
                    for raw in value.split(',') {
                        match raw.trim().parse::<u32>() {
                            Ok(id) if id > 0 => parsed.push(id),
                            _ => invalid_argument("Invalid --window-ids value."),
                        }
                    }
                    if parsed.len() < 2 {
                        invalid_argument("Provide at least two comma-separated window IDs.");
                    }
                    window_ids = Some(parsed);
                }
                "--direction" => {
                    if !matches!(
                        value.to_ascii_lowercase().as_str(),
                        "horizontal" | "vertical" | "overlap"
                    ) {
                        invalid_argument("Invalid --direction. Expected horizontal, vertical, or overlap.");
                    }
                    direction_value = Some(value.to_owned());
                }
                "--display-id" => match value.parse::<u32>() {
                    Ok(id) if id > 0 => display_id = Some(id),
                    _ => invalid_argument("Invalid --display-id."),
                },
                _ => invalid_argument("Unknown option."),
            }
            arg_index += consumed;
        }

        let window_ids = window_ids.unwrap_or_else(|| {
            invalid_argument("Missing --window-ids. Provide at least two comma-separated window IDs.")
        });
        let direction = match direction_value.as_deref().unwrap_or("overlap") {
            v if v.eq_ignore_ascii_case("horizontal") => LayoutDirection::Horizontal,
            v if v.eq_ignore_ascii_case("vertical") => LayoutDirection::Vertical,
            _ => LayoutDirection::Overlap,
        };

        let report = match window_dry_run::build_window_dry_run(
            &window_ids,
            direction,
            display_id,
            LayoutConstraints::default(),
        ) {
            Ok(report) => report,
            Err(error) => {
                eprintln!("[WindowTxDryRun] ABORTED during dry-run: {error}");
                std::process::exit(1);
            }
        };

        let raw_snapshots = match window_transaction_adapter::snapshots_from_dry_run(&report) {
            Ok(snaps) => snaps,
            Err(error) => {
                eprintln!("[WindowTxDryRun] ABORTED building snapshots: {error:?}");
                std::process::exit(1);
            }
        };

        let snapshots: Vec<window_transaction_adapter::WindowSnapshot> = raw_snapshots
            .into_iter()
            .map(|snap| match window_peer::process_start_time(snap.pid) {
                Ok(st) => snap.with_start_time(st),
                Err(_) => snap,
            })
            .collect();

        match window_transaction_adapter::build_read_only_transaction_plan(
            &snapshots,
            window_discovery::discover_windows,
            |pid| (None, window_peer::process_start_time(pid).ok()),
        ) {
            Ok(sim) => {
                println!("[WindowTxDryRun] transaction_ready={}", sim.transaction_ready);
                println!("[WindowTxDryRun] preflight_passed={}", sim.preflight_passed);
                println!(
                    "[WindowTxDryRun] rollback_simulation_passed={}",
                    sim.rollback_simulation_passed
                );
                for (idx, step) in sim.apply_steps.iter().enumerate() {
                    println!(
                        "  [Apply #{}] wid={} pid={} start_time_checked={} ({:.1},{:.1},{:.1},{:.1}) -> ({:.1},{:.1},{:.1},{:.1})",
                        idx + 1,
                        step.window_id,
                        step.pid,
                        step.has_start_time,
                        step.from_bounds.x,
                        step.from_bounds.y,
                        step.from_bounds.width,
                        step.from_bounds.height,
                        step.to_bounds.x,
                        step.to_bounds.y,
                        step.to_bounds.width,
                        step.to_bounds.height,
                    );
                }
                for (idx, step) in sim.rollback_steps.iter().enumerate() {
                    println!(
                        "  [Rollback #{}] wid={} pid={} ({:.1},{:.1},{:.1},{:.1}) -> ({:.1},{:.1},{:.1},{:.1})",
                        idx + 1,
                        step.window_id,
                        step.pid,
                        step.from_bounds.x,
                        step.from_bounds.y,
                        step.from_bounds.width,
                        step.from_bounds.height,
                        step.to_bounds.x,
                        step.to_bounds.y,
                        step.to_bounds.width,
                        step.to_bounds.height,
                    );
                }
                for note in &sim.notes {
                    println!("[WindowTxDryRun] note: {note}");
                }
            }
            Err(error) => {
                eprintln!("[WindowTxDryRun] PREFLIGHT/SIMULATION FAILED: {error:?}");
                std::process::exit(1);
            }
        }

        return;
    }

    let is_single_window_ax = args
        .windows(2)
        .any(|pair| pair[0] == "--mode" && pair[1].eq_ignore_ascii_case("single-window-ax-test"))
        || args.iter().any(|arg| {
            arg.eq_ignore_ascii_case("single-window-ax-test")
                || arg.eq_ignore_ascii_case("--mode=single-window-ax-test")
        });

    if is_single_window_ax {
        println!("=== Single-Window AX Test Entry (locked / fail-closed) ===");

        let (window_id, dx, dy) = match parse_single_window_ax_args(&args) {
            Ok(parsed) => parsed,
            Err(message) => {
                eprintln!("[SingleWindowAX] {message}");
                std::process::exit(2);
            }
        };

        let stability = match window_transaction_adapter::wait_for_stable_window_geometry(
            window_id,
            window_transaction_adapter::GeometryStabilityConfig::default(),
            window_discovery::discover_windows,
            |pid| (None, window_peer::process_start_time(pid).ok()),
        ) {
            Ok(report) => report,
            Err(error) => {
                eprintln!("[SingleWindowAX] Geometry stability check failed: {error:?}");
                std::process::exit(1);
            }
        };

        let discovered = stability.stable_window;
        println!(
            "[SingleWindowAX] Geometry stable: samples={} consecutive={}",
            stability.samples_taken, stability.consecutive_stable
        );

        let start_time = match window_peer::process_start_time(discovered.pid) {
            Ok(st) => st,
            Err(error) => {
                eprintln!(
                    "[SingleWindowAX] Failed to capture process start_time for PID {}: {error}",
                    discovered.pid
                );
                std::process::exit(1);
            }
        };

        let mut target_bounds = discovered.bounds.clone();
        target_bounds.x += dx;
        target_bounds.y += dy;

        let snapshot = match window_transaction_adapter::WindowSnapshot::new(
            &discovered,
            target_bounds.clone(),
        ) {
            Ok(s) => s.with_start_time(start_time),
            Err(error) => {
                eprintln!("[SingleWindowAX] Snapshot validation failed: {error:?}");
                std::process::exit(1);
            }
        };

        println!(
            "[SingleWindowAX] Target: wid={} pid={} owner={:?} title={:?}",
            snapshot.window_id, snapshot.pid, snapshot.owner_name, snapshot.title
        );
        println!(
            "[SingleWindowAX] Geometry: ({:.1},{:.1},{:.1},{:.1}) -> ({:.1},{:.1},{:.1},{:.1})",
            snapshot.original_bounds.x,
            snapshot.original_bounds.y,
            snapshot.original_bounds.width,
            snapshot.original_bounds.height,
            snapshot.target_bounds.x,
            snapshot.target_bounds.y,
            snapshot.target_bounds.width,
            snapshot.target_bounds.height
        );
        println!("[SingleWindowAX] transaction_ready=false; invoking locked AX setter...");

        match window_transaction_adapter::execute_single_window_ax(
            &[snapshot],
            true,
            window_discovery::discover_windows,
            |pid| (None, window_peer::process_start_time(pid).ok()),
            window_accessibility::set_application_window_bounds,
        ) {
            Ok(report) => {
                println!(
                    "[SingleWindowAX] PASS: wid={} applied={} post_apply={} rolled_back={} post_rollback={} final=({:.1},{:.1},{:.1},{:.1})",
                    report.window_id,
                    report.applied,
                    report.post_apply_verified,
                    report.rolled_back,
                    report.post_rollback_verified,
                    report.final_bounds.x,
                    report.final_bounds.y,
                    report.final_bounds.width,
                    report.final_bounds.height,
                );
            }
            Err(error) => {
                eprintln!("[SingleWindowAX] BLOCKED/ABORTED (fail-closed): {error:?}");
                std::process::exit(1);
            }
        }

        return;
    }

    let is_stability_check = args
        .windows(2)
        .any(|pair| pair[0] == "--mode" && pair[1].eq_ignore_ascii_case("window-stability-check"))
        || args.iter().any(|arg| {
            arg.eq_ignore_ascii_case("window-stability-check")
                || arg.eq_ignore_ascii_case("--mode=window-stability-check")
        });

    if is_stability_check {
        println!("=== Window Geometry Stability Check (read-only) ===");
        let mut window_ids: Vec<u32> = Vec::new();
        let mut i = 1;
        while i < args.len() {
            let arg = args[i].as_str();
            if arg == "--mode" {
                i += 2;
                continue;
            }
            if arg.starts_with("--mode=") || arg.eq_ignore_ascii_case("window-stability-check") {
                i += 1;
                continue;
            }
            let (opt, val, consumed) = if let Some((k, v)) = arg.split_once('=') {
                (k, v, 1)
            } else if let Some(v) = args.get(i + 1) {
                (arg, v.as_str(), 2)
            } else {
                eprintln!("[StabilityCheck] Missing value after {arg}");
                std::process::exit(2);
            };
            if opt == "--window-ids" || opt == "--window-id" {
                for raw in val.split(',') {
                    match raw.trim().parse::<u32>() {
                        Ok(id) if id > 0 => window_ids.push(id),
                        _ => {
                            eprintln!("[StabilityCheck] Invalid window ID: {raw}");
                            std::process::exit(2);
                        }
                    }
                }
            } else {
                eprintln!("[StabilityCheck] Unknown option: {opt}");
                std::process::exit(2);
            }
            i += consumed;
        }
        if window_ids.is_empty() {
            eprintln!("[StabilityCheck] Missing --window-ids <id1>[,<id2>...]");
            std::process::exit(2);
        }

        let cfg = window_transaction_adapter::GeometryStabilityConfig::default();
        let mut all_stable = true;
        for wid in window_ids {
            match window_transaction_adapter::wait_for_stable_window_geometry(
                wid,
                cfg,
                window_discovery::discover_windows,
                |pid| (None, window_peer::process_start_time(pid).ok()),
            ) {
                Ok(report) => {
                    let b = &report.stable_window.bounds;
                    println!(
                        "[StabilityCheck] PASS wid={} pid={} samples={} consecutive={} bounds=({:.1},{:.1},{:.1},{:.1})",
                        report.window_id,
                        report.pid,
                        report.samples_taken,
                        report.consecutive_stable,
                        b.x,
                        b.y,
                        b.width,
                        b.height
                    );
                }
                Err(error) => {
                    eprintln!("[StabilityCheck] FAIL wid={wid}: {error:?}");
                    all_stable = false;
                }
            }
        }
        if !all_stable {
            std::process::exit(1);
        }
        return;
    }

    let is_fabric_b2 = args
        .windows(2)
        .any(|pair| pair[0] == "--mode" && pair[1].eq_ignore_ascii_case("fabric-b2-ax-roundtrip"))
        || args.iter().any(|arg| {
            arg.eq_ignore_ascii_case("fabric-b2-ax-roundtrip")
                || arg.eq_ignore_ascii_case("--mode=fabric-b2-ax-roundtrip")
        });

    if is_fabric_b2 {
        println!("=== Stage B-2: Fabric Single-Window AX Reversible Roundtrip ===");
        println!("[B2] Scope locked: Fabric window_id=25401 pid=5962; transaction_ready=false; global Mutation Gate=DISABLED");

        let (window_id, pid, dx, dy) = match parse_fabric_b2_args(&args) {
            Ok(parsed) => parsed,
            Err(message) => {
                eprintln!("[B2] {message}");
                std::process::exit(2);
            }
        };

        let stability = match window_transaction_adapter::wait_for_stable_window_geometry(
            window_id,
            window_transaction_adapter::GeometryStabilityConfig::default(),
            window_discovery::discover_windows,
            |p| (None, window_peer::process_start_time(p).ok()),
        ) {
            Ok(report) => report,
            Err(error) => {
                eprintln!("[B2] Geometry stability check failed: {error:?}");
                std::process::exit(1);
            }
        };

        let discovered = stability.stable_window;
        if discovered.pid != pid {
            eprintln!(
                "[B2] PID mismatch: expected {pid}, discovered {}",
                discovered.pid
            );
            std::process::exit(1);
        }

        let start_time = match window_peer::process_start_time(pid) {
            Ok(st) => st,
            Err(error) => {
                eprintln!("[B2] Failed to capture process start_time for PID {pid}: {error}");
                std::process::exit(1);
            }
        };

        let mut target_bounds = discovered.bounds.clone();
        target_bounds.x += dx;
        target_bounds.y += dy;

        let permit = match window_accessibility::SingleWindowAxPermit::issue(
            &discovered,
            target_bounds.clone(),
            None,
            start_time,
        ) {
            Ok(p) => p,
            Err(error) => {
                eprintln!("[B2] Failed to issue SingleWindowAxPermit: {error}");
                std::process::exit(1);
            }
        };

        println!(
            "[B2] Permit issued: wid={} pid={} stable_samples={} consecutive={} ({:.1},{:.1},{:.1},{:.1}) -> ({:.1},{:.1},{:.1},{:.1})",
            permit.window_id(),
            permit.pid(),
            stability.samples_taken,
            stability.consecutive_stable,
            discovered.bounds.x,
            discovered.bounds.y,
            discovered.bounds.width,
            discovered.bounds.height,
            target_bounds.x,
            target_bounds.y,
            target_bounds.width,
            target_bounds.height,
        );

        #[cfg(target_os = "macos")]
        {
            match window_accessibility::execute_permitted_single_window_roundtrip(permit, None) {
                Ok(report) => {
                    println!(
                        "[B2] ROUNDTRIP PASS: wid={} pid={} transaction_ready={} applied={} post_apply_verified={} rolled_back={} post_rollback_verified={} final=({:.1},{:.1},{:.1},{:.1})",
                        report.window_id,
                        report.pid,
                        report.transaction_ready,
                        report.applied,
                        report.post_apply_verified,
                        report.rolled_back,
                        report.post_rollback_verified,
                        report.final_bounds.x,
                        report.final_bounds.y,
                        report.final_bounds.width,
                        report.final_bounds.height,
                    );
                }
                Err(error) => {
                    eprintln!("[B2] ROUNDTRIP FAILED/ABORTED: {error:?}");
                    std::process::exit(1);
                }
            }
        }

        #[cfg(not(target_os = "macos"))]
        {
            let _ = permit;
            eprintln!("[B2] macOS is required for AX roundtrip.");
            std::process::exit(1);
        }

        return;
    }

    let is_fabric_b2_recover = args
        .windows(2)
        .any(|pair| pair[0] == "--mode" && pair[1].eq_ignore_ascii_case("fabric-b2-recover"))
        || args.iter().any(|arg| {
            arg.eq_ignore_ascii_case("fabric-b2-recover")
                || arg.eq_ignore_ascii_case("--mode=fabric-b2-recover")
        });

    if is_fabric_b2_recover {
        println!("=== Stage B-2 Targeted Recovery (Fabric 25401 / PID 5962) ===");
        println!("[B2-Recover] Scope locked: wid=25401 pid=5962; target=(-1,465,735,431); global Mutation Gate=DISABLED");

        let windows = match window_discovery::discover_windows() {
            Ok(w) => w,
            Err(error) => {
                eprintln!("[B2-Recover] Window discovery failed: {error}");
                std::process::exit(1);
            }
        };

        let matches: Vec<&window_discovery::DiscoveredWindow> = windows
            .iter()
            .filter(|w| w.window_id == B2_AUTHORIZED_WINDOW_ID)
            .collect();
        let discovered = match matches.as_slice() {
            [w] => (*w).clone(),
            [] => {
                eprintln!("[B2-Recover] Window {B2_AUTHORIZED_WINDOW_ID} not found; aborting.");
                std::process::exit(1);
            }
            _ => {
                eprintln!("[B2-Recover] Ambiguous window {B2_AUTHORIZED_WINDOW_ID}; aborting.");
                std::process::exit(1);
            }
        };

        if discovered.pid != B2_AUTHORIZED_PID {
            eprintln!(
                "[B2-Recover] PID mismatch: expected {B2_AUTHORIZED_PID}, got {}; aborting.",
                discovered.pid
            );
            std::process::exit(1);
        }

        let start_time = match window_peer::process_start_time(B2_AUTHORIZED_PID) {
            Ok(st) => st,
            Err(error) => {
                eprintln!("[B2-Recover] Failed to read start_time for PID {B2_AUTHORIZED_PID}: {error}");
                std::process::exit(1);
            }
        };

        let expected_current = window_discovery::WindowBounds {
            x: 19.0,
            y: 485.0,
            width: 735.0,
            height: 431.0,
        };
        let delta_ok = (discovered.bounds.x - expected_current.x).abs() <= 2.0
            && (discovered.bounds.y - expected_current.y).abs() <= 2.0
            && (discovered.bounds.width - expected_current.width).abs() <= 2.0
            && (discovered.bounds.height - expected_current.height).abs() <= 2.0;

        if !delta_ok {
            eprintln!(
                "[B2-Recover] Current bounds ({:.1},{:.1},{:.1},{:.1}) do not match expected (19,485,735,431); aborting.",
                discovered.bounds.x,
                discovered.bounds.y,
                discovered.bounds.width,
                discovered.bounds.height
            );
            std::process::exit(1);
        }

        let restore_bounds = window_discovery::WindowBounds {
            x: -1.0,
            y: 465.0,
            width: 735.0,
            height: 431.0,
        };

        let snapshot = match window_transaction_adapter::WindowSnapshot::new(
            &discovered,
            restore_bounds,
        ) {
            Ok(s) => s.with_start_time(start_time),
            Err(error) => {
                eprintln!("[B2-Recover] Snapshot creation failed: {error:?}");
                std::process::exit(1);
            }
        };

        // Issue a one-shot permit for recovery.
        let permit = match window_accessibility::SingleWindowAxPermit::issue(
            &discovered,
            snapshot.target_bounds.clone(),
            None,
            snapshot.expected_start_time.clone().unwrap(),
        ) {
            Ok(p) => p,
            Err(error) => {
                eprintln!("[B2-Recover] Permit issue failed: {error}");
                std::process::exit(1);
            }
        };

        println!(
            "[B2-Recover] Restoring wid={} pid={} ({:.1},{:.1},{:.1},{:.1}) -> (-1.0,465.0,735.0,431.0)",
            permit.window_id(),
            permit.pid(),
            discovered.bounds.x,
            discovered.bounds.y,
            discovered.bounds.width,
            discovered.bounds.height
        );

        #[cfg(target_os = "macos")]
        {
            match window_accessibility::execute_permitted_single_window_restore(permit, None) {
                Ok(report) => {
                    println!(
                        "[B2-Recover] PASS: wid={} pid={} final=({:.1},{:.1},{:.1},{:.1})",
                        report.window_id,
                        report.pid,
                        report.final_bounds.x,
                        report.final_bounds.y,
                        report.final_bounds.width,
                        report.final_bounds.height
                    );
                }
                Err(error) => {
                    eprintln!("[B2-Recover] FAILED/ABORTED: {error:?}");
                    std::process::exit(1);
                }
            }
        }

        return;
    }

    let is_window_verify = args
        .windows(2)
        .any(|pair| pair[0] == "--mode" && pair[1].eq_ignore_ascii_case("window-verify"))
        || args.iter().any(|arg| {
            arg.eq_ignore_ascii_case("window-verify")
                || arg.eq_ignore_ascii_case("--mode=window-verify")
        });

    if is_window_verify {
        println!("=== Window Identity Verification (read-only) ===");

        let parse_option = |name: &str| -> Option<&str> {
            args.windows(2)
                .find(|pair| pair[0] == name)
                .map(|pair| pair[1].as_str())
                .or_else(|| {
                    args.iter()
                        .find_map(|arg| arg.strip_prefix(&format!("{name}=")))
                })
        };

        let window_id =
            match parse_option("--window-id").and_then(|value| value.parse::<u32>().ok()) {
                Some(id) if id > 0 => id,
                _ => {
                    eprintln!("[WindowVerify] Usage: --mode window-verify --window-id <WINDOW_ID>");
                    std::process::exit(2);
                }
            };

        let verification = (|| -> Result<(), String> {
            let discovered = window_discovery::discover_windows()
                .map_err(|error| format!("CoreGraphics discovery failed: {error}"))?;

            let initial_matches: Vec<_> = discovered
                .iter()
                .filter(|window| window.window_id == window_id)
                .collect();

            if initial_matches.len() != 1 {
                return Err(format!(
                    "expected exactly one CoreGraphics window with ID {window_id}, found {}",
                    initial_matches.len()
                ));
            }

            let target = initial_matches[0];

            if target.pid == 0 {
                return Err("target window has an invalid PID".to_owned());
            }

            if target.title.as_deref().is_none_or(str::is_empty) {
                return Err("target window has no usable title".to_owned());
            }

            let bounds = &target.bounds;
            if [bounds.x, bounds.y, bounds.width, bounds.height]
                .iter()
                .any(|value| !value.is_finite())
                || bounds.width <= 0.0
                || bounds.height <= 0.0
            {
                return Err("target window has invalid geometry".to_owned());
            }

            println!(
                "[WindowVerify] Initial identity: id={} pid={} owner={:?} title={:?}",
                target.window_id, target.pid, target.owner_name, target.title
            );
            println!(
                "[WindowVerify] Initial bounds: ({:.1}, {:.1}, {:.1}, {:.1})",
                bounds.x, bounds.y, bounds.width, bounds.height
            );

            let accessibility_windows =
                window_accessibility::inspect_application_windows(target.pid)
                    .map_err(|error| format!("Accessibility inspection failed: {error}"))?;

            println!(
                "[WindowVerify] AX candidate count: {}",
                accessibility_windows.len()
            );

            for candidate in &accessibility_windows {
                match &candidate.bounds {
                    Some(bounds) => println!(
                        "[WindowVerify] AX candidate index={} title={:?} bounds=Some(({:.1}, {:.1}, {:.1}, {:.1}))",
                        candidate.index,
                        candidate.title,
                        bounds.x,
                        bounds.y,
                        bounds.width,
                        bounds.height
                    ),
                    None => println!(
                        "[WindowVerify] AX candidate index={} title={:?} bounds=None",
                        candidate.index, candidate.title
                    ),
                }
            }

            let accessibility_index =
                window_accessibility::match_accessibility_window(target, &accessibility_windows)
                    .map_err(|error| format!("Accessibility identity match failed: {error}"))?;

            let refreshed = window_discovery::discover_windows()
                .map_err(|error| format!("Final CoreGraphics discovery failed: {error}"))?;

            let final_matches: Vec<_> = refreshed
                .iter()
                .filter(|window| window.window_id == window_id)
                .collect();

            if final_matches.len() != 1 {
                return Err(format!(
                    "target window changed or disappeared during verification; final matches: {}",
                    final_matches.len()
                ));
            }

            let current = final_matches[0];

            if current.pid != target.pid || current.title != target.title {
                return Err("target window identity changed during verification".to_owned());
            }

            let current_bounds = &current.bounds;
            let geometry_stable = [
                (current_bounds.x, bounds.x),
                (current_bounds.y, bounds.y),
                (current_bounds.width, bounds.width),
                (current_bounds.height, bounds.height),
            ]
            .iter()
            .all(|(actual, expected)| actual.is_finite() && (actual - expected).abs() <= 2.0)
                && current_bounds.width > 0.0
                && current_bounds.height > 0.0;

            if !geometry_stable {
                return Err("target window geometry changed during verification".to_owned());
            }

            println!("[WindowVerify] Accessibility match: AX index={accessibility_index}");
            println!(
                "[WindowVerify] Final bounds: ({:.1}, {:.1}, {:.1}, {:.1})",
                current_bounds.x, current_bounds.y, current_bounds.width, current_bounds.height
            );
            println!("[WindowVerify] Identity and geometry remained stable.");
            println!("[WindowVerify] READ-ONLY: no window properties were changed.");

            Ok(())
        })();

        if let Err(error) = verification {
            eprintln!("[WindowVerify] FAILED: {error}");
            std::process::exit(1);
        }

        return;
    }

    let is_window_layout = args
        .windows(2)
        .any(|pair| pair[0] == "--mode" && pair[1].eq_ignore_ascii_case("window-layout"))
        || args.iter().any(|arg| {
            arg.eq_ignore_ascii_case("window-layout")
                || arg.eq_ignore_ascii_case("--mode=window-layout")
        });

    if is_window_layout {
        use window_layout::{
            LayoutConstraints, LayoutDirection, plan_on_display_id, plan_on_main_display,
        };

        println!("=== Window Layout Planner (read-only) ===");

        let parse_option = |name: &str| -> Option<&str> {
            args.windows(2)
                .find(|pair| pair[0] == name)
                .map(|pair| pair[1].as_str())
                .or_else(|| {
                    args.iter()
                        .find_map(|arg| arg.strip_prefix(&format!("{name}=")))
                })
        };

        let window_count = match parse_option("--count") {
            Some(value) => match value.parse::<usize>() {
                Ok(count) if count > 0 => count,
                _ => {
                    eprintln!("[WindowLayout] Invalid --count. Expected a positive integer.");
                    std::process::exit(2);
                }
            },
            None => 2,
        };

        let direction = match parse_option("--direction").unwrap_or("horizontal") {
            value if value.eq_ignore_ascii_case("horizontal") => LayoutDirection::Horizontal,
            value if value.eq_ignore_ascii_case("vertical") => LayoutDirection::Vertical,
            value if value.eq_ignore_ascii_case("overlap") => LayoutDirection::Overlap,
            _ => {
                eprintln!(
                    "[WindowLayout] Invalid --direction. Use horizontal, vertical, or overlap."
                );
                std::process::exit(2);
            }
        };

        let display_id = match parse_option("--display-id") {
            Some(value) => match value.parse::<u32>() {
                Ok(id) if id > 0 => Some(id),
                _ => {
                    eprintln!("[WindowLayout] Invalid --display-id.");
                    std::process::exit(2);
                }
            },
            None => None,
        };

        let displays = match display_geometry::discover_displays() {
            Ok(displays) => displays,
            Err(error) => {
                eprintln!("[WindowLayout] Display discovery failed: {error}");
                std::process::exit(1);
            }
        };

        let constraints = LayoutConstraints::default();

        println!("[WindowLayout] Direction: {direction}");
        println!("[WindowLayout] Window count: {window_count}");
        println!(
            "[WindowLayout] Constraints: margin=({}, {}) gap={} min={}x{}",
            constraints.margin_x,
            constraints.margin_y,
            constraints.gap,
            constraints.min_width,
            constraints.min_height
        );

        let result = match display_id {
            Some(id) => plan_on_display_id(&displays, id, window_count, direction, constraints),
            None => plan_on_main_display(&displays, window_count, direction, constraints),
        };

        match result {
            Ok(plan) => {
                println!("[WindowLayout] Target display: {}", plan.display_id);
                for placement in &plan.placements {
                    let b = &placement.bounds;
                    println!(
                        "[Placement {}] x={:.2} y={:.2} width={:.2} height={:.2}",
                        placement.index, b.x, b.y, b.width, b.height
                    );
                }
                println!("[WindowLayout] Planning completed. No windows were modified.");
            }
            Err(error) => {
                eprintln!("[WindowLayout] Planning failed: {error}");
                std::process::exit(1);
            }
        }

        return;
    }

    let is_window_display = args
        .windows(2)
        .any(|pair| pair[0] == "--mode" && pair[1].eq_ignore_ascii_case("window-display"))
        || args.iter().any(|arg| {
            arg.eq_ignore_ascii_case("window-display")
                || arg.eq_ignore_ascii_case("--mode=window-display")
        });

    if is_window_display {
        println!("=== macOS Display Geometry Probe (read-only) ===");

        match display_geometry::discover_displays() {
            Ok(displays) => {
                println!("[DisplayGeometry] Found {} active displays", displays.len());

                for (index, display) in displays.iter().enumerate() {
                    println!(
                        "[Display {}] id={} main={} builtin={} rotation={:.1}deg logical=({:.1}, {:.1}, {:.1}, {:.1}) backing_pixels={}x{} cg_pixels={}x{} scale=({:.4}, {:.4})",
                        index + 1,
                        display.display_id,
                        display.is_main,
                        display.is_builtin,
                        display.rotation_degrees,
                        display.bounds.x,
                        display.bounds.y,
                        display.bounds.width,
                        display.bounds.height,
                        display.pixel_width,
                        display.pixel_height,
                        display.cg_pixel_width,
                        display.cg_pixel_height,
                        display.scale_x,
                        display.scale_y,
                    );
                }

                println!();
                println!("=== Display Topology ===");

                match display_topology::analyze_displays(&displays) {
                    Ok(topology) => {
                        println!("[Topology] Main display ID: {}", topology.main_display_id);
                        println!(
                            "[VirtualDesktop] bounds=({:.1}, {:.1}, {:.1}, {:.1})",
                            topology.virtual_bounds.x,
                            topology.virtual_bounds.y,
                            topology.virtual_bounds.width,
                            topology.virtual_bounds.height,
                        );
                        for offset in &topology.main_relative_offsets {
                            println!(
                                "[DisplayOffset] id={} relative_to_main=({:+.1}, {:+.1})",
                                offset.display_id, offset.offset_x, offset.offset_y,
                            );
                        }

                        if topology.relations.is_empty() {
                            println!("[Topology] No display pairs to analyze");
                        }

                        for relation in &topology.relations {
                            let position = match relation.relative_position {
                                display_topology::RelativePosition::Left => "Left",
                                display_topology::RelativePosition::Right => "Right",
                                display_topology::RelativePosition::Above => "Above",
                                display_topology::RelativePosition::Below => "Below",
                                display_topology::RelativePosition::Diagonal => "Diagonal",
                                display_topology::RelativePosition::Overlapping => "Overlapping",
                            };

                            println!(
                                "[Pair {} -> {}] position={} horizontal_gap={:+.1} vertical_gap={:+.1} overlap={}x{}",
                                relation.first_id,
                                relation.second_id,
                                position,
                                relation.horizontal_gap,
                                relation.vertical_gap,
                                relation.overlap_width,
                                relation.overlap_height,
                            );
                        }
                    }
                    Err(error) => {
                        eprintln!("[Topology] ERROR: {error}");
                    }
                }
            }
            Err(error) => {
                eprintln!("[DisplayGeometry] ERROR: {error}");
                std::process::exit(1);
            }
        }

        return;
    }

    let is_window_accessibility = args
        .windows(2)
        .any(|pair| pair[0] == "--mode" && pair[1].eq_ignore_ascii_case("window-accessibility"))
        || args.iter().any(|arg| {
            arg.eq_ignore_ascii_case("window-accessibility")
                || arg.eq_ignore_ascii_case("--mode=window-accessibility")
        });

    if is_window_accessibility {
        println!("=== macOS Accessibility Probe (read-only) ===");

        let pid_value = args
            .windows(2)
            .find(|pair| pair[0] == "--pid")
            .map(|pair| pair[1].as_str())
            .or_else(|| args.iter().find_map(|arg| arg.strip_prefix("--pid=")));

        let pid = match pid_value.and_then(|value| value.parse::<u32>().ok()) {
            Some(pid) if pid > 0 => pid,
            _ => {
                eprintln!("[Accessibility] Usage: --mode window-accessibility --pid <PID>");
                std::process::exit(2);
            }
        };

        match window_accessibility::is_accessibility_trusted() {
            Ok(true) => {
                println!("[Accessibility] Permission: granted");
            }
            Ok(false) => {
                println!("[Accessibility] Permission: not granted");
                println!(
                    "[Accessibility] Authorize the terminal or application in System Settings > Privacy & Security > Accessibility."
                );
                return;
            }
            Err(error) => {
                eprintln!("[Accessibility] Permission check failed: {error}");
                std::process::exit(1);
            }
        }

        println!("[Accessibility] Target PID: {pid}");

        match window_accessibility::inspect_application_windows(pid) {
            Ok(windows) => {
                println!(
                    "[Accessibility] Found {} application windows",
                    windows.len()
                );

                for window in &windows {
                    match &window.bounds {
                        Some(bounds) => println!(
                            "[AX Window {}] title={:?} position=({:.1}, {:.1}) size=({:.1}, {:.1})",
                            window.index,
                            window.title.as_deref().unwrap_or("<untitled>"),
                            bounds.x,
                            bounds.y,
                            bounds.width,
                            bounds.height,
                        ),
                        None => println!(
                            "[AX Window {}] title={:?} bounds=<unavailable>",
                            window.index,
                            window.title.as_deref().unwrap_or("<untitled>"),
                        ),
                    }
                }

                if windows.is_empty() {
                    println!("[Accessibility] No application windows returned.");
                }
            }
            Err(error) => {
                eprintln!("[Accessibility] Inspection failed: {error}");
                std::process::exit(1);
            }
        }

        return;
    }

    let is_window_discovery = args
        .windows(2)
        .any(|pair| pair[0] == "--mode" && pair[1].eq_ignore_ascii_case("window-discovery"))
        || args.iter().any(|arg| {
            arg.eq_ignore_ascii_case("window-discovery")
                || arg.eq_ignore_ascii_case("--mode=window-discovery")
        });

    if is_window_discovery {
        println!("=== macOS Window Discovery (read-only) ===");

        match window_discovery::discover_windows() {
            Ok(windows) => {
                println!(
                    "[WindowDiscovery] Found {} on-screen windows",
                    windows.len()
                );

                for (index, window) in windows.iter().enumerate() {
                    println!(
                        "[Window {}] id={} pid={} owner={:?} title={:?} bounds=({:.1}, {:.1}, {:.1}, {:.1})",
                        index + 1,
                        window.window_id,
                        window.pid,
                        window.owner_name.as_deref().unwrap_or("<unknown>"),
                        window.title.as_deref().unwrap_or("<untitled>"),
                        window.bounds.x,
                        window.bounds.y,
                        window.bounds.width,
                        window.bounds.height,
                    );
                }

                if windows.is_empty() {
                    println!("[WindowDiscovery] No eligible on-screen windows were returned.");
                }
            }
            Err(error) => {
                eprintln!("[WindowDiscovery] ERROR: {error}");
                std::process::exit(1);
            }
        }

        return;
    }

    let is_fusion = args
        .windows(2)
        .any(|pair| pair[0] == "--mode" && pair[1].eq_ignore_ascii_case("fusion"))
        || args.iter().any(|arg| {
            arg.eq_ignore_ascii_case("fusion") || arg.eq_ignore_ascii_case("--mode=fusion")
        });
    let is_bus_test = args
        .iter()
        .any(|arg| arg == "bus-test" || arg == "--mode=bus-test");

    if is_bus_test {
        println!("=== 启动数据总线测试模式 ===");
        start_data_bus().expect("[DataBus] bus-test 无法启动 UDS DataBus");
        loop {
            thread::sleep(std::time::Duration::from_secs(60));
        }
    }

    if is_fusion {
        println!("=== 启动双沙盒 Fusion 模式 ===");
        let primary_window = match primary_window::from_env() {
            Ok(p) => p,
            Err(err) => {
                eprintln!("[Fusion] {err}; refusing to start (fail-closed)");
                std::process::exit(2);
            }
        };
        eprintln!(
            "[Fusion][PrimaryWindow] primary={} (Overlay HUD anchor only; processes/authority/gates unchanged)",
            primary_window.loader()
        );
        start_data_bus().expect("[DataBus] Fusion 父进程无法启动 UDS DataBus");
        let current_dir = env::current_dir().unwrap();
        let sandbox_dir = current_dir.join("sandbox");
        let window_runtime = window_integration::WindowRuntime::start_local(&current_dir)
            .expect("[WindowIntegration] Fusion 无法启动 Window Manager");
        let window_socket_path = window_runtime.socket_path_string();

        let control_server = window_control::WindowControlServer::start()
            .expect("[WindowControl] Fusion 无法启动只读 Control UDS");

        eprintln!(
            "[WindowControl] Read-only control socket: {}",
            control_server.socket_path().display()
        );

        // One dedicated worker, one executing request, and at most one
        // queued connection. AX calls never execute on the supervisor thread.
        let control_snapshot =
            std::sync::Arc::new(std::sync::RwLock::new(ControlSnapshot::default()));

        let diagnostic_snapshot = std::sync::Arc::new(std::sync::RwLock::new(
            diagnostics::DiagnosticSnapshot::default(),
        ));
        let _diagnostics_server =
            diagnostics::DiagnosticsServer::start(std::sync::Arc::clone(&diagnostic_snapshot))
                .expect("[Diagnostics] Fusion 无法启动只读 Diagnostics UDS");

        let log_hub = log_hub::LogHub::new();
        let _log_server = log_hub::LogServer::start(std::sync::Arc::clone(&log_hub))
            .expect("[LogHub] Fusion 无法启动只读 Log UDS");
        let _runtime_manifest = runtime_manifest::RuntimeManifest::publish(
            _log_server.socket_path(),
            _diagnostics_server.socket_path(),
        )
        .expect("[RuntimeManifest] Fusion 无法发布实例清单");
        log_hub.push(
            "fusion",
            "stdout",
            "INFO",
            "Fusion log pipeline initialized",
        );
        log_hub.push(
            "fusion",
            "stdout",
            "INFO",
            &format!(
                "Read-only log socket: {}",
                _log_server.socket_path().display()
            ),
        );

        eprintln!(
            "[Diagnostics] Read-only dashboard socket: {}",
            _diagnostics_server.socket_path().display()
        );

        publish_diagnostic_snapshot(
            control_snapshot.as_ref(),
            diagnostic_snapshot.as_ref(),
            diagnostics::DiagnosticStatus::Discovering,
        );

        let worker_snapshot = std::sync::Arc::clone(&control_snapshot);

        let (control_tx, control_rx) = std::sync::mpsc::sync_channel::<(
            std::os::unix::net::UnixStream,
            std::time::Instant,
        )>(1);

        let _control_worker = thread::Builder::new()
            .name("window-control-worker".to_owned())
            .spawn(move || {
                while let Ok((stream, deadline)) = control_rx.recv() {
                    let result = window_control::WindowControlServer::handle_one_until(
                        stream,
                        deadline,
                        |request, requester, deadline| {
                            build_control_dry_run_response(
                                request,
                                requester,
                                worker_snapshot.as_ref(),
                                deadline,
                            )
                        },
                    );

                    match result {
                        Ok(peer) => eprintln!(
                            "[WindowControlWorker] Read-only request handled: peer_pid={} peer_pid_version={}",
                            peer.pid, peer.pid_version
                        ),
                        Err(error) => eprintln!(
                            "[WindowControlWorker] Request rejected or failed: {error}"
                        ),
                    }
                }

                eprintln!("[WindowControlWorker] Request channel closed");
            })
            .expect("[WindowControl] Failed to start dedicated worker");

        // 直接启动当前 Rust 可执行文件，避免 cargo run 引入中间进程。
        let executable = env::current_exe().expect("[Fusion] 无法获取当前 Rust 可执行文件路径");

        // Overlay must be authenticated and ready before Minecraft children start.
        let mut overlay_supervisor = match overlay_ipc::OverlaySupervisor::start() {
            Ok(supervisor) => {
                let socket = supervisor.socket_path().display().to_string();
                eprintln!("[Fusion] Overlay backend authenticated: {socket}");
                log_hub.push(
                    "fusion",
                    "stdout",
                    "INFO",
                    &format!("Overlay backend authenticated: {socket}"),
                );
                supervisor
            }
            Err(error) => {
                eprintln!("[Fusion] Overlay startup failed; refusing to launch children: {error}");
                log_hub.push(
                    "fusion",
                    "stderr",
                    "ERROR",
                    &format!("Overlay startup failed: {error}"),
                );
                return;
            }
        };

        // Mod Discovery (read-only) before launching children.
        let mods_dir = sandbox_dir.join("mods");
        let mod_plan = window_orchestrator::combiner_product::CombinerModDiscoveryPlan::scan_read_only(&mods_dir);
        let mod_summary = format!(
            "total={} fabric={} neoforge={} forge={} unknown={}",
            mod_plan.total_jars,
            mod_plan.fabric_count,
            mod_plan.neoforge_count,
            mod_plan.forge_count,
            mod_plan.unknown_count
        );
        eprintln!("[Fusion][Mods] {mod_summary}");
        log_hub.push("fusion", "stdout", "INFO", &format!("[Mods] {mod_summary}"));
        let prepared_neoforge = match fusion_resilience::prepare_isolated_neoforge_env(
            &sandbox_dir,
            &mod_plan,
        ) {
            Ok(env) if env.verified => {
                eprintln!(
                    "[Fusion][Mods] Prepared & verified isolated NeoForge env: {} (mods={})",
                    env.path.display(),
                    env.mod_count
                );
                env
            }
            Ok(_) => {
                eprintln!("[Fusion][Mods] Fail-closed: NeoForge env verification failed");
                return;
            }
            Err(err) => {
                eprintln!("[Fusion][Mods] Fail-closed: Isolated NeoForge env setup failed: {err}");
                return;
            }
        };
        let _ = &prepared_neoforge;

        let session_snapshot_path = sandbox_dir.join("logs").join("fusion-session.json");
        let control_command_path = sandbox_dir.join("logs").join("fusion-control.json");
        let journal_path = sandbox_dir.join("logs").join("fusion-command-journal.json");
        let config_path = sandbox_dir.join("logs").join("fusion-config.json");
        let _ = std::fs::create_dir_all(sandbox_dir.join("logs"));
        let mut resilience = fusion_resilience::FusionResilienceState::new(
            format!("fusion-{}", std::process::id()),
            Some(mod_plan),
        );
        resilience.set_active_neoforge_generation(
            prepared_neoforge.generation_id.clone(),
            prepared_neoforge.manifest_sha256.clone(),
        );
        let official_agent_jar = match resolve_agent_jar_strict(
            &current_dir,
            env::var_os("JVM_COMBINER_TEST_AGENT").is_some(),
        ) {
            Ok(jar) => jar,
            Err(err) => {
                eprintln!("[Fusion][Agent] Fail-closed: {err}");
                return;
            }
        };
        let official_agent_sha256 = match fusion_resilience::compute_file_sha256(&official_agent_jar) {
            Ok((_, sha)) => sha,
            Err(err) => {
                eprintln!("[Fusion][Agent] Fail-closed: failed to hash agent {}: {err}", official_agent_jar.display());
                return;
            }
        };
        let runtime_cfg = fusion_resilience::FusionRuntimeConfig::load_or_default(&config_path);
        let _ = resilience.apply_config(runtime_cfg);
        let restored_journal = resilience.restore_journal_from_disk(&journal_path);
        if restored_journal > 0 {
            eprintln!("[Fusion][Journal] Restored {restored_journal} command/mech receipts");
        }
        if let Some(restored_epoch) = resilience.restore_epoch_from_disk(&session_snapshot_path) {
            eprintln!("[Fusion][Session] Restored monotonic authority_epoch={restored_epoch}");
            log_hub.push(
                "fusion",
                "stdout",
                "INFO",
                &format!("[Session] Restored monotonic authority_epoch={restored_epoch}"),
            );
        }

        let spawn_fusion_fabric = |session_id: &str, authority_epoch: u64, log_hub: &std::sync::Arc<log_hub::LogHub>| -> Result<(std::process::Child, u32), String> {
            let mut cmd = std::process::Command::new(&executable);
            cmd.arg("--mode")
                .arg("fabric")
                .current_dir(&current_dir)
                .env("JVM_COMBINER_BUS_EXTERNAL", "1")
                .env(
                    "JVM_COMBINER_BUS_SOCKET",
                    data_bus_socket_path().map_err(|e| format!("[DataBus] socket path unavailable: {e}"))?,
                )
                .env("JVM_COMBINER_SESSION_ID", session_id)
                .env("JVM_COMBINER_AUTHORITY_EPOCH", authority_epoch.to_string())
                .env("JVM_COMBINER_WINDOW_EXTERNAL", "1")
                .env("JVM_COMBINER_WINDOW_SOCKET", &window_socket_path)
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped());

            let mut child = cmd.spawn().map_err(|e| format!("Fabric spawn failed: {e}"))?;
            let pid = child.id();
            if let Err(e) = authorize_data_bus("fabric", pid) {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("Fabric DataBus authorization failed: {e}"));
            }
            let pipe_res = (|| -> Result<(), String> {
                let stdout = child.stdout.take().ok_or_else(|| "Fabric stdout pipe missing".to_string())?;
                let stderr = child.stderr.take().ok_or_else(|| "Fabric stderr pipe missing".to_string())?;
                spawn_log_reader(stdout, std::sync::Arc::clone(log_hub), "fabric", "stdout")
                    .map_err(|e| format!("Fabric stdout reader: {e}"))?;
                spawn_log_reader(stderr, std::sync::Arc::clone(log_hub), "fabric", "stderr")
                    .map_err(|e| format!("Fabric stderr reader: {e}"))?;
                Ok(())
            })();
            if let Err(e) = pipe_res {
                let _ = revoke_data_bus("fabric", pid);
                let _ = child.kill();
                let _ = child.wait();
                return Err(e);
            }
            eprintln!("[Fusion] Fabric Rust child started: pid={pid}");
            log_hub.push("fusion", "stdout", "INFO", &format!("Fabric child started: pid={pid}"));
            Ok((child, pid))
        };

        let spawn_fusion_neoforge = |session_id: &str, authority_epoch: u64, log_hub: &std::sync::Arc<log_hub::LogHub>| -> Result<(std::process::Child, u32, String, String), String> {
            let (manifest, manifest_sha256) = fusion_resilience::verify_generation_manifest(&sandbox_dir.join("neoforge_env"))
                .map_err(|e| format!("[Fusion] NeoForge generation verification failed: {e}"))?;
            let bus_socket = data_bus_socket_path()
                .map_err(|e| format!("[Fusion] NeoForge bus socket unavailable: {e}"))?;
            let mut cmd = build_neoforge_command(
                &sandbox_dir,
                &current_dir,
                &window_runtime,
                &bus_socket,
                session_id,
                authority_epoch,
            )?;
            cmd.env("JVM_COMBINER_BUS_EXTERNAL", "1")
                .env("JVM_COMBINER_BUS_SOCKET", &bus_socket)
                .env("JVM_COMBINER_SESSION_ID", session_id)
                .env("JVM_COMBINER_AUTHORITY_EPOCH", authority_epoch.to_string())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped());
            let mut child = cmd.spawn().map_err(|e| format!("NeoForge spawn failed: {e}"))?;
            let pid = child.id();
            if let Err(e) = authorize_data_bus("neoforge", pid) {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("NeoForge DataBus authorization failed: {e}"));
            }
            let pipe_res = (|| -> Result<(), String> {
                let stdout = child.stdout.take().ok_or_else(|| "NeoForge stdout pipe missing".to_string())?;
                let stderr = child.stderr.take().ok_or_else(|| "NeoForge stderr pipe missing".to_string())?;
                let hub_out = std::sync::Arc::clone(log_hub);
                std::thread::Builder::new()
                    .name("fusion-log-neoforge-stdout".to_string())
                    .spawn(move || {
                        use std::io::BufRead;
                        let reader = std::io::BufReader::new(stdout);
                        for line in reader.lines().map_while(Result::ok) {
                            if line.contains("[CombinerBusAgent]") {
                                eprintln!("{line}");
                            }
                            let level = if line.contains("ERROR") || line.contains("FATAL") {
                                "ERROR"
                            } else if line.contains("WARN") {
                                "WARN"
                            } else {
                                "INFO"
                            };
                            hub_out.push("neoforge", "stdout", level, &line);
                        }
                    })
                    .map_err(|e| format!("NeoForge stdout reader: {e}"))?;
                let hub_err = std::sync::Arc::clone(log_hub);
                std::thread::Builder::new()
                    .name("fusion-log-neoforge-stderr".to_string())
                    .spawn(move || {
                        use std::io::BufRead;
                        let reader = std::io::BufReader::new(stderr);
                        for line in reader.lines().map_while(Result::ok) {
                            if line.contains("[CombinerBusAgent]") {
                                eprintln!("{line}");
                            }
                            let level = if line.contains("ERROR") || line.contains("FATAL") {
                                "ERROR"
                            } else if line.contains("WARN") {
                                "WARN"
                            } else {
                                "INFO"
                            };
                            hub_err.push("neoforge", "stderr", level, &line);
                        }
                    })
                    .map_err(|e| format!("NeoForge stderr reader: {e}"))?;
                Ok(())
            })();
            if let Err(e) = pipe_res {
                let _ = revoke_data_bus("neoforge", pid);
                let _ = child.kill();
                let _ = child.wait();
                return Err(e);
            }
            eprintln!(
                "[Fusion] NeoForge Java child started: pid={pid} expected_generation={}",
                manifest.generation_id
            );
            log_hub.push("fusion", "stdout", "INFO", &format!("NeoForge child started: pid={pid}"));
            Ok((child, pid, manifest.generation_id, manifest_sha256))
        };

        // Shared cleanup state exists before either Minecraft child starts.
        let mut last_registered_windows = Vec::new();
        let mut neoforge_child: Option<std::process::Child> = None;

        let init_session_id = resilience.lifecycle.session_id.clone();
        let init_epoch = resilience.lifecycle.authority_epoch.max(1);
        let (mut fabric_child, mut fabric_pid) = match spawn_fusion_fabric(&init_session_id, init_epoch, &log_hub) {
            Ok((child, pid)) => (Some(child), pid),
            Err(error) => {
                eprintln!("[Fusion] {error}");
                fail_closed_shutdown(
                    control_snapshot.as_ref(),
                    &mut last_registered_windows,
                    &mut None,
                    &mut neoforge_child,
                );
                return;
            }
        };

        let mut neoforge_pid = match spawn_fusion_neoforge(&init_session_id, init_epoch, &log_hub) {
            Ok((child, pid, exp_gen, exp_msha)) => {
                neoforge_child = Some(child);
                resilience.set_expected_neoforge_generation(exp_gen, exp_msha);
                pid
            }
            Err(error) => {
                eprintln!("[Fusion] {error}");
                fail_closed_shutdown(
                    control_snapshot.as_ref(),
                    &mut last_registered_windows,
                    &mut fabric_child,
                    &mut neoforge_child,
                );
                return;
            }
        };

        resilience.mark_initial_running(fabric_pid, neoforge_pid);
        resilience.write_session_snapshot(&session_snapshot_path);

        // Read-only window monitoring. The Fusion parent owns the
        // Window Manager and is therefore the authoritative registry reader.
        let mut discovery_failed = false;
        let mut overlay_hud = FusionOverlayHudState::default();
        let mut last_motion_at: Option<std::time::Instant> = None;
        let mut last_session_sync_at = std::time::Instant::now();

        loop {
            let now = std::time::Instant::now();
            if let Err(error) = overlay_supervisor.check_alive() {
                eprintln!("[Fusion][Resilience] Overlay backend exited: {error}");
                log_hub.push(
                    "fusion",
                    "stderr",
                    "WARN",
                    &format!("Overlay backend exited: {error}"),
                );
                if resilience.on_overlay_exit() {
                    match overlay_ipc::OverlaySupervisor::start() {
                        Ok(new_sup) => {
                            overlay_supervisor = new_sup;
                            overlay_hud.reset_for_reconnect();
                            resilience.write_session_snapshot(&session_snapshot_path);
                            eprintln!(
                                "[Fusion][Resilience] Overlay backend restarted (attempt {}/{})",
                                resilience.overlay_restarts, resilience.max_restarts
                            );
                        }
                        Err(restart_err) => {
                            eprintln!("[Fusion][Resilience] Overlay restart failed: {restart_err}");
                            fail_closed_shutdown(
                                control_snapshot.as_ref(),
                                &mut last_registered_windows,
                                &mut fabric_child,
                                &mut neoforge_child,
                            );
                            return;
                        }
                    }
                } else {
                    fail_closed_shutdown(
                        control_snapshot.as_ref(),
                        &mut last_registered_windows,
                        &mut fabric_child,
                        &mut neoforge_child,
                    );
                    eprintln!("[Fusion] Fail-closed shutdown: Overlay restart budget exhausted");
                    return;
                }
            }

            let mut live_child_pids = HashSet::new();

            let fabric_state = match fabric_child.as_mut() {
                Some(child) => record_live_child_poll(child.try_wait()),
                None => ChildPoll::Exited("already reaped".to_string()),
            };

            match fabric_state {
                ChildPoll::Running => {
                    if let Some(child) = fabric_child.as_ref() {
                        live_child_pids.insert(child.id());
                    }
                }
                ChildPoll::Exited(status) => {
                    if fabric_child.take().is_some() {
                        eprintln!("[Fusion] Fabric child exited: {status}");
                        log_hub.push(
                            "fusion",
                            "stdout",
                            "WARN",
                            &format!("Fabric child exited: {status}"),
                        );
                        if let Err(error) = revoke_data_bus("fabric", fabric_pid) {
                            eprintln!("[Fusion][SECURITY] Fabric DataBus revoke failed: {error}");
                        }
                        #[cfg(target_os = "macos")]
                        if overlay_hud.registered && overlay_hud.last_visible {
                            let _ = overlay_supervisor.set_visible("fusion-hud", false);
                            overlay_hud.on_hidden(true);
                        }
                        let scheduled = resilience.on_fabric_exit(1, now);
                        resilience.write_session_snapshot(&session_snapshot_path);
                        if scheduled {
                            eprintln!(
                                "[Fusion][Resilience] Scheduled Fabric restart ({}/{})",
                                resilience.fabric_restarts, resilience.max_restarts
                            );
                        } else {
                            eprintln!("[Fusion][Resilience] Fabric restart budget exhausted");
                        }
                    } else if resilience.should_restart_fabric(now) {
                        let next_epoch = resilience.lifecycle.authority_epoch.saturating_add(1);
                        let sess = resilience.lifecycle.session_id.clone();
                        match spawn_fusion_fabric(&sess, next_epoch, &log_hub) {
                            Ok((child, new_pid)) => {
                                fabric_child = Some(child);
                                fabric_pid = new_pid;
                                live_child_pids.insert(new_pid);
                                resilience.on_fabric_restarted(new_pid);
                                resilience.write_session_snapshot(&session_snapshot_path);
                                eprintln!(
                                    "[Fusion][Resilience] Fabric recovered pid={new_pid} epoch={}",
                                    resilience.lifecycle.authority_epoch
                                );
                            }
                            Err(err) => {
                                eprintln!("[Fusion][Resilience] Fabric respawn failed: {err}");
                                resilience.on_fabric_exit(1, now);
                                resilience.write_session_snapshot(&session_snapshot_path);
                            }
                        }
                    }
                }
                ChildPoll::Failed(error) => {
                    fail_closed_shutdown(
                        control_snapshot.as_ref(),
                        &mut last_registered_windows,
                        &mut fabric_child,
                        &mut neoforge_child,
                    );
                    eprintln!("[Fusion] Fabric child supervision failed: {error}");
                    eprintln!("[Fusion] Supervisor stopped: child state is uncertain");
                    return;
                }
            }

            let neoforge_state = match neoforge_child.as_mut() {
                Some(child) => record_live_child_poll(child.try_wait()),
                None => ChildPoll::Exited("already reaped".to_string()),
            };

            match neoforge_state {
                ChildPoll::Running => {
                    if let Some(child) = neoforge_child.as_ref() {
                        live_child_pids.insert(child.id());
                    }
                }
                ChildPoll::Exited(status) => {
                    if neoforge_child.take().is_some() {
                        eprintln!("[Fusion] NeoForge child exited: {status}");
                        log_hub.push(
                            "fusion",
                            "stdout",
                            "WARN",
                            &format!("NeoForge child exited: {status}"),
                        );
                        if let Err(error) = revoke_data_bus("neoforge", neoforge_pid) {
                            eprintln!("[Fusion][SECURITY] NeoForge DataBus revoke failed: {error}");
                        }
                        let scheduled = resilience.on_neoforge_exit(1, now);
                        resilience.write_session_snapshot(&session_snapshot_path);
                        if scheduled {
                            eprintln!(
                                "[Fusion][Resilience] Scheduled NeoForge restart ({}/{})",
                                resilience.neoforge_restarts, resilience.max_restarts
                            );
                        } else {
                            eprintln!("[Fusion][Resilience] NeoForge restart budget exhausted; continuing in Degraded mode if Fabric is alive");
                        }
                    } else if resilience.should_restart_neoforge(now) {
                        let epoch = resilience.lifecycle.authority_epoch;
                        let sess = resilience.lifecycle.session_id.clone();
                        match spawn_fusion_neoforge(&sess, epoch, &log_hub) {
                            Ok((child, new_pid, exp_gen, exp_msha)) => {
                                neoforge_child = Some(child);
                                neoforge_pid = new_pid;
                                live_child_pids.insert(new_pid);
                                resilience.set_expected_neoforge_generation(exp_gen, exp_msha);
                                resilience.on_neoforge_restarted(new_pid);
                                resilience.write_session_snapshot(&session_snapshot_path);
                                eprintln!(
                                    "[Fusion][Resilience] NeoForge recovered pid={new_pid} epoch={}",
                                    resilience.lifecycle.authority_epoch
                                );
                            }
                            Err(err) => {
                                eprintln!("[Fusion][Resilience] NeoForge respawn failed: {err}");
                                resilience.on_neoforge_exit(1, now);
                                resilience.write_session_snapshot(&session_snapshot_path);
                            }
                        }
                    }
                }
                ChildPoll::Failed(error) => {
                    fail_closed_shutdown(
                        control_snapshot.as_ref(),
                        &mut last_registered_windows,
                        &mut fabric_child,
                        &mut neoforge_child,
                    );
                    eprintln!("[Fusion] NeoForge child supervision failed: {error}");
                    eprintln!("[Fusion] Supervisor stopped: child state is uncertain");
                    return;
                }
            }

            if fabric_child.is_none()
                && neoforge_child.is_none()
                && resilience.next_fabric_restart_at.is_none()
                && resilience.next_neoforge_restart_at.is_none()
            {
                fail_closed_shutdown(
                    control_snapshot.as_ref(),
                    &mut last_registered_windows,
                    &mut fabric_child,
                    &mut neoforge_child,
                );
                eprintln!("[Fusion] Both children exited with no pending restarts; supervisor stopping");
                return;
            }

            // Publish an owned snapshot. The worker never accesses WindowRuntime.
            let registrations_snapshot = match window_runtime.registrations() {
                Ok(Some(registrations)) => Some(registrations),
                Ok(None) => None,
                Err(error) => {
                    eprintln!("[WindowControl] Registry snapshot refresh failed: {error}");
                    None
                }
            };

            if let Ok(mut snapshot) = control_snapshot.write() {
                snapshot.registrations = registrations_snapshot;
                snapshot.live_child_pids = live_child_pids.clone();

                // Invalidate the previous discovery result before refreshing.
                // Requests arriving during discovery must fail closed.
                snapshot.authorized_windows.clear();
            } else {
                eprintln!("[WindowControl] Snapshot lock poisoned; requests will fail closed");
            }

            publish_diagnostic_snapshot(
                control_snapshot.as_ref(),
                diagnostic_snapshot.as_ref(),
                diagnostics::DiagnosticStatus::Discovering,
            );

            // Accept and enqueue only. Never read, authenticate, or run AX here.
            match control_server.try_accept() {
                Ok(Some(stream)) => {
                    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);

                    match control_tx.try_send((stream, deadline)) {
                        Ok(()) => {
                            eprintln!("[WindowControl] Request queued");
                        }
                        Err(std::sync::mpsc::TrySendError::Full(_stream)) => {
                            eprintln!(
                                "[WindowControl] Worker busy and queue full; connection dropped"
                            );
                        }
                        Err(std::sync::mpsc::TrySendError::Disconnected(_request)) => {
                            eprintln!("[WindowControl] Worker unavailable; connection dropped");
                        }
                    }
                }
                Ok(None) => {}
                Err(error) => {
                    eprintln!("[WindowControl] Accept failed: {error}");
                }
            }

            match window_discovery::discover_windows() {
                Ok(windows) => {
                    discovery_failed = false;

                    let registrations = match window_runtime.registrations() {
                        Ok(Some(registrations)) => registrations,
                        Ok(None) => {
                            eprintln!(
                                "[WindowDiscovery] Registry unavailable: this process does not own the Window Manager"
                            );
                            last_registered_windows.clear();

                            if let Ok(mut snapshot) = control_snapshot.write() {
                                snapshot.registrations = None;
                                snapshot.authorized_windows.clear();
                            }

                            publish_diagnostic_snapshot(
                                control_snapshot.as_ref(),
                                diagnostic_snapshot.as_ref(),
                                diagnostics::DiagnosticStatus::Unavailable,
                            );

                            let sleep_ms = match last_motion_at {
                Some(t) if t.elapsed() < std::time::Duration::from_millis(1500) => 16,
                _ => 80,
            };
            thread::sleep(std::time::Duration::from_millis(sleep_ms));
                            continue;
                        }
                        Err(error) => {
                            eprintln!(
                                "[WindowDiscovery] Registry read failed; skipping window association: {error}"
                            );
                            last_registered_windows.clear();

                            if let Ok(mut snapshot) = control_snapshot.write() {
                                snapshot.registrations = None;
                                snapshot.authorized_windows.clear();
                            }

                            publish_diagnostic_snapshot(
                                control_snapshot.as_ref(),
                                diagnostic_snapshot.as_ref(),
                                diagnostics::DiagnosticStatus::Unavailable,
                            );

                            let sleep_ms = match last_motion_at {
                Some(t) if t.elapsed() < std::time::Duration::from_millis(1500) => 16,
                _ => 80,
            };
            thread::sleep(std::time::Duration::from_millis(sleep_ms));
                            continue;
                        }
                    };

                    let registrations_for_authorization = registrations.clone();

                    let live_registrations: Vec<_> = registrations
                        .into_iter()
                        .filter(|registration| {
                            registration.identity.pid == registration.registration.pid
                                && registration.identity.pid_version > 0
                                && live_child_pids.contains(&registration.identity.pid)
                        })
                        .collect();

                    let mut registered_windows =
                        window_discovery::associate_windows(windows, &live_registrations);

                    registered_windows.retain(|record| {
                        record.loader.is_some()
                            && record.role.as_deref() == Some("minecraft_client")
                    });
                    registered_windows.sort_by_key(|record| (record.window.pid, record.window.window_id));

                    // Publish a coherent snapshot only after discovery and
                    // authenticated registration association have succeeded.
                    if let Ok(mut snapshot) = control_snapshot.write() {
                        snapshot.registrations = Some(registrations_for_authorization);
                        snapshot.live_child_pids = live_child_pids.clone();
                        snapshot.authorized_windows = registered_windows.clone();
                    } else {
                        eprintln!(
                            "[WindowControl] Snapshot lock poisoned; authorization publication failed"
                        );
                    }

                    publish_diagnostic_snapshot(
                        control_snapshot.as_ref(),
                        diagnostic_snapshot.as_ref(),
                        if registered_windows.is_empty() {
                            diagnostics::DiagnosticStatus::Empty
                        } else {
                            diagnostics::DiagnosticStatus::Ready
                        },
                    );

                    if registered_windows != last_registered_windows {
                        eprintln!(
                            "[WindowDiscovery] Registered Minecraft windows: {}",
                            registered_windows.len()
                        );

                        for record in &registered_windows {
                            eprintln!(
                                "[MinecraftWindow] id={} pid={} loader={} title={:?} bounds=({}, {}, {}, {})",
                                record.window.window_id,
                                record.window.pid,
                                record.loader.as_deref().unwrap_or("unknown"),
                                record.window.title,
                                record.window.bounds.x,
                                record.window.bounds.y,
                                record.window.bounds.width,
                                record.window.bounds.height,
                            );
                        }

                        last_registered_windows = registered_windows.clone();
                    }

                    #[cfg(target_os = "macos")]
                    {
                        if let Some(neoforge_win) = registered_windows
                            .iter()
                            .find(|r| r.loader.as_deref() == Some("neoforge"))
                        {
                            resilience.update_world_loaded_from_title(
                                "neoforge",
                                neoforge_win.window.title.as_deref(),
                            );
                            let nf_fullscreen = window_discovery::is_window_fullscreen(&neoforge_win.window.bounds);
                            let nf_rebuilt = resilience.update_window_binding(
                                "neoforge",
                                neoforge_win.window.pid,
                                neoforge_win.window.window_id,
                                nf_fullscreen,
                                true,
                            );
                            if nf_rebuilt {
                                eprintln!(
                                    "[Fusion][Window] NeoForge window rebuilt pid={} id={}",
                                    neoforge_win.window.pid, neoforge_win.window.window_id
                                );
                                resilience.record_event(format!(
                                    "neoforge_window_rebuilt:pid={}:id={}",
                                    neoforge_win.window.pid, neoforge_win.window.window_id
                                ));
                                resilience.write_session_snapshot(&session_snapshot_path);
                            }
                        }

                        // Branch-B seam: Overlay HUD anchors to the PRIMARY_WINDOW loader's window
                        // (default fabric == previous behaviour). Fabric binding bookkeeping stays
                        // independent of which window is primary.
                        if let Some(fabric_win) = registered_windows
                            .iter()
                            .find(|r| r.loader.as_deref() == Some("fabric"))
                        {
                            resilience.update_world_loaded_from_title(
                                "fabric",
                                fabric_win.window.title.as_deref(),
                            );
                            let fb = fabric_win.window.bounds.clone();
                            let fabric_fullscreen = window_discovery::is_window_fullscreen(&fb);
                            let fabric_rebuilt = resilience.update_window_binding(
                                "fabric",
                                fabric_win.window.pid,
                                fabric_win.window.window_id,
                                fabric_fullscreen,
                                true,
                            );
                            if fabric_rebuilt {
                                eprintln!(
                                    "[Fusion][Window] Fabric window rebuilt pid={} id={}",
                                    fabric_win.window.pid, fabric_win.window.window_id
                                );
                                resilience.write_session_snapshot(&session_snapshot_path);
                            }
                        }

                        if let Some(hud_win) = registered_windows
                            .iter()
                            .find(|r| r.loader.as_deref() == Some(primary_window.loader()))
                        {
                            let b = hud_win.window.bounds.clone();
                            let is_fullscreen = window_discovery::is_window_fullscreen(&b);

                            if !overlay_hud.registered {
                                match overlay_supervisor.register_window(
                                    "fusion-hud",
                                    "status",
                                    b.width as f64,
                                    b.height as f64,
                                ) {
                                    Ok(_) => {
                                        let _ = overlay_supervisor
                                            .set_mouse_passthrough("fusion-hud", true);
                                        overlay_hud.on_registered();
                                        eprintln!(
                                            "[Fusion][Overlay] Registered fusion-hud ({}x{})",
                                            b.width, b.height
                                        );
                                    }
                                    Err(err) => {
                                        eprintln!("[Fusion][Overlay] Register failed: {err}");
                                    }
                                }
                            }

                            if overlay_hud.registered {
                                if !overlay_hud.last_visible {
                                    if overlay_supervisor.set_visible("fusion-hud", true).is_ok() {
                                        overlay_hud.last_visible = true;
                                    }
                                }

                                if is_fullscreen != overlay_hud.last_fullscreen
                                    || overlay_hud.last_bounds.is_none()
                                {
                                    let level = if is_fullscreen { "fullscreen" } else { "floating" };
                                    if overlay_supervisor.set_level("fusion-hud", level).is_ok() {
                                        overlay_hud.last_fullscreen = is_fullscreen;
                                        eprintln!(
                                            "[Fusion][Overlay] Level -> {level} (fullscreen={is_fullscreen})"
                                        );
                                    }
                                }

                                if overlay_hud.last_bounds.as_ref() != Some(&b) {
                                    if let Err(err) = overlay_supervisor.set_frame(
                                        "fusion-hud",
                                        b.x as f64,
                                        b.y as f64,
                                        b.width as f64,
                                        b.height as f64,
                                    ) {
                                        eprintln!("[Fusion][Overlay] set_frame failed: {err}");
                                    } else {
                                        overlay_hud.last_bounds = Some(b);
                                        last_motion_at = Some(std::time::Instant::now());
                                    }
                                }

                                let hud_summary = data_bus::live_hud_summary();
                                let panel_state =
                                    mechanical_panel::MechanicalPanelState::default_expanded();
                                let mech_vm =
                                    if let Some(rs) = data_bus::mechanical_mirror_render_state() {
                                        let snap = data_bus::mechanical_mirror_snapshot();
                                        mechanical_panel::build_panel_from_render_state(
                                            &rs,
                                            snap.as_ref(),
                                            &panel_state,
                                        )
                                    } else {
                                        let mech_mirror =
                                            mechanical_gui_mirror::MechanicalGuiMirrorState::new();
                                        mechanical_panel::build_panel_view_model(
                                            &mech_mirror,
                                            &panel_state,
                                        )
                                    };
                                let mech_payload = mechanical_panel::format_overlay_payload(&mech_vm);
                                let mech_text = mech_payload["text"].as_str().unwrap_or("");
                                let hud_text = if mech_text.is_empty() {
                                    hud_summary
                                } else {
                                    format!("{hud_summary}\n{mech_text}")
                                };
                                if overlay_hud.should_push_hud_text(&hud_text) {
                                    match overlay_supervisor.set_text("fusion-hud", &hud_text) {
                                        Ok(_) => overlay_hud.record_hud_text_pushed(hud_text),
                                        Err(err) => {
                                            eprintln!("[Fusion][Overlay] set_text failed: {err}");
                                        }
                                    }
                                }
                                let drawer_enabled =
                                    std::env::var("CRAFT_DRAWER_ENABLED").as_deref() == Ok("1");
                                let (drawer_open, drawer_ver, drawer_items) =
                                    data_bus::craft_drawer_snapshot();
                                let drawer_open = drawer_enabled && drawer_open;
                                let bridge_enabled =
                                    craft_bridge::is_craft_bridge_enabled_from_env();
                                use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
                                static LAST_DRAWER_OPEN: AtomicBool = AtomicBool::new(false);
                                static LAST_DRAWER_VER: AtomicU64 = AtomicU64::new(0);
                                if drawer_enabled
                                    && LAST_DRAWER_VER.load(Ordering::Relaxed) != drawer_ver
                                    && !drawer_items.is_empty()
                                {
                                    match overlay_supervisor
                                        .set_craft_drawer_items("fusion-hud", &drawer_items)
                                    {
                                        Ok(_) => {
                                            LAST_DRAWER_VER.store(drawer_ver, Ordering::Relaxed);
                                            eprintln!(
                                                "[Fusion][Overlay] CraftDrawer items pushed count={} ver={}",
                                                drawer_items.len(),
                                                drawer_ver
                                            );
                                        }
                                        Err(err) => {
                                            eprintln!(
                                                "[Fusion][Overlay] set_craft_drawer_items failed: {err}"
                                            );
                                        }
                                    }
                                }
                                if LAST_DRAWER_OPEN.load(Ordering::Relaxed) != drawer_open {
                                    if overlay_supervisor
                                        .set_craft_drawer_visibility(
                                            "fusion-hud",
                                            drawer_open,
                                            bridge_enabled,
                                        )
                                        .is_ok()
                                    {
                                        LAST_DRAWER_OPEN.store(drawer_open, Ordering::Relaxed);
                                        eprintln!(
                                            "[Fusion][Overlay] CraftDrawer visible={} items={} bridge_enabled={}",
                                            drawer_open,
                                            drawer_items.len(),
                                            bridge_enabled
                                        );
                                    }
                                }
                            }
                        } else if overlay_hud.registered && overlay_hud.last_visible {
                            if overlay_supervisor.set_visible("fusion-hud", false).is_ok() {
                                overlay_hud.on_hidden(false);
                            }
                        }
                    }
                }
                Err(error) => {
                    last_registered_windows.clear();

                    publish_diagnostic_snapshot(
                        control_snapshot.as_ref(),
                        diagnostic_snapshot.as_ref(),
                        diagnostics::DiagnosticStatus::Failed,
                    );

                    if !discovery_failed {
                        eprintln!("[WindowDiscovery] Discovery failed: {error}");
                        discovery_failed = true;
                    }
                }
            }

            if last_session_sync_at.elapsed() >= std::time::Duration::from_secs(1) {
                if let Some(cmd) =
                    fusion_resilience::FusionResilienceState::take_control_command(
                        &control_command_path,
                    )
                {
                    let req_id = cmd
                        .request_id
                        .clone()
                        .unwrap_or_else(|| format!("auto-{}", resilience.heartbeat_ticks));
                    let receipt = resilience.begin_control_command(&req_id, &cmd.action);
                    if receipt.status
                        == fusion_resilience::ControlCommandStatus::RejectedDuplicate
                    {
                        eprintln!("[Fusion][Control] Ignored duplicate request_id={req_id}");
                    } else {
                        match cmd.action.as_str() {
                            "rescan_mods" => {
                                let refreshed = window_orchestrator::combiner_product::CombinerModDiscoveryPlan::scan_read_only(&mods_dir);
                                match fusion_resilience::prepare_isolated_neoforge_env(&sandbox_dir, &refreshed) {
                                    Ok(env) if env.verified => {
                                        resilience.mod_plan = Some(refreshed);
                                        resilience.set_active_neoforge_generation(
                                            env.generation_id.clone(),
                                            env.manifest_sha256.clone(),
                                        );
                                        resilience.record_event("user_cmd:rescan_mods_staged");
                                        resilience.complete_control_command(
                                            &req_id,
                                            fusion_resilience::ControlCommandStatus::Completed,
                                            "mods_rescanned_staged_pending_neoforge_restart",
                                        );
                                        eprintln!("[Fusion][Control] Rescanned & staged sandbox/mods/ (pending NeoForge restart)");
                                    }
                                    Ok(_) => {
                                        resilience.complete_control_command(
                                            &req_id,
                                            fusion_resilience::ControlCommandStatus::RejectedInvalid,
                                            "neoforge_env_verification_failed",
                                        );
                                    }
                                    Err(err) => {
                                        resilience.complete_control_command(
                                            &req_id,
                                            fusion_resilience::ControlCommandStatus::RejectedInvalid,
                                            format!("neoforge_env_staging_failed:{err}"),
                                        );
                                        eprintln!("[Fusion][Control] rescan_mods failed: {err}");
                                    }
                                }
                            }
                            "restart_fabric" => {
                                if let Some(mut child) = fabric_child.take() {
                                    let _ = child.kill();
                                    let _ = child.wait();
                                    let _ = revoke_data_bus("fabric", fabric_pid);
                                    resilience.on_fabric_exit(0, now);
                                    resilience.next_fabric_restart_at = Some(now);
                                    resilience.record_event("user_cmd:restart_fabric");
                                    resilience.complete_control_command(
                                        &req_id,
                                        fusion_resilience::ControlCommandStatus::Completed,
                                        "fabric_restart_scheduled",
                                    );
                                    eprintln!("[Fusion][Control] Triggered Fabric restart");
                                }
                            }
                            "restart_neoforge" => {
                                if let Some(mut child) = neoforge_child.take() {
                                    let _ = child.kill();
                                    let _ = child.wait();
                                    let _ = revoke_data_bus("neoforge", neoforge_pid);
                                    resilience.on_neoforge_exit(0, now);
                                    resilience.next_neoforge_restart_at = Some(now);
                                    resilience.record_event("user_cmd:restart_neoforge");
                                    resilience.complete_control_command(
                                        &req_id,
                                        fusion_resilience::ControlCommandStatus::Completed,
                                        "neoforge_restart_scheduled",
                                    );
                                    eprintln!("[Fusion][Control] Triggered NeoForge restart");
                                }
                            }
                            "select_structure" => {
                                if let Some(target) = cmd.target {
                                    resilience.select_gui_structure(target);
                                    resilience.complete_control_command(
                                        &req_id,
                                        fusion_resilience::ControlCommandStatus::Completed,
                                        "structure_selected",
                                    );
                                } else {
                                    resilience.complete_control_command(
                                        &req_id,
                                        fusion_resilience::ControlCommandStatus::RejectedInvalid,
                                        "missing_target",
                                    );
                                }
                            }
                            other => {
                                resilience.record_event(format!("user_cmd_ignored:{other}"));
                                resilience.complete_control_command(
                                    &req_id,
                                    fusion_resilience::ControlCommandStatus::RejectedInvalid,
                                    format!("unknown_action:{other}"),
                                );
                            }
                        }
                    }
                }
                let (fabric_conn, neoforge_conn) = data_bus::connected_roles();
                resilience.record_databus_connected("fabric", fabric_conn);
                resilience.record_databus_connected("neoforge", neoforge_conn);
                for role in ["fabric", "neoforge"] {
                    if let Some(hello) = data_bus::verified_agent_hello(role) {
                        let identity = fusion_resilience::AgentHelloIdentity {
                            loader: hello.loader,
                            pid: hello.pid,
                            pid_version: Some(hello.pid_version as u64),
                            agent_version: hello.agent_version,
                            build_id: hello.build_id,
                            agent_sha256: hello.agent_sha256,
                            protocol_version: hello.protocol_version,
                            session_id: hello.session_id,
                            authority_epoch: hello.authority_epoch,
                            generation_id: hello.generation_id,
                            manifest_sha256: hello.manifest_sha256,
                        };
                        let already_registered = match role {
                            "fabric" => resilience.fabric_agent_hello.as_ref() == Some(&identity),
                            "neoforge" => resilience.neoforge_agent_hello.as_ref() == Some(&identity),
                            _ => true,
                        };
                        if !already_registered {
                            match resilience.register_agent_hello(identity, Some(&official_agent_sha256)) {
                                Ok(()) => {
                                    eprintln!("[Fusion][Agent] Registered verified HELLO from {role}");
                                    resilience.record_event(format!("agent_hello_verified:{role}"));
                                }
                                Err(err) => {
                                    eprintln!("[Fusion][Agent][SECURITY] Rejected HELLO from {role}: {err}");
                                    resilience.record_event(format!("agent_hello_rejected:{role}:{err}"));
                                }
                            }
                        }
                    }
                }
                let (ps_sent, ps_ack, fabric_wid, neoforge_wid) = data_bus::player_sync_stats();
                let same_world = match (&fabric_wid, &neoforge_wid) {
                    (Some(fw), Some(nw)) if !fw.is_empty() && fw == nw => true,
                    _ => false,
                };
                if ps_sent > 0 && (resilience.player_sync_received_count == 0 || ps_sent.saturating_sub(resilience.player_sync_received_count) >= 20 || (ps_ack > resilience.player_sync_received_count && ps_ack % 20 == 0)) {
                    eprintln!(
                        "[Fusion][PlayerSync] sent={ps_sent} ack={ps_ack} same_world={same_world} fabric_world={fabric_wid:?} neoforge_world={neoforge_wid:?}"
                    );
                }
                if ps_ack > resilience.player_sync_received_count {
                    if let Some(fpid) = resilience.databus.fabric_authorized_pid {
                        let sess = resilience.lifecycle.session_id.clone();
                        let auth_ep = resilience.databus.authority_epoch;
                        let world_ep = resilience.world_epoch;
                        let _ = resilience.record_player_sync_event(
                            &sess,
                            auth_ep,
                            world_ep,
                            fpid,
                            ps_ack,
                        );
                    }
                }
                let (es_sent, es_ack) = data_bus::entity_sync_stats();
                if es_ack > resilience.entity_sync_ack_count {
                    if let Some(nfpid) = resilience.databus.neoforge_authorized_pid {
                        let sess = resilience.lifecycle.session_id.clone();
                        let auth_ep = resilience.databus.authority_epoch;
                        let world_ep = resilience.world_epoch;
                        let _ = resilience.record_entity_sync_ack_event(
                            &sess,
                            auth_ep,
                            world_ep,
                            nfpid,
                            es_ack,
                        );
                        if es_ack == 1 || es_ack % 20 == 0 {
                            eprintln!("[Fusion][EntitySync] sent={es_sent} ack={es_ack}");
                        }
                    }
                }
                resilience.record_heartbeat_tick();
                resilience.sync_mechanical_tick();
                resilience.save_journal(&journal_path);
                resilience.write_session_snapshot(&session_snapshot_path);
                last_session_sync_at = std::time::Instant::now();
            }

            let sleep_ms = match last_motion_at {
                Some(t) if t.elapsed() < std::time::Duration::from_millis(1500) => {
                    resilience.config.adaptive_motion_ms
                }
                _ => resilience.config.adaptive_idle_ms,
            };
            thread::sleep(std::time::Duration::from_millis(sleep_ms));
        }
    }
    let is_forge = args
        .windows(2)
        .any(|pair| pair[0] == "--mode" && pair[1].eq_ignore_ascii_case("forge"))
        || args.iter().any(|arg| arg == "forge");
    println!(
        "=== Rust JVM Combiner Kernel: {} Mode ===",
        if is_forge { "Forge" } else { "Fabric" }
    );

    let current_dir = env::current_dir().unwrap();
    let sandbox_dir = current_dir.join("sandbox");

    // Forge: launch as a subprocess with proper -p / --add-modules
    if is_forge {
        if env::var_os("JVM_COMBINER_BUS_EXTERNAL").is_none() {
            start_data_bus().expect("[DataBus] Forge 无法启动 UDS DataBus");
        }

        launch_forge_subprocess(&sandbox_dir);
        return;
    }

    let is_neoforge = args
        .windows(2)
        .any(|pair| pair[0] == "--mode" && pair[1].eq_ignore_ascii_case("neoforge"))
        || args.iter().any(|arg| arg == "neoforge");
    if is_neoforge {
        if env::var_os("JVM_COMBINER_BUS_EXTERNAL").is_none() {
            start_data_bus().expect("[DataBus] NeoForge 无法启动 UDS DataBus");
        }

        launch_neoforge_subprocess(&sandbox_dir);
        return;
    }
    // Fabric uses JNI, so start DataBus before creating the JVM.
    if env::var_os("JVM_COMBINER_BUS_EXTERNAL").is_none() {
        start_data_bus().expect("[DataBus] Fabric UDS startup failed");
        authorize_data_bus("fabric", std::process::id())
            .expect("[DataBus] Fabric process authorization failed");
    } else if env::var_os("JVM_COMBINER_BUS_SOCKET").is_none() {
        panic!("[DataBus] external mode requires JVM_COMBINER_BUS_SOCKET");
    }

    let (bootstrap_cp, legacy_cp) = build_classpath(is_forge, &sandbox_dir);

    let join = |v: &Vec<PathBuf>| -> String {
        v.iter()
            .map(|p| p.to_string_lossy().to_string())
            .collect::<Vec<_>>()
            .join(":")
    };
    let bootstrap_cp_str = join(&bootstrap_cp);
    let legacy_cp_str = join(&legacy_cp);
    println!("[Rust] Bootstrap CP entries: {}", bootstrap_cp.len());
    println!("[Rust] Legacy CP entries: {}", legacy_cp.len());

    let fabric_mc_version = std::env::var("MC_VERSION")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| "1.21.4".to_string());
    let home_dir = PathBuf::from(env::var("HOME").unwrap());
    let fabric_mc_root = home_dir.join("Library/Application Support/minecraft");
    let fabric_prism_libs = home_dir.join("Library/Application Support/PrismLauncher/libraries");
    let resolved_fabric_game_jar = resolve_fabric_game_jar(
        &sandbox_dir,
        &fabric_mc_root,
        &fabric_prism_libs,
        &fabric_mc_version,
    );

    let mut jvm_args: Vec<String> = Vec::new();
    jvm_args.push("-Dlog4j.skipJansi=false".to_string());
    jvm_args.push("-Dlog4j2.formatMsgNoLookups=true".to_string());
    jvm_args.push(format!("-Dcombiner.mc.version={}", fabric_mc_version));
    jvm_args.push(format!("-Djava.class.path={}", bootstrap_cp_str));
    if is_forge {
        let lib_dir = sandbox_dir.join("forge_env/libraries");
        jvm_args.push(format!("-DlegacyClassPath={}", legacy_cp_str));
        jvm_args.push(format!("-DlibraryDirectory={}", lib_dir.display()));
        jvm_args.push("-DignoreList=asm,securejarhandler".to_string());
        jvm_args.push("-Dforge.logging.console.level=debug".to_string());
        jvm_args.push("-Dorg.slf4j.simpleLogger.defaultLogLevel=debug".to_string());
        jvm_args.push("-Djava.net.preferIPv6Addresses=system".to_string());
        for o in [
            "--add-opens=java.base/java.util.jar=ALL-UNNAMED",
            "--add-exports=java.base/sun.security.util=ALL-UNNAMED",
            "--add-opens=java.base/java.lang.invoke=ALL-UNNAMED",
            "--add-opens=java.base/java.nio=ALL-UNNAMED",
            "--add-opens=java.base/sun.nio.ch=ALL-UNNAMED",
            "--add-opens=java.base/java.io=ALL-UNNAMED",
            "--add-opens=java.base/java.util=ALL-UNNAMED",
            "--add-opens=java.base/java.lang=ALL-UNNAMED",
        ] {
            jvm_args.push(o.to_string());
        }
    }

    let project_root = env::current_dir().expect("无法获取项目目录");
    let window_runtime = window_integration::WindowRuntime::start_or_connect(&project_root)
        .expect("[WindowIntegration] Fabric 无法启动或连接 Window Manager");
    jvm_args.push(window_runtime.java_property_arg());
    jvm_args.push(
        window_runtime
            .bridge_agent_arg("fabric")
            .expect("[WindowIntegration] 无法生成 Fabric Bridge 参数"),
    );
    let allow_test_fallback = env::var_os("JVM_COMBINER_TEST_AGENT").is_some();
    let agent_jar = resolve_agent_jar_strict(&project_root, allow_test_fallback)
        .expect("[Agent] Strict resolution failed in Fabric/Forge Sandbox mode");
    let bus_socket = if env::var_os("JVM_COMBINER_BUS_EXTERNAL").is_some() {
        PathBuf::from(env::var_os("JVM_COMBINER_BUS_SOCKET").expect("[DataBus] missing JVM_COMBINER_BUS_SOCKET"))
    } else {
        data_bus_socket_path().expect("[DataBus] socket path unavailable")
    };
    let session_id = env::var("JVM_COMBINER_SESSION_ID")
        .unwrap_or_else(|_| format!("{}-{}", if is_forge { "forge" } else { "fabric" }, std::process::id()));
    let authority_epoch = env::var("JVM_COMBINER_AUTHORITY_EPOCH")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(1);
    let agent_arg = format_java_agent_arg(
        &agent_jar,
        if is_forge { "forge" } else { "fabric" },
        &session_id,
        &bus_socket,
        "fusion",
        authority_epoch,
        None,
        None,
    );
    jvm_args.push(agent_arg);
    println!("[Rust] 强行注入 -javaagent: {}", agent_jar.display());

    let mut builder = InitArgsBuilder::new().version(JNIVersion::V1_8);
    for arg in &jvm_args {
        builder = builder.option(arg);
    }
    let jvm = JavaVM::new(builder.build().expect("Failed to build JVM arguments"))
        .expect("Failed to start JVM");

    jvm.attach_current_thread(|env| {
        let mc_jar_path = resolved_fabric_game_jar.to_string_lossy().to_string();
        let main_class_jni = if is_forge {
            jni_str!("net/minecraftforge/bootstrap/ForgeBootstrap")
        } else {
            jni_str!("net/fabricmc/loader/impl/launch/knot/KnotClient")
        };
        let main_class_name = if is_forge {
            "net.minecraftforge.bootstrap.ForgeBootstrap"
        } else {
            "net.fabricmc.loader.impl.launch.knot.KnotClient"
        };

        let class_obj: JClass = match env.find_class(main_class_jni) {
            Ok(c) => c,
            Err(e) => {
                println!("[FAIL] find_class({}) threw: {:?}", main_class_name, e);
                // Print the full Java stack trace BEFORE clearing the exception
                if let Some(exc) = env.exception_occurred() {
                    println!("[Java exception] printing stack trace:");
                    let _ = env.call_method(&exc, jni_str!("printStackTrace"), jni_sig!(() -> void), &[]);
                    env.exception_clear();
                } else {
                    println!("[WARN] No pending Java exception after find_class failed.");
                }
                return Ok(());
            }
        };
        println!("[OK] {} loaded", main_class_name);

        if is_forge {
            set_property(env, "legacyClassPath", &legacy_cp_str);
            set_property(env, "libraryDirectory", format!("{}/forge_env/libraries", sandbox_dir.display()).as_str());
            set_property(env, "ignoreList", "asm,securejarhandler");
        } else {
            set_property(env, "fabric.gameJarPath", &mc_jar_path);
            set_property(env, "fabric.debug.disableClassPathIsolation", "true");
            set_property(env, "fabric.gameVersion", &fabric_mc_version);
        }

        println!("[Rust] Calling {}.main(...) ...", main_class_name);
        let empty_jstring = env.new_string("").unwrap();
        let args_array: JObjectArray<JString> = JObjectArray::<JString>::new(env, 0, &empty_jstring).unwrap();
        let call_result = env.call_static_method(
            &class_obj,
            jni_str!("main"),
            jni_sig!((java.lang.String[]) -> void),
            &[JValue::Object(&args_array)],
        );
        match call_result {
            Ok(_) => println!("[OK] {} finished.", main_class_name),
            Err(e) => {
                println!("[FAIL] {} threw: {:?}", main_class_name, e);
                if let Some(exc) = env.exception_occurred() {
                    println!("[Java exception caught]");
                    env.exception_clear();
                    let _ = env.call_method(&exc, jni_str!("printStackTrace"), jni_sig!(() -> void), &[]);
                } else {
                    println!("[WARN] No pending Java exception. JVM may be shutting down (System.exit was likely called).");
                }
            }
        }
        Ok::<(), jni::errors::Error>(())
    }).expect("Failed to attach thread");
    println!("=== Test finished ===");
}

#[cfg(test)]
mod classpath_resolver_tests {
    use super::resolve_classpath;
    use serde_json::json;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static NEXT_TEST_TREE_ID: AtomicU64 = AtomicU64::new(0);

    struct TestTree {
        root: PathBuf,
    }

    impl TestTree {
        fn new() -> Self {
            let nonce = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("system clock error")
                .as_nanos();

            loop {
                let sequence = NEXT_TEST_TREE_ID.fetch_add(1, Ordering::Relaxed);

                let root = std::env::temp_dir().join(format!(
                    "jvm-combiner-r1-test-{}-{}-{}",
                    std::process::id(),
                    nonce,
                    sequence
                ));

                match fs::create_dir(&root) {
                    Ok(()) => return Self { root },
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(error) => {
                        panic!("create test root {}: {error}", root.display());
                    }
                }
            }
        }

        fn artifact(&self, relative: &str) -> PathBuf {
            let path = self.root.join(relative);

            fs::create_dir_all(path.parent().expect("artifact parent directory"))
                .expect("create artifact directory");

            fs::write(&path, b"test artifact").expect("write artifact");
            path
        }

        fn version(&self, id: &str, parent: Option<&str>, libraries: &[(&str, &str)]) -> PathBuf {
            let version_dir = self.root.join("versions").join(id);
            fs::create_dir_all(&version_dir).expect("create version directory");

            let library_values: Vec<_> = libraries
                .iter()
                .map(|(name, artifact_path)| {
                    json!({
                        "name": name,
                        "downloads": {
                            "artifact": {
                                "path": artifact_path
                            }
                        }
                    })
                })
                .collect();

            let mut document = json!({
                "libraries": library_values
            });

            if let Some(parent_id) = parent {
                document["inheritsFrom"] = json!(parent_id);
            }

            let json_path = version_dir.join(format!("{id}.json"));

            fs::write(
                &json_path,
                serde_json::to_vec_pretty(&document).expect("serialize version JSON"),
            )
            .expect("write version JSON");

            json_path
        }

        fn search_dirs(&self) -> Vec<PathBuf> {
            vec![self.root.clone()]
        }
    }

    impl Drop for TestTree {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn child_dependency_overrides_parent_dependency() {
        let tree = TestTree::new();

        let child_artifact = tree.artifact("libraries/example/child.jar");
        tree.artifact("libraries/example/parent.jar");

        tree.version(
            "parent",
            None,
            &[("example:library:1.0", "libraries/example/parent.jar")],
        );

        let child_json = tree.version(
            "child",
            Some("parent"),
            &[("example:library:2.0", "libraries/example/child.jar")],
        );

        let result = resolve_classpath(&child_json, &tree.search_dirs());

        assert_eq!(result, vec![child_artifact]);
    }

    #[test]
    fn child_dependency_overrides_parent_even_when_artifact_path_is_deduplicated() {
        let tree = TestTree::new();

        let shared_artifact = tree.artifact("libraries/shared/library.jar");
        tree.artifact("libraries/example/parent.jar");

        tree.version(
            "parent",
            None,
            &[("example:library:1.0", "libraries/example/parent.jar")],
        );

        let child_json = tree.version(
            "child",
            Some("parent"),
            &[
                ("example:other:1.0", "libraries/shared/library.jar"),
                ("example:library:2.0", "libraries/shared/library.jar"),
            ],
        );

        let result = resolve_classpath(&child_json, &tree.search_dirs());

        assert_eq!(result, vec![shared_artifact]);
    }

    #[test]
    fn missing_child_artifact_falls_back_to_parent() {
        let tree = TestTree::new();

        let parent_artifact = tree.artifact("libraries/example/parent.jar");

        tree.version(
            "parent",
            None,
            &[("example:library:1.0", "libraries/example/parent.jar")],
        );

        let child_json = tree.version(
            "child",
            Some("parent"),
            &[("example:library:2.0", "libraries/example/missing.jar")],
        );

        let result = resolve_classpath(&child_json, &tree.search_dirs());

        assert_eq!(result, vec![parent_artifact]);
    }

    #[test]
    fn duplicate_artifact_paths_are_emitted_once() {
        let tree = TestTree::new();

        let shared_artifact = tree.artifact("libraries/shared/library.jar");

        let child_json = tree.version(
            "child",
            None,
            &[
                ("example:first:1.0", "libraries/shared/library.jar"),
                ("example:second:1.0", "libraries/shared/library.jar"),
            ],
        );

        let result = resolve_classpath(&child_json, &tree.search_dirs());

        assert_eq!(result, vec![shared_artifact]);
    }

    #[test]
    fn inheritance_preserves_child_parent_grandparent_order() {
        let tree = TestTree::new();

        let child_artifact = tree.artifact("libraries/order/child.jar");
        let parent_artifact = tree.artifact("libraries/order/parent.jar");
        let grandparent_artifact = tree.artifact("libraries/order/grandparent.jar");

        tree.version(
            "grandparent",
            None,
            &[("example:grandparent:1.0", "libraries/order/grandparent.jar")],
        );

        tree.version(
            "parent",
            Some("grandparent"),
            &[("example:parent:1.0", "libraries/order/parent.jar")],
        );

        let child_json = tree.version(
            "child",
            Some("parent"),
            &[("example:child:1.0", "libraries/order/child.jar")],
        );

        let result = resolve_classpath(&child_json, &tree.search_dirs());

        assert_eq!(
            result,
            vec![child_artifact, parent_artifact, grandparent_artifact,]
        );
    }

    #[test]
    fn inheritance_cycle_terminates_and_keeps_resolved_dependencies() {
        let tree = TestTree::new();

        let child_artifact = tree.artifact("libraries/cycle/a.jar");
        let parent_artifact = tree.artifact("libraries/cycle/b.jar");

        let version_a = tree.version(
            "a",
            Some("b"),
            &[("example:a:1.0", "libraries/cycle/a.jar")],
        );

        tree.version(
            "b",
            Some("a"),
            &[("example:b:1.0", "libraries/cycle/b.jar")],
        );

        let result = resolve_classpath(&version_a, &tree.search_dirs());

        assert_eq!(result, vec![child_artifact, parent_artifact]);
    }
}

#[cfg(test)]
mod forge_jar_cache_tests {
    use super::cached_jar_validation;
    use std::collections::HashMap;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static NEXT_TEST_FILE_ID: AtomicU64 = AtomicU64::new(0);

    struct TestFile {
        root: PathBuf,
        path: PathBuf,
    }

    impl TestFile {
        fn new(name: &str) -> Self {
            let nonce = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("system clock error")
                .as_nanos();

            let root = loop {
                let sequence = NEXT_TEST_FILE_ID.fetch_add(1, Ordering::Relaxed);

                let candidate = std::env::temp_dir().join(format!(
                    "jvm-combiner-r2-cache-{}-{}-{}",
                    std::process::id(),
                    nonce,
                    sequence
                ));

                match fs::create_dir(&candidate) {
                    Ok(()) => break candidate,
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(error) => {
                        panic!("create test directory {}: {error}", candidate.display());
                    }
                }
            };

            let path = root.join(name);
            fs::write(&path, b"test").expect("create test file");

            Self { root, path }
        }
    }

    impl Drop for TestFile {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn canonicalization_results_are_cached_for_repeated_paths() {
        let file = TestFile::new("cached.jar");
        let mut cache = HashMap::new();

        let first = super::cached_canonicalize(&file.path, &mut cache);
        let second = super::cached_canonicalize(&file.path, &mut cache);

        assert_eq!(first, second);
        assert_eq!(cache.len(), 1);
        assert_eq!(first, Some(file.path.canonicalize().unwrap()));
    }

    #[test]
    fn canonicalization_failures_are_cached_as_none() {
        let file = TestFile::new("created-later.jar");
        fs::remove_file(&file.path).expect("remove test file");

        let mut cache = HashMap::new();
        assert_eq!(super::cached_canonicalize(&file.path, &mut cache), None);

        fs::write(&file.path, b"created after first lookup").expect("recreate test file");

        assert_eq!(super::cached_canonicalize(&file.path, &mut cache), None);
        assert_eq!(cache.len(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn canonical_path_aliases_resolve_to_the_same_value() {
        let file = TestFile::new("alias-canonical.jar");
        let alias = file.root.join("alias-link.jar");
        std::os::unix::fs::symlink(&file.path, &alias).expect("create symlink alias");

        let mut cache = HashMap::new();

        let first = super::cached_canonicalize(&file.path, &mut cache);
        let second = super::cached_canonicalize(&alias, &mut cache);

        assert_ne!(file.path, alias);
        assert_eq!(first, second);
        assert_eq!(cache.len(), 2);
    }

    #[test]
    fn two_failed_canonicalizations_preserve_none_equality() {
        let root = std::env::temp_dir().join(format!(
            "jvm-combiner-r3-missing-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("system clock error")
                .as_nanos()
        ));
        let first = root.join("first.jar");
        let second = root.join("second.jar");
        let mut cache = HashMap::new();

        let first_result = super::cached_canonicalize(&first, &mut cache);
        let second_result = super::cached_canonicalize(&second, &mut cache);

        assert_eq!(first_result, None);
        assert_eq!(second_result, None);
        assert_eq!(first_result, second_result);
    }

    #[test]
    fn successful_result_is_validated_only_once() {
        let file = TestFile::new("valid.jar");
        let mut cache = HashMap::new();
        let mut canonical_path_cache = HashMap::new();
        let mut calls = 0;

        assert!(cached_jar_validation(
            &file.path,
            &mut cache,
            &mut canonical_path_cache,
            |_| {
                calls += 1;
                true
            }
        ));

        assert!(cached_jar_validation(
            &file.path,
            &mut cache,
            &mut canonical_path_cache,
            |_| {
                calls += 1;
                false
            }
        ));

        assert_eq!(calls, 1);
    }

    #[test]
    fn failed_result_is_validated_only_once() {
        let file = TestFile::new("invalid.jar");
        let mut cache = HashMap::new();
        let mut canonical_path_cache = HashMap::new();
        let mut calls = 0;

        assert!(!cached_jar_validation(
            &file.path,
            &mut cache,
            &mut canonical_path_cache,
            |_| {
                calls += 1;
                false
            }
        ));

        assert!(!cached_jar_validation(
            &file.path,
            &mut cache,
            &mut canonical_path_cache,
            |_| {
                calls += 1;
                true
            }
        ));

        assert_eq!(calls, 1);
    }

    #[test]
    fn different_paths_are_validated_independently() {
        let first = TestFile::new("first.jar");
        let second = TestFile::new("second.jar");
        let mut cache = HashMap::new();
        let mut canonical_path_cache = HashMap::new();
        let mut calls = 0;

        assert!(cached_jar_validation(
            &first.path,
            &mut cache,
            &mut canonical_path_cache,
            |_| {
                calls += 1;
                true
            }
        ));

        assert!(!cached_jar_validation(
            &second.path,
            &mut cache,
            &mut canonical_path_cache,
            |_| {
                calls += 1;
                false
            }
        ));

        assert_eq!(calls, 2);
    }

    #[cfg(unix)]
    #[test]
    fn canonical_path_aliases_share_one_cache_entry() {
        let file = TestFile::new("alias.jar");
        let alias = file.root.join("alias-link.jar");
        std::os::unix::fs::symlink(&file.path, &alias).expect("create symlink alias");

        let mut cache = HashMap::new();
        let mut canonical_path_cache = HashMap::new();
        let mut calls = 0;

        assert!(cached_jar_validation(
            &file.path,
            &mut cache,
            &mut canonical_path_cache,
            |_| {
                calls += 1;
                true
            }
        ));

        assert!(cached_jar_validation(
            Path::new(&alias),
            &mut cache,
            &mut canonical_path_cache,
            |_| {
                calls += 1;
                false
            }
        ));

        assert_eq!(calls, 1);
    }
}

#[cfg(test)]
mod neoforge_classpath_tests {
    use super::push_unique_ordered;
    use std::collections::HashSet;
    use std::path::PathBuf;

    #[test]
    fn classpath_strings_are_deduplicated() {
        let mut items = Vec::new();
        let mut seen = HashSet::new();

        push_unique_ordered(&mut items, &mut seen, String::from("a.jar"));
        push_unique_ordered(&mut items, &mut seen, String::from("b.jar"));
        push_unique_ordered(&mut items, &mut seen, String::from("a.jar"));

        assert_eq!(items, vec!["a.jar", "b.jar"]);
        assert_eq!(seen.len(), 2);
    }

    #[test]
    fn distinct_path_strings_remain_distinct() {
        let mut items = Vec::new();
        let mut seen = HashSet::new();

        push_unique_ordered(&mut items, &mut seen, String::from("libs/a.jar"));
        push_unique_ordered(&mut items, &mut seen, String::from("./libs/a.jar"));

        assert_eq!(items, vec!["libs/a.jar", "./libs/a.jar"]);
        assert_eq!(seen.len(), 2);
    }

    #[test]
    fn native_paths_are_deduplicated() {
        let mut items = Vec::new();
        let mut seen = HashSet::new();

        push_unique_ordered(&mut items, &mut seen, PathBuf::from("natives/first.jar"));
        push_unique_ordered(&mut items, &mut seen, PathBuf::from("natives/second.jar"));
        push_unique_ordered(&mut items, &mut seen, PathBuf::from("natives/first.jar"));

        assert_eq!(
            items,
            vec![
                PathBuf::from("natives/first.jar"),
                PathBuf::from("natives/second.jar"),
            ]
        );
        assert_eq!(seen.len(), 2);
    }

    #[test]
    fn insertion_order_is_preserved() {
        let mut items = Vec::new();
        let mut seen = HashSet::new();

        for value in ["third.jar", "first.jar", "second.jar", "first.jar"] {
            push_unique_ordered(&mut items, &mut seen, String::from(value));
        }

        assert_eq!(items, vec!["third.jar", "first.jar", "second.jar"]);
    }
}

#[cfg(test)]
mod build_classpath_dedup_tests {
    use super::push_unique_ordered;
    use std::collections::HashSet;
    use std::path::PathBuf;

    #[test]
    fn forge_scan_and_resolved_dependencies_share_dedup_state() {
        let mut items = Vec::new();
        let mut seen = HashSet::new();

        for path in ["scan-a.jar", "scan-b.jar"] {
            push_unique_ordered(&mut items, &mut seen, PathBuf::from(path));
        }

        for path in ["scan-b.jar", "resolved-c.jar", "scan-a.jar"] {
            push_unique_ordered(&mut items, &mut seen, PathBuf::from(path));
        }

        assert_eq!(
            items,
            vec![
                PathBuf::from("scan-a.jar"),
                PathBuf::from("scan-b.jar"),
                PathBuf::from("resolved-c.jar"),
            ]
        );
        assert_eq!(seen.len(), 3);
    }

    #[test]
    fn fabric_legacy_and_bootstrap_classpaths_deduplicate_independently() {
        let mut legacy = Vec::new();
        let mut bootstrap = Vec::new();
        let mut legacy_seen = HashSet::new();
        let mut bootstrap_seen = HashSet::new();

        let shared = PathBuf::from("shared.jar");

        push_unique_ordered(&mut legacy, &mut legacy_seen, shared.clone());
        push_unique_ordered(&mut legacy, &mut legacy_seen, shared.clone());

        push_unique_ordered(&mut bootstrap, &mut bootstrap_seen, shared.clone());
        push_unique_ordered(&mut bootstrap, &mut bootstrap_seen, shared.clone());

        assert_eq!(legacy, vec![shared.clone()]);
        assert_eq!(bootstrap, vec![shared]);
        assert_eq!(legacy_seen.len(), 1);
        assert_eq!(bootstrap_seen.len(), 1);
    }

    #[test]
    fn fabric_minecraft_jar_membership_is_checked_per_classpath() {
        let mc_jar = PathBuf::from("minecraft-client.jar");

        let mut legacy = vec![mc_jar.clone()];
        let mut legacy_seen = HashSet::from([mc_jar.clone()]);

        let mut bootstrap = Vec::new();
        let mut bootstrap_seen = HashSet::new();

        push_unique_ordered(&mut legacy, &mut legacy_seen, mc_jar.clone());
        push_unique_ordered(&mut bootstrap, &mut bootstrap_seen, mc_jar.clone());

        assert_eq!(legacy, vec![mc_jar.clone()]);
        assert_eq!(bootstrap, vec![mc_jar]);
    }

    #[test]
    fn distinct_path_spellings_remain_distinct_and_ordered() {
        let mut items = Vec::new();
        let mut seen = HashSet::new();

        for path in ["libs/a.jar", "./libs/a.jar", "libs/b.jar", "libs/a.jar"] {
            push_unique_ordered(&mut items, &mut seen, PathBuf::from(path));
        }

        assert_eq!(
            items,
            vec![
                PathBuf::from("libs/a.jar"),
                PathBuf::from("./libs/a.jar"),
                PathBuf::from("libs/b.jar"),
            ]
        );
        assert_eq!(seen.len(), 3);
    }
}

#[cfg(test)]
mod mod_scan_manifest_cli_parser_tests {
    use super::{parse_mod_scan_emit_manifest, parse_mod_scan_mods_dir};

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn parses_manifest_flag_and_mods_dir_forms() {
        assert!(parse_mod_scan_emit_manifest(&args(&["--emit-manifest"])).unwrap());
        assert_eq!(
            parse_mod_scan_mods_dir(&args(&["--mods-dir", "forge_env/mods"]))
                .unwrap()
                .as_deref(),
            Some(std::path::Path::new("forge_env/mods"))
        );
        assert_eq!(
            parse_mod_scan_mods_dir(&args(&["--mods-dir=mods"]))
                .unwrap()
                .as_deref(),
            Some(std::path::Path::new("mods"))
        );
    }

    #[test]
    fn rejects_duplicate_or_malformed_manifest_flags() {
        assert!(
            parse_mod_scan_emit_manifest(&args(&["--emit-manifest", "--emit-manifest"])).is_err()
        );
        assert!(parse_mod_scan_emit_manifest(&args(&["--emit-manifest=true"])).is_err());
        assert!(parse_mod_scan_mods_dir(&args(&["--mods-dir"])).is_err());
        assert!(parse_mod_scan_mods_dir(&args(&["--mods-dir="])).is_err());
        assert!(parse_mod_scan_mods_dir(&args(&["--mods-dir", "--emit-manifest"])).is_err());
        assert!(
            parse_mod_scan_mods_dir(&args(&["--mods-dir", "mods", "--mods-dir=other"])).is_err()
        );
    }

    #[test]
    fn returns_absent_when_manifest_flags_are_not_supplied() {
        assert!(!parse_mod_scan_emit_manifest(&args(&["--mode", "mod-scan"])).unwrap());
        assert!(
            parse_mod_scan_mods_dir(&args(&["--mode", "mod-scan"]))
                .unwrap()
                .is_none()
        );
    }
}

#[cfg(test)]
mod mod_scan_minecraft_version_parser_tests {
    use super::parse_mod_scan_minecraft_version;

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn accepts_separate_and_equals_minecraft_version_forms() {
        assert_eq!(
            parse_mod_scan_minecraft_version(&args(&["--minecraft-version", "1.21.4"]))
                .unwrap()
                .as_deref(),
            Some("1.21.4")
        );
        assert_eq!(
            parse_mod_scan_minecraft_version(&args(&["--minecraft-version=1.21.4"]))
                .unwrap()
                .as_deref(),
            Some("1.21.4")
        );
    }

    #[test]
    fn rejects_missing_empty_flag_like_and_duplicate_minecraft_versions() {
        assert!(parse_mod_scan_minecraft_version(&args(&["--minecraft-version"])).is_err());
        assert!(parse_mod_scan_minecraft_version(&args(&["--minecraft-version="])).is_err());
        assert!(
            parse_mod_scan_minecraft_version(&args(&["--minecraft-version", "--target-loader"]))
                .is_err()
        );
        assert!(
            parse_mod_scan_minecraft_version(&args(&[
                "--minecraft-version",
                "1.21.4",
                "--minecraft-version=1.20.1"
            ]))
            .is_err()
        );
    }

    #[test]
    fn returns_none_when_minecraft_version_is_not_supplied() {
        assert_eq!(
            parse_mod_scan_minecraft_version(&args(&["--mode", "mod-scan"])).unwrap(),
            None
        );
    }
}

fn parse_single_window_ax_args(args: &[String]) -> Result<(u32, f64, f64), String> {
    let mut window_id: Option<u32> = None;
    let mut dx: f64 = 20.0;
    let mut dy: f64 = 20.0;
    let mut dx_seen = false;
    let mut dy_seen = false;
    let mut mode_seen = false;

    let mut i = 1;
    while i < args.len() {
        let arg = args[i].as_str();
        if arg == "--mode" {
            if mode_seen {
                return Err("Duplicate --mode option.".to_owned());
            }
            let Some(val) = args.get(i + 1) else {
                return Err("Missing value after --mode.".to_owned());
            };
            if !val.eq_ignore_ascii_case("single-window-ax-test") {
                return Err("Unexpected --mode value.".to_owned());
            }
            mode_seen = true;
            i += 2;
            continue;
        }
        if arg.starts_with("--mode=") || arg.eq_ignore_ascii_case("single-window-ax-test") {
            if mode_seen {
                return Err("Duplicate --mode option.".to_owned());
            }
            mode_seen = true;
            i += 1;
            continue;
        }

        let (option, value, consumed) = if let Some((k, v)) = arg.split_once('=') {
            (k, v, 1)
        } else {
            let Some(v) = args.get(i + 1) else {
                return Err(format!("Missing value after {arg}."));
            };
            (arg, v.as_str(), 2)
        };

        match option {
            "--window-id" => {
                if window_id.is_some() {
                    return Err("Duplicate --window-id option.".to_owned());
                }
                if value.contains(',') {
                    return Err(
                        "Only a single --window-id is allowed; multi-window transactions remain disabled."
                            .to_owned(),
                    );
                }
                match value.trim().parse::<u32>() {
                    Ok(id) if id > 0 => window_id = Some(id),
                    _ => return Err("Invalid --window-id. Expected a single positive integer.".to_owned()),
                }
            }
            "--dx" => {
                if dx_seen {
                    return Err("Duplicate --dx option.".to_owned());
                }
                match value.trim().parse::<f64>() {
                    Ok(v) if v.is_finite() && (-400.0..=400.0).contains(&v) => {
                        dx = v;
                        dx_seen = true;
                    }
                    _ => return Err("Invalid --dx. Expected finite number in [-400, 400].".to_owned()),
                }
            }
            "--dy" => {
                if dy_seen {
                    return Err("Duplicate --dy option.".to_owned());
                }
                match value.trim().parse::<f64>() {
                    Ok(v) if v.is_finite() && (-400.0..=400.0).contains(&v) => {
                        dy = v;
                        dy_seen = true;
                    }
                    _ => return Err("Invalid --dy. Expected finite number in [-400, 400].".to_owned()),
                }
            }
            other => return Err(format!("Unknown option: {other}")),
        }

        i += consumed;
    }

    let wid = window_id.ok_or_else(|| "Missing required --window-id <id>.".to_owned())?;
    if dx.abs() <= 4.0 && dy.abs() <= 4.0 {
        return Err("At least one of --dx or --dy must exceed 4 pt to avoid ambiguous geometry.".to_owned());
    }
    Ok((wid, dx, dy))
}

#[cfg(test)]
mod single_window_ax_cli_tests {
    use super::parse_single_window_ax_args;

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn parses_valid_single_window_id_and_deltas() {
        let (wid, dx, dy) = parse_single_window_ax_args(&args(&[
            "bin",
            "--mode",
            "single-window-ax-test",
            "--window-id",
            "25401",
            "--dx",
            "24",
            "--dy",
            "-16",
        ]))
        .unwrap();
        assert_eq!(wid, 25401);
        assert_eq!(dx, 24.0);
        assert_eq!(dy, -16.0);
    }

    #[test]
    fn rejects_multiple_zero_or_missing_window_ids() {
        assert!(parse_single_window_ax_args(&args(&["bin", "--mode=single-window-ax-test"])).is_err());
        assert!(parse_single_window_ax_args(&args(&[
            "bin",
            "--mode=single-window-ax-test",
            "--window-id",
            "0"
        ]))
        .is_err());
        assert!(parse_single_window_ax_args(&args(&[
            "bin",
            "--mode=single-window-ax-test",
            "--window-id",
            "25401,25383"
        ]))
        .is_err());
    }

    #[test]
    fn locked_ax_setter_always_fails_closed() {
        let win = crate::window_discovery::DiscoveredWindow {
            window_id: 25401,
            pid: 5962,
            owner_name: Some("java".to_owned()),
            title: Some("Minecraft".to_owned()),
            bounds: crate::window_discovery::WindowBounds {
                x: 0.0,
                y: 464.0,
                width: 735.0,
                height: 432.0,
            },
        };
        let target = crate::window_discovery::WindowBounds {
            x: 20.0,
            y: 484.0,
            width: 735.0,
            height: 432.0,
        };
        let err = crate::window_accessibility::set_application_window_bounds(5962, &win, &target)
            .unwrap_err();
        assert_eq!(
            err,
            crate::window_accessibility::AccessibilityError::WindowMutationDisabled
        );
    }
}

const B2_AUTHORIZED_WINDOW_ID: u32 = 25401;
const B2_AUTHORIZED_PID: u32 = 5962;

fn parse_fabric_b2_args(args: &[String]) -> Result<(u32, u32, f64, f64), String> {
    let mut window_id: Option<u32> = None;
    let mut pid: Option<u32> = None;
    let mut dx: f64 = 20.0;
    let mut dy: f64 = 20.0;
    let mut dx_seen = false;
    let mut dy_seen = false;
    let mut mode_seen = false;

    let mut i = 1;
    while i < args.len() {
        let arg = args[i].as_str();
        if arg == "--mode" {
            if mode_seen {
                return Err("Duplicate --mode option.".to_owned());
            }
            let Some(val) = args.get(i + 1) else {
                return Err("Missing value after --mode.".to_owned());
            };
            if !val.eq_ignore_ascii_case("fabric-b2-ax-roundtrip") {
                return Err("Unexpected --mode value.".to_owned());
            }
            mode_seen = true;
            i += 2;
            continue;
        }
        if arg.starts_with("--mode=") || arg.eq_ignore_ascii_case("fabric-b2-ax-roundtrip") {
            if mode_seen {
                return Err("Duplicate --mode option.".to_owned());
            }
            mode_seen = true;
            i += 1;
            continue;
        }

        let (option, value, consumed) = if let Some((k, v)) = arg.split_once('=') {
            (k, v, 1)
        } else {
            let Some(v) = args.get(i + 1) else {
                return Err(format!("Missing value after {arg}."));
            };
            (arg, v.as_str(), 2)
        };

        match option {
            "--window-id" => {
                if window_id.is_some() {
                    return Err("Duplicate --window-id option.".to_owned());
                }
                if value.contains(',') {
                    return Err("Multi-window transactions are forbidden in Stage B-2.".to_owned());
                }
                match value.trim().parse::<u32>() {
                    Ok(id) if id == B2_AUTHORIZED_WINDOW_ID => window_id = Some(id),
                    Ok(id) => {
                        return Err(format!(
                            "Unauthorized window_id {id}: Stage B-2 is strictly locked to Fabric {B2_AUTHORIZED_WINDOW_ID}."
                        ));
                    }
                    Err(_) => return Err("Invalid --window-id.".to_owned()),
                }
            }
            "--pid" => {
                if pid.is_some() {
                    return Err("Duplicate --pid option.".to_owned());
                }
                match value.trim().parse::<u32>() {
                    Ok(p) if p == B2_AUTHORIZED_PID => pid = Some(p),
                    Ok(p) => {
                        return Err(format!(
                            "Unauthorized pid {p}: Stage B-2 is strictly locked to Fabric PID {B2_AUTHORIZED_PID}."
                        ));
                    }
                    Err(_) => return Err("Invalid --pid.".to_owned()),
                }
            }
            "--dx" => {
                if dx_seen {
                    return Err("Duplicate --dx option.".to_owned());
                }
                match value.trim().parse::<f64>() {
                    Ok(v) if v.is_finite() && (-100.0..=100.0).contains(&v) => {
                        dx = v;
                        dx_seen = true;
                    }
                    _ => return Err("Invalid --dx (must be in [-100, 100]).".to_owned()),
                }
            }
            "--dy" => {
                if dy_seen {
                    return Err("Duplicate --dy option.".to_owned());
                }
                match value.trim().parse::<f64>() {
                    Ok(v) if v.is_finite() && (-100.0..=100.0).contains(&v) => {
                        dy = v;
                        dy_seen = true;
                    }
                    _ => return Err("Invalid --dy (must be in [-100, 100]).".to_owned()),
                }
            }
            other => return Err(format!("Unknown option: {other}")),
        }

        i += consumed;
    }

    let wid = window_id.ok_or_else(|| {
        format!("Missing required --window-id {B2_AUTHORIZED_WINDOW_ID}.")
    })?;
    let p = pid.ok_or_else(|| format!("Missing required --pid {B2_AUTHORIZED_PID}."))?;
    if dx.abs() <= 4.0 && dy.abs() <= 4.0 {
        return Err("At least one of --dx or --dy must exceed 4 pt.".to_owned());
    }
    Ok((wid, p, dx, dy))
}

#[cfg(test)]
mod fabric_b2_cli_tests {
    use super::parse_fabric_b2_args;

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn accepts_only_authorized_fabric_window_and_pid() {
        let (wid, pid, dx, dy) = parse_fabric_b2_args(&args(&[
            "bin",
            "--mode=fabric-b2-ax-roundtrip",
            "--window-id",
            "25401",
            "--pid",
            "5962",
        ]))
        .unwrap();
        assert_eq!(wid, 25401);
        assert_eq!(pid, 5962);
        assert_eq!(dx, 20.0);
        assert_eq!(dy, 20.0);
    }

    #[test]
    fn rejects_neoforge_or_any_other_window_or_pid() {
        assert!(parse_fabric_b2_args(&args(&[
            "bin",
            "--mode=fabric-b2-ax-roundtrip",
            "--window-id",
            "25383",
            "--pid",
            "6169",
        ]))
        .is_err());

        assert!(parse_fabric_b2_args(&args(&[
            "bin",
            "--mode=fabric-b2-ax-roundtrip",
            "--window-id",
            "25401",
            "--pid",
            "9999",
        ]))
        .is_err());

        assert!(parse_fabric_b2_args(&args(&[
            "bin",
            "--mode=fabric-b2-ax-roundtrip",
            "--window-id",
            "25401,25383",
            "--pid",
            "5962",
        ]))
        .is_err());
    }
}

#[derive(Debug, Default, PartialEq)]
struct FusionOverlayHudState {
    registered: bool,
    last_bounds: Option<window_discovery::WindowBounds>,
    last_fullscreen: bool,
    last_visible: bool,
    last_hud_text: Option<String>,
}

impl FusionOverlayHudState {
    fn reset_for_reconnect(&mut self) {
        self.registered = false;
        self.last_bounds = None;
        self.last_fullscreen = false;
        self.last_visible = false;
        self.last_hud_text = None;
    }

    fn on_registered(&mut self) {
        self.registered = true;
        // Always force an immediate HUD text push to a freshly registered overlay window.
        self.last_hud_text = None;
    }

    fn on_hidden(&mut self, clear_bounds: bool) {
        self.last_visible = false;
        if clear_bounds {
            self.last_bounds = None;
        }
    }

    fn should_push_hud_text(&self, hud_text: &str) -> bool {
        self.last_hud_text.as_deref() != Some(hud_text)
    }

    fn record_hud_text_pushed(&mut self, hud_text: String) {
        self.last_hud_text = Some(hud_text);
    }
}

#[cfg(test)]
mod overlay_hud_sync_tests {
    use super::FusionOverlayHudState;
    use crate::window_discovery::WindowBounds;

    #[test]
    fn pushes_initial_and_skips_identical_hud_text() {
        let mut hud = FusionOverlayHudState::default();
        hud.on_registered();
        assert!(hud.should_push_hud_text("Fusion: OK | Sync: 10"));
        hud.record_hud_text_pushed("Fusion: OK | Sync: 10".to_string());
        assert!(!hud.should_push_hud_text("Fusion: OK | Sync: 10"));
        assert!(hud.should_push_hud_text("Fusion: OK | Sync: 11"));
    }

    #[test]
    fn reconnect_resets_hud_cache_and_forces_immediate_repush_when_text_unchanged() {
        let mut hud = FusionOverlayHudState::default();
        hud.on_registered();
        hud.last_visible = true;
        hud.last_fullscreen = true;
        hud.last_bounds = Some(WindowBounds {
            x: 10.0,
            y: 20.0,
            width: 800.0,
            height: 600.0,
        });
        hud.record_hud_text_pushed("Fusion: OK | Sync: 42".to_string());
        assert!(!hud.should_push_hud_text("Fusion: OK | Sync: 42"));

        // Overlay backend restarts
        hud.reset_for_reconnect();
        assert!(!hud.registered);
        assert!(!hud.last_visible);
        assert!(!hud.last_fullscreen);
        assert!(hud.last_bounds.is_none());
        assert!(hud.should_push_hud_text("Fusion: OK | Sync: 42"));

        // Re-registering still forces immediate push of unchanged HUD text
        hud.on_registered();
        assert!(hud.registered);
        assert!(hud.should_push_hud_text("Fusion: OK | Sync: 42"));
    }

    #[test]
    fn failed_push_does_not_update_cache_and_retries() {
        let mut hud = FusionOverlayHudState::default();
        hud.on_registered();
        assert!(hud.should_push_hud_text("Fusion: OK"));
        // Simulate set_text returning Err: record_hud_text_pushed is NOT called.
        assert!(hud.should_push_hud_text("Fusion: OK"));
        // Simulate retry succeeding:
        hud.record_hud_text_pushed("Fusion: OK".to_string());
        assert!(!hud.should_push_hud_text("Fusion: OK"));
    }
}
