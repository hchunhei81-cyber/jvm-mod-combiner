# JVM Mod Combiner

> JVM Mod Combiner is an experimental cross-loader interoperability project written in Rust and Java, focused on reliable one-way player-state synchronization between isolated Fabric and NeoForge environments.

> A Rust-based microkernel prototype exploring how Fabric and Forge/NeoForge environments can coexist through isolated runtime environments and cross-sandbox communication, without depending on Sinytra Connector.

> Notice that this project is cooperated with ai

> Active development: source validation and testing continue; live Minecraft verification remains outstanding

[中文文档](README.zh.md) · [Contributing](CONTRIBUTING.md) · [Progress timeline](docs/progress.html) · [Known Problems](problems.md) · [Future challenges](solve.md) · [GitHub Discussions](https://github.com/hchunhei81-cyber/jvm-mod-combiner/discussions) · [TODO](TODO.md)

---

## Why

Minecraft's modding ecosystem is divided between multiple mod loaders.

Fabric and Forge/NeoForge have different:
- Loader initialization pipelines.
- ClassLoader and classpath requirements.
- Mixin integration conventions.
- Event systems and lifecycle management.
- Dependency resolution mechanisms.

Existing cross-loader solutions, notably [Sinytra Connector](https://github.com/Sinytra/Connector), attempt to make mods from different ecosystems compatible through translation and compatibility layers.

JVM Mod Combiner explores a different direction:

**Instead of directly translating one loader's internal environment into another, isolate their runtime environments and connect them through a shared data interface.**

The long-term objective is to reduce direct dependencies between loader implementations and make cross-loader interoperability less sensitive to internal loader changes.

This is an experimental research direction, not yet a replacement for existing compatibility solutions.

## Architecture

### Intended architecture

```text
                  Rust Microkernel
        (JVM lifecycle / sandbox orchestration)
                           |
              Cross-Sandbox Data Interface
                           |
              +------------+------------+
              |                         |
        +-----v------+            +-----v------+
        | Sandbox A  |            | Sandbox B  |
        | Fabric     |            | Forge /    |
        | Loader     |            | NeoForge   |
        | + Mods     |            | + Mods     |
        +------------+            +------------+
```

The architecture is based on three design principles:

### 1. Microkernel

Rust is responsible for orchestration, JVM lifecycle management, dependency preparation, and communication infrastructure.

Loader-specific implementation details should remain outside the kernel wherever possible.

### 2. Runtime isolation

Different loader environments should have independent class-loading boundaries.

The prototype has verified isolated `URLClassLoader` instances loading classes with identical names but producing different behavior.

However, this does not yet mean that two real Minecraft loaders have been successfully isolated inside one JVM.

The current real-loader dual-launch implementation uses separate JVM processes.

### 3. Data-layer interoperability

Different sandboxes should exchange structured game-state information rather than directly sharing loader internals.

The first DataBus prototype used TCP and its JSON routing was verified. The
current Fusion worktree is transitioning that transport to a macOS
Unix-domain socket (UDS), with kernel-derived peer identity and parent-issued
role authorization. This newer path is source- and test-validated, but these
uncommitted changes have not yet been exercised in a live Fusion/Minecraft
session.

A shared-memory or true zero-copy transport mechanism is a future objective, not a completed feature.

---

## Project Status

<badge color="warning">P2_ENGINEERING_VERIFIED · CONDITIONAL_PRODUCTION_CERTIFIED (2026-12-29) · Live gameplay verification pending</badge>

> **Latest milestone snapshot (2026-12-29):**
> - **Certified milestones:** `P2_ENGINEERING_VERIFIED` + `CONDITIONAL_PRODUCTION_CERTIFIED` (Plan B: 30m & 2h Soak verified; 8h Soak `SKIPPED_BY_POLICY`).
> - **Post-P2 Phases 1–3:** Product completeness, UX workflow, and integration verification verified (`reports/fusion_50_product_completion_acceptance.json`: 50/50 workflows A–F `PASS`).
> - **Stages 10–14 & S6:** Operations, observability, protocol compatibility, release candidate, and S6 security audit/release gate verified (`reports/stage10`–`stage14`, `reports/s6_final_security_certification.json`).
> - **Stage 15 Java Agent bridges (`docs/stage15_status.md`):** World-entry block reconciliation, paired two-block offset resolution (beds/doors), `ContainerSyncBridge`, and `CombatDropSyncBridge` are `MOCK_VERIFIED`; live dual-JVM Minecraft 1.21.4 gameplay remains `NOT_YET_REAL_GAME_VERIFIED`.
> - **Pending & fail-closed gates:** Phase 4 (security hardening & capability enablement) has not started. Real Create JAR calibration (`API`, `bytecode`, `runtime`) is `PENDING`. All high-risk gates remain disabled (`Real AX Mutation = 0`, `Real GUI Input Injection = DISABLED`, `Real Cross-Process Mech Exec = DISABLED`, `Mod JAR Mutation = 0`, `Global Mutation Gate = DISABLED`, `DualWindowAxExecutor = DISABLED`, `transaction_ready = false`).

### Verified capabilities

Tested primarily on macOS with Apple Silicon and Temurin JDK 21.

- [x] Rust launches an embedded JVM through JNI.
- [x] Rust invokes Java static methods and reads their return values.
- [x] Rust dynamically loads external JAR files through `URLClassLoader`.
- [x] Two isolated `URLClassLoader` instances can load the same class name and produce different behavior.
- [x] Rust JNI successfully launches Minecraft 1.21.4 with Fabric Loader. The main menu renders, textures load, and the sound engine initializes.
- [x] A previous NeoForge 21.1.191 / Minecraft 1.21.1 configuration was successfully launched through a separate JVM process. The current launcher source targets NeoForge 21.4.161 / Minecraft 1.21.4; verify that newer target separately.
- [x] Rust successfully launches Forge 1.21.4 (54.1.22) to its early loading screen.
- [x] Minecraft libraries and classpaths can be assembled dynamically from local installation metadata and library files.
- [x] Fabric recognizes the Minecraft game JAR through `fabric.gameJarPath` with the tested classpath configuration.
- [x] Fabric 1.21.4 and NeoForge 1.21.1 can run concurrently in separate JVM processes on the same machine.
- [x] The original TCP DataBus prototype and JSON routing were verified.
- [ ] The current Fusion UDS DataBus source enforces parent-issued role
  authorization, kernel peer identity, bounded messages, and protected-state
  publisher rules; live Fusion validation remains pending.
- [x] Fabric and NeoForge agents can register with the DataBus using separate identities.
- [x] Cross-sandbox JSON message routing has been verified with `hello` / `ack` messages.
- [x] Rust injects a Java Agent through JVM startup arguments.
- [x] The Java Agent's `ClassFileTransformer` has intercepted classes loaded by Fabric's `KnotClassLoader`.
- [x] Fabric can extract local-player coordinates and movement information through reflection.
- [x] Fabric player-state messages have been routed through the Rust DataBus to NeoForge.
- [x] NeoForge can discover its `Minecraft` singleton, `ClientLevel`, and `LocalPlayer` through the Java Agent.
- [x] NeoForge has a proof-of-concept `RemotePlayer` injection path for mirroring Fabric player state.
- [x] Initial mirror removal after Fabric heartbeat timeout has been verified at runtime.
- [x] Initial mirror recreation after Fabric re-enters a world has been verified at runtime.
- [x] Rust DataBus source rejects non-Fabric registered clients publishing protected player and monster state messages.
- [x] A Rust Window Manager and Java bridge register Fabric, Forge, and NeoForge JVM processes; tests cover registration, reconnection, rejection, and PID-based window association.
- [x] macOS read-only on-screen window discovery and an optional read-only Accessibility API probe are implemented. The probe requires the user's macOS Accessibility permission.
- [x] Fusion directly owns the NeoForge Java child; only child PIDs confirmed live in the current supervision pass can authorize window-registration association.
- [x] The Window Manager authenticates local bridge peers with macOS kernel-provided PID and audit-token identity; loader, role, protocol, and registered PID are validated separately from the DataBus identity.
- [x] Read-only display discovery, display-topology analysis, layout planning, and a Control UDS dry-run are implemented. The dry-run revalidates the live-child/window association and carries bounded deadlines through window discovery and AX inspection.
- [x] Fusion exposes read-only process/window snapshots and bounded child logs over local Unix sockets; a read-only terminal UI displays processes, windows, diagnostics, and logs.
- [x] Placement manifest v2 defines deterministic, integrity-protected mod placement plans with strict path and source validation.
- [x] Placement application now stages and publishes files through descriptor-relative operations, with source revalidation and compensating rollback that removes only the exact published inode.
- Previously recorded baseline: 361 unit tests and 9 placement-manifest CLI integration tests passed. Current scoped checks: 10 DataBus tests, 5 generation/Agent consistency tests, and 1 packaged-Agent HELLO integration test passed; Java sources compile. Live Fusion/Minecraft behavior remains unverified.

### Currently in progress

- [ ] Rebuild `target/combiner-agent.jar` from the current `java_agent/` sources.
- [ ] Live-test parent-authorized UDS role binding/revocation, rejection without forwarding, normal delivery, and connection continuity.
- [ ] Improve remote-player identity and entity lifecycle management.
- [ ] Add protocol versioning, schema validation, sequence numbers, and stale-state rejection.
- [ ] Verify disconnect, reconnect, and world-transition recovery.
- [ ] Improve synchronization behavior under latency and packet loss.
- [ ] Rebuild and runtime-test the committed hostile-mob receiver, mirror, and ACK/retry implementation.
- [ ] Implement reliable hostile-mob removal messages and verify reconnect/world-transition recovery.
- [ ] Run the terminal UI against a live Fusion session and verify its diagnostics/log IPC behavior; performance metrics are currently unavailable.
- [ ] Validate read-only window discovery, Control UDS behavior, and Accessibility permission handling against live Minecraft windows.
- [ ] Resolve the previous partial-apply/failed-rollback incident and complete trusted process-instance/transaction authorization review. Mutation and rollback code remain staged behind the fail-closed `WindowMutationDisabled` gate.
- [ ] Investigate embedding/composition and Windows/Linux window support.

The Control client applies a 2-second absolute budget to post-connect request I/O;
the standard Unix socket `connect()` call itself is not bounded by that timeout.
Server-side dry-run work has its own 5-second deadline. Deadline checks stop
subsequent stages but cannot cancel an AX system call already in progress.
The control path is deliberately read-only: `window-apply` exits without
changing a window, and the legacy `window-restore` command is retired.

The terminal UI in [`terminal-ui/`](terminal-ui/) reads local diagnostic and
log snapshots. Its performance page is a placeholder until the Rust kernel and
JVMs publish real metrics. The Swift overlay work has two separate parts: the
local integration scaffold defines a model and authenticated command protocol,
but its current entry point does not create or display a native `NSWindow` or
perform window operations; a standalone AppKit prototype separately verifies
native transparent-window behavior, but is not integrated with Fusion.

### Standalone Swift Overlay Prototype (Phase 1)

The macOS AppKit prototype in [`swift/Sources/Overlay/main.swift`](swift/Sources/Overlay/main.swift)
verifies native overlay capabilities before integration with the Rust Window
Manager and Minecraft windows:

- Transparent, borderless `NSWindow` with no shadow.
- Floating window level.
- Mouse passthrough by default, optionally disabled with `--no-passthrough`.
- Dynamic window positioning and sizing.
- Clean shutdown on `SIGINT`/`SIGTERM` and optional timed shutdown.

Compile it directly with `swiftc` from the repository root:

```bash
swiftc -O -framework AppKit swift/Sources/Overlay/main.swift -o /tmp/jvm-overlay-proto
```

Run the Phase 1 self-test:

```bash
/tmp/jvm-overlay-proto --self-test
```

Run an interactive overlay that closes after five seconds (or press `Ctrl+C`):

```bash
/tmp/jvm-overlay-proto --x 200 --y 200 --width 520 --height 300 --duration 5
```

See [`swift/README.md`](swift/README.md) for the standalone prototype notes.

**Current authority model:** Fabric is the sole authoritative source of player
movement state. NeoForge receives Fabric state and maintains a remote-player
mirror. Reverse-direction requests or diagnostics may be supported in the
future, but NeoForge must not publish authoritative `player_move` state.

The current Fusion worktree's UDS DataBus derives the role from an authorized
child process and kernel peer credentials instead of trusting a client-supplied
`register` name. It rejects protected-state messages from non-Fabric peers
without routing them. The listener uses a private, owner-only Unix socket; the
previous TCP prototype is historical and is not the current Fusion transport.
These source changes and their targeted tests have not yet been validated in a
live Fusion/Minecraft session.

The current Java Agent sources live in [`java_agent/`](java_agent/); the
packaging script writes `target/combiner-agent.jar`. The worktree source adds
UDS handshake/reconnect behavior, protocol and Agent identity fields, session
and authority-epoch tagging, player-state coalescing, entity spawn/update and
ACK handling, and a draft `monster_remove` path. The current mob sampler is
bounded by distance and count, so disappearance from that sampled set is not
reliable proof of despawn. The Java sources compile, and an existing packaged
Agent passed the HELLO integration test; rebuilding the packaged JAR from the
current source and live Minecraft validation remain open.

### Not yet implemented

- [ ] True zero-copy or shared-memory DataBus.
- [ ] Fully isolated real Fabric and Forge/NeoForge loaders inside one JVM.
- [ ] General-purpose mod interoperability.
- [ ] Automatic conflict resolution for Mixin configurations.
- [ ] Complete cross-loader event translation.
- [ ] Production-ready Windows and Linux support.
- [ ] Native overlay windows integrated with Fusion.

**Important:** The current player synchronization implementation is a proof of concept. It does not establish complete mod compatibility or full gameplay equivalence between different Minecraft versions.

---

## Proof of Concept & Verification

The following images document individual milestones. They are evidence of specific prototype capabilities, not proof that the entire system is production-ready.

### 1. Fabric Loader Boot — Minecraft 1.21.4

Rust's embedded JNI JVM launches Fabric and renders the Minecraft main menu.

![Rust JNI launches Minecraft 1.21.4 with Fabric](photos/image.png)

### 2. NeoForge Boot — Minecraft 1.21.1

Rust launches NeoForge through a separate JVM process.

![Rust launches NeoForge](photos/image2.png)

### 3. Dual-Sandbox Concurrent Launch

Fabric 1.21.4 and NeoForge 1.21.1 run concurrently in separate JVM processes on the same machine.

![Dual Sandbox Launch Proof](photos/image3.png)

### 4. DataBus Routing — IPC Prototype

The Rust microkernel accepts registration requests from both sandbox agents.

The early TCP routing prototype forwarded messages between registered clients.
Current Fusion source uses a private macOS UDS with parent-authorized roles and
kernel peer credentials; this source path still needs live runtime validation.

![Cross-Sandbox IPC Routing](photos/image4.png)

### 5. Runtime Bytecode Instrumentation

The injected Java Agent uses `ClassFileTransformer` to observe classes loaded by Fabric's `KnotClassLoader`.

Example diagnostic output:

```text
[BusAgent:fabric] premain
[BusAgent:fabric] MC-CLIENT: net/minecraft/client/main/Main loader=KnotClassLoader
[BusAgent:fabric] MC-CLIENT: net/minecraft/client/ClientBrandRetriever loader=KnotClassLoader
```

### 6. Fabric Player-State Extraction

The Fabric sandbox uses reflection to access the local player's runtime state, including coordinates and rotation.

![Fabric player-state extraction](photos/image5.png)

### 7. Fabric-to-NeoForge State Synchronization

Fabric sends player-state messages through the current Fusion UDS DataBus.

NeoForge receives and parses the messages.

![NeoForge receives synchronized player state](photos/image6.png)

### 8. Cross-Sandbox Entity Mirroring

A proof-of-concept `RemotePlayer` is injected into NeoForge's `ClientLevel`.

The mirror entity can be updated using state received from Fabric.

![Cross-Sandbox Entity Mirroring](photos/image7.png)

> Different Minecraft versions and world seeds can produce different terrain. Matching player coordinates do not imply identical world generation.

### 9. Forge 1.21.4 Boot

Rust successfully launches Forge 1.21.4 (54.1.22) to the early loading screen.

![Rust boots Forge 1.21.4](photos/image8.png)

---

## Quick Start

### Requirements

- Rust stable toolchain (1.85+; the project uses Rust edition 2024).
- JDK 21 recommended.
- A local Minecraft installation for the loader versions being tested.
- macOS, Windows, or Linux may be used, but the current verification coverage is primarily macOS.

### Clone

```bash
git clone https://github.com/hchunhei81-cyber/jvm-mod-combiner.git
cd jvm-mod-combiner
```

### Configure Java

Example for macOS with Temurin 21:

```bash
export JAVA_HOME=$(/usr/libexec/java_home -v 21)
```

### Build and run

```bash
cargo build
cargo run
```

The default mode runs the basic JVM and class-loader isolation prototype.

Expected output resembles:

```text
=== Rust JVM Fusion Kernel: Sandbox Isolation Test ===
[Sandbox A] I am from Sandbox A!
[Sandbox B] I am from Sandbox B!
[OK] If you see A and B above, sandbox isolation is working!
```

---

## Runtime Modes

All modes are experimental. Runtime crashes and version-specific failures are possible.

### Fabric

```bash
cargo run -- --mode fabric
```

Launches the configured Fabric environment.

### Forge

```bash
cargo run -- --mode forge
```

Launches the configured Forge environment.

### NeoForge

```bash
cargo run -- --mode neoforge
```

Launches the configured NeoForge environment.

### Fusion

```bash
cargo run -- --mode fusion
```

Attempts to launch the configured Fabric and NeoForge environments concurrently and connect them through the Rust DataBus.

> Fusion mode is unstable. The two real Minecraft environments currently run in separate JVM processes. This mode is not yet a playable unified Minecraft client.

### DataBus test

```bash
cargo run -- --mode bus-test
```

Starts the standalone UDS DataBus. It currently requires macOS peer
credentials and does not listen on `127.0.0.1:25565`.

---

## Known Problems

See [Problems.md](problems.md) for the current technical issue list and investigation notes.

Some major challenges include:

- Real-loader ClassLoader isolation.
- JPMS and ModLauncher bootstrap requirements.
- Mixin compatibility and transformation ordering.
- Version-specific Minecraft mappings.
- Player identity and entity lifecycle synchronization.
- Network reconnection and state consistency.

---

## Why Not Sinytra Connector?

[Sinytra Connector](https://github.com/Sinytra/Connector) is an established compatibility project that aims to run Fabric mods in a Forge/NeoForge environment.

JVM Mod Combiner investigates a different architecture.

Rather than translating one loader's environment into another, it aims to isolate the environments and expose a controlled data interface between them.

Potential advantages of this approach include:

- Reduced direct coupling between loader internals.
- Independent loader lifecycle management.
- Explicit communication boundaries.
- More controlled state synchronization.

However, isolation introduces its own challenges. Cross-loader entity synchronization, event semantics, world state, rendering, and mod behavior are significantly more complex than transferring player coordinates.

This project is research into those challenges, not a claim that they have already been solved.

---

## Roadmap

### Phase 1 — Runtime foundation

- [x] Rust/JNI integration.
- [x] Basic `URLClassLoader` isolation.
- [x] Fabric startup.
- [x] Forge/NeoForge startup experiments.

### Phase 2 — Sandbox communication

- [x] Historical Rust TCP DataBus prototype and JSON routing.
- [x] Current Fusion source uses parent-authorized UDS roles and kernel peer credentials; live runtime validation pending.
- [x] Historical TCP prototype client registration.
- [x] JSON message routing.
- [x] Java Agent integration.

### Phase 3 — Game-state synchronization

- [x] Fabric player-state extraction.
- [x] Fabric-to-NeoForge message delivery.
- [x] NeoForge player discovery.
- [x] NeoForge remote-player injection prototype.
- [x] Initial Fabric-to-NeoForge position and rotation updates.
- [x] Initial mirror removal after Fabric heartbeat timeout.
- [x] Initial mirror recreation after Fabric world reload.
- [x] Current source rejects unauthorized player and monster state messages before routing.
- [x] Committed Java sources include a NeoForge hostile-mob mirror and sequence-based ACK/retry path; packaged-agent and runtime verification are pending.
- [ ] Rebuild `target/combiner-agent.jar` from current `java_agent/` source.
- [ ] Live-test UDS role binding/revocation, rejection without forwarding, normal delivery, and connection continuity.
- [ ] Verify DataBus disconnect and reconnect lifecycle behavior.
- [ ] Improve entity identity, lifecycle, and stale-state handling.
- [ ] Add interpolation and synchronization quality controls.
- [ ] Rebuild/runtime-test entity receive and ACK/retry behavior; replace sample-set disappearance with authoritative despawn semantics.

The synchronization model is intentionally asymmetric: Fabric generates
authoritative player/entity state, while NeoForge receives it and maintains
remote mirrors. The current worktree tags messages with session and authority
epoch, and adds a versioned Agent HELLO that reports the Agent JAR hash and
NeoForge generation/manifest hash. These identity checks are covered by
targeted source tests; full Fusion startup, reconnect, and live Minecraft
behavior remain to be verified. Explicit reverse-direction requests,
diagnostics, or interactions do not make NeoForge an authoritative state
publisher.

### Phase 4 — Interoperability

- [ ] Player identity and lifecycle protocol.
- [ ] Entity synchronization.
- [ ] Inventory and interaction synchronization.
- [ ] Event and capability bridging.
- [ ] Mixin conflict strategy.

### Phase 5 — Architecture and portability

- [ ] Shared-memory or zero-copy DataBus.
- [ ] Real-loader isolation in one JVM.
- [ ] Dynamic dependency resolution.
- [x] Local window registration, PID association, and macOS window observation.
- [ ] Validate read-only macOS discovery against live windows and resolve the historical partial-apply/failed-rollback incident.
- [ ] Keep the public window mutation gate closed until process-instance identity, authorization, and real recovery behavior are independently verified.
- [ ] Window embedding/composition and live dual-Minecraft validation.
- [ ] Windows and Linux verification.
- [ ] Performance and stability testing.

---

## Contributing

This is currently a personal research project.

Bug reports, test results, and technical discussions are welcome.

If you are testing the project, please consider posting in [GitHub Discussions](https://github.com/hchunhei81-cyber/jvm-mod-combiner/discussions), preferably under **Showcase / Test Results**.

Useful information includes:

- Operating system and CPU architecture.
- JDK vendor and version.
- Minecraft version.
- Loader and loader version.
- Relevant mod list.
- Runtime logs and screenshots.
- Steps required to reproduce the problem.

Reports from Windows and Linux users are especially useful for future cross-platform work.

## License

BSD 3-Clause. See [LICENSE](LICENSE).
