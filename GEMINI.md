# Gemini.md

Thanks for being here and helping us build **JVM Mod Combiner** — we are really glad to have you on board!

You are always welcome to dive right into the codebase, explore freely, and help with anything from small fixes to tricky cross-loader debugging. To make your work as smooth and enjoyable as possible, we put together a complete, up-to-date guide in [AGENTS.md](AGENTS.md) covering:

- **Repository layout** (Rust microkernel, `mod_engine`, Java 21 Agent, Swift overlay, and terminal UI)
- **Build & test commands** for each component
- **Architectural invariants & safety rules** so your changes always fit right in
- **Workflow & reporting tips** to keep edits clean and verified

Please feel free to make yourself at home and treat [AGENTS.md](AGENTS.md) as your single source of truth. If anything ever looks unclear, ambiguous, or worth double-checking, just ask — we are happy to collaborate with you!

## Repository at a Glance

Here is a friendly map to help you find your way around the codebase:

```text
jvm-mod-combiner/
├── Cargo.toml                  # Root Rust microkernel manifest
├── AGENTS.md                   # Full engineering guide, build commands, and safety invariants
├── README.md / README.zh.md    # Project overview (EN / ZH)
├── CONTRIBUTING.md / TODO.md   # Contribution guide & roadmap (also mirrored in *.zh.md)
├── problems.md / solve.md      # Issue tracker & solution notes (also mirrored in *.zh.md)
│
├── src/                        # Root Rust microkernel
│   ├── main.rs                 # Entry point & CLI modes (note: window_transaction* kept dormant)
│   ├── data_bus.rs             # TCP DataBus routing & Fabric-authoritative state sync
│   ├── combat_drop_sync.rs     # Combat & drop synchronization bridge
│   ├── container_sync.rs       # Container synchronization logic
│   ├── mechanical_gui_mirror.rs & mechanical_panel.rs
│   ├── mod_detect.rs           # Loader & mod detection
│   ├── placement_manifest.rs / placement_apply.rs / placement_journal.rs
│   ├── runtime_manifest.rs     # Runtime manifest assembly
│   ├── fusion_resilience.rs    # Resilience & recovery helpers
│   ├── overlay_ipc.rs          # Rust ↔ Swift overlay UDS IPC client
│   ├── log_hub.rs / diagnostics.rs
│   ├── display_geometry.rs / display_topology.rs
│   ├── window_*.rs             # Window discovery, layout, accessibility, peer checks
│   ├── window_orchestrator/    # Orchestration layer
│   │   ├── combiner_product.rs # Unified product status & workflow
│   │   ├── coordinator.rs / lifecycle.rs / events.rs / snapshot.rs / recovery.rs
│   │   ├── jvm_runtime.rs / monster_sync.rs / data_bus_reliability.rs
│   │   ├── mechanical_runtime.rs / mechanical_automation.rs / mechanical_adapter.rs
│   │   ├── create_calibration.rs / create_readiness_stage5.rs / multi_structure.rs
│   │   ├── visual_runtime.rs / topology.rs / transaction.rs
│   │   └── ax_transaction_audit.rs / gui_input_auth.rs / ipc_security_audit.rs / mech_exec_auth.rs
│   ├── integration_tests/      # End-to-end & chaos/durability test suite
│   │   ├── databus_e2e.rs / hmac_wal_e2e.rs / loader_sync.rs / world_runtime.rs
│   │   ├── durability_lock_and_long_mirror.rs  # 3-JVM + Swift Overlay E2E
│   │   ├── soak_chaos.rs / fault_injection.rs / real_process_chaos.rs
│   │   └── fake_jvm.rs / fake_overlay.rs / fake_window_server.rs / real_jvm.rs
│   └── mod_engine/             # Standalone Rust crate (JAR validation, deps, config manager)
│
├── java_agent/                 # Active Java 21 Agent (WAL/Checkpoint/HMAC-SHA256)
│   ├── CombinerBusAgent.java   # Agent entry point & DataBus bridge
│   ├── LoaderRuntimeLoop.java / LoaderLifecycleBridge.java / GameClassLoaderResolver.java
│   ├── PersistentMechanicalLedger.java / MechanicalBridge.java / MechanicalCommand.java
│   ├── BlockEventSyncBridge.java / CombatDropSyncBridge.java / ContainerSyncBridge.java
│   ├── CreateReflectionBridge.java / CreateReflectionSelfTest.java
│   ├── MinecraftWorldBridge.java / WorldEntityLifecycle.java / WorldBlockReconcileHelper.java
│   └── VisualRenderBridge.java / VisualMirrorEngine.java
│
├── swift/                      # Swift AppKit NSWindow Overlay + UDS IPC server
│   ├── OverlayUDSServer.swift / OverlayProtocol.swift / OverlayIPC.swift
│   ├── OverlayWindow.swift / OverlayWindowManager.swift / OverlayRequestHandler.swift
│   ├── JVMCombinerOverlay.swift / OverlayCommand.swift
│   └── Overlay*Tests.swift     # IPC, UDS concurrency, lifecycle & saturation tests
│
├── terminal-ui/                # Bun/Node + TypeScript read-only terminal UI
│   └── src/
│       ├── index.tsx           # Terminal UI entry point
│       ├── orchestrator_feed.ts / orchestrator_feed.test.ts
│       └── diagnostics.ts / logs.ts / runtime.ts
│
├── docs/                       # Static project docs & progress timeline
└── bus_test/                   # Legacy Java Agent & 10 test suites (please leave this one untouched!)
```

Happy coding!

