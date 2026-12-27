# AGENTS.md — Project Guide for AI Coding Agents

This file gives AI coding agents the repository layout, build/test commands, architectural invariants, and safety rules for **JVM Mod Combiner**.

> You may also refer to other files like [CLAUDE.md](CLAUDE.md) and [GEMINI.md](GEMINI.md).

---

## 1. Project Overview

**JVM Mod Combiner** is an experimental cross-loader Minecraft interoperability prototype in **Rust** and **Java** (primarily developed and tested on macOS Apple Silicon with Temurin JDK 21).

- **Core idea:** Instead of translating one loader's bytecode/mixins into another, isolate Fabric and Forge/NeoForge into separate runtime environments (currently separate JVM processes) coordinated by a Rust microkernel and a TCP-based DataBus.
- **Status:** `P2_ENGINEERING_VERIFIED` + `CONDITIONAL_PRODUCTION_CERTIFIED` (Plan B: 30m & 2h Soak verified; 8h Soak `SKIPPED_BY_POLICY`; Real Create JAR Calibration `PENDING`). Post-P2 Phases 1–3 (Combiner product completeness, UX workflow, and integration verification) are verified; Phase 4 (security hardening & capability enablement) is not yet started.

---

## 2. Repository Structure

| Path | Purpose |
| :--- | :--- |
| `Cargo.toml`, `src/` | Root Rust microkernel (`jvm-mod-combiner`): JNI JVM launch, classpath assembly, DataBus routing, mod detection, placement manifest/apply/journal, IPC, `window_orchestrator/` (`combiner_product.rs`, `create_calibration.rs`, `mechanical_automation.rs`, etc.), and `integration_tests/` (including 3-JVM + Swift Overlay E2Es). |
| `src/mod_engine/` | Standalone Rust crate (`mod_engine`) containing `src/mod_manager/` (JAR archive validation, metadata detection, version matching, dependency/conflict resolution, manifest & launch profile generation) and `src/config_manager/`. |
| `java_agent/` | Active Java 21 Agent (`CombinerBusAgent.java`, `LoaderRuntimeLoop.java`, `PersistentMechanicalLedger.java`, `VisualRenderBridge.java`, etc.) with WAL/Checkpoint/HMAC-SHA256 and Render-Thread queue isolation. |
| `bus_test/` | Legacy Java Agent (`BusAgent.java`, `bus-agent.jar`) and Java test suites. **Do not modify `bus_test/`**. |
| `terminal-ui/` | Bun/Node + TypeScript read-only terminal UI (`src/index.tsx`, `orchestrator_feed.ts`, `diagnostics.ts`, `logs.ts`, `runtime.ts`) consuming unified orchestrator, WAL, and recovery telemetry. |
| `swift/` | Integrated Swift AppKit `NSWindow` Overlay + UDS IPC (`OverlayUDSServer.swift`, `OverlayProtocol.swift`, etc.). |
| `docs/` | Static project documentation and progress timeline (`index.html`, `progress.html`, `problems.html`, `todo.html`). |
| `README.md`, `CONTRIBUTING.md`, `TODO.md`, `problems.md`, `solve.md` | Project documentation (also mirrored in `*.zh.md`). |
| `sandbox/`, `mods/`, `saves/`, `logs/`, `downloads/` | Local runtime/test directories and artifacts. Avoid modifying or committing local runtime state unless explicitly asked. |

### Unwired / Staged Modules to Be Aware Of

- In `src/mod_engine/src/mod_manager/`: `version_resolver.rs`, `dependency_installer.rs`, `update_planner.rs`, and `update_executor.rs` exist on disk and are **not yet exported** in `src/mod_engine/src/mod_manager/mod.rs`.
- In `src/mod_engine/src/`: `config_manager/` (`mod.rs`, `discovery.rs`, `store.rs`, `backup.rs`, `diff.rs`, `migration.rs`, `isolation.rs`) exists on disk and is **not yet exported** in `src/mod_engine/src/lib.rs`.
- In `src/main.rs`: `window_transaction` and `window_transaction_adapter` are intentionally marked `#[allow(dead_code)]` and kept dormant behind fail-closed guards.

---

## 3. Build & Test Commands

Run the smallest relevant suite after changes, then broader suites as appropriate:

### Root Rust Kernel & Unified Status
```bash
cargo test --offline -- --test-threads=1 -q
cargo run --offline -- --mode combiner-status
```

### Three-JVM + Swift Overlay E2E
```bash
cargo test --offline dir_fsync_lock_lifecycle_and_long_mirror_three_jvm_e2e -- --ignored --test-threads=1 --nocapture
```

### Java Agent (`java_agent/`)
```bash
javac -d /tmp/test_agent_compile java_agent/*.java
```

### TSX Terminal UI (`terminal-ui/`)
```bash
cd terminal-ui && npm run typecheck && npx tsx --test src/orchestrator_feed.test.ts
```

### Standalone `mod_engine` Crate
```bash
cargo test --manifest-path src/mod_engine/Cargo.toml
```

### Java Agent & Java Tests (`bus_test/`)
`bus_test/build.sh` strictly requires **JDK 21** (`java`, `javac`, and `jar` must all report version 21):
```bash
export JAVA_HOME="/path/to/jdk-21"
cd bus_test && ./build.sh
```
This compiles production classes, compiles and runs all 10 Java test classes (`LoaderDetectorTest`, `MonsterSequenceTrackerTest`, `StrictJsonTest`, `MonsterAckFaultInjectionTest`, `MonsterCleanupLifecycleTest`, `PlayerMirrorLifecycleTest`, `AttackRequestTrackerTest`, `ServerAdapterRegistryTest`, `ServerAdapterIntegrationTest`, `AgentShutdownLifecycleTest`), and atomically replaces `bus_test/bus-agent.jar`.

---

## 4. Architectural & Security Invariants

Agents **must** preserve these rules unless the user explicitly instructs otherwise:

1. **DataBus State Authority:**
   - **Fabric** is the sole authoritative source for player and monster state (`player_move`, `monster_spawn`, `monster_update`, `monster_remove`).
   - Non-Fabric clients (e.g., NeoForge) must remain receivers/mirrors and must not be allowed to publish authoritative state.

2. **Fail-Closed Security & Mutation Gates:**
   - Keep all high-risk gates **DISABLED**: `Real AX Mutation = 0`, `Real GUI Input Injection = DISABLED`, `Real Cross-Process Mech Exec = DISABLED`, `Mod JAR Mutation = 0`, `Global Mutation Gate = DISABLED`, `DualWindowAxExecutor = DISABLED`, `transaction_ready = false`.
   - Never enable dormant window-mutation paths (`WindowMutationDisabled`, `window_transaction`, `window_transaction_adapter`) or weaken IPC peer authentication (PID / audit-token checks) as incidental cleanup.
   - Never modify `bus_test/` or `.gitignore`.

3. **Path, Archive, and Filesystem Safety:**
   - Reject symlinks, special files, path traversal (`..`), and absolute paths when scanning JARs, applying placement manifests, importing config bundles, or managing isolated instances.
   - Preserve bounded I/O limits (archive sizes, entry decompression limits, scan counts, and IPC/control timeouts).
   - Keep replacement/install operations transactional with backup and rollback support.

4. **Platform & Language Conventions:**
   - Primary development target is **macOS (Apple Silicon, arm64)** with **JDK 21** and Rust.
   - Follow existing module styles: `thiserror` for structured domain errors, `serde` for manifests/reports, deterministic sorting (`BTreeMap`/`BTreeSet`) for reproducible outputs, and inline `#[cfg(test)]` unit tests using isolated temporary directories that clean up on `Drop`.

---

## 5. Agent Workflow & Reporting Rules

- **Minimal, scoped edits:** Only modify files required for the user's request. Do not touch unrelated modules, `Cargo.toml` files, or generated backups (`bus_test/build.sh.backup-*`).
- **Verify what you report:** Only report tests, builds, or runtime behavior that you actually executed after your final edit.
- **No overstated claims:** Distinguish clearly between passing unit/integration tests and unverified live Minecraft gameplay.
- **Clean workspace:** Remove any temporary files or scratch artifacts before finishing.
