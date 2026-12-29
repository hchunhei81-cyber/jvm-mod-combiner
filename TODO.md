# JVM Mod Combiner — Development Roadmap (TODO.md)

> This roadmap tracks the project's verified achievements, current engineering tasks, and long-term development goals.
>
> The project is currently an experimental prototype. Its immediate objective is to establish reliable cross-loader communication before attempting broader mod compatibility.

---

## 🟢 Completed

### 1. Minecraft Loader Launching

- [x] **Fabric 1.21.4**
  - Successfully launched Fabric Loader through the Rust-based launcher.
  - Main menu rendered successfully.
  - Sound engine and textures initialized.
  - Verified on macOS ARM64 with Temurin JDK 21.

- [x] **NeoForge 1.21.1**
  - Successfully launched NeoForge through a Rust-managed subprocess.
  - Bypassed official launcher restrictions and resolved the major BootstrapLauncher initialization issues.
  - Main menu rendered successfully.
  - Verified that installed mods can be detected.
  - This is the documented verification result; the current Rust launcher source is configured for NeoForge 21.4.161 / Minecraft 1.21.4 and needs separate verification.

- [x] **Forge 1.21.4 Experimental Boot**
  - Successfully reached the Forge early loading screen during experiments.
  - ModLauncher initialization and dependency-path issues were investigated and bypassed sufficiently to demonstrate experimental boot capability.
  - Full gameplay stability and complete launcher integration remain separate verification targets.

### 2. Rust JNI and ClassLoader Isolation

- [x] Initialize an embedded JVM through Rust and JNI.
- [x] Invoke Java static methods and retrieve return values from Rust.
- [x] Dynamically load external JAR files through `URLClassLoader`.
- [x] Verify that isolated ClassLoaders can load classes with identical names without sharing class definitions.
- [x] Establish the Rust launcher as the process-level orchestration layer.

### 3. Java Agent and Runtime Instrumentation

- [x] Inject a Java Agent through JVM startup arguments.
- [x] Execute the Agent's `premain()` entry point.
- [x] Use `Instrumentation` and `ClassFileTransformer` to observe classes loaded by Fabric's `KnotClassLoader`.
- [x] Verify runtime interception of Minecraft-related classes.

### 4. Rust DataBus — IPC Prototype

- [x] Verify JSON routing in the earlier TCP DataBus prototype.
- [x] Implement the current Fusion Unix-domain socket (UDS) DataBus in Rust.
- [x] Restrict the socket to the owning user and require parent-issued role/PID authorization.
- [x] Bind an authorization to kernel peer credentials and the process start-time/PID-version identity.
- [x] Reject client-supplied identity fields and protected-state messages from non-Fabric peers.
- [x] Bound active peers, message size, and per-peer output queues.
- [x] Cover routing, sender derivation, revocation, unauthorized peers, and idle-connection continuity in targeted tests.
- [ ] Rebuild the packaged Agent and validate the full Fusion UDS lifecycle with live loader processes.

The TCP socket and `127.0.0.1:25565` describe the earlier prototype, not the current Fusion DataBus. The current UDS implementation is macOS-specific; non-macOS runtime support is not implemented. Source-level identity checks and subprocess tests do not establish end-to-end live Fusion behavior.

### 5. Cross-Sandbox Player State Synchronization

- [x] Discover the Fabric Minecraft instance through runtime reflection.
- [x] Read the Fabric player's position and rotation.
- [x] Resolve the relevant obfuscated Minecraft methods for the tested runtime.
- [x] Send player movement data through the earlier Rust TCP DataBus prototype.
- [x] Receive and parse movement messages in the NeoForge sandbox.
- [x] Discover the NeoForge Minecraft singleton independently of incoming movement messages.
- [x] Detect NeoForge `ClientLevel` and `LocalPlayer` readiness.
- [x] Inject a mirror `RemotePlayer` into NeoForge's client world.
- [x] Update the mirror entity using received Fabric movement data.

**Current status:** The initial one-way Fabric-to-NeoForge player-state pipeline and RemotePlayer injection have been verified as proof-of-concept functionality. Heartbeat timeout cleanup and mirror recreation have also received initial runtime verification.

Fabric is the sole authoritative player-state publisher. NeoForge operates as a receiver-only client. This prototype does not establish complete gameplay equivalence or general cross-loader compatibility.

### Window-management prototype

- [x] Register Fabric, Forge, and NeoForge JVM processes with a Rust Window Manager through a Java Agent.
- [x] Test registration, reconnect, explicit rejection, and manager-side client cleanup.
- [x] Let Fusion own the NeoForge Java child directly; associate registrations only with child PIDs confirmed live during the current supervision pass.
- [x] Fail closed on child polling errors and clear stale monitoring snapshots.
- [x] Authenticate the local Java Bridge peer with macOS kernel PID/audit-token identity.
- [x] Add parent-authorized process identity to the current Fusion UDS DataBus; this is separate from the historical TCP registration model.
- [x] Implement read-only macOS window discovery, exact AX identity matching, target-title geometry filtering, a 32-window scan limit, and 500 ms AX messaging timeouts.
- [x] Add read-only display discovery/topology, layout planning, and a Control UDS dry-run with peer-identity checks, a 500 ms request-read budget, a 5-second server execution deadline, and deadline checks through dry-run and AX inspection.
- [x] Bound client-side post-connect request I/O with a 2-second absolute deadline. The standard Unix socket `connect()` call itself is not covered by that timeout.
- [x] Keep transaction and snapshot infrastructure staged; the public mutation gate remains closed and returns `WindowMutationDisabled`. `window-apply` is disabled and the legacy `window-restore` command is retired.
- [ ] Validate read-only discovery, Control UDS behavior, and Accessibility permission handling against live Minecraft windows.
- [ ] Complete trusted process-instance identity and transaction authorization review before considering any mutation path.
- [ ] Resolve the observed partial-apply/failed-rollback incident and validate recovery separately; the current read-only path does not resolve it.
- [ ] Improve candidate-level AX read/decode diagnostics where inspection currently suppresses individual errors.
- [ ] Define and test window arrangement/embedding UX separately from basic movement.
- [ ] Add Windows and Linux support.

### Placement manifest and application

- [x] Add placement manifest v2 with deterministic ordering and SHA-256 source metadata.
- [x] Harden manifest paths against traversal, symlinks, duplicate entries, and source replacement.
- [x] Implement descriptor-relative staging and publication for validated placement plans.
- [x] Implement compensating rollback that refuses to remove a destination inode replaced after publication.
- [x] Add a persistent Apply Journal and source-tested recovery for interrupted and partially published transactions.
- [ ] Connect placement apply/rollback to a complete operator workflow and independently validate live recovery.

### Read-only diagnostics and operator UI

- [x] Publish process/window snapshots through a local diagnostics Unix socket.
- [x] Capture Fusion and child-process output in a bounded log ring buffer and expose cursors, gaps, and eviction counts over a local log socket.
- [x] Add a read-only terminal UI for dashboard, process, window, diagnostics, and log views.
- [ ] Run the terminal UI against a live Fusion session and verify its local IPC lifecycle; the performance view currently reports metrics as unavailable.

### Experimental Swift overlay scaffold

- [x] Add a model-level overlay manager, command validation, versioned/token-checked IPC, and a bounded local Unix-socket server in the local Swift source tree.
- [ ] Decide whether this prototype belongs in the shipped repository and add a reproducible build/test target if retained.
- [ ] Implement native window creation/display and connect it to Fusion only after separate safety and UX review; the current Swift entry point performs no native window operation.

---

## 🟡 High Priority

### 6. Enforce One-Way Player-State Authority

**Goal:** Enforce Fabric as the sole authoritative player-state publisher and keep NeoForge receiver-only.

- [x] Establish Fabric as the sole authoritative player-state source.
- [x] Keep NeoForge's current monitor receive-only for `player_move`.
- [x] Enforce a Rust-side source policy for player and monster state message types.
- [x] Return `state_authority_violation` to a non-Fabric sender without closing its connection.
- [x] Add protocol-v2 Agent HELLO fields for loader, session, authority epoch, process identity, Agent version/build, and JAR SHA-256; verify HELLO parsing and mismatched-loader rejection in tests.
- [x] Compare the NeoForge HELLO with the expected generation ID and manifest SHA-256 in source.
- [ ] Rebuild `target/combiner-agent.jar` from the current `java_agent/` source and verify its contents.
- [ ] Runtime-test role authorization and protected-state rejection through a live Fusion session.
- [ ] Confirm live rejection does not disconnect the sender and never reaches a recipient.
- [ ] Verify normal Fabric-to-NeoForge player-state delivery with the packaged Agent.
- [ ] Test reconnection and fresh player-state transmission.
- [ ] Add protocol versioning, timestamps, sequence numbers, and session generations.
- [ ] Reject stale or out-of-session player-state updates.

The current worktree resolves that identity gap in source: the parent authorizes a child role/PID, and the UDS server checks kernel peer credentials plus process-instance identity. Targeted tests pass, but runtime integration remains pending. Do not describe the older TCP registration mechanism as authenticated.

### 7. Stabilize Remote Player Mirroring

- [ ] Replace temporary entity-ID allocation with a collision-safe strategy.
- [ ] Maintain a stable mapping between remote player UUIDs and mirror entities.
- [ ] Remove mirror entities when their source player disconnects.
- [ ] Handle world changes and dimension transitions.
- [ ] Prevent duplicate mirror entities after reconnection.
- [ ] Add interpolation and smoothing to reduce visible movement jitter.
- [ ] Handle missing chunks and unloaded entity regions.
- [ ] Verify entity lifecycle behavior during world reloads.

### 8. Hostile-Mob Synchronization Prototype

The current `java_agent/` worktree samples living entities on the Fabric client thread, bounded by distance and count, and emits spawn/update state with sequence numbers. NeoForge source handles mirror creation/update and ACKs; Fabric has a draft `monster_remove` emission when an entity leaves the current sample set. Because the sample set is distance- and count-limited, leaving it is not proof of despawn. The source compiles, but it still needs a fresh package and live-world verification.

- [x] Discover and sample Fabric living entities by UUID in a bounded nearby sample.
- [x] Capture registry type, position, rotation, health, and max health.
- [x] Emit Fabric-side spawn and changed-state JSON messages.
- [x] Commit NeoForge spawn/update handling and monster-mirror source.
- [x] Commit ACK-based monster state confirmation and retry source.
- [x] Add a preliminary `monster_remove` message path.
- [ ] Replace sample-set disappearance with authoritative despawn/removal semantics.
- [ ] Rebuild/package the current Java Agent source and verify the resulting JAR.
- [ ] Runtime-test delivery, mirror lifecycle, ACK/retry, world transitions, and reconnect recovery.

The current source is still an end-to-end implementation draft, not a verified feature. A `monster_remove` message exists, but its present sample-set-based trigger may report range/cap changes as removals and must not be treated as reliable despawn detection.

### 9. Refactor the Rust Launcher

- [x] Extract NeoForge Java command construction into a shared builder and let Fusion own the spawned Java child directly.
- [x] Track Fabric and NeoForge children with fail-closed supervision; clean up owned children on startup and polling failures.

- [ ] Rewrite remaining Python-based launcher operations in Rust.
  - Version metadata parsing.
  - Dependency discovery.
  - JAR validation.
  - Version and architecture filtering.
  - Dependency download and cache management.

- [ ] Improve process management.
  - Define graceful shutdown behavior when the Fusion parent itself is terminated.
  - Preserve useful logs when one sandbox crashes.

- [ ] Organize build artifacts and repository structure.
  - Remove unnecessary generated files.
  - Improve `.gitignore`.
  - Separate source code, runtime assets, and test artifacts.
  - Keep documentation consistent with the actual implementation.

---

## 🔵 Medium Priority

### 10. DataBus Protocol Evolution

The original TCP DataBus prototype is implemented. Current Fusion work uses an authenticated UDS transport. Its message contract is evolving toward a versioned synchronization protocol.

- [ ] Define a formal message protocol.
- [x] Add protocol version and Agent HELLO identity fields.
- [x] Add player/entity sequence numbers and session/authority-epoch fields in Java source.
- [x] Add player-state timestamps and NeoForge generation/manifest identity in the HELLO path.
- [ ] Validate message schemas before forwarding.
- [ ] Handle malformed messages safely.
- [x] Bound message size, client count, and per-peer output queue.
- [ ] Add rate limiting and protocol-level backpressure policy.
- [ ] Add heartbeat timeout detection.
- [x] Expose structured process/window diagnostics and bounded log-stream metadata through local read-only sockets.
- [x] Add source-level player/entity synchronization counters and world IDs.
- [ ] Verify DataBus traffic statistics and real runtime performance telemetry in a live session.

### 11. Synchronize More Than Player Coordinates

**Goal:** Move from player mirroring toward shared gameplay state.

- [ ] Entity discovery and entity identity mapping.
- [ ] Entity position, rotation, velocity, and basic state synchronization.
- [ ] Entity spawn and removal events.
- [ ] Basic health and damage-state synchronization.
- [ ] Selected inventory and equipment state.
- [ ] Block-state synchronization.
- [ ] Container and GUI interaction requests.
- [ ] Dimension and world metadata synchronization.

**Important:** These features must be introduced incrementally. Synchronizing an entity's visual state does not automatically synchronize its AI, physics, inventory, or mod-specific behavior.

### 12. Mixin and Runtime Compatibility

- [ ] Investigate conflicts caused by different Mixin environments.
- [ ] Establish clear ownership of classes modified by multiple loaders.
- [ ] Develop a transformation compatibility registry.
- [ ] Detect incompatible transformations before applying them.
- [ ] Investigate priority-based transformation policies.
- [ ] Evaluate ASM-based bytecode transformation and merging as a long-term research direction.

**Design constraint:** Do not assume that two independently transformed versions of the same Minecraft class can be safely merged. Transformation order, injection points, target method signatures, and loader lifecycle must be considered.

### 13. Dependency Resolution

- [ ] Implement a complete Minecraft version manifest parser.
- [ ] Resolve dependencies from the version JSON instead of copying the entire `libraries/` directory.
- [ ] Respect OS and architecture rules.
- [ ] Handle native libraries separately from ordinary JAR dependencies.
- [ ] Verify downloaded files using official hashes where available.
- [ ] Cache dependencies by version and checksum.
- [ ] Detect conflicting dependency versions between loaders.

---

## 🟣 Low Priority / Long-Term Research

### 14. Cross-Platform Support

- [ ] **macOS**
  - Continue validating Apple Silicon.
  - Improve native library discovery.
  - Handle macOS first-thread requirements.

- [ ] **Windows**
  - Support `java.exe` discovery.
  - Support `%APPDATA%` Minecraft directories.
  - Handle Windows native libraries and process management.

- [ ] **Linux**
  - Support standard Minecraft directory layouts.
  - Handle Linux LWJGL natives.
  - Investigate X11 and Wayland behavior.

- [ ] Standardize path handling and JVM argument generation across platforms.

### 15. Rendering and Window Integration

- [x] Prototype authenticated loader-process registration, child-PID window association, read-only macOS display/window discovery, and layout dry-run.
- [ ] Keep source-level position/size mutation and rollback disabled until identity, authorization, and recovery are reviewed.
- [ ] Validate discovery against live Minecraft windows and macOS permission behavior.
- [ ] Resolve and safely validate partial mutation and rollback failure; do not assume recovery succeeded.
- [ ] Investigate whether two Minecraft windows can be managed as one user-facing experience.
- [ ] Research native window embedding and overlay approaches.
- [ ] Evaluate platform-specific window composition.
- [ ] Investigate shared rendering resources only after the process and gameplay synchronization layers are stable.

**Limit:** Position/size transaction code is staged behind a fail-closed gate; a real partial mutation was not successfully rolled back. Live recovery remains unresolved, and embedding/composition is not implemented. **Priority:** Reliable gameplay synchronization comes before cross-process GPU sharing.

### 16. Advanced Mod Compatibility

- [ ] Investigate Fabric API and NeoForge API interoperability.
- [ ] Design a cross-loader capability abstraction.
- [ ] Research inventory, energy, fluid, and block-entity state adapters.
- [ ] Investigate proxy representations for unsupported modded blocks and machines.
- [ ] Explore GUI request forwarding for remote sandbox objects.
- [ ] Evaluate native-library interoperability limitations.

### 17. Legacy Version Support

- [ ] Re-evaluate Forge 1.16.5 support.
- [ ] Test the dependencies extracted from the Windows virtual machine.
- [ ] Determine whether the old Forge launch pipeline can be reproduced reliably on macOS.
- [ ] If the maintenance cost is too high, document 1.16.5 as unsupported rather than compromising the stability of newer versions.

---
## Development Order

The intended implementation order is:

1. Rebuild `target/combiner-agent.jar` from the current `java_agent/` source.
2. Live-test parent-authorized UDS role binding/revocation, protected-message rejection, no-forwarding, and sender continuity.
4. Verify Fabric-to-NeoForge player-state delivery with the packaged Agent.
5. Test heartbeat timeout, mirror removal, reconnect, and fresh-state recovery.
6. Stabilize entity identity, lifecycle management, and failure recovery.
7. Runtime-test entity receiver/ACK/retry behavior; replace sample-set disappearance with authoritative despawn semantics.
8. Add protocol versioning, timestamps, sequence numbers, and session generations.
9. Expand synchronization to additional entities and basic gameplay state.
10. Refactor dependency resolution and NeoForge launch orchestration.
11. Investigate Mixin compatibility and cross-loader API adapters.
12. Expand platform support and research advanced mod compatibility.

---

## Engineering Principles

The project will follow these principles during development:

- **Isolation first:** Loader internals should remain isolated whenever possible.
- **Data before behavior:** Synchronize explicit state before attempting to synchronize arbitrary mod logic.
- **Asynchronous communication:** One sandbox must not block its rendering or game loop while waiting for the other.
- **Game-thread safety:** Minecraft world and entity operations must execute on the appropriate client game thread.
- **Incremental verification:** Each new synchronization feature must be tested independently before expanding the protocol.
- **No premature optimization:** Current Fusion uses a private UDS. Shared memory and zero-copy transport should only be considered after profiling identifies a real bottleneck.
- **Honest compatibility claims:** A successful loader launch or entity mirror does not prove that arbitrary mods can coexist correctly.

---

## Current Development Focus

<badge color="success">Previously verified foundation</badge>

Rust/JNI launch, loader startup experiments, Java Agent initialization, the
original TCP routing prototype, and the initial Fabric-to-NeoForge player
mirror remain established milestones.

<badge color="success">Verified milestones · 2026-12-29</badge>

`P2_ENGINEERING_VERIFIED` and `CONDITIONAL_PRODUCTION_CERTIFIED` (Plan B: 30m & 2h Soak verified; 8h Soak `SKIPPED_BY_POLICY`). Post-P2 Phases 1–3 are verified (`reports/fusion_50_product_completion_acceptance.json`: 50/50 workflows A–F `PASS`). Stages 10–14 (operations, observability, compatibility, release candidate, security audit) and S6 security audit/release gate are verified (`reports/stage10`–`stage14`, `reports/s6_final_security_certification.json`).

Stage 15 Java Agent bridges (`docs/stage15_status.md`) — world-entry block reconciliation (`WorldBlockReconcileHelper`), paired two-block offset resolution (beds/doors), `ContainerSyncBridge`, and `CombatDropSyncBridge` — are `MOCK_VERIFIED` via deterministic self-tests. Live dual-JVM Minecraft 1.21.4 gameplay verification for Stage 15 remains `NOT_YET_REAL_GAME_VERIFIED`.

<badge color="warning">Previous Fusion UDS snapshot · 2026-12-15</badge>

Fusion's current source replaces the TCP bus with a private macOS UDS. Parent
process authorization and kernel peer credentials bind each role to the
expected process instance. Agent HELLO v2 reports protocol/build/JAR identity,
session and authority epoch; NeoForge also reports its immutable mod-generation
ID and manifest hash. Generation preparation validates per-JAR SHA-256,
isolates mutable config/world directories, and uses a cross-process lock.
Targeted validation on this snapshot: 10 DataBus tests, 5 generation/Agent
consistency tests, and 1 packaged-Agent HELLO integration test passed; all
`java_agent/` sources compiled. The existing packaged JAR was not rebuilt from
source in this check, and no live Fusion/Minecraft session was run.

Latest source work adds placement-manifest v2, SHA-256 integrity metadata, validated descriptor-relative application, compensating inode-safe rollback, and a persistent Apply Journal with source-tested interrupted-transaction recovery. The complete operator workflow and recovery in a real mods directory remain unverified; the public window mutation workflow also remains gated off.

<badge color="warning">Next milestones</badge>

1. Run live dual-JVM Minecraft 1.21.4 E2E verification for Stage 15 bridges (`WorldBlockReconcileHelper`, paired bed/door sync, `ContainerSyncBridge`, `CombatDropSyncBridge`).
2. Complete Real Create JAR calibration (`REAL_CREATE_API_COMPATIBILITY`, `REAL_CREATE_BYTECODE_CALIBRATION`, `REAL_CREATE_RUNTIME_COMPATIBILITY` — currently `PENDING`).
3. Keep Phase 4 (security hardening & capability enablement) gated until real execution authorization is reviewed; all high-risk mutation gates remain disabled (`Real AX Mutation = 0`, `Real GUI Input Injection = DISABLED`, `Real Cross-Process Mech Exec = DISABLED`, `Mod JAR Mutation = 0`, `Global Mutation Gate = DISABLED`, `DualWindowAxExecutor = DISABLED`, `transaction_ready = false`).
4. Rebuild `target/combiner-agent.jar` from `java_agent/` as needed, verify the JAR matches the source, and exercise sender authorization, reconnect, player delivery, and entity ACK/retry through live Fusion processes.

Player mirror UUID stability, dimension/world lifecycle, stale-state rejection,
and live identity/revocation behavior remain open. Window control still has a
deadline-bounded read-only Control/AX path; live AX behavior remains
unverified, and the mutation gate stays closed until identity, authorization,
and recovery are reviewed.

> The immediate objective is not to make every Fabric mod work with every NeoForge mod. It is to build a reliable, measurable foundation on which broader interoperability can be developed.